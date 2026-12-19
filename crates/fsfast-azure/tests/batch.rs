//! `rm_files` with Blob Batch, against a model of the service that reads a
//! batch as strictly as a multipart parser may and checks every signature.
//! The format and the rules are those of the operation's documentation; that
//! Azurite takes the batches too is checked in `azurite.rs`.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::mock::{Lost, Mock, Reply, Seen};
use fsfast_azure::AzureBlobFileSystem;
use fsfast_azure::auth::SharedKey;
use fsfast_azure::connstr::DEVSTORE_ACCOUNT_KEY;
use fsfast_core::{Detail, FileSystem, Options, Result};
use fsfast_http_transport::header::{HeaderName, HeaderValue};
use fsfast_http_transport::{Method, Request};
use fsfast_testkit::ledger;
use parking_lot::Mutex;

const SAS: &str = "sv=2024-11-04&sp=dw&sig=abc%2Fdef";

/// How the service treats batches.
#[derive(Clone, Copy, PartialEq)]
enum Batches {
    Work,
    /// It answers batches with this error.
    Refused(u16),
    /// It carries out the first one, but the answer is lost.
    FirstReplyLost(Lost),
    /// It is too busy for the parts for blobs with "busy" in their name.
    SomeBusy,
}

struct World {
    mock: Mock,
    /// Paths of the blobs, encoded: `/acct/c/name`.
    blobs: Arc<Mutex<BTreeSet<String>>>,
    sas: bool,
}

impl World {
    async fn new(batches: Batches, sas: bool, blobs: &[&str]) -> World {
        let blobs = blobs.iter().map(|b| format!("/acct/{b}")).collect();
        let blobs: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(blobs));
        let stored = blobs.clone();
        let first = Mutex::new(true);
        let mock = Mock::start(move |s: &Seen| {
            if s.method == "DELETE" {
                return match stored.lock().remove(&s.path) {
                    true => Reply::new(202),
                    false => Reply::azure_error(404, "BlobNotFound"),
                };
            }
            if let Batches::Refused(status) = batches {
                return Reply::azure_error(status, "Refused");
            }
            let busy = batches == Batches::SomeBusy;
            let reply = run_batch(s, sas, busy, &mut stored.lock());
            match batches {
                Batches::FirstReplyLost(how) if std::mem::take(&mut *first.lock()) => {
                    reply.lost(how)
                }
                _ => reply,
            }
        })
        .await;
        World { mock, blobs, sas }
    }

    fn fs(&self) -> AzureBlobFileSystem {
        self.fs_with(&[match self.sas {
            true => ("sas_token", SAS),
            false => ("account_key", DEVSTORE_ACCOUNT_KEY),
        }])
    }

    fn fs_with(&self, options: &[(&str, &str)]) -> AzureBlobFileSystem {
        let mut o = Options::new();
        for (name, value) in options {
            o.insert((*name).into(), (*value).into());
        }
        o.insert("account_name".into(), "acct".into());
        let host = format!("{}/acct", self.mock.url());
        o.insert("account_host".into(), host.as_str().into());
        AzureBlobFileSystem::from_options_with_env(o, &|_| None).unwrap()
    }

    /// (batches, single deletes) since the start.
    fn requests(&self) -> (usize, usize) {
        let count = |method| self.mock.count(|s| s.method == method);
        (count("POST"), count("DELETE"))
    }
}

fn check_signature(method: &str, target: &str, headers: &[(String, String)], len: u64) {
    let mut req = Request::new(
        Method::from_bytes(method.as_bytes()).unwrap(),
        &format!("http://host{target}"),
    )
    .unwrap();
    let mut given = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("authorization") {
            given = Some(value.clone());
        }
        req.headers_mut().insert(
            HeaderName::try_from(name.as_str()).unwrap(),
            HeaderValue::try_from(value.as_str()).unwrap(),
        );
    }
    let key = SharedKey::new("acct", DEVSTORE_ACCOUNT_KEY).unwrap();
    let text = key.string_to_sign(method, req.url(), req.headers(), len);
    assert_eq!(given, Some(key.authorization(&text)), "{method} {target}");
}

fn run_batch(s: &Seen, sas: bool, busy: bool, blobs: &mut BTreeSet<String>) -> Reply {
    assert_eq!(s.method, "POST");
    assert_eq!(s.param("restype").as_deref(), Some("container"));
    assert_eq!(s.param("comp").as_deref(), Some("batch"));
    assert!(s.header("x-ms-version").is_some());
    assert!(s.body.len() <= 4_000_000);
    if sas {
        assert_eq!(s.param("sig").as_deref(), Some("abc/def"));
    } else {
        let headers: Vec<(String, String)> = s
            .headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
            .collect();
        let target = format!("{}?{}", s.path, s.query);
        check_signature("POST", &target, &headers, s.body.len() as u64);
    }
    let content_type = s.header("content-type").unwrap();
    let boundary = content_type
        .strip_prefix("multipart/mixed; boundary=")
        .unwrap();
    // RFC 2046: a delimiter is CRLF, "--" and the boundary; the first has
    // its CRLF from the header.
    let body = format!("\r\n{}", std::str::from_utf8(&s.body).unwrap());
    let parts: Vec<&str> = body.split(&format!("\r\n--{boundary}")).collect();
    assert_eq!((parts[0], parts[parts.len() - 1]), ("", "--\r\n"));
    let parts = &parts[1..parts.len() - 1];
    assert!((1..=256).contains(&parts.len()), "{} parts", parts.len());

    let mut replies = Vec::new();
    for part in parts {
        let (head, request) = part.split_once("\r\n\r\n").unwrap();
        let id = head
            .strip_prefix(
                "\r\nContent-Type: application/http\r\n\
                 Content-Transfer-Encoding: binary\r\nContent-ID: ",
            )
            .unwrap();
        let request = request.strip_suffix("\r\n\r\n").unwrap();
        let mut lines = request.split("\r\n");
        let line: Vec<&str> = lines.next().unwrap().split(' ').collect();
        let [method, target, version] = line[..] else {
            panic!("{line:?}")
        };
        assert_eq!((method, version), ("DELETE", "HTTP/1.1"));
        let headers: Vec<(String, String)> = lines
            .map(|l| l.split_once(": ").unwrap())
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
        assert!(has("x-ms-date") && has("content-length") && !has("x-ms-version"));
        let path = target.split('?').next().unwrap();
        if sas {
            assert_eq!(target, format!("{path}?{SAS}"));
        } else {
            check_signature(method, target, &headers, 0);
        }
        assert!(path.starts_with(&format!("{}/", s.path)), "{path}");
        let reply = if busy && path.contains("busy") {
            "503 Busy\r\nx-ms-error-code: ServerBusy"
        } else if blobs.remove(path) {
            "202 Accepted\r\nx-ms-delete-type-permanent: true"
        } else {
            "404 Not there\r\nx-ms-error-code: BlobNotFound"
        };
        replies.push(format!(
            "--batchresponse_1\r\nContent-Type: application/http\r\n\
             Content-ID: {id}\r\n\r\nHTTP/1.1 {reply}\r\n\r\n"
        ));
    }
    // The order of the replies is not promised.
    replies.reverse();
    Reply::new(202)
        .header("content-type", "multipart/mixed; boundary=batchresponse_1")
        .body(format!("{}--batchresponse_1--\r\n", replies.concat()))
}

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|p| (*p).to_owned()).collect()
}

/// "ok", or the kind of the error and the path it names.
fn outcomes(results: &[Result<()>]) -> Vec<String> {
    let text = |r: &Result<()>| match r {
        Ok(()) => "ok".to_owned(),
        Err(e) => format!("{:?} {}", e.kind(), e.path().unwrap_or("")),
    };
    results.iter().map(text).collect()
}

// spec: none
// Blob Batch documentation: a batch has at most 256 parts.
#[tokio::test]
async fn a_thousand_files_are_four_requests() {
    let names: Vec<String> = (0..1000).map(|i| format!("c/d/{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let w = World::new(Batches::Work, false, &refs).await;
    let results = w.fs().rm_files(&names).await;
    assert_eq!(results.len(), 1000);
    assert!(results.iter().all(Result::is_ok));
    assert!(w.blobs.lock().is_empty());
    assert_eq!(w.requests(), (4, 0));
    ledger::gate("azure.rm_files.1000.requests", 4);
}

// spec: none
// Every answer belongs to its own path, whatever the order of the replies,
// for every way to authorize and for names that have to be encoded. The
// parts of a batch must be in its container (Blob Batch documentation).
#[tokio::test]
async fn each_file_gets_its_own_answer() {
    for sas in [false, true] {
        let blobs = ["c/a%20b", "c/%C3%BC%3F%26", "c/x/y", "other/1", "other/2"];
        let w = World::new(Batches::Work, sas, &blobs).await;
        let paths = [
            "c/a b",
            "c/gone",
            "other/1",
            "c/ü?&",
            "c",
            "other/gone",
            "c/x/y",
            "c/a/../b",
            "other/2",
        ];
        let results = w.fs().rm_files(&strings(&paths)).await;
        let want = [
            "ok",
            "NotFound c/gone",
            "ok",
            "ok",
            "IsADirectory c",
            "NotFound other/gone",
            "ok",
            "InvalidInput c/a/../b",
            "ok",
        ];
        assert_eq!(outcomes(&results), want, "sas: {sas}");
        let details = results[1].as_ref().unwrap_err().details().to_vec();
        assert!(details.contains(&Detail::Http(404)), "{details:?}");
        assert!(
            details.contains(&Detail::Code("BlobNotFound".into())),
            "{details:?}"
        );
        assert!(w.blobs.lock().is_empty());
        assert_eq!(w.requests(), (2, 0), "sas: {sas}");
    }
}

// spec: none
// One file needs no batch, and neither does one in each container.
#[tokio::test]
async fn single_files_are_deleted_with_a_request_of_their_own() {
    let w = World::new(Batches::Work, false, &["c/1", "d/1"]).await;
    let results = w.fs().rm_files(&strings(&["c/1", "d/1"])).await;
    assert_eq!(outcomes(&results), ["ok", "ok"]);
    assert_eq!(w.requests(), (0, 2));
    assert!(w.fs().rm_files(&[]).await.is_empty());
}

// spec: none
// A batch needs the permission to write, a delete does not (Blob Batch
// documentation). It is only tried once.
#[tokio::test]
async fn without_batches_files_are_deleted_one_by_one() {
    for status in [403, 409, 501] {
        let w = World::new(
            Batches::Refused(status),
            false,
            &["c/1", "c/2", "c/3", "c/4"],
        )
        .await;
        let fs = w.fs();
        let results = fs.rm_files(&strings(&["c/1", "c/gone", "c/2"])).await;
        assert_eq!(
            outcomes(&results),
            ["ok", "NotFound c/gone", "ok"],
            "{status}"
        );
        assert_eq!(w.requests(), (1, 3), "{status}");
        let results = fs.rm_files(&strings(&["c/3", "c/4"])).await;
        assert_eq!(outcomes(&results), ["ok", "ok"], "{status}");
        assert_eq!(w.requests(), (1, 5), "{status}");
    }
}

// spec: none
// A service that fails gets the retries of one request, not of all the files.
#[tokio::test]
async fn a_failing_service_is_not_asked_for_every_file() {
    let w = World::new(Batches::Refused(500), false, &["c/1", "c/2"]).await;
    let fs = w.fs_with(&[("account_key", DEVSTORE_ACCOUNT_KEY), ("max_retries", "1")]);
    let results = fs.rm_files(&strings(&["c/1", "c/2"])).await;
    for (result, path) in results.iter().zip(["c/1", "c/2"]) {
        let e = result.as_ref().unwrap_err();
        assert_eq!((e.http_status(), e.path()), (Some(500), Some(path)));
    }
    assert_eq!(w.requests(), (2, 0));
}

// spec: none
// The files are gone after the first attempt, so the second one finds none:
// that is no reason to report them as missing.
#[tokio::test]
async fn a_lost_reply_does_not_make_files_missing() {
    for how in [Lost::BeforeResponse, Lost::MidBody] {
        let w = World::new(Batches::FirstReplyLost(how), false, &["c/1", "c/2"]).await;
        let results = w.fs().rm_files(&strings(&["c/1", "c/2"])).await;
        assert_eq!(outcomes(&results), ["ok", "ok"], "{how:?}");
        assert!(w.blobs.lock().is_empty());
        assert_eq!(w.requests(), (2, 0), "{how:?}");
    }
}

// spec: none
// The parts of a batch fail independently of each other.
#[tokio::test]
async fn a_part_that_failed_is_tried_again_alone() {
    let blobs = ["c/1", "c/busy", "c/2"];
    let w = World::new(Batches::SomeBusy, false, &blobs).await;
    let results = w.fs().rm_files(&strings(&blobs)).await;
    assert_eq!(outcomes(&results), ["ok", "ok", "ok"]);
    assert!(w.blobs.lock().is_empty());
    assert_eq!(w.requests(), (1, 1));
}

// spec: none
// Blob Batch documentation: a batch's body has at most 4 MB. The names are
// longer than the service allows, to get there without a long token. What
// does not fit is deleted alone.
#[tokio::test]
async fn a_batch_stays_below_the_size_limit() {
    let path = |euro: &str, i: usize| format!("c/{i:03}{}", euro.repeat(2000));
    let names: Vec<String> = (0..256).map(|i| path("€", i)).collect();
    let encoded: Vec<String> = (0..256).map(|i| path("%E2%82%AC", i)).collect();
    let refs: Vec<&str> = encoded.iter().map(String::as_str).collect();
    let w = World::new(Batches::Work, false, &refs).await;
    let results = w.fs().rm_files(&names).await;
    assert!(results.iter().all(Result::is_ok));
    assert!(w.blobs.lock().is_empty());
    let (batches, single) = w.requests();
    assert!(batches == 1 && (1..100).contains(&single), "{single} alone");
}
