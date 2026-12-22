//! Helpers of the `auth_*`, `agent_*` and `channel_*` tests: the wire
//! encodings written out by hand, so that the tests do not check our
//! encoder with itself.
#![allow(dead_code)]

use fsfast_ssh::auth::Authenticator;

/// `uint32`.
pub fn u32be(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

/// `string`: a four-byte big-endian length, then the bytes.
pub fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

/// The concatenation of the parts.
pub fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// The session identifier of the tests: 32 bytes, as a SHA-256 exchange
/// hash has.
pub const SESSION_ID: [u8; 32] = [0xa5; 32];

/// The user of the tests.
pub const USER: &str = "fsfast";

/// `SSH_MSG_SERVICE_ACCEPT` for `ssh-userauth`.
pub fn service_accept() -> Vec<u8> {
    cat(&[&[6], &string(b"ssh-userauth")])
}

/// `SSH_MSG_USERAUTH_FAILURE`.
pub fn failure(methods: &str, partial: bool) -> Vec<u8> {
    cat(&[&[51], &string(methods.as_bytes()), &[u8::from(partial)]])
}

/// `SSH_MSG_USERAUTH_SUCCESS`.
pub const SUCCESS: &[u8] = &[52];

/// `SSH_MSG_USERAUTH_BANNER`.
pub fn banner(message: &[u8]) -> Vec<u8> {
    cat(&[&[53], &string(message), &string(b"en")])
}

/// Message 60 with two strings: PK_OK and PASSWD_CHANGEREQ.
pub fn two_strings_60(a: &[u8], b: &[u8]) -> Vec<u8> {
    cat(&[&[60], &string(a), &string(b)])
}

/// `SSH_MSG_USERAUTH_INFO_REQUEST`.
pub fn info_request(name: &[u8], instruction: &[u8], prompts: &[(&[u8], bool)]) -> Vec<u8> {
    let mut out = cat(&[
        &[60],
        &string(name),
        &string(instruction),
        &string(b"en-US"),
        &u32be(prompts.len() as u32),
    ]);
    for (text, echo) in prompts {
        out.extend_from_slice(&string(text));
        out.push(u8::from(*echo));
    }
    out
}

/// The head of every request: 50, user, "ssh-connection", method.
pub fn head(user: &str, method: &str) -> Vec<u8> {
    cat(&[
        &[50],
        &string(user.as_bytes()),
        &string(b"ssh-connection"),
        &string(method.as_bytes()),
    ])
}

/// A machine whose service was accepted and whose `none` request was
/// answered with `methods`.
pub fn ready(methods: &str) -> Authenticator {
    let mut auth = Authenticator::new(USER, &SESSION_ID, true).unwrap();
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    auth.request_none().unwrap();
    auth.receive(&failure(methods, false)).unwrap();
    auth
}

/// A key blob that is only compared, never parsed.
pub const BLOB: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x04abcd";
