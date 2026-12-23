//! The agent codec against hand-built messages
//! (draft-ietf-sshm-ssh-agent). The run against a real `ssh-agent` is in
//! `agent_openssh.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;
#[path = "keys_common/mod.rs"]
mod keys_common;

use auth_common::*;
use fsfast_ssh::ErrorKind;
use fsfast_ssh::agent::{
    self, Identity, MAX_IDENTITIES, MAX_KEY_BLOB_LEN, MAX_REPLY_LEN, MAX_SIGN_DATA_LEN, Reply, msg,
};
use fsfast_ssh::keys::PublicKey;
use proptest::prelude::*;

fn identities_answer(keys: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = cat(&[&[12], &u32be(keys.len() as u32)]);
    for (blob, comment) in keys {
        out.extend_from_slice(&string(blob));
        out.extend_from_slice(&string(comment));
    }
    out
}

// spec: SSH-AGENT:3:1 SSH-AGENT:3:2 SSH-AGENT:3:3 SSH-AGENT:3.5:2 SSH-AGENT:6.1:1
// Draft, 3: "Messages consist of a length, type and contents": "uint32
// length, byte type, byte[length - 1] contents"; 3.5: "byte
// SSH_AGENTC_REQUEST_IDENTITIES"; 6.1: its number is 11. The whole request
// is the five bytes 00 00 00 01 0b.
#[test]
fn the_listing_request_is_five_bytes() {
    assert_eq!(agent::request_identities(), [0, 0, 0, 1, 11]);
    assert_eq!(msg::REQUEST_IDENTITIES, 11);
}

// spec: SSH-AGENT:3.6:2 SSH-AGENT:3.6:3 SSH-AGENT:3.6:4 SSH-AGENT:3.6:5 SSH-AGENT:6.1:2 SSH-AGENT:3.3:1
// Draft, 3.6: "byte SSH_AGENTC_SIGN_REQUEST, string key blob, string data,
// uint32 flags"; 6.1: its number is 13. The length in front counts the
// type and the three fields; blob and data go out unchanged.
#[test]
fn the_signature_request_layout() {
    let data = b"\0\0\0\x20session-and-request";
    let sent = agent::sign_request(BLOB, data, 4).unwrap();
    let body = cat(&[&[13], &string(BLOB), &string(data), &[0, 0, 0, 4]]);
    assert_eq!(sent, cat(&[&u32be(body.len() as u32), &body]));
    assert_eq!(msg::SIGN_REQUEST, 13);
    // Empty data and an empty blob are still well-formed requests.
    assert_eq!(
        agent::sign_request(b"", b"", 0).unwrap(),
        [0, 0, 0, 13, 13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
}

// spec: SSH-AGENT:3.6.1:1 SSH-AGENT:3.6.1:2 SSH-AGENT:6.3:1 SSH-AGENT:6.3:2 SSH-AGENT:6.3:3 SSH-AGENT:6.3:4
// Draft, 3.6.1: "Two flags are currently defined for signature request
// messages: SSH_AGENT_RSA_SHA2_256 and SSH_AGENT_RSA_SHA2_512"; "These two
// flags are only valid for "ssh-rsa" keys"; 6.3: their values are 2 and 4,
// and "The flag value 1 is reserved". We send 0, 2 or 4: never both, never
// bit 1, never another bit.
#[test]
fn the_signature_flags() {
    assert_eq!(agent::RSA_SHA2_256, 2);
    assert_eq!(agent::RSA_SHA2_512, 4);
    assert_eq!(agent::signature_flags("rsa-sha2-256"), 2);
    assert_eq!(agent::signature_flags("rsa-sha2-512"), 4);
    for other in [
        "ssh-ed25519",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "ssh-rsa",
        "",
    ] {
        assert_eq!(agent::signature_flags(other), 0, "{other}");
    }
    for flags in [0, 2, 4] {
        let sent = agent::sign_request(BLOB, b"data", flags).unwrap();
        assert_eq!(sent[sent.len() - 4..], flags.to_be_bytes());
    }
    for flags in [1, 3, 5, 6, 7, 8, 0x8000_0000, u32::MAX] {
        assert_eq!(
            agent::sign_request(BLOB, b"data", flags)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput,
            "{flags}"
        );
    }
}

// spec: SSH-AGENT:3:4 SSH-AGENT:3:5
// Draft, 3: "byte type, byte[length - 1] contents". A reply has at least
// its type, so length 0 is refused; the draft names no maximum, ours is
// MAX_REPLY_LEN (256 KiB, OpenSSH's MAX_AGENT_REPLY_LEN): accepted at the
// limit, refused one above it, before any of the reply is read.
#[test]
fn the_reply_length_is_bounded() {
    assert_eq!(MAX_REPLY_LEN, 256 * 1024);
    assert_eq!(agent::reply_len([0, 0, 0, 1]).unwrap(), 1);
    assert_eq!(agent::reply_len([0, 4, 0, 0]).unwrap(), MAX_REPLY_LEN);
    for bad in [[0, 0, 0, 0], [0, 4, 0, 1], [0xff; 4], [0x80, 0, 0, 0]] {
        assert_eq!(
            agent::reply_len(bad).unwrap_err().kind(),
            ErrorKind::Malformed
        );
    }
    // A reply without a type byte does not parse either.
    assert_eq!(Reply::parse(&[]).unwrap_err().kind(), ErrorKind::Malformed);
}

// spec: SSH-AGENT:3.5:3 SSH-AGENT:3.5:4 SSH-AGENT:3.5:5 SSH-AGENT:3.5:6 SSH-AGENT:3.5:7 SSH-AGENT:3.5:9 SSH-AGENT:6.1:15
// Draft, 3.5: "byte SSH_AGENT_IDENTITIES_ANSWER, uint32 nkeys"; "Following
// the preamble are zero or more keys", each "string key blob, string
// comment". The blobs and comments come out byte for byte and in order;
// zero keys is a valid listing; a comment need not be UTF-8.
#[test]
fn the_identities_answer() {
    assert_eq!(msg::IDENTITIES_ANSWER, 12);
    let empty = Reply::parse(&[12, 0, 0, 0, 0]).unwrap();
    let mut ids = empty.into_identities().unwrap();
    assert!(ids.is_empty());
    assert_eq!(ids.next(), None);

    let answer = identities_answer(&[
        (BLOB, b"user@host"),
        (b"second blob", b""),
        (b"", b"\xff\xfe not utf-8"),
    ]);
    let ids = Reply::parse(&answer).unwrap().into_identities().unwrap();
    assert_eq!(ids.len(), 3);
    let all: Vec<Identity<'_>> = ids.collect();
    assert_eq!(all[0].key_blob, BLOB);
    assert_eq!(all[0].comment, b"user@host");
    assert_eq!(all[1].key_blob, b"second blob");
    assert_eq!(all[1].comment, b"");
    assert_eq!(all[2].key_blob, b"");
    assert_eq!(all[2].comment, b"\xff\xfe not utf-8");

    // Bytes after the last key are ignored.
    let mut longer = answer.clone();
    longer.extend_from_slice(b"more");
    assert_eq!(
        Reply::parse(&longer)
            .unwrap()
            .into_identities()
            .unwrap()
            .count(),
        3
    );
}

// spec: SSH-AGENT:3.5:5
// Draft, 3.5: ""nkeys" indicates the number of keys to follow". Fewer keys
// than announced is a protocol error, found before the listing is used; a
// count the reply cannot hold is refused before anything is walked;
// MAX_IDENTITIES (OpenSSH's MAX_AGENT_IDENTITIES) is our bound.
#[test]
fn the_key_count_must_match_the_keys() {
    let mut announces_three = identities_answer(&[(BLOB, b"a"), (BLOB, b"b")]);
    announces_three[4] = 3;
    assert_eq!(
        Reply::parse(&announces_three).unwrap_err().kind(),
        ErrorKind::Malformed
    );
    let huge = cat(&[&[12], &u32be(u32::MAX), &[0; 64]]);
    assert_eq!(
        Reply::parse(&huge).unwrap_err().kind(),
        ErrorKind::Malformed
    );
    assert_eq!(
        Reply::parse(&[12, 0, 0]).unwrap_err().kind(),
        ErrorKind::Malformed
    );

    let key: (&[u8], &[u8]) = (b"", b"");
    let at_limit = identities_answer(&vec![key; MAX_IDENTITIES]);
    assert!(at_limit.len() <= MAX_REPLY_LEN);
    assert_eq!(
        Reply::parse(&at_limit)
            .unwrap()
            .into_identities()
            .unwrap()
            .count(),
        MAX_IDENTITIES
    );
    let above = identities_answer(&vec![key; MAX_IDENTITIES + 1]);
    assert_eq!(
        Reply::parse(&above).unwrap_err().kind(),
        ErrorKind::Malformed
    );
}

// spec: SSH-AGENT:3.5:8 SSH-AGENT:3.3:2 RFC4252:7:12
// Draft, 3.5: ""key blob" is the standard public key encoding of the key".
// A listed blob of a type we do not use (a certificate, a security key, a
// DSA key) does not fail the listing: the codec hands it out, and the key
// parser refuses that one identity, which the caller skips. RFC 4252, 7:
// "The 'public key blob' may contain certificates": the one here is a
// real one (ssh-keygen signed it, `tests/data/keys/README.md`), so that
// what refuses it is its type and not a mistake in its encoding; the
// same goes for the key types we do not have. (The caller that skips is
// fsfast-sftp's, `src/ssh/auth.rs`.)
#[test]
fn an_identity_of_an_unknown_type_is_skipped_not_fatal() {
    let certificate = keys_common::data("openssh_ed25519.cert.blob");
    // The certificate is one for the key we do take, and well formed: a
    // nonce, the public key, and at its end the authority's key and
    // signature.
    let (plain, _) = keys_common::public("openssh_ed25519");
    let ed25519 = plain.blob().to_vec();
    let mut r = fsfast_ssh::wire::Reader::new(&certificate);
    assert_eq!(r.string().unwrap(), b"ssh-ed25519-cert-v01@openssh.com");
    assert_eq!(r.string().unwrap().len(), 32);
    assert_eq!(string(r.string().unwrap()), ed25519[4 + 11..]);
    // An sk-ssh-ed25519@openssh.com key: the public key and the
    // application string (PROTOCOL.u2f).
    let security_key = cat(&[
        &string(b"sk-ssh-ed25519@openssh.com"),
        &string(&[9; 32]),
        &string(b"ssh:"),
    ]);
    // ssh-dss: p, q, g, y (RFC 4253, 6.6).
    let dsa = cat(&[
        &string(b"ssh-dss"),
        &string(&[0x7f; 129]),
        &string(&[0x7f; 21]),
        &string(&[2]),
        &string(&[0x7f; 128]),
    ]);
    for (what, blob) in [
        ("a certificate", &certificate),
        ("a security key", &security_key),
        ("a DSA key", &dsa),
    ] {
        let e = PublicKey::from_blob(blob).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{what}: {e}");
        assert!(e.message().contains("key type"), "{what}: {e}");
    }
    assert_eq!(
        PublicKey::from_blob(b"garbage").unwrap_err().kind(),
        ErrorKind::Malformed
    );
    let answer = identities_answer(&[
        (&certificate, b"cert"),
        (&ed25519, b"plain"),
        (&security_key, b"sk"),
        (&dsa, b"dsa"),
        (b"garbage", b"junk"),
    ]);
    let listed: Vec<Identity<'_>> = Reply::parse(&answer)
        .unwrap()
        .into_identities()
        .unwrap()
        .collect();
    // The listing hands out all five, the certificate unchanged.
    assert_eq!(listed.len(), 5);
    assert_eq!(listed[0].key_blob, certificate);
    let usable: Vec<Vec<u8>> = listed
        .iter()
        .filter(|id| PublicKey::from_blob(id.key_blob).is_ok())
        .map(|id| id.comment.to_vec())
        .collect();
    assert_eq!(usable, [b"plain".to_vec()]);
}

// spec: SSH-AGENT:3.6:7 SSH-AGENT:6.1:16
// Draft, 3.6: "byte SSH_AGENT_SIGN_RESPONSE, string signature"; 6.1: its
// number is 14. The signature string comes out unchanged; bytes after it
// are ignored; a response whose string is cut off is malformed.
#[test]
fn the_signature_response() {
    assert_eq!(msg::SIGN_RESPONSE, 14);
    let signature = cat(&[&string(b"ssh-ed25519"), &string(&[5; 64])]);
    let response = cat(&[&[14], &string(&signature)]);
    assert_eq!(
        Reply::parse(&response).unwrap().into_signature().unwrap(),
        signature
    );
    let longer = cat(&[&response, b"x"]);
    assert_eq!(
        Reply::parse(&longer).unwrap().into_signature().unwrap(),
        signature
    );
    assert_eq!(
        Reply::parse(&response[..response.len() - 1])
            .unwrap_err()
            .kind(),
        ErrorKind::Malformed
    );
    // It is not a listing.
    assert!(Reply::parse(&response).unwrap().into_identities().is_none());
}

// spec: SSH-AGENT:2:6 SSH-AGENT:3.1:1 SSH-AGENT:3.1:2 SSH-AGENT:3.1:3 SSH-AGENT:3.1:4 SSH-AGENT:3.6:6 SSH-AGENT:6.1:13 SSH-AGENT:6.1:14 SSH-AGENT:6.1:17 SSH-AGENT:6.1:18 SSH-AGENT:6.1.1:1 SSH-AGENT:6.1.1:2 SSH-AGENT:6.1.1:3
// Draft, 2: "clients of the agent SHOULD be prepared to fail gracefully if
// any operation is refused"; 3.1: "On failure, the agent may reply with:
// byte SSH_AGENT_FAILURE" (5). SSH_AGENT_SUCCESS (6), the extension replies
// (28, 29), the numbers of the legacy protocol and of private use, and
// every other number answer neither of our requests: each parses to a
// value that says so, none is an error or a panic, and none yields
// identities or a signature.
#[test]
fn failure_and_unexpected_replies_are_values_not_errors() {
    assert_eq!((msg::FAILURE, msg::SUCCESS), (5, 6));
    assert_eq!((msg::EXTENSION_FAILURE, msg::EXTENSION_RESPONSE), (28, 29));
    assert_eq!(Reply::parse(&[5]).unwrap(), Reply::Failure);
    assert!(Reply::parse(&[5]).unwrap().into_identities().is_none());
    assert!(Reply::parse(&[5]).unwrap().into_signature().is_none());
    for number in 0..=255u8 {
        let bytes = [number, 0, 0, 0, 0];
        let reply = Reply::parse(&bytes).unwrap();
        match number {
            5 => assert_eq!(reply, Reply::Failure),
            12 => assert!(matches!(reply, Reply::Identities(_))),
            14 => assert_eq!(reply, Reply::Signature(b"")),
            other => {
                assert_eq!(reply, Reply::Unexpected(other));
                assert!(reply.clone().into_identities().is_none());
                assert!(reply.into_signature().is_none());
            }
        }
    }
    // The answer to the other request is not the answer to this one.
    let listing = Reply::parse(&[12, 0, 0, 0, 0]).unwrap();
    assert!(listing.into_signature().is_none());
}

// spec: none
// Our own bounds on what we send to an agent: the key blob and the data to
// sign are accepted at their limits and refused above them.
#[test]
fn requests_are_bounded() {
    let blob = vec![1; MAX_KEY_BLOB_LEN];
    let data = vec![2; MAX_SIGN_DATA_LEN];
    let sent = agent::sign_request(&blob, &data, 0).unwrap();
    assert_eq!(sent.len(), 4 + 1 + 4 + blob.len() + 4 + data.len() + 4);
    assert!(agent::sign_request(&[1; MAX_KEY_BLOB_LEN + 1], b"", 0).is_err());
    assert!(agent::sign_request(b"", &vec![2; MAX_SIGN_DATA_LEN + 1], 0).is_err());
}

// spec: none
// Our own robustness requirement: replies cut off at any byte are refused
// or parse to a shorter valid value, never panic.
#[test]
fn truncated_replies_are_refused() {
    let listing = identities_answer(&[(BLOB, b"one"), (b"blob two", b"two")]);
    for cut in 1..listing.len() {
        assert_eq!(
            Reply::parse(&listing[..cut]).unwrap_err().kind(),
            ErrorKind::Malformed,
            "cut at {cut}"
        );
    }
    let response = cat(&[&[14], &string(b"signature bytes")]);
    for cut in 1..response.len() {
        assert!(Reply::parse(&response[..cut]).is_err(), "cut at {cut}");
    }
}

proptest! {
    // spec: none
    // Our own robustness requirement: no reply makes the parser panic, and
    // a listing that parses yields exactly the announced number of keys.
    // Random bytes almost never are a listing, so half of the bodies are
    // one: well-formed entries with random contents, with a count that is
    // right, too large or too small, and sometimes cut short.
    #[test]
    fn arbitrary_replies_never_panic(
        number in prop_oneof![Just(5u8), Just(12u8), Just(14u8), any::<u8>()],
        body in proptest::collection::vec(any::<u8>(), 0..200),
        keys in proptest::collection::vec(
            (proptest::collection::vec(any::<u8>(), 0..40),
             proptest::collection::vec(any::<u8>(), 0..20)), 0..8),
        miscount in -2i64..=2,
        cut in proptest::option::weighted(0.3, any::<proptest::sample::Index>()),
        listing in any::<bool>(),
        header in any::<[u8; 4]>(),
    ) {
        let mut reply = vec![number];
        reply.extend_from_slice(&body);
        if let Ok(Reply::Identities(ids)) = Reply::parse(&reply) {
            let announced = ids.len();
            prop_assert_eq!(ids.count(), announced);
        }
        if listing {
            let count = (keys.len() as i64 + miscount).max(0) as u32;
            let mut reply = cat(&[&[12], &u32be(count)]);
            for (blob, comment) in &keys {
                reply.extend_from_slice(&string(blob));
                reply.extend_from_slice(&string(comment));
            }
            let whole = cut.is_none();
            if let Some(cut) = cut {
                reply.truncate(1 + cut.index(reply.len()));
            }
            match Reply::parse(&reply) {
                Ok(Reply::Identities(ids)) => {
                    // Never more entries than were written; all of them
                    // when the count is right and nothing was cut off;
                    // entries after the announced count are not read.
                    let announced = ids.len();
                    prop_assert!(announced <= keys.len());
                    prop_assert_eq!(announced, count as usize);
                    let read: Vec<_> = ids.map(|id| (id.key_blob.to_vec(), id.comment.to_vec())).collect();
                    prop_assert_eq!(&read[..], &keys[..announced]);
                }
                Ok(other) => prop_assert!(false, "a listing was read as {:?}", other),
                Err(e) => {
                    prop_assert_eq!(e.kind(), ErrorKind::Malformed);
                    // A whole listing with a count that its entries cover
                    // is not refused.
                    prop_assert!(!whole || count as usize > keys.len(), "{}", e);
                }
            }
        }
        if let Ok(len) = agent::reply_len(header) {
            prop_assert!((1..=MAX_REPLY_LEN).contains(&len));
        }
    }

    // spec: none
    // Our own robustness requirement: any listing we can write is read back
    // exactly.
    #[test]
    fn listings_round_trip(
        keys in proptest::collection::vec(
            (proptest::collection::vec(any::<u8>(), 0..40),
             proptest::collection::vec(any::<u8>(), 0..20)), 0..8),
    ) {
        let borrowed: Vec<(&[u8], &[u8])> =
            keys.iter().map(|(b, c)| (b.as_slice(), c.as_slice())).collect();
        let answer = identities_answer(&borrowed);
        let parsed: Vec<(&[u8], &[u8])> = Reply::parse(&answer)
            .unwrap()
            .into_identities()
            .unwrap()
            .map(|id| (id.key_blob, id.comment))
            .collect();
        prop_assert_eq!(parsed, borrowed);
    }
}
