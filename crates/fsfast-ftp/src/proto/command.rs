//! Command lines: `VERB [SP argument] CRLF` (RFC 959, 5.3).

use fsfast_core::{Error, Result};
use zeroize::Zeroizing;

/// How names travel as bytes (the reference's `encoding` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encoding {
    /// UTF-8, the default (RFC 3659, 2.2).
    #[default]
    Utf8,
    /// ISO 8859-1: every byte is one character, so any name round-trips.
    Latin1,
}

impl Encoding {
    /// The encoding called `name` in Python.
    pub fn from_name(name: &str) -> Option<Encoding> {
        match name.to_ascii_lowercase().replace('_', "-").as_str() {
            "utf-8" | "utf8" => Some(Encoding::Utf8),
            "latin-1" | "latin1" | "iso-8859-1" | "iso8859-1" => Some(Encoding::Latin1),
            _ => None,
        }
    }

    /// The text of `bytes`. A name that is not valid in the encoding is an
    /// error, as in the reference: a name changed to make it valid could not
    /// be sent back to the server.
    pub fn decode(self, bytes: &[u8]) -> Result<String> {
        match self {
            Encoding::Utf8 => std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| {
                Error::protocol(format!(
                    "the server sent the name {:?}, which is not UTF-8; \
                     encoding=\"latin-1\" accepts every name",
                    String::from_utf8_lossy(bytes)
                ))
            }),
            Encoding::Latin1 => Ok(bytes.iter().copied().map(char::from).collect()),
        }
    }

    /// The bytes of `text`; an error when the encoding has no such character.
    pub fn encode(self, text: &str) -> Result<Vec<u8>> {
        match self {
            Encoding::Utf8 => Ok(text.as_bytes().to_vec()),
            Encoding::Latin1 => text
                .chars()
                .map(|c| {
                    u8::try_from(u32::from(c)).map_err(|_| {
                        Error::invalid_input(format!("{c:?} does not exist in latin-1"))
                    })
                })
                .collect(),
        }
    }
}

/// Encode one command line. The argument is everything up to the CRLF, so
/// spaces anywhere in it are kept.
///
/// CR and LF would end the line and make the rest of a name a command; NUL
/// ends the name early in servers written in C, so that another file would
/// be touched. All three are refused here, before anything is sent.
///
/// A byte 0xFF is sent as it is, not doubled as Telnet (and RFC 3659, 2.2)
/// asks: vsftpd takes a doubled one for two characters of the name, and
/// ProFTPD accepts a single one. Python's ftplib does the same.
///
/// The buffer is wiped on drop, since it may hold a password.
pub fn encode(verb: &str, argument: Option<&[u8]>) -> Result<Zeroizing<Vec<u8>>> {
    let argument = argument.unwrap_or_default();
    if argument.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
        return Err(Error::invalid_input(format!(
            "the argument of {verb} contains CR, LF or NUL, which FTP cannot carry"
        )));
    }
    let mut line = Zeroizing::new(Vec::with_capacity(verb.len() + argument.len() + 3));
    line.extend_from_slice(verb.as_bytes());
    if !argument.is_empty() {
        line.push(b' ');
        line.extend_from_slice(argument);
    }
    line.extend_from_slice(b"\r\n");
    Ok(line)
}
