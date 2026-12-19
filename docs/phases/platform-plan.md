# Phase plan: one place for operating-system differences

Status: **approved by the owner on 2026-12-18**, after one independent
review; work starts once pull request 22 is merged. The review had 16
findings; section 11 says what was done with each. A change of
scope goes into this file first. Statements that were not checked against a
source or a run are marked **(to verify)** and collected in section 10.

What was read: `CLAUDE.md`; `crates/fsfast-local/src/*`;
`crates/fsfast-core/src/{localio,error,fs}.rs`; the platform branches of the
other crates; `crates/fsfast-testkit/src/checks/{mod,mutate}.rs`;
`.github/workflows/ci.yml`; `scripts/gate.sh`; `scripts/dst/`;
`docs/DST_PLAN.md` 8.6; std's `sys/fs/windows.rs`; the logs of the two
Windows test runs.

---

## 1. Problem

The first full test run on Windows failed 21 tests. Most expected POSIX
answers. Six were defects of fsfast (fixed in `3565df0`), and one of them
lost data: moving a directory onto a file replaced the file. They have one
cause in common: **what an operation must do is written down nowhere, so
each platform does whatever its system call does.**

| Cause | Evidence |
|---|---|
| Platform code sits inside the operations | `fsfast-local/src` has 39 production `cfg` sites in five files |
| Copies of the same platform code | Positional I/O with a hand-written Windows loop: `write_all_at` in `s3/src/read.rs` and `gcs/src/read.rs`, `read_exact_at` in `s3/src/write.rs`, `read_at`/`pread_full` in `local/src/handles.rs` |
| "Same file" is answered in two ways, both incomplete | `ops.rs::same_file` compares canonical paths on Windows and misses hard links; `still_linked_at` compares file ids without the volume |
| Two spellings of "the other system" | `cfg(windows)` and `cfg(not(unix))` |
| Windows cannot turn CI red | The test job and the `windows-x64` wheel job, the only one that runs the Python tests there, are `experimental: true` |
| Windows code is not linted or checked before a push | clippy runs on Linux only |

`paths.rs` shows the better way: the Windows path rules are pure functions
that take a `PathStyle`, so every system tests them.

## 2. Goal

1. Every operating-system difference of `fsfast-local` is in one module,
   behind functions whose behaviour is documented once and tested on every
   system.
2. An intended difference is a named constant, not an `if` in an operation.
3. A Windows defect in Rust or Python code fails CI, and a Windows compile
   error in the crates of section 6 is seen before pushing.

## 3. Scope

In scope: `fsfast-local`; the positional-I/O helpers; two conformance checks;
CI, the gate and a lint **for `fsfast-local/src` only**.

Out of scope:

- The platform branches of other crates: `py` (`runtime`, `errors`, `buffer`,
  `convert`), `s3/src/error.rs`, `cli/src/target.rs`, `gcs/src/env.rs`,
  `sftp/src/ssh`, `core/src/localio.rs`. They are single lookups, tables of
  constants, or features that exist on one system only.
- **Async calls on Windows.** Windows' default event loop gets the slower
  fallback of `runtime.rs` (no completion queue, no busy-wait). That is a
  performance gap, not a wrong result, and needs a plan of its own.
- `Detail::Errno`, which carries a Windows system code on Windows. A type of
  its own would change public API. Only its documentation is corrected.
- The simulated disk of `docs/DST_PLAN.md`, see section 8.
- FTP: step 3 of `ftp-plan.md` is uncommitted and is not touched.

## 4. Design

```
crates/fsfast-local/src/sys/
  mod.rs       the contract: one documented function per operation
  unix.rs      #[cfg(unix)]
  windows.rs   #[cfg(windows)]
  contract.rs  #[cfg(test)]: the same tests on every system
```

`mod.rs` selects one file and wraps it, as the standard library does. Any
other system is a `compile_error!`. The documentation is on the wrapper, so
there is one text that cannot drift from a second one.

**Pure logic stays out of `sys`**: path rules, attributes to mode bits, time
conversion, comparing two file identities. It is compiled and tested on every
system.

**`sys` functions are primitives.** Composite behaviour that follows
`shutil` (creating missing parents, copying across devices) stays in
`ops.rs`, is free of `cfg`, and has its own documentation.

### The contract

| Function | Must hold on every system |
|---|---|
| `rename(src, dst)` | Replaces a non-directory only with a non-directory. Directory onto file: `AlreadyExists`. File onto directory: `IsADirectory`. After an error both paths are unchanged. |
| `open_for_write(path, mode)` | `CreateNew` on a file or a dangling link: `AlreadyExists`. On a directory: the error of Python's `open(path, "xb")` there (`EXCL_OPEN_DIR` below). `pipe_file` and copies report a directory as `AlreadyExists` on every system, as fsspec's `pipe_file(mode="create")` does. *Changed on 2026-12-19: the first comparison with fsspec on Windows showed that this row was wrong.* |
| `open_error(err, path)` | The kind Python's `open()` reports there. |
| `truncate(path)` | Never blocks on a named pipe. |
| `cut_back(file, len)` | Works on a handle opened for appending, and on that file whatever its path names by now. |
| `file_id(file)`, `file_id_at(path)` | Volume **and** file id. Equal exactly when the file is the same. |
| `remove_file(path)` | Removes a link to a directory, never its target. |
| `symlink_like(src, target, link)` | The new link has the kind of `src`: a directory link stays one. |
| `set_times_now(path)` | Works on directories and read-only files. Follows links. |
| `copy_dir_times(src, dst)` | Sets the times where the system allows it, else does nothing. |
| `read_at(file, buf, offset)` | Safe to call concurrently on one handle. |
| `not_seekable()` | The error of a ranged read on a stream. |
| `stat(...)`, `link_target(...)` | The fields CPython's `os.stat` and `os.readlink` report there. |
| `open_may_block(path)`, `is_fifo(meta)` | True for pipes, and for devices and sockets in the first. |

The move across devices has weaker guarantees, which its documentation must
say: an empty destination directory is removed before the final rename, and a
failure while deleting the source leaves a complete copy in both places. No
failure leaves neither.

### Intended differences

`fsfast-testkit` needs them too and cannot see private constants, so they are
public there, in `fsfast_testkit::platform`, and `fsfast-local`'s tests use
the same ones:

| Constant | POSIX | Windows |
|---|---|---|
| `OPEN_DIR` (a directory opened as a file) | `IsADirectory` | `PermissionDenied` |
| `EXCL_OPEN_DIR` (a directory opened with `xb`) | `AlreadyExists` | `PermissionDenied` |
| `THROUGH_A_FILE` (a path through a file) | `NotADirectory` | `NotFound` |
| `REMOVE_DIR_AS_FILE` (`rm_file` on a directory) | by system, as measured | as measured |
| `KEEPS_TRAILING_DOTS` (names, and `mkdir("x/.")`) | true | false |

Another entry needs a reason in this table.

### Shared positional I/O

`fsfast_core::localio::sync` gets `read_at`, `read_exact_at` and
`write_all_at` on `std::fs::File`. It is an addition, so it is backwards
compatible. S3, GCS and `fsfast-local` use it and lose their copies.

## 5. Steps

Every commit passes the gate and CI on three systems. A defect and the test
that shows it are one commit.

| # | Step | Ends with |
|---|---|---|
| 0 | **Windows can fail CI.** `experimental: false` for the tests; for the wheel job once its Python tests pass. Set up fsspec and `FSFAST_TEST_FSSPEC_PYTHON` in `os-tests`, so the comparison with real Python also runs on Windows and macOS. Add the compile check to the gate. | Both Windows jobs block |
| 1 | **Clippy on Windows and macOS**, with the findings fixed. Their number is unknown. | `-D warnings` on three systems |
| 2 | **Fix the known defects, test first**, in the code where it is today (below). | Five commits |
| 3 | **Complete the contract tests** against today's functions, and show that they can fail (section 7). | A test per contract row |
| 4 | **Share positional I/O.** | One copy in the workspace |
| 5 | **Move into `sys`**, one group at a time, without changing behaviour or a test: identity and stat; open and write; rename and remove; times. | No `cfg` in production code of `fsfast-local/src` outside `sys`, `PathStyle::native` and the home directory variable |
| 6 | **Two conformance checks** for backends with real directories. | Each passes or has a documented exception |
| 7 | **The lint**, and the rule in `CLAUDE.md`. | A planted branch fails the gate |

If the effort has to stop early, it stops after step 2 or 3: those hold most
of the value for users. Steps 4 to 7 keep it that way.

### Defects for step 2

| Defect | Found by |
|---|---|
| `copy_file` onto a hard link of the same file empties it on Windows: the paths differ, so the destination is opened with truncation | reading `ops.rs` **(to verify by the test)** |
| File ids are compared without the volume: two files on different volumes can look the same | reading `stat.rs` |
| A directory link moved to another volume is recreated as a file link, then the source is deleted: `symlink` always calls `symlink_file` | reading `ops.rs` |
| The move on Windows has a gap: a file created between the check and the rename is still replaced by the directory | reading `ops.rs` |
| The documentation of the move across devices promises more than it does | reading `ops.rs` |

**The gap in the move.** For a directory source, first call `MoveFileExW`
without `MOVEFILE_REPLACE_EXISTING`, which should refuse any existing
destination in the system call itself **(to verify)**. Only if the
destination exists and is a directory, continue with `std::fs::rename`, which
also has the retry with POSIX semantics. A direct call does not get std's
handling of long paths, so it must add the `\\?\` prefix itself. If this turns
out to need more than about 40 lines, the gap is documented instead: it
needs a second writer at the same instant.

## 6. Checking Windows code on this machine

Measured on 2026-12-18: the Windows standard library is already installed
here for the rustup toolchain 1.100.1. With it, `cargo check` for
`x86_64-pc-windows-msvc` passes, tests included, for `core`, `local`,
`memory`, `testkit`, `smb-proto`, `smb` and `ftp`. `engine` passes without its
tests (a benchmark dependency compiles C). The first run of five crates took
7 seconds. **Nothing has to be downloaded.**

- The crates on `http-transport` (`http`, `s3`, `gcs`, `azure`) need a
  Windows C compiler for `aws-lc-sys`. CI covers them.
- `sftp`, `cli` and `py` have Windows-only dependencies that are not
  downloaded here. CI covers them.
- The project pins 1.100.0, and the plain `cargo` here is Homebrew's 1.100.1,
  which ignores the pin. So the gate calls the compiler through `rustup run`
  and uses a target directory of its own. Without the target it prints that
  the check was skipped.

## 7. Tests

**Contract tests** (`contract.rs`):

- rename: each pair of {file, directory, empty directory, link to a file,
  link to a directory, missing}, with the result, the error kind, and both
  paths after an error; a change of case only; a path longer than 260
  characters; a read-only file.
- exclusive creation over a file, a directory and a dangling link.
- `cut_back` after the path was renamed, replaced and deleted.
- identity: the same path, a hard link, a link, a copy with equal content;
  as a pure function, equal ids on different volumes.
- `copy_file` onto itself and onto a hard link of itself keeps the content.
- removing and recreating a link to a directory that has content.
- times of a file, a directory, a read-only file and a link.
- `read_at` from several threads on one handle.
- `stat` and `link_target` compared with the running Python.
- `open_may_block`, `is_fifo`, `truncate` and `not_seekable` on a named pipe
  (Unix), and on a regular file everywhere.

Creating links needs a privilege on Windows. A test that cannot create one
says so and is skipped. In CI the skip is a failure.

**The tests must be able to fail.** For each contract row one wrong
implementation is named and tried, and that row's test has to catch it. For
example: plain `fs::rename`; `create_new` without mapping the error;
`set_len` on the append handle; identity by path; identity without the volume;
`symlink_file` always. The Windows ones run on a CI branch that is not
merged. The results go into this file.

**Conformance checks** (backends with `Capabilities::hierarchical`):

- `mv_onto_other_kind`: `fsfast_core` documents `mv_file` as "Move one file"
  and says nothing about directories. The step first adds that text: a
  directory moved onto a file, or a file onto a directory, is an error, and
  both are unchanged afterwards. The check then requires that. The kind stays
  open: local reports `AlreadyExists`, memory documents `NotADirectory`, each
  after its reference.
- `create_new_over_dir`: an error, and the directory is unchanged.

SMB and SFTP run these only in the Linux services job.

**Cost.** The remote backends do not change, so no ledger row does. Locally,
comparing file identity opens both files once more on Windows. That is paid
by a copy onto an existing destination only, not by a read or a plain write.
The local benchmark varies by 9 to 129 %, so it cannot show a small
regression. Step 5 therefore compares the number of system calls for open,
read, stat, copy and rename before and after with `strace -c` on Linux, and
must not raise any. On Windows the commit of each new call names it.

## 8. Alternatives

| Alternative | Why not |
|---|---|
| `trait Sys` now, as `DST_PLAN.md` 8.6 proposes (about 40 methods, `LocalFileSystem<S>`) | It exists to put a simulated disk under this crate. That plan is a proposal and nothing of it is built for `fsfast-local`. The generic parameter would reach every handle today for a use that may not come. **This plan prepares it**: `sys` is the one place where calls are made, and its `Stat` belongs to the crate, so a `RealSys` can forward to it later. Step 5 notes this in 8.6. Calls that are the same everywhere (`read_dir`, `create_dir`) stay direct; the trait would have to add them. |
| A crate such as `same-file` | Covers one row. None covers CPython's error kinds and stat fields, which are most of this code. |
| Keep the code where it is and only add tests | Steps 0 to 3 are exactly that. Without the rest the next `cfg` goes into an operation again. |
| Move `fsfast-local` onto `core::localio` | That mirrors `tokio::fs` for the simulator and has no CPython fields. |
| Make Windows behave exactly like POSIX | fsspec users on Windows expect Python's errors there. |

## 9. Exit criteria

1. The Windows tests and the Windows wheel job pass and are not experimental.
2. The lint reports no platform branch in production code of
   `fsfast-local/src` outside the places named in step 5. Test code may
   branch with a comment.
3. Every row of the contract table has a test that runs on every system
   where the row applies.
4. For every row the named wrong implementation is caught by that row's test.
5. The positional-I/O functions exist once in the workspace.
6. Every backend with real directories runs both conformance checks.
7. Clippy passes with `-D warnings` on Linux, macOS and Windows.
8. No operation of section 7 makes more system calls on Linux than before.

Making the jobs *required* for merging into `main` is a setting of the
repository, not part of a commit. Today `main` requires a review and no
check. The owner decides.

## 10. To verify

| Statement | When |
|---|---|
| `MoveFileExW` without the replace flag refuses any existing destination and allows a change of case | step 2, Windows CI |
| Copying onto a hard link empties the file on Windows | step 2, Windows CI |
| The Windows CI runner may create symbolic links | step 2 |
| How many clippy findings Windows has | step 1 |
| Whether the Python tests pass on Windows | step 0 |
| What SMB, SFTP and memory do in the two new checks | step 6 |

## 11. Review

One independent review, 16 findings. All changed the plan.

| # | Finding | Change |
|---|---|---|
| 1 | The steps left CI red between the tests and the fixes | Test and fix are one commit, before the move |
| 2 | Contradicted `DST_PLAN.md` 8.6 without saying so | Decided in section 8 |
| 3 | The new rename lost std's retry and long paths | Section 5, with a limit on its size |
| 4 | The rename contract was false for the move across devices | `sys` holds primitives; the composite has its own guarantees |
| 5 | Identity ignored the volume | Contract, defect and test added |
| 6 | Contract rows without a test; no comparison with Python on Windows | Tests added; step 0 sets up fsspec |
| 7 | One failing test would have met criterion 4 | One wrong implementation per row |
| 8 | The Windows wheel job was also allowed to fail | Step 0; clippy is a step of its own |
| 9 | A download was planned that is not needed | Section 6, measured |
| 10 | Wrong count of `cfg` sites; some missing in the contract | Corrected; rows added; local shares the positional I/O |
| 11 | The list of intended differences was incomplete and private | Extended and moved to the testkit |
| 12 | A directory link became a file link | Defect and test added |
| 13 | The lint's scope was undefined | `fsfast-local/src` only, failing |
| 14 | The conformance check had no rule to check | The rule goes into core first |
| 15 | The cost could not be measured as planned | System call counts |
| 16 | File names swapped | Corrected |
