# fsfast — engineering conventions

fsfast is a Rust engine for fsspec filesystems, exposed to Python as drop-in
replacements. **Read `docs/PLAN.md`** for the architecture and priorities; this
file is the day-to-day contract.

## Layout
- `crates/fsfast-core` — the backend contract: `FileSystem`, `ReadHandle`,
  `WriteHandle` (`src/fs.rs`), `FileInfo`, `Error`/`ErrorKind`,
  `OptionReader`, `ByteRange`/`coalesce_ranges`. **Read `src/fs.rs` before
  implementing or calling a backend.** Changing core is a cross-cutting
  decision: prefer adding to your own crate; if core truly must change, keep it
  backwards compatible and say so in your report.
- `crates/fsfast-engine` — shared performance machinery (retry/backoff,
  adaptive concurrency, memory budget, parallel ranged reads, readahead file
  reader, concurrent part uploader, stats).
- `crates/fsfast-testkit` — backend conformance suite every backend must pass.
- `crates/fsfast-<backend>` — one crate per backend (`local`, `memory`,
  `http`, `s3`, `smb` + `smb-proto`, `sftp`, ...). `fsfast-http-transport` is
  the shared HTTP client for all HTTP-based backends. `fsfast-ssh` is our
  own SSH client (transport, key exchange, keys, authentication, channels)
  under `fsfast-sftp`; `fsfast-deflate` is our DEFLATE/zlib/gzip codec.
- `crates/fsfast-py` — PyO3 extension module `fsfast._core`;
  `python/fsfast/` — thin fsspec-compatible Python classes.
- `scripts/test-services.sh` — local S3 (RustFS container), Samba, sshd.
- `scripts/forgecheck.sh` (pinned [forgecheck](https://github.com/danplischke/forgecheck),
  configured in `forgecheck.toml`) + `spec-coverage/` — the
  specification-coverage gate and its requirement rows;
  `docs/resource-ledger.tsv` — gated counters; `scripts/gate.sh` — the local
  gate. See the sections below.

## Backend crate conventions
- Public type `<Name>FileSystem` implementing `fsfast_core::FileSystem`, with
  `pub fn from_options(opts: fsfast_core::Options) -> fsfast_core::Result<Self>`
  that reads options through `OptionReader` and calls `finish()` (unknown
  options are errors). **Option names match the reference fsspec
  implementation** (s3fs, gcsfs, adlfs, fsspec's built-in smb/sftp/http/local)
  so `storage_options` dicts carry over unchanged.
- `protocols()` returns the fsspec protocol names.
- Paths, `FileInfo.name` and the `FileInfo.extra` keys follow the **reference
  implementation exactly** (e.g. s3fs `ETag`/`LastModified`/`StorageClass`).
  The reference sources are installed: `.venv/lib/python3.13/site-packages/`
  (`fsspec/implementations/*.py`, `s3fs/`, `smbclient/`, `smbprotocol/`,
  `paramiko/`, `sshfs/`). Read them instead of guessing.
- Map every native failure to the most precise `ErrorKind`, attach the native
  code as a `Detail`, and set the path when known.
- Never block the async runtime: blocking syscalls go through
  `tokio::task::spawn_blocking`/`tokio::fs`. Handles must support concurrent
  `read_at` calls.
- Reuse `fsfast-engine` for retries, concurrency limits, parallel reads and
  part uploads instead of re-implementing them.
- Performance is a feature: avoid needless copies (`Bytes::slice`, write
  payloads straight into one buffer), pipeline requests, use the protocol's
  batching/compounding. Comment non-obvious performance decisions.

## Testing
- Unit tests live in the crate. Integration tests go in `tests/` and are
  **gated on environment variables**: if the variables are unset, print a skip
  message and return (a plain `cargo test` must pass without services).
- Test services are normally already running. Load their settings with
  `eval "$(scripts/test-services.sh env)"`. Check services with `scripts/test-services.sh status`
  before assuming it is down; only run `scripts/test-services.sh start` if it
  really is down, and never stop services (other engineers share them).
  - S3: `$FSFAST_TEST_S3_ENDPOINT` (RustFS), key/secret in env.
  - SMB: Samba on 127.0.0.1:445, shares `data` (signing mandatory) and `enc`
    (encryption required), user `fsfast` / `fsfastpw`.
  - SFTP: OpenSSH on 127.0.0.1:2222, user `fsfast` / `fsfastpw`.
  - GCS: fake-gcs-server on `$FSFAST_TEST_GCS_ENDPOINT` (http, no auth).
  - Azure: Azurite blob service, `$FSFAST_TEST_AZURE_*` (no ADLS Gen2/DFS).
  - Foreign web servers and proxies (nginx, Caddy, Envoy; optional, only by
    `start web`): `eval "$(scripts/test-services.sh env web)"` sets
    `FSFAST_TEST_WEB_*`; `stop web` stops this group alone.
  - `scripts/test-services.sh status` shows what is listening; `start` only
    starts services that are down, so it is always safe to run.
- Local services need `NO_PROXY=127.0.0.1,localhost` (outbound HTTPS goes via
  a proxy configured in `HTTPS_PROXY`). HTTP clients must honour
  `HTTP(S)_PROXY`/`NO_PROXY`.
- Every backend runs the `fsfast-testkit` conformance suite in an integration
  test.
- Python: the virtualenv is `.venv` (`. .venv/bin/activate`); it has maturin,
  fsspec, s3fs, smbprotocol, paramiko, sshfs, pytest, hypothesis, moto.

## Build hygiene (several engineers work in this tree at once)
- **The root `Cargo.toml` is owned**: it holds the members, the workspace
  lints and the profiles, and it changes only in a change made for that
  purpose (a new crate, a lint, a measured profile setting), never as a side
  effect of backend work. Add dependencies to your crate's `Cargo.toml` (use
  `x.workspace = true` for deps already in `[workspace.dependencies]`).
- **Workspace lints** (`[workspace.lints]`: `missing_docs`, no `unsafe`, no
  `unwrap`/`expect`/panicking indexing outside tests) apply to crates whose
  manifest says `[lints] workspace = true`. Every new crate takes them. An
  existing crate has an empty `[lints]` table until it is moved over, in a
  change of its own that fixes what the lints report; do not add new
  `unwrap`s to production code in the meantime.
- Build and test **only your crates**: `cargo test -p fsfast-<name>`,
  `cargo clippy -p fsfast-<name> --all-targets -- -D warnings`. If another
  crate is temporarily broken, do not touch it.
- **Do not commit or push**; the orchestrator commits.
- Only edit files in the crates/directories your task names. Do not create
  files outside them except where the task says so.
- Edition 2024, `cargo fmt`, clippy clean, `tracing` for logs, doc comments on
  public items. No `unsafe` without a `// SAFETY:` comment.
- Machine: 4 cores, 15 GB RAM. Avoid running more than one heavy build at a time
  from a single task.
- Before reporting work as done, run `scripts/gate.sh <your crates>`: format
  check, the specification-coverage check, forgecheck's source lints, clippy
  and the tests of those crates. Report failures with their output; never report "done" on red.

## Specification coverage
Protocol behaviour is implemented against the specification's text, and each
requirement we implement has a test that exists because of it and cites it.

- **Documents** are registered in `spec-coverage/documents.tsv` (name, path of
  the plain text, source). **Rows** live in `spec-coverage/<name>.tsv`: an ID
  `<name>:<section>:<n>`, a verbatim quote, a status (`tested`, `planned`,
  `not-applicable`, `deviation`) and a note. A row that is not `tested` says
  why in its note; a `deviation` names the evidence (a real server's
  behaviour) and the test that pins what we do instead.
- **Never write a row from memory.** Open the text and copy the quote. The
  check rejects a quote that does not occur exactly once, as whole words, in
  the cited section: that is what stops an invented or misremembered
  requirement. If the text is not in the tree, say so instead of guessing.
- **Tag tests** with the IDs they prove, directly above the test, followed
  by the human-readable citation:

  ```rust
  // spec: RFC9110:14.1.2:3
  // RFC 9110, 14.1.2 "Byte Ranges": a suffix longer than the representation
  // selects all of it.
  #[tokio::test]
  async fn long_suffix_ranges_read_the_whole_file() { … }
  ```

  Behaviour no specification defines (fsspec compatibility, a service's
  observed behaviour) is tagged `// spec: none` with a line saying where the
  expectation comes from. Python tests use `# spec:`.
- **A protocol change comes with its rows**: the step that implements or
  fixes a section extracts that section's requirements (every MUST, SHOULD
  and MAY, every field of a message, every stated limit), and each is
  `tested` or says why not. Cloud APIs without a frozen specification (S3,
  GCS, Azure) are covered by `// spec: none` tests against the emulators and,
  where behaviour is in doubt, a run against the real service.
- `scripts/forgecheck.sh spec check` (in `scripts/gate.sh`) fails on a rejected
  quote, a `tested` row without a test, a tag with an unknown ID, and a tag
  that is not above a test. Codes `SC001`-`SC013`, from forgecheck.

## Resource accounting
Being the fastest is a property that has to be kept, so the cost of an
operation is recorded and gated.

- `docs/resource-ledger.tsv` records **deterministic counters** per
  operation: requests on the wire, bytes asked for per byte delivered,
  allocations. A test measures the counter and calls
  `fsfast_testkit::ledger::gate(key, value)`; it fails when the value differs
  from the row (`CountingAllocator` counts allocations; keep such a test
  alone in its test binary).
- A change that makes a counter grow changes the row in the same commit, and
  the commit message says: what grew and by how much, what the growth buys,
  which cheaper approach was considered and why it does not work here
  ("it was simpler" is not a reason), and whether the cost is paid always or
  only when the feature is used.
- A new read, write or listing path gets a row for its request count before
  it is called done. Timings are not gated (they are noise on shared
  machines); they go in `docs/BENCHMARKS.md`.
- State measurements honestly: machine, build profile, input, number of
  runs. A number that was not measured is called an estimate.

## Benchmarks
- "Fastest" is a claim about the fastest alternative, not about the fsspec
  reference implementation. **Every benchmark added to `bench/` or quoted in
  `docs/BENCHMARKS.md` includes the strongest real competitor** for that
  backend next to the reference, on the same input and machine. Being slower
  than one needs a line in the results that says so and a note in
  `docs/PLAN.md` naming what would close the gap.
- Loopback emulators measure CPU and request overhead, not networks: a claim
  about a cloud backend needs a run against the real service or under a
  `bench/netem` profile, and says which.

## Operating systems
- fsfast ships wheels for Linux, macOS and Windows, so code and tests must
  hold on all three. Do not hard-code a platform's numbers or behaviour in a
  test: take errno values from `libc`/`rustix`, and where systems really
  differ, branch on `cfg!(target_os = ...)` and say in a comment what each
  system does.
- CI runs the tests on Linux and macOS and builds and tests on Windows
  (`os-tests` in `.github/workflows/ci.yml`). A test that can only run on one
  system is `#[cfg(...)]`-gated with the reason.

## Phase gate
An effort larger than one backend or one week (a new subsystem, a rewrite, a
new verification tier) starts with a plan, not with code:

1. A planning agent writes `docs/phases/<name>-plan.md`: scope and what is
   out of scope, the specification sections and their rows, the test list
   (written before the design), the ledger rows it will add or change, the
   alternatives considered, and exit criteria that can be measured.
2. A second, fresh agent that did not write the plan reviews it for what is
   wrong: missing cases, tests that would pass on a wrong implementation,
   hidden costs, cheaper designs, scope creep. It gets the plan and the
   inputs, not an opinion of the plan.
3. Every finding changes the plan or gets a reason why it does not apply.
4. The user approves the plan before the first code.

A change of scope goes into the plan file first. At the end every exit
criterion is reported as met or not met, with evidence; an effort that
misses its own exit gate stops and goes back to the user instead of growing.
