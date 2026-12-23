//! Targets for what `fsfast-ssh` runs on top of its transport, all of it
//! without I/O: user authentication (`auth::Authenticator`), the
//! connection protocol (`channel::Connection`), the agent protocol's
//! codec (`agent`) and signature verification (`keys::verify`).
//!
//! The first two are state machines: the input is a list of operations,
//! a payload from the server or a call of the driver, and the target keeps
//! a model of what the protocol allows next. The model is written from the
//! modules' documentation, not from their code.

use std::sync::LazyLock;

use fsfast_ssh::agent;
use fsfast_ssh::auth::{self, Authenticator, Event as AuthEvent};
use fsfast_ssh::channel::{self, Connection, Event as ChannelEvent};
use fsfast_ssh::kex::HashAlg;
use fsfast_ssh::keys::verify::{SIGNATURE_ALGORITHMS, key_algorithm_of, verify};
use fsfast_ssh::keys::{PrivateKey, PublicKey};
use fsfast_ssh::wire::{Reader, put_string};
use fsfast_ssh::{Error, ErrorKind};

use crate::alloc::{Budget, check};
use crate::ssh_transport::{Cursor, put_block};

macro_rules! key_file {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../crates/fsfast-ssh/tests/data/keys/",
            $name
        ))
    };
}

fn load(file: &[u8]) -> PrivateKey {
    PrivateKey::from_bytes(file, None).expect("a committed test key")
}

static ED25519: LazyLock<PrivateKey> = LazyLock::new(|| load(key_file!("openssh_ed25519")));
static RSA: LazyLock<PrivateKey> = LazyLock::new(|| load(key_file!("openssh_rsa_2048")));
static ECDSA: LazyLock<PrivateKey> = LazyLock::new(|| load(key_file!("openssh_ecdsa_p256")));

const SESSION_ID: &[u8] = &[0x42; 32];
const USER: &str = "fuzz";

// ---------------------------------------------------------------------
// ssh_auth
// ---------------------------------------------------------------------

/// What the protocol allows next, as the module's documentation has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthModel {
    Start,
    ServiceRequested,
    Ready,
    None,
    Query,
    Signed,
    Password,
    KeyboardInteractive,
    InfoRequested(usize),
    Done,
    Failed,
}

struct Auth {
    machine: Authenticator,
    model: AuthModel,
    confidential: bool,
    requests: usize,
    banners: usize,
    info_rounds: usize,
    /// Algorithm and blob of the key query that is outstanding.
    query: Option<(&'static str, Vec<u8>)>,
}

/// The head of every request: `byte 50, string user, string service,
/// string method`. Returns what follows.
fn request_body<'a>(payload: &'a [u8], method: &str) -> Reader<'a> {
    let mut r = Reader::new(payload);
    assert_eq!(r.u8().ok(), Some(auth::msg::USERAUTH_REQUEST));
    assert_eq!(r.string().ok(), Some(USER.as_bytes()));
    assert_eq!(r.string().ok(), Some(auth::SERVICE_CONNECTION.as_bytes()));
    assert_eq!(r.string().ok(), Some(method.as_bytes()));
    r
}

impl Auth {
    fn new(confidential: bool) -> Self {
        Self {
            machine: Authenticator::new(USER, SESSION_ID, confidential).expect("valid arguments"),
            model: AuthModel::Start,
            confidential,
            requests: 0,
            banners: 0,
            info_rounds: 0,
            query: None,
        }
    }

    /// The outcome of a request method: accepted only when the model is
    /// ready, and refused without a change otherwise.
    fn requested<T>(
        &mut self,
        result: Result<T, Error>,
        method: &str,
        next: AuthModel,
        needs_confidentiality: bool,
    ) -> Option<T> {
        match result {
            Ok(payload) => {
                assert_eq!(
                    self.model,
                    AuthModel::Ready,
                    "a {method} request was written although none may be sent"
                );
                assert!(
                    self.confidential || !needs_confidentiality,
                    "{method} without encryption"
                );
                if method == auth::METHOD_NONE {
                    assert_eq!(self.requests, 0, "a none request that is not the first");
                } else {
                    assert!(
                        self.machine.allows(method),
                        "a {method} request although the server does not offer the method"
                    );
                }
                self.requests += 1;
                self.model = next;
                Some(payload)
            }
            Err(e) => {
                assert!(
                    matches!(
                        e.kind(),
                        ErrorKind::InvalidInput | ErrorKind::Unsupported | ErrorKind::Malformed
                    ),
                    "{method}: {e}"
                );
                None
            }
        }
    }

    fn service_request(&mut self) {
        match self.machine.service_request() {
            Ok(payload) => {
                assert_eq!(self.model, AuthModel::Start);
                let mut expected = vec![auth::msg::SERVICE_REQUEST];
                put_string(&mut expected, b"ssh-userauth").expect("name");
                assert_eq!(payload, expected);
                self.model = AuthModel::ServiceRequested;
            }
            Err(e) => {
                assert_ne!(self.model, AuthModel::Start);
                assert_eq!(e.kind(), ErrorKind::InvalidInput);
            }
        }
    }

    fn request_none(&mut self) {
        let result = self.machine.request_none();
        if let Some(payload) = self.requested(result, "none", AuthModel::None, false) {
            assert!(request_body(&payload, "none").is_empty());
        }
    }

    fn key(selector: u8) -> (&'static PrivateKey, &'static str) {
        match selector % 5 {
            0 => (&ED25519, "ssh-ed25519"),
            1 => (&RSA, "rsa-sha2-512"),
            2 => (&RSA, "rsa-sha2-256"),
            3 => (&ECDSA, "ecdsa-sha2-nistp256"),
            // Never signed with: RSA with SHA-1.
            _ => (&RSA, "ssh-rsa"),
        }
    }

    fn query(&mut self, selector: u8) {
        let (key, algorithm) = Self::key(selector);
        let blob = key.public_key().blob();
        let result = self.machine.query_publickey(algorithm, blob);
        if let Some(payload) = self.requested(result, "publickey", AuthModel::Query, false) {
            assert_ne!(algorithm, "ssh-rsa", "a request with RSA and SHA-1");
            let mut r = request_body(&payload, "publickey");
            assert_eq!(r.u8().ok(), Some(0));
            assert_eq!(r.string().ok(), Some(algorithm.as_bytes()));
            assert_eq!(r.string().ok(), Some(blob));
            assert!(r.is_empty());
            self.query = Some((algorithm, blob.to_vec()));
        }
    }

    /// A signed request. `signature`: what an agent returned, or `None`
    /// for the key's own signature.
    fn signed(&mut self, selector: u8, signature: Option<&[u8]>) {
        let (key, algorithm) = Self::key(selector);
        let blob = key.public_key().blob();
        let request = match self.machine.signature_request(algorithm, blob) {
            Ok(request) => request,
            Err(e) => {
                assert_eq!(algorithm, "ssh-rsa", "{e}");
                assert_eq!(e.kind(), ErrorKind::Unsupported);
                return;
            }
        };
        assert_eq!(request.algorithm(), algorithm);
        assert_eq!(request.key_blob(), blob);
        assert_eq!(request.agent_flags(), agent::signature_flags(algorithm));
        let is_own = signature.is_none();
        let own;
        let signature = match signature {
            Some(signature) => signature,
            None => {
                own = request.sign_with(key).expect("the key signs its request");
                &own
            }
        };
        let result = self.machine.request_publickey(&request, signature);
        if let Some(payload) = self.requested(result, "publickey", AuthModel::Signed, false) {
            // What goes out is the signed request and a signature that
            // names its algorithm; the key's own verifies.
            let mut r = request_body(&payload, "publickey");
            assert_eq!(r.u8().ok(), Some(1));
            assert_eq!(r.string().ok(), Some(algorithm.as_bytes()));
            assert_eq!(r.string().ok(), Some(blob));
            let sent = r.string().expect("the signature");
            assert!(r.is_empty());
            assert_eq!(sent, signature);
            let mut name = Reader::new(sent);
            assert_eq!(name.string().ok(), Some(algorithm.as_bytes()));
            let signed_len = payload.len() - 4 - sent.len();
            let mut data = Vec::new();
            put_string(&mut data, SESSION_ID).expect("session id");
            data.extend_from_slice(&payload[..signed_len]);
            assert_eq!(request.data(), data);
            if is_own {
                verify(key.public_key(), algorithm, &data, sent).expect("our signature verifies");
            }
        }
    }

    fn password(&mut self, password: &[u8]) {
        let result = self.machine.request_password(password);
        if let Some(payload) = self.requested(result, "password", AuthModel::Password, true) {
            let mut r = request_body(&payload, "password");
            assert_eq!(r.u8().ok(), Some(0));
            assert_eq!(r.string().ok(), Some(password));
            assert!(r.is_empty() && password.len() <= auth::MAX_PASSWORD_LEN);
        }
    }

    fn keyboard_interactive(&mut self) {
        let result = self.machine.request_keyboard_interactive();
        let next = AuthModel::KeyboardInteractive;
        if let Some(payload) = self.requested(result, "keyboard-interactive", next, true) {
            let mut r = request_body(&payload, "keyboard-interactive");
            assert_eq!(r.string().ok(), Some(&b""[..]));
            assert_eq!(r.string().ok(), Some(&b""[..]));
            assert!(r.is_empty());
            self.info_rounds = 0;
        }
    }

    fn respond(&mut self, response: &[u8], count_off_by: usize) {
        let prompts = match self.model {
            AuthModel::InfoRequested(prompts) => prompts,
            _ => 0,
        };
        let responses = vec![response; prompts + count_off_by];
        match self.machine.respond_info(&responses) {
            Ok(payload) => {
                assert_eq!(self.model, AuthModel::InfoRequested(responses.len()));
                assert!(self.confidential, "responses without encryption");
                let mut r = Reader::new(&payload);
                assert_eq!(r.u8().ok(), Some(auth::msg::USERAUTH_INFO_RESPONSE));
                assert_eq!(r.u32().ok(), Some(prompts as u32));
                for _ in 0..prompts {
                    assert_eq!(r.string().ok(), Some(response));
                }
                assert!(r.is_empty());
                self.model = AuthModel::KeyboardInteractive;
            }
            Err(e) => assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}"),
        }
    }

    fn abandon(&mut self) {
        match self.machine.abandon_info() {
            Ok(()) => {
                assert!(matches!(self.model, AuthModel::InfoRequested(_)));
                self.model = AuthModel::Ready;
            }
            Err(e) => {
                assert!(!matches!(self.model, AuthModel::InfoRequested(_)));
                assert_eq!(e.kind(), ErrorKind::InvalidInput);
            }
        }
    }

    /// A payload from the server. Invariant: an event only where the
    /// protocol allows it; in particular success only as the answer to a
    /// request that can succeed.
    fn receive(&mut self, payload: &[u8]) {
        let before = self.model;
        let event = match self.machine.receive(payload) {
            Ok(event) => event,
            Err(e) => {
                assert!(
                    matches!(e.kind(), ErrorKind::Malformed | ErrorKind::InvalidPeerValue),
                    "{e}"
                );
                // `Authenticator::receive`: "An error before
                // `Event::Success` ends authentication [...]. After it,
                // an error (a message that is not an authentication
                // message) changes nothing": the login is not taken back.
                if before == AuthModel::Done {
                    assert!(
                        !payload.first().is_some_and(|n| (50..=79).contains(n)),
                        "an authentication message after success is ignored, not an error: {e}"
                    );
                } else {
                    self.model = AuthModel::Failed;
                }
                return;
            }
        };
        assert_ne!(
            before,
            AuthModel::Failed,
            "{event:?} after a protocol error"
        );
        let outstanding = matches!(
            before,
            AuthModel::None
                | AuthModel::Query
                | AuthModel::Signed
                | AuthModel::Password
                | AuthModel::KeyboardInteractive
        );
        match event {
            AuthEvent::ServiceAccepted => {
                assert_eq!(before, AuthModel::ServiceRequested);
                self.model = AuthModel::Ready;
            }
            AuthEvent::Banner { .. } => {
                assert!(
                    !matches!(
                        before,
                        AuthModel::Start | AuthModel::ServiceRequested | AuthModel::Done
                    ),
                    "a banner in {before:?}"
                );
                self.banners += 1;
                assert!(
                    self.banners <= auth::MAX_BANNERS,
                    "more banners than the limit"
                );
            }
            AuthEvent::Success => {
                assert!(
                    outstanding && before != AuthModel::Query,
                    "success in {before:?}: no request that can succeed is outstanding"
                );
                assert_eq!(payload, [auth::msg::USERAUTH_SUCCESS]);
                self.model = AuthModel::Done;
            }
            AuthEvent::Failure { .. } => {
                assert!(
                    outstanding || matches!(before, AuthModel::InfoRequested(_)),
                    "failure in {before:?}"
                );
                let methods = self.machine.methods().expect("the list of the failure");
                assert!(methods.to_string().len() <= auth::MAX_METHOD_LIST_LEN);
                assert!(methods.names().iter().all(|name| !name.is_empty()));
                self.model = AuthModel::Ready;
            }
            AuthEvent::PublicKeyOk | AuthEvent::PublicKeyOkMismatch => {
                assert_eq!(before, AuthModel::Query);
                let (algorithm, blob) = self.query.take().expect("the query");
                let mut expected = vec![auth::msg::USERAUTH_PK_OK];
                put_string(&mut expected, algorithm.as_bytes()).expect("name");
                put_string(&mut expected, &blob).expect("blob");
                assert_eq!(
                    event == AuthEvent::PublicKeyOk,
                    payload == expected,
                    "PK_OK for another key was taken as ours, or ours was not"
                );
                self.model = AuthModel::Ready;
            }
            AuthEvent::PasswordChangeRequested { .. } => {
                assert_eq!(before, AuthModel::Password);
                self.model = AuthModel::Ready;
            }
            AuthEvent::InfoRequest(request) => {
                assert_eq!(before, AuthModel::KeyboardInteractive);
                assert!(request.prompts.len() <= auth::MAX_PROMPTS);
                let _ = request.password_answer();
                self.info_rounds += 1;
                assert!(self.info_rounds <= auth::MAX_INFO_ROUNDS);
                self.model = AuthModel::InfoRequested(request.prompts.len());
            }
            AuthEvent::InfoRequestLimit => {
                assert_eq!(before, AuthModel::KeyboardInteractive);
                assert_eq!(self.info_rounds, auth::MAX_INFO_ROUNDS);
                self.model = AuthModel::Ready;
            }
            AuthEvent::Ignored => assert_eq!(before, AuthModel::Done),
        }
    }

    fn check(&self) {
        assert_eq!(self.machine.is_ready(), self.model == AuthModel::Ready);
        assert_eq!(
            self.machine.is_authenticated(),
            self.model == AuthModel::Done
        );
        assert_eq!(self.machine.requests_sent(), self.requests);
        assert!(
            self.requests <= auth::MAX_REQUESTS,
            "more requests than the limit"
        );
        assert_eq!(self.machine.user(), USER);
        assert_eq!(self.machine.is_confidential(), self.confidential);
    }
}

mod auth_op {
    pub const RECEIVE: u8 = 0;
    pub const SERVICE_REQUEST: u8 = 1;
    pub const NONE: u8 = 2;
    pub const QUERY: u8 = 3;
    pub const SIGNED: u8 = 4;
    pub const PASSWORD: u8 = 5;
    pub const KEYBOARD_INTERACTIVE: u8 = 6;
    pub const RESPOND: u8 = 7;
    pub const ABANDON: u8 = 8;
    pub const SIG_ALGS: u8 = 9;
    pub const AGENT_SIGNED: u8 = 10;
}

const MAX_SESSION_OPS: usize = 512;

fn service_accept() -> Vec<u8> {
    let mut payload = vec![auth::msg::SERVICE_ACCEPT];
    put_string(&mut payload, b"ssh-userauth").expect("name");
    payload
}

fn failure(methods: &str, partial: bool) -> Vec<u8> {
    let mut payload = vec![auth::msg::USERAUTH_FAILURE];
    put_string(&mut payload, methods.as_bytes()).expect("methods");
    payload.push(u8::from(partial));
    payload
}

/// `ssh_auth`: byte 0 bit 0 says whether the transport encrypts; bits 1-3
/// put the machine into a state first (0 nothing sent, 1 service
/// requested, 2 ready, 3 `none` outstanding, 4 a key query, 5 a signed
/// request, 6 a password, 7 keyboard-interactive). Then operations
/// (`auth_op`): a byte whose low four bits name it (the high four choose
/// the key or the miscount), and for those with data a 16-bit length and
/// the bytes: a payload from the server, a password, a response, a
/// `server-sig-algs` value, a signature from an agent.
pub fn ssh_auth(data: &[u8]) {
    check("ssh_auth", data.len(), Budget::DEFAULT, || {
        run_auth(data);
        0
    });
}

/// The body of `ssh_auth`; returns where the model ended.
fn run_auth(data: &[u8]) -> Option<AuthModel> {
    {
        let mut input = Cursor(data);
        let setup = input.u8()?;
        let mut auth = Auth::new(setup & 1 != 0);
        let state = (setup >> 1) & 7;
        if state >= 1 {
            auth.service_request();
        }
        if state >= 2 {
            auth.receive(&service_accept());
        }
        if state >= 3 {
            auth.request_none();
        }
        if state >= 4 {
            auth.receive(&failure("publickey,password,keyboard-interactive", false));
            match state {
                4 => auth.query(0),
                5 => auth.signed(0, None),
                6 => auth.password(b"secret"),
                _ => auth.keyboard_interactive(),
            }
        }
        auth.check();
        for _ in 0..MAX_SESSION_OPS {
            let Some(byte) = input.u8() else {
                break;
            };
            let argument = byte >> 4;
            match byte & 15 {
                auth_op::RECEIVE => auth.receive(input.block()),
                auth_op::SERVICE_REQUEST => auth.service_request(),
                auth_op::NONE => auth.request_none(),
                auth_op::QUERY => auth.query(argument),
                auth_op::SIGNED => auth.signed(argument, None),
                auth_op::PASSWORD => auth.password(input.block()),
                auth_op::KEYBOARD_INTERACTIVE => auth.keyboard_interactive(),
                auth_op::RESPOND => auth.respond(input.block(), usize::from(argument & 1)),
                auth_op::ABANDON => auth.abandon(),
                auth_op::SIG_ALGS => {
                    let list = input.block();
                    match auth.machine.set_server_sig_algs(list) {
                        Ok(()) => {
                            let names = auth.machine.server_sig_algs().expect("just set");
                            assert!(list.len() <= auth::MAX_SIG_ALGS_LEN);
                            assert_eq!(names.join(",").as_bytes(), list);
                        }
                        Err(e) => assert_eq!(e.kind(), ErrorKind::Malformed, "{e}"),
                    }
                    for (key, _) in [0, 1, 3].map(Auth::key) {
                        if let Ok(name) = auth.machine.signature_algorithm(key.algorithm(), &[]) {
                            assert_ne!(name, "ssh-rsa");
                            assert!(key.algorithm().signature_algorithms().contains(&name));
                        }
                    }
                }
                auth_op::AGENT_SIGNED => auth.signed(argument, Some(input.block())),
                _ => {}
            }
            auth.check();
        }
        Some(auth.model)
    }
}

// ---------------------------------------------------------------------
// ssh_channel
// ---------------------------------------------------------------------

struct Channel {
    machine: Connection,
    config: channel::Config,
    opening: bool,
    /// Sender channel, window and maximum packet of the confirmation.
    open: Option<(u32, u32)>,
    /// What the server's window still allows, by our own count.
    send_window: u64,
    /// What we still allow the server, by our own count.
    recv_window: u64,
    eof_sent: bool,
    close_sent: bool,
    closed: bool,
    eof_received: bool,
    subsystem_requested: bool,
    keepalives: u32,
    /// The protocol error that ended the connection: kind and text. Once
    /// set, every call that would send or receive returns this error
    /// (`Connection::receive` stores it; `tests/channel_messages.rs`,
    /// `nothing_is_sent_after_a_protocol_error`).
    failed: Option<(ErrorKind, String)>,
}

impl Channel {
    fn new(config: channel::Config) -> Self {
        let machine = Connection::with(config);
        let config = machine.config();
        assert!(config.max_packet >= 1 && config.max_send_data >= 1);
        assert!(config.initial_window >= config.max_packet);
        Self {
            machine,
            config,
            opening: false,
            open: None,
            send_window: 0,
            recv_window: u64::from(config.initial_window),
            eof_sent: false,
            close_sent: false,
            closed: false,
            eof_received: false,
            subsystem_requested: false,
            keepalives: 0,
            failed: None,
        }
    }

    /// Whether the channel may carry anything of ours.
    fn usable(&self) -> bool {
        self.open.is_some() && !self.close_sent && !self.closed && self.failed.is_none()
    }

    /// After a protocol error every operation returns that error and
    /// nothing else: true when `result` was checked against it, false
    /// when the connection has not failed and the caller's own rules
    /// apply.
    fn after_failure<T: std::fmt::Debug>(&self, result: &Result<T, Error>, what: &str) -> bool {
        let Some((kind, text)) = &self.failed else {
            return false;
        };
        match result {
            Err(e) => assert_eq!(
                (e.kind(), &e.to_string()),
                (*kind, text),
                "{what} after a protocol error: not the stored error"
            ),
            Ok(sent) => panic!("{what} was allowed after a protocol error: {sent:?}"),
        }
        true
    }

    /// A refusal for a reason of the caller's (the wrong state, an
    /// impossible argument) on a connection that has not failed.
    fn refused<T: std::fmt::Debug>(&self, result: Result<T, Error>, what: &str) {
        if self.after_failure(&result, what) {
            return;
        }
        match result {
            Err(e) => assert_eq!(e.kind(), ErrorKind::InvalidInput, "{what}: {e}"),
            Ok(sent) => panic!("{what} was allowed: {sent:?}"),
        }
    }

    fn do_open(&mut self) {
        let fresh = !self.opening && self.open.is_none() && !self.closed;
        let result = self.machine.open();
        if self.after_failure(&result, "SSH_MSG_CHANNEL_OPEN") {
            return;
        }
        match result {
            Ok(payload) => {
                assert!(fresh, "a second SSH_MSG_CHANNEL_OPEN");
                let mut expected = vec![channel::msg::CHANNEL_OPEN];
                put_string(&mut expected, b"session").expect("type");
                expected.extend_from_slice(&channel::LOCAL_CHANNEL.to_be_bytes());
                expected.extend_from_slice(&self.config.initial_window.to_be_bytes());
                expected.extend_from_slice(&self.config.max_packet.to_be_bytes());
                assert_eq!(payload, expected);
                self.opening = true;
            }
            Err(e) => {
                assert!(!fresh, "{e}");
                assert_eq!(e.kind(), ErrorKind::InvalidInput);
            }
        }
    }

    fn subsystem(&mut self, name: &str) {
        let result = self.machine.request_subsystem(name);
        if !self.usable() || self.subsystem_requested {
            return self.refused(result, "a subsystem request");
        }
        let valid = !name.is_empty() && name.len() <= channel::MAX_SUBSYSTEM_NAME_LEN;
        if !valid {
            return self.refused(result, "a subsystem of an impossible name");
        }
        {
            let payload = result.expect("a subsystem request on an open channel");
            let (remote, _) = self.open.expect("open");
            let mut expected = vec![channel::msg::CHANNEL_REQUEST];
            expected.extend_from_slice(&remote.to_be_bytes());
            put_string(&mut expected, b"subsystem").expect("type");
            expected.push(1);
            put_string(&mut expected, name.as_bytes()).expect("name");
            assert_eq!(payload, expected);
            self.subsystem_requested = true;
        }
    }

    fn keepalive(&mut self) {
        let result = self.machine.keepalive();
        if self.after_failure(&result, "a keepalive") {
            return;
        }
        match result {
            Ok(payload) => {
                assert_eq!(payload.first(), Some(&channel::msg::GLOBAL_REQUEST));
                self.keepalives += 1;
                assert!(self.keepalives <= channel::MAX_PENDING_KEEPALIVES);
            }
            Err(e) => {
                assert_eq!(self.keepalives, channel::MAX_PENDING_KEEPALIVES, "{e}");
                assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
            }
        }
    }

    /// Invariant: we never send more than the server's window, its
    /// maximum packet size, or our own limit; and nothing after our EOF
    /// or close.
    fn sent_data(&mut self, header: [u8; channel::DATA_HEADER_LEN], len: usize) {
        let (remote, max_packet) = self.open.expect("data on a channel that is not open");
        assert!(self.usable() && !self.eof_sent, "data after EOF or close");
        assert!(len >= 1);
        assert!(
            len as u64 <= self.send_window,
            "{len} bytes of data; the server's window is {}",
            self.send_window
        );
        assert!(
            len as u64 <= u64::from(max_packet),
            "data beyond the maximum packet size"
        );
        assert!(len as u64 <= u64::from(self.config.max_send_data));
        let mut expected = vec![channel::msg::CHANNEL_DATA];
        expected.extend_from_slice(&remote.to_be_bytes());
        expected.extend_from_slice(&(len as u32).to_be_bytes());
        assert_eq!(header.as_slice(), expected);
        self.send_window -= len as u64;
    }

    fn send(&mut self, data: &[u8]) {
        let mut rest = data;
        let mut packets = 0;
        while let Some((header, now, later)) = self.machine.next_data(rest) {
            assert_eq!(now.len() + later.len(), rest.len());
            assert!(rest.starts_with(now));
            self.sent_data(header, now.len());
            rest = later;
            packets += 1;
            assert!(packets <= data.len(), "next_data does not come to an end");
        }
        if !rest.is_empty() {
            assert_eq!(self.machine.sendable(), 0);
        }
        if self.failed.is_some() {
            assert_eq!(packets, 0, "data after a protocol error");
        }
    }

    fn header(&mut self, len: usize) {
        let sendable = self.machine.sendable();
        let result = self.machine.data_header(len);
        if self.after_failure(&result, "a data header") {
            return;
        }
        match result {
            Ok(header) => {
                assert!(len <= sendable);
                self.sent_data(header, len);
            }
            Err(e) => {
                assert!(len == 0 || len > sendable, "{e}");
                assert_eq!(e.kind(), ErrorKind::InvalidInput);
            }
        }
    }

    fn eof(&mut self) {
        let result = self.machine.eof();
        if !self.usable() || self.eof_sent {
            return self.refused(result, "EOF");
        }
        let (remote, _) = self.open.expect("open");
        let mut expected = vec![channel::msg::CHANNEL_EOF];
        expected.extend_from_slice(&remote.to_be_bytes());
        assert_eq!(result.expect("EOF on an open channel").as_slice(), expected);
        self.eof_sent = true;
    }

    fn close(&mut self) {
        let result = self.machine.close();
        if !self.usable() {
            return self.refused(result, "close");
        }
        let (remote, _) = self.open.expect("open");
        let mut expected = vec![channel::msg::CHANNEL_CLOSE];
        expected.extend_from_slice(&remote.to_be_bytes());
        assert_eq!(
            result.expect("close on an open channel").as_slice(),
            expected
        );
        self.close_sent = true;
    }

    /// Invariant: the window we advertise is counted exactly: it never
    /// goes below zero (data beyond it is an error, not an event), never
    /// above the initial window, and is given back once half is used.
    fn received_data(&mut self, len: usize, reply: Option<&[u8]>) {
        assert!(self.usable(), "data on a channel that is not open");
        assert!(!self.eof_received, "data after the server's EOF");
        assert!(
            len as u64 <= u64::from(self.config.max_packet),
            "data longer than the maximum packet size we advertised"
        );
        assert!(
            len as u64 <= self.recv_window,
            "{len} bytes of data were accepted; the window was {}",
            self.recv_window
        );
        self.recv_window -= len as u64;
        let initial = u64::from(self.config.initial_window);
        match reply {
            Some(reply) => {
                let (remote, _) = self.open.expect("open");
                let mut r = Reader::new(reply);
                assert_eq!(r.u8().ok(), Some(channel::msg::CHANNEL_WINDOW_ADJUST));
                assert_eq!(r.u32().ok(), Some(remote));
                let add = u64::from(r.u32().expect("bytes to add"));
                assert!(r.is_empty() && add > 0);
                assert!(
                    self.recv_window <= initial / 2,
                    "an adjust before half was used"
                );
                self.recv_window += add;
                assert_eq!(self.recv_window, initial, "the window was not restored");
            }
            None => assert!(
                self.recv_window > initial / 2,
                "half of the window is used and no adjust was sent"
            ),
        }
    }

    fn receive(&mut self, payload: &[u8]) {
        let result = self.machine.receive(payload);
        if self.after_failure(&result, "a received message") {
            return;
        }
        let received = match result {
            Ok(received) => received,
            Err(e) => {
                assert!(
                    matches!(e.kind(), ErrorKind::Malformed | ErrorKind::InvalidPeerValue),
                    "{e}"
                );
                self.failed = Some((e.kind(), e.to_string()));
                return;
            }
        };
        let reply = received.reply.as_ref().map(channel::Reply::as_bytes);
        if let Some(reply) = reply {
            assert!(!reply.is_empty() && reply.len() <= 63);
        }
        let number = payload[0];
        match received.event {
            ChannelEvent::OpenConfirmed {
                send_window,
                max_packet,
            } => {
                assert!(self.opening && self.open.is_none() && reply.is_none());
                // The fields, read here from the payload itself.
                let mut r = Reader::new(&payload[1..]);
                assert_eq!(r.u32().ok(), Some(channel::LOCAL_CHANNEL));
                let remote = r.u32().expect("sender channel");
                assert_eq!(r.u32().ok(), Some(send_window));
                assert_eq!(r.u32().ok(), Some(max_packet));
                assert!(max_packet > 0);
                self.opening = false;
                self.open = Some((remote, max_packet));
                self.send_window = u64::from(send_window);
            }
            ChannelEvent::OpenFailed { .. } => {
                assert!(self.opening && reply.is_none());
                self.opening = false;
                self.closed = true;
            }
            ChannelEvent::SubsystemAccepted | ChannelEvent::SubsystemRefused => {
                assert!(self.usable() && self.subsystem_requested && reply.is_none());
            }
            ChannelEvent::Data(data) => {
                assert_eq!(number, channel::msg::CHANNEL_DATA);
                assert_eq!(payload.get(channel::DATA_HEADER_LEN..), Some(data));
                self.received_data(data.len(), reply);
            }
            ChannelEvent::ExtendedData { data, .. } => {
                assert!(payload.ends_with(data));
                self.received_data(data.len(), reply);
            }
            ChannelEvent::WindowAdjusted => {
                assert!(self.usable() && reply.is_none());
                let add = Reader::new(&payload[5..]).u32().expect("bytes to add");
                self.send_window += u64::from(add);
                // RFC 4254, 5.2: never above 2^32 - 1.
                assert!(
                    self.send_window <= u64::from(u32::MAX),
                    "the window overflowed"
                );
            }
            ChannelEvent::Eof => {
                assert!(self.usable() && !self.eof_received && reply.is_none());
                self.eof_received = true;
            }
            ChannelEvent::Closed => {
                assert!(self.open.is_some() && !self.closed);
                // Our close answers theirs exactly once.
                assert_eq!(reply.is_some(), !self.close_sent);
                if let Some(reply) = reply {
                    assert_eq!(reply.first(), Some(&channel::msg::CHANNEL_CLOSE));
                }
                self.close_sent = true;
                self.closed = true;
            }
            ChannelEvent::ExitStatus(_)
            | ChannelEvent::ExitSignal { .. }
            | ChannelEvent::Eow
            | ChannelEvent::ChannelRequest { .. } => {
                assert!(self.usable());
                if let Some(reply) = reply {
                    assert_eq!(reply.first(), Some(&channel::msg::CHANNEL_FAILURE));
                }
            }
            ChannelEvent::GlobalRequest { want_reply, .. } => {
                assert_eq!(
                    reply,
                    want_reply.then_some(&[channel::msg::REQUEST_FAILURE][..])
                );
            }
            ChannelEvent::KeepaliveReply => {
                assert!(
                    self.keepalives > 0,
                    "a keepalive reply although none is pending"
                );
                self.keepalives -= 1;
            }
            ChannelEvent::OpenRefused { .. } => {
                let reply = reply.expect("an open is answered");
                assert_eq!(reply.first(), Some(&channel::msg::CHANNEL_OPEN_FAILURE));
                // The failure names the server's channel.
                let mut r = Reader::new(&payload[1..]);
                r.string().expect("channel type");
                assert_eq!(reply.get(1..5), r.take(4).ok());
            }
            ChannelEvent::Ignored => {
                assert!(self.close_sent && !self.closed && reply.is_none());
            }
            ChannelEvent::Unimplemented(n) => {
                assert!(n == number && matches!(n, 83..=89 | 101..=127) && reply.is_none());
            }
        }
    }

    fn check(&self) {
        assert_eq!(self.machine.is_open(), self.usable());
        assert_eq!(self.machine.is_closed(), self.closed);
        assert_eq!(u64::from(self.machine.recv_window()), self.recv_window);
        assert!(self.machine.recv_window() <= self.config.initial_window);
        assert_eq!(self.machine.pending_keepalives(), self.keepalives);
        if let Some((remote, max_packet)) = self.open {
            assert_eq!(u64::from(self.machine.send_window()), self.send_window);
            assert_eq!(self.machine.remote_channel(), remote);
            assert_eq!(self.machine.remote_max_packet(), max_packet);
        }
        // `Connection::sendable`: "the smallest of the server's window,
        // the server's maximum packet size and our own limit; 0 when the
        // channel is not open, after our EOF".
        let sendable = self.machine.sendable() as u64;
        let expected = match self.open {
            Some((_, max_packet)) if self.usable() && !self.eof_sent => self
                .send_window
                .min(u64::from(max_packet))
                .min(u64::from(self.config.max_send_data)),
            _ => 0,
        };
        assert_eq!(sendable, expected);
    }
}

mod channel_op {
    pub const RECEIVE: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const SUBSYSTEM: u8 = 2;
    pub const KEEPALIVE: u8 = 3;
    pub const SEND: u8 = 4;
    pub const HEADER: u8 = 5;
    pub const EOF: u8 = 6;
    pub const CLOSE: u8 = 7;
    /// Data of the size in the block's first three bytes, without
    /// spending input on it.
    pub const RECEIVE_DATA: u8 = 8;
}

const WINDOWS: [u32; 8] = [
    0,
    1,
    100,
    4096,
    65_535,
    1 << 20,
    channel::INITIAL_WINDOW,
    u32::MAX,
];
const PACKETS: [u32; 4] = [channel::MAX_PACKET, 1, 64, 32_768];
const SEND_LIMITS: [u32; 4] = [65_535, 1, 9, 32_768];

/// `ssh_channel`: byte 0 chooses the sizes (bits 0-2 our window, 3-4 our
/// maximum packet, 5-6 our limit per data packet). Then operations
/// (`channel_op`): a byte whose low four bits name it, and for those with
/// data a 16-bit length and the bytes: a payload from the server, a
/// subsystem name, data to send.
pub fn ssh_channel(data: &[u8]) {
    check("ssh_channel", data.len(), Budget::DEFAULT, || {
        run_channel(data);
        0
    });
}

/// The body of `ssh_channel`; returns the model as it ended.
fn run_channel(data: &[u8]) -> Option<Channel> {
    {
        let mut input = Cursor(data);
        let sizes = input.u8()?;
        let mut channel = Channel::new(channel::Config {
            initial_window: WINDOWS[usize::from(sizes & 7)],
            max_packet: PACKETS[usize::from((sizes >> 3) & 3)],
            max_send_data: SEND_LIMITS[usize::from((sizes >> 5) & 3)],
        });
        channel.check();
        // One buffer for the data of `RECEIVE_DATA`, so that megabytes of
        // window can be used up by a short input.
        let mut scratch = Vec::new();
        for _ in 0..MAX_SESSION_OPS {
            let Some(byte) = input.u8() else {
                break;
            };
            match byte & 15 {
                channel_op::RECEIVE => channel.receive(input.block()),
                channel_op::OPEN => channel.do_open(),
                channel_op::SUBSYSTEM => {
                    let name = input.block();
                    channel.subsystem(if name.is_empty() {
                        "sftp"
                    } else {
                        std::str::from_utf8(name).unwrap_or("sftp")
                    });
                }
                channel_op::KEEPALIVE => channel.keepalive(),
                channel_op::SEND => channel.send(input.block()),
                channel_op::HEADER => {
                    let len = input.block();
                    let len = len
                        .iter()
                        .fold(0usize, |n, b| (n << 8 | usize::from(*b)) & 0xff_ffff);
                    channel.header(len);
                }
                channel_op::EOF => channel.eof(),
                channel_op::CLOSE => channel.close(),
                channel_op::RECEIVE_DATA => {
                    let len = input.block();
                    let len = len
                        .iter()
                        .fold(0usize, |n, b| (n << 8 | usize::from(*b)) & 0x1_ffff);
                    scratch.clear();
                    scratch.push(channel::msg::CHANNEL_DATA);
                    scratch.extend_from_slice(&channel::LOCAL_CHANNEL.to_be_bytes());
                    scratch.extend_from_slice(&(len as u32).to_be_bytes());
                    scratch.resize(channel::DATA_HEADER_LEN + len, 0x64);
                    channel.receive(&scratch);
                }
                _ => {}
            }
            channel.check();
        }
        Some(channel)
    }
}

// ---------------------------------------------------------------------
// ssh_agent
// ---------------------------------------------------------------------

/// `ssh_agent`: byte 0 even: the rest is what an agent writes, replies
/// one after the other, each with its length; they are read as the driver
/// reads them. Byte 0 odd: a signature request is built from the rest
/// (flags from byte 1, a 16-bit length and the key blob, then the data).
pub fn ssh_agent(data: &[u8]) {
    check("ssh_agent", data.len(), Budget::DEFAULT, || {
        let Some((&selector, mut rest)) = data.split_first() else {
            return 0;
        };
        if selector & 1 == 1 {
            agent_request(rest);
            return 0;
        }
        // A machine that waits for a signature of the Ed25519 key, as the
        // driver has when it asks an agent.
        let mut auth = Auth::new(true);
        auth.service_request();
        auth.receive(&service_accept());
        auth.request_none();
        auth.receive(&failure("publickey", false));
        let mut replies = 0;
        while let Some((header, after)) = rest.split_first_chunk::<4>() {
            let len = match agent::reply_len(*header) {
                Ok(len) => len,
                Err(e) => {
                    assert_eq!(e.kind(), ErrorKind::Malformed);
                    let len = u32::from_be_bytes(*header) as usize;
                    assert!(len == 0 || len > agent::MAX_REPLY_LEN, "{e}");
                    break;
                }
            };
            // Invariant: a length is accepted only within the limit.
            assert!((1..=agent::MAX_REPLY_LEN).contains(&len));
            let Some((body, after)) = after.split_at_checked(len) else {
                break;
            };
            rest = after;
            replies += 1;
            agent_reply(body, &mut auth);
        }
        assert!(replies <= data.len() / 5);
        0
    });
}

fn agent_reply(body: &[u8], auth: &mut Auth) {
    let reply = match agent::Reply::parse(body) {
        Ok(reply) => reply,
        Err(e) => {
            assert_eq!(e.kind(), ErrorKind::Malformed, "{e}");
            assert!(matches!(
                body.first(),
                Some(&agent::msg::IDENTITIES_ANSWER | &agent::msg::SIGN_RESPONSE)
            ));
            return;
        }
    };
    let number = body[0];
    match &reply {
        agent::Reply::Failure => assert_eq!(number, agent::msg::FAILURE),
        agent::Reply::Unexpected(n) => {
            assert_eq!(*n, number);
            assert!(!matches!(
                number,
                agent::msg::FAILURE | agent::msg::IDENTITIES_ANSWER | agent::msg::SIGN_RESPONSE
            ));
        }
        agent::Reply::Signature(signature) => {
            assert_eq!(number, agent::msg::SIGN_RESPONSE);
            let mut expected = vec![number];
            put_string(&mut expected, signature).expect("signature");
            assert!(body.starts_with(&expected));
            // What the driver does with it.
            auth.signed(0, Some(signature));
            auth.check();
            if auth.model == AuthModel::Signed {
                auth.receive(&failure("publickey", false));
            }
        }
        agent::Reply::Identities(identities) => {
            assert_eq!(number, agent::msg::IDENTITIES_ANSWER);
            let count = identities.len();
            // Invariant: no more keys than the limit and than the reply
            // can hold.
            assert!(count <= agent::MAX_IDENTITIES && count <= body.len() / 8);
            let mut expected = vec![number];
            expected.extend_from_slice(&(count as u32).to_be_bytes());
            let mut listed = 0;
            for identity in identities.clone() {
                listed += 1;
                put_string(&mut expected, identity.key_blob).expect("blob");
                put_string(&mut expected, identity.comment).expect("comment");
                // A blob that is no key of ours is an identity to skip.
                if let Ok(key) = PublicKey::from_blob(identity.key_blob) {
                    assert_eq!(key.blob(), identity.key_blob);
                }
            }
            assert_eq!(listed, count, "the iterator ended early");
            assert!(
                body.starts_with(&expected),
                "the identities are not the reply's"
            );
        }
    }
    let _ = reply.clone().into_identities();
    let _ = reply.into_signature();
}

fn agent_request(rest: &[u8]) {
    let mut input = Cursor(rest);
    let Some(flags) = input.u8() else {
        return;
    };
    let flags = match flags & 7 {
        0 => 0,
        1 => agent::RSA_SHA2_256,
        2 => agent::RSA_SHA2_512,
        3 => agent::RSA_SHA2_256 | agent::RSA_SHA2_512,
        other => u32::from(other) << 4 | 1,
    };
    let blob = input.block();
    let data = input.0;
    for name in SIGNATURE_ALGORITHMS {
        assert!(matches!(agent::signature_flags(name), 0 | 2 | 4));
    }
    assert_eq!(
        agent::request_identities(),
        [0, 0, 0, 1, agent::msg::REQUEST_IDENTITIES]
    );
    match agent::sign_request(blob, data, flags) {
        Ok(request) => {
            assert!(matches!(flags, 0 | 2 | 4));
            assert!(
                blob.len() <= agent::MAX_KEY_BLOB_LEN && data.len() <= agent::MAX_SIGN_DATA_LEN
            );
            let mut r = Reader::new(&request);
            assert_eq!(r.u32().ok().map(|n| n as usize), Some(request.len() - 4));
            assert_eq!(r.u8().ok(), Some(agent::msg::SIGN_REQUEST));
            assert_eq!(r.string().ok(), Some(blob));
            assert_eq!(r.string().ok(), Some(data));
            assert_eq!(r.u32().ok(), Some(flags));
            assert!(r.is_empty());
        }
        Err(e) => {
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
            assert!(
                !matches!(flags, 0 | 2 | 4)
                    || blob.len() > agent::MAX_KEY_BLOB_LEN
                    || data.len() > agent::MAX_SIGN_DATA_LEN
            );
        }
    }
}

// ---------------------------------------------------------------------
// ssh_verify
// ---------------------------------------------------------------------

/// `ssh_verify`: byte 0 names the algorithm (0-6: `SIGNATURE_ALGORITHMS`;
/// more: the next block is the name), then three blocks (16-bit length
/// and bytes): the public key blob, the signature, the signed data.
///
/// Invariants: no panic; a signature that verifies stops verifying when
/// one bit of it, one bit of the data or the algorithm changes (the
/// corpus holds valid signatures, so the fuzzer mutates those).
pub fn ssh_verify(data: &[u8]) {
    check("ssh_verify", data.len(), Budget::DEFAULT, || {
        let mut input = Cursor(data);
        let Some(selector) = input.u8() else {
            return 0;
        };
        let name;
        let algorithm = match SIGNATURE_ALGORITHMS.get(usize::from(selector)) {
            Some(algorithm) => *algorithm,
            None => {
                name = String::from_utf8_lossy(input.block()).into_owned();
                &name
            }
        };
        let blob = input.block();
        let signature = input.block();
        let message = input.block();
        let key = match PublicKey::from_blob(blob) {
            Ok(key) => key,
            Err(_) => return 0,
        };
        match verify(&key, algorithm, message, signature) {
            Ok(()) => {}
            Err(e) => {
                assert!(
                    matches!(
                        e.kind(),
                        ErrorKind::Malformed | ErrorKind::Unsupported | ErrorKind::Crypto
                    ),
                    "{e}"
                );
                if key_algorithm_of(algorithm).is_none() {
                    assert_eq!(e.kind(), ErrorKind::Unsupported);
                }
                return 0;
            }
        }
        // It verified: the algorithm is the key's, and the signature
        // names it.
        assert_eq!(key_algorithm_of(algorithm), Some(key.algorithm()));
        let mut r = Reader::new(signature);
        assert_eq!(r.string().ok(), Some(algorithm.as_bytes()));
        r.string().expect("the signature blob");
        assert!(r.is_empty(), "bytes after the signature were accepted");

        // Positions spread over the signature from a hash of the input,
        // and its first and last bit.
        let mut state = data.iter().fold(0x811c_9dc5u32, |h, b| {
            (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
        });
        let bits = signature.len() * 8;
        let mut positions = vec![0, bits - 1];
        for _ in 0..4 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            positions.push(state as usize % bits);
        }
        for bit in positions {
            let mut mutated = signature.to_vec();
            mutated[bit / 8] ^= 1 << (bit % 8);
            assert!(
                verify(&key, algorithm, message, &mutated).is_err(),
                "{algorithm}: the signature verifies with bit {bit} flipped"
            );
        }
        let mut other = message.to_vec();
        match other.len() {
            0 => other.push(0),
            len => other[state as usize % len] ^= 1 << (state >> 29),
        }
        assert!(
            verify(&key, algorithm, &other, signature).is_err(),
            "{algorithm}: the signature verifies for other data"
        );
        other = message.to_vec();
        other.push(0);
        assert!(verify(&key, algorithm, &other, signature).is_err());
        for name in SIGNATURE_ALGORITHMS {
            if name != algorithm {
                assert!(
                    verify(&key, name, message, signature).is_err(),
                    "a {algorithm} signature verifies as {name}"
                );
            }
        }
        0
    });
}

// ---------------------------------------------------------------------
// Seeds
// ---------------------------------------------------------------------

/// The signature and the signed data of `<key>.sshsig`
/// (`crates/fsfast-ssh/tests/data/keys/README.md`): what `ssh-keygen -Y
/// sign -n fsfast-test message.txt` made, an implementation that is not
/// ours.
fn sshsig(file: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut r = Reader::new(file.strip_prefix(b"SSHSIG").expect("the magic"));
    assert_eq!(r.u32().ok(), Some(1));
    let public_key = r.string().expect("public key").to_vec();
    let namespace = r.string().expect("namespace");
    let reserved = r.string().expect("reserved");
    let hash_name = r.string().expect("hash");
    let signature = r.string().expect("signature").to_vec();
    let hash = match hash_name {
        b"sha256" => HashAlg::Sha256,
        b"sha512" => HashAlg::Sha512,
        other => panic!("hash {other:?}"),
    };
    let mut hasher = hash.hasher();
    hasher.update(key_file!("message.txt"));
    let digest = hasher.finish();
    // PROTOCOL.sshsig: the signed data.
    let mut signed = b"SSHSIG".to_vec();
    put_string(&mut signed, namespace).expect("namespace");
    put_string(&mut signed, reserved).expect("reserved");
    put_string(&mut signed, hash_name).expect("hash");
    put_string(&mut signed, digest.as_bytes()).expect("digest");
    (public_key, signature, signed)
}

fn verify_seed(algorithm: &str, blob: &[u8], signature: &[u8], message: &[u8]) -> Vec<u8> {
    let index = SIGNATURE_ALGORITHMS
        .iter()
        .position(|name| *name == algorithm)
        .expect("a known algorithm");
    let mut out = vec![index as u8];
    put_block(&mut out, blob);
    put_block(&mut out, signature);
    put_block(&mut out, message);
    out
}

fn op(out: &mut Vec<u8>, op: u8, argument: u8, block: Option<&[u8]>) {
    out.push(op | argument << 4);
    if let Some(block) = block {
        put_block(out, block);
    }
}

/// Seeds of the four targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();

    // ssh_verify: valid signatures of ssh-keygen and of openssl for each
    // key type (the target checks that mutations of them fail).
    for file in [
        &key_file!("openssh_ed25519.sshsig")[..],
        key_file!("openssh_ecdsa_p256.sshsig"),
        key_file!("openssh_ecdsa_p384.sshsig"),
        key_file!("openssh_ecdsa_p521.sshsig"),
        key_file!("openssh_rsa_2048.sshsig"),
    ] {
        let (blob, signature, signed) = sshsig(file);
        let mut r = Reader::new(&signature);
        let algorithm = std::str::from_utf8(r.string().expect("name")).expect("ASCII");
        let seed = verify_seed(algorithm, &blob, &signature, &signed);
        // The seed is what it claims to be.
        let key = PublicKey::from_blob(&blob).expect("the key of the signature file");
        verify(&key, algorithm, &signed, &signature).expect("ssh-keygen's signature verifies");
        out.push(("ssh_verify", seed));
    }
    let message = key_file!("message.txt");
    let pem_rsa = load(key_file!("pem_rsa_2048"));
    for (algorithm, bare) in [
        (
            "rsa-sha2-256",
            &key_file!("pem_rsa_2048.rsa-sha2-256.sig")[..],
        ),
        ("rsa-sha2-512", key_file!("pem_rsa_2048.rsa-sha2-512.sig")),
    ] {
        let mut signature = Vec::new();
        put_string(&mut signature, algorithm.as_bytes()).expect("name");
        put_string(&mut signature, bare).expect("blob");
        let blob = pem_rsa.public_key().blob();
        verify(pem_rsa.public_key(), algorithm, message, &signature).expect("openssl's signature");
        out.push((
            "ssh_verify",
            verify_seed(algorithm, blob, &signature, message),
        ));
    }
    // An algorithm by name, and a key without a signature.
    let mut named = vec![0xff];
    put_block(&mut named, b"ssh-dss");
    put_block(&mut named, ED25519.public_key().blob());
    put_block(&mut named, b"");
    out.push(("ssh_verify", named));

    // ssh_auth: [setup], operations.
    let key = ED25519.public_key();
    let mut pk_ok = vec![auth::msg::USERAUTH_PK_OK];
    put_string(&mut pk_ok, b"ssh-ed25519").expect("name");
    put_string(&mut pk_ok, key.blob()).expect("blob");
    let mut banner = vec![auth::msg::USERAUTH_BANNER];
    put_string(&mut banner, b"Welcome\r\n").expect("message");
    put_string(&mut banner, b"en").expect("language");
    let mut info = vec![auth::msg::USERAUTH_INFO_REQUEST];
    for field in [&b"name"[..], b"instruction", b""] {
        put_string(&mut info, field).expect("field");
    }
    info.extend_from_slice(&1u32.to_be_bytes());
    put_string(&mut info, b"Password: ").expect("prompt");
    info.push(0);
    let mut empty_info = vec![auth::msg::USERAUTH_INFO_REQUEST];
    empty_info.extend_from_slice(&[0; 16]);
    let mut change = vec![auth::msg::USERAUTH_PASSWD_CHANGEREQ];
    put_string(&mut change, b"expired").expect("prompt");
    put_string(&mut change, b"").expect("language");
    let all = failure("publickey,password,keyboard-interactive", false);
    let success = [auth::msg::USERAUTH_SUCCESS];

    // The whole order of the driver, from nothing.
    let mut ops = vec![1];
    op(&mut ops, auth_op::SERVICE_REQUEST, 0, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&service_accept()));
    op(
        &mut ops,
        auth_op::SIG_ALGS,
        0,
        Some(b"ssh-ed25519,rsa-sha2-256,rsa-sha2-512"),
    );
    op(&mut ops, auth_op::NONE, 0, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&banner));
    op(&mut ops, auth_op::RECEIVE, 0, Some(&all));
    op(&mut ops, auth_op::QUERY, 0, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&pk_ok));
    op(&mut ops, auth_op::SIGNED, 0, None);
    op(
        &mut ops,
        auth_op::RECEIVE,
        0,
        Some(&failure("password,keyboard-interactive", true)),
    );
    op(&mut ops, auth_op::PASSWORD, 0, Some(b"secret"));
    op(&mut ops, auth_op::RECEIVE, 0, Some(&change));
    op(&mut ops, auth_op::KEYBOARD_INTERACTIVE, 0, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&info));
    op(&mut ops, auth_op::RESPOND, 0, Some(b"secret"));
    op(&mut ops, auth_op::RECEIVE, 0, Some(&empty_info));
    op(&mut ops, auth_op::RESPOND, 0, Some(b""));
    op(&mut ops, auth_op::RECEIVE, 0, Some(&success));
    op(&mut ops, auth_op::RECEIVE, 0, Some(&banner));
    out.push(("ssh_auth", ops));
    // Each state, and what the server may answer in it.
    for (state, replies) in [
        (0u8, vec![&success[..]]),
        (1, vec![&service_accept()[..], &success]),
        (2, vec![&success[..]]),
        (3, vec![&banner[..], &success]),
        (4, vec![&pk_ok[..], &success]),
        (4, vec![&success[..]]),
        (5, vec![&all[..], &pk_ok]),
        (5, vec![&success[..]]),
        (6, vec![&change[..], &success]),
        (6, vec![&success[..]]),
        (7, vec![&info[..], &success]),
        (7, vec![&success[..]]),
    ] {
        let mut ops = vec![1 | state << 1];
        for reply in replies {
            op(&mut ops, auth_op::RECEIVE, 0, Some(reply));
        }
        out.push(("ssh_auth", ops));
    }
    // Without encryption no password leaves; RSA keys, an agent's answer
    // with the wrong algorithm, a miscounted response, an abandoned one.
    let mut ops = vec![2 << 1];
    op(&mut ops, auth_op::NONE, 0, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&all));
    op(&mut ops, auth_op::PASSWORD, 0, Some(b"secret"));
    op(&mut ops, auth_op::KEYBOARD_INTERACTIVE, 0, None);
    op(&mut ops, auth_op::SIGNED, 4, None);
    op(
        &mut ops,
        auth_op::AGENT_SIGNED,
        1,
        Some(&RSA.sign("rsa-sha2-256", b"x").expect("sign")),
    );
    op(&mut ops, auth_op::SIGNED, 2, None);
    op(&mut ops, auth_op::RECEIVE, 0, Some(&all));
    op(&mut ops, auth_op::QUERY, 3, None);
    out.push(("ssh_auth", ops));
    let mut ops = vec![1 | 7 << 1];
    op(&mut ops, auth_op::RECEIVE, 0, Some(&info));
    op(&mut ops, auth_op::RESPOND, 1, Some(b"x"));
    op(&mut ops, auth_op::ABANDON, 0, None);
    op(&mut ops, auth_op::KEYBOARD_INTERACTIVE, 0, None);
    for _ in 0..17 {
        op(&mut ops, auth_op::RECEIVE, 0, Some(&empty_info));
        op(&mut ops, auth_op::RESPOND, 0, Some(b""));
    }
    out.push(("ssh_auth", ops));

    // ssh_channel: [sizes], operations.
    let confirmation = |window: u32, max_packet: u32| {
        let mut m = vec![
            channel::msg::CHANNEL_OPEN_CONFIRMATION,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            7,
        ];
        m.extend_from_slice(&window.to_be_bytes());
        m.extend_from_slice(&max_packet.to_be_bytes());
        m
    };
    let to_us = |number: u8, rest: &[u8]| [&[number, 0, 0, 0, 0][..], rest].concat();
    let mut server_data = to_us(channel::msg::CHANNEL_DATA, &[0, 0, 0, 5]);
    server_data.extend_from_slice(b"hello");
    let mut stderr = to_us(
        channel::msg::CHANNEL_EXTENDED_DATA,
        &[0, 0, 0, 1, 0, 0, 0, 2],
    );
    stderr.extend_from_slice(b"no");
    let mut exit_status = to_us(channel::msg::CHANNEL_REQUEST, &[]);
    put_string(&mut exit_status, b"exit-status").expect("type");
    exit_status.extend_from_slice(&[0, 0, 0, 0, 3]);
    let mut exit_signal = to_us(channel::msg::CHANNEL_REQUEST, &[]);
    put_string(&mut exit_signal, b"exit-signal").expect("type");
    exit_signal.push(0);
    put_string(&mut exit_signal, b"TERM").expect("signal");
    exit_signal.push(0);
    put_string(&mut exit_signal, b"terminated").expect("message");
    put_string(&mut exit_signal, b"").expect("language");
    let mut global = vec![channel::msg::GLOBAL_REQUEST];
    put_string(&mut global, b"hostkeys-00@openssh.com").expect("name");
    global.push(1);
    let mut open_x11 = vec![channel::msg::CHANNEL_OPEN];
    put_string(&mut open_x11, b"x11").expect("type");
    open_x11.extend_from_slice(&[0, 0, 0, 9, 0, 0, 16, 0, 0, 0, 64, 0]);
    let mut open_failure = to_us(channel::msg::CHANNEL_OPEN_FAILURE, &[0, 0, 0, 2]);
    put_string(&mut open_failure, b"no").expect("description");
    put_string(&mut open_failure, b"").expect("language");

    // A session as the driver runs it, with the default sizes.
    let mut ops = vec![6];
    op(&mut ops, channel_op::OPEN, 0, None);
    op(&mut ops, channel_op::RECEIVE, 0, Some(&global));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&confirmation(2 << 20, 32_768)),
    );
    op(&mut ops, channel_op::SUBSYSTEM, 0, Some(b"sftp"));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_SUCCESS, &[])),
    );
    op(&mut ops, channel_op::SEND, 0, Some(&[0x73; 300]));
    op(&mut ops, channel_op::RECEIVE, 0, Some(&server_data));
    op(&mut ops, channel_op::RECEIVE, 0, Some(&stderr));
    op(&mut ops, channel_op::KEEPALIVE, 0, None);
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&[channel::msg::REQUEST_FAILURE]),
    );
    op(&mut ops, channel_op::RECEIVE, 0, Some(&open_x11));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_WINDOW_ADJUST, &[0, 0, 1, 0])),
    );
    op(&mut ops, channel_op::RECEIVE, 0, Some(&exit_status));
    op(&mut ops, channel_op::RECEIVE, 0, Some(&exit_signal));
    op(&mut ops, channel_op::EOF, 0, None);
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_EOF, &[])),
    );
    op(&mut ops, channel_op::CLOSE, 0, None);
    op(&mut ops, channel_op::RECEIVE, 0, Some(&server_data));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_CLOSE, &[])),
    );
    out.push(("ssh_channel", ops));
    // Small windows on both sides: our data in pieces until the server's
    // window is empty, an adjust, an adjust that overflows; the server's
    // data until our window is given back, then beyond it.
    let mut ops = vec![2 | 2 << 3 | 2 << 5];
    op(&mut ops, channel_op::OPEN, 0, None);
    op(&mut ops, channel_op::RECEIVE, 0, Some(&confirmation(20, 7)));
    op(&mut ops, channel_op::SEND, 0, Some(&[0x73; 40]));
    op(&mut ops, channel_op::HEADER, 0, Some(&[1]));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_WINDOW_ADJUST, &[0, 0, 0, 9])),
    );
    op(&mut ops, channel_op::HEADER, 0, Some(&[8]));
    op(&mut ops, channel_op::HEADER, 0, Some(&[7]));
    for _ in 0..3 {
        op(&mut ops, channel_op::RECEIVE_DATA, 0, Some(&[30]));
    }
    op(&mut ops, channel_op::RECEIVE_DATA, 0, Some(&[65]));
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_WINDOW_ADJUST, &[0xff; 4])),
    );
    out.push(("ssh_channel", ops));
    // The server closes first; a refused open; megabytes of data against
    // the largest window.
    let mut ops = vec![6];
    op(&mut ops, channel_op::OPEN, 0, None);
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&confirmation(u32::MAX, u32::MAX)),
    );
    op(
        &mut ops,
        channel_op::RECEIVE,
        0,
        Some(&to_us(channel::msg::CHANNEL_CLOSE, &[])),
    );
    op(&mut ops, channel_op::SEND, 0, Some(b"late"));
    out.push(("ssh_channel", ops));
    let mut ops = vec![4];
    op(&mut ops, channel_op::OPEN, 0, None);
    op(&mut ops, channel_op::RECEIVE, 0, Some(&open_failure));
    op(&mut ops, channel_op::OPEN, 0, None);
    out.push(("ssh_channel", ops));
    let mut ops = vec![5];
    op(&mut ops, channel_op::OPEN, 0, None);
    op(&mut ops, channel_op::RECEIVE, 0, Some(&confirmation(1, 1)));
    for _ in 0..20 {
        op(
            &mut ops,
            channel_op::RECEIVE_DATA,
            0,
            Some(&[0, 0xff, 0xff]),
        );
    }
    op(&mut ops, channel_op::RECEIVE_DATA, 0, Some(&[1, 0, 0]));
    out.push(("ssh_channel", ops));

    // ssh_agent: replies with their lengths, and requests.
    let frame = |body: &[u8]| [&(body.len() as u32).to_be_bytes()[..], body].concat();
    let mut identities = vec![agent::msg::IDENTITIES_ANSWER, 0, 0, 0, 3];
    for (blob, comment) in [
        (ED25519.public_key().blob(), &b"ed25519 key"[..]),
        (RSA.public_key().blob(), b""),
        // A key type we do not read: skipped, not an error.
        (&b"\0\0\0\x07ssh-dss\0\0\0\x01\x01"[..], b"old"),
    ] {
        put_string(&mut identities, blob).expect("blob");
        put_string(&mut identities, comment).expect("comment");
    }
    let mut sign_response = vec![agent::msg::SIGN_RESPONSE];
    // Ed25519 is deterministic: the seed does not change between runs.
    put_string(
        &mut sign_response,
        &ED25519.sign("ssh-ed25519", b"data").expect("sign"),
    )
    .expect("signature");
    out.push((
        "ssh_agent",
        [
            &[0u8][..],
            &frame(&identities),
            &frame(&sign_response),
            &frame(&[agent::msg::FAILURE]),
            &frame(&[agent::msg::SUCCESS]),
            &frame(&[agent::msg::EXTENSION_FAILURE]),
        ]
        .concat(),
    ));
    // A count the reply cannot hold, a reply without a type, one beyond
    // the limit.
    out.push((
        "ssh_agent",
        [
            &[0u8][..],
            &frame(&[agent::msg::IDENTITIES_ANSWER, 0, 0, 8, 1, 0, 0, 0, 0]),
        ]
        .concat(),
    ));
    out.push(("ssh_agent", vec![0, 0, 0, 0, 0]));
    out.push(("ssh_agent", vec![0, 0, 4, 0, 1, agent::msg::FAILURE]));
    for flags in [0u8, 1, 2, 3] {
        let mut request = vec![1, flags];
        put_block(&mut request, RSA.public_key().blob());
        request.extend_from_slice(b"what the server wants signed");
        out.push(("ssh_agent", request));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(target: &str) -> Vec<Vec<u8>> {
        seeds()
            .into_iter()
            .filter(|(name, _)| *name == target)
            .map(|(_, seed)| seed)
            .collect()
    }

    // The seeds are what their comments say: the driver's order ends
    // authenticated, each prepared state is reached, and a success that
    // answers nothing is a protocol error.
    #[test]
    fn auth_seeds_reach_what_they_are_for() {
        let ends: Vec<_> = of("ssh_auth").iter().map(|s| run_auth(s)).collect();
        assert_eq!(ends[0], Some(AuthModel::Done));
        let done = ends.iter().filter(|e| **e == Some(AuthModel::Done)).count();
        let failed = ends
            .iter()
            .filter(|e| **e == Some(AuthModel::Failed))
            .count();
        // Success ends authentication after the driver's order and as the
        // answer to none, a signed request, a password and
        // keyboard-interactive; in the eight other places (nothing sent,
        // ready, a key query, an open info request, ...) it or what
        // follows is a protocol error.
        assert_eq!((done, failed), (5, 8), "{ends:?}");
        assert!(ends.contains(&Some(AuthModel::Ready)), "{ends:?}");
    }

    #[test]
    fn channel_seeds_reach_what_they_are_for() {
        let ends: Vec<_> = of("ssh_channel")
            .iter()
            .map(|s| run_channel(s).expect("a seed"))
            .collect();
        // The session: closed in order, both windows used.
        assert!(ends[0].closed && ends[0].failed.is_none() && ends[0].eof_received);
        assert!(ends[0].send_window < 2 << 20);
        // Small windows: ours was given back, then the overflowing adjust.
        assert!(ends[1].failed.is_some() && ends[1].open.is_some());
        // Megabytes of data, then one byte too many in a packet.
        assert!(ends[4].failed.is_some());
        assert!(ends.iter().filter(|c| c.failed.is_some()).count() == 2);
    }

    // Oracle regressions (review of 2026-12-22): inputs on which the
    // model, not the code, was wrong. The same bytes are in
    // `fuzz/regressions/`.
    #[test]
    fn a_keepalive_after_a_protocol_error_is_the_stored_error() {
        let end = run_channel(&[0x00, 0x00, 0x00, 0x00, 0x03]).expect("input");
        assert!(end.failed.is_some());
    }

    #[test]
    fn an_eof_after_a_protocol_error_is_the_stored_error() {
        let end = run_channel(&[0, 0, 0, 0, 6]).expect("input");
        assert!(end.failed.is_some());
    }

    #[test]
    fn a_bad_message_after_success_leaves_the_login_done() {
        let end = run_auth(&[13, 0x00, 0x00, 0x01, 52, 0x00, 0x00, 0x00]);
        assert_eq!(end, Some(AuthModel::Done));
    }
}
