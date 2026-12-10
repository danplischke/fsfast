//! Fault plans: which toxics are active during which part of a run.
//!
//! A run is a sequence of phases of a few operations each. Every phase gets
//! a seeded set of zero to two toxics (a quarter of the phases are fault
//! free, so the client also has to recover). The plan is reproducible from
//! the seed; the timing of the faults against the client's requests is not
//! (DST_PLAN section 9: a failure here is a statistical reproducer).

use std::fmt;

use crate::rng::Rng;
use crate::toxiproxy::{Toxic, ToxicKind};

/// Toxic classes that swarm testing can switch off (`FSFAST_CHAOS_TOXICS`).
pub const ALL_KINDS: [&str; 7] = [
    "latency",
    "bandwidth",
    "slow_close",
    "timeout",
    "reset_peer",
    "limit_data",
    "slicer",
];

/// The toxics of each phase.
#[derive(Debug, Clone)]
pub struct FaultPlan {
    /// Operations per phase.
    pub phase_len: usize,
    /// Toxics per phase.
    pub phases: Vec<Vec<Toxic>>,
}

impl FaultPlan {
    /// A plan for `ops` operations from `rng`, drawing only `kinds`.
    pub fn generate(rng: &mut Rng, ops: usize, phase_len: usize, kinds: &[&str]) -> FaultPlan {
        let n = ops.div_ceil(phase_len.max(1));
        let mut phases = Vec::with_capacity(n);
        for p in 0..n {
            let mut toxics = Vec::new();
            // The first phase is always clean: setup must work.
            if p > 0 && !kinds.is_empty() && !rng.chance(0.25) {
                let count = if rng.chance(0.3) { 2 } else { 1 };
                for i in 0..count {
                    let kind = *rng.pick(kinds);
                    toxics.push(Toxic {
                        name: format!("p{p}t{i}"),
                        kind: toxic_kind(rng, kind),
                        upstream: rng.chance(0.4),
                        toxicity: if rng.chance(0.5) {
                            1.0
                        } else {
                            rng.range(20, 90) as f64 / 100.0
                        },
                    });
                }
            }
            phases.push(toxics);
        }
        FaultPlan {
            phase_len: phase_len.max(1),
            phases,
        }
    }

    /// The toxics active during operation `op`.
    pub fn at(&self, op: usize) -> &[Toxic] {
        self.phases
            .get(op / self.phase_len)
            .map_or(&[][..], Vec::as_slice)
    }

    /// The smallest bandwidth (KB/s) any toxic of the plan allows, for the
    /// time bound of an operation.
    pub fn bandwidth_during(&self, op: usize) -> Option<u64> {
        self.at(op)
            .iter()
            .filter_map(|t| match t.kind {
                ToxicKind::Bandwidth { rate_kbps } => Some(rate_kbps),
                _ => None,
            })
            .min()
    }
}

fn toxic_kind(rng: &mut Rng, kind: &str) -> ToxicKind {
    match kind {
        "latency" => ToxicKind::Latency {
            latency_ms: rng.range(5, 400),
            jitter_ms: rng.range(0, 100),
        },
        "bandwidth" => ToxicKind::Bandwidth {
            rate_kbps: rng.range(128, 4096),
        },
        "slow_close" => ToxicKind::SlowClose {
            delay_ms: rng.range(10, 1500),
        },
        "timeout" => ToxicKind::Timeout {
            // Mostly "stall, then close"; sometimes a black hole that only
            // the client's own timeouts can end.
            timeout_ms: if rng.chance(0.15) {
                0
            } else {
                rng.range(50, 4000)
            },
        },
        "reset_peer" => ToxicKind::ResetPeer {
            timeout_ms: rng.range(0, 1500),
        },
        "limit_data" => ToxicKind::LimitData {
            // From "cut in the headers" to "cut deep in a body".
            bytes: if rng.chance(0.5) {
                rng.range(1, 2048)
            } else {
                rng.range(2048, 1 << 20)
            },
        },
        "slicer" => {
            // Toxiproxy 2.12's slicer splits a chunk at its midpoint
            // ± size_variation and panics (killing the whole proxy) when the
            // variation exceeds half of the piece being split; pieces can be
            // as small as average_size / 2, so stay below a quarter.
            let average_size = rng.range(4, 4096);
            ToxicKind::Slicer {
                average_size,
                size_variation: rng.range(0, average_size / 4),
                delay_us: rng.range(0, 2000),
            }
        }
        other => panic!("unknown toxic kind {other:?}"),
    }
}

impl fmt::Display for FaultPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, p) in self.phases.iter().enumerate() {
            let first = i * self.phase_len;
            write!(f, "  ops {first}..{}:", first + self.phase_len)?;
            if p.is_empty() {
                writeln!(f, " (no faults)")?;
            } else {
                writeln!(f)?;
                for t in p {
                    writeln!(f, "    {t}")?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_reproducible_and_start_clean() {
        let a = FaultPlan::generate(&mut Rng::new(42), 40, 4, &ALL_KINDS);
        let b = FaultPlan::generate(&mut Rng::new(42), 40, 4, &ALL_KINDS);
        assert_eq!(a.phases, b.phases);
        assert_eq!(a.phases.len(), 10);
        assert!(a.at(0).is_empty());
        assert!(a.phases.iter().any(|p| !p.is_empty()));
        let none = FaultPlan::generate(&mut Rng::new(42), 40, 4, &[]);
        assert!(none.phases.iter().all(Vec::is_empty));
    }

    #[test]
    fn slicer_variation_stays_in_toxiproxys_safe_range() {
        for seed in 0..500 {
            let plan = FaultPlan::generate(&mut Rng::new(seed), 40, 4, &["slicer"]);
            for t in plan.phases.iter().flatten() {
                if let ToxicKind::Slicer {
                    average_size,
                    size_variation,
                    ..
                } = t.kind
                {
                    assert!(size_variation * 4 <= average_size, "{t}");
                }
            }
        }
    }
}
