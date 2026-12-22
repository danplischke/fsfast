//! `HeaderName` and `HeaderValue` against the grammar of RFC 9110 and
//! against the `http` crate, whose types they replace
//! (docs/phases/http-client-plan.md, tests B1, B2 and B4).

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::generator::{Rng, tchars};
use bytes::Bytes;
use fsfast_http_proto::header::{CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue};
use fsfast_http_proto::validate;

fn hash(v: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

// plan: B1
// spec: RFC9110:5.1:1 RFC9110:5.6.2:1 RFC9110:5.6.2:2 RFC9110:5.6.2:3
// RFC 9110, 5.1 "Field Names": field-name = token; 5.6.2 "Tokens": the 15
// symbols, digits and letters, and none of the delimiters. Every octet, at
// every position of a name.
#[test]
fn b1_a_name_is_exactly_a_token() {
    let allowed = tchars();
    assert_eq!(allowed.len(), 77);
    let delimiters = b"\"(),/:;<=>?@[\\]{}";
    for b in 0x21..=0x7e_u8 {
        assert_ne!(
            allowed.contains(&b),
            delimiters.contains(&b),
            "{b:#x} is a tchar or a delimiter"
        );
    }
    for b in 0..=255_u8 {
        let ok = allowed.contains(&b);
        assert_eq!(validate::is_tchar(b), ok, "{b:#x}");
        for name in [vec![b], vec![b, b'a'], vec![b'a', b, b'z'], vec![b'a', b]] {
            assert_eq!(validate::is_token(&name), ok, "{name:x?}");
            assert_eq!(HeaderName::from_bytes(&name).is_ok(), ok, "{name:x?}");
            let shared = HeaderName::from_shared(name.clone().into());
            assert_eq!(shared.is_ok(), ok, "shared {name:x?}");
            let theirs = http::HeaderName::from_bytes(&name);
            assert_eq!(theirs.is_ok(), ok, "the oracle on {name:x?}");
        }
    }
    assert!(!validate::is_token(b""));
    assert!(HeaderName::from_bytes(b"").is_err());
    assert!(HeaderName::from_shared(Bytes::new()).is_err());
}

// plan: B1
// spec: RFC9110:5.1:2
// RFC 9110, 5.1: "Field names are case-insensitive". The stored form is
// lower case, as HTTP/2 demands and as today's client writes it.
#[test]
fn b1_names_ignore_case_and_are_stored_in_lower_case() {
    let forms = ["content-length", "Content-Length", "CONTENT-LENGTH"];
    for a in forms {
        let name = HeaderName::from_bytes(a.as_bytes()).unwrap();
        assert_eq!(name.as_str(), "content-length");
        assert_eq!(name.as_bytes(), b"content-length");
        let shared = HeaderName::from_shared(Bytes::from_static(a.as_bytes())).unwrap();
        assert_eq!(shared.as_str(), "content-length");
        assert_eq!(shared, name);
        assert_eq!(name.to_string(), "content-length");
        assert_eq!(name, CONTENT_LENGTH);
        assert_eq!(hash(&name), hash(&CONTENT_LENGTH));
        for b in forms {
            assert_eq!(name, *b, "{a} {b}");
            assert_eq!(name, b, "{a} {b}");
        }
        assert_ne!(name, "content-lengt");
        let set = HashSet::from([name]);
        assert!(set.contains(&HeaderName::from_static("content-length")));
        let mut map = HeaderMap::new();
        map.insert(CONTENT_LENGTH, HeaderValue::from_static("5"));
        assert_eq!(map.get(a).unwrap(), "5", "{a}");
    }
}

// plan: B1
// spec: none
// The `http` crate as the oracle, on generated names: mostly tokens, some
// with one foreign octet, up to its limit of 65,535 octets.
#[test]
fn b1_names_agree_with_the_http_crate() {
    let good = tchars();
    let any: Vec<u8> = (0..=255).collect();
    let mut accepted = 0;
    for seed in 0..4000 {
        let mut rng = Rng::new(seed);
        // 64 octets is where the http crate changes its method.
        let len = [1, 7, 20, 63, 64, 65, 200][rng.below(7)];
        let mut name = rng.octets(&good, len);
        if rng.below(2) == 0 {
            let at = rng.below(name.len());
            name[at] = rng.octets(&any, 1)[0];
        }
        let theirs = http::HeaderName::from_bytes(&name).map(|n| n.as_str().to_owned());
        let ours = HeaderName::from_bytes(&name).map(|n| n.as_str().to_owned());
        accepted += usize::from(ours.is_ok());
        assert_eq!(ours.ok(), theirs.ok(), "seed {seed}: {name:x?}");
    }
    assert!((1000..3900).contains(&accepted), "{accepted} accepted");
    for len in [65_535, 65_536] {
        let name = vec![b'a'; len];
        let ok = http::HeaderName::from_bytes(&name).is_ok();
        assert_eq!(ok, len == 65_535);
        assert_eq!(HeaderName::from_bytes(&name).is_ok(), ok, "{len}");
        assert_eq!(HeaderName::from_shared(name.into()).is_ok(), ok, "{len}");
    }
}

// plan: B1
// spec: none
// A constant is checked when it is made: a mistake in it is a panic (at
// compile time in a `const`), never a bad name on the wire.
#[test]
fn b1_static_names_are_checked() {
    for bad in ["", "Upper", "a b", "a:", "a\r\nb", "\u{e9}"] {
        let made = std::panic::catch_unwind(|| HeaderName::from_static(bad));
        assert!(made.is_err(), "{bad:?}");
    }
    assert_eq!(HeaderName::from_static("x-a").as_static(), Some("x-a"));
    assert_eq!(HeaderName::from_bytes(b"x-a").unwrap().as_static(), None);
}

// plan: B2
// spec: RFC9110:5.5:1 RFC9110:5.5:3 RFC9110:5.5:4
// RFC 9110, 5.5 "Field Values": any number (also none) of visible octets
// and obs-text (0x80-0xFF), with SP and HTAB. CR, LF, NUL and the other
// control characters are refused, in every position.
#[test]
fn b2_a_value_holds_visible_octets_obs_text_sp_and_htab() {
    assert_eq!(HeaderValue::from_bytes(b"").unwrap().as_bytes(), b"");
    for b in 0..=255_u8 {
        let ok = matches!(b, b'\t' | b' ' | 0x21..=0x7e | 0x80..=0xff);
        assert_eq!(validate::is_field_octet(b), ok, "{b:#x}");
        for value in [vec![b], vec![b, b'a'], vec![b'a', b, b'z'], vec![b'a', b]] {
            let ours = HeaderValue::from_bytes(&value);
            assert_eq!(ours.is_ok(), ok, "{value:x?}");
            assert_eq!(
                http::HeaderValue::from_bytes(&value).is_ok(),
                ok,
                "the oracle on {value:x?}"
            );
            assert_eq!(HeaderValue::try_from(value.clone()).is_ok(), ok);
            assert_eq!(HeaderValue::from_shared(value.clone().into()).is_ok(), ok);
            if let Ok(text) = std::str::from_utf8(&value) {
                assert_eq!(HeaderValue::from_str(text).is_ok(), ok);
                assert_eq!(HeaderValue::try_from(text).is_ok(), ok);
                assert_eq!(HeaderValue::try_from(text.to_owned()).is_ok(), ok);
                assert_eq!(text.parse::<HeaderValue>().is_ok(), ok);
            }
        }
    }
}

// plan: B2
// spec: RFC9110:5.5:8
// RFC 9110, 5.5: obs-text is opaque data. It comes back as it went in, and
// is text to nobody.
#[test]
fn b2_obs_text_is_opaque() {
    let raw = b"caf\xe9 \xff\x80";
    let v = HeaderValue::from_bytes(raw).unwrap();
    assert_eq!(v.as_bytes(), raw);
    assert_eq!(v.clone().as_bytes(), raw);
    assert!(v.to_str().is_err());
}

// plan: B2
// spec: none
// The `http` crate as the oracle, on valid values with one octet changed:
// acceptance, octets, `to_str`, and the `Debug` form that ends up in error
// messages.
#[test]
fn b2_values_agree_with_the_http_crate() {
    let good: Vec<u8> = (0..=255).filter(|b| *b >= 0x20 && *b != 0x7f).collect();
    let text: Vec<u8> = (0x20..0x7f).collect();
    let any: Vec<u8> = (0..=255).collect();
    let (mut accepted, mut readable) = (0, 0);
    for seed in 0..4000 {
        let mut rng = Rng::new(seed);
        let len = rng.below(80);
        let from = if rng.below(2) == 0 { &good } else { &text };
        let mut value = rng.octets(from, len);
        if !value.is_empty() && rng.below(2) == 0 {
            let at = rng.below(value.len());
            value[at] = rng.octets(&any, 1)[0];
        }
        let theirs = http::HeaderValue::from_bytes(&value);
        let ours = HeaderValue::from_bytes(&value);
        assert_eq!(ours.is_ok(), theirs.is_ok(), "seed {seed}: {value:x?}");
        let (Ok(ours), Ok(theirs)) = (ours, theirs) else {
            continue;
        };
        accepted += 1;
        assert_eq!(ours.as_bytes(), theirs.as_bytes(), "seed {seed}");
        assert_eq!(ours.to_str().ok(), theirs.to_str().ok(), "seed {seed}");
        readable += usize::from(ours.to_str().is_ok());
        assert_eq!(format!("{ours:?}"), format!("{theirs:?}"), "seed {seed}");
    }
    assert!((2000..3900).contains(&accepted), "{accepted} accepted");
    assert!(readable > 500 && readable < accepted, "{readable} readable");
}

// plan: B2
// spec: none
// Whitespace around a value stays, as in the `http` crate: refusing or
// trimming it would change what callers can send today. On the wire it is
// the optional whitespace of the field line, not part of the value.
#[test]
fn b2_surrounding_whitespace_is_kept() {
    for raw in [&b" a"[..], b"a ", b"\ta\t", b" "] {
        assert_eq!(HeaderValue::from_bytes(raw).unwrap().as_bytes(), raw);
        assert_eq!(http::HeaderValue::from_bytes(raw).unwrap().as_bytes(), raw);
    }
}

// plan: B2
// spec: none
// Numbers as the `http` crate writes them (Content-Length is made so), and
// constants that are checked when they are made.
#[test]
fn b2_numbers_and_constants() {
    for n in [0, 7, 10, 1 << 40, u64::MAX] {
        assert_eq!(HeaderValue::from(n), n.to_string());
        assert_eq!(
            HeaderValue::from(n).as_bytes(),
            http::HeaderValue::from(n).as_bytes()
        );
    }
    assert_eq!(HeaderValue::from_static("a\tb"), "a\tb");
    for bad in ["a\r\n", "\0", "\u{e9}", "\x7f"] {
        assert!(std::panic::catch_unwind(|| HeaderValue::from_static(bad)).is_err());
        assert!(std::panic::catch_unwind(|| http::HeaderValue::from_static(bad)).is_err());
    }
}

const SECRET: &str = "hunter2-token";

fn secret() -> HeaderValue {
    let mut v = HeaderValue::from_static(SECRET);
    v.set_sensitive(true);
    v
}

// plan: B4
// spec: none
// As the `http` crate's `HeaderValue::set_sensitive`, which nine places of
// the backends use for credentials.
#[test]
fn b4_a_sensitive_value_is_never_printed() {
    let v = secret();
    assert!(v.is_sensitive() && v.clone().is_sensitive());
    assert_eq!(format!("{v:?}"), "Sensitive");
    let mut theirs = http::HeaderValue::from_static(SECRET);
    theirs.set_sensitive(true);
    assert_eq!(format!("{v:?}"), format!("{theirs:?}"));
    // The mark is no part of the value.
    assert_eq!(v, HeaderValue::from_static(SECRET));

    let mut map = HeaderMap::new();
    map.insert("authorization", v.clone());
    map.append("x-key", HeaderValue::from_static("plain"));
    map.append("x-key", v.clone());
    map.entry(HeaderName::from_static("x-new")).or_insert(v);
    let print = |m: &HeaderMap| format!("{m:?} {m:#?}");
    assert!(!print(&map).contains(SECRET), "{}", print(&map));
    assert!(print(&map).contains("plain"));

    let mut copy = HeaderMap::new();
    copy.extend(map.clone());
    let collected: HeaderMap = map.iter().map(|(n, v)| (n.clone(), v.clone())).collect();
    for m in [&map.clone(), &copy, &collected] {
        assert!(!print(m).contains(SECRET));
        assert!(m["authorization"].is_sensitive());
        let marks: Vec<_> = m
            .get_all("x-key")
            .iter()
            .map(|v| v.is_sensitive())
            .collect();
        assert_eq!(marks, [false, true]);
    }
    assert!(map.get_combined("x-key").unwrap().is_sensitive());
    assert!(map.remove("authorization").unwrap().is_sensitive());
    // Unmarked again, it prints.
    let mut v = secret();
    v.set_sensitive(false);
    assert!(format!("{v:?}").contains(SECRET));
}

// plan: B4
// spec: none
// The errors do not repeat the input either: it may be a credential.
#[test]
fn b4_errors_do_not_quote_the_input() {
    let bad = format!("{SECRET}\n");
    let value = HeaderValue::from_str(&bad).unwrap_err();
    let name = HeaderName::from_bytes(bad.as_bytes()).unwrap_err();
    let text = format!("{value} {value:?} {name} {name:?}");
    assert!(!text.contains(SECRET), "{text}");
    // The wording of the http crate, which our error messages quote.
    let theirs = http::HeaderValue::from_str(&bad).unwrap_err();
    assert_eq!(value.to_string(), theirs.to_string());
    let theirs = http::HeaderName::from_bytes(bad.as_bytes()).unwrap_err();
    assert_eq!(name.to_string(), theirs.to_string());
}
