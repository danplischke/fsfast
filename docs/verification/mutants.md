# Mutation testing: cargo-mutants

Part of the formal + quality wave. This page covers the configuration, the
weekly CI job, the local baseline for fsfast-core and fsfast-engine, and
what happened to every surviving (MISSED) mutant.

## Configuration

`.cargo/mutants.toml` is read automatically by `cargo mutants`.

- **Excluded files, each for a stated reason:** fsfast-py (PyO3 glue; its
  tests are pytest, which cargo-mutants cannot drive), the test-only crates
  (fsfast-sim, fsfast-chaos, fsfast-testkit, fuzz/), fsfast-core's `sim.rs`
  seam, in-crate test modules and helpers (`tests.rs`, `tests/`,
  `reference_tests.rs`, `proptests.rs`, engine `testing.rs`), Kani harnesses
  and benchmarks (`benches/`, the `fsf bench` subcommand).
- **`exclude_re`:** `Debug` impls, and `kani_proofs::` (inline
  `#[cfg(kani)] mod kani_proofs` blocks inside production files, which the
  file globs miss; added by the review after `cargo mutants --list` showed 81
  such mutants that `cargo test` can never observe).
- **`timeout_multiplier = 3.0`, `minimum_test_timeout = 60`,
  `build_timeout_multiplier = 3.0`:** the retry, AIMD and readahead suites
  are timing-sensitive. A mutant that turns a bounded loop into an endless one
  times out within about a minute, and counts as detected.
- **`test_workspace = false`:** only the owning package's tests run. A mutant
  in fsfast-core that only the S3 tests catch is still a gap in fsfast-core's
  own tests, and running the whole workspace per mutant costs far too much.
- **`additional_cargo_test_args = ["--lib", "--bins", "--tests"]`:** no
  doctests and no criterion benches, which only add link time per mutant.
- Debug info is switched off through the environment
  (`CARGO_PROFILE_DEV_DEBUG=0`) and not through a custom profile, because the
  root `Cargo.toml` stays untouched.

Copy mode (the default) is always used, never `--in-place`, because
several engineers share this tree. Each `-j` slot builds in its own copy
under `/tmp` (about 1.2 GB per slot for fsfast-engine with debug info off).

## Weekly CI job

`.github/workflows/mutants.yml` runs on Sundays at 02:23 UTC, and on
`workflow_dispatch` with optional `rotation` and `package` inputs. It never
runs on PRs or pushes, and every job is `continue-on-error`, so it cannot
block anything.

- The workspace has about 12,000 mutants (`cargo mutants --list --workspace`
  printed 12,081). That is more than one week's budget.
- The list is cut into 4 rotations x 16 shards (`--shard k/64`, slice
  sharding, `--no-shuffle`). Each Sunday runs the 16 shards of one rotation
  (ISO week mod 4), with at most 8 in parallel. That is about 190 mutants per
  job, and the whole workspace is covered every 4 weeks.
- There are two time boxes per job. `timeout -s INT 300m` stops cargo-mutants
  gracefully, so its partial `mutants.out` is still uploaded, and
  `timeout-minutes: 330` caps the job.
- Each shard uploads `mutants.out` (30 days) and writes
  caught/missed/timeout/unviable counts plus the MISSED list to the job
  summary.
- Exit codes 2 (missed) and 3 (timeouts) are findings, not failures. Code 4
  (the unmutated baseline fails) and any tool error fail the step.

## Baseline (2026-12-10, local)

The run was time-boxed to the highest-value pure-logic files, selected with
`--file`. All runs used `-j 2` and copy mode, with `FSFAST_TEST_*` unset.

```sh
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo mutants -j 2 --no-shuffle -p fsfast-core \
  -f crates/fsfast-core/src/range.rs -f crates/fsfast-core/src/options.rs \
  -f crates/fsfast-core/src/error.rs -f crates/fsfast-core/src/path.rs \
  -f crates/fsfast-core/src/value.rs
cargo mutants -j 2 --no-shuffle -p fsfast-engine \
  -f crates/fsfast-engine/src/retry.rs -f crates/fsfast-engine/src/concurrency.rs \
  -f crates/fsfast-engine/src/budget.rs -f crates/fsfast-engine/src/aimd.rs \
  -f crates/fsfast-engine/src/elastic.rs
```

| Scope | Mutants | Caught | Missed | Timeout | Unviable | Wall clock |
|---|---:|---:|---:|---:|---:|---:|
| fsfast-core (range, options, error, path, value) | 255 | 114 | 84 | 0 | 57 | 4 min |
| fsfast-engine (retry, concurrency, budget, aimd, elastic) | 282 | 166 | 64 | 23 | 29 | 26 min |

A timeout means the mutant made a test hang, so it counts as detected.

### After the new tests

New tests:

- `crates/fsfast-core/tests/contracts.rs`: 18 tests covering errno and string
  tables, `Error` accessors and source chain, every `io::ErrorKind` mapping,
  each `OptionReader` coercion, `Value` type names and accessors,
  `fsspec_needs_size`, `is_empty`, and the coalescing length limit.
- `crates/fsfast-engine/tests/contracts.rs`: 13 tests covering AIMD config
  normalization at its boundaries, the utilization threshold, the
  latency-inflation warm-up, floor and tolerance, `same_budget`, multi-chunk
  `try_acquire` above `u32::MAX`, the default global size,
  `parse_size` fraction edges, `AbortOnDrop::is_finished` and
  `RetryAfter`'s Display.

The re-runs used `--iterate`, which re-tests only previously missed or
timed-out mutants, on the files the tests target. Elastic was not re-run:
no test was added for it, and all 10 of its survivors are justified below.

```sh
cargo mutants -j 2 --no-shuffle --iterate -p fsfast-core <same 5 files> --output <copy of baseline>
#   84 mutants tested in 2m: 1 missed, 83 caught
cargo mutants -j 1 --no-shuffle --iterate -p fsfast-engine \
  -f crates/fsfast-engine/src/{retry,concurrency,budget,aimd}.rs --output <copy of baseline>
#   65 mutants tested in 19m: 20 missed, 32 caught, 13 timeouts
cargo mutants -j 1 -p fsfast-engine -f crates/fsfast-engine/src/concurrency.rs --re is_finished
#   2 mutants tested in 35s: 2 caught   (after bounding the test's wait loop)
```

The engine re-run used `-j 1` because the shared disk dropped below 1 GB
during the first attempt, which was stopped.

| Scope | Mutants | Caught | Missed | Timeout | Unviable |
|---|---:|---:|---:|---:|---:|
| fsfast-core | 255 | **197** (+83) | **1** (-83) | 0 | 57 |
| fsfast-engine | 282 | **198** (+32) | **30** (-34) | 25 | 29 |
| fsfast-engine, after the review's 2 tests | 282 | **200** | **28** | 25 | 29 |

The engine's 30 remaining survivors are the 20 shown in the re-run plus the
10 in elastic.rs. The next section covers all 31: 28 are justified, 2 were
later killed by the review (aimd.rs:325), and one
(`budget.rs:386:43`) turned out to be a real bug, V-MUT-001.

In the engine table, the 13 previous timeouts in the four re-run files timed
out again (still detected). One of those 13 was a formerly missed mutant
that now hangs a test: `AbortOnDrop::is_finished -> false`, which a later
run reports as caught. The 12 elastic.rs timeouts were not re-run.

Not done in the time box: fsfast-smb-proto. Its 1,796 mutants are left to
the weekly job (rotation slices) or a targeted
`cargo mutants -p fsfast-smb-proto -f ...` run.

## Remaining survivors and why they stay

Each entry gives a one-line justification. "Equivalent" means no input can
tell the mutant apart from the original. "Unobservable" means it can only be
told apart through a race or through host-specific state that the test
cannot control without changing production code.

### fsfast-core

- `range.rs:34:34` `s > 0` -> `s >= 0` in `from_fsspec`: equivalent. The
  first arm `(None | Some(0), None)` already handles `start == 0`, so this
  guard never sees 0.

### fsfast-engine: aimd.rs

- `260:19` `cur < max_limit` -> `<=` in `increase`: unobservable.
  `on_success` returns early when `limit >= max_limit`, so `increase` sees
  `cur == max_limit` only when two increases race. That needs two complete
  windows of successes landing at once, and it cannot be produced
  deterministically.
- ~~`325:47` `short > long * tol` -> `>=`~~ and ~~`325:76` `short - long >
  floor` -> `>=`~~: originally justified as "equivalent in practice (needs
  bit-exact float equality)". The independent review showed both are
  killable: samples 1 us then 7.25 us give `short = 2.25 us = 2.0 x long`
  exactly, and samples 1 us then 10 us give `short - long` equal to a 1620 ns
  floor exactly. Killed by `aimd_latency_exactly_at_tolerance_is_not_inflation`
  and `aimd_latency_exactly_at_floor_is_not_inflation` in
  `crates/fsfast-engine/tests/contracts.rs`
  (`cargo mutants -j 1 -p fsfast-engine -f crates/fsfast-engine/src/aimd.rs
  --re ':325:(47|76): replace > with >='`: 2 mutants tested, 2 caught).

### fsfast-engine: budget.rs

- `161:20` `new > old` -> `>=`, `163:27` `new < old` -> `<=` in `resize`:
  equivalent. When `new == old` the added branch calls `give(0)`/`take(0)`,
  both of which are no-ops in `ElasticSemaphore`.
- `226:17` `want > first` -> `>=` in `acquire_exact`: equivalent, because
  `take(0)` is a no-op.
- `308:27` `bytes > 0` -> `>=` in `BudgetGuard::drop`: equivalent, because
  `give(0)` is a no-op.
- `386:27` `||` -> `&&` in `parse_size`: equivalent. `b < 0.0` is impossible
  (the number contains only digits and `.`), and an infinite `b` is still
  rejected by `b > u64::MAX`.
- `386:43` `b > u64::MAX as f64` -> `>=`: **this one is a real bug,
  V-MUT-001** (docs/verification/findings.md). `u64::MAX as f64` is 2^64, so
  `parse_size("16777216.0t")` (exactly 2^64 bytes) is accepted and
  saturated to `u64::MAX`, while `parse_size("16777216t")` is rejected. It
  is left surviving for the Fix phase, which adds the failing test and
  changes `>` to `>=`, which also kills this mutant.
- `57:34` `FALLBACK_GLOBAL = 1 << 30` -> `1 >> 30`: unobservable on a host
  where `/proc/meminfo` is readable. The fallback is only used when no memory
  size can be found.
- `319:42` `ram / 4` -> `ram * 4` and `321:23` `64 << 20` -> `>>` in
  `default_global_size`: host-dependent. With 16 GB RAM, both `ram/4` and
  `ram*4` clamp to the 2 GiB maximum, and the 64 MiB minimum never binds.
  On a host with less than 8 GiB, `budget_default_global_size_follows_meminfo`
  kills them.
- `349:*` (8 mutants of `v > 0 && v < 1 << 60` in `total_memory`):
  host-dependent. This host's cgroup v1 limit is the "unlimited" sentinel
  (9223372036854771712), and every mutant yields `min(MemTotal, that)` =
  MemTotal. Killing them needs the cgroup/meminfo paths to be injectable,
  which is a production refactor deferred to the Fix phase if wanted.

### fsfast-engine: elastic.rs (no test added)

- `75:49` `debt > 0` -> `>=` in `reconcile`: equivalent. With zero debt,
  `forget_permits(0)` returns 0 and the loop exits.
- `81:21` (3 mutants of `paid < got`), `83:42` (2 mutants of `got - paid`):
  unobservable. The branch only runs when another thread repays the same
  debt between `forget_permits` and `repay` (a race), and without that race
  `paid == got`.
- `126:38` (2 mutants of `n - paid` in `try_acquire`): unobservable. The
  branch needs debt to appear between `reconcile` and `repay`. Single-threaded,
  `reconcile` leaves debt only when the semaphore is empty, and then
  `try_acquire_many` fails first.
- `142:16` `got < n` -> `<=` in `take`: equivalent, because it adds a debt of
  `n - got = 0`.
- `150:17` `left > 0` -> `>=` in `give`: equivalent, because it calls
  `add_permits(0)`.

The racy elastic paths are exercised by the engine's stress and proptest
suites (`tests/stress.rs`, `aimd`/`budget` proptests). They check the
invariants (`available + held - debt == capacity`) rather than one
interleaving, which is why single mutations of the race branch survive.
Covering them deterministically is a job for the simulator (fsfast-sim's
seeded scheduler), not for unit tests.

## Takeaways

- fsfast-core had many unasserted public contracts: the errno table, Python
  type names in error messages, `io::ErrorKind` mapping and option
  coercions. They were executed but not checked; the new tests pin them.
- The AIMD latency-inflation rule was only tested for "a big spike
  decreases". The floor, the tolerance boundary and the warm-up count were
  unconstrained. These now have exact-arithmetic tests.
- One real (low-severity) bug: V-MUT-001, the inconsistent 2^64 boundary in
  `parse_size`. Every other survivor was a missing assertion, an
  equivalent mutant, or an unobservable one.
