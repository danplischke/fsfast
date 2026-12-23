//! The HTTP/1.1 codec of `fsfast-http-proto`, fed by a hostile server: the
//! response head against `httparse`, the body decoder against a second chunk
//! decoder.

use bytes::BytesMut;
use fsfast_http_proto::h1::{
    BodyDecoder, BodyKind, DecodeError, Decoded, ResponseHead, ResponseParser, limits,
};
use fsfast_http_proto::{Method, Version};

use crate::alloc::{Budget, check};

#[path = "../../../crates/fsfast-http-proto/tests/h1/reference.rs"]
mod reference;

/// The head limit allows a few hundred KiB whatever the input length is.
const BUDGET: Budget = Budget {
    base: 4 << 20,
    per_byte: 128,
};

/// `data` in pieces of 1 to 64 octets chosen by `seed`.
fn pieces(data: &[u8], seed: u16) -> impl Iterator<Item = &[u8]> {
    let mut state = u32::from(seed) | 1 << 16;
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let n = (1 + state as usize % (1 + usize::from(seed % 64))).min(rest.len());
        let (piece, tail) = rest.split_at(n);
        rest = tail;
        Some(piece)
    })
}

/// What a body decoder made of a stream: the content, and the octets left
/// over after the end, `None` if there was no end, or the refusal.
#[derive(Debug, PartialEq)]
struct Body {
    content: Vec<u8>,
    rest: Result<Option<Vec<u8>>, DecodeError>,
}

/// Run a body decoder over `buf` as far as it goes; true at the end.
fn drain(
    decoder: &mut BodyDecoder,
    buf: &mut BytesMut,
    content: &mut Vec<u8>,
) -> Result<bool, DecodeError> {
    loop {
        match decoder.decode(buf) {
            Ok(Decoded::Data(d)) => content.extend_from_slice(&d),
            Ok(Decoded::More) => return Ok(false),
            Ok(Decoded::End) => return Ok(true),
            Err(e) => {
                assert_eq!(decoder.decode(buf), Err(e), "an error is final");
                return Err(e);
            }
        }
    }
}

/// Decode a body that arrives in `pieces`. Without an end, the connection is
/// then closed cleanly or not, which must settle it.
fn body<'a>(kind: BodyKind, mut pieces: impl Iterator<Item = &'a [u8]>) -> Body {
    let mut decoder = BodyDecoder::new(kind);
    let mut buf = BytesMut::new();
    let mut content = Vec::new();
    let mut fed = 0;
    let rest = loop {
        match drain(&mut decoder, &mut buf, &mut content) {
            Err(e) => break Err(e),
            Ok(true) => {
                let mut rest = buf.to_vec();
                for piece in pieces {
                    rest.extend_from_slice(piece);
                }
                break Ok(Some(rest));
            }
            Ok(false) => {}
        }
        let Some(piece) = pieces.next() else {
            decoder.eof(fed % 2 == 0);
            let end = drain(&mut decoder, &mut buf, &mut content);
            assert_ne!(end, Ok(false), "no more octets will come");
            break Ok(None);
        };
        fed += piece.len();
        buf.extend_from_slice(piece);
    };
    Body { content, rest }
}

type Head = Result<Option<(ResponseHead, usize)>, DecodeError>;

/// Parse a head that arrives in `pieces`: the head and the octets taken.
fn head<'a>(method: &Method, pieces: impl Iterator<Item = &'a [u8]>) -> Head {
    let mut parser = ResponseParser::new(method);
    let mut buf = BytesMut::new();
    let mut fed = 0;
    for piece in pieces {
        buf.extend_from_slice(piece);
        fed += piece.len();
        match parser.parse(&mut buf) {
            Ok(Some(head)) => return Ok(Some((head, fed - buf.len()))),
            Ok(None) => assert!(buf.len() <= limits::MAX_HEAD, "buffered past the limit"),
            Err(e) => {
                assert_eq!(parser.parse(&mut buf).err(), Some(e), "an error is final");
                return Err(e);
            }
        }
    }
    Ok(None)
}

fn fields(head: &ResponseHead) -> Vec<(String, Vec<u8>)> {
    head.headers
        .iter()
        .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec()))
        .collect()
}

fn same(a: &Head, b: &Head) {
    match (a, b) {
        (Ok(Some((a, n))), Ok(Some((b, m)))) => {
            assert_eq!(
                (a.status, a.version, a.body, a.persistent, fields(a), n),
                (b.status, b.version, b.body, b.persistent, fields(b), m)
            );
        }
        (Ok(None), Ok(None)) => {}
        (Err(a), Err(b)) => assert_eq!(a, b),
        _ => panic!("the pieces change the result: {a:?} or {b:?}"),
    }
}

/// Written out again, a head reads as the same head.
fn again(method: &Method, head_: &ResponseHead) {
    let version = if head_.version == Version::HTTP_10 {
        "HTTP/1.0"
    } else {
        "HTTP/1.1"
    };
    let mut wire = format!("{version} {}\r\n", head_.status.as_u16()).into_bytes();
    for (name, value) in &head_.headers {
        for part in [name.as_bytes(), b": ", value.as_bytes(), b"\r\n"] {
            wire.extend_from_slice(part);
        }
    }
    wire.extend_from_slice(b"\r\n");
    match head(method, std::iter::once(&wire[..])) {
        Ok(Some((b, n))) => {
            assert_eq!(
                (b.status, b.version, b.body, fields(&b), n),
                (
                    head_.status,
                    head_.version,
                    head_.body,
                    fields(head_),
                    wire.len()
                )
            );
            // A "close" on an interim response is not written out again.
            assert!(!head_.persistent || b.persistent);
        }
        // Longer than it was: bare LFs and missing spaces are written out.
        Err(e) => assert_eq!(
            e,
            DecodeError::Limit(fsfast_http_proto::h1::Limit::HeadSize)
        ),
        Ok(None) => panic!("a head written out is not complete: {head_:?}"),
    }
}

/// `httparse` on the first head of the stream, where the two can be compared.
fn against_httparse(wire: &[u8], ours: &Head) {
    let mut headers = [httparse::EMPTY_HEADER; limits::MAX_FIELD_LINES];
    let mut theirs = httparse::Response::new(&mut headers);
    let oracle = theirs.parse(wire);
    // We go on after an interim response.
    if theirs
        .code
        .is_some_and(|c| c != 101 && (100..200).contains(&c))
    {
        return;
    }
    match (ours, oracle) {
        (Ok(Some((ours, taken))), Ok(httparse::Status::Complete(n))) => {
            assert_eq!((*taken, Some(ours.status.as_u16())), (n, theirs.code));
            let mut a = fields(ours);
            // We drop the Content-Length that Transfer-Encoding overrides.
            let coded = theirs
                .headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"));
            let mut b: Vec<_> = theirs
                .headers
                .iter()
                .filter(|h| !(coded && h.name.eq_ignore_ascii_case("content-length")))
                .map(|h| (h.name.to_ascii_lowercase(), h.value.to_vec()))
                .collect();
            a.sort();
            b.sort();
            assert_eq!(a, b);
        }
        // Stricter than httparse.
        (Err(e), Ok(httparse::Status::Complete(_))) => assert!(
            matches!(
                e,
                DecodeError::BareCr
                    | DecodeError::Limit(_)
                    | DecodeError::ContentLength
                    | DecodeError::TransferEncodingInHttp10
                    | DecodeError::FieldName
            ) || (*e == DecodeError::StatusCode && theirs.code.is_some_and(|c| c < 100)),
            "we alone refuse: {e}"
        ),
        // More lenient: folded lines.
        (Ok(Some(_)), Err(e)) => assert!(
            wire.windows(2)
                .any(|w| w[0] == b'\n' && (w[1] == b' ' || w[1] == b'\t')),
            "they alone refuse: {e}"
        ),
        // Neither may see a whole head where the other waits for more. The
        // interim responses, which we read past, have returned above.
        (Ok(Some(_)), Ok(httparse::Status::Partial)) => panic!("we end the head early"),
        (Ok(None), Ok(httparse::Status::Complete(_))) => panic!("we miss the end of the head"),
        // Both refuse, both wait, or one refuses what is not yet complete.
        (Err(_), Err(_) | Ok(httparse::Status::Partial)) => {}
        (Ok(None), Ok(httparse::Status::Partial) | Err(_)) => {}
    }
}

/// Octets 0 and 1 seed the pieces, octet 0 also picks the method of the
/// request; the rest is what the server sends.
pub fn h1_response(data: &[u8]) {
    check("h1_response", data.len(), BUDGET, || {
        let Some((&[a, b], wire)) = data.split_first_chunk() else {
            return 0;
        };
        let method =
            [Method::GET, Method::HEAD, Method::CONNECT, Method::PUT][usize::from(a % 4)].clone();
        let seed = u16::from_be_bytes([a, b]);
        let whole = head(&method, std::iter::once(wire).filter(|w| !w.is_empty()));
        same(&whole, &head(&method, pieces(wire, seed)));
        against_httparse(wire, &whole);
        if let Ok(Some((h, taken))) = &whole {
            again(&method, h);
            let rest = &wire[*taken..];
            let at_once = body(h.body, std::iter::once(rest));
            assert_eq!(at_once, body(h.body, pieces(rest, seed)));
            assert!(at_once.content.len() <= rest.len());
        }
        0
    });
}

/// The reference decoder on the same chunked octets.
fn against_reference(wire: &[u8], ours: &Body) {
    let theirs = reference::decode(wire);
    match &ours.rest {
        Ok(Some(rest)) => {
            let (content, taken) = theirs.expect("we alone accept a chunked body");
            assert_eq!(ours.content, content);
            assert_eq!(
                rest[..],
                wire[taken..],
                "octets taken past the end, or left"
            );
        }
        Ok(None) => assert_eq!(theirs, None, "we wait for more of a whole body"),
        // It knows no limits and no field syntax.
        Err(e) => assert!(
            theirs.is_none()
                || matches!(
                    e,
                    DecodeError::Limit(_)
                        | DecodeError::FieldLine
                        | DecodeError::FieldName
                        | DecodeError::FieldValue
                        | DecodeError::LeadingWhitespace
                        | DecodeError::WhitespaceBeforeColon
                ),
            "they alone accept a chunked body: {e}"
        ),
    }
}

/// Octet 0 picks the framing, octets 1 and 2 seed the pieces, octets 3 and 4
/// are the length of a length-delimited body; the rest is the body.
pub fn h1_body(data: &[u8]) {
    check("h1_body", data.len(), BUDGET, || {
        let Some((&[mode, a, b, c, d], wire)) = data.split_first_chunk() else {
            return 0;
        };
        let kind = match mode % 3 {
            0 => BodyKind::Chunked,
            1 => BodyKind::Length(u64::from(u16::from_be_bytes([c, d]))),
            _ => BodyKind::UntilClose,
        };
        let whole = body(kind, std::iter::once(wire));
        assert_eq!(whole, body(kind, pieces(wire, u16::from_be_bytes([a, b]))));
        assert!(
            whole.content.len() <= wire.len(),
            "more content than octets"
        );
        match kind {
            BodyKind::Chunked => against_reference(wire, &whole),
            BodyKind::Length(n) => {
                let n = usize::try_from(n).unwrap_or(usize::MAX);
                assert_eq!(whole.content, wire[..n.min(wire.len())]);
                assert_eq!(whole.rest, Ok(wire.get(n..).map(<[u8]>::to_vec)));
            }
            _ => assert_eq!((&whole.content[..], whole.rest), (wire, Ok(None))),
        }
        0
    });
}

/// Seed inputs for both targets, from the vectors of the codec's tests.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    let responses = [
        OK,
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/9\r\nContent-Length: 2, 2\r\n\r\nok",
        "\r\nHTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 204 x\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: x\r\n\r\nmore",
        "HTTP/1.0 200 OK\r\nConnection: keep-alive\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nA: one\r\n\ttwo \r\nTransfer-Encoding: gzip, chunked\r\n\r\n2;x=\"y\"\r\nok\r\n0\r\nT: 1\r\n\r\nrest",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nContent-Length: 2\r\n\r\noctets",
        "HTTP/1.1 200 OK\nConnection: close\n\nto the end",
        "HTTP/1.1 200 OK\r\nContent-Length : 2\r\n\r\nok",
        "HTTP/1.1 200 OK\r\nX: a\rb\r\n\r\n",
        "HTTP/2.0 200 OK\r\n\r\n",
        "HTTP/1.1 099 x\r\n\r\n",
    ];
    let chunked = [
        "0\r\n\r\n",
        "4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\nNEXT",
        "0005;a=b\r\n\r\n0\r\n\r\n0\r\nContent-Length: 9\r\nx:\r\n folded\r\n\r\n",
        "10000000000000000\r\n",
        "2\nok\r\n0\r\n\r\n",
        "2 ; a = \"q\\\"\"\r\nok\r\n0\r\n\r\n",
        "0\r\n x: 1\r\n\r\n",
    ];
    let mut out = Vec::new();
    for (i, wire) in (0_u8..).zip(responses) {
        for method in 0..4_u8 {
            if method == 0 || i == 0 {
                out.push(("h1_response", [&[method, i], wire.as_bytes()].concat()));
            }
        }
    }
    for (i, wire) in (0_u8..).zip(chunked) {
        out.push(("h1_body", [&[0, i, 7, 0, 0], wire.as_bytes()].concat()));
    }
    out.push(("h1_body", [&[1, 0, 3, 0, 5][..], b"hello, next"].concat()));
    out.push(("h1_body", [&[1, 0, 3, 1, 0][..], b"short"].concat()));
    out.push(("h1_body", [&[2, 0, 3, 0, 0][..], b"0\r\n\r\n"].concat()));
    out
}
