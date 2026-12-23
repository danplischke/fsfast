//! What a hostile or stuck server cannot make the transport do: hold
//! memory without bound, or hold a connection in a key exchange for ever.
//! Every test drives the transport with the scripted server and measures
//! buffer lengths, not process memory.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod transport_common;

use std::time::Duration;

use fsfast_ssh::transport::codec::{HEADER_LEN, MAX_TRAILER_LEN};
use fsfast_ssh::transport::{
    Config, DEFAULT_MAX_SEND_PAYLOAD, DEFAULT_UNSENT_OUTPUT_LIMIT, DisconnectReason,
    HELD_PAYLOAD_OVERHEAD, KEX_TIMEOUT, MAX_HELD_PAYLOAD_BYTES, OUTPUT_COMPACT_MIN,
    OUTPUT_KEEP_CAPACITY, TransportErrorKind, msg,
};
use fsfast_ssh::wire::Reader;
use transport_common::{Ev, Pipe, ServerLists, connected, expect_error};

fn pipe() -> Pipe {
    connected(Config::default(), ServerLists::default())
}

fn string_message(number: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![number];
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// The reason code of the `SSH_MSG_DISCONNECT` the client wants to send,
/// if that is what its output ends with.
fn sent_disconnect(pipe: &mut Pipe) -> Option<u32> {
    let sent = pipe.client_sent();
    let last = sent.last()?;
    if last[0] != msg::DISCONNECT {
        return None;
    }
    Reader::new(&last[1..]).u32().ok()
}

/// The server's KEXINIT in answer to ours, which is out and recorded in
/// the pipe; returns our init message.
fn answer_kexinit(p: &mut Pipe) -> Vec<u8> {
    p.server_kexinit = p.server.lists.payload();
    let kexinit = p.server_kexinit.clone();
    assert_eq!(p.send(&kexinit).unwrap(), []);
    let mut sent = p.client_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0][0], 30);
    sent.remove(0)
}

/// The server's reply and NEWKEYS: the client's events, and what the
/// client sent after the reply.
fn finish(p: &mut Pipe, init: &[u8]) -> (Vec<Ev>, Vec<Vec<u8>>) {
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), init);
    let mut events = p.send(&reply).unwrap();
    let sent = p.client_sent();
    let newkeys = p.server.newkeys();
    events.extend(p.deliver(&newkeys).unwrap());
    (events, sent)
}

/// A pipe in a key exchange after the first, as far as `stage` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Our KEXINIT is out, the server's has not come.
    OursOnly,
    /// The server started; both KEXINITs are exchanged.
    ServerStarted,
    /// We started; both KEXINITs are exchanged.
    WeStarted,
    /// Our NEWKEYS is out; the server's has not come.
    OurNewKeysSent,
}

fn in_key_exchange(stage: Stage) -> (Pipe, Vec<u8>) {
    let mut p = pipe();
    let mut init = Vec::new();
    match stage {
        Stage::OursOnly => {
            p.client.rekey().unwrap();
            let sent = p.client_sent();
            assert_eq!(sent[0][0], msg::KEXINIT);
            p.client_kexinit = sent[0].clone();
            // `rekey` has no clock: the next `poll_event` starts the time
            // of the key exchange.
            assert!(p.deliver(&[]).unwrap().is_empty());
        }
        Stage::ServerStarted => init = p.kexinit_only().unwrap(),
        Stage::WeStarted => {
            p.client.rekey().unwrap();
            init = p.kexinit_only().unwrap();
        }
        Stage::OurNewKeysSent => {
            init = p.kexinit_only().unwrap();
            let reply =
                p.server
                    .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
            assert_eq!(p.send(&reply).unwrap(), []);
            assert_eq!(p.client_sent(), [vec![msg::NEWKEYS]]);
        }
    }
    (p, init)
}

// spec: RFC4253:7.1:51 RFC4253:7.1:52 RFC4253:7.1:53 RFC4253:7.1:57 RFC4253:7.1:58
// RFC 4253, 7.1: "Once a party has sent a SSH_MSG_KEXINIT message for key
// exchange or re-exchange, until it has sent a SSH_MSG_NEWKEYS message
// [...], it MUST NOT send any messages other than" the generic ones (1 to
// 19, without the two service messages), 20 to 29 and 30 to 49. A server
// that does is in breach, and what it sends is not processed: the
// connection ends with a protocol error (security review 2026-12-22,
// finding 4: every such message used to be answered or delivered, without
// a limit, while our own payloads were held back). Before the server's
// KEXINIT its messages are still in flight and are processed.
#[test]
fn the_server_sends_nothing_but_key_exchange_between_its_kexinit_and_its_newkeys() {
    let mut data = vec![94, 0, 0, 0, 0];
    data.extend_from_slice(&string_message(0, b"data")[1..]);
    let forbidden: [(&str, Vec<u8>); 7] = [
        ("SSH2_MSG_PING", string_message(192, b"ping")),
        ("SSH2_MSG_PONG", string_message(193, b"pong")),
        ("SSH_MSG_CHANNEL_DATA", data),
        (
            "SSH_MSG_GLOBAL_REQUEST",
            [&string_message(80, b"keepalive@openssh.com")[..], &[1]].concat(),
        ),
        ("SSH_MSG_USERAUTH_BANNER", vec![53, 0, 0, 0, 0, 0, 0, 0, 0]),
        (
            "SSH_MSG_SERVICE_REQUEST",
            string_message(5, b"ssh-userauth"),
        ),
        ("SSH_MSG_SERVICE_ACCEPT", string_message(6, b"ssh-userauth")),
    ];
    for stage in [
        Stage::ServerStarted,
        Stage::WeStarted,
        Stage::OurNewKeysSent,
    ] {
        for (name, message) in &forbidden {
            let (mut p, _) = in_key_exchange(stage);
            let e = expect_error(p.send(message), TransportErrorKind::Protocol);
            assert!(
                e.message().contains("SSH_MSG_KEXINIT") && e.message().contains("SSH_MSG_NEWKEYS"),
                "{stage:?} {name}: {e}"
            );
            assert_eq!(
                e.reason(),
                Some(DisconnectReason::PROTOCOL_ERROR),
                "{stage:?} {name}"
            );
            // Nothing was queued for it and the server is told why.
            assert_eq!(p.client.held_payload_bytes(), 0, "{stage:?} {name}");
            assert_eq!(sent_disconnect(&mut p), Some(2), "{stage:?} {name}");
        }

        // The generic messages stay legal (7.1: "Transport layer generic
        // messages (1 to 19)"), an unrecognised one is answered (section
        // 11.4), and the key exchange still completes.
        let (mut p, init) = in_key_exchange(stage);
        assert_eq!(p.send(&string_message(msg::IGNORE, b"x")).unwrap(), []);
        let mut debug = vec![msg::DEBUG, 1];
        debug.extend_from_slice(&string_message(0, b"hello")[1..]);
        debug.extend_from_slice(&[0; 4]);
        assert_eq!(
            p.send(&debug).unwrap(),
            [Ev::Debug(true, b"hello".to_vec())]
        );
        let unknown_sequence = p.server.send_sequence;
        assert_eq!(p.send(&[9]).unwrap(), []);
        let mut unimplemented = vec![msg::UNIMPLEMENTED];
        unimplemented.extend_from_slice(&unknown_sequence.to_be_bytes());
        assert_eq!(p.client_sent(), [unimplemented]);
        let events = if stage == Stage::OurNewKeysSent {
            let newkeys = p.server.newkeys();
            p.deliver(&newkeys).unwrap()
        } else {
            p.finish_kex(&init).unwrap()
        };
        assert_eq!(events, [Ev::KexDone], "{stage:?}");
        // After its NEWKEYS the server may send anything again.
        assert_eq!(p.send(&string_message(192, b"again")).unwrap(), []);
        assert_eq!(p.client_sent(), [string_message(193, b"again")]);
    }

    // 7.1: "each party MUST be prepared to process an arbitrary number of
    // messages that may be in-flight before receiving a SSH_MSG_KEXINIT
    // message from the other party": after our KEXINIT alone everything is
    // still processed, and the PONG waits for our NEWKEYS.
    let (mut p, _) = in_key_exchange(Stage::OursOnly);
    for i in 0..50u8 {
        assert_eq!(
            p.send(&[94, i]).unwrap(),
            [Ev::Payload(p.server.send_sequence - 1, vec![94, i])]
        );
    }
    assert_eq!(p.send(&string_message(192, b"late")).unwrap(), []);
    assert!(p.client.output().is_empty());
    let init = answer_kexinit(&mut p);
    let (events, sent) = finish(&mut p, &init);
    assert_eq!(events, [Ev::KexDone]);
    assert_eq!(sent, [vec![msg::NEWKEYS], string_message(193, b"late")]);
}

// spec: none
// Security review 2026-12-22, finding 4 (the client's side of OpenSSH's
// CVE-2025-26466): what the transport holds back while a key exchange is
// in flight is at most MAX_HELD_PAYLOAD_BYTES, whatever the server sends
// and whatever the caller hands over. The server's way in is the time
// between our KEXINIT and its own, when its messages are still legal: a
// PING then is answered after our NEWKEYS, so its PONG is held.
#[test]
fn what_a_key_exchange_holds_back_is_bounded() {
    // A server that answers our KEXINIT with pings and nothing else.
    let (mut p, _) = in_key_exchange(Stage::OursOnly);
    let ping = string_message(192, &vec![0x5a; 30_000]);
    let mut peak = 0;
    let mut failed = None;
    // 12 MiB of pings; the limit is reached after 1 MiB.
    for i in 0..400 {
        let result = p.send(&ping);
        peak = peak.max(p.client.held_payload_bytes());
        assert!(
            p.client.held_payload_bytes() <= MAX_HELD_PAYLOAD_BYTES,
            "{} bytes are held after {i} pings; the limit is {MAX_HELD_PAYLOAD_BYTES}",
            p.client.held_payload_bytes()
        );
        if let Err(e) = result {
            failed = Some((i, e));
            break;
        }
    }
    let (at, e) = failed.expect("the pings are refused at the limit");
    assert_eq!(e.kind(), TransportErrorKind::Protocol, "{e}");
    // Every ping below the limit was accepted: the limit is not lower
    // than it says.
    let each = ping.len() + HELD_PAYLOAD_OVERHEAD;
    assert_eq!(
        at,
        MAX_HELD_PAYLOAD_BYTES / each,
        "{peak} bytes at the peak"
    );
    assert!(peak > MAX_HELD_PAYLOAD_BYTES - each);
    // What was held is dropped with the connection.
    assert_eq!(p.client.held_payload_bytes(), 0);
    assert_eq!(sent_disconnect(&mut p), Some(2));

    // The caller's own payloads: at the limit the next one is refused,
    // the connection lives, and everything held goes out, in order, when
    // the key exchange completes.
    let (mut p, _) = in_key_exchange(Stage::OursOnly);
    let mut payload = vec![94u8; DEFAULT_MAX_SEND_PAYLOAD];
    let each = payload.len() + HELD_PAYLOAD_OVERHEAD;
    let fit = MAX_HELD_PAYLOAD_BYTES / each;
    for i in 0..fit {
        payload[1] = i as u8;
        p.client.send_payload(&payload).unwrap();
    }
    assert_eq!(p.client.held_payload_bytes(), fit * each);
    let e = p.client.send_payload(&payload).unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::Usage, "{e}");
    let e = p
        .client
        .send_payload_with(|buf| buf.extend_from_slice(&payload))
        .unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::Usage, "{e}");
    assert_eq!(p.client.held_payload_bytes(), fit * each);
    // A small one still fits in what is left.
    let small = MAX_HELD_PAYLOAD_BYTES - fit * each - HELD_PAYLOAD_OVERHEAD;
    p.client.send_payload(&vec![95; small]).unwrap();
    assert_eq!(p.client.held_payload_bytes(), MAX_HELD_PAYLOAD_BYTES);
    assert_eq!(
        p.client.send_payload(&[96]).unwrap_err().kind(),
        TransportErrorKind::Usage
    );
    let init = answer_kexinit(&mut p);
    let (events, sent) = finish(&mut p, &init);
    assert_eq!(events, [Ev::KexDone]);
    assert_eq!(sent.len(), 1 + fit + 1);
    assert_eq!(sent[0], [msg::NEWKEYS]);
    for (i, got) in sent[1..=fit].iter().enumerate() {
        assert_eq!((got.len(), got[1]), (payload.len(), i as u8));
    }
    assert_eq!(sent[fit + 1].len(), small);
    assert_eq!(p.client.held_payload_bytes(), 0);

    // The smallest payloads there are: each counts with what its packet
    // adds, so that the limit is also the most the output grows by when
    // they all go out at once.
    let (mut p, _) = in_key_exchange(Stage::OursOnly);
    let mut held = 0;
    while p.client.send_payload(&[94]).is_ok() {
        held += 1;
    }
    assert_eq!(held, MAX_HELD_PAYLOAD_BYTES / (1 + HELD_PAYLOAD_OVERHEAD));
    let init = answer_kexinit(&mut p);
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    assert_eq!(p.send(&reply).unwrap(), []);
    let newkeys = 1 + HEADER_LEN + MAX_TRAILER_LEN;
    assert!(
        p.client.output().len() <= MAX_HELD_PAYLOAD_BYTES + newkeys,
        "{held} held payloads of one byte are {} bytes of output",
        p.client.output().len()
    );
    assert_eq!(p.client_sent().len(), 1 + held);
}

// spec: none
// Security review 2026-12-22, finding 4: a key exchange has KEX_TIMEOUT
// (two minutes, the number of OpenSSH's LoginGraceTime) from the first
// KEXINIT of either side to the server's NEWKEYS. The transport does no
// I/O and has no clock: the time is the `now` of `poll_event`, and
// `kex_deadline` says when to call it.
#[test]
fn a_key_exchange_that_does_not_finish_in_two_minutes_ends_the_connection() {
    assert_eq!(KEX_TIMEOUT, Duration::from_secs(120));
    let second = Duration::from_secs(1);
    for stage in [
        Stage::OursOnly,
        Stage::ServerStarted,
        Stage::WeStarted,
        Stage::OurNewKeysSent,
    ] {
        // No key exchange, no deadline.
        let mut idle = pipe();
        assert_eq!(idle.client.kex_deadline(), None);
        idle.now += KEX_TIMEOUT * 10;
        assert!(idle.deliver(&[]).unwrap().is_empty());

        let (mut p, _) = in_key_exchange(stage);
        let start = p.now;
        assert_eq!(
            p.client.kex_deadline(),
            Some(start + KEX_TIMEOUT),
            "{stage:?}"
        );
        // One second before the deadline the exchange still runs, and
        // generic messages do not push the deadline back.
        p.now = start + KEX_TIMEOUT - second;
        assert_eq!(
            p.send(&string_message(msg::IGNORE, b"still here")).unwrap(),
            []
        );
        assert_eq!(
            p.client.kex_deadline(),
            Some(start + KEX_TIMEOUT),
            "{stage:?}"
        );
        // At the deadline it is over.
        p.now = start + KEX_TIMEOUT;
        let e = expect_error(p.deliver(&[]), TransportErrorKind::KeyExchange);
        assert!(e.message().contains("120 s"), "{stage:?}: {e}");
        assert_eq!(e.reason(), Some(DisconnectReason::KEY_EXCHANGE_FAILED));
        assert_eq!(sent_disconnect(&mut p), Some(3), "{stage:?}");
        assert_eq!(p.client.kex_deadline(), None);

        // One that completes a second before the deadline is fine, and
        // the next one gets its own two minutes.
        let (mut p, init) = in_key_exchange(stage);
        let start = p.now;
        p.now = start + KEX_TIMEOUT - second;
        let events = match stage {
            Stage::OursOnly => {
                let init = answer_kexinit(&mut p);
                p.finish_kex(&init).unwrap()
            }
            Stage::OurNewKeysSent => {
                let newkeys = p.server.newkeys();
                p.deliver(&newkeys).unwrap()
            }
            _ => p.finish_kex(&init).unwrap(),
        };
        assert_eq!(events, [Ev::KexDone], "{stage:?}");
        assert_eq!(p.client.kex_deadline(), None);
        p.now += KEX_TIMEOUT * 10;
        assert!(p.deliver(&[]).unwrap().is_empty());
        let again = p.now;
        p.client.rekey().unwrap();
        assert!(p.deliver(&[]).unwrap().is_empty());
        assert_eq!(p.client.kex_deadline(), Some(again + KEX_TIMEOUT));
    }

    // The first key exchange: the clock starts when the transport is made.
    let mut p = Pipe::new(Config::default(), ServerLists::default());
    let start = p.now;
    assert_eq!(p.client.kex_deadline(), Some(start + KEX_TIMEOUT));
    p.exchange_kexinit().unwrap();
    p.now = start + KEX_TIMEOUT;
    let e = expect_error(p.deliver(&[]), TransportErrorKind::KeyExchange);
    assert!(e.message().contains("120 s"), "{e}");

    // The time the caller takes to decide about the host key is not the
    // server's: the clock stops while the decision is pending.
    let mut p = Pipe::new(Config::default(), ServerLists::default());
    p.accept = false;
    let start = p.now;
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    p.now = start + second;
    let events = p.send(&reply).unwrap();
    assert!(matches!(events[..], [Ev::HostKey(..)]), "{events:?}");
    p.now = start + KEX_TIMEOUT * 3;
    assert!(p.deliver(&[]).unwrap().is_empty());
    p.client.accept_host_key().unwrap();
    // From the decision on the server has two minutes again.
    assert!(p.deliver(&[]).unwrap().is_empty());
    assert_eq!(p.client.kex_deadline(), Some(p.now + KEX_TIMEOUT));
    p.now += KEX_TIMEOUT - second;
    let newkeys = p.server.newkeys();
    assert_eq!(p.deliver(&newkeys).unwrap(), [Ev::KexDone]);

    // A caller that did not read the socket for reasons of its own (the
    // driver, while its reader is slow) restarts the clock.
    let (mut p, init) = in_key_exchange(Stage::WeStarted);
    let start = p.now;
    p.now = start + KEX_TIMEOUT * 5;
    p.client.restart_kex_deadline(p.now);
    assert_eq!(p.client.kex_deadline(), Some(p.now + KEX_TIMEOUT));
    assert_eq!(p.finish_kex(&init).unwrap(), [Ev::KexDone]);
}

// spec: none
// Security review 2026-12-22, finding 5: the output buffer does not keep
// what was sent. The review's case is an upload to a server that reads
// steadily in small pieces: the driver refills the buffer to its mark
// after every partial write, so the buffer is never empty, and the bytes
// already written stayed in front of it for the whole upload (512 MB
// live after 300 MB sent). The buffer may hold the unsent bytes, as many
// sent bytes in front of them, and what `Vec` reserves when it doubles.
#[test]
fn the_output_buffer_does_not_keep_what_was_sent() {
    /// The driver's mark (`client::OUTPUT_HIGH_WATER`).
    const MARK: usize = 256 * 1024;
    const WRITE: usize = 16 * 1024;
    const TOTAL: usize = 64 * 1024 * 1024;
    let mut p = connected(
        Config {
            rekey_bytes: u64::MAX,
            ..Config::default()
        },
        ServerLists::default(),
    );
    let mut payload = vec![0x5a; 32 * 1024 + 9];
    payload[0] = 94;
    let packet = payload.len() + HEADER_LEN + MAX_TRAILER_LEN;
    // Unsent bytes, the same again in front of them, doubled by `Vec`.
    let bound = 4 * (MARK + packet);
    /// Writes up to `n` bytes of the client's output to the server, which
    /// checks every packet that is complete.
    fn write(p: &mut Pipe, n: usize, payload: &[u8]) -> usize {
        let n = n.min(p.client.output().len());
        let bytes = p.client.output()[..n].to_vec();
        p.client.consume_output(n);
        // Moving the rest did not change it.
        for got in p.server.read(&bytes) {
            assert!(got == payload, "a packet arrived changed");
        }
        n
    }
    let mut written = 0;
    let mut peak = 0;
    while written < TOTAL {
        while p.client.output().len() < MARK {
            p.client.send_payload(&payload).unwrap();
        }
        written += write(&mut p, WRITE, &payload);
        peak = peak.max(p.client.output_buffer_capacity());
        assert!(
            peak <= bound,
            "the output buffer has grown to {peak} bytes after {written} bytes were written; \
             the bound is {bound}"
        );
    }

    // The moving is amortised: below OUTPUT_COMPACT_MIN nothing moves, and
    // nothing moves while the unsent bytes are more than the sent ones.
    // Seen from outside: the unsent bytes stay where they are.
    write(&mut p, usize::MAX, &payload);
    while p.client.output().len() < MARK {
        p.client.send_payload(&payload).unwrap();
    }
    let at = p.client.output().as_ptr() as usize;
    write(&mut p, OUTPUT_COMPACT_MIN - 1, &payload);
    assert_eq!(
        p.client.output().as_ptr() as usize,
        at + OUTPUT_COMPACT_MIN - 1,
        "a short write moved the buffer"
    );
    write(&mut p, 1, &payload);
    assert_eq!(
        p.client.output().as_ptr() as usize,
        at + OUTPUT_COMPACT_MIN,
        "the buffer was moved although more is unsent than was sent"
    );
    // Once the sent bytes are as many as the unsent ones, they go.
    let half = p.client.output().len().div_ceil(2) + OUTPUT_COMPACT_MIN;
    write(&mut p, half, &payload);
    assert_eq!(
        p.client.output().as_ptr() as usize,
        at,
        "the buffer was not moved"
    );
    write(&mut p, usize::MAX, &payload);

    // A burst is not kept either: after 8 MiB went out in one piece the
    // buffer is back at what it keeps.
    while p.client.output().len() < 8 * 1024 * 1024 {
        p.client.send_payload(&payload).unwrap();
    }
    assert!(p.client.output_buffer_capacity() >= 8 * 1024 * 1024);
    write(&mut p, usize::MAX, &payload);
    assert!(
        p.client.output_buffer_capacity() <= OUTPUT_KEEP_CAPACITY,
        "{} bytes are kept",
        p.client.output_buffer_capacity()
    );
    // And the buffer still works.
    p.client.send_payload(&payload).unwrap();
    assert_eq!(p.client_sent(), [payload]);
}

// spec: RFC4253:7.1:47 RFC4253:7:7
// RFC 4253, 7.1: "If the other party's guess was wrong, and this field
// was TRUE, the next packet MUST be silently ignored". Ignored is not
// skipped: with zlib in force (a key exchange after the first) the
// packet is part of the deflate stream, and the server's reply that
// follows refers back to it. Security review 2026-12-22, finding 6: the
// packet was dropped before it was inflated and the stream lost its
// place.
#[test]
fn a_wrongly_guessed_packet_is_inflated_before_it_is_dropped() {
    for compressed in [false, true] {
        let (config, lists) = if compressed {
            (
                Config {
                    compression: vec!["zlib".into()],
                    ..Config::default()
                },
                ServerLists {
                    compression_c2s: "zlib".into(),
                    compression_s2c: "zlib".into(),
                    ..ServerLists::default()
                },
            )
        } else {
            (Config::default(), ServerLists::default())
        };
        let mut p = connected(config, lists);
        // Something for the deflate stream to refer back to.
        let mut text = vec![94u8];
        text.extend_from_slice(&[b'a'; 2000]);
        assert_eq!(p.send(&text).unwrap().len(), 1);

        // The server guesses a method that is not the one negotiated.
        p.server.lists.kex =
            "diffie-hellman-group14-sha256,curve25519-sha256,kex-strict-s-v00@openssh.com".into();
        p.server.lists.first_kex_packet_follows = true;
        let init = p.kexinit_only().unwrap();
        // The guessed packet: an init of the wrong method, compressible
        // and unlike what came before.
        let mut wrong = vec![31u8];
        wrong.extend_from_slice(&[b'b'; 3000]);
        assert_eq!(p.send(&wrong).unwrap(), [], "compressed: {compressed}");
        assert!(p.client.output().is_empty(), "no reply to the guess");
        // The reply and everything after it still inflate.
        assert_eq!(
            p.finish_kex(&init).unwrap(),
            [Ev::KexDone],
            "compressed: {compressed}"
        );
        assert_eq!(p.send(&text).unwrap().len(), 1);
    }
}

// spec: none
// Security review 2026-12-22, finding 3, in the transport: the answers it
// writes itself (SSH2_MSG_PING is answered with as many bytes as it has)
// do not pile up for a server that does not read them. Above the limit of
// unsent output no input is processed; it stays in the receive buffer,
// which is full then, and is processed when output was written. With
// compression a few bytes received are a long answer, so the limit is
// looked at before every packet, not once per read.
#[test]
fn input_waits_while_the_answers_are_not_written() {
    const PINGS: usize = 200;
    let data = vec![0x5a; 30_000];
    let ping = string_message(192, &data);
    let packet = ping.len() + HEADER_LEN + MAX_TRAILER_LEN;

    for (limit, compressed) in [
        (DEFAULT_UNSENT_OUTPUT_LIMIT, false),
        (300_000, false),
        // 30000 equal bytes are some forty when deflated.
        (300_000, true),
    ] {
        let lists = if compressed {
            ServerLists {
                compression_s2c: "zlib".into(),
                ..ServerLists::default()
            }
        } else {
            ServerLists::default()
        };
        let mut config = Config::default();
        if compressed {
            config.compression = vec!["zlib".into(), "none".into()];
        }
        let mut p = connected(config, lists);
        p.client.set_unsent_output_limit(limit);
        assert!(!p.client.is_input_paused());
        let mut wire = Vec::new();
        for _ in 0..PINGS {
            wire.extend_from_slice(&p.server.packet(&ping));
        }
        if compressed {
            assert!(wire.len() < PINGS * 200, "{} bytes", wire.len());
        }

        // The server sends everything; the client writes nothing.
        let mut fed = 0;
        loop {
            let taken = p.client.feed(&wire[fed..]);
            fed += taken;
            assert_eq!(p.client.poll_event(p.now).unwrap(), None);
            if taken == 0 {
                break;
            }
        }
        let bound = limit + packet;
        assert!(p.client.is_input_paused());
        assert!(
            p.client.output().len() <= bound,
            "{} bytes of answers are unsent, the bound is {bound} (compressed input: {compressed})",
            p.client.output().len()
        );
        assert!(p.client.output().len() >= limit);
        assert!(fed < wire.len() || compressed);

        // The answers are written, a packet's worth at a time: the input
        // goes on, nothing is lost, the bound holds all along.
        let mut pongs = 0;
        while pongs < PINGS {
            let n = p.client.output().len().min(packet);
            let bytes = p.client.output()[..n].to_vec();
            p.client.consume_output(n);
            for got in p.server.read(&bytes) {
                assert!(got == string_message(193, &data));
                pongs += 1;
            }
            fed += p.client.feed(&wire[fed..]);
            assert_eq!(p.client.poll_event(p.now).unwrap(), None);
            assert!(p.client.output().len() <= bound);
        }
        assert_eq!(fed, wire.len());
        assert!(p.client.output().is_empty());
        assert!(!p.client.is_input_paused());
    }
}

// spec: none
// Security review 2026-12-22, note on Terrapin (CVE-2023-48795; the
// paper's table of affected modes: ChaCha20-Poly1305, and CBC with an
// encrypt-then-MAC code; CTR with encrypt-then-MAC "vulnerable, but not
// practically exploitable"). Strict key exchange (OpenSSH PROTOCOL 1.10)
// is the countermeasure; with a server that does not offer it these modes
// stay negotiable, and the caller is told so that it can warn.
#[test]
fn modes_open_to_prefix_truncation_are_named_without_strict_key_exchange() {
    let p = connected(Config::default(), ServerLists::default());
    let base = *p.client.negotiated().unwrap();
    assert!(base.strict_kex);
    let with = |cipher: &'static str, mac: Option<&'static str>, strict_kex: bool| {
        fsfast_ssh::transport::NegotiatedAlgorithms {
            cipher_client_to_server: cipher,
            cipher_server_to_client: cipher,
            mac_client_to_server: mac,
            mac_server_to_client: mac,
            strict_kex,
            ..base
        }
    };
    let chacha = "chacha20-poly1305@openssh.com";
    let etm = Some("hmac-sha2-256-etm@openssh.com");
    // Exposed without strict key exchange.
    for (cipher, mac) in [
        (chacha, None),
        ("aes128-ctr", etm),
        ("aes256-ctr", Some("hmac-sha2-512-etm@openssh.com")),
        ("aes128-cbc", etm),
    ] {
        let mode = with(cipher, mac, false).prefix_truncation_exposure();
        let mode = mode.unwrap_or_else(|| panic!("{cipher} with {mac:?} is not named"));
        assert!(
            mode.contains(if cipher == chacha {
                "chacha20-poly1305"
            } else {
                "-etm"
            }),
            "{mode}"
        );
        // Not with it.
        assert_eq!(with(cipher, mac, true).prefix_truncation_exposure(), None);
    }
    // AES-GCM and CTR with a MAC over the plaintext are not affected.
    for (cipher, mac) in [
        ("aes128-gcm@openssh.com", None),
        ("aes256-gcm@openssh.com", None),
        ("aes128-ctr", Some("hmac-sha2-256")),
        ("aes256-ctr", Some("hmac-sha2-512")),
    ] {
        assert_eq!(with(cipher, mac, false).prefix_truncation_exposure(), None);
    }
    // One direction is enough.
    let one = fsfast_ssh::transport::NegotiatedAlgorithms {
        cipher_server_to_client: chacha,
        mac_server_to_client: None,
        ..with("aes128-gcm@openssh.com", None, false)
    };
    assert!(one.prefix_truncation_exposure().is_some());
    // Real handshakes with a server that does not offer strict key
    // exchange: what is negotiated is what the server has, and the answer
    // is the one for that mode.
    for (cipher, mac, exposed) in [
        (chacha, "hmac-sha2-256", Some(chacha)),
        ("aes128-gcm@openssh.com", "hmac-sha2-256", None),
        ("aes128-ctr", "hmac-sha2-256", None),
        (
            "aes128-ctr",
            "hmac-sha2-256-etm@openssh.com",
            Some("hmac-sha2-256-etm@openssh.com"),
        ),
    ] {
        let lists = ServerLists {
            cipher_c2s: cipher.into(),
            cipher_s2c: cipher.into(),
            mac_c2s: mac.into(),
            mac_s2c: mac.into(),
            ..ServerLists::not_strict()
        };
        let p = connected(Config::default(), lists);
        let negotiated = p.client.negotiated().unwrap();
        assert!(!negotiated.strict_kex);
        assert_eq!(negotiated.cipher_client_to_server, cipher);
        assert_eq!(
            negotiated.prefix_truncation_exposure(),
            exposed,
            "{negotiated:?}"
        );
    }
}
