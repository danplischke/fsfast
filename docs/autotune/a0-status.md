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

ADR steps not implemented in A0b (ADR "A0b implementation notes"): step 2
(one range planner, `RangePolicy`), step 3 (`localio` extension:
`read_dir`, no-follow, owner/mode) and step 4 (`TunedHints`). The PLAN A0b
row does not list them, but the ADR table assigns them to A0b. They are
needed before A1a/A1b (loop 6 at every coalescing site, live `io_hints()`)
and A3. `EndpointRegistry::after_fork` is not wired: registries are
per-client until A2b, so no registry is shared across a fork yet.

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
| F-a0-001; unpickled-file provenance; NOTE-a0a-1/2/3; REV-GAP-2; OBS-1/2/3 | judged not bugs; recorded in `findings.md` "Fix-stage triage verdicts" |

## Open gaps

- **Human sign-off** of ADR-0004 by the DST owners.
- **A0b benchmark evidence in the repo.** Commit the before/after table
  (e.g. under `bench/results/` and `docs/BENCHMARKS.md`). Re-measure after
  the fix-stage changes.
- **`sch_netem` validation** on a runner that has it, before the netem
  backend is used in CI. `bench/netem/test_netem.py` is not in `ci.yml`.
- **ADR steps 2, 3 and 4** (range planner, `localio` extension, live hints)
  are not implemented.
- **The block cache prefetch in `reader/blocks.rs` is not wrapped in the
  speculative scope**, so app-limited counts are a lower bound (ADR A0b
  note 1).
- **Python `--record` hook** is not implemented (CLI `fsf --record` is).
- **Python Azure sends `blocksize=None`** when the user explicitly passes
  adlfs's default (50 MiB), so Rust sees it as a default and not a pin.
  This becomes relevant with decision 8 / safety rule 1 in A1a.
- Open owner decisions 6-12 (PLAN §13) are not decided. A0a/A0b do not
  depend on their answers (ADR §13): both pin kinds sit behind one switch
  (`ConcurrencyPins`, now `exact`).
