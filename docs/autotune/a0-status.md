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
| `stats()` shows every signal in §4.9 "Observability" | met for the A0b scope | `test_a0b_signals.py::test_stats_has_every_signal_section` and `test_default_open_reports_default_for_every_class` (local, s3, smb, sftp; service-gated). Shown:<br>- per-request bytes, TTFB and size buckets;<br>- price class (`requests_by_class`) and `app_limited`;<br>- AIMD limit and in-flight per host (`endpoints`);<br>- budget capacity, in-use, overcommit and peak;<br>- readahead window, hits, misses and `bytes_wasted`;<br>- coalescing amplification;<br>- SFTP window and SMB credits.<br>The `tuner` section has mode, objective, pins, per-knob value, default, source and bounds, and per-open sources. Estimators, decisions and probe counters stay at zero/None until A1a; that is expected. SMB/SFTP per-request bytes were missing in the build (F-a0-004) and are now fixed. SFTP has no TTFB by design (pipelined). Write-rate samples for uploads were missing (F-a0-005, fixed). |
| A default `fs.open()` reports source `default` | met | Same tests; a live MemoryFileSystem probe shows `opens: {request_size: {default: 1}, cache_strategy: {default: 1}, ...}`. |
| Benchmarks within noise of before | partly | The builder's before/after runs (S3, SMB, SFTP; ranges overlap in every row). The a0b review re-derived the table from the raw JSON but did not re-measure. The table and raw data are **not in the repo** (scratchpad only). Fix-stage changes made after the measurement (F-a0-002 eviction rule, F-a0-004/005 extra stats calls) were not benchmarked. |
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
| 3: `localio` extension (sorted `read_dir`, `symlink_metadata`, `create_dir_all_mode`, `current_uid` behind the seam, `OpenOptions::no_follow`/`mode`, Unix owner/mode in `Metadata`; `MemLocalIo` implements all, new `LocalOpKind`s `ReadDir`, `SymlinkMetadata`, `CreateDirMode`) | met | `localio::tests::extension_on_the_real_disk` (Unix temp dir): `ELOOP` with no-follow, 0600 on create, sorted `read_dir`, 0700 `create_dir_all_mode`, `current_uid == getuid()`. `sim::extension_on_mem_local_io`: the same on `MemLocalIo`, plus a foreign owner, group-writable files, symlink loops, symlinked parents (`Unsupported`), the fault hook seeing the new kinds, and cancellation. `sim::defaulted_methods_for_old_implementers`. No production caller yet. |
| 4: live hints (`fsfast-engine::tune::hints::{TunedHints, HintOverrides, HintsView}`) in S3, GCS, Azure, HTTP (fs and handles) and SMB, SFTP (fs level; ADR note 14) | met | One new test per HTTP backend, `live_hints_equal_the_copied_values` (S3 `tests/requests.rs`, GCS and Azure `tests/mock.rs`, HTTP `tests/http.rs`): `fs.io_hints()` and `handle.io_hints()` equal the old copied values for default options, for non-default `request_size`/`max_concurrency`, and for an open-time `block_size` of None, 0 and 4096. Planting "per-open `block_size` ignored" in S3 makes it fail; reverted. `knob_values`/`knob_report`: pass. |
| No behaviour change: request transcripts | met | A recording proxy in front of RustFS (S3), fake-gcs, Azurite and a local HTTP server (with and without options). It captured every request (method, path, query, range and relevant headers) from the HEAD wheel and from the new wheel. Scenarios: `cat_ranges` dense, sparse, shuffled, mixed-empty and overlapping; `cat_file` full, range and suffix; `open` sequential, random, blockcache, readahead and random2, each with default options, `block_size=1 MiB` and `cache_options={"request_size": 256 KiB}`. Result: 115 scenarios, 1,943 requests, byte-identical before/after (HEAD run twice to show determinism). The scenarios are sensitive to hint changes (the `request_size` variant changes 4 scenarios per backend). Planting "per-open `block_size` ignored" in S3 left all 115 transcripts unchanged, so no Python scenario here reaches the S3 handle's per-open request-size split; the Rust test above covers that override. `pytest tests/python/test_a0a_explicit_knobs.py` with the new wheel: 20 passed, including `test_wire_identical[http, http+opts, s3, gcs, azure]`. |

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
| F-a0-014 (SMB `pipe_file` counts `bytes_written` twice) | open, low |
| F-a0-015 (guarded range plan overflows on open-ended ranges) | fixed test-first in `a0b-adr-steps` |
| F-a0-001; unpickled-file provenance; NOTE-a0a-1/2/3; REV-GAP-2; OBS-1/2/3 | judged not bugs; recorded in `findings.md` "Fix-stage triage verdicts" |

## Closed in the close-out (track `a0b-small`, 2026-12-11)

| Gap | Status | Evidence |
|---|---|---|
| Block-cache prefetch not in the speculative scope (app-limited counts a lower bound; ADR A0b note 1) | closed | `reader/blocks.rs::maybe_prefetch` now uses `Fetch::spawn_speculative`; `parallel::run_parts` re-enters the scope for each part it spawns when its caller is speculative (task-locals are not inherited by `JoinSet` tasks), so a large prefetched block's parts count too, and so does a large readahead chunk. Requests are unchanged (same `read_at` calls; only the recorded `waiter` flag differs). Tests `tune::signals::tests::block_cache_prefetch_is_speculative` (1000-byte blocks) and `large_block_prefetch_parts_are_speculative` (4000-byte blocks, 1000-byte requests: block 0 in 4 demand parts, blocks 1 and 2 in 4 speculative parts each; every request is classified and each block is fetched exactly once). Planted bugs: prefetch back on `Fetch::spawn` fails both tests; parts not re-scoped in `run_parts` fails the large-block test; both reverted. `cargo test -p fsfast-engine` (with and without `--features sim`): pass. |
| Python `--record` hook | closed | `fsfast.tuning.record(path, keep_paths=False)` (context manager), `start_recording`/`stop_recording`/`recording`, `read_trace`, and `FSFAST_RECORD=PATH` (plus `FSFAST_RECORD_KEEP_PATHS=1`) at import. Rust side `crates/fsfast-py/src/record.rs`: wraps every backend built while active in `RecordingFileSystem` (ADR-0004 §8 schema 1), one file per filesystem (`path`, `path.2`, ... as `fsf --record`), gzip when the path ends in `.gz` (writer-side, `flate2`), fork-safe (a child neither writes to nor adds to the parent's recording). The engine `Recorder` now writes nothing after `End` (`trace::tests::nothing_is_written_after_end`). Python tests (`tests/python/test_a0b_closeout.py`): `test_record_round_trips_a_trace` (results identical with and without recording; header, `ev`, `size`, `path` and `end` lines; first-appearance path ordinals; `cat_file` range recorded as `off`/`len`/`ret`, no payload; `rec.files` event counts equal the `end` line), `test_record_gzip_numbered_files_and_ordinal_paths` (complete gzip streams, `path.2`), `test_record_covers_only_filesystems_built_while_active`, `test_record_refuses_a_second_recording`, `test_record_env_hook` (subprocess). |
| Python Azure drops an explicit `blocksize` equal to adlfs's default | closed (F-a0-016) | `_azure.py` tells an omitted `blocksize` (an `int` subclass sentinel equal to 50 MiB) from an explicit one. `test_azure_explicit_blocksize_is_user_pinned[52428800]` was red before the fix (`source: default`, value 8 MiB) and is green after (`user-pinned`, 50 MiB, handles get `defaults.block_size = 50 MiB`, as 49 MiB always did); `test_azure_omitted_blocksize_keeps_backend_defaults` (`default`, 8 MiB, no handle block size) green before and after; attribute stays a plain `int`; a later `fs.blocksize = ...` assignment still applies. Behaviour change only for an explicit 50 MiB (findings.md F-a0-016). `test_a0a_explicit_knobs.py`, `test_a0b_signals.py`: pass. |

## Open gaps

- **Human sign-off** of ADR-0004 by the DST owners.
- **A0b benchmark evidence in the repo.** Commit the before/after table
  (e.g. under `bench/results/` and `docs/BENCHMARKS.md`). Re-measure after
  the fix-stage changes.
- **`sch_netem` validation** on a runner that has it, before the netem
  backend is used in CI. `bench/netem/test_netem.py` is not in `ci.yml`.
- **`fsfast-sim`'s `ProbedLocalIo`** uses the defaulted new `LocalIo`
  methods (`read_dir` unsupported, `symlink_metadata` follows), so DST
  worlds over it cannot use the step-3 extension yet (ADR note 19).
- **Kani for the range planner is not tractable yet.** The harnesses exist
  (`range::kani_proofs`), but none finished in 24-50 min of CBMC; they
  need a stubbed sort (ADR note 17). The proptests cover the properties.
- Open owner decisions 6-12 (PLAN §13) are not decided. A0a/A0b do not
  depend on their answers (ADR §13): both pin kinds sit behind one switch
  (`ConcurrencyPins`, now `exact`).
