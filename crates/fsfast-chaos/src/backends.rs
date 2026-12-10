//! The real fsfast backends, built to reach the emulators through a proxy.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use fsfast_core::{FileSystem, Options, Value};

use crate::origin::Origin;

/// The backends this tier drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// fsfast-s3 against RustFS.
    S3,
    /// fsfast-gcs against fake-gcs-server.
    Gcs,
    /// fsfast-azure against Azurite.
    Azure,
    /// fsfast-http against the in-process origin.
    Http,
    /// fsfast-smb against Samba.
    Smb,
    /// fsfast-sftp against OpenSSH.
    Sftp,
}

impl Kind {
    /// All of them.
    pub const ALL: [Kind; 6] = [
        Kind::S3,
        Kind::Gcs,
        Kind::Azure,
        Kind::Http,
        Kind::Smb,
        Kind::Sftp,
    ];

    /// Lower-case name (`FSFAST_CHAOS_BACKENDS` uses these).
    pub fn name(self) -> &'static str {
        match self {
            Kind::S3 => "s3",
            Kind::Gcs => "gcs",
            Kind::Azure => "azure",
            Kind::Http => "http",
            Kind::Smb => "smb",
            Kind::Sftp => "sftp",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What the workload may do on a backend, and its write semantics.
#[derive(Debug, Clone)]
pub struct Profile {
    /// `rm_file`.
    pub rm: bool,
    /// `ls` of the run directory.
    pub ls: bool,
    /// `cp_file`.
    pub copy: bool,
    /// `mv_file`.
    pub mv: bool,
    /// `WriteMode::CreateNew`.
    pub create_new: bool,
    /// Failed writes may leave partial content (SMB, SFTP).
    pub in_place_writes: bool,
    /// Size of "large" writes: above the multipart / block threshold.
    pub large: usize,
}

/// The service a backend talks to, as `host:port`, plus anything that must
/// live as long as the run (the HTTP origin).
pub struct Upstream {
    /// `host:port`.
    pub addr: String,
    /// The in-process origin (HTTP only).
    pub origin: Option<Origin>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn host_port(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let hp = rest.split('/').next()?;
    Some(hp.to_owned())
}

fn state_dir() -> PathBuf {
    PathBuf::from(env("FSFAST_TEST_STATE").unwrap_or_else(|| "/tmp/fsfast-test".into()))
}

/// The upstream of `kind` from the `scripts/test-services.sh env`
/// settings, or `None` when they are not set.
pub async fn upstream(kind: Kind) -> Option<Upstream> {
    let addr = match kind {
        Kind::S3 => host_port(&env("FSFAST_TEST_S3_ENDPOINT")?)?,
        Kind::Gcs => host_port(&env("FSFAST_TEST_GCS_ENDPOINT")?)?,
        Kind::Azure => host_port(&env("FSFAST_TEST_AZURE_ENDPOINT")?)?,
        Kind::Smb => format!(
            "{}:{}",
            env("FSFAST_TEST_SMB_HOST")?,
            env("FSFAST_TEST_SMB_PORT").unwrap_or_else(|| "445".into())
        ),
        Kind::Sftp => format!(
            "{}:{}",
            env("FSFAST_TEST_SFTP_HOST")?,
            env("FSFAST_TEST_SFTP_PORT").unwrap_or_else(|| "22".into())
        ),
        Kind::Http => {
            let o = Origin::start().await.ok()?;
            return Some(Upstream {
                addr: o.addr.to_string(),
                origin: Some(o),
            });
        }
    };
    Some(Upstream { addr, origin: None })
}

/// A backend instance wired to a proxy, with the run's directory.
pub struct Target {
    /// Which backend.
    pub kind: Kind,
    /// The filesystem under test (through the proxy).
    pub fs: Arc<dyn FileSystem>,
    /// The run's directory (fsspec path, no trailing slash).
    pub dir: String,
    /// What the workload may do.
    pub profile: Profile,
    /// The bucket or container created for the run (removed afterwards).
    bucket: Option<String>,
    /// The run directory on the server's own disk (SMB, SFTP): open file
    /// descriptors below it after quiescence are leaked server handles.
    host_dir: Option<PathBuf>,
    /// For the multipart-upload leak check (S3): endpoint, key, secret.
    s3: Option<(String, String, String)>,
}

/// Client timeouts of every backend, in seconds. The defaults (HTTP: 30 s
/// connect, 120 s idle, 4 retries; SMB and SFTP: no request timeout) would
/// make a black-holed connection take up to ten minutes per operation; with
/// these an operation ends within `(retries + 1) * (connect + idle)` plus
/// backoff, well inside the run's time bound, so a longer wait is a real
/// liveness failure (a timeout that is not applied), not a slow default.
const CONNECT_TIMEOUT: i64 = 5;
const READ_TIMEOUT: i64 = 10;
const REQUEST_TIMEOUT: i64 = 15;

/// aiohttp-style client keywords with the timeouts above.
fn http_timeouts() -> Value {
    Value::Map(
        [
            ("conn_timeout".to_owned(), Value::Int(CONNECT_TIMEOUT)),
            ("read_timeout".to_owned(), Value::Int(READ_TIMEOUT)),
        ]
        .into_iter()
        .collect(),
    )
}

fn opts(pairs: &[(&str, Value)]) -> Options {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

/// A short unique run id (bucket names must be lower-case DNS labels).
pub fn run_id(seed: u64) -> String {
    let t = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    format!(
        "{:08x}-{:x}-{:x}",
        seed as u32,
        std::process::id(),
        t & 0xff_ffff
    )
}

impl Target {
    /// Build the backend `kind` to reach its service through `listen`
    /// (`host:port` of the proxy).
    pub fn new(kind: Kind, listen: &str, id: &str) -> fsfast_core::Result<Target> {
        let name = format!("fsfast-chaos-{id}");
        let five_mib = 5 << 20;
        let objstore = Profile {
            rm: true,
            ls: true,
            copy: true,
            mv: true,
            create_new: true,
            in_place_writes: false,
            large: five_mib + 4321,
        };
        let get = |k: &str, d: &str| env(k).unwrap_or_else(|| d.to_owned());
        let t = match kind {
            Kind::S3 => {
                let endpoint = format!("http://{listen}");
                let key = get("FSFAST_TEST_S3_KEY", "testkey");
                let secret = get("FSFAST_TEST_S3_SECRET", "testsecret");
                let fs = fsfast_s3::S3FileSystem::from_options(opts(&[
                    ("endpoint_url", Value::from(endpoint.as_str())),
                    ("key", Value::from(key.as_str())),
                    ("secret", Value::from(secret.as_str())),
                    ("connect_timeout", Value::Int(CONNECT_TIMEOUT)),
                    ("read_timeout", Value::Int(READ_TIMEOUT)),
                ]))?;
                let direct = format!(
                    "http://{}",
                    host_port(&get("FSFAST_TEST_S3_ENDPOINT", "")).unwrap_or_default()
                );
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: name.clone(),
                    profile: objstore,
                    bucket: Some(name),
                    host_dir: None,
                    s3: Some((direct, key, secret)),
                }
            }
            Kind::Gcs => {
                let fs = fsfast_gcs::GCSFileSystem::from_options(opts(&[
                    (
                        "endpoint_url",
                        Value::from(format!("http://{listen}").as_str()),
                    ),
                    ("token", Value::from("anon")),
                    ("project", Value::from("test-project")),
                    ("session_kwargs", http_timeouts()),
                ]))?;
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: name.clone(),
                    profile: Profile {
                        // Resumable uploads: fake-gcs-server hands out
                        // session URLs on its own port, so the chunks of a
                        // large write bypass the proxy (only the session
                        // start goes through it).
                        large: (8 << 20) + 4321,
                        ..objstore
                    },
                    bucket: Some(name),
                    host_dir: None,
                    s3: None,
                }
            }
            Kind::Azure => {
                let account = get("FSFAST_TEST_AZURE_ACCOUNT", "devstoreaccount1");
                let key = env("FSFAST_TEST_AZURE_KEY").unwrap_or_default();
                let fs = fsfast_azure::AzureBlobFileSystem::from_options(opts(&[
                    ("account_name", Value::from(account.as_str())),
                    ("account_key", Value::from(key.as_str())),
                    (
                        "account_host",
                        Value::from(format!("http://{listen}/{account}").as_str()),
                    ),
                    // Several blocks per large write.
                    ("blocksize", Value::Int(2 << 20)),
                    ("connection_timeout", Value::Int(CONNECT_TIMEOUT)),
                    ("read_timeout", Value::Int(READ_TIMEOUT)),
                ]))?;
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: name.clone(),
                    profile: objstore,
                    bucket: Some(name),
                    host_dir: None,
                    s3: None,
                }
            }
            Kind::Http => {
                let fs = fsfast_http::HttpFileSystem::from_options(opts(&[(
                    "client_kwargs",
                    http_timeouts(),
                )]))?;
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: format!("http://{listen}/{name}"),
                    profile: Profile {
                        rm: false,
                        ls: false,
                        copy: false,
                        mv: false,
                        create_new: true,
                        in_place_writes: false,
                        large: (3 << 20) + 4321,
                    },
                    bucket: None,
                    host_dir: None,
                    s3: None,
                }
            }
            Kind::Smb => {
                let (host, port) = listen.rsplit_once(':').unwrap_or((listen, "445"));
                let share = get("FSFAST_TEST_SMB_SHARE", "data");
                let fs = fsfast_smb::SmbFileSystem::from_options(opts(&[
                    ("host", Value::from(host)),
                    ("port", Value::Int(port.parse().unwrap_or(445))),
                    (
                        "username",
                        Value::from(get("FSFAST_TEST_SMB_USER", "fsfast").as_str()),
                    ),
                    (
                        "password",
                        Value::from(get("FSFAST_TEST_SMB_PASSWORD", "fsfastpw").as_str()),
                    ),
                    // Bounded waits, so a black-holed connection ends in an
                    // error the oracle can check instead of a hang.
                    ("request_timeout", Value::Int(REQUEST_TIMEOUT)),
                    ("timeout", Value::Int(CONNECT_TIMEOUT)),
                ]))?;
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: format!("/{share}/{name}"),
                    profile: Profile {
                        in_place_writes: true,
                        large: (4 << 20) + 4321,
                        ..objstore
                    },
                    bucket: None,
                    host_dir: Some(state_dir().join("smb").join(&share).join(&name)),
                    s3: None,
                }
            }
            Kind::Sftp => {
                let (host, port) = listen.rsplit_once(':').unwrap_or((listen, "22"));
                let home = state_dir().join("sftp/home");
                let fs = fsfast_sftp::SftpFileSystem::from_options(opts(&[
                    ("host", Value::from(host)),
                    ("port", Value::Int(port.parse().unwrap_or(22))),
                    (
                        "username",
                        Value::from(get("FSFAST_TEST_SFTP_USER", "fsfast").as_str()),
                    ),
                    (
                        "password",
                        Value::from(get("FSFAST_TEST_SFTP_PASSWORD", "fsfastpw").as_str()),
                    ),
                    ("ssh_config", Value::Bool(false)),
                    ("allow_agent", Value::Bool(false)),
                    ("look_for_keys", Value::Bool(false)),
                    ("timeout", Value::Int(CONNECT_TIMEOUT)),
                    ("request_timeout", Value::Int(REQUEST_TIMEOUT)),
                ]))?;
                let dir = home.join(&name);
                Target {
                    kind,
                    fs: Arc::new(fs),
                    dir: dir.display().to_string(),
                    profile: Profile {
                        in_place_writes: true,
                        large: (4 << 20) + 4321,
                        ..objstore
                    },
                    bucket: None,
                    host_dir: Some(dir),
                    s3: None,
                }
            }
        };
        Ok(t)
    }

    /// The path of file `name` in the run directory.
    pub fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }

    /// Create the run's bucket, container or directory (before any fault).
    pub async fn setup(&self) -> fsfast_core::Result<()> {
        match self.kind {
            Kind::Http => Ok(()),
            _ => self.fs.mkdir(&self.dir, true).await,
        }
    }

    /// Server-side resources left behind at quiescence: unfinished S3
    /// multipart uploads in the run's bucket, open file descriptors of
    /// the SMB/SFTP server below the run's directory. `Err` when the check
    /// cannot run here (the reason).
    pub async fn leaks(&self) -> Result<Vec<String>, String> {
        if let Some((endpoint, key, secret)) = &self.s3 {
            let bucket = self.bucket.as_deref().unwrap_or_default();
            return s3_multipart_uploads(endpoint, key, secret, bucket).await;
        }
        if let Some(dir) = &self.host_dir {
            // Handles closed by detached cleanup need a moment.
            let mut last = Vec::new();
            for _ in 0..20 {
                last = open_fds_below(dir)?;
                if last.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            return Ok(last);
        }
        Err(format!("no server-side leak check for {}", self.kind))
    }

    /// Remove everything the run created (best effort, faults removed).
    pub async fn cleanup(&self) {
        let names: Vec<String> = match self.fs.ls(&self.dir).await {
            Ok(l) => l.into_iter().map(|i| i.name).collect(),
            Err(_) => Vec::new(),
        };
        let _ = self.fs.rm_files(&names).await;
        let _ = self.fs.rmdir(&self.dir).await;
        let _ = self.fs.close().await;
    }
}

/// Open file descriptors of any process pointing below `dir`
/// (`/proc/*/fd`), as `pid -> target`.
fn open_fds_below(dir: &std::path::Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut readable = 0usize;
    let procs = std::fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?;
    for p in procs.flatten() {
        let name = p.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        readable += 1;
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path())
                && target.starts_with(dir)
            {
                out.push(format!("pid {pid}: {}", target.display()));
            }
        }
    }
    if readable == 0 {
        return Err("no readable /proc/*/fd (not root?)".into());
    }
    // Server processes run as another user: without root they are invisible
    // and the check would pass vacuously.
    let me_root = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .map(|l| l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false);
    if !me_root {
        return Err("not running as root: server processes' descriptors are not visible".into());
    }
    Ok(out)
}

/// `ListMultipartUploads` on `bucket`, signed with SigV4, sent straight to
/// the emulator (not through the proxy).
async fn s3_multipart_uploads(
    endpoint: &str,
    key: &str,
    secret: &str,
    bucket: &str,
) -> Result<Vec<String>, String> {
    use fsfast_http_transport::header::HeaderMap;
    use fsfast_http_transport::{HttpClient, HttpConfig, Method, Request, Url};
    use fsfast_s3::credentials::Credentials;
    use fsfast_s3::sigv4::{Signer, sha256_hex};

    let url = Url::parse(&format!("{endpoint}/{bucket}?uploads=")).map_err(|e| e.to_string())?;
    let mut headers = HeaderMap::new();
    let creds = Credentials::new(key, secret, None, None);
    Signer::new("s3")
        .sign(
            "GET",
            &url,
            &mut headers,
            &sha256_hex(b""),
            &creds,
            "us-east-1",
            SystemTime::now(),
        )
        .map_err(|e| e.to_string())?;
    let cfg = HttpConfig {
        proxy: fsfast_http_transport::ProxyConfig::Disabled,
        ..HttpConfig::default()
    };
    let client = HttpClient::new(cfg).map_err(|e| e.to_string())?;
    let mut req = Request::new(Method::GET, url.as_str()).map_err(|e| e.to_string())?;
    for (k, v) in &headers {
        req.headers_mut().insert(k.clone(), v.clone());
    }
    let resp = client.send(req).await.map_err(|e| e.to_string())?;
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&body);
    let mut out = Vec::new();
    for upload in text.split("<Upload>").skip(1) {
        let k = upload
            .split("<Key>")
            .nth(1)
            .and_then(|s| s.split("</Key>").next())
            .unwrap_or("?");
        out.push(format!("unfinished multipart upload of {bucket}/{k}"));
    }
    Ok(out)
}
