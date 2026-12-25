//! Percent-encoding against RFC 3986, 2.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::borrow::Cow;

use fsfast_text::percent::{
    decode, decode_form, decode_form_lossy, encode, encode_form, encode_path,
};

const UNRESERVED: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
const GEN_DELIMS: &str = ":/?#[]@";
const SUB_DELIMS: &str = "!$&'()*+,;=";

// spec: RFC3986:2.3:1 RFC3986:2.3:3 RFC3986:2.5:3 RFC3986:2.1:1 RFC3986:2.1:5 RFC3986:1.3:1
// RFC 3986, 2.1, 2.3 and 2.5: exactly the 66 unreserved characters stay;
// every other ASCII character becomes "%" and two upper-case digits.
#[test]
fn only_unreserved_characters_stay() {
    for b in 0..128u8 {
        let c = char::from(b).to_string();
        let escaped = format!("%{b:02X}");
        let stays = UNRESERVED.contains(&c);
        assert_eq!(encode(&c), *if stays { &c } else { &escaped });
        let stays_in_path = stays || c == "/";
        assert_eq!(encode_path(&c), *if stays_in_path { &c } else { &escaped });
        let form = match c.as_str() {
            " " => "+",
            c if stays => c,
            _ => &escaped,
        };
        assert_eq!(encode_form(&c), form);
    }
    assert_eq!(UNRESERVED.len(), 66);
    assert_eq!(encode(UNRESERVED), UNRESERVED);
}

// spec: RFC3986:2.2:2 RFC3986:2.2:3 RFC3986:2.2:4 RFC3986:2.2:5 RFC3986:2.2:8
// RFC 3986, 2.2: data that contains a reserved character is escaped, all 18
// of them; only `encode_path` leaves one, the "/" between the segments.
#[test]
fn reserved_characters_in_data_are_escaped() {
    let reserved = format!("{GEN_DELIMS}{SUB_DELIMS}");
    assert_eq!(reserved.len(), 18);
    assert_eq!(
        encode(&reserved),
        "%3A%2F%3F%23%5B%5D%40%21%24%26%27%28%29%2A%2B%2C%3B%3D"
    );
    assert_eq!(encode_form(&reserved), encode(&reserved));
    assert_eq!(
        encode_path(&reserved),
        "%3A/%3F%23%5B%5D%40%21%24%26%27%28%29%2A%2B%2C%3B%3D"
    );
}

// spec: RFC3986:2.5:2 RFC3986:2.5:4 RFC3986:1.2.1:3 RFC3986:1.3:1
// RFC 3986, 2.5: characters outside ASCII are escaped from their UTF-8
// octets; the RFC's examples. A digit or letter outside ASCII is not
// unreserved.
#[test]
fn text_is_escaped_from_its_utf_8_octets() {
    assert_eq!(encode("A"), "A");
    assert_eq!(encode("\u{c0}"), "%C3%80");
    assert_eq!(encode("\u{30a2}"), "%E3%82%A2");
    assert_eq!(encode("Laguna Beach"), "Laguna%20Beach");
    assert_eq!(encode_path("\u{661}/\u{e9}"), "%D9%A1/%C3%A9");
    assert!(encode_path("\u{10ffff}\u{80}x").is_ascii());
}

// spec: RFC3986:2.4:4 RFC3986:2.4:5
// RFC 3986, 2.4: "%" is data like any other: nothing is taken for already
// encoded, and one decoding undoes one encoding only.
#[test]
fn a_percent_sign_is_escaped_and_nothing_is_decoded_twice() {
    assert_eq!(encode("100%"), "100%25");
    assert_eq!(encode_path("%41"), "%2541");
    assert_eq!(encode_form("%20"), "%2520");
    assert_eq!(*decode("%2541"), *b"%41");
    assert_eq!(*decode_form("%252B"), *b"%2B");
}

// spec: RFC3986:2.1:2 RFC3986:2.1:3 RFC3986:2:2
// RFC 3986, 2.1: "%" and two hexadecimal digits of either case are one
// octet, for all 256 of them. What is not such a triplet stays as it is
// (the `percent-encoding` crate and Python's `unquote` do the same).
#[test]
fn triplets_are_decoded_and_everything_else_stays() {
    for b in 0..=255u8 {
        for text in [format!("%{b:02X}"), format!("%{b:02x}")] {
            assert_eq!(*decode(&text), [b]);
            assert_eq!(*decode_form(&text), [b]);
        }
    }
    assert_eq!(*decode("%c3%A9%7e%7E"), *"\u{e9}~~".as_bytes());
    for text in [
        "%", "%4", "%zz", "%4g", "%g4", "a%", "%\u{e9}1", "%+1", "% 1",
    ] {
        assert_eq!(*decode(text), *text.as_bytes(), "{text}");
    }
    assert_eq!(*decode("%%41"), *b"%A");
    assert_eq!(*decode("%4%41"), *b"%4A");
    assert!(matches!(decode("plain"), Cow::Borrowed(_)));
}

// spec: RFC3986:2.2:9
// RFC 3986, 2.2: an unescaped reserved character stands for its octet, "+"
// included. Only the form decoder reads "+" as a space.
#[test]
fn a_plus_sign_is_a_space_in_forms_only() {
    assert_eq!(*decode("a+b"), *b"a+b");
    assert_eq!(*decode(GEN_DELIMS), *GEN_DELIMS.as_bytes());
    assert_eq!(*decode(SUB_DELIMS), *SUB_DELIMS.as_bytes());
    assert_eq!(*decode_form("a+b%2Bc"), *b"a b+c");
    assert_eq!(decode_form_lossy("a+b%2Bc"), "a b+c");
}

// spec: none
// S3 listings with `encoding-type=url` and gcsfs's query strings: octets
// that are not UTF-8 are replaced, as Python's `unquote_plus` does.
#[test]
fn invalid_utf_8_is_replaced() {
    assert_eq!(decode_form_lossy("a%FFb+"), "a\u{fffd}b ");
    assert_eq!(decode_form_lossy("%C3%BC"), "\u{fc}");
    assert!(matches!(decode_form_lossy("plain"), Cow::Borrowed(_)));
}

// spec: none
// The encoder S3 had (`fsfast_s3::encode::uri_encode`), whose test vectors
// for botocore's `percent_encode` moved here with it; they also stay where
// they were.
#[test]
fn the_vectors_of_the_s3_signer() {
    assert_eq!(encode_path("a b/c~d"), "a%20b/c~d");
    assert_eq!(encode("a b/c~d"), "a%20b%2Fc~d");
    assert_eq!(encode("\u{fc}+=&"), "%C3%BC%2B%3D%26");
    assert_eq!(encode_path("plain-key_1.txt"), "plain-key_1.txt");
    assert!(matches!(encode_path("plain/key"), Cow::Borrowed(_)));
    assert_eq!(encode_path(""), "");
}
