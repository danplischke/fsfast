//! Seeded workloads: the operations, how they run against a backend, and
//! how their results feed the oracle.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use fsfast_core::{ByteRange, ErrorKind, FileSystem, WriteMode, WriteOptions};

use crate::backends::{Profile, Target};
use crate::oracle::{Model, Severity, Violation, digest, entries};
use crate::rng::{Rng, content};

/// File names of a run: few, so operations collide on the same files.
pub const NAMES: [&str; 6] = ["a.bin", "b.bin", "c.bin", "d.bin", "e.bin", "f.bin"];

/// One operation of a workload.
#[derive(Debug, Clone)]
pub enum Op {
    /// Overwrite with content `id` of `len` bytes; `chunk`: through
    /// `open_write` in pieces of that size instead of one `pipe_file`.
    Write {
        name: &'static str,
        id: u64,
        len: usize,
        chunk: Option<usize>,
    },
    /// Create-only write.
    CreateNew {
        name: &'static str,
        id: u64,
        len: usize,
    },
    /// Whole-file `cat_file`.
    Read { name: &'static str },
    /// `cat_file` of `start..start+len`.
    ReadRange {
        name: &'static str,
        start: u64,
        len: u64,
    },
    /// `info`.
    Info { name: &'static str },
    /// `ls` of the run directory.
    Ls,
    /// `rm_file`.
    Rm { name: &'static str },
    /// `cp_file`.
    Copy {
        src: &'static str,
        dst: &'static str,
    },
    /// `mv_file`.
    Move {
        src: &'static str,
        dst: &'static str,
    },
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::Write {
                name,
                id,
                len,
                chunk,
            } => match chunk {
                Some(c) => write!(f, "write {name} id={id} len={len} streamed chunk={c}"),
                None => write!(f, "write {name} id={id} len={len}"),
            },
            Op::CreateNew { name, id, len } => write!(f, "create_new {name} id={id} len={len}"),
            Op::Read { name } => write!(f, "read {name}"),
            Op::ReadRange { name, start, len } => {
                write!(f, "read {name}[{start}..{}]", start + len)
            }
            Op::Info { name } => write!(f, "info {name}"),
            Op::Ls => write!(f, "ls"),
            Op::Rm { name } => write!(f, "rm {name}"),
            Op::Copy { src, dst } => write!(f, "cp {src} {dst}"),
            Op::Move { src, dst } => write!(f, "mv {src} {dst}"),
        }
    }
}

impl Op {
    /// Bytes the operation moves at most (for its time bound).
    pub fn bytes(&self) -> u64 {
        match self {
            Op::Write { len, .. } | Op::CreateNew { len, .. } => *len as u64,
            Op::ReadRange { len, .. } => *len,
            // Reads and copies of an unknown file: assume a large one.
            Op::Read { .. } | Op::Copy { .. } | Op::Move { .. } => 12 << 20,
            _ => 0,
        }
    }
}

fn size(rng: &mut Rng, profile: &Profile) -> usize {
    let r = rng.below(100);
    if r < 55 {
        rng.range(0, 16 << 10) as usize
    } else if r < 85 {
        rng.range(16 << 10, 512 << 10) as usize
    } else if r < 96 {
        rng.range(512 << 10, 2 << 20) as usize
    } else {
        profile.large + rng.range(0, 1 << 20) as usize
    }
}

/// `n` operations for `profile` from `rng`. Generated up front, so the
/// workload does not depend on the results (the same seed always runs the
/// same operations).
pub fn generate(rng: &mut Rng, n: usize, profile: &Profile, seed: u64) -> Vec<Op> {
    let mut ops = Vec::with_capacity(n);
    let base_id = seed.wrapping_mul(1_000_003);
    // (weight, kind); kinds the backend cannot do get weight 0.
    let w = |on: bool, w: u64| if on { w } else { 0 };
    let table: [(u64, u8); 9] = [
        (30, 0),
        (w(profile.create_new, 6), 1),
        (18, 2),
        (10, 3),
        (8, 4),
        (w(profile.ls, 5), 5),
        (w(profile.rm, 9), 6),
        (w(profile.copy, 5), 7),
        (w(profile.mv, 5), 8),
    ];
    let total: u64 = table.iter().map(|t| t.0).sum();
    for i in 1..=n as u64 {
        let next_id = base_id.wrapping_add(i);
        let mut x = rng.below(total);
        let mut kind = 0;
        for (wt, k) in table {
            if x < wt {
                kind = k;
                break;
            }
            x -= wt;
        }
        let name = *rng.pick(&NAMES);
        let op = match kind {
            0 => {
                let len = size(rng, profile);
                let chunk = rng
                    .chance(0.35)
                    .then(|| rng.range(1, (len as u64 / 3).max(1) + (64 << 10)) as usize);
                Op::Write {
                    name,
                    id: next_id,
                    len,
                    chunk,
                }
            }
            1 => Op::CreateNew {
                name,
                id: next_id,
                len: size(rng, profile).min(1 << 20),
            },
            2 => Op::Read { name },
            3 => Op::ReadRange {
                name,
                start: if rng.chance(0.3) {
                    0
                } else {
                    rng.range(0, 600 << 10)
                },
                len: rng.range(1, 300 << 10),
            },
            4 => Op::Info { name },
            5 => Op::Ls,
            6 => Op::Rm { name },
            7 | 8 => {
                let mut dst = *rng.pick(&NAMES);
                if dst == name {
                    dst = NAMES[(NAMES.iter().position(|n| *n == name).unwrap() + 1) % NAMES.len()];
                }
                if kind == 7 {
                    Op::Copy { src: name, dst }
                } else {
                    Op::Move { src: name, dst }
                }
            }
            _ => unreachable!(),
        };
        ops.push(op);
    }
    ops
}

/// What an operation returned.
#[derive(Debug)]
pub enum Outcome {
    /// Writes, removals, copies.
    Unit(Result<(), (ErrorKind, String)>),
    /// Reads.
    Data(Result<Bytes, (ErrorKind, String)>),
    /// `info`: the size.
    Size(Result<u64, (ErrorKind, String)>),
    /// `ls`: base names and sizes.
    Listing(Result<std::collections::BTreeMap<String, u64>, (ErrorKind, String)>),
}

impl Outcome {
    /// One-line summary for the log.
    pub fn summary(&self) -> String {
        fn err(e: &(ErrorKind, String)) -> String {
            let mut m = e.1.clone();
            m.truncate(160);
            format!("Err({:?}: {m})", e.0)
        }
        match self {
            Outcome::Unit(Ok(())) => "Ok".into(),
            Outcome::Data(Ok(b)) => format!("Ok({} bytes #{:016x})", b.len(), digest(b)),
            Outcome::Size(Ok(n)) => format!("Ok(size {n})"),
            Outcome::Listing(Ok(m)) => format!("Ok({m:?})"),
            Outcome::Unit(Err(e)) => err(e),
            Outcome::Data(Err(e)) => err(e),
            Outcome::Size(Err(e)) => err(e),
            Outcome::Listing(Err(e)) => err(e),
        }
    }

    /// Whether the operation failed.
    pub fn is_err(&self) -> bool {
        match self {
            Outcome::Unit(r) => r.is_err(),
            Outcome::Data(r) => r.is_err(),
            Outcome::Size(r) => r.is_err(),
            Outcome::Listing(r) => r.is_err(),
        }
    }

    fn failed(op: &Op, e: (ErrorKind, String)) -> Outcome {
        match op {
            Op::Read { .. } | Op::ReadRange { .. } => Outcome::Data(Err(e)),
            Op::Info { .. } => Outcome::Size(Err(e)),
            Op::Ls => Outcome::Listing(Err(e)),
            _ => Outcome::Unit(Err(e)),
        }
    }
}

fn ek(e: fsfast_core::Error) -> (ErrorKind, String) {
    (e.kind(), e.to_string())
}

/// Run `op` against `fs` (paths from `target`).
async fn execute(fs: Arc<dyn FileSystem>, dir: String, op: Op) -> Outcome {
    let path = |n: &str| format!("{dir}/{n}");
    match op {
        Op::Write {
            name,
            id,
            len,
            chunk,
        } => {
            let data = content(id, len);
            let p = path(name);
            let r = match chunk {
                None => fs.pipe_file(&p, data, &WriteOptions::default()).await,
                Some(c) => {
                    async {
                        let mut h = fs.open_write(&p, &WriteOptions::default()).await?;
                        let mut off = 0;
                        while off < data.len() {
                            let end = (off + c).min(data.len());
                            h.write(data.slice(off..end)).await?;
                            off = end;
                        }
                        h.close().await
                    }
                    .await
                }
            };
            Outcome::Unit(r.map_err(ek))
        }
        Op::CreateNew { name, id, len } => {
            let opts = WriteOptions::default().with_mode(WriteMode::CreateNew);
            Outcome::Unit(
                fs.pipe_file(&path(name), content(id, len), &opts)
                    .await
                    .map_err(ek),
            )
        }
        Op::Read { name } => {
            Outcome::Data(fs.cat_file(&path(name), ByteRange::Full).await.map_err(ek))
        }
        Op::ReadRange { name, start, len } => Outcome::Data(
            fs.cat_file(
                &path(name),
                ByteRange::Bounded {
                    start,
                    end: start + len,
                },
            )
            .await
            .map_err(ek),
        ),
        Op::Info { name } => Outcome::Size(fs.info(&path(name)).await.map(|i| i.size).map_err(ek)),
        Op::Ls => Outcome::Listing(fs.ls(&dir).await.map(|l| entries(&l)).map_err(ek)),
        Op::Rm { name } => Outcome::Unit(fs.rm_file(&path(name)).await.map_err(ek)),
        Op::Copy { src, dst } => {
            Outcome::Unit(fs.cp_file(&path(src), &path(dst)).await.map_err(ek))
        }
        Op::Move { src, dst } => {
            Outcome::Unit(fs.mv_file(&path(src), &path(dst)).await.map_err(ek))
        }
    }
}

/// Run `op` on its own task (a panic inside fsfast is caught and reported)
/// within `bound`. A timed-out operation is dropped: as far as the oracle is
/// concerned it failed after its requests may have left.
pub async fn run_op(
    target: &Target,
    op: &Op,
    bound: Duration,
) -> (Outcome, Duration, Option<String>) {
    let started = Instant::now();
    let task = tokio::spawn(execute(target.fs.clone(), target.dir.clone(), op.clone()));
    let abort = task.abort_handle();
    let res = tokio::time::timeout(bound, task).await;
    let took = started.elapsed();
    match res {
        Ok(Ok(out)) => (out, took, None),
        Ok(Err(join)) => {
            let msg = if join.is_panic() {
                let p = join.into_panic();
                let s = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "non-string panic".into());
                format!("panic inside fsfast: {s}")
            } else {
                "task cancelled".into()
            };
            let out = Outcome::failed(op, (ErrorKind::Other, msg.clone()));
            (out, took, Some(msg))
        }
        Err(_) => {
            abort.abort();
            let msg = format!(
                "liveness: did not complete or fail within {:.0} s",
                bound.as_secs_f64()
            );
            let out = Outcome::failed(op, (ErrorKind::Timeout, msg.clone()));
            (out, took, Some(msg))
        }
    }
}

fn unit(o: &Outcome) -> Result<(), ErrorKind> {
    match o {
        Outcome::Unit(r) => r.as_ref().map(|_| ()).map_err(|e| e.0),
        _ => Err(ErrorKind::Other),
    }
}

/// Feed `out` of `op` to the oracle.
pub fn check(model: &mut Model, target: &Target, op: &Op, out: &Outcome) {
    let p = |n: &str| target.path(n);
    match (op, out) {
        (Op::Write { name, id, len, .. }, o) => {
            model.write(&p(name), &content(*id, *len), &unit(o));
        }
        (Op::CreateNew { name, id, len }, o) => {
            model.create_new(&p(name), &content(*id, *len), &unit(o));
        }
        (Op::Read { name }, Outcome::Data(r)) => {
            model.read(&p(name), &r.as_ref().map_err(|e| e.0).cloned());
        }
        (Op::ReadRange { name, start, len }, Outcome::Data(r)) => {
            model.read_range(
                &p(name),
                *start,
                start + len,
                &r.as_ref().map_err(|e| e.0).cloned(),
            );
        }
        (Op::Info { name }, Outcome::Size(r)) => {
            model.info(&p(name), &r.as_ref().map(|n| Some(*n)).map_err(|e| e.0));
        }
        (Op::Ls, Outcome::Listing(Ok(entries))) => {
            model.listing(entries, |path: &str| {
                path.rsplit('/').next().unwrap_or(path).to_owned()
            });
        }
        (Op::Ls, Outcome::Listing(Err(_))) => {}
        (Op::Rm { name }, o) => model.rm(&p(name), &unit(o)),
        (Op::Copy { src, dst }, o) => model.copy(&p(src), &p(dst), false, &unit(o)),
        (Op::Move { src, dst }, o) => model.copy(&p(src), &p(dst), true, &unit(o)),
        (op, out) => model.violations.push(Violation {
            op: model.op,
            severity: Severity::Hard,
            message: format!("harness: outcome {out:?} does not fit {op}"),
        }),
    }
}
