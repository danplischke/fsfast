//! Throughput of the packet path, per cipher. Not a gate: timings are
//! noise on shared machines, so the test is ignored by default and its
//! numbers go to `docs/BENCHMARKS.md` by hand.
//!
//! ```text
//! cargo test --release -p fsfast-ssh --test transport_throughput -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod transport_common;

use std::time::{Duration, Instant};

use fsfast_ssh::transport::codec::{HEADER_LEN, MAX_TRAILER_LEN, Opened, Opener, Sealer};
use fsfast_ssh::transport::{Cipher, Config, Event, Mac};
use transport_common::{ServerLists, connected};

/// The payload of an SFTP read or write of 32 KiB, near enough.
const PAYLOAD: usize = 32 * 1024;
const MIB: f64 = 1024.0 * 1024.0;

fn combinations() -> Vec<(Cipher, Option<Mac>)> {
    let mut out = Vec::new();
    for cipher in Cipher::ALL {
        if cipher.is_aead() {
            out.push((cipher, None));
        } else {
            out.extend(Mac::ALL.map(|mac| (cipher, Some(mac))));
        }
    }
    out
}

/// The best of `rounds` timings of `packets` calls, as MiB of payload
/// per second: the best, because every disturbance makes a run slower.
fn best(rounds: usize, packets: usize, mut run: impl FnMut() -> Duration) -> f64 {
    let fastest = (0..rounds).map(|_| run()).min().unwrap();
    (packets * PAYLOAD) as f64 / MIB / fastest.as_secs_f64()
}

// spec: none
// A measurement, not a requirement: MiB/s of 32 KiB payloads through the
// sealer and the opener alone, and through the whole `Transport`
// (`send_payload` to wire bytes; wire bytes through `feed` and
// `poll_event` to the payload slice), single-threaded.
#[test]
#[ignore = "a measurement; run in release with --ignored --nocapture"]
fn transport_throughput() {
    let packets = if cfg!(debug_assertions) { 64 } else { 4096 };
    let rounds = 5;
    println!(
        "{} MiB of {PAYLOAD}-byte payloads per run, best of {rounds} runs, {} build",
        packets * PAYLOAD / (1024 * 1024),
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
    );
    println!(
        "{:<30} {:<30} {:>10} {:>10} {:>10} {:>10}",
        "cipher", "mac", "seal", "open", "send", "receive"
    );
    let payload = vec![0x5au8; PAYLOAD];
    for (cipher, mac) in combinations() {
        let key = vec![7u8; cipher.key_len()];
        let iv = vec![9u8; cipher.iv_len()];
        let mac_key = vec![3u8; mac.map_or(0, Mac::key_len)];

        // The codec alone. One buffer, reused: header, payload, trailer.
        let mut sealer = Sealer::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        let padding = vec![0u8; sealer.padding_len(PAYLOAD)];
        let mut out = Vec::with_capacity(HEADER_LEN + PAYLOAD + MAX_TRAILER_LEN);
        let mut sequence = 0u32;
        let seal = best(rounds, packets, || {
            let start = Instant::now();
            for _ in 0..packets {
                out.clear();
                out.extend_from_slice(&[0; HEADER_LEN]);
                out.extend_from_slice(&payload);
                sealer.seal(&mut out, 0, sequence, &padding).unwrap();
                sequence = sequence.wrapping_add(1);
            }
            start.elapsed()
        });

        // Opening needs a stream that was sealed in order: build it,
        // then time only the opening.
        let mut sealer = Sealer::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        let mut opener = Opener::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        let mut sequence = 0u32;
        let mut opened = 0u32;
        let mut stream = Vec::new();
        let open = best(rounds, packets, || {
            stream.clear();
            let mut starts = Vec::with_capacity(packets);
            for _ in 0..packets {
                starts.push(stream.len());
                stream.extend_from_slice(&[0; HEADER_LEN]);
                stream.extend_from_slice(&payload);
                let at = *starts.last().unwrap();
                sealer.seal(&mut stream, at, sequence, &padding).unwrap();
                sequence = sequence.wrapping_add(1);
            }
            let start = Instant::now();
            let mut at = 0;
            for _ in 0..packets {
                match opener.open(&mut stream[at..], opened, 35000).unwrap() {
                    Opened::Packet { wire_len, payload } => {
                        assert_eq!(payload.len(), PAYLOAD);
                        at += wire_len;
                    }
                    other => panic!("{other:?}"),
                }
                opened = opened.wrapping_add(1);
            }
            start.elapsed()
        });

        // The whole transport, after a real key exchange with the
        // scripted server. No rekeying in the middle of a run.
        let lists = ServerLists {
            cipher_c2s: cipher.name().into(),
            cipher_s2c: cipher.name().into(),
            mac_c2s: mac.map_or("hmac-sha2-256", Mac::name).into(),
            mac_s2c: mac.map_or("hmac-sha2-256", Mac::name).into(),
            ..ServerLists::default()
        };
        let config = Config {
            rekey_bytes: u64::MAX,
            rekey_packets: u64::from(u32::MAX),
            ..Config::default()
        };
        let mut pipe = connected(config, lists);
        let mut message = payload.clone();
        message[0] = 94;
        let send = best(rounds, packets, || {
            let start = Instant::now();
            for _ in 0..packets {
                pipe.client.send_payload(&message).unwrap();
                // What a driver does: write the bytes, mark them written.
                let n = pipe.client.output().len();
                std::hint::black_box(pipe.client.output());
                pipe.client.consume_output(n);
            }
            start.elapsed()
        });
        let now = pipe.now;
        let receive = best(rounds, packets, || {
            let mut wire = Vec::new();
            for _ in 0..packets {
                wire.extend(pipe.server.packet(&message));
            }
            let start = Instant::now();
            let mut rest = &wire[..];
            let mut got = 0;
            // What a driver does: read into the transport's buffer (here
            // a copy from memory instead of from the socket), then take
            // every event.
            while !rest.is_empty() || got < packets {
                let room = pipe.client.recv_buf();
                let n = room.len().min(rest.len());
                room[..n].copy_from_slice(&rest[..n]);
                pipe.client.received(n);
                rest = &rest[n..];
                while let Some(event) = pipe.client.poll_event(now).unwrap() {
                    match event {
                        Event::Payload { payload, .. } => {
                            assert_eq!(payload.len(), PAYLOAD);
                            std::hint::black_box(payload);
                            got += 1;
                        }
                        other => panic!("{other:?}"),
                    }
                }
            }
            start.elapsed()
        });
        println!(
            "{:<30} {:<30} {:>10.0} {:>10.0} {:>10.0} {:>10.0}",
            cipher.name(),
            mac.map_or("(implicit)", Mac::name),
            seal,
            open,
            send,
            receive
        );
    }
}
