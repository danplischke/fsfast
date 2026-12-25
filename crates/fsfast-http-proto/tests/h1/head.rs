//! The response head: status line and field lines (C3, C4, C5, C11, C13).

use bytes::BytesMut;
use fsfast_http_proto::h1::{BodyKind, DecodeError, ResponseParser, limits};
use fsfast_http_proto::{Method, Version};

use super::{End, every_split, get, show};

const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

fn refused(wire: &[u8]) -> DecodeError {
    let out = every_split(&Method::GET, wire);
    assert_eq!(out.head, None, "a head of {}", show(wire));
    out.refused()
}

// plan: C3
// spec: RFC9112:4:2 RFC9112:4:4 RFC9112:4:6 RFC9112:2.1:1 RFC9112:2.1:2 RFC9112:2.3:3 RFC9112:2.3:4 RFC9112:2.1:3 RFC9112:2.3:2 RFC9110:6.2:3 RFC9110:6.2:2
// RFC 9112, 4 "Status Line": status-line = HTTP-version SP status-code SP
// [ reason-phrase ], with 3DIGIT for the status code; HTTP-name = %s"HTTP".
#[test]
fn c3_a_status_line_is_a_version_a_space_and_three_digits() {
    let out = every_split(&Method::GET, OK.as_bytes());
    assert_eq!(
        out.head,
        Some((200, Version::HTTP_11, BodyKind::Length(2), true))
    );
    assert_eq!(out.body, b"ok");
    assert_eq!(out.end, End::Complete);
    for (line, status) in [
        ("HTTP/1.1 100", 0_u16),
        ("HTTP/1.1 200 ", 200),
        ("HTTP/1.1 404 Not Found", 404),
        ("HTTP/1.1 599 x", 599),
        ("HTTP/1.1 600 x", 600),
        ("HTTP/1.1 999 x", 999),
    ] {
        let wire = format!("{line}\r\nContent-Length: 0\r\n\r\n");
        let out = every_split(&Method::GET, wire.as_bytes());
        match status {
            // An interim response: the final one is still to come.
            0 => assert_eq!(out.head, None),
            _ => assert_eq!(out.status(), status, "{line}"),
        }
    }
    for (line, error) in [
        ("HTTP/1.1 2000 OK", DecodeError::StatusCode),
        ("HTTP/1.1 20 OK", DecodeError::StatusCode),
        ("HTTP/1.1 2x0 OK", DecodeError::StatusCode),
        ("HTTP/1.1 099 OK", DecodeError::StatusCode),
        ("HTTP/1.1 000 OK", DecodeError::StatusCode),
        ("HTTP/1.1 +20 OK", DecodeError::StatusCode),
        ("HTTP/1.1 ", DecodeError::StatusCode),
        ("HTTP/1.1", DecodeError::StatusLine),
        ("HTTP/1.1200 OK", DecodeError::StatusLine),
        ("HTTP/1 200 OK", DecodeError::StatusLine),
        ("HTTP/x.1 200 OK", DecodeError::StatusLine),
        ("http/1.1 200 OK", DecodeError::StatusLine),
        ("Http/1.1 200 OK", DecodeError::StatusLine),
        ("ICY 200 OK", DecodeError::StatusLine),
        ("GET / HTTP/1.1", DecodeError::StatusLine),
        ("<html>", DecodeError::StatusLine),
        ("200 OK", DecodeError::StatusLine),
    ] {
        let wire = format!("{line}\r\n\r\n");
        assert_eq!(refused(wire.as_bytes()), error, "{line}");
    }
    // A body without a status line is refused before a line end comes.
    assert_eq!(refused(b"<!DOCTYPE html>"), DecodeError::StatusLine);
    assert_eq!(refused(b"HTTQ"), DecodeError::StatusLine);
}

// plan: C3
// spec: RFC9110:2.5:1
// RFC 9110, 2.5 "Protocol Version": two decimal digits separated by a period.
#[test]
fn c3_a_version_is_two_digits_and_a_period() {
    for line in [
        "HTTP/11.1 200 OK",
        "HTTP/1.10 200 OK",
        "HTTP/1,1 200 OK",
        "HTTP/.1 200 OK",
        "HTTP/1. 200 OK",
    ] {
        let wire = format!("{line}\r\n\r\n");
        assert_eq!(refused(wire.as_bytes()), DecodeError::StatusLine, "{line}");
    }
}

// plan: C3
// spec: none
// RFC 9110, 6.2 says to process a higher minor version as the highest one
// known. Today's client refuses it (tests/baseline/interpretation.rs), and
// decision O16 line 5 keeps that: a deviation.
#[test]
fn c3_versions_other_than_1_0_and_1_1_are_refused() {
    for line in [
        "HTTP/1.2 200 OK",
        "HTTP/1.9 200 OK",
        "HTTP/2.0 200 OK",
        "HTTP/0.9 200 OK",
        "HTTP/3.0 200 OK",
    ] {
        let wire = format!("{line}\r\n\r\n");
        assert_eq!(refused(wire.as_bytes()), DecodeError::Version, "{line}");
    }
    let out = get(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(out.head.unwrap().1, Version::HTTP_10);
}

// plan: C3
// spec: RFC9112:4:1 RFC9112:4:7 RFC9112:4:8
// RFC 9112, 4: reason-phrase = 1*( HTAB / SP / VCHAR / obs-text ), optional,
// and a client ignores it. All 256 octets.
#[test]
fn c3_the_reason_phrase_is_checked_and_ignored() {
    let plain = get(b"HTTP/1.1 200 \r\nContent-Length: 0\r\n\r\n");
    assert_eq!(plain.status(), 200);
    for b in 0..=255_u8 {
        if b == b'\n' {
            continue;
        }
        let wire = [
            b"HTTP/1.1 200 a".as_slice(),
            &[b],
            b"z\r\nContent-Length: 0\r\n\r\n",
        ]
        .concat();
        let out = get(&wire);
        if b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0x80 {
            assert_eq!(out, plain, "{b:#x}");
        } else if b == b'\r' {
            assert_eq!(out.refused(), DecodeError::BareCr);
        } else {
            assert_eq!(out.refused(), DecodeError::StatusLine, "{b:#x}");
        }
    }
}

// plan: C3
// spec: RFC9112:4:3
// RFC 9112, 4: a recipient MAY parse the status line on whitespace
// boundaries. Not taken.
#[test]
fn c3_other_white_space_in_the_status_line_is_refused() {
    for line in [
        " HTTP/1.1 200 OK",
        "\tHTTP/1.1 200 OK",
        "HTTP/1.1  200 OK",
        "HTTP/1.1\t200 OK",
        "HTTP/1.1\x0b200 OK",
        "HTTP/1.1\x0c200 OK",
        "HTTP/1.1 200\tOK",
    ] {
        let wire = format!("{line}\r\n\r\n");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert!(
            matches!(out.end, End::Refused(_)),
            "{}: {out:?}",
            show(wire.as_bytes())
        );
    }
}

fn head_of(fields: &str) -> super::Outcome {
    let wire = format!("HTTP/1.1 200 OK\r\n{fields}\r\n");
    every_split(&Method::HEAD, wire.as_bytes())
}

// plan: C4
// spec: RFC9112:5:1 RFC9112:5:2 RFC9112:5.1:6 RFC9110:5.5:5 RFC9110:5.6.3:10 RFC9110:5.5:2 RFC9110:5.5:6
// RFC 9112, 5: field-line = field-name ":" OWS field-value OWS. The value
// does not include the whitespace around it; OWS is SP and HTAB.
#[test]
fn c4_a_field_line_is_a_name_a_colon_and_a_value() {
    let out = head_of(
        "A:1\r\nB:  2  \r\nC:\t \t3\t \r\nD:\r\nE:   \r\nF: a \t b\r\ng-G: x:y\r\n\
         a: 4\r\nX: \u{e9}\r\n",
    );
    assert_eq!(
        out.fields,
        [
            "a: 1",
            "a: 4",
            "b: 2",
            "c: 3",
            "d: ",
            "e: ",
            "f: a \t b",
            "g-g: x:y",
            "x: \u{e9}"
        ]
    );
    // Octets that are whitespace elsewhere are part of the value, or refused.
    let wire = b"HTTP/1.1 200 OK\r\nA: \xa0x\xa0\r\n\r\n";
    assert_eq!(get(wire).fields, ["a: \u{fffd}x\u{fffd}"]);
    for b in [0x0b_u8, 0x0c] {
        let wire = [b"HTTP/1.1 200 OK\r\nA: ".as_slice(), &[b], b"x\r\n\r\n"].concat();
        assert_eq!(refused(&wire), DecodeError::FieldValue);
    }
    // The framing fields are found whatever the case of their names.
    for name in ["content-length", "Content-Length", "CONTENT-LENGTH"] {
        let wire = format!("HTTP/1.1 200 OK\r\n{name}: 2\r\n\r\nok");
        assert_eq!(get(wire.as_bytes()).kind(), BodyKind::Length(2), "{name}");
    }
}

// plan: C4
// spec: RFC9112:2.2:5 RFC9112:C.3:1 RFC9110:5.5:9
// RFC 9112, 2.2: a bare CR makes the element invalid; it is not read as SP.
#[test]
fn c4_a_bare_cr_is_refused_everywhere_in_the_head() {
    for wire in [
        "HTTP/1.1 200 OK\r\r\n\r\n",
        "HTTP/1.1 200 O\rK\r\n\r\n",
        "HTTP/1.1 200 OK\r\nX: a\rb\r\n\r\n",
        "HTTP/1.1 200 OK\r\nX: a\r\r\n\r\n",
        "HTTP/1.1 200 OK\r\nX\r: a\r\n\r\n",
        "HTTP/1.1 200 OK\r\nX: a\r\n b\rc\r\n\r\n",
        "HTTP/1.1 200 OK\r\n\rX: a\r\n\r\n",
        "HTTP/1.1 200 OK\r\n\r\r\n",
    ] {
        assert_eq!(
            refused(wire.as_bytes()),
            DecodeError::BareCr,
            "{}",
            show(wire.as_bytes())
        );
    }
}

// plan: C4
// spec: RFC9112:2.2:3
// RFC 9112, 2.2: a single LF MAY end a line of the head. Taken, as today.
#[test]
fn c4_a_head_line_may_end_in_a_bare_lf() {
    for wire in [
        "HTTP/1.1 200 OK\nContent-Length: 2\n\nok",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\n\r\nok",
        "HTTP/1.1 200 OK\nContent-Length: 2\r\n\nok",
    ] {
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(out.fields, ["content-length: 2"]);
        assert_eq!(out.body, b"ok");
        assert_eq!(out.end, End::Complete);
    }
}

// plan: C4
// spec: RFC9112:5.1:2
// RFC 9112, 5.1: no whitespace between field name and colon (O16 line 1).
#[test]
fn c4_white_space_before_the_colon_is_refused() {
    for line in [
        "Content-Length : 2",
        "Content-Length\t: 2",
        "X : y",
        "X  \t : y",
    ] {
        let wire = format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\nok");
        assert_eq!(
            refused(wire.as_bytes()),
            DecodeError::WhitespaceBeforeColon,
            "{line}"
        );
    }
}

// plan: C4
// spec: RFC9112:5:2 RFC9110:2.1:2 RFC9112:1.2:2 RFC9110:5.5:10 RFC9110:5.5:9
// A line without a colon, without a name, or with another octet in the name
// or a control octet in the value. All 256 octets in each place.
#[test]
fn c4_names_are_tokens_and_values_hold_no_controls() {
    let refused_line =
        |line: &str| refused(format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\n").as_bytes());
    assert_eq!(refused_line("no colon"), DecodeError::FieldLine);
    assert_eq!(refused_line(": 1"), DecodeError::FieldName);
    assert_eq!(refused_line("a b: 1"), DecodeError::FieldName);
    assert_eq!(refused_line("(a): 1"), DecodeError::FieldName);
    let tchar = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    for b in 0..=255_u8 {
        if b == b'\n' || b == b'\r' {
            continue;
        }
        let name = [b"HTTP/1.1 200 OK\r\na".as_slice(), &[b], b"b: 1\r\n\r\n"].concat();
        let out = get(&name);
        // A colon ends the name early; the rest is the value.
        assert_eq!(out.head.is_some(), tchar(b) || b == b':', "name {b:#x}");
        let value = [b"HTTP/1.1 200 OK\r\nx: a".as_slice(), &[b], b"b\r\n\r\n"].concat();
        let ok = b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0x80;
        assert_eq!(get(&value).head.is_some(), ok, "value {b:#x}");
    }
}

// plan: C4
// spec: RFC9112:2.2:10
// RFC 9112, 2.2: whitespace between the status line and the first field. The
// message is refused; the line is not consumed and ignored.
#[test]
fn c4_white_space_before_the_first_field_is_refused() {
    for start in [" ", "\t"] {
        for line in ["Content-Length: 2", "", "x"] {
            let wire = format!("HTTP/1.1 200 OK\r\n{start}{line}\r\nContent-Length: 2\r\n\r\nok");
            assert_eq!(
                refused(wire.as_bytes()),
                DecodeError::LeadingWhitespace,
                "{}",
                show(wire.as_bytes())
            );
        }
    }
}

// plan: C4
// spec: RFC9112:5.2:1 RFC9112:5.2:5
// RFC 9112, 5.2: obs-fold = OWS CRLF RWS, which a user agent replaces by SP
// before it interprets the value.
#[test]
fn c4_a_folded_line_continues_the_value() {
    let out = head_of("A: one \r\n  two\r\n\tthree \t\r\nB: 2\r\n");
    assert_eq!(out.fields, ["a: one two three", "b: 2"]);
    assert_eq!(head_of("A:\r\n x\r\n").fields, ["a: x"]);
    assert_eq!(head_of("A: x\r\n \r\n").fields, ["a: x"]);
    assert_eq!(head_of("A: x\r\n \r\n y\r\n").fields, ["a: x y"]);
    assert_eq!(head_of("A: x\n y\n").fields, ["a: x y"]);
    // Interpreted after unfolding: the folded value is the length or coding.
    let out = every_split(
        &Method::GET,
        b"HTTP/1.1 200 OK\r\nContent-Length:\r\n 2\r\n\r\nok",
    );
    assert_eq!(
        (out.kind(), out.body.as_slice()),
        (BodyKind::Length(2), &b"ok"[..])
    );
    assert_eq!(
        refused(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n 3\r\n\r\nok"),
        DecodeError::ContentLength
    );
    let out = get(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip,\r\n chunked\r\n\r\n0\r\n\r\n");
    assert_eq!(out.kind(), BodyKind::Chunked);
    assert_eq!(
        refused(b"HTTP/1.1 200 OK\r\nA: 1\r\n \x01\r\n\r\n"),
        DecodeError::FieldValue
    );
}

// plan: C4
// spec: RFC9110:2.3:1
// Differential with httparse, the parser inside today's client: on generated
// heads we agree, except that we are stricter or lenient where listed.
#[test]
fn c4_the_head_agrees_with_httparse() {
    const PIECES: &[&[u8]] = &[
        b"HTTP/1.1 200 OK",
        b"HTTP/1.0 404 ",
        b"HTTP/1.1 999",
        b"\r\n",
        b"\n",
        b"\r",
        b" ",
        b"\t",
        b":",
        b"A",
        b"Content-Length",
        b"2",
        b"x",
        b"\x00",
        b"\x7f",
        b"\xff",
        b"(",
    ];
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % (n as u64)).unwrap()
    };
    let mut both = 0;
    for _ in 0..200_000 {
        let mut wire = PIECES[next(3)].to_vec();
        wire.extend_from_slice(PIECES[3 + next(2)]);
        for _ in 0..next(3) {
            for _ in 0..1 + next(2) {
                wire.extend_from_slice(PIECES[9 + next(4)]);
            }
            wire.extend_from_slice(PIECES[8]);
            for _ in 0..next(3) {
                wire.extend_from_slice(PIECES[6 + next(PIECES.len() - 6)]);
            }
            wire.extend_from_slice(PIECES[3 + next(2)]);
        }
        // One octet changed, sometimes.
        if next(2) == 0 {
            let at = next(wire.len());
            wire[at] = PIECES[next(PIECES.len())][0];
        }
        wire.extend_from_slice(b"\r\n");
        both += usize::from(same_as_httparse(&wire));
        // The same head cut off.
        same_as_httparse(&wire[..next(wire.len())]);
    }
    assert!(both > 10_000, "too few accepted heads: {both}");
}

/// Compare on one head; true if both accepted it.
fn same_as_httparse(wire: &[u8]) -> bool {
    let mut headers = [httparse::EMPTY_HEADER; 100];
    let mut theirs = httparse::Response::new(&mut headers);
    let oracle = theirs.parse(wire);
    let mut buf = BytesMut::from(wire);
    let ours = ResponseParser::new(&Method::HEAD).parse(&mut buf);
    match (ours, oracle) {
        (Ok(Some(ours)), Ok(httparse::Status::Complete(n))) => {
            assert_eq!(buf.len(), wire.len() - n, "head length of {}", show(wire));
            assert_eq!(Some(ours.status.as_u16()), theirs.code, "{}", show(wire));
            let mut a: Vec<(String, Vec<u8>)> = ours
                .headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec()))
                .collect();
            // We drop the Content-Length that Transfer-Encoding overrides.
            let coded = theirs
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"));
            let mut b: Vec<(String, Vec<u8>)> = theirs
                .headers
                .iter()
                .filter(|h| !(coded && h.name.eq_ignore_ascii_case("content-length")))
                .map(|h| (h.name.to_ascii_lowercase(), h.value.to_vec()))
                .collect();
            a.sort();
            b.sort();
            assert_eq!(a, b, "fields of {}", show(wire));
            true
        }
        // Stricter than httparse: the allow-list.
        (Err(e), Ok(httparse::Status::Complete(_))) => {
            // httparse reads "HTTP/1.1 200 OK\r\r\n" and empty lines that
            // are a bare CR.
            assert_eq!(e, DecodeError::BareCr, "we alone refuse {}", show(wire));
            false
        }
        // More lenient: a folded line, which httparse refuses by default
        // (RFC 9112, 5.2 wants it unfolded).
        (Ok(Some(_)), Err(e)) => {
            let folded = wire
                .windows(2)
                .any(|w| w[0] == b'\n' && (w[1] == b' ' || w[1] == b'\t'));
            assert!(folded, "they alone refuse {}: {e}", show(wire));
            false
        }
        // Neither may see a whole head where the other waits for more.
        (Ok(Some(_)), Ok(httparse::Status::Partial)) => {
            panic!("we end the head early: {}", show(wire))
        }
        (Ok(None), Ok(httparse::Status::Complete(_))) => {
            // We read past an interim response and wait for the next one.
            let interim = theirs.code.is_some_and(|c| c != 101 && c < 200);
            assert!(interim, "we miss the end of the head: {}", show(wire));
            false
        }
        // Both refuse, both wait, or one refuses what is not yet complete.
        (Err(_), Err(_) | Ok(httparse::Status::Partial))
        | (Ok(None), Err(_) | Ok(httparse::Status::Partial)) => false,
    }
}

// plan: C5
// spec: none
// Plan C5: the same result for every split of the input, over the heads of
// C3 and C4 and the responses of today's baseline tests.
#[test]
fn c5_every_split_gives_the_same_result() {
    for wire in [
        OK,
        "\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        "HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nA: 1\r\n 2\r\nTransfer-Encoding: chunked\r\n\r\n2;x=\"y\"\r\nok\r\n0\r\nT: 1\r\n\r\nrest",
        "HTTP/1.1 200 OK\r\nContent-Length: 2, 3\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nto the end",
    ] {
        every_split(&Method::GET, wire.as_bytes());
    }
}

// plan: C5
// spec: RFC9112:2.2:1 RFC9112:2.2:2
// RFC 9112, 2.2: the message is octets; values that are no UTF-8 do not
// disturb the splitting into lines, and are handed on as they are.
#[test]
fn c5_octets_are_not_decoded_as_text() {
    let wire = b"HTTP/1.1 200 \xc3\r\nA: \xe2\x82\r\nB: \xf0\r\nContent-Length: 0\r\n\r\n";
    let out = every_split(&Method::GET, wire);
    assert_eq!(out.end, End::Complete);
    let mut buf = BytesMut::from(&wire[..]);
    let r = ResponseParser::new(&Method::GET)
        .parse(&mut buf)
        .unwrap()
        .unwrap();
    assert_eq!(r.headers.get("a").unwrap().as_bytes(), b"\xe2\x82");
    assert_eq!(r.headers.get("b").unwrap().as_bytes(), b"\xf0");
}

// plan: C5
// spec: none
// Plan 7.5: the head is split off the read buffer and its values are not
// copied, also when a long head arrives octet by octet. That it is searched
// once is checked by count in the crate's own test (h1/head.rs).
#[test]
fn c5_values_share_the_read_buffer() {
    let value = "v".repeat(limits::MAX_HEAD - 100);
    let wire = format!("HTTP/1.1 200 OK\r\nx: {value}\r\n\r\nrest");
    let octets: Vec<&[u8]> = wire.as_bytes().chunks(1).collect();
    let mut buf = BytesMut::with_capacity(wire.len());
    let mut parser = ResponseParser::new(&Method::GET);
    let start = buf.as_ptr() as usize;
    let mut response = None;
    for piece in octets {
        buf.extend_from_slice(piece);
        if let Some(r) = parser.parse(&mut buf).unwrap() {
            response = Some(r);
            break;
        }
    }
    let x = response.unwrap().headers.get("x").unwrap().to_shared();
    assert_eq!(x.len(), value.len());
    assert_eq!(x.as_ptr() as usize, start + "HTTP/1.1 200 OK\r\nx: ".len());
}

fn interim(n: usize) -> String {
    "HTTP/1.1 103 Early Hints\r\nLink: x\r\nContent-Length: 9\r\nTransfer-Encoding: chunked\r\n\r\n"
        .repeat(n)
}

// plan: C11
// spec: RFC9110:15:7
// spec: RFC9112:9.2:2 RFC9110:15.2:2 RFC9110:15.2:3 RFC9110:15.2:4 RFC9110:15.2.1:2 RFC9110:6.4.1:3 RFC9112:6.3:2 RFC9112:6.3:3 RFC9110:8.6:11 RFC9112:4:5
// RFC 9110, 15.2: interim responses, expected or not, end with their header
// section; a client parses one or more of them before the final response.
#[test]
fn c11_interim_responses_are_skipped() {
    for first in ["100 Continue", "102 Processing", "103", "199 x"] {
        let wire = format!("HTTP/1.1 {first}\r\nContent-Length: 2\r\n\r\n{OK}");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(
            (out.status(), out.body.as_slice()),
            (200, &b"ok"[..]),
            "{first}"
        );
        assert_eq!(out.fields, ["content-length: 2"]);
    }
    let out = get(format!("{}{OK}", interim(3)).as_bytes());
    assert_eq!((out.status(), out.end), (200, End::Complete));
}

// plan: C11
// plan: D1
// spec: none
// Plan 7.8: 1,000 interim responses, which today's client is recorded to
// skip (O16 line 11), and one more is too many.
#[test]
fn c11_at_most_1000_interim_responses() {
    assert_eq!(limits::MAX_INTERIM, 1000);
    let out = get(format!("{}{OK}", interim(1000)).as_bytes());
    assert_eq!(out.status(), 200);
    let e = get(format!("{}{OK}", interim(1001)).as_bytes()).refused();
    assert_eq!(
        e.to_string(),
        "more than 1000 interim (1xx) responses (limit)"
    );
}

// plan: C11
// spec: none
// Decision O16 line 10 keeps today's behaviour for a 101 that we did not ask
// for: it is returned as it is, without a body, and the connection is not
// used again (tests/baseline/interpretation.rs).
#[test]
fn c11_a_101_is_returned_and_retires_the_connection() {
    let out = every_split(
        &Method::GET,
        b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: x\r\n\r\nmore",
    );
    assert_eq!(out.status(), 101);
    assert!(!out.persistent());
    assert_eq!((out.body.as_slice(), out.end), (&b""[..], End::Complete));
    assert_eq!(out.rest, b"more");
}

// plan: C11
// spec: none
// RFC 9112, 9.6: a client that receives "close", also with an interim
// response, does not use the connection again.
#[test]
fn c11_close_on_an_interim_response_retires_the_connection() {
    let wire = format!("HTTP/1.1 100 Continue\r\nConnection: close\r\n\r\n{OK}");
    let out = get(wire.as_bytes());
    assert_eq!(out.status(), 200);
    assert!(!out.persistent());
}

// plan: C12
// spec: none
// Plan C12, the codec's part: what the driver needs to decide on O16 line 8,
// the version of a response and whether its connection stays open.
#[test]
fn c12_an_http_1_0_response_says_whether_its_connection_stays() {
    for (fields, body, persistent) in [
        ("Content-Length: 0\r\n", "", false),
        ("Content-Length: 0\r\nConnection: keep-alive\r\n", "", true),
        ("Content-Length: 0\r\nConnection: Keep-Alive\r\n", "", true),
        (
            "Content-Length: 0\r\nConnection: keep-alive, close\r\n",
            "",
            false,
        ),
        ("Connection: keep-alive\r\n", "x", false),
    ] {
        let wire = format!("HTTP/1.0 200 OK\r\n{fields}\r\n{body}");
        let out = every_split(&Method::GET, wire.as_bytes());
        assert_eq!(out.head.unwrap().1, Version::HTTP_10);
        assert_eq!(out.persistent(), persistent, "{fields}");
    }
}

// plan: C13
// spec: RFC9110:7.8:10
// spec: RFC9110:7.6.1:8
// Plan C13: a 426 and an Upgrade field are a status and a field like any
// other; nothing is upgraded and the connection stays.
#[test]
fn c13_426_is_an_ordinary_response() {
    let out = every_split(
        &Method::GET,
        b"HTTP/1.1 426 Upgrade Required\r\nUpgrade: HTTP/3.0\r\nContent-Length: 2\r\n\r\nno",
    );
    assert_eq!(out.status(), 426);
    assert_eq!(out.fields, ["upgrade: HTTP/3.0", "content-length: 2"]);
    assert_eq!((out.body.as_slice(), out.end), (&b"no"[..], End::Complete));
    assert!(out.persistent());
}

// plan: C3
// spec: RFC9112:9.6:1 RFC9110:7.6.1:1 RFC9110:7.6.1:2 RFC9110:5.6.1.2:1 RFC9110:5.6.1.2:3 RFC9110:5.6.1.2:4 RFC9110:5.6.1.2:6
// RFC 9112, 9.6: "close" among the comma-separated options of any Connection
// line, in any case.
#[test]
fn c3_connection_close_ends_persistence() {
    for (fields, persistent) in [
        ("", true),
        ("Connection: close\r\n", false),
        ("Connection: Close\r\n", false),
        ("connection: keep-alive, CLOSE\r\n", false),
        ("Connection: keep-alive\r\nConnection: ,close ,\r\n", false),
        ("Connection: closed, xclose\r\n", true),
        ("Connection: upgrade\r\n", true),
        // The example list of RFC 9110, 5.6.1.2, with "close" in it.
        ("Connection: foo , ,close,charlie\r\n", false),
        ("Connection: foo ,close,\r\n", false),
    ] {
        let wire = format!("HTTP/1.1 200 OK\r\n{fields}Content-Length: 0\r\n\r\n");
        assert_eq!(get(wire.as_bytes()).persistent(), persistent, "{fields}");
    }
}

// plan: C3
// spec: none
// Today's parser (httparse) skips empty lines before a status line, and RFC
// 9112 9.2 lets a client disregard them. They count against the head limit.
#[test]
fn c3_empty_lines_before_the_status_line_are_skipped() {
    let out = every_split(&Method::GET, format!("\r\n\n\r\n{OK}").as_bytes());
    assert_eq!((out.status(), out.end), (200, End::Complete));
    let wire = "\n".repeat(limits::MAX_HEAD + 1);
    let e = get(wire.as_bytes()).refused();
    assert_eq!(e.to_string(), "response head above 417792 octets (limit)");
}

// plan: C10
// spec: RFC9112:8:3
// RFC 9112, 8: a head cut off before its empty line is no response.
#[test]
fn c10_a_head_that_is_cut_off_is_no_response() {
    let head = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    for n in 0..head.len() {
        let mut buf = BytesMut::from(&head[..n]);
        let mut parser = ResponseParser::new(&Method::GET);
        assert!(matches!(parser.parse(&mut buf), Ok(None)), "{n}");
        assert_eq!(parser.eof(), DecodeError::Incomplete);
        buf.extend_from_slice(&head[n..]);
        assert_eq!(
            parser.parse(&mut buf).map(|r| r.is_some()),
            Err(DecodeError::Incomplete),
            "an error is final"
        );
    }
}

// plan: C5
// spec: none
// RFC 9112, 6.3: data after a complete response is never another response. A
// parser that has read its response reads nothing more.
#[test]
fn c5_a_parser_reads_one_response() {
    let mut buf = BytesMut::from(OK);
    let mut parser = ResponseParser::new(&Method::GET);
    assert!(parser.parse(&mut buf).unwrap().is_some());
    buf.clear();
    buf.extend_from_slice(OK.as_bytes());
    for _ in 0..2 {
        assert_eq!(
            parser.parse(&mut buf).err(),
            Some(DecodeError::HeadAlreadyRead)
        );
    }
    assert_eq!(parser.eof(), DecodeError::HeadAlreadyRead);
    assert_eq!(buf, OK.as_bytes());
}

// spec: RFC9110:3.9:1
// RFC 9110, 3.9 "Example Message Exchange": the request, as we write it with
// its fields, and the response, read from the text of the specification.
#[test]
fn the_example_exchange_of_rfc_9110() {
    let text = include_str!("../../../../specs/text/RFC9110.txt");
    let (_, example) = text.split_once("\n   Client request:\n\n").unwrap();
    let (example, _) = example.split_once("\n4.  Identifiers").unwrap();
    let (asked, answer) = example.split_once("\n\n   Server response:\n\n").unwrap();
    let lines = |s: &str| -> Vec<String> { s.lines().map(|l| l.trim().to_owned()).collect() };

    let mut headers = fsfast_http_proto::header::HeaderMap::new();
    let asked = lines(asked);
    for line in &asked[1..] {
        let (name, value) = line.split_once(": ").unwrap();
        if name != "Host" {
            let name = fsfast_http_proto::header::HeaderName::from_bytes(name.as_bytes()).unwrap();
            headers.append(name, value.parse().unwrap());
        }
    }
    let mut sent = Vec::new();
    let head = fsfast_http_proto::h1::RequestHead {
        method: &Method::GET,
        target: fsfast_http_proto::h1::Target::Origin("/hello.txt"),
        host: "www.example.com",
        headers: &headers,
        body: fsfast_http_proto::h1::RequestBody::Empty,
    };
    fsfast_http_proto::h1::encode_request_head(&head, &mut sent).unwrap();
    // Names have no case and `Host` comes first; the rest is the example.
    let mut sent = lines(std::str::from_utf8(&sent).unwrap());
    assert_eq!(sent.pop().as_deref(), Some(""));
    assert_eq!(sent.remove(0), asked[0]);
    let mut want = asked[1..].to_vec();
    for line in &mut want {
        let (name, value) = line.split_once(": ").unwrap();
        *line = format!("{}: {value}", name.to_ascii_lowercase());
    }
    sent.sort();
    want.sort();
    assert_eq!(sent, want);

    let mut answer = lines(answer);
    while answer.last().is_some_and(String::is_empty) {
        answer.pop();
    }
    // The content ends in a CRLF, which counts.
    let wire = answer.join("\r\n") + "\r\n";
    let out = every_split(&Method::GET, wire.as_bytes());
    assert_eq!((out.status(), out.end), (200, End::Complete));
    assert_eq!(out.kind(), BodyKind::Length(51));
    assert_eq!(out.fields.len(), 8);
    assert!(
        out.fields
            .contains(&"etag: \"34aa387-d-1568eb00\"".to_owned())
    );
    assert_eq!(
        out.body,
        b"Hello World! My content includes a trailing CRLF.\r\n"
    );
    assert!(out.rest.is_empty() && out.persistent());
}
