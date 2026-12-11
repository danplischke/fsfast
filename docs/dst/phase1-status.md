# DST Phase 1: exit status

Completeness review of DST Phase 1 (docs/DST_PLAN.md, "Phase 1: engine, core
defaults, memory, testkit; first Python and CLI tier") at 37c3c63 plus the
uncommitted tree of 2026-12-11. Each exit criterion is rated **met**,
**partly** or **not met**, with the evidence that was re-run for this review
(commands below; logs were in the session scratchpad). Candidate details are
in `docs/dst/phase1-candidates.md`, bugs in `docs/dst/findings.md`, the
concurrency tier in `docs/dst/concurrency.md`.

## Exit criteria

| # | Criterion (DST_PLAN Phase 1 "Exit") | Status | Evidence |
|---|---|---|---|
| 1a | All **engine** mutants caught | met (close-out; re-confirmed in the final gate) | All engine, core, memory and testkit mutants are now stored patches under `crates/fsfast-sim/mutants/` and re-run by `scripts/dst/mutants.py run` (G-1): block cache slice, readahead slice, uploader offset, `get_file` byte drop, `makedirs` exist_ok, memory `cp_file` truncation and `rm_files` missing-path, each caught by its base world with 0 failures on the unmutated base. The two plan-table mutants (G-2) are planted: `engine-reader-stale-error` (a failed block stays cached and the pending fetch replays the error) is caught by `dst engine` 3000 seeds through `[reader-heal]`; `engine-budget-not-restored-on-cancel` (the uploader's part permit is held across `upload_part` and leaked on cancel) is caught by `dst engine` 1000 seeds through `[budget-leak]`. The concurrency model gaps are closed in `crates/fsfast-models` (`docs/dst/concurrency.md` "closed in close-out"): `elastic_no_overtake` (REV-GAP-2) catches `elastic_overtake`; `aimd_admission` checks `in_flight <= limit` at acquisition; the uploader scenario asserts the `reserve_step` over-commit bound (`Force` only with no own part in flight, at most one forced part) and catches `upload_force_busy`. All 14 generated model mutants are caught (final gate: `cargo test -p fsfast-models` with the dst.yml `models` settings, 14 of 14 reported caught). The final gate re-ran every engine, core, memory, testkit and CLI patch with the fixed runner: 19 of 19 caught (see "Final gate"). |
| 1b | All **testkit** mutants caught | partly | `dst run --world testkit --seeds 300`: 0 failing; 25 of the 26 injected semantic faults (`Fault` in `crates/fsfast-sim/src/worlds/testkit.rs`) counted `testkit:caught:*` (including `MkdirAlwaysParents` after the F-p1-012 fix). One known miss remains, `InfoDeepPathsMissing` (F-p1-013, 13 of 300 seeds). The fix-stage verifier judged it an oracle-attribution artefact of the world (`mkdir_rmdir`/`makedirs` do catch it when they run), so a check exists; the world's fault-to-check map still needs widening before the miss counter can go to zero. |
| 1c | All **first-tier Python** mutants caught | met | `scripts/dst/py-sim.sh mutants` (now delegating to `scripts/dst/mutants.py run py-`, patches under `crates/fsfast-sim/mutants/py-*.patch`): 6 of 6 caught. Close-out: `py-invalidate-below-noop` and `py-cp-file-no-invalidation` were caught only through the Hypothesis example database (`.hypothesis`) left by earlier runs, about 1 run in 3 without it; the runner now deletes the database, the checks run all of `tests/python/test_dst_listings.py`, and the new fixed case `test_recursive_copy_into_a_cached_tree` catches the `_invalidate_below` no-op deterministically (5 of 5 runs for every listings mutant) (keyword destination ignored, `cp_file` without invalidation, ancestors not walked, `commit()` after `discard()`, `makedirs` without invalidation, `_invalidate_below` no-op). `scripts/dst/py-sim.sh test`: 45 passed, 3 xfailed (F-p1-016, F-p1-017 x2). The later-tier Python mutants of §4.5 (exception types with `SSH_FX_BAD_MESSAGE`, per-call options, `readlines(hint)`, transaction temp files) belong to the Tier B Python state machines (DST_PLAN §8.8 oracles), not this tier, and are not implemented. |
| 1d | All **first-tier CLI** mutants caught, incl. the three criticals | met | The three criticals were planted by hand and caught: `rm -r` through a symlinked directory (local blast-radius test), the bare-root refusal removed (`rm -r sim://`, sim test), `scheme()` slicing `&s[..n]` (local test, panic on `Grüße`); plus two misplaced-copy mutants added in review. Fixed cases for all three live in `crates/fsfast-cli/tests/blast_radius.rs`. `cargo test -p fsfast-cli --test blast_radius`: pass. The five CLI mutants are stored as patches (`cli-rm-follows-symlink`, `cli-rm-bare-root`, `cli-scheme-byte-slice`, `cli-cp-r-into-parent`, `cli-cp-file-into-parent`) and `scripts/dst/mutants.py run cli-` re-runs them (G-1). The other CLI mutants of §4.5 (fail-fast `cp` truncation, URL password echoed) need the backend worlds of later phases. |
| 2 | Every §8.1 candidate has a reproducing seed or a written reason | met | `phase1-candidates.md` "Summary": candidates 1-8 each have a `-strict` seed or a reason (3c, 6, 7 not bugs). The fix stage then judged several reproduced findings "not a bug" against the reference/contract (F-p1-001, 002, 005, 007, 009, 010, 011, 013); the verdicts are recorded in `findings.md` "Fix-stage triage verdicts", status left open for the owner. The Python/CLI candidates C1, C3, C4, C6 are reproduced (F-p1-015..018). |
| 3 | `sometimes!` counters non-zero for each fault class | met (across worlds) | `dst run --coverage` (seed base `critic1`): core 30k seeds hits 10 of 11 classes (`shutdown-panic` 0: the core defaults spawn no tasks); engine 10k hits `shutdown-panic` (390) but not `partial-effect`, `stream`, `concurrent-mutation`. Every class is non-zero in at least one Phase 1 world, as `phase1-candidates.md` "Coverage" states. "Stream" is only EOF-mid-read on unpinned handles until `SimNet`. |
| 4 | Cancellation hit every await point of the core default methods | met (close-out) | `DEFAULT_AWAIT_POINTS` now lists the `current_size` await of the F-p1-003 fix for `cp_file`, `mv_file` and `get_file` (63 points of the 12 defaults; G-6). Every point is hit by cancellation: `dst run --world core --seeds 30000 --seed-base closeout2 --coverage` reports 9/9 for `cp_file` and `get_file` and 10/10 for `mv_file` (all others as before); the single seed `0xe929792502e933d9` cancels `get_file` at `current_size`. The `current_size` points are rare (an unpinned shrink during a copy plus a cancel at that poll), so a 30k-seed run at another base can report one of them missed (closeout1/3/5). |

Overall: **Phase 1 is not closed.** Criteria 1a, 1c, 1d, 2, 3 are met
(1a and 1d since the close-out mutants track: stored patches, G-1/G-2).
Criterion 4 is met since the close-out sim-worlds track (G-6), and the
base-world failures of this review (G-3, G-4, G-5) plus the memory-world
model gap (H-p1-001) are closed: see "Close-out runs (sim-worlds track)".
Open: the testkit attribution miss (1b, G-9). Final state of each
criterion after the close-out gate: see "Final gate".

## Final gate (close-out, 2026-12-11)

Run on the uncommitted tree over f277ff0 after all four close-out tracks
(sim-worlds, mutants, a0b-adr-steps, a0b-small) had finished. Nothing in the
tree needed a fix: no formatting or clippy change was made. The `dst`
binary was built once (`RUSTFLAGS="--cfg tokio_unstable"
CARGO_TARGET_DIR=target/sim cargo build -p fsfast-sim --release --bin dst`,
md5 `ba66d6c661fe19d7a7bd86b4c8294364`) and copied aside, so every `dst`
row below ran the same binary while other tracks kept building.

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -j 2 -- -D warnings` | pass |
| `RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim cargo clippy -p fsfast-sim -p fsfast-core -p fsfast-engine -p fsfast-cli -p fsfast-memory -p fsfast-testkit --features fsfast-core/sim,fsfast-engine/sim,fsfast-cli/sim --all-targets -- -D warnings` | pass |
| same flags, `cargo clippy -p fsfast-py --features sim --all-targets -- -D warnings` | pass |
| `scripts/dst/lint.sh` | rc 0 (warn-only; `deny-crates.txt` is empty). The site list warns about **4 new shared-state sites** from the A0b tracks with no model or waiver: `crates/fsfast-engine/src/tune/hints.rs::TunedHints` (`AtomicU64`, `parking_lot::Mutex`), `crates/fsfast-py/src/record.rs::ACTIVE`, `::Active`, `::Sink`. "95 sites, 4 new, 0 vanished, 48 without a model or waiver". Not registered here: choosing a model or waiver for each is an owner decision (open below). Release-features check: ok for every target. |
| dst.yml `dst` job: `dst canaries` | 17 expectations, 0 wrong (interposer true) |
| dst.yml `dst` job: `dst selfcheck --seeds 20` | 0 divergences (memory, net, core, engine, testkit) |
| dst.yml `dst` job: `dst run --world W --time-budget 120s --seed-base closeout-final --jobs 2 --check-determinism` for W in memory, net, core, engine, testkit | 0 failing in every world: memory 73,638 seeds, net 205,874, core 136,562, engine 126,821, testkit 21,641 (base `0x729529dfa30a470`). No file written to `target/dst/cases`. |
| dst.yml `lib-tests` job: `cargo test -p fsfast-sim -j 2` | pass: 34 lib tests, integration tests 4 + 3 + 8 + 6 + 1; 4 ignored, all in `spike_wire` and ignored before this wave: the manual tools `dump`, `sweep`, `first_run`, and `russh_is_deterministic` (ignored without `--cfg tokio_unstable`, as in this plain job) |
| dst.yml `models` job: `cargo test -p fsfast-models --locked -- --nocapture` with `FSFAST_LOOM_PREEMPTIONS=0 FSFAST_SHUTTLE_ITERS=1000 FSFAST_SHUTTLE_MUTANT_ITERS=20000 PROPTEST_CASES=4096` | pass (11 + 18 tests); 14 of 14 generated model mutants reported caught |
| dst.yml `models` job: `cargo test -p fsfast-engine --locked --lib "sm::"` | 20 passed |
| `scripts/dst/mutants.py verify` | 25 patches, 0 stale |
| `scripts/dst/mutants.py --work <scratch> run --no-models core- engine- memory- testkit- cli-` (the fixed runner: content-synced snapshot, fresh mtimes) | **19 of 19 caught**, every base check 0 failing / pass (15 base checks): CLI 5 (each fails `blast_radius`), `core-coalesced-shifts-pieces` 5 failing, `core-get-file-drops-byte` 43, `core-get-file-eof-probe` 4 (150k seeds; `get_file wrote 14 bytes but read 14 (a read at offset 14 is not a chunk of request_size 8; reads [(0, 8), (8, 6), (14, 0)])`), `core-get-file-retries-short-chunk` 10, `core-makedirs-exist-ok` 79, `engine-blocks-slice` 34, `engine-budget-not-restored-on-cancel` 33 (`[budget-leak]`), `engine-part-task-panics` 131, `engine-readahead-slice` 16, `engine-reader-stale-error` 22 (16 x `[reader-heal]`), `engine-run-parts-hangs` 128 (liveness), `engine-uploader-offset` 158, `memory-cp-file-truncates` 22, `testkit-rm-files-missing` 3 |
| `cargo test -p fsfast-cli --test knob_values --test knob_report` | pass (A0b knob values unchanged) |

Not run in the gate: the 6 Python patches of the `mutants` job and the
`py-cli-sim` job (they need the sim build of the extension; the close-out
mutants track ran them: 6 of 6 caught, 5 of 5 runs for every listings
mutant; `py-sim.sh test` 45 passed, 3 xfailed). None of the DST jobs has
run on a CI runner yet.

Final state of the exit criteria:

| # | Final state | Gate evidence |
|---|---|---|
| 1a | met | 14/14 model mutants caught (gate run); 25 stored patches apply (`verify`); all 19 engine, core, memory, testkit and CLI patches caught with the fixed runner in one run, every base check 0 failing, including the G-2 pair (`engine-reader-stale-error` via `[reader-heal]`, `engine-budget-not-restored-on-cancel` via `[budget-leak]`) |
| 1b | **partly** (G-9) | testkit world 0 failing over 21,641 seeds; `InfoDeepPathsMissing` is still a known miss |
| 1c | met | not re-run in the gate (py-cli-sim job; 6 of 6 caught in the close-out) |
| 1d | met | 5 of 5 CLI patches caught in the gate's mutant run |
| 2 | met | unchanged (documents) |
| 3 | met (across worlds) | unchanged; not re-measured in the gate (no `--coverage` run) |
| 4 | met, seed-base dependent | the `current_size` points need a lucky base or a longer run in 30k seeds (G-6 note) |

**Stays open after the close-out:**

- G-8 Python tier on real virtual time (`HostFs` is real time; pause
  failpoints, not seeds).
- G-9 testkit attribution (`InfoDeepPathsMissing` in `KNOWN_MISSES`;
  criterion 1b partly).
- G-10 macOS/Windows fork tiers (DST_PLAN §8.7) not wired.
- The 6 Python mutants were not re-run with the fixed runner in the gate
  (19 of 19 non-Python patches and 14 of 14 model mutants were), and the
  `mutants`, `models` and `py-cli-sim` jobs have never run on a CI runner.
- `mutants.py`'s `dst` base check accepts an unmutated run that fails for a
  reason other than the expected tag (it only requires the tag to be
  absent); G-1 above now says so.
- G-6 coverage of the `current_size` points depends on the seed base in
  30k-seed runs.
- 4 new shared-state sites without a model or waiver (lint above).
- `fsfast-sim`'s `ProbedLocalIo` does not forward the four new `LocalIo`
  methods (ADR-0004 note 19).
- Minor: `copy_read_cost` takes `window`/`request_size` from
  `swarm.cfg.hints.unwrap_or_default()` while `SimReadHandle` falls back to
  the inner filesystem's hints; the core world always sets `Some(hints)`.
- Open production findings and DST owner decisions: see "Open findings for
  the owner". Autotuner items (human sign-off of ADR-0004, `sch_netem`
  validation on a runner with netem, owner decisions 6-12): see
  `docs/autotune/a0-status.md` "Open gaps".

## Close-out runs (sim-worlds track)

All runs use the final `dst` release binary, built with
`RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim`. That build
includes G-3 to G-7 and the H-p1-001 fix. No `target/dst/cases` file was
written during any of these runs.

| Command | Result |
|---|---|
| `dst run --world core --seeds 30000 --seed-base closeout1` / `closeout2` | 0 failing / 0 failing |
| `dst run --world engine --seeds 10000 --seed-base closeout1` / `closeout2` | 0 failing / 0 failing |
| `dst run --world testkit --seeds 300 --seed-base closeout1` / `closeout2` | 0 failing / 0 failing |
| `dst run --world memory --seeds 50000 --check-determinism --seed-base closeout1` / `closeout2` | 0 failing / 0 failing (115 and 103 failing before H-p1-001) |
| dst.yml `dst canaries` | 17 expectations, 0 wrong |
| dst.yml `dst selfcheck --seeds 20` | 0 divergences |
| dst.yml seeded runs: `--time-budget 120s --seed-base closeout-final --jobs 2 --check-determinism` | 0 failing in every world: memory 72,932 seeds, net 238,335, core 115,633, engine 83,837, testkit 20,695 |
| `dst run --world engine --time-budget 240s --seed-base closeout-ci --jobs 2 --check-determinism` | 301,408 seeds, 0 failing (this base found the second G-4 path, `0xcf68054096cc6b6`, before the heal-phase catch) |
| `dst run --world core --seeds 30000 --seed-base closeout2 --coverage` | `get_file` 9/9, `cp_file` 9/9, `mv_file` 10/10 await points cancelled (G-6) |
| `scripts/dst/mutants.py --work <scratch> run --no-models core- memory- engine- testkit-` | 9 of 9 caught; each base check had 0 failing |
| `cargo fmt -p fsfast-sim --check`; clippy `-D warnings --all-targets`, plain and tokio_unstable | pass |
| `cargo test -p fsfast-sim`, plain and tokio_unstable | pass (34 lib + integration; the ignored tests were already ignored) |

Planted bugs. Each was reverted, and `git diff` shows no change under
`crates/fsfast-core` or `crates/fsfast-engine`.

| Item | Bug planted | Result |
|---|---|---|
| G-3 | `get_file` retries a short chunk | caught by `cost-exact-read`: core 30k at closeout1/2/3 had 15/14/19 failing, e.g. `wrote 87 bytes but read 110 ... reads [(0,64),(64,23),(64,23)]` |
| G-7 | `read_ranges_coalesced_within` shifts pieces | caught: 4 failing at closeout1 (`returned pieces of [9, 0, 18, 5] bytes matching no version`), plus the `clamped_piece_is_the_range_cut_at_the_end_of_one_version` unit test |
| G-4 | a real `assert!` panic in the uploader part task | 914 of 2000 engine seeds fail: the panic is not swallowed, because only `simulated panic of task` payloads are absorbed |
| G-5 | `run_parts` stays pending forever after the third part | 909 of 2000 engine seeds fail liveness; 20 of them had stall extensions, e.g. at 87600 s = 86400 s + 1200 s |

## Workspace checks (this review)

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -j 2 -- -D warnings` | pass (0 warnings) |
| `scripts/dst/lint.sh` | rc 0. Before this review the site list warned about 1 new site (`crates/fsfast-py/src/sim.rs::CHECK`) and 1 vanished site (`crates/fsfast-memory/src/store.rs::GENERATION`). Fixed: `scripts/dst/sites.py --write`, the new sim-only site waived; now "91 sites, 0 new, 0 vanished, 44 without a model or waiver" |
| `RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim cargo clippy -p fsfast-sim --all-targets -- -D warnings` | pass |
| same, `cargo test -p fsfast-sim` | pass (30 lib + 23 integration, 3 ignored that were already ignored) |
| `dst canaries` | 17 expectations, 0 wrong |
| `dst selfcheck --seeds 20` | 0 divergences (memory, net, core, engine, testkit) |
| `dst run --world core --seeds 30000 --seed-base critic1 --coverage` | **3 failing**, `cost-exact-read` (see G-3) |
| `dst run --world core --seeds 30000 --seed-base critic2` (after the `KNOWN` change) | 0 failing |
| `dst run --world engine --seeds 10000 --seed-base critic1 --coverage` | **4 failing** (see G-4, G-5) |
| `dst run --world testkit --seeds 300 --seed-base critic1 --coverage` | 0 failing |
| `dst run --world core-strict --seeds 30000 --seed-base critic1` | 1697 failing, all known tags; `unpinned-short-read-accepted` still fires on `cat_ranges` (`0x2a0f102f8cc00245`) |
| `scripts/dst/mutants.py run` (close-out; all patches + models) | 34 of 34 caught: 20 patches (each base check 0 failing / pass) + 14 model mutants; `verify`: 20 patches, 0 stale |
| `scripts/dst/py-sim.sh test --timeout=120` / `mutants` | 45 passed, 3 xfailed / 6 of 6 caught |
| `cargo test -p fsfast-cli --test blast_radius --test knob_values --test knob_report` | pass |

## Fixed in this review

- `crates/fsfast-sim/src/worlds/core.rs`: removed the tags of fixed findings
  (`makedirs-race` F-p1-006, `memory-append-lost` F-p1-008) from `KNOWN`, as
  `phase1-candidates.md` says should happen when a finding is fixed. Before,
  a regression of either fix would only have been counted, not failed. Both
  counters were 0 in 30k seeds, and the base world stays green (critic2 run).
- `docs/dst/shared-state-sites.txt` regenerated; the new site gets a
  sim-only waiver.
- `.github/workflows/dst.yml`: new warn-only job `py-cli-sim` that runs
  `scripts/dst/py-sim.sh build`, `test`, `mutants` and
  `cargo test -p fsfast-cli --features sim --test blast_radius`. Before, none of
  the Python DST tier and not the sim variant of blast radius ran in CI. The
  YAML parses; the job has not run on a CI runner yet.
- `docs/dst/findings.md`: a "Fix-stage triage verdicts" section that records
  the verifier's "not a bug" verdicts (status left open for the owner).

## Open gaps (larger; not fixed here)

- **G-1 Stored mutant set — closed (close-out).** 25 patches under
  `crates/fsfast-sim/mutants/` (engine 7, core 5, memory 1, testkit 1, CLI 5,
  Python 6; format in its `README.md`; 20 when the builder's full run
  was made, the sim-worlds track added `core-coalesced-shifts-pieces`,
  `core-get-file-eof-probe`, `core-get-file-retries-short-chunk`,
  `engine-part-task-panics`, `engine-run-parts-hangs`). `scripts/dst/mutants.py` (`list`,
  `verify`, `run [ID|prefix]`) applies each to a clean snapshot of the tree
  (`patch -p1 --fuzz=0`; a patch that no longer applies is reported STALE),
  runs the unmutated base check first (it must pass, else INVALID; for a
  `dst` check "pass" means the expected tag is absent from the output, so
  a base run that fails for another reason is still accepted), runs the
  catching world/test and asserts the expected oracle tag or failing test
  appears; with no selection it also runs `cargo test -p fsfast-models` and
  checks that every model mutant of `crates/fsfast-models/build.rs` is
  reported caught. `scripts/dst/py-sim.sh mutants` delegates to it.
  `.github/workflows/dst.yml` job `mutants`: non-blocking
  (`continue-on-error`, not on pull requests), writes the table to the step
  summary. Not yet run on a CI runner.
- **G-2 Plan-table engine mutants — closed (close-out).**
  `engine-reader-stale-error.patch` (block cache keeps a failed block and the
  pending fetch replays its error) is caught by `dst engine` 3000 seeds via
  `[reader-heal]` (the reader must serve the range once the fault clears);
  `engine-budget-not-restored-on-cancel.patch` (uploader part permit held
  across `upload_part`, leaked when the part future is dropped) is caught via
  `[budget-leak]` at 1000 seeds. The engine unit tests also catch both
  (6 and 3 failures of 168 in `cargo test -p fsfast-engine --lib`).
- **G-3 `cost-exact-read` false positive after the F-p1-003 fix — closed
  (close-out, harness).** `short_chunk_ends_copy` drops later in-flight
  chunks when an unpinned source shrinks, so read == written was the wrong
  rule. Not skipped for flagged ops: the oracle now models the rule exactly
  per `read_at` (`SimCtx` records `Cost::per_op_reads` = `(offset, bytes)`;
  `crates/fsfast-sim/src/worlds/core.rs` `copy_read_cost`): the reads below
  the written length `n` return exactly `n` bytes (a chunk or byte read
  twice fails, shrink or not); without a short chunk nothing is read at or
  past `n`; with one (`unpinned-short` flag) at most one empty read at `n`
  (the empty short chunk) and at most `max_concurrency - 1` dropped chunks
  strictly past `n` (what `buffered(max_concurrency)` can hold behind the
  short chunk), each at most `request_size`. The three replays
  (`0x2a0f102f8cbfe584`, `0x2a0f102f8cbff6ca`, `0x2a0f102f8cc020ef`; e.g.
  "wrote 0 bytes but read 8": the 0..8 chunk read the old version, the
  first chunk found the file empty) now PASS. Planted mutant: `get_file`
  re-reads a short chunk once (a "retry short reads" bug, exactly in the
  exempted situation): 15 / 14 / 19 failing of 30k `core` seeds at bases
  closeout1/2/3, e.g. `[cost-exact-read] op 123: get_file wrote 87 bytes
  but read 110 (the reads below offset 87 returned 110 bytes, not 87;
  reads [(0, 64), (64, 23), (64, 23)])`; reverted. Unit tests
  `worlds::core::tests::copy_read_cost_*`.
  *Independent review (tightened):* the rule above still accepted one
  unplanned request: after a non-empty short chunk, an extra empty read at
  the new end `n` (an EOF probe) passed as "the empty short chunk". A
  planted probe (`mutants/core-get-file-eof-probe.patch`) survived 0 of
  150k `core` seeds at base `review3` (and 0 of 30k at review1, review2,
  closeout1). `copy_read_cost` now also requires every read to be one
  planned chunk: it starts on a multiple of `request_size` and no offset
  is read twice. So a read at `n` is possible only when `n` is a chunk
  boundary (the empty short chunk), and a dropped chunk past `n` read
  twice fails even inside the window. With it the probe fails 8 of 150k
  at review3, e.g. `get_file wrote 33 bytes but read 33 (a read at offset
  33 is not a chunk of request_size 8; reads [(0, 8), (8, 8), (16, 8),
  (24, 8), (32, 1), (33, 0)])`; reverted. Unmutated: core 30k at
  review1/review2/closeout1/closeout2 and 300k at review4 0 failing; the
  stored `core-get-file-retries-short-chunk` mutant is still caught (now
  as "the chunk at offset 40 was read twice").
- **G-4 Engine world: injected task panic reaches the world body — closed
  (close-out, harness; no production change).** Decision: the panic must
  stay a panic. The engine contract is explicit:
  `crates/fsfast-engine/src/concurrency.rs` `join_error` documents "a panic
  is re-raised on the joining task (it is a bug, not an I/O failure)", with
  the unit test `join_error_propagates_panics`; `phase1-candidates.md`
  lists it as "by design"; DST_PLAN section 10 says task panics are caught
  and reported as findings, which a conversion to `Error` would hide
  (Python would see an `OSError` instead of a crash with a backtrace). So
  the world must catch only the *injected* panic, and only where the engine
  re-raises it. Two paths reached the world body: (a) the scheduler chose a
  task spawned in the heal phase (`parallel.rs:251` part tasks of heal
  reads; seeds `0x2a0f102f8cbfdc1e`, `0x2a0f102f8cbfe303`,
  `0x2a0f102f8cbff0da`); fix: panic injection is a fault and stops with
  the other faults at the heal phase (`sim.set_perturb` with `panic_at:
  None`); (b) found in the close-out CI-style run (1 of 150k seeds,
  `0xcf68054096cc6b6`): a readahead prefetch task (`concurrency.rs:60`)
  panicked in the faulty phase and was first joined by the heal phase's
  read; fix: each reader's heal runs under `catch_unwind`, and
  `owner_panicked` tolerates only a payload starting "simulated panic of
  task" (counted `panic:propagated-to-owner`), resuming any other panic.
  All four replays PASS. Planted mutant: a real `assert!` panic in the
  `run_parts` part task: 914 of 2000 `engine` seeds fail (1104 "reader
  task failed: MUTANT-G4 ...", 12 "panic in the world body: MUTANT-G4 ..."
  from the heal phase); reverted.
- **G-5 Engine world: liveness budget exceeded under stalls — closed
  (close-out, harness).** The liveness bound is now a function of injected
  stall time (`crates/fsfast-sim/src/world.rs` `run_on_this_thread`,
  `Sim::grant_stall`; documented in `docs/dst/simulator.md`): the world body
  must finish within `virtual_limit` (24 h) plus the stall time injected so
  far (summed even when stalls overlap, an over-approximation of the delay
  they cause), and stall injection is capped at a total of `virtual_limit`,
  so the bound never exceeds 48 h and cannot be extended forever by a loop
  that only progresses through stalls. Seed `0x2a0f102f8cbfdc2e` now PASSes
  (45,664 s virtual). Planted real hang: `run_parts` awaits
  `future::pending()` after its third part: 909 of 2000 `engine` seeds fail
  liveness, 20 of them after an extension (e.g. "did not finish within
  87600s of virtual time (86400s plus 1200s of injected stalls ...)");
  reverted.
- **G-6 `current_size` await point — closed (close-out).** Added to
  `DEFAULT_AWAIT_POINTS` for `cp_file`, `mv_file` and `get_file`
  (`crates/fsfast-sim/src/cover.rs`). Cancellation reaches it in `get_file`:
  `dst run --world core --seeds 1 --seed-base 0xe929792502e933d9
  --coverage` reports `get_file 1/9 hit ["current_size"]` (op 7 cancelled
  at poll 9 inside `short_chunk_ends_copy`). It is a rare point (an unpinned
  shrink during a copy, then a cancel at that poll): in 30k-seed runs the
  `get_file` point was hit at bases closeout2 and closeout4, not at
  closeout1/3/5, and the `cp_file` point at closeout2/5 (`mv_file` at all).
- **G-7 Residual F-p1-003 scope — closed (close-out): not a bug; oracle
  made precise; tag no longer known.** The `cat_file`/`cat_ranges` defaults
  return what fsspec's `cat_file` (`f.size` taken at open, then `f.read`)
  and per-range `cat_ranges` return: a range resolved at open, cut at the
  end of the version read; a short merged read cuts its members and never
  shifts them. The core world's read oracles now accept exactly that on an
  unpinned substrate (`World::read_ok_clamped`, `clamped_piece_ok`) and
  still reject shifted pieces, holes and short reads inside a version, so
  `unpinned-short-read-accepted` was removed from `KNOWN`. Full reasoning,
  replays and the planted mutant (shifted pieces of a short merged read in
  `read_ranges_coalesced_within`, caught 4 times in 30k seeds) in
  `findings.md` F-p1-003 "Close-out (G-7)".
- **H-p1-001 Memory world failing on fresh seeds — closed (close-out,
  harness).** Not in the original gap list: `dst run --world memory
  --seeds 50000 --check-determinism` had 115 / 103 failing seeds (bases
  closeout1/2; also at HEAD 29fba02) because `ModelFs` was not updated for
  the F-p1-008 fix (a publish on a changed but not replaced file appends).
  Fixed in `crates/fsfast-sim/src/model.rs` (file identity,
  `Profile::shared_file_merges`); details in `findings.md` "Phase 1
  close-out: harness defects".
- **G-8 Python tier on real virtual time.** The Python `SimFileSystem` is
  `HostFs` (a real-time host runtime over memory), not `SimFs` under virtual
  time. The C reproductions are pinned by pause failpoints, not seeds. Lock
  instrumentation covers only `OwnedMutex` (`py.file.state`). The listings
  oracle compares `ls` after every step, but `info`/`exists`/`find` only when
  their rule fires.
- **G-9 Testkit attribution.** Widen the fault-to-check map in
  `crates/fsfast-sim/src/worlds/testkit.rs` (`InfoDeepPathsMissing` is
  caught by `mkdir_rmdir`/`makedirs`), or add a deep existing-path `info`
  case to the `info` check. Then `KNOWN_MISSES` can be emptied.
- **G-10 macOS/Windows fork tiers** of DST_PLAN §8.7 are not wired.

## Open findings for the owner

Production findings still open in `docs/dst/findings.md`: F-p1-001, 002,
005, 007, 009, 010, 011, 013, 016, 017 (decision 6) and 020. The fix-stage
verifier judged each "not a bug" against the reference/contract. Fixed:
F-p1-003 (copies), 004, 006, 008, 012, 014, 015, 018, 019. Open DST
decisions 3-11 are not decided here; nothing above depends on their
answers. Decision 6 (parity versus correctness) decides F-p1-017 and the
F-p1-020 exit-code nit.
