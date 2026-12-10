//! The determinism self-check (docs/DST_PLAN.md section 4.7): double run,
//! position independence (alone, after another seed, beside another world
//! on a second thread), the clock- and random-override comparisons, the
//! cross-process replay, and the canaries that prove the detectors work.

use std::path::Path;
use std::process::Command;

use crate::interpose;
use crate::trace::first_divergence;
use crate::world::{RunConfig, RunReport, WorldSpec, run_world};

/// A hash mismatch between two runs that should have been identical.
#[derive(Debug, Clone)]
pub struct Divergence {
    /// Which check found it.
    pub check: &'static str,
    /// Explanation, including the first divergent trace event when it
    /// could be located.
    pub report: String,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.check, self.report)
    }
}

/// Locate and print the first event where `a` and `b` diverge, re-running
/// both with text kept (the divergence may not reproduce identically: the
/// point of the check is that something is nondeterministic).
fn explain(spec: &WorldSpec, a: &RunReport, cfg_a: &RunConfig, cfg_b: &RunConfig) -> String {
    let mut out = String::new();
    let mut ta = cfg_a.clone();
    ta.keep_text = true;
    let mut tb = cfg_b.clone();
    tb.keep_text = true;
    let ra = run_world(spec, ta);
    let rb = run_world(spec, tb);
    match first_divergence(&ra.digests, &rb.digests) {
        None => out.push_str(&format!(
            "hashes {:#018x} vs another run differed, but the text re-runs agree \
             ({} events): intermittent",
            a.hash, ra.events
        )),
        Some(i) => {
            out.push_str(&format!(
                "first divergent event #{i} (of {} / {}):\n",
                ra.events, rb.events
            ));
            let from = i.saturating_sub(3);
            for (name, r) in [("A", &ra), ("B", &rb)] {
                for line in r.text.iter().skip(from).take(i - from + 1) {
                    out.push_str(&format!("  {name} {line}\n"));
                }
            }
        }
    }
    out
}

fn compare(
    check: &'static str,
    spec: &WorldSpec,
    a: &RunReport,
    b: &RunReport,
    cfg_a: &RunConfig,
    cfg_b: &RunConfig,
) -> Result<(), Divergence> {
    if a.hash == b.hash {
        return Ok(());
    }
    Err(Divergence {
        check,
        report: format!(
            "world {} seed {:#x}: {:#018x} vs {:#018x}\n{}",
            spec.name,
            a.seed,
            a.hash,
            b.hash,
            explain(spec, a, cfg_a, cfg_b)
        ),
    })
}

/// Run the seed twice; the hashes must match. Returns the first report.
pub fn double_run(spec: &WorldSpec, cfg: &RunConfig) -> Result<RunReport, Divergence> {
    let a = run_world(spec, cfg.clone());
    let b = run_world(spec, cfg.clone());
    compare("double run", spec, &a, &b, cfg, cfg)?;
    Ok(a)
}

/// Seed `cfg.seed` alone, after seed `other` in the same process, and while
/// seed `other` runs on a second thread: all three hashes must match.
pub fn position_independence(
    spec: &WorldSpec,
    cfg: &RunConfig,
    other: u64,
) -> Result<(), Divergence> {
    let alone = run_world(spec, cfg.clone());
    let _ = run_world(spec, RunConfig::new(other));
    let after = run_world(spec, cfg.clone());
    compare(
        "position independence (after another seed)",
        spec,
        &alone,
        &after,
        cfg,
        cfg,
    )?;
    let spec2 = *spec;
    // dst-allow(thread-spawn): the simulator owns its threads.
    #[allow(clippy::disallowed_methods)]
    let side = std::thread::spawn(move || run_world(&spec2, RunConfig::new(other)));
    let beside = run_world(spec, cfg.clone());
    let _ = side.join();
    compare(
        "position independence (beside another world)",
        spec,
        &alone,
        &beside,
        cfg,
        cfg,
    )
}

/// The same seed with and without clock interposition (only meaningful in
/// the `dst` binary): a difference means code reads the real clock and
/// behaves differently because of it.
pub fn clock_override(spec: &WorldSpec, cfg: &RunConfig) -> Result<(), Divergence> {
    let mut off = cfg.clone();
    off.interpose_clock = false;
    let a = run_world(spec, cfg.clone());
    let b = run_world(spec, off.clone());
    compare("clock-override comparison", spec, &a, &b, cfg, &off)
}

/// The same seed with and without random interposition (only meaningful in
/// the `dst` binary).
pub fn random_override(spec: &WorldSpec, cfg: &RunConfig) -> Result<(), Divergence> {
    let mut off = cfg.clone();
    off.interpose_random = false;
    let a = run_world(spec, cfg.clone());
    let b = run_world(spec, off.clone());
    compare("random-override comparison", spec, &a, &b, cfg, &off)
}

/// The seed in this process and in a fresh `exe replay --hash-only`
/// process: the hashes must match.
pub fn cross_process(exe: &Path, spec: &WorldSpec, cfg: &RunConfig) -> Result<(), Divergence> {
    let here = run_world(spec, cfg.clone());
    let mut cmd = Command::new(exe);
    cmd.args([
        "replay",
        "--world",
        spec.name,
        "--seed",
        &format!("{:#x}", cfg.seed),
    ]);
    cmd.arg("--hash-only");
    for f in cfg.replay_flags().split_whitespace() {
        cmd.arg(f);
    }
    let out = cmd.output().map_err(|e| Divergence {
        check: "cross-process replay",
        report: format!("could not run {}: {e}", exe.display()),
    })?;
    let text = String::from_utf8_lossy(&out.stdout);
    let there = text
        .lines()
        .find_map(|l| l.strip_prefix("hash "))
        .and_then(|h| u64::from_str_radix(h.trim().trim_start_matches("0x"), 16).ok());
    match there {
        Some(h) if h == here.hash => Ok(()),
        Some(h) => Err(Divergence {
            check: "cross-process replay",
            report: format!(
                "world {} seed {:#x}: {:#018x} here vs {h:#018x} in a fresh process",
                spec.name, cfg.seed, here.hash
            ),
        }),
        None => Err(Divergence {
            check: "cross-process replay",
            report: format!(
                "no hash from the child ({}): {}{}",
                out.status,
                text,
                String::from_utf8_lossy(&out.stderr)
            ),
        }),
    }
}

/// A detector of the self-check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detector {
    /// [`double_run`].
    DoubleRun,
    /// [`position_independence`].
    Position,
    /// [`clock_override`] (needs the interposer).
    ClockOverride,
    /// [`random_override`] (needs the interposer).
    RandomOverride,
    /// [`cross_process`] (needs the `dst` executable).
    CrossProcess,
}

/// What a canary must do under a detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// The detector must flag it.
    Detected,
    /// The detector must not flag it (the interposer neutralises it, or
    /// it is the control).
    Stable,
}

/// One canary and its expectations, with and without the interposer.
#[derive(Debug, Clone, Copy)]
pub struct Canary {
    /// The canary world.
    pub world: WorldSpec,
    /// Expectations when the interposer serves the world.
    pub with_interposer: &'static [(Detector, Expect)],
    /// Expectations without the interposer (library tests).
    pub without_interposer: &'static [(Detector, Expect)],
    /// Why.
    pub note: &'static str,
}

use Detector::*;
use Expect::*;

/// The canaries of section 4.7.
pub const CANARIES: &[Canary] = &[
    Canary {
        world: crate::worlds::canary::CONTROL,
        with_interposer: &[
            (DoubleRun, Stable),
            (Position, Stable),
            (ClockOverride, Stable),
            (RandomOverride, Stable),
            (CrossProcess, Stable),
        ],
        without_interposer: &[(DoubleRun, Stable), (Position, Stable)],
        note: "negative control: everything goes through the seams",
    },
    Canary {
        world: crate::worlds::canary::HASHMAP,
        with_interposer: &[(DoubleRun, Stable), (RandomOverride, Detected)],
        without_interposer: &[(DoubleRun, Detected)],
        note: "std's RandomState keys come from getrandom: random per thread without the \
               interposer, from the world stream with it",
    },
    Canary {
        world: crate::worlds::canary::SPAWN_BLOCKING,
        with_interposer: &[(DoubleRun, Detected)],
        without_interposer: &[(DoubleRun, Detected)],
        note: "a real thread races the world: only the blocking seam makes this deterministic",
    },
    Canary {
        world: crate::worlds::canary::PID,
        with_interposer: &[(DoubleRun, Stable), (CrossProcess, Detected)],
        without_interposer: &[(DoubleRun, Stable)],
        note: "constant within a process; only a replay in another process sees it",
    },
    Canary {
        world: crate::worlds::canary::STATIC_COUNTER,
        with_interposer: &[(DoubleRun, Detected), (Position, Detected)],
        without_interposer: &[(DoubleRun, Detected), (Position, Detected)],
        note: "process-global state survives from one world to the next",
    },
    Canary {
        world: crate::worlds::canary::RAW_GETRANDOM,
        with_interposer: &[(DoubleRun, Detected)],
        without_interposer: &[(DoubleRun, Detected)],
        note: "the aws-lc limit: a raw syscall bypasses the interposer (red by design)",
    },
    Canary {
        world: crate::worlds::canary::WALL_CLOCK,
        with_interposer: &[(DoubleRun, Stable), (ClockOverride, Detected)],
        without_interposer: &[(DoubleRun, Detected)],
        note: "SystemTime::now bypassing the clock seam",
    },
    Canary {
        world: crate::worlds::canary::INSTANT,
        with_interposer: &[(DoubleRun, Stable), (ClockOverride, Detected)],
        without_interposer: &[(DoubleRun, Detected)],
        note: "std::time::Instant::now bypassing tokio's clock",
    },
];

/// Run one detector; `true` when it flagged a divergence.
pub fn detect(det: Detector, spec: &WorldSpec, seed: u64, exe: Option<&Path>) -> Option<bool> {
    let cfg = RunConfig::new(seed);
    let flagged = match det {
        DoubleRun => {
            // Timing-based nondeterminism may coincide once; three tries.
            (0..3).any(|_| double_run(spec, &cfg).is_err())
        }
        Position => position_independence(spec, &cfg, seed ^ 0xabcdef).is_err(),
        ClockOverride => clock_override(spec, &cfg).is_err(),
        RandomOverride => random_override(spec, &cfg).is_err(),
        CrossProcess => cross_process(exe?, spec, &cfg).is_err(),
    };
    Some(flagged)
}

/// The outcome of one canary expectation.
#[derive(Debug, Clone)]
pub struct CanaryResult {
    /// World name.
    pub world: &'static str,
    /// Detector.
    pub detector: Detector,
    /// Expectation.
    pub expect: Expect,
    /// Whether the detector flagged it (`None`: not runnable here).
    pub flagged: Option<bool>,
}

impl CanaryResult {
    /// Whether the expectation held (an unrunnable check counts as held).
    pub fn ok(&self) -> bool {
        match (self.expect, self.flagged) {
            (_, None) => true,
            (Detected, Some(f)) => f,
            (Stable, Some(f)) => !f,
        }
    }
}

/// Run every canary expectation that applies to this process.
pub fn run_canaries(exe: Option<&Path>) -> Vec<CanaryResult> {
    let with = interpose::available();
    let mut out = Vec::new();
    for c in CANARIES {
        let list = if with {
            c.with_interposer
        } else {
            c.without_interposer
        };
        for &(det, expect) in list {
            let flagged = detect(det, &c.world, 0xC0FFEE, exe);
            out.push(CanaryResult {
                world: c.world.name,
                detector: det,
                expect,
                flagged,
            });
        }
    }
    out
}
