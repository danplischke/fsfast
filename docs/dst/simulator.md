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

A plain `cargo build -p fsfast-sim` works too, but without `tokio_unstable`
the runtime's internal RNG (the one `tokio::select!` uses to pick a branch)
and task hooks are not seeded. The memory, net, hyper and TLS worlds happen
to stay deterministic without it; a world whose dependencies `select!`
does not: russh diverged on 67 of 300 seeds in the plain build and on none
with the flag (`docs/dst/spikes.md`, spike 1). CI, replays and every world
that runs russh must use the flag, spelled exactly as above
(`--cfg=tokio_unstable` fingerprints differently and rebuilds everything).

Seeds are decimal, `0x` hex, or any other string (hashed with FNV-1a), so
`--seed-base $GITHUB_SHA` explores fresh seeds per commit.

Limits, accepted by `run`, `replay` and `shrink`, and printed in every
replay line: `--max-ops N`, `--clients N`, `--no-faults`, `--no-perturb`,
`--no-cancel`, `--no-interpose-clock`, `--no-interpose-random`.
`--wall-timeout 300s` raises the real-time watchdog for one slow replay.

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
- liveness: the world body must finish within `virtual_limit` (24 h) of
  virtual time plus the stall time injected so far (fault class `hang`,
  summed even when stalls overlap). Stall injection stops once the injected
  total reaches `virtual_limit` (`Sim::grant_stall`), so the bound is at most
  48 h: a world that makes progress through many injected stalls passes, and
  a real hang (a wait nothing wakes, or progress only through stalls) still
  fails (G-5 in `phase1-status.md`);
- quiescence detection: after the body, the world waits until the runtime
  has no alive tasks (`num_alive_tasks`), bounded by `quiesce_limit` of
  virtual time; a world that never quiesces fails;
- a wall-clock watchdog (`wall_timeout`, 120 s) that reports a hang with
  the replay line instead of blocking the runner.

`Sim::op(ctx, cancel_at, fut)` runs one operation under poll
perturbation and cancels it (drops the future) at poll `cancel_at + 1`
when it has not finished by then: cancellation by poll count (`0` drops
it before its first poll).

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
of fsfast-memory): Wing and Gong search with Lowe's memoisation. Three
reductions keep it fast, each covered by a unit test in `history.rs`:
the memo key hashes the model up to renaming of version tokens (commuting
writes hand out different numbers in different orders), and drops
cancelled operations that can no longer be placed; a required read-only
operation that matches the model now is placed without branching when
that cannot tighten the order constraints; a cancelled operation that
would change nothing is not placed at that point. `DST_CHECK_NO_REDUCE=1`
turns the last two off; `DST_CHECK_BUDGET` (default 2 million steps)
bounds the search, and running out is reported as a failure.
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

## Phase 1 worlds: core, engine, testkit

Phase 1 (DST_PLAN section 8.1) adds three worlds, each with a `-strict`
twin. The candidate verdicts and seeds are in
`docs/dst/phase1-candidates.md`, and the bugs are in `docs/dst/findings.md`
(`F-p1-NNN`).

* **`core`** (`src/worlds/core.rs`) drives the default method bodies of
  `fsfast_core::FileSystem` (`cat_file`, `cat_ranges`, `pipe_file`,
  `makedirs`, `cp_file`/`copy_via_stream`, `mv_file`, `put_file`,
  `get_file`, `touch`, `find`, ...). It runs either through `DefaultsFs`,
  which forwards only the primitives so the defaults run, or directly on a
  memory backend. The substrate is an isolated `MemoryFileSystem` behind
  `SimFs` in Phase 1 mode, with handles wrapped in `SimReadHandle` and
  `SimWriteHandle` (`src/handles.rs`). These inject the common catalogue
  (errors before and after the effect, hangs, latency, short reads,
  unpinned handles, capability masks) and keep a registry of open handles
  and their closes. A swarm-drawn config picks the cancellation density, a
  second actor that mutates the same names, an append race, and virtual
  large objects (`src/vobj.rs`: content computed from offset, so GiB-sized
  files cost nothing). Names come from `src/names.rs`, including
  adversarial components (spaces, quotes, `*`, non-ASCII, very long names).
  Results are checked against the version log (`src/versions.rs`), which
  records every version a path had during an operation.
* **`engine`** (`src/worlds/engine.rs`) runs `FileReader` in every cache
  mode over `SimReadHandle`, with one shared `MemoryBudget` and background
  faults, and `PartUploader` over `SimPartSink`. At the end, a heal phase
  (`SimCtx::set_quiet(true)`: faults off, latency kept) checks that every
  reader recovers. A separate budget pool runs the `force_acquire`/`acquire`
  pressure scenario, and `panic_at` injects panics into spawned tasks
  during the faulty phase only (the heal phase turns it off with the other
  faults: the engine re-raises a spawned task's panic on its owner by design,
  which in the heal phase is the world body). At the end the world checks
  that the budget is back to full and that no read handle leaked.
* **`testkit`** (`src/worlds/testkit.rs`) runs the `fsfast-testkit`
  conformance suite (random `parallelism`, `run_id` = seed) over a memory
  backend. With no fault, the suite must pass. With one of 26 semantic
  faults (the `Broken` wrapper), at least one named check must fail.

**Known findings and strict worlds.** Each world has a `KNOWN` list of
finding tags. In the base world a tagged failure only bumps the
`finding:<tag>` counter, so the CI worlds stay green while the bug is open
and still test everything else. The `-strict` world fails on it, so
`dst run --world core-strict` finds a seed and `dst replay --world
core-strict --seed S` reproduces it. Fixing a finding means removing its
tag, after which the base world fails on a regression.

**Coverage.** `dst run --coverage` prints every `sometimes` counter
(totals and number of seeds), marks never-reached ones, and for `core`
lists the cancellation points of every default method against
`cover::DEFAULT_AWAIT_POINTS` (`hit / expected`, plus missed labels).
Without `--coverage`, only the counters are printed. The counters are part
of the run report, not of the trace hash.

**Cost oracle.** `SimCtx::cost()` counts the calls that reach the
substrate (per primitive), the bytes requested and returned, the peak of
reads in flight, and bytes per operation. The core world checks that a
fault-free `cat_file` or `get_file` reads exactly the bytes it returns
(`cost-exact-read`: no read amplification). For `get_file` the check is per
`read_at` (`Cost::per_op_reads`, `copy_read_cost`): the reads below the end
of the written file return exactly its length, and reads past it are allowed
only when the copy ended on an unpinned short chunk (F-p1-003): at most
`max_concurrency - 1` dropped in-flight chunks of at most `request_size`
each, plus the empty short chunk itself. `get_file` must also keep no
more in flight than the world's budget (F-p1-005). Each run's totals are
recorded in the trace.

## The tune world (autotuner phase A1a)

`src/worlds/tune.rs` (worlds `tune` and `tune-strict`) and `src/perf.rs`
(`PerfModel`). `Env::attempt` mirrors `HttpClient::attempt` against the real
`HostTuner`, `AimdLimiter`, `RateGate`, `LiveKnobs` and a `FileReader`, over
a request-level performance model (RTT, server time, a shared link with a
per-connection cap, a knee, a throttle token bucket, timeouts). Scenarios:
stationary, RTT step, bandwidth step down, throttle bursts, slow consumer,
1% timeouts, bad start, kill switch. Oracles: `[tune-bounds]`,
`[tune-throttle-epoch]`, `[tune-convergence]`, `[tune-regret]` (against a
plain limiter on the same seed), `[tune-rmax]`, `[tune-stability]`,
`[tune-slow-consumer]`, `[tune-off]`, `[tune-leak]`, `[tune-log]` (the
decision ring must hold every decision the oracles read) and the double-run
hash. The world is in the CI world loop (`.github/workflows/dst.yml`).

What it does not show (docs/autotune/a1a-status.md, "Final gate"):

- `PerfModel` is a request-level subset and is **not validated** against
  the netem or fault-proxy tiers, so convergence here says the controller
  logic runs, not that it is right on a real link.
- `[tune-convergence]` is one-sided: the model has no interior optimum, so
  a controller that always publishes the top of its range passes.
  `[tune-stability]` did not catch a planted +/-30% oscillation in the
  steady controller. Neither has a stored mutant.
- Most tuned seeds end without the tuner leaving STARTUP:
  `tune:startup-exit` was reached on 253 of 2000 seeds (239 of them ran
  with the tuner off) in the final-gate run. Loop 7 (`tune:readahead-set`)
  was reached on 45 of 2000 seeds and never in a 120 s budget run (66
  world-seeds), and `dst run` does not fail on a counter that stays at zero.
- Each run has one operation shape, so a mix of fast and slow operations
  (F-a1a-5) is not in the swarm.
- The world is single-threaded: `HostTuner`, `RateGate` and `LiveKnobs`
  have no loom or shuttle model yet (`shared-state-sites.txt` lists them as
  planned).
- `tune-convergence`, `tune-regret` and `tune-rmax` are demoted to
  `finding:<tag>` on the scenarios of F-a1a-1, -2 and -4; `tune-strict`
  fails on them.

## The HTTP client worlds (plan step 3.4g, group N)

`src/worlds/http.rs`, `src/worlds/http_timers.rs` and `src/simhttp.rs`. The
client is the shipped `HttpClient` with `FSFAST_HTTP_CLIENT=native`, built
through the `sim` feature of `fsfast-http-transport` (resolver, dialer and
environment builder methods); the servers are hyper over `SimNet`, the
client's connections are `FaultStream`s behind a wrapper that follows the
HTTP/1.1 and HTTP/2 framing of the octets.

- `http`: HTTP/1.1 and HTTP/2, redirects, a forwarding proxy, uploads of
  every body kind, cancellation, faults from the swarm stream. A success has
  its own octets; an error is `ConnectionFailed` or `Timeout` and only where
  the network lost something (or was both slow and fragmented, or a server
  refused a stream of a one-shot body before its `SETTINGS`); no connection
  is used after a failed read or write; no call outlives its timeouts; all
  permits, streams and tuner tickets return.
- `http-octets`: one fault at one octet of a pooled connection. The seed is
  `octet * 10 + fault * 2 + h2`, so `--seeds 7000` takes every place.
- `http-timers`: idle expiry, the `PING` probe and address fallback fire in
  virtual time at their times.

`tests/http_world.rs` runs a few hundred seeds of each. Its `http-timers`
run leaves the std clock real (`--no-interpose-clock`), so that a timer read
from it fails there.

Not covered: TLS, and so `CONNECT` tunnels; hyper's server side reads the std
clock. The servers never shrink the HTTP/2 window below 65,535: `h2` 0.4.20
sends no `WINDOW_UPDATE` when shrinking frees capacity, and an upload stalls
(22 of 3000 seeds; none with 0.4.21).

## Determinism self-check

`check.rs` and `dst selfcheck`:

- double run: each seed twice, identical hash;
- position independence: the seed alone, after another seed in the same
  process, and while another world runs on a second thread;
- cross-process: `dst replay --hash-only` in a fresh process;
- override comparisons (interposer only): the same seed with clock or
  random interposition switched off. Every world takes part; the memory
  store reads the wall clock through `fsfast_core::clock::wall_now` since
  Phase 1.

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
- The raw-syscall canary stands in for aws-lc in the `dst` binary; real
  aws-lc (via rustls and russh) runs only in the spike tests so far, and
  its raw `getrandom` syscalls make TLS ciphertext vary between runs as
  section 4.7 predicts (`docs/dst/spikes.md`).

## Speed

Measured for spike 3 (`docs/dst/spikes.md`, which has the full tables and
the proposed CI budgets), 30 s runs, `tokio_unstable`, on the shared 4-core
machine (load average 1-4.5), all seeds passing:

| World | debug, jobs 1 | debug, jobs 4 | release, jobs 1 | release, jobs 4 |
|---|---|---|---|---|
| memory | 128/s | 558/s | 535/s | 2,668/s |
| net | 220/s | 927/s | 1,662/s | 8,712/s |

`--check-determinism` halves the rate. Build of `dst` (`-j 2`): debug 14.9 s
cold, 4.4 s warm after an engine change; release (thin LTO,
`codegen-units = 1`) 34.1 s cold, 20.5 s warm. Worlds with real crypto
(the spike's russh world: 16 seeds/s per core in debug) are about 10x
slower than memory, and linking aws-lc raises the cold build to 1.5
minutes or more.

Earlier, over 140,000 memory seeds and 7,000 net seeds ran clean with the
final checker; no fsfast bug was found by this tool so far.

## Spikes and models in this crate

- `tests/spike_wire.rs`: hyper (h1, h2), tokio-rustls and russh worlds over
  `SimNet` with double-run and position checks (spike 1). Integration
  tests of this package link with the interposer's exported symbols
  (`build.rs`, `rustc-link-arg-tests`) so `src/bin/dst/interpose.rs` can be
  included with `#[path]` and interposes for real.
- `tests/spike_shuttle.rs`: shuttle-tokio probes and a shuttle model of
  the production `ElasticSemaphore` (spike 2). `build.rs` generates the
  model from `crates/fsfast-engine/src/elastic.rs` by rewriting its two
  imports (atomics to `shuttle::sync::atomic`, the semaphore to a
  tokio-semantics model semaphore) and fails the build with
  `compile_error!` if either rewrite no longer matches exactly once. It
  also generates a mutant (excess permits not returned) that the model
  must catch.
