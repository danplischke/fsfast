//! The messages of user authentication: numbers, names, limits, and the
//! parsers of what a server sends.

use crate::wire::Reader;
use crate::{Error, ErrorKind, Result};

/// Message numbers (RFC 4253, section 12; RFC 4252, section 6; RFC 4256,
/// section 5).
pub mod msg {
    /// `SSH_MSG_SERVICE_REQUEST`, sent once.
    pub const SERVICE_REQUEST: u8 = 5;
    /// `SSH_MSG_SERVICE_ACCEPT`, received once.
    pub const SERVICE_ACCEPT: u8 = 6;
    /// `SSH_MSG_USERAUTH_REQUEST`, sent only.
    pub const USERAUTH_REQUEST: u8 = 50;
    /// `SSH_MSG_USERAUTH_FAILURE`, received only.
    pub const USERAUTH_FAILURE: u8 = 51;
    /// `SSH_MSG_USERAUTH_SUCCESS`, received only.
    pub const USERAUTH_SUCCESS: u8 = 52;
    /// `SSH_MSG_USERAUTH_BANNER`, received only.
    pub const USERAUTH_BANNER: u8 = 53;
    /// `SSH_MSG_USERAUTH_PK_OK`: message 60 while a `publickey` query is
    /// outstanding.
    pub const USERAUTH_PK_OK: u8 = 60;
    /// `SSH_MSG_USERAUTH_PASSWD_CHANGEREQ`: message 60 while a `password`
    /// request is outstanding.
    pub const USERAUTH_PASSWD_CHANGEREQ: u8 = 60;
    /// `SSH_MSG_USERAUTH_INFO_REQUEST`: message 60 while a
    /// `keyboard-interactive` request is outstanding.
    pub const USERAUTH_INFO_REQUEST: u8 = 60;
    /// `SSH_MSG_USERAUTH_INFO_RESPONSE`, sent only.
    pub const USERAUTH_INFO_RESPONSE: u8 = 61;
}

/// The service that authenticates (RFC 4252, section 1).
pub const SERVICE_USERAUTH: &str = "ssh-userauth";
/// The service every request asks for (RFC 4254, section 1).
pub const SERVICE_CONNECTION: &str = "ssh-connection";
/// Method name `none`.
pub const METHOD_NONE: &str = "none";
/// Method name `publickey`.
pub const METHOD_PUBLICKEY: &str = "publickey";
/// Method name `password`.
pub const METHOD_PASSWORD: &str = "password";
/// Method name `keyboard-interactive`.
pub const METHOD_KEYBOARD_INTERACTIVE: &str = "keyboard-interactive";

/// Longest user name we send, in bytes. The text has no limit; a name near
/// this size is a mistake, not a login.
pub const MAX_USER_NAME_LEN: usize = 1024;
/// Longest password, and longest single keyboard-interactive response, we
/// send, in bytes.
pub const MAX_PASSWORD_LEN: usize = 8192;
/// Longest session identifier: the longest exchange hash of our key
/// exchange methods (SHA-512).
pub const MAX_SESSION_ID_LEN: usize = 64;
/// Longest public key blob in a request. An 8192-bit RSA key, the largest
/// we load, has a blob of about 1040 bytes.
pub const MAX_KEY_BLOB_LEN: usize = 16 * 1024;
/// Longest signature (`string algorithm, string signature`) in a request.
pub const MAX_SIGNATURE_LEN: usize = 16 * 1024;
/// Longest algorithm name (RFC 4251, section 6: names are at most 64
/// characters).
pub const MAX_ALGORITHM_NAME_LEN: usize = 64;
/// Longest name-list of `SSH_MSG_USERAUTH_FAILURE` we accept, in bytes.
pub const MAX_METHOD_LIST_LEN: usize = 1024;
/// Longest `server-sig-algs` name-list we accept, in bytes (OpenSSH 10
/// sends about 400).
pub const MAX_SIG_ALGS_LEN: usize = 8192;
/// How many `SSH_MSG_USERAUTH_REQUEST` messages one authentication sends.
/// Servers allow far fewer (OpenSSH's `MaxAuthTries` is 6); the bound
/// stops a server that answers every request with "partial success".
pub const MAX_REQUESTS: usize = 64;
/// How many `SSH_MSG_USERAUTH_BANNER` messages one authentication accepts.
pub const MAX_BANNERS: usize = 64;
/// How many `SSH_MSG_USERAUTH_INFO_REQUEST` messages one
/// keyboard-interactive request answers. RFC 4256, section 3.2, asks a
/// client to "be prepared to handle multiple exchanges" and names no
/// limit; OpenSSH with PAM needs two.
pub const MAX_INFO_ROUNDS: usize = 16;
/// How many prompts one `SSH_MSG_USERAUTH_INFO_REQUEST` may carry.
pub const MAX_PROMPTS: usize = 32;

pub(crate) fn malformed(what: &str) -> Error {
    Error::new(ErrorKind::Malformed, what)
}

/// Fails when bytes follow the last field of a message.
pub(crate) fn finish(r: &Reader<'_>, message: &str) -> Result<()> {
    if r.is_empty() {
        Ok(())
    } else {
        Err(malformed(&format!("{message}: bytes after the last field")))
    }
}

/// A `boolean` (RFC 4251, section 5): 0 is false, everything else true.
pub(crate) fn boolean(r: &mut Reader<'_>) -> Result<bool> {
    Ok(r.u8()? != 0)
}

/// The names of a `name-list` (RFC 4251, section 5): US-ASCII names
/// separated by commas. An empty list has no names.
pub(crate) fn name_list(list: &[u8], what: &str) -> Result<Vec<String>> {
    if list.is_empty() {
        return Ok(Vec::new());
    }
    list.split(|b| *b == b',')
        .map(|name| {
            // RFC 4251, section 6: printable US-ASCII, not empty.
            let printable = name.iter().all(|b| (0x21..0x7f).contains(b));
            match std::str::from_utf8(name) {
                Ok(text) if printable && !name.is_empty() => Ok(text.to_owned()),
                _ => Err(malformed(&format!(
                    "{what}: a name is empty or not printable US-ASCII"
                ))),
            }
        })
        .collect()
}

/// The authentication methods of the latest `SSH_MSG_USERAUTH_FAILURE`:
/// "authentications that can continue".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MethodList {
    names: Vec<String>,
}

impl MethodList {
    pub(crate) fn parse(list: &[u8]) -> Result<Self> {
        if list.len() > MAX_METHOD_LIST_LEN {
            return Err(malformed(
                "SSH_MSG_USERAUTH_FAILURE: the method list is too long",
            ));
        }
        Ok(Self {
            names: name_list(list, "SSH_MSG_USERAUTH_FAILURE")?,
        })
    }

    /// Whether the server listed `method`.
    pub fn contains(&self, method: &str) -> bool {
        self.names.iter().any(|n| n == method)
    }

    /// The names in the server's order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

impl std::fmt::Display for MethodList {
    /// The names joined by commas, as on the wire.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.names.join(","))
    }
}

/// One prompt of an `SSH_MSG_USERAUTH_INFO_REQUEST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt<'a> {
    /// The prompt's text as the server sent it (UTF-8 by the text of RFC
    /// 4256; not checked, not filtered).
    pub text: &'a [u8],
    /// Whether the answer may be shown while it is typed.
    pub echo: bool,
}

/// What the one credential we have, the password, may do with a
/// keyboard-interactive request (the rule of today's `kbdint_answers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordAnswer {
    /// No prompt: answer with zero responses (RFC 4256, section 3.4).
    NoResponses,
    /// Exactly one prompt that does not echo: answer with the password.
    Password,
    /// One prompt whose answer would be echoed: it does not ask for a
    /// password, so the password is not sent.
    RefusedEchoed,
    /// Several prompts: one password cannot answer them; it is not sent.
    RefusedSeveral,
}

/// An `SSH_MSG_USERAUTH_INFO_REQUEST` (RFC 4256, section 3.2). The texts
/// are the server's bytes: filter them before showing or logging them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoRequest<'a> {
    /// `name`; may be empty.
    pub name: &'a [u8],
    /// `instruction`; may be empty and may contain line breaks.
    pub instruction: &'a [u8],
    /// The deprecated language tag.
    pub language: &'a [u8],
    /// The prompts in the server's order; may be empty.
    pub prompts: Vec<Prompt<'a>>,
}

impl<'a> InfoRequest<'a> {
    /// Parses the fields after the message number.
    pub(crate) fn parse(r: &mut Reader<'a>) -> Result<Self> {
        const WHAT: &str = "SSH_MSG_USERAUTH_INFO_REQUEST";
        let name = r.string()?;
        let instruction = r.string()?;
        let language = r.string()?;
        let count = usize::try_from(r.u32()?).map_err(|_| malformed(WHAT))?;
        // A prompt and its echo flag take at least 5 bytes: a count the
        // packet cannot hold is refused before anything is allocated.
        if count > MAX_PROMPTS || count > r.rest().len() / 5 {
            return Err(malformed(
                "SSH_MSG_USERAUTH_INFO_REQUEST: more prompts than allowed or than the message holds",
            ));
        }
        let mut prompts = Vec::with_capacity(count);
        for _ in 0..count {
            let text = r.string()?;
            let echo = boolean(r)?;
            prompts.push(Prompt { text, echo });
        }
        finish(r, WHAT)?;
        Ok(Self {
            name,
            instruction,
            language,
            prompts,
        })
    }

    /// Whether the password may answer this request. The prompt's text is
    /// not looked at: prompts are localised and server-specific.
    ///
    /// RFC 4256, section 3.3: "the corresponding echo field indicates
    /// whether the user input should be echoed as characters are typed".
    /// A prompt with echo declares that its answer may be shown on a
    /// screen; a password is not such an answer.
    pub fn password_answer(&self) -> PasswordAnswer {
        match self.prompts.as_slice() {
            [] => PasswordAnswer::NoResponses,
            [one] if !one.echo => PasswordAnswer::Password,
            [_] => PasswordAnswer::RefusedEchoed,
            _ => PasswordAnswer::RefusedSeveral,
        }
    }
}
