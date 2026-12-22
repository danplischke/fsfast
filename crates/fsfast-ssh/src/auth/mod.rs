//! User authentication (RFC 4252, RFC 4256) as a state machine without I/O.
//!
//! [`Authenticator`] writes the payloads a client sends (each starts with
//! its message number and goes to the transport as it is) and consumes the
//! payloads the transport received. It has no socket, no clock and no
//! credentials of its own: the driver decides which credential comes next
//! (in the order of `fsfast-sftp`'s `ssh/auth.rs`: keys, agent keys,
//! password, keyboard-interactive) and the machine makes sure that every
//! step is one the protocol allows.
//!
//! ```text
//! service_request()                 -> SERVICE_REQUEST "ssh-userauth"
//! receive(SERVICE_ACCEPT)           => Event::ServiceAccepted
//! request_none()                    -> USERAUTH_REQUEST "none"
//! receive(USERAUTH_FAILURE)         => Event::Failure, methods() is known
//!
//! key in memory:
//!   signature_request(alg, blob)    (no message; what to sign)
//!   SignatureRequest::sign_with(key)
//!   request_publickey(req, sig)     -> USERAUTH_REQUEST "publickey" TRUE
//! key in an agent:
//!   query_publickey(alg, blob)      -> USERAUTH_REQUEST "publickey" FALSE
//!   receive(PK_OK)                  => Event::PublicKeyOk
//!   signature_request(alg, blob)    driver asks the agent (SIGN_REQUEST
//!                                   with req.data(), req.agent_flags())
//!   request_publickey(req, sig)
//! password:
//!   request_password(pw)            -> USERAUTH_REQUEST "password" FALSE
//! keyboard-interactive:
//!   request_keyboard_interactive()
//!   receive(INFO_REQUEST)           => Event::InfoRequest
//!   respond_info(answers)           -> USERAUTH_INFO_RESPONSE
//!
//! receive(USERAUTH_SUCCESS)         => Event::Success
//! ```
//!
//! At most one request is outstanding (RFC 4252, section 5.1: "A client
//! MUST NOT send a subsequent request if it has not received a response
//! from the server for a previous request"); a request method called at
//! another time fails with `InvalidInput` and changes nothing.
//!
//! An `Err` from [`Authenticator::receive`] is a protocol error by the
//! server: `Malformed` for bytes that do not parse, `InvalidPeerValue` for
//! a message that the state does not allow (a `SSH_MSG_USERAUTH_SUCCESS`
//! that answers no request, a message 60 of another method). The driver
//! sends `SSH_MSG_DISCONNECT` with `SSH_DISCONNECT_PROTOCOL_ERROR` and
//! drops the connection; the machine accepts nothing afterwards.
//!
//! What is secret here: the password and the keyboard-interactive
//! responses. They are written once, into a buffer of exactly the right
//! size that is wiped when dropped ([`SecretPayload`]), and are never kept
//! in the machine or put into an error. User name, session identifier, key
//! blobs and signatures are public.

mod algorithm;
mod message;

use zeroize::Zeroizing;

use crate::keys::PrivateKey;
use crate::wire::{self, Reader};
use crate::{Error, ErrorKind, Result};

pub use algorithm::{AlgorithmRefusal, choose_signature_algorithm, signature_algorithm_candidates};
pub use message::{
    InfoRequest, MAX_ALGORITHM_NAME_LEN, MAX_BANNERS, MAX_INFO_ROUNDS, MAX_KEY_BLOB_LEN,
    MAX_METHOD_LIST_LEN, MAX_PASSWORD_LEN, MAX_PROMPTS, MAX_REQUESTS, MAX_SESSION_ID_LEN,
    MAX_SIG_ALGS_LEN, MAX_SIGNATURE_LEN, MAX_USER_NAME_LEN, METHOD_KEYBOARD_INTERACTIVE,
    METHOD_NONE, METHOD_PASSWORD, METHOD_PUBLICKEY, MethodList, PasswordAnswer, Prompt,
    SERVICE_CONNECTION, SERVICE_USERAUTH, msg,
};
use message::{boolean, finish, malformed, name_list};

/// A payload that holds a password. The bytes are wiped when it is
/// dropped; the transport encrypts from it and must not copy the
/// plaintext anywhere that outlives the call.
pub type SecretPayload = Zeroizing<Vec<u8>>;

/// What a received message means for the driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<'a> {
    /// `SSH_MSG_SERVICE_ACCEPT` for `ssh-userauth`: requests may be sent.
    ServiceAccepted,
    /// `SSH_MSG_USERAUTH_BANNER`. Both fields are the server's bytes:
    /// decode leniently and filter control characters before logging. The
    /// outstanding request, if any, is still outstanding.
    Banner {
        /// The message; may have several lines separated by CR LF.
        message: &'a [u8],
        /// The language tag.
        language: &'a [u8],
    },
    /// `SSH_MSG_USERAUTH_SUCCESS`: the user is authenticated. The
    /// connection protocol starts now (no second service request), and the
    /// transport must start `zlib@openssh.com` compression if that was
    /// negotiated: in both directions, with the next packet.
    Success,
    /// `SSH_MSG_USERAUTH_FAILURE`: the request was refused, or accepted as
    /// one of several steps. [`Authenticator::methods`] has the new list.
    Failure {
        /// The request was right and more authentication is required.
        partial_success: bool,
    },
    /// `SSH_MSG_USERAUTH_PK_OK` that repeats the key of the query and
    /// names its algorithm, or, for an RSA key, any of `ssh-rsa`,
    /// `rsa-sha2-256` and `rsa-sha2-512` (some servers answer with the
    /// key's type; OpenSSH's client accepts that): the server would accept
    /// a signature of this key. Sign with the algorithm of the query, not
    /// with a name from the answer; the machine does not keep that name.
    PublicKeyOk,
    /// `SSH_MSG_USERAUTH_PK_OK` that names another key than the query, or
    /// an algorithm of another key type: treat the key as not accepted
    /// (and log it).
    PublicKeyOkMismatch,
    /// `SSH_MSG_USERAUTH_PASSWD_CHANGEREQ`: the password has expired. We
    /// never change a password; the password attempt has ended and another
    /// request may be sent (it aborts this one, RFC 4252, section 5.1).
    PasswordChangeRequested {
        /// The server's prompt, unfiltered.
        prompt: &'a [u8],
        /// The language tag.
        language: &'a [u8],
    },
    /// `SSH_MSG_USERAUTH_INFO_REQUEST`: answer with
    /// [`Authenticator::respond_info`] or give up with
    /// [`Authenticator::abandon_info`].
    InfoRequest(InfoRequest<'a>),
    /// One more `SSH_MSG_USERAUTH_INFO_REQUEST` than [`MAX_INFO_ROUNDS`]:
    /// it is not answered and the keyboard-interactive attempt has ended.
    InfoRequestLimit,
    /// A message of the authentication protocol (50 to 79) that arrived
    /// after `SSH_MSG_USERAUTH_SUCCESS`: dropped, as RFC 4252, section 5.3
    /// tells the server to do with ours.
    Ignored,
}

/// The request that awaits its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    None,
    PublicKeyQuery { algorithm: String, blob: Vec<u8> },
    PublicKeySigned,
    Password,
    KeyboardInteractive,
}

impl Pending {
    fn method(&self) -> &'static str {
        match self {
            Self::None => METHOD_NONE,
            Self::PublicKeyQuery { .. } | Self::PublicKeySigned => METHOD_PUBLICKEY,
            Self::Password => METHOD_PASSWORD,
            Self::KeyboardInteractive => METHOD_KEYBOARD_INTERACTIVE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Nothing sent yet.
    Start,
    /// `SSH_MSG_SERVICE_REQUEST` sent.
    ServiceRequested,
    /// No request is outstanding: one may be sent.
    Ready,
    /// A request awaits its answer.
    Outstanding(Pending),
    /// An `SSH_MSG_USERAUTH_INFO_REQUEST` with this many prompts awaits
    /// our response.
    InfoRequested { prompts: usize },
    /// `SSH_MSG_USERAUTH_SUCCESS` received.
    Done,
    /// The server broke the protocol.
    Failed,
}

/// What must be signed for a `publickey` request, and with what: the
/// "need a signature" step. A key in memory signs with
/// [`SignatureRequest::sign_with`]; for a key in an agent the driver sends
/// `SSH_AGENTC_SIGN_REQUEST` with [`key_blob`](Self::key_blob),
/// [`data`](Self::data) and [`agent_flags`](Self::agent_flags). Either
/// answer goes to [`Authenticator::request_publickey`].
#[derive(Clone, PartialEq, Eq)]
pub struct SignatureRequest {
    algorithm: String,
    key_blob: Vec<u8>,
    data: Vec<u8>,
}

impl std::fmt::Debug for SignatureRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The data starts with the session identifier, which is the
        // exchange hash: not for logs. The key is public, but its type and
        // length say what a log needs.
        let key_type = Reader::new(&self.key_blob).string().unwrap_or_default();
        f.debug_struct("SignatureRequest")
            .field("algorithm", &self.algorithm)
            .field("key_type", &String::from_utf8_lossy(key_type))
            .field("key_blob", &format_args!("<{} bytes>", self.key_blob.len()))
            .field("data", &format_args!("<{} bytes>", self.data.len()))
            .finish()
    }
}

impl SignatureRequest {
    /// The signature algorithm: the "public key algorithm name" of the
    /// request, and the name the signature must carry (RFC 8332, section
    /// 3.2).
    pub fn algorithm(&self) -> &str {
        &self.algorithm
    }

    /// The public key blob.
    pub fn key_blob(&self) -> &[u8] {
        &self.key_blob
    }

    /// The bytes to sign (RFC 4252, section 7): the session identifier as
    /// a string, then the request from its message number up to and
    /// including the public key blob.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The `flags` of `SSH_AGENTC_SIGN_REQUEST` for this algorithm.
    pub fn agent_flags(&self) -> u32 {
        crate::agent::signature_flags(&self.algorithm)
    }

    /// Signs with a key held in memory and returns the signature in SSH
    /// wire form. The key must be the one the request names.
    pub fn sign_with(&self, key: &PrivateKey) -> Result<Vec<u8>> {
        if key.public_key().blob() != self.key_blob {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the private key is not the key of the signature request",
            ));
        }
        // A request that names `ssh-rsa` exists only where the
        // authenticator was told to allow SHA-1.
        if self.algorithm == "ssh-rsa" {
            return key.sign_ssh_rsa_sha1(&self.data);
        }
        key.sign(&self.algorithm, &self.data)
    }
}

/// The client side of the `ssh-userauth` service for one connection.
pub struct Authenticator {
    user: String,
    session_id: Vec<u8>,
    confidential: bool,
    state: State,
    methods: Option<MethodList>,
    server_sig_algs: Option<Vec<String>>,
    allow_ssh_rsa_sha1: bool,
    requests: usize,
    banners: usize,
    info_rounds: usize,
}

impl std::fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The session identifier is the exchange hash: not for logs.
        f.debug_struct("Authenticator")
            .field("user", &self.user)
            .field(
                "session_id",
                &format_args!("<{} bytes>", self.session_id.len()),
            )
            .field("confidential", &self.confidential)
            .field("state", &self.state)
            .field("methods", &self.methods)
            .field("server_sig_algs", &self.server_sig_algs)
            .field("allow_ssh_rsa_sha1", &self.allow_ssh_rsa_sha1)
            .field("requests", &self.requests)
            .field("banners", &self.banners)
            .field("info_rounds", &self.info_rounds)
            .finish()
    }
}

/// The key type that a public key algorithm name of a PK_OK belongs to:
/// the three RSA signature algorithms share one (RFC 8332, section 3: the
/// rsa-sha2 algorithms use the key format of ssh-rsa); every other name
/// stands for itself. Names and blobs of a query are public.
fn key_type_of(algorithm: &[u8]) -> &[u8] {
    match algorithm {
        b"rsa-sha2-256" | b"rsa-sha2-512" => b"ssh-rsa",
        other => other,
    }
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

fn unexpected(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidPeerValue, message)
}

impl Authenticator {
    /// A machine for `user`.
    ///
    /// `session_id` is the exchange hash of the connection's **first** key
    /// exchange (RFC 4252, section 1); it stays the same after a
    /// re-exchange. `confidential` says whether the transport encrypts in
    /// both directions; without it no password leaves the client (RFC
    /// 4252, section 8).
    pub fn new(user: &str, session_id: &[u8], confidential: bool) -> Result<Self> {
        if user.len() > MAX_USER_NAME_LEN {
            return Err(invalid("the user name is too long"));
        }
        if session_id.is_empty() || session_id.len() > MAX_SESSION_ID_LEN {
            return Err(invalid("the session identifier has an impossible length"));
        }
        Ok(Self {
            user: user.to_owned(),
            session_id: session_id.to_vec(),
            confidential,
            state: State::Start,
            methods: None,
            server_sig_algs: None,
            allow_ssh_rsa_sha1: false,
            requests: 0,
            banners: 0,
            info_rounds: 0,
        })
    }

    /// The user name of every request.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The methods of the latest `SSH_MSG_USERAUTH_FAILURE`; `None` until
    /// the first one arrived.
    pub fn methods(&self) -> Option<&MethodList> {
        self.methods.as_ref()
    }

    /// Whether the server's latest list contains `method`.
    pub fn allows(&self, method: &str) -> bool {
        self.methods.as_ref().is_some_and(|m| m.contains(method))
    }

    /// Whether a request may be sent now: the service was accepted, no
    /// request is outstanding and authentication has not ended.
    pub fn is_ready(&self) -> bool {
        self.state == State::Ready
    }

    /// Whether `SSH_MSG_USERAUTH_SUCCESS` was received.
    pub fn is_authenticated(&self) -> bool {
        self.state == State::Done
    }

    /// Whether the transport encrypts (as given to [`Authenticator::new`]).
    pub fn is_confidential(&self) -> bool {
        self.confidential
    }

    /// How many `SSH_MSG_USERAUTH_REQUEST` messages were written.
    pub fn requests_sent(&self) -> usize {
        self.requests
    }

    /// Stores the value of the server's `server-sig-algs` extension (RFC
    /// 8308, section 3.1), a name-list. The transport calls this for every
    /// `SSH_MSG_EXT_INFO` that carries it; a later one replaces an earlier
    /// one (OpenSSH PROTOCOL, section 1.11).
    ///
    /// OpenSSH 7.4 accepts `rsa-sha2-256` and `rsa-sha2-512` but does not
    /// list them; a driver that sees `OpenSSH_7.4` in the server's
    /// identification string may add the two names before calling this, as
    /// OpenSSH's own client does.
    pub fn set_server_sig_algs(&mut self, list: &[u8]) -> Result<()> {
        if list.len() > MAX_SIG_ALGS_LEN {
            return Err(malformed("server-sig-algs: the name-list is too long"));
        }
        self.server_sig_algs = Some(name_list(list, "server-sig-algs")?);
        Ok(())
    }

    /// The algorithms of `server-sig-algs`; `None` if the server sent no
    /// such extension (which says nothing about what it accepts).
    pub fn server_sig_algs(&self) -> Option<&[String]> {
        self.server_sig_algs.as_deref()
    }

    /// The signature algorithm for a key of type `key`: see
    /// [`choose_signature_algorithm`].
    pub fn signature_algorithm(
        &self,
        key: crate::keys::KeyAlgorithm,
        disabled: &[String],
    ) -> std::result::Result<&'static str, AlgorithmRefusal> {
        choose_signature_algorithm(key, self.server_sig_algs(), disabled)
    }

    /// Allows or forbids `ssh-rsa` as the algorithm of a `publickey`
    /// request: RSA signatures with **SHA-1** (RFC 4253, section 6.6).
    /// Forbidden at first.
    ///
    /// SHA-1 is weak (chosen-prefix collisions have been computed), RFC
    /// 8332 replaced the algorithm and OpenSSH disabled it in 8.8. Allow
    /// it only for a server that accepts an RSA key in no other way
    /// (OpenSSH before 7.2, some appliances). While forbidden,
    /// [`Self::query_publickey`] and [`Self::signature_request`] refuse
    /// the name with `Unsupported`, so that no path, an agent's included,
    /// sends it.
    pub fn set_allow_ssh_rsa_sha1(&mut self, allow: bool) {
        self.allow_ssh_rsa_sha1 = allow;
    }

    /// Whether `ssh-rsa` (SHA-1) may be used: see
    /// [`Self::set_allow_ssh_rsa_sha1`].
    pub fn allows_ssh_rsa_sha1(&self) -> bool {
        self.allow_ssh_rsa_sha1
    }

    /// The signature algorithms to try for a key of type `key`, the next
    /// one after the server rejected the one before: see
    /// [`signature_algorithm_candidates`]. One name unless `ssh-rsa`
    /// (SHA-1) is allowed.
    pub fn signature_algorithms(
        &self,
        key: crate::keys::KeyAlgorithm,
        disabled: &[String],
    ) -> std::result::Result<Vec<&'static str>, AlgorithmRefusal> {
        signature_algorithm_candidates(
            key,
            self.server_sig_algs(),
            disabled,
            self.allow_ssh_rsa_sha1,
        )
    }

    /// `SSH_MSG_SERVICE_REQUEST` for `ssh-userauth`: the first payload
    /// after the first `SSH_MSG_NEWKEYS`.
    pub fn service_request(&mut self) -> Result<Vec<u8>> {
        if self.state != State::Start {
            return Err(invalid("the service request was already sent"));
        }
        let mut out = Vec::with_capacity(5 + SERVICE_USERAUTH.len());
        out.push(msg::SERVICE_REQUEST);
        wire::put_string(&mut out, SERVICE_USERAUTH.as_bytes())?;
        self.state = State::ServiceRequested;
        Ok(out)
    }

    /// The length of the head of every request: message number, user name,
    /// service name, method name.
    fn head_len(&self, method: &str) -> usize {
        1 + 4 + self.user.len() + 4 + SERVICE_CONNECTION.len() + 4 + method.len()
    }

    /// The head of every request (RFC 4252, section 5).
    fn put_head(&self, out: &mut Vec<u8>, method: &str) -> Result<()> {
        out.push(msg::USERAUTH_REQUEST);
        wire::put_string(out, self.user.as_bytes())?;
        wire::put_string(out, SERVICE_CONNECTION.as_bytes())?;
        wire::put_string(out, method.as_bytes())
    }

    /// Checks that a request of `method` may be sent now.
    fn check_request(&self, method: &str) -> Result<()> {
        match self.state {
            State::Ready => {}
            State::Outstanding(_) | State::InfoRequested { .. } => {
                return Err(invalid(
                    "an authentication request is outstanding; its answer comes first",
                ));
            }
            State::Start | State::ServiceRequested => {
                return Err(invalid("the ssh-userauth service was not accepted yet"));
            }
            State::Done | State::Failed => return Err(invalid("authentication has ended")),
        }
        if self.requests >= MAX_REQUESTS {
            return Err(invalid(
                "too many authentication requests on one connection",
            ));
        }
        if method == METHOD_NONE {
            if self.requests != 0 {
                return Err(invalid("the none request is only sent first"));
            }
        } else if !self.allows(method) {
            // RFC 4252, section 5: there is "little point" in a request the
            // server does not list; we send none.
            return Err(invalid(
                "the server's latest list of methods does not contain this method",
            ));
        }
        Ok(())
    }

    fn sent(&mut self, pending: Pending) {
        self.requests += 1;
        self.state = State::Outstanding(pending);
    }

    /// The `none` request: the first request of a connection, sent to
    /// learn the server's list of methods (RFC 4252, section 5.2).
    pub fn request_none(&mut self) -> Result<Vec<u8>> {
        self.check_request(METHOD_NONE)?;
        let mut out = Vec::with_capacity(self.head_len(METHOD_NONE));
        self.put_head(&mut out, METHOD_NONE)?;
        self.sent(Pending::None);
        Ok(out)
    }

    fn check_key(&self, algorithm: &str, key_blob: &[u8]) -> Result<()> {
        if algorithm.is_empty() || algorithm.len() > MAX_ALGORITHM_NAME_LEN {
            return Err(invalid("the algorithm name has an impossible length"));
        }
        if algorithm == "ssh-rsa" && !self.allow_ssh_rsa_sha1 {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "ssh-rsa signs with SHA-1 (weak), which this client does only with the option allow_ssh_rsa_sha1; use rsa-sha2-256 or rsa-sha2-512",
            ));
        }
        if key_blob.is_empty() || key_blob.len() > MAX_KEY_BLOB_LEN {
            return Err(invalid("the public key blob has an impossible length"));
        }
        Ok(())
    }

    /// The `publickey` request up to and including the key blob.
    fn put_publickey(
        &self,
        out: &mut Vec<u8>,
        signed: bool,
        algorithm: &str,
        key_blob: &[u8],
    ) -> Result<()> {
        self.put_head(out, METHOD_PUBLICKEY)?;
        out.push(u8::from(signed));
        wire::put_string(out, algorithm.as_bytes())?;
        wire::put_string(out, key_blob)
    }

    /// The `publickey` query (RFC 4252, section 7, the request without a
    /// signature): asks whether a signature of this key under `algorithm`
    /// would be accepted. Used for agent keys, so that the agent signs
    /// only for a key the server takes.
    pub fn query_publickey(&mut self, algorithm: &str, key_blob: &[u8]) -> Result<Vec<u8>> {
        self.check_request(METHOD_PUBLICKEY)?;
        self.check_key(algorithm, key_blob)?;
        let len = self.head_len(METHOD_PUBLICKEY) + 1 + 8 + algorithm.len() + key_blob.len();
        let mut out = Vec::with_capacity(len);
        self.put_publickey(&mut out, false, algorithm, key_blob)?;
        self.sent(Pending::PublicKeyQuery {
            algorithm: algorithm.to_owned(),
            blob: key_blob.to_vec(),
        });
        Ok(out)
    }

    /// What to sign for a `publickey` request with this key and algorithm.
    /// Sends nothing and changes nothing.
    pub fn signature_request(&self, algorithm: &str, key_blob: &[u8]) -> Result<SignatureRequest> {
        self.check_key(algorithm, key_blob)?;
        let len = 4
            + self.session_id.len()
            + self.head_len(METHOD_PUBLICKEY)
            + 1
            + 8
            + algorithm.len()
            + key_blob.len();
        let mut data = Vec::with_capacity(len);
        wire::put_string(&mut data, &self.session_id)?;
        self.put_publickey(&mut data, true, algorithm, key_blob)?;
        Ok(SignatureRequest {
            algorithm: algorithm.to_owned(),
            key_blob: key_blob.to_vec(),
            data,
        })
    }

    /// The signed `publickey` request. `signature` is `string algorithm,
    /// string signature` as [`PrivateKey::sign`] and an agent's
    /// `SSH_AGENT_SIGN_RESPONSE` give it. Its algorithm name must be the
    /// request's (RFC 8332, section 3.2: "the client MUST encode the same
    /// algorithm name in the signature"); an agent that ignores the SHA-2
    /// flags returns `ssh-rsa`, and then nothing is sent and the machine
    /// stays ready for the next request.
    pub fn request_publickey(
        &mut self,
        request: &SignatureRequest,
        signature: &[u8],
    ) -> Result<Vec<u8>> {
        self.check_request(METHOD_PUBLICKEY)?;
        if signature.len() > MAX_SIGNATURE_LEN {
            return Err(invalid("the signature is too long"));
        }
        let mut r = Reader::new(signature);
        let name = r.string()?;
        r.string()?;
        finish(&r, "signature")?;
        if name != request.algorithm.as_bytes() {
            return Err(invalid(
                "the signature was made with another algorithm than the request names",
            ));
        }
        // The request is the signed data without the session identifier,
        // which must be this connection's.
        let mut data = Reader::new(&request.data);
        if data.string().ok() != Some(self.session_id.as_slice()) {
            return Err(invalid("the signature request belongs to another session"));
        }
        let body = data.rest();
        let mut out = Vec::with_capacity(body.len() + 4 + signature.len());
        out.extend_from_slice(body);
        wire::put_string(&mut out, signature)?;
        self.sent(Pending::PublicKeySigned);
        Ok(out)
    }

    fn check_confidential(&self) -> Result<()> {
        if self.confidential {
            Ok(())
        } else {
            Err(invalid("the transport is not encrypted"))
        }
    }

    /// The `password` request (RFC 4252, section 8). The boolean is always
    /// FALSE: we never send a password change.
    pub fn request_password(&mut self, password: &[u8]) -> Result<SecretPayload> {
        self.check_request(METHOD_PASSWORD)?;
        self.check_confidential()?;
        if password.len() > MAX_PASSWORD_LEN {
            return Err(invalid("the password is too long"));
        }
        // Exactly sized: the buffer never reallocates, so no copy of the
        // password is left behind in freed memory.
        let len = self.head_len(METHOD_PASSWORD) + 1 + 4 + password.len();
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        self.put_head(&mut out, METHOD_PASSWORD)?;
        out.push(0);
        wire::put_string(&mut out, password)?;
        self.sent(Pending::Password);
        Ok(out)
    }

    /// The `keyboard-interactive` request (RFC 4256, section 3.1), with an
    /// empty language tag and no submethods. It carries no secret.
    pub fn request_keyboard_interactive(&mut self) -> Result<Vec<u8>> {
        self.check_request(METHOD_KEYBOARD_INTERACTIVE)?;
        self.check_confidential()?;
        let mut out = Vec::with_capacity(self.head_len(METHOD_KEYBOARD_INTERACTIVE) + 8);
        self.put_head(&mut out, METHOD_KEYBOARD_INTERACTIVE)?;
        wire::put_string(&mut out, b"")?;
        wire::put_string(&mut out, b"")?;
        self.info_rounds = 0;
        self.sent(Pending::KeyboardInteractive);
        Ok(out)
    }

    /// `SSH_MSG_USERAUTH_INFO_RESPONSE` (RFC 4256, section 3.4) for the
    /// request just received: one response per prompt, in the prompts'
    /// order; an empty response is sent as an empty string.
    pub fn respond_info(&mut self, responses: &[&[u8]]) -> Result<SecretPayload> {
        let State::InfoRequested { prompts } = self.state else {
            return Err(invalid(
                "no SSH_MSG_USERAUTH_INFO_REQUEST awaits a response",
            ));
        };
        self.check_confidential()?;
        if responses.len() != prompts {
            return Err(invalid(
                "the number of responses is not the number of prompts",
            ));
        }
        if responses.iter().any(|r| r.len() > MAX_PASSWORD_LEN) {
            return Err(invalid("a response is too long"));
        }
        let count = u32::try_from(responses.len()).map_err(|_| invalid("too many responses"))?;
        let len = 1 + 4 + responses.iter().map(|r| 4 + r.len()).sum::<usize>();
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        out.push(msg::USERAUTH_INFO_RESPONSE);
        wire::put_u32(&mut out, count);
        for response in responses {
            wire::put_string(&mut out, response)?;
        }
        self.state = State::Outstanding(Pending::KeyboardInteractive);
        Ok(out)
    }

    /// Leaves an `SSH_MSG_USERAUTH_INFO_REQUEST` unanswered: the
    /// keyboard-interactive attempt has ended, and the next request (if
    /// any) aborts it on the server (RFC 4252, section 5.1).
    pub fn abandon_info(&mut self) -> Result<()> {
        if !matches!(self.state, State::InfoRequested { .. }) {
            return Err(invalid(
                "no SSH_MSG_USERAUTH_INFO_REQUEST awaits a response",
            ));
        }
        self.state = State::Ready;
        Ok(())
    }

    /// Consumes one received payload (it starts with the message number).
    ///
    /// An error before [`Event::Success`] ends authentication: every later
    /// call is an error. After it, an error (a message that is not an
    /// authentication message) changes nothing:
    /// [`Self::is_authenticated`] stays true.
    ///
    /// Give it `SSH_MSG_SERVICE_ACCEPT` (6) and every message from 50 to
    /// 79 until [`Event::Success`]; transport messages (`SSH_MSG_EXT_INFO`
    /// included) stay below. Any other number is an error here: RFC 4252,
    /// section 6, about the numbers from 80: "receiving one of them before
    /// authentication is complete is an error".
    pub fn receive<'a>(&mut self, payload: &'a [u8]) -> Result<Event<'a>> {
        if self.state == State::Failed {
            return Err(unexpected(
                "authentication already failed on a protocol error",
            ));
        }
        // A machine that is done stays done: a message that is not ours
        // (the driver handed us one of the connection protocol) is the
        // driver's error to deal with and does not take the login back.
        let done = self.state == State::Done;
        let result = self.dispatch(payload);
        if result.is_err() && !done {
            self.state = State::Failed;
        }
        result
    }

    fn dispatch<'a>(&mut self, payload: &'a [u8]) -> Result<Event<'a>> {
        let mut r = Reader::new(payload);
        let number = r.u8().map_err(|_| malformed("empty message"))?;
        if self.state == State::Done {
            return if (50..=79).contains(&number) {
                Ok(Event::Ignored)
            } else {
                Err(unexpected(format!(
                    "message {number} is not an authentication message"
                )))
            };
        }
        match number {
            msg::SERVICE_ACCEPT => self.on_service_accept(&mut r),
            msg::USERAUTH_FAILURE => self.on_failure(&mut r),
            msg::USERAUTH_SUCCESS => self.on_success(&r),
            msg::USERAUTH_BANNER => self.on_banner(&mut r),
            60 => self.on_method_message(&mut r),
            other => Err(unexpected(format!(
                "message {other} is not allowed during authentication"
            ))),
        }
    }

    fn on_service_accept<'a>(&mut self, r: &mut Reader<'a>) -> Result<Event<'a>> {
        if self.state != State::ServiceRequested {
            return Err(unexpected(
                "SSH_MSG_SERVICE_ACCEPT without a service request",
            ));
        }
        let name = r.string()?;
        finish(r, "SSH_MSG_SERVICE_ACCEPT")?;
        if name != SERVICE_USERAUTH.as_bytes() {
            return Err(unexpected(
                "SSH_MSG_SERVICE_ACCEPT names another service than ssh-userauth",
            ));
        }
        self.state = State::Ready;
        Ok(Event::ServiceAccepted)
    }

    fn on_banner<'a>(&mut self, r: &mut Reader<'a>) -> Result<Event<'a>> {
        // RFC 4252, section 5.4: "at any time after this authentication
        // protocol starts and before authentication is successful".
        if matches!(self.state, State::Start | State::ServiceRequested) {
            return Err(unexpected(
                "SSH_MSG_USERAUTH_BANNER before the service was accepted",
            ));
        }
        if self.banners >= MAX_BANNERS {
            return Err(unexpected("too many SSH_MSG_USERAUTH_BANNER messages"));
        }
        let message = r.string()?;
        let language = r.string()?;
        finish(r, "SSH_MSG_USERAUTH_BANNER")?;
        self.banners += 1;
        Ok(Event::Banner { message, language })
    }

    fn on_success<'a>(&mut self, r: &Reader<'a>) -> Result<Event<'a>> {
        // Only as the answer to a request that is outstanding: a server (or
        // somebody in between) cannot end authentication on its own. A key
        // query without a signature proves nothing and an INFO_REQUEST
        // waits for our response: no success in those states either.
        let outstanding = match &self.state {
            State::Outstanding(Pending::PublicKeyQuery { .. }) => false,
            State::Outstanding(_) => true,
            _ => false,
        };
        if !outstanding {
            return Err(unexpected(
                "SSH_MSG_USERAUTH_SUCCESS that answers no authentication request",
            ));
        }
        finish(r, "SSH_MSG_USERAUTH_SUCCESS")?;
        self.state = State::Done;
        Ok(Event::Success)
    }

    fn on_failure<'a>(&mut self, r: &mut Reader<'a>) -> Result<Event<'a>> {
        if !matches!(
            self.state,
            State::Outstanding(_) | State::InfoRequested { .. }
        ) {
            return Err(unexpected(
                "SSH_MSG_USERAUTH_FAILURE that answers no authentication request",
            ));
        }
        let methods = MethodList::parse(r.string()?)?;
        let partial_success = boolean(r)?;
        finish(r, "SSH_MSG_USERAUTH_FAILURE")?;
        self.methods = Some(methods);
        self.state = State::Ready;
        Ok(Event::Failure { partial_success })
    }

    /// Message 60: its meaning is the outstanding request's (RFC 4252,
    /// section 6: "Different authentication methods reuse the same message
    /// numbers").
    fn on_method_message<'a>(&mut self, r: &mut Reader<'a>) -> Result<Event<'a>> {
        let State::Outstanding(pending) = &self.state else {
            return Err(unexpected("message 60 without an outstanding request"));
        };
        match pending {
            Pending::PublicKeyQuery { algorithm, blob } => {
                let got_algorithm = r.string()?;
                let got_blob = r.string()?;
                finish(r, "SSH_MSG_USERAUTH_PK_OK")?;
                // The blob must be the query's. The name may be another
                // name of the same key type: servers answer an rsa-sha2
                // query with "ssh-rsa", and OpenSSH's client asks only for
                // that much (input_userauth_pk_ok in sshconnect2.c). The
                // answer's name is not kept: the signature is made with
                // the algorithm the caller asked for.
                let same = key_type_of(got_algorithm) == key_type_of(algorithm.as_bytes())
                    && got_blob == blob.as_slice();
                self.state = State::Ready;
                Ok(if same {
                    Event::PublicKeyOk
                } else {
                    Event::PublicKeyOkMismatch
                })
            }
            Pending::Password => {
                let prompt = r.string()?;
                let language = r.string()?;
                finish(r, "SSH_MSG_USERAUTH_PASSWD_CHANGEREQ")?;
                self.state = State::Ready;
                Ok(Event::PasswordChangeRequested { prompt, language })
            }
            Pending::KeyboardInteractive => {
                if self.info_rounds >= MAX_INFO_ROUNDS {
                    self.state = State::Ready;
                    return Ok(Event::InfoRequestLimit);
                }
                let request = InfoRequest::parse(r)?;
                self.info_rounds += 1;
                self.state = State::InfoRequested {
                    prompts: request.prompts.len(),
                };
                Ok(Event::InfoRequest(request))
            }
            Pending::None | Pending::PublicKeySigned => Err(unexpected(format!(
                "message 60 is not defined for the outstanding {} request",
                pending.method()
            ))),
        }
    }
}
