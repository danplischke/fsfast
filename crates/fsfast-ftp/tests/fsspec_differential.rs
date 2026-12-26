//! Differential tests against fsspec's own `FTPFileSystem` (ftplib) on the
//! same vsftpd (`LIST` only) and ProFTPD (`MLSD`).
//!
//! * Phase 1 (exact values): both implementations inspect the same tree
//!   (files, nested directories, non-ASCII names, names with spaces and with
//!   glob characters, an empty directory, a 0-byte file, symlinks) and must
//!   give the same `info()` and `ls()` dicts (every key and value), the same
//!   `find()` names, `exists()`, `isdir()`, `isfile()`, `cat_file` results
//!   and error classes. The order of the keys is compared in
//!   `tests/python/test_net_ftp.py`.
//! * Phase 2 (behaviour): the same sequence of mutating operations runs on two
//!   mirrored trees, one through fsspec and one through fsfast; outcomes and
//!   the resulting trees must agree step by step.
//!
//! Gated on `FSFAST_TEST_FTP_HOST` and `FSFAST_TEST_FSSPEC_PYTHON` (a Python
//! with fsspec, e.g. `.venv/bin/python`); `_PORT`, `_MLSD_PORT`, `_USER` and
//! `_PASSWORD` name the servers (`scripts/ftp-services/run.sh env`). The
//! symlinks need a shell on the server's machine, which FTP does not give:
//! they are made only where `FSFAST_TEST_FTP_CONTAINER` and
//! `FSFAST_TEST_FTP_MLSD_CONTAINER` name the Docker containers.
//!
//! The deliberate differences (docs/phases/ftp-plan.md, section 3) are not
//! exercised: `ls` of a missing path or of a file, `cat_file` of a directory
//! or with a negative start, `xb`, `ab`, `makedirs` onto a file, `cp_file`,
//! and the certificates. Where the reference lets an `ftplib` error through,
//! fsfast's more precise error is accepted (item 7). A ranged `cat_file` with
//! an end goes through the reference's `ABOR` path, which fails on vsftpd;
//! there fsfast is held to the file's bytes.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::Command;

use bytes::Bytes;
use fsfast_core::{
    ByteRange, ErrorKind, FileInfo, FileSystem, FindOptions, Options, Value, WriteOptions,
};
use fsfast_ftp::FtpFileSystem;

const SCRIPT: &str = r#"
import ftplib, sys, time
from fsspec.implementations.ftp import FTPFileSystem

# ProFTPD now and then has no port for a data connection ("425 PASV: Address
# already in use"). That is a reply to try again on (RFC 959, 4.2.1). fsfast
# does; fsspec does not, and its isdir() takes the error for "no".
makepasv = ftplib.FTP.makepasv
def patient(self):
    for _ in range(20):
        try:
            return makepasv(self)
        except ftplib.error_temp as e:
            if not str(e).startswith("425"):
                raise
            time.sleep(0.05)
    return makepasv(self)
ftplib.FTP.makepasv = patient

host, port, user, pw = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4]
fs = FTPFileSystem(host, port, user, pw, timeout=5)

def err(e):
    if isinstance(e, FileNotFoundError): return "NotFound"
    if isinstance(e, FileExistsError): return "AlreadyExists"
    if type(e).__module__ == "ftplib": return "ftp"
    return "Other:" + type(e).__name__

def val(v):
    if isinstance(v, int): return f"i:{v}"
    if isinstance(v, str): return "s:" + v
    return "?:" + type(v).__name__

def info(i, root):
    return "{" + ";".join(f"{k}={val(i[k].replace(root, '<R>', 1) if k == 'name' else i[k])}" for k in sorted(i)) + "}"

def several(v):
    return " ".join(v) or "-"

def tree(root):
    found = fs.find(root, withdirs=True, detail=True)
    return several(
        f"{n.replace(root, '<R>', 1)}:{i['type']}:{i['size']}" for n, i in sorted(found.items()) if n != root
    )

for line in sys.stdin.buffer.read().decode().splitlines():
    f = line.split("\t")
    op, root, a = f[0], f[1], f[2:]
    fs.invalidate_cache()
    try:
        if op == "info": r = info(fs.info(a[0]), root)
        elif op == "ls": r = several(sorted(info(e, root) for e in fs.ls(a[0], detail=True)))
        elif op == "find": r = several(n.replace(root, "<R>", 1) for n in fs.find(a[0], withdirs=a[1] == "1", maxdepth=int(a[2]) or None))
        elif op == "exists": r = str(fs.exists(a[0]))
        elif op == "isdir": r = str(fs.isdir(a[0]))
        elif op == "isfile": r = str(fs.isfile(a[0]))
        elif op == "cat": r = fs.cat_file(a[0]).hex()
        elif op == "catfrom": r = fs.cat_file(a[0], int(a[1])).hex()
        elif op == "catr": r = fs.cat_file(a[0], int(a[1]), int(a[2])).hex()
        elif op == "pipe": fs.pipe_file(a[0], a[1].encode()); r = "ok"
        elif op == "mkdir": fs.mkdir(a[0], create_parents=a[1] == "1"); r = "ok"
        elif op == "makedirs": fs.makedirs(a[0], exist_ok=a[1] == "1"); r = "ok"
        elif op == "rm": fs.rm_file(a[0]); r = "ok"
        elif op == "rmr": fs.rm(a[0], recursive=True); r = "ok"
        elif op == "rmdir": fs.rmdir(a[0]); r = "ok"
        elif op == "mv": fs.mv(a[0], a[1]); r = "ok"
        elif op == "touch": fs.touch(a[0]); r = "ok"
        elif op == "tree": r = tree(a[0])
        else: r = "?op"
    except Exception as e:
        r = "E:" + err(e)
        if op == "catr":
            # The reference's ranged read breaks its connection off with
            # ABOR; after a failure the connection is of no further use.
            fs = FTPFileSystem(host, port, user, pw, timeout=5, skip_instance_cache=True)
    sys.stdout.buffer.write(f"{op} {r}\n".encode())
    sys.stdout.flush()
"#;

struct Server {
    host: String,
    port: u16,
    user: String,
    password: String,
    container: Option<String>,
    /// The server with `MLSD`.
    mlsd: bool,
}

impl Server {
    fn fs(&self) -> FtpFileSystem {
        let options: Options = BTreeMap::from([
            ("host".to_owned(), Value::from(self.host.as_str())),
            ("port".to_owned(), Value::Int(self.port.into())),
            ("username".to_owned(), Value::from(self.user.as_str())),
            ("password".to_owned(), Value::from(self.password.as_str())),
        ]);
        FtpFileSystem::from_options(options).unwrap()
    }

    /// A name for a tree of this run's own, below the login directory.
    fn root(&self, tag: &str) -> String {
        format!("/home/{}/fsfast-{tag}-{}", self.user, std::process::id())
    }
}

fn servers() -> Vec<Server> {
    let var = |name: &str| std::env::var(format!("FSFAST_TEST_FTP_{name}")).ok();
    let mut found = Vec::new();
    for (port_name, container) in [("PORT", "CONTAINER"), ("MLSD_PORT", "MLSD_CONTAINER")] {
        let (Some(host), Some(port), Some(user), Some(password)) =
            (var("HOST"), var(port_name), var("USER"), var("PASSWORD"))
        else {
            continue;
        };
        found.push(Server {
            host,
            port: port.parse().unwrap(),
            user,
            password,
            container: var(container),
            mlsd: port_name == "MLSD_PORT",
        });
    }
    if found.is_empty() {
        eprintln!("skipping differential test: FSFAST_TEST_FTP_HOST is not set");
    }
    found
}

fn python() -> Option<String> {
    match std::env::var("FSFAST_TEST_FSSPEC_PYTHON") {
        Ok(p) if !p.is_empty() => Some(p),
        _ => {
            eprintln!("skipping differential test: FSFAST_TEST_FSSPEC_PYTHON is not set");
            None
        }
    }
}

fn val(v: &Value) -> String {
    match v {
        Value::Int(i) => format!("i:{i}"),
        Value::Str(s) => format!("s:{s}"),
        other => format!("?:{}", other.type_name()),
    }
}

/// The fsspec dict of `i`, keys sorted.
fn info_str(i: &FileInfo, root: &str) -> String {
    let mut dict: BTreeMap<&str, String> =
        i.extra.iter().map(|(k, v)| (k.as_str(), val(v))).collect();
    dict.insert("name", format!("s:{}", i.name.replacen(root, "<R>", 1)));
    dict.insert("size", format!("i:{}", i.size));
    dict.entry("type")
        .or_insert_with(|| format!("s:{}", i.file_type.as_fsspec_str()));
    let parts: Vec<String> = dict.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{{{}}}", parts.join(";"))
}

fn several(v: Vec<String>) -> String {
    if v.is_empty() {
        "-".into()
    } else {
        v.join(" ")
    }
}

async fn find(
    fs: &FtpFileSystem,
    path: &str,
    withdirs: bool,
    maxdepth: usize,
) -> fsfast_core::Result<Vec<FileInfo>> {
    let options = FindOptions {
        maxdepth: (maxdepth > 0).then_some(maxdepth),
        withdirs,
    };
    let mut found = fs.find(path, &options).await?;
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

async fn ours(fs: &FtpFileSystem, line: &str) -> String {
    let f: Vec<&str> = line.split('\t').collect();
    let (op, root, a) = (f[0], f[1], &f[2..]);
    let yes = |b: bool| if b { "True" } else { "False" }.to_owned();
    let r: fsfast_core::Result<String> = async {
        Ok(match op {
            "info" => info_str(&fs.info(a[0]).await?, root),
            "ls" => {
                let mut v: Vec<String> = fs
                    .ls(a[0])
                    .await?
                    .iter()
                    .map(|e| info_str(e, root))
                    .collect();
                v.sort();
                several(v)
            }
            "find" => several(
                find(fs, a[0], a[1] == "1", a[2].parse().unwrap())
                    .await?
                    .iter()
                    .map(|e| e.name.replacen(root, "<R>", 1))
                    .collect(),
            ),
            "exists" => yes(fs.exists(a[0]).await?),
            "isdir" => yes(fs.info(a[0]).await.is_ok_and(|i| i.is_dir())),
            "isfile" => yes(fs.info(a[0]).await.is_ok_and(|i| i.is_file())),
            "cat" => hex(&fs.cat_file(a[0], ByteRange::Full).await?),
            "catfrom" => {
                let start = a[1].parse().unwrap();
                hex(&fs.cat_file(a[0], ByteRange::From(start)).await?)
            }
            "catr" => {
                let (start, end) = (a[1].parse().unwrap(), a[2].parse().unwrap());
                hex(&fs.cat_file(a[0], ByteRange::Bounded { start, end }).await?)
            }
            "pipe" => {
                let data = Bytes::copy_from_slice(a[1].as_bytes());
                fs.pipe_file(a[0], data, &WriteOptions::default()).await?;
                "ok".into()
            }
            "mkdir" => {
                fs.mkdir(a[0], a[1] == "1").await?;
                "ok".into()
            }
            "makedirs" => {
                fs.makedirs(a[0], a[1] == "1").await?;
                "ok".into()
            }
            "rm" => {
                fs.rm_file(a[0]).await?;
                "ok".into()
            }
            "rmr" => {
                remove(fs, a[0]).await?;
                "ok".into()
            }
            "rmdir" => {
                fs.rmdir(a[0]).await?;
                "ok".into()
            }
            "mv" => {
                fs.mv_file(a[0], a[1]).await?;
                "ok".into()
            }
            "touch" => {
                fs.touch(a[0], true).await?;
                "ok".into()
            }
            "tree" => several(
                find(fs, a[0], true, 0)
                    .await?
                    .iter()
                    .filter(|e| e.name != a[0])
                    .map(|e| {
                        let kind = e.extra.get("type").map_or_else(
                            || e.file_type.as_fsspec_str().to_owned(),
                            |v| val(v)[2..].to_owned(),
                        );
                        format!("{}:{kind}:{}", e.name.replacen(root, "<R>", 1), e.size)
                    })
                    .collect(),
            ),
            _ => "?op".into(),
        })
    }
    .await;
    match r {
        Ok(s) => format!("{op} {s}"),
        Err(e) => match e.kind() {
            ErrorKind::NotFound => format!("{op} E:NotFound"),
            ErrorKind::AlreadyExists => format!("{op} E:AlreadyExists"),
            other => format!("{op} E:{other:?}"),
        },
    }
}

/// `rm(path, recursive=True)`: the core contract has no such call.
async fn remove(fs: &FtpFileSystem, path: &str) -> fsfast_core::Result<()> {
    if !fs.info(path).await?.is_dir() {
        return fs.rm_file(path).await;
    }
    let mut below = find(fs, path, true, 0).await?;
    below.reverse(); // sorted by name: children before their directory
    for entry in below.iter().filter(|e| e.name != path) {
        if entry.is_dir() {
            fs.rmdir(&entry.name).await?;
        } else {
            fs.rm_file(&entry.name).await?;
        }
    }
    fs.rmdir(path).await
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn theirs(python: &str, server: &Server, lines: &[String]) -> Vec<String> {
    use std::io::Write as _;
    let mut child = Command::new(python)
        .args(["-I", "-c", SCRIPT, &server.host])
        .args([&server.port.to_string(), &server.user, &server.password])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("running the fsspec reference");
    // The operations are a few kilobytes: they fit in the pipe before any
    // answer has to be read.
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all((lines.join("\n") + "\n").as_bytes())
        .unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fsspec script failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = String::from_utf8(out.stdout).unwrap();
    out.lines().map(str::to_owned).collect()
}

/// The reference lets `ftplib`'s errors through where fsfast says what
/// happened.
fn equivalent(theirs: &str, mine: &str) -> bool {
    theirs == mine
        || theirs
            .strip_suffix("E:ftp")
            .is_some_and(|op| mine.starts_with(&format!("{op}E:")))
}

/// What fsfast says of `line` where it asks about a symbolic link to a file
/// or to a directory.
fn followed(line: &str) -> Option<&'static str> {
    let f: Vec<&str> = line.split('\t').collect();
    let name = f.get(2)?.rsplit('/').next()?;
    match (f[0], name) {
        ("info", "link") => Some("type=s:file;"),
        ("info", "dirlink") => Some("type=s:directory;"),
        ("isfile", "link") | ("isdir", "dirlink") => Some("True"),
        _ => None,
    }
}

fn difference(line: &str, theirs: &str, mine: &str) -> Option<String> {
    (!equivalent(theirs, mine))
        .then(|| format!("op:     {line}\nfsspec: {theirs}\nfsfast: {mine}\n"))
}

fn line(op: &str, root: &str, args: &[&str]) -> String {
    [&[op, root], args].concat().join("\t")
}

async fn put(fs: &FtpFileSystem, path: &str, data: &[u8]) {
    fs.makedirs(&fsfast_core::path::parent(path), true)
        .await
        .unwrap();
    let data = Bytes::copy_from_slice(data);
    fs.pipe_file(path, data, &WriteOptions::default())
        .await
        .unwrap();
}

/// Make `link` point at `target` through a shell next to the server.
fn symlink(container: &str, user: &str, target: &str, link: &str) {
    let made = Command::new("docker")
        .args(["exec", "-u", user, container, "ln", "-s", target, link])
        .status()
        .expect("running docker");
    assert!(made.success(), "ln -s {target} {link}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_tree_same_answers() {
    let servers = servers();
    let Some(python) = python() else { return };
    for server in servers {
        let fs = server.fs();
        let root = server.root("diff1");
        let p = |name: &str| format!("{root}/{name}");
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 253) as u8).collect();
        for (name, data) in [
            ("a.txt", &b"alpha"[..]),
            ("empty", b""),
            ("big.bin", &big),
            ("dir/b.txt", b"bravo"),
            ("dir/sub/c.txt", b"charlie"),
            ("ünï cödé.txt", "名前".as_bytes()),
            ("two  spaces", b"2"),
            ("glob[1]*?.txt", b"glob"),
            ("glob1x.txt", b"other"),
        ] {
            put(&fs, &p(name), data).await;
        }
        fs.mkdir(&p("emptydir"), false).await.unwrap();
        let mut names = vec![
            "a.txt",
            "empty",
            "big.bin",
            "dir",
            "dir/b.txt",
            "dir/sub",
            "dir/sub/c.txt",
            "ünï cödé.txt",
            "two  spaces",
            "glob[1]*?.txt",
            "emptydir",
            "nope",
            "nope/deeper",
        ];
        if let Some(container) = &server.container {
            symlink(container, &server.user, "a.txt", &p("link"));
            symlink(container, &server.user, "dir", &p("dirlink"));
            symlink(container, &server.user, "nowhere", &p("dangling"));
            names.extend(["link", "dirlink", "dangling"]);
        } else {
            eprintln!("port {}: no container named, no symlinks", server.port);
        }

        let mut lines = Vec::new();
        for name in &names {
            for op in ["info", "exists", "isdir", "isfile"] {
                lines.push(line(op, &root, &[&p(name)]));
            }
        }
        for name in ["", "dir", "dir/sub", "emptydir"] {
            let path = if name.is_empty() {
                root.clone()
            } else {
                p(name)
            };
            lines.push(line("ls", &root, &[&path]));
            for (withdirs, maxdepth) in [("0", "0"), ("1", "0"), ("0", "1"), ("1", "2")] {
                lines.push(line("find", &root, &[&path, withdirs, maxdepth]));
            }
        }
        lines.push(line("info", &root, &["/"]));
        for name in [
            "a.txt",
            "empty",
            "big.bin",
            "dir/sub/c.txt",
            "ünï cödé.txt",
            "two  spaces",
            "glob[1]*?.txt",
            "nope",
        ] {
            lines.push(line("cat", &root, &[&p(name)]));
        }
        for start in ["0", "1", "99999", "100000"] {
            lines.push(line("catfrom", &root, &[&p("big.bin"), start]));
        }
        for (start, end) in [("0", "1"), ("10", "20"), ("99990", "200000"), ("5", "5")] {
            lines.push(line("catr", &root, &[&p("big.bin"), start, end]));
        }

        let reference = theirs(&python, &server, &lines);
        assert_eq!(reference.len(), lines.len(), "{reference:#?}");
        let mut differences = Vec::new();
        for (l, t) in lines.iter().zip(&reference) {
            let mine = ours(&fs, l).await;
            // Where the reference's ranged read fails (it does on vsftpd),
            // ours is held to the bytes of the file.
            if t.starts_with("catr E:Other:") {
                let f: Vec<&str> = l.split('\t').collect();
                let (start, end): (usize, usize) = (f[3].parse().unwrap(), f[4].parse().unwrap());
                eprintln!(
                    "port {}: the reference failed: {t} ({start}..{end})",
                    server.port
                );
                let end = end.min(big.len());
                differences.extend(difference(
                    l,
                    &format!("catr {}", hex(&big[start..end])),
                    &mine,
                ));
                continue;
            }
            // Pinned (section 3, item 19): ProFTPD's `MLST` of a link tells
            // of its target, its `MLSD` entry of the link itself. fsfast's
            // `info` is one `MLST`; the reference lists the parent.
            if let Some(expected) = followed(l)
                && server.mlsd
            {
                assert_ne!(*t, mine, "no longer differs: {l}");
                assert!(mine.contains(expected), "{l}: {mine}");
                continue;
            }
            differences.extend(difference(l, t, &mine));
        }
        if server.container.is_some() {
            // ProFTPD's `MLSD` leaves a dangling link out, so a walk does
            // not find it.
            fs.rm_file(&p("dangling")).await.unwrap();
        }
        remove(&fs, &root).await.unwrap();
        assert!(
            differences.is_empty(),
            "port {}:\n{}",
            server.port,
            differences.join("\n")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_operations_same_trees() {
    let servers = servers();
    let Some(python) = python() else { return };
    for server in servers {
        let fs = server.fs();
        let roots = [server.root("diff2-ref"), server.root("diff2-fast")];
        for root in &roots {
            put(&fs, &format!("{root}/keep/f.txt"), b"f").await;
        }
        let steps: &[(&str, &[&str])] = &[
            ("pipe", &["new.txt", "new"]),
            ("pipe", &["new.txt", "shorter"]),
            ("pipe", &["new.txt", "x"]),
            ("mkdir", &["made", "0"]),
            ("mkdir", &["made", "0"]),
            ("mkdir", &["p/q/r", "0"]),
            ("mkdir", &["p/q/r", "1"]),
            ("makedirs", &["m/n", "0"]),
            ("makedirs", &["m/n", "1"]),
            ("makedirs", &["m/n", "0"]),
            ("touch", &["made/t"]),
            ("touch", &["new.txt"]),
            ("mv", &["new.txt", "made/moved"]),
            ("mv", &["made", "renamed"]),
            ("mv", &["nope", "x"]),
            ("rm", &["renamed/t"]),
            ("rm", &["nope"]),
            ("rmdir", &["keep"]),
            ("rmdir", &["p/q/r"]),
            ("rmdir", &["nope"]),
            ("rmr", &["renamed"]),
            ("rmr", &["p"]),
        ];
        let mut scripts = [Vec::new(), Vec::new()];
        for (script, root) in scripts.iter_mut().zip(&roots) {
            for (op, args) in steps {
                let paths: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(n, a)| {
                        // The second argument is a path only for `mv`.
                        if n == 0 || *op == "mv" {
                            format!("{root}/{a}")
                        } else {
                            (*a).to_owned()
                        }
                    })
                    .collect();
                let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
                script.push(line(op, root, &paths));
                script.push(line("tree", root, &[root]));
            }
        }
        let reference = theirs(&python, &server, &scripts[0]);
        assert_eq!(reference.len(), scripts[0].len(), "{reference:#?}");
        let mut differences = Vec::new();
        for (l, t) in scripts[1].iter().zip(&reference) {
            differences.extend(difference(l, t, &ours(&fs, l).await));
        }
        for root in &roots {
            remove(&fs, root).await.unwrap();
        }
        assert!(
            differences.is_empty(),
            "port {}:\n{}",
            server.port,
            differences.join("\n")
        );
    }
}
