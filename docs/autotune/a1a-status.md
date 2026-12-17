# Autotuner phase A1a: status

Phase A1a (PLAN §4.9, roadmap row "A1a: tuner framework") is split into six
strictly sequential packages. Packages 1 to 3 are pure code in
`crates/fsfast-engine/src/tune/` only; 4 is user-visible wiring with no loop
attached; 5 attaches the three loops (throttle governor, per-endpoint
limiter, readahead maximum) to live traffic; 6 is the DST world, oracles and
mutants.

## Controller change (2026-12-16, after the final gate)

The limit controller (loop 2) was replaced: it steered by the epoch's
median TTFB (Gradient2-style) and now steers by delivered throughput (a hill
climb that probes up and down and keeps a probe only if the rate says so;
PLAN §4.9 loop 2). Why: the gate's F-a1a-5 (a mix of fast and slow
operations cut the limit from 64 to 1, 6% to 12% of the defaults'
throughput) and F-a1a-7 (no regrowth without first-byte samples) were the
same flaw: latency is the wrong signal for these endpoints. Both are fixed
by construction and by new tests (`limit.rs`: `bimodal_ttfb_does_not_collapse_the_limit`,
`regrows_after_a_cut_without_any_ttfb_samples` (renamed 2026-12-17 to
`a_stationary_load_does_not_collapse_the_limit` and `regrows_after_a_cut`), `climbs_to_the_knee_and_holds`,
`an_overshoot_is_walked_back_toward_the_knee`, `a_chain_of_down_probes_cannot_lose_more_than_the_tolerance`
and others; they failed on the old controller).

Side changes: no more floor re-measurement by halving the limit (the floor
moves passively); probe moves are kept out of the stability detector; the
decision ring holds 1024; the stale mutants were regenerated; the DST
oracles exempt probe moves and bound them.

Measured after the change: engine, http-transport and sim tests pass; the
`tune` world over 400 seeds (`--seed-base a1a-newctl`) has 2 failing seeds
(both `[tune-regret]`, a `BadStart` run that stays 18% to 20% above the
defaults' cost, the F-a1a-1 shape) against 9 with the first version of the
new controller; 46 further seeds carry the known F-a1a-1 demotion. One more fix after the sweep: an interrupted probe (an app-limited epoch
ends it) now flips the probe direction; without it a bursty load kept
repeating the same upward probe and never tried a downward one
(`a_saturated_server_walks_the_limit_below_the_startup_peak`). The sweep
above was re-run with that fix: 2 failing of 400, the same two seeds. The
coverage seed `0x7e0000` (a `BadStart` run with a 100 ms RTT and knee 128:
STARTUP stops at 4 to 6, 1.20x the defaults' cost) fails `tune-regret` with
the final thresholds, so the three probe counters moved to seed `0x7e0035`;
that seed is the same F-a1a-1 class and stays an open weakness.

Not
re-run after the change: the 2000-seed sweep, `tune-strict`, the Python
suite, and real networks. Known weaknesses of the new controller: a plateau
is probed (the waits double up to 600 epochs) and noise can move the limit
by a probe step; small real gains (under about 2%) are not detected, so a
slowly rising plateau is climbed only by chance; probes dip the limit for
about six epochs.

### Follow-up (2026-12-17)

Changes, each with a test that failed first (`crates/fsfast-tune/src/limit.rs`
unless noted; the controller moved to the `fsfast-tune` crate the same day):

- The rate the controller steers by is completed useful units per wall
  second over the epoch (`EpochSummary.completed_units`, app-limited
  requests included), not the backlogged-only rate. The backlogged rate hid
  the gain of relieving the queue, which kept the `BadStart` seed
  `0x7e0000` stuck at a limit of 4 to 6 (1.20x the defaults' cost).
- STARTUP drains back to the last growing limit only if the flat epochs'
  mean is below 1.05x the last rate.
- The baseline is a running mean over up to 64 epochs with an EWMA of its
  relative variance; a probe's measure lasts `ceil(var / 0.025^2)` epochs
  (4 to 40) and the upward bar adds one standard error.
- Sequential early rejection: from the fourth measured epoch a probe whose
  gain is two standard errors below the bar reverts
  (`a_clearly_losing_probe_ends_before_its_full_measure`).
- No downward probe takes more than a third of the limit, so a limit of 2 is
  never probed down (`a_limit_of_two_is_never_probed_down`; seed
  `0xa3000645401bf9c0`, lumpy 1 MiB reads, lost 2 -> 1 for a 40-epoch measure).

Results: four 400-seed sweeps of the `tune` world (`--seed-base a1a-newctl`,
`startup-fix-fresh`, `rate-fix-fresh2`, `final-fresh3`), 0 failing in each
(1600 world-seeds); the F-a1a-1 demotion is counted on 44 to 48 seeds per
sweep, F-a1a-4 on 0 or 1. The two `[tune-regret]` seeds of the first sweep
above pass. Downward probes are rarer, so the coverage counters
`tune:probe-down` and `tune:probe-revert` moved to seed `0x7e0007`
(`tests/tune_world.rs`). The mutant `tune-limit-never-grows` was regenerated
against the new source; `scripts/dst/mutants.py verify`: 31 patches, 0
stale; `run --no-models` over the six `tune-*` mutants: 6 of 6 caught. Python suite: 946 passed, 51 skipped.

## Final gate (2026-12-16)

Independent re-run of every check on the tree at `ec5b502` (the fix round
for the adversarial review), plus closed-loop probes of the review's
issues. The gate changed documentation only. **Verdict: A1a is implemented
and safe to keep as an experimental opt-in (default off, kill switch
verified), but the exit criterion is not met as written.** Reasons, in order
of weight:

1. `scripts/dst/mutants.py verify` fails: **3 of the 6 tune mutants are
   stale** after the review fixes (`tune-governor-cuts-every-throttle`,
   `tune-limit-never-grows`, `tune-pin-ignored` no longer apply to
   `governor.rs`, `limit.rs`, `core.rs`). The "6 of 6 caught" line of the
   A1a-6 table below is from before those fixes.
2. Convergence and regret pass only through demotions (10.6% to 13% of
   2000 seeds carry a known finding; `tune-strict` fails 27 of 200), and
   the convergence and stability oracles have no proven power (review
   issues 22 and 23, not fixed).
3. Three defects found by the gate are open: F-a1a-5 (high), F-a1a-6
   (medium), F-a1a-7 (medium), next to the open F-a1a-1 (high), -2, -3, -4
   (`findings.md`).

### Exit criteria (PLAN §9.1, row A1a)

| Criterion | Verdict | Evidence (this gate) |
|---|---|---|
| Convergence oracle passes on the simulated worlds for the swarm seed budget | **passes as built, not met in substance** | `dst run --world tune --time-budget 120s --seed-base gate-a1a-final --jobs 2 --check-determinism`: 66 world-seeds, 0 failing. `dst run --world tune --seeds 2000 --seed-base gate-a1a-cov --coverage --jobs 3`: 0 failing in 1764 s; `tune:convergence-checked` on 313 seeds; `finding:tune-convergence-f-a1a-2` on 13. The oracle is one-sided (a controller that always publishes the top of its range passes; no mutant) |
| Stability oracle passes | **passes as built, power unproven** | Same runs, 0 `[tune-stability]`. A planted oscillation in the steady controller was not caught (review); `tune:startup-exit` on 253 of 2000 seeds only, so most seeds never reach the steady controller |
| Slow-consumer oracle passes | **passes; the stored mutant is not caught by the world** | Same runs, 0 `[tune-slow-consumer]`; `tune:app-limited-epoch` on 1228 seeds. `tune-app-limited-moves-limit` is caught by the engine tests only |
| Determinism oracles pass | **met** | `dst selfcheck --seeds 20`: 0 divergences (memory, net, core, engine, testkit, tune); the 120 s tune run double-runs every seed; `dst canaries`: 17 expectations, 0 wrong; `scripts/dst/lint.sh` rc 0 (100 sites, 0 new, 0 vanished); `lint.py --deny-all crates/fsfast-engine/src/tune`: 0 findings in 25 files |
| Property tests green | **met for `tune`, with two open items** | `cargo test -p fsfast-engine`: 490 passed, 0 failed, 1 ignored (twice); `--features sim`: 494 passed, 1 ignored; `PROPTEST_CASES=2000 cargo test -p fsfast-engine --lib tune::`: 300 passed, 1 ignored. The ignored test is a failing property kept as an open finding (SPRT false accepts, review issue 8). `budget::tests::concurrent_ops_never_deadlock_or_leak` has a known failing input (below; not A1a code) |
| With `autotune=False`, behaviour identical | **met** (with owner flag 1) | `[tune-off]`: 239 off runs in 2000 seeds (80 by environment, 74 explicit), 0 failing; `cargo test -p fsfast-cli` 73 passed (knob snapshot tests); Python: knob values of an unset and an `autotune=False` instance are equal; `tests/python` 945 passed. Explicit `False` and `FSFAST_AUTOTUNE=0` set the slow-start threshold to 0 by decision; an unset instance keeps 64 |

### Commands run by the gate

One build at a time on the shared machine; services up (s3, smb, sftp, gcs,
azure); environment as in CLAUDE.md plus `FSFAST_TEST_FSSPEC_PYTHON` and
`FSFAST_TEST_MOTO=1`.

| Command | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy -p fsfast-<c> --all-targets -- -D warnings` for engine, http-transport, models, sim, py, sftp, http, s3, gcs, azure, smb, cli; engine also with `--features sim,trace`; sim also under `--cfg tokio_unstable` | clean (14 runs) |
| `cargo test -p fsfast-engine` | 490 passed, 1 ignored (run twice) |
| `cargo test -p fsfast-engine --features sim` | 494 passed, 1 ignored |
| `cargo test -p fsfast-http-transport` | 96 passed |
| `cargo test -p fsfast-models` | 34 passed; with the `dst.yml` settings (loom exhaustive, 1,000 shuttle schedules, 20,000 per mutant, 4,096 proptest cases): 34 passed, every generated mutant caught |
| `cargo test -p fsfast-sim` | 70 passed, 5 ignored |
| `cargo test -p fsfast-sim --release --test tune_world -- --ignored` (tokio_unstable) | 1 passed (200-seed coverage, 507 s) |
| `cargo test -p fsfast-py` / `-sftp` / `-http` / `-s3` / `-gcs` / `-azure` / `-smb` / `-cli` | 59 (1 ignored) / 94 / 50 / 125 (1 ignored) / 97 / 99 / 90 / 73 passed, 0 failed |
| `cargo test -p fsfast-engine --locked --lib "sm::"` | 30 passed |
| `dst run --world W --time-budget 120s --seed-base gate-a1a-final --jobs 2 --check-determinism` | 0 failing in every world: tune 66 world-seeds, memory 69,060, net 190,399, core 126,923, engine 133,961, testkit 20,635 |
| `dst run --world tune --seeds 2000 --seed-base gate-a1a-cov --coverage --jobs 3` | 0 failing. Findings counted: `tune-regret-f-a1a-1` 212 seeds, `tune-regret-f-a1a-2` 22, `tune-convergence-f-a1a-2` 13, `tune-regret-f-a1a-4` 12, `tune-rmax-f-a1a-1` 1, `tune-rmax-f-a1a-2` 1. Counters (seeds): `throttle-cut` 334, `probe-rtt` 765, `control-round` 1021, `regret-revert` 118, `startup-exit` 253, `readahead-set` 45, `app-limited-epoch` 1228, `convergence-checked` 313, `off-run` 239 |
| `dst run --world tune-strict --seeds 200 --seed-base gate-a1a-cov --jobs 3` | 27 failing: 24 `[tune-regret]`, 3 `[tune-regret-startup]`, 2 `[tune-convergence]` |
| `scripts/dst/lint.sh` | rc 0 |
| `python3 scripts/dst/mutants.py verify` | **rc 1: 31 patches, 3 stale** (see above) |
| `maturin develop --release`, then `pytest tests/python` | 945 passed, 51 skipped (the `sim`-feature tier and one non-root test) |
| `pytest bench` | 74 passed |

Not run: `scripts/dst/mutants.py run` (about 13 minutes per tune mutant;
three cannot be applied until they are refreshed).

One environment failure on the way: the disk ran out during
`cargo test -p fsfast-azure` (`No space left on device` with 6 GB shown
free). The gate deleted `target/debug` (20 GB, a build cache) and re-ran the
four affected runs (azure, smb, cli, engine with `sim`), all green.

### Review issues: verdicts

"Verified" means the gate ran it; "by reading" means code only.

| # | Issue (severity) | Verdict |
|---|---|---|
| 1 | Sparse completions stop the tuner (high) | **partly resolved.** The carry is kept across the gap branch; the two new tests pass; probe: a cut to 2 or 8 with 300 to 640 ms bodies regrows by itself (1.00 of fixed 64). Remainder: F-a1a-7 (cut to 1 or 2 with longer bodies ends only through the regret guard after 10 to 12 minutes, tuner then off). The backstop is not built |
| 2 | TTFB dispersion collapses loop 2 (high) | **noise: resolved** (probe: log-normal sigma 0.15, 0.3, 0.5, 8 seeds each: 0.994 to 0.996 of fixed 64, no freeze; the test covers 0.5 to 1.0). **Mix of fast and slow operations: not resolved**, F-a1a-5: 6% to 12% of the throughput for two minutes, then a permanent revert |
| 3 | Regret guard cannot judge a collapsed limit (high) | **partly resolved.** `sub_epoch_cap` works (verified: reverts at 681 s and 732 s for a limit of 1 with 0.3 s and 1 s bodies; before, never). Three rounds five minutes apart is the floor of the reaction time. The governor is still outside the guard; F-a1a-3 is open |
| 4 | One `Retry-After` stops the host (medium) | **resolved** (3 reports within 2 s, hold capped at 2 s; engine, host and transport tests). A specification change: needs the owner's sign-off |
| 5 | Governor cut does nothing at low rates (medium) | **resolved** (test at 2, 8 and 30 requests/s) |
| 6 | Regret guard reverts a healthy, noisy tuner (medium) | **resolved, at a price the owner must accept.** The rule `fail if lr > deadband + 3 x abs(ln(tuned2 / tuned1))` cuts false reverts (1% to 5% in 24 h at sub-epoch sigma 0.05 to 0.10; 89% to 100% with the old rule) but also slows true reverts. Gate simulation, 400 runs per cell, median time to revert at one round per 5 minutes: 10% worse at sigma 0.05: 11 h (old rule 15 min), 82% reverted within 24 h; 25% worse at sigma 0.10: 2.8 h (old 15 min); 10% worse at sigma 0.10: 27 h, 45% within 24 h; 50% worse at sigma 0.10: 35 min. Deviation from PLAN's "3 fails in a row at the deadband" |
| 7 | Oscillation detector misses the sawtooth, fires on workload variance (medium) | **partly resolved.** Both new unit tests pass. In the gate's mixed-operation probes the detector still freezes (2 freezes in 75 s on the stationary mix; 3 freezes and the permanent fallback on a mix that shifts every 60 s, all 3 seeds, and on 2 of 3 seeds at 600 s) |
| 8 | SPRT false accepts at 3x to 12x alpha (low) | **open.** Kept as an `#[ignore]`d failing test; no A1a knob uses the SPRT |
| 9 | Probe budget and R_max not enforced (low) | **open** (verified: `ProbeLedger::spend` has no caller). Vacuous in A1a: no loop issues probe requests |
| 10 | Two estimator and spec-reading points (low) | **not assessed** (accepted by the fix round on reading, untouched; the gate had no detail to test) |
| 11 | No ceiling or bounds violation in adversarial runs (info) | **holds for the limit** (`[tune-bounds]`: 0 in 2000 seeds). **Refuted for `readahead_max`**: F-a1a-6 |
| 12 | Kill switch and compatibility (info) | **confirmed** (see the exit table) |
| 13 | Tuner's 64 MiB readahead default can lower a large-block reader (medium) | **resolved** (`apply_live` never goes below the reader's own default; `fsfast-py` passes the backend's request size), **but the fix opened F-a1a-6** |
| 14 | A `readahead_max` range is one instance-wide value (low) | **open, and worse in one direction**: by reading, a range still becomes one value computed from the backend request size; F-a1a-6 shows a range with a low upper bound is not applied at all once the tuner runs. The shrink of a large-block reader could not be shown from Python (`block_size` does not change the reader's default there) |
| 15 | `autotune="profile"` with a bound changes readers (low) | **resolved** (verified: readahead 40 MiB, loops `[]`) |
| 16 | Bounds for knobs without a loop are ignored (low) | **documented, not changed**: accepted and ignored (`_core.pyi`, CHANGELOG). "Needs the owner" item 3 below is corrected accordingly |
| 17 | `stats()["tuner"]` misreports (low) | **resolved** (verified: memory with `autotune=True` reports `loops: []`; the top-level `endpoint_concurrency` follows a user range). Left: that entry says `source: "default"` for a value clamped by the user range, and `readahead_max` reports a range value the readers do not use (F-a1a-6) |
| 18 | An unparseable `FSFAST_AUTOTUNE` or `FSFAST_TUNE_OBJECTIVE` fails every constructor (low) | **open** (verified: `MemoryFileSystem()` raises `ValueError` with either variable set to `banana`) |
| 19 | Off client sharing a registry with an online client (low, latent) | **open**, for A2b (by reading: `host_with` returns the shared limiter, whose growth the tuner owns) |
| 20 | Python results were against an older build (low) | **closed by this gate**: `maturin develop --release` first, then the suites |
| 21 | Disk below 5 GB; unset keeps slow start at 64 (info) | Disk: see above (19 GB free at the end). Slow start: owner flag 1, unchanged |
| 22 | Convergence oracle is one-sided (high) | **open** (by reading: only `worse_than(best static)`; `PerfModel` has no interior optimum; no "always hi" mutant) |
| 23 | `[tune-stability]` has no power over the steady controller (high) | **open** (not re-run; nothing in the tree addresses it) |
| 24 | Most tuned seeds never leave STARTUP (medium) | **made visible, not fixed**: `tune:startup-exit` on 253 of 2000 seeds (8 in the 120 s budget run of 66 world-seeds) |
| 25 | Loop 7 not exercised by the swarm budget (medium) | **open**: `tune:readahead-set` never in the 120 s budget run (66 world-seeds) and on 45 of 2000 seeds; `dst run` exits 0 with a counter at zero |
| 26 | Exit criterion met only through demotions (medium) | **open** (numbers above) |
| 27 | No loom or shuttle model for `HostTuner`, `RateGate`, `LiveKnobs` (medium) | **open**; the site list no longer claims the tune world models them (`planned: shuttle model`) |
| 28 | Oracles read a 256-entry ring (low) | **resolved**: `[tune-log]` fails a run whose decisions outnumber the ring (0 in 2000 seeds) |
| 29 | Slow-consumer mutant not caught by the world; documents disagreed (low) | **documents agree now**; the world still has no mutant behind `[tune-slow-consumer]` |
| 30 | Determinism (info) | **confirmed** |

### Defects found by the gate

Details and numbers are in `findings.md` ("A1a findings of the final gate").

- **F-a1a-5 (high)**: a stationary mix of fast and slow operations collapses
  the limit to 1 within 7 s; the regret guard reverts at about 135 s.
- **F-a1a-6 (medium)**: a `readahead_max` range with an upper bound below
  the reader's default is ignored by readers once the tuner has run, and
  `stats()` still reports the range value. Shown end to end from Python.
- **F-a1a-7 (medium)**: the remainder of issue 1.
- **Stale mutants (test infrastructure)**: the three patches above need
  their hunks refreshed against the current `governor.rs` (the dedup `if`
  moved below the new `Retry-After` cluster code), `limit.rs` (`queueing`
  now multiplies by `scatter`; `on_epoch` became `on_epoch_inner`) and
  `core.rs`, and then a `mutants.py run --no-models tune-`.
- **Not A1a, engine budget**: `budget::tests::concurrent_ops_never_deadlock_or_leak`
  fails deterministically for `cap = 158`, `ops = [AcquireAbort{bytes 1,
  hold 5, after 5}, AcquireAbort{bytes 158, hold 0, after 5}, Sleep(5),
  Resize(1)]` at `assert!(!b.is_overcommitted())` (reproduced by the gate
  with a direct call of `run_budget_ops`, 200 of 200). `budget.rs` is
  unchanged since before A1a; random runs rarely draw the case (it passed in
  all three engine runs of the gate and in a run with `PROPTEST_CASES=20000`). It needs its
  own fix or a ruling on the assertion.
- Observation, no regression against the defaults: on a slow endpoint (200 ms
  base latency, capacity 16) loop 2 runs to its ceiling (256 in the probe)
  because a request issued during the 200 ms floor re-measurement does not
  complete inside it. In production the ceiling is the limiter's own
  maximum, which a plain limiter also reaches.

### Deviations from PLAN that need the owner's sign-off

1. Regret guard: a round fails only beyond deadband plus three times the
   disagreement of the two tuned sub-epochs (issue 6; numbers above).
2. `Retry-After`: a host-wide hold needs three reports within 2 s and lasts
   at most 2 s (issue 4).
3. Regret sub-epochs stretch with the request duration, up to 60 s (issue 3).
4. Loop 2 compares smoothed medians, widens its slacks by the measured
   scatter and lets the reference creep up 0.1% per epoch (issue 2); the
   slacks 1.1 and 1.5 are still uncalibrated.
5. The earlier ones stand: D-4, D-8, D-10, the three-state kill switch
   (flag 1), closed probe directions (A1a-2, deviation 1), the governor
   lifting its rate limit at 2 x K.

### Deferred

Backstop that hands growth back after N seconds without a decision; TTFB
per operation kind; governor inside the regret guard; a re-armable revert;
doubling regrowth after a loss cut (F-a1a-1); reference refresh after an RTT
step (F-a1a-2); control rounds for workloads below the default limit
(F-a1a-3); interior optimum in `PerfModel`, "always hi" and oscillation
mutants, a loop 7 scenario, an operation-mix scenario; shuttle models for
`HostTuner`, `RateGate`, `LiveKnobs`; `PerfModel` validation against netem;
SPRT sigma estimate; probe ledger wiring; environment parsing only for
backends that run a tuner; shared-registry semantics (A2b).

### Open decisions

Flags 1 to 9 of "Needs the owner" below are unchanged. New: the four
sign-offs above; whether A1a may be declared done with F-a1a-1 and F-a1a-5
open (both high) or stays "experimental, exit criterion not met" until loop
2 handles loss cuts and operation mixes; whether the ignored SPRT test may
stay ignored.

## Binding design decisions (lead)

- D-1 Time: pure controllers take `Micros(u64)` since tuner creation. Only the live shell (package 5) reads `fsfast_core::clock::monotonic_now()`. No `Instant` in pure code.
- D-2 Randomness: `TuneRng` (SplitMix64) seeded from `autotune_seed`, else one `fsfast_core::entropy::u64()` draw at tuner creation. The seed is reported in `stats()`.
- D-3 No background tasks (ADR D8): epochs advance inline on request issue and completion.
- D-4 Controller state lives per `HostKey`, next to the limiter in the registry's hot entry, not per `EndpointEntry`. The transport only knows the URL host, and limiter sharing is A2b. This deviates from ADR-0004 §4, which puts the governor on the entry; it is recorded in the status doc.
- D-5 Calibration (decision 10): deadband ln(1.05); pair sigma floor 0.040 (0.056 for writes); SPRT alpha 0.001, beta 0.10, 5 to 32 pairs, about 9 pairs for a true 5% gain. Alpha is that low so "noise below the deadband causes zero changes" can be asserted on fixed seeds.
- D-6 Efficiency unit: useful units = sum over requests of max(payload bytes, 4 KiB), so metadata and small-file traffic have a defined cost per unit.
- D-7 With the tuner attached, the limiter's own additive increase and fixed slow start are off (`set_external_growth`, threshold 0). STARTUP and Gradient2 own growth. The AIMD multiplicative decrease on throttle or timeout stays.
- D-8 Loop 7 is formula-driven (2 × r1 × min TTFB), not probed. Readahead fetches are speculative, hence app-limited by the A0b rule, so the transport-level paired test cannot judge them. A window below `request_size` also shrinks chunks (`sm/readahead.rs::chunk_size`) and would break R_max. So the lower bound is today's default (8 × request_size within [1, 128] MiB), or max(1 MiB, request_size) under `"cost"`. In practice A1a only raises readahead on long fat links.
- D-9 Regret control rounds start every 5 min or 1,000 requests, but never take more than about 2% of wall time (at least 50 round lengths apart). They are skipped while tuned equals defaults.
- D-10 Option semantics in A1a:
  - `True` and `"online"` both run the online loops (no store exists yet).
  - `"profile"` is accepted and moves nothing.
  - `autotune_profile` and `autotune_equal_parts` return `ErrorKind::Unsupported`, naming A3 and A1b.
  - `FSFAST_AUTOTUNE=0` overrides an explicit option; other env values apply only when the option is absent.
- D-11 Prices: the provider table is implemented and unit-tested, but the transport uses zero prices unless the objective dict supplies them. No A1a knob changes requests per byte, so no backend crate needs touching.
- D-12 The non-HTTP backends (smb, sftp, local, memory) get the `autotune*` keys validated and stripped in `fsfast-py` with the same engine parser. No loop runs for them in A1a.

## Needs the owner

1. Kill switch versus the unset default. I implement three states: unset keeps today's behaviour including slow start at 64; explicit `autotune=False` or `FSFAST_AUTOTUNE=0` sets the threshold to 0. The other reading (default off means kill switch) would remove the measured ×1.9 to ×2.5 HTTP small-file gain for every default user without sweep support (decision 12). It is one function (`AutotuneOptions::slow_start_threshold`) to flip.
2. Loop 7 as written in PLAN cannot be validated by the paired test and would usually lower readahead from 64 MiB to a few MiB. D-8 is the safe subset; a reader-level efficiency signal is needed (A1b, level 2).
3. Decision 9 is still open, so `coalesce_gap`, `max_coalesced`, `readahead_max`, `http2_connections` and `hedge_after` are not added. `autotune_bounds` (lo equal to hi) pins only `endpoint_concurrency` and `readahead_max` in A1a; entries for other knobs are accepted and ignored until their loops exist (final gate, issue 16).
4. The roadmap prerequisite "Simulation performance model" has not landed. Package 6 builds only a request-level subset, not validated against netem.
5. D-4 (per-host controller state) and the env precedence in D-10.
6. The built-in price estimates need a review before A1b wires them.
7. Calibration beta (D-5). With beta = 0.10 a true 5% gain (the deadband itself) is missed by about 3% of runs (2000 seeds: 1939 Better, 55 NotBetter, 6 Inconclusive; seed 36 of 0..64), so the spec'd "seeds 0..64, all Better" form of `sprt_accepts_a_real_5_percent_gain_within_32_pairs` cannot hold and the test was reworded (misses are clean `NotBetter`, at most 10%). Option (a): keep beta 0.10 and the reworded test. Option (b): beta 0.05 passes the test exactly as specified (2000 seeds: 1959/32/9, median 10 pairs, zero misses on 0..64; `sprt_with_beta_005_accepts_a_5_percent_gain_on_every_seed` pins it), at the price of more Inconclusive at a 3% gain (338 to 433 of 2000); flat noise gives 0 Better either way. Needs a decision.
8. The p99 TTFB term (`latency_weight`) is divided by the epoch's useful units, so its weight depends on how much the epoch moved, and with the 64-sample reservoir "p99" is the maximum. Not exercised by loops 1, 2 and 7; the unit of w_l (for example per request) must be fixed before a latency objective is used.
9. `KnobBounds::resolve` swaps reversed explicit bounds; the option parser (package 4) must reject lo > hi as an error.

## A1a-1: pure numeric foundations

### What landed

All in `crates/fsfast-engine/src/tune/`, pure (no I/O, clock, ambient RNG,
statics or hash-order iteration), registered in `tune/mod.rs`:

- `observe.rs`: `Micros`, `Signal`, `Observation` (`app_limited()` with the
  `RequestRecord::app_limited` rule, `useful_units()` = max(payload,
  `WORK_FLOOR` 4096) when ok else 0, `from_record`).
- `rng.rs`: `TuneRng` (SplitMix64: `next_u64`, `unit`, `below`, `jitter`,
  `fork`). Checked against the published seed-0 vector.
- `bounds.rs`: `hard_caps`, `KnobBounds` (`clamp`, `is_pinned`, `contains`,
  `resolve`). `pins.rs` gained `Knob::from_name` and its test.
- `objective.rs`: `Preset`, `Objective`, `PriceTable` (zero by default;
  S3/GCS/Azure estimates, S3 PUT = 12.5 × GET), `EpochCost` (+ `merge`),
  `log_ratio`, `PROBE_BUDGET`, `RequestBound`, `ProbeLedger`.
- `estimate.rs`: `WindowedMax`, `WindowedMin`, `RateRing`, `EpochAcc` /
  `EpochSummary`, `Estimators` / `EstimatorSnapshot`.
- `compare.rs`: `Calibration` (`DEFAULT`, `WRITES`), `Sprt`, `Verdict`,
  `aba_pair`, `mann_whitney`, `normal_cdf`.

### Decisions and deviations

- `Objective::cost` divides the whole epoch cost (time, priced requests,
  egress and `w_l * p99`) by the useful units, so epochs of different size
  compare; with zero prices it is exactly `backlogged_secs / useful_units`.
- `RequestBound::r_max` rounds in parts per million so that 1000 requests at
  3% slack give exactly 1050 (floating point would give 1051).
- `ProbeLedger::spend` returns whether the spend was granted. The 2% cap is
  enforced over the trailing ten minutes at the moment of each grant; a later
  window can hold the same probes with fewer requests once old minutes slide
  out, and that does not revoke anything (the property test checks the cap at
  each grant).
- `EpochAcc::close(end)` takes the epoch end (the spec wrote `close()`).
  Backlogged seconds are the union of the `[issued_at, at]` intervals of
  non-app-limited requests, clipped to the epoch (bounded at 256 intervals by
  merging the closest neighbours); `backlogged_fraction` is that over the wall
  time. The TTFB reservoir keeps the newest 64 samples (deterministic ring,
  no RNG).
- BtlBw: app-limited observations are not credited to the rate ring and do not
  advance its clock (the clock is the time of the newest backlogged
  observation), so they cannot change the estimate either way. A bucket feeds
  BtlBw only if closed and flagged backlogged, within the last ten buckets.
  RTprop takes every successful bodyless-request TTFB (a min filter cannot be
  hurt by app-limited samples).
- Sprt: the log likelihood ratio is recomputed from the sums with the current
  sigma = max(floor, sample sd), verdicts are sticky once reached.
- **The spec'd test `sprt_accepts_a_real_5_percent_gain_within_32_pairs`
  ("seeds 0..64, all Better") cannot hold with beta = 0.10**: a gain of
  exactly the deadband is where the test may miss with probability beta.
  Measured over 512 seeds: 4.3% misses at 5% (22/512; seed 36 of 0..64 is
  one), 0.6% at 6%, none at 7% or 8%; median 10, 8, 7, 6 pairs; false accepts
  on flat noise 7 in 20 000. Kept the calibration; the 5% test asserts every
  seed ends in `Better` or a clean `NotBetter`, at most 10% misses and median
  at most 12 pairs, and a new test `sprt_accepts_a_7_percent_gain_on_every_seed`
  holds the strict form (all 64 seeds `Better`, median at most 12).
- Tests were written together with the code and run once red-to-green on the
  failures found by the first run (four test-side mistakes and the
  statistical point above); no test was weakened apart from the one above.

- Review fixes (second pass), all test-first:
  - `EpochAcc` cost components (`useful_units`, `useful_bytes`, `fetched_bytes`, `cost.requests`) count backlogged requests only, matching the backlogged-time numerator; `EpochSummary::by_class` and `completed` still count every request. Test: `app_limited_requests_never_change_epoch_cost` (proptest).
  - `RateRing` credits a transfer over its whole body interval (unclipped, in a `BTreeMap`), flags every bucket the body covers, and BtlBw reads buckets only up to `btlbw_clock - longest recent body` (a 10 s windowed max of body length), so long transfers no longer under-report. Test: `btlbw_is_independent_of_transfer_length_relative_to_the_ring` (16 staggered streams, body 2x/16x/32x the bucket, within 10%). The longest body is read at the BtlBw clock, never at `now`, so app-limited samples still cannot move BtlBw.
  - r1 is a cache: the newest valid sample is kept past the window; `r1_age` added; `r1_confident` implies `r1.is_some()`. Test: `r1_survives_ten_seconds_without_low_concurrency_samples`.
  - r1 samples need an in-flight count of 1 to 2 (or the probe-RTT phase) and a known TTFB. Test: `r1_needs_known_concurrency_and_a_ttfb`.
  - `Sprt::push` ignores non-finite pairs; `Objective::lambda`/`cost` give 0 / `None` for a value of time that is not positive finite and `cost` is `None` for a non-finite total. Tests: `sprt_ignores_non_finite_pairs`, `invalid_value_of_time_or_non_finite_totals_give_no_cost`.
  - Error rates use `ERROR_ALPHA` = 0.01 (one failure is 1%, not 10%) and are split into `throttle_rate` and `other_error_rate` besides the all-failures `error_rate`. Test: `throttles_and_other_failures_are_tracked_apart`.
  - `ProbeLedger::can_spend` checks every ten-minute window containing the grant, so an old burst cannot fund probes in idle minutes; the proptest now checks all windows at each grant and at the end. Test: `probe_ledger_burst_cannot_fund_probes_in_idle_minutes`.
  - Nits: RTprop is timestamped at `issued_at + ttfb`; `useful_bytes` doc corrected; `RequestBound` cites safety rule 4; `for_protocol` no longer lists `s3n`/`adl`.

### Commands run

See the report of the package; all of: `cargo fmt -p fsfast-engine --check`,
`cargo test -p fsfast-engine --lib tune::` (also with `PROPTEST_CASES=2000`),
`cargo test -p fsfast-engine`, clippy with and without `--features sim,trace`,
`python3 scripts/dst/lint.py --deny-all crates/fsfast-engine/src/tune`,
`scripts/dst/lint.sh`.

## A1a-2: pure controllers

Files: `tune/{decision,probe,governor,limit,ra}.rs`, `tune/synth.rs`
(`cfg(test)`), `tune/mod.rs`. No other crate or file touched.

- `Reason` (20 variants, `as_str`, `ALL`); package 3 adds the log here.
- `ProbeCycle`: STARTUP (first epoch with a rate doubles, 3 flat epochs
  leave), 8-epoch cruise from the seeded offset (0 = UP, 1 = DOWN), A/B/A
  pairs into a per-direction `Sprt`. The probe's first A is the observation
  arriving at the probe phase (idle epochs already run at the committed
  value), so a probe epoch costs three calls. Extra accessors: `committed()`,
  `in_startup()`, `phase_offset()`, `reopen()`, `force()`, `set_bounds()`.
- `Governor`: botocore-style CUBIC. `rate_at` = max(cut rate, min(cubic,
  2 x measured)); `snapshot().rate` is the rate right after the last cut.
- `LimitCtl`: rules in the specified order. `limit_f` keeps its fraction
  only while `round(limit_f) == limit_now`, otherwise restarts from
  `limit_now`. See review fixes below for the ProbeRtt rules.
- `ReadaheadCtl::{target, on_size_epoch}` and `ra_bounds(default,
  request_size, preset, explicit, resolved)`.

### Deviations and judgement calls

1. **A closed direction is not re-probed.** The spec says a direction's SPRT
   "persists across cycles until a verdict, and is reset when the value
   changes". Read as "a fresh test starts after every verdict", the required
   `noise_below_deadband_causes_zero_changes` (64 seeds x 2,000 cycles) fails
   by statistics: with alpha 0.001 a flat surface yields a false UP `Keep` on
   seed 0 (checked by removing the closure: 1 Keep on seed 0). So
   `NotBetter`/`Inconclusive` close the direction until the value changes
   (`set_value` reopens both) or the shell calls `reopen()` on a regime
   change. Package 3 must call `reopen()` when the workload or regime
   changes, or the knob cannot follow a drifting optimum. A DOWN `Better`
   starts a fresh test for the second win; a later failure resets the streak.
2. A probe that raises the error rate more than 2x (against
   `max(baseline, 0.01)`) is reverted at once and pauses that direction for
   a bounded number of cycles (not a permanent closure); a memory-pressure
   revert pauses UP probes for exactly 8 UP phases.
3. STARTUP under memory pressure (> 10% failed acquisitions) undoes the last
   doubling and pauses raising for 8 cycles.
4. Superseded by review fix R3/R4 below (later-cut w_max and jitter on the
   time axis).
5. `RaDecision::Set` carries `reason` (always `Formula`) rather than a unit.

### Tests (all in-crate)

171 `tune::` tests pass, also with `PROPTEST_CASES=2000`. Tests were written
together with the code, not strictly red-first; failures from the first run
were test-side (startup doubling the start value in the helper, a threshold
of my own that was too tight, loop lengths) and are fixed in the tests
without weakening any specified property. The `converges_on_unimodal_surfaces`
proptest starts anywhere in the bounds (curvature 2, sigma 0.04, 400 cycles)
and needs the final value within one ladder step of the optimum.


### Review fixes (second pass)

Each item was reproduced by a failing test (or a compile error for the new
API) before the fix.

- R1 `LimitCtl` ProbeRtt re-entry: `last_probe_end`; no new ProbeRtt within
  `rtprop_max_age` of the last one, and none without a `min_rtt`. Test
  `probe_rtt_runs_at_most_once_per_max_age_even_if_the_age_stays_stale`,
  `stale_age_without_a_min_rtt_never_probes`. Deviation: the earlier "stale
  age halves even without a min_rtt" rule is gone.
- R2 Closed directions (deviation 1) are NOT changed: reopening on a timer
  would force weakening the required `noise_below_deadband_causes_zero_changes`
  (alpha 0.001 gives false Keeps on a flat surface), which the package brief
  forbids; it needs an owner decision. Added
  `a_moved_optimum_is_followed_after_reopen` (8 seeds, 1000 -> 8000 with
  `reopen()`), so package 3's reopen trigger now has a tested contract.
  Open question for the owner: bounded growing closure with automatic
  reopen and a restated noise oracle, or a specified `reopen()` trigger.
- R3 Governor later cut: `w_max = max(min(curve, measured), min_rate)` when
  `measured > 0` (test `later_cut_lands_below_the_measured_rate`). Spec
  change: "w_max = current rate" became min(current, measured).
- R4 Governor jitter moves to the time axis (`k0` and `stretch`), so
  `rate_at(cut time) == Cut.to` for every seed (test
  `rate_right_after_a_cut_is_the_reported_rate_for_every_seed`);
  `recovery_secs()` is still K0 x (1 + jitter).
- R5 STARTUP: a zero delivery rate is flat in both `ProbeCycle` and
  `LimitCtl`; `ProbeCycle` STARTUP doublings now need the token (without it
  the epoch is a no-op, STARTUP waits). `LimitCtl` STARTUP is not
  token-gated: the limit controller is not a size knob; the scheduler (pkg 3)
  owns that. Tests `startup_zero_delivery_rate_is_not_growth` (both),
  `startup_doubling_needs_the_token`.
- R6 Error revert compares against `max(baseline, 0.01)` and pauses the
  direction for 9 cycle-ends instead of closing it (tests
  `a_single_error_below_the_floor_does_not_revert`,
  `error_revert_pauses_the_direction_for_a_bounded_number_of_cycles`).
- R7 ProbeRtt exit: if `limit_now` is below the halved value or the epoch was
  throttled, continue from `limit_now` (`Hold(ProbeRttEnd)`); no `Set` when the
  restore equals `limit_now`; a ProbeRtt that began in STARTUP resumes
  STARTUP. Tests `probe_rtt_end_*`, `probe_rtt_during_startup_returns_to_startup`.
- R8 `ReadaheadCtl::on_size_epoch` sets the target when `cur` is outside the
  bounds, whatever the hysteresis (test
  `a_current_value_outside_the_bounds_is_pulled_in`).
- R9 `ra_bounds` takes `explicit: bool` instead of guessing from `lo` (test
  `explicit_range_with_a_one_mib_floor_is_kept`).
- R10 No sqrt growth in a throttled steady epoch (test
  `no_growth_in_an_epoch_with_a_throttle`).
- R11 `GovernorCfg::max_hold` (20 s) clamps Retry-After (test
  `retry_after_hold_is_capped`).
- R12 `min_rtt_age` contract written on `LimitEpoch`: time since the floor was
  last set or matched (BBR RTprop stamp). The estimator's windowed age cannot
  exceed its 10 s window, so it cannot drive rule 4. New `FloorClock` carries
  the contract; combined test
  `floor_remeasurement_happens_after_ten_seconds_of_inflated_rtt` (Estimators +
  FloorClock + LimitCtl). Package 5 must use `FloorClock` (or equivalent).
- R13 Nits: memory pause is exactly 8 UP phases (`MEM_PAUSE_CYCLES = 9`, test
  `memory_pause_skips_exactly_eight_up_phases`); `ProbeCycle::set_bounds`;
  clamped candidates are quantum-aligned (test
  `candidates_are_quantum_aligned_even_when_clamped`); `tune/mod.rs` header
  refreshed.

## A1a-3: scheduler, stability, regret guard, decision log, `TunerCore`

Files: `tune/{sched,stability,regret,core}.rs` (new), `tune/{decision,pins,synth,mod}.rs`
(edited), this document. `Knob::RequestRate` ("request_rate", milli-requests per
second, 0 = unlimited) is the 22nd knob; no other crate's test counted
`Knob::ALL` (`fsfast-cli` `knob_values`/`knob_report` pass unchanged, `cargo check
--workspace --all-targets` is clean).

### What landed

- `sched.rs`: `time_epoch_len`, `SizeEpoch` (2 s and 32 backlogged samples),
  `ProbeTokens` (seeded start, round-robin, `None` while blocked), `seeded_phase`.
- `stability.rs`: `Oscillation` (8 epochs; 4 reversals of moves beyond the
  deadband, or CoV of a full window above 0.30; firing clears the window;
  `Freeze.value` = lowest median cost, ties to the smaller value, median value
  if no cost is finite), `FreezeLedger` (60 s hold, 3 in 10 min = permanent
  `Fallback`).
- `regret.rs`: `RegretGuard` (`due`, `start`, `sub_epoch_done`, `on_sub_epoch`
  -> `RegretStep`, `round_finished`), `Config`, `RoundVerdict`.
- `decision.rs`: `Decision`, `DecisionLog` (ring of 256 plus a running FNV-1a
  hash over every decision ever pushed), `Fnv`, `Reason::is_warn` (Freeze,
  Fallback, RegretRevert are WARN).
- `core.rs`: `TunerConfig`, `KnobSpec`, `TunerCore` (`on_issue`, `observe`,
  `snapshot`, `decisions`, `trace_hash`), `Actions`, `Counters`,
  `TunerSnapshot`. `with_probed_knobs` and `replace_limit_ctl` are `cfg(test)`.
- `synth.rs`: `SynthEndpoint` and `Driver`, a closed-loop virtual-time
  endpoint (capacity with processor-sharing latency, server rate cap,
  throttle above an in-flight count, think time, client count), seeded.

### Deviations and judgement calls

1. **STARTUP epochs are not fed to the oscillation detector.** Found red: the
   CoV rule froze the first ramp-up (4, 8, 16, 32, 64 differ in cost by
   construction; freeze at 0.8 s in `no_oscillation_after_convergence`).
2. `RegretGuard::due` takes a third argument, `tuned_equals_defaults`, rather
   than keeping that as hidden state; `round_finished(now)` is a separate call
   because `on_sub_epoch(cost)` has no clock. A third failed round returns
   `Revert` instead of a `Verdict(Fail)` followed by `Revert`.
3. First regret round: due at a seeded point in [0, 5 min) (`first_due`),
   afterwards 5 min after the previous round ended; the 1,000-request path
   needs 50 x the last round length since the last round ended (vacuous before
   the first).
4. `tuned_equals_defaults` ignores pinned knobs; with every knob pinned a round
   is never due, and no action ever touches a pinned knob (fallback, revert and
   control skip them).
5. Time-epoch bookkeeping: a gap longer than one epoch without traffic is
   closed as one empty epoch (no catch-up loop). `Governor` rate recovery:
   each epoch re-publishes the CUBIC rate when it moved more than 2%, and
   lifts the limit (`set_rate(Some(None))`, reason `Recovery`) once 2 x K
   seconds have passed since the last cut. Only cuts and the lift are logged.
6. `limit_now` handling: the core mirrors the limit the shell reports as the
   tuned value except while ProbeRtt halves it or a control sub-epoch runs.
   The first call emits `external_growth(true)` and `set_limit(start)` if the
   shell is elsewhere.
7. `no_oscillation_after_convergence` excludes `Control`, `ProbeRtt` and
   `ProbeRttEnd` moves: the floor re-measurement halves the limit every 10 s
   by design, and control rounds swap in the defaults.
8. `regret_guard_reverts_a_planted_bad_start` plants a stuck limit controller
   (`replace_limit_ctl`, hard ceiling 2) because the real controller leaves
   STARTUP at 2 within a second on the synthetic endpoint and then equals the
   default.
9. Kept the readahead spec's bounds as given (no `ra_bounds` call inside the
   core; package 5's shell resolves them). `probes` counts size epochs in which
   some probed knob held the token (always 0 in production).
10. Not strictly red-first for every module: the tests and code of `sched`,
    `stability`, `regret` and `decision` were written together and passed on the
    first run apart from the failures listed here (the freeze-value test input
    used a sequence that does not reach 4 reversals; the token test reused a core
    that had probed knobs; the startup CoV freeze above).

### Known limitations (for package 5 and the owner)

- Regret sub-epochs are short (4 time epochs, at least 8 x min RTT) and their
  cost is noisy: about 2.5% per sub-epoch against the 5% deadband, so a healthy
  round fails now and then (about 1 in 8 on the synthetic endpoint). Three fails
  in a row are needed and a pass resets the streak. The latency bias that
  used to dominate is fixed (review R-B below).
- `requests <= r_max` holds by construction in A1a (no knob changes request
  counts, `probe_requests` is 0); the proptest pins the accounting, not a
  behavioural bound.
- Decision logging and snapshots use `est.snapshot()` (cheap); `observe` is
  O(1) apart from the 512-entry issue ring scan on a throttle.

### Review fixes (A1a-3 review round)

Every item was checked; all were right unless stated. Each fix has a test that
failed first (stability tests were written together with the code; they were
then mutation-checked, see the end of this section).

- **R-A (high) Oscillation froze knobs that never moved.** Real: a stationary
  synthetic endpoint reached the permanent fallback after 3 freezes. Fixes:
  the epoch after a configuration switch (STARTUP doubling, ProbeRttEnd, a
  control round, Unfreeze) is not fed to the controller or the detector
  (`settle`, 1 or 2 epochs); an epoch needs 8 backlogged samples to enter the
  detector; the CoV rule ignores a single outlier epoch (it must still exceed
  0.30 after dropping the epoch farthest from the median); a firing over a
  constant value is not counted (`Oscillation::last_fire_was_constant`).
  Tests: `a_stationary_endpoint_never_freezes_or_falls_back` (30 virtual
  minutes, 50 ms to 1 s RTT, 3 seeds), `one_outlier_epoch_does_not_fire_the_cov_rule`,
  `a_firing_over_a_constant_value_is_marked`. Note: a real level shift (a 4x
  latency step) still freezes once; that is genuine non-stationarity.
- **R-B (high) Regret sub-epoch cost was biased by latency.** Real (0.14 to 0.18
  log-ratio at equal throughput). The sub-epoch clock now starts at the first
  completion of a request that was issued inside it and waited for a permit; that
  request only starts the clock (`SubAcc::fold`). Tests:
  `equal_throughput_at_twice_the_latency_passes_the_regret_guard`,
  `a_tuned_value_that_is_truly_worse_still_fails_at_half_the_latency`,
  `a_start_above_capacity_through_the_real_controller_is_not_reverted` (all
  failed first), and `control_samples_are_attributed_by_issue_time` now checks
  the exact count. The equal-throughput test allows at most 1 failed round in 4
  (noise), not zero.
- **R-C (high) Loop 2 ran to the ceiling.** Real, and three defects, two of them
  in A1a-2 code: (1) `core.rs` passed the epoch TTFB median in seconds where
  `LimitEpoch::ttfb_short` is microseconds (no effect on the ratio, but any
  absolute comparison was off by 10^6); (2) STARTUP kept its last doubling; it
  now drains back to the last limit whose rate had grown over its predecessor's
  (`startup_returns_to_the_last_limit_that_grew`; only a confirmed growth
  counts, so a first epoch never drains); (3) the steady controller grew while
  TTFB sat above what the endpoint does unqueued. `LimitCtl` keeps a reference
  (the lowest EWMA of the epoch medians, re-measured from the raw medians while
  ProbeRtt halves the limit) and grows only while the median is within
  `growth_slack` (1.1) of it, and shrinks with gradient
  `shrink_slack (1.5) x ref / short` (`steady_does_not_grow_when_ttfb_is_inflated_over_the_reference`).
  The reference is a median compared with medians, so a heavy tail does not read
  as queueing. `FloorClock::rebase` + core: the floor is reset to the minimum
  TTFB of requests issued while the limit was halved, even when it is higher
  than the old floor, also when those complete after the re-measurement ended
  (`the_floor_follows_a_lasting_rtt_rise`). Result:
  `limit_settles_near_capacity_when_the_ceiling_is_far_away` (hi 256, capacity 32,
  3 seeds: limit 28..40, median TTFB <= 1.5x floor). **Deviation:** the
  reviewer asked for about 1.25x; with the ceiling at 64 STARTUP ends at the
  ceiling and the controller settles at about 1.5x (47 of 32), because the
  existing test `ttfb_inflation_above_tolerance_shrinks_the_limit` pins "inflation
  below 1.5x does not shrink". `limit_converges_on_synth_endpoint` asserts 24..=50.
  A tighter `shrink_slack` needs that test changed; owner decision. The new
  slacks (1.1, 1.5) are uncalibrated against real latency distributions.
- **R-D (medium) Governor first cut.** Real (cut to 70 of 1,000 rps). The rate is
  now measured over the last time epoch (min 100 ms), over the span of the traffic
  when younger or after an idle gap, floored at a quarter window. Test
  `the_first_cut_is_about_07_of_the_measured_rate`.
- **R-E (medium) external growth.** Real. `external_growth(true)` is emitted only
  for an unpinned limit (and `false` only if it was emitted); in Frozen and at the
  end of a control round a limit below the value last set is treated as a loss cut
  and continued from. Tests `a_pinned_limit_never_takes_over_growth`,
  `a_loss_cut_during_a_freeze_is_not_undone`,
  `a_loss_cut_during_a_control_round_is_not_undone`; `pinned_knobs_never_move`
  asserts no `external_growth`.
- **R-F (medium) Weak tests.** Real; each mutation now fails a test:
  issue-time filter removed (`control_samples_are_attributed_by_issue_time`, exact
  count, stops after the first round), loops 2/7 running in fallback
  (`loops_two_and_seven_stay_stopped_even_with_something_to_do`, with a live twin to
  prove the stimulus acts, and a confident-r1 observation), token not blocked
  (`no_token_is_held_during_a_control_round`, `..._while_frozen_or_after_a_fallback`),
  `due(.., false)` (`no_control_round_runs_when_tuned_equals_defaults`).
  `requests_never_exceed_r_max` stays a pin on the accounting (requests ==
  driver issues, `probe_requests == 0`, r_max formula): in A1a no knob changes
  request counts, so a behavioural bound cannot exist yet.
- **R-G (low) Red-first.** Accepted as stated: the guard is now also exercised
  through the real controller (`a_start_above_capacity_...`) besides the planted
  stuck controller. Modules not written red-first (sched, stability, regret,
  decision) were mutation-checked for the new stability code only (one-outlier
  rule: `cov_above(&rest)` forced to true fails
  `one_outlier_epoch_does_not_fire_the_cov_rule`); they need mutation checks in the
  next review.
- **R-H (low) Logging.** Accepted, option 2 of the report's alternatives: the
  core no longer emits tracing events. The package-5 shell logs from the
  `Decision` records (target `fsfast::tune`, WARN via `Decision::is_warn`,
  rate-limited INFO for accepted changes, with the endpoint key).
- **R-I (low) Decision records.** Real. A control verdict that failed has its own
  `Reason::ControlFail` (from == to); `Reason::Control` records are moves.
  `from` is the limit the shell actually had (control into the defaults; a Freeze
  in the same epoch as a controller move). Test
  `control_verdicts_and_moves_have_distinct_reasons_and_consistent_froms` (the
  per-knob chain `from == previous to`). **Open owner decision:** the governor
  still lifts the rate limit (`Some(None)`) at 2 x K after a cut (deviation 5);
  the review asked to keep it only if accepted. Unchanged.
- **R-J (nit).** `last_limit_now` removed; the `TunerSnapshot` and synth module
  docs fixed. `TunerConfig::request_size` is kept (it is in the package
  interface) and documented as unread until A1b.

### Tests

After the review round: 236 `tune::` tests (also with `PROPTEST_CASES=2000`,
82 s), 391 engine lib tests; the 216 listed below are the original count.

216 `tune::` tests (also with `PROPTEST_CASES=2000`, 90 s); 371 engine lib
tests. New: sched 6, stability 8, regret 10, decision 2 (+1 reason test),
pins 1, core 20 (7 proptests driven by `Driver`). Exit commands run: `cargo fmt
--check`, `cargo test -p fsfast-engine --lib tune::` (also 2000 cases), `cargo test
-p fsfast-engine`, clippy with and without `--features sim,trace`,
`dst/lint.py --deny-all` (0 findings), `scripts/dst/lint.sh` (rc 0),
`cargo test -p fsfast-cli --test knob_values --test knob_report`, `cargo check
--workspace --all-targets -j 2`.

## A1a-4: wiring without loops

No tuner exists after this package: `autotune=True` moves no knob. What it
adds is the options, the kill switch and the reporting.

### What landed

- `tune/options.rs`: `Mode`, `AutotuneOptions` (`take`, `slow_start_threshold`,
  `mode_str`, `objective_name`, `KEYS`), `AutotuneEnv` (`from_process` is the
  one environment read, with a DST waiver). Env rules as specified (D-10):
  `FSFAST_AUTOTUNE=0|false|off` kills and overrides an explicit option;
  `1|true|on|online|profile` apply only when the option is absent; anything
  else is `InvalidInput` naming the variable. `FSFAST_TUNE_OBJECTIVE` applies
  only without `autotune_objective`. `autotune_profile` and
  `autotune_equal_parts` are `Unsupported` (A3, A1b).
- `tune/hints.rs`: `LiveKnobs` (`readahead_max`, `generation`);
  `TuneContext` gains `live` and `autotune_env`.
- `tune/registry.rs`: `HostSnapshot` gains `in_slow_start`,
  `slow_start_threshold`, `tuner` (always `None`). `HostSnapshot` and
  `RegistrySnapshot` lose `Eq` (`TunerSnapshot` holds floats).
- Reader: `ReaderConfig::live`; `FileReader` snapshots the live readahead
  maximum at the start of each `read`/`read_into` (only in readahead mode and
  only while `max_readahead` is `None`); `RaWindow::set_max_window` shrinks a
  larger window, clamps the minimum and restores the wanted minimum when the
  maximum grows again. With `live` `None` or unset behaviour is unchanged
  (proptest `no_live_knobs_is_byte_identical`).
- HTTP transport: `HttpConfig::autotune`, `apply_fsfast_options_with_env`;
  `HttpClientBuilder::build` takes the slow start threshold from
  `AutotuneOptions::slow_start_threshold`.
- fsfast-py: `Backend::build` now takes a `&TuneContext`; HTTP-family
  backends build with `from_options_in` and the instance's context; local,
  memory, smb, sftp and sim strip the eight `autotune*` keys after
  `make_filesystem` validated them (D-12). After a fork the backend is rebuilt
  with a fresh context (fresh registry) that keeps the instance's
  `LiveKnobs`. `open_read` sets `ReaderConfig::live`.
- `stats()["tuner"]`: `mode` (`off`, `on`, `online`, `profile`), `kill_switch`,
  `objective` (`None` unless chosen, a preset name or `"custom"`),
  `value_of_time`, `egress_billed`, `slack`, `seed` (`None`), `bounds`,
  `loops` (`[]`), `endpoints` (`{}`), a `readahead_max` knob, and
  `in_slow_start` / `slow_start_threshold` per endpoint.

### Deviations and judgement calls

1. **`AutotuneOptions::objective_set`** (extra field): the spec says
   `objective` stays `None` when unset, which needs to know whether the user
   chose it. Any of `autotune_objective`, `autotune_value_of_time`,
   `autotune_egress_billed` or `FSFAST_TUNE_OBJECTIVE` sets it.
2. **A value-of-time override or a dict makes the objective reported
   `"custom"`** (`AutotuneOptions::custom`). A V override keeps
   `objective.preset` (loop 7 keys on it); only a dict clears it.
   `autotune_egress_billed` alone keeps the preset name.
3. **Knob `lo`/`hi` while the tuner is off.** With `mode == off`, no kill switch
   and no explicit bounds, `endpoint_concurrency` keeps the fixed bounds the
   backend reported before (`lo`/`hi` equal to the value, or 1..value for a
   ceiling), so a default instance's report is unchanged. With autotune on, the
   kill switch or `autotune_bounds`, `KnobBounds::resolve` gives them.
4. **`readahead_max` reports the truth.** `value` is the live value or today's
   default (8 x request size within [1, 128] MiB). With autotune on (not off,
   not killed), a `readahead_max` bound is applied at construction: the
   default clamped into `[lo, hi]` is published through `LiveKnobs` (a user
   choice, not a tuner move), and `lo == hi` reports `user-pinned`. With mode
   off or the kill switch the bound is not applied and nothing is reported
   pinned. Bounds on other knobs are echoed in `bounds` but not enforced (and
   not used for `lo`/`hi`) until a tuner exists (A1a-5), so no reported value
   lies outside its range. `LiveKnobs::set_readahead_max` clamps to
   `READAHEAD_HARD_MAX` (128 MiB).
5. `HostSnapshot`/`RegistrySnapshot` no longer derive `Eq`.
6. `Backend::build` signature changed in fsfast-py (internal).

### Owner flag 1 stays as implemented

Unset keeps slow start at 64; `autotune=False` and `FSFAST_AUTOTUNE=0` set it
to 0. `AutotuneOptions::slow_start_threshold` is the one function to flip.

### Tests

engine `tune::options` (18), `tune::hints::live_knobs_unset_then_set_bumps_generation`,
`tune::registry::snapshot_reports_slow_start_and_no_tuner`, reader
`live_readahead_max_is_read_per_operation`, `explicit_max_readahead_pins_against_live`,
`no_live_knobs_is_byte_identical` (proptest), `sm::readahead::set_max_window_shrinks_current_window`;
http-transport `config` (5) and `tests/client.rs::kill_switch_grows_additively_from_start`;
Python `tests/python/test_a1a_autotune_options.py`.
Tests were written together with the code, not red-first, for this package.

### Review fixes (A1a-4 review round)

- `TuneContext::autotune_env` is honoured: `HttpClientBuilder::build` calls
  `AutotuneOptions::apply_env` with it (the options keep their option-only
  state in `src`, so the environment is resolved again, not stacked).
  `AutotuneEnv::from_process` panics inside a simulated world (feature `sim`).
- `autotune_bounds` accepts only knobs the tuner can bound (not
  `request_rate`, `open_part_size`, `cache_strategy`), needs `lo >= 1`, and
  its error lists the valid knob names (`streams_per_read`, not the option
  name `max_concurrency`; PLAN's example uses the option name and needs
  correcting, or an alias table in A1a-5).
- `stats()["tuner"]["bounds"]` values are lists.
- `autotune` also accepts the strings `"true"`, `"on"`, `"1"`, `"false"`,
  `"off"`, `"0"` and the ints 0 and 1 (convenience for environment-style
  values).

## A1a-5: the three loops on live traffic

Online mode (`autotune=True` or `"online"`) now attaches a tuner to every
HTTP-family host (s3, gcs, azure, http). With the mode off (unset or the kill
switch) no tuner object exists: `HostHandle::tuner` is `None` and
`attempt()` only tests it.

### What was built

- **Limiter API.** `Window::set_limit(target, min, max, on_grow, on_shrink)`
  (one CAS loop; the callbacks get the permit delta where the CAS succeeded;
  the success counter restarts; the decrease epoch is not bumped) and
  `AimdLimiter::set_limit`, `set_external_growth`, `external_growth` and
  `handles`. While external growth is on, `on_success` skips `count_success`
  (no additive increase, no slow start); decreases are untouched.
  `sm/window.rs` is still self-contained for fsfast-models.
- **`tune::gate::RateGate`.** GCRA pacing by next-free time: `set_rate`,
  `hold_until`, `acquire`. With no rate and no hold `acquire` is one relaxed
  load. Otherwise waiters form a FIFO and slots are recomputed from the
  queue (head: `max(now, hold, last release + interval)`, position `p`: `p`
  intervals later); a new rate, a hold or a waiter leaving wakes the waiters
  (`tokio::sync::Notify`) to recompute, so a raised or lifted rate reaches the
  ones already queued, nobody overtakes, and a cancelled waiter gives its
  place to those behind it (review round 2, issue 3).
- **`tune::host::HostTuner`.** `TunerInit` (options, live knobs, limiter,
  limit source, request size, plus `native_slow_start` and `host`, see
  deviations), `admit`, `issue -> Ticket`, `complete`, `snapshot`,
  `decisions`, `trace_hash`, `seed`. One `parking_lot::Mutex` around the
  `TunerCore`, never held across an await. Logs on target `fsfast::tune`:
  INFO for a moved knob (at most one per knob per 10 s), DEBUG otherwise,
  WARN for freeze, fallback and regret revert.
- **Registry.** `Hot` carries `tuner`; `EndpointRegistry::host_with(key, cfg,
  Some(&init))`; `HostHandle::tuner`; `HostSnapshot::tuner` and
  `HostSnapshot::decisions` (the ring, up to 256). Eviction drops the tuner
  with the limiter; the cold store keeps `AimdLearned` only. An idle host
  with a tuner is still evictable: the "unshared" test counts the tuner's own
  limiter clone (`AimdLimiter::handles() <= 1 + tuner`).
- **Transport.** `HttpClient::host_tuner(url)`. `build()` sets the limiter's
  slow start to 0 in online mode. In `attempt()`: `admit()` before the
  permit, `issue()` after it, then a `TuneGuard` that completes the ticket:
  on a send error, on an error status, at the head for writes and bodyless
  responses, and for reads with a body from `Response::finish` or the end of a
  `BodyStream` (bytes actually read, `Signal::MidBody`/`Timeout`/`Throttle` on
  failure). A body dropped after the head completes as `ok = true`,
  `Signal::None` with the bytes actually read (the client gave up, the
  endpoint did not fail); a request cancelled before the head completes as
  `ok = false` without bytes. No ticket leaks. Error statuses that mean the
  server answered and refused (NotFound, PermissionDenied, AlreadyExists,
  IsADirectory, NotADirectory, DirectoryNotEmpty, InvalidInput, Unsupported,
  PreconditionFailed) complete as `ok = true`, `Signal::None`: 404 probes are
  neither congestion nor failures for the tuner (`stats()` still counts them
  as failed requests, unchanged). The retry layer's total-deadline error never reaches the
  tuner (it is raised outside `attempt()`).
- **Reporting.** `stats()["tuner"]["endpoints"][host_key]` (state, seed,
  estimators, governor, counters, knobs incl. `request_rate`), `loops`,
  `seed`, summed `decisions` / `probe_requests`; top-level
  `endpoint_concurrency` / `readahead_max` become `online` (with the live
  value) once a decision moved them and no user pin or ceiling holds them.
  `RustFileSystem.tuner_decisions()` and `fsfast.tuning.decisions(fs)`.
- **Models.** Shuttle scenario `aimd_set_limit_keeps_permits_in_step` and the
  mutant `aimd_set_limit_lost_update` (plain store instead of the CAS), caught
  at schedule 1 to 9 in two runs.

### Tests

engine `sm::window` (3) and `aimd` (the four limiter-level tests
`set_limit_while_permits_held_uses_debt`,
`external_growth_stops_additive_increase_and_slow_start`,
`external_growth_keeps_throttle_decrease`, `set_limit_does_not_bump_the_epoch`
plus the proptest `permits_equal_limit_after_any_sequence_of_set_increase_decrease`,
which now also asserts that a success never raises the limit while external
growth is on; removing the `external_growth` check in `on_success` fails
three of them), `tune::gate` (8), `tune::host` (15, incl.
`same_seed_same_trace_hash`, `pinned_limit_returns_to_the_pin_after_a_throttle`,
`returning_to_the_readahead_default_leaves_live_unset`,
`hosts_share_the_instance_readahead_by_maximum` and
`last_changes_outlive_the_decision_ring`), `tune::registry` (4);
fsfast-models (2); http-transport `tests/autotune.rs` (18);
Python `tests/python/test_a1a_autotune_loops.py` (5).

Process note: the limiter API, the gate, the host tuner and the transport hook
were first written together with their tests and run afterwards, not red-first;
the review-round-2 fixes below were done red-first.
`tests/autotune.rs::ttfb_inflation_lowers_the_limit` was changed once after a
red run, because the first version of the server was wrong (heads too slow for
the 100 ms epoch to see 8 samples; see below), not the tuner.

### Existing tests changed (by design)

`tests/client.rs::kill_switch_grows_additively_from_start` and
`context_environment_decides_the_kill_switch`, and
`test_a1a_autotune_options.py::test_kill_switch_reported_and_slow_start_zero`,
asserted that `autotune=True` / `FSFAST_AUTOTUNE=on` leaves slow start at 64
("no tuner attached"). From A1a-5 an online client attaches a tuner and the
limiter's slow start is 0 (D-7). The assertions now say that; the unset and
kill-switch assertions are unchanged.

### Deviations and judgement calls

1. `TunerInit` has two extra fields: `native_slow_start` (the threshold the
   limiter would have without a tuner; the limiter itself runs with 0, so the
   limit default the regret guard compares against needs it) and `host` (for
   logs).
2. A **pinned** limit (`autotune_bounds` with `lo == hi`) is applied at
   creation (`set_limit(pin)`) and keeps external growth on, so the limiter
   never grows past it. A throttle still cuts it (the limiter's
   multiplicative decrease); the shell then puts it back: once the limit has
   stayed at the cut value for 2 s of tuner time (a further cut restarts the
   wait) the next `issue`/`complete` calls `set_limit(pin)`
   (`PIN_RESTORE`). The core itself does not emit a limit action for a
   pinned knob.
3. `limit_source`: the transport reads `HttpConfig::limit_per_host_explicit`
   (new field, set when the `limit_per_host` option is parsed) and passes
   `UserCeiling`/`UserPinned` per `concurrency_pins`, else `Default`.
   `HostTuner::snapshot` keeps a ceiling labelled `user-ceiling` while the
   tuner moves inside it. **Limit:** S3 sets `max_connections_per_host`
   itself (not through that option), so its endpoint entry still says
   `online`/`default`; the ceiling holds either way (`AimdLimiter::set_limit`
   clamps to `max_limit`). Setting the flag in the S3 option parser is a
   one-line change in a backend crate, not done here.
4. Expected client errors complete as successful requests for the tuner (see
   Transport above), a change from the package text (`Signal::Error`), made
   in review round 2 so 404 probes do not feed `error_rate` or the probe
   revert. `Signal::Error` remains for 5xx and other failures.
5. A body read that times out or is throttled completes as `Signal::Timeout`
   / `Signal::Throttle` (the same kinds the permit reports to AIMD), other
   body failures as `Signal::MidBody`.
6. `into_stream` hands the ticket to the `BodyStream`: it completes at the end
   of the stream (bytes streamed), at an error, or at drop (partial bytes,
   `ok`). The permit is still released when `into_stream` is called.
7. `fallback_restores_default_limit_and_native_growth` drives the shell with
   the `Actions` the core emits on a fallback (hand-built) rather than forcing
   a fallback through traffic; the core's own tests cover when it emits them.
8. Readahead default: `8 x request_size` within [1, 128] MiB, with the request
   size from `LiveKnobs::request_size()` (new: `set_request_size`), else
   `IoHints::default()` (8 MiB, 64 MiB readahead). **Backends should call
   `tune_context().live.set_request_size(..)`** with their effective request
   size (fsfast-http: 5 MiB gives 40 MiB); until they do, loop 7's lower
   bound is the 64 MiB assumption. Independently, a value equal to the
   default is never published: the tuner withdraws it, so fallback, revert and
   startup leave `live.readahead_max()` unset and each reader uses its own
   default.
9. `LiveKnobs` keeps one readahead value per host tuner (and the instance's
   own); the effective value is the largest tuner value, else the instance's.
   A tuner withdraws its value when it reaches the default and on drop
   (eviction).
10. `HostSnapshot` carries the decision ring (up to 256) and, new,
    `last_changes` (latest moving decision per knob, for the life of the
    tuner). The registry takes the tuner snapshots after releasing its lock.
    The `online` label and `last_change` in `stats()` read `last_changes`, not
    the ring; `loops` is reported from the mode (not empty before first use).
11. `Window::set_limit` takes `FnOnce` callbacks (the spec said `FnMut`); each
    runs at most once.
12. A registry shared between an online and a kill-switch client: the
    kill-switch client's `HostHandle` has `tuner: None`, so its requests never
    reach the tuner. An online tuner attached to a limiter an off client
    created leaves that limiter's slow start threshold as it was; it is moot
    while the tuner owns growth.

### Not done / left for later

- Non-HTTP backends run no loop (D-12).
- No sharing of limiters across instances, no `after_fork` wiring (A2b).
- STARTUP raised the limit to the maximum in the scripted TTFB test before
  the gradient lowered it; the controller needs 8 TTFB samples per 100 ms
  epoch, so a server whose heads take much longer than ~100 ms at the limit
  gives it no signal (it then holds the limit, `NoSamples`). This is the
  package-2 controller's design, noted here because it shows up on slow
  endpoints.

## A1a-6: the DST `tune` world, `PerfModel`, oracles and mutants

A senior review of the first version of this package found ten issues; the
second round (below) fixed the ones that were right, test-first, and changed
six engine files (listed). The `tune` world's convergence and regret oracles
are now FATAL on every seed except three named, narrow findings.

### What was built

- `crates/fsfast-sim/src/perf.rs`: `PerfModel` and `PerfParams` (RTT, server
  time, link rate, per-connection cap, knee, throttle rate and probability,
  retry-after, timeout probability, lognormal noise on the SERVER-TIME term
  only). TTFB is `rtt + server_time x max(1, in_service / knee) x noise`;
  transfers share the link exactly (processor sharing under a progress clock)
  subject to the per-connection cap; the throttle is a token bucket. 7 unit
  tests.
- `crates/fsfast-sim/src/worlds/tune.rs`: worlds `tune` and `tune-strict`
  (in `worlds::all()` and the world loop of `.github/workflows/dst.yml`, cap
  280 s per world). `Env::attempt` mirrors `HttpClient::attempt` against the
  real `HostTuner` (built from a `TuneContext` with its own registry and
  `autotune_env`), `AimdLimiter`, `RateGate`, `LiveKnobs` and a `FileReader`.
  Every request holds a `TicketGuard` (completes the ticket as a cancel on
  drop, like the transport's `TuneGuard`).
  Scenarios: stationary, RTT step, bandwidth step down, throttle bursts, slow
  consumer, 1% timeouts, bad start (start limit 2, 1100 s; half of them
  `planted`), kill switch (option, `AUTOTUNE=0` environment through
  `apply_env`, or unset). The swarm also draws a `limit_per_host` ceiling,
  a pin or a range (both through the real `autotune_bounds` parser), a
  sequential reader, a seeded or entropy-seeded tuner and the duration (30
  to 120 s).
- Oracles: `[tune-bounds]` (also checks the knob bounds equal the option),
  `[tune-throttle-epoch]`, `[tune-convergence]` (best static limit),
  `[tune-regret]` (vs a DEFAULTS run of the same seed on a plain limiter),
  `[tune-rmax]` (the counter equality and an independent per-unit request
  bound against the defaults run), `[tune-stability]`,
  `[tune-slow-consumer]`, `[tune-off]`, `[tune-leak]`, the double-run hash
  check and the position-independence test. Cost oracles compare seconds per
  useful unit over the last 40% of the run, with a granularity allowance of
  two of the window's largest completions (a window of a few 256 KiB reader
  requests moves by a whole request with one completion's timing: 55 against
  63 at an identical limit read as 1.19x).
- `known_tag`: the only demotions. `tune-convergence-f-a1a-2` and
  `tune-regret-f-a1a-2` for the RTT-step scenario, `tune-regret-f-a1a-1` for
  throttle-bursts and timeouts-1pct. They count as `finding:<tag>` in `tune`
  and fail in `tune-strict`. Everywhere else both oracles fail `tune`.
- Mutants (`crates/fsfast-sim/mutants/`): `tune-governor-cuts-every-throttle`
  (`dst tune 150 [tune-throttle-epoch]`), `tune-app-limited-moves-limit`
  (`test fsfast-engine --lib app_limited`; the world does not see it: see the patch header), `tune-bounds-ignored` (hi clamp,
  `dst tune 150 [tune-bounds]`), `tune-pin-ignored` (`test-sim ...
  pinned_limit_stays_on_the_pin`), `tune-entropy-bypass` (double run),
  `tune-limit-never-grows` (`dst tune 150 [tune-regret]`). The `dst` check
  builds a debug binary in a copy, so thousands of seeds are not feasible
  there; the N values are the smallest that caught each mutant.
- Tests: 7 `perf` unit tests; `tests/tune_world.rs`: fixed seeds per
  scenario, double run, position independence, kill switch,
  `pinned_limit_stays_on_the_pin`, `ranged_limit_stays_in_the_range`,
  `coverage_counters_reached_on_preselected_seeds` (default run, 7 seeds,
  EVERY counter incl. `tune:regret-revert`, no exemption) and
  `coverage_counters_nonzero_over_200_seeds` (`#[ignore]`: `cargo test -p
  fsfast-sim --release --test tune_world -- --ignored`).

### Engine changes in this round (`crates/fsfast-engine/src/tune/`), each with a test that failed first

| Change | Test |
|---|---|
| `host.rs`: a `autotune_bounds` range clamps the limiter's STARTING limit (requests were issued at 16 under `[1, 4]`) | `a_bounds_range_clamps_the_starting_limit` |
| `host.rs`: a range below the limiter's maximum keeps growth with the tuner (`limit_capped`) | `a_capped_range_keeps_growth_with_the_tuner` |
| `host.rs`: `plant_limit_ctl` (feature `sim` only), the seam for `tune:regret-revert` | used by the world's planted bad start |
| `core.rs`: an epoch with too few TTFB samples is carried (bounded at 16 epochs) instead of dropped | `slow_requests_at_a_low_limit_grow_back_after_a_cut` |
| `core.rs`: a freeze hands growth back to the limiter until it releases | `a_freeze_hands_growth_to_the_limiter_until_it_releases` |
| `core.rs`: a throttle/timeout epoch needs more than 1 failure in 50 | `a_stray_timeout_does_not_stop_growth` |
| `core.rs`: a timeout reaches the governor only as the 3rd of 50 (an explicit throttle always) | `a_lone_timeout_does_not_cut_the_rate` |
| `core.rs`: a loss cut below the range during a freeze is lifted into it; the tuned limit is never adopted from below the range | `a_cut_below_the_range_during_a_freeze_is_lifted_into_it`, `a_cut_below_the_range_is_never_adopted_as_the_tuned_limit` (this one passed before the clamp too: the failing case needs a control round, which the world's seeds `0x78162191e931b7e` and `0x78162191e931b8d` reproduce) |
| `estimate.rs`, `limit.rs`: read accessors (`start`, `min_ttfb_samples`) | none needed |

Two attempts were reverted because they broke existing engine tests
(`LimitCtl` regrowth by doubling after a cut; extending the regret
sub-epoch with the epoch length). Neither test was changed.

### Reviewer issues and their outcome

1. Tuned vs defaults: correct; added (32 of 200 seeds failed at first), led
   to the engine changes above; the remainder is F-a1a-1.
2. Convergence/regret demoted wholesale: correct; per-finding narrow tags.
3. Coverage test weakened: correct; no exemption, preselected seeds run by
   default.
4. Convergence cannot see an over-aggressive controller: correct, partly
   addressed (the defaults oracle and the `tune-limit-never-grows` mutant
   catch an under-aggressive one). NOT done: an interior optimum in
   `PerfModel`, an "always hi" mutant, an app-limited-share counter.
5. Mutant checks deviated: correct; restored (see above).
6. PR budget: correct; convergence is drawn for half the eligible seeds.
   Loop 7 (readahead) is still rare (about 4% of seeds).
7. `[tune-rmax]` self-referential: correct; independent check added.
8. Cancellation guard: correct; `TicketGuard`.
9. Spec deviations: correct; bad-start limit 2, 30 to 120 s, `TuneContext`,
   the environment kill switch and pins through the option parser.
10. Docs overstated: correct; this section and `findings.md` rewritten, the
    unit comment on `PerfModel` and `perf.rs` fixed.

### Exit criteria (commands run; `cd /home/user/fsfast`, services env loaded)

Superseded by "Final gate" at the top: these numbers are from before the
adversarial review's fixes (three of the six mutants are stale since).

| Command | Result |
|---|---|
| `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -j 2 -- -D warnings` | clean |
| `cargo clippy -p fsfast-sim --all-targets -- -D warnings`; the `--cfg tokio_unstable` variant with `--features fsfast-core/sim,fsfast-engine/sim` | clean |
| `cargo test -p fsfast-sim -j 2` | all pass (tune_world: 7 passed, 1 ignored; the default coverage test runs 7 preselected seeds, about 90 s) |
| `RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim cargo test -p fsfast-sim --release --test tune_world -- --ignored` | 1 passed (200-seed coverage, 406 s) |
| `dst canaries`; `dst selfcheck --seeds 20` | 17 expectations, 0 wrong; 0 divergences (tune included) |
| `dst run --world tune --time-budget 120s --seed-base a1a-1 --jobs 4 --check-determinism` | 114 seeds, 0 failing |
| same, `--seed-base a1a-2` | 109 seeds, 0 failing |
| `dst run --world tune --seeds 2000 --seed-base a1a-cov --coverage --jobs 2` | 0 failing in 2046 s; every `tune:*` counter non-zero, including `tune:regret-revert` (124) |
| `dst run --world tune-strict --seeds 200 --seed-base a1a-cov` | 29 failing: 28 `tune-regret` (the findings' shapes), 1 `tune-regret-startup`; no other oracle |
| `for w in memory net core engine testkit`, `--seeds 2000 --seed-base a1a-reg --check-determinism` | 0 failing each |
| `python3 scripts/dst/mutants.py verify` | 31 patches, 0 stale |
| `python3 scripts/dst/mutants.py run --no-models tune-` | 6 of 6 caught, base clean: 4 by `dst tune 150` (debug build in a copy, about 13 min per check) or `test-sim`, `tune-app-limited-moves-limit` by the engine's own tests (see below) |
| `PROPTEST_CASES=2000 cargo test -p fsfast-engine --lib tune::` | 289 passed |
| `cargo test -p fsfast-engine`, `cargo test -p fsfast-http-transport` | pass (the transport test `timeout_counts_as_throttle_for_the_governor` now states the new rule: one timeout is counted but does not cut, three do) |
| `scripts/dst/lint.py --deny-all crates/fsfast-engine/src/tune`; `scripts/dst/lint.sh` | 0 findings; ok |

The first full 2000-seed run of this round found 13 failing seeds. Fixed:
five `tune-bounds` (a planted bad start drew a range as well; a loss cut below
the range was adopted as the tuned limit and restored by a control round,
`6 -> 1` under `[2, 6]`), and a stale-limit clamp in a freeze. Demoted to the
narrow findings with replay lines: three `tune-rmax` on the F-a1a-1/-2
scenarios (consequence of the collapsed limit), the late STARTUP of F-a1a-4.
The first two budget runs of the round had found a `tune-regret` at 1.19x
that was a one-request difference in a window of 55 completions: the cost
oracles now allow the window's granularity (two of its largest completions).
`tune-app-limited-moves-limit` is not visible to the world: the mutated
controller does not lower the limit on a quiet or a noisy slow consumer
(tried with TTFB noise up to sigma 0.5, 150 seeds, 0 failing), so its check
is the engine's `app_limited` tests, which fail 4 of 10.

### Open items

1. **Findings F-a1a-1/-2/-3/-4** (`docs/autotune/findings.md`, with replay
   lines). F-a1a-1 is rated high: after a loss cut the tuner regrows more
   slowly than a plain limiter.
2. Deferred: interior-optimum `PerfModel`, an "always hi" mutant,
   a backlogged-fraction counter, loop 7 coverage.
3. **Oracle deviations from the package text:** ProbeRtt, ProbeRttEnd,
   Control and ControlFail decisions are exempt from `[tune-stability]`;
   ProbeRtt and Control are exempt from the slow-consumer lowering check; the
   BtlBw non-decrease check applies only when at least 99% of attempts were
   app-limited; the throttle-epoch lower bound is `max(100 ms, 2 x path RTT)`;
   a governor cut is required only when the model throttled; the independent
   request bound is skipped on 1%-timeout seeds (random 10 s stalls make
   short runs noisy); judged only for runs of at least 30 s.
4. Payloads and rates are scaled down (byte generation dominated run time).
5. Owner flags are unchanged and none is closed here.
