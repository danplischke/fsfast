//! One piece of code, compiled against the `http` crate and against ours
//! (docs/phases/http-client-plan.md, test B7: what the backends call is
//! there, under the same names, and gives the same results).

/// The calls the backends and the transport make, each at least once.
macro_rules! exercise {
    ($module:ident, $types:ident, $header:path) => {
        mod $module {
            use $header::{
                self as header, ACCEPT_ENCODING, ACCEPT_RANGES, AUTHORIZATION, AsHeaderName,
                CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE,
                ETAG, HeaderMap, HeaderName, HeaderValue, IF_MATCH, IF_NONE_MATCH, LOCATION, RANGE,
                RETRY_AFTER,
            };
            use $types::{Method, StatusCode, Version};

            fn text(map: &HeaderMap, name: impl AsHeaderName) -> Option<&str> {
                map.get(name).and_then(|v| v.to_str().ok())
            }

            fn kind(m: &Method) -> &'static str {
                match *m {
                    Method::HEAD | Method::GET => "read",
                    Method::PUT | Method::POST | Method::PATCH => "write",
                    Method::DELETE => "delete",
                    _ => "other",
                }
            }

            pub fn run() -> Vec<String> {
                let mut out = Vec::new();
                for name in [
                    ACCEPT_ENCODING,
                    ACCEPT_RANGES,
                    AUTHORIZATION,
                    CONNECTION,
                    CONTENT_ENCODING,
                    CONTENT_LENGTH,
                    CONTENT_RANGE,
                    CONTENT_TYPE,
                    COOKIE,
                    ETAG,
                    IF_MATCH,
                    IF_NONE_MATCH,
                    LOCATION,
                    RANGE,
                    RETRY_AFTER,
                ] {
                    out.push(format!("{name} {name:?} {}", name.as_str()));
                }
                let mut map = HeaderMap::with_capacity(4);
                map.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
                map.insert("X-Static", "1".parse().unwrap());
                map.append(HeaderName::from_static("x-many"), 1_u64.into());
                map.append(&HeaderName::from_static("x-many"), HeaderValue::from(2_u64));
                let mut secret = HeaderValue::try_from(String::from("s")).unwrap();
                secret.set_sensitive(true);
                map.insert(HeaderName::try_from("Authorization").unwrap(), secret);
                map.entry(HeaderName::from_bytes(b"x-new").unwrap())
                    .or_insert(HeaderValue::from_bytes(b"\xff").unwrap());
                out.push(format!("{:?}", text(&map, "content-type")));
                out.push(format!("{:?}", text(&map, String::from("X-Static"))));
                out.push(format!("{:?}", text(&map, &String::from("x-new"))));
                out.push(format!("{:?}", text(&map, &header::CONTENT_TYPE)));
                out.push(format!("{}", map[AUTHORIZATION].is_sensitive()));
                assert_eq!(map["x-static"], "1");
                assert_eq!(map["x-static"], HeaderValue::from_static("1"));
                assert_eq!(map["x-static"].as_bytes(), b"1");
                assert_eq!(map.get("x-static").unwrap(), "1");
                for v in map.get_all("x-many") {
                    out.push(format!("{v:?} {}", v.len()));
                }
                for (n, v) in &map {
                    out.push(format!("{n}: {v:?}"));
                }
                for (n, v) in map.iter() {
                    out.push(format!("{}", n == "x-many" && v == "2"));
                }
                if let Some(v) = map.get_mut("x-static") {
                    *v = HeaderValue::from_static("changed");
                }
                let mut other = HeaderMap::new();
                other.extend(map.clone());
                assert_eq!(other, map);
                out.push(format!(
                    "{:?} {:?}",
                    other.remove(CONTENT_TYPE),
                    other.len()
                ));

                for m in ["GET", "HEAD", "PUT", "POST", "PATCH", "DELETE", "MKCOL"] {
                    let m = Method::from_bytes(m.as_bytes()).unwrap();
                    out.push(format!("{m} {m:?} {} {}", kind(&m), m.as_str()));
                }
                out.push(format!(
                    "{}",
                    Method::GET == "GET" && Method::GET != Method::PUT
                ));
                for s in [
                    StatusCode::OK,
                    StatusCode::NOT_FOUND,
                    StatusCode::from_u16(299).unwrap(),
                ] {
                    out.push(format!("{s} {s:?} {} {}", s.as_u16(), s.is_success()));
                }
                assert!(matches!(StatusCode::OK, StatusCode::OK));
                assert!(matches!(Version::HTTP_2, Version::HTTP_2 | Version::HTTP_3));
                out
            }
        }
    };
}

exercise!(theirs, http, http::header);
exercise!(ours, fsfast_http_proto, fsfast_http_proto::header);

// plan: B7
// spec: none
// The rest of B7 is that the backends compile and their tests pass.
#[test]
fn b7_the_same_code_gives_the_same_results() {
    let (ours, theirs) = (ours::run(), theirs::run());
    assert_eq!(ours, theirs);
    assert!(ours.len() > 40);
}
