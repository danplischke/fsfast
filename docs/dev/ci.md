# Continuous integration

Workflows live in `.github/workflows/`:

* `ci.yml`: every push to `main`, every pull request, and manual runs.
* `bench.yml`: nightly macro benchmarks, and manual runs with a choice of profile.
* `windows-quick.yml`: the tests of one crate on Windows, started by hand.

Helper files:

* `.github/scripts/ci-services.sh` starts the test services on a runner,
  the FTP servers of `scripts/ftp-services/run.sh` among them.
* `.github/requirements-test.txt` pins the Python test dependencies.
* `bench/` holds the benchmark harness (see `bench/README.md`).

## Rust toolchain

The Rust toolchain is pinned, so a new stable release (with new clippy lints,
deprecations or rustfmt changes) cannot silently break CI, and so CI and local
builds use the same compiler:

* `rust-toolchain.toml` at the repository root sets `channel = "1.100.0"` with
  the `rustfmt` and `clippy` components. rustup reads it for every `cargo`
  call in the tree, so local builds, `maturin develop` and the CI jobs all use
  that version (rustup installs it on first use).
* The workflows pin the same version in a workflow-level `RUST_TOOLCHAIN`
  variable (`ci.yml` and `bench.yml`). Every `dtolnay/rust-toolchain@master`
  step installs `toolchain: ${{ env.RUST_TOOLCHAIN }}`, and the wheel builds
  pass it to `PyO3/maturin-action` as `rust-toolchain` (the manylinux
  containers also see `rust-toolchain.toml` through the mounted checkout).
* The `fmt` job first checks that `rust-toolchain.toml` and both
  `RUST_TOOLCHAIN` values agree, and fails with an annotation otherwise.
* The workspace MSRV (`rust-version` in the root `Cargo.toml`
  `[workspace.package]`) is 1.95 (`AtomicU32::try_update`, which clippy
  requires instead of the deprecated `fetch_update`). clippy's
  `incompatible_msrv` lint reports any API newer than it. Keep it at or
  below the pinned toolchain (docs/PLAN.md: stable minus 2).

The non-blocking `latest-stable` job runs `cargo fmt --check` and the two
clippy commands on the latest stable release (`RUSTUP_TOOLCHAIN=stable`
overrides the file). It has `continue-on-error: true`, so a new lint shows up
as a failed job without failing the workflow: that is the signal to bump.

### Bumping the toolchain

1. Change `channel` in `rust-toolchain.toml` and `RUST_TOOLCHAIN` in
   `.github/workflows/ci.yml` and `.github/workflows/bench.yml` to the new
   version (an exact `1.x.y`, never `stable`).
2. Locally (rustup picks up the new version from the file):
   `cargo fmt --all`,
   `cargo clippy -j 2 --workspace --all-targets --locked --keep-going -- -D warnings`,
   `cargo clippy -j 2 -p fsfast-cli --no-default-features --features local,memory --all-targets --locked -- -D warnings`
   and `cargo test -j 2 --workspace --locked`. Fix the warnings properly
   (prefer the replacement clippy suggests over `#[allow]`).
3. If a fix needs an API newer than the MSRV, raise `rust-version` in the root
   `Cargo.toml` and say so in the change.
4. Check the `latest-stable` job of the last run first: it shows what the bump
   will need.

## ci.yml jobs

| job | runner | what it runs |
|---|---|---|
| `fmt` | ubuntu-latest | checks that `rust-toolchain.toml` and the workflows' `RUST_TOOLCHAIN` agree, then `cargo fmt --all --check` |
| `clippy` | ubuntu-latest | `cargo clippy --workspace --exclude fsfast-sim --all-targets --locked -- -D warnings` (production features: fsfast-sim switches on fsfast-core's test-only `sim` feature for every crate of a `--workspace` invocation), `cargo clippy -p fsfast-sim` (feature `sim`), then `fsf` with only `local,memory` (feature-gating check), the blocking `release features exclude sim` check (`scripts/dst/release-features.sh`: the wheel and `fsf` must not compile the simulation hooks), then the **warn-only** `dst-lint` step (`scripts/dst/lint.sh --clippy`: determinism-contract grep lint, shared-state site list, clippy with `scripts/dst/clippy.toml`; see `docs/dst/contract.md`) |
| `latest-stable` | ubuntu-latest | **non-blocking** (`continue-on-error`): `cargo fmt --all --check` and both clippy commands on the latest stable Rust instead of the pinned toolchain, as an early warning for the next bump |
| `test` | ubuntu-latest | `scripts/forgecheck.sh spec check` and `lint` (specification coverage and source lints; the script pins the forgecheck commit and builds it on first use), then `cargo test --workspace --exclude fsfast-sim --locked` (production features) with no `FSFAST_TEST_*` set: every service-backed test must print a skip message and pass; then `cargo test -p fsfast-sim`; then the core and engine unit tests with the test-only `sim` feature (the determinism seams' simulation hooks) |
| `native-client` | ubuntu-latest | `scripts/http-native-tests.py` on `fsfast-http-transport`, `fsfast-http`, `fsfast-s3`, `fsfast-gcs` and `fsfast-azure`: their tests with `FSFAST_HTTP_CLIENT=native`, except those listed in `scripts/http-native-excluded.txt`, which must fail (a listed test that passes fails the job). The test services are started as in `services`, so that the service-backed tests run natively too. `os-tests` runs the same script on `fsfast-http-proto` and `fsfast-http-transport` after its tests |
| `services` | ubuntu-latest | starts all test services in the runner, then runs `cargo test --workspace --exclude fsfast-sim` again with the services, runs the SFTP public-key auth tests as root, builds the extension (`maturin develop --release`), runs `pytest tests/python`, the harness tests (`bench/test_bench.py`, `tests/compliance/test_runner.py`) and the abstract compliance suite (`tests/compliance/run.sh abstract`), and runs a tiny `fsf bench` on every service (the bench JSON and the compliance reports are uploaded as artifacts) |
| `wheels` | see the next table | builds the abi3 wheel with `PyO3/maturin-action`, installs it in a clean environment, runs `pytest tests/python` against it, and uploads it |
| `sdist` | ubuntu-latest | `maturin sdist` |

### Wheel matrix

| name | runner | target | notes |
|---|---|---|---|
| linux-x86_64 | ubuntu-latest | x86_64, manylinux_2_28 | built in maturin-action's manylinux container |
| linux-aarch64 | ubuntu-24.04-arm | aarch64, manylinux_2_28 | GitHub's native arm64 runner, so the wheel is tested on the machine that built it (no QEMU) |
| macos-universal2 | macos-latest (arm64) | universal2-apple-darwin | one wheel for arm64 and x86_64; tested on arm64 |
| windows-x64 | windows-latest | x64 | a failure fails the workflow, as on the other systems |

What is special about Windows:

* `aws-lc-sys` (rustls and fsfast-ssh go through aws-lc-rs) needs CMake and NASM there. The `prebuilt-nasm` feature, enabled through fsfast-gcs, covers NASM.
* The service-backed tests (SMB, SFTP, the object stores) run on Linux only. On Windows and macOS `os-tests` runs all tests that need no service, with the comparisons against the installed reference implementations.
* `scripts/gate.sh` checks the crates without C dependencies for Windows (`cargo check`, tests included) when a rustup toolchain has the target `x86_64-pc-windows-msvc`, and says so when it skips that.
* Parts of `tests/python` assume POSIX (fork, FIFOs, `SIGALRM`); those tests are skipped where the feature does not exist (`hasattr(os, "fork")`, `hasattr(signal, "setitimer")`, ...). The async completion queue needs `loop.add_reader`, which the Proactor loop lacks: async calls fall back to `call_soon_threadsafe` there.
* fsfast-local mirrors what CPython itself returns on Windows, because fsspec's local filesystem is a thin layer over it: `info(path)` reads `ino`/`nlink` from the file (`os.stat`) while `ls`/`find` entries report 0 for both (`DirEntry.stat()` has neither), a symlink's mode keeps a directory's execute bits (`0o120777`), `destination` keeps the `\\?\` prefix of `os.readlink`, opening a directory as a file is `PermissionError` (Errno 13), and removing a directory symlink works (`os.remove`). Python tests that check a POSIX-only value branch on `os.name` (the stripped `C:/...` spelling of error filenames, `os.linesep` in text mode, names NTFS cannot store).
* Unix-only Rust code is behind `cfg(unix)` with a Windows counterpart (local positional reads, `touch`, ssh-agent over the OpenSSH named pipe, Win32 error codes passed to Python as `OSError`'s `winerror`). Check it without a Windows machine with `cargo clippy -p fsfast-py --features extension-module --target x86_64-pc-windows-msvc -- -D warnings` (rustup target `x86_64-pc-windows-msvc`). The aws-lc C build cannot cross-compile from Linux; for a `check`/`clippy`, point `CC_x86_64_pc_windows_msvc` and `AR_x86_64_pc_windows_msvc` at stub scripts that just create their output files.

The macOS wheel job is the only place where forked children run on macOS. Note for code on the sync-call path: Rust's `std::thread::park` is not fork-safe there (it sleeps on a libdispatch semaphore whose Mach port does not survive `fork()`, and the child dies with `SIGTRAP`), which is why the sync executor in `crates/fsfast-py/src/runtime.rs` parks on its own mutex and condition variable.

When a backend is known not to build on Windows, give that matrix entry `args: --release --locked --out dist --no-default-features --features extension-module,local,memory,...`. No such case is known yet.

All wheels are abi3 for CPython 3.10 and later, through PyO3's `abi3-py310` feature in `crates/fsfast-py`. One wheel per platform covers every supported Python. The wheels are tested with Python 3.13.

### Caching

`Swatinem/rust-cache@v2` caches `~/.cargo` and `target/`:

* Each job type (`clippy`, `test`, `native-client`, `services`, `bench`) has its own key, because their build profiles and features differ.
* Caches are only saved from `main` (`save-if`), so pull requests restore them but do not evict each other's.
* `CARGO_INCREMENTAL=0` and `CARGO_PROFILE_{DEV,TEST}_DEBUG=line-tables-only` keep the cache and the runner's disk usage small. Incremental state does not help a fresh checkout.

maturin-action builds the wheels without a cache. Each wheel is one release build of the whole extension.

## The services job

### Reusing scripts/test-services.sh

The job reuses `scripts/test-services.sh` unchanged, so CI and development machines run the same service configuration:

* the same RustFS, fake-gcs-server and Azurite containers;
* the same `smb.conf`, with the `data` share (signing mandatory) and the `enc` share (encryption required);
* the same `sshd_config`;
* the same user, `fsfast` / `fsfastpw`.

The script works on `ubuntu-latest`:

* it only needs `docker`, which the runner has, plus `smbd`, `smbpasswd` and `sshd`, which are installed from apt;
* it needs root for `useradd`, `chpasswd`, binding port 445 and starting sshd, which the runner gets through password-less `sudo`.

A separate CI variant of the script was not needed.

### The optional group `web`

`scripts/test-services.sh start web` starts HTTP servers and forward proxies that are not ours, for the HTTP client (group L of `docs/phases/http-client-plan.md`): nginx, Caddy, nghttpd, squid and Envoy (an HTTPS proxy that speaks HTTP/2). A bare `start` never starts them, no CI job does yet, and `stop web` removes these containers, their network and nghttpd only. They listen on 127.0.0.1; the ports are at the head of the script.

* `env web` prints `FSFAST_TEST_WEB_*` for the services that are up, and the test CA (`FSFAST_TEST_WEB_CA`), which the first start makes with `openssl`. `*_PROXIED` is the URL under which a server is reached through the proxies: they run in containers, where 127.0.0.1 is not the host.
* Images are pinned by the digest of their multi-architecture index. To update one, change tag and digest together: `docker buildx imagetools inspect <name>:<tag>`.
* squid has no official image; the script uses Canonical's `ubuntu/squid`. nghttpd has none at all and runs on the host from the system's package (Ubuntu: `nghttp2-server`), so the proxies in the containers cannot reach it. Without the package `start web` starts the others and ends with an error; `start web nginx caddy envoy squid` leaves nghttpd out.

### What ci-services.sh adds

`.github/scripts/ci-services.sh` wraps the script and adds only what a fresh runner needs:

1. Under GitHub Actions only:
   * It installs `samba` and `openssh-server`.
   * It stops and disables the distribution's `smbd`/`nmbd` units. The samba package starts them on port 445, and `test-services.sh start` leaves any port that is already listening alone, so without this step the tests would talk to the distribution's Samba, which has no `fsfast` user or shares.
   * It pre-pulls the three images.
2. It runs `sudo test-services.sh start`. It waits until every port listens and the three HTTP services answer. RustFS takes a few seconds after the port opens.
3. It appends the `scripts/test-services.sh env` settings (`FSFAST_TEST_*`, `NO_PROXY`) to `$GITHUB_ENV`, so later steps see them as they would after `eval "$(scripts/test-services.sh env)"`.

Outside GitHub Actions the wrapper skips step 1. What remains is safe on a shared development machine: `start` never touches a running service, and the wrapper prints the settings with the secrets masked instead of exporting them.

### Python environment for this job

The job also creates `.venv` from `.github/requirements-test.txt`, as in development. It sets these variables:

* `FSFAST_TEST_FSSPEC_PYTHON=.venv/bin/python` for the differential tests against s3fs, gcsfs, adlfs, smbprotocol, paramiko and sshfs;
* `FSFAST_TEST_MOTO=1` for the S3 tests against `moto_server` from the venv.

The steps run in this order, so the services do not compete with the compiler for the runner's cores:

1. Build the test binaries.
2. Start the services.
3. Run the tests.

## bench.yml

The benchmark workflow runs nightly and on demand. It takes two inputs: a profile (`tiny`, `default` or `large`) and a list of targets. Each run does the following:

1. Builds `fsf` in release mode and starts the services with `ci-services.sh`.
2. Runs `bench/run.py`, which runs `fsf bench --json` once per target.
3. Compares the result with the trailing median of up to 20 earlier runs, which are kept in the Actions cache (`bench/compare.py --history`, 5% threshold).
4. Uploads the JSON as an artifact.

Shared runners are noisy, so the comparison step is `continue-on-error`. It reports regressions without failing the workflow. docs/PLAN.md §8.3 asks for a hard gate on dedicated runners. To get one, point `runs-on` at a self-hosted runner and drop `continue-on-error`.

## windows-quick.yml

Runs the tests of one crate, or those whose name contains `filter`, on a Windows runner. Use it to try a change on real Windows without waiting for all of CI:

```bash
gh workflow run windows-quick.yml --ref <branch> -f crate=fsfast-local -f filter=rename
```

It fails when no test ran. It reads the build cache of `os-tests` and does not write it. A pull request that changes the workflow file runs it for `fsfast-local`. Microsoft's Windows container images are no alternative on macOS or Linux: they need a Windows host.

## The fsf CLI in CI

`crates/fsfast-cli` builds the `fsf` binary on every backend crate. Each backend is a default-on cargo feature. The commands are:

* `ls`, `info`, `find`, `cat`, `cp`, `rm`, `mkdir` and `protocols` for manual use;
* `bench` for the workloads.

Run `fsf --help` and `fsf bench --help` for the full syntax. A few points matter for CI.

Locations:

* A location is a URL whose protocol is compiled in, or a local path.
* The path the backend sees is the backend's own fsspec `_strip_protocol` of the URL.
* Options inferred from the URL (SMB/SFTP host, port and credentials; the Azure account) come from the backend's `_get_kwargs_from_urls`. If one of them is also given with `--opt` and the values differ, `fsf` reports an error, as `fsspec.url_to_fs` does.

Options:

* Options use the reference implementation's names and are checked strictly by each backend's `from_options`.
* They are given as repeated `--opt [PROTO:]KEY=VALUE`. A VALUE that is a JSON number, bool, null, object or array is read as JSON, and `KEY:=JSON` forces JSON.
* Defaults come from three places, with later ones overriding earlier ones:
  * `--test-services`, which maps the `FSFAST_TEST_*` settings to each backend's options;
  * `FSF_OPTS`, a JSON object;
  * `FSF_OPTS_<PROTO>`, a JSON object for one protocol.
* Unscoped options apply to the network backends of a command, not to `file` or `memory`.

Exit codes are 0 for success, 1 for an error, 2 for a usage error, and 130 for a benchmark interrupted with Ctrl-C (the benchmark prefix is still removed).

`crates/fsfast-cli/tests/cli.rs` has two kinds of tests:

* Tests that always run: a tiny bench of every workload against `memory://` and a temporary local directory, a cross-backend W7 (memory to local), cleanup after SIGINT, the manual commands, and the exit codes.
* Tests that need services: a bench against S3, GCS, Azure, SMB and SFTP, and an S3 `cp` round trip. These run when the `FSFAST_TEST_*` variables are set, which they are in the `services` job.

## Validating the workflows locally

GitHub Actions cannot run here. The workflows were checked as follows.

### Workflow syntax

* `python -c 'import yaml; yaml.safe_load(...)'` parses both workflow files.
* `actionlint` (from `uv pip install actionlint-py`) reports nothing. shellcheck (`shellcheck-py`) was on its `PATH`, so the embedded `run:` scripts were checked too.
* `shellcheck` passes on `.github/scripts/ci-services.sh` and `scripts/test-services.sh`.

### Job commands

Each job's commands were run locally on the 4-core development machine with `-j 2`:

* `fmt`: `cargo fmt --all --check` passes for every crate this work touched. When this was written it failed only on files another engineer was editing at the same time (`crates/fsfast-py/src/ext.rs`).
* `clippy`:
  * `cargo clippy -j 2 --workspace --all-targets --locked -- -D warnings` passes.
  * `cargo clippy -p fsfast-cli --no-default-features --features local,memory --all-targets -- -D warnings` passes.
* `test`: `cargo test -j 2 --workspace --locked` with no `FSFAST_TEST_*` variables set passed: 81 test targets, 967 tests, 0 failures. Every service-backed test skipped cleanly.
* `services`:
  * `.github/scripts/ci-services.sh` ran in its non-Actions mode against the already running shared services.
  * `cargo test -p fsfast-cli` passed with the services exported (`eval "$(scripts/test-services.sh env)"`), all 13 integration tests including the five live benches and the S3 `cp` round trip.
  * `python bench/run.py --fsf target/debug/fsf --profile tiny --targets all` completed every workload on memory, local, S3, GCS, Azure, SMB (both shares) and SFTP, and cleaned up after itself.
  * `bench/compare.py` was checked with an identical baseline (no regression) and with a document whose MB/s values were halved (regressions reported, exit status 1).
* `wheels`, `sdist` and `bench.yml`: not run. The commands are the standard maturin-action ones, and `maturin develop --release` was exercised in the services path.

### Never exercised on a real runner

* the apt install and stopping the distribution's `smbd`;
* Docker pulls;
* the manylinux, macOS and Windows wheel builds.

The first run on GitHub may need small fixes in those steps.
