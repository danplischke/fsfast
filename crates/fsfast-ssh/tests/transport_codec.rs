//! The packet codec on its own: known answers made by another
//! implementation, a mirror decoder written from the specifications, and
//! the signature verifier.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

#[path = "keys_common/mod.rs"]
mod keys_common;

use aws_lc_rs::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, chacha20_poly1305_openssh};
use aws_lc_rs::cipher::{self, EncryptingKey, EncryptionContext, UnboundCipherKey};
use aws_lc_rs::hmac;
use aws_lc_rs::iv::FixedLength;
use fsfast_ssh::ErrorKind;
use fsfast_ssh::keys::verify::{SIGNATURE_ALGORITHMS, key_algorithm_of, verify};
use fsfast_ssh::keys::{KeyAlgorithm, PublicKey};
use fsfast_ssh::transport::codec::{
    AEAD_TAG_LEN, HEADER_LEN, MAX_TRAILER_LEN, Opened, Opener, Sealer,
};
use fsfast_ssh::transport::{Cipher, Mac, TransportErrorKind};
use fsfast_ssh::wire;
use proptest::prelude::*;

fn unhex(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// sequence, payload, padding, wire.
type Packet = (u32, Vec<u8>, Vec<u8>, Vec<u8>);

struct Stream {
    cipher: Cipher,
    mac: Option<Mac>,
    key: Vec<u8>,
    iv: Vec<u8>,
    mac_key: Vec<u8>,
    packets: Vec<Packet>,
}

fn vectors() -> Vec<Stream> {
    let text = include_str!("transport_vectors.txt");
    let mut out: Vec<Stream> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let f: Vec<&str> = line.split(' ').collect();
        match f[0] {
            "keys" => out.push(Stream {
                cipher: Cipher::from_name(f[1]).unwrap(),
                mac: (f[2] != "-").then(|| Mac::from_name(f[2]).unwrap()),
                key: unhex(f[3]),
                iv: unhex(f[4]),
                mac_key: unhex(f[5]),
                packets: Vec::new(),
            }),
            "packet" => out.last_mut().unwrap().packets.push((
                f[1].parse().unwrap(),
                unhex(f[2]),
                unhex(f[3]),
                unhex(f[4]),
            )),
            other => panic!("{other}"),
        }
    }
    out
}

fn seal(sealer: &mut Sealer, sequence: u32, payload: &[u8], padding: &[u8]) -> Vec<u8> {
    // In front: bytes of an earlier packet that must stay as they are.
    let mut out = vec![0xee; 3];
    out.extend_from_slice(&[0; HEADER_LEN]);
    out.extend_from_slice(payload);
    sealer.seal(&mut out, 3, sequence, padding).unwrap();
    assert_eq!(out[..3], [0xee; 3]);
    out.split_off(3)
}

// spec: RFC4253:6:1 RFC4253:6:2 RFC4253:6:3 RFC4253:6:5 RFC4253:6:6 RFC4253:6:7 RFC4253:6:14 RFC4253:6:21 RFC4253:6.3:1 RFC4253:6.3:2 RFC4253:6.3:3 RFC4253:6.4:3 RFC4253:6.4:4 RFC4253:6.4:5 RFC4253:6.4:6 RFC4253:6.4:10 RFC4253:6.4:11 RFC4253:6.4:15 RFC4253:6.4:16 RFC4253:6.4:22 RFC4344:4:2 RFC4344:4:4 RFC4344:4:5 RFC4344:4:6 RFC4344:4:17 RFC4344:4:18 RFC4344:4:19 RFC4344:4:20 RFC4344:4:21 RFC4344:4:22 RFC4344:4:23 RFC4344:4:24 RFC4344:4:25 RFC4344:4:26 RFC4344:4:27 RFC4344:4:29 RFC4344:4:30 RFC5647:4.1:1 RFC5647:5.1:9 RFC5647:5.2:1 RFC5647:5.2:2 RFC5647:5.2:3 RFC5647:5.2:4 RFC5647:5.2:5 RFC5647:5.2:6 RFC5647:6.1:1 RFC5647:6.1:3 RFC5647:6.1:4 RFC5647:6.1:5 RFC5647:6.2:1 RFC5647:6.2:3 RFC5647:6.2:4 RFC5647:6.2:5 RFC5647:6.3:1 RFC5647:6.3:2 RFC5647:7.1:1 RFC5647:7.1:2 RFC5647:7.1:3 RFC5647:7.1:4 RFC5647:7.2:1 RFC5647:7.2:2 RFC5647:7.2:3 RFC5647:7.2:4 RFC5647:7.2:5 RFC5647:7.2:9 RFC5647:8.1:1 RFC5647:8.2:1 RFC6668:2:1 RFC6668:2:3 RFC6668:2:6 RFC6668:2:8 OPENSSH-PROTOCOL:1.5:2 OPENSSH-PROTOCOL:1.5:3 OPENSSH-PROTOCOL:1.5:4 OPENSSH-PROTOCOL:1.5:5 OPENSSH-PROTOCOL:1.5:6 OPENSSH-PROTOCOL:1.5:7 OPENSSH-PROTOCOL:1.5:8 OPENSSH-PROTOCOL:1.5:9 OPENSSH-PROTOCOL:1.6:1 OPENSSH-PROTOCOL:1.7:1 OPENSSH-CHACHA:1:1 OPENSSH-CHACHA:1:2 OPENSSH-CHACHA:3:2 OPENSSH-CHACHA:3:3 OPENSSH-CHACHA:3:4 OPENSSH-CHACHA:3:5 OPENSSH-CHACHA:3:6 OPENSSH-CHACHA:3:7 OPENSSH-CHACHA:4:1 OPENSSH-CHACHA:4:2 OPENSSH-CHACHA:4:4 OPENSSH-CHACHA:4:6 OPENSSH-CHACHA:4:7 OPENSSH-CHACHA:4:8 OPENSSH-CHACHA:4:9
// RFC 4253, 6; RFC 4344, 4; RFC 5647, 7; RFC 6668, 2; OpenSSH PROTOCOL
// 1.5 to 1.7 and PROTOCOL.chacha20poly1305: for every cipher and MAC,
// the packets we build are byte for byte the ones Python's `cryptography`
// package builds from the same keys, payloads and padding
// (tests/transport_vectors.py, written from the texts), and we read its
// packets back, whole and one byte at a time. In each stream the
// sequence number wraps from 2^32 - 1 to 0, the AES-CTR counter block
// wraps from 2^128 - 1 to 0 (it is one 128-bit number, most significant
// byte first, that goes on from packet to packet), and the AES-GCM
// invocation counter wraps from 2^64 - 1 to 0 with the fixed field
// unchanged.
#[test]
fn packets_match_known_answers_of_another_implementation() {
    let streams = vectors();
    assert_eq!(streams.len(), 15);
    for s in &streams {
        let what = format!("{} {:?}", s.cipher.name(), s.mac.map(Mac::name));
        assert_eq!(s.packets.len(), 5);
        let mut sealer = Sealer::new(s.cipher, s.mac, &s.key, &s.iv, &s.mac_key).unwrap();
        let mut whole = Opener::new(s.cipher, s.mac, &s.key, &s.iv, &s.mac_key).unwrap();
        let mut bytewise = Opener::new(s.cipher, s.mac, &s.key, &s.iv, &s.mac_key).unwrap();
        for (sequence, payload, padding, wire) in &s.packets {
            assert_eq!(sealer.padding_len(payload.len()), padding.len(), "{what}");
            assert_eq!(
                &seal(&mut sealer, *sequence, payload, padding),
                wire,
                "{what}"
            );

            // With the next packet's first bytes behind it.
            let mut buf = wire.clone();
            buf.extend_from_slice(&[0x55; 7]);
            let opened = whole.open(&mut buf, *sequence, 35000).unwrap();
            let Opened::Packet {
                wire_len,
                payload: range,
            } = opened
            else {
                panic!("{what}: {opened:?}");
            };
            assert_eq!(wire_len, wire.len());
            assert_eq!(&buf[range], payload, "{what}");
            assert_eq!(buf[wire_len..], [0x55; 7]);

            // One byte at a time: never a packet early, and the count
            // asked for is always more than there is and never more than
            // the packet.
            let mut buf = Vec::new();
            for (i, byte) in wire.iter().enumerate() {
                buf.push(*byte);
                match bytewise.open(&mut buf, *sequence, 35000).unwrap() {
                    Opened::NeedMore(n) => {
                        assert!(n > buf.len() && n <= wire.len(), "{what}: {n} at {i}");
                    }
                    Opened::Packet {
                        wire_len,
                        payload: range,
                    } => {
                        assert_eq!(i + 1, wire.len(), "{what}");
                        assert_eq!(wire_len, wire.len());
                        assert_eq!(&buf[range], payload, "{what}");
                    }
                }
            }
        }
    }
}

// spec: RFC4253:6.4:1 RFC4253:6.4:15 RFC5647:4.2:1 RFC5647:6.3:2 RFC5647:8.1:1 OPENSSH-CHACHA:3:4 OPENSSH-CHACHA:3:6 OPENSSH-CHACHA:4:3 OPENSSH-CHACHA:4:5
// RFC 4253, 6.4; RFC 5647, 7.3: the known packets with any one bit of
// the tag or MAC changed, with the tag cut by a byte and completed by a
// wrong one, or read with another sequence number (where the mode uses
// it), are refused as integrity failures, and no plaintext is returned.
#[test]
fn a_wrong_tag_or_sequence_number_is_an_integrity_failure() {
    for s in &vectors() {
        let what = format!("{} {:?}", s.cipher.name(), s.mac.map(Mac::name));
        let (sequence, _, _, wire) = &s.packets[0];
        let tag_len = s.mac.map_or(AEAD_TAG_LEN, Mac::tag_len);
        let open = |wire: &[u8], sequence: u32| {
            let mut opener = Opener::new(s.cipher, s.mac, &s.key, &s.iv, &s.mac_key).unwrap();
            let mut buf = wire.to_vec();
            opener.open(&mut buf, sequence, 35000)
        };
        assert!(matches!(open(wire, *sequence), Ok(Opened::Packet { .. })));
        for bit in 0..tag_len * 8 {
            let mut bad = wire.clone();
            let at = wire.len() - tag_len + bit / 8;
            bad[at] ^= 1 << (bit % 8);
            let e = open(&bad, *sequence).unwrap_err();
            assert_eq!(e.kind(), TransportErrorKind::Integrity, "{what} bit {bit}");
            assert_eq!(e.reason().unwrap().0, 5);
        }
        // The sequence number is part of the MAC and of the ChaCha20
        // nonce; AES-GCM does not use it (its own counter takes its
        // place).
        let other = open(wire, sequence.wrapping_add(1));
        if matches!(s.cipher, Cipher::Aes128Gcm | Cipher::Aes256Gcm) {
            assert!(other.is_ok(), "{what}");
        } else {
            // With ChaCha20 the length is decrypted with the wrong nonce
            // too, so it may be the length that is refused.
            match other {
                Err(e) => assert!(matches!(
                    e.kind(),
                    TransportErrorKind::Integrity | TransportErrorKind::Protocol
                )),
                Ok(Opened::NeedMore(_)) => assert_eq!(s.cipher, Cipher::ChaCha20Poly1305),
                Ok(other) => panic!("{what}: {other:?}"),
            }
        }
    }
}

// spec: RFC5647:5.1:9 RFC5647:5.1:10 RFC6668:2:4 RFC6668:2:7 RFC6668:2:9 OPENSSH-CHACHA:3:1
// The codec's own contract: key material of the wrong length is refused
// when the state is built, an AES-CTR cipher without a MAC is refused,
// and a packet handed to `seal` with no payload or with the wrong number
// of padding bytes is refused, not sent.
#[test]
fn wrong_key_lengths_and_misuse_are_refused() {
    for cipher in Cipher::ALL {
        let mac = (!cipher.is_aead()).then_some(Mac::HmacSha256);
        let key = vec![1u8; cipher.key_len()];
        let iv = vec![2u8; cipher.iv_len()];
        let mac_key = vec![3u8; mac.map_or(0, Mac::key_len)];
        Sealer::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        assert!(Sealer::new(cipher, mac, &key[1..], &iv, &mac_key).is_err());
        assert!(Opener::new(cipher, mac, &[key.clone(), vec![0]].concat(), &iv, &mac_key).is_err());
        if cipher.iv_len() > 0 {
            assert!(Sealer::new(cipher, mac, &key, &iv[1..], &mac_key).is_err());
        }
        if !cipher.is_aead() {
            assert!(Opener::new(cipher, mac, &key, &iv, &mac_key[1..]).is_err());
            assert!(Sealer::new(cipher, None, &key, &iv, &[]).is_err());
        }
        let mut sealer = Sealer::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        assert!(sealer.is_encrypted());
        let mut empty = vec![0; HEADER_LEN];
        let e = sealer.seal(&mut empty, 0, 0, &[0; 8]).unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::Usage);
        let mut one = vec![0; HEADER_LEN + 1];
        let wrong = vec![0; sealer.padding_len(1) + 1];
        assert!(sealer.seal(&mut one, 0, 0, &wrong).is_err());
    }
    assert!(!Sealer::clear().is_encrypted());
    assert!(!Opener::clear().is_encrypted());
    assert_eq!(MAX_TRAILER_LEN, 19 + 64);
    for mac in Mac::ALL {
        assert_eq!(Mac::from_name(mac.name()), Some(mac));
        assert_eq!(mac.key_len(), mac.tag_len());
    }
    for cipher in Cipher::ALL {
        assert_eq!(Cipher::from_name(cipher.name()), Some(cipher));
    }
    assert_eq!(Cipher::from_name("aes128-cbc"), None);
    assert_eq!(Mac::from_name("hmac-sha1"), None);
    // RFC 6668, 2: considered and not added.
    assert_eq!(Mac::from_name("hmac-sha2-224"), None);
    assert_eq!(Mac::from_name("hmac-sha2-384"), None);
}

// ----- a mirror decoder -----------------------------------------------------

/// The receiving side written a second time, the plain way: copies,
/// one-shot primitives, no state shared with the crate's `Opener` beyond
/// the keys. AES-GCM, AES-CTR and HMAC are aws-lc's one-shot calls put
/// together here from the texts; ChaCha20-Poly1305 is aws-lc's OpenSSH
/// construction, which the crate uses too (its independence comes from
/// the Python vectors above).
struct Mirror {
    cipher: Cipher,
    mac: Option<Mac>,
    key: Vec<u8>,
    iv: Vec<u8>,
    mac_key: Vec<u8>,
    /// AES-CTR: blocks used so far. AES-GCM: packets so far.
    counter: u128,
}

impl Mirror {
    fn ctr(&mut self, data: &mut [u8]) {
        assert_eq!(data.len() % 16, 0);
        let algorithm = match self.cipher {
            Cipher::Aes128Ctr => &cipher::AES_128,
            Cipher::Aes192Ctr => &cipher::AES_192,
            _ => &cipher::AES_256,
        };
        let start = u128::from_be_bytes(self.iv.clone().try_into().unwrap());
        let block = start.wrapping_add(self.counter);
        self.counter += (data.len() / 16) as u128;
        let key = EncryptingKey::ctr(UnboundCipherKey::new(algorithm, &self.key).unwrap()).unwrap();
        // Two calls if the counter wraps inside: the library's own wrap
        // is not relied on.
        let until_wrap = (u128::MAX - block).saturating_add(1);
        let first = (data.len() / 16).min(usize::try_from(until_wrap).unwrap_or(usize::MAX)) * 16;
        let (a, b) = data.split_at_mut(first);
        let context = |n: u128| EncryptionContext::Iv128(FixedLength::from(n.to_be_bytes()));
        key.less_safe_encrypt(a, context(block)).unwrap();
        if !b.is_empty() {
            let key =
                EncryptingKey::ctr(UnboundCipherKey::new(algorithm, &self.key).unwrap()).unwrap();
            key.less_safe_encrypt(b, context(0)).unwrap();
        }
    }

    /// Takes one packet off the front of `wire`; returns the payload and
    /// the number of bytes used.
    fn open(&mut self, wire: &[u8], sequence: u32) -> (Vec<u8>, usize) {
        let body: Vec<u8>;
        let used;
        match (self.cipher, self.mac) {
            (Cipher::Aes128Gcm | Cipher::Aes256Gcm, _) => {
                let algorithm = if self.cipher == Cipher::Aes128Gcm {
                    &aead::AES_128_GCM
                } else {
                    &aead::AES_256_GCM
                };
                let length = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
                let mut nonce = [0u8; 12];
                nonce[..4].copy_from_slice(&self.iv[..4]);
                let first = u64::from_be_bytes(self.iv[4..].try_into().unwrap());
                nonce[4..].copy_from_slice(&first.wrapping_add(self.counter as u64).to_be_bytes());
                self.counter += 1;
                let key = LessSafeKey::new(UnboundKey::new(algorithm, &self.key).unwrap());
                let mut sealed = wire[4..4 + length + 16].to_vec();
                let plain = key
                    .open_in_place(
                        Nonce::assume_unique_for_key(nonce),
                        Aad::from(&wire[..4]),
                        &mut sealed,
                    )
                    .unwrap();
                body = plain.to_vec();
                used = 4 + length + 16;
            }
            (Cipher::ChaCha20Poly1305, _) => {
                let key: [u8; 64] = self.key.clone().try_into().unwrap();
                let key = chacha20_poly1305_openssh::OpeningKey::new(&key);
                let length = key.decrypt_packet_length(sequence, wire[..4].try_into().unwrap());
                let length = u32::from_be_bytes(length) as usize;
                let mut packet = wire[..4 + length].to_vec();
                let tag: [u8; 16] = wire[4 + length..4 + length + 16].try_into().unwrap();
                body = key
                    .open_in_place(sequence, &mut packet, &tag)
                    .unwrap()
                    .to_vec();
                used = 4 + length + 16;
            }
            (_, Some(mac)) => {
                let algorithm = if mac.tag_len() == 64 {
                    hmac::HMAC_SHA512
                } else {
                    hmac::HMAC_SHA256
                };
                let mac_key = hmac::Key::new(algorithm, &self.mac_key);
                let tag_len = mac.tag_len();
                let mut signed = sequence.to_be_bytes().to_vec();
                if mac.is_etm() {
                    let length = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
                    signed.extend_from_slice(&wire[..4 + length]);
                    hmac::verify(&mac_key, &signed, &wire[4 + length..4 + length + tag_len])
                        .unwrap();
                    let mut data = wire[4..4 + length].to_vec();
                    self.ctr(&mut data);
                    body = data;
                    used = 4 + length + tag_len;
                } else {
                    let mut first = wire[..16].to_vec();
                    self.ctr(&mut first);
                    let length = u32::from_be_bytes(first[..4].try_into().unwrap()) as usize;
                    let mut rest = wire[16..4 + length].to_vec();
                    self.ctr(&mut rest);
                    first.extend_from_slice(&rest);
                    signed.extend_from_slice(&first);
                    hmac::verify(&mac_key, &signed, &wire[4 + length..4 + length + tag_len])
                        .unwrap();
                    body = first[4..].to_vec();
                    used = 4 + length + tag_len;
                }
            }
            (_, None) => unreachable!(),
        }
        let padding = body[0] as usize;
        assert!(padding >= 4, "padding of {padding}");
        (body[1..body.len() - padding].to_vec(), used)
    }
}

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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    // spec: RFC4253:6:10 RFC4253:6:17 RFC4344:4:3
    // RFC 4253, 6: for every cipher, any sequence of payloads sealed by
    // the client's encoder is read back by the mirror decoder and by the
    // crate's decoder, from one contiguous stream, starting at any
    // sequence number and with any IV; every packet's padded part is a
    // multiple of the block and its padding is 4 to block + 3 bytes.
    #[test]
    fn payload_sequences_round_trip_through_the_mirror_decoder(
        which in 0usize..15,
        seed in any::<[u8; 32]>(),
        first_sequence in any::<u32>(),
        payloads in prop::collection::vec(prop::collection::vec(any::<u8>(), 1..1200), 1..10),
        big in prop::option::of(30_000usize..34_912),
    ) {
        let (cipher, mac) = combinations().swap_remove(which);
        let material = |label: u8, len: usize| -> Vec<u8> {
            (0..len).map(|i| seed[i % 32] ^ label ^ (i / 32) as u8).collect()
        };
        let key = material(1, cipher.key_len());
        let iv = material(2, cipher.iv_len());
        let mac_key = material(3, mac.map_or(0, Mac::key_len));
        let mut sealer = Sealer::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        let mut opener = Opener::new(cipher, mac, &key, &iv, &mac_key).unwrap();
        let mut mirror = Mirror { cipher, mac, key, iv, mac_key, counter: 0 };

        let mut payloads = payloads;
        if let Some(len) = big {
            payloads.push(vec![0xa5; len]);
        }
        let mut stream = Vec::new();
        let block = cipher.block_len();
        for (i, payload) in payloads.iter().enumerate() {
            let padding = vec![i as u8; sealer.padding_len(payload.len())];
            prop_assert!((4..4 + block).contains(&padding.len()));
            let start = stream.len();
            stream.extend_from_slice(&[0; HEADER_LEN]);
            stream.extend_from_slice(payload);
            let sequence = first_sequence.wrapping_add(i as u32);
            sealer.seal(&mut stream, start, sequence, &padding).unwrap();
            let tag = mac.map_or(AEAD_TAG_LEN, Mac::tag_len);
            let outside = cipher.is_aead() || mac.is_some_and(Mac::is_etm);
            let padded = stream.len() - start - tag - if outside { 4 } else { 0 };
            prop_assert_eq!(padded % block, 0);
        }

        let mut at = 0;
        let mut ours = stream.clone();
        for (i, payload) in payloads.iter().enumerate() {
            let sequence = first_sequence.wrapping_add(i as u32);
            let (theirs, used) = mirror.open(&stream[at..], sequence);
            prop_assert_eq!(&theirs, payload);
            match opener.open(&mut ours[at..], sequence, 35000).unwrap() {
                Opened::Packet { wire_len, payload: range } => {
                    prop_assert_eq!(wire_len, used);
                    prop_assert_eq!(&ours[at..][range], &payload[..]);
                }
                other => prop_assert!(false, "{:?}", other),
            }
            at += used;
        }
        prop_assert_eq!(at, stream.len());
    }
}

// ----- signatures -----------------------------------------------------------

fn with_sshsig(algorithm: KeyAlgorithm) -> Vec<&'static str> {
    keys_common::names("")
        .filter(|name| keys_common::dir().join(format!("{name}.sshsig")).exists())
        .filter(|name| keys_common::public(name).0.algorithm() == algorithm)
        .collect()
}

// spec: RFC4253:6.6:14 RFC4253:6.6:21 RFC8709:7:1
// RFC 4253, 6.6 and the RFCs of the key types: signatures that OpenSSH's
// ssh-keygen and openssl made with the test keys verify, for every
// algorithm we negotiate except ssh-rsa (which OpenSSH no longer signs
// with outside a connection: the sshd test covers it); the same
// signature does not verify for other data, another key, or with one bit
// changed.
#[test]
fn signatures_made_by_openssh_and_openssl_verify() {
    let data = keys_common::sshsig_signed_data();
    let mut seen = Vec::new();
    for algorithm in [
        KeyAlgorithm::Ed25519,
        KeyAlgorithm::EcdsaP256,
        KeyAlgorithm::EcdsaP384,
        KeyAlgorithm::EcdsaP521,
        KeyAlgorithm::Rsa,
    ] {
        let names = with_sshsig(algorithm);
        assert!(!names.is_empty(), "{algorithm:?}");
        for name in names {
            let (public, _) = keys_common::public(name);
            let theirs = keys_common::sshsig(name).signature;
            let mut r = wire::Reader::new(&theirs);
            let named = String::from_utf8(r.string().unwrap().to_vec()).unwrap();
            verify(&public, &named, &data, &theirs).unwrap_or_else(|e| panic!("{name}: {e}"));
            seen.push(named.clone());

            let e = verify(&public, &named, b"other data", &theirs).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Crypto, "{name}");
            let mut flipped = theirs.clone();
            let last = flipped.len() - 1;
            flipped[last] ^= 1;
            assert!(verify(&public, &named, &data, &flipped).is_err(), "{name}");
            let mut longer = theirs.clone();
            longer.push(0);
            let e = verify(&public, &named, &data, &longer).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Malformed, "{name}");
        }
    }
    // openssl's bare signatures of message.txt, wrapped as SSH does.
    let message = keys_common::data("message.txt");
    let (rsa, _) = keys_common::public("pem_rsa_2048");
    for algorithm in ["rsa-sha2-256", "rsa-sha2-512"] {
        let bare = keys_common::data(&format!("pem_rsa_2048.{algorithm}.sig"));
        let mut blob = Vec::new();
        wire::put_string(&mut blob, algorithm.as_bytes()).unwrap();
        wire::put_string(&mut blob, &bare).unwrap();
        verify(&rsa, algorithm, &message, &blob).unwrap();
        seen.push(algorithm.to_owned());
        // The hash is part of the algorithm: the SHA-256 signature is not
        // a SHA-512 one, also when relabelled.
        let other = if algorithm == "rsa-sha2-256" {
            "rsa-sha2-512"
        } else {
            "rsa-sha2-256"
        };
        let e = verify(&rsa, other, &message, &blob).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Malformed);
        let mut relabelled = Vec::new();
        wire::put_string(&mut relabelled, other.as_bytes()).unwrap();
        wire::put_string(&mut relabelled, &bare).unwrap();
        let e = verify(&rsa, other, &message, &relabelled).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Crypto);
        let e = verify(&rsa, "ssh-rsa", &message, &{
            let mut b = Vec::new();
            wire::put_string(&mut b, b"ssh-rsa").unwrap();
            wire::put_string(&mut b, &bare).unwrap();
            b
        })
        .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Crypto);
    }
    let (ed, _) = keys_common::public("openssl_pkcs8_ed25519");
    let mut blob = Vec::new();
    wire::put_string(&mut blob, b"ssh-ed25519").unwrap();
    wire::put_string(
        &mut blob,
        &keys_common::data("openssl_pkcs8_ed25519.ed25519.sig"),
    )
    .unwrap();
    verify(&ed, "ssh-ed25519", &message, &blob).unwrap();
    // Another key of the same type.
    let (other, _) = keys_common::public("openssh_ed25519");
    assert_eq!(
        verify(&other, "ssh-ed25519", &message, &blob)
            .unwrap_err()
            .kind(),
        ErrorKind::Crypto
    );
    for algorithm in [
        "ssh-ed25519",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
        "rsa-sha2-256",
        "rsa-sha2-512",
    ] {
        assert!(
            seen.iter().any(|s| s == algorithm),
            "{algorithm} was not exercised"
        );
    }
}

// spec: RFC4253:6.6:8 RFC4253:6.6:13 RFC4253:6.6:14 RFC4253:6.6:22 RFC8332:3:12 RFC8332:3.1:3
// RFC 4253, 6.6 and our limits: the key must be of the type the
// negotiated algorithm needs; an algorithm we do not have, a signature
// that names another algorithm and signature blobs of the wrong shape
// are refused; an RSA signature with its
// leading zero bytes removed is taken, as OpenSSH takes it, and one
// longer than the modulus is not.
#[test]
fn signatures_of_the_wrong_shape_are_refused() {
    let data = b"exchange hash";
    assert_eq!(SIGNATURE_ALGORITHMS.len(), 7);
    for name in SIGNATURE_ALGORITHMS {
        assert!(key_algorithm_of(name).is_some());
    }
    assert_eq!(key_algorithm_of("ssh-dss"), None);
    assert_eq!(key_algorithm_of("ssh-ed25519-cert-v01@openssh.com"), None);
    assert_eq!(key_algorithm_of("ssh-rsa"), Some(KeyAlgorithm::Rsa));

    let ed = keys_common::load("openssh_ed25519");
    let good = ed.sign("ssh-ed25519", data).unwrap();
    verify(ed.public_key(), "ssh-ed25519", data, &good).unwrap();
    let kind = |key: &PublicKey, algorithm: &str, signature: &[u8]| {
        verify(key, algorithm, data, signature).unwrap_err().kind()
    };
    assert_eq!(
        kind(ed.public_key(), "ssh-dss", &good),
        ErrorKind::Unsupported
    );
    assert_eq!(
        kind(ed.public_key(), "rsa-sha2-512", &good),
        ErrorKind::Malformed
    );
    let p256 = keys_common::load("openssh_ecdsa_p256");
    assert_eq!(
        kind(p256.public_key(), "ssh-ed25519", &good),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(p256.public_key(), "ecdsa-sha2-nistp384", &good),
        ErrorKind::Malformed
    );
    // 63 and 65 bytes of Ed25519 signature; an empty blob; nothing.
    for len in [0usize, 63, 65] {
        let mut blob = Vec::new();
        wire::put_string(&mut blob, b"ssh-ed25519").unwrap();
        wire::put_string(&mut blob, &vec![7; len]).unwrap();
        assert_eq!(
            kind(ed.public_key(), "ssh-ed25519", &blob),
            ErrorKind::Malformed
        );
    }
    assert_eq!(
        kind(ed.public_key(), "ssh-ed25519", &[]),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(ed.public_key(), "ssh-ed25519", &good[..good.len() - 1]),
        ErrorKind::Malformed
    );

    // ECDSA: r or s longer than the field, bytes after s, r = 0.
    let ours = p256.sign("ecdsa-sha2-nistp256", data).unwrap();
    verify(p256.public_key(), "ecdsa-sha2-nistp256", data, &ours).unwrap();
    let ecdsa = |r: &[u8], s: &[u8], extra: &[u8]| {
        let mut inner = Vec::new();
        wire::put_mpint(&mut inner, r).unwrap();
        wire::put_mpint(&mut inner, s).unwrap();
        inner.extend_from_slice(extra);
        let mut blob = Vec::new();
        wire::put_string(&mut blob, b"ecdsa-sha2-nistp256").unwrap();
        wire::put_string(&mut blob, &inner).unwrap();
        blob
    };
    let p = p256.public_key();
    assert_eq!(
        kind(p, "ecdsa-sha2-nistp256", &ecdsa(&[1; 33], &[1; 32], &[])),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(p, "ecdsa-sha2-nistp256", &ecdsa(&[1; 32], &[1; 32], &[0])),
        ErrorKind::Malformed
    );
    assert_eq!(
        kind(p, "ecdsa-sha2-nistp256", &ecdsa(&[], &[1; 32], &[])),
        ErrorKind::Crypto
    );
    assert_eq!(
        kind(p, "ecdsa-sha2-nistp256", &ecdsa(&[1; 32], &[1; 32], &[])),
        ErrorKind::Crypto
    );

    // RSA.
    let rsa = keys_common::load("openssh_rsa_2048");
    let signature = |blob: &[u8]| {
        let mut out = Vec::new();
        wire::put_string(&mut out, b"rsa-sha2-256").unwrap();
        wire::put_string(&mut out, blob).unwrap();
        out
    };
    // Sign until the signature starts with a zero byte: about one in 256
    // messages; a fixed search keeps the test deterministic.
    let mut found = false;
    for i in 0u32..5000 {
        let message = i.to_be_bytes();
        let signed = rsa.sign("rsa-sha2-256", &message).unwrap();
        let mut r = wire::Reader::new(&signed);
        r.string().unwrap();
        let blob = r.string().unwrap();
        assert_eq!(blob.len(), 256);
        if blob[0] == 0 {
            verify(
                rsa.public_key(),
                "rsa-sha2-256",
                &message,
                &signature(&blob[1..]),
            )
            .unwrap();
            verify(rsa.public_key(), "rsa-sha2-256", &message, &signed).unwrap();
            let longer = [&[0u8][..], blob].concat();
            let e = verify(
                rsa.public_key(),
                "rsa-sha2-256",
                &message,
                &signature(&longer),
            );
            assert_eq!(e.unwrap_err().kind(), ErrorKind::Malformed);
            found = true;
            break;
        }
    }
    assert!(found, "no signature with a leading zero byte in 5000");
    assert_eq!(
        kind(rsa.public_key(), "rsa-sha2-256", &signature(&[])),
        ErrorKind::Crypto
    );
}

// spec: RFC8332:5.1:1
// RFC 8332, 5.1 "Key Size and Signature Hash": the advice is NIST's
// minimum of 2048 bits for RSA. A signature that a 1024-bit key really
// made (openssl made it; aws-lc's parameters without the floor accept it
// here) is refused by our verifier, with both hashes; the same kind of
// signature by a 2048-bit key is accepted. The size of the key is the
// only reason left for the refusal.
#[test]
fn genuine_signatures_of_a_1024_bit_rsa_key_are_refused() {
    use aws_lc_rs::signature::{
        RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY,
        RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY, RsaPublicKeyComponents,
    };
    let message = keys_common::data("message.txt");
    let wrap = |algorithm: &str, bare: &[u8]| {
        let mut out = Vec::new();
        wire::put_string(&mut out, algorithm.as_bytes()).unwrap();
        wire::put_string(&mut out, bare).unwrap();
        out
    };
    let (small, _) = keys_common::public("openssh_rsa_1024");
    let (large, _) = keys_common::public("pem_rsa_2048");
    let mut k = wire::Reader::new(small.blob());
    k.string().unwrap();
    let e = k.mpint().unwrap();
    let n = k.mpint().unwrap();
    assert_eq!(n.len(), 128, "the fixture is a 1024-bit key");
    for (algorithm, floorless) in [
        (
            "rsa-sha2-256",
            &RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY,
        ),
        (
            "rsa-sha2-512",
            &RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY,
        ),
    ] {
        let bare = keys_common::data(&format!("openssh_rsa_1024.{algorithm}.sig"));
        assert_eq!(bare.len(), 128);
        // The signature is genuine: without a floor of 2048 bits it
        // verifies.
        RsaPublicKeyComponents { n, e }
            .verify(floorless, &message, &bare)
            .unwrap_or_else(|_| panic!("{algorithm}: the fixture is not a genuine signature"));
        let error = verify(&small, algorithm, &message, &wrap(algorithm, &bare)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Crypto, "{algorithm}: {error}");
        // The control: the same construction with a key of 2048 bits.
        let bare = keys_common::data(&format!("pem_rsa_2048.{algorithm}.sig"));
        verify(&large, algorithm, &message, &wrap(algorithm, &bare))
            .unwrap_or_else(|e| panic!("{algorithm} with 2048 bits: {e}"));
    }
}
