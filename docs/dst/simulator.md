# The simulator (`crates/fsfast-sim`, `dst`)

Phase 0, track A2 of `docs/DST_PLAN.md`: the deterministic simulation
skeleton. A *world* is a closed system (fsfast code plus simulated peers
and workload) run from one 64-bit seed. Same seed, same binary: same
event trace, same trace hash, same verdict.

## Running

```sh
# Build with tokio's unstable hooks (seeded scheduler, task hooks); a
# separate target dir keeps the flags from invalidating the normal build.
export RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim
cargo build -p fsfast-sim --release --bin dst
D=target/sim/release/dst

$D list                                         # worlds and canaries
$D run --world memory --seeds 1000 --jobs 3     # seeds 0..1000
$D run --world all --time-budget 5m --seed-base my-branch
$D run --world memory --seeds 200 --check-determinism   # every seed twice
$D replay --world memory --seed 0x2a            # full event log + verdict
$D replay --world memory --seed 0x2a --trace    # log echoed live (survives hangs)
$D replay --world memory --seed 0x2a --hash-only
$D shrink --world memory --seed 0x2a            # smaller failing config
$D selfcheck --seeds 4                          # double run, position, cross-process, overrides
$D canaries                                     # section 4.7 table
```

A plain `cargo build -p fsfast-sim` works too (without `tokio_unstable`
the runtime's internal RNG and task hooks are not seeded; the worlds are
still deterministic in practice because they keep to one task scheduler
path, but CI and replays should use the flag).

Seeds are decimal, `0x` hex, or any other string (hashed with FNV-1a), so
`--seed-base $GITHUB_SHA` explores fresh seeds per commit.

Limits, accepted by `run`, `replay` and `shrink`, and printed in every
replay line: `--max-ops N`, `--clients N`, `--no-faults`, `--no-perturb`,
`--no-cancel`, `--no-interpose-clock`, `--no-interpose-random`.

A failing seed prints the failures, the commit and a replay line, and
writes `target/dst/cases/<world>-<seed>.txt`. Exit status is non-zero
when any seed fails.

## What a world gets

`run_world` starts a fresh OS thread per world with:

- one `current_thread` tokio runtime, `start_paused` (auto-advancing
  virtual time), seeded with `rng_seed` and with `on_task_spawn` /
  `on_before_task_poll` recording into the trace (under `tokio_unstable`);
- the A1 seams of `fsfast_core::sim` installed for that thread:
  `VirtualWallClock` (follows virtual time), `SeededEntropy`, the spawn
  hook (`sched::SimSpawnHook`: task ordinals, seeded poll delays, optional
  panic at a poll), the blocking hook (`sched::SimBlocking`: the job runs
  on the world's own runtime after a seeded number of yields, never on a
  real thread) and `MemLocalIo` with a fault hook;
- independent named RNG streams (`rng::Streams`: workload, schedule,
  latency, faults, data, swarm) so adding draws to one stream does not
  shift the others;
- quiescence detection: after the body, the world waits until the runtime
  has no alive tasks (`num_alive_tasks`), bounded by `quiesce_limit` of
  virtual time; a world that never quiesces fails;
- a wall-clock watchdog (`wall_timeout`, 120 s) that reports a hang with
  the replay line instead of blocking the runner.

`Sim::op(ctx, cancel_at, fut)` runs one operation under poll
perturbation and cancels it (drops the future) once it has been polled
`cancel_at` times without finishing: cancellation by poll count.

### SimNet (`src/net.rs`)

In-memory duplex streams with seeded per-segment latency, a bounded
buffer, half-close and reset; `SimNet::bind`/`connect` (refused when
nothing listens); `FaultStream` wraps any `AsyncRead + AsyncWrite` with a
seeded `FaultPlan` (partial reads/writes, delays, reset, truncation/EOF,
stall, write blackhole); `Dialer`/`SimDialer` is the connect seam that
backends take in later phases.

### The libc interposer (`src/bin/dst/interpose.rs`)

The `dst` executable defines `clock_gettime`, `getrandom` and
`getentropy`. Each consults the calling thread's world context
(`fsfast_sim::interpose`): inside a world, `CLOCK_REALTIME` returns the
world's virtual wall time (epoch 2026-01-01 plus virtual elapsed plus the
skew), the monotonic clocks return virtual time, and random bytes come
from a per-world SplitMix64 stream; elsewhere (runner threads, the test
harness) the call falls through to libc via `dlsym(RTLD_NEXT)`. `build.rs`
exports the symbols dynamically so `dlsym(RTLD_DEFAULT, "getrandom")`
(std's `RandomState`, the getrandom crate) finds them; std's direct
`clock_gettime` calls bind at link time. The runner verifies the
interposer at world start and records whether it served the world
(`interposed` in the stats, counters in the trace's `End` events).

Limits: raw syscalls (aws-lc's `getrandom` path, the
`canary-raw-getrandom` world) and calls made inside other shared libraries
are not interposed. The vDSO is not involved: std goes through libc's
`clock_gettime` symbol, which is ours.

Library tests (`cargo test`) have no interposer; `interpose::available()`
is then false and the canary table uses its without-interposer column.

## The memory world (`src/worlds/memory.rs`)

fsfast-memory, wrapped in `SimFs` (engine-agnostic fault injection),
driven by 1-4 concurrent clients drawing from 28 operation kinds (info,
exists, ls, find, mkdir(s), rm, rm of several paths, rmdir, mv, cp,
cat_file with ranges, pipe_file, touch, open for read/write/append,
concurrent `read_at`s on one handle, handle writes, flush, close, abort,
put/get through `localio`, ...) over a small universe of paths
(`/{a,b,c}` to depth 3), followed by a snapshot of the whole tree.
Each seed draws a *swarm* configuration (clients, op count, weights,
perturbation, cancellation probability, fault probabilities, data sizes).

The history (invocation/response per op, cancellations, injected faults)
is checked for linearizability against `ModelFs` (`src/model.rs`), an
independent model written from fsspec's `memory.py` semantics (not a copy
of fsfast-memory): Wing and Gong search with Lowe's memoisation.
Cancelled operations may take effect or not; a fault injected before the
effect must surface as that error (per path for `rm_files`) and leave no
effect; a fault injected after the effect leaves the effect and replaces
the response.

Excluded from the comparison: modification times and version strings
(fsfast-memory reads `SystemTime::now` and a static generation counter,
known Phase 1 violations; the static generation counter is listed in `shared-state-sites.txt`), and
memory's own `put_file`/`get_file` (they use `std::fs` and a private
`spawn_blocking`); `SimFs` does not forward them, so core's default
implementations over the `localio` seam run instead.

## The net world (`src/worlds/net.rs`)

An echo server on SimNet with a per-chunk checksum computed through the
blocking seam, a check that connecting to a closed port is refused, and
1-4 clients over `SimDialer`, each stream wrapped in a seeded
`FaultStream`. Integrity: what comes back is a prefix of what was sent,
and all of it when the plan is not lossy. Liveness: reads time out after
an hour of virtual time.

## Determinism self-check

`check.rs` and `dst selfcheck`:

- double run: each seed twice, identical hash;
- position independence: the seed alone, after another seed in the same
  process, and while another world runs on a second thread;
- cross-process: `dst replay --hash-only` in a fresh process;
- override comparisons (interposer only): the same seed with clock or
  random interposition switched off. The memory world is exempt from the
  clock comparison until its `SystemTime::now` is moved behind the seam.

On a mismatch the run is repeated with text and the first divergent event
is printed.

### Canaries (section 4.7)

Each canary world contains one deliberate nondeterminism; `dst canaries`
exits non-zero unless every expectation holds.

| world | with interposer (`dst`) | without (lib tests) |
|---|---|---|
| canary-control | stable everywhere | stable |
| canary-hashmap | stable; random-override detects | double run detects |
| canary-spawn-blocking | double run detects | double run detects |
| canary-pid | stable in-process; cross-process detects | stable |
| canary-static-counter | double run and position detect | same |
| canary-raw-getrandom | double run detects (aws-lc limit, red by design) | same |
| canary-wall-clock | stable; clock-override detects | double run detects |
| canary-instant | stable; clock-override detects | double run detects |

## Adding a world

1. Write `src/worlds/<name>.rs` with
   `pub const WORLD: WorldSpec = WorldSpec { name, about, body }`, where
   `body(sim)` returns a boxed future. Draw everything from
   `sim.streams()` (fork a stream per client), spawn with
   `fsfast_core::task::spawn`, block with the blocking seam, sleep with
   `tokio::time`, and record what matters with `sim.trace()`.
2. Report problems with `sim.fail(..)`; check results against a model or
   an invariant at the end.
3. List it in `worlds::all()` and `worlds::ALL`.
4. Run `dst selfcheck --world <name>` and a few thousand seeds.

## Deviations from the plan

- Replay is by seed plus the limit flags; case files are written but
  there is no replay from a recorded operation list yet.
- `shrink` reduces the configuration (faults, cancellation, perturbation,
  clients, op count), not the operation sequence.
- The raw-syscall canary stands in for aws-lc (no TLS backend runs in a
  world yet).

## Speed

Debug build, 3 jobs on the 4-core dev machine: memory world roughly
80-500 seeds/s depending on the seed range (the linearizability search
dominates for seeds with many concurrent operations).
