//! The fixed groups against the text of RFC 3526, and the table of methods.

// Test code: a panic is a test failure. clippy.toml allows these in `#[test]`
// functions only, so the helpers of an integration test need it spelled out
// (as crates/fsfast-ftp/tests do).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::kex::dh::{
    GROUP14, GROUP15, GROUP16, GROUP17, GROUP18, Group, METHODS, exponent_bits, fixed_group,
    is_group_exchange,
};
use fsfast_ssh::kex::{HashAlg, Method};

/// The text of RFC 3526 as committed in `specs/text/`.
fn rfc3526() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../specs/text/RFC3526.txt");
    std::fs::read_to_string(path).expect("specs/text/RFC3526.txt is committed")
}

/// What one section of RFC 3526 says about its group: the bits in the
/// heading, the assigned id, the prime from "Its hexadecimal value is:" to
/// "The generator is:", and the generator.
struct SpecGroup {
    bits: usize,
    id: u32,
    prime: Vec<u8>,
    generator: u8,
}

fn spec_group(text: &str, section: u32) -> SpecGroup {
    let heading = format!("\n{section}.  ");
    let start = text.rfind(&heading).expect("section heading") + 1;
    let body = &text[start..];
    let first_line = body.lines().next().unwrap();
    assert!(first_line.ends_with("-bit MODP Group"), "{first_line}");
    let bits = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|word| word.strip_suffix("-bit"))
        .unwrap()
        .parse()
        .unwrap();
    let id_marker = "This group is assigned id ";
    let id_at = body.find(id_marker).unwrap() + id_marker.len();
    let id = body[id_at..].split('.').next().unwrap().parse().unwrap();
    let hex_marker = "Its hexadecimal value is:";
    let generator_marker = "The generator is: ";
    let hex_at = body.find(hex_marker).unwrap() + hex_marker.len();
    let generator_at = body.find(generator_marker).unwrap();
    assert!(id_at < hex_at && hex_at < generator_at);
    let digits: String = body[hex_at..generator_at]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(digits.chars().all(|c| c.is_ascii_hexdigit()));
    let prime = (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap())
        .collect();
    let generator = body[generator_at + generator_marker.len()..]
        .split('.')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    SpecGroup {
        bits,
        id,
        prime,
        generator,
    }
}

fn assert_group_is_the_text(group: &Group, section: u32, id: u32, bits: usize) {
    let spec = spec_group(&rfc3526(), section);
    assert_eq!(spec.id, id, "section {section} defines another group");
    assert_eq!(spec.bits, bits);
    assert_eq!(spec.prime.len() * 8, bits);
    assert_eq!(group.p(), &spec.prime[..], "prime of group {id}");
    assert_eq!(group.g(), [spec.generator]);
    assert_eq!(group.g(), [2]);
    assert_eq!(group.bits(), bits);
    // The cheap part of the formula 2^n - 2^(n-64) - 1 + 2^64 * (...): the
    // top 64 bits and the bottom 64 bits are all ones.
    assert_eq!(&group.p()[..8], [0xff; 8]);
    assert_eq!(&group.p()[bits / 8 - 8..], [0xff; 8]);
}

// spec: RFC3526:3:1 RFC3526:3:2 RFC3526:3:3 RFC3526:3:4
// RFC 3526, 3 "2048-bit MODP Group": id 14, the hexadecimal value of the
// prime read from the text at test time, generator 2.
#[test]
fn group14_is_the_text_of_rfc_3526() {
    assert_group_is_the_text(&GROUP14, 3, 14, 2048);
}

// spec: RFC3526:4:1 RFC3526:4:2 RFC3526:4:3 RFC3526:4:4
// RFC 3526, 4 "3072-bit MODP Group": id 15, prime and generator.
#[test]
fn group15_is_the_text_of_rfc_3526() {
    assert_group_is_the_text(&GROUP15, 4, 15, 3072);
}

// spec: RFC3526:5:1 RFC3526:5:2 RFC3526:5:3 RFC3526:5:4
// RFC 3526, 5 "4096-bit MODP Group": id 16, prime and generator.
#[test]
fn group16_is_the_text_of_rfc_3526() {
    assert_group_is_the_text(&GROUP16, 5, 16, 4096);
}

// spec: RFC3526:6:1 RFC3526:6:2 RFC3526:6:3 RFC3526:6:4
// RFC 3526, 6 "6144-bit MODP Group": id 17, prime and generator.
#[test]
fn group17_is_the_text_of_rfc_3526() {
    assert_group_is_the_text(&GROUP17, 6, 17, 6144);
}

// spec: RFC3526:7:1 RFC3526:7:2 RFC3526:7:3 RFC3526:7:4
// RFC 3526, 7 "8192-bit MODP Group": id 18, prime and generator.
#[test]
fn group18_is_the_text_of_rfc_3526() {
    assert_group_is_the_text(&GROUP18, 7, 18, 8192);
}

// spec: RFC8268:3:1 RFC8268:3:2 RFC8268:3:3 RFC8268:3:4 RFC8268:3:5 RFC8268:3:7 RFC8268:3:9 RFC8268:3:10 RFC8268:1:3 RFC4419:4.2:1 RFC4419:3:23 RFC4253:8.2:1 RFC4253:6.5:3
// RFC 8268, 3 "Key Exchange Algorithms": the five names, their groups
// (group15 to group18 are the 3072- to 8192-bit groups of RFC 3526) and
// their hashes; group14-sha256 is group14-sha1 with SHA-256. RFC 4419,
// 4.2: group exchange with SHA-256. RFC 4253, 8.2: group14 with SHA-1.
#[test]
fn each_method_has_its_name_group_and_hash() {
    let table = [
        ("diffie-hellman-group14-sha1", Some(&GROUP14), HashAlg::Sha1),
        (
            "diffie-hellman-group14-sha256",
            Some(&GROUP14),
            HashAlg::Sha256,
        ),
        (
            "diffie-hellman-group15-sha512",
            Some(&GROUP15),
            HashAlg::Sha512,
        ),
        (
            "diffie-hellman-group16-sha512",
            Some(&GROUP16),
            HashAlg::Sha512,
        ),
        (
            "diffie-hellman-group17-sha512",
            Some(&GROUP17),
            HashAlg::Sha512,
        ),
        (
            "diffie-hellman-group18-sha512",
            Some(&GROUP18),
            HashAlg::Sha512,
        ),
        (
            "diffie-hellman-group-exchange-sha256",
            None,
            HashAlg::Sha256,
        ),
    ];
    assert_eq!(table.len(), METHODS.len());
    for (name, group, hash) in table {
        let method = Method::from_name(name).unwrap_or_else(|| panic!("{name} is unknown"));
        assert_eq!(method.name(), name);
        assert_eq!(fixed_group(method), group, "{name}");
        assert_eq!(is_group_exchange(method), group.is_none(), "{name}");
        assert_eq!(method.hash(), hash, "{name}");
        assert!(METHODS.contains(&method));
    }
    // A method that is not finite-field Diffie-Hellman has no group here.
    assert_eq!(fixed_group(Method::Curve25519Sha256), None);
    assert!(!is_group_exchange(Method::Curve25519Sha256));
    let sizes: Vec<usize> = [&GROUP15, &GROUP16, &GROUP17, &GROUP18]
        .iter()
        .map(|group| group.bits())
        .collect();
    assert_eq!(sizes, [3072, 4096, 6144, 8192]);
}

// spec: RFC9142:3:8 RFC9142:3.2.2:1 RFC9142:3.2.2:2 RFC9142:3.2.2:4 RFC9142:3.2.2:6 RFC9142:3.2.2:8 RFC9142:3.2.2:10 RFC9142:3.2.1:4 RFC9142:3.2.1:6 RFC9142:4:5 RFC9142:4:8 RFC9142:4:9 RFC9142:4:10 RFC9142:4:11 RFC9142:4:12 RFC8268:3:8
// RFC 9142, 3.2.2 and table 12: diffie-hellman-group14-sha256 MUST be
// implemented, group16-sha512 SHOULD, group15, 17, 18 and
// group-exchange-sha256 MAY. What we offer by default, and in which
// order, is russh 0.65.4's SAFE_KEX_ORDER (src/negotiation.rs).
#[test]
fn the_default_offer_is_russhs_and_has_the_mandatory_method() {
    // The finite-field part of the crate's default order.
    let offered: Vec<&str> = Method::DEFAULT_ORDER
        .iter()
        .filter(|method| METHODS.contains(method))
        .map(|method| method.name())
        .collect();
    assert_eq!(
        offered,
        [
            "diffie-hellman-group-exchange-sha256",
            "diffie-hellman-group18-sha512",
            "diffie-hellman-group17-sha512",
            "diffie-hellman-group16-sha512",
            "diffie-hellman-group15-sha512",
            "diffie-hellman-group14-sha256",
        ]
    );
}

// spec: RFC9142:3.4:3 RFC9142:4:7
// RFC 9142, 3.4: diffie-hellman-group14-sha1 MAY be implemented but
// belongs at the end of the list. It is implemented, last of all methods,
// and not in the default offer (russh does not offer it by default).
#[test]
fn group14_sha1_is_implemented_last_and_not_offered_by_default() {
    assert_eq!(METHODS.last(), Some(&Method::DhGroup14Sha1));
    assert_eq!(Method::ALL.last(), Some(&Method::DhGroup14Sha1));
    assert!(!Method::DEFAULT_ORDER.contains(&Method::DhGroup14Sha1));
    assert_eq!(
        Method::from_name("diffie-hellman-group14-sha1"),
        Some(Method::DhGroup14Sha1)
    );
}

// spec: RFC9142:3.2.1:3 RFC9142:3.2.1:5 RFC9142:3.4:4 RFC9142:4:4 RFC9142:4:6
// RFC 9142, 3.4: diffie-hellman-group1-sha1 and
// diffie-hellman-group-exchange-sha1 SHOULD NOT be implemented. They are
// not: the names are unknown, so they can be neither offered nor chosen.
// (RFC 4253, 6.5 and 8.1 make group1 REQUIRED; RFC 9142 lowered that.)
#[test]
fn group1_and_group_exchange_sha1_are_not_implemented() {
    for name in [
        "diffie-hellman-group1-sha1",
        "diffie-hellman-group-exchange-sha1",
    ] {
        assert_eq!(Method::from_name(name), None);
        assert!(Method::ALL.iter().all(|method| method.name() != name));
    }
    // Nothing implemented uses a group below 2048 bits.
    for method in Method::ALL {
        if let Some(group) = fixed_group(method) {
            assert!(group.bits() >= 2048);
        }
    }
}

// spec: RFC4419:6.2:1 RFC4419:6.2:2 RFC3526:1:1 RFC3526:1:2 RFC3526:1:4
// RFC 4419, 6.2 "Private Exponents": the exponent may be shorter than the
// group but at least twice as long as the key material. RFC 3526, 1: more
// than 256 bits of randomness for a 128-bit system. The numbers are
// OpenSSH's dh_gen_key (dh.c): at least 2 * 256 bits, 2 * need above that,
// and a need above half the group is refused; our cap is p's bits - 2.
#[test]
fn the_private_exponent_is_twice_the_key_material_and_at_least_512_bits() {
    for (group_bits, key_bits, expected) in [
        (2048, 0, 512),
        (2048, 128, 512),
        (2048, 256, 512),
        (2048, 257, 514),
        (2048, 512, 1024),
        (8192, 256, 512),
        (8192, 512, 1024),
        (2048, 1023, 2046),
        (2048, 1024, 2046),
    ] {
        let bits = exponent_bits(group_bits, key_bits).unwrap();
        assert_eq!(bits, expected, "group {group_bits}, key {key_bits}");
        assert!(bits >= 2 * key_bits.min(group_bits / 2 - 1));
        assert!(bits > 256);
    }
    assert!(exponent_bits(2048, 1025).is_err());
    assert!(exponent_bits(8192, 4097).is_err());
}
