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
| 1a | All **engine** mutants caught | partly | Five hand-planted engine/core/memory mutants (block cache slice, readahead slice, `get_file` byte drop, memory `cp_file` truncation, uploader offset) fail the base worlds (`phase1-candidates.md` "Review: mutation check"). The concurrency mutants of `crates/fsfast-models/build.rs` (budget, elastic, AIMD, plus `aimd_double_grow` added in review) are caught by loom/shuttle (`docs/dst/concurrency.md`). **Not done:** the two engine mutants named in DST_PLAN §4.5's table ("a stale cached error in the reader", "budget not restored on cancel") were never planted as mutants; the stale error shows up only as the live finding F-p1-010 (`reader-stale-error`). Model gaps left open: no model checks that an elastic grant never overtakes debt (REV-GAP-2; the sequential unit tests catch it) or the `reserve_step` over-commit bound. |
| 1b | All **testkit** mutants caught | partly | `dst run --world testkit --seeds 300`: 0 failing; 25 of the 26 injected semantic faults (`Fault` in `crates/fsfast-sim/src/worlds/testkit.rs`) counted `testkit:caught:*` (including `MkdirAlwaysParents` after the F-p1-012 fix). One known miss remains, `InfoDeepPathsMissing` (F-p1-013, 13 of 300 seeds). The fix-stage verifier judged it an oracle-attribution artefact of the world (`mkdir_rmdir`/`makedirs` do catch it when they run), so a check exists; the world's fault-to-check map still needs widening before the miss counter can go to zero. |
| 1c | All **first-tier Python** mutants caught | met | `scripts/dst/py-sim.sh mutants`: 6 of 6 caught (keyword destination ignored, `cp_file` without invalidation, ancestors not walked, `commit()` after `discard()`, `makedirs` without invalidation, `_invalidate_below` no-op). `scripts/dst/py-sim.sh test`: 45 passed, 3 xfailed (F-p1-016, F-p1-017 x2). The later-tier Python mutants of §4.5 (exception types with `SSH_FX_BAD_MESSAGE`, per-call options, `readlines(hint)`, transaction temp files) belong to the Tier B Python state machines (DST_PLAN §8.8 oracles), not this tier, and are not implemented. |
| 1d | All **first-tier CLI** mutants caught, incl. the three criticals | met, not reproducible | The three criticals were planted by hand and caught: `rm -r` through a symlinked directory (local blast-radius test), the bare-root refusal removed (`rm -r sim://`, sim test), `scheme()` slicing `&s[..n]` (local test, panic on `Grüße`); plus two misplaced-copy mutants added in review. Fixed cases for all three live in `crates/fsfast-cli/tests/blast_radius.rs`. `cargo test -p fsfast-cli --test blast_radius`: pass. **Gap:** the Rust mutants (CLI, engine, core, memory) exist only as reviewer procedures, not as patches under `crates/fsfast-sim/mutants/` as DST_PLAN §4.5 requires, so CI cannot re-run them. The other CLI mutants of §4.5 (fail-fast `cp` truncation, URL password echoed) need the backend worlds of later phases. |
| 2 | Every §8.1 candidate has a reproducing seed or a written reason | met | `phase1-candidates.md` "Summary": candidates 1-8 each have a `-strict` seed or a reason (3c, 6, 7 not bugs). The fix stage then judged several reproduced findings "not a bug" against the reference/contract (F-p1-001, 002, 005, 007, 009, 010, 011, 013); the verdicts are recorded in `findings.md` "Fix-stage triage verdicts", status left open for the owner. The Python/CLI candidates C1, C3, C4, C6 are reproduced (F-p1-015..018). |
| 3 | `sometimes!` counters non-zero for each fault class | met (across worlds) | `dst run --coverage` (seed base `critic1`): core 30k seeds hits 10 of 11 classes (`shutdown-panic` 0: the core defaults spawn no tasks); engine 10k hits `shutdown-panic` (390) but not `partial-effect`, `stream`, `concurrent-mutation`. Every class is non-zero in at least one Phase 1 world, as `phase1-candidates.md` "Coverage" states. "Stream" is only EOF-mid-read on unpinned handles until `SimNet`. |
| 4 | Cancellation hit every await point of the core default methods | partly | `dst run --world core --seeds 30000 --coverage`: "0 expected await points never cancelled" (all 60 points of the 12 defaults). **But** the F-p1-003 fix added a new await (`current_size` inside `short_chunk_ends_copy`) to `cp_file`, `mv_file` and `get_file`, and `DEFAULT_AWAIT_POINTS` (`crates/fsfast-sim/src/cover.rs:72`) was not updated. The run shows `current_size` cancelled for `cp_file`/`mv_file` but never for `get_file`. Adding the label to the table will make the report show the `get_file` point as missing until the workload reaches it. |

Overall: **Phase 1 is not closed.** Criteria 2, 3 and the Python/CLI mutants
are met. Open: the engine mutants of the plan's table, the stored-patch
mutant set, the testkit attribution miss, the new `current_size` await
point, and the base-world failures below.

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

- **G-1 Stored mutant set.** DST_PLAN §4.5 keeps mutants as patches under
  `crates/fsfast-sim/mutants/`, run by the nightly job. That directory does
  not exist. The engine, core, memory, testkit and CLI mutants of this phase
  were planted by hand and reverted. Only the models' mutants
  (`crates/fsfast-models/build.rs`, `crates/fsfast-sim/build.rs`) and the
  Python mutants (`scripts/dst/py-sim.sh`) can be re-run.
- **G-2 Plan-table engine mutants.** "Stale cached error in the reader" and
  "budget not restored on cancel" (§4.5 table, Engine row) still need
  planting. The engine world has the matching oracles (`reader-stale-error`,
  `budget-leak`).
- **G-3 `cost-exact-read` false positive after the F-p1-003 fix (harness).**
  `short_chunk_ends_copy` deliberately drops later in-flight chunks when an
  unpinned source shrinks. The core world's cost oracle
  (`crates/fsfast-sim/src/worlds/core.rs`, `Op::Get` arm, "get_file wrote N
  bytes but read M") still requires read == written, so the base `core`
  world fails about 1 in 10k seeds. Replay:
  `target/sim/debug/dst replay --world core --seed 0x2a0f102f8cbfe584`
  (also `0x2a0f102f8cbff6ca`, `0x2a0f102f8cc020ef`). It is not a production
  bug: the swarm has `unpinned: true` and the copy ends at the file's new
  end. Proposed fix: skip the exact-read check when the op carries the
  `unpinned-short` flag.
- **G-4 Engine world: injected task panic reaches the world body
  (harness, to triage).** 3 of 10k `engine` seeds fail with "panic in the
  world body: simulated panic of task N" for a task spawned at
  `crates/fsfast-engine/src/parallel.rs:251`. The engine re-raises spawned
  panics in the owner by design. The world tolerates that only for reader
  and uploader tasks (`task_failed`), not, it seems, on paths awaited
  directly by the world body. Replay:
  `target/sim/debug/dst replay --world engine --seed 0x2a0f102f8cbfdc1e --trace`
  (also `0x2a0f102f8cbfe303`, `0x2a0f102f8cbff0da`).
- **G-5 Engine world: liveness budget exceeded under stalls (harness,
  likely).** Seed `0x2a0f102f8cbfdc2e` fails liveness (86,400 s virtual)
  after 293 injected 600 s `read_at` stalls (stall probability 0.02) in
  parallel reads. The trace shows steady progress (14k spawned reads), not
  a wait cycle. The stall budget and the liveness limit need to agree.
  Replay: `target/sim/debug/dst replay --world engine --seed 0x2a0f102f8cbfdc2e --trace`.
- **G-6 `current_size` await point** missing from `DEFAULT_AWAIT_POINTS`
  (criterion 4).
- **G-7 Residual F-p1-003 scope.** The `cat_file`/`cat_ranges` defaults over
  an unpinned handle still trip `unpinned-short-read-accepted`. This is
  untriaged: fsspec reads ranges independently, so the oracle may be too
  strict.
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
