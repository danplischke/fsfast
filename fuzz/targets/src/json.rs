//! `fsfast_text::json` against `serde_json`, which it replaces.

use fsfast_text::json::{ErrorKind, Value, from_slice, to_string, to_string_pretty};
use serde_json::Value as Old;

use crate::alloc::{Budget, check};

/// Our tree as one of `serde_json`.
fn convert(v: &Value<'_>) -> Old {
    match v {
        Value::Null => Old::Null,
        Value::Bool(b) => Old::Bool(*b),
        Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
            (Some(n), _, _) => n.into(),
            (_, Some(n), _) => n.into(),
            (_, _, x) => x.into(),
        },
        Value::String(s) => Old::String(s.to_string()),
        Value::Array(a) => a.iter().map(convert).collect(),
        Value::Object(m) => Old::Object(m.iter().map(|(n, v)| (n.into(), convert(v))).collect()),
    }
}

/// Equal, with floats at most two units in the last place apart:
/// `serde_json` without `float_roundtrip` does not round every one correctly.
fn same(a: &Old, b: &Old) -> bool {
    match (a, b) {
        (Old::Array(a), Old::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Old::Object(a), Old::Object(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|((m, a), (n, b))| m == n && same(a, b))
        }
        (Old::Number(a), Old::Number(b)) if a.is_f64() && b.is_f64() => {
            let bits = |n: &serde_json::Number| n.as_f64().unwrap_or_default().to_bits();
            bits(a).abs_diff(bits(b)) <= 2
        }
        _ => a == b,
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
            && from_slice(ours.as_bytes()) == from_slice(old.as_bytes())
}

/// `json`: the input as a document.
pub fn json(data: &[u8]) {
    let mut ours = None;
    check("json", data.len(), Budget::DEFAULT, || {
        ours = Some(from_slice(data));
        0
    });
    let old = serde_json::from_slice::<Old>(data);
    match (ours, old) {
        (Some(Ok(ours)), Ok(old)) => {
            let again = convert(&ours);
            assert!(same(&again, &old), "{ours} and {old}");
            let (plain, pretty) = (to_string(&ours), to_string_pretty(&ours));
            assert!(alike(&plain, &again.to_string()), "{plain} and {again}");
            assert!(
                serde_json::to_string_pretty(&again).is_ok_and(|old| alike(&pretty, &old)),
                "{pretty}"
            );
            for text in [plain, pretty] {
                assert_eq!(from_slice(text.as_bytes()).as_ref(), Ok(&ours));
            }
        }
        (Some(Err(e)), Err(_)) => assert!(e.offset() <= data.len()),
        // At the end of the range, one may round to infinity and the other
        // to the largest number.
        (Some(Err(e)), Ok(_)) if e.kind() == ErrorKind::NumberOutOfRange => {}
        (Some(Ok(_)), Err(e)) if e.to_string().starts_with("number out of range") => {}
        (ours, old) => panic!("ours {ours:?}, serde_json {old:?}"),
    }
}

/// Seed inputs.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    [
        r#"{"kind":"storage#objects","items":[{"name":"a/x","size":"12","metadata":{"k":"v \"q\""}}]}"#,
        r#"{"private_key":"-----BEGIN\nxyz\n","n":[0,-0,-1,1.5e-7,1E+16,18446744073709551615,18446744073709551616,-9223372036854775808]}"#,
        "[ true , false\t,\r\nnull,[[]],{},\"\\ud834\\udd1e\\u00E9\\/\\b\\f\\t\"]",
        r#"{"a":1,"b":2,"\u0061":3}"#,
        r#"["\uDEAD"]"#,
        "\u{feff}{}",
        "1E400",
        "[3.141592653589793238462643383279,1e-400,600000000000000.2]",
    ]
    .into_iter()
    .map(|s| ("json", s.as_bytes().to_vec()))
    .collect()
}
