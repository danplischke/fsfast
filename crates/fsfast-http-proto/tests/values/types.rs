//! `StatusCode`, `Method` and `Version` against RFC 9110 and against the
//! `http` crate, whose types they replace
//! (docs/phases/http-client-plan.md, tests B5 and B6).

use super::generator::{Rng, tchars};
use fsfast_http_proto::{Method, StatusCode, Version};

// plan: B5
// spec: RFC9110:15:1 RFC9110:15:2
// RFC 9110, 15 "Status Codes": 100 to 599 are the valid codes, and the
// first digit is the class.
#[test]
fn b5_every_valid_code_has_the_class_of_its_first_digit() {
    for n in 100..=599_u16 {
        let s = StatusCode::from_u16(n).unwrap();
        assert_eq!(s.as_u16(), n);
        let class = [
            s.is_informational(),
            s.is_success(),
            s.is_redirection(),
            s.is_client_error(),
            s.is_server_error(),
        ];
        for (i, is) in class.into_iter().enumerate() {
            assert_eq!(is, i + 1 == usize::from(n / 100), "{n}");
        }
    }
}

// plan: B5
// spec: none
// The deviation of row RFC9110:15:5: "Values outside the range 100..599 are
// invalid", and we hold 600 to 999 all the same, without a class, because today's client reports such a
// response as an error with its status (plan O16, line 5;
// `tests/baseline/interpretation.rs` of the transport). Below 100 and
// above 999 nothing is held.
#[test]
fn b5_codes_agree_with_the_http_crate() {
    for n in 0..=u16::MAX {
        let (ours, theirs) = (StatusCode::from_u16(n), http::StatusCode::from_u16(n));
        assert_eq!(ours.is_ok(), (100..=999).contains(&n), "{n}");
        assert_eq!(ours.is_ok(), theirs.is_ok(), "{n}");
        let (Ok(ours), Ok(theirs)) = (ours, theirs) else {
            continue;
        };
        assert_eq!(ours.canonical_reason(), theirs.canonical_reason(), "{n}");
        assert_eq!(ours.to_string(), theirs.to_string());
        assert_eq!(format!("{ours:?}"), format!("{theirs:?}"));
        assert_eq!(ours.is_informational(), theirs.is_informational(), "{n}");
        assert_eq!(ours.is_success(), theirs.is_success(), "{n}");
        assert_eq!(ours.is_redirection(), theirs.is_redirection(), "{n}");
        assert_eq!(ours.is_client_error(), theirs.is_client_error(), "{n}");
        assert_eq!(ours.is_server_error(), theirs.is_server_error(), "{n}");
    }
    let ours = StatusCode::from_u16(1000).unwrap_err().to_string();
    assert_eq!(
        ours,
        http::StatusCode::from_u16(1000).unwrap_err().to_string()
    );
}

// plan: B5
// spec: RFC9110:15.1:1
// RFC 9110, 15.1 "Overview of Status Codes": the phrases "are only
// recommendations". Ours are those of the section headings of the text,
// except the three the `http` crate spells otherwise: they are in the
// error messages users see today.
#[test]
fn b5_reason_phrases_are_those_of_the_rfc() {
    let text = include_str!("../../../../specs/text/RFC9110.txt");
    let mut seen = std::collections::BTreeMap::new();
    for line in text.lines() {
        // "15.5.5.  404 Not Found", in the body (the contents are indented
        // and end in a page number).
        let Some(rest) = line.trim_start().strip_prefix("15.") else {
            continue;
        };
        let Some((_, title)) = rest.split_once(".  ") else {
            continue;
        };
        let Some((code, phrase)) = title.split_once(' ') else {
            continue;
        };
        if let Ok(code) = code.parse::<u16>()
            && !phrase.contains("..")
        {
            seen.insert(code, phrase.trim().to_owned());
        }
    }
    assert!(seen.len() >= 43, "{seen:?}");
    for (code, phrase) in seen {
        let ours = StatusCode::from_u16(code).unwrap().canonical_reason();
        let expected = match code {
            203 => Some("Non Authoritative Information"),
            413 => Some("Payload Too Large"),
            422 => Some("Unprocessable Entity"),
            // "306 (Unused)", and 418, a teapot by custom only.
            306 => None,
            418 => Some("I'm a teapot"),
            _ => Some(phrase.as_str()),
        };
        assert_eq!(ours, expected, "{code}");
    }
}

// plan: B6
// spec: RFC9110:9.1:1 RFC9110:9.1:2 RFC9110:9.1:3 RFC9110:9.1:8
// RFC 9110, 9.1 "Methods": a method is a token, compared with its case;
// Table 4 has eight, and others exist (PATCH, those of WebDAV).
#[test]
fn b6_methods_are_case_sensitive_tokens() {
    let known = [
        (Method::GET, "GET"),
        (Method::HEAD, "HEAD"),
        (Method::POST, "POST"),
        (Method::PUT, "PUT"),
        (Method::DELETE, "DELETE"),
        (Method::CONNECT, "CONNECT"),
        (Method::OPTIONS, "OPTIONS"),
        (Method::TRACE, "TRACE"),
        (Method::PATCH, "PATCH"),
    ];
    for (m, text) in &known {
        assert_eq!(m.as_str(), *text);
        assert_eq!(m.to_string(), *text);
        assert_eq!(&Method::from_bytes(text.as_bytes()).unwrap(), m);
        let lower = text.to_ascii_lowercase();
        let other = Method::from_bytes(lower.as_bytes()).unwrap();
        assert_ne!(&other, m, "{text} is not folded");
        assert_eq!(other.as_str(), lower);
    }
    for (i, (a, _)) in known.iter().enumerate() {
        for (j, (b, _)) in known.iter().enumerate() {
            assert_eq!(a == b, i == j);
        }
    }
    for other in ["PROPFIND", "MKCOL", "M-SEARCH", "x"] {
        assert_eq!(Method::from_bytes(other.as_bytes()).unwrap(), other);
    }
    let allowed = tchars();
    for b in 0..=255_u8 {
        for m in [vec![b], vec![b'G', b, b'T'], vec![b, b'G'], vec![b'G', b]] {
            let ok = allowed.contains(&b);
            assert_eq!(Method::from_bytes(&m).is_ok(), ok, "{m:x?}");
        }
    }
    assert!(Method::from_bytes(b"").is_err());
}

// plan: B6
// spec: none
// The `http` crate as the oracle, on generated methods.
#[test]
fn b6_methods_agree_with_the_http_crate() {
    let good = tchars();
    let any: Vec<u8> = (0..=255).collect();
    let mut accepted = 0;
    for seed in 0..4000 {
        let mut rng = Rng::new(seed);
        // The http crate keeps up to 15 octets inline.
        let len = 1 + rng.below(20);
        let mut m = rng.octets(&good, len);
        if rng.below(2) == 0 {
            let at = rng.below(m.len());
            m[at] = rng.octets(&any, 1)[0];
        }
        let ours = Method::from_bytes(&m).map(|m| m.as_str().to_owned());
        let theirs = http::Method::from_bytes(&m).map(|m| m.as_str().to_owned());
        accepted += usize::from(ours.is_ok());
        assert_eq!(ours.ok(), theirs.ok(), "seed {seed}: {m:x?}");
    }
    assert!((1000..3900).contains(&accepted), "{accepted} accepted");
    let ours = Method::from_bytes(b"G T").unwrap_err().to_string();
    assert_eq!(
        ours,
        http::Method::from_bytes(b"G T").unwrap_err().to_string()
    );
}

// plan: B6
// spec: RFC9110:2.5:4
// RFC 9110, 2.5 "Protocol Version": where a major version has no minor
// versions, the minor version is 0.
#[test]
fn b6_versions_print_as_before() {
    assert_eq!(Version::HTTP_2.to_string(), "HTTP/2.0");
    for (ours, theirs) in [
        (Version::HTTP_09, http::Version::HTTP_09),
        (Version::HTTP_10, http::Version::HTTP_10),
        (Version::HTTP_11, http::Version::HTTP_11),
        (Version::HTTP_2, http::Version::HTTP_2),
        (Version::HTTP_3, http::Version::HTTP_3),
    ] {
        assert_eq!(format!("{ours:?}"), format!("{theirs:?}"));
        assert_eq!(ours.to_string(), format!("{theirs:?}"));
    }
    assert!(Version::HTTP_10 < Version::HTTP_11 && Version::HTTP_11 < Version::HTTP_2);
}

/// The first cells of the table after `heading`, up to `end`.
fn table<'a>(heading: &str, end: &str) -> Vec<(&'a str, &'a str)> {
    let text = include_str!("../../../../specs/text/RFC9110.txt");
    let (_, section) = text.rsplit_once(heading).unwrap();
    let (section, _) = section.split_once(end).unwrap();
    section
        .lines()
        .filter_map(|l| {
            let mut cells = l.trim().strip_prefix('|')?.split('|').map(str::trim);
            Some((cells.next()?, cells.next()?))
        })
        .collect()
}

// spec: RFC9110:18.3:1 RFC9110:18.4:1
// RFC 9110, 18.3 and 18.4, the tables of the two registrations: each code is
// a status with the phrase of the table (but for three spelt as before, see
// above, and the two without a use), and each field name is a name, whatever
// its case.
#[test]
fn the_registrations_of_rfc_9110_are_known() {
    let mut codes = 0;
    for (code, phrase) in table("\n18.3.  Status", "\n18.4.  Field") {
        let Ok(n) = code.parse::<u16>() else { continue };
        codes += 1;
        let known = StatusCode::from_u16(n).unwrap().canonical_reason();
        if ![203, 306, 413, 418, 422].contains(&n) {
            assert_eq!(known, Some(phrase), "{n}");
        }
    }
    assert_eq!(codes, 46);
    let mut names = 0;
    for (name, status) in table("\n18.4.  Field", "\n18.5.  Auth") {
        if !["permanent", "deprecated", "obsoleted"].contains(&status) {
            continue;
        }
        names += 1;
        // "*" is reserved, and a token all the same.
        let name = name.split(' ').next().unwrap();
        let ours = fsfast_http_proto::header::HeaderName::from_bytes(name.as_bytes()).unwrap();
        assert_eq!(ours.as_str(), name.to_ascii_lowercase());
    }
    assert!(names > 40, "{names}");
}
