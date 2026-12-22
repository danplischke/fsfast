//! The checks around a finite-field Diffie-Hellman exchange: what may be
//! sent and accepted, the group a server may send, the message payloads.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::kex::dh::{
    DhClient, DhReply, GEX_MAX_BITS, GEX_MIN_BITS, GROUP14, GROUP15, GROUP16, GROUP17, GROUP18,
    GexRequest, Group, SSH_MSG_KEX_DH_GEX_GROUP, SSH_MSG_KEX_DH_GEX_INIT, SSH_MSG_KEX_DH_GEX_REPLY,
    SSH_MSG_KEX_DH_GEX_REQUEST, SSH_MSG_KEX_DH_GEX_REQUEST_OLD, SSH_MSG_KEXDH_INIT,
    SSH_MSG_KEXDH_REPLY, gex_init, gex_request, kexdh_init, parse_gex_group, parse_gex_reply,
    parse_kexdh_reply,
};
use fsfast_ssh::{ErrorKind, Result};
use proptest::prelude::*;

/// `p - delta` for a small delta, as bytes of the same length.
fn minus(p: &[u8], delta: u8) -> Vec<u8> {
    let mut out = p.to_vec();
    let last = out.last_mut().unwrap();
    assert!(*last >= delta);
    *last -= delta;
    out
}

/// `p + 1` for an odd p whose last byte is not 0xff... the fixed groups end
/// in 0xff, so carry by hand.
fn plus_one(p: &[u8]) -> Vec<u8> {
    let mut out = p.to_vec();
    for byte in out.iter_mut().rev() {
        let (value, carry) = byte.overflowing_add(1);
        *byte = value;
        if !carry {
            return out;
        }
    }
    out.insert(0, 1);
    out
}

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

/// The mpint of a magnitude without leading zeros, built by hand.
fn mpint(magnitude: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    if magnitude.first().is_some_and(|b| b & 0x80 != 0) {
        body.push(0);
    }
    body.extend_from_slice(magnitude);
    string(&body)
}

fn refused(client: &DhClient, f: &[u8]) {
    let err = client.shared_secret(f).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);
}

// spec: RFC4253:8:8 RFC8268:4:2 RFC8268:4:4 RFC8268:4:5 RFC8268:4:6 RFC8268:4:7 RFC4419:3:17 RFC4419:3:19 RFC8268:4:8
// RFC 4253, 8: "Values of 'e' or 'f' that are not in the range [1, p-1]
// MUST NOT be sent or accepted by either side", corrected by RFC 8268, 4
// to the open interval 1 < f < p-1: f = 0, 1, p-1, p, p+1 and an f longer
// than p are refused, f = p-2 is accepted.
#[test]
fn a_server_value_outside_the_open_interval_is_refused() {
    for group in [&GROUP14, &GROUP16] {
        let client = DhClient::generate(group, 256).unwrap();
        let p = group.p().to_vec();
        refused(&client, &[]);
        refused(&client, &[0]);
        refused(&client, &[1]);
        refused(&client, &[0, 0, 0, 1]);
        refused(&client, &minus(&p, 1));
        refused(&client, &p);
        refused(&client, &plus_one(&p));
        let mut longer = vec![1u8];
        longer.extend(vec![0x55u8; p.len()]);
        refused(&client, &longer);
        refused(&client, &vec![0xff; 2 * p.len()]);
        // p - 2 is the largest value allowed. It is -2 mod p, so K is
        // 2^x or p - 2^x: in range either way.
        let k = client.shared_secret(&minus(&p, 2)).unwrap();
        assert_eq!(k.len(), p.len());
        // Leading zero bytes do not change a value.
        let mut padded = vec![0u8; 3];
        padded.extend(minus(&p, 2));
        assert_eq!(client.shared_secret(&padded).unwrap(), k);
    }
}

// spec: none
// OpenSSH's dh_pub_is_valid (dh.c) also refuses a public value with fewer
// than four bits set ("if g==2 and bits_set==1 then computing
// log_g(dh_pub) is trivial"); we do the same.
#[test]
fn a_server_value_with_fewer_than_four_bits_set_is_refused() {
    let client = DhClient::generate(&GROUP14, 256).unwrap();
    for f in [
        &[2u8][..],
        &[3],
        &[4],
        &[7],
        &[0x80, 0, 0, 0, 0, 0, 0, 1],
        &[1, 1, 1],
    ] {
        refused(&client, f);
    }
    assert!(client.shared_secret(&[0x0f]).is_ok());
    assert!(client.shared_secret(&[1, 1, 1, 1]).is_ok());
}

// spec: RFC8268:4:3 RFC4253:8:2 RFC4419:3:5
// RFC 8268, 4: 1 < e < p-1 for what we send. RFC 4253, 8 and RFC 4419, 3:
// "C generates a random number x": two clients never share an e, and a
// given exponent is refused unless 1 < x < (p-1)/2.
#[test]
fn the_client_value_is_in_range_and_the_exponent_is_checked() {
    for group in [&GROUP14, &GROUP15, &GROUP16, &GROUP17, &GROUP18] {
        let a = DhClient::generate(group, 256).unwrap();
        let p = group.p();
        assert_eq!(a.e().len(), p.len());
        // Same length, so byte order is numeric order.
        assert!(a.e() < &minus(p, 1)[..]);
        // 1 < e, with 1 written at e's own length: slices of different
        // lengths compare byte by byte from the front, so `e > [1]` is
        // false for every e with a leading zero byte (one in 256).
        let mut one = vec![0u8; p.len()];
        *one.last_mut().unwrap() = 1;
        assert!(a.e() > &one[..]);
        assert!(a.e().iter().map(|b| b.count_ones()).sum::<u32>() >= 4);
    }
    let a = DhClient::generate(&GROUP14, 256).unwrap();
    let b = DhClient::generate(&GROUP14, 256).unwrap();
    assert_ne!(a.e(), b.e());

    // (p-1)/2 for group 14: p ends in 0xff, so shift right by one bit.
    let p = GROUP14.p();
    let mut half = Vec::new();
    let mut carry = 0u8;
    for byte in p {
        half.push((byte >> 1) | (carry << 7));
        carry = byte & 1;
    }
    for x in [&[][..], &[0], &[1], &half, p] {
        let err = DhClient::from_private_exponent(&GROUP14, x).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
    assert!(DhClient::from_private_exponent(&GROUP14, &minus(&half, 1)).is_ok());
    assert!(DhClient::from_private_exponent(&GROUP14, &[0x01, 0x23, 0x45, 0x67]).is_ok());
    // x = 2 is in range, but e = 4 has one bit set and may not be sent.
    assert!(DhClient::from_private_exponent(&GROUP14, &[2]).is_err());
}

// spec: none
// The exponent is secret (RFC 4253, 8 only implies it): it must not appear
// in the Debug output of the state that holds it.
#[test]
fn debug_output_does_not_show_the_exponent() {
    let x = [0xab, 0xcd, 0xef, 0x12, 0x34, 0x56, 0x78, 0x9a];
    let client = DhClient::from_private_exponent(&GROUP14, &x).unwrap();
    let shown = format!("{client:?}").to_lowercase();
    assert!(shown.contains("2048"));
    for needle in ["abcdef", "171, 205", "ab, cd", "0xab"] {
        assert!(!shown.contains(needle), "{shown}");
    }
}

// spec: RFC9142:3.2.1:1 RFC9142:3.2.1:2 RFC9142:5:2
// RFC 9142, 3.2.1: MODP groups below 2048 bits "MUST NOT be used". RFC
// 4419, 3 recommends 1024 to 8192; our floor is 2048 (GEX_MIN_BITS, as
// OpenSSH's DH_GRP_MIN) and our ceiling 8192 (GEX_MAX_BITS). A modulus of
// 2047 bits and one of 8193 bits are refused, 2048 and 8192 are accepted.
#[test]
fn a_group_outside_2048_to_8192_bits_is_refused() {
    assert_eq!((GEX_MIN_BITS, GEX_MAX_BITS), (2048, 8192));
    let request = GexRequest::for_security_bits(256);
    assert_eq!((request.min(), request.max()), (2048, 8192));
    let mut bits_2047 = vec![0xffu8; 256];
    bits_2047[0] = 0x7f;
    let bits_2048 = vec![0xffu8; 256];
    let bits_8192 = vec![0xffu8; 1024];
    let mut bits_8193 = vec![1u8];
    bits_8193.extend(vec![0xffu8; 1024]);
    let bits_1024 = vec![0xffu8; 128];

    for p in [&bits_1024, &bits_2047, &bits_8193] {
        let err = Group::from_peer(p, &[2], request).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);
    }
    for p in [&bits_2048, &bits_8192] {
        let group = Group::from_peer(p, &[2], request).unwrap();
        assert_eq!(group.bits(), p.len() * 8);
        assert_eq!(group.p(), &p[..]);
    }
    assert!(Group::from_peer(GROUP18.p(), &[2], request).is_ok());
    // Leading zero bytes do not count towards the size.
    let mut padded = vec![0u8; 4];
    padded.extend(&bits_2047);
    assert!(Group::from_peer(&padded, &[2], request).is_err());
    assert!(Group::from_peer(&[], &[2], request).is_err());
}

// spec: RFC4419:3:3
// RFC 4419, 3: the client states "the minimal acceptable group size ...
// and the maximal group size in bits the client will accept"; a group
// outside what this request named is refused (OpenSSH kexgexc.c:
// SSH_ERR_DH_GEX_OUT_OF_RANGE), also when our general limits would allow
// it. A group smaller than the preferred size n is accepted.
#[test]
fn a_group_outside_the_request_is_refused() {
    let request = GexRequest::new(3072, 4096, 6144).unwrap();
    assert!(Group::from_peer(GROUP14.p(), &[2], request).is_err());
    assert!(Group::from_peer(GROUP15.p(), &[2], request).is_ok());
    assert!(Group::from_peer(GROUP17.p(), &[2], request).is_ok());
    assert!(Group::from_peer(GROUP18.p(), &[2], request).is_err());
}

// spec: none
// Our own checks of a received group, which RFC 4419 leaves to the
// implementation (OpenSSH's client checks only the size): the modulus is
// odd and 1 < g < p - 1. Generators other than 2 are accepted (RFC 4419,
// 6.1 only recommends 2).
#[test]
fn a_group_with_an_even_modulus_or_a_generator_out_of_range_is_refused() {
    let request = GexRequest::for_security_bits(128);
    let p = GROUP14.p();
    let even = minus(p, 1);
    assert!(Group::from_peer(&even, &[2], request).is_err());
    for g in [&[][..], &[0], &[1], &even, p, &plus_one(p)] {
        let err = Group::from_peer(p, g, request).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidPeerValue);
    }
    for g in [&[2u8][..], &[5], &[0, 0, 5], &minus(p, 2)] {
        assert!(Group::from_peer(p, g, request).is_ok());
    }
    let group = Group::from_peer(p, &[0, 0, 5], request).unwrap();
    assert_eq!(group.g(), [5]);
    assert_ne!(group, GROUP14);
    assert_eq!(Group::from_peer(p, &[2], request).unwrap(), GROUP14);
}

// spec: none
// OpenSSH's client (kexgexc.c kexgex_client, dh.c dh_estimate): min 2048,
// max 8192, and n from the security strength the ciphers need: 2048 up to
// 112 bits, 3072 up to 128, 7680 up to 192, 8192 above. Our own rule for
// hand-made requests: 2048 <= min <= n <= max <= 8192.
#[test]
fn the_request_sizes_follow_openssh() {
    for (bits, n) in [
        (0, 2048),
        (112, 2048),
        (113, 3072),
        (128, 3072),
        (129, 7680),
        (192, 7680),
        (193, 8192),
        (256, 8192),
        (u32::MAX, 8192),
    ] {
        let request = GexRequest::for_security_bits(bits);
        assert_eq!((request.min(), request.n(), request.max()), (2048, n, 8192));
    }
    assert!(GexRequest::new(2048, 2048, 2048).is_ok());
    assert!(GexRequest::new(2048, 8192, 8192).is_ok());
    for (min, n, max) in [
        (1024, 2048, 8192),
        (2047, 2048, 8192),
        (2048, 2047, 8192),
        (4096, 3072, 8192),
        (2048, 8192, 4096),
        (2048, 4096, 8193),
    ] {
        let err = GexRequest::new(min, n, max).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
}

// spec: RFC4419:3:3 RFC4419:3:25 RFC4419:3:26 RFC4419:5:2
// RFC 4419, 3: "byte SSH_MSG_KEY_DH_GEX_REQUEST, uint32 min, uint32 n,
// uint32 max"; 5: the number is 34.
#[test]
fn the_group_exchange_request_is_number_34_and_three_sizes() {
    let payload = gex_request(GexRequest::new(2048, 3072, 8192).unwrap());
    assert_eq!(payload, [34, 0, 0, 0x08, 0, 0, 0, 0x0c, 0, 0, 0, 0x20, 0]);
    assert_eq!(SSH_MSG_KEX_DH_GEX_REQUEST, 34);
    // Number 30 would be the old request with n alone; it is never built.
    assert_eq!(SSH_MSG_KEX_DH_GEX_REQUEST_OLD, 30);
}

// spec: RFC4253:8:11 RFC4419:3:29 RFC4419:5:4
// RFC 4253, 8: "byte SSH_MSG_KEXDH_INIT, mpint e" (number 30). RFC 4419,
// 3 and 5: "byte SSH_MSG_KEX_DH_GEX_INIT, mpint e" (number 32). The mpint
// drops leading zero bytes and guards a set top bit with a zero byte.
#[test]
fn the_init_messages_are_a_number_and_an_mpint() {
    assert_eq!((SSH_MSG_KEXDH_INIT, SSH_MSG_KEX_DH_GEX_INIT), (30, 32));
    assert_eq!(
        kexdh_init(&[0, 0, 0x12, 0x34]).unwrap(),
        [30, 0, 0, 0, 2, 0x12, 0x34]
    );
    assert_eq!(
        kexdh_init(&[0x80, 0x01]).unwrap(),
        [30, 0, 0, 0, 3, 0, 0x80, 0x01]
    );
    assert_eq!(gex_init(&[0x7f]).unwrap(), [32, 0, 0, 0, 1, 0x7f]);
    assert_eq!(gex_init(&[0xff]).unwrap(), [32, 0, 0, 0, 2, 0, 0xff]);

    let client = DhClient::generate(&GROUP14, 256).unwrap();
    let mut expected = vec![30];
    let zeros = client.e().iter().take_while(|b| **b == 0).count();
    expected.extend(mpint(&client.e()[zeros..]));
    assert_eq!(kexdh_init(client.e()).unwrap(), expected);
}

// spec: RFC4253:8:12 RFC4253:8:13 RFC4253:8:14 RFC4419:3:10 RFC4419:3:30 RFC4419:3:31 RFC4419:3:32 RFC4419:5:5
// RFC 4253, 8: "byte SSH_MSG_KEXDH_REPLY, string server public host key
// and certificates (K_S), mpint f, string signature of H" (number 31).
// RFC 4419, 3 and 5: the same fields under SSH_MSG_KEX_DH_GEX_REPLY (33).
#[test]
fn the_reply_messages_are_host_key_f_and_signature() {
    assert_eq!((SSH_MSG_KEXDH_REPLY, SSH_MSG_KEX_DH_GEX_REPLY), (31, 33));
    let host_key = b"\0\0\0\x0bssh-ed25519\0\0\0\x04abcd";
    let f = [0x9a, 0x37, 0x8f, 0x9b];
    let signature = b"signature blob";
    let mut body = string(host_key);
    body.extend(mpint(&f));
    body.extend(string(signature));

    for (number, parse) in [
        (
            31u8,
            parse_kexdh_reply as for<'a> fn(&'a [u8]) -> Result<DhReply<'a>>,
        ),
        (33u8, parse_gex_reply),
    ] {
        let mut payload = vec![number];
        payload.extend(&body);
        let reply = parse(&payload).unwrap();
        assert_eq!(reply.host_key, host_key);
        assert_eq!(reply.f, f);
        assert_eq!(reply.signature, signature);

        // The other flavour's number, a truncated payload and bytes left
        // over are malformed.
        let mut wrong = payload.clone();
        wrong[0] = if number == 31 { 33 } else { 31 };
        assert_eq!(parse(&wrong).unwrap_err().kind(), ErrorKind::Malformed);
        for cut in 0..payload.len() {
            assert!(parse(&payload[..cut]).is_err(), "cut at {cut}");
        }
        let mut extra = payload.clone();
        extra.push(0);
        assert_eq!(parse(&extra).unwrap_err().kind(), ErrorKind::Malformed);
    }
    // A negative f is not a value of the protocol.
    let mut negative = vec![31u8];
    negative.extend(string(host_key));
    negative.extend(string(&[0x80, 0x01]));
    negative.extend(string(signature));
    assert_eq!(
        parse_kexdh_reply(&negative).unwrap_err().kind(),
        ErrorKind::Malformed
    );
}

// spec: RFC4419:3:27 RFC4419:3:28 RFC4419:5:3
// RFC 4419, 3: "byte SSH_MSG_KEX_DH_GEX_GROUP, mpint p, mpint g" (number
// 31). The parsed group is validated against the request: the largest
// modulus allowed (8192 bits) is accepted, one bit more is refused.
#[test]
fn the_group_message_is_p_and_g_and_is_validated() {
    assert_eq!(SSH_MSG_KEX_DH_GEX_GROUP, 31);
    let request = GexRequest::for_security_bits(128);
    let mut payload = vec![31u8];
    payload.extend(mpint(GROUP18.p()));
    payload.extend(mpint(&[2]));
    let group = parse_gex_group(&payload, request).unwrap();
    assert_eq!(group, GROUP18);
    assert_eq!(group.bits(), 8192);

    let mut too_large = vec![1u8];
    too_large.extend(vec![0xffu8; 1024]);
    let mut over = vec![31u8];
    over.extend(mpint(&too_large));
    over.extend(mpint(&[2]));
    assert_eq!(
        parse_gex_group(&over, request).unwrap_err().kind(),
        ErrorKind::InvalidPeerValue
    );

    let mut wrong = payload.clone();
    wrong[0] = 33;
    assert_eq!(
        parse_gex_group(&wrong, request).unwrap_err().kind(),
        ErrorKind::Malformed
    );
    let mut extra = payload.clone();
    extra.push(7);
    assert_eq!(
        parse_gex_group(&extra, request).unwrap_err().kind(),
        ErrorKind::Malformed
    );
    assert!(parse_gex_group(&payload[..payload.len() - 1], request).is_err());
    assert!(parse_gex_group(&[], request).is_err());
}

// spec: RFC4253:8:2 RFC4419:3:9
// RFC 4253, 8 and RFC 4419, 3: both sides compute the same K (K = f^x mod
// p on one side, e^y mod p on the other). Here both sides are ours, each
// with a fresh random exponent; group 18 is the largest group.
#[test]
fn two_parties_agree_in_the_largest_group() {
    let a = DhClient::generate(&GROUP18, 512).unwrap();
    let b = DhClient::generate(&GROUP18, 256).unwrap();
    let k_a = a.shared_secret(b.e()).unwrap();
    let k_b = b.shared_secret(a.e()).unwrap();
    assert_eq!(k_a, k_b);
    assert_eq!(k_a.len(), 1024);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    // spec: RFC4253:8:2 RFC4419:3:9
    // RFC 4253, 8 and RFC 4419, 3: both sides compute the same K, for any
    // of the smaller fixed groups and any amount of key material, and K
    // is a residue as long as p.
    #[test]
    fn two_parties_agree(which in 0usize..3, key_a in 0usize..=512, key_b in 0usize..=512) {
        let group = [&GROUP14, &GROUP15, &GROUP16][which];
        let a = DhClient::generate(group, key_a).unwrap();
        let b = DhClient::generate(group, key_b).unwrap();
        let k_a = a.shared_secret(b.e()).unwrap();
        let k_b = b.shared_secret(a.e()).unwrap();
        prop_assert_eq!(&k_a[..], &k_b[..]);
        prop_assert_eq!(k_a.len(), group.p().len());
        prop_assert!(&k_a[..] < group.p());
    }
}
