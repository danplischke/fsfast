//! Lost responses ("error after effect", DST_PLAN sections 4.5 and 7)
//! against a stateful in-process Blob service model: the model applies each
//! request in full, then the reply is lost (connection dropped before or in
//! the middle of the reply) or replaced by a 500. The model has ground
//! truth, so the tests check the exactly-once oracle: no duplicated append,
//! no committed write reported as failed, and outcomes that agree with the
//! server state. Where the outcome is ambiguous by nature (create-only Put
//! Blob, Delete Blob; DST_PLAN section 14 decision 3) either answer is
//! accepted but the state is still checked. No services needed.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use common::mock::{Lost, Mock, Reply, Seen};
use fsfast_azure::AzureBlobFileSystem;
use fsfast_azure::connstr::DEVSTORE_ACCOUNT_KEY;
use fsfast_core::{ByteRange, ErrorKind, FileSystem, Options, Value, WriteMode, WriteOptions};
use parking_lot::Mutex;

/// How a reply is spoiled after the model applied the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Lost(Lost),
    /// A 500 although the request was applied.
    ServerError,
}

const FAULTS: [Fault; 3] = [
    Fault::Lost(Lost::BeforeResponse),
    Fault::Lost(Lost::MidBody),
    Fault::ServerError,
];

#[derive(Debug, Clone, Default)]
struct Blob {
    data: Vec<u8>,
    append: bool,
    /// Committed block list (ID, data), empty for Put Blob uploads.
    committed: Vec<(String, Vec<u8>)>,
    etag: u64,
}

#[derive(Default)]
struct Model {
    blobs: BTreeMap<String, Blob>,
    /// Uncommitted blocks per blob name.
    staged: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    next_etag: u64,
    /// Requests per operation that the model applied.
    applied: BTreeMap<&'static str, usize>,
    faults: Vec<(&'static str, usize, Fault)>,
}

impl Model {
    fn take_fault(&mut self, op: &str) -> Option<Fault> {
        let f = self
            .faults
            .iter_mut()
            .find(|(o, left, _)| *o == op && *left > 0)?;
        f.1 -= 1;
        Some(f.2)
    }

    fn etag(&mut self) -> u64 {
        self.next_etag += 1;
        self.next_etag
    }
}

fn props(r: Reply, b: &Blob) -> Reply {
    r.header("etag", &format!("\"0x{:X}\"", b.etag))
        .header("last-modified", "Tue, 24 Nov 2026 17:27:28 GMT")
        .header(
            "x-ms-blob-type",
            if b.append { "AppendBlob" } else { "BlockBlob" },
        )
}

fn xml_values(body: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    body.split(&open)
        .skip(1)
        .filter_map(|s| s.split(&close).next())
        .map(str::to_owned)
        .collect()
}

/// Precondition headers of a write against the current blob.
fn precondition(s: &Seen, cur: Option<&Blob>) -> Option<Reply> {
    if s.header("if-none-match") == Some("*") && cur.is_some() {
        return Some(Reply::azure_error(409, "BlobAlreadyExists"));
    }
    if let Some(m) = s.header("if-match") {
        let ok = cur.is_some_and(|b| m == format!("\"0x{:X}\"", b.etag));
        if !ok {
            return Some(Reply::azure_error(412, "ConditionNotMet"));
        }
    }
    None
}

/// Apply `s` to the model; returns the operation name and the true reply.
fn apply(m: &mut Model, s: &Seen) -> (&'static str, Reply) {
    let Some(name) = s.path.strip_prefix("/acct/c/") else {
        if s.param("comp").as_deref() == Some("list") {
            return (
                "list",
                Reply::new(200)
                    .header("content-type", "application/xml")
                    .body("<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults><Blobs></Blobs><NextMarker/></EnumerationResults>"),
            );
        }
        return ("container", Reply::new(200));
    };
    let name = fsfast_azure::path::unquote(name).into_owned();
    let comp = s.param("comp");
    let cur = m.blobs.get(&name).cloned();
    match (s.method.as_str(), comp.as_deref()) {
        ("PUT", None) if s.header("x-ms-copy-source").is_some() => {
            let src = s.header("x-ms-copy-source").unwrap();
            let src = src.rsplit_once("/acct/c/").unwrap().1;
            let src = fsfast_azure::path::unquote(src).into_owned();
            let Some(mut b) = m.blobs.get(&src).cloned() else {
                return ("copy", Reply::azure_error(404, "CannotVerifyCopySource"));
            };
            b.etag = m.etag();
            m.blobs.insert(name, b);
            (
                "copy",
                Reply::new(202)
                    .header("x-ms-copy-status", "success")
                    .header("x-ms-copy-id", "cid"),
            )
        }
        ("PUT", None) => {
            if let Some(r) = precondition(s, cur.as_ref()) {
                return ("put_blob", r);
            }
            let append = s.header("x-ms-blob-type") == Some("AppendBlob");
            let op = if append { "create_append" } else { "put_blob" };
            let etag = m.etag();
            let b = Blob {
                data: if append { Vec::new() } else { s.body.to_vec() },
                append,
                committed: Vec::new(),
                etag,
            };
            let r = props(Reply::new(201), &b);
            m.blobs.insert(name, b);
            (op, r)
        }
        ("PUT", Some("block")) => {
            let id = s.param("blockid").unwrap();
            m.staged
                .entry(name)
                .or_default()
                .insert(id, s.body.to_vec());
            ("put_block", Reply::new(201))
        }
        ("PUT", Some("blocklist")) => {
            if let Some(r) = precondition(s, cur.as_ref()) {
                return ("put_block_list", r);
            }
            let body = String::from_utf8_lossy(&s.body).into_owned();
            let staged = m.staged.get(&name).cloned().unwrap_or_default();
            let old: BTreeMap<String, Vec<u8>> = cur
                .map(|b| b.committed.into_iter().collect())
                .unwrap_or_default();
            let mut committed = Vec::new();
            // The model accepts the tags in document order; fsfast lists
            // `<Committed>` IDs first, then `<Latest>`.
            for id in xml_values(&body, "Committed") {
                let Some(d) = old.get(&id) else {
                    return (
                        "put_block_list",
                        Reply::azure_error(400, "InvalidBlockList"),
                    );
                };
                committed.push((id, d.clone()));
            }
            for id in xml_values(&body, "Latest") {
                let Some(d) = staged.get(&id).or_else(|| old.get(&id)) else {
                    return (
                        "put_block_list",
                        Reply::azure_error(400, "InvalidBlockList"),
                    );
                };
                committed.push((id, d.clone()));
            }
            let data = committed.iter().flat_map(|(_, d)| d.clone()).collect();
            let etag = m.etag();
            let b = Blob {
                data,
                append: false,
                committed,
                etag,
            };
            let r = props(Reply::new(201), &b);
            m.blobs.insert(name.clone(), b);
            m.staged.remove(&name);
            ("put_block_list", r)
        }
        ("PUT", Some("appendblock")) => {
            let Some(mut b) = cur else {
                return ("append", Reply::azure_error(404, "BlobNotFound"));
            };
            if let Some(pos) = s.header("x-ms-blob-condition-appendpos")
                && pos.parse::<usize>().unwrap() != b.data.len()
            {
                return (
                    "append",
                    Reply::azure_error(412, "AppendPositionConditionNotMet"),
                );
            }
            b.data.extend_from_slice(&s.body);
            b.etag = m.etag();
            let r = props(Reply::new(201), &b).header(
                "x-ms-blob-append-offset",
                &(b.data.len() - s.body.len()).to_string(),
            );
            m.blobs.insert(name, b);
            ("append", r)
        }
        ("GET", Some("blocklist")) => {
            let mut xml = String::from(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList><CommittedBlocks>",
            );
            for (id, d) in cur.map(|b| b.committed).unwrap_or_default() {
                xml.push_str(&format!(
                    "<Block><Name>{id}</Name><Size>{}</Size></Block>",
                    d.len()
                ));
            }
            xml.push_str("</CommittedBlocks><UncommittedBlocks/></BlockList>");
            (
                "get_block_list",
                Reply::new(200)
                    .header("content-type", "application/xml")
                    .body(xml),
            )
        }
        ("GET" | "HEAD", None) => {
            let op = if s.method == "HEAD" { "head" } else { "get" };
            let Some(b) = cur else {
                return (op, Reply::azure_error(404, "BlobNotFound"));
            };
            if s.method == "HEAD" {
                return (
                    op,
                    props(Reply::new(200), &b).header("content-length", &b.data.len().to_string()),
                );
            }
            let len = b.data.len();
            match s
                .header("x-ms-range")
                .or(s.header("range"))
                .and_then(|r| r.strip_prefix("bytes="))
            {
                Some(spec) if len > 0 => {
                    let (a, e) = spec.split_once('-').unwrap();
                    let a: usize = a.parse().unwrap();
                    if a >= len {
                        return (op, Reply::azure_error(416, "InvalidRange"));
                    }
                    let e = if e.is_empty() {
                        len - 1
                    } else {
                        e.parse::<usize>().unwrap().min(len - 1)
                    };
                    (
                        op,
                        props(Reply::new(206), &b)
                            .header("content-range", &format!("bytes {a}-{e}/{len}"))
                            .body(b.data[a..=e].to_vec()),
                    )
                }
                Some(_) => (op, Reply::azure_error(416, "InvalidRange")),
                None => (op, props(Reply::new(200), &b).body(b.data.clone())),
            }
        }
        ("DELETE", None) => {
            if m.blobs.remove(&name).is_some() {
                ("delete", Reply::new(202))
            } else {
                ("delete", Reply::azure_error(404, "BlobNotFound"))
            }
        }
        _ => ("other", Reply::azure_error(400, "UnsupportedHttpVerb")),
    }
}

struct World {
    model: Arc<Mutex<Model>>,
    fs: AzureBlobFileSystem,
    _mock: Mock,
}

/// Every injected fault must have fired, or the test proved nothing.
impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let m = self.model.lock();
        let left: Vec<_> = m.faults.iter().filter(|f| f.1 > 0).collect();
        assert!(left.is_empty(), "faults that never fired: {left:?}");
    }
}

impl World {
    async fn new(extra: &[(&str, Value)]) -> World {
        let model: Arc<Mutex<Model>> = Arc::default();
        let m2 = model.clone();
        let mock = Mock::start(move |s| {
            let mut m = m2.lock();
            let (op, reply) = apply(&mut m, s);
            if reply.status < 300 {
                *m.applied.entry(op).or_default() += 1;
            }
            match m.take_fault(op) {
                None => reply,
                Some(Fault::Lost(how)) => reply.lost(how),
                Some(Fault::ServerError) => Reply::azure_error(500, "InternalError"),
            }
        })
        .await;
        let mut o: Options = extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        o.insert("account_name".into(), Value::Str("acct".into()));
        o.insert(
            "account_key".into(),
            Value::Str(DEVSTORE_ACCOUNT_KEY.into()),
        );
        o.insert(
            "account_host".into(),
            Value::Str(format!("{}/acct", mock.url())),
        );
        let fs = AzureBlobFileSystem::from_options_with_env(o, &|_| None).unwrap();
        World {
            model,
            fs,
            _mock: mock,
        }
    }

    fn fault(&self, op: &'static str, times: usize, f: Fault) {
        self.model.lock().faults.push((op, times, f));
    }

    fn blob(&self, name: &str) -> Option<Vec<u8>> {
        self.model.lock().blobs.get(name).map(|b| b.data.clone())
    }

    fn names(&self) -> Vec<String> {
        self.model.lock().blobs.keys().cloned().collect()
    }
}

#[tokio::test]
async fn lost_put_blob_reply_is_retried_without_side_effects() {
    for f in FAULTS {
        let w = World::new(&[]).await;
        w.fault("put_blob", 1, f);
        w.fs.pipe_file(
            "c/a",
            Bytes::from_static(b"payload"),
            &WriteOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(w.blob("a").as_deref(), Some(&b"payload"[..]), "{f:?}");
        assert_eq!(w.names(), ["a"]);
    }
}

// spec: none
// fsfast's own rule (docs/DST_PLAN.md section 14, decision 3): a create-only
// Put Blob whose reply is lost is not sent again, because the retry would meet
// the blob the first attempt created and report the caller's own write as
// `AlreadyExists`. The error says the outcome is unknown; the blob holds
// exactly the caller's bytes.
#[tokio::test]
async fn lost_create_only_put_blob_is_not_retried_and_never_already_exists() {
    for f in FAULTS {
        let w = World::new(&[]).await;
        w.fault("put_blob", 1, f);
        let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
        let r =
            w.fs.pipe_file("c/n", Bytes::from_static(b"mine"), &cn)
                .await;
        let e = r.expect_err("the reply was lost");
        assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{f:?}: {e}");
        assert!(!e.is_retryable(), "{f:?}: {e}");
        assert!(e.to_string().contains("unknown"), "{f:?}: {e}");
        assert_eq!(w.blob("n").as_deref(), Some(&b"mine"[..]), "{f:?}");
    }
}

fn blocks_data() -> Bytes {
    Bytes::from((0..300_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>())
}

/// Block uploads: a lost reply to a Put Block or to the (plain or
/// create-only) Put Block List. A conditional commit that really committed
/// is recognised from the committed block list (`write.rs` documents this).
#[tokio::test]
async fn lost_block_upload_replies_keep_committed_writes() {
    let mut failures = Vec::new();
    for op in ["put_block", "put_block_list"] {
        for mode in [WriteMode::Overwrite, WriteMode::CreateNew] {
            for f in FAULTS {
                let w = World::new(&[("blocksize", Value::Int(100_000))]).await;
                let data = blocks_data();
                w.fault(op, 1, f);
                let opts = WriteOptions::default().with_mode(mode);
                let r = w.fs.pipe_file("c/big", data.clone(), &opts).await;
                let stored = w.blob("big");
                let ok = stored.as_deref() == Some(&data[..]);
                match (&r, ok) {
                    (Ok(()), true) => {}
                    (Ok(()), false) => failures.push(format!(
                        "{op} {mode:?} {f:?}: Ok but stored {:?} bytes",
                        stored.map(|s| s.len())
                    )),
                    (Err(e), true) => failures.push(format!(
                        "{op} {mode:?} {f:?}: committed write reported as {:?}: {e}",
                        e.kind()
                    )),
                    (Err(e), false) => failures.push(format!(
                        "{op} {mode:?} {f:?}: failed ({e}), stored {:?} bytes",
                        stored.map(|s| s.len())
                    )),
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Append Block whose reply is lost: the retry fails the append-position
/// condition and is recognised as applied. The blob must hold every byte
/// exactly once.
#[tokio::test]
async fn lost_append_block_reply_appends_exactly_once() {
    let mut failures = Vec::new();
    for op in ["create_append", "append"] {
        for f in FAULTS {
            let w = World::new(&[]).await;
            w.fault(op, 1, f);
            let opts = WriteOptions::default().with_mode(WriteMode::Append);
            let mut r = Ok(());
            let mut want = Vec::new();
            for round in 0..3u8 {
                let piece = vec![b'a' + round; 1000];
                want.extend_from_slice(&piece);
                let res = async {
                    let mut h = w.fs.open_write("c/log", &opts).await?;
                    h.write(Bytes::from(piece)).await?;
                    h.close().await
                }
                .await;
                if let Err(e) = res {
                    r = Err(e);
                    break;
                }
            }
            let stored = w.blob("log").unwrap_or_default();
            match &r {
                Ok(()) if stored == want => {}
                Ok(()) => failures.push(format!(
                    "{op} {f:?}: Ok but stored {} bytes (want {}): duplicated or lost append",
                    stored.len(),
                    want.len()
                )),
                Err(e) => failures.push(format!(
                    "{op} {f:?}: {:?} {e}, stored {} of {} bytes",
                    e.kind(),
                    stored.len(),
                    want.len()
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A delete whose reply is lost is retried and meets 404. Either answer is
/// accepted for now (the known false `NotFound`, DST_PLAN section 14
/// decision 3), but the blob must be gone.
#[tokio::test]
async fn lost_delete_reply_is_ambiguous_but_the_blob_is_gone() {
    for f in FAULTS {
        let w = World::new(&[]).await;
        w.fs.pipe_file("c/d", Bytes::from_static(b"x"), &WriteOptions::default())
            .await
            .unwrap();
        w.fault("delete", 1, f);
        let r = w.fs.rm_file("c/d").await;
        eprintln!("Delete Blob, {f:?}: {r:?}");
        if let Err(e) = r {
            assert_eq!(e.kind(), ErrorKind::NotFound, "{f:?}: {e}");
        }
        assert!(w.names().is_empty(), "{f:?}");
    }
}

#[tokio::test]
async fn lost_copy_reply_is_retried() {
    for f in FAULTS {
        let w = World::new(&[]).await;
        w.fs.pipe_file("c/s", Bytes::from_static(b"data"), &WriteOptions::default())
            .await
            .unwrap();
        w.fault("copy", 1, f);
        w.fs.cp_file("c/s", "c/t")
            .await
            .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(w.blob("t").as_deref(), Some(&b"data"[..]), "{f:?}");
        assert_eq!(w.blob("s").as_deref(), Some(&b"data"[..]), "{f:?}");
    }
}

/// Downloads cut mid-body are retried and return exactly the stored bytes.
#[tokio::test]
async fn reads_cut_mid_body_return_exact_bytes() {
    let w = World::new(&[]).await;
    let data = blocks_data();
    w.fs.pipe_file("c/r", data.clone(), &WriteOptions::default())
        .await
        .unwrap();
    for how in [Lost::BeforeResponse, Lost::MidBody] {
        w.fault("get", 1, Fault::Lost(how));
        assert_eq!(
            w.fs.cat_file("c/r", ByteRange::Full).await.unwrap(),
            data,
            "{how:?}"
        );
        w.fault("get", 1, Fault::Lost(how));
        assert_eq!(
            w.fs.cat_file(
                "c/r",
                ByteRange::Bounded {
                    start: 1000,
                    end: 150_000
                }
            )
            .await
            .unwrap(),
            data.slice(1000..150_000),
            "{how:?}"
        );
        w.fault("head", 1, Fault::Lost(how));
        assert_eq!(w.fs.info("c/r").await.unwrap().size, data.len() as u64);
    }
}
