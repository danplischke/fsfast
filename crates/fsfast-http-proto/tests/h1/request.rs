//! The request head (C1, C2, C12).

use fsfast_http_proto::Method;
use fsfast_http_proto::h1::{EncodeError, RequestBody, RequestHead, Target, encode_request_head};
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};

fn map(fields: &[(&str, &str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (n, v) in fields {
        m.append(
            HeaderName::from_bytes(n.as_bytes()).unwrap(),
            HeaderValue::from_bytes(v.as_bytes()).unwrap(),
        );
    }
    m
}

fn encode(
    method: &Method,
    target: Target<'_>,
    host: &str,
    fields: &[(&str, &str)],
    body: RequestBody,
) -> Result<String, EncodeError> {
    let headers = map(fields);
    let head = RequestHead {
        method,
        target,
        host,
        headers: &headers,
        body,
    };
    let mut out = b"before".to_vec();
    match encode_request_head(&head, &mut out) {
        Ok(()) => Ok(String::from_utf8(out.split_off(6)).unwrap()),
        Err(e) => {
            assert_eq!(out, b"before", "written before the refusal");
            Err(e)
        }
    }
}

fn get(target: Target<'_>, host: &str) -> Result<String, EncodeError> {
    encode(&Method::GET, target, host, &[], RequestBody::Empty)
}

// plan: C1
// spec: RFC9110:7.2:5
// spec: RFC9112:3:1 RFC9112:3.2:5 RFC9112:3.2.1:4 RFC9112:5.1:5 RFC9112:2.1:1 RFC9112:2.2:9 RFC9112:2.2:6 RFC9110:5.3:7 RFC9110:2.5:3 RFC9112:3.2.1:1 RFC9110:5.6.3:1 RFC9110:5.6.3:2 RFC9110:6.2:8 RFC9112:C.2.1:1 RFC9110:6.2:1
// RFC 9112, 3 and 3.2.1: the example request of the origin-form.
#[test]
fn c1_the_request_of_rfc_9112_3_2_1() {
    let got = get(Target::Origin("/where?q=now"), "www.example.org").unwrap();
    assert_eq!(
        got,
        "GET /where?q=now HTTP/1.1\r\nhost: www.example.org\r\n\r\n"
    );
    // The example of RFC 9110, 7.2.
    let got = get(Target::Origin("/pub/WWW/"), "www.example.org").unwrap();
    assert_eq!(
        got,
        "GET /pub/WWW/ HTTP/1.1\r\nhost: www.example.org\r\n\r\n"
    );
    let got = encode(
        &Method::GET,
        Target::Origin("/a%20b/%C3%A9?k=a+b&s=%2F&x=|{}"),
        "h:8080",
        &[
            ("x-b", "2"),
            ("x-a", " \u{e9} 1\t"),
            ("x-b", ""),
            ("accept", "*/*"),
        ],
        RequestBody::Empty,
    )
    .unwrap();
    // The target as given, host first, fields in the map's order, one CRLF
    // after the last.
    assert_eq!(
        got,
        "GET /a%20b/%C3%A9?k=a+b&s=%2F&x=|{} HTTP/1.1\r\nhost: h:8080\r\n\
         x-b: 2\r\nx-b: \r\nx-a:  \u{e9} 1\t\r\naccept: */*\r\n\r\n"
    );
}

// plan: C1
// spec: RFC9112:3.2.2:3 RFC9112:3.2.2:4 RFC9112:3.2.3:4 RFC9112:3.2.4:2 RFC9112:3.2:1 RFC9110:9.3.6:3 RFC9110:9.3.6:5 RFC9112:3.2.4:1
// RFC 9112, 3.2.2 to 3.2.4: absolute-form, authority-form, asterisk-form.
#[test]
fn c1_the_other_forms_of_the_target() {
    let got = get(
        Target::Absolute("http://www.example.org/pub/WWW/TheProject.html"),
        "www.example.org",
    )
    .unwrap();
    assert_eq!(
        got,
        "GET http://www.example.org/pub/WWW/TheProject.html HTTP/1.1\r\n\
         host: www.example.org\r\n\r\n"
    );
    let got = encode(
        &Method::CONNECT,
        Target::Authority("www.example.com:80"),
        "www.example.com",
        &[],
        RequestBody::Empty,
    )
    .unwrap();
    assert_eq!(
        got,
        "CONNECT www.example.com:80 HTTP/1.1\r\nhost: www.example.com\r\n\r\n"
    );
    let got = encode(
        &Method::CONNECT,
        Target::Authority("[2001:db8::1]:443"),
        "[2001:db8::1]:443",
        &[],
        RequestBody::Empty,
    )
    .unwrap();
    assert!(got.starts_with("CONNECT [2001:db8::1]:443 HTTP/1.1\r\n"));
    let got = encode(
        &Method::OPTIONS,
        Target::Asterisk,
        "h",
        &[],
        RequestBody::Empty,
    )
    .unwrap();
    assert_eq!(got, "OPTIONS * HTTP/1.1\r\nhost: h\r\n\r\n");
}

// plan: C1
// spec: RFC9112:3.2:5
// RFC 9112, 3.2: one Host field. The caller's (signed by S3) replaces the
// generated one.
#[test]
fn c1_a_host_of_the_caller_is_the_only_one() {
    let got = encode(
        &Method::GET,
        Target::Origin("/"),
        "generated",
        &[("x-a", "1"), ("Host", "signed:9000")],
        RequestBody::Empty,
    )
    .unwrap();
    assert_eq!(got, "GET / HTTP/1.1\r\nhost: signed:9000\r\nx-a: 1\r\n\r\n");
    let two = encode(
        &Method::GET,
        Target::Origin("/"),
        "h",
        &[("host", "a"), ("host", "a")],
        RequestBody::Empty,
    );
    assert_eq!(two, Err(EncodeError::Host));
}

// plan: C1
// spec: RFC9112:3:3 RFC9112:3:6 RFC9112:B.6:1 RFC9110:5.4:1
// RFC 9112, 3: no limit of ours on the request line or a field we send.
#[test]
fn c1_long_targets_and_values_are_written_whole() {
    let target = format!("/{}", "q".repeat(20_000));
    let value = "v".repeat(70_000);
    let got = encode(
        &Method::GET,
        Target::Origin(&target),
        "h",
        &[("x-long", &value)],
        RequestBody::Empty,
    )
    .unwrap();
    assert_eq!(
        got,
        format!("GET {target} HTTP/1.1\r\nhost: h\r\nx-long: {value}\r\n\r\n")
    );
}

// plan: C1
// spec: RFC9112:6:2 RFC9112:6:3 RFC9110:8.6:5 RFC9110:8.6:6 RFC9110:8.6:4 RFC9112:6.3:25 RFC9112:6.2:3 RFC9112:6.3:19 RFC9112:3.1:1
// RFC 9112, 6: a body is framed by Content-Length or Transfer-Encoding,
// whatever the method; RFC 9110, 8.6: a PUT or POST without content says
// Content-Length: 0 and a GET says nothing.
#[test]
fn c1_the_framing_fields() {
    let line = |method: &str, body: RequestBody| {
        encode(
            &Method::from_bytes(method.as_bytes()).unwrap(),
            Target::Origin("/"),
            "h",
            &[("x-a", "1")],
            body,
        )
        .unwrap()
    };
    let plain = |method: &str, framing: &str| {
        format!("{method} / HTTP/1.1\r\nhost: h\r\n{framing}x-a: 1\r\n\r\n")
    };
    for method in ["PUT", "POST", "PATCH"] {
        assert_eq!(
            line(method, RequestBody::Empty),
            plain(method, "content-length: 0\r\n")
        );
    }
    for method in [
        "GET", "HEAD", "DELETE", "OPTIONS", "TRACE", "put", "PROPFIND",
    ] {
        assert_eq!(line(method, RequestBody::Empty), plain(method, ""));
    }
    for method in ["GET", "DELETE", "PUT"] {
        assert_eq!(
            line(method, RequestBody::Length(12)),
            plain(method, "content-length: 12\r\n")
        );
        assert_eq!(
            line(method, RequestBody::Length(0)),
            plain(method, "content-length: 0\r\n")
        );
        assert_eq!(
            line(method, RequestBody::Chunked),
            plain(method, "transfer-encoding: chunked\r\n")
        );
    }
}

// plan: C1
// spec: none
// Plan C1: the requests today's client sends (A4) are written the same,
// apart from the order of the fields: host comes first here.
#[test]
fn c1_the_requests_of_todays_client() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fsfast-http-transport/tests/baseline/transcripts"
    );
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut head: Option<Vec<String>> = None;
        for quoted in text.lines().filter_map(|l| l.strip_prefix("  \"")) {
            let line = quoted.strip_suffix('"').unwrap();
            let Some(line) = line.strip_suffix("\\r\\n") else {
                continue;
            };
            match &mut head {
                None if line.ends_with(" HTTP/1.1") => head = Some(vec![line.to_owned()]),
                None => {}
                Some(lines) if !line.is_empty() => lines.push(line.to_owned()),
                Some(lines) => {
                    same_request(lines, &path.display().to_string());
                    seen += 1;
                    head = None;
                }
            }
        }
    }
    assert!(seen >= 50, "{seen}");
}

fn same_request(lines: &[String], file: &str) {
    let text = |s: &str| {
        s.replace("\\\"", "\"")
            .replace("\\\\", "\\")
            .replace("{origin}", "80")
            .replace("{proxy}", "81")
            .replace("{secure}", "82")
    };
    let mut start = lines[0].split(' ');
    let method = Method::from_bytes(start.next().unwrap().as_bytes()).unwrap();
    let target = text(start.next().unwrap());
    let fields: Vec<(String, String)> = lines[1..]
        .iter()
        .map(|l| {
            let (n, v) = l.split_once(": ").unwrap();
            (n.to_ascii_lowercase(), text(v))
        })
        .collect();
    let find = |name: &str| fields.iter().find(|f| f.0 == name).map(|f| f.1.as_str());
    let host = find("host").unwrap();
    let body = match (find("content-length"), find("transfer-encoding")) {
        (_, Some("chunked")) => RequestBody::Chunked,
        (Some("0"), _) if method != Method::GET => RequestBody::Empty,
        (Some(n), _) => RequestBody::Length(n.parse().unwrap()),
        (None, _) => RequestBody::Empty,
    };
    let form = match &target {
        t if method == Method::CONNECT => Target::Authority(t),
        t if t.starts_with('/') => Target::Origin(t),
        t => Target::Absolute(t),
    };
    // The framing and host fields are the encoder's to write.
    let given: Vec<(&str, &str)> = fields
        .iter()
        .filter(|f| !["host", "content-length", "transfer-encoding"].contains(&f.0.as_str()))
        .map(|f| (f.0.as_str(), f.1.as_str()))
        .collect();
    let ours = encode(&method, form, host, &given, body).unwrap_or_else(|e| panic!("{file}: {e}"));
    let mut ours: Vec<&str> = ours.split("\r\n").collect();
    assert_eq!(
        ours.remove(0),
        format!("{method} {target} HTTP/1.1"),
        "{file}"
    );
    assert!(ours[0].starts_with("host: "), "{file}");
    ours.retain(|l| !l.is_empty());
    ours.sort_unstable();
    let mut theirs: Vec<String> = fields.iter().map(|(n, v)| format!("{n}: {v}")).collect();
    theirs.sort_unstable();
    assert_eq!(ours, theirs, "{file}");
}

// plan: C2
// spec: RFC9112:3.2:2 RFC9112:2.2:4 RFC9112:11.1:2 RFC9112:3.1:2 RFC9112:5.2:2
// Plan C2: nothing a caller passes as text can end the head early. Every
// octet at or below 0x20, and 0x7F, in every form of the target and in the
// host; nothing is written.
#[test]
fn c2_no_octet_of_a_target_or_host_ends_the_line() {
    for b in (0..=0x20_u8).chain([0x7f]) {
        let c = char::from(b);
        for target in [format!("/a{c}b"), format!("/{c}"), format!("{c}/")] {
            assert_eq!(
                get(Target::Origin(&target), "h"),
                Err(EncodeError::Target),
                "{b:#x}"
            );
        }
        let absolute = format!("http://h/a{c}");
        assert_eq!(
            get(Target::Absolute(&absolute), "h"),
            Err(EncodeError::Target)
        );
        let authority = format!("h{c}h:1");
        assert_eq!(
            encode(
                &Method::CONNECT,
                Target::Authority(&authority),
                "h",
                &[],
                RequestBody::Empty
            ),
            Err(EncodeError::Target)
        );
        let host = format!("h{c}");
        assert_eq!(
            get(Target::Origin("/"), &host),
            Err(EncodeError::Host),
            "{b:#x}"
        );
        // Nor can a method, a name or a value be made with a line end.
        if b == b'\r' || b == b'\n' || b == 0 {
            assert!(Method::from_bytes(&[b'G', b]).is_err());
            assert!(HeaderName::from_bytes(&[b'x', b]).is_err());
            assert!(HeaderValue::from_bytes(&[b'x', b]).is_err());
        }
    }
    for method in [&b""[..], b"GE T", b"G(T", b"GET\t"] {
        assert!(Method::from_bytes(method).is_err());
    }
    assert_eq!(
        get(Target::Origin("/\u{e9}"), "h"),
        Err(EncodeError::Target)
    );
    assert_eq!(get(Target::Origin("/"), "\u{e9}"), Err(EncodeError::Host));
}

// plan: C2
// spec: none
// A Host of the caller takes the place of ours and is checked like it: no
// space, no user information, no path.
#[test]
fn c2_a_host_of_the_caller_is_checked() {
    let with = |value: &str| {
        encode(
            &Method::GET,
            Target::Origin("/"),
            "real",
            &[("host", value)],
            RequestBody::Empty,
        )
    };
    for value in [
        "",
        "a b",
        "u@evil",
        "a b, u@evil",
        "h/p",
        "h?q",
        "h#f",
        "h\t",
        "\u{e9}",
    ] {
        assert_eq!(with(value), Err(EncodeError::Host), "{value:?}");
    }
    for value in ["h", "h:81", "[::1]:8080"] {
        assert_eq!(
            with(value).unwrap(),
            format!("GET / HTTP/1.1\r\nhost: {value}\r\n\r\n")
        );
    }
}

// plan: C2
// spec: RFC9112:3.2:1 RFC9112:3.2.3:1 RFC9112:3.2.3:2 RFC9112:3.2.2:2
// Each form takes only what its grammar allows: no fragment, no userinfo, an
// explicit port for CONNECT, "*" for OPTIONS alone.
#[test]
fn c2_the_target_has_the_shape_of_its_form() {
    for target in ["", "a", "http://h/", "*", "/a#frag"] {
        assert_eq!(
            get(Target::Origin(target), "h"),
            Err(EncodeError::Target),
            "{target}"
        );
    }
    for target in [
        "/a",
        "h/a",
        "ftp://h/",
        "http://",
        "http:///a",
        "http://u:p@h/",
        "http://h/#f",
    ] {
        assert_eq!(
            get(Target::Absolute(target), "h"),
            Err(EncodeError::Target),
            "{target}"
        );
    }
    assert!(get(Target::Absolute("https://h/a@b?c@d"), "h").is_ok());
    for target in [
        "h",
        "h:",
        ":443",
        "h:+1",
        "h:65536",
        "h:x",
        "u@h:1",
        "h/:1",
        "h?:1",
        "h#:1",
        "::1:443",
        "[::1]",
        "http://h:1",
    ] {
        let got = encode(
            &Method::CONNECT,
            Target::Authority(target),
            "h",
            &[],
            RequestBody::Empty,
        );
        assert_eq!(got, Err(EncodeError::Target), "{target}");
    }
    // The form goes with the method.
    assert_eq!(get(Target::Authority("h:1"), "h"), Err(EncodeError::Target));
    assert_eq!(get(Target::Asterisk, "h"), Err(EncodeError::Target));
    let connect = encode(
        &Method::CONNECT,
        Target::Origin("/"),
        "h",
        &[],
        RequestBody::Empty,
    );
    assert_eq!(connect, Err(EncodeError::Target));
    for host in ["", "u@h", "h/x", "h?x", "h#x"] {
        assert_eq!(
            get(Target::Origin("/"), host),
            Err(EncodeError::Host),
            "{host}"
        );
    }
}

// plan: C2
// spec: RFC9112:6.2:3 RFC9112:6.1:3 RFC9112:7.4:1 RFC9112:7.4:6 RFC9110:8.6:3 RFC9110:9.3.6:19
// Plan C2 and 6.1: the framing fields are the client's. A caller's
// Transfer-Encoding or TE is refused, and a Content-Length that does not
// state the length of the body.
#[test]
fn c2_framing_fields_of_the_caller_must_agree_with_the_body() {
    let with = |method: &Method, fields: &[(&str, &str)], body| {
        encode(method, Target::Origin("/"), "h", fields, body)
    };
    for body in [
        RequestBody::Empty,
        RequestBody::Length(4),
        RequestBody::Chunked,
    ] {
        for name in ["transfer-encoding", "Transfer-Encoding"] {
            for value in ["chunked", "gzip", "identity", ""] {
                assert_eq!(
                    with(&Method::PUT, &[(name, value)], body),
                    Err(EncodeError::FramingField)
                );
            }
        }
        for value in ["chunked", "trailers", ""] {
            assert_eq!(
                with(&Method::PUT, &[("te", value)], body),
                Err(EncodeError::FramingField)
            );
        }
    }
    for (fields, body) in [
        (&[("content-length", "5")][..], RequestBody::Length(4)),
        (&[("content-length", "4")], RequestBody::Chunked),
        (&[("content-length", "4")], RequestBody::Empty),
        (&[("content-length", "+4")], RequestBody::Length(4)),
        (&[("content-length", "04")], RequestBody::Length(4)),
        (&[("content-length", "4, 4")], RequestBody::Length(4)),
        (&[("content-length", "4 ")], RequestBody::Length(4)),
        (
            &[("content-length", "4"), ("Content-Length", "4")],
            RequestBody::Length(4),
        ),
    ] {
        assert_eq!(
            with(&Method::PUT, fields, body),
            Err(EncodeError::FramingField),
            "{fields:?} {body:?}"
        );
    }
    // One that agrees is written, once.
    let got = with(
        &Method::PUT,
        &[("x-a", "1"), ("content-length", "4")],
        RequestBody::Length(4),
    )
    .unwrap();
    assert_eq!(
        got,
        "PUT / HTTP/1.1\r\nhost: h\r\nx-a: 1\r\ncontent-length: 4\r\n\r\n"
    );
    let got = with(&Method::PUT, &[("content-length", "0")], RequestBody::Empty).unwrap();
    assert_eq!(got.matches("content-length").count(), 1);
    // CONNECT has no content.
    for (fields, body) in [
        (&[("content-length", "0")][..], RequestBody::Empty),
        (&[], RequestBody::Length(0)),
        (&[], RequestBody::Chunked),
    ] {
        let got = encode(
            &Method::CONNECT,
            Target::Authority("h:1"),
            "h",
            fields,
            body,
        );
        assert_eq!(got, Err(EncodeError::FramingField), "{fields:?} {body:?}");
    }
}

// spec: RFC9110:9.3.8:2 RFC9110:9.3.8:4
// RFC 9110, 9.3.8 "TRACE": no content, and no field with sensitive data,
// which the response would repeat: the two fields of credentials, cookies,
// and what a caller marked as sensitive. Refused before an octet is written.
#[test]
fn a_trace_request_has_no_content_and_no_credentials() {
    let trace = |fields: &[(&str, &str)], body| {
        encode(&Method::TRACE, Target::Origin("/"), "h", fields, body)
    };
    for body in [
        RequestBody::Length(0),
        RequestBody::Length(4),
        RequestBody::Chunked,
    ] {
        assert_eq!(trace(&[], body), Err(EncodeError::Content), "{body:?}");
    }
    for name in ["Authorization", "proxy-authorization", "Cookie"] {
        assert_eq!(
            trace(&[("x-a", "1"), (name, "secret")], RequestBody::Empty),
            Err(EncodeError::Credential),
            "{name}"
        );
    }
    let mut headers = map(&[("x-key", "k")]);
    let encoded = |headers: &HeaderMap| {
        let head = RequestHead {
            method: &Method::TRACE,
            target: Target::Origin("/"),
            host: "h",
            headers,
            body: RequestBody::Empty,
        };
        encode_request_head(&head, &mut Vec::new())
    };
    assert_eq!(encoded(&headers), Ok(()));
    let name = HeaderName::from_static("x-key");
    headers.get_mut(&name).unwrap().set_sensitive(true);
    assert_eq!(encoded(&headers), Err(EncodeError::Credential));
    // What is left is a request without a framing field.
    let got = trace(&[("max-forwards", "0")], RequestBody::Empty).unwrap();
    assert_eq!(
        got,
        "TRACE / HTTP/1.1\r\nhost: h\r\nmax-forwards: 0\r\n\r\n"
    );
    // No other method is held to it.
    let secret = [("authorization", "s"), ("cookie", "c")];
    for method in [Method::GET, Method::OPTIONS, Method::PUT] {
        assert!(
            encode(
                &method,
                Target::Origin("/"),
                "h",
                &secret,
                RequestBody::Empty
            )
            .is_ok()
        );
    }
}

// spec: RFC9110:9.3.7:6
// RFC 9110, 9.3.7 "OPTIONS": a client that generates an OPTIONS request
// containing content MUST send a valid Content-Type.
#[test]
fn an_options_request_with_content_has_a_content_type() {
    let options = |fields: &[(&str, &str)], body| {
        encode(&Method::OPTIONS, Target::Origin("/"), "h", fields, body)
    };
    for body in [RequestBody::Length(4), RequestBody::Chunked] {
        assert_eq!(options(&[], body), Err(EncodeError::Content), "{body:?}");
        for invalid in [
            "",
            "text",
            "/",
            "text/",
            "/plain",
            "te xt/plain",
            "a/b/c",
            ";a/b",
        ] {
            let got = options(&[("content-type", invalid)], body);
            assert_eq!(got, Err(EncodeError::Content), "{invalid:?}");
        }
        for valid in [
            "text/plain",
            "Text/Plain ; charset=utf-8",
            "application/a+b",
        ] {
            let got = options(&[("content-type", valid)], body).unwrap();
            assert!(got.contains(&format!("content-type: {valid}\r\n")), "{got}");
        }
    }
    for body in [RequestBody::Empty, RequestBody::Length(0)] {
        assert!(options(&[], body).is_ok(), "no content, no type");
    }
    assert!(
        encode(
            &Method::PUT,
            Target::Origin("/"),
            "h",
            &[],
            RequestBody::Length(4)
        )
        .is_ok()
    );
}
