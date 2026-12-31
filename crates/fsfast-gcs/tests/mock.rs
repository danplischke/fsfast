//! Behaviour against an in-process mock of GCS, OAuth token endpoints and
//! the GCE metadata server: every credential type, token caching and
//! refresh, requester pays, retries and error mapping, resumable-upload
//! recovery, generation pinning and CRC32C verification. No services
//! needed.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use common::mock::{Mock, Reply, Seen, closed_port, object};
use fsfast_core::{
    ByteRange, Detail, ErrorKind, FileSystem, Options, ReadOptions, Value, WriteMode, WriteOptions,
};
use fsfast_gcs::{GCSFileSystem, GcsEnv, crc32c_b64};
use fsfast_testkit::ledger;
use parking_lot::Mutex;
use serde_json::{Value as Json, json};

const SCOPE: &str = "https://www.googleapis.com/auth/devstorage.full_control";

fn opts(endpoint: &str, pairs: &[(&str, Value)]) -> Options {
    let mut o = Options::new();
    o.insert("endpoint_url".into(), Value::from(endpoint));
    // Never through the developer's proxy.
    let mut sk = BTreeMap::new();
    sk.insert("trust_env".to_owned(), Value::Bool(false));
    o.insert("session_kwargs".into(), Value::Map(sk));
    // Fast retries in tests.
    o.insert("max_retries".into(), Value::Int(2));
    o.insert("retry_base_delay".into(), Value::Float(0.01));
    for (k, v) in pairs {
        o.insert((*k).into(), v.clone());
    }
    o
}

fn fs_with(endpoint: &str, pairs: &[(&str, Value)], env: GcsEnv) -> GCSFileSystem {
    GCSFileSystem::from_options_with_env(opts(endpoint, pairs), env).unwrap()
}

fn no_gce() -> GcsEnv {
    GcsEnv::from_pairs([("NO_GCE_CHECK", "true")])
}

fn sa_key(token_uri: &str) -> BTreeMap<String, Value> {
    let v: Json = serde_json::from_str(include_str!("data/vectors.json")).unwrap();
    let mut m: BTreeMap<String, Value> = v["info"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), Value::from(v.as_str().unwrap())))
        .collect();
    m.insert("token_uri".into(), Value::from(token_uri));
    m
}

fn form(s: &Seen) -> BTreeMap<String, String> {
    std::str::from_utf8(&s.body)
        .unwrap()
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| {
            (
                k.to_owned(),
                fsfast_text::percent::decode_form_lossy(v).into_owned(),
            )
        })
        .collect()
}

fn token_reply(token: &str) -> Reply {
    Reply::json(
        200,
        json!({"access_token": token, "expires_in": 3599, "token_type": "Bearer"}),
    )
}

fn empty_listing() -> Reply {
    Reply::json(200, json!({"kind": "storage#objects"}))
}

/// A GCS + token endpoint that accepts `Bearer <token>` for objects.
fn gcs_handler(s: &Seen, accept: &str) -> Reply {
    if s.path == "/token" {
        return token_reply(accept);
    }
    if s.header("authorization") != Some(&format!("Bearer {accept}")) {
        return Reply::gcs_error(401, "authError", "Invalid Credentials");
    }
    if s.path == "/storage/v1/b/bkt/o" {
        return empty_listing();
    }
    if s.path == "/storage/v1/b/bkt/o/obj" {
        return Reply::json(200, object("bkt", "obj", 3, 7));
    }
    Reply::gcs_error(404, "notFound", "Not Found")
}

#[tokio::test]
async fn service_account_token_is_fetched_once_and_shared() {
    let mock = Mock::start(|s| gcs_handler(s, "tok-1")).await;
    let fs = fs_with(
        &mock.url(),
        &[(
            "token",
            Value::Map(sa_key(&format!("{}/token", mock.url()))),
        )],
        no_gce(),
    );
    assert_eq!(fs.auth_method(), "token");
    let futs: Vec<_> = (0..16).map(|_| fs.info("bkt/obj")).collect();
    for r in futures::future::join_all(futs).await {
        let i = r.unwrap();
        assert_eq!(i.size, 3);
        assert_eq!(i.extra["generation"], Value::from("7"));
    }
    let tokens: Vec<Seen> = mock
        .seen()
        .into_iter()
        .filter(|s| s.path == "/token")
        .collect();
    assert_eq!(tokens.len(), 1, "one token exchange shared by all requests");
    let f = form(&tokens[0]);
    assert_eq!(
        f["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    assert_eq!(f["assertion"].split('.').count(), 3);
    assert_eq!(
        tokens[0].header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    // The JWT carries google-auth's claims.
    let payload = f["assertion"].split('.').nth(1).unwrap();
    let claims: Json = serde_json::from_slice(
        &fsfast_text::base64::URL_SAFE_NO_PAD
            .decode(payload)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(claims["scope"], SCOPE);
    assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
    assert_eq!(claims["iss"], "tester@fsfast-test.iam.gserviceaccount.com");
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        3600
    );
}

#[tokio::test]
async fn a_401_refreshes_the_token_once() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let mock = Mock::start(move |s| {
        if s.path == "/token" {
            let k = n2.fetch_add(1, Ordering::SeqCst) + 1;
            return token_reply(&format!("tok-{k}"));
        }
        gcs_handler(s, "tok-2")
    })
    .await;
    let fs = fs_with(
        &mock.url(),
        &[(
            "token",
            Value::Map(sa_key(&format!("{}/token", mock.url()))),
        )],
        no_gce(),
    );
    let i = fs.info("bkt/obj").await.unwrap();
    assert_eq!(i.size, 3);
    assert_eq!(
        n.load(Ordering::SeqCst),
        2,
        "the stale token was replaced once"
    );
    // Later requests use the fresh token without refreshing again.
    fs.info("bkt/obj").await.unwrap();
    assert_eq!(n.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn authorized_user_refresh_grant_and_quota_project() {
    let mock = Mock::start(|s| gcs_handler(s, "user-tok")).await;
    let mut user = BTreeMap::new();
    user.insert("client_id".to_owned(), Value::from("cid"));
    user.insert("client_secret".to_owned(), Value::from("csecret"));
    user.insert("refresh_token".to_owned(), Value::from("rtok"));
    user.insert("quota_project_id".to_owned(), Value::from("quota-p"));
    user.insert(
        "token_uri".to_owned(),
        Value::from(format!("{}/token", mock.url())),
    );
    let fs = fs_with(&mock.url(), &[("token", Value::Map(user))], no_gce());
    fs.info("bkt/obj").await.unwrap();
    let seen = mock.seen();
    let tok = seen.iter().find(|s| s.path == "/token").unwrap();
    let f = form(tok);
    assert_eq!(f["grant_type"], "refresh_token");
    assert_eq!(f["client_id"], "cid");
    assert_eq!(f["client_secret"], "csecret");
    assert_eq!(f["refresh_token"], "rtok");
    let get = seen
        .iter()
        .find(|s| s.path == "/storage/v1/b/bkt/o/obj")
        .unwrap();
    assert_eq!(get.header("x-goog-user-project"), Some("quota-p"));
}

#[tokio::test]
async fn token_endpoint_errors_are_permission_denied() {
    let mock = Mock::start(|s| {
        if s.path == "/token" {
            return Reply::json(
                400,
                json!({"error": "invalid_grant", "error_description": "Invalid JWT Signature."}),
            );
        }
        Reply::new(500)
    })
    .await;
    let fs = fs_with(
        &mock.url(),
        &[(
            "token",
            Value::Map(sa_key(&format!("{}/token", mock.url()))),
        )],
        no_gce(),
    );
    let e = fs.cat_file("bkt/obj", ByteRange::Full).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");
    assert!(
        e.details().contains(&Detail::Code("invalid_grant".into())),
        "{e:?}"
    );
    assert!(e.to_string().contains("Invalid JWT Signature"), "{e}");
}

#[tokio::test]
async fn raw_tokens_are_sent_as_is_and_never_refreshed() {
    let mock = Mock::start(|s| gcs_handler(s, "ya29.raw")).await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("ya29.raw"))], no_gce());
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    let bad = fs_with(
        &mock.url(),
        &[("token", Value::from("ya29.expired"))],
        no_gce(),
    );
    let e = bad.info("bkt/obj").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(e.http_status(), Some(401));
    assert_eq!(mock.count(|s| s.path == "/token"), 0);
}

#[tokio::test]
async fn token_files_are_read_at_construction() {
    let mock = Mock::start(|s| gcs_handler(s, "file-tok")).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("key.json");
    let key: BTreeMap<String, Json> = sa_key(&format!("{}/token", mock.url()))
        .into_iter()
        .map(|(k, v)| (k, json!(v.as_str().unwrap())))
        .collect();
    std::fs::write(&path, serde_json::to_vec(&key).unwrap()).unwrap();
    let fs = fs_with(
        &mock.url(),
        &[("token", Value::from(path.to_str().unwrap()))],
        no_gce(),
    );
    assert!(fs.capabilities().signed_urls);
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    // A file that is not JSON fails when the filesystem is built.
    std::fs::write(&path, b"not json").unwrap();
    let e = GCSFileSystem::from_options_with_env(
        opts(
            &mock.url(),
            &[("token", Value::from(path.to_str().unwrap()))],
        ),
        no_gce(),
    )
    .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
}

/// A metadata server (and GCS) on one mock.
async fn metadata_mock(token: &'static str) -> Mock {
    Mock::start(move |s| {
        if s.path == "/" {
            return Reply::new(200).header("metadata-flavor", "Google");
        }
        if s.path.starts_with("/computeMetadata/") {
            if s.header("metadata-flavor") != Some("Google") {
                return Reply::new(403);
            }
            return match s.path.as_str() {
                "/computeMetadata/v1/project/project-id" => Reply::new(200)
                    .header("metadata-flavor", "Google")
                    .body("meta-proj"),
                "/computeMetadata/v1/instance/service-accounts/default/token" => Reply::json(
                    200,
                    json!({"access_token": token, "expires_in": 3599, "token_type": "Bearer"}),
                )
                .header("metadata-flavor", "Google"),
                _ => Reply::new(404).header("metadata-flavor", "Google"),
            };
        }
        gcs_handler(s, token)
    })
    .await
}

#[tokio::test]
async fn default_credentials_from_the_metadata_server() {
    let mock = metadata_mock("meta-tok").await;
    let env = GcsEnv::from_pairs([
        ("GCE_METADATA_HOST", mock.host()),
        ("GCE_METADATA_IP", mock.host()),
        ("HOME", "/nonexistent".to_owned()),
    ]);
    let fs = fs_with(&mock.url(), &[], env.clone());
    assert_eq!(fs.auth_method(), "auto");
    assert_eq!(fs.project().await.unwrap().as_deref(), Some("meta-proj"));
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    let seen = mock.seen();
    let tok = seen
        .iter()
        .find(|s| s.path.ends_with("/default/token"))
        .expect("token requested from the metadata server");
    assert_eq!(tok.param("scopes").as_deref(), Some(SCOPE));
    assert!(seen.iter().any(|s| s.path == "/"), "residency ping");

    // token="google_default" explicitly, with a matching project.
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("google_default")),
            ("project", Value::from("meta-proj")),
        ],
        env.clone(),
    );
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    // A different explicit project is refused (gcsfs: ValueError).
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("google_default")),
            ("project", Value::from("other")),
        ],
        env,
    );
    assert_eq!(
        fs.info("bkt/obj").await.unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

#[tokio::test]
async fn without_credentials_requests_are_anonymous() {
    let gcs = Mock::start(|s| {
        if s.header("authorization").is_some() {
            return Reply::new(400);
        }
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", 3, 7));
        }
        empty_listing()
    })
    .await;
    let dead = closed_port().await;
    let dir = tempfile::tempdir().unwrap();
    let env = GcsEnv::from_pairs([
        ("GCE_METADATA_HOST", dead.to_string()),
        ("GCE_METADATA_IP", dead.to_string()),
        ("GCE_METADATA_TIMEOUT", "0.2".to_owned()),
        ("GCE_METADATA_DETECT_RETRIES", "1".to_owned()),
        ("HOME", dir.path().to_str().unwrap().to_owned()),
    ])
    .with_product_name_file(dir.path().join("product_name"));
    let fs = fs_with(&gcs.url(), &[], env.clone());
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    // Explicit google_default has nothing to fall back to.
    let fs = fs_with(
        &gcs.url(),
        &[("token", Value::from("google_default"))],
        env.clone(),
    );
    assert_eq!(
        fs.info("bkt/obj").await.unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    // The DMI product name alone also marks a GCE machine (then the
    // metadata server must answer).
    std::fs::write(dir.path().join("product_name"), "Google Compute Engine\n").unwrap();
    let env2 = GcsEnv::from_pairs([
        ("GCE_METADATA_HOST", dead.to_string()),
        ("GCE_METADATA_IP", format!("{}", dead)),
        ("GCE_METADATA_TIMEOUT", "0.2".to_owned()),
        ("GCE_METADATA_DETECT_RETRIES", "1".to_owned()),
        ("HOME", dir.path().to_str().unwrap().to_owned()),
    ])
    .with_product_name_file(dir.path().join("product_name"));
    let fs = fs_with(
        &gcs.url(),
        &[("token", Value::from("google_default"))],
        env2,
    );
    // Detected as GCE, but no token can be fetched: an error, not anon.
    assert!(fs.info("bkt/obj").await.is_err());
}

#[tokio::test]
async fn token_cloud_needs_googles_endpoint() {
    let mock = Mock::start(|_| Reply::new(500)).await;
    let e = GCSFileSystem::from_options_with_env(
        opts(&mock.url(), &[("token", Value::from("cloud"))]),
        no_gce(),
    )
    .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    for (t, kind) in [
        ("cache", ErrorKind::Unsupported),
        ("browser", ErrorKind::Unsupported),
    ] {
        let e = GCSFileSystem::from_options_with_env(
            opts(&mock.url(), &[("token", Value::from(t))]),
            no_gce(),
        )
        .unwrap_err();
        assert_eq!(e.kind(), kind, "{t}");
    }
}

#[tokio::test]
async fn adc_file_from_the_environment() {
    let mock = Mock::start(|s| gcs_handler(s, "adc-tok")).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adc.json");
    let key: BTreeMap<String, Json> = sa_key(&format!("{}/token", mock.url()))
        .into_iter()
        .map(|(k, v)| (k, json!(v.as_str().unwrap())))
        .collect();
    std::fs::write(&path, serde_json::to_vec(&key).unwrap()).unwrap();
    let env = GcsEnv::from_pairs([
        ("GOOGLE_APPLICATION_CREDENTIALS", path.to_str().unwrap()),
        ("NO_GCE_CHECK", "true"),
    ]);
    let fs = fs_with(&mock.url(), &[], env.clone());
    assert_eq!(fs.auth_method(), "google_default");
    assert_eq!(fs.project().await.unwrap().as_deref(), Some("fsfast-test"));
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    // GOOGLE_CLOUD_PROJECT overrides the file's project.
    let env2 = GcsEnv::from_pairs([
        ("GOOGLE_APPLICATION_CREDENTIALS", path.to_str().unwrap()),
        ("GOOGLE_CLOUD_PROJECT", "env-proj"),
        ("NO_GCE_CHECK", "true"),
    ]);
    let fs = fs_with(
        &mock.url(),
        &[("token", Value::from("google_default"))],
        env2,
    );
    assert_eq!(fs.project().await.unwrap().as_deref(), Some("env-proj"));
    // google-auth's default() bills GOOGLE_CLOUD_QUOTA_PROJECT. On a server
    // of its own: `info` asks for the object and for a listing at once and
    // returns when the object answers, so the listing of the `info` above
    // (sent without a quota project) can reach a shared server after any
    // point this test could mark in its log.
    let mock = Mock::start(|s| gcs_handler(s, "adc-tok")).await;
    let path = dir.path().join("adc-quota.json");
    let key: BTreeMap<String, Json> = sa_key(&format!("{}/token", mock.url()))
        .into_iter()
        .map(|(k, v)| (k, json!(v.as_str().unwrap())))
        .collect();
    std::fs::write(&path, serde_json::to_vec(&key).unwrap()).unwrap();
    let env3 = GcsEnv::from_pairs([
        ("GOOGLE_APPLICATION_CREDENTIALS", path.to_str().unwrap()),
        ("GOOGLE_CLOUD_QUOTA_PROJECT", "quota-proj"),
        ("NO_GCE_CHECK", "true"),
    ]);
    let fs = fs_with(&mock.url(), &[], env3);
    assert_eq!(fs.info("bkt/obj").await.unwrap().size, 3);
    let seen = mock.seen();
    let gcs: Vec<_> = seen
        .iter()
        .filter(|s| s.path.starts_with("/storage"))
        .collect();
    assert!(!gcs.is_empty());
    for s in gcs {
        assert_eq!(
            s.header("x-goog-user-project"),
            Some("quota-proj"),
            "{}",
            s.path
        );
    }
    // An explicit mismatching project fails at construction for
    // google_default, and silently skips the method for token=None.
    let e = GCSFileSystem::from_options_with_env(
        opts(
            &mock.url(),
            &[
                ("token", Value::from("google_default")),
                ("project", Value::from("x")),
            ],
        ),
        env.clone(),
    )
    .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    let fs = fs_with(&mock.url(), &[("project", Value::from("x"))], env);
    assert_eq!(fs.auth_method(), "auto");
}

/// An ADC file of a credential type fsfast does not implement (workload
/// identity federation, impersonation) is reported for `token=None` too,
/// instead of silently falling back to anonymous access: gcsfs would
/// authenticate with it.
#[test]
fn unsupported_adc_type_is_not_silently_anonymous() {
    let dir = tempfile::tempdir().unwrap();
    for t in [
        "external_account",
        "external_account_authorized_user",
        "impersonated_service_account",
    ] {
        let path = dir.path().join(format!("{t}.json"));
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"type": t, "audience": "//iam.googleapis.com/x"})).unwrap(),
        )
        .unwrap();
        let env = GcsEnv::from_pairs([
            ("GOOGLE_APPLICATION_CREDENTIALS", path.to_str().unwrap()),
            ("NO_GCE_CHECK", "true"),
        ]);
        for token in [None, Some("google_default")] {
            let pairs: Vec<(&str, Value)> = token
                .map(|v| ("token", Value::from(v)))
                .into_iter()
                .collect();
            let e = GCSFileSystem::from_options_with_env(
                opts("http://127.0.0.1:9", &pairs),
                env.clone(),
            )
            .unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Unsupported, "{t} {token:?}: {e}");
            assert!(e.to_string().contains(t), "{e}");
        }
    }
    // A broken ADC file still falls through for token=None (gcsfs tries
    // the next method).
    let path = dir.path().join("broken.json");
    std::fs::write(&path, b"{\"type\": \"nonsense\"}").unwrap();
    let env = GcsEnv::from_pairs([
        ("GOOGLE_APPLICATION_CREDENTIALS", path.to_str().unwrap()),
        ("NO_GCE_CHECK", "true"),
    ]);
    let fs = fs_with("http://127.0.0.1:9", &[], env);
    assert_eq!(fs.auth_method(), "auto");
}

#[tokio::test]
async fn requester_pays_bills_the_user_project() {
    let mock = Mock::start(|s| {
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", 3, 7));
        }
        if s.path.starts_with("/download/") {
            return Reply::new(200).header("x-goog-generation", "7").body("abc");
        }
        empty_listing()
    })
    .await;
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("requester_pays", Value::from("bill-me")),
        ],
        no_gce(),
    );
    fs.info("bkt/obj").await.unwrap();
    assert_eq!(
        fs.cat_file("bkt/obj", ByteRange::Full).await.unwrap(),
        Bytes::from_static(b"abc")
    );
    // A listing is billed too (the mock's is empty, whatever `ls` makes of it).
    let _ = fs.ls("bkt/dir").await;
    let seen = mock.seen();
    assert!(seen.len() >= 3);
    assert!(seen.iter().any(|s| s.path == "/storage/v1/b/bkt/o"));
    for s in &seen {
        assert_eq!(s.param("userProject").as_deref(), Some("bill-me"), "{s:?}");
    }
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("requester_pays", Value::Bool(true)),
            ("project", Value::from("proj-p")),
        ],
        no_gce(),
    );
    fs.info("bkt/obj").await.unwrap();
    assert_eq!(
        mock.seen().last().unwrap().param("userProject").as_deref(),
        Some("proj-p")
    );
}

/// A minimal resumable-upload server that persists only half of the first
/// chunk it receives.
struct Upload {
    data: Vec<u8>,
    short_once: bool,
    done: Option<Json>,
}

#[tokio::test]
async fn resumable_upload_resends_what_was_not_persisted() {
    let state = Arc::new(Mutex::new(Upload {
        data: Vec::new(),
        short_once: true,
        done: None,
    }));
    let st = state.clone();
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let mock = Mock::start(move |s| {
        let mut st = st.lock();
        if s.method == "POST" && s.path == "/upload/storage/v1/b/bkt/o" {
            assert_eq!(s.param("uploadType").as_deref(), Some("resumable"));
            assert_eq!(s.param("name").as_deref(), Some("big.bin"));
            assert_eq!(s.header("x-upload-content-type"), Some("application/octet-stream"));
            return Reply::new(200).header("location", &format!("{}/session/1?upload_id=xyz", b2.lock()));
        }
        if s.method == "PUT" && s.path == "/session/1" {
            let cr = s.header("content-range").unwrap().to_owned();
            let spec = cr.strip_prefix("bytes ").unwrap();
            let (range, total) = spec.split_once('/').unwrap();
            if range != "*" {
                let (a, _b) = range.split_once('-').unwrap();
                let a: usize = a.parse().unwrap();
                assert!(a <= st.data.len(), "gap: chunk at {a}, have {}", st.data.len());
                let mut body = s.body.to_vec();
                if st.short_once && body.len() >= 512 << 10 {
                    // GCS persists multiples of 256 KiB.
                    st.short_once = false;
                    body.truncate(256 << 10);
                }
                st.data.truncate(a);
                st.data.extend_from_slice(&body);
            }
            if total != "*" && st.data.len() == total.parse::<usize>().unwrap() {
                let crc = crc32c_b64(crc32c::crc32c(&st.data));
                let obj = json!({"name": "big.bin", "bucket": "bkt", "size": st.data.len().to_string(), "crc32c": crc, "generation": "9"});
                st.done = Some(obj.clone());
                return Reply::json(200, obj);
            }
            let r = format!("bytes=0-{}", st.data.len() - 1);
            return Reply::new(308).header("range", &r);
        }
        Reply::gcs_error(404, "notFound", "Not Found")
    })
    .await;
    *base.lock() = mock.url();
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("upload_chunk_size", Value::Int(512 << 10)),
            ("consistency", Value::from("crc32c")),
        ],
        no_gce(),
    );
    let payload: Vec<u8> = (0..(1300 << 10)).map(|i: u32| (i % 251) as u8).collect();
    let mut w = fs
        .open_write("bkt/big.bin", &WriteOptions::default())
        .await
        .unwrap();
    for piece in payload.chunks(10_000) {
        w.write(Bytes::copy_from_slice(piece)).await.unwrap();
    }
    w.close().await.unwrap();
    w.close().await.unwrap();
    let st = state.lock();
    assert!(st.done.is_some());
    assert!(!st.short_once, "the short write happened");
    assert!(
        mock.count(|s| s.header("content-range") == Some("bytes 262144-524287/*")) == 1,
        "the unpersisted half was sent again"
    );
    assert_eq!(st.data, payload);
    // Every non-final chunk was a multiple of 256 KiB.
    for s in mock.seen().iter().filter(|s| s.method == "PUT") {
        let cr = s.header("content-range").unwrap();
        if cr.ends_with("/*") {
            assert_eq!(s.body.len() % (256 << 10), 0, "{cr}");
        }
    }
}

/// `put_file` knows where its file ends, so the last chunk carries the
/// object's size and finalizes the upload, also when the size is a multiple
/// of the chunk (gcsfs `_put_file` sends the size with every chunk): no
/// request without data follows it.
// spec: none
// gcsfs `_put_file` behaviour; GCS's resumable uploads finalize on the
// request whose Content-Range carries the total size.
#[tokio::test]
async fn put_file_of_whole_chunks_finalizes_with_its_last_chunk() {
    const CHUNK: usize = 256 << 10;
    for chunks in [1usize, 2, 3] {
        let data = Arc::new(Mutex::new(Vec::<u8>::new()));
        let st = data.clone();
        let base = Arc::new(Mutex::new(String::new()));
        let b2 = base.clone();
        let mock = Mock::start(move |s| {
            if s.method == "POST" {
                return Reply::new(200)
                    .header("location", &format!("{}/session?upload_id=1", b2.lock()));
            }
            let mut d = st.lock();
            d.extend_from_slice(&s.body);
            let total = s.header("content-range").and_then(|c| c.split_once('/'));
            if total.and_then(|(_, t)| t.parse::<usize>().ok()) == Some(d.len()) {
                let crc = crc32c_b64(crc32c::crc32c(&d));
                return Reply::json(
                    200,
                    json!({"name": "big.bin", "size": d.len().to_string(), "crc32c": crc}),
                );
            }
            Reply::new(308).header("range", &format!("bytes=0-{}", d.len() - 1))
        })
        .await;
        *base.lock() = mock.url();
        let fs = fs_with(
            &mock.url(),
            &[
                ("token", Value::from("anon")),
                ("simple_upload_threshold", Value::Int(0)),
                ("consistency", Value::from("crc32c")),
            ],
            no_gce(),
        );
        let payload: Vec<u8> = (0..chunks * CHUNK).map(|i| (i % 251) as u8).collect();
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("big.bin");
        std::fs::write(&local, &payload).unwrap();
        let opts = WriteOptions {
            block_size: Some(CHUNK),
            ..WriteOptions::default()
        };
        fs.put_file(&local, "bkt/big.bin", &opts).await.unwrap();

        assert_eq!(*data.lock(), payload);
        let seen = mock.seen();
        assert_eq!(
            seen.len(),
            1 + chunks,
            "one session start and one request per chunk"
        );
        let size = payload.len();
        let last = format!("bytes {}-{}/{size}", size - CHUNK, size - 1);
        assert_eq!(seen.last().unwrap().header("content-range"), Some(&*last));
        if chunks == 2 {
            ledger::gate("gcs.put_file.two_whole_chunks.requests", seen.len() as u64);
        }
    }
}

/// A strict resumable-upload session: data must start exactly at the
/// persisted offset (no overlap, no gap), and a transient failure may
/// still have persisted part of the chunk, as GCS documents. The client
/// must ask for the session status before sending again.
#[tokio::test]
async fn interrupted_chunks_resume_from_the_persisted_offset() {
    #[derive(Default)]
    struct S {
        data: Vec<u8>,
        fail_once: bool,
        overlaps: usize,
    }
    let state = Arc::new(Mutex::new(S {
        fail_once: true,
        ..S::default()
    }));
    let st = state.clone();
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let mock = Mock::start(move |s| {
        let mut st = st.lock();
        if s.method == "POST" {
            return Reply::new(200)
                .header("location", &format!("{}/session?upload_id=7", b2.lock()));
        }
        let cr = s.header("content-range").unwrap().to_owned();
        let (range, total) = cr.strip_prefix("bytes ").unwrap().split_once('/').unwrap();
        if range != "*" {
            let a: usize = range.split_once('-').unwrap().0.parse().unwrap();
            if a != st.data.len() {
                st.overlaps += 1;
                return Reply::gcs_error(400, "invalid", "Invalid request: offset mismatch");
            }
            let mut body = s.body.to_vec();
            if st.fail_once && body.len() >= 512 << 10 {
                // Half of the chunk persisted, then the request failed.
                st.fail_once = false;
                body.truncate(256 << 10);
                st.data.extend_from_slice(&body);
                return Reply::gcs_error(503, "backendError", "Backend Error");
            }
            st.data.extend_from_slice(&body);
        }
        if total != "*" && st.data.len() == total.parse::<usize>().unwrap() {
            return Reply::json(
                200,
                json!({"name": "o", "bucket": "bkt", "size": st.data.len().to_string()}),
            );
        }
        if st.data.is_empty() {
            return Reply::new(308);
        }
        Reply::new(308).header("range", &format!("bytes=0-{}", st.data.len() - 1))
    })
    .await;
    *base.lock() = mock.url();
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("upload_chunk_size", Value::Int(512 << 10)),
            ("simple_upload_threshold", Value::Int(1)),
            ("consistency", Value::from("size")),
        ],
        no_gce(),
    );
    let payload: Vec<u8> = (0..(1300 << 10)).map(|i: u32| (i % 241) as u8).collect();

    // A streamed upload.
    let mut w = fs
        .open_write("bkt/o", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(payload.clone())).await.unwrap();
    w.close().await.unwrap();
    {
        let st = state.lock();
        assert!(!st.fail_once, "the interrupted request happened");
        assert_eq!(st.overlaps, 0, "data was re-sent over persisted bytes");
        assert_eq!(st.data, payload);
    }
    assert!(
        mock.count(|s| s.method == "PUT"
            && s.body.is_empty()
            && s.header("content-range")
                .is_some_and(|c| c.starts_with("bytes */")))
            >= 1,
        "the session status was queried after the failure"
    );

    // An in-memory upload sends the known size in every Content-Range.
    {
        let mut st = state.lock();
        st.data.clear();
        st.fail_once = true;
    }
    let before = mock.seen().len();
    fs.pipe_file(
        "bkt/o",
        Bytes::from(payload.clone()),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    let st = state.lock();
    assert_eq!(st.overlaps, 0);
    assert_eq!(st.data, payload);
    for s in &mock.seen()[before..] {
        if let Some(cr) = s.header("content-range") {
            assert!(cr.ends_with(&format!("/{}", payload.len())), "{cr}");
        }
    }
}

/// A `close` cancelled half-way (a timeout, a dropped future) must not
/// let a later `close` commit an object without the bytes the cancelled
/// one had taken.
#[tokio::test]
async fn cancelled_close_never_commits_a_truncated_object() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let slow = Arc::new(AtomicUsize::new(1));
    let s2 = slow.clone();
    let mock = Mock::start(move |s| {
        let hang = s2.fetch_sub(1, Ordering::SeqCst) > 0;
        let reply = match s.method.as_str() {
            "POST" if s.param("uploadType").as_deref() == Some("resumable") => {
                return Reply::new(200)
                    .header("location", &format!("{}/session?upload_id=1", b2.lock()));
            }
            "POST" => Reply::json(200, object("bkt", "o", s.body.len(), 1)),
            "PUT" => {
                let cr = s.header("content-range").unwrap();
                if cr.ends_with("/*") {
                    return Reply::new(308)
                        .header("range", &format!("bytes=0-{}", s.body.len() - 1));
                }
                Reply::json(200, object("bkt", "o", 0, 1))
            }
            "DELETE" => return Reply::new(499),
            _ => return Reply::new(500),
        };
        if hang {
            reply.delay(std::time::Duration::from_secs(30))
        } else {
            reply
        }
    })
    .await;
    *base.lock() = mock.url();
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("upload_chunk_size", Value::Int(256 << 10)),
        ],
        no_gce(),
    );
    let short = std::time::Duration::from_millis(200);

    // One-request upload: the first close hangs and is cancelled.
    let mut w = fs
        .open_write("bkt/o", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from_static(b"payload")).await.unwrap();
    assert!(tokio::time::timeout(short, w.close()).await.is_err());
    assert!(
        w.close().await.is_err(),
        "a second close must not commit an empty object"
    );

    // Resumable upload: the finalizing request hangs and is cancelled.
    let mut w = fs
        .open_write("bkt/o", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(vec![7u8; (256 << 10) + 10]))
        .await
        .unwrap();
    w.flush().await.unwrap();
    slow.store(1, Ordering::SeqCst);
    assert!(tokio::time::timeout(short, w.close()).await.is_err());
    assert!(
        w.close().await.is_err(),
        "a second close must not finalize without the tail"
    );
    assert_eq!(
        mock.count(|s| s.method == "PUT" && s.header("content-range") == Some("bytes */262144")),
        0,
        "the session was finalized without its last bytes"
    );
    // The abandoned session is cancelled.
    w.abort().await.unwrap();
    assert_eq!(mock.count(|s| s.method == "DELETE"), 1);
}

#[tokio::test]
async fn aborted_uploads_cancel_the_session() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let mock = Mock::start(move |s| match s.method.as_str() {
        "POST" => Reply::new(200).header(
            "location",
            &format!("{}/session?upload_id=1&ifGenerationMatch=0", b2.lock()),
        ),
        "PUT" => Reply::new(308).header("range", &format!("bytes=0-{}", s.body.len() - 1)),
        "DELETE" => Reply::gcs_error(499, "", ""),
        // The create-only open first checks that the object is absent.
        "GET" => Reply::gcs_error(404, "notFound", "No such object"),
        _ => Reply::new(500),
    })
    .await;
    *base.lock() = mock.url();
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("upload_chunk_size", Value::Int(256 << 10)),
        ],
        no_gce(),
    );
    let opts = WriteOptions::default().with_mode(WriteMode::CreateNew);
    let mut w = fs.open_write("bkt/x.bin", &opts).await.unwrap();
    w.write(Bytes::from(vec![1u8; 300 << 10])).await.unwrap();
    w.flush().await.unwrap();
    w.abort().await.unwrap();
    w.abort().await.unwrap();
    let seen = mock.seen();
    let log: Vec<String> = seen
        .iter()
        .map(|s| format!("{} {}", s.method, s.path))
        .collect();
    assert_eq!(
        log,
        [
            "GET /storage/v1/b/bkt/o/x.bin",
            "POST /upload/storage/v1/b/bkt/o",
            "PUT /session",
            "DELETE /session"
        ]
    );
    // The upload itself stays conditional, so a writer racing in after the
    // open-time check still loses.
    assert_eq!(seen[1].param("ifGenerationMatch").as_deref(), Some("0"));
    // gcsfs drops the precondition when cancelling.
    assert_eq!(seen[3].param("ifGenerationMatch"), None);
    assert!(w.write(Bytes::from_static(b"x")).await.is_err());

    // Dropping an unfinished upload cancels it in the background.
    let mut w = fs
        .open_write("bkt/y.bin", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from(vec![1u8; 300 << 10])).await.unwrap();
    w.flush().await.unwrap();
    drop(w);
    for _ in 0..100 {
        if mock.count(|s| s.method == "DELETE") == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(mock.count(|s| s.method == "DELETE"), 2);
}

#[tokio::test]
async fn small_writes_are_one_request_and_create_new_maps_412() {
    let exists = Arc::new(Mutex::new(false));
    let e2 = exists.clone();
    let mock = Mock::start(move |s| {
        if s.method == "POST" && s.path == "/upload/storage/v1/b/bkt/o" {
            let mut ex = e2.lock();
            if s.param("ifGenerationMatch").as_deref() == Some("0") && *ex {
                return Reply::gcs_error(412, "conditionNotMet", "Precondition failed");
            }
            *ex = true;
            let len = s.body.len();
            return Reply::json(
                200,
                json!({"name": s.param("name").unwrap_or_default(), "size": len.to_string()}),
            );
        }
        Reply::new(500)
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let mut w = fs
        .open_write("bkt/a.csv", &WriteOptions::default())
        .await
        .unwrap();
    w.write(Bytes::from_static(b"x,y\n")).await.unwrap();
    w.close().await.unwrap();
    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].param("uploadType").as_deref(), Some("media"));
    assert_eq!(
        seen[0].header("content-type"),
        Some("text/csv"),
        "guessed from the name"
    );
    assert_eq!(&seen[0].body[..], b"x,y\n");
    let opts = WriteOptions::default().with_mode(WriteMode::CreateNew);
    let e = fs
        .pipe_file("bkt/a.csv", Bytes::from_static(b"z"), &opts)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(e.http_status(), Some(412));
    // Metadata makes it a multipart upload with a random boundary.
    let mut o = WriteOptions::default();
    o.metadata.insert("k".into(), "v".into());
    o.content_type = Some("text/plain".into());
    fs.pipe_file("bkt/m.txt", Bytes::from_static(b"payload"), &o)
        .await
        .unwrap();
    let last = mock.seen().pop().unwrap();
    assert_eq!(last.param("uploadType").as_deref(), Some("multipart"));
    let ct = last.header("content-type").unwrap();
    let boundary = ct.strip_prefix("multipart/related; boundary=").unwrap();
    let body = String::from_utf8(last.body.to_vec()).unwrap();
    assert!(body.starts_with(&format!("--{boundary}\r\n")));
    assert!(
        body.contains(r#"{"metadata":{"k":"v"},"name":"m.txt"}"#),
        "{body}"
    );
    assert!(
        body.contains("Content-Type: text/plain\r\n\r\npayload\r\n"),
        "{body}"
    );
    assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    // Unknown write options are rejected.
    let mut o = WriteOptions::default();
    o.extra.insert("bogus".into(), Value::Int(1));
    assert_eq!(
        fs.pipe_file("bkt/q", Bytes::new(), &o)
            .await
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
}

#[tokio::test]
async fn pinned_reads_fail_cleanly_when_the_object_is_replaced() {
    let mock = Mock::start(|s| {
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", 100, 5));
        }
        if s.path == "/download/storage/v1/b/bkt/o/obj" {
            return match s.param("generation").as_deref() {
                Some("5") => Reply::gcs_error(404, "notFound", "No such object"),
                Some(_) => Reply::new(500),
                None => Reply::new(206)
                    .header("content-range", "bytes 0-9/100")
                    .body(vec![7u8; 10]),
            };
        }
        Reply::new(500)
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let h = fs
        .open_read("bkt/obj", &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(h.size(), 100);
    let e = h.read_at(0, 10).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed, "{e}");
    let unpinned = ReadOptions {
        pin_version: false,
        ..ReadOptions::default()
    };
    let h = fs.open_read("bkt/obj", &unpinned).await.unwrap();
    assert_eq!(h.read_at(0, 10).await.unwrap().len(), 10);
    // An explicitly requested generation that is gone is NotFound.
    let explicit = ReadOptions {
        version: Some("5".into()),
        ..ReadOptions::default()
    };
    let h = fs.open_read("bkt/obj", &explicit).await.unwrap();
    assert_eq!(
        h.read_at(0, 10).await.unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn cat_ranges_rereads_when_generations_differ() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    const LEN: usize = 3 << 20;
    let data_v = |g: u8| -> Vec<u8> { vec![g; LEN] };
    let mock = Mock::start(move |s| {
        if s.path != "/download/storage/v1/b/bkt/o/obj" {
            return Reply::new(500);
        }
        let range = s
            .header("range")
            .unwrap()
            .strip_prefix("bytes=")
            .unwrap()
            .to_owned();
        let (a, b) = range.split_once('-').unwrap();
        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
        let gen_ = match s.param("generation") {
            Some(g) => g.parse::<u8>().unwrap(),
            // Unpinned requests alternate between two versions.
            None => 1 + (n2.fetch_add(1, Ordering::SeqCst) % 2) as u8,
        };
        Reply::new(206)
            .header("content-range", &format!("bytes {a}-{b}/{LEN}"))
            .header("x-goog-generation", &gen_.to_string())
            .body(data_v(gen_)[a..=b].to_vec())
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    // Far apart: two separate GETs.
    let got = fs
        .cat_ranges("bkt/obj", &[0..10, 3_000_000..3_000_010, 5..5])
        .await
        .unwrap();
    assert_eq!(got[0], vec![2u8; 10]);
    assert_eq!(got[1], vec![2u8; 10]);
    assert!(got[2].is_empty());
    let pinned: Vec<_> = mock
        .seen()
        .into_iter()
        .filter(|s| s.param("generation").is_some())
        .collect();
    assert_eq!(pinned.len(), 2);
    assert!(
        pinned
            .iter()
            .all(|s| s.param("generation").as_deref() == Some("2"))
    );
}

/// A mock bucket holding one object `bkt/obj` of `data` at generation 7:
/// ranged media GETs (404 for any other pinned generation) and the object
/// resource.
async fn one_object(data: Vec<u8>) -> Mock {
    Mock::start(move |s| {
        let len = data.len();
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", len, 7));
        }
        if s.path != "/download/storage/v1/b/bkt/o/obj" {
            return Reply::gcs_error(404, "notFound", "No such object");
        }
        if s.param("generation").is_some_and(|g| g != "7") {
            return Reply::gcs_error(404, "notFound", "No such object");
        }
        let Some(range) = s.header("range").and_then(|r| r.strip_prefix("bytes=")) else {
            return Reply::new(200)
                .header("x-goog-generation", "7")
                .body(data.clone());
        };
        let (a, b) = range.split_once('-').unwrap();
        let (a, b) = match (a.parse::<usize>(), b.parse::<usize>()) {
            (Ok(a), Ok(b)) => (a, b.min(len - 1)),
            (Ok(a), Err(_)) => (a, len - 1),
            (Err(_), Ok(n)) => (len.saturating_sub(n), len - 1),
            _ => return Reply::new(400),
        };
        if a >= len {
            return Reply::new(416).header("content-range", &format!("bytes */{len}"));
        }
        Reply::new(206)
            .header("content-range", &format!("bytes {a}-{b}/{len}"))
            .header("x-goog-generation", "7")
            .body(data[a..=b].to_vec())
    })
    .await
}

// spec: none
// gcsfs `_info` asks for the object and lists only when there is none; the
// counts are the ledger's.
#[tokio::test]
async fn info_of_a_file_is_one_request_and_of_a_directory_two() {
    let mock = Mock::start(|s| {
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", 3, 7));
        }
        if s.path == "/storage/v1/b/bkt/o" {
            return Reply::json(
                200,
                json!({"kind": "storage#objects", "prefixes": ["dir/sub/"]}),
            );
        }
        Reply::gcs_error(404, "notFound", "Not Found")
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());

    let i = fs.info("bkt/obj").await.unwrap();
    assert_eq!((i.name.as_str(), i.size), ("bkt/obj", 3));
    let seen = mock.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/storage/v1/b/bkt/o/obj");
    ledger::gate("gcs.info.file.requests", seen.len() as u64);

    let d = fs.info("bkt/dir").await.unwrap();
    assert_eq!(d.name, "bkt/dir");
    assert_eq!(d.file_type, fsfast_core::FileType::Directory);
    let seen: Vec<Seen> = mock.seen().into_iter().skip(1).collect();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].path, "/storage/v1/b/bkt/o/dir");
    assert_eq!(seen[1].path, "/storage/v1/b/bkt/o");
    ledger::gate("gcs.info.directory.requests", seen.len() as u64);
}

fn is_media(s: &Seen) -> bool {
    s.path.starts_with("/download/")
}

/// `read_range` is one media GET that returns the bytes with the object's
/// size and generation; that info, passed back as `ReadOptions::known`,
/// opens a handle without a metadata request, pinned to the generation.
#[tokio::test]
async fn read_range_is_one_get_and_its_info_opens_without_a_metadata_request() {
    let data: Vec<u8> = (0..(5u32 << 20) + 7).map(|i| (i * 3) as u8).collect();
    let n = data.len() as u64;
    let mock = one_object(data.clone()).await;
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("request_size", Value::Int(1 << 20)),
        ],
        no_gce(),
    );

    let r = fs
        .read_range(
            "bkt/obj",
            ByteRange::Bounded {
                start: 10,
                end: 1000,
            },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(mock.seen().len(), 1);
    ledger::gate("gcs.read_range.small.requests", mock.seen().len() as u64);
    assert!(is_media(&mock.seen()[0]));
    assert_eq!(r.range, 10..1000);
    assert_eq!(&r.data[..], &data[10..1000]);
    assert_eq!(r.info.name, "bkt/obj");
    assert_eq!(r.info.size, n);
    assert_eq!(r.info.version.as_deref(), Some("7"));

    // Open from that info: no request, and every read carries generation=7.
    let before = mock.seen().len();
    let h = fs
        .open_read(
            "bkt/obj",
            &ReadOptions::default().with_known(r.info.clone()),
        )
        .await
        .unwrap();
    assert_eq!(mock.seen().len(), before, "known info must replace the GET");
    ledger::gate(
        "gcs.open_read.known.requests",
        (mock.seen().len() - before) as u64,
    );
    assert_eq!(h.size(), n);
    assert_eq!(
        &h.read_at(1000, data.len() - 1000).await.unwrap()[..],
        &data[1000..]
    );
    let after: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
    assert!(!after.is_empty());
    assert!(
        after
            .iter()
            .all(|s| is_media(s) && s.param("generation").as_deref() == Some("7"))
    );

    // Suffix ranges resolve against the real size, in one GET.
    let before = mock.seen().len();
    let r = fs
        .read_range("bkt/obj", ByteRange::Suffix(9), &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(
        (r.range.clone(), &r.data[..]),
        (n - 9..n, &data[data.len() - 9..])
    );
    assert_eq!(mock.seen().len(), before + 1);

    // The whole object: first part, then the rest pinned to its generation,
    // with no metadata request and no byte asked for twice.
    let before = mock.seen().len();
    let r = fs
        .read_range("bkt/obj", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(r.range, 0..n);
    assert_eq!(&r.data[..], &data[..]);
    let gets: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
    assert_eq!(gets.len(), 6);
    ledger::gate(
        "gcs.read_range.5mib_in_1mib_parts.requests",
        gets.len() as u64,
    );
    assert!(gets.iter().all(is_media));
    assert!(gets[0].param("generation").is_none());
    assert!(
        gets[1..]
            .iter()
            .all(|s| s.param("generation").as_deref() == Some("7"))
    );
    let mut asked: Vec<(u64, u64)> = gets
        .iter()
        .map(|g| {
            let r = g.header("range").unwrap().trim_start_matches("bytes=");
            let (a, b) = r.split_once('-').unwrap();
            (a.parse().unwrap(), b.parse::<u64>().unwrap() + 1)
        })
        .collect();
    asked.sort();
    assert_eq!(asked[0].0, 0);
    assert!(asked.windows(2).all(|w| w[0].1 == w[1].0), "{asked:?}");

    // A range past the end takes the generic path and reads as empty.
    let r = fs
        .read_range(
            "bkt/obj",
            ByteRange::Bounded {
                start: n + 5,
                end: n + 9,
            },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!((r.range, r.data.len(), r.info.size), (n..n, 0, n));
}

/// Known metadata that is stale fails the first read with
/// `PreconditionFailed`; metadata that cannot pin is ignored and the object
/// resource is fetched.
#[tokio::test]
async fn stale_or_unpinnable_known_info_is_never_trusted() {
    use fsfast_core::FileInfo;
    let data = vec![9u8; 100];
    let mock = one_object(data).await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let mut stale = FileInfo::file("bkt/obj", 100);
    stale.version = Some("6".into());

    let h = fs
        .open_read("bkt/obj", &ReadOptions::default().with_known(stale.clone()))
        .await
        .unwrap();
    assert!(mock.seen().is_empty());
    let e = h.read_at(0, 10).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed, "{e}");
    let mut dst = [0u8; 10];
    let e = h.read_at_into(0, &mut dst).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PreconditionFailed, "{e}");

    let ignored = [
        (
            "no generation",
            ReadOptions::default().with_known(FileInfo::file("bkt/obj", 100)),
        ),
        (
            "unpinned",
            ReadOptions {
                pin_version: false,
                ..ReadOptions::default()
            }
            .with_known(stale.clone()),
        ),
        (
            "other path",
            ReadOptions::default().with_known(FileInfo {
                name: "bkt/other".into(),
                ..stale.clone()
            }),
        ),
        (
            "directory",
            ReadOptions::default().with_known(FileInfo::directory("bkt/obj")),
        ),
    ];
    for (what, opts) in ignored {
        let before = mock.seen().len();
        let h = fs.open_read("bkt/obj", &opts).await.unwrap();
        let seen: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
        assert_eq!(seen.len(), 1, "{what}");
        assert!(!is_media(&seen[0]), "{what}");
        assert_eq!(h.read_at(0, 10).await.unwrap().len(), 10, "{what}");
    }
}

/// `read_at_into` returns the bytes `read_at` returns with the same number
/// of pinned GETs, for single-request and parallel reads and at EOF.
#[tokio::test]
async fn read_at_into_fills_the_destination_like_read_at() {
    let data: Vec<u8> = (0..(5u32 << 20) + 7).map(|i| (i * 7) as u8).collect();
    let mock = one_object(data.clone()).await;
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("request_size", Value::Int(1 << 20)),
        ],
        no_gce(),
    );
    let h = fs
        .open_read("bkt/obj", &ReadOptions::default())
        .await
        .unwrap();
    assert!(h.fills_caller_buffers());
    let n = data.len();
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
        let before = mock.seen().len();
        let want = h.read_at(off as u64, len).await.unwrap();
        let plain = mock.seen().len() - before;
        let before = mock.seen().len();
        let mut dst = vec![0xEEu8; len];
        let got = h.read_at_into(off as u64, &mut dst).await.unwrap();
        assert_eq!(got, want.len(), "offset {off} len {len}");
        assert_eq!(&dst[..got], &want[..], "offset {off} len {len}");
        assert!(
            dst[got..].iter().all(|b| *b == 0xEE),
            "offset {off} len {len}"
        );
        let seen: Vec<Seen> = mock.seen().into_iter().skip(before).collect();
        assert_eq!(seen.len(), plain, "offset {off} len {len}");
        assert!(
            seen.iter()
                .all(|s| s.param("generation").as_deref() == Some("7")),
            "offset {off} len {len}"
        );
    }
}

#[tokio::test]
async fn whole_downloads_are_crc32c_checked() {
    let good = b"hello world".to_vec();
    let mock = Mock::start(move |s| {
        let crc = if s.path.ends_with("/bad") {
            crc32c_b64(crc32c::crc32c(b"something else"))
        } else {
            crc32c_b64(crc32c::crc32c(&good))
        };
        Reply::new(206)
            .header("content-range", "bytes 0-10/11")
            .header(
                "x-goog-hash",
                &format!("crc32c={crc},md5=XrY7u+Ae7tCTyyK7j1rNww=="),
            )
            .header("x-goog-generation", "3")
            .body(good.clone())
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    assert_eq!(
        &fs.cat_file("bkt/good", ByteRange::Full).await.unwrap()[..],
        b"hello world"
    );
    let e = fs.cat_file("bkt/bad", ByteRange::Full).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Io);
    assert!(e.details().contains(&Detail::Code("ChecksumError".into())));
    // Partial reads are not checked; neither is anything with
    // verify_crc32c=False.
    assert_eq!(
        fs.cat_file("bkt/bad", ByteRange::Bounded { start: 0, end: 5 })
            .await
            .unwrap()
            .len(),
        5
    );
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("verify_crc32c", Value::Bool(false)),
        ],
        no_gce(),
    );
    assert!(fs.cat_file("bkt/bad", ByteRange::Full).await.is_ok());
    // get_file checks too, and leaves no file behind on a mismatch.
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("sub/out.bin");
    fs.get_file("bkt/good", &local).await.unwrap();
    assert_eq!(std::fs::read(&local).unwrap(), b"hello world");
    let local2 = dir.path().join("out2.bin");
    assert!(fs.get_file("bkt/bad", &local2).await.is_err());
    assert!(!local2.exists());
    // Nor does it touch the file that was there.
    assert!(fs.get_file("bkt/bad", &local).await.is_err());
    assert_eq!(std::fs::read(&local).unwrap(), b"hello world");
    let count = |d: &std::path::Path| std::fs::read_dir(d).unwrap().count();
    assert_eq!((count(dir.path()), count(&dir.path().join("sub"))), (1, 1));
}

#[tokio::test]
async fn errors_map_to_precise_kinds_and_transient_ones_are_retried() {
    let flaky = Arc::new(AtomicUsize::new(0));
    let f2 = flaky.clone();
    let mock = Mock::start(move |s| match s.path.as_str() {
        "/storage/v1/b/bkt/o/forbidden" => Reply::gcs_error(
            403,
            "forbidden",
            "anon does not have storage.objects.get access",
        ),
        "/storage/v1/b/bkt/o" if s.param("prefix").as_deref() == Some("forbidden") => {
            empty_listing()
        }
        "/storage/v1/b/bkt/o" => empty_listing(),
        "/storage/v1/b/bkt/o/flaky" => {
            if f2.fetch_add(1, Ordering::SeqCst) < 2 {
                Reply::gcs_error(429, "rateLimitExceeded", "slow down")
            } else {
                Reply::json(200, object("bkt", "flaky", 1, 1))
            }
        }
        "/storage/v1/b/full" => Reply::gcs_error(
            409,
            "conflict",
            "The bucket you tried to delete is not empty.",
        ),
        "/storage/v1/b/bkt/o/server" => Reply::gcs_error(503, "backendError", "unavailable"),
        _ => Reply::gcs_error(404, "notFound", "Not Found"),
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    // 403 on the object GET falls back to a listing (gcsfs), which finds
    // nothing: NotFound.
    let e = fs.info("bkt/forbidden").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    let e = fs
        .cat_file("bkt/forbidden", ByteRange::Full)
        .await
        .unwrap_err();
    assert_eq!(
        e.kind(),
        ErrorKind::NotFound,
        "media GETs go elsewhere in the mock"
    );
    let e = fs
        .open_read("bkt/missing", &ReadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert!(e.details().contains(&Detail::Http(404)));
    assert!(e.details().contains(&Detail::Code("notFound".into())));
    assert_eq!(e.path(), Some("bkt/missing"));
    assert_eq!(fs.info("bkt/flaky").await.unwrap().size, 1);
    assert_eq!(flaky.load(Ordering::SeqCst), 3);
    assert!(fs.stats().snapshot().retries >= 2);
    let e = fs.rmdir("full").await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::DirectoryNotEmpty);
    let e = fs
        .open_read("bkt/server", &ReadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Throttled);
    assert_eq!(e.http_status(), Some(503));
    assert_eq!(
        mock.count(|s| s.path == "/storage/v1/b/bkt/o/server"),
        3,
        "1 + max_retries attempts"
    );
}

#[tokio::test]
async fn forbidden_object_get_falls_back_to_listing() {
    let mock = Mock::start(|s| match s.path.as_str() {
        "/storage/v1/b/bkt/o/obj" => Reply::gcs_error(403, "forbidden", "no get"),
        "/storage/v1/b/bkt/o" if s.param("prefix").as_deref() == Some("obj") => Reply::json(
            200,
            json!({"items": [object("bkt", "obj", 3, 7), object("bkt", "obj2", 1, 1)]}),
        ),
        "/storage/v1/b/bkt/o" => empty_listing(),
        _ => Reply::new(500),
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let i = fs.info("bkt/obj").await.unwrap();
    assert_eq!((i.name.as_str(), i.size), ("bkt/obj", 3));
}

#[tokio::test]
async fn version_aware_paths_address_generations() {
    let mock = Mock::start(|s| match s.path.as_str() {
        "/storage/v1/b/bkt/o/k" => {
            let g: u64 = s
                .param("generation")
                .unwrap_or_else(|| "9".into())
                .parse()
                .unwrap();
            Reply::json(200, object("bkt", "k", 3, g))
        }
        "/download/storage/v1/b/bkt/o/k" => Reply::new(206)
            .header("content-range", "bytes 0-2/3")
            .header(
                "x-goog-generation",
                &s.param("generation").unwrap_or_else(|| "9".into()),
            )
            .body("abc"),
        "/storage/v1/b/bkt/o" => empty_listing(),
        _ => Reply::gcs_error(404, "notFound", "nf"),
    })
    .await;
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("version_aware", Value::Bool(true)),
        ],
        no_gce(),
    );
    assert!(fs.capabilities().versioning);
    let i = fs.info("gs://bkt/k#123").await.unwrap();
    assert_eq!(i.version.as_deref(), Some("123"));
    fs.cat_file("bkt/k?generation=456", ByteRange::Full)
        .await
        .unwrap();
    let dl = mock
        .seen()
        .into_iter()
        .find(|s| s.path.starts_with("/download"))
        .unwrap();
    assert_eq!(dl.param("generation").as_deref(), Some("456"));
    assert_eq!(
        fs.split_path("bkt/k#77"),
        ("bkt".into(), "k".into(), Some("77".into()))
    );
    assert_eq!(
        fs.url("bkt/a b#5", None).unwrap(),
        format!(
            "{}/download/storage/v1/b/bkt/o/a%20b?alt=media&generation=5",
            mock.url()
        )
    );
    let e = fs
        .pipe_file("bkt/k#5", Bytes::new(), &WriteOptions::default())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    // Without version awareness '#' is part of the name.
    let plain = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    assert_eq!(plain.split_path("bkt/k#77").1, "k#77");
}

#[tokio::test]
async fn probes_and_uploads_ask_for_small_responses() {
    // `info` of a path that is only a non-empty object named `d/` (with a
    // trailing slash): the probe listing asks for names and sizes only,
    // then the object's full resource is fetched.
    let mock = Mock::start(|s| match (s.method.as_str(), s.path.as_str()) {
        ("GET", "/storage/v1/b/bkt/o/d") => Reply::gcs_error(404, "notFound", "No such object"),
        ("GET", "/storage/v1/b/bkt/o") => {
            Reply::json(200, json!({"items": [{"name": "d/", "size": "4"}]}))
        }
        ("GET", "/storage/v1/b/bkt/o/d%2F") => Reply::json(200, object("bkt", "d/", 4, 9)),
        ("POST", "/upload/storage/v1/b/bkt/o") => {
            Reply::json(200, json!({"name": "up", "size": "2", "generation": "5"}))
        }
        ("POST", p) if p.contains("/rewriteTo/") => Reply::json(200, json!({"done": true})),
        _ => Reply::new(500),
    })
    .await;
    let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
    let i = fs.info("bkt/d").await.unwrap();
    assert_eq!((i.name.as_str(), i.size, i.is_file()), ("bkt/d/", 4, true));
    assert!(
        i.extra.contains_key("generation"),
        "full resource: {:?}",
        i.extra.keys()
    );
    fs.pipe_file(
        "bkt/up",
        Bytes::from_static(b"hi"),
        &WriteOptions::default(),
    )
    .await
    .unwrap();
    fs.cp_file("bkt/up", "bkt/copy").await.unwrap();
    let seen = mock.seen();
    let listing = seen
        .iter()
        .find(|s| s.path == "/storage/v1/b/bkt/o")
        .unwrap();
    assert_eq!(
        listing.param("fields").as_deref(),
        Some("items(name,size),prefixes,nextPageToken")
    );
    assert_eq!(listing.param("maxResults").as_deref(), Some("1"));
    let full = seen
        .iter()
        .find(|s| s.path == "/storage/v1/b/bkt/o/d%2F")
        .unwrap();
    assert_eq!(full.param("fields"), None);
    let up = seen
        .iter()
        .find(|s| s.path.starts_with("/upload/"))
        .unwrap();
    assert_eq!(
        up.param("fields").as_deref(),
        Some("name,size,md5Hash,crc32c,generation")
    );
    let rw = seen
        .iter()
        .find(|s| s.path.contains("/rewriteTo/"))
        .unwrap();
    assert_eq!(rw.param("fields").as_deref(), Some("done,rewriteToken"));
}

/// ADR-0004 step 4: with live hints (`TunedHints` + `HintsView`) the
/// filesystem's and a handle's `io_hints()` equal what the backend copied
/// before: the construction-time value, with an open-time `block_size`
/// replacing `request_size` (and `0` ignored).
#[tokio::test]
async fn live_hints_equal_the_copied_values() {
    use fsfast_core::IoHints;
    let mock = Mock::start(|s| {
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", 100, 5));
        }
        Reply::new(500)
    })
    .await;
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
        (vec![("request_size", Value::Int(64 << 20))], 64 << 20, 16),
    ] {
        let mut pairs = vec![("token", Value::from("anon"))];
        pairs.extend(extra);
        let fs = fs_with(&mock.url(), &pairs, no_gce());
        // What `with_options_in` built (and every handle copied) before.
        let old = IoHints {
            request_size: rs,
            max_concurrency: mc,
            coalesce_gap: 1 << 20,
            max_coalesced: (rs as u64).max(32 << 20),
        };
        assert_eq!(fs.io_hints(), old);
        for (bs, want) in [(None, rs), (Some(0), rs), (Some(4096), 4096)] {
            let h = fs
                .open_read(
                    "bkt/obj",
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

/// How many requests the client lets into flight at once: a fresh instance
/// fetches `reads` small blobs from a mock that holds every reply back, and the
/// requests that arrive are counted. Waits (generously: a loaded machine may
/// stall) for `expected` of them, then a moment for any beyond.
async fn first_wave(extra: &[(&str, Value)], reads: usize, expected: usize) -> usize {
    let held = std::time::Duration::from_secs(600);
    let body = b"0123456789abcdef".to_vec();
    let mock = Mock::start(move |_s| {
        Reply::new(206)
            .header("content-range", "bytes 0-15/16")
            .header(
                "x-goog-hash",
                &format!("crc32c={}", crc32c_b64(crc32c::crc32c(&body))),
            )
            .header("x-goog-generation", "1")
            .body(body.clone())
            .delay(held)
    })
    .await;
    let mut pairs = vec![("token", Value::from("anon"))];
    pairs.extend(extra.iter().cloned());
    let fs = fs_with(&mock.url(), &pairs, no_gce());
    let futs: Vec<_> = (0..reads)
        .map(|i| {
            let fs = &fs;
            async move { fs.cat_file(&format!("bkt/f{i}"), ByteRange::Full).await }
        })
        .collect();
    let mut reading = std::pin::pin!(futures::future::join_all(futs));
    let counted = async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while mock.seen().len() < expected && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        mock.seen().len()
    };
    tokio::select! {
        _ = &mut reading => panic!("a read ended without a reply"),
        n = counted => n,
    }
}

/// W4r (many small `cat` calls on a fresh instance): the per-host limit
/// starts at its ceiling (64, as S3), so 64 small GETs go out in the first
/// round trip instead of 16 followed by a slow +1-per-window ramp (which
/// made 200 files cost ~11 round trips at 80 ms RTT). An explicit
/// `limit_per_host` stays a ceiling for the first wave too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_instance_starts_with_64_requests_per_host() {
    assert_eq!(first_wave(&[], 64, 64).await, 64);
    assert_eq!(
        first_wave(&[("limit_per_host", Value::Int(8))], 32, 8).await,
        8
    );
}

/// `one_object`, stored with `Content-Encoding: gzip`, served as Cloud
/// Storage serves such objects: as stored (ranges honoured, the encoding
/// named) to a request that accepts gzip; otherwise decompressed, whole,
/// whatever `Range` says.
async fn gzip_object(stored: Vec<u8>, plain: Vec<u8>) -> Mock {
    Mock::start(move |s| {
        let len = stored.len();
        if s.path == "/storage/v1/b/bkt/o/obj" {
            return Reply::json(200, object("bkt", "obj", len, 7));
        }
        if s.path != "/download/storage/v1/b/bkt/o/obj" {
            return Reply::gcs_error(404, "notFound", "No such object");
        }
        let accepts = s
            .header("accept-encoding")
            .is_some_and(|v| v.split(',').any(|e| e.trim() == "gzip"));
        if !accepts {
            return Reply::new(200)
                .header("x-goog-generation", "7")
                .header("x-goog-stored-content-encoding", "gzip")
                .body(plain.clone());
        }
        let as_stored = |r: Reply| {
            r.header("x-goog-generation", "7")
                .header("content-encoding", "gzip")
                .header("x-goog-stored-content-encoding", "gzip")
        };
        let Some(range) = s.header("range").and_then(|r| r.strip_prefix("bytes=")) else {
            return as_stored(Reply::new(200)).body(stored.clone());
        };
        let (a, b) = range.split_once('-').unwrap();
        let (a, b) = match (a.parse::<usize>(), b.parse::<usize>()) {
            (Ok(a), Ok(b)) => (a, b.min(len - 1)),
            (Ok(a), Err(_)) => (a, len - 1),
            (Err(_), Ok(n)) => (len.saturating_sub(n), len - 1),
            _ => return Reply::new(400),
        };
        if a >= len {
            return Reply::new(416).header("content-range", &format!("bytes */{len}"));
        }
        as_stored(Reply::new(206))
            .header("content-range", &format!("bytes {a}-{b}/{len}"))
            .body(stored[a..=b].to_vec())
    })
    .await
}

// spec: none
// Cloud Storage "Transcoding of gzip-compressed files": a request without
// `Accept-Encoding: gzip` for an object stored with `Content-Encoding:
// gzip` is answered decompressed and its `Range` header is "silently
// ignored"; with the header the object is "served as-is". The object's
// size, generation and CRC32C describe the stored bytes, so those are what
// every read returns (as Cloud Storage FUSE does); reading the decompressed
// form by range is not possible.
#[tokio::test]
async fn gzip_stored_objects_read_as_stored_with_working_ranges() {
    let stored: Vec<u8> = (0..(3u32 << 20) + 5).map(|i| (i * 7) as u8).collect();
    let plain: Vec<u8> = (0..(9u32 << 20)).map(|i| (i * 11) as u8).collect();
    let n = stored.len();
    let mock = gzip_object(stored.clone(), plain).await;
    let fs = fs_with(
        &mock.url(),
        &[
            ("token", Value::from("anon")),
            ("request_size", Value::Int(1 << 20)),
        ],
        no_gce(),
    );

    assert!(fs.cat_file("bkt/obj", ByteRange::Full).await.unwrap()[..] == stored[..]);
    let part = fs
        .cat_file(
            "bkt/obj",
            ByteRange::Bounded {
                start: 100,
                end: 150,
            },
        )
        .await
        .unwrap();
    assert!(part[..] == stored[100..150]);
    let tail = fs.cat_file("bkt/obj", ByteRange::Suffix(9)).await.unwrap();
    assert!(tail[..] == stored[n - 9..]);

    let h = fs
        .open_read("bkt/obj", &ReadOptions::default())
        .await
        .unwrap();
    assert_eq!(h.info().size, n as u64);
    assert!(h.read_at(5, 1000).await.unwrap()[..] == stored[5..1005]);
    assert!(h.read_at(0, n).await.unwrap()[..] == stored[..]);
    let mut dst = vec![0u8; n - 7];
    assert_eq!(h.read_at_into(7, &mut dst).await.unwrap(), n - 7);
    assert!(dst[..] == stored[7..]);

    let r = fs
        .read_range("bkt/obj", ByteRange::From(1 << 20), &ReadOptions::default())
        .await
        .unwrap();
    assert!(r.data[..] == stored[1 << 20..]);
    assert_eq!(r.info.size, n as u64);

    for s in mock.seen().iter().filter(|s| is_media(s)) {
        assert_eq!(s.header("accept-encoding"), Some("gzip"), "{}", s.path);
    }
}

// spec: none
// fsfast's own rule (docs/DST_PLAN.md section 14, decision 3): a create-only
// upload (`ifGenerationMatch=0`) is retried only when Cloud Storage refused
// it (429). After a failure that leaves it open whether the object was
// created (here: created, then answered 500), a retry would get 412 and
// report the caller's own object as `AlreadyExists`.
#[tokio::test]
async fn create_only_uploads_are_retried_only_when_refused() {
    // (objects created, upload requests seen, status of the first answer)
    let state = Arc::new(Mutex::new((0u32, 0u32)));
    for first in [500u16, 503, 429] {
        *state.lock() = (0, 0);
        let st = state.clone();
        let mock = Mock::start(move |s| {
            if s.method != "POST" || s.path != "/upload/storage/v1/b/bkt/o" {
                return Reply::new(404);
            }
            let mut g = st.lock();
            g.1 += 1;
            if g.1 == 1 && first == 429 {
                // Refused: nothing is created.
                return Reply::gcs_error(429, "rateLimitExceeded", "slow down");
            }
            if g.0 > 0 {
                return Reply::gcs_error(412, "conditionNotMet", "Precondition failed");
            }
            g.0 += 1;
            if g.1 == 1 {
                // Created, but the caller is told it failed.
                return Reply::gcs_error(first, "backendError", "try again");
            }
            Reply::json(
                200,
                json!({"name": s.param("name").unwrap_or_default(), "size": s.body.len().to_string()}),
            )
        })
        .await;
        let fs = fs_with(&mock.url(), &[("token", Value::from("anon"))], no_gce());
        let opts = WriteOptions::default().with_mode(WriteMode::CreateNew);
        let r = fs
            .pipe_file("bkt/lock", Bytes::from_static(b"z"), &opts)
            .await;
        let (created, requests) = *state.lock();
        assert_eq!(created, 1, "{first}");
        if first == 429 {
            r.unwrap_or_else(|e| panic!("{first}: {e}"));
            assert_eq!(requests, 2, "{first}");
        } else {
            let e = r.expect_err("the outcome is unknown");
            assert_ne!(e.kind(), ErrorKind::AlreadyExists, "{first}: {e}");
            assert!(!e.is_retryable(), "{first}: {e}");
            assert!(e.to_string().contains("unknown"), "{first}: {e}");
            assert_eq!(requests, 1, "{first}");
        }
    }
}
