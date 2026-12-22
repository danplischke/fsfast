//! The first phase of a connection, in the caller's task: identification,
//! key exchange, the host key question and user authentication.

use std::future::Future;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use super::agent::{AgentClient, AgentError};
use super::driver::{self, Channel};
use super::error::{ClientError, ClientErrorKind, ClientResult};
use super::{CLOSE_FLUSH_TIMEOUT, Config, now};
use crate::auth::{self, AlgorithmRefusal, Authenticator, InfoRequest, MethodList};
use crate::keys::{PrivateKey, PublicKey};
use crate::transport::{
    DisconnectReason, Event, NegotiatedAlgorithms, Transport, TransportErrorKind,
};

/// Decides whether a host key is the right one for the server: the
/// `known_hosts` logic of the caller.
///
/// The transport has already checked that the server holds the key (its
/// signature on the exchange hash verified); what is asked here is
/// whether this key belongs to the host that was meant.
pub trait HostKeyVerifier: Send {
    /// `key` is the public key blob (K_S), `algorithm` the negotiated
    /// host key algorithm. `Err` rejects the key: the server is told
    /// with `SSH_MSG_DISCONNECT` and [`Client::connect`] fails with
    /// [`ClientErrorKind::HostKeyRejected`] and this reason as its
    /// message.
    fn verify(
        &mut self,
        key: &[u8],
        algorithm: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

impl<F> HostKeyVerifier for F
where
    F: FnMut(&[u8], &str) -> Result<(), String> + Send,
{
    fn verify(
        &mut self,
        key: &[u8],
        algorithm: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(self(key, algorithm))
    }
}

/// Answers the prompts of keyboard-interactive authentication (RFC 4256).
pub trait KeyboardInteractive: Send {
    /// One response per prompt of `request`, in order (none for a
    /// request without prompts), or `None` to leave the request
    /// unanswered, which ends the attempt. The texts of `request` are
    /// the server's raw bytes: filter them before showing them.
    fn respond(&mut self, request: &InfoRequest<'_>) -> Option<Vec<Zeroizing<Vec<u8>>>>;
}

impl<F> KeyboardInteractive for F
where
    F: FnMut(&InfoRequest<'_>) -> Option<Vec<Zeroizing<Vec<u8>>>> + Send,
{
    fn respond(&mut self, request: &InfoRequest<'_>) -> Option<Vec<Zeroizing<Vec<u8>>>> {
        self(request)
    }
}

/// What one authentication attempt led to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthOutcome {
    /// `SSH_MSG_USERAUTH_SUCCESS`: the user is logged in.
    Success,
    /// `SSH_MSG_USERAUTH_FAILURE`. With `partial_success` the server
    /// accepted this method and wants another one as well;
    /// [`Client::methods`] has the new list either way.
    Failure {
        /// The "partial success" flag of the message.
        partial_success: bool,
    },
    /// The key was not offered: no signature algorithm of it may be used.
    NotOffered(AlgorithmRefusal),
    /// The agent did not produce a usable signature (after the server
    /// had said it would accept the key). The text says why.
    AgentFailed(String),
    /// The server answered a password with a request to change it. That
    /// is not done; the attempt is over.
    PasswordChangeRequested {
        /// The server's prompt, raw bytes.
        prompt: Vec<u8>,
    },
    /// The [`KeyboardInteractive`] responder left a request unanswered.
    Abandoned,
    /// The server sent more information requests than
    /// [`auth::MAX_INFO_ROUNDS`]; the last one was not answered.
    TooManyRounds,
}

/// What the banner callback is called with: message and language tag,
/// raw bytes of the server.
type BannerHandler = Box<dyn FnMut(&[u8], &[u8]) + Send>;

/// One step of the first phase.
enum Step {
    HostKey {
        key: Vec<u8>,
        algorithm: &'static str,
    },
    KexDone,
}

/// A message of the authentication protocol, owned.
enum AuthStep {
    ServiceAccepted,
    Success,
    Failure {
        partial_success: bool,
    },
    PublicKeyOk,
    PublicKeyOkMismatch,
    PasswordChange(Vec<u8>),
    /// The responder's answer to an information request.
    Info(Option<Vec<Zeroizing<Vec<u8>>>>),
    InfoLimit,
}

/// A connection in its first phase: the keys are exchanged and the host
/// key accepted; the user is being authenticated. See the
/// [module documentation](super).
pub struct Client<S> {
    stream: S,
    transport: Transport,
    auth: Authenticator,
    config: Config,
    banner: Option<BannerHandler>,
    service_accepted: bool,
    authenticated: bool,
}

impl<S> std::fmt::Debug for Client<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("transport", &self.transport)
            .field("authenticated", &self.authenticated)
            .finish_non_exhaustive()
    }
}

/// The state of [`Client::connect`] before there is a session identifier.
struct Handshake<S> {
    stream: S,
    transport: Transport,
}

/// Writes everything the transport wants sent.
async fn flush<S: AsyncWrite + Unpin>(
    stream: &mut S,
    transport: &mut Transport,
) -> ClientResult<()> {
    let mut wrote = false;
    while !transport.output().is_empty() {
        let n = stream.write(transport.output()).await?;
        if n == 0 {
            return Err(ClientError::connection_closed());
        }
        transport.consume_output(n);
        wrote = true;
    }
    if wrote {
        stream.flush().await?;
    }
    Ok(())
}

/// Tries, for a bounded time, to deliver what is left to send: the
/// `SSH_MSG_DISCONNECT` that tells the server why we leave.
pub(super) async fn flush_last<S: AsyncWrite + Unpin>(stream: &mut S, transport: &mut Transport) {
    let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, async {
        if flush(stream, transport).await.is_ok() {
            let _ = stream.shutdown().await;
        }
    })
    .await;
}

/// After the socket failed with `error`: looks at what the server sent
/// before that. A server that sends `SSH_MSG_DISCONNECT` ("Too many
/// authentication failures") and closes makes our next write fail
/// (EPIPE, ECONNRESET) while its reason is still unread, in the
/// transport's buffer or in the socket's; the reason is what the caller
/// needs. Nothing is written any more. Returns the server's disconnect
/// when there is one, `error` otherwise.
pub(super) async fn last_words<S: AsyncRead + Unpin>(
    stream: &mut S,
    transport: &mut Transport,
    error: ClientError,
) -> ClientError {
    // The server has gone, so what it sent is there or arrives at once;
    // the time is for a socket that says nothing at all.
    let read_on = async {
        loop {
            loop {
                match transport.poll_event(now()) {
                    Ok(None) => break,
                    // The connection is dead: no message matters but the
                    // one that says why.
                    Ok(Some(_)) => {}
                    Err(e) => return Some(e),
                }
            }
            if transport.is_input_paused() || read_more(stream, transport).await.is_err() {
                return None;
            }
        }
    };
    match tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, read_on).await {
        Ok(Some(e)) if e.kind() == TransportErrorKind::Disconnected => e.into(),
        _ => error,
    }
}

/// [`flush`]; when the socket does not take our bytes, the error is the
/// server's reason for leaving if it gave one ([`last_words`]).
async fn flush_or_explain<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    transport: &mut Transport,
) -> ClientResult<()> {
    match flush(stream, transport).await {
        Ok(()) => Ok(()),
        Err(error) => Err(last_words(stream, transport, error).await),
    }
}

/// Reads once from the socket into the transport's buffer.
async fn read_more<S: AsyncRead + Unpin>(
    stream: &mut S,
    transport: &mut Transport,
) -> ClientResult<()> {
    let n = stream.read(transport.recv_buf()).await?;
    if n == 0 {
        return Err(ClientError::connection_closed());
    }
    transport.received(n);
    Ok(())
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Handshake<S> {
    /// The next thing the key exchange needs the caller for.
    async fn next(&mut self) -> ClientResult<Step> {
        loop {
            flush_or_explain(&mut self.stream, &mut self.transport).await?;
            loop {
                match self.transport.poll_event(now()) {
                    Ok(None) => break,
                    Ok(Some(Event::HostKey { key, algorithm })) => {
                        return Ok(Step::HostKey {
                            key: key.to_vec(),
                            algorithm,
                        });
                    }
                    Ok(Some(Event::KexDone)) => return Ok(Step::KexDone),
                    // Lines before the identification string, debug
                    // messages: nothing to do. No payload can come: the
                    // transport delivers none before the keys are in use
                    // and we asked for no service yet.
                    Ok(Some(_)) => {}
                    Err(e) => {
                        flush_last(&mut self.stream, &mut self.transport).await;
                        return Err(e.into());
                    }
                }
            }
            // Above its limit of unsent output the transport leaves the
            // input unprocessed: then it has to be polled again once the
            // output is written, not given more bytes to wait for.
            let input_waits = self.transport.is_input_paused();
            flush_or_explain(&mut self.stream, &mut self.transport).await?;
            if input_waits {
                continue;
            }
            read_more(&mut self.stream, &mut self.transport).await?;
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Client<S> {
    /// Exchanges identification strings and keys with the server on
    /// `stream` and asks `verifier` about its host key. Nothing limits
    /// how long this takes: wrap the call in a timeout.
    pub async fn connect<V: HostKeyVerifier>(
        stream: S,
        config: Config,
        verifier: &mut V,
    ) -> ClientResult<Self> {
        let mut transport_config = config.transport.clone();
        // One switch for both directions. A caller that set the
        // transport's own flag has arranged its host key list itself.
        if config.allow_ssh_rsa_sha1 && !transport_config.allow_ssh_rsa_sha1 {
            transport_config.enable_ssh_rsa_sha1();
        }
        let transport = Transport::new(transport_config, now())?;
        let mut handshake = Handshake { stream, transport };
        while let Step::HostKey { key, algorithm } = handshake.next().await? {
            match verifier.verify(&key, algorithm).await {
                Ok(()) => handshake.transport.accept_host_key()?,
                Err(reason) => {
                    let error = handshake.transport.reject_host_key(&reason);
                    flush_last(&mut handshake.stream, &mut handshake.transport).await;
                    return Err(ClientError::new(ClientErrorKind::HostKeyRejected, reason)
                        .with_reason(
                            error
                                .reason()
                                .unwrap_or(DisconnectReason::HOST_KEY_NOT_VERIFIABLE),
                        ));
                }
            }
        }
        let Handshake { stream, transport } = handshake;
        let session_id = transport.session_id().ok_or_else(|| {
            ClientError::new(
                ClientErrorKind::Crypto,
                "no session identifier after the key exchange",
            )
        })?;
        // Every cipher of the transport encrypts: a password may be sent.
        let mut auth = Authenticator::new(&config.user, session_id, true)?;
        auth.set_allow_ssh_rsa_sha1(config.allow_ssh_rsa_sha1);
        // The server's `server-sig-algs` are not known yet: its
        // SSH_MSG_EXT_INFO follows its SSH_MSG_NEWKEYS (RFC 8308, 2.4),
        // and the handshake stopped at the event of that message. `next`
        // hands the list to `auth` when the transport has it, which is
        // before the first authentication request (the service request's
        // answer comes after it).
        Ok(Self {
            stream,
            transport,
            auth,
            config,
            banner: None,
            service_accepted: false,
            authenticated: false,
        })
    }

    /// Sets what is called with each `SSH_MSG_USERAUTH_BANNER`: the
    /// message and its language tag, **raw bytes of the server** (decode
    /// and filter control characters before showing them).
    pub fn on_banner(&mut self, handler: impl FnMut(&[u8], &[u8]) + Send + 'static) {
        self.banner = Some(Box::new(handler));
    }

    /// The algorithms of the key exchange.
    pub fn negotiated(&self) -> Option<&NegotiatedAlgorithms> {
        self.transport.negotiated()
    }

    /// The server's `server-sig-algs` (RFC 8308), once it has sent them:
    /// OpenSSH does right after the key exchange, so they are known from
    /// the first authentication call on.
    pub fn server_sig_algs(&self) -> Option<&[String]> {
        self.auth.server_sig_algs()
    }

    /// The server's identification string, without CR LF: raw bytes.
    pub fn server_identification(&self) -> &[u8] {
        self.transport.server_identification().unwrap_or_default()
    }

    /// The methods that can continue, from the server's latest
    /// `SSH_MSG_USERAUTH_FAILURE`; `None` before the first.
    pub fn methods(&self) -> Option<&MethodList> {
        self.auth.methods()
    }

    /// Whether the server's latest list of methods names `method`.
    pub fn allows(&self, method: &str) -> bool {
        self.auth.allows(method)
    }

    /// Whether the user is logged in.
    pub fn is_authenticated(&self) -> bool {
        self.authenticated
    }

    /// The signature algorithm a key of this type would be offered with
    /// (see [`auth::choose_signature_algorithm`]).
    pub fn signature_algorithm(
        &self,
        key: crate::keys::KeyAlgorithm,
        disabled: &[String],
    ) -> Result<&'static str, AlgorithmRefusal> {
        self.auth.signature_algorithm(key, disabled)
    }

    /// The signature algorithms a key of this type would be sent with,
    /// in order: one, or with [`Config::allow_ssh_rsa_sha1`] possibly
    /// `ssh-rsa` after or instead of it (see
    /// [`auth::signature_algorithm_candidates`]).
    pub fn signature_algorithms(
        &self,
        key: crate::keys::KeyAlgorithm,
        disabled: &[String],
    ) -> Result<Vec<&'static str>, AlgorithmRefusal> {
        self.auth.signature_algorithms(key, disabled)
    }

    /// Ends the connection with `SSH_MSG_DISCONNECT` (reason "by
    /// application"), as far as the socket takes it.
    pub async fn disconnect(mut self) {
        let _ = self
            .transport
            .disconnect(DisconnectReason::BY_APPLICATION, "");
        flush_last(&mut self.stream, &mut self.transport).await;
    }

    /// Ends the connection because the server broke the protocol.
    async fn protocol_failure(&mut self, message: String) -> ClientError {
        let _ = self
            .transport
            .disconnect(DisconnectReason::PROTOCOL_ERROR, &message);
        flush_last(&mut self.stream, &mut self.transport).await;
        ClientError::protocol(message)
    }

    async fn send(&mut self, payload: &[u8]) -> ClientResult<()> {
        self.transport.send_payload(payload)?;
        flush_or_explain(&mut self.stream, &mut self.transport).await
    }

    /// The next message of the authentication protocol. Banners go to
    /// the callback, an information request to `responder`.
    async fn next(
        &mut self,
        mut responder: Option<&mut dyn KeyboardInteractive>,
    ) -> ClientResult<AuthStep> {
        loop {
            flush_or_explain(&mut self.stream, &mut self.transport).await?;
            loop {
                let event = match self.transport.poll_event(now()) {
                    Ok(None) => break,
                    Ok(Some(event)) => event,
                    Err(e) => {
                        flush_last(&mut self.stream, &mut self.transport).await;
                        return Err(e.into());
                    }
                };
                // What to do once the event's borrow of the transport
                // has ended.
                enum After {
                    Nothing,
                    Step(AuthStep),
                    Unimplemented(u32),
                    /// The server broke the authentication protocol.
                    Fail(String),
                    /// A key exchange during authentication presented
                    /// another host key than the one that was accepted.
                    HostKeyChanged,
                }
                let after = match event {
                    Event::Payload { sequence, payload } => match payload.first() {
                        Some(6 | 50..=127) => match self.auth.receive(payload) {
                            Ok(auth::Event::ServiceAccepted) => {
                                After::Step(AuthStep::ServiceAccepted)
                            }
                            Ok(auth::Event::Banner { message, language }) => {
                                if let Some(banner) = &mut self.banner {
                                    banner(message, language);
                                }
                                After::Nothing
                            }
                            Ok(auth::Event::Success) => After::Step(AuthStep::Success),
                            Ok(auth::Event::Failure { partial_success }) => {
                                After::Step(AuthStep::Failure { partial_success })
                            }
                            Ok(auth::Event::PublicKeyOk) => After::Step(AuthStep::PublicKeyOk),
                            Ok(auth::Event::PublicKeyOkMismatch) => {
                                After::Step(AuthStep::PublicKeyOkMismatch)
                            }
                            Ok(auth::Event::PasswordChangeRequested { prompt, .. }) => {
                                After::Step(AuthStep::PasswordChange(prompt.to_vec()))
                            }
                            Ok(auth::Event::InfoRequest(request)) => {
                                let answer = match &mut responder {
                                    Some(responder) => responder.respond(&request),
                                    None => None,
                                };
                                After::Step(AuthStep::Info(answer))
                            }
                            Ok(auth::Event::InfoRequestLimit) => After::Step(AuthStep::InfoLimit),
                            Ok(auth::Event::Ignored) => After::Nothing,
                            Err(e) => After::Fail(e.message().to_owned()),
                        },
                        _ => After::Unimplemented(sequence),
                    },
                    Event::HostKey { .. } => After::HostKeyChanged,
                    // A key exchange the server started, `EXT_INFO`,
                    // debug messages.
                    _ => After::Nothing,
                };
                // RFC 8308, 2.4: the extension may arrive (again) at any
                // time before authentication succeeds.
                if let Some(list) = self.transport.server_sig_algs()
                    && self
                        .auth
                        .server_sig_algs()
                        .is_none_or(|known| known != list)
                    && let Err(e) = self.auth.set_server_sig_algs(list.join(",").as_bytes())
                {
                    let message = e.message().to_owned();
                    return Err(self.protocol_failure(message).await);
                }
                match after {
                    After::Nothing => {}
                    After::Step(step) => return Ok(step),
                    After::Unimplemented(sequence) => {
                        self.transport.send_unimplemented(sequence)?;
                    }
                    After::HostKeyChanged => {
                        let error = self.transport.reject_host_key(
                            "the host key changed in a key exchange during authentication",
                        );
                        flush_last(&mut self.stream, &mut self.transport).await;
                        return Err(error.into());
                    }
                    After::Fail(message) => return Err(self.protocol_failure(message).await),
                }
            }
            // Above its limit of unsent output the transport leaves the
            // input unprocessed: then it has to be polled again once the
            // output is written, not given more bytes to wait for.
            let input_waits = self.transport.is_input_paused();
            flush_or_explain(&mut self.stream, &mut self.transport).await?;
            if input_waits {
                continue;
            }
            read_more(&mut self.stream, &mut self.transport).await?;
        }
    }

    /// Requests the `ssh-userauth` service before the first attempt.
    async fn ensure_service(&mut self) -> ClientResult<()> {
        if self.service_accepted {
            return Ok(());
        }
        let request = self.auth.service_request()?;
        self.send(&request).await?;
        match self.next(None).await? {
            AuthStep::ServiceAccepted => {
                self.service_accepted = true;
                Ok(())
            }
            _ => Err(self
                .protocol_failure("an authentication message before SSH_MSG_SERVICE_ACCEPT".into())
                .await),
        }
    }

    /// Waits for the server's verdict on the request just sent.
    async fn verdict(
        &mut self,
        responder: Option<&mut dyn KeyboardInteractive>,
    ) -> ClientResult<AuthStep> {
        let step = self.next(responder).await?;
        if matches!(step, AuthStep::Success) {
            // The transport has switched `zlib@openssh.com` on with the
            // message itself.
            self.authenticated = true;
        }
        Ok(step)
    }

    fn outcome(step: AuthStep) -> ClientResult<AuthOutcome> {
        match step {
            AuthStep::Success => Ok(AuthOutcome::Success),
            AuthStep::Failure { partial_success } => Ok(AuthOutcome::Failure { partial_success }),
            // A key query answered with another key: the key is not
            // accepted.
            AuthStep::PublicKeyOkMismatch => Ok(AuthOutcome::Failure {
                partial_success: false,
            }),
            AuthStep::PasswordChange(prompt) => Ok(AuthOutcome::PasswordChangeRequested { prompt }),
            AuthStep::InfoLimit => Ok(AuthOutcome::TooManyRounds),
            AuthStep::ServiceAccepted | AuthStep::PublicKeyOk | AuthStep::Info(_) => Err(
                ClientError::protocol("an authentication message that answers no request"),
            ),
        }
    }

    /// Before the first real attempt: the `none` request that tells which
    /// methods the server offers (the state machine sends a method only
    /// when the server's latest list names it). `Some(Success)` when the
    /// server wants no authentication at all.
    async fn probe(&mut self) -> ClientResult<Option<AuthOutcome>> {
        self.ensure_service().await?;
        if self.auth.methods().is_some() || self.auth.requests_sent() > 0 {
            return Ok(None);
        }
        match self.authenticate_none().await? {
            AuthOutcome::Success => Ok(Some(AuthOutcome::Success)),
            _ => Ok(None),
        }
    }

    /// The `none` method (RFC 4252, section 5.2): succeeds on a server
    /// that wants no authentication, and otherwise tells which methods
    /// it offers ([`Self::methods`]). Only as the first attempt.
    pub async fn authenticate_none(&mut self) -> ClientResult<AuthOutcome> {
        self.ensure_service().await?;
        let request = self.auth.request_none()?;
        self.send(&request).await?;
        let step = self.verdict(None).await?;
        Self::outcome(step)
    }

    /// Public key authentication with a key in memory (RFC 4252, section
    /// 7): the request carries the signature at once. As with every
    /// method here, a first call sends the `none` request before it, and
    /// a method the server's list does not name is
    /// [`ClientErrorKind::Usage`]: check [`Self::allows`]. The signature
    /// algorithm follows the server's `server-sig-algs` and `disabled`
    /// (names of signature algorithms that must not be used).
    ///
    /// With [`Config::allow_ssh_rsa_sha1`] an RSA key that a server
    /// without `server-sig-algs` rejected under `rsa-sha2` is sent once
    /// more, signed as `ssh-rsa`; the outcome is that of the last
    /// request.
    pub async fn authenticate_publickey(
        &mut self,
        key: &PrivateKey,
        disabled: &[String],
    ) -> ClientResult<AuthOutcome> {
        if let Some(done) = self.probe().await? {
            return Ok(done);
        }
        let algorithms = match self.auth.signature_algorithms(key.algorithm(), disabled) {
            Ok(algorithms) => algorithms,
            Err(refusal) => return Ok(AuthOutcome::NotOffered(refusal)),
        };
        let mut outcome = AuthOutcome::Failure {
            partial_success: false,
        };
        for algorithm in algorithms {
            let request = self
                .auth
                .signature_request(algorithm, key.public_key().blob())?;
            let signature = request.sign_with(key)?;
            let payload = self.auth.request_publickey(&request, &signature)?;
            self.send(&payload).await?;
            let step = self.verdict(None).await?;
            outcome = Self::outcome(step)?;
            if !self.retry_with_next_algorithm(&outcome) {
                break;
            }
        }
        Ok(outcome)
    }

    /// Whether a key that was just refused may be sent again under its
    /// next signature algorithm: the server said plainly no and still
    /// takes public keys.
    fn retry_with_next_algorithm(&self, outcome: &AuthOutcome) -> bool {
        matches!(
            outcome,
            AuthOutcome::Failure {
                partial_success: false
            }
        ) && self.auth.allows(auth::METHOD_PUBLICKEY)
    }

    /// Public key authentication with a key held by an agent: the server
    /// is first asked whether it would accept the key (RFC 4252, section
    /// 7: so that the agent, which may ask its user, signs only for a key
    /// that is of use), then the agent signs.
    pub async fn authenticate_agent(
        &mut self,
        agent: &mut AgentClient,
        key: &PublicKey,
        disabled: &[String],
    ) -> ClientResult<AuthOutcome> {
        if let Some(done) = self.probe().await? {
            return Ok(done);
        }
        let algorithms = match self.auth.signature_algorithms(key.algorithm(), disabled) {
            Ok(algorithms) => algorithms,
            Err(refusal) => return Ok(AuthOutcome::NotOffered(refusal)),
        };
        // The first algorithm the server would take; the agent is asked
        // only then. More than one only with `allow_ssh_rsa_sha1`.
        let mut accepted = None;
        let mut refused = AuthOutcome::Failure {
            partial_success: false,
        };
        for algorithm in algorithms {
            let query = self.auth.query_publickey(algorithm, key.blob())?;
            self.send(&query).await?;
            match self.verdict(None).await? {
                AuthStep::PublicKeyOk => {
                    accepted = Some(algorithm);
                    break;
                }
                other => refused = Self::outcome(other)?,
            }
            if !self.retry_with_next_algorithm(&refused) {
                break;
            }
        }
        let Some(algorithm) = accepted else {
            return Ok(refused);
        };
        let request = self.auth.signature_request(algorithm, key.blob())?;
        let signature = match agent
            .sign(key.blob(), request.data(), request.agent_flags())
            .await
        {
            Ok(signature) => signature,
            Err(e) => return Ok(AuthOutcome::AgentFailed(e.to_string())),
        };
        let payload = match self.auth.request_publickey(&request, &signature) {
            Ok(payload) => payload,
            // The agent signed with another algorithm than asked for (an
            // old agent answering `ssh-rsa`) or returned no signature.
            Err(e) => {
                return Ok(AuthOutcome::AgentFailed(
                    AgentError::Unusable(e.message().to_owned()).to_string(),
                ));
            }
        };
        self.send(&payload).await?;
        let step = self.verdict(None).await?;
        Self::outcome(step)
    }

    /// Password authentication (RFC 4252, section 8). The password is
    /// wiped from the request once it is encrypted for the wire.
    pub async fn authenticate_password(&mut self, password: &[u8]) -> ClientResult<AuthOutcome> {
        if let Some(done) = self.probe().await? {
            return Ok(done);
        }
        let request = self.auth.request_password(password)?;
        self.send(&request).await?;
        drop(request);
        let step = self.verdict(None).await?;
        Self::outcome(step)
    }

    /// Keyboard-interactive authentication (RFC 4256): every information
    /// request of the server goes to `responder`.
    pub async fn authenticate_keyboard_interactive(
        &mut self,
        responder: &mut dyn KeyboardInteractive,
    ) -> ClientResult<AuthOutcome> {
        if let Some(done) = self.probe().await? {
            return Ok(done);
        }
        let request = self.auth.request_keyboard_interactive()?;
        self.send(&request).await?;
        loop {
            match self.verdict(Some(&mut *responder)).await? {
                AuthStep::Info(Some(answers)) => {
                    let refs: Vec<&[u8]> = answers.iter().map(|a| a.as_slice()).collect();
                    let response = match self.auth.respond_info(&refs) {
                        Ok(response) => response,
                        Err(e) => {
                            // A wrong number of responses: the request
                            // stays unanswered.
                            self.auth.abandon_info()?;
                            return Err(ClientError::usage(e.message().to_owned()));
                        }
                    };
                    self.send(&response).await?;
                }
                AuthStep::Info(None) => {
                    self.auth.abandon_info()?;
                    return Ok(AuthOutcome::Abandoned);
                }
                other => return Self::outcome(other),
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Client<S> {
    /// Opens the session channel, requests the subsystem `name` and
    /// waits until the server has accepted it; then the channel is ready
    /// for data. The connection is from here on run by a spawned task
    /// (it needs a tokio runtime).
    ///
    /// Fails with [`ClientErrorKind::ChannelOpenRefused`] or
    /// [`ClientErrorKind::SubsystemRefused`] when the server says no; the
    /// connection is closed then.
    pub async fn open_subsystem(self, name: &str) -> ClientResult<Channel> {
        if !self.authenticated {
            return Err(ClientError::usage(
                "the session channel is opened after authentication",
            ));
        }
        driver::start(self.stream, self.transport, self.config, name).await
    }
}
