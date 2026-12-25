//! Client authentication, in paramiko's order:
//!
//! 1. `pkey` (a private key given in memory);
//! 2. `key_filename` files, then ssh_config `IdentityFile`s;
//! 3. the ssh-agent's keys (`allow_agent`, `SSH_AUTH_SOCK` or ssh_config
//!    `IdentityAgent`; with `IdentitiesOnly yes` only keys matching an
//!    identity file);
//! 4. `~/.ssh/id_rsa`, `id_ecdsa`, `id_ed25519` (`look_for_keys`);
//! 5. the password: `password` authentication, or, when the server only
//!    offers `keyboard-interactive`, the answer to a request with a single
//!    prompt that does not echo (paramiko's `auth_password` fallback,
//!    narrowed: see `kbdint_answers`).
//!
//! A `none` request first learns which methods the server accepts, so keys
//! are only tried when `publickey` is offered. Encrypted keys are unlocked
//! with `passphrase`, else with `password` (as paramiko does); key
//! decryption (bcrypt KDF) runs on the blocking pool. Partial success
//! (multi-factor) continues with the remaining methods.

use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

use fsfast_core::{Error, ErrorKind, Result};
use fsfast_ssh::auth::{AlgorithmRefusal, InfoRequest};
use fsfast_ssh::client::{AgentClient, AuthOutcome, Client};
use fsfast_ssh::keys::{KeyAlgorithm, PrivateKey, PublicKey};

use super::connect::map_auth_error;
use crate::options::Secret;
use crate::text::{MAX_SERVER_LONG_TEXT, MAX_SERVER_TEXT, server_text};

/// Authentication material for one destination.
#[derive(Debug, Clone)]
pub struct AuthParams {
    /// Remote user.
    pub user: String,
    /// Password (also the fallback passphrase).
    pub password: Option<Secret>,
    /// Passphrase for encrypted keys.
    pub passphrase: Option<Secret>,
    /// In-memory private key (OpenSSH or PEM text).
    pub pkey: Option<Secret>,
    /// `key_filename` plus ssh_config `IdentityFile`, expanded.
    pub identity_files: Vec<PathBuf>,
    /// `~/.ssh/id_*` candidates (`look_for_keys`).
    pub default_identity_files: Vec<PathBuf>,
    /// ssh_config `IdentitiesOnly`.
    pub identities_only: bool,
    /// ssh-agent socket, if the agent may be used.
    pub agent_socket: Option<PathBuf>,
    /// paramiko `disabled_algorithms["pubkeys"]`.
    pub disabled_pubkeys: Vec<String>,
}

/// Why each attempt failed, for the final error message.
#[derive(Default)]
struct Attempts {
    notes: Vec<String>,
}

impl Attempts {
    fn note(&mut self, s: impl Into<String>) {
        self.notes.push(s.into());
    }
}

enum Step {
    Done,
    Continue,
}

const PUBLICKEY: &str = "publickey";
const PASSWORD: &str = "password";
const KEYBOARD_INTERACTIVE: &str = "keyboard-interactive";

/// One prompt of a keyboard-interactive request, as text.
struct Prompt {
    prompt: String,
    echo: bool,
}

struct Session<'a, S> {
    client: &'a mut Client<S>,
    p: &'a AuthParams,
    desc: &'a str,
    attempts: Attempts,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Session<'_, S> {
    fn allows(&self, method: &str) -> bool {
        self.client.allows(method)
    }

    /// Records what the server said to an attempt. The methods that can
    /// continue are the client's (`allows`).
    fn outcome(&mut self, r: &AuthOutcome, what: &str) -> Step {
        match r {
            AuthOutcome::Success => Step::Done,
            AuthOutcome::Failure {
                partial_success: true,
            } => {
                self.attempts
                    .note(format!("{what}: accepted, more authentication required"));
                Step::Continue
            }
            _ => {
                self.attempts.note(format!("{what}: rejected"));
                Step::Continue
            }
        }
    }

    /// The note for a key that is not offered.
    fn refusal_note(key: KeyAlgorithm, refusal: AlgorithmRefusal, label: &str) -> String {
        match (refusal, key) {
            (AlgorithmRefusal::Disabled, KeyAlgorithm::Rsa) => {
                format!("{label}: RSA disabled by disabled_algorithms")
            }
            (AlgorithmRefusal::Disabled, key) => {
                format!("{label}: {} disabled by disabled_algorithms", key.name())
            }
            // The server wants `ssh-rsa` (SHA-1) signatures, which are
            // made only with `allow_ssh_rsa_sha1` (the refusal's text
            // names the option), or lists no RSA algorithm that is enabled.
            (refusal, _) => format!("{label}: {refusal}"),
        }
    }

    async fn try_private_key(&mut self, key: PrivateKey, label: &str) -> Result<Step> {
        // The signature algorithm honours server-sig-algs and
        // `disabled_algorithms["pubkeys"]`; `ssh-rsa` (SHA-1) is used only
        // with `allow_ssh_rsa_sha1`, where the server leaves no SHA-2
        // choice (`fsfast_ssh::auth::signature_algorithm_candidates`).
        let r = self
            .client
            .authenticate_publickey(&key, &self.p.disabled_pubkeys)
            .await
            .map_err(|e| {
                map_auth_error(e, &format!("public key authentication to {}", self.desc))
            })?;
        if let AuthOutcome::NotOffered(refusal) = r {
            self.attempts
                .note(Self::refusal_note(key.algorithm(), refusal, label));
            return Ok(Step::Continue);
        }
        Ok(self.outcome(&r, label))
    }

    async fn try_agent(&mut self, socket: &Path, only: &[PublicKey]) -> Result<Step> {
        // The agent listens on a Unix-domain socket, or on Windows on a
        // named pipe (OpenSSH for Windows: `\\.\pipe\openssh-ssh-agent`).
        let mut agent = match AgentClient::connect(socket).await {
            Ok(a) => a,
            Err(e) => {
                self.attempts.note(format!(
                    "ssh-agent at {}: cannot connect: {e}",
                    socket.display()
                ));
                return Ok(Step::Continue);
            }
        };
        let ids = match agent.identities().await {
            Ok(ids) => ids,
            Err(e) => {
                self.attempts
                    .note(format!("ssh-agent: listing keys failed: {e}"));
                return Ok(Step::Continue);
            }
        };
        for id in ids {
            let Ok(key) = PublicKey::from_blob(&id.key_blob) else {
                continue; // certificates and security keys are not supported
            };
            if self.p.identities_only && !only.iter().any(|k| k.blob() == key.blob()) {
                continue;
            }
            if !self.allows(PUBLICKEY) {
                break;
            }
            let comment = String::from_utf8_lossy(&id.comment);
            let label = format!("ssh-agent key {comment:?}");
            let r = self
                .client
                .authenticate_agent(&mut agent, &key, &self.p.disabled_pubkeys)
                .await
                .map_err(|e| {
                    map_auth_error(e, &format!("public key authentication to {}", self.desc))
                })?;
            match r {
                // As before: a key ruled out by `disabled_algorithms` is
                // skipped without a note.
                AuthOutcome::NotOffered(AlgorithmRefusal::Disabled) => {}
                AuthOutcome::NotOffered(refusal) => {
                    self.attempts
                        .note(Self::refusal_note(key.algorithm(), refusal, &label))
                }
                AuthOutcome::AgentFailed(e) => {
                    self.attempts
                        .note(format!("{label}: agent failed to sign: {e}"));
                    if agent.is_poisoned() {
                        // The answer to that request was not one, or was
                        // not read to its end: the next answer on this
                        // connection could be the old request's. The
                        // agent's other keys are not tried.
                        self.attempts.note(
                            "ssh-agent: the connection is out of step; \
                             its remaining keys are not tried",
                        );
                        break;
                    }
                }
                r => {
                    if let Step::Done = self.outcome(&r, &label) {
                        return Ok(Step::Done);
                    }
                }
            }
        }
        Ok(Step::Continue)
    }

    async fn try_password(&mut self, pw: &Secret) -> Result<Step> {
        if self.allows(PASSWORD) {
            let r = self
                .client
                .authenticate_password(pw.expose().as_bytes())
                .await
                .map_err(|e| {
                    map_auth_error(e, &format!("password authentication to {}", self.desc))
                })?;
            if let AuthOutcome::PasswordChangeRequested { .. } = r {
                // RFC 4252 section 8: the server wants a new password. We
                // have none to give; the attempt is over.
                self.attempts
                    .note("password: rejected (the server asks for a password change)");
                return Ok(Step::Continue);
            }
            return Ok(self.outcome(&r, "password"));
        }
        if !self.allows(KEYBOARD_INTERACTIVE) {
            return Ok(Step::Continue);
        }
        // Each request is answered by the rule of `kbdint_answers`; the
        // rounds are bounded (`fsfast_ssh::auth::MAX_INFO_ROUNDS`, 16) so a
        // server cannot keep us here forever. RFC 4256 section 3.2: "the
        // client MUST be prepared to handle multiple exchanges"; OpenSSH
        // with PAM needs two (the password, then a request without
        // prompts) and asks again after a wrong password.
        let desc = self.desc;
        let mut refused = None;
        let mut responder = |request: &InfoRequest<'_>| {
            // RFC 4256 section 3.2: name and instruction may be empty and
            // are meant for a user; here they go to the log, filtered like
            // every text of the server.
            if !request.name.is_empty() || !request.instruction.is_empty() {
                tracing::debug!(
                    "keyboard-interactive request from {}: name \"{}\", instruction \"{}\"",
                    desc,
                    server_text(&String::from_utf8_lossy(request.name), MAX_SERVER_TEXT),
                    server_text(
                        &String::from_utf8_lossy(request.instruction),
                        MAX_SERVER_LONG_TEXT
                    )
                );
            }
            let prompts: Vec<Prompt> = request
                .prompts
                .iter()
                .map(|p| Prompt {
                    prompt: String::from_utf8_lossy(p.text).into_owned(),
                    echo: p.echo,
                })
                .collect();
            match kbdint_answers(&prompts, pw.expose()) {
                Ok(answers) => Some(
                    answers
                        .into_iter()
                        .map(|a| Zeroizing::new(a.into_bytes()))
                        .collect(),
                ),
                Err(why) => {
                    // The request stays unanswered: this is the last
                    // method, so the caller reports the failure and drops
                    // the connection.
                    refused = Some(why);
                    None
                }
            }
        };
        let r = self
            .client
            .authenticate_keyboard_interactive(&mut responder)
            .await
            .map_err(|e| map_auth_error(e, "keyboard-interactive authentication"))?;
        match r {
            AuthOutcome::Abandoned => {
                let why = refused.unwrap_or_else(|| "the request was not answered".to_owned());
                self.attempts.note(format!("keyboard-interactive: {why}"));
                Ok(Step::Continue)
            }
            AuthOutcome::TooManyRounds => {
                self.attempts
                    .note("keyboard-interactive: too many prompt rounds");
                Ok(Step::Continue)
            }
            r => Ok(self.outcome(&r, "keyboard-interactive")),
        }
    }
}

/// The responses to one SSH_MSG_USERAUTH_INFO_REQUEST when all we have is
/// the password, or the reason why the request is not answered.
///
/// The rule:
///
/// * no prompt: no response strings (RFC 4256 section 3.4: "the client MUST
///   send a response message with a `0' num-responses field");
/// * exactly one prompt with echo off: the password. This is the exchange
///   of an OpenSSH server with PAM that this fallback exists for;
/// * anything else is refused and the password is not sent:
///   * more than one prompt, as in paramiko's `auth_password` fallback
///     ("Fallback authentication failed"): one password cannot answer
///     several questions;
///   * one prompt with echo on. paramiko answers that one with the password
///     as well; we do not. RFC 4256 section 3.3: "the corresponding echo
///     field indicates whether the user input should be echoed as
///     characters are typed", so the server declares that this answer may
///     be shown on a screen (a user name, a one-time code). The password is
///     not such an answer, and the same section tells a client to "err on
///     the side of masking input". Failing costs a login that could not
///     have asked for the password; sending costs the password.
///
/// The prompt's text is not looked at (asyncssh searches it for "password";
/// prompts are localised and server-specific). The reason quotes it after
/// control character filtering and never contains the password.
fn kbdint_answers(prompts: &[Prompt], password: &str) -> std::result::Result<Vec<String>, String> {
    match prompts {
        [] => Ok(Vec::new()),
        [p] if !p.echo => Ok(vec![password.to_owned()]),
        [p] => Err(format!(
            "the server's prompt {} asks for an answer that is echoed, which is not a \
             password; the password was not sent",
            quoted_prompt(p)
        )),
        [first, ..] => Err(format!(
            "the server sent {} prompts in one request (the first is {}); the password \
             answers a single hidden prompt only and was not sent",
            prompts.len(),
            quoted_prompt(first)
        )),
    }
}

/// A prompt as it may appear in a message: filtered and bounded.
fn quoted_prompt(p: &Prompt) -> String {
    format!("\"{}\"", server_text(&p.prompt, MAX_SERVER_TEXT))
}

/// Decode a private key on the blocking pool (a key encrypted with bcrypt
/// takes a tenth of a second and more). `Ok(None)` when the file does not
/// exist.
async fn load_key(
    source: KeySource,
    passphrase: Option<Secret>,
) -> std::result::Result<Option<PrivateKey>, String> {
    tokio::task::spawn_blocking(move || {
        let text = match &source {
            KeySource::Text(t) => t.expose().to_owned(),
            KeySource::File(p) => match std::fs::read_to_string(p) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("cannot read: {e}")),
            },
        };
        let text = zeroize::Zeroizing::new(text);
        let passphrase = passphrase.as_ref().map(|p| p.expose().as_bytes());
        match PrivateKey::from_bytes(text.as_bytes(), passphrase) {
            Ok(k) => Ok(Some(k)),
            Err(e) if e.kind() == fsfast_ssh::ErrorKind::PassphraseRequired => {
                Err(ENCRYPTED.into())
            }
            Err(e) => Err(format!("cannot decode: {e}")),
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("key loading task failed: {e}")))
}

const ENCRYPTED: &str = "the key is encrypted and no passphrase or password was given";

enum KeySource {
    Text(Secret),
    File(PathBuf),
}

/// Public key next to an identity file (`<file>.pub`), for IdentitiesOnly.
async fn sidecar_public_key(path: &Path) -> Option<PublicKey> {
    let mut p = path.as_os_str().to_owned();
    p.push(".pub");
    let p = PathBuf::from(p);
    tokio::task::spawn_blocking(move || {
        let file = std::fs::read(p).ok()?;
        fsfast_ssh::keys::public_key_from_openssh_file(&file).ok()
    })
    .await
    .ok()
    .flatten()
}

/// Authenticate `p.user` on `client`.
pub async fn authenticate<S: AsyncRead + AsyncWrite + Unpin + Send>(
    client: &mut Client<S>,
    p: &AuthParams,
    desc: &str,
) -> Result<()> {
    let first = client
        .authenticate_none()
        .await
        .map_err(|e| map_auth_error(e, &format!("authentication to {desc}")))?;
    if first == AuthOutcome::Success {
        return Ok(());
    }
    let offered = client
        .methods()
        .map(ToString::to_string)
        .unwrap_or_default();
    let mut s = Session {
        client,
        p,
        desc,
        attempts: Attempts::default(),
    };
    let passphrase = p.passphrase.clone().or_else(|| p.password.clone());

    if let Some(pk) = &p.pkey {
        match load_key(KeySource::Text(pk.clone()), passphrase.clone()).await {
            Ok(Some(k)) if s.allows(PUBLICKEY) => {
                if let Step::Done = s.try_private_key(k, "pkey").await? {
                    return Ok(());
                }
            }
            Ok(_) => {}
            Err(why) => {
                // An unusable explicit key is a configuration error worth
                // reporting even if another method succeeds later.
                s.attempts.note(format!("pkey: {why}"));
            }
        }
    }

    let mut identity_pubkeys = Vec::new();
    for f in &p.identity_files {
        match load_key(KeySource::File(f.clone()), passphrase.clone()).await {
            Ok(Some(k)) => {
                identity_pubkeys.push(k.public_key().clone());
                if s.allows(PUBLICKEY)
                    && let Step::Done = s
                        .try_private_key(k, &format!("key {}", f.display()))
                        .await?
                {
                    return Ok(());
                }
            }
            Ok(None) => s.attempts.note(format!("key {}: not found", f.display())),
            Err(why) => {
                if let Some(pk) = sidecar_public_key(f).await {
                    identity_pubkeys.push(pk);
                }
                s.attempts.note(format!("key {}: {why}", f.display()));
            }
        }
    }

    if let Some(sock) = &p.agent_socket
        && s.allows(PUBLICKEY)
        && let Step::Done = s.try_agent(sock, &identity_pubkeys).await?
    {
        return Ok(());
    }

    for f in &p.default_identity_files {
        if !s.allows(PUBLICKEY) {
            break;
        }
        match load_key(KeySource::File(f.clone()), passphrase.clone()).await {
            Ok(Some(k)) => {
                if let Step::Done = s
                    .try_private_key(k, &format!("key {}", f.display()))
                    .await?
                {
                    return Ok(());
                }
            }
            Ok(None) => {}
            Err(why) => s.attempts.note(format!("key {}: {why}", f.display())),
        }
    }

    if let Some(pw) = &p.password
        && let Step::Done = s.try_password(pw).await?
    {
        return Ok(());
    }

    let tried = if s.attempts.notes.is_empty() {
        "no usable credentials (give a password, a key or an agent)".to_owned()
    } else {
        s.attempts.notes.join("; ")
    };
    Err(Error::new(
        ErrorKind::PermissionDenied,
        format!("authentication to {desc} failed (server offers: {offered}): {tried}"),
    )
    .with_retryable(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PW: &str = "correct horse";

    fn prompt(text: &str, echo: bool) -> Prompt {
        Prompt {
            prompt: text.to_owned(),
            echo,
        }
    }

    // spec: RFC4256:3.4:3 RFC4256:3.4:12
    // RFC 4256, 3.4: "int num-responses", "response[n] MUST be the answer to
    // prompt[n]"; 3.2: "boolean echo[1]". The usual exchange of an OpenSSH
    // server with PAM, and of paramiko's `auth_password` fallback handler
    // (`paramiko/transport.py`: one field is answered with the password):
    // one prompt, echo off, one response.
    #[test]
    fn one_hidden_prompt_is_answered_with_the_password() {
        assert_eq!(
            kbdint_answers(&[prompt("Password: ", false)], PW),
            Ok(vec![PW.to_owned()])
        );
        // The prompt's text does not matter (it is localised and
        // server-specific), nor does an empty one (RFC 4256 3.2 forbids it
        // to servers; we do not enforce that).
        assert_eq!(
            kbdint_answers(&[prompt("Mot de passe\u{a0}: ", false)], PW),
            Ok(vec![PW.to_owned()])
        );
        assert_eq!(
            kbdint_answers(&[prompt("", false)], PW),
            Ok(vec![PW.to_owned()])
        );
    }

    // spec: RFC4256:3.3:18
    // RFC 4256, 3.3: "Clients MUST also accept empty responses from the user
    // and pass them on as empty strings." An empty `password` option is an
    // answer, not "no password".
    #[test]
    fn an_empty_password_is_passed_on_as_an_empty_response() {
        assert_eq!(
            kbdint_answers(&[prompt("Password: ", false)], ""),
            Ok(vec![String::new()])
        );
    }

    // spec: RFC4256:3.4:10
    // RFC 4256, 3.2: "The num-prompts field may be `0'"; 3.4: "the client
    // MUST send a response message with a `0' num-responses field to
    // complete the exchange". (OpenSSH with PAM ends its exchange with such
    // a request; paramiko's handler returns an empty list for it.)
    #[test]
    fn zero_prompts_are_answered_with_zero_responses() {
        assert_eq!(kbdint_answers(&[], PW), Ok(vec![]));
    }

    // spec: RFC4256:3.3:9
    // RFC 4256, 3.3: a client should "be able to display at least 30
    // characters for the name and prompts". A prompt (and, by the same
    // bound, a name) of far more is quoted whole.
    #[test]
    fn a_long_prompt_is_quoted_whole() {
        let text = "p".repeat(200);
        assert_eq!(quoted_prompt(&prompt(&text, false)), format!("\"{text}\""));
        assert!(server_text(&text, MAX_SERVER_TEXT).contains(&text));
    }

    // spec: RFC4256:3.3:14 RFC4256:3.3:16
    // RFC 4256, 3.3: "the corresponding echo field indicates whether the
    // user input should be echoed as characters are typed"; "the client MUST
    // err on the side of masking input". A prompt with echo TRUE declares
    // its answer to be something that may be shown (a user name, a one-time
    // code): the password is not that answer, so it is not sent and the
    // attempt fails with a reason that names the prompt and never the
    // password.
    #[test]
    fn an_echoing_prompt_never_gets_the_password() {
        let e = kbdint_answers(&[prompt("Verification code: ", true)], PW).unwrap_err();
        assert!(e.contains("\"Verification code: \""), "{e}");
        assert!(e.contains("echo"), "{e}");
        assert!(!e.contains(PW), "{e}");
    }

    // spec: none
    // paramiko's `Transport.auth_password` fallback (`handler` in
    // `paramiko/transport.py`): "if len(fields) > 1: raise
    // SSHException('Fallback authentication failed.')". One password cannot
    // be the answer to several questions (password and one-time code, or
    // old and new password), whatever their echo flags.
    #[test]
    fn several_prompts_in_one_request_are_refused() {
        for prompts in [
            vec![prompt("Password: ", false), prompt("Code: ", false)],
            vec![prompt("Password: ", false), prompt("Code: ", true)],
            vec![prompt("Login: ", true), prompt("Password: ", false)],
            vec![
                prompt("Old: ", false),
                prompt("New: ", false),
                prompt("Again: ", false),
            ],
        ] {
            let e = kbdint_answers(&prompts, PW).unwrap_err();
            assert!(e.contains(&format!("{} prompts", prompts.len())), "{e}");
            assert!(!e.contains(PW), "{e}");
        }
    }

    // spec: RFC4256:3.3:13 RFC4251:9.2:1
    // RFC 4256, 3.3: "Clients SHOULD use control character filtering, as
    // discussed in [SSH-ARCH], to avoid attacks by including terminal
    // control characters in the fields to be displayed." The prompt of a
    // refused request ends up in the error message of the failed login.
    #[test]
    fn a_refused_prompt_is_filtered_and_bounded_in_the_reason() {
        let e = kbdint_answers(&[prompt("\x1b[2JCode\u{9b}1m:\r\n", true)], PW).unwrap_err();
        assert!(e.contains("\\x1b[2JCode\\u{009b}1m:\\r\\n"), "{e}");
        assert!(!e.chars().any(char::is_control), "{e:?}");
        let long = "p".repeat(100_000);
        let e = kbdint_answers(&[prompt(&long, true)], PW).unwrap_err();
        assert!(e.len() < crate::text::MAX_SERVER_TEXT + 300, "{}", e.len());
        assert!(e.contains("[truncated after 1024 bytes]"), "{e}");
    }
}
