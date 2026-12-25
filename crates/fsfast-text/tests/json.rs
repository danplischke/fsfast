//! JSON against the text of RFC 8259 (`specs/text/RFC8259.txt`,
//! `spec-coverage/RFC8259.tsv`). `serde_json`, the crate this module
//! replaces, is asked the same questions as a second witness.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::borrow::Cow;

use fsfast_text::json::{
    self, Error, ErrorKind, Map, Number, ObjectWriter, Value, from_slice, from_str, limits,
    to_string, to_string_pretty, to_vec,
};

const RFC: &str = include_str!("../../../specs/text/RFC8259.txt");

/// `text` is refused, by `serde_json` too; why.
#[track_caller]
fn refused(text: impl AsRef<[u8]>) -> ErrorKind {
    let text = text.as_ref();
    let shown = String::from_utf8_lossy(text);
    assert!(
        serde_json::from_slice::<serde_json::Value>(text).is_err(),
        "serde_json reads {shown:?}"
    );
    match from_slice(text) {
        Err(e) => e.kind(),
        Ok(v) => panic!("{shown:?} was read as {v}"),
    }
}

/// `text` is read, by `serde_json` too; our value.
#[track_caller]
fn read(text: &str) -> Value<'_> {
    let ours = from_str(text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
    let old: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(to_string(&ours), old.to_string(), "{text:?}");
    ours
}

/// The string that the JSON text `text` is.
#[track_caller]
fn string(text: &str) -> String {
    read(text).as_str().expect("a string").to_owned()
}

/// The part of the RFC between two sentences.
fn example(after: &str, before: &str) -> &'static str {
    let (_, rest) = RFC.split_once(after).expect(after);
    rest.split_once(before).expect(before).0
}

// spec: RFC8259:2:1 RFC8259:2:2 RFC8259:13:3 RFC8259:9:2
// RFC 8259, 2: a text is one value of any kind, with whitespace around it.
#[test]
fn a_text_is_one_value() {
    let texts = example(
        "Here are three small JSON texts containing only values:",
        "14.  References",
    );
    let texts: Vec<&str> = texts
        .split("\n\n")
        .filter(|t| !t.trim().is_empty())
        .collect();
    let [hello, number, truth] = texts[..] else {
        panic!("{texts:?}")
    };
    assert_eq!(read(hello), "Hello world!");
    assert_eq!(read(number), 42);
    assert_eq!(read(truth), true);
    assert_eq!(read("\n null\t\r"), Value::Null);

    for text in ["", " ", "\n\t \r"] {
        assert_eq!(refused(text), ErrorKind::UnexpectedEnd);
    }
    for text in [
        "1 2", "{} {}", "null,", "[]]", "\"a\"b", "1\0", "[] // x", "[]/**/",
    ] {
        assert_eq!(refused(text), ErrorKind::TrailingCharacters, "{text:?}");
    }
}

// spec: RFC8259:2:3 RFC8259:2:4 RFC8259:2:5 RFC8259:2:6 RFC8259:2:7 RFC8259:2:8 RFC8259:2:9 RFC8259:2:10
// RFC 8259, 2: `ws` on both sides of the six structural characters.
#[test]
fn whitespace_is_allowed_around_structural_characters() {
    // `~` marks each place where whitespace may be.
    let text = "~{~\"a\"~:~[~1~,~2~]~,~\"b\"~:~{~}~,~\"c\"~:~[~]~}~";
    let places = text.matches('~').count();
    assert_eq!(places, 20);
    let compact = r#"{"a":[1,2],"b":{},"c":[]}"#;
    assert_eq!(to_string(&read(&text.replace('~', ""))), compact);
    for c in 0..=0x2FFFu32 {
        let c = char::from_u32(c).unwrap().to_string();
        let ws = [" ", "\t", "\n", "\r"].contains(&&*c);
        if ws {
            assert_eq!(to_string(&read(&text.replace('~', &c))), compact);
            assert_eq!(to_string(&read(&text.replace('~', &c.repeat(9)))), compact);
        }
        if ws || !c.contains(|c: char| c.is_whitespace() || c.is_control()) {
            continue;
        }
        for i in 0..places {
            let mut n = 0;
            let text: String = text
                .chars()
                .filter_map(|x| {
                    if x != '~' {
                        return Some(x);
                    }
                    n += 1;
                    (n == i + 1).then(|| c.chars().next().unwrap())
                })
                .collect();
            assert!(from_str(&text).is_err(), "{text:?}");
        }
    }
    assert!(from_str("\u{FEFF}1").is_err());
}

// spec: RFC8259:2:5 RFC8259:2:6 RFC8259:2:7 RFC8259:2:8 RFC8259:4:3 RFC8259:4:4 RFC8259:5:2
// RFC 8259, 4 and 5: exactly one separator between two items, and one colon
// after each name.
#[test]
fn separators_are_neither_missing_nor_doubled() {
    use ErrorKind::*;
    for (text, kind) in [
        ("[1,]", ExpectedValue),
        ("[,1]", ExpectedValue),
        ("[1,,2]", ExpectedValue),
        ("[1 2]", ExpectedCommaOrBracket),
        ("[1:2]", ExpectedCommaOrBracket),
        ("[1}", ExpectedCommaOrBracket),
        ("[1", UnexpectedEnd),
        ("[1,", UnexpectedEnd),
        ("[", UnexpectedEnd),
        ("]", ExpectedValue),
        (r#"{"a":1,}"#, ExpectedName),
        (r#"{,"a":1}"#, ExpectedName),
        (r#"{"a":1,,"b":2}"#, ExpectedName),
        (r#"{"a":1 "b":2}"#, ExpectedCommaOrBrace),
        (r#"{"a":1]"#, ExpectedCommaOrBrace),
        (r#"{"a" 1}"#, ExpectedColon),
        (r#"{"a","b"}"#, ExpectedColon),
        (r#"{"a"}"#, ExpectedColon),
        (r#"{"a"::1}"#, ExpectedValue),
        (r#"{"a":}"#, ExpectedValue),
        (r#"{"a":,"b":1}"#, ExpectedValue),
        (r#"{"a":1"#, UnexpectedEnd),
        (r#"{"a":"#, UnexpectedEnd),
        (r#"{"a""#, UnexpectedEnd),
        ("{", UnexpectedEnd),
        ("}", ExpectedValue),
    ] {
        assert_eq!(refused(text), kind, "{text}");
    }
}

// spec: RFC8259:3:1 RFC8259:3:2 RFC8259:3:3 RFC8259:3:4 RFC8259:3:5 RFC8259:3:6 RFC8259:3:7 RFC8259:9:2
// RFC 8259, 3: seven kinds of value and three lower-case names.
#[test]
fn values_are_one_of_seven_kinds() {
    let kinds = read(r#"[false,null,true,{},[],0,""]"#);
    let kinds = kinds.as_array().unwrap();
    assert!(matches!(
        kinds,
        [
            Value::Bool(false),
            Value::Null,
            Value::Bool(true),
            Value::Object(_),
            Value::Array(_),
            Value::Number(_),
            Value::String(_),
        ]
    ));
    assert_eq!(
        to_string(&Value::Array(kinds.to_vec())),
        r#"[false,null,true,{},[],0,""]"#
    );
    for name in ["true", "false", "null"] {
        for i in 0..name.len() {
            let (a, b) = name.split_at(i);
            // One letter in upper case, one left out, the name cut short.
            refused(format!("{a}{}{}", b[..1].to_uppercase(), &b[1..]));
            refused(format!("{a}{}", &b[1..]));
            refused(a);
            refused(format!("[{a}]x"));
        }
        refused(name.to_uppercase());
        refused(format!("{name}{}", &name[name.len() - 1..]));
        refused(format!("{name}x"));
        refused(format!("[{name}0]"));
    }
    for text in [
        "undefined",
        "NaN",
        "'a'",
        "a",
        "`a`",
        "yes",
        "None",
        "[a]",
        "+",
        "/",
        "\\",
    ] {
        assert_eq!(refused(text), ErrorKind::ExpectedValue, "{text}");
    }
}

// spec: RFC8259:1:1 RFC8259:4:1 RFC8259:4:2 RFC8259:4:6 RFC8259:4:7 RFC8259:4:10
// RFC 8259, 4: zero or more members, each with a string as its name.
#[test]
fn objects_hold_members() {
    for text in ["{}", "{ }"] {
        let v = read(text);
        assert!(v.as_object().unwrap().is_empty());
        assert_eq!(to_string(&v), "{}");
    }
    let v = read(r#"{"b":1,"":2,"a\n\u00e9\"":{"x":[]}}"#);
    let m = v.as_object().unwrap();
    assert_eq!(m.len(), 3);
    assert_eq!(v["b"], 1);
    assert_eq!(v[""], 2);
    assert_eq!(v["a\n\u{e9}\""]["x"], Value::Array(vec![]));
    assert!(m.contains_key("") && !m.contains_key("a"));
    assert_eq!(
        (v.get("a"), &v["a"], &v["b"]["c"]),
        (None, &Value::Null, &Value::Null)
    );
    // Unordered: the order of the members makes no difference.
    assert_eq!(v, read(r#"{"a\n\u00e9\"":{"x":[]},"":2,"b":1}"#));
    for name in ["1", "null", "a", "'a'", "{}", "[]", "-"] {
        let text = format!("{{{name}:1}}");
        assert_eq!(refused(&text), ErrorKind::ExpectedName, "{text}");
    }
}

// spec: RFC8259:4:5 RFC8259:4:8 RFC8259:4:9 RFC8259:4:10
// RFC 8259, 4: of members with one name the last counts, as with serde_json;
// a tree, and so what we write from it, has each name once.
#[test]
fn the_last_of_equal_names_counts() {
    let v = read(r#"{"a":1,"b":2,"\u0061":3,"c":4,"a":[5],"b":6}"#);
    assert_eq!(to_string(&v), r#"{"a":[5],"b":6,"c":4}"#);
    // More than the 20 a sort may treat in a special way.
    let many: Vec<String> = (0..500)
        .map(|i| format!("\"{}\":{i}", i * 7 % 100))
        .collect();
    let text = format!("{{{}}}", many.join(","));
    let v = read(&text);
    assert_eq!(v.as_object().unwrap().len(), 100);
    for i in 400..500u32 {
        assert_eq!(v[&*(i * 7 % 100).to_string()], i);
    }

    let mut m = Map::new();
    assert_eq!(m.insert("b", 1), None);
    assert_eq!(m.insert("a", 2), None);
    assert_eq!(m.insert("b", 3), Some(Value::from(1)));
    assert_eq!(m.insert("c", 4), None);
    assert_eq!(m.insert("a", 5), Some(Value::from(2)));
    let names: Vec<_> = m.iter().map(|(n, _)| n.to_owned()).collect();
    assert_eq!(names, ["a", "b", "c"]);
    assert_eq!(m.remove("b"), Some(Value::from(3)));
    assert_eq!(m.remove("b"), None);
    assert_eq!(to_string(&m.into()), r#"{"a":5,"c":4}"#);
    let m: Map<'_> = [("x", 1), ("a", 2), ("x", 3)].into_iter().collect();
    assert_eq!(to_string(&m.into()), r#"{"a":2,"x":3}"#);
}

// spec: RFC8259:1:2 RFC8259:5:1 RFC8259:5:3 RFC8259:5:4
// RFC 8259, 5: zero or more values of any kinds, in order.
#[test]
fn arrays_hold_values_in_order() {
    for text in ["[]", "[ ]"] {
        let v = read(text);
        assert_eq!(v.as_array(), Some(&[][..]));
        assert_eq!(to_string(&v), "[]");
    }
    let text = r#"[3,"1",[2,[1]],{"a":[0]},null,true,-1.5,3]"#;
    let v = read(text);
    assert_eq!(v.as_array().unwrap().len(), 8);
    assert_eq!(v[2][1][0], 1);
    assert_eq!(v[3]["a"][0], 0);
    assert_eq!(
        (&v[8], &v["a"], v.get("a")),
        (&Value::Null, &Value::Null, None)
    );
    assert_eq!(to_string(&v), text);
}

// spec: RFC8259:6:1 RFC8259:6:2 RFC8259:6:3 RFC8259:6:4 RFC8259:6:5 RFC8259:6:6 RFC8259:6:8 RFC8259:6:9 RFC8259:6:10 RFC8259:6:11 RFC8259:6:12 RFC8259:6:13 RFC8259:6:14 RFC8259:6:15 RFC8259:6:16 RFC8259:6:17 RFC8259:1.1:2
// RFC 8259, 6: every text of up to six characters of the number alphabet,
// against the production written out a second time.
#[test]
fn numbers_follow_the_grammar() {
    /// `number = [ minus ] int [ frac ] [ exp ]`
    fn number(s: &str) -> bool {
        let digits = |s: &str| !s.is_empty() && s.chars().all(|c| "0123456789".contains(c));
        let s = s.strip_prefix('-').unwrap_or(s);
        let (s, exp) = match s.split_once(['e', 'E']) {
            Some((s, e)) => (s, Some(e.strip_prefix(['+', '-']).unwrap_or(e))),
            None => (s, None),
        };
        let (int, frac) = match s.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (s, None),
        };
        digits(int)
            && (int == "0" || !int.starts_with('0'))
            && frac.is_none_or(digits)
            && exp.is_none_or(digits)
    }
    const ALPHABET: &[char] = &['0', '1', '9', '-', '+', '.', 'e', 'E'];
    let mut accepted = 0;
    for len in 1..=6u32 {
        for mut i in 0..ALPHABET.len().pow(len) {
            let mut text = String::new();
            for _ in 0..len {
                text.push(ALPHABET[i % ALPHABET.len()]);
                i /= ALPHABET.len();
            }
            match from_str(&text) {
                Ok(v) => {
                    accepted += 1;
                    assert!(number(&text), "{text}");
                    assert_eq!(v.as_f64(), text.parse().ok(), "{text}");
                }
                // `1e999`, and `1e999-`, whose other fault comes later.
                Err(e) if e.kind() == ErrorKind::NumberOutOfRange => {
                    let cut = text.trim_end_matches(['-', '+', '.', 'e', 'E']);
                    assert!(number(cut) && cut.len() >= 5, "{text}");
                }
                Err(_) => assert!(!number(&text), "{text}"),
            }
        }
    }
    assert!(accepted > 1_000, "{accepted}");
    for digit in '0'..='9' {
        assert_eq!(read(&format!("[{digit}]"))[0], digit.to_digit(10).unwrap());
    }
    // Hexadecimal, separators, a comma as the point, other digits, U+2212.
    for text in [
        "0x10",
        "1_000",
        "[1,5e]",
        "1a",
        "\u{661}",
        "1\u{661}",
        "\u{2212}1",
        "1e\u{2212}1",
        "\u{ff11}",
    ] {
        refused(text);
    }
    for (text, value) in [
        ("1e5", 1e5),
        ("1E5", 1e5),
        ("1e+5", 1e5),
        ("1E-5", 1e-5),
        ("1e0000000000001", 10.0),
    ] {
        assert_eq!(from_str(text).unwrap().as_f64(), Some(value));
    }
}

// spec: RFC8259:6:18 RFC8259:6:20 RFC8259:6:21 RFC8259:9:5
// RFC 8259, 6: integers are exact in the whole range of u64 and i64, the
// rest is an f64, and beyond that is an error.
#[test]
fn numbers_keep_their_value() {
    for n in [
        0,
        1,
        9,
        10,
        99,
        100,
        (1 << 53) - 1,
        (1 << 53) + 1,
        i64::MAX as u64,
        i64::MAX as u64 + 1,
        u64::MAX,
    ] {
        let text = n.to_string();
        let v = read(&text);
        assert_eq!((v.as_u64(), v.as_i64()), (Some(n), i64::try_from(n).ok()));
        assert_eq!(v.as_f64(), Some(n as f64));
        assert_eq!(to_string(&v), text);
    }
    for n in [-1, -10, -(1 << 53) - 1, i64::MIN + 1, i64::MIN] {
        let text = n.to_string();
        let v = read(&text);
        assert_eq!((v.as_i64(), v.as_u64()), (Some(n), None));
        assert_eq!(v.as_f64(), Some(n as f64));
        assert_eq!(to_string(&v), text);
    }
    // Beyond the integers, and what is not written as one.
    for (text, value, written) in [
        (
            "18446744073709551616",
            18446744073709551616.0,
            "1.8446744073709552e+19",
        ),
        ("99999999999999999999", 1e20, "1e+20"),
        (
            "-9223372036854775809",
            -9223372036854775808.0,
            "-9.223372036854776e+18",
        ),
        ("1.0", 1.0, "1.0"),
        ("1e2", 100.0, "100.0"),
        ("0.1", 0.1, "0.1"),
        // An underflow is zero.
        ("1e-400", 0.0, "0.0"),
        ("0e999999999999999999999", 0.0, "0.0"),
    ] {
        let v = read(text);
        assert_eq!((v.as_i64(), v.as_u64()), (None, None), "{text}");
        assert_eq!(v.as_f64(), Some(value), "{text}");
        assert_eq!(to_string(&v), written, "{text}");
    }
    let zero = read("-0");
    assert!(zero.as_f64().unwrap().is_sign_negative());
    assert_eq!((zero.as_i64(), to_string(&zero)), (None, "-0.0".to_owned()));
    // The two numbers the RFC names.
    let v = from_str("3.141592653589793238462643383279").unwrap();
    assert_eq!(v.as_f64(), Some(std::f64::consts::PI));
    for text in ["1E400", "-1E400", "1e999999999999999999999"] {
        assert_eq!(refused(text), ErrorKind::NumberOutOfRange);
    }
    assert_eq!(
        refused(format!("1{}", "0".repeat(400))),
        ErrorKind::NumberOutOfRange
    );
}

// spec: RFC8259:6:7
// RFC 8259, 6: NaN and the infinities are neither read nor written.
#[test]
fn numbers_are_finite() {
    for text in ["NaN", "Infinity", "-Infinity", "inf", "-inf", "nan", "-NaN"] {
        refused(text);
    }
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(Number::from_f64(x), None);
        assert_eq!(Value::from(x), Value::Null);
    }
    assert_eq!(Value::from(f64::MAX).as_f64(), Some(f64::MAX));
}

// spec: RFC8259:1:3 RFC8259:7:1 RFC8259:7:2 RFC8259:7:3 RFC8259:7:12 RFC8259:7:13 RFC8259:7:24 RFC8259:7:25 RFC8259:12:1 RFC8259:9:6
// RFC 8259, 7: every character stands for itself but the 34 that must be
// escaped, at every position of the eight-byte step of the scanner.
#[test]
fn unescaped_characters() {
    let mut must = 0;
    for c in '\0'..=char::MAX {
        // All of the first 64 Ki, then a sample.
        if c > '\u{FFFF}' && u32::from(c) % 251 != 0 && c != char::MAX {
            continue;
        }
        let text = format!("\"{c}\"");
        let escaped = matches!(c, '"' | '\\' | '\0'..='\x1f');
        must += u32::from(escaped);
        let parsed = from_str(&text);
        assert_eq!(parsed.is_err(), escaped, "{c:?}");
        // The writer escapes the same ones and no others.
        assert_eq!(
            to_string(&Value::from(&*c.to_string())) != text,
            escaped,
            "{c:?}"
        );
        if let Ok(v) = parsed {
            assert_eq!(v, &*c.to_string());
        }
    }
    assert_eq!(must, 34);
    for n in 0..40 {
        for (end, kind) in [
            ("\n", ErrorKind::ControlCharacter),
            ("", ErrorKind::UnexpectedEnd),
        ] {
            assert_eq!(refused(format!("\"{}{end}", "x".repeat(n))), kind);
        }
        for c in ["\0", "\x1f", "\t"] {
            assert_eq!(
                refused(format!("\"{}{c}yyyyyyyyyy\"", "\u{e9}".repeat(n))),
                ErrorKind::ControlCharacter
            );
        }
        // The first mark ends the string, whatever follows in the same step.
        let run = "\u{7f}! #[]".repeat(n);
        let text = format!("[\"{run}\",\"\\\\\",\"\"]");
        let v = read(&text);
        assert_eq!(
            (&v[0], &v[1], &v[2]),
            (&Value::from(&run), &Value::from("\\"), &Value::from(""))
        );
        assert!(matches!(&v[0], Value::String(Cow::Borrowed(_))), "copied");
    }
    assert_eq!(
        string("\"\u{2028}\u{2029}\u{FFFF}\""),
        "\u{2028}\u{2029}\u{FFFF}"
    );
    assert_eq!(string("\"\""), "");
    for text in ["'a'", "\u{201C}a\u{201D}"] {
        assert_eq!(refused(text), ErrorKind::ExpectedValue);
    }
    for text in ["\"a", "\"", "\"a\\\"", "\"\\"] {
        assert_eq!(refused(text), ErrorKind::UnexpectedEnd, "{text}");
    }
}

// spec: RFC8259:7:4 RFC8259:7:5 RFC8259:7:6 RFC8259:7:7 RFC8259:7:22 RFC8259:7:23 RFC8259:1.1:2
// RFC 8259, 7: \u and four hexadecimal digits of either case.
#[test]
fn unicode_escapes() {
    for unit in (0..=0xFFFFu32).filter(|u| !(0xD800..0xE000).contains(u)) {
        let c = char::from_u32(unit).unwrap().to_string();
        for text in [format!("\"\\u{unit:04x}\""), format!("\"\\u{unit:04X}\"")] {
            assert_eq!(from_str(&text).unwrap(), &*c, "{text}");
        }
    }
    assert_eq!(
        string(r#""\u0041\u00E9\u00e9\uaBcD""#),
        "A\u{e9}\u{e9}\u{abcd}"
    );
    assert_eq!(string(r#""x\u0000y""#), "x\0y");
    let (text, _) = RFC.split_once("\".\n\n   Alternatively").unwrap();
    let text = &text[text.rfind(" \"").unwrap() + 1..];
    assert_eq!(text, r#""\u005C"#);
    assert_eq!(string(&format!("{text}\"")), "\\");
    for text in [
        r#""\U0041""#,
        r#""\u41""#,
        r#""\u004""#,
        r#""\u004g""#,
        r#""\u{41}""#,
        r#""\u""#,
        r#""\u+041""#,
        r#""\u 041""#,
        r#""\u-001""#,
        "\"\\u00\u{e9}\"",
        "\"\\u004\u{ff11}\"",
    ] {
        assert_eq!(refused(text), ErrorKind::InvalidEscape, "{text}");
    }
    // The writer: control characters without a short form, in lower case.
    let controls: String = ('\0'..='\x1f').collect();
    assert_eq!(
        to_string(&Value::from(&controls)),
        r#""\u0000\u0001\u0002\u0003\u0004\u0005\u0006\u0007\b\t\n\u000b\f\r\u000e\u000f\u0010\u0011\u0012\u0013\u0014\u0015\u0016\u0017\u0018\u0019\u001a\u001b\u001c\u001d\u001e\u001f""#
    );
}

// spec: RFC8259:7:8 RFC8259:7:9 RFC8259:7:13 RFC8259:7:14 RFC8259:7:15 RFC8259:7:16 RFC8259:7:17 RFC8259:7:18 RFC8259:7:19 RFC8259:7:20 RFC8259:7:21 RFC8259:7:23
// RFC 8259, 7: the eight two-character escapes, and nothing else after a
// reverse solidus.
#[test]
fn short_escapes() {
    let short = [
        ('"', '\u{22}'),
        ('\\', '\u{5C}'),
        ('/', '\u{2F}'),
        ('b', '\u{8}'),
        ('f', '\u{C}'),
        ('n', '\u{A}'),
        ('r', '\u{D}'),
        ('t', '\u{9}'),
    ];
    for c in '\0'..='\u{2FF}' {
        let text = format!("\"\\{c}\"");
        match short.iter().find(|(s, _)| *s == c) {
            Some((_, value)) => {
                assert_eq!(string(&text), value.to_string());
                let written = to_string(&Value::from(value.to_string()));
                assert_eq!(written, if c == '/' { "\"/\"".to_owned() } else { text });
            }
            None => assert_eq!(refused(&text), ErrorKind::InvalidEscape, "{c:?}"),
        }
    }
    // Between other text, and where an escaped string is one allocation.
    let v = read(r#""a\nb\\\"c\u00e9\/""#);
    assert_eq!(v, "a\nb\\\"c\u{e9}/");
    assert!(matches!(v, Value::String(Cow::Owned(_))));
}

// spec: RFC8259:7:10 RFC8259:7:11 RFC8259:8.2:1 RFC8259:8.2:2 RFC8259:9:6
// RFC 8259, 7 and 8.2: a surrogate pair is one character; half of one is
// refused, because no string of ours can hold it.
#[test]
fn surrogates() {
    let clef = example(
        "may be represented as\n   ",
        ".\n\n      string = quotation-mark",
    );
    assert_eq!(clef, r#""\uD834\uDD1E""#);
    let v = read(clef);
    assert_eq!(v, "\u{1D11E}");
    assert_eq!(to_vec(&v), b"\"\xF0\x9D\x84\x9E\"");
    for c in [
        '\u{10000}',
        '\u{103FF}',
        '\u{10400}',
        '\u{1F600}',
        '\u{10FFFF}',
    ] {
        let mut units = [0; 2];
        c.encode_utf16(&mut units);
        let text = format!("\"\\u{:04x}\\u{:04X}\"", units[0], units[1]);
        assert_eq!(string(&text), c.to_string());
    }
    let lone = example(
        "cannot encode Unicode\n   characters; for example, ",
        " (a single unpaired",
    );
    assert_eq!(lone, r#""\uDEAD""#);
    assert_eq!(refused(lone), ErrorKind::LoneSurrogate);
    for text in [
        r#""\uD834""#,
        r#""\uD834x""#,
        r#""\uD834\n""#,
        r#""\uD834\\uDD1E""#,
        r#""\uD834\u0041""#,
        r#""\uD834\uD834\uDD1E""#,
        r#""\uD834 \uDD1E""#,
        r#""\uDD1E\uD834""#,
        r#""\uDBFF""#,
        r#""\uDC00""#,
        r#""\uDFFF""#,
        r#""\uD800\uE000""#,
        r#"{"\uD800":1}"#,
    ] {
        assert_eq!(refused(text), ErrorKind::LoneSurrogate, "{text}");
    }
    assert_eq!(string(r#""\uD7FF\uE000""#), "\u{D7FF}\u{E000}");
}

// spec: RFC3629:3:1 RFC3629:3:2 RFC3629:3:3 RFC3629:4:1 RFC3629:4:2 RFC3629:4:3
// spec: RFC3629:4:4 RFC3629:4:5 RFC3629:4:6 RFC3629:4:7 RFC3629:7:1 RFC3629:7:2
// spec: RFC3629:7:3 RFC3629:7:4 RFC3629:6:1
// RFC 3629: the syntax of section 4 decides what is UTF-8, transcribed here
// and compared with the reader over every sequence of one to four octets at
// the edges of its ranges; the invalid sequences of sections 3 and 10 are
// refused, and the examples of section 7 are read as their characters.
#[test]
fn utf8_is_that_of_rfc_3629() {
    fn characters(s: &[u8]) -> bool {
        const TAIL: std::ops::RangeInclusive<u8> = 0x80..=0xBF;
        let tails = |t: &[u8]| t.iter().all(|b| TAIL.contains(b));
        match s {
            [] => true,
            [0x00..=0x7F, rest @ ..] => characters(rest),
            [0xC2..=0xDF, a, rest @ ..] if tails(&[*a]) => characters(rest),
            [0xE0, 0xA0..=0xBF, b, rest @ ..]
            | [0xED, 0x80..=0x9F, b, rest @ ..]
            | [0xE1..=0xEC | 0xEE..=0xEF, 0x80..=0xBF, b, rest @ ..]
                if tails(&[*b]) =>
            {
                characters(rest)
            }
            [0xF0, 0x90..=0xBF, b, c, rest @ ..]
            | [0xF1..=0xF3, 0x80..=0xBF, b, c, rest @ ..]
            | [0xF4, 0x80..=0x8F, b, c, rest @ ..]
                if tails(&[*b, *c]) =>
            {
                characters(rest)
            }
            _ => false,
        }
    }
    const EDGES: &[u8] = &[
        0x41, 0x7F, 0x80, 0x8F, 0x90, 0x9F, 0xA0, 0xBF, 0xC0, 0xC1, 0xC2, 0xDF, 0xE0, 0xE1, 0xEC,
        0xED, 0xEE, 0xEF, 0xF0, 0xF1, 0xF3, 0xF4, 0xF5, 0xF8, 0xFC, 0xFE, 0xFF,
    ];
    let quoted = |s: &[u8]| [b"\"", s, b"\""].concat();
    let n = EDGES.len();
    for len in 1..=4 {
        for mut i in 0..n.pow(len) {
            let mut text = Vec::new();
            for _ in 0..len {
                text.push(EDGES[i % n]);
                i /= n;
            }
            let read = from_slice(&quoted(&text)).is_ok();
            assert_eq!(read, characters(&text), "{text:x?}");
        }
    }
    for invalid in [
        &b"\xC0\x80"[..],
        b"\xED\xA1\x8C\xED\xBE\xB4",
        b"\x2F\xC0\xAE\x2E\x2F",
        // Five and six octets, and the first number above U+10FFFF.
        b"\xF8\x88\x80\x80\x80",
        b"\xFC\x84\x80\x80\x80\x80",
        b"\xF4\x90\x80\x80",
    ] {
        let e = from_slice(&quoted(invalid)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidUtf8, "{invalid:x?}");
    }
    for (octets, text) in [
        (
            &b"\x41\xE2\x89\xA2\xCE\x91\x2E"[..],
            "\u{41}\u{2262}\u{391}\u{2E}",
        ),
        (
            b"\xED\x95\x9C\xEA\xB5\xAD\xEC\x96\xB4",
            "\u{D55C}\u{AD6D}\u{C5B4}",
        ),
        (
            b"\xE6\x97\xA5\xE6\x9C\xAC\xE8\xAA\x9E",
            "\u{65E5}\u{672C}\u{8A9E}",
        ),
        // Inside a string U+FEFF is a character like any other.
        (b"\xEF\xBB\xBF\xF0\xA3\x8E\xB4", "\u{FEFF}\u{233B4}"),
    ] {
        assert_eq!(from_slice(&quoted(octets)).unwrap().as_str(), Some(text));
        assert_eq!(to_vec(&Value::from(text)), quoted(octets));
    }
}

// spec: RFC8259:8.1:1
// RFC 8259, 8.1: UTF-8 only. The byte sequences of two to four bytes over
// the values at the edges of the encoding are read exactly when they are
// the encoding of characters.
#[test]
fn texts_are_utf8() {
    // Rust's own encoder says what the encoding of a character is.
    let characters: std::collections::HashSet<Vec<u8>> = ('\0'..=char::MAX)
        .map(|c| c.to_string().into_bytes())
        .collect();
    const EDGES: &[u8] = &[
        0x41, 0x7F, 0x80, 0x8F, 0x90, 0x9F, 0xA0, 0xBF, 0xC0, 0xC1, 0xC2, 0xDF, 0xE0, 0xE1, 0xEC,
        0xED, 0xEE, 0xEF, 0xF0, 0xF1, 0xF3, 0xF4, 0xF5, 0xF8, 0xFC, 0xFE, 0xFF,
    ];
    fn is_text(bytes: &[u8], characters: &std::collections::HashSet<Vec<u8>>) -> bool {
        bytes.is_empty()
            || (1..=bytes.len().min(4))
                .any(|n| characters.contains(&bytes[..n]) && is_text(&bytes[n..], characters))
    }
    let n = EDGES.len();
    for len in 1..=4 {
        for mut i in 0..n.pow(len) {
            let mut text = vec![b'"'];
            for _ in 0..len {
                text.push(EDGES[i % n]);
                i /= n;
            }
            let valid = is_text(&text[1..], &characters);
            text.push(b'"');
            match from_slice(&text) {
                Ok(v) => {
                    assert!(valid && v.as_str().unwrap().as_bytes() == &text[1..text.len() - 1])
                }
                Err(e) => assert!(!valid && e.kind() == ErrorKind::InvalidUtf8, "{text:x?}"),
            }
        }
    }
    // Other encodings are not guessed, and names are checked too.
    refused(b"\"\0a\0\"\0");
    refused(b"\0\"\0a\0\"");
    refused(b"{\"\xE9\":1}");
    refused(b"[1]\xFF");
    // What we write is UTF-8, not escaped.
    assert_eq!(
        to_vec(&Value::from("\u{e9}\u{20ac}")),
        "\"\u{e9}\u{20ac}\"".as_bytes()
    );
}

// spec: RFC8259:8.1:2 RFC8259:8.1:3
// RFC 8259, 8.1: no byte order mark is written. One that is read is an
// error, which the MAY allows and serde_json does as well.
#[test]
fn byte_order_marks() {
    assert_eq!(refused(b"\xEF\xBB\xBF{}"), ErrorKind::ExpectedValue);
    for v in [
        Value::Null,
        Value::from("\u{FEFF}"),
        Map::new().into(),
        Value::Array(vec![]),
    ] {
        assert!(!to_vec(&v).starts_with(b"\xEF\xBB\xBF"));
        assert!(!to_string_pretty(&v).starts_with('\u{FEFF}'));
    }
}

// spec: RFC8259:8.3:1 RFC8259:8.3:2
// RFC 8259, 8.3: names are compared after unescaping, code point by code
// point.
#[test]
fn names_are_compared_unescaped() {
    let names = example(
        "unconverted may incorrectly find that ",
        " are not\n   equal.",
    );
    assert_eq!(names, r#""a\\b" and "a\u005Cb""#);
    for name in names.split(" and ") {
        let text = format!("{{{name}:1}}");
        assert_eq!(read(&text)["a\\b"], 1);
    }
    let v = read("{\"\u{e9}\":1,\"e\u{301}\":2,\"E\":3,\"e\":4}");
    assert_eq!(v.as_object().unwrap().len(), 4);
    assert_eq!(
        (&v["\u{e9}"], &v["\\u00e9"]),
        (&Value::from(1), &Value::Null)
    );
}

// spec: RFC8259:9:4
// RFC 8259, 9: 127 levels, as with serde_json, on a small stack.
#[test]
fn nesting_is_limited() {
    fn nested(depth: usize, open: &str, inner: &str, close: &str) -> String {
        [&open.repeat(depth), inner, &close.repeat(depth)].concat()
    }
    assert_eq!(limits::MAX_DEPTH, 127);
    let mut texts = Vec::new();
    for (open, inner, close) in [("[", "", "]"), ("{\"a\":", "1", "}"), ("[", "{}", "]")] {
        let most = limits::MAX_DEPTH - usize::from(inner == "{}");
        let text = nested(most, open, inner, close);
        read(&text);
        texts.push(text);
        for depth in [most + 1, 200_000] {
            let text = nested(depth, open, inner, close);
            assert_eq!(refused(&text), ErrorKind::TooDeep);
        }
        assert_eq!(refused(open.repeat(200_000)), ErrorKind::TooDeep);
    }
    // Side by side is not nesting.
    read(&format!("[{}[]]", "[],".repeat(1_000)));

    // tokio's threads have 2 MiB; this is a debug build on a quarter of it
    // (parsing needs less than 192 KiB, `into_owned` less than 384).
    let run = move || {
        for text in texts {
            let v = from_str(&text).unwrap();
            assert_eq!(to_string(&v), text);
            assert_eq!(v.clone().into_owned(), v);
            let _ = (to_string_pretty(&v), format!("{v:?}"));
        }
    };
    std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}

// spec: RFC8259:9:3
// RFC 8259, 9: no limit on the size of a text or a string of its own.
#[test]
fn size_is_not_limited() {
    let long = "x".repeat(8 << 20);
    let text = format!("[\"{long}\",\"\\n{long}\"]");
    let v = from_str(&text).unwrap();
    assert_eq!(v[0].as_str().unwrap().len(), 8 << 20);
    assert_eq!(v[1].as_str().unwrap().len(), (8 << 20) + 1);
    let text = format!("[{}1]", "1,".repeat(1 << 20));
    assert_eq!(
        from_str(&text).unwrap().as_array().unwrap().len(),
        (1 << 20) + 1
    );
}

// spec: RFC8259:13:1
// RFC 8259, 13: the first example.
#[test]
fn the_object_of_the_rfc() {
    let text = example("This is a JSON object:", "Its Image member");
    let v = read(text);
    let image = &v["Image"];
    assert_eq!(v.as_object().unwrap().len(), 1);
    assert_eq!(image.as_object().unwrap().len(), 6);
    assert_eq!(
        (&image["Width"], &image["Height"]),
        (&800.into(), &600.into())
    );
    assert_eq!(image["Title"], "View from 15th Floor");
    assert_eq!(
        image["Thumbnail"]["Url"],
        "http://www.example.com/image/481989943"
    );
    assert_eq!(image["Thumbnail"]["Height"], 125);
    assert_eq!(image["Thumbnail"]["Width"], 100);
    assert_eq!(image["Animated"], false);
    assert_eq!(image["IDs"], Value::from(vec![116, 943, 234, 38793]));
}

// spec: RFC8259:13:2 RFC8259:6:19
// RFC 8259, 13: the second example. Its numbers are the nearest f64 values.
#[test]
fn the_array_of_the_rfc() {
    let text = example(
        "This is a JSON array containing two objects:",
        "Here are three",
    );
    let v = read(text);
    assert_eq!(v.as_array().unwrap().len(), 2);
    assert_eq!(v[0]["Latitude"].as_f64(), Some(37.7668));
    assert_eq!(v[0]["Longitude"].as_f64(), Some(-122.3959));
    assert_eq!(v[1]["Latitude"].as_f64(), Some(37.371991));
    assert_eq!(v[1]["Longitude"].as_f64(), Some(-122.026020));
    for (i, city, zip) in [(0, "SAN FRANCISCO", "94107"), (1, "SUNNYVALE", "94085")] {
        assert_eq!(v[i].as_object().unwrap().len(), 8);
        assert_eq!(
            (v[i]["Address"].as_str(), v[i]["City"].as_str()),
            (Some(""), Some(city))
        );
        assert_eq!(
            (v[i]["Zip"].as_str(), v[i]["precision"].as_str()),
            (Some(zip), Some("zip"))
        );
    }
}

// spec: none
// CLAUDE.md, "Specification coverage": errors must not carry the text, which
// may be a service-account key. No document defines error reporting.
#[test]
fn errors_say_where_but_not_what() {
    fn secret(texts: &[&str]) {
        for text in texts {
            let e: Error = from_str(text).unwrap_err();
            for shown in [format!("{e}"), format!("{e:?}"), format!("{e:#?}")] {
                assert!(!shown.contains("hunter"), "{shown}");
            }
        }
    }
    secret(&[
        r#"{"private_key":"hunter2""#,
        r#"{"private_key":"hunter2" "hunter3":1}"#,
        r#"{"private_key":hunter2}"#,
        r#"{"private_key":"\hunter2"}"#,
        r#"{"private_key":"hunter2\uD800"}"#,
        "{\"private_key\":\"hunter2\n\"}",
        r#"{"hunter2"}"#,
        r#"{} hunter2"#,
    ]);
    let e = from_str("{\n  \"a\": 1,\n  \"b\": x\n}").unwrap_err();
    assert_eq!((e.offset(), e.line(), e.column()), (19, 3, 8));
    assert_eq!(e.to_string(), "expected value at line 3 column 8");
    let e = from_slice(b"[\n\"ab\xFF\"]").unwrap_err();
    assert_eq!(
        (e.kind(), e.offset(), e.line(), e.column()),
        (ErrorKind::InvalidUtf8, 5, 2, 4)
    );
    let e = from_str("").unwrap_err();
    assert_eq!((e.offset(), e.line(), e.column()), (0, 1, 1));
    let e = from_str(r#"["ab\ncd\x"]"#).unwrap_err();
    assert_eq!((e.kind(), e.offset()), (ErrorKind::InvalidEscape, 8));

    let v = from_str(r#"{"private_key":"hunter2","pin":[7351,0.5,true]}"#).unwrap();
    let shown = format!("{v:?}");
    assert_eq!(
        shown,
        r#"{"pin": [Number(integer), Number(float), Bool(true)], "private_key": String(7 bytes)}"#
    );
}

// spec: none
// The conversions and the indented form that callers of serde_json use; its
// own `json!` and `to_string_pretty` are the expectation.
#[test]
fn trees_are_built_and_printed_like_serde_json() {
    let name = String::from("n");
    let none: Option<u32> = None;
    macro_rules! both {
        ($($t:tt)*) => {{
            let (ours, old) = (fsfast_text::json!($($t)*), serde_json::json!($($t)*));
            assert_eq!(to_string(&ours), old.to_string());
            assert_eq!(ours.to_string(), old.to_string());
            assert_eq!(to_string_pretty(&ours), serde_json::to_string_pretty(&old).unwrap());
        }};
    }
    both!(null);
    both!({});
    both!([]);
    both!([null, 1, [2, {}], {"a": null}, "x",]);
    both!({
        "z": &name, "a": none, "b": Some(1u64), "c": [1, 2.5, null, []],
        "d": {"e": {}, "f": [[]], "g": {"h": -1}}, "i": vec!["x", "y"],
        "j": true, "k": f64::NAN, "l": 1u64 + 2, "m": if name.is_empty() { "e" } else { "f" },
    });
    let line = ObjectWriter::new()
        .member("t", "ev")
        .member("off", none)
        .member("a\"", vec![1, 2])
        .finish();
    assert_eq!(line, br#"{"t":"ev","off":null,"a\"":[1,2]}"#);
    assert_eq!(ObjectWriter::new().finish(), b"{}");
    let owned = {
        let text = String::from(r#"{"a":["x","\n",1,null,true]}"#);
        json::from_str(&text).unwrap().into_owned()
    };
    assert_eq!(to_string(&owned), r#"{"a":["x","\n",1,null,true]}"#);
}
