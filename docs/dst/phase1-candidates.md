# DST Phase 1: the section 8.1 candidates

Status of every "first target" of `docs/DST_PLAN.md` section 8.1 after Phase 1
(core, engine, testkit, memory). Each candidate either has a reproducing seed
or a written reason why it is not a bug. Bugs are recorded in
`docs/dst/findings.md` as `F-p1-NNN`. None is fixed here: a later stage fixes
them test-first.

All replay lines assume the simulator build of `docs/dst/simulator.md`:

```sh
export RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim
cargo build -p fsfast-sim --bin dst
D=target/sim/debug/dst
```

Every known bug has a tag. Review hardening: `KNOWN` now holds only the tags
of open findings; the testkit world counts only the two known misses
(`KNOWN_MISSES`: F-p1-012, F-p1-013; F-p1-012 is now fixed and removed) and fails on any other miss (before, every
miss was counted and the base world stayed green); the core world attributes
an `AlreadyExists` from `makedirs(exist_ok=True)` to the known race only when
the race window was entered (the default reached `mkdir`, or the path was a
file during the call), otherwise it fails as `makedirs-exist-ok`. The base worlds (`core`, `engine`, `testkit`)
count a tagged failure as the `finding:<tag>` counter and stay green, so CI
keeps testing everything else. The `-strict` twins (`core-strict`,
`engine-strict`, `testkit-strict`) fail on the tag, which is what makes a seed
reproduce. When a finding is fixed, its tag is removed from the world's
`KNOWN` list, and the base world then fails on any regression.
(Completeness review: `makedirs-race` (F-p1-006) and `memory-append-lost`
(F-p1-008) were removed from the core world's `KNOWN` list after their fixes.
Close-out: `unpinned-short-read-accepted` was removed too. F-p1-003 fixed the
copies, and the remaining hits on the `cat_file`/`cat_ranges` defaults were
an over-strict oracle: they return what fsspec returns, a range resolved
against the size at open and cut at the end of the version read (G-7 in
`phase1-status.md`).)

## Summary

| # | Candidate | Verdict | Seed (strict world) | Finding |
|---|-----------|---------|---------------------|---------|
| 1 | `FileReader::close` after a failed/cancelled close | bug | `engine-strict 0x1` | F-p1-001 |
| 2 | core defaults accept short `read_at` | bug | `core-strict 0x5c`, `0x24c`, `0xbaf` | F-p1-002, F-p1-003 |
| 3 | core `get_file`: cancel leaves partial file | bug | `core-strict 0x160` | F-p1-004 |
| 3 | core `get_file`: unbudgeted buffering | bug | `core-strict 0x52` | F-p1-005 |
| 3 | core `get_file`: destination truncated before first byte | not a bug | - | (fsspec does the same) |
| 4 | `makedirs` check-then-act | bug | `core-strict 0x49d` | F-p1-006 |
| 4 | `touch(truncate=False)` check-then-act | bug | `core-strict 0x16c` | F-p1-007 |
| 5 | memory append handles lose an append | bug | `core-strict 0x4` | F-p1-008 |
| 6 | elastic semaphore starvation | not a bug (by design) | - | - |
| 7 | retry total deadline is a congestion `Timeout` | latent, not a bug today | - | - |
| 8 | `PartUploader.accepted` counts a failed write | bug | `engine-strict 0xd` | F-p1-009 |

Found in passing (not on the list):

| Finding | Seed |
|---------|------|
| F-p1-010 FileReader block cache keeps a failed prefetch, a later read gets a stale error | `engine-strict 0x26f5`, `0x170c` |
| F-p1-011 cancelled `cp_file`/`copy_via_stream` publishes a truncated target on memory | `core-strict 0xbaf` |
| F-p1-012 testkit passes a backend whose `mkdir(create_parents=false)` creates parents (fixed) | `testkit-strict 0x19` |
| F-p1-013 testkit never calls `info` deeper than four components | `testkit-strict 0x3` |

Replay any of them with
`$D replay --world <world> --seed <seed>` (add `--trace` for the live event
log). All fourteen seeds above were re-run from a clean process before this
document was written, and each reproduced its tag.

## Candidate notes

### 1. `FileReader::close`

`close()` sets `closed = true` and then awaits `handle.close()`
(`crates/fsfast-engine/src/reader/mod.rs:782-789`). If that close fails or is
cancelled, the second `close()` returns Ok without reaching the handle. The
engine world wraps every reader's handle in `SimReadHandle`, whose registry
records the close calls, and checks after a failed or cancelled close that a
second `Ok` close really finished the handle. F-p1-001.

### 2. Short reads in core defaults

The defaults trust `read_at` to return exactly the requested length. The core
world injects short reads (`SimConfig::short_read`, counted per handle) on
both pinned handles, where a short read is a contract violation the caller
must detect, and unpinned handles racing a truncate, where a short middle
chunk shifts the copy. `get_file`, `copy_via_stream` and `cat_ranges` all
return Ok with a wrong result. Tags `short-read-accepted` (pinned) and
`unpinned-short-read-accepted`. F-p1-002 and F-p1-003. The engine's
`FileReader` handles short reads: `reader-short-read-accepted` never fired in
10k+ engine seeds.

### 3. Core `get_file`

* Cancellation (`fs.rs:401-425`): the remove-on-failure path runs only when
  the future completes with an error. When it is dropped, the local file
  stays truncated. F-p1-004 (fixed: a drop guard removes it; tag removed
  from `KNOWN`).
* Memory: chunks are fetched with `buffered(max_concurrency)` of
  `request_size` each, outside any `MemoryBudget`. With the defaults (16 x 8
  MiB) that is 128 MiB per call. The core world gives the handle small hints
  and a world budget, and measures the bytes in flight. F-p1-005.
* Truncation before the first byte is **not a bug**. fsspec's
  `AbstractFileSystem.get_file` opens the destination with `"wb"` before it
  reads anything, so a failing download leaves an empty file there too.
  fsfast is better: it removes the file on error. Only cancellation is
  covered by F-p1-004.

### 4. `makedirs` / `touch`

`makedirs(exist_ok=True)` checks `info` and then calls `mkdir`. A concurrent
`mkdir` between the two makes it fail with `AlreadyExists` although the
directory exists (`fs.rs:322`). `touch(truncate=False)` checks `exists` and
then calls `pipe_file` (`fs.rs:430`). A file created in between is replaced by
an empty one, and the call returns Ok. The core world runs a second actor
that creates the same names concurrently. F-p1-006 and F-p1-007.

### 5. Memory append

The core world's append race opens two append handles on one file, writes
distinct bytes, and closes both. `Inner::commit`
(`crates/fsfast-memory/src/store.rs:583`) drops a handle's data when the
entry's generation has changed since it opened. That close still returns Ok,
and its bytes are gone. F-p1-008. fsspec does not lose either append:
its `_open(path, "ab")` returns the stored `MemoryFile` itself, so both handles
append to one buffer (`b"baseAB"` with the installed fsspec, `b"baseA"` with
`fsfast.MemoryFileSystem`; review check). The fix choice (merge for fsspec
parity, or report an error) is an owner decision and is left open.

### 6. Elastic semaphore starvation: not a bug

`MemoryBudget::acquire` waits while debt is outstanding. `force_acquire`
always succeeds by going into debt (`elastic.rs`), and the uploader uses it
only when nothing is in flight, so that it can make progress. The engine
world's pressure scenario uses its own pool: hogs `force_acquire` and release
in a loop while a waiter calls `acquire`. In every case where the budget had
room for the waiter's request alongside the other hogs
(`(hogs-1)*hog + want <= budget`), the waiter was served before the hogs
finished. The counter `budget:waiter-waited-no-room` counts the remaining
cases, in which the hogs keep the pool over-committed all the time. Waiting
then is the defined behaviour: `force_acquire` has priority by design, and it
is used only by a holder that would otherwise deadlock. The tag
`budget-acquire-starved` stays armed in the engine world, so a regression
would fail it (review: it was in the engine world's `KNOWN` list, so the base
world only counted it; removed from `KNOWN`, together with
`reader-short-read-accepted` and the core world's never-hit
`put-cancel-publishes-partial`, so all three now fail the base worlds).

### 7. Retry deadline as `Timeout`: latent, not a bug today

`retry.rs:201` returns `ErrorKind::Timeout` when `RetryPolicy.total_timeout`
expires, and `aimd::Outcome::from_result` (`aimd.rs:110-118`) classifies
`Timeout` as congestion. Today no production path feeds a retry-deadline
error into an AIMD limiter:

* `total_timeout` on a `RetryPolicy` is set only by the S3 IMDS credential
  provider (`fsfast-s3/src/credentials/imds.rs:28`). IMDS requests do not go
  through a limiter.
* The HTTP transport's own `total_timeout` (`fsfast-http-transport/src/client.rs:119`)
  is a per-request timeout, not a retry deadline.

This becomes a bug the moment the autotuner (A0a/A0b, `tune/registry.rs`)
records `Outcome::from_result` of a whole retried operation, rather than of
one attempt. That is noted in `docs/PLAN.md` (autotuner decisions). The
resolution depends on open autotuner decisions, so it is not decided here.
Either answer works with the simulator: the engine world can feed
`Outcome`s from `SimPartSink`/`VirtualHandle` errors once a caller exists.

### 8. `PartUploader.accepted`

`write_inner` adds `data.len()` to `accepted` before `dispatch` can fail
(`crates/fsfast-engine/src/upload.rs:388`). After a failed write,
`bytes_written()` reports bytes that were never accepted. F-p1-009.

## Coverage

`dst run --coverage` prints the `sometimes!` counter of every fault class,
and the cancellation coverage of the core default methods.

* **Fault classes** (`crates/fsfast-sim/src/cover.rs`, `FAULT_CLASSES`):
  every class is non-zero across the Phase 1 worlds. Totals (hits / seeds):

  | class | core, 30k seeds | engine, 10k seeds |
  |-------|-----------------|-------------------|
  | timing | 762710 / 14804 | 784985 / 6206 |
  | error-before-effect | 115877 / 11911 | 6885 / 2761 |
  | error-after-effect | 31222 / 8349 | 961 / 870 |
  | hang | 5175 / 3003 | 2012 / 451 |
  | partial-effect | 870 / 704 | 0 |
  | stream | 5974 / 843 | 0 |
  | contract-violation | 3540 / 1783 | 1157 / 630 |
  | capacity | 45115 / 1517 | 1657 / 586 |
  | concurrent-mutation | 131787 / 14635 | 0 |
  | cancellation | 25715 / 7723 | 1955 / 1375 |
  | shutdown-panic | 0 | 396 / 396 |

  In Phase 1, "stream" is EOF at byte N in the middle of a read: an
  unpinned handle whose file shrinks during the read. Byte-level stream
  faults come with `SimNet` in later phases. "shutdown-panic" is a panic
  injected into a spawned engine task; the core defaults spawn no tasks.
* **Cancellation points of the core defaults** (`DEFAULT_AWAIT_POINTS`):
  all 60 await points of the 12 default methods (`exists`, `cat_file`,
  `cat_ranges`, `pipe_file`, `rm_files`, `makedirs`, `cp_file`, `mv_file`,
  `put_file`, `get_file`, `touch`, `find`) were hit by a cancellation in
  30k core seeds ("0 expected await points never cancelled"). Two are
  rare: at 10k seeds, `cp_file` "abort" and `get_file` "local:remove" were
  still missing. The points are attributed by `Cover` probes in
  `DefaultsFs` (a `FileSystem` that forwards everything except the
  defaults) and `ProbedLocalIo` (the `localio` side of
  `put_file`/`get_file`). `dst run --world core --coverage` prints the
  table.

## Swarms and determinism

* `memory`: 50,000 seeds with `--check-determinism` (every seed run twice
  and compared by trace hash), 0 failing, in 367 s with 3 jobs.
* `core`: 30,000 seeds, 0 failing (known findings counted, not failed),
  in 63 s with 2 jobs.
* `engine`: 10,000 seeds, 0 failing.
* `testkit`: 300 seeds. Without a fault every seed passed the suite; every
  fault was caught except the two misses above.
* `--check-determinism` on 1,000 seeds of each of `core`, `engine` and
  `testkit`: 0 divergent. `dst selfcheck --seeds 20` on all five CI worlds
  (double run, position, cross-process, clock and random overrides): 0
  divergent. `dst canaries`: all expectations met.

## Not bugs (oracle notes)

These came up as failures while the oracles were developed, and they turned
out to be correct behaviour:

* **Torn reads on unpinned handles.** A memory read handle is pinned (a
  snapshot). An unpinned handle (`CapsMask` without pinning) may return
  bytes from several versions when the file changes during a read. The
  local backend in fsspec behaves the same way. The oracle accepts any byte
  from any version during the call (`Versions::matches_torn`), clamped to
  the size the handle reported. A read is a bug only when it is shorter than
  that size and returns Ok (F-p1-003).
* **Stale `size()`** on an unpinned handle: reads are clamped to the size
  seen at open.
* **Directory and file at once.** The memory store, like fsspec's
  `MemoryFileSystem`, can hold a file and a pseudo-directory with the same
  name. `cp`/`mv` oracles skip paths that were a directory at either end.
* **Spawned-task panics re-raised** in the owner (`concurrency::join_error`
  calls `resume_unwind`): by design.
* **put_file cancel publishing partial data** (tag
  `put-cancel-publishes-partial`, armed and never hit). `put_file` reads in
  64 KiB chunks, so a file in the world's size range is written in one
  `write`, and the drop-publish of a memory write handle publishes complete
  data. The tag stays armed for larger vobj sizes.

## Miri

`.github/workflows/miri.yml` is a non-blocking job: `cargo +nightly miri test
-p fsfast-memory --lib` with isolation disabled and `PROPTEST_CASES=16`. It
does not run:

* `tests/conformance.rs` and `tests/testkit_detects_faults.rs`: hours under
  Miri. The unit tests reach the same `unsafe` code (the append buffer in
  `src/handles.rs`).
* `tests/fsspec_differential.rs`: needs a Python interpreter.
* `put_and_get_files` and `local_os_errors_keep_python_classes`: real local
  files and OS error classes (permission errors), which Miri's file shims
  emulate only in part.

Local run (nightly, `PROPTEST_CASES=16`): 24 passed, 2 skipped by name, no
undefined behaviour or data race, 386 s. The one warning is an
integer-to-pointer cast in the test helper `tests::offset_ptr`
(`src/lib.rs:630`), which the zero-copy test uses to compare addresses. It
is not in production code and does not affect the result. If
`-Zmiri-strict-provenance` is wanted later, the helper should compare
`addr()`s instead.

## Review: mutation check of the oracles

Each mutant was planted in production code, the `dst` binary rebuilt, the base
world run, and the file restored byte for byte (sha256 compared):

| Mutant | World, seeds | Failing | Tag |
|--------|--------------|---------|-----|
| block cache returns `slice(0..n)` instead of `slice(off..off+n)` (`reader/blocks.rs`) | engine, 500 | 32 | `reader-integrity` |
| readahead returns `slice(0..n)` (`reader/readahead.rs`) | engine, 500 | 17 | `reader-integrity` |
| core `get_file` drops the last byte of each chunk > 2 bytes | core, 500 | 52 | `read-integrity` |
| memory `cp_file` drops the last byte | memory, 500 / core, 300 | 24 / 4 | model equivalence (ModelFs) / `read-integrity` |
| `PartUploader` offset off by one from part 2 | engine, 500 | 138 | `uploader-parts` |
| testkit `rm_files_batch` no longer checks the missing path | testkit, 100 | 0 before the hardening, 2 after | `testkit-misses:RmFilesIgnoresMissing` |
| core `makedirs(exist_ok=True)` fails on an existing dir (path of 4+ chars) | core, 500 | 0 before the hardening (masked as `makedirs-race`), 72 after | `makedirs-exist-ok` |

Fix direction (oracle not spurious): closing the handle before setting
`closed` in `FileReader::close` makes `engine-strict 0x1` pass and
`reader-close-after-failure` disappear from 2,000 engine-strict seeds; a
re-check of `info` after `AlreadyExists` in the default `makedirs` makes
`core-strict 0x49d` pass (one remaining hit in 5,000 core seeds was an
injected error on that re-check, an artefact of the toy fix).

## Python bridge and CLI (cheap tier, DST_PLAN 8.7-8.9)

Run: `scripts/dst/py-sim.sh build && scripts/dst/py-sim.sh test` (sim build of
the extension in an overlay package under `target/sim/py`; the editable
install is untouched), `scripts/dst/py-sim.sh mutants`, and
`cargo test -p fsfast-cli --test blast_radius` (local temp dir) plus
`RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim cargo test -p
fsfast-cli --features sim --test blast_radius` (multi-root simulated store).

| Candidate | Verdict | Test |
|---|---|---|
| C1 fork child on a busy file object | reproduced: F-p1-015 (fixed) | `test_dst_candidates.py::test_c1_*` |
| C3 cancelled async `open_write` committed by Drop | reproduced: F-p1-016 | `test_dst_candidates.py::test_c3_*` |
| C4 `ls` in flight across a mutation | reproduced: F-p1-017 (decision 6) | `test_dst_candidates.py::test_c4_*` |
| C6 spooled commit retried after failure | reproduced: F-p1-018 | `test_dst_candidates.py::test_c6_*` |
| Listings cache, sequential call shapes | no bug (23 shapes + state machine incl. bucket makedirs/rmdir and recursive copy/mv into cached trees) | `test_dst_listings.py` |
| Signal handler re-entering a busy file | no hang (raises or works) | `test_signal_handler_reentering_a_busy_file_does_not_hang` |
| `fsf` blast radius (symlinks, `..`, globs, unicode, empty, bare roots) | F-p1-019 (`cp -r src/..`, fixed), F-p1-020 (`rm -r link/..`, found in review); otherwise holds | `crates/fsfast-cli/tests/blast_radius.rs` |

Mutants (all caught): `_objstore` invalidation ignoring keyword paths
(call shapes), `cp_file` without invalidation and `invalidate_cache` not
walking ancestors (state machine), `commit()` after `discard()` returning
(C6 neighbour); CLI: `rm -r` following a symlinked directory (local test,
`fsf rm -r arena/dlink`), the bare-root refusal removed (sim test,
`rm -r sim://`), `scheme()` slicing `&s[..n]` (local test, panic on
`Grüße`).

Added in review: `makedirs` without invalidation (call shapes and state
machine: the root bucket listing goes stale) and `_invalidate_below` as a
no-op (state machine: a recursive copy into an existing `bkt/t` leaves the
cached `bkt/t/d` listing stale) are caught; CLI: a recursive copy into an
existing directory that lands in the destination's *parent*, and a single
file copy that lands in the destination's parent, are caught by new fixed
cases in the local test (and the first by the sim test). Equivalent mutant
noted: dropping `path1` from `mv`'s final invalidation is not observable,
because `mv` is `copy` + `rm`, both of which invalidate.
