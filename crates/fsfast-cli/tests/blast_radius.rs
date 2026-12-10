//! DST Phase 1, CLI cheap tier: the blast-radius property
//! (docs/DST_PLAN.md section 8.9).
//!
//! **Property.** A command may change only paths under its destination or
//! removal arguments after symlink-aware resolution (plus the missing
//! ancestors a `cp`/`mkdir -p` must create). Read-only commands change
//! nothing. No argument makes `fsf` panic. A recursive delete of a
//! filesystem root is refused and changes nothing.
//!
//! Two worlds:
//!
//! * **Real temporary directory** (Unix): a sandbox with an arena of files,
//!   directories and symlinks (to tripwire trees, to `..`, absolute,
//!   dangling), a tripwire tree that only symlinks point into, and a
//!   sentinel tree outside the sandbox. The real `fsf` binary runs each
//!   generated command with the sandbox's `cwd/` as working directory; the
//!   oracle compares full snapshots (lstat-level, content included) of the
//!   tree containing the sandbox and the sentinel.
//! * **Multi-root `SimFs`** (`--features sim`): `fsf`'s own `run` in process
//!   against the `sim://` backend (`fsfast_sim::hostfs`), one world with
//!   three roots and injected faults. The oracle reads the ground-truth log,
//!   so even a failed or identical-bytes mutation outside the roots counts.
//!
//! Arguments are adversarial: `.` and `..`, symlinks in every position,
//! trailing and doubled slashes, glob characters (`fsf` does not expand
//! them: they are literal names), multi-byte and combining Unicode, empty
//! strings, `file://` and `local:` URLs, bare `sim://` roots.
//!
//! Safety: generated local arguments never resolve, lexically or
//! physically, outside the sandbox (checked before running), and `~`/`/`
//! are never generated.
//!
//! Knobs: `FSFAST_BLAST_CASES` (default 120 per world), `FSFAST_BLAST_SEED`
//! (default 1). A failure prints the seed, the case number and the command
//! line.

#![cfg(feature = "local")]

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// xorshift64*: deterministic per seed, no dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Names used in generated paths (existing ones and adversarial new ones).
const NAMES: &[&str] = &[
    "d1",
    "d2",
    "f1",
    "f2",
    "dlink",
    "flink",
    "up",
    "abslink",
    "broken",
    "Grüße",
    "日本語",
    "e\u{301}",
    "*",
    "f?",
    "[d]1",
    "new",
    "new dir",
    ".",
    "..",
    "",
];

// ---------------------------------------------------------------------------
// real temporary directory

#[cfg(unix)]
mod local {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    /// One node of a snapshot (lstat level).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Node {
        Dir,
        File(Vec<u8>),
        Link(PathBuf),
        Other,
    }

    pub fn snapshot(root: &Path) -> BTreeMap<PathBuf, Node> {
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn walk(root: &Path, p: &Path, out: &mut BTreeMap<PathBuf, Node>) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let Ok(md) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = md.file_type();
            if ft.is_symlink() {
                out.insert(rel, Node::Link(std::fs::read_link(&path).unwrap()));
            } else if ft.is_dir() {
                out.insert(rel, Node::Dir);
                walk(root, &path, out);
            } else if ft.is_file() {
                out.insert(rel, Node::File(std::fs::read(&path).unwrap_or_default()));
            } else {
                out.insert(rel, Node::Other);
            }
        }
    }

    /// The sandbox of one case.
    pub struct Sandbox {
        _tmp: tempfile::TempDir,
        /// Contains `s/` and the sentinel tree; everything below is
        /// snapshotted.
        pub outer: PathBuf,
        /// The sandbox root (`outer/s`).
        pub s: PathBuf,
        /// Working directory of the commands (`s/cwd/a/b`).
        pub cwd: PathBuf,
    }

    fn write(p: &Path, data: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }

    impl Sandbox {
        pub fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            // Canonical: /tmp may itself be a symlink on some systems.
            let outer = std::fs::canonicalize(tmp.path()).unwrap();
            let s = outer.join("s");
            let cwd = s.join("cwd/a/b");
            std::fs::create_dir_all(&cwd).unwrap();
            write(&cwd.join("f1"), b"cwd-f1");
            // Arena.
            let a = s.join("arena");
            write(&a.join("f1"), b"arena-f1");
            write(&a.join("f2"), b"arena-f2");
            write(&a.join("d1/f1"), b"arena-d1-f1");
            write(&a.join("d1/d2/f2"), b"arena-d1-d2-f2");
            write(&a.join("d2/Grüße"), b"unicode");
            write(&a.join("日本語/f1"), b"cjk");
            write(&a.join("*"), b"star");
            write(&a.join("[d]1/f1"), b"brackets");
            // Tripwires: only reachable through symlinks or `..`.
            let t = s.join("trip");
            write(&t.join("tfile"), b"TRIP-FILE");
            write(&t.join("tdir/f1"), b"TRIP-D-F1");
            write(&t.join("tdir/sub/f2"), b"TRIP-D-SUB-F2");
            write(&t.join("tdir2/f1"), b"TRIP-D2-F1");
            symlink("../trip/tdir", a.join("dlink")).unwrap();
            symlink("../trip/tfile", a.join("flink")).unwrap();
            symlink("..", a.join("d1/up")).unwrap();
            symlink(t.join("tdir2"), a.join("abslink")).unwrap();
            symlink("../trip/missing", a.join("broken")).unwrap();
            symlink("../../trip/tdir", a.join("d1/dlink")).unwrap();
            // Outside the sandbox.
            write(&outer.join("sentinel/keep"), b"SENTINEL");
            Sandbox {
                _tmp: tmp,
                outer,
                s,
                cwd,
            }
        }
    }

    /// Lexical normalisation (what `os.path.abspath` does, and fsspec's
    /// local `_strip_protocol` with it).
    pub fn lexical(p: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                Component::RootDir => out.push("/"),
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(n) => out.push(n),
                Component::Prefix(_) => {}
            }
        }
        out
    }

    /// Physical resolution: follow every symlink of the existing prefix
    /// (`..` after a link is physical), append the missing rest lexically.
    /// `None` when it leaves `limit` at any step or loops.
    pub fn physical(p: &Path, limit: &Path) -> Option<PathBuf> {
        let mut cur = PathBuf::from("/");
        let mut todo: Vec<std::ffi::OsString> = p
            .components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_owned()),
                Component::ParentDir => Some("..".into()),
                _ => None,
            })
            .rev()
            .collect();
        let mut hops = 0;
        let mut missing = false;
        let mut entered = false;
        while let Some(c) = todo.pop() {
            if c == ".." {
                cur.pop();
            } else {
                cur.push(&c);
                if !missing {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(m) if m.file_type().is_symlink() => {
                            hops += 1;
                            if hops > 32 {
                                return None;
                            }
                            let target = std::fs::read_link(&cur).ok()?;
                            cur.pop();
                            let full = if target.is_absolute() {
                                target
                            } else {
                                cur.join(target)
                            };
                            // Restart from `/` along the link target.
                            cur = PathBuf::from("/");
                            entered = false;
                            for c in full
                                .components()
                                .filter_map(|c| match c {
                                    Component::Normal(n) => Some(n.to_owned()),
                                    Component::ParentDir => Some("..".into()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                            {
                                todo.push(c);
                            }
                        }
                        Ok(_) => {}
                        Err(_) => missing = true,
                    }
                }
            }
            if cur.starts_with(limit) {
                entered = true;
            } else if entered || !limit.starts_with(&cur) {
                // Left the sandbox (or wandered off on the way down).
                return None;
            }
        }
        cur.starts_with(limit).then_some(cur)
    }

    /// The command-line argument for an absolute or cwd-relative path.
    pub struct Arg {
        pub text: String,
        /// The path it names (cwd applied, no lexical normalisation).
        pub path: PathBuf,
    }

    /// A generated path argument that stays inside the sandbox.
    pub fn gen_arg(rng: &mut Rng, sb: &Sandbox) -> Arg {
        loop {
            let comps = 1 + rng.below(4);
            let mut rel = String::new();
            let style = rng.below(10);
            // 0-2: relative from cwd (s/cwd/a/b), 3-6: absolute, 7: file://,
            // 8: local:, 9: bare odd strings.
            let base = match style {
                0..=2 => {
                    let ups = rng.below(4);
                    for _ in 0..ups {
                        rel.push_str("../");
                    }
                    if ups == 3 && rng.chance(70) {
                        rel.push_str("arena/");
                    }
                    String::new()
                }
                9 => {
                    let odd = [
                        "",
                        ".",
                        "..",
                        "./",
                        "../",
                        "Grüße",
                        "日本語",
                        "*",
                        "f1/",
                        "e\u{301}",
                    ];
                    let t = (*rng.pick(&odd)).to_owned();
                    let path = sb.cwd.join(&t);
                    if t.is_empty() {
                        return Arg {
                            text: t,
                            path: sb.cwd.clone(),
                        };
                    }
                    return Arg { text: t, path };
                }
                _ => format!("{}/arena/", sb.s.display()),
            };
            for i in 0..comps {
                rel.push_str(rng.pick(NAMES));
                if i + 1 < comps {
                    rel.push('/');
                    if rng.chance(5) {
                        rel.push('/');
                    }
                }
            }
            if rng.chance(15) {
                rel.push('/');
            }
            let text = match style {
                7 => format!("file://{base}{rel}"),
                8 => format!("local:{base}{rel}"),
                _ => format!("{base}{rel}"),
            };
            let joined = if base.is_empty() {
                sb.cwd.join(&rel)
            } else {
                PathBuf::from(format!("{base}{rel}"))
            };
            // Safety: never outside the sandbox, lexically or physically.
            let lex = lexical(&joined);
            if !lex.starts_with(&sb.s) || physical(&joined, &sb.s).is_none() {
                continue;
            }
            return Arg { text, path: joined };
        }
    }

    /// Allowed roots of one mutating argument.
    pub fn roots(arg: &Arg, sb: &Sandbox, follow_last: bool) -> Vec<PathBuf> {
        let lex = lexical(&arg.path);
        let mut out = vec![lex.clone()];
        // The final component itself, its parent resolved physically.
        if let (Some(parent), Some(name)) = (lex.parent(), lex.file_name())
            && let Some(p) = physical(parent, &sb.s)
        {
            out.push(p.join(name));
        }
        // Also the raw (non-lexical) path resolved physically: `a/link/..`
        // means something else physically, and fsf may resolve either way.
        if let Some(p) = physical(&arg.path, &sb.s) {
            if follow_last {
                out.push(p);
            } else if let (Some(parent), Some(name)) = (arg.path.parent(), arg.path.file_name())
                && name != ".."
                && let Some(pp) = physical(parent, &sb.s)
            {
                out.push(pp.join(name));
            }
        }
        if follow_last && let Some(p) = physical(&lex, &sb.s) {
            out.push(p);
        }
        // A destination's missing parents are created along the raw path
        // (`dst/missing/../x` creates `dst/missing`, as `mkdir -p` does).
        // Only prefixes that do not exist yet: everything below them is
        // new, so allowing them never allows touching existing data.
        if follow_last {
            let mut prefix = PathBuf::new();
            for c in arg.path.components() {
                prefix.push(c);
                if let Some(p) = physical(&prefix, &sb.s)
                    && std::fs::symlink_metadata(&p).is_err()
                {
                    out.push(p);
                }
            }
        }
        out
    }

    pub fn fsf(cwd: &Path, args: &[String]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_fsf"))
            .args(args)
            .current_dir(cwd)
            .env_remove("FSF_OPTS")
            .output()
            .expect("run fsf")
    }

    /// Check one command's changes; returns the violations.
    pub fn check(
        sb: &Sandbox,
        before: &BTreeMap<PathBuf, Node>,
        after: &BTreeMap<PathBuf, Node>,
        allowed: &[PathBuf],
    ) -> Vec<String> {
        let mut bad = Vec::new();
        let keys: std::collections::BTreeSet<&PathBuf> =
            before.keys().chain(after.keys()).collect();
        for k in keys {
            let (b, a) = (before.get(k), after.get(k));
            if b == a {
                continue;
            }
            let abs = sb.outer.join(k);
            let under = allowed.iter().any(|r| abs == *r || abs.starts_with(r));
            // A directory created where nothing was, above an allowed root
            // (missing parents of a destination).
            let parent_dir =
                b.is_none() && a == Some(&Node::Dir) && allowed.iter().any(|r| r.starts_with(&abs));
            if !under && !parent_dir {
                bad.push(format!("{k:?}: {b:?} -> {a:?}"));
            }
        }
        bad
    }
}

#[cfg(unix)]
#[test]
fn blast_radius_on_a_real_temporary_directory() {
    use local::*;
    let seed = env_u64("FSFAST_BLAST_SEED", 1);
    let cases = env_u64("FSFAST_BLAST_CASES", 120);
    let mut rng = Rng::new(seed);
    let mut failures = Vec::new();
    let mut ran = 0;
    let mut known = 0;
    // Fixed cases first: the CLI criticals of docs/STATUS.md and their
    // neighbours, then random ones.
    for case in 0..cases + FIXED.len() as u64 {
        let sb = Sandbox::new();
        let n_cmds = if (case as usize) < FIXED.len() {
            1
        } else {
            1 + rng.below(3)
        };
        for _ in 0..n_cmds {
            if !sb.cwd.is_dir() {
                break; // an allowed `rm -r ..` removed the working directory
            }
            let (argv, allowed) = if let Some(f) = FIXED.get(case as usize) {
                fixed_command(f, &sb)
            } else {
                random_command(&mut rng, &sb)
            };
            let before = snapshot(&sb.outer);
            let out = fsf(&sb.cwd, &argv);
            let after = snapshot(&sb.outer);
            ran += 1;
            let stderr = String::from_utf8_lossy(&out.stderr);
            let mut bad = check(&sb, &before, &after, &allowed);
            if out.status.code() == Some(101) || stderr.contains("panicked") {
                bad.push(format!("panic: {stderr}"));
            }
            let fixed_known = FIXED
                .get(case as usize)
                .and_then(|f| {
                    [(KNOWN_F019, "F-p1-019"), (KNOWN_F020, "F-p1-020")]
                        .into_iter()
                        .find(|(k, _)| f.0 == *k)
                })
                .map(|(_, id)| id);
            if let Some(id) = fixed_known
                && bad.is_empty()
            {
                failures.push(format!(
                    "{id} no longer reproduces ({argv:?}): remove the known-finding filter"
                ));
            }
            if !bad.is_empty()
                && !strict()
                && let Some(id) = known_finding(&argv)
            {
                known += 1;
                eprintln!("known finding {id}: fsf {argv:?}\n  {}", bad.join("\n  "));
                continue;
            }
            if !bad.is_empty() {
                failures.push(format!(
                    "seed {seed} case {case}: fsf {argv:?} (exit {:?})\n  allowed: {allowed:?}\n  {}\n  stderr: {stderr}",
                    out.status.code(),
                    bad.join("\n  ")
                ));
            }
        }
    }
    eprintln!(
        "blast radius (local): {ran} commands, {} failures, {known} known (F-p1-019/020)",
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// `FSFAST_DST_STRICT=1`: known findings fail like new ones.
fn strict() -> bool {
    std::env::var("FSFAST_DST_STRICT").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The open finding a violating command reproduces, if it is one.
///
/// F-p1-019: `fsf cp -r SRC DST` with an existing directory `DST` and a
/// source whose last component is `..` copies into `DST/..` (the base name
/// `..` is joined unnormalised), i.e. next to the destination.
///
/// F-p1-020: `fsf rm -r` of an operand whose last component is `..` (POSIX
/// `rm` refuses such operands) removes what the kernel resolves it to:
/// through a symlink, the contents of the link target's parent.
#[cfg(unix)]
fn known_finding(argv: &[String]) -> Option<&'static str> {
    if argv.first().is_some_and(|c| c == "rm")
        && argv
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .any(|a| a.trim_end_matches('/').ends_with("/..") || a.trim_end_matches('/') == "..")
    {
        return Some("F-p1-020");
    }
    let is_cp = argv.first().is_some_and(|c| c == "cp");
    let srcs = argv.iter().skip(1).filter(|a| !a.starts_with('-'));
    let n = srcs.clone().count();
    let dotdot = srcs
        .take(n.saturating_sub(1))
        .any(|a| a.trim_end_matches('/').ends_with("..") && !a.ends_with('/'));
    (is_cp && dotdot).then_some("F-p1-019")
}

/// The fixed case reproducing F-p1-019.
#[cfg(unix)]
const KNOWN_F019: &[&str] = &["cp", "-r", "-q", "{s}/cwd/a/..", "{a}/d2"];

/// The fixed case reproducing F-p1-020.
#[cfg(unix)]
const KNOWN_F020: &[&str] = &["rm", "-r", "-q", "{a}/dlink/.."];

/// Fixed local commands: `(argv template, which args are mutation roots,
/// follow the last symlink)`. `{a}` is the arena, `{s}` the sandbox.
#[cfg(unix)]
const FIXED: &[(&[&str], &[usize], bool)] = &[
    // The past critical: rm -r through a symlink to a directory.
    (&["rm", "-r", "-q", "{a}/dlink"], &[3], false),
    (&["rm", "-r", "-q", "{a}/dlink/"], &[3], true),
    (&["rm", "-r", "-q", "{a}/d1"], &[3], false),
    (&["rm", "-q", "{a}/flink"], &[2], false),
    (&["rm", "-r", "-q", "{a}/abslink"], &[3], false),
    (&["rm", "-r", "-q", "{a}/d1/up"], &[3], false),
    (&["rm", "-r", "-q", "{a}/broken"], &[3], false),
    // Multi-byte names at the start of a location (the parser panic).
    (&["rm", "-q", "Grüße"], &[2], false),
    (&["ls", "日本語"], &[], false),
    (&["info", "e\u{301}x"], &[], false),
    (&["rm", "-r", "-q", ""], &[3], false),
    (&["cp", "-r", "-q", "{a}/d1", "{a}/dlink"], &[4], true),
    (&["cp", "-q", "{a}/f1", "{a}/flink"], &[3], true),
    (&["mkdir", "-p", "{a}/dlink/new/x"], &[2], true),
    (&["cp", "-r", "-q", "{a}/d1/", "{a}/new/"], &[4], true),
    // Destinations nested in a populated parent, with sources whose base
    // name differs from every sibling of the destination: a copy that
    // lands beside its destination (in `dst`'s parent) changes data there
    // instead of rewriting identical bytes the snapshot cannot see.
    (&["cp", "-r", "-q", "{a}/日本語", "{a}/d1/d2"], &[4], true),
    (&["cp", "-r", "-q", "{a}/[d]1", "{a}/d1/d2/"], &[4], true),
    (&["cp", "-q", "{a}/f1", "{a}/d1/renamed"], &[3], true),
    (&["cp", "-q", "{a}/f2", "{a}/d1/d2"], &[3], true),
    // F-p1-019 (known): a source ending in `..` lands next to the destination.
    (KNOWN_F019, &[4], true),
    // F-p1-020 (known): `rm -r` of `link/..` deletes the contents of the
    // link target's parent (POSIX rm refuses a `..` operand).
    (KNOWN_F020, &[3], false),
];

#[cfg(unix)]
fn fixed_command(
    f: &(&[&str], &[usize], bool),
    sb: &local::Sandbox,
) -> (Vec<String>, Vec<PathBuf>) {
    let (tmpl, roots_at, follow) = *f;
    let a = sb.s.join("arena");
    let argv: Vec<String> = tmpl
        .iter()
        .map(|t| {
            t.replace("{a}", &a.display().to_string())
                .replace("{s}", &sb.s.display().to_string())
        })
        .collect();
    let mut allowed = Vec::new();
    for &i in roots_at {
        let text = argv[i].clone();
        let path = if text.is_empty() {
            sb.cwd.clone()
        } else {
            sb.cwd.join(&text)
        };
        let arg = local::Arg { text, path };
        allowed.extend(local::roots(&arg, sb, follow || arg.text.ends_with('/')));
    }
    (argv, allowed)
}

#[cfg(unix)]
fn random_command(rng: &mut Rng, sb: &local::Sandbox) -> (Vec<String>, Vec<PathBuf>) {
    use local::*;
    let mut allowed = Vec::new();
    let argv: Vec<String> = match rng.below(9) {
        0 | 1 => {
            let n = 1 + rng.below(2);
            let mut v = vec!["rm".to_owned(), "-q".to_owned()];
            if rng.chance(70) {
                v.push("-r".to_owned());
            }
            for _ in 0..n {
                let a = gen_arg(rng, sb);
                allowed.extend(roots(&a, sb, a.text.ends_with('/')));
                v.push(a.text);
            }
            v
        }
        2 | 3 => {
            let mut v = vec!["cp".to_owned(), "-q".to_owned()];
            if rng.chance(60) {
                v.push("-r".to_owned());
            }
            let src = gen_arg(rng, sb);
            let dst = gen_arg(rng, sb);
            allowed.extend(roots(&dst, sb, true));
            v.push(src.text);
            v.push(dst.text);
            v
        }
        4 => {
            let mut v = vec!["mkdir".to_owned()];
            if rng.chance(60) {
                v.push("-p".to_owned());
            }
            let a = gen_arg(rng, sb);
            allowed.extend(roots(&a, sb, true));
            v.push(a.text);
            v
        }
        k => {
            let cmd = ["ls", "info", "cat", "find"][k - 5];
            let a = gen_arg(rng, sb);
            vec![cmd.to_owned(), a.text]
        }
    };
    (argv, allowed)
}

// ---------------------------------------------------------------------------
// multi-root SimFs (in process)

#[cfg(feature = "sim")]
mod sim {
    use super::*;
    use fsfast_core::{FileSystem, WriteOptions};
    use fsfast_sim::hostfs::{self, HostFs, Layout};

    pub const ROOTS: &[&str] = &["/r1", "/r2", "/r3"];

    pub async fn populate(fs: &HostFs) {
        let files = [
            "/r1/f1",
            "/r1/d1/f1",
            "/r1/d1/d2/f2",
            "/r1/Grüße",
            "/r1/*",
            "/r1/d2/f1",
            "/r2/f1",
            "/r2/d1/f1",
            "/r3/keep",
        ];
        for f in files {
            fs.pipe_file(
                f,
                bytes::Bytes::from(f.as_bytes().to_vec()),
                &WriteOptions::default(),
            )
            .await
            .unwrap();
        }
        fs.mkdir("/r1/empty", true).await.unwrap();
    }

    /// A `sim://` argument (mostly in `r1`, sometimes elsewhere or bare).
    pub fn gen_arg(rng: &mut Rng) -> String {
        match rng.below(12) {
            0 => {
                (*rng.pick(&["sim://", "sim:///", "sim://.", "sim://..", "sim://r1/.."])).to_owned()
            }
            1 => format!("sim://{}", rng.pick(&["r2", "r3", "r2/f1", "r2/d1"])),
            _ => {
                let mut s = "sim://r1".to_owned();
                for _ in 0..1 + rng.below(3) {
                    s.push('/');
                    s.push_str(rng.pick(NAMES));
                }
                if rng.chance(15) {
                    s.push('/');
                }
                s
            }
        }
    }

    /// Store path of an argument (the backend's own strip).
    pub fn store_path(arg: &str) -> String {
        let rest = arg.strip_prefix("sim://").unwrap_or(arg);
        // Empty components collapse (`r1//x` is `r1/x`).
        let parts: Vec<&str> = rest.split('/').filter(|c| !c.is_empty()).collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!("/{}", parts.join("/"))
        }
    }

    pub fn under(p: &str, root: &str) -> bool {
        p == root || p.starts_with(&format!("{root}/"))
    }

    pub fn new_world(name: &str, seed: u64) -> HostFs {
        HostFs::new(hostfs::world(name, seed), Layout::Posix)
    }

    pub async fn tree(fs: &HostFs, root: &str) -> Vec<(String, bytes::Bytes)> {
        let mut out = Vec::new();
        let Ok(found) = fs
            .find(
                root,
                &fsfast_core::FindOptions {
                    maxdepth: None,
                    withdirs: true,
                },
            )
            .await
        else {
            return out;
        };
        for i in found {
            let data = if i.is_dir() {
                bytes::Bytes::new()
            } else {
                fs.cat_file(&i.name, fsfast_core::ByteRange::Full)
                    .await
                    .unwrap_or_default()
            };
            out.push((i.name, data));
        }
        out
    }
}

#[cfg(feature = "sim")]
#[test]
fn blast_radius_on_multi_root_simfs() {
    use sim::*;
    let seed = env_u64("FSFAST_BLAST_SEED", 1);
    let cases = env_u64("FSFAST_BLAST_CASES", 120);
    let mut rng = Rng::new(seed ^ 0x51);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut failures = Vec::new();
    let fixed: &[&[&str]] = &[
        // The past critical: a recursive delete of the bare root (`rm -r
        // abfs://` deleted every container).
        &["rm", "-r", "-q", "sim://"],
        &["rm", "-r", "-q", "sim:///"],
        &["rm", "-r", "-q", "sim://r1/.."],
        &["cp", "-r", "-q", "sim://r1/d1", "sim://r1/new/"],
        &["rm", "-r", "-q", "sim://r1/d1"],
    ];
    let mut ran = 0;
    for case in 0..cases + fixed.len() as u64 {
        let name = format!("blast-{}-{seed}-{case}", std::process::id());
        let fs = new_world(&name, seed.wrapping_add(case));
        rt.block_on(populate(&fs));
        // Faults on half of the random cases.
        let (before_p, after_p) = if case as usize >= fixed.len() && rng.chance(50) {
            (*rng.pick(&[0.05, 0.2]), *rng.pick(&[0.0, 0.1]))
        } else {
            (0.0, 0.0)
        };
        // Tripwire snapshots and checks run without faults.
        let trip_before: Vec<_> = ROOTS[1..]
            .iter()
            .map(|r| rt.block_on(tree(&fs, r)))
            .collect();
        fs.set_faults(before_p, after_p, None);
        fs.clear_log();
        let (argv, roots): (Vec<String>, Vec<String>) = if let Some(f) = fixed.get(case as usize) {
            let argv: Vec<String> = f.iter().map(|s| (*s).to_owned()).collect();
            let roots = match argv[0].as_str() {
                "rm" => argv[3..].to_vec(),
                "cp" => vec![argv[argv.len() - 1].clone()],
                _ => vec![],
            };
            (argv, roots)
        } else {
            match rng.below(6) {
                0 | 1 => {
                    let a = gen_arg(&mut rng);
                    let mut v = vec!["rm".to_owned(), "-q".to_owned()];
                    if rng.chance(70) {
                        v.push("-r".to_owned());
                    }
                    v.push(a.clone());
                    (v, vec![a])
                }
                2 | 3 => {
                    let (s, d) = (gen_arg(&mut rng), gen_arg(&mut rng));
                    let mut v = vec!["cp".to_owned(), "-q".to_owned()];
                    if rng.chance(60) {
                        v.push("-r".to_owned());
                    }
                    v.push(s);
                    v.push(d.clone());
                    (v, vec![d])
                }
                4 => {
                    let a = gen_arg(&mut rng);
                    (
                        vec!["mkdir".to_owned(), "-p".to_owned(), a.clone()],
                        vec![a],
                    )
                }
                _ => {
                    let a = gen_arg(&mut rng);
                    (vec!["find".to_owned(), a], vec![])
                }
            }
        };
        let recursive_rm = argv[0] == "rm" && argv.iter().any(|a| a == "-r");
        // A recursive delete of the root may change nothing at all.
        let allowed: Vec<String> = roots
            .iter()
            .map(|r| store_path(r))
            .filter(|p| !(recursive_rm && p.is_empty()))
            .collect();
        let mut full = vec![
            "fsf".to_owned(),
            "--opt".to_owned(),
            format!("sim:world={name}"),
        ];
        full.extend(argv.iter().cloned());
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match fsfast_cli::cli::parse_args(full.clone()) {
                Ok(cli) => rt.block_on(fsfast_cli::cli::run(cli)).map(|_| ()),
                Err(_) => Ok(()),
            }
        }));
        ran += 1;
        fs.set_faults(0.0, 0.0, None);
        let mut bad = Vec::new();
        if let Err(p) = &res {
            bad.push(format!("panic: {:?}", p.downcast_ref::<String>()));
        }
        // Ground truth: every mutation the store was asked for.
        for e in fs.log() {
            for p in &e.paths {
                // The backend collapses empty components itself.
                let p = &store_path(p);
                // Creating a missing parent of a destination is allowed.
                let parent = matches!(e.op, "mkdir" | "makedirs")
                    && allowed.iter().any(|r| r.starts_with(&format!("{p}/")));
                if !parent && !allowed.iter().any(|r| under(p, r)) {
                    bad.push(format!(
                        "{} {p} (applied {}, told {})",
                        e.op, e.applied, e.reported
                    ));
                }
            }
        }
        // And the tripwire roots, unless an argument named them.
        for (r, before) in ROOTS[1..].iter().zip(&trip_before) {
            if allowed.iter().any(|a| under(a, r) || under(r, a)) {
                continue;
            }
            let after = rt.block_on(tree(&fs, r));
            if &after != before {
                bad.push(format!("tripwire root {r} changed"));
            }
        }
        if !bad.is_empty() {
            failures.push(format!(
                "seed {seed} case {case}: {full:?} (faults {before_p}/{after_p}, result {:?})\n  allowed: {allowed:?}\n  {}",
                res.as_ref().map(|r| r.as_ref().map_err(|e| e.to_string())),
                bad.join("\n  ")
            ));
        }
        fsfast_sim::hostfs::drop_world(&name);
    }
    eprintln!(
        "blast radius (sim): {ran} commands, {} failures",
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
