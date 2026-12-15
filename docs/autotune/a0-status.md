# Autotuner A0a / A0b: exit status

Completeness review of autotuner phases A0a and A0b (docs/PLAN.md §9.1,
§4.9; docs/adr/0004-autotuner-foundations.md) at 37c3c63 plus the
uncommitted tree of 2026-12-11. Each exit criterion is rated **met**,
**partly** or **not met**, with the evidence re-run for this review.
Findings are in `docs/autotune/findings.md`.

## A0a (Python plumbing, network profiles, design ADR)

| Exit criterion (PLAN §9.1) | Status | Evidence |
|---|---|---|
| Python tests pass with identical requests on the wire | met | `pytest tests/python/test_a0a_explicit_knobs.py test_a0b_signals.py test_plan_s3_read_size.py test_http_instance_cache_type.py` with services env: 43 passed. This includes `test_wire_identical[http, http+opts, s3, gcs, azure]` against request lists recorded from a pre-A0a build (byte-identical in the a0a-python review). Full suite in the fix stage: 812 passed, 50 skipped. Knob probe: 120 cases identical to HEAD. Mutation check of the harness: 7 Python and 2 Rust mutants caught (the review added the service-free `http+opts` case). |
| netem profiles reproduce their RTT and rate | met (toxiproxy backend) | `bench/results/netem/netem-validate-20261210T194034Z.{json,md}`; the review re-ran it: 62/62 asserted checks ok, worst +8.3%. `pytest bench/netem/test_netem.py`: 15 passed. **Caveat:** this kernel has no `sch_netem`, so the delay backend is toxiproxy. Handshakes do not pay the RTT (NOTE-a0a-1), the qdisc backend has never run live, and SMB/SFTP rates are reported, not asserted. Before a CI job uses `--backend netem`, it needs one validation run on a runner with `sch_netem`. |
| ADR accepted by the DST owners | partly | `docs/adr/0004-autotuner-foundations.md` says "Status: Accepted", with DST owner review concerns D1-D19 resolved in §15. The review was done by agents acting as DST owner (the builder, then an independent review). **No human DST owner has signed off.** |

Deliverable deviations:
- The A0a row says "no crate changes". The plumbing needed an additive
  change in `crates/fsfast-py`: a keyword-only `defaults=` on
  `open_read`/`open_write`; the old call shape is preserved and tested.
- The row's "8 MiB ranged GETs, 50 MiB block-cache blocks and upload parts
  for Python S3" was wrong about the read size in an earlier PLAN text. It
  has been corrected (F-a0-011, fixed, guarded by `test_plan_s3_read_size.py`).
- Two A0a error-path or parity changes were found and fixed: F-a0-013
  (exception type restored) and F-a0-012 (HTTP `cache_type`).

## A0b (signals and plumbing, no behaviour change)

| Exit criterion (PLAN §9.1) | Status | Evidence |
|---|---|---|
| `stats()` shows every signal in §4.9 "Observability" | met for the A0b scope | `test_a0b_signals.py::test_stats_has_every_signal_section` and `test_default_open_reports_default_for_every_class` (local, s3, smb, sftp; service-gated). Shown:<br>- per-request bytes, TTFB and size buckets;<br>- price class (`requests_by_class`) and `app_limited`;<br>- AIMD limit and in-flight per host (`endpoints`);<br>- budget capacity, in-use, overcommit and peak;<br>- readahead window, hits, misses and `bytes_wasted`;<br>- coalescing amplification;<br>- SFTP window and SMB credits.<br>The `tuner` section has mode, objective, pins, per-knob value, default, source and bounds, and per-open sources. Estimators, decisions and probe counters stay at zero/None until A1a; that is expected. SMB/SFTP per-request bytes were missing in the build (F-a0-004) and are now fixed. SFTP had no TTFB (pipelined); since F-a0-022 it records the first reply's, as do SMB metadata compounds. Write-rate samples for uploads were missing (F-a0-005, fixed). |
| A default `fs.open()` reports source `default` | met | Same tests; a live MemoryFileSystem probe shows `opens: {request_size: {default: 1}, cache_strategy: {default: 1}, ...}`. |
| Benchmarks within noise of before | met | Re-measured in the close-out against release builds of `d45cbfe` (before) and `f277ff0` (after, includes the fix-stage changes): memory, local, s3, sftp, smb; W1-W4 (256 MiB object, 1000 x 4 KiB files); fsfast and fsf; 5 interleaved rounds per side (25 iterations per cell and side), plus s3 at 20 ms RTT (toxiproxy, 3 rounds per side). All 54 cells within noise (`bench/a0b_compare.py`: median change within the larger IQR and min-max ranges overlap). The cells whose medians moved by 10% or more were re-measured (more rounds, back-to-back pairs, in-process loops) and did not reproduce, e.g. smb fsfast W4 -36% then +1.2% in 10 pairs, memory `cat`/`pipe` per-file cost within 2%, S3 `cat_file` client CPU min 195.0 vs 195.6 ms. Data and scripts in `bench/results/a0b/`; table and follow-up in docs/BENCHMARKS.md, "A0b before/after (2026-12-11)". Other tracks' DST runs loaded the machine (load 6-11 on 4 cores) during most rounds. |
| Knob values identical to today's for every backend | met | `cargo test -p fsfast-cli --test knob_values --test knob_report`: pass. That compares against `crates/fsfast-cli/tests/data/knobs_before_a0b.json`, which the a0b review regenerated from a HEAD (d45cbfe) worktree: identical, 15 cases. Wire identity for HTTP backends: as A0a. SMB/SFTP wire traffic was not compared; their A0b changes are counters only (code review). |

Behaviour changes after A0b, made on purpose in the fix stage:
- F-a0-002: `RegistryConfig::default().evict_only_unshared = true`. An
  idle limiter that a waiter still references is no longer evicted (1,022
  instead of 1,023 evictions in the test). This is a bug fix and is outside
  the A0b no-change rule.
- F-a0-013 restores the pre-A0a exception types.

ADR steps 2, 3 and 4 (track `a0b-adr-steps`; ADR "A0b implementation
notes" 14-21). `EndpointRegistry::after_fork` is not wired: registries are
per-client until A2b, so no registry is shared across a fork yet.

| ADR §9 step | Status | Evidence |
|---|---|---|
| 2: one range planner (`range::{RangePolicy, AmplificationGuard, EmptyRanges, plan_ranges}`); all five sites moved (core `read_ranges_coalesced_within`, local handles, GCS `cat_ranges`, fsfast-py plain count and guarded plan); `coalesce_ranges` is a wrapper; fsfast-py's private planner deleted | met | `crates/fsfast-core/tests/range_planner.rs` has the old `coalesce_ranges` and the old fsfast-py `plan_ranges` copied verbatim as oracles. Each proptest runs 4,096 cases over overlapping, unsorted, empty, inverted, `u64::MAX`-ended and random inputs and edge `gap`/`max_len` values: wrapper == old, plain == old call sites, guarded == old fsfast-py, the §3 structure properties, small-gap guard == plain, plus `max_len == 0` and F-a0-003 cases. The tests were checked by planting bugs: hole `<` instead of `<=` failed 3 tests; no `useful` reset failed 2; `useful` = group hull failed 2. Each was reverted. Kani harnesses are written but not tractable (ADR note 17). F-a0-015 (debug panic, release wrap in the old guarded plan for open-ended ranges) was found and fixed test-first. |
| 3: `localio` extension (sorted `read_dir`, `symlink_metadata`, `create_dir_all_mode`, `current_uid` behind the seam, `OpenOptions::no_follow`/`mode`, Unix owner/mode in `Metadata`; `MemLocalIo` implements all, new `LocalOpKind`s `ReadDir`, `SymlinkMetadata`, `CreateDirMode`) | met | `localio::tests::extension_on_the_real_disk` (Unix temp dir): `ELOOP` with no-follow, 0600 on create, sorted `read_dir`, 0700 `create_dir_all_mode`, `current_uid == getuid()`. `sim::extension_on_mem_local_io`: the same on `MemLocalIo`, plus a foreign owner, group-writable files, symlink loops, symlinked parents (`Unsupported`), the fault hook seeing the new kinds, and cancellation. `sim::defaulted_methods_for_old_implementers`. No production caller yet. Independent review: the model gave a symlink mode 0o755 (umask applied) where Linux reports 0o777; failing assertions added to both tests (the real disk already passed), model fixed. |
| 4: live hints (`fsfast-engine::tune::hints::{TunedHints, HintOverrides, HintsView}`) in S3, GCS, Azure, HTTP (fs and handles) and SMB, SFTP (fs level; ADR note 14) | met | One new test per HTTP backend, `live_hints_equal_the_copied_values` (S3 `tests/requests.rs`, GCS and Azure `tests/mock.rs`, HTTP `tests/http.rs`): `fs.io_hints()` and `handle.io_hints()` equal the old copied values for default options, for non-default `request_size`/`max_concurrency`, and for an open-time `block_size` of None, 0 and 4096. Planting "per-open `block_size` ignored" in S3 makes it fail; reverted. `knob_values`/`knob_report`: pass. |
| No behaviour change: request transcripts | met | A recording proxy in front of RustFS (S3), fake-gcs, Azurite and a local HTTP server (with and without options). It captured every request (method, path, query, range and relevant headers) from the HEAD wheel and from the new wheel. Scenarios: `cat_ranges` dense, sparse, shuffled, mixed-empty and overlapping; `cat_file` full, range and suffix; `open` sequential, random, blockcache, readahead and random2, each with default options, `block_size=1 MiB` and `cache_options={"request_size": 256 KiB}`. Result: 115 scenarios, 1,943 requests, byte-identical before/after (HEAD run twice to show determinism). The scenarios are sensitive to hint changes (the `request_size` variant changes 4 scenarios per backend). Planting "per-open `block_size` ignored" in S3 left all 115 transcripts unchanged, so no Python scenario here reaches the S3 handle's per-open request-size split; the Rust test above covers that override. `pytest tests/python/test_a0a_explicit_knobs.py` with the new wheel: 20 passed, including `test_wire_identical[http, http+opts, s3, gcs, azure]`. Independent review: a fresh release wheel of the final tree (after the closing `range.rs` edit) reproduced the 115 transcripts byte-identically to the pre-change wheel's (`cmp` equal), and the 20 tests pass with it; planting "Azure per-open `block_size` not clamped to 1" fails `fsfast-azure live_hints_equal_the_copied_values` (reverted). |

## Workspace checks (this review)

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -j 2 -- -D warnings` | pass |
| `scripts/dst/lint.sh` (blocking for `tune/`) | rc 0; site list regenerated (`docs/dst/phase1-status.md`) |
| `pytest` A0a/A0b/plan/http-cache-type tests (services up) | 43 passed |
| `pytest bench/netem/test_netem.py` | 15 passed |
| `cargo test -p fsfast-cli --test knob_values --test knob_report --test blast_radius` | pass |

## Findings

| id | status |
|---|---|
| F-a0-002, 003, 004, 005, 006, 011, 012, 013 | fixed, each checked red/green by an independent verifier |
| F-a0-014 (SMB `pipe_file` counts `bytes_written` twice) | fixed test-first (`f_a0_014_pipe_file_counts_bytes_written_once`, 2026-12-12) |
| F-a0-015 (guarded range plan overflows on open-ended ranges) | fixed test-first in `a0b-adr-steps` |
| F-a0-001; unpickled-file provenance; NOTE-a0a-1/2/3; REV-GAP-2; OBS-1/2/3 | judged not bugs; recorded in `findings.md` "Fix-stage triage verdicts" |

## Closed in the close-out (track `a0b-small`, 2026-12-11)

| Gap | Status | Evidence |
|---|---|---|
| Block-cache prefetch not in the speculative scope (app-limited counts a lower bound; ADR A0b note 1) | closed | `reader/blocks.rs::maybe_prefetch` now uses `Fetch::spawn_speculative`; `parallel::run_parts` re-enters the scope for each part it spawns when its caller is speculative (task-locals are not inherited by `JoinSet` tasks), so a large prefetched block's parts count too, and so does a large readahead chunk. Requests are unchanged (same `read_at` calls; only the recorded `waiter` flag differs). Tests `tune::signals::tests::block_cache_prefetch_is_speculative` (1000-byte blocks) and `large_block_prefetch_parts_are_speculative` (4000-byte blocks, 1000-byte requests: block 0 in 4 demand parts, blocks 1 and 2 in 4 speculative parts each; every request is classified and each block is fetched exactly once). Planted bugs: prefetch back on `Fetch::spawn` fails both tests; parts not re-scoped in `run_parts` fails the large-block test; both reverted. `cargo test -p fsfast-engine` (with and without `--features sim`): pass. |
| Python `--record` hook | closed | `fsfast.tuning.record(path, keep_paths=False)` (context manager), `start_recording`/`stop_recording`/`recording`, `read_trace`, and `FSFAST_RECORD=PATH` (plus `FSFAST_RECORD_KEEP_PATHS=1`) at import. Rust side `crates/fsfast-py/src/record.rs`: wraps every backend built while active in `RecordingFileSystem` (ADR-0004 §8 schema 1), one file per filesystem (`path`, `path.2`, ... as `fsf --record`), gzip when the path ends in `.gz` (writer-side, `flate2`), fork-safe (a child neither writes to nor adds to the parent's recording). The engine `Recorder` now writes nothing after `End` (`trace::tests::nothing_is_written_after_end`). Python tests (`tests/python/test_a0b_closeout.py`): `test_record_round_trips_a_trace` (results identical with and without recording; header, `ev`, `size`, `path` and `end` lines; first-appearance path ordinals; `cat_file` range recorded as `off`/`len`/`ret`, no payload; `rec.files` event counts equal the `end` line), `test_record_gzip_numbered_files_and_ordinal_paths` (complete gzip streams, `path.2`), `test_record_covers_only_filesystems_built_while_active`, `test_record_refuses_a_second_recording`, `test_record_env_hook` (subprocess). |
| Python Azure drops an explicit `blocksize` equal to adlfs's default | closed (F-a0-016) | `_azure.py` tells an omitted `blocksize` (an `int` subclass sentinel equal to 50 MiB) from an explicit one. `test_azure_explicit_blocksize_is_user_pinned[52428800]` was red before the fix (`source: default`, value 8 MiB) and is green after (`user-pinned`, 50 MiB, handles get `defaults.block_size = 50 MiB`, as 49 MiB always did); `test_azure_omitted_blocksize_keeps_backend_defaults` (`default`, 8 MiB, no handle block size) green before and after; attribute stays a plain `int`; a later `fs.blocksize = ...` assignment still applies. Behaviour change only for an explicit 50 MiB (findings.md F-a0-016). `test_a0a_explicit_knobs.py`, `test_a0b_signals.py`: pass. |
| A0b benchmark evidence in the repo (re-measured after the fix stage) | closed | See "Benchmarks within noise of before" above: `bench/results/a0b/` (raw `bench/run.py` documents, per-round load records, the round and alternation scripts, micro-benchmarks), docs/BENCHMARKS.md "A0b before/after (2026-12-11)" (tables, follow-up, verdict: every cell within noise, no regression). `bench/a0b_compare.py` now reports ops/s for the small-file workloads, as `run.py` does; `bench/test_bench.py::test_a0b_compare_units_and_verdicts` covers its units and verdicts (a halved ops/s with no spread is `slower`). The `--record` tests above need a `_core` built from the current sources: the in-tree `python/fsfast/_core.abi3.so` of 02:39 predated `record.rs`'s gzip sink and failed `test_record_gzip_numbered_files_and_ordinal_paths`; with a fresh release build of `f277ff0` the five A0b/A0a Python files and `bench/test_bench.py` pass (62 passed). |

## Final gate (close-out, 2026-12-11)

Run on the uncommitted tree over f277ff0 after the `a0b-adr-steps` and
`a0b-small` tracks (and the DST tracks) had finished. No fix was needed.

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -j 2 -- -D warnings` | pass |
| tokio_unstable clippy of `fsfast-sim`, core, engine, cli, memory, testkit with their `sim` features, and of `fsfast-py --features sim` (`-D warnings --all-targets`) | pass |
| `cargo test -p fsfast-cli --test knob_values --test knob_report` | pass: knob values identical to `knobs_before_a0b.json` |
| `pytest tests/python/test_a0a_explicit_knobs.py test_a0b_signals.py test_a0b_closeout.py` (services up) with the in-tree `_core.abi3.so` (md5 `bd791d6ad9598c46999aec63467e5de3`; built from f277ff0, and the tree's crate changes since are sim-only or test-only) | 43 passed, including `test_wire_identical[http, http+opts, s3, gcs, azure]` (5 passed, none skipped) |
| `scripts/dst/lint.sh` | rc 0, but 4 new shared-state sites from A0b work have no model or waiver: `tune/hints.rs::TunedHints`, `fsfast-py/src/record.rs::ACTIVE`, `::Active`, `::Sink` (see open gaps) |
| dst.yml worlds, canaries, selfcheck, `cargo test -p fsfast-sim` | pass; details in `docs/dst/phase1-status.md` "Final gate" |

Final state of the exit criteria:

| Phase | Criterion | Final state |
|---|---|---|
| A0a | Python tests pass with identical requests on the wire | met (gate: wire identity 5/5) |
| A0a | netem profiles reproduce their RTT and rate | met with the toxiproxy backend only; `sch_netem` not validated (open) |
| A0a | ADR accepted by the DST owners | met (agent review, then project-owner sign-off on 2026-12-11) |
| A0b | `stats()` shows every §4.9 signal | met for the A0b scope (gate: `test_a0b_signals.py` pass) |
| A0b | default `fs.open()` reports source `default` | met |
| A0b | benchmarks within noise of before | met (54 cells; measured under load 6-11, valid as a before/after comparison only) |
| A0b | knob values identical | met (gate: `knob_values`, `knob_report`) |
| A0b | ADR §9 steps 2, 3, 4 and the no-behaviour-change transcripts | met (track evidence above; transcripts not re-run in the gate) |

## Open gaps

- **`sch_netem` validation** on a runner that has it, before the netem
  backend is used in CI. `bench/netem/test_netem.py` is not in `ci.yml`.
- **`fsfast-sim`'s `ProbedLocalIo`** uses the defaulted new `LocalIo`
  methods (`read_dir` unsupported, `symlink_metadata` follows), so DST
  worlds over it cannot use the step-3 extension yet (ADR note 19).
- **Kani for the range planner is not tractable yet.** The harnesses exist
  (`range::kani_proofs`), but none finished in 24-50 min of CBMC; they
  need a stubbed sort (ADR note 17). The proptests cover the properties.
- **Shared-state sites:** `scripts/dst/lint.sh` lists 4 new sites without
  a model or waiver: `crates/fsfast-engine/src/tune/hints.rs::TunedHints`
  and `crates/fsfast-py/src/record.rs::{ACTIVE, Active, Sink}`. Each needs a
  model or a waiver (`scripts/dst/sites.py --write`, status column).
- SMB and SFTP handle hints still come from the negotiated shape, not the
  live hints (ADR note 14); deferred to A1.
- No Python transcript reaches the S3 per-open `block_size` override; only
  the Rust `live_hints` tests cover per-open overrides.
- F-a0-014 (SMB `pipe_file` counts `bytes_written` twice): fixed 2026-12-12.
- Owner decisions 8 (concurrency options are ceilings; `ConcurrencyPins`
  is now `ceiling`) and 12 (default sizes may change in A0c, gated on the
  sweep and netem run, with a release note) were decided on 2026-12-11.
  Decisions 6, 7 and 9-11 (PLAN §13) are open; A0a/A0b do not depend on
  them (ADR §13).

## Benchmark sweep infrastructure (PLAN §9.1), 2026-12-12

Done for S3: `bench/sweep.py`, `bench/sweepstats.py`, tests in
`bench/test_sweep.py`, design in [sweep.md](sweep.md). The S3 baseline
covers every W1-W6 cell at rtt20-1g and rtt80-100m with noise estimates
(`bench/results/sweep-baseline/`, docs/BENCHMARKS.md "Baseline sweep").
Second pass (same day): every backend now has a baseline with A/A noise
for W1-W6 at rtt20-1g and rtt80-100m (GCS on fake-gcs-server, Azure on
Azurite, SMB on Samba, SFTP on OpenSSH), a pooled calibration over all
five backends (`bench/results/sweep-baseline/calibration-all-backends.json`;
σ 0.040 per pair, 32-pair deadband 1.2%; writes 0.056, reads and metadata
0.033), coarse knob sweeps per backend, and the S3 W1w re-check showing
the 16 MiB part timeout gone (F-a0-017). Docs: docs/BENCHMARKS.md "Other
backends"; per-backend `summary.md` in the result directories. The
verification of that pass corrected the write-ups (build provenance,
degenerate n = 2 bound of the S3 re-check, knob verdicts with lower bounds
above 1, capped-cell lists, the SMB network-check explanation) and found
F-a0-018 (SMB write TTFB measured from the wait; fixed).

Remaining, with reasons:
- `sch_netem` validation: the kernel here has no `CONFIG_NET_SCH_NETEM`
  and no module loading; needs another runner (every run used toxiproxy).
- GCS rtt20-1g W1r/W1w/W2/W3: re-run 2026-12-13 with the current build
  (`gcs/sweep-20261213T004451Z-gcs-rtt20` replaces the 8da1285 document;
  summaries and `baseline-summary.json` regenerated). Defaults within 2% of
  the old run except W1w (26.8 → 29.1 MB/s), GCS pooled σ 0.045 → 0.037.
- GCS 32 MiB upload chunks look better on fake-gcs (lower 1.247 at
  rtt20-1g in the re-run, was 1.297; 1.056 at rtt80-100m);
  emulator-only, needs a real or second server, then a `--candidate` sweep
  and netem run (decision 12).
- SMB W1w network check re-run 2026-12-13 with the F-a0-018 fix: passes
  at both profiles (min write TTFB 285.7 ms / 2,680 ms against 16 / 64 ms
  floors; mostly link queueing behind the WRITEs in flight, so it shows
  the profile and rate cap, not the RTT alone). SMB metadata compounds
  and SFTP now record a TTFB too (2026-12-13, F-a0-022): the network check
  passes for SMB and SFTP W5/W5d/W6 at both profiles (min per-op median
  TTFB 20.7-22.5 ms at 20 ms, 77.1-81.3 ms at 80 ms; raw data in
  `bench/results/slow-start/ttfb/`, 3 of 48 rounds CPU-contended). Re-run with the
  combined release build (slow start + TTFB, `bench/results/slow-start/`):
  all 14 SMB W5/W5d/W6 and SFTP W5/W5d/W6/W1r cells pass at both
  profiles, none below the floor (min 21.0-22.4 ms against 16 ms,
  80.8-81.2 ms against 64 ms); SFTP W1r now passes too (21.0 / 81.1 ms).
- Small-file `cat`: fixed 2026-12-13 (GCS/Azure start at 64 connections,
  SMB connects its other slots in the background, SFTP READ sizing and 64
  files in flight). Paired before/after at 200 files on all five backends
  (`bench/results/small-file/`): at rtt80-100m W4r GCS 219 → 488 files/s
  (lower bound of the ratio 2.21), Azure 209 → 472 (2.24), SMB 287 → 454
  (1.54), SFTP 115 → 302 (2.62); S3 at 200 files 471 (unchanged, no code
  change). W4w and rtt20-1g also improve (lower bounds 1.35-2.58) except
  GCS rtt20-1g W4w (fake-gcs-bound, 0.999). Not changed in this wave: the
  shared AIMD slow-start and the `run_batch` refill.
- AIMD slow start: done 2026-12-13. The shared limiter
  (`sm/window.rs`) grows by one per utilized success (doubling per window)
  while below `AimdConfig::slow_start_threshold` and before its first
  decrease, then additively; `max_limit` (an explicit `limit_per_host`)
  bounds it. Engine default 0 (off, unchanged); the HTTP transport sets
  `HttpConfig::aimd_slow_start_threshold = 64`. HTTPFileSystem `cat` of 200
  files: ×1.93 at rtt80-100m, ×2.57 at rtt20-1g (limit 25 → 64). S3 A/B
  neutral (lower bounds 0.967-1.014; both builds run the same additive
  path for S3, which starts at 64 = the threshold, so this is a control:
  the two rtt20-1g bounds above 1 were CPU-contended false positives, and
  the review's re-run with nothing else running gives 0.993 / 1.000, lower
  0.983 / 0.969, `bench/results/small-file/slow-start/README.md`); without
  the threshold S3 slow-started to ~233 and lost 29% at rtt80-100m (lower
  0.683), no throttle seen.
  GCS/Azure start at their maximum, so unaffected. Evidence:
  `bench/results/small-file/slow-start/`. Tests: `sm::window` and `aimd`
  unit tests, registry restore, transport `tests/client.rs`
  (`host_limit_slow_starts_to_the_maximum`, `slow_start_stops_at_the_threshold`,
  `slow_start_respects_limit_per_host`), loom/shuttle models with three
  new mutants (docs/dst/concurrency.md).
  Re-measured against a release build of ceb2b8c the same day
  (`bench/results/slow-start/`, sweep A/B harness with a local HTTP server
  behind toxiproxy, no build running, no contended round, no failed
  iteration): HTTPFileSystem W4r ×2.53 at rtt20-1g and ×1.94 at
  rtt80-100m (lower 90% bounds 2.50 / 1.94; A/A 1.004 / 1.001), W2 and
  W1r unchanged (lower bounds 0.990-1.007; at most 13-14 GETs in flight,
  or link-bound with 32 threads). An explicit `limit_per_host=32` stays a
  ceiling: HTTP stops at exactly 32 (still ×1.50), and S3, GCS and Azure,
  which start at that maximum, are unchanged (lower 0.994-0.996). S3
  defaults at rtt80-100m: W4r 1.003 (lower 0.991), W1w 0.999 (0.998).
  For decision 12 this is the sweep and netem evidence for the new
  transport default (threshold 64): no cell below a lower bound of 0.990,
  and every cell passed the network check.
- Slow-start / TTFB / SMB read-budget review (2026-12-13): fixed
  test-first: the endpoint registry kept "this host decreased before" only
  for one evict/restore cycle (a second restore re-enabled slow start at
  the lowered limit) and not at all in the default registry
  (`restore_cold: false`: an evicted host that had throttled slow-started
  again 16 → 64). `AimdLearned` gains `slow_start_over` (set when the
  limiter decreased or was built without slow start); the registry turns
  slow start off for such a host on every re-creation, in both registry
  modes (`tune::registry` tests `second_restore_remembers_the_earlier_decrease`,
  `legacy_registry_remembers_a_decrease_across_eviction`). New tests: a
  503 during slow start ends it through the HTTP transport
  (`throttle_during_slow_start_turns_growth_additive`: 1-8 further 503s
  over 256 requests, 164-197 with the epoch check removed); SMB TTFB is
  stamped on arrival, not collection; an SFTP reply split over two chunks
  keeps its first chunk's TTFB; `slow_start_needs_utilization` now also
  fails without slow start. SFTP stamps a request's send time before
  queueing it. Evidence filed: the F-a0-022 TTFB sweeps
  (`bench/results/slow-start/ttfb/`, 3 contended rounds noted) and new raw
  F-a0-023 data (`bench/results/smb-read-budget/`; the rtt80-100m `info`
  before the fix is 11.2 s, not the 5.6 s first written). README figures
  corrected (lph32 range 0.996-1.002; S3 bottleneck 0.40 → 0.54 s medians,
  limit 66 → 233). SMB `max_inflight` doc says READs per handle;
  `docs/dst/shared-state-sites.txt` regenerated.
  Decided by the owner on 2026-12-15: the kill switch also turns slow
  start off (threshold 0), with no separate option; to be implemented
  with the `autotune` options in A1a. Original note: PLAN §4.9 safety rule 8 says the kill switch
  keeps "the existing AIMD ... as it is today". The transport now
  slow-starts by default (`HttpConfig::aimd_slow_start_threshold = 64`),
  no option exposes it, and `stats()` does not report it. Either slow
  start counts as part of the AIMD (nothing to do), or the kill switch
  must also set the threshold to 0 when it is implemented; surfacing
  `in_slow_start`/threshold in `stats()["tuner"]` is also open. Not done:
  a body read-timeout variant of the transport throttle test, and a
  fault-proxy 503-burst netem cell (the transport test above covers the
  503 path at the limiter level).
- Small-file wave review (2026-12-13): F-a0-020 (SFTP read fan-out
  exceeded `max_inflight`; medium) and F-a0-021 (SMB warm-up: trees not
  pre-connected after `connect()`, mistyped share latched warming, failed
  background attempt delayed a waiting operation; low) fixed test-first.
  SFTP W1r/W2/W3 re-measured before/after at both profiles: unchanged
  (lower bounds 0.992-1.000). Docs corrected: S3 rtt80-100m W4w was
  CPU-contended in all rounds; the SFTP 32-vs-64 figure (~170 files/s) is
  an unrecorded diagnosis run; `SMBFileSystem._strip_protocol("data/x")`
  returning `/data/x` is listed as a deliberate divergence. Open: the
  SFTP batch concurrency's own share of the 115 → 302 files/s gain has no
  recorded A/B cell (it is a fixed default, not a user option). The SMB
  direct `cat_file` fan-out (64 calls, not `max_inflight`) was measured
  and bounded in fsfast-smb on 2026-12-13 (F-a0-023).
- Not swept: intermediate √2 ladder points, 2-knob grids, `max_concurrency`
  for S3/GCS, Azure `upload_concurrency`/`request_size`, SMB
  `max_credits`/`connections`/`enc`, `smb-inflight-rtt80` (killed by the
  runner's time limit), SFTP knobs at rtt80-100m (link-bound).
- Azure W5/W5d error counts: explained 2026-12-12. Each is the 404 of the
  HEAD that Azure `ls`/`find` sends next to its LIST, one per directory
  listing (W5 2, W5d 76 / 24); benign (baseline-report.md, findings.md
  triage verdicts). W6 errors are the expected missing-key lookups.
- SMB recursive `rm` of a share-relative path without the leading `/`
  (F-a0-019): fixed test-first 2026-12-12; `data/x` now names the same
  entry as `/data/x` (the reference cannot use that form at all).
- The six "stale" `test_sftp.py` triage entries were not stale: they skip
  nine tests in the `fsspec-net` run (all nine fail for the recorded
  reasons without them). The shim no longer lists entries for modules a
  run did not collect (docs/dev/compliance.md).

## A0c (Python S3 and GCS `open()` size defaults), 2026-12-12

| Exit criterion (PLAN §9.1) | Status | Evidence |
|---|---|---|
| Lower 90% bound of new ÷ old ≥ 0.95 in every read cell | met for S3 `default_block_size` 50 → 32 MiB | Confirmation run on fresh rounds, `bench/results/a0c/sweep-20261212T121853Z-a0c-confirm.*`. Read cells W1r/W2/W3/W3c at rtt20-1g and rtt80-100m: bounds 0.976-0.999, identical requests and bytes. Write cells W1w: 1.007 and 1.003, no retries. Extra 512 MiB W1w cells: 0.985 and 1.001 (`...114853Z-a0c-w1w-512m.*`). |
| Fewer bytes wasted on random reads | met as interpreted in a0c.md; reading confirmed by the owner on 2026-12-12 | The default `readahead` path is unchanged (W2 3.0, W3 1.1-1.3, W3c 3.0 MiB wasted, both arms). Sparse `blockcache` reads waste fewer bytes with 32 MiB blocks: -28% at 4 reads, -6% at 16 reads, equal at 64 (`bench/results/a0c/blockcache-waste.json`). |
| Its own netem run | met (toxiproxy) | The confirmation run is that netem run. `sch_netem` is not validated here (see A0a). |
| Release note | met | `CHANGELOG.md`, "Unreleased". |
| Rejected | - | S3 `default_block_size` 8 MiB: passed the speed bounds in the baseline but 4.25× PUTs, a cost judgement outside the written gate, agreed by the owner on 2026-12-12. `request_size` 16/32 MiB: uncapped rtt20 W1r lower 0.935/0.858, and no change in wasted bytes. GCS 32 MiB chunks: emulator-bound evidence and no 80 ms run, so GCS stays at 16 MiB. |

Verdict, data and limitations: [a0c.md](a0c.md). Explicit user values are
unchanged. `S3FileSystem(default_block_size=...)` is now reported `instance`
on `open()` even when it equals the class default. Tests:
`tests/python/test_a0c_s3_block_size.py`, plus the A0c deltas applied in
`test_a0a_explicit_knobs.py` to the kept pre-A0a baselines.

Verification follow-up (same day; a0c.md "Follow-up from verification"):
the release note now separates the exact restores (class attribute,
`open(block_size=)`) from the constructor option, which also sets
`put`/`pipe` parts to 50 MiB and pins `part_size`; the rest of s3fs's
`test_change_defaults_only_subsequent` is covered again;
`default_block_size=0` is no longer forwarded as a pin; an explicit GCS
`block_size` equal to the class default is reported `instance`;
`blockcache_waste.py` runs both arms explicitly. The owner confirmed
the "fewer bytes wasted" reading on 2026-12-12. Closed (same day): the
tuner's S3 `part_size` knob shows the put/pipe part size (16 MiB), not the
`open('wb')` part size. `stats()["tuner"]["knobs"]["open_part_size"]` now
reports the `open('wb')` part size (32 MiB, source `default`; the user's
`default_block_size` as `user-pinned`), and `tuner.opens["open_part_size"]`
counts write opens by source. Report only, no value or wire change; GCS
and Azure checked, no mismatch (ADR-0004 note 22;
`tests/python/test_a0c_s3_block_size.py`).
