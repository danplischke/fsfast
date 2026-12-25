//! JSON against `serde_json`, the crate it replaces (plan decision D4), with
//! texts from a generator of the grammar and with small damage to them.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_text::json::{ErrorKind, Map, Value, from_slice, from_str, to_string_pretty, to_vec};
use proptest::prelude::*;
use serde_json::Value as Old;

mod common;

/// Our tree as one of `serde_json`.
fn convert(v: &Value<'_>) -> Old {
    match v {
        Value::Null => Old::Null,
        Value::Bool(b) => Old::Bool(*b),
        Value::Number(n) => match (n.as_u64(), n.as_i64()) {
            (Some(n), _) => n.into(),
            (_, Some(n)) => n.into(),
            _ => serde_json::Number::from_f64(n.as_f64().unwrap())
                .unwrap()
                .into(),
        },
        Value::String(s) => Old::String(s.to_string()),
        Value::Array(a) => a.iter().map(convert).collect(),
        Value::Object(m) => Old::Object(m.iter().map(|(n, v)| (n.into(), convert(v))).collect()),
    }
}

/// Equal, members in the same order, and floats at most `ulps` apart:
/// `serde_json` as we build it (without `float_roundtrip`) does not always
/// give the nearest one.
fn same(ours: &Value<'_>, old: &Old, ulps: u64) -> bool {
    match (ours, old) {
        (Value::Array(a), Old::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b, ulps))
        }
        (Value::Object(a), Old::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((m, a), (n, b))| m == n && same(a, b, ulps))
        }
        (Value::Number(a), Old::Number(b)) if b.is_f64() => {
            let (x, y) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            a.as_i64().is_none()
                && a.as_u64().is_none()
                && x.is_sign_negative() == y.is_sign_negative()
                && x.to_bits().abs_diff(y.to_bits()) <= ulps
        }
        _ => convert(ours) == *old,
    }
}

/// The same text, but for the last digit of a float half-way between two
/// shortest texts: 600000000000000.25 is `….3` here and `….2` there, and
/// both read back as the same value.
fn alike(ours: &str, old: &str) -> bool {
    ours == old
        || ours.len() == old.len()
            && ours
                .bytes()
                .zip(old.bytes())
                .all(|(a, b)| a == b || a.is_ascii_digit() && b.is_ascii_digit())
            && from_str(ours).unwrap() == from_str(old).unwrap()
}

/// Both read `text` as the same value or both refuse it; whether they read it.
fn agree(text: &[u8]) -> bool {
    let shown = || String::from_utf8_lossy(text).into_owned();
    match (from_slice(text), serde_json::from_slice::<Old>(text)) {
        (Ok(ours), Ok(old)) => {
            assert!(same(&ours, &old, 2), "{:?}: {ours} and {old}", shown());
            // Written the same, and read back by both as the same.
            let again = convert(&ours);
            let written = to_vec(&ours);
            let (a, b) = (String::from_utf8_lossy(&written), again.to_string());
            assert!(alike(&a, &b), "{a} and {b}");
            let pretty = to_string_pretty(&ours);
            let old = serde_json::to_string_pretty(&again).unwrap();
            assert!(alike(&pretty, &old), "{pretty} and {old}");
            assert_eq!(from_slice(&written).unwrap(), ours);
            assert_eq!(from_str(&pretty).unwrap(), ours);
            true
        }
        (Err(_), Err(_)) => false,
        (ours, old) => panic!("{:?}: {ours:?}, serde_json: {old:?}", shown()),
    }
}

fn ws() -> impl Strategy<Value = String> {
    prop_oneof![5 => Just(String::new()), 1 => "[ \t\n\r]{1,9}"]
}

/// `string`, with every form a character can take.
fn string() -> impl Strategy<Value = String> {
    let char = prop_oneof![
        4 => "[a-z]{1,12}",
        2 => proptest::char::any().prop_filter_map("must be escaped", |c| {
            (c >= ' ' && c != '"' && c != '\\').then(|| c.to_string())
        }),
        1 => "\\\\[\"\\\\/bfnrt]",
        1 => "\\\\u[0-9a-cA-CE-Fe-f][0-9a-fA-F]{3}",
        1 => "\\\\u[dD][89abAB][0-9a-fA-F]{2}\\\\u[dD][c-fC-F][0-9a-fA-F]{2}",
    ];
    proptest::collection::vec(char, 0..5).prop_map(|c| format!("\"{}\"", c.concat()))
}

/// `number`
fn number() -> impl Strategy<Value = String> {
    prop_oneof![
        "-?(0|[1-9][0-9]{0,21})",
        "-?(0|[1-9][0-9]{0,18})(\\.[0-9]{1,25})?([eE][+-]?[0-9]{1,2})?",
        "-?(0|[1-9])\\.[0-9]{1,17}[eE][+-]?[0-9]{1,3}",
    ]
}

/// `value`, with few names so that some are equal.
fn value() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        Just("null".to_owned()),
        Just("true".to_owned()),
        Just("false".to_owned()),
        number(),
        string(),
    ];
    leaf.prop_recursive(6, 60, 8, |value| {
        let item = (ws(), value, ws())
            .prop_map(|(a, v, b)| format!("{a}{v}{b}"))
            .boxed();
        let name = prop_oneof!["\"[ab]{0,2}\"", Just("\"\\u0061\"".to_owned()), string()];
        let member =
            (ws(), name, ws(), item.clone()).prop_map(|(a, n, b, v)| format!("{a}{n}{b}:{v}"));
        prop_oneof![
            (ws(), proptest::collection::vec(item, 0..8))
                .prop_map(|(w, v)| format!("[{w}{}]", v.join(","))),
            (ws(), proptest::collection::vec(member, 0..8))
                .prop_map(|(w, v)| format!("{{{w}{}}}", v.join(","))),
        ]
    })
}

/// Any tree, not by way of a text.
fn tree() -> impl Strategy<Value = Value<'static>> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(|bits| Value::from(f64::from_bits(bits))),
        // Around the ends of the range that is written without an exponent.
        (-9999i32..9999, -9i32..20).prop_map(|(m, e)| Value::from(f64::from(m) * 10f64.powi(e))),
        any::<String>().prop_map(Value::from),
        "[\0-\x7f]{0,20}".prop_map(Value::from),
    ];
    leaf.prop_recursive(6, 60, 8, |tree| {
        prop_oneof![
            proptest::collection::vec(tree.clone(), 0..8).prop_map(Value::Array),
            proptest::collection::vec((any::<String>(), tree), 0..8)
                .prop_map(|m| Value::Object(m.into_iter().collect::<Map<'_>>())),
        ]
    })
}

/// One small change of a text.
fn damage(text: &mut Vec<u8>, kind: u8, at: usize, byte: u8) {
    const BYTES: &[u8] = b"{}[]:,\"\\/ue0129+-.EtrfalsnD\0\x1f\n\xEF\xBB\xBF\xC3\xED\xA0";
    let byte = BYTES[usize::from(byte) % BYTES.len()];
    if text.is_empty() {
        text.push(byte);
        return;
    }
    let at = at % text.len();
    match kind % 6 {
        0 => text[at] = byte,
        1 => text.insert(at, byte),
        2 => drop(text.remove(at)),
        3 => text.truncate(at),
        4 => {
            let end = (at + 4).min(text.len());
            let piece = text[at..end].to_vec();
            text.splice(at..at, piece);
        }
        _ => {
            let other = (at + usize::from(byte)) % text.len();
            text.swap(at, other);
        }
    }
}

/// The nearest `f64`, as Rust reads it.
fn nearest(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|x| x.is_finite())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 1_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // spec: RFC8259:9:1 RFC8259:3:4 RFC8259:4:6 RFC8259:5:3
    // RFC 8259, 9: every text of the grammar is accepted, but for numbers
    // beyond f64; serde_json reads the same value.
    #[test]
    fn texts_of_the_grammar_are_read(text in value()) {
        if !agree(text.as_bytes()) {
            let kind = from_str(&text).unwrap_err().kind();
            prop_assert_eq!(kind, ErrorKind::NumberOutOfRange, "{}", text);
        }
    }

    // spec: RFC8259:9:2
    // RFC 8259, 9: we accept no extension; serde_json, which has none
    // either, refuses the same damaged texts.
    #[test]
    fn damaged_texts(
        text in value(),
        steps in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<u8>()), 1..4),
    ) {
        let mut text = text.into_bytes();
        for (kind, at, byte) in steps {
            damage(&mut text, kind, at, byte);
            agree(&text);
        }
    }

    // spec: RFC8259:10:1 RFC8259:8.2:1
    // RFC 8259, 10: what we write is JSON to another parser, with the value
    // we meant, and what serde_json writes.
    #[test]
    fn whatever_is_written_is_json(tree in tree()) {
        let written = to_vec(&tree);
        let old: Old = serde_json::from_slice(&written).unwrap();
        prop_assert!(same(&tree, &old, 2), "{tree}");
        let (a, b) = (tree.to_string(), convert(&tree).to_string());
        prop_assert!(alike(&a, &b), "{} and {}", a, b);
        prop_assert_eq!(&from_slice(&written).unwrap(), &tree);
        let pretty = to_string_pretty(&tree);
        let old = serde_json::to_string_pretty(&convert(&tree)).unwrap();
        prop_assert!(alike(&pretty, &old), "{} and {}", pretty, old);
        prop_assert_eq!(&from_str(&pretty).unwrap(), &tree);
    }

    // spec: RFC8259:6:19 RFC8259:6:13 RFC8259:6:18
    // RFC 8259, 6: the nearest binary64 value, however many digits.
    #[test]
    fn numbers_are_the_nearest_float(
        text in "-?(0|[1-9][0-9]{0,40})(\\.[0-9]{1,60})([eE][+-]?[0-9]{1,3})?",
        bits in any::<u64>(),
    ) {
        let ours = from_str(&text).ok().and_then(|v| v.as_f64());
        prop_assert_eq!(ours.map(f64::to_bits), nearest(&text).map(f64::to_bits));
        // Floats survive writing and reading, bit for bit.
        let x = f64::from_bits(bits);
        if x.is_finite() {
            let text = to_vec(&Value::from(x));
            prop_assert_eq!(from_slice(&text).unwrap().as_f64().unwrap().to_bits(), bits);
        }
    }
}

// spec: none
// The page the benchmark and the ledger use, read as serde_json reads it.
#[test]
fn a_listing_page() {
    let page = common::gcs_page(50);
    assert!(agree(page.as_bytes()));
    assert_eq!(
        from_str(&page).unwrap()["items"].as_array().unwrap().len(),
        50
    );
}
