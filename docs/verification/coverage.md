# Coverage: cargo-llvm-cov

This page is part of the formal + quality wave. It covers what is measured,
the CI jobs, the baseline, and the ten least-covered modules with notes.

## CI

`.github/workflows/coverage.yml` has two jobs:

| Job | When | What | Gate |
|---|---|---|---|
| `coverage (no services)` | every PR, push to main, manual | `cargo llvm-cov --workspace --exclude fsfast-sim --locked`. These are the tests from ci.yml's `test` job with no `FSFAST_TEST_*` variables set, so every service-backed test prints its skip message. | **Yes.** It fails if total line coverage is more than 2.0 points below `.github/coverage-baseline.txt`. |
| `coverage with live services (informational)` | push to main, manual (not PRs) | The same instrumented tests, run after `.github/scripts/ci-services.sh` starts RustFS, Samba, OpenSSH, fake-gcs-server and Azurite, with the moto and fsspec-differential variables from ci.yml's `services` job | No (`continue-on-error`, no floor) |

Both jobs upload `lcov.info`, the HTML report and `summary.json` as artifacts.
They also write a per-crate line/region table and the 10 lowest-covered files
to the job summary, using `.github/scripts/coverage-report.py`. The toolchain
is the pinned `RUST_TOOLCHAIN` with `llvm-tools-preview`. cargo-llvm-cov is
pinned to 0.9.4.

### Why the services variant exists but is not gated

The service setup is one script call that both jobs share
(`.github/scripts/ci-services.sh`), so reusing it costs little. The variant
shows what the integration tests add, which matters most in the backends whose
request paths only run against a server. See the table below: the SMB session
and handle code, SFTP `fs.rs`/`auth.rs` and S3 `extras.rs` sit at 0-10%
without services. Gating on it would tie every PR to five containers starting
reliably on a hosted runner, plus a second instrumented build (about 2x the CI
time of the plain job). So it runs on main as a trend signal. The tests are
built before the services start, as in ci.yml, using `cargo llvm-cov show-env`
plus plain `cargo test`.

### Scope

What is measured is production code. The reports pass
`--ignore-filename-regex '(crates/fsfast-(sim|chaos|testkit)/|fuzz/|fsfast-core/src/sim\.rs)'`
(the `COVERAGE_IGNORE` variable in the workflow), which leaves out the test
infrastructure: the simulator, the fault proxy, the conformance suite, the
fuzz targets and fsfast-core's simulation seam. fsfast-sim is also excluded
from the run itself. Like ci.yml, the run must not unify fsfast-core's
test-only `sim` feature into the production build, and the simulator's own
tests run in ci.yml. fsfast-py is included, even though most of its tests are
Python (pytest), because it is shipped code. Its number therefore understates
how well it is tested.

### Floor

`.github/coverage-baseline.txt` holds `line` and `region`. The job compares
the total **line** percentage against `line - 2.0`. When coverage rises by more
than 2 points, the job prints a notice suggesting the baseline be raised.
Lower the baseline only with a reason in the commit.

## Baseline (2026-12-10)

Measured locally with cargo-llvm-cov 0.9.4 and rustc 1.100.0, using the
working tree at the time. That included uncommitted fsfast-smb/smb-proto edits
from the concurrent Kani/TLA+ tracks. Debug info was off, as in CI.

```sh
cargo llvm-cov clean --workspace
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo llvm-cov -j 2 --workspace --exclude fsfast-sim --locked --no-report   # PASS (79 test binaries, 0 failures)
cargo llvm-cov report --ignore-filename-regex "$COVERAGE_IGNORE" --json --summary-only --output-path cov.json
.github/scripts/coverage-report.py cov.json --lowest 10 --baseline .github/coverage-baseline.txt
```

**Total: 77.32% lines (56,721), 76.01% regions (71,545).** Without the scope
filter, the same run gives 71.33% lines / 70.17% regions over 66,599 lines,
because the test-infrastructure crates are mostly unexecuted by their own
tests.

| crate | lines | line cover | regions | region cover |
|---|---:|---:|---:|---:|
| fsfast-azure | 4967 | 73.99% | 5852 | 72.30% |
| fsfast-cli | 3440 | 93.78% | 4611 | 92.13% |
| fsfast-core | 2062 | 60.81% | 2500 | 60.68% |
| fsfast-engine | 4151 | 95.74% | 5758 | 95.69% |
| fsfast-gcs | 4542 | 78.91% | 5620 | 77.47% |
| fsfast-http | 1597 | 92.36% | 1901 | 90.69% |
| fsfast-http-transport | 2265 | 92.58% | 2750 | 90.58% |
| fsfast-local | 1483 | 92.31% | 1935 | 88.22% |
| fsfast-memory | 1390 | 97.27% | 1886 | 97.56% |
| fsfast-py | 5823 | 54.56% | 7542 | 53.21% |
| fsfast-s3 | 7369 | 78.65% | 9110 | 75.23% |
| fsfast-sftp | 5931 | 68.08% | 7379 | 67.56% |
| fsfast-smb | 3963 | 39.69% | 4835 | 40.50% |
| fsfast-smb-proto | 7738 | 93.94% | 9866 | 90.75% |
| **total** | 56721 | **77.32%** | 71545 | **76.01%** |

On disk: the instrumented workspace build took about 3 GB in
`target/llvm-cov-target` with debug info off, and it was deleted afterwards.
The brief's suggested `--summary-only` single command was split into
`--no-report` + `report` so that the scope filter and the JSON summary use one
set of profiles.

## The 10 lowest-covered modules (no services)

These are files with at least 20 lines, in the gated scope, sorted by line
coverage.

| # | Module | Lines | Line cover | Why, and what would cover it |
|---|---|---:|---:|---|
| 1 | `fsfast-py/src/filesystem.rs` | 793 | 0.00% | The PyO3 `FileSystem` class. It is exercised only from Python (pytest in ci.yml's `services` job and the wheel jobs). Rust tests cannot call into it without an interpreter-hosted test harness. To measure it, build the extension with `cargo llvm-cov show-env` and run pytest; that is a candidate extension of the services variant. |
| 2 | `fsfast-smb/src/handle.rs` | 380 | 0.00% | Pipelined SMB read/write handles. They need an SMB session: covered by the live Samba tests (`tests/live.rs`, conformance), which skip without services. Note the TLA+ finding V-TLA-001 in this file. A mock-server unit test for `close`/`Drop` would be valuable. |
| 3 | `fsfast-s3/src/extras.rs` | 316 | 0.00% | s3fs-only extras (metadata, tags, ACLs, versioning). Only the moto/RustFS integration tests use them. A request-shape unit test against the in-crate mock transport would cover them without services. |
| 4 | `fsfast-core/src/localio/mem.rs` | 290 | 0.00% | `MemLocalIo`, the in-memory disk for deterministic simulation. Its users are fsfast-sim's tests, which run with feature `sim` outside the gated scope. Candidate for its own `#[cfg(test)]` unit tests in core. |
| 5 | `fsfast-sftp/src/ssh/auth.rs` | 281 | 0.00% | paramiko-order client authentication (keys, agent, password, keyboard-interactive). It needs an SSH server: covered by `tests/live.rs`, `key_auth.rs` and `private_sshd.rs` with services. |
| 6 | `fsfast-py/src/lib.rs` | 52 | 0.00% | Module init and registration for `fsfast._core`. Python-only, as in #1. |
| 7 | `fsfast-smb/src/client.rs` | 271 | 2.58% | Connection pool and session lookup. Live Samba only. |
| 8 | `fsfast-sftp/src/fs.rs` | 674 | 2.82% | `SFTPFileSystem` operations. Live sshd only (conformance, differential). |
| 9 | `fsfast-smb/src/lib.rs` | 430 | 3.26% | `SMBFileSystem` operations. Live Samba only (conformance, differential). |
| 10 | `fsfast-smb/src/session.rs` | 423 | 3.31% | NEGOTIATE/SESSION_SETUP/TREE_CONNECT, signing and encryption setup. Live Samba only. |

Next in line: `fsfast-smb/src/ops.rs` (9.93%), `fsfast-sftp/src/pool.rs`
(15.34%), `fsfast-smb/src/copy.rs` (23.83%), `fsfast-py/src/ext.rs` (28.06%),
`fsfast-py/src/file.rs` (30.89%).

### Observations

- The backends whose protocols are not HTTP (SMB, SFTP) are where the
  no-services gap is: they have no in-process fake server comparable to the
  HTTP mock transports that keep S3/GCS/Azure/HTTP at 74-92%. The SMB crate
  has a mock server in `src/tests.rs` (conn.rs is at 76%). Extending it to the
  session and handle layers is the cheapest large gain (about 1,900 lines at
  0-10%).
- fsfast-core is at 60.8%. The rest is mostly `fs.rs` default trait methods
  (38%), the `clock`/`entropy` seams (31-35%; their sim branches are
  test-only) and `localio/mem.rs` (sim-only). Backends override most default
  methods, so the defaults only run for backends that do not.
- fsfast-engine (95.7%) and fsfast-smb-proto (93.9%) are well covered. The
  mutation baseline (docs/verification/mutants.md) measures whether those
  tests also check results, not just execute lines.
