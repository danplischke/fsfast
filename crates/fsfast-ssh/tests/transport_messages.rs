//! After the first key exchange: the transport's own messages, payloads
//! in both directions, rekeying, compression, limits and every way a
//! packet can be wrong, against a scripted server.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod transport_common;

use std::time::Duration;

use fsfast_ssh::transport::codec::Opened;
use fsfast_ssh::transport::{
    Config, DEFAULT_MAX_PACKET_LENGTH, DEFAULT_MAX_SEND_PAYLOAD, DisconnectReason,
    HARD_PACKET_LIMIT, MAX_DISCONNECT_DESCRIPTION, MAX_MAX_PACKET_LENGTH, MIN_MAX_PACKET_LENGTH,
    RECV_BUFFER_LEN, Random, Transport, TransportError, TransportErrorKind, TransportResult, msg,
};
use fsfast_ssh::wire::{self, Reader};
use proptest::prelude::*;
use transport_common::{Ev, Pipe, ServerLists, connected, expect_error, names, service_request};

fn pipe() -> Pipe {
    connected(Config::default(), ServerLists::default())
}

/// Every combination of cipher and MAC the transport has, as lists of a
/// scripted server.
fn every_cipher() -> Vec<ServerLists> {
    let mut out = Vec::new();
    for cipher in [
        "aes128-gcm@openssh.com",
        "aes256-gcm@openssh.com",
        "chacha20-poly1305@openssh.com",
    ] {
        out.push(ServerLists {
            cipher_c2s: cipher.into(),
            cipher_s2c: cipher.into(),
            ..ServerLists::default()
        });
    }
    for cipher in ["aes128-ctr", "aes192-ctr", "aes256-ctr"] {
        for mac in [
            "hmac-sha2-512-etm@openssh.com",
            "hmac-sha2-256-etm@openssh.com",
            "hmac-sha2-512",
            "hmac-sha2-256",
        ] {
            out.push(ServerLists {
                cipher_c2s: cipher.into(),
                cipher_s2c: cipher.into(),
                mac_c2s: mac.into(),
                mac_s2c: mac.into(),
                ..ServerLists::default()
            });
        }
    }
    out
}

fn string_message(number: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![number];
    wire::put_string(&mut out, data).unwrap();
    out
}

fn sent_disconnect(pipe: &mut Pipe) -> Option<(u32, Vec<u8>)> {
    pipe.client_sent()
        .iter()
        .find(|p| p[0] == msg::DISCONNECT)
        .map(|p| {
            let mut r = Reader::new(&p[1..]);
            let reason = r.u32().unwrap();
            let description = r.string().unwrap().to_vec();
            assert_eq!(r.string().unwrap(), b"", "language tag");
            assert!(r.is_empty());
            (reason, description)
        })
}

// ----- the transport's own messages ---------------------------------------

// spec: RFC4253:10:12 RFC4253:11:1 RFC4253:11.2:1 RFC4253:11.2:2 RFC4253:11.2:3 RFC4253:11.3:1 RFC4253:11.3:2 RFC4253:11.3:3 RFC4253:11.3:4 RFC4253:11.3:5 RFC4253:11.3:8 RFC4253:11.4:3 RFC4253:11.4:4 RFC4251:7:1 RFC4251:7:2 RFC4251:9.3.6:1 RFC4250:4.1:1 RFC4250:4.1.1:2 RFC4250:4.1.2:2 RFC4250:4.1.2:4
// RFC 4253, 11.2 to 11.4: SSH_MSG_IGNORE is dropped whatever it holds;
// SSH_MSG_DEBUG gives its flag and its message, unfiltered and with its
// line breaks, and never an answer or an error, even when malformed;
// SSH_MSG_UNIMPLEMENTED gives the sequence number it names. None of them
// reaches the caller as a payload.
#[test]
fn ignore_debug_and_unimplemented_are_handled_by_the_transport() {
    let mut p = pipe();
    assert_eq!(p.send(&string_message(2, b"whatever")).unwrap(), []);
    assert_eq!(p.send(&[2]).unwrap(), []);
    assert_eq!(p.send(&[2, 0xff, 0xff, 0xff, 0xff, 1]).unwrap(), []);

    let mut debug = vec![4, 1];
    wire::put_string(&mut debug, b"line one\r\nline \x1b[2Jtwo\xff").unwrap();
    wire::put_string(&mut debug, b"en").unwrap();
    assert_eq!(
        p.send(&debug).unwrap(),
        [Ev::Debug(true, b"line one\r\nline \x1b[2Jtwo\xff".to_vec())]
    );
    assert_eq!(
        p.send(&[4, 0, 0, 0, 0, 0]).unwrap(),
        [Ev::Debug(false, vec![])]
    );
    assert_eq!(p.send(&[4]).unwrap(), []);
    assert_eq!(p.send(&[4, 1, 0, 0, 0, 9, b'x']).unwrap(), []);

    assert_eq!(p.send(&[3, 0, 0, 1, 2]).unwrap(), [Ev::Unimplemented(258)]);
    expect_error(p.send(&[3, 0, 0]), TransportErrorKind::Protocol);
    // Nothing was sent in answer to any of them but the last.
    let sent = p.client_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][0], msg::DISCONNECT);
}

// spec: RFC4253:7.1:57 RFC4253:11.4:1 RFC4253:11.4:2 RFC4253:11.4:4 RFC4253:12:9 RFC8308:3.2:10 RFC4251:7:1 RFC4251:7:2 RFC4251:7:3 RFC4251:7:4 RFC4250:4.1:1 RFC4250:4.1.1:1 RFC4250:4.1.1:2 RFC4250:4.1.1:3 RFC4250:4.1.2:3 RFC4250:4.1.1:4
// RFC 4253, 11.4: "An implementation MUST respond to all unrecognized
// messages with an SSH_MSG_UNIMPLEMENTED message in the order in which
// the messages were received", naming the packet's sequence number, and
// ignore them otherwise. Unrecognised are the numbers below 50 that
// nothing defines, SSH_MSG_NEWCOMPRESS (RFC 8308, which we do not use),
// and 30 to 49 while no key exchange runs.
#[test]
fn unrecognised_messages_are_answered_with_unimplemented_in_order() {
    let mut p = pipe();
    // Strict key exchange: the server's next sequence number is 0.
    for (sequence, number) in [0u8, 8, 9, 19, 22, 29, 30, 49].into_iter().enumerate() {
        assert_eq!(p.send(&[number, 1, 2]).unwrap(), [], "message {number}");
        assert_eq!(p.client_sent(), [vec![3, 0, 0, 0, sequence as u8]]);
    }
    // Two at once: two answers, in order.
    let mut bytes = p.server.packet(&[9]);
    bytes.extend(p.server.packet(&[22]));
    assert_eq!(p.deliver(&bytes).unwrap(), []);
    assert_eq!(p.client_sent(), [vec![3, 0, 0, 0, 8], vec![3, 0, 0, 0, 9]]);
    // The connection is as before.
    assert_eq!(p.send(&[6, 1]).unwrap(), [Ev::Payload(10, vec![6, 1])]);
    // The caller answers for the numbers it owns.
    p.client.send_unimplemented(10).unwrap();
    assert_eq!(p.client_sent(), [vec![3, 0, 0, 0, 10]]);
}

// spec: RFC4253:11.1:1 RFC4253:11.1:2 RFC4253:11.1:3 RFC4253:11.1:4 RFC4253:11.1:5 RFC4253:11.1:6 RFC4253:11.1:9 RFC4253:11.1:10 RFC4253:11.1:13 RFC4253:11.1:16 RFC4253:11.1:19 RFC4253:11.1:21 RFC4253:11.1:24 RFC4253:11.1:25 RFC4253:11.1:27 RFC4250:4.1.2:1 RFC4250:4.2:1 RFC4250:4.2:2 RFC4250:4.2.1:1 RFC4250:4.2.2:1 RFC4250:4.2.2:2 RFC4250:4.2.2:3 RFC4250:4.2.2:4 RFC4250:4.2.2:5 RFC4250:4.2.2:6 RFC4250:4.2.2:7 RFC4250:4.2.2:8 RFC4250:4.2.2:9 RFC4250:4.2.2:10 RFC4250:4.2.2:11 RFC4250:4.2.2:12 RFC4250:4.2.2:13 RFC4250:4.2.2:14 RFC4250:4.2.2:15 RFC4250:4.2.3:3
// RFC 4253, 11.1: a received SSH_MSG_DISCONNECT ends the connection: the
// reason code is kept as a number whatever its value (the codes we never
// send, and codes outside the table), the description is handed on as
// the bytes that came (for the caller to filter), cut to our limit; a
// message that stops before the language tag is taken too. Nothing after
// it is accepted, and nothing is sent in answer.
#[test]
fn a_received_disconnect_is_final_and_carries_reason_and_description() {
    for reason in [1u32, 2, 4, 7, 10, 11, 12, 15, 0, 16, 0xfe00_0000, u32::MAX] {
        let mut p = pipe();
        let mut message = vec![1];
        message.extend_from_slice(&reason.to_be_bytes());
        wire::put_string(&mut message, b"bye\x1b[31m\r\n\xff").unwrap();
        wire::put_string(&mut message, b"en").unwrap();
        let mut bytes = p.server.packet(&message);
        // A payload right behind it in the same read.
        bytes.extend(p.server.packet(&[94, 0, 0, 0, 0, 0, 0, 0, 1, b'x']));
        let e = expect_error(p.deliver(&bytes), TransportErrorKind::Disconnected);
        assert_eq!(e.reason(), Some(DisconnectReason(reason)));
        assert_eq!(e.description(), b"bye\x1b[31m\r\n\xff");
        assert!(!e.message().contains('\x1b'));
        assert!(p.client.output().is_empty(), "an answer to DISCONNECT");
        expect_error(p.deliver(&[]), TransportErrorKind::Disconnected);
        assert_eq!(
            p.client
                .send_payload(&service_request())
                .unwrap_err()
                .kind(),
            TransportErrorKind::Disconnected
        );
    }
    assert_eq!(DisconnectReason(11).name(), Some("BY_APPLICATION"));
    assert_eq!(DisconnectReason(16).name(), None);

    // Cut short at every point: the reason code is the one that was
    // there to read, or 0 when it was not, and the description what was
    // complete.
    for (message, reason, description) in [
        (&[1u8][..], 0, &b""[..]),
        (&[1, 0, 0], 0, b""),
        (&[1, 0, 0, 0, 11], 11, b""),
        (&[1, 0, 0, 0, 11, 0, 0, 0, 2, b'o'], 11, b""),
        (&[1, 0, 0, 0, 11, 0, 0, 0, 2, b'o', b'k'], 11, b"ok"),
    ] {
        let mut p = pipe();
        let e = expect_error(p.send(message), TransportErrorKind::Disconnected);
        assert_eq!(e.reason().unwrap().0, reason, "{message:?}");
        assert_eq!(e.description(), description, "{message:?}");
    }
    // A long description is cut, not refused.
    let mut p = pipe();
    let mut message = vec![1, 0, 0, 0, 2];
    wire::put_string(&mut message, &vec![b'd'; MAX_DISCONNECT_DESCRIPTION + 1]).unwrap();
    let e = expect_error(p.send(&message), TransportErrorKind::Disconnected);
    assert_eq!(e.description().len(), MAX_DISCONNECT_DESCRIPTION);
}

// spec: RFC4253:11.1:1 RFC4253:11.1:4 RFC4253:11.1:7 RFC4253:11.1:8 RFC4253:11.1:20 RFC4253:11.1:22 RFC4253:11.1:23 RFC4250:4.1.2:1 RFC4250:4.2.1:1
// RFC 4253, 11.1: our SSH_MSG_DISCONNECT is the reason code, a
// description and an empty language tag; "The sender MUST NOT send or
// receive any data after this message": every later call fails and
// input is not looked at.
#[test]
fn our_disconnect_closes_the_transport() {
    for reason in [
        DisconnectReason::BY_APPLICATION,
        DisconnectReason::PROTOCOL_ERROR,
        DisconnectReason::AUTH_CANCELLED_BY_USER,
        DisconnectReason::NO_MORE_AUTH_METHODS_AVAILABLE,
    ] {
        let mut p = pipe();
        p.client.disconnect(reason, "closing").unwrap();
        assert_eq!(
            sent_disconnect(&mut p),
            Some((reason.0, b"closing".to_vec()))
        );
        let e = p.client.send_payload(&service_request()).unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::Closed);
        assert_eq!(
            p.client.disconnect(reason, "again").unwrap_err().kind(),
            TransportErrorKind::Closed
        );
        assert!(p.client.output().is_empty());
        // A packet from the server is not processed any more.
        expect_error(p.send(&[6, 1]), TransportErrorKind::Closed);
        assert!(p.client.output().is_empty());
    }
    // Also in the middle of the first key exchange, in clear.
    let mut p = Pipe::new(Config::default(), ServerLists::default());
    p.exchange_kexinit().unwrap();
    p.client
        .disconnect(DisconnectReason::BY_APPLICATION, "")
        .unwrap();
    assert_eq!(sent_disconnect(&mut p), Some((11, vec![])));
}

// spec: RFC4253:7.3:2 OPENSSH-PROTOCOL:1.9:1 OPENSSH-PROTOCOL:1.9:2 OPENSSH-PROTOCOL:1.9:3 OPENSSH-PROTOCOL:1.9:4 OPENSSH-PROTOCOL:1.9:5 OPENSSH-PROTOCOL:1.9:6 OPENSSH-PROTOCOL:1.9:7 OPENSSH-PROTOCOL:1.9:8
// OpenSSH PROTOCOL 1.9: SSH2_MSG_PING (192) is answered with
// SSH2_MSG_PONG (193) carrying the same data, empty or not, in order,
// and after NEWKEYS when a key exchange is running. A PING that is not
// one string is a protocol error; a PONG nobody asked for is ignored.
#[test]
fn ping_is_answered_with_pong_in_order_and_after_a_running_key_exchange() {
    let mut p = pipe();
    let long = vec![0u8; 255];
    for data in [&b""[..], b"abc", &long] {
        assert_eq!(p.send(&string_message(192, data)).unwrap(), []);
        assert_eq!(p.client_sent(), [string_message(193, data)]);
    }
    let mut bytes = p.server.packet(&string_message(192, b"1"));
    bytes.extend(p.server.packet(&string_message(192, b"2")));
    p.deliver(&bytes).unwrap();
    assert_eq!(
        p.client_sent(),
        [string_message(193, b"1"), string_message(193, b"2")]
    );
    assert_eq!(p.send(&string_message(193, b"unasked")).unwrap(), []);
    assert!(p.client.output().is_empty());

    // During a key exchange of ours the PONG waits for our NEWKEYS.
    p.client.rekey().unwrap();
    assert_eq!(p.send(&string_message(192, b"late")).unwrap(), []);
    let before = p.client_sent();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0][0], msg::KEXINIT);
    p.client_kexinit = before[0].clone();
    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    p.send(&kexinit).unwrap();
    let init = p.client_sent().remove(0);
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    p.send(&reply).unwrap();
    assert_eq!(p.client_sent(), [vec![21], string_message(193, b"late")]);

    for bad in [&[192u8][..], &[192, 0, 0, 0, 2, 1], &[192, 0, 0, 0, 0, 9]] {
        let mut p = pipe();
        expect_error(p.send(bad), TransportErrorKind::Protocol);
    }
}

fn ext_info(extensions: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = vec![7];
    out.extend_from_slice(&(extensions.len() as u32).to_be_bytes());
    for (name, value) in extensions {
        wire::put_string(&mut out, name).unwrap();
        wire::put_string(&mut out, value).unwrap();
    }
    out
}

// spec: RFC8308:2.2:1 RFC8308:2.3:2 RFC8308:2.3:3 RFC8308:2.3:4 RFC8308:2.3:5 RFC8308:2.4:3 RFC8308:2.4:6 RFC8308:2.4:8 RFC8308:2.4:10 RFC8308:2.5:1 RFC8308:2.5:4 RFC8308:2.5:5 RFC8308:2.5:6 RFC8308:2.5:7 RFC8308:2.5:8 RFC8308:2.5:9 RFC8308:3.1:1 RFC8308:3.2:1 RFC8308:3.2:4 RFC8308:3.2:5 OPENSSH-PROTOCOL:1.9:9 OPENSSH-PROTOCOL:1.9:10 OPENSSH-PROTOCOL:1.11:1 RFC9142:3.5:1
// RFC 8308, 2.3 to 2.5 and 3.1: SSH_MSG_EXT_INFO is accepted after the
// first NEWKEYS and again later before authentication succeeds, and is
// not required. "server-sig-algs" is found wherever it stands; every
// other extension is skipped whatever its value holds (the value of the
// "delay-compression" example, null bytes, an empty value, a value that
// fills the largest packet); a later message replaces the earlier one as
// a whole. A count that does not fit and bytes left over are refused.
#[test]
fn ext_info_gives_server_sig_algs_and_skips_everything_else() {
    let mut p = pipe();
    assert_eq!(p.client.server_sig_algs(), None);

    // RFC 8308, 3.2: the example value of delay-compression.
    let example: &[u8] = &[
        0, 0, 0, 7, b'f', b'o', b'o', b',', b'b', b'a', b'r', 0, 0, 0, 7, b'b', b'a', b'r', b',',
        b'b', b'a', b'z',
    ];
    // With the other extension this fills the largest packet we accept
    // to within a hundred bytes.
    let big = vec![0xffu8; 262_000];
    let algs: &[u8] = b"ssh-ed25519,rsa-sha2-512,sk-x@example.com";
    for extensions in [
        vec![(&b"server-sig-algs"[..], algs)],
        vec![
            (&b"delay-compression"[..], example),
            (b"server-sig-algs", algs),
        ],
        vec![
            (&b"server-sig-algs"[..], algs),
            (b"no-flow-control", b"p"),
            (b"x\xff\0", b"\0\0\0"),
        ],
        vec![
            (&b"ping@openssh.com"[..], &b"0"[..]),
            (b"server-sig-algs", algs),
            (b"elevation", b""),
        ],
        vec![
            (&b"big@example.com"[..], &big[..]),
            (b"server-sig-algs", algs),
        ],
    ] {
        assert_eq!(p.send(&ext_info(&extensions)).unwrap(), [Ev::ExtInfo]);
        assert_eq!(
            p.client.server_sig_algs().unwrap(),
            names(&["ssh-ed25519", "rsa-sha2-512", "sk-x@example.com"])
        );
    }
    // Empty value: an empty list. No server-sig-algs: none, the earlier
    // one is forgotten.
    assert_eq!(
        p.send(&ext_info(&[(b"server-sig-algs", b"")])).unwrap(),
        [Ev::ExtInfo]
    );
    assert_eq!(p.client.server_sig_algs().unwrap(), Vec::<String>::new());
    assert_eq!(
        p.send(&ext_info(&[(b"other", b"x")])).unwrap(),
        [Ev::ExtInfo]
    );
    assert_eq!(p.client.server_sig_algs(), None);
    assert_eq!(p.send(&ext_info(&[])).unwrap(), [Ev::ExtInfo]);
    assert!(p.client.output().is_empty(), "an answer to EXT_INFO");

    // Directly before SSH_MSG_USERAUTH_SUCCESS: taken. After it: ignored.
    assert_eq!(
        p.send(&ext_info(&[(b"server-sig-algs", b"a")])).unwrap(),
        [Ev::ExtInfo]
    );
    assert_eq!(p.send(&[52]).unwrap().len(), 1);
    assert_eq!(
        p.send(&ext_info(&[(b"server-sig-algs", b"b")])).unwrap(),
        []
    );
    assert_eq!(p.client.server_sig_algs().unwrap(), names(&["a"]));

    // Malformed.
    let mut too_many = ext_info(&[(b"a", b"b")]);
    too_many[1..5].copy_from_slice(&2u32.to_be_bytes());
    let mut huge_count = ext_info(&[]);
    huge_count[1..5].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut trailing = ext_info(&[(b"a", b"b")]);
    trailing.push(0);
    for bad in [
        too_many,
        huge_count,
        trailing,
        vec![7],
        vec![7, 0, 0, 0, 1, 0, 0, 0, 9],
    ] {
        let mut p = pipe();
        let e = expect_error(p.send(&bad), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2);
    }
}

// ----- payloads -------------------------------------------------------------

// spec: RFC4253:7.1:53 RFC4253:10:12 RFC4253:12:5 RFC4253:12:6 RFC8308:2.2:3 RFC8308:2.3:1 RFC8308:2.4:1 RFC8308:2.4:8 RFC8308:2.4:9 RFC8308:3.4:1 RFC8308:3.1:4 RFC8308:3.2:1 RFC8308:3.2:10 OPENSSH-PROTOCOL:1.11:2 RFC4250:4.1.2:5 RFC4250:4.1.2:6
// RFC 4253, 10: the service request (5) and its accept (6) pass through
// the transport as payloads, like everything from 50 upward; a request
// given before the first key exchange is done is sent directly after our
// first NEWKEYS, so nothing of a higher layer leaves before keys exist,
// and no SSH_MSG_EXT_INFO of ours comes between (RFC 8308: we send none).
// Messages the transport owns are not the caller's to send.
#[test]
fn payloads_pass_through_and_the_first_one_follows_newkeys() {
    let mut p = Pipe::new(Config::default(), ServerLists::default());
    p.client.send_payload(&service_request()).unwrap();
    assert!(p.client.is_holding_payloads());
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    p.send(&reply).unwrap();
    assert_eq!(p.client_sent(), [vec![21], service_request()]);
    let newkeys = p.server.newkeys();
    p.deliver(&newkeys).unwrap();
    assert!(!p.client.is_holding_payloads());

    let accept = string_message(6, b"ssh-userauth");
    assert_eq!(p.send(&accept).unwrap(), [Ev::Payload(0, accept.clone())]);
    for number in [5u8, 50, 51, 80, 94, 100, 191, 194, 255] {
        let payload = vec![number, 9, 8, 7];
        assert_eq!(p.send(&payload).unwrap().len(), 1, "message {number}");
        p.client.send_payload(&payload).unwrap();
        assert_eq!(p.client_sent(), [payload]);
    }
    for owned in [0u8, 1, 2, 3, 4, 7, 8, 20, 21, 30, 31, 49, 192, 193] {
        let e = p.client.send_payload(&[owned, 0]).unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::Usage, "message {owned}");
    }
    assert_eq!(
        p.client.send_payload(&[]).unwrap_err().kind(),
        TransportErrorKind::Usage
    );
    // A usage error is not final.
    p.client.send_payload(&[80]).unwrap();
    assert_eq!(p.client_sent(), [vec![80]]);
    // Built in place.
    p.client
        .send_payload_with(|payload| {
            payload.push(94);
            payload.put_u32(7);
            payload.extend_from_slice(b"data");
            assert_eq!(payload.len(), 9);
            payload.as_mut_slice()[1] = 1;
        })
        .unwrap();
    assert_eq!(
        p.client_sent(),
        [vec![94, 1, 0, 0, 7, b'd', b'a', b't', b'a']]
    );
    let e = p
        .client
        .send_payload_with(|payload| payload.push(21))
        .unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::Usage);
    assert!(p.client.output().is_empty());
}

// spec: OPENSSH-PROTOCOL:1.10:7
// Our own rule, from RFC 4253, 7.1 ("it MUST NOT send any messages other
// than" key exchange ones, which binds the server too) and the Terrapin
// attack: a message of a higher layer before the first NEWKEYS of the
// server is never delivered.
#[test]
fn nothing_of_a_higher_layer_is_accepted_before_the_first_newkeys() {
    for strict in [true, false] {
        for number in [5u8, 6, 50, 52, 80, 94] {
            let lists = if strict {
                ServerLists::default()
            } else {
                ServerLists::not_strict()
            };
            let mut p = Pipe::new(Config::default(), lists);
            p.exchange_kexinit().unwrap();
            let kind = if strict {
                TransportErrorKind::KeyExchange
            } else {
                TransportErrorKind::Protocol
            };
            expect_error(p.send(&[number, 0, 0, 0, 0]), kind);
            assert!(!p.client.is_authenticated());
        }
    }
}

// spec: RFC4253:6:5 RFC4253:6:18 RFC4253:6:21 RFC4253:6.1:1 RFC4253:6.1:2 RFC4253:6.1:3 RFC4253:6.1:5 RFC4253:6.4:16 RFC5647:5.2:1 RFC5647:6.1:2 RFC5647:6.1:6 RFC5647:6.2:2 RFC5647:6.2:6 RFC5647:7.3:1 OPENSSH-CHACHA:4:1 OPENSSH-CHACHA:5:2
// RFC 4253, 6.1: with every cipher and MAC a payload of 32768 bytes is
// received, and one that makes a packet of 35000 bytes in all, and the
// largest packet_length we accept (OpenSSH's 256 KiB); a packet_length
// one block above that limit, or below the smallest possible, or not a
// multiple of the block, is refused when its length field is read:
// before the rest is waited for and without the receive buffer growing.
#[test]
fn packet_lengths_at_the_limits_with_every_cipher() {
    for lists in every_cipher() {
        let what = format!("{} {}", lists.cipher_s2c, lists.mac_s2c);
        let aead = !lists.cipher_s2c.contains("ctr");
        let etm = lists.mac_s2c.contains("etm");
        let tag = if aead {
            16
        } else if lists.mac_s2c.contains("512") {
            64
        } else {
            32
        };
        let block = if lists.cipher_s2c.contains("chacha") {
            8
        } else {
            16
        };
        let outside = aead || etm;
        let mut p = connected(Config::default(), lists.clone());

        let mut payload = vec![94u8; 32768];
        assert_eq!(
            p.send(&payload).unwrap(),
            [Ev::Payload(0, payload.clone())],
            "{what}"
        );

        // 35000 bytes in all: 4 + packet_length + tag.
        let packet_length = 35000 - 4 - tag;
        let counted = if outside {
            packet_length
        } else {
            packet_length + 4
        };
        if counted % block == 0 {
            payload.resize(packet_length - 1 - 4 - (block - 4 % block) % block, 94);
        } else {
            // Not reachable exactly with this block size: the nearest
            // below.
            let counted = counted - counted % block;
            let packet_length = if outside { counted } else { counted - 4 };
            payload.resize(packet_length - 1 - block, 94);
        }
        let packet = p.server.packet(&payload);
        assert!(
            packet.len() <= 35000 && packet.len() + block > 35000,
            "{what}: {}",
            packet.len()
        );
        assert_eq!(p.deliver(&packet).unwrap().len(), 1, "{what}");

        // The largest packet_length: exactly the limit (a multiple of 16).
        let max = DEFAULT_MAX_PACKET_LENGTH as usize;
        let packet_length = if outside { max } else { max - 4 };
        let padding = if block == 8 { 8 } else { 16 };
        payload.resize(packet_length - 1 - padding, 94);
        let packet = p.server.packet(&payload);
        assert_eq!(packet.len(), 4 + packet_length + tag, "{what}");
        assert_eq!(
            p.deliver(&packet).unwrap(),
            [Ev::Payload(2, payload.clone())],
            "{what}"
        );
        // The buffer grew to hold that packet and no further: the room
        // it offers is within one packet of the largest size.
        let room = p.client.recv_buf().len();
        assert!(
            room <= max + 4 + tag,
            "{what}: {room} bytes of room after a packet of {}",
            packet.len()
        );

        // One block more: refused from the first bytes alone.
        payload.resize(payload.len() + block, 94);
        let packet = p.server.packet(&payload);
        let e = expect_error(p.deliver(&packet[..16]), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2, "{what}");
        assert!(e.message().contains("packet length"), "{e}");
    }
}

// spec: RFC4253:6:1 RFC4253:6:16 RFC4253:6:18 RFC4253:6:20 RFC4253:6.1:5
// RFC 4253, 6.1: a hostile length does not make us allocate. A fresh
// transport that is told a packet of 2^32 - 1 bytes follows fails at the
// length; the receive buffer is as large as it was.
#[test]
fn a_hostile_packet_length_is_refused_before_anything_is_buffered() {
    for length in [
        u32::MAX,
        0x7fff_fff8,
        DEFAULT_MAX_PACKET_LENGTH + 4,
        0,
        4,
        5,
        7,
        13,
    ] {
        let mut p = Pipe::new(Config::default(), ServerLists::default());
        p.deliver(b"SSH-2.0-x\r\n").unwrap();
        let room = p.client.recv_buf().len();
        assert_eq!(room, RECV_BUFFER_LEN);
        let mut bytes = length.to_be_bytes().to_vec();
        bytes.extend_from_slice(&[4, 20, 0, 0]);
        let e = expect_error(p.deliver(&bytes), TransportErrorKind::Protocol);
        assert!(e.message().contains("packet length"), "{length}: {e}");
        assert!(p.client.recv_buf().len() <= RECV_BUFFER_LEN);
    }
}

fn clear_packet(payload: &[u8], padding: u8, total_padding: usize) -> Vec<u8> {
    let mut out = ((1 + payload.len() + total_padding) as u32)
        .to_be_bytes()
        .to_vec();
    out.push(padding);
    out.extend_from_slice(payload);
    out.extend(std::iter::repeat_n(0xaa, total_padding));
    out
}

// spec: RFC4253:6:2 RFC4253:6:3 RFC4253:6:4 RFC4253:6:7 RFC4253:6:11 RFC4253:6:13 RFC4253:11.1:11 RFC5647:5.2:2 RFC5647:7.2:7 RFC4251:9.3.5:1 RFC4251:9.3.6:1
// RFC 4253, 6: padding_length is one byte after the length; "There MUST
// be at least four bytes of padding", at most 255; the payload is
// packet_length - padding_length - 1 bytes and what follows it is
// discarded unread. A padding_length below four, or one that leaves no
// payload, is a protocol error.
#[test]
fn padding_lengths_at_the_limits() {
    let start = || {
        let mut p = Pipe::new(Config::default(), ServerLists::not_strict());
        p.deliver(b"SSH-2.0-x\r\n").unwrap();
        p
    };
    // 4 and 255 bytes of padding: taken (the payload is SSH_MSG_IGNORE).
    for padding in [4usize, 12, 255] {
        let payload = vec![2u8; (8 - (5 + padding) % 8) % 8 + 8];
        let mut p = start();
        // What the client sent before (its KEXINIT) is taken first, so
        // that what is left is its answer to the packet: none.
        let before = p.client_sent();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0][0], 20);
        assert_eq!(
            p.deliver(&clear_packet(&payload, padding as u8, padding))
                .unwrap(),
            []
        );
        assert_eq!(p.client_sent(), Vec::<Vec<u8>>::new(), "padding {padding}");
    }
    // A payload that is read to its last byte and no further: DEBUG.
    let mut debug = vec![4, 1];
    wire::put_string(&mut debug, b"0123456789abc").unwrap();
    wire::put_string(&mut debug, b"").unwrap();
    assert_eq!(debug.len(), 23);
    let mut p = start();
    assert_eq!(
        p.deliver(&clear_packet(&debug, 4, 4)).unwrap(),
        [Ev::Debug(true, b"0123456789abc".to_vec())]
    );
    // Fewer than four bytes of padding in a packet that is otherwise in
    // order: a packet_length of 12 (at least the minimum, the whole a
    // multiple of the block) and a payload (SSH_MSG_IGNORE) of 11 to 8
    // bytes, so that the padding length is the only thing wrong.
    for padding in 0usize..4 {
        let payload = vec![2u8; 11 - padding];
        let bytes = clear_packet(&payload, padding as u8, padding);
        assert_eq!(bytes.len(), 16);
        assert_eq!(bytes[..4], [0, 0, 0, 12]);
        let mut p = start();
        let e = expect_error(p.deliver(&bytes), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2, "padding {padding}");
        assert!(e.message().contains("padding length"), "{padding}: {e}");
    }
    // A padding length that covers the payload; one that points past the
    // packet.
    for (padding, total) in [(11u8, 11usize), (12, 11), (255, 11)] {
        let payload = [2u8; 0];
        let mut p = start();
        let bytes = clear_packet(&payload, padding, total + (8 - (5 + total) % 8) % 8);
        assert_eq!(bytes[..4], [0, 0, 0, 12]);
        let e = expect_error(p.deliver(&bytes), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2, "padding {padding}");
        assert!(e.message().contains("padding length"), "{padding}: {e}");
    }
}

// spec: RFC4253:6:14 RFC4253:6:16 RFC4253:6:18 RFC4253:6.4:1 RFC4253:6.4:5 RFC4253:11.1:14 RFC5647:4.2:1 RFC5647:7.2:4 RFC5647:7.2:8 RFC5647:7.3:1 OPENSSH-PROTOCOL:1.5:4 RFC4251:9.3.3:3 RFC4251:9.3.5:1 OPENSSH-CHACHA:4:3 OPENSSH-CHACHA:4:4 RFC4253:4:1
// RFC 4253, 6.4: the MAC covers the sequence number and the whole
// packet. With every cipher and MAC, a packet with one bit changed
// anywhere (length, padding length, payload, padding, MAC or tag), a
// packet replayed and a packet out of order is refused, no payload is
// delivered, the server is told with MAC_ERROR (5) (or PROTOCOL_ERROR
// when the changed bit makes the length invalid), and the connection is
// dead.
#[test]
fn a_changed_or_replayed_packet_kills_the_connection_with_every_cipher() {
    for lists in every_cipher() {
        let what = format!("{} {}", lists.cipher_s2c, lists.mac_s2c);
        let payload = [94u8, 0, 0, 0, 1, 0, 0, 0, 4, b'd', b'a', b't', b'a'];
        let len = connected(Config::default(), lists.clone())
            .server
            .packet(&payload)
            .len();
        for position in 0..len {
            let mut p = connected(Config::default(), lists.clone());
            let mut packet = p.server.packet(&payload);
            packet[position] ^= 0x04;
            let result = p.deliver(&packet);
            let e = match result {
                Err(e) => e,
                // A changed length that asks for more bytes: give them.
                Ok(events) => {
                    assert_eq!(events, [], "{what} at {position}");
                    let more = vec![0u8; 2048];
                    p.deliver(&more)
                        .expect_err(&format!("{what} at {position}"))
                }
            };
            let expected = match e.kind() {
                TransportErrorKind::Integrity => 5,
                TransportErrorKind::Protocol if position < 4 => 2,
                other => panic!("{what} at {position}: {other:?} {e}"),
            };
            assert_eq!(e.reason().unwrap().0, expected);
            // The server is told, under the keys in use, and then nothing.
            let sent = p.client_sent();
            assert_eq!(sent.len(), 1, "{what}");
            assert_eq!(sent[0][..5], [1, 0, 0, 0, expected as u8]);
            expect_error(p.send(&payload), e.kind());
            assert!(p.client.output().is_empty());
        }

        // The same packet twice, and two packets in the wrong order.
        let mut p = connected(Config::default(), lists.clone());
        let packet = p.server.packet(&payload);
        assert_eq!(p.deliver(&packet).unwrap().len(), 1);
        let e = p.deliver(&packet).unwrap_err();
        assert!(
            matches!(
                e.kind(),
                TransportErrorKind::Integrity | TransportErrorKind::Protocol
            ),
            "{what}"
        );
        let mut p = connected(Config::default(), lists.clone());
        let first = p.server.packet(&payload);
        let second = p.server.packet(&payload);
        let e = p.deliver(&second).unwrap_err();
        assert!(
            matches!(
                e.kind(),
                TransportErrorKind::Integrity | TransportErrorKind::Protocol
            ),
            "{what}"
        );
        let _ = first;
    }
}

// ----- rekeying -------------------------------------------------------------

// spec: RFC4253:7.1:51 RFC4253:7.1:52 RFC4253:7.1:55 RFC4253:7.1:58 RFC4253:7.3:3 RFC4253:9:1 RFC4253:9:5 RFC4253:9:6 RFC4253:9:14 RFC4253:11.2:4 RFC4251:9.3.9:1
// RFC 4253, 7.1: between our KEXINIT and our NEWKEYS we send nothing but
// key exchange messages and the transport's generic ones; payloads given
// meanwhile are held back and go out right after NEWKEYS, in order.
// Until the server's KEXINIT arrives its payloads are still delivered.
#[test]
fn payloads_are_held_back_while_our_key_exchange_runs() {
    let mut p = pipe();
    p.client.rekey().unwrap();
    // A second request while one is running does nothing.
    p.client.rekey().unwrap();
    let sent = p.client_sent();
    assert_eq!(sent.len(), 1, "one KEXINIT");
    p.client_kexinit = sent[0].clone();

    for i in 0..100u8 {
        assert_eq!(
            p.send(&[94, i]).unwrap(),
            [Ev::Payload(u32::from(i), vec![94, i])]
        );
    }
    for i in 0..5u8 {
        p.client.send_payload(&[80, i]).unwrap();
    }
    assert!(p.client.held_payload_bytes() > 0);
    // IGNORE is a generic transport message: it goes out at once.
    p.client.send_ignore(b"pad").unwrap();
    assert_eq!(p.client_sent(), [string_message(2, b"pad")]);

    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    assert_eq!(p.send(&kexinit).unwrap(), []);
    let init = p.client_sent();
    assert_eq!(init.len(), 1);
    assert_eq!(init[0][0], 30);
    p.client.send_payload(&[80, 5]).unwrap();
    assert!(p.client.output().is_empty());
    let reply = p.server.ecdh_reply(
        &p.client_kexinit.clone(),
        &p.server_kexinit.clone(),
        &init[0],
    );
    assert_eq!(
        p.send(&reply).unwrap(),
        [],
        "the same host key is not asked about"
    );
    let mut expected = vec![vec![21]];
    expected.extend((0..6u8).map(|i| vec![80, i]));
    assert_eq!(p.client_sent(), expected);
    assert_eq!(p.client.held_payload_bytes(), 0);
    let newkeys = p.server.newkeys();
    assert_eq!(p.deliver(&newkeys).unwrap(), [Ev::KexDone]);
}

// spec: RFC4253:9:2 RFC4253:9:4 RFC4251:7:3 RFC4250:4.1.1:3
// RFC 4253, 9: "a party MUST respond with its own SSH_MSG_KEXINIT" to
// the other's, and ours is the first thing sent after it; when both
// start at once each KEXINIT is the answer to the other and no third one
// is sent.
#[test]
fn a_key_exchange_started_by_the_server_or_by_both() {
    let mut p = pipe();
    p.client.send_payload(&[80, 1]).unwrap();
    p.client_sent();
    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    p.send(&kexinit).unwrap();
    let sent = p.client_sent();
    assert_eq!(sent.iter().map(|m| m[0]).collect::<Vec<_>>(), [20, 30]);

    // Both at once.
    let mut p = pipe();
    p.client.rekey().unwrap();
    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    p.send(&kexinit).unwrap();
    let sent = p.client_sent();
    assert_eq!(sent.iter().map(|m| m[0]).collect::<Vec<_>>(), [20, 30]);
    p.client_kexinit = sent[0].clone();
    let events = p.finish_kex(&sent[1]).unwrap();
    assert_eq!(events, [Ev::KexDone]);
}

// spec: RFC4253:9:3 RFC4253:9:12 RFC4253:9:13 RFC4344:3:1 RFC4344:3.1:1 RFC4344:3.1:2 RFC4344:3.1:3 RFC4344:3.1:4 RFC4344:3.2:3 RFC4251:9.3.2:3 OPENSSH-CHACHA:5:3
// RFC 4344, 3.1 and 3.2; RFC 4253, 9: a key exchange starts when the
// configured number of bytes or packets has been sent, or received,
// under the current keys, and not before; the counters start again with
// the new keys. The defaults are 1 GiB and 2^31 packets; the test lowers
// them.
#[test]
fn byte_and_packet_limits_start_a_key_exchange() {
    let sends_kexinit = |p: &mut Pipe| p.client_sent().iter().any(|m| m[0] == 20);
    // Packets sent.
    let config = Config {
        rekey_packets: 10,
        ..Config::default()
    };
    let mut p = connected(config.clone(), ServerLists::default());
    // NEWKEYS was the last packet under the old keys: nine payloads fit.
    for i in 0..9u8 {
        p.client.send_payload(&[80, i]).unwrap();
        assert!(!sends_kexinit(&mut p), "after {i}");
        assert!(!p.client.needs_rekey(p.now));
    }
    p.client.send_payload(&[80, 9]).unwrap();
    assert!(sends_kexinit(&mut p));
    assert!(p.client.is_holding_payloads());

    // Packets received.
    let mut p = connected(config, ServerLists::default());
    for i in 0..9u8 {
        p.send(&[94, i]).unwrap();
        assert!(!sends_kexinit(&mut p));
    }
    p.send(&[94, 9]).unwrap();
    assert!(sends_kexinit(&mut p));

    // Bytes sent, then the counters start again.
    let config = Config {
        rekey_bytes: 1000,
        ..Config::default()
    };
    let mut p = connected(config.clone(), ServerLists::default());
    p.client.send_payload(&[80; 900]).unwrap();
    assert!(!sends_kexinit(&mut p));
    p.client.send_payload(&[80; 100]).unwrap();
    let sent = p.client_sent();
    assert_eq!(sent.last().unwrap()[0], 20);
    p.client_kexinit = sent.last().unwrap().clone();
    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    p.send(&kexinit).unwrap();
    let init = p.client_sent().remove(0);
    assert_eq!(p.finish_kex(&init).unwrap(), [Ev::KexDone]);
    p.client.send_payload(&[80; 900]).unwrap();
    assert!(!sends_kexinit(&mut p));

    // Bytes received.
    let mut p = connected(config, ServerLists::default());
    p.send(&[94; 1000]).unwrap();
    p.deliver(&[]).unwrap();
    assert!(sends_kexinit(&mut p));

    // The time limit does not count before authentication.
    let mut p = pipe();
    p.now += Duration::from_secs(7200);
    p.deliver(&[]).unwrap();
    assert!(!sends_kexinit(&mut p));
    p.client.set_authenticated();
    p.deliver(&[]).unwrap();
    assert!(sends_kexinit(&mut p));
    // No time limit at all.
    let mut p = connected(
        Config {
            rekey_after: None,
            ..Config::default()
        },
        ServerLists::default(),
    );
    p.client.set_authenticated();
    p.now += Duration::from_secs(1_000_000);
    p.deliver(&[]).unwrap();
    assert!(!sends_kexinit(&mut p));
    assert_eq!(p.client.rekey_deadline(), None);
}

// ----- compression ----------------------------------------------------------

// spec: RFC4253:6:8 RFC4253:6.2:1 RFC4253:6.2:2 RFC4253:6.2:3 RFC4253:6.2:6 RFC4253:6.2:9 RFC4253:6.2:11 RFC4253:9:11 RFC4253:11.1:15 RFC4250:4.11.4:1
// RFC 4253, 6.2: with "zlib" the payload, and only it, is compressed
// from the first NEWKEYS on, each direction by its own choice, in one
// stream that goes from packet to packet and starts afresh after each
// key exchange. (OpenSSH's server no longer has "zlib", so the peer here
// is the scripted server, which uses the same deflate code; the stream
// format itself is tested in fsfast-deflate against zlib.) A payload
// that inflates beyond the limit, and one that is not a deflate stream,
// end the connection with COMPRESSION_ERROR (6).
#[test]
fn zlib_compresses_payloads_from_newkeys_and_restarts_at_each_key_exchange() {
    let lists = ServerLists {
        compression_c2s: "zlib".into(),
        compression_s2c: "zlib".into(),
        ..ServerLists::default()
    };
    let config = Config {
        compression: names(&["zlib", "none"]),
        max_inflated_payload: 40_000,
        ..Config::default()
    };
    let mut p = connected(config.clone(), lists.clone());
    assert_eq!(
        p.client.negotiated().unwrap().compression_client_to_server,
        "zlib"
    );
    let payload: Vec<u8> = (0..30_000u32).map(|i| (i % 7) as u8 + 94).collect();
    for round in 0..3 {
        for _ in 0..3 {
            assert_eq!(p.send(&payload).unwrap().len(), 1);
            p.client.send_payload(&payload).unwrap();
            let wire = p.client.output().len();
            assert!(wire < payload.len() / 10, "not compressed: {wire} bytes");
            assert_eq!(p.client_sent(), std::slice::from_ref(&payload));
            p.client
                .send_payload_with(|buf| buf.extend_from_slice(&payload))
                .unwrap();
            assert_eq!(p.client_sent(), std::slice::from_ref(&payload));
        }
        assert_eq!(p.server_rekey().unwrap(), [Ev::KexDone], "round {round}");
    }
    // Exactly the limit inflates; one byte more does not.
    let at_limit = vec![94u8; 40_000];
    assert_eq!(p.send(&at_limit).unwrap().len(), 1);
    let over = vec![94u8; 40_001];
    let e = expect_error(p.send(&over), TransportErrorKind::Compression);
    assert_eq!(e.reason().unwrap().0, 6);
    assert_eq!(sent_disconnect(&mut p).unwrap().0, 6);

    // Not a deflate stream.
    let mut p = connected(config, lists);
    p.server.compressor = None;
    let e = expect_error(
        p.send(&[94, 1, 2, 3, 4, 5, 6, 7]),
        TransportErrorKind::Compression,
    );
    assert_eq!(e.reason().unwrap().0, 6);

    // One direction only.
    let one_way = ServerLists {
        compression_c2s: "none".into(),
        compression_s2c: "zlib".into(),
        ..ServerLists::default()
    };
    let config = Config {
        compression: names(&["zlib", "none"]),
        ..Config::default()
    };
    let mut p = connected(config, one_way);
    assert_eq!(p.send(&payload).unwrap().len(), 1);
    p.client.send_payload(&payload).unwrap();
    assert!(p.client.output().len() > payload.len());
    assert_eq!(p.client_sent(), [payload]);
}

// spec: RFC4253:6:9 RFC4253:6.2:15 OPENSSH-PROTOCOL:1.2:2
// OpenSSH PROTOCOL 1.2: zlib@openssh.com "delays the start of
// compression until after authentication". The server compresses what
// follows its SSH_MSG_USERAUTH_SUCCESS; the transport switches when it
// hands that message out, so a compressed packet that arrives in the
// same read is inflated, and what we send from then on is compressed.
// Before that, nothing is.
#[test]
fn delayed_compression_starts_with_the_packet_after_userauth_success() {
    let lists = ServerLists {
        compression_c2s: "zlib@openssh.com".into(),
        compression_s2c: "zlib@openssh.com".into(),
        ..ServerLists::default()
    };
    let config = Config {
        compression: Config::compressed(),
        ..Config::default()
    };
    let mut p = connected(config, lists);
    let payload = vec![94u8; 5000];
    assert_eq!(p.send(&payload).unwrap().len(), 1);
    p.client.send_payload(&payload).unwrap();
    assert!(
        p.client.output().len() > 5000,
        "compressed before authentication"
    );
    assert_eq!(p.client_sent(), std::slice::from_ref(&payload));

    let mut bytes = p.server.packet(&[52]);
    p.server.compressor = Some(fsfast_deflate::ssh::SshCompressor::new(
        fsfast_deflate::Level::DEFAULT,
    ));
    p.server.decompressor = Some(fsfast_deflate::ssh::SshDecompressor::new());
    bytes.extend(p.server.packet(&payload));
    assert!(bytes.len() < 500);
    let events = p.deliver(&bytes).unwrap();
    assert_eq!(
        events,
        [Ev::Payload(1, vec![52]), Ev::Payload(2, payload.clone())]
    );
    assert!(p.client.is_authenticated());
    p.client.send_payload(&payload).unwrap();
    assert!(p.client.output().len() < 500);
    assert_eq!(p.client_sent(), [payload]);
}

// ----- limits of sending ----------------------------------------------------

// spec: RFC4253:6:10 RFC4253:6:11 RFC4253:6:13 RFC4253:6:16 RFC4253:6:17 RFC4253:6:19 RFC4253:6:20 RFC4253:6.1:4 RFC4344:4:3 RFC4344:6.2:2 RFC5647:7.1:5 RFC5647:7.2:7 RFC5647:7.2:8 OPENSSH-PROTOCOL:1.5:9 RFC4251:9.3.9:1
// RFC 4253, 6: what we send, with every cipher and for every payload
// length around the block size: padding of the fewest bytes that fill
// the block, never under four, random once encryption is on (two packets
// with the same payload differ in their padding); the padded part a
// multiple of 16 (8 for chacha20-poly1305), counted with the length
// field or without it as the mode says. The largest payload taken is the
// one that fits a packet of 35000 bytes in all.
#[test]
fn what_we_send_is_padded_to_the_block_with_at_least_four_random_bytes() {
    for lists in every_cipher() {
        let what = format!("{} {}", lists.cipher_c2s, lists.mac_c2s);
        let aead = !lists.cipher_c2s.contains("ctr");
        let outside = aead || lists.mac_c2s.contains("etm");
        let tag = if aead {
            16
        } else if lists.mac_c2s.contains("512") {
            64
        } else {
            32
        };
        let block = if lists.cipher_c2s.contains("chacha") {
            8
        } else {
            16
        };
        let mut p = connected(Config::default(), lists.clone());
        for len in (1..=40).chain([DEFAULT_MAX_SEND_PAYLOAD]) {
            let payload = vec![80u8; len];
            p.client.send_payload(&payload).unwrap();
            let wire = p.client.output().len();
            assert!(wire <= 35000);
            let padded = wire - tag - if outside { 4 } else { 0 };
            assert_eq!(padded % block, 0, "{what}: payload {len}");
            let padding = wire - tag - 4 - 1 - len;
            assert!(
                (4..4 + block).contains(&padding),
                "{what}: {padding} bytes of padding"
            );
            assert_eq!(p.client_sent(), [payload]);
        }
        let too_long = vec![80u8; DEFAULT_MAX_SEND_PAYLOAD + 1];
        assert_eq!(
            p.client.send_payload(&too_long).unwrap_err().kind(),
            TransportErrorKind::Usage
        );
    }
    // Before encryption the wire shows the padding: zero. After it, the
    // padding is random: seen through a transport with a recording
    // source of randomness in the crate's unit tests.
    let p = Pipe::new(Config::default(), ServerLists::default());
    let out = p.client.output();
    let packet = &out[out.iter().position(|b| *b == b'\n').unwrap() + 1..];
    let padding = packet[4] as usize;
    assert!(packet[packet.len() - padding..].iter().all(|b| *b == 0));
}

// ----- randomness, tables, defaults -----------------------------------------

/// Bytes 0, 1, 2, ... so that a test can tell which draw a byte is from.
struct Counting(u8);

impl Random for Counting {
    fn fill(&mut self, dest: &mut [u8]) -> TransportResult<()> {
        for byte in dest {
            *byte = self.0;
            self.0 = self.0.wrapping_add(1);
        }
        Ok(())
    }
}

struct Broken;

impl Random for Broken {
    fn fill(&mut self, _: &mut [u8]) -> TransportResult<()> {
        Err(TransportError::new(
            TransportErrorKind::Crypto,
            "no entropy",
        ))
    }
}

/// Fills as [`Counting`] does for a number of calls, then fails.
struct Failing(u8, usize);

impl Random for Failing {
    fn fill(&mut self, dest: &mut [u8]) -> TransportResult<()> {
        if self.1 == 0 {
            return Broken.fill(dest);
        }
        self.1 -= 1;
        Counting(self.0).fill(dest)
    }
}

// spec: none
// Security review 2026-12-22, open item 2 (found while closing it): a
// payload is written into the output buffer and encrypted there. When
// the packet could not be finished (here: the random source fails when
// padding is drawn) the header space and the plaintext payload stayed at
// the end of the output, and the output is what a driver writes to the
// socket as far as it goes when the connection ends. Now nothing of an
// unfinished packet stays: the output holds what it held before.
#[test]
fn a_packet_that_cannot_be_finished_leaves_no_plaintext_in_the_output() {
    const SECRET: &[u8] = b"fsfast/a password that must not be sent in the clear";
    for in_place in [false, true] {
        let now = std::time::Instant::now();
        // The cookie, and one pool of padding: it lasts for a dozen
        // packets, the next draw fails.
        let client =
            Transport::with_random(Config::default(), now, Box::new(Failing(0, 2))).unwrap();
        let mut p = Pipe::new(Config::default(), ServerLists::default());
        p.client = client;
        p.handshake().unwrap();
        let mut payload = vec![50u8];
        payload.extend_from_slice(SECRET);
        let mut sent = 0;
        let error = loop {
            let before = p.client.output().len();
            let result = if in_place {
                p.client
                    .send_payload_with(|buf| buf.extend_from_slice(&payload))
            } else {
                p.client.send_payload(&payload)
            };
            match result {
                Ok(()) => sent += 1,
                Err(e) => {
                    // Nothing of the packet was added: only complete
                    // packets are in the output.
                    assert_eq!(p.client.output().len(), before);
                    break e;
                }
            }
            assert!(sent < 1000, "the random source never failed");
        };
        assert!(sent > 0);
        assert_eq!(error.kind(), TransportErrorKind::Crypto);
        let output = p.client.output().to_vec();
        assert!(
            !output.windows(SECRET.len()).any(|w| w == SECRET),
            "the payload is in the output in plaintext (in place: {in_place})"
        );
        // And every packet that is there is one the server can open.
        let packets = p.client_sent();
        assert_eq!(packets.len(), sent);
        assert!(packets.iter().all(|packet| *packet == payload));
    }
}

// spec: none
// What can be seen of the default source of randomness from outside (our
// own expectation; that the generator behind it, aws-lc's, is
// cryptographically secure is not something a test of ours can show):
// transports made without an injected source each send a cookie of their
// own, so the default is a generator and not a fixed stream.
#[test]
fn the_default_random_source_gives_each_transport_its_own_cookie() {
    let now = std::time::Instant::now();
    let cookie = || {
        let ssh = Transport::new(Config::default(), now).unwrap();
        let out = ssh.output();
        let line = out.iter().position(|b| *b == b'\n').unwrap() + 1;
        // uint32 packet_length, byte padding_length, byte SSH_MSG_KEXINIT,
        // byte[16] cookie.
        assert_eq!(out[line + 5], 20);
        out[line + 6..line + 22].to_vec()
    };
    let cookies: Vec<Vec<u8>> = (0..8).map(|_| cookie()).collect();
    for (i, one) in cookies.iter().enumerate() {
        assert!(
            one.iter().any(|b| *b != one[0]),
            "a cookie of one byte value"
        );
        assert!(
            !cookies[..i].contains(one),
            "two transports sent the same cookie"
        );
    }
}

// spec: RFC4253:6:12 RFC4253:7.1:2 RFC4253:7.1:19 RFC4344:6.2:1 RFC4251:9.1:1 RFC4251:9.1:3
// RFC 4253, 6 ("The padding SHOULD consist of random bytes") and 7.1
// ("The 'cookie' MUST be a random value generated by the sender"), seen
// from inside: with the caller's source of randomness in place of the
// system's, the cookie of each SSH_MSG_KEXINIT is 16 bytes of it, and
// every padding byte of an encrypted packet is a byte of it that no
// other packet used. A source that fails makes the transport fail
// (RFC 4251, 9.1) instead of going on with predictable bytes.
#[test]
fn the_cookie_and_the_padding_come_from_the_random_source() {
    let lists = ServerLists {
        cipher_c2s: "aes128-ctr".into(),
        cipher_s2c: "aes128-ctr".into(),
        ..ServerLists::default()
    };
    let now = std::time::Instant::now();
    let client = Transport::with_random(Config::default(), now, Box::new(Counting(0))).unwrap();
    let mut p = Pipe::new(Config::default(), lists);
    p.client = client;
    let events = p.handshake().unwrap();
    assert!(events.contains(&Ev::KexDone));
    // byte SSH_MSG_KEXINIT, byte[16] cookie: the first 16 bytes drawn.
    let cookie: Vec<u8> = (0..16).collect();
    assert_eq!(p.client_kexinit[1..17], cookie);

    // hmac-sha2-256 without encrypt-then-MAC: the whole packet is
    // decrypted in place, so the padding can be read behind the payload.
    let mut seen = Vec::new();
    for len in [1usize, 2, 3, 20, 100, 1000] {
        p.client.send_payload(&vec![80; len]).unwrap();
        let mut wire = p.take_client_output();
        let sequence = p.server.recv_sequence;
        p.server.recv_sequence += 1;
        let Opened::Packet { wire_len, payload } =
            p.server.opener.open(&mut wire, sequence, 35000).unwrap()
        else {
            panic!("incomplete");
        };
        assert_eq!(wire_len, wire.len());
        let padding = &wire[payload.end..wire_len - 32];
        assert_eq!(padding.len(), wire[4] as usize);
        seen.extend_from_slice(padding);
    }
    // The pool was drawn after the cookie: bytes 16, 17, ... in order,
    // none skipped and none used twice.
    let expected: Vec<u8> = (0..seen.len()).map(|i| (16 + i) as u8).collect();
    assert_eq!(seen, expected);

    // The second KEXINIT has a new cookie from the same source.
    p.client.rekey().unwrap();
    let second = p.client_sent().pop().unwrap();
    assert_eq!(second[0], msg::KEXINIT);
    assert_ne!(second[1..17], cookie);

    let e = Transport::with_random(Config::default(), now, Box::new(Broken)).unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::Crypto);
}

// spec: RFC4253:11.1:10 RFC4253:11.1:11 RFC4253:11.1:12 RFC4253:11.1:13 RFC4253:11.1:14 RFC4253:11.1:15 RFC4253:11.1:16 RFC4253:11.1:17 RFC4253:11.1:18 RFC4253:11.1:19 RFC4253:11.1:20 RFC4253:11.1:21 RFC4253:11.1:22 RFC4253:11.1:23 RFC4253:11.1:24 RFC4253:11.1:27 RFC4253:11.4:3 RFC4253:12:1 RFC4253:12:2 RFC4253:12:3 RFC4253:12:4 RFC4253:12:5 RFC4253:12:6 RFC4253:12:7 RFC4253:12:8 RFC8308:2.3:2 RFC8308:3.2:10 OPENSSH-PROTOCOL:1.9:2 OPENSSH-PROTOCOL:1.9:3 RFC4250:4.1.2:1 RFC4250:4.1.2:2 RFC4250:4.1.2:3 RFC4250:4.1.2:4 RFC4250:4.1.2:5 RFC4250:4.1.2:6 RFC4250:4.1.2:7 RFC4250:4.1.2:8 RFC4250:4.2.2:1 RFC4250:4.2.2:2 RFC4250:4.2.2:3 RFC4250:4.2.2:4 RFC4250:4.2.2:5 RFC4250:4.2.2:6 RFC4250:4.2.2:7 RFC4250:4.2.2:8 RFC4250:4.2.2:9 RFC4250:4.2.2:10 RFC4250:4.2.2:11 RFC4250:4.2.2:12 RFC4250:4.2.2:13 RFC4250:4.2.2:14 RFC4250:4.2.2:15 RFC4250:4.2.3:3
// RFC 4253, 11.1 and 12; RFC 4250, 4.1.2 and 4.2.2; RFC 8308, 2.3 and
// 3.2; OpenSSH PROTOCOL 1.9: the numbers of the transport's messages and
// of the disconnect reasons, against the tables of those sections.
#[test]
fn message_numbers_and_disconnect_reasons_are_the_assigned_ones() {
    assert_eq!(
        [
            msg::DISCONNECT,
            msg::IGNORE,
            msg::UNIMPLEMENTED,
            msg::DEBUG,
            msg::SERVICE_REQUEST,
            msg::SERVICE_ACCEPT,
            msg::EXT_INFO,
            msg::NEWCOMPRESS,
            msg::KEXINIT,
            msg::NEWKEYS,
            msg::KEX_FIRST,
            msg::KEX_LAST,
            msg::USERAUTH_SUCCESS,
            msg::PING,
            msg::PONG,
        ],
        [1, 2, 3, 4, 5, 6, 7, 8, 20, 21, 30, 49, 52, 192, 193]
    );
    let reasons = [
        (
            DisconnectReason::HOST_NOT_ALLOWED_TO_CONNECT,
            1,
            "HOST_NOT_ALLOWED_TO_CONNECT",
        ),
        (DisconnectReason::PROTOCOL_ERROR, 2, "PROTOCOL_ERROR"),
        (
            DisconnectReason::KEY_EXCHANGE_FAILED,
            3,
            "KEY_EXCHANGE_FAILED",
        ),
        (DisconnectReason::RESERVED, 4, "RESERVED"),
        (DisconnectReason::MAC_ERROR, 5, "MAC_ERROR"),
        (DisconnectReason::COMPRESSION_ERROR, 6, "COMPRESSION_ERROR"),
        (
            DisconnectReason::SERVICE_NOT_AVAILABLE,
            7,
            "SERVICE_NOT_AVAILABLE",
        ),
        (
            DisconnectReason::PROTOCOL_VERSION_NOT_SUPPORTED,
            8,
            "PROTOCOL_VERSION_NOT_SUPPORTED",
        ),
        (
            DisconnectReason::HOST_KEY_NOT_VERIFIABLE,
            9,
            "HOST_KEY_NOT_VERIFIABLE",
        ),
        (DisconnectReason::CONNECTION_LOST, 10, "CONNECTION_LOST"),
        (DisconnectReason::BY_APPLICATION, 11, "BY_APPLICATION"),
        (
            DisconnectReason::TOO_MANY_CONNECTIONS,
            12,
            "TOO_MANY_CONNECTIONS",
        ),
        (
            DisconnectReason::AUTH_CANCELLED_BY_USER,
            13,
            "AUTH_CANCELLED_BY_USER",
        ),
        (
            DisconnectReason::NO_MORE_AUTH_METHODS_AVAILABLE,
            14,
            "NO_MORE_AUTH_METHODS_AVAILABLE",
        ),
        (DisconnectReason::ILLEGAL_USER_NAME, 15, "ILLEGAL_USER_NAME"),
    ];
    for (reason, number, name) in reasons {
        assert_eq!(reason, DisconnectReason(number));
        assert_eq!(reason.name(), Some(name));
        assert!(reason.to_string().contains(name), "{reason}");
    }
    for unassigned in [0u32, 16, 0xfe00_0000, u32::MAX] {
        assert_eq!(DisconnectReason(unassigned).name(), None);
        assert!(
            DisconnectReason(unassigned)
                .to_string()
                .contains(&unassigned.to_string())
        );
    }
}

// spec: RFC4253:9:12 RFC4344:3:1 RFC4344:3.1:1 RFC4344:3.1:2 RFC4344:3.1:3 RFC4344:3.1:4 RFC4344:3.2:1 RFC4344:3.2:2 RFC4344:3.2:3 RFC4344:3.2:5 RFC4344:6.1:1 RFC4344:6.1:2 RFC4251:9.3.2:3 RFC4251:9.3.3:2 OPENSSH-CHACHA:5:1 OPENSSH-CHACHA:5:3
// RFC 4253, 9 ("after each gigabyte of transmitted data or after each
// hour"), RFC 4344, 3.1 (2**31 packets received, 2**32 sent) and RFC
// 4253, 6.1, as the defaults of `Config`; and the limits of the
// configuration itself: no packet limit beyond 2^32 - 1 (a sequence
// number must not come round under one key), no maximum packet length
// under the 35000 bytes of RFC 4253.
#[test]
fn the_default_limits_are_the_recommended_ones() {
    let config = Config::default();
    assert_eq!(config.rekey_bytes, 1 << 30);
    assert_eq!(config.rekey_packets, 1 << 31);
    assert_eq!(config.rekey_after, Some(Duration::from_secs(3600)));
    assert_eq!(config.max_packet_length, 256 * 1024);
    assert_eq!(DEFAULT_MAX_PACKET_LENGTH, 262_144);
    assert_eq!(DEFAULT_MAX_SEND_PAYLOAD, 34_912);
    assert!(config.max_send_payload >= 32_768);
    assert_eq!(HARD_PACKET_LIMIT, u64::from(u32::MAX));
    let now = std::time::Instant::now();
    let at = |rekey_packets, max_packet_length| {
        Transport::new(
            Config {
                rekey_packets,
                max_packet_length,
                ..Config::default()
            },
            now,
        )
        .map(|_| ())
        .map_err(|e| e.kind())
    };
    assert_eq!(at(HARD_PACKET_LIMIT, MIN_MAX_PACKET_LENGTH), Ok(()));
    assert_eq!(
        at(HARD_PACKET_LIMIT + 1, 35_000),
        Err(TransportErrorKind::InvalidConfig)
    );
    assert_eq!(at(1 << 31, 34_999), Err(TransportErrorKind::InvalidConfig));
    assert_eq!(at(1 << 31, MAX_MAX_PACKET_LENGTH), Ok(()));
    assert_eq!(
        at(1 << 31, MAX_MAX_PACKET_LENGTH + 1),
        Err(TransportErrorKind::InvalidConfig)
    );
    assert_eq!(at(0, 35_000), Err(TransportErrorKind::InvalidConfig));
}

// ----- arbitrary input ------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    // spec: none
    // Robustness: whatever bytes arrive, in whatever pieces, before or
    // after the identification string, the transport returns events or
    // one final error and does not panic; after an error it stays dead.
    #[test]
    fn arbitrary_bytes_never_panic(
        with_identification in any::<bool>(),
        chunks in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..300), 0..12),
        tiny_lengths in any::<bool>(),
    ) {
        let mut p = Pipe::new(Config::default(), ServerLists::default());
        if with_identification {
            p.deliver(b"SSH-2.0-x\r\n").unwrap();
        }
        let mut failed = None;
        for mut chunk in chunks {
            if tiny_lengths && chunk.len() >= 4 {
                // Plausible lengths, so that parsing goes past them.
                chunk[0] = 0;
                chunk[1] = 0;
                chunk[2] = 0;
                chunk[3] = (chunk[3] % 8) * 8 + 4;
            }
            let result = p.deliver(&chunk);
            match (&failed, result) {
                (None, Err(e)) => failed = Some(e),
                (Some(first), Err(e)) => prop_assert_eq!(first, &e),
                (Some(_), Ok(_)) => prop_assert!(false, "alive after an error"),
                (None, Ok(_)) => {}
            }
        }
    }

    // spec: none
    // Robustness: arbitrary bytes after the key exchange are never a
    // packet (the tag does not verify) and never a panic.
    #[test]
    fn arbitrary_bytes_under_encryption_never_authenticate(
        cipher in 0usize..15,
        bytes in prop::collection::vec(any::<u8>(), 1..2000),
    ) {
        let lists = every_cipher().swap_remove(cipher);
        let mut p = connected(Config::default(), lists);
        match p.deliver(&bytes) {
            Ok(events) => prop_assert_eq!(events, vec![]),
            Err(e) => prop_assert!(matches!(
                e.kind(),
                TransportErrorKind::Integrity | TransportErrorKind::Protocol
            )),
        }
    }

    // spec: none
    // Our own bookkeeping: payloads of any size sent in any mix of
    // directions, cut into reads of any size, arrive whole and in order,
    // with a key exchange somewhere in between.
    #[test]
    fn payloads_round_trip_in_any_fragmentation(
        cipher in 0usize..15,
        sizes in prop::collection::vec(1usize..70_000, 1..12),
        cut in 1usize..5000,
        rekey_at in 0usize..12,
    ) {
        let lists = every_cipher().swap_remove(cipher);
        let mut p = connected(Config::default(), lists);
        let mut stream = Vec::new();
        let mut expected = Vec::new();
        for (i, size) in sizes.iter().enumerate() {
            let payload: Vec<u8> = (0..*size).map(|j| if j == 0 { 94 } else { (i + j) as u8 }).collect();
            stream.extend(p.server.packet(&payload));
            expected.push(payload.clone());
            if payload.len() <= DEFAULT_MAX_SEND_PAYLOAD {
                p.client.send_payload(&payload).unwrap();
                prop_assert_eq!(p.client_sent(), vec![payload]);
            }
            if i == rekey_at {
                let mut got = Vec::new();
                for piece in stream.chunks(cut) {
                    got.extend(p.deliver(piece).unwrap());
                }
                stream.clear();
                let payloads: Vec<Vec<u8>> = got.into_iter().map(|e| match e {
                    Ev::Payload(_, payload) => payload,
                    other => panic!("{other:?}"),
                }).collect();
                prop_assert_eq!(&payloads, &expected);
                expected.clear();
                prop_assert_eq!(p.server_rekey().unwrap(), vec![Ev::KexDone]);
            }
        }
        let mut got = Vec::new();
        for piece in stream.chunks(cut) {
            got.extend(p.deliver(piece).unwrap());
        }
        let payloads: Vec<Vec<u8>> = got.into_iter().map(|e| match e {
            Ev::Payload(_, payload) => payload,
            other => panic!("{other:?}"),
        }).collect();
        prop_assert_eq!(payloads, expected);
    }
}

// spec: none
// Our own contract (`Transport`'s documentation): "After any `Err` the
// transport is dead: every later call returns the same error". Found by
// fuzzing: `send_ignore` on a transport that failed before the first key
// exchange answered with a usage error instead.
#[test]
fn every_send_method_returns_the_final_error_of_a_transport_that_failed_early() {
    let now = std::time::Instant::now();
    let mut client = Transport::new(Config::default(), now).unwrap();
    assert_eq!(client.feed(b"SSH-1.5-old\r\n"), 13);
    let error = client.poll_event(now).unwrap_err();
    assert_eq!(error.kind(), TransportErrorKind::VersionUnsupported);

    assert_eq!(client.send_ignore(b"pad").unwrap_err(), error);
    // Also with data that would be a usage error on a live transport.
    assert_eq!(
        client
            .send_ignore(&vec![0; DEFAULT_MAX_SEND_PAYLOAD])
            .unwrap_err(),
        error
    );
    assert_eq!(client.send_unimplemented(0).unwrap_err(), error);
    assert_eq!(client.send_payload(&[80]).unwrap_err(), error);
    // A payload that would be a usage error on a live transport.
    assert_eq!(client.send_payload(&[]).unwrap_err(), error);
    assert_eq!(client.send_payload_with(|p| p.push(80)).unwrap_err(), error);
    assert_eq!(client.accept_host_key().unwrap_err(), error);
    assert_eq!(client.rekey().unwrap_err(), error);
    assert_eq!(
        client
            .disconnect(DisconnectReason::BY_APPLICATION, "bye")
            .unwrap_err(),
        error
    );
    assert_eq!(client.reject_host_key("no"), error);
    assert_eq!(client.poll_event(now).unwrap_err(), error);
}
