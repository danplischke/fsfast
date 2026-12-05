//! Ranged reads that start mid-page.
//!
//! nginx with `sendfile on; tcp_nopush on` answered such ranges (a little
//! over one TCP segment long) with a ~44 ms stall on kept-alive connections
//! (Nagle on the server's tail segment, delayed ACK on the client). The
//! client now starts every sizeable ranged GET on a page boundary, which
//! never stalled, and drops the leading bytes.
//!
//! * `aligned_on_the_wire`: always runs; checks the `Range` headers and
//!   the returned bytes against the in-process server.
//! * `no_stall_against_model_server`: always runs; a raw TCP server that
//!   sleeps 44 ms on any ranged GET not starting on a page boundary (the
//!   nginx symptom), so the stall is guarded without an nginx binary.
//! * `no_stall_against_nginx`: needs an `nginx` binary (`FSFAST_TEST_NGINX`
//!   or on `PATH`), otherwise it prints a skip message.

mod common;

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{BLOB_LEN, blob, start};
use fsfast_core::{ByteRange, FileSystem, Options, ReadOptions};
use fsfast_http::HttpFileSystem;

fn fs() -> HttpFileSystem {
    HttpFileSystem::from_options(Options::default()).unwrap()
}

fn range_of(r: &common::Seen) -> (u64, Option<u64>) {
    let v = r.headers.get("range").unwrap().to_str().unwrap();
    let (s, e) = v.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
    (s.parse().unwrap(), e.parse().ok())
}

#[tokio::test]
async fn aligned_on_the_wire() {
    let s = start().await;
    let fs = fs();
    let data = blob();
    let url = s.url("/data/plain/b");
    let gets = |s: &common::TestServer| -> Vec<common::Seen> {
        s.state
            .requests("/data/plain")
            .into_iter()
            .filter(|r| r.method == "GET")
            .collect()
    };

    // (start, len): mid-page starts, various lengths, short and long.
    let cases = [
        (1234u64, 65_536usize),
        (5000, 70_000),
        (4097, 16 << 10),
        (4096, 65_536),
        (7, 100),
        (1234, 4000),
        (4095, (BLOB_LEN as u64 - 4095) as usize),
        (BLOB_LEN as u64 - 30_000 + 3, 30_000), // reaches the end
    ];
    for (start_, len) in cases {
        let end = (start_ + len as u64).min(BLOB_LEN as u64);
        let want = &data[start_ as usize..end as usize];
        let h = fs.open_read(&url, &ReadOptions::default()).await.unwrap();
        s.state.clear_log();
        let got = h.read_at(start_, len).await.unwrap();
        assert_eq!(&got[..], want, "read_at {start_}+{len}");
        let log = gets(&s);
        assert_eq!(log.len(), 1, "one request for read_at {start_}+{len}");
        let (ws, we) = range_of(&log[0]);
        assert_eq!(we, Some(end - 1));
        if len >= 16 << 10 {
            assert_eq!(ws % 4096, 0, "read_at {start_}+{len} starts at {ws}");
            assert!(start_ - ws < 4096);
        } else {
            assert_eq!(ws, start_, "short reads are exact");
        }
        h.close().await.unwrap();

        s.state.clear_log();
        let got = fs
            .cat_file(&url, ByteRange::Bounded { start: start_, end })
            .await
            .unwrap();
        assert_eq!(&got[..], want, "cat_file {start_}..{end}");
        let log = gets(&s);
        assert_eq!(log.len(), 1);
        let (ws, _) = range_of(&log[0]);
        if len >= 16 << 10 {
            assert_eq!(ws % 4096, 0, "cat_file {start_}+{len} starts at {ws}");
        } else {
            assert_eq!(ws, start_);
        }
    }

    // Servers that ignore Range or send short parts still give exact bytes.
    for kind in ["norange", "capped", "unknowntotal"] {
        let url = s.url(&format!("/data/{kind}/b"));
        let got = fs
            .cat_file(
                &url,
                ByteRange::Bounded {
                    start: 1234,
                    end: 1234 + 70_000,
                },
            )
            .await
            .unwrap();
        assert_eq!(&got[..], &data[1234..1234 + 70_000], "{kind}");
        let h = fs.open_read(&url, &ReadOptions::default()).await.unwrap();
        let got = h.read_at(5000, 70_000).await.unwrap();
        assert_eq!(&got[..], &data[5000..75_000], "{kind} read_at");
    }

    // Past the end: empty, not an error (as before).
    let got = fs
        .cat_file(
            &url,
            ByteRange::Bounded {
                start: BLOB_LEN as u64 + 10,
                end: BLOB_LEN as u64 + 50_000,
            },
        )
        .await;
    match got {
        Ok(b) => assert!(b.is_empty()),
        Err(e) => panic!("unexpected {e}"),
    }
}

/// A minimal keep-alive HTTP/1.1 server that reproduces the symptom of the
/// nginx stall: ranged GETs that do not start on a 4 KiB boundary are
/// answered 44 ms late.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_stall_against_model_server() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let data = std::sync::Arc::new(common::pattern(9, 1 << 20));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let d = data.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let d = d.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                    buf.drain(..end);
                    let total = d.len() as u64;
                    let range = head
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|v| v.split_once('-'))
                        .map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().ok()));
                    let (s, e, status) = match range {
                        Some((a, b)) => (
                            a,
                            b.map_or(total, |b| (b + 1).min(total)),
                            "206 Partial Content",
                        ),
                        None => (0, total, "200 OK"),
                    };
                    if head.starts_with("get") && range.is_some() && s % 4096 != 0 {
                        tokio::time::sleep(Duration::from_millis(44)).await;
                    }
                    let body: &[u8] = if head.starts_with("head") {
                        &[]
                    } else {
                        &d[s as usize..e as usize]
                    };
                    let cr = if status.starts_with("206") {
                        format!("Content-Range: bytes {s}-{}/{total}\r\n", e - 1)
                    } else {
                        String::new()
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{cr}Accept-Ranges: bytes\r\n\r\n",
                        if head.starts_with("head") {
                            total
                        } else {
                            e - s
                        }
                    );
                    if sock.write_all(resp.as_bytes()).await.is_err()
                        || sock.write_all(body).await.is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    let url = format!("http://127.0.0.1:{port}/big");
    let fs = fs();
    fs.cat_file(&url, ByteRange::Bounded { start: 0, end: 10 })
        .await
        .unwrap();
    let h = fs.open_read(&url, &ReadOptions::default()).await.unwrap();
    let t = Instant::now();
    let mut n = 0u32;
    for i in 0..20u64 {
        let start = 1234 + i * 5001;
        let len = 65_536usize;
        let got = fs
            .cat_file(
                &url,
                ByteRange::Bounded {
                    start,
                    end: start + len as u64,
                },
            )
            .await
            .unwrap();
        assert_eq!(&got[..], &data[start as usize..start as usize + len]);
        let got = h.read_at(start, len).await.unwrap();
        assert_eq!(&got[..], &data[start as usize..start as usize + len]);
        n += 2;
    }
    let mean = t.elapsed() / n;
    task.abort();
    assert!(mean < Duration::from_millis(15), "mean {mean:?}");
}

fn find_nginx() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("FSFAST_TEST_NGINX") {
        return Some(PathBuf::from(p));
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join("nginx"))
            .find(|p| p.is_file())
    })
}

struct Nginx {
    child: Child,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Drop for Nginx {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_nginx(bin: &PathBuf, root: &std::path::Path) -> Nginx {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // nginx needs an explicit `user` when run as root.
    let root_user = Command::new("id")
        .arg("-u")
        .output()
        .map(|o| o.stdout == b"0\n")
        .unwrap_or(false);
    let user = if root_user { "user root;" } else { "" };
    let conf = format!(
        "{user}\nworker_processes 1;\npid {d}/pid;\nerror_log {d}/error.log warn;\n\
         events {{ worker_connections 64; }}\n\
         http {{ access_log off; sendfile on; tcp_nopush on; tcp_nodelay on;\n\
         client_body_temp_path {d}/b; proxy_temp_path {d}/p; fastcgi_temp_path {d}/f;\n\
         uwsgi_temp_path {d}/u; scgi_temp_path {d}/s;\n\
         server {{ listen 127.0.0.1:{port}; root {}; }} }}\n",
        root.display()
    );
    std::fs::write(dir.path().join("nginx.conf"), conf).unwrap();
    let mut child = Command::new(bin)
        .args(["-p", &dir.path().display().to_string(), "-c"])
        .arg(dir.path().join("nginx.conf"))
        .args(["-g", "daemon off;"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Nginx {
                child,
                port,
                _dir: dir,
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("nginx did not start");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_stall_against_nginx() {
    let Some(bin) = find_nginx() else {
        eprintln!("skipping: no nginx (set FSFAST_TEST_NGINX)");
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let data = common::pattern(7, 4 << 20);
    std::fs::write(root.path().join("big"), &data).unwrap();
    let ng = start_nginx(&bin, root.path());
    let url = format!("http://127.0.0.1:{}/big", ng.port);
    let fs = fs();
    // Warm the connection, then time mid-page reads of ~one segment and a
    // bit (64 KiB..128 KiB on loopback) as cat_file and as handle reads.
    fs.cat_file(&url, ByteRange::Bounded { start: 0, end: 10 })
        .await
        .unwrap();
    let h = fs.open_read(&url, &ReadOptions::default()).await.unwrap();
    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    let mut n = 0u32;
    for i in 0..24u64 {
        let start = 1234 + i * 5001;
        let len = 65_536 + (i as usize % 4) * 12_345;
        let t = Instant::now();
        let got = fs
            .cat_file(
                &url,
                ByteRange::Bounded {
                    start,
                    end: start + len as u64,
                },
            )
            .await
            .unwrap();
        let dt1 = t.elapsed();
        assert_eq!(&got[..], &data[start as usize..start as usize + len]);
        let t = Instant::now();
        let got = h.read_at(start, len).await.unwrap();
        let dt2 = t.elapsed();
        assert_eq!(&got[..], &data[start as usize..start as usize + len]);
        for dt in [dt1, dt2] {
            worst = worst.max(dt);
            total += dt;
            n += 1;
        }
    }
    let mean = total / n;
    eprintln!("nginx mid-page reads: mean {mean:?}, worst {worst:?}");
    // The stall was 40-44 ms on every request; allow generous slack for
    // a loaded machine while still catching it (the mean would be >= 40 ms).
    assert!(mean < Duration::from_millis(15), "mean {mean:?}");
}
