//! What goes on the wire: an in-memory fake S3 server records every request
//! so the tests can check headers (SSE-C, requester pays, additional
//! parameters filtered per operation, metadata, conditional writes,
//! payload hashes), request counts (single GET for small objects, batched
//! deletes) and failure handling (multipart abort, retries, error codes).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use fsfast_core::{ByteRange, ErrorKind, FileSystem, Options, Value, WriteMode, WriteOptions};
use fsfast_s3::encode::url_decode_plus;
use fsfast_s3::profile::Env;
use fsfast_s3::{S3FileSystem, S3Options};
use fsfast_testkit::ledger;
use parking_lot::Mutex;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn h(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn op(&self) -> &'static str {
        let q = |k: &str| self.query.contains_key(k);
        let has_key = self.path.trim_start_matches('/').contains('/');
        match self.method.as_str() {
            "HEAD" if has_key => "HeadObject",
            "HEAD" => "HeadBucket",
            "GET" if q("list-type") => "ListObjectsV2",
            "GET" if q("versions") => "ListObjectVersions",
            "GET" if q("location") => "GetBucketLocation",
            "GET" if has_key => "GetObject",
            "GET" => "ListBuckets",
            "PUT" if q("partNumber") && self.h("x-amz-copy-source").is_some() => "UploadPartCopy",
            "PUT" if q("partNumber") => "UploadPart",
            "PUT" if self.h("x-amz-copy-source").is_some() => "CopyObject",
            "PUT" if has_key => "PutObject",
            "PUT" => "CreateBucket",
            "POST" if q("uploads") => "CreateMultipartUpload",
            "POST" if q("uploadId") => "CompleteMultipartUpload",
            "POST" if q("delete") => "DeleteObjects",
            "DELETE" if q("uploadId") => "AbortMultipartUpload",
            "DELETE" if has_key => "DeleteObject",
            "DELETE" => "DeleteBucket",
            _ => "Unknown",
        }
    }
}

#[derive(Default)]
struct Store {
    objects: BTreeMap<String, (Vec<u8>, HeaderMap)>,
    uploads: HashMap<String, BTreeMap<u32, Vec<u8>>>,
    next_upload: usize,
    /// Replace this object with these bytes right after the first
    /// `UploadPartCopy` (a concurrent overwrite in the middle of a copy).
    overwrite_after_part_copy: Option<(String, Vec<u8>)>,
    /// ETags of objects assembled by `CompleteMultipartUpload`, as S3
    /// computes them (MD5 of the part MD5s, `-<count>`), with the plain MD5
    /// of the content they were computed for (an overwrite invalidates
    /// them).
    multipart_etags: HashMap<String, (String, String)>,
}

impl Store {
    /// The ETag S3 reports for the object `key` holding `data`.
    fn etag(&self, key: &str, data: &[u8]) -> String {
        let md5 = etag_of(data);
        match self.multipart_etags.get(key) {
            Some((etag, content)) if *content == md5 => etag.clone(),
            _ => md5,
        }
    }
}

/// Injected faults: (operation, how many times, status, error code).
type Fault = (&'static str, usize, u16, &'static str);

/// How the response to a request the fake *applied in full* is lost (the
/// "error after effect" fault class of DST_PLAN section 7): the client
/// cannot tell these apart from a request that never arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lost {
    /// The connection is dropped before any byte of the response.
    BeforeResponse,
    /// The status line and headers arrive, then the connection drops
    /// halfway through the body.
    MidBody,
    /// A 500 InternalError answer although the request was applied.
    ServerError,
}

/// Lost-response faults: (operation, how many times, how).
type LostFault = (&'static str, usize, Lost);

struct Fake {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    store: Arc<Mutex<Store>>,
    faults: Arc<Mutex<Vec<Fault>>>,
    lost: Arc<Mutex<Vec<LostFault>>>,
}

/// Every injected lost-response fault must have fired, or the test proved
/// nothing.
impl Drop for Fake {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let left: Vec<_> = self
            .lost
            .lock()
            .iter()
            .filter(|f| f.1 > 0)
            .cloned()
            .collect();
        assert!(
            left.is_empty(),
            "lost-response faults that never fired: {left:?}"
        );
    }
}

impl Fake {
    fn ops(&self) -> Vec<&'static str> {
        self.seen.lock().iter().map(Seen::op).collect()
    }

    fn requests(&self, op: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .iter()
            .filter(|s| s.op() == op)
            .cloned()
            .collect()
    }

    fn clear(&self) {
        self.seen.lock().clear();
    }
}

fn xml_tag_values(body: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    body.split(&open)
        .skip(1)
        .filter_map(|s| s.split(&close).next())
        .map(|s| {
            s.replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
        })
        .collect()
}

fn etag_of(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    format!("\"{}\"", fsfast_text::hex::encode(Md5::digest(data)))
}

fn handle(store: &Mutex<Store>, s: &Seen) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut st = store.lock();
    let key = url_decode_plus(s.path.trim_start_matches('/')).into_owned();
    let ok = |body: &str| (200u16, vec![], body.as_bytes().to_vec());
    let not_found = || {
        (
            404u16,
            vec![("content-type".to_owned(), "application/xml".to_owned())],
            b"<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>"
                .to_vec(),
        )
    };
    let no_such_upload = || {
        (
            404u16,
            vec![("content-type".to_owned(), "application/xml".to_owned())],
            b"<Error><Code>NoSuchUpload</Code><Message>The specified upload does not exist.</Message></Error>"
                .to_vec(),
        )
    };
    match s.op() {
        "HeadBucket" | "CreateBucket" | "GetBucketLocation" => ok(""),
        "PutObject" => {
            // Keys under an "ignorecond/" directory: a server that ignores
            // If-None-Match.
            if s.h("if-none-match") == Some("*")
                && st.objects.contains_key(&key)
                && !key.contains("/ignorecond/")
            {
                return (
                    412,
                    vec![],
                    b"<Error><Code>PreconditionFailed</Code><Message>At least one of the pre-conditions you specified did not hold</Message><Condition>If-None-Match</Condition></Error>".to_vec(),
                );
            }
            let etag = etag_of(&s.body);
            let mut meta = HeaderMap::new();
            for (n, v) in &s.headers {
                if n.as_str().starts_with("x-amz-meta-") || n == "content-type" {
                    meta.insert(n.clone(), v.clone());
                }
            }
            st.objects.insert(key, (s.body.clone(), meta));
            (200, vec![("etag".into(), etag)], vec![])
        }
        "HeadObject" | "GetObject" => {
            let Some((data, meta)) = st.objects.get(&key) else {
                return if s.method == "HEAD" {
                    (404, vec![], vec![])
                } else {
                    not_found()
                };
            };
            let etag = st.etag(&key, data);
            if let Some(m) = s.h("if-match")
                && m != etag
            {
                return (
                    412,
                    vec![],
                    b"<Error><Code>PreconditionFailed</Code></Error>".to_vec(),
                );
            }
            let mut headers = vec![
                ("etag".to_owned(), etag),
                (
                    "last-modified".to_owned(),
                    "Tue, 24 Nov 2026 17:27:28 GMT".to_owned(),
                ),
            ];
            for (n, v) in meta {
                headers.push((n.to_string(), v.to_str().unwrap().to_owned()));
            }
            if s.method == "HEAD" {
                headers.push(("content-length".into(), data.len().to_string()));
                return (200, headers, vec![]);
            }
            // Keys containing "norange" are served by a server that ignores
            // Range headers.
            let range = s.h("range").filter(|_| !key.contains("norange"));
            match range {
                Some(r) => {
                    let spec = r.trim_start_matches("bytes=");
                    let (a, b) = spec.split_once('-').unwrap();
                    let len = data.len() as u64;
                    if len == 0 {
                        return (
                            416,
                            vec![],
                            b"<Error><Code>InvalidRange</Code></Error>".to_vec(),
                        );
                    }
                    let (start, end) = if a.is_empty() {
                        let n: u64 = b.parse().unwrap();
                        (len.saturating_sub(n), len.saturating_sub(1))
                    } else {
                        let a: u64 = a.parse().unwrap();
                        let b: u64 = if b.is_empty() {
                            len - 1
                        } else {
                            b.parse::<u64>().unwrap().min(len - 1)
                        };
                        (a, b)
                    };
                    if len == 0 || start >= len {
                        return (
                            416,
                            vec![],
                            b"<Error><Code>InvalidRange</Code></Error>".to_vec(),
                        );
                    }
                    headers.push(("content-range".into(), format!("bytes {start}-{end}/{len}")));
                    (206, headers, data[start as usize..=end as usize].to_vec())
                }
                None => (200, headers, data.clone()),
            }
        }
        "DeleteObject" => {
            st.objects.remove(&key);
            (204, vec![], vec![])
        }
        "DeleteObjects" => {
            let body = String::from_utf8_lossy(&s.body).into_owned();
            let bucket = key.clone();
            for k in xml_tag_values(&body, "Key") {
                st.objects.remove(&format!("{bucket}/{k}"));
            }
            ok("<DeleteResult></DeleteResult>")
        }
        "CreateMultipartUpload" => {
            st.next_upload += 1;
            let id = format!("upload-{}", st.next_upload);
            st.uploads.insert(id.clone(), BTreeMap::new());
            ok(&format!(
                "<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
            ))
        }
        "UploadPart" => {
            let id = &s.query["uploadId"];
            let n: u32 = s.query["partNumber"].parse().unwrap();
            let etag = etag_of(&s.body);
            let Some(upload) = st.uploads.get_mut(id) else {
                return no_such_upload();
            };
            upload.insert(n, s.body.clone());
            (200, vec![("etag".into(), etag)], vec![])
        }
        "UploadPartCopy" | "CopyObject" => {
            let src = url_decode_plus(s.h("x-amz-copy-source").unwrap()).into_owned();
            let Some((data, meta)) = st.objects.get(&src).cloned() else {
                return not_found();
            };
            if let Some(m) = s.h("x-amz-copy-source-if-match")
                && m != st.etag(&src, &data)
            {
                return (
                    412,
                    vec![],
                    b"<Error><Code>PreconditionFailed</Code><Condition>x-amz-copy-source-If-Match</Condition></Error>".to_vec(),
                );
            }
            let data = match s.h("x-amz-copy-source-range") {
                Some(r) => {
                    let (a, b) = r.trim_start_matches("bytes=").split_once('-').unwrap();
                    data[a.parse::<usize>().unwrap()..=b.parse::<usize>().unwrap()].to_vec()
                }
                None => data,
            };
            let etag = etag_of(&data);
            if s.op() == "CopyObject" {
                st.objects.insert(key, (data, meta));
                ok(&format!(
                    "<CopyObjectResult><ETag>{etag}</ETag></CopyObjectResult>"
                ))
            } else {
                let id = &s.query["uploadId"];
                let n: u32 = s.query["partNumber"].parse().unwrap();
                let Some(upload) = st.uploads.get_mut(id) else {
                    return no_such_upload();
                };
                upload.insert(n, data);
                if let Some((k, d)) = st.overwrite_after_part_copy.take() {
                    st.objects.insert(k, (d, HeaderMap::new()));
                }
                ok(&format!(
                    "<CopyPartResult><ETag>{etag}</ETag></CopyPartResult>"
                ))
            }
        }
        "CompleteMultipartUpload" => {
            if s.h("if-none-match") == Some("*") && st.objects.contains_key(&key) {
                return (
                    412,
                    vec![],
                    b"<Error><Code>PreconditionFailed</Code></Error>".to_vec(),
                );
            }
            let id = s.query["uploadId"].clone();
            // As S3: an upload that was completed (or aborted) is gone.
            let Some(parts) = st.uploads.remove(&id) else {
                return no_such_upload();
            };
            let body = String::from_utf8_lossy(&s.body).into_owned();
            let mut data = Vec::new();
            let mut md5s = Vec::new();
            use md5::{Digest, Md5};
            let numbers = xml_tag_values(&body, "PartNumber");
            for n in &numbers {
                let part = &parts[&n.parse::<u32>().unwrap()];
                data.extend_from_slice(part);
                md5s.extend_from_slice(&Md5::digest(part));
            }
            let etag = format!(
                "\"{}-{}\"",
                fsfast_text::hex::encode(Md5::digest(&md5s)),
                numbers.len()
            );
            st.multipart_etags
                .insert(key.clone(), (etag.clone(), etag_of(&data)));
            st.objects.insert(key, (data, HeaderMap::new()));
            ok(&format!(
                "<CompleteMultipartUploadResult><ETag>{}</ETag></CompleteMultipartUploadResult>",
                etag.replace('"', "&quot;")
            ))
        }
        "AbortMultipartUpload" => {
            st.uploads.remove(&s.query["uploadId"]);
            (204, vec![], vec![])
        }
        "ListObjectsV2" => {
            let bucket = key.clone();
            let prefix = s.query.get("prefix").cloned().unwrap_or_default();
            let mut out = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
            let mut n = 0;
            for (k, (d, _)) in &st.objects {
                let etag = st.etag(k, d);
                if let Some(rest) = k.strip_prefix(&format!("{bucket}/"))
                    && rest.starts_with(&prefix)
                {
                    out.push_str(&format!(
                        "<Contents><Key>{rest}</Key><Size>{}</Size><ETag>{}</ETag></Contents>",
                        d.len(),
                        etag.replace('"', "&quot;")
                    ));
                    n += 1;
                }
            }
            out.push_str(&format!("<KeyCount>{n}</KeyCount></ListBucketResult>"));
            ok(&out)
        }
        _ => (
            400,
            vec![],
            b"<Error><Code>NotImplemented</Code></Error>".to_vec(),
        ),
    }
}

async fn fake() -> Fake {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let store: Arc<Mutex<Store>> = Arc::default();
    let faults: Arc<Mutex<Vec<Fault>>> = Arc::default();
    let lost: Arc<Mutex<Vec<LostFault>>> = Arc::default();
    let (log, st, fl, ls) = (seen.clone(), store.clone(), faults.clone(), lost.clone());
    let app = Router::new().fallback(move |req: Request| {
        let (log, st, fl, ls) = (log.clone(), st.clone(), fl.clone(), ls.clone());
        async move {
            let (parts, body) = req.into_parts();
            let body = axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec();
            let query = parts
                .uri
                .query()
                .unwrap_or("")
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (k.to_owned(), url_decode_plus(v).into_owned())
                })
                .collect();
            let s = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path().to_owned(),
                query,
                headers: parts.headers,
                body,
            };
            let injected = {
                let mut f = fl.lock();
                let op = s.op();
                match f.iter_mut().find(|(o, left, _, _)| *o == op && *left > 0) {
                    Some(fault) => {
                        fault.1 -= 1;
                        Some((fault.2, fault.3))
                    }
                    None => None,
                }
            };
            let (status, headers, out) = match injected {
                Some((status, code)) => (
                    status,
                    vec![],
                    format!("<Error><Code>{code}</Code><Message>injected</Message></Error>")
                        .into_bytes(),
                ),
                None => handle(&st, &s),
            };
            let lost = if injected.is_none() {
                let mut l = ls.lock();
                let op = s.op();
                match l.iter_mut().find(|(o, left, _)| *o == op && *left > 0) {
                    Some(fault) => {
                        fault.1 -= 1;
                        Some(fault.2)
                    }
                    None => None,
                }
            } else {
                None
            };
            let is_head = s.method == "HEAD";
            log.lock().push(s);
            lose_response(lost, is_head, status, headers, out)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Fake {
        base: format!("http://{addr}"),
        seen,
        store,
        faults,
        lost,
    }
}

/// Drop the connection without a response: unwinding out of the handler
/// ends hyper's connection task, which closes the socket. `resume_unwind`
/// skips the panic hook, so nothing is printed.
fn lose_connection() -> Response {
    std::panic::resume_unwind(Box::new("injected: response lost"))
}

/// Build the response to an applied request, losing it as `lost` says.
fn lose_response(
    lost: Option<Lost>,
    is_head: bool,
    status: u16,
    headers: Vec<(String, String)>,
    out: Vec<u8>,
) -> Response {
    let respond = |status: u16, headers: Vec<(String, String)>, body: Body| {
        let mut r = Response::builder().status(StatusCode::from_u16(status).unwrap());
        for (k, v) in headers {
            r = r.header(k, v);
        }
        r.body(body).unwrap()
    };
    match lost {
        None => respond(status, headers, Body::from(out)),
        Some(Lost::ServerError) => respond(
            500,
            vec![],
            Body::from(&b"<Error><Code>InternalError</Code><Message>injected after commit</Message></Error>"[..]),
        ),
        // A HEAD response has no body to cut: lose it entirely.
        Some(Lost::BeforeResponse) => lose_connection(),
        Some(Lost::MidBody) if is_head => lose_connection(),
        Some(Lost::MidBody) => {
            // Advertise the whole body, send half of it, then fail the body
            // stream: hyper closes the connection mid-body.
            let full = out.len().max(1);
            let half = Bytes::from(out[..out.len() / 2].to_vec());
            let mut headers: Vec<_> = headers
                .into_iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("content-length"))
                .collect();
            headers.push(("content-length".into(), full.to_string()));
            let chunks: Vec<std::io::Result<Bytes>> = vec![
                Ok(half),
                Err(std::io::Error::other("injected: connection lost mid-body")),
            ];
            respond(status, headers, Body::from_stream(futures::stream::iter(chunks)))
        }
    }
}

fn s3(f: &Fake, extra: &[(&str, Value)]) -> S3FileSystem {
    let mut o = Options::new();
    o.insert("endpoint_url".into(), Value::from(f.base.as_str()));
    o.insert("key".into(), Value::from("AK"));
    o.insert("secret".into(), Value::from("SK"));
    o.insert("max_retries".into(), Value::Int(2));
    for (k, v) in extra {
        o.insert((*k).into(), v.clone());
    }
    S3FileSystem::with_options(
        S3Options::parse_with_env(o, Env::from_map([("AWS_EC2_METADATA_DISABLED", "true")]))
            .unwrap(),
    )
}

fn map(pairs: &[(&str, Value)]) -> Value {
    Value::Map(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

#[tokio::test]
async fn small_cat_is_one_request_and_large_is_parallel_and_pinned() {
    let f = fake().await;
    let fs = s3(&f, &[("request_size", Value::Int(1 << 20))]);
    let w = WriteOptions::default();
    fs.pipe_file("b/small", Bytes::from_static(b"tiny"), &w)
        .await
        .unwrap();
    let big = Bytes::from((0..(5u32 << 20) + 7).map(|i| i as u8).collect::<Vec<_>>());
    fs.pipe_file("b/big", big.clone(), &w).await.unwrap();
    f.clear();
    assert_eq!(
        &fs.cat_file("b/small", ByteRange::Full).await.unwrap()[..],
        b"tiny"
    );
    assert_eq!(f.ops(), vec!["GetObject"], "no HEAD before a small cat");
    f.clear();
    assert_eq!(fs.cat_file("b/big", ByteRange::Full).await.unwrap(), big);
    let gets = f.requests("GetObject");
    assert_eq!(gets.len(), 6);
    assert!(gets[0].h("if-match").is_none());
    let etag = etag_of(&big);
    assert!(
        gets[1..]
            .iter()
            .all(|g| g.h("if-match") == Some(etag.as_str()))
    );
    // Empty objects: the 416 answer to the first range means "empty".
    fs.pipe_file("b/empty", Bytes::new(), &w).await.unwrap();
    assert!(
        fs.cat_file("b/empty", ByteRange::Full)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn additional_kwargs_are_filtered_per_operation() {
    let f = fake().await;
    let fs = s3(
        &f,
        &[
            (
                "s3_additional_kwargs",
                map(&[
                    ("ServerSideEncryption", "aws:kms".into()),
                    ("SSEKMSKeyId", "kms-key".into()),
                    ("ACL", "bucket-owner-full-control".into()),
                    ("StorageClass", "STANDARD_IA".into()),
                ]),
            ),
            ("requester_pays", true.into()),
            ("part_size", Value::Int(5 << 20)),
        ],
    );
    let mut meta = BTreeMap::new();
    meta.insert("Owner".to_owned(), "me".to_owned());
    let w = WriteOptions {
        content_type: Some("text/csv".into()),
        metadata: meta,
        ..WriteOptions::default()
    };
    fs.pipe_file("b/k", Bytes::from_static(b"a,b\n"), &w)
        .await
        .unwrap();
    fs.pipe_file("b/big", Bytes::from(vec![1u8; 11 << 20]), &w)
        .await
        .unwrap();
    fs.info("b/k").await.unwrap();
    fs.cat_file("b/k", ByteRange::Full).await.unwrap();
    let put = &f.requests("PutObject")[0];
    assert_eq!(put.h("x-amz-server-side-encryption"), Some("aws:kms"));
    assert_eq!(
        put.h("x-amz-server-side-encryption-aws-kms-key-id"),
        Some("kms-key")
    );
    assert_eq!(put.h("x-amz-acl"), Some("bucket-owner-full-control"));
    assert_eq!(put.h("x-amz-storage-class"), Some("STANDARD_IA"));
    assert_eq!(put.h("x-amz-request-payer"), Some("requester"));
    assert_eq!(put.h("content-type"), Some("text/csv"));
    assert_eq!(put.h("x-amz-meta-owner"), Some("me"));
    let create = &f.requests("CreateMultipartUpload")[0];
    assert_eq!(create.h("x-amz-server-side-encryption"), Some("aws:kms"));
    assert_eq!(create.h("content-type"), Some("text/csv"));
    for op in [
        "UploadPart",
        "CompleteMultipartUpload",
        "HeadObject",
        "GetObject",
    ] {
        let r = &f.requests(op)[0];
        // Encryption settings belong to the object, not to these calls.
        assert!(r.h("x-amz-server-side-encryption").is_none(), "{op}");
        assert!(r.h("x-amz-acl").is_none(), "{op}");
        assert_eq!(r.h("x-amz-request-payer"), Some("requester"), "{op}");
    }
    assert_eq!(f.requests("UploadPart").len(), 3);
}

#[tokio::test]
async fn sse_c_headers_everywhere_including_copy_sources() {
    let f = fake().await;
    let key = "0123456789abcdef0123456789abcdef";
    let fs = s3(
        &f,
        &[(
            "s3_additional_kwargs",
            map(&[
                ("SSECustomerAlgorithm", "AES256".into()),
                ("SSECustomerKey", key.into()),
            ]),
        )],
    );
    let w = WriteOptions::default();
    fs.pipe_file("b/k", Bytes::from_static(b"secret"), &w)
        .await
        .unwrap();
    fs.cat_file("b/k", ByteRange::Full).await.unwrap();
    fs.info("b/k").await.unwrap();
    fs.cp_file("b/k", "b/k2").await.unwrap();
    for op in ["PutObject", "GetObject", "HeadObject", "CopyObject"] {
        let r = &f.requests(op)[0];
        assert_eq!(
            r.h("x-amz-server-side-encryption-customer-algorithm"),
            Some("AES256"),
            "{op}"
        );
        assert_eq!(
            r.h("x-amz-server-side-encryption-customer-key"),
            Some("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY="),
            "{op}"
        );
        assert_eq!(
            r.h("x-amz-server-side-encryption-customer-key-md5"),
            Some("hRasmdxgYDKV3nvbahU1MA=="),
            "{op}"
        );
    }
    let copy = &f.requests("CopyObject")[0];
    assert_eq!(
        copy.h("x-amz-copy-source-server-side-encryption-customer-key"),
        Some("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=")
    );
    assert_eq!(
        copy.h("x-amz-copy-source-server-side-encryption-customer-algorithm"),
        Some("AES256")
    );
    assert_eq!(
        copy.h("x-amz-copy-source-server-side-encryption-customer-key-md5"),
        Some("hRasmdxgYDKV3nvbahU1MA==")
    );
}

#[tokio::test]
async fn payload_hash_modes() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    fs.pipe_file(
        "b/k",
        Bytes::from_static(b"hello"),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    // Plain HTTP: the body is signed (botocore).
    assert_eq!(
        f.requests("PutObject")[0].h("x-amz-content-sha256"),
        Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    let fs = s3(
        &f,
        &[(
            "config_kwargs",
            map(&[("s3", map(&[("payload_signing_enabled", false.into())]))]),
        )],
    );
    f.clear();
    fs.pipe_file(
        "b/k",
        Bytes::from_static(b"hello"),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        f.requests("PutObject")[0].h("x-amz-content-sha256"),
        Some("UNSIGNED-PAYLOAD")
    );
}

#[tokio::test]
async fn deletes_are_batched_and_strict() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    let w = WriteOptions::default();
    let mut paths = Vec::new();
    for i in 0..2500 {
        let p = format!("b/dir/{i:05}");
        f.store
            .lock()
            .objects
            .insert(p.clone(), (vec![1], HeaderMap::new()));
        paths.push(p);
    }
    fs.pipe_file("b/other", Bytes::from_static(b"x"), &w)
        .await
        .unwrap();
    paths.push("b/dir/missing".into());
    f.clear();
    let res = fs.rm_files(&paths).await;
    assert_eq!(res.len(), 2501);
    assert!(res[..2500].iter().all(Result::is_ok));
    assert_eq!(res[2500].as_ref().unwrap_err().kind(), ErrorKind::NotFound);
    let deletes = f.requests("DeleteObjects");
    assert_eq!(deletes.len(), 3, "1000 keys per DeleteObjects");
    assert!(deletes.iter().all(|d| d.h("content-md5").is_some()));
    // Existence was checked by listing, not with 2500 HEADs.
    assert!(f.requests("HeadObject").len() <= 1, "{:?}", f.ops().len());
    assert!(f.store.lock().objects.contains_key("b/other"));
    // Non-strict deletes are blind, like s3fs.
    let lax = s3(&f, &[("strict_delete", false.into())]);
    f.clear();
    lax.rm_file("b/never-existed").await.unwrap();
    assert_eq!(f.ops(), vec!["DeleteObject"]);
}

#[tokio::test]
async fn failed_multipart_upload_is_aborted() {
    let f = fake().await;
    let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
    f.faults
        .lock()
        .push(("UploadPart", 100, 403, "AccessDenied"));
    let err = fs
        .pipe_file(
            "b/big",
            Bytes::from(vec![0u8; 11 << 20]),
            &WriteOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied, "{err}");
    let ops = f.ops();
    assert!(ops.contains(&"AbortMultipartUpload"), "{ops:?}");
    assert!(!ops.contains(&"CompleteMultipartUpload"));
    assert!(f.store.lock().uploads.is_empty());
}

#[tokio::test]
async fn dropped_write_handle_aborts_its_upload() {
    let f = fake().await;
    let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
    let mut w = fs
        .open_write("b/partial", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(vec![0u8; 11 << 20])).await.unwrap();
    drop(w);
    for _ in 0..50 {
        if f.ops().contains(&"AbortMultipartUpload") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(f.ops().contains(&"AbortMultipartUpload"), "{:?}", f.ops());
    assert!(!f.store.lock().objects.contains_key("b/partial"));
}

#[tokio::test]
async fn throttling_is_retried_and_errors_are_mapped() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    fs.pipe_file("b/k", Bytes::from_static(b"v"), &WriteOptions::default())
        .await
        .unwrap();
    f.faults.lock().push(("GetObject", 2, 503, "SlowDown"));
    f.clear();
    assert_eq!(
        &fs.cat_file("b/k", ByteRange::Full).await.unwrap()[..],
        b"v"
    );
    assert_eq!(f.requests("GetObject").len(), 3);
    assert!(fs.stats().snapshot().retries >= 2);
    f.faults.lock().push(("HeadObject", 1, 403, "AccessDenied"));
    let e = fs.info("b/k").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(e.path(), Some("b/k"));
    f.faults.lock().push(("GetObject", 1, 404, "NoSuchBucket"));
    assert_eq!(
        fs.cat_file("b/k", ByteRange::Full)
            .await
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    f.faults
        .lock()
        .push(("PutObject", 1, 400, "EntityTooLarge"));
    let e = fs
        .pipe_file("b/k", Bytes::from_static(b"v"), &WriteOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io);
    assert!(
        e.details()
            .iter()
            .any(|d| matches!(d, fsfast_core::Detail::Errno(_))),
        "{e:?}"
    );
    // A copy answered "200 OK" with an <Error> body (S3 does this when an
    // error occurs after the response started) is an error, and retried
    // for InternalError.
    f.faults
        .lock()
        .push(("CopyObject", 1, 200, "InternalError"));
    f.clear();
    fs.cp_file("b/k", "b/k2").await.unwrap();
    assert_eq!(f.requests("CopyObject").len(), 2);
    f.faults.lock().push(("CopyObject", 1, 200, "AccessDenied"));
    let e = fs.cp_file("b/k", "b/k3").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn create_only_writes_and_probe() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
    fs.pipe_file("b/dir/x", Bytes::from_static(b"1"), &cn)
        .await
        .unwrap();
    // The probe ran once, next to the key, and cleaned up after itself.
    let puts = f.requests("PutObject");
    assert!(
        puts[0]
            .path
            .starts_with("/b/dir/.fsfast-conditional-write-probe-"),
        "{}",
        puts[0].path
    );
    assert_eq!(puts[1].h("if-none-match"), Some("*"));
    assert_eq!(f.store.lock().objects.len(), 1);
    f.clear();
    let e = fs
        .pipe_file("b/dir/x", Bytes::from_static(b"2"), &cn)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(f.ops(), vec!["PutObject"], "the probe is not repeated");
}

#[tokio::test]
async fn speculative_info_races_head_and_list() {
    let f = fake().await;
    let fs = s3(&f, &[("speculative_info", true.into())]);
    fs.pipe_file("b/d/f", Bytes::from_static(b"x"), &WriteOptions::default())
        .await
        .unwrap();
    f.clear();
    let d = fs.info("b/d").await.unwrap();
    assert!(d.is_dir());
    let mut ops = f.ops();
    ops.sort();
    assert_eq!(ops, vec!["HeadObject", "ListObjectsV2"]);
    let fi = fs.info("b/d/f").await.unwrap();
    assert!(fi.is_file());
    assert_eq!(
        fs.info("b/nope").await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn servers_ignoring_ranges_still_get_exact_bytes() {
    let f = fake().await;
    let fs = s3(&f, &[("request_size", Value::Int(1 << 20))]);
    let data = Bytes::from(
        (0..(3u32 << 20) + 5)
            .map(|i| (i % 253) as u8)
            .collect::<Vec<_>>(),
    );
    fs.pipe_file("b/norange.bin", data.clone(), &WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(
        fs.cat_file("b/norange.bin", ByteRange::Full).await.unwrap(),
        data
    );
    assert_eq!(
        fs.cat_file(
            "b/norange.bin",
            ByteRange::Bounded {
                start: 10,
                end: (2 << 20) + 7
            }
        )
        .await
        .unwrap(),
        data.slice(10..(2 << 20) + 7)
    );
    assert_eq!(
        fs.cat_file("b/norange.bin", ByteRange::Suffix(9))
            .await
            .unwrap(),
        data.slice(data.len() - 9..)
    );
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.bin");
    fs.get_file("b/norange.bin", &out).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), data);
    // And through a handle (each read_at cuts its window out of the body).
    let h = fs
        .open_read("b/norange.bin", &Default::default())
        .await
        .unwrap();
    assert_eq!(h.read_at(5, 100).await.unwrap(), data.slice(5..105));
}

#[tokio::test]
async fn servers_ignoring_if_none_match_make_create_only_unsupported() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
    let e = fs
        .pipe_file("b/ignorecond/x", Bytes::from_static(b"1"), &cn)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    // Nothing written, the probe object removed.
    assert!(f.store.lock().objects.is_empty());
    // Plain writes still work; the verdict is remembered (no new probe).
    f.clear();
    fs.pipe_file(
        "b/ignorecond/x",
        Bytes::from_static(b"1"),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        fs.open_write("b/other", &cn).await.unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(f.ops(), vec!["PutObject"]);
}

#[tokio::test]
async fn multipart_retries_parts_and_complete_errors_in_200_bodies() {
    let f = fake().await;
    let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
    let data: Vec<u8> = (0..(11u32 << 20)).map(|i| (i % 251) as u8).collect();
    // One part fails transiently, and CompleteMultipartUpload answers
    // "200 OK" with an <Error> body (S3 does this when the failure happens
    // after the response started): both are retried, nothing else is.
    f.faults
        .lock()
        .push(("UploadPart", 1, 500, "InternalError"));
    f.faults
        .lock()
        .push(("CompleteMultipartUpload", 1, 200, "InternalError"));
    fs.pipe_file("b/big", Bytes::from(data.clone()), &WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(f.requests("CreateMultipartUpload").len(), 1);
    assert_eq!(f.requests("UploadPart").len(), 4, "3 parts + 1 retry");
    assert_eq!(f.requests("CompleteMultipartUpload").len(), 2);
    assert!(!f.ops().contains(&"AbortMultipartUpload"));
    assert_eq!(f.store.lock().objects["b/big"].0, data);
    // A non-retryable error in a 200 body fails the upload and aborts it.
    f.clear();
    f.faults
        .lock()
        .push(("CompleteMultipartUpload", 1, 200, "InvalidPart"));
    let e = fs
        .pipe_file("b/big2", Bytes::from(data), &WriteOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io, "{e}");
    assert_eq!(f.requests("CompleteMultipartUpload").len(), 1);
    assert!(f.ops().contains(&"AbortMultipartUpload"));
    assert!(!f.store.lock().objects.contains_key("b/big2"));
}

#[tokio::test]
async fn multipart_boundaries() {
    let f = fake().await;
    let part = 5usize << 20;
    let fs = s3(&f, &[("part_size", Value::Int(part as i64))]);
    // Exactly one part: a single PutObject, through a handle too.
    for (name, len) in [("b/exact", part), ("b/empty", 0)] {
        f.clear();
        let mut w = fs.open_write(name, &WriteOptions::default()).await.unwrap();
        if len > 0 {
            // Written in uneven pieces.
            let d = vec![7u8; len];
            w.write(Bytes::copy_from_slice(&d[..1000])).await.unwrap();
            w.write(Bytes::copy_from_slice(&d[1000..])).await.unwrap();
        }
        w.close().await.unwrap();
        assert_eq!(f.ops(), vec!["PutObject"], "{name}");
        assert_eq!(f.store.lock().objects[name].0.len(), len);
    }
    // One byte more: two parts, the second of one byte.
    f.clear();
    let d: Vec<u8> = (0..part + 1).map(|i| (i % 253) as u8).collect();
    let mut w = fs
        .open_write("b/plus1", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(d.clone())).await.unwrap();
    w.close().await.unwrap();
    let parts = f.requests("UploadPart");
    assert_eq!(parts.len(), 2);
    let mut sizes: Vec<usize> = parts.iter().map(|p| p.body.len()).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![1, part]);
    assert_eq!(f.store.lock().objects["b/plus1"].0, d);
    // pipe_file of exactly one part is one PutObject as well.
    f.clear();
    fs.pipe_file(
        "b/pipe-exact",
        Bytes::from(vec![1u8; part]),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(f.ops(), vec!["PutObject"]);
}

/// Handles and filesystems may be `{:?}`-printed by applications (and by
/// `tracing` fields): neither the environment's secrets nor the shared
/// credentials file's contents may show up.
#[tokio::test]
async fn debug_output_never_contains_secrets() {
    let f = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let creds_file = dir.path().join("credentials");
    std::fs::write(
        &creds_file,
        "[other]\naws_access_key_id = AKFILE\naws_secret_access_key = FILESECRET-abc\naws_session_token = FILETOKEN-abc\n",
    )
    .unwrap();
    let env = Env::from_map([
        ("AWS_ACCESS_KEY_ID", "AKENV"),
        ("AWS_SECRET_ACCESS_KEY", "ENVSECRET-xyz"),
        ("AWS_SESSION_TOKEN", "ENVTOKEN-xyz"),
        ("AWS_SHARED_CREDENTIALS_FILE", creds_file.to_str().unwrap()),
        ("AWS_CONFIG_FILE", "/nonexistent"),
        ("AWS_EC2_METADATA_DISABLED", "true"),
    ]);
    let mut o = Options::new();
    o.insert("endpoint_url".into(), Value::from(f.base.as_str()));
    o.insert("part_size".into(), Value::Int(5 << 20));
    o.insert(
        "s3_additional_kwargs".into(),
        map(&[
            ("SSECustomerAlgorithm", Value::from("AES256")),
            (
                "SSECustomerKey",
                Value::from("01234567890123456789012345678901"),
            ),
        ]),
    );
    let fs = S3FileSystem::with_options(S3Options::parse_with_env(o, env).unwrap());
    fs.pipe_file("b/k", Bytes::from_static(b"v"), &WriteOptions::default())
        .await
        .unwrap();
    let r = fs.open_read("b/k", &Default::default()).await.unwrap();
    let mut w = fs
        .open_write("b/w", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(vec![0u8; 6 << 20])).await.unwrap();
    let printed = format!("{fs:?}\n{r:?}\n{w:?}\n{:?}", fs.options());
    w.abort().await.unwrap();
    for secret in [
        "ENVSECRET-xyz",
        "ENVTOKEN-xyz",
        "FILESECRET-abc",
        "FILETOKEN-abc",
        "01234567890123456789012345678901",
        // base64 of the SSE-C key.
        "MDEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIzNDU2Nzg5MDE=",
    ] {
        assert!(!printed.contains(secret), "{secret} leaked in Debug output");
    }
}

#[tokio::test]
async fn conditional_write_conflicts_are_retried() {
    let f = fake().await;
    let fs = s3(&f, &[("probe_conditional_writes", false.into())]);
    let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
    // S3 answers 409 ConditionalRequestConflict when a conditional write
    // races another write of the key; it was not applied, retry it.
    f.faults
        .lock()
        .push(("PutObject", 1, 409, "ConditionalRequestConflict"));
    fs.pipe_file("b/c", Bytes::from_static(b"1"), &cn)
        .await
        .unwrap();
    assert_eq!(f.requests("PutObject").len(), 2);
    // The retry of a lost race is then refused as existing.
    f.faults
        .lock()
        .push(("PutObject", 1, 409, "ConditionalRequestConflict"));
    let e = fs
        .pipe_file("b/c", Bytes::from_static(b"2"), &cn)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
}

/// s3fs merges `s3_additional_kwargs` under each call's own arguments
/// (`kw = s3_additional_kwargs.copy(); kw.update(kwargs)`): put_file's
/// guessed ContentType, `WriteOptions` content type / metadata and other
/// per-call headers win, and a call's Metadata replaces the whole map.
#[tokio::test]
async fn call_arguments_override_additional_kwargs() {
    let f = fake().await;
    let fs = s3(
        &f,
        &[(
            "s3_additional_kwargs",
            map(&[
                ("ContentType", "application/x-default".into()),
                ("Metadata", map(&[("fsonly", "1".into())])),
                ("ACL", "private".into()),
            ]),
        )],
    );
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("d.json");
    std::fs::write(&local, b"{}").unwrap();
    fs.put_file(&local, "b/d.json", &WriteOptions::default())
        .await
        .unwrap();
    let put = &f.requests("PutObject")[0];
    assert_eq!(put.h("content-type"), Some("application/json"));
    // Arguments the call does not set still come from the kwargs.
    assert_eq!(put.h("x-amz-meta-fsonly"), Some("1"));
    assert_eq!(put.h("x-amz-acl"), Some("private"));
    f.clear();
    let mut meta = BTreeMap::new();
    meta.insert("callonly".to_owned(), "2".to_owned());
    let w = WriteOptions {
        content_type: Some("text/csv".into()),
        metadata: meta,
        ..WriteOptions::default()
    };
    fs.pipe_file("b/k", Bytes::from_static(b"a"), &w)
        .await
        .unwrap();
    let put = &f.requests("PutObject")[0];
    assert_eq!(put.h("content-type"), Some("text/csv"));
    assert_eq!(put.h("x-amz-meta-callonly"), Some("2"));
    assert!(put.h("x-amz-meta-fsonly").is_none());
    // Per-call extras still override both.
    f.clear();
    let mut extra = BTreeMap::new();
    extra.insert("ContentType".to_owned(), Value::from("text/x-extra"));
    let w = WriteOptions {
        content_type: Some("text/csv".into()),
        extra,
        ..WriteOptions::default()
    };
    fs.pipe_file("b/k", Bytes::from_static(b"a"), &w)
        .await
        .unwrap();
    let put = &f.requests("PutObject")[0];
    assert_eq!(put.h("content-type"), Some("text/x-extra"));
    assert_eq!(put.h("x-amz-meta-fsonly"), Some("1"));
}

/// An 'ab' append of a small object downloads it and rewrites it: that
/// download must carry the per-call parameters (an SSE-C key or
/// RequestPayer passed only in `WriteOptions.extra`), as the HEAD does.
#[tokio::test]
async fn small_append_download_uses_per_call_parameters() {
    let f = fake().await;
    let fs = s3(&f, &[]);
    let key = "0123456789abcdef0123456789abcdef";
    let mut extra = BTreeMap::new();
    extra.insert("SSECustomerAlgorithm".to_owned(), Value::from("AES256"));
    extra.insert("SSECustomerKey".to_owned(), Value::from(key));
    extra.insert("RequestPayer".to_owned(), Value::from("requester"));
    let w = WriteOptions {
        extra: extra.clone(),
        ..WriteOptions::default()
    };
    fs.pipe_file("b/k", Bytes::from_static(b"hello "), &w)
        .await
        .unwrap();
    f.clear();
    let a = WriteOptions {
        mode: WriteMode::Append,
        extra,
        ..WriteOptions::default()
    };
    fs.pipe_file("b/k", Bytes::from_static(b"world"), &a)
        .await
        .unwrap();
    for op in ["HeadObject", "GetObject", "PutObject"] {
        let r = &f.requests(op)[0];
        assert_eq!(
            r.h("x-amz-server-side-encryption-customer-key"),
            Some("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY="),
            "{op}"
        );
        assert_eq!(r.h("x-amz-request-payer"), Some("requester"), "{op}");
    }
    assert_eq!(&f.store.lock().objects["b/k"].0[..], b"hello world");
}

/// A multipart server-side copy is several reads of the source: every
/// `UploadPartCopy` is pinned to the ETag the copy started from
/// (s3transfer's `CopySourceIfMatch`), so a source overwritten in the middle
/// of the copy fails it instead of producing an object that never existed
/// (and `mv` then keeps the source).
#[tokio::test]
async fn multipart_copies_are_pinned_to_the_source_etag() {
    let f = fake().await;
    let fs = s3(
        &f,
        &[
            ("copy_threshold", Value::Int(6 << 20)),
            ("copy_part_size", Value::Int(5 << 20)),
            ("max_concurrency", Value::Int(1)),
        ],
    );
    let a = vec![b'A'; 12 << 20];
    f.store
        .lock()
        .objects
        .insert("b/src".into(), (a.clone(), HeaderMap::new()));
    fs.cp_file("b/src", "b/ok").await.unwrap();
    let parts = f.requests("UploadPartCopy");
    assert_eq!(parts.len(), 3);
    let etag = etag_of(&a);
    assert!(
        parts
            .iter()
            .all(|p| p.h("x-amz-copy-source-if-match") == Some(etag.as_str()))
    );
    assert_eq!(f.store.lock().objects["b/ok"].0, a);

    // Overwritten after the first part: the copy (and the move) fail.
    for mv in [false, true] {
        f.clear();
        f.store.lock().overwrite_after_part_copy = Some(("b/src".into(), vec![b'B'; 12 << 20]));
        let res = if mv {
            fs.mv_file("b/src", "b/mixed").await
        } else {
            fs.cp_file("b/src", "b/mixed").await
        };
        let err = res.unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PreconditionFailed, "{err}");
        let st = f.store.lock();
        assert!(!st.objects.contains_key("b/mixed"));
        assert!(st.objects.contains_key("b/src"), "mv kept the source");
        assert!(st.uploads.is_empty(), "the upload was aborted");
        drop(st);
        assert!(f.ops().contains(&"AbortMultipartUpload"));
        // Back to the original for the next round.
        f.store
            .lock()
            .objects
            .insert("b/src".into(), (a.clone(), HeaderMap::new()));
    }

    // An append copies the existing object into the first part(s): pinned
    // to the version its HEAD saw.
    f.clear();
    let opts = WriteOptions {
        mode: WriteMode::Append,
        ..WriteOptions::default()
    };
    let mut w = fs.open_write("b/src", &opts).await.unwrap();
    w.write(Bytes::from_static(b"tail")).await.unwrap();
    f.store
        .lock()
        .objects
        .insert("b/src".into(), (vec![b'B'; 6 << 20], HeaderMap::new()));
    let err = w.close().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PreconditionFailed, "{err}");
    let copies = f.requests("UploadPartCopy");
    assert_eq!(
        copies[0].h("x-amz-copy-source-if-match"),
        Some(etag.as_str())
    );
    assert_eq!(f.store.lock().objects["b/src"].0, vec![b'B'; 6 << 20]);
}

/// Object data carries a Content-MD5 (botocore sends a CRC32 by default):
/// S3 refuses uploads to Object Lock buckets with a retention period, or
/// with ObjectLock* parameters, without one. `request_checksum_calculation
/// = "when_required"` turns it off, as in botocore.
#[tokio::test]
async fn object_data_carries_content_md5() {
    use md5::{Digest, Md5};
    let md5 = |d: &[u8]| fsfast_text::base64::STANDARD.encode(Md5::digest(d));
    let f = fake().await;
    let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
    let w = WriteOptions::default();
    fs.pipe_file("b/small", Bytes::from_static(b"hello"), &w)
        .await
        .unwrap();
    fs.pipe_file("b/empty", Bytes::new(), &w).await.unwrap();
    let big: Vec<u8> = (0..(11u32 << 20)).map(|i| (i % 251) as u8).collect();
    fs.pipe_file("b/big", Bytes::from(big.clone()), &w)
        .await
        .unwrap();
    let puts = f.requests("PutObject");
    assert_eq!(puts[0].h("content-md5"), Some(md5(b"hello").as_str()));
    assert_eq!(puts[1].h("content-md5"), Some(md5(b"").as_str()));
    let parts = f.requests("UploadPart");
    assert_eq!(parts.len(), 3);
    for p in &parts {
        assert_eq!(p.h("content-md5"), Some(md5(&p.body).as_str()));
    }
    // Not on calls without object data.
    for op in ["CreateMultipartUpload", "CompleteMultipartUpload"] {
        assert!(f.requests(op)[0].h("content-md5").is_none(), "{op}");
    }
    assert_eq!(f.store.lock().objects["b/big"].0, big);
    // Opt out: Config, or the environment variable.
    let from_env = {
        let mut o = Options::new();
        o.insert("endpoint_url".into(), Value::from(f.base.as_str()));
        o.insert("key".into(), Value::from("AK"));
        o.insert("secret".into(), Value::from("SK"));
        S3FileSystem::with_options(
            S3Options::parse_with_env(
                o,
                Env::from_map([
                    ("AWS_EC2_METADATA_DISABLED", "true"),
                    ("AWS_REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED"),
                ]),
            )
            .unwrap(),
        )
    };
    let from_config = s3(
        &f,
        &[(
            "config_kwargs",
            map(&[("request_checksum_calculation", "when_required".into())]),
        )],
    );
    for fs in [from_env, from_config] {
        f.clear();
        fs.pipe_file("b/small", Bytes::from_static(b"hello"), &w)
            .await
            .unwrap();
        assert!(f.requests("PutObject")[0].h("content-md5").is_none());
    }
    let bad = S3Options::parse_with_env(
        {
            let mut o = Options::new();
            o.insert(
                "config_kwargs".into(),
                map(&[("request_checksum_calculation", "sometimes".into())]),
            );
            o
        },
        Env::from_map([("AWS_EC2_METADATA_DISABLED", "true")]),
    );
    assert_eq!(bad.unwrap_err().kind(), ErrorKind::InvalidInput);
}

// ---- Lost responses ----------------------------------------------------
//
// "Error after effect" (DST_PLAN sections 4.5 and 7): the fake applies the
// request in full, then the response is lost (connection dropped before or
// in the middle of the response, or a 500 although the request committed).
// The fake has ground truth, so these tests check the exactly-once oracle:
// no duplicated side effect, no leaked multipart upload, and the outcome the
// client reports agrees with what the server really did. Where the outcome
// is ambiguous by nature (create-only writes, decision 3 of DST_PLAN
// section 14) the test accepts either answer but still checks the state.

const LOST: [Lost; 3] = [Lost::BeforeResponse, Lost::MidBody, Lost::ServerError];

fn multipart_data() -> Bytes {
    Bytes::from(
        (0..(11u32 << 20))
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn lost_put_object_response_is_retried_without_side_effects() {
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[]);
        f.lost.lock().push(("PutObject", 1, how));
        fs.pipe_file(
            "b/k",
            Bytes::from_static(b"payload"),
            &WriteOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        let puts = f.requests("PutObject").len();
        assert!((1..=2).contains(&puts), "{how:?}: {puts} PutObject");
        let st = f.store.lock();
        assert_eq!(st.objects["b/k"].0, b"payload", "{how:?}");
        assert_eq!(st.objects.len(), 1, "{how:?}");
    }
}

// spec: none
// fsfast's own rule (docs/DST_PLAN.md section 14, decision 3): a create-only
// write is retried only when the service refused it. After a lost response
// nobody knows whether the object was created, and a retry would meet it
// and report the caller's own write as `AlreadyExists`: to a caller using
// the write as a lock, that is losing a lock it holds. So the write is sent
// once and the error says the outcome is unknown.
#[tokio::test]
async fn lost_create_only_put_is_not_retried_and_never_already_exists() {
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[("probe_conditional_writes", false.into())]);
        let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
        f.lost.lock().push(("PutObject", 1, how));
        let e = fs
            .pipe_file("b/c", Bytes::from_static(b"mine"), &cn)
            .await
            .expect_err("the response was lost");
        assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{how:?}: {e}");
        assert!(!e.is_retryable(), "{how:?}: {e}");
        assert!(e.to_string().contains("unknown"), "{how:?}: {e}");
        assert_eq!(f.requests("PutObject").len(), 1, "{how:?}");
        assert_eq!(f.store.lock().objects["b/c"].0, b"mine", "{how:?}");

        // The same through a write handle.
        let f = fake().await;
        let fs = s3(&f, &[("probe_conditional_writes", false.into())]);
        f.lost.lock().push(("PutObject", 1, how));
        let mut w = fs.open_write("b/c", &cn).await.unwrap();
        w.write(Bytes::from_static(b"mine")).await.unwrap();
        let e = w.close().await.expect_err("the response was lost");
        assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{how:?}: {e}");
        assert_eq!(f.requests("PutObject").len(), 1, "{how:?}");
    }
}

// spec: none
// The other half of the rule: a throttle is the service refusing the
// request (429, or S3's 503 `SlowDown`), so nothing was created and the
// write is retried like any other. A real conflict is still reported.
#[tokio::test]
async fn throttled_create_only_put_is_retried() {
    let f = fake().await;
    let fs = s3(&f, &[("probe_conditional_writes", false.into())]);
    let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
    f.faults.lock().push(("PutObject", 1, 503, "SlowDown"));
    fs.pipe_file("b/c", Bytes::from_static(b"mine"), &cn)
        .await
        .unwrap();
    assert_eq!(f.requests("PutObject").len(), 2);
    assert_eq!(f.store.lock().objects["b/c"].0, b"mine");
    let e = fs
        .pipe_file("b/c", Bytes::from_static(b"other"), &cn)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{e}");
    assert_eq!(f.store.lock().objects["b/c"].0, b"mine");
}

#[tokio::test]
async fn lost_upload_part_response_is_retried_without_side_effects() {
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
        let data = multipart_data();
        f.lost.lock().push(("UploadPart", 1, how));
        fs.pipe_file("b/big", data.clone(), &WriteOptions::default())
            .await
            .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        let st = f.store.lock();
        assert_eq!(st.objects["b/big"].0, data, "{how:?}");
        assert!(st.uploads.is_empty(), "{how:?}: leaked uploads");
    }
}

/// `CreateMultipartUpload` is a POST that creates server state. If its
/// response is lost and the request is retried, the first upload exists on
/// the server but the client never learns its id: nothing aborts it.
#[tokio::test]
#[ignore = "F-mock-002 (docs/dst/findings.md): a retried CreateMultipartUpload orphans the first upload"]
async fn lost_create_multipart_response_leaks_no_upload() {
    let mut failures = Vec::new();
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
        let data = multipart_data();
        f.lost.lock().push(("CreateMultipartUpload", 1, how));
        let r = fs
            .pipe_file("b/big", data.clone(), &WriteOptions::default())
            .await;
        let st = f.store.lock();
        if r.is_ok() {
            assert_eq!(st.objects["b/big"].0, data, "{how:?}");
        }
        if !st.uploads.is_empty() {
            failures.push(format!(
                "{how:?}: {} multipart upload(s) left behind (result {r:?}, {} CreateMultipartUpload sent)",
                st.uploads.len(),
                f.requests("CreateMultipartUpload").len()
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// S3 completed the upload but the answer was lost: the object exists with
/// the caller's bytes. The retry of `CompleteMultipartUpload` then gets
/// `NoSuchUpload` (the upload is gone because it was completed). The client
/// must not report the committed write as failed.
#[tokio::test]
async fn lost_complete_multipart_response_keeps_the_committed_write() {
    let mut failures = Vec::new();
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
        let data = multipart_data();
        f.lost.lock().push(("CompleteMultipartUpload", 1, how));
        let r = fs
            .pipe_file("b/big", data.clone(), &WriteOptions::default())
            .await;
        let stored = f.store.lock().objects.get("b/big").map(|o| o.0.clone());
        assert_eq!(
            stored.as_deref(),
            Some(&data[..]),
            "{how:?}: the object was committed"
        );
        if let Err(e) = r {
            failures.push(format!(
                "{how:?}: committed write reported as {:?}: {e} (ops {:?})",
                e.kind(),
                f.ops()
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The other side of F-mock-001: a `NoSuchUpload` from
/// `CompleteMultipartUpload` that is *not* our own commit (the upload was
/// aborted or expired; the key is missing or holds other bytes) is still
/// reported as a failure after the verifying `HEAD`.
#[tokio::test]
async fn genuine_no_such_upload_on_complete_is_reported() {
    for existing in [None, Some(b"other bytes".to_vec())] {
        let f = fake().await;
        let fs = s3(&f, &[("part_size", Value::Int(5 << 20))]);
        if let Some(d) = &existing {
            f.store
                .lock()
                .objects
                .insert("b/big".into(), (d.clone(), HeaderMap::new()));
        }
        f.faults
            .lock()
            .push(("CompleteMultipartUpload", 1, 404, "NoSuchUpload"));
        let e = fs
            .pipe_file("b/big", multipart_data(), &WriteOptions::default())
            .await
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::NotFound, "{existing:?}: {e}");
        let ops = f.ops();
        assert!(ops.contains(&"HeadObject"), "{ops:?}");
        assert_eq!(
            f.store.lock().objects.get("b/big").map(|o| o.0.clone()),
            existing,
            "the key is untouched"
        );
    }
}

#[tokio::test]
async fn lost_delete_responses_are_retried_and_succeed() {
    for how in LOST {
        for strict in [true, false] {
            let f = fake().await;
            let fs = s3(&f, &[("strict_delete", strict.into())]);
            let w = WriteOptions::default();
            fs.pipe_file("b/d", Bytes::from_static(b"x"), &w)
                .await
                .unwrap();
            f.lost.lock().push(("DeleteObject", 1, how));
            fs.rm_file("b/d")
                .await
                .unwrap_or_else(|e| panic!("{how:?} strict={strict}: {e}"));
            assert!(f.store.lock().objects.is_empty());
            // Batched deletes.
            for i in 0..3 {
                fs.pipe_file(&format!("b/m{i}"), Bytes::from_static(b"x"), &w)
                    .await
                    .unwrap();
            }
            f.lost.lock().push(("DeleteObjects", 1, how));
            let paths: Vec<String> = (0..3).map(|i| format!("b/m{i}")).collect();
            for (p, r) in paths.iter().zip(fs.rm_files(&paths).await) {
                r.unwrap_or_else(|e| panic!("{how:?} strict={strict} {p}: {e}"));
            }
            assert!(f.store.lock().objects.is_empty(), "{how:?}");
        }
    }
}

#[tokio::test]
async fn lost_copy_responses_are_retried_and_mv_completes() {
    for how in LOST {
        let f = fake().await;
        let fs = s3(&f, &[]);
        fs.pipe_file(
            "b/src",
            Bytes::from_static(b"data"),
            &WriteOptions::default(),
        )
        .await
        .unwrap();
        f.lost.lock().push(("CopyObject", 1, how));
        fs.cp_file("b/src", "b/dst")
            .await
            .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        f.lost.lock().push(("CopyObject", 1, how));
        f.lost.lock().push(("DeleteObject", 1, how));
        fs.mv_file("b/src", "b/moved")
            .await
            .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        let st = f.store.lock();
        let keys: Vec<_> = st.objects.keys().cloned().collect();
        assert_eq!(keys, ["b/dst", "b/moved"], "{how:?}");
        assert!(st.objects.values().all(|o| o.0 == b"data"));
    }
}

/// Reads cut mid-body are retried and return exactly the stored bytes,
/// never a short buffer as success.
#[tokio::test]
async fn reads_cut_mid_body_return_exact_bytes() {
    let f = fake().await;
    let fs = s3(&f, &[("request_size", Value::Int(1 << 20))]);
    let w = WriteOptions::default();
    let big = Bytes::from((0..(3u32 << 20) + 5).map(|i| i as u8).collect::<Vec<_>>());
    fs.pipe_file("b/small", Bytes::from_static(b"0123456789"), &w)
        .await
        .unwrap();
    fs.pipe_file("b/big", big.clone(), &w).await.unwrap();
    for how in [Lost::BeforeResponse, Lost::MidBody] {
        f.lost.lock().push(("GetObject", 1, how));
        assert_eq!(
            &fs.cat_file("b/small", ByteRange::Full).await.unwrap()[..],
            b"0123456789",
            "{how:?}"
        );
        f.lost.lock().push(("GetObject", 2, how));
        assert_eq!(
            fs.cat_file("b/big", ByteRange::Full).await.unwrap(),
            big,
            "{how:?}"
        );
        f.lost.lock().push(("GetObject", 1, how));
        let h = fs
            .open_read("b/big", &fsfast_core::ReadOptions::default())
            .await
            .unwrap();
        let got = h.read_at(1 << 20, 100_000).await.unwrap();
        assert_eq!(got, big.slice((1 << 20)..(1 << 20) + 100_000), "{how:?}");
    }
}

/// `read_range` is one GET that returns the bytes and the object's
/// metadata; that metadata, passed back as `ReadOptions::known`, opens a
/// handle without a HEAD, pinned to the version the GET saw.
#[tokio::test]
async fn read_range_is_one_get_and_its_info_opens_without_a_head() {
    use fsfast_core::ReadOptions;
    let f = fake().await;
    let fs = s3(&f, &[("request_size", Value::Int(1 << 20))]);
    let w = WriteOptions::default();
    let big = Bytes::from((0..(5u32 << 20) + 7).map(|i| i as u8).collect::<Vec<_>>());
    fs.pipe_file("b/big", big.clone(), &w).await.unwrap();
    let etag = etag_of(&big);
    let head_info = fs.info("b/big").await.unwrap();
    f.clear();

    // A bounded range: one GET, no HEAD, full size and ETag in the info.
    let r = fs
        .read_range(
            "b/big",
            ByteRange::Bounded {
                start: 10,
                end: 1000,
            },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(f.ops(), vec!["GetObject"]);
    ledger::gate("s3.read_range.small.requests", f.ops().len() as u64);
    assert_eq!(r.range, 10..1000);
    assert_eq!(r.data, big.slice(10..1000));
    assert_eq!(r.info.size, big.len() as u64);
    assert_eq!(r.info.version.as_deref(), Some(etag.as_str()));
    assert_eq!(r.info, head_info, "the info of a GET is the info of a HEAD");

    // Open from that info: no request at all, and reads are pinned.
    f.clear();
    let h = fs
        .open_read("b/big", &ReadOptions::default().with_known(r.info.clone()))
        .await
        .unwrap();
    assert!(f.ops().is_empty(), "known info must replace the HEAD");
    ledger::gate("s3.open_read.known.requests", f.ops().len() as u64);
    assert_eq!(h.size(), big.len() as u64);
    let tail = h.read_at(1000, big.len() - 1000).await.unwrap();
    assert_eq!(tail, big.slice(1000..));
    let gets = f.requests("GetObject");
    assert!(!gets.is_empty());
    assert!(gets.iter().all(|g| g.h("if-match") == Some(etag.as_str())));
    assert!(f.requests("HeadObject").is_empty());

    // Suffix and clamped ranges resolve against the real size.
    f.clear();
    let r = fs
        .read_range("b/big", ByteRange::Suffix(9), &ReadOptions::default())
        .await
        .unwrap();
    let n = big.len() as u64;
    assert_eq!(
        (r.range.clone(), &r.data[..]),
        (n - 9..n, &big[big.len() - 9..])
    );
    let r = fs
        .read_range(
            "b/big",
            ByteRange::Bounded {
                start: n - 4,
                end: n + 100,
            },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        (r.range.clone(), &r.data[..]),
        (n - 4..n, &big[big.len() - 4..])
    );
    assert_eq!(f.ops(), vec!["GetObject", "GetObject"]);

    // The whole object: first part, then the rest pinned to it. No HEAD,
    // and no byte is requested twice.
    f.clear();
    let r = fs
        .read_range("b/big", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(r.range, 0..n);
    assert_eq!(r.data, big);
    assert!(f.requests("HeadObject").is_empty());
    let gets = f.requests("GetObject");
    assert_eq!(gets.len(), 6);
    assert!(gets[0].h("if-match").is_none());
    assert!(
        gets[1..]
            .iter()
            .all(|g| g.h("if-match") == Some(etag.as_str()))
    );
    let mut asked: Vec<(u64, u64)> = gets
        .iter()
        .map(|g| {
            let r = g.h("range").unwrap().trim_start_matches("bytes=");
            let (a, b) = r.split_once('-').unwrap();
            (a.parse().unwrap(), b.parse::<u64>().unwrap() + 1)
        })
        .collect();
    asked.sort();
    assert_eq!(asked[0].0, 0);
    assert!(asked.windows(2).all(|w| w[0].1 == w[1].0), "{asked:?}");
    assert!(asked.last().unwrap().1 >= n);

    // Empty and missing objects take the generic path and behave like it.
    fs.pipe_file("b/empty", Bytes::new(), &w).await.unwrap();
    let r = fs
        .read_range("b/empty", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!((r.range, r.data.len(), r.info.size), (0..0, 0, 0));
    let e = fs
        .read_range("b/nope", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
}

/// Known metadata that is stale must not be trusted silently: the handle's
/// first read fails with `PreconditionFailed`, as for an object replaced
/// after a real open. Metadata that cannot pin (no ETag, unpinned open,
/// another path, a directory) is ignored and the HEAD is sent.
#[tokio::test]
async fn stale_or_unpinnable_known_info_is_never_trusted() {
    use fsfast_core::{FileInfo, ReadOptions};
    let f = fake().await;
    let fs = s3(&f, &[]);
    let w = WriteOptions::default();
    fs.pipe_file("b/k", Bytes::from_static(b"version one"), &w)
        .await
        .unwrap();
    let old = fs.info("b/k").await.unwrap();
    fs.pipe_file("b/k", Bytes::from_static(b"version 2!!"), &w)
        .await
        .unwrap();

    f.clear();
    let h = fs
        .open_read("b/k", &ReadOptions::default().with_known(old.clone()))
        .await
        .unwrap();
    assert!(f.ops().is_empty());
    let e = h.read_at(0, 11).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed);
    let mut dst = [0u8; 11];
    let e = h.read_at_into(0, &mut dst).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed);

    let mut no_etag = old.clone();
    no_etag.version = None;
    let ignored = [
        ("no etag", ReadOptions::default().with_known(no_etag)),
        (
            "unpinned",
            ReadOptions {
                pin_version: false,
                ..ReadOptions::default()
            }
            .with_known(old.clone()),
        ),
        (
            "other path",
            ReadOptions::default().with_known(FileInfo {
                name: "b/other".into(),
                ..old.clone()
            }),
        ),
        (
            "directory",
            ReadOptions::default().with_known(FileInfo::directory("b/k")),
        ),
    ];
    for (what, opts) in ignored {
        f.clear();
        let h = fs.open_read("b/k", &opts).await.unwrap();
        assert_eq!(f.ops(), vec!["HeadObject"], "{what}");
        assert_eq!(
            &h.read_at(0, 11).await.unwrap()[..],
            b"version 2!!",
            "{what}"
        );
    }
}

/// `read_at_into` returns the bytes `read_at` returns, through the same
/// pinned GETs, for single-request and parallel reads, at EOF, and when a
/// response is cut mid-body (the retry fills the destination again).
#[tokio::test]
async fn read_at_into_fills_the_destination_like_read_at() {
    use fsfast_core::ReadOptions;
    let f = fake().await;
    let fs = s3(&f, &[("request_size", Value::Int(1 << 20))]);
    let w = WriteOptions::default();
    let big = Bytes::from(
        (0..(5u32 << 20) + 7)
            .map(|i| (i * 7) as u8)
            .collect::<Vec<_>>(),
    );
    fs.pipe_file("b/big", big.clone(), &w).await.unwrap();
    let h = fs
        .open_read("b/big", &ReadOptions::default())
        .await
        .unwrap();
    assert!(h.fills_caller_buffers());
    let n = big.len();
    let cases = [
        (0usize, 10usize),
        (5, 1 << 20),
        (100, (2 << 20) + 1),
        (0, n),
        (n - 3, 100),
        (n, 10),
        (n + 5, 10),
        (7, 0),
    ];
    for (off, len) in cases {
        f.clear();
        let want = h.read_at(off as u64, len).await.unwrap();
        let plain = f.requests("GetObject").len();
        f.clear();
        let mut dst = vec![0xEEu8; len];
        let got = h.read_at_into(off as u64, &mut dst).await.unwrap();
        assert_eq!(got, want.len(), "offset {off} len {len}");
        assert_eq!(&dst[..got], &want[..], "offset {off} len {len}");
        assert!(
            dst[got..].iter().all(|b| *b == 0xEE),
            "offset {off} len {len}"
        );
        assert_eq!(
            f.requests("GetObject").len(),
            plain,
            "offset {off} len {len}"
        );
        assert!(
            f.requests("GetObject")
                .iter()
                .all(|g| g.h("if-match").is_some()),
            "offset {off} len {len}"
        );
    }
    for how in [Lost::BeforeResponse, Lost::MidBody] {
        f.lost.lock().push(("GetObject", 1, how));
        let mut dst = vec![0u8; 300_000];
        let got = h.read_at_into(1 << 20, &mut dst).await.unwrap();
        assert_eq!(got, dst.len(), "{how:?}");
        assert_eq!(&dst[..], &big[(1 << 20)..(1 << 20) + 300_000], "{how:?}");
    }
}

/// ADR-0004 step 4: with live hints (`TunedHints` + `HintsView`) the
/// filesystem's and a handle's `io_hints()` equal what the backend copied
/// before: the construction-time value, with an open-time `block_size`
/// replacing `request_size` (and `0` ignored).
#[tokio::test]
async fn live_hints_equal_the_copied_values() {
    use fsfast_core::{IoHints, ReadOptions};
    let f = fake().await;
    for (extra, rs, mc) in [
        (vec![], 8 << 20, 16),
        (
            vec![
                ("request_size", Value::Int(1 << 20)),
                ("max_concurrency", Value::Int(3)),
            ],
            1 << 20,
            3,
        ),
    ] {
        let fs = s3(&f, &extra);
        // What `with_options_in` built (and every handle copied) before.
        let old = IoHints {
            request_size: rs,
            max_concurrency: mc,
            coalesce_gap: 1 << 20,
            max_coalesced: (rs as u64).max(32 << 20),
        };
        assert_eq!(fs.io_hints(), old);
        fs.pipe_file(
            "b/h",
            Bytes::from_static(b"0123456789"),
            &WriteOptions::default(),
        )
        .await
        .unwrap();
        for (bs, want) in [(None, rs), (Some(0), rs), (Some(4096), 4096)] {
            let h = fs
                .open_read(
                    "b/h",
                    &ReadOptions {
                        block_size: bs,
                        ..ReadOptions::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                h.io_hints(),
                IoHints {
                    request_size: want,
                    ..old
                },
                "block_size {bs:?}"
            );
        }
    }
}
