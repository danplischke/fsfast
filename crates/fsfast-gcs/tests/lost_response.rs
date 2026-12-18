//! Lost responses ("error after effect", DST_PLAN sections 4.5 and 7)
//! against a stateful in-process GCS model: the model applies each request
//! in full, then the reply is lost (connection dropped before or in the
//! middle of the reply) or replaced by a 500. The model has ground truth, so
//! the tests check the exactly-once oracle: no duplicated side effect, no
//! committed write reported as failed, and outcomes that agree with the
//! server state. Where the outcome is ambiguous by nature (create-only
//! writes and deletes, DST_PLAN section 14 decision 3) either answer is
//! accepted but the state is still checked. No services needed.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use common::mock::{Lost, Mock, Reply, Seen};
use fsfast_core::{ByteRange, ErrorKind, FileSystem, Options, Value, WriteMode, WriteOptions};
use fsfast_gcs::{GCSFileSystem, GcsEnv, crc32c_b64};
use parking_lot::Mutex;
use serde_json::{Value as Json, json};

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

#[derive(Default)]
struct Session {
    name: String,
    data: Vec<u8>,
    done: Option<Json>,
}

#[derive(Default)]
struct Model {
    base: String,
    objects: BTreeMap<String, (Vec<u8>, u64)>,
    next_gen: u64,
    sessions: BTreeMap<u64, Session>,
    /// Idempotency tokens already executed, with the reply they got. GCS
    /// deduplicates retried requests carrying the same
    /// `x-goog-gcs-idempotency-token` when `honor_tokens` is set.
    tokens: BTreeMap<String, Reply>,
    honor_tokens: bool,
    /// (operation, times, fault).
    faults: Vec<(&'static str, usize, Fault)>,
}

impl Model {
    fn resource(&self, name: &str) -> Json {
        let (data, generation) = &self.objects[name];
        json!({
            "kind": "storage#object",
            "name": name,
            "bucket": "bkt",
            "size": data.len().to_string(),
            "generation": generation.to_string(),
            "metageneration": "1",
            "crc32c": crc32c_b64(crc32c::crc32c(data)),
            "contentType": "application/octet-stream",
            "updated": "2026-11-24T19:16:54.877Z",
            "timeCreated": "2026-11-24T19:16:54.877Z",
        })
    }

    fn commit(&mut self, name: &str, data: Vec<u8>) -> Json {
        self.next_gen += 1;
        self.objects.insert(name.to_owned(), (data, self.next_gen));
        self.resource(name)
    }

    fn take_fault(&mut self, op: &str) -> Option<Fault> {
        let f = self
            .faults
            .iter_mut()
            .find(|(o, left, _)| *o == op && *left > 0)?;
        f.1 -= 1;
        Some(f.2)
    }
}

fn not_found() -> Reply {
    Reply::gcs_error(404, "notFound", "No such object")
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// A media reply honouring a `Range: bytes=a-b` header.
fn ranged(s: &Seen, data: Vec<u8>) -> Reply {
    let crc = format!("crc32c={}", crc32c_b64(crc32c::crc32c(&data)));
    let Some(spec) = s.header("range").and_then(|r| r.strip_prefix("bytes=")) else {
        return Reply::new(200).header("x-goog-hash", &crc).body(data);
    };
    let (a, b) = spec.split_once('-').unwrap();
    let len = data.len();
    let a: usize = a.parse().unwrap();
    let b: usize = if b.is_empty() {
        len - 1
    } else {
        b.parse::<usize>().unwrap().min(len - 1)
    };
    Reply::new(206)
        .header("content-range", &format!("bytes {a}-{b}/{len}"))
        .body(data[a..=b].to_vec())
}

/// Apply `s` to the model; returns the operation name and the true reply.
fn apply(m: &mut Model, s: &Seen) -> (&'static str, Reply) {
    let token = s.header("x-goog-gcs-idempotency-token").map(str::to_owned);
    if m.honor_tokens
        && let Some(t) = &token
        && let Some(r) = m.tokens.get(t)
    {
        return ("dedup", r.clone());
    }
    let (op, reply) = apply_once(m, s);
    if let Some(t) = token {
        m.tokens.insert(t, reply.clone());
    }
    (op, reply)
}

fn apply_once(m: &mut Model, s: &Seen) -> (&'static str, Reply) {
    let path = s.path.as_str();
    if s.method == "POST" && path == "/upload/storage/v1/b/bkt/o" {
        let name = s.param("name").unwrap();
        match s.param("uploadType").as_deref() {
            Some("resumable") => {
                let id = m.sessions.len() as u64 + 1;
                m.sessions.insert(
                    id,
                    Session {
                        name,
                        ..Session::default()
                    },
                );
                let loc = format!("{}/session/{id}", m.base);
                return ("initiate", Reply::new(200).header("location", &loc));
            }
            Some("media") => {
                if s.param("ifGenerationMatch").as_deref() == Some("0")
                    && m.objects.contains_key(&name)
                {
                    return (
                        "upload",
                        Reply::gcs_error(412, "conditionNotMet", "Precondition failed"),
                    );
                }
                let obj = m.commit(&name, s.body.to_vec());
                return ("upload", Reply::json(200, obj));
            }
            other => panic!("unexpected uploadType {other:?}"),
        }
    }
    if s.method == "PUT"
        && let Some(id) = path.strip_prefix("/session/")
    {
        let id: u64 = id.parse().unwrap();
        let sess = m.sessions.get_mut(&id).expect("session");
        if let Some(done) = &sess.done {
            return ("status", Reply::json(200, done.clone()));
        }
        let cr = s.header("content-range").unwrap().to_owned();
        let (range, total) = cr.strip_prefix("bytes ").unwrap().split_once('/').unwrap();
        let mut op = "status";
        if range != "*" {
            op = "chunk";
            let a: usize = range.split_once('-').unwrap().0.parse().unwrap();
            // Strict GCS: a chunk must start at the persisted offset or
            // before it (overlap is skipped), never after (a gap).
            assert!(
                a <= sess.data.len(),
                "gap: chunk at {a}, have {}",
                sess.data.len()
            );
            let skip = sess.data.len() - a;
            if skip < s.body.len() {
                sess.data.extend_from_slice(&s.body[skip..]);
            }
        }
        if total != "*" && sess.data.len() == total.parse::<usize>().unwrap() {
            let (name, data) = (sess.name.clone(), sess.data.clone());
            let obj = m.commit(&name, data);
            m.sessions.get_mut(&id).unwrap().done = Some(obj.clone());
            let op = if op == "chunk" { "final_chunk" } else { op };
            return (op, Reply::json(200, obj));
        }
        let sess = &m.sessions[&id];
        let mut r = Reply::new(308);
        if !sess.data.is_empty() {
            r = r.header("range", &format!("bytes=0-{}", sess.data.len() - 1));
        }
        return (op, r);
    }
    if s.method == "GET"
        && let Some(rest) = path.strip_prefix("/download/storage/v1/b/bkt/o/")
    {
        let Some((data, _)) = m.objects.get(&decode(rest)) else {
            return ("get", not_found());
        };
        let data = data.clone();
        return ("get", ranged(s, data));
    }
    let Some(rest) = path.strip_prefix("/storage/v1/b/bkt/o/") else {
        if s.method == "GET" && path == "/storage/v1/b/bkt/o" {
            let items: Vec<Json> = m.objects.keys().map(|k| m.resource(k)).collect();
            return (
                "list",
                Reply::json(200, json!({"kind": "storage#objects", "items": items})),
            );
        }
        return (
            "other",
            Reply::gcs_error(400, "invalid", "unexpected request"),
        );
    };
    if s.method == "POST"
        && let Some((src, dst)) = rest.split_once("/moveTo/o/")
    {
        let (src, dst) = (decode(src), decode(dst));
        let Some(obj) = m.objects.remove(&src) else {
            return ("move", not_found());
        };
        m.objects.insert(dst.clone(), obj);
        let r = m.resource(&dst);
        return ("move", Reply::json(200, r));
    }
    if s.method == "POST"
        && let Some((src, dst)) = rest.split_once("/rewriteTo/b/bkt/o/")
    {
        let (src, dst) = (decode(src), decode(dst));
        let Some((data, _)) = m.objects.get(&src).cloned() else {
            return ("rewrite", not_found());
        };
        m.commit(&dst, data);
        return ("rewrite", Reply::json(200, json!({"done": true})));
    }
    let name = decode(rest);
    match s.method.as_str() {
        "DELETE" => match m.objects.remove(&name) {
            Some(_) => ("delete", Reply::new(204)),
            None => ("delete", not_found()),
        },
        "GET" if !m.objects.contains_key(&name) => ("get", not_found()),
        "GET" if s.param("alt").as_deref() == Some("media") => {
            let data = m.objects[&name].0.clone();
            ("get", ranged(s, data))
        }
        "GET" => {
            let r = m.resource(&name);
            ("info", Reply::json(200, r))
        }
        _ => (
            "other",
            Reply::gcs_error(400, "invalid", "unexpected request"),
        ),
    }
}

struct World {
    model: Arc<Mutex<Model>>,
    fs: GCSFileSystem,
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
    async fn new(honor_tokens: bool, pairs: &[(&str, Value)]) -> World {
        let model = Arc::new(Mutex::new(Model {
            honor_tokens,
            ..Model::default()
        }));
        let m2 = model.clone();
        let mock = Mock::start(move |s| {
            let mut m = m2.lock();
            let (op, reply) = apply(&mut m, s);
            match m.take_fault(op) {
                None => reply,
                Some(Fault::Lost(how)) => reply.lost(how),
                Some(Fault::ServerError) => {
                    Reply::gcs_error(500, "backendError", "injected after commit")
                }
            }
        })
        .await;
        model.lock().base = mock.url();
        let mut o = Options::new();
        o.insert("endpoint_url".into(), Value::from(mock.url().as_str()));
        let mut sk = BTreeMap::new();
        sk.insert("trust_env".to_owned(), Value::Bool(false));
        o.insert("session_kwargs".into(), Value::Map(sk));
        o.insert("max_retries".into(), Value::Int(3));
        o.insert("retry_base_delay".into(), Value::Float(0.01));
        o.insert("token".into(), Value::from("anon"));
        for (k, v) in pairs {
            o.insert((*k).into(), v.clone());
        }
        let fs =
            GCSFileSystem::from_options_with_env(o, GcsEnv::from_pairs([("NO_GCE_CHECK", "true")]))
                .unwrap();
        World {
            model,
            fs,
            _mock: mock,
        }
    }

    fn fault(&self, op: &'static str, times: usize, f: Fault) {
        self.model.lock().faults.push((op, times, f));
    }

    fn object(&self, name: &str) -> Option<Vec<u8>> {
        self.model.lock().objects.get(name).map(|o| o.0.clone())
    }

    fn names(&self) -> BTreeSet<String> {
        self.model.lock().objects.keys().cloned().collect()
    }
}

#[tokio::test]
async fn lost_simple_upload_reply_is_retried_without_side_effects() {
    for f in FAULTS {
        let w = World::new(true, &[]).await;
        w.fault("upload", 1, f);
        w.fs.pipe_file(
            "bkt/a",
            Bytes::from_static(b"payload"),
            &WriteOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(w.object("a").as_deref(), Some(&b"payload"[..]), "{f:?}");
        assert_eq!(w.names().len(), 1);
    }
}

// spec: none
// fsfast's own rule (docs/DST_PLAN.md section 14, decision 3): a create-only
// upload whose reply is lost is not sent again, because the retry would meet
// the object the first attempt created and report the caller's own write as
// `AlreadyExists`. The error says the outcome is unknown; the object holds
// exactly the caller's bytes.
#[tokio::test]
async fn lost_create_only_upload_is_not_retried_and_never_already_exists() {
    for f in FAULTS {
        let w = World::new(true, &[]).await;
        w.fault("upload", 1, f);
        let cn = WriteOptions::default().with_mode(WriteMode::CreateNew);
        let r =
            w.fs.pipe_file("bkt/c", Bytes::from_static(b"mine"), &cn)
                .await;
        let e = r.expect_err("the reply was lost");
        assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{f:?}: {e}");
        assert!(!e.is_retryable(), "{f:?}: {e}");
        assert!(e.to_string().contains("unknown"), "{f:?}: {e}");
        assert_eq!(w.object("c").as_deref(), Some(&b"mine"[..]), "{f:?}");
    }
}

fn big() -> Bytes {
    Bytes::from(
        (0..(1300u32 << 10))
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>(),
    )
}

/// Resumable upload: a lost reply to an intermediate chunk, to the final
/// chunk (the object is committed), or to the session start. The client
/// must query the session and finish without duplicating or losing bytes.
#[tokio::test]
async fn lost_resumable_upload_replies_recover_from_the_session() {
    let mut failures = Vec::new();
    for op in ["initiate", "chunk", "final_chunk"] {
        for f in FAULTS {
            let w = World::new(true, &[("upload_chunk_size", Value::Int(512 << 10))]).await;
            w.fault(op, 1, f);
            let data = big();
            let mut h =
                w.fs.open_write("bkt/big", &WriteOptions::default())
                    .await
                    .unwrap();
            let mut r = Ok(());
            for piece in data.chunks(100_000) {
                r = h.write(Bytes::copy_from_slice(piece)).await;
                if r.is_err() {
                    break;
                }
            }
            if r.is_ok() {
                r = h.close().await;
            }
            let stored = w.object("big");
            match (&r, stored.as_deref()) {
                (Ok(()), Some(s)) if s == &data[..] => {}
                (Ok(()), s) => failures.push(format!(
                    "{op} {f:?}: close Ok but stored {:?} bytes",
                    s.map(<[u8]>::len)
                )),
                (Err(e), Some(s)) if s == &data[..] => failures.push(format!(
                    "{op} {f:?}: committed upload reported as {:?}: {e}",
                    e.kind()
                )),
                (Err(e), s) => failures.push(format!(
                    "{op} {f:?}: failed ({e}) with {:?} bytes stored",
                    s.map(<[u8]>::len)
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A delete whose reply is lost is retried and meets 404. Either answer is
/// accepted for now (DST_PLAN section 14 decision 3; the known false
/// `NotFound`), but the object must be gone.
#[tokio::test]
async fn lost_delete_reply_is_ambiguous_but_the_object_is_gone() {
    for f in FAULTS {
        let w = World::new(true, &[]).await;
        w.fs.pipe_file("bkt/d", Bytes::from_static(b"x"), &WriteOptions::default())
            .await
            .unwrap();
        w.fault("delete", 1, f);
        let r = w.fs.rm_file("bkt/d").await;
        eprintln!("delete, {f:?}: {r:?}");
        if let Err(e) = r {
            assert_eq!(e.kind(), ErrorKind::NotFound, "{f:?}: {e}");
        }
        assert!(w.names().is_empty(), "{f:?}");
    }
}

#[tokio::test]
async fn lost_rewrite_reply_is_retried() {
    for f in FAULTS {
        let w = World::new(true, &[]).await;
        w.fs.pipe_file(
            "bkt/s",
            Bytes::from_static(b"data"),
            &WriteOptions::default(),
        )
        .await
        .unwrap();
        w.fault("rewrite", 1, f);
        w.fs.cp_file("bkt/s", "bkt/t")
            .await
            .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(w.object("t").as_deref(), Some(&b"data"[..]), "{f:?}");
        assert_eq!(w.object("s").as_deref(), Some(&b"data"[..]), "{f:?}");
    }
}

/// `objects.move` carries an idempotency token: GCS answers a retry with the
/// first attempt's result, so a lost reply must still end in success with
/// the object moved exactly once.
#[tokio::test]
async fn lost_move_reply_with_idempotency_token_succeeds() {
    for f in FAULTS {
        let w = World::new(true, &[]).await;
        w.fs.pipe_file(
            "bkt/m",
            Bytes::from_static(b"data"),
            &WriteOptions::default(),
        )
        .await
        .unwrap();
        w.fault("move", 1, f);
        w.fs.mv_file("bkt/m", "bkt/n")
            .await
            .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(w.names(), BTreeSet::from(["n".to_owned()]), "{f:?}");
        assert_eq!(w.object("n").as_deref(), Some(&b"data"[..]));
    }
}

/// The same against a server that ignores the idempotency token (as
/// emulators do): the retry meets a missing source. The move did happen,
/// so the destination must hold the data and the source must be gone;
/// the reported outcome is ambiguous (Ok or NotFound).
#[tokio::test]
async fn lost_move_reply_without_token_support_keeps_the_data() {
    for f in FAULTS {
        let w = World::new(false, &[]).await;
        w.fs.pipe_file(
            "bkt/m",
            Bytes::from_static(b"data"),
            &WriteOptions::default(),
        )
        .await
        .unwrap();
        w.fault("move", 1, f);
        let r = w.fs.mv_file("bkt/m", "bkt/n").await;
        eprintln!("move without token support, {f:?}: {r:?}");
        if let Err(e) = &r {
            assert_eq!(e.kind(), ErrorKind::NotFound, "{f:?}: {e}");
        }
        assert_eq!(w.names(), BTreeSet::from(["n".to_owned()]), "{f:?}: {r:?}");
        assert_eq!(w.object("n").as_deref(), Some(&b"data"[..]));
    }
}

/// Downloads cut mid-body are retried and return exactly the stored bytes.
#[tokio::test]
async fn reads_cut_mid_body_return_exact_bytes() {
    let w = World::new(true, &[]).await;
    let data = big();
    w.fs.pipe_file("bkt/r", data.clone(), &WriteOptions::default())
        .await
        .unwrap();
    for how in [Lost::BeforeResponse, Lost::MidBody] {
        w.fault("get", 1, Fault::Lost(how));
        assert_eq!(
            w.fs.cat_file("bkt/r", ByteRange::Full).await.unwrap(),
            data,
            "{how:?}"
        );
        w.fault("info", 1, Fault::Lost(how));
        assert_eq!(w.fs.info("bkt/r").await.unwrap().size, data.len() as u64);
    }
}
