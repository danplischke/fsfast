# The determinism contract

fsfast is tested by deterministic simulation (`docs/DST_PLAN.md`): a whole
world (clients, simulated servers, network, disk) runs on one thread under a
paused tokio clock, driven by one seed. For a seed to reproduce, fsfast's own
code must not consult anything the simulator does not control: the real
clocks, unseeded random generators, the process id, the environment, real
files and sockets, real threads, tokio's own task spawning, or process-wide
state. This page is the contract production code follows, the API it uses
instead, and the tooling that checks it. The rules are DST_PLAN section 4.2;
the seam mechanics are section 4.3.

Status (Phase 0): the five seams exist in `fsfast-core`, core and the engine
use them, and the checks run in **warn-only** mode. Other crates are
converted in the phase that lands their simulated world (section 12); a
crate becomes deny-level in that same change.

## The rules

| Rule | Do not use (outside a seam) | Use instead |
|---|---|---|
| Monotonic time | `std::time::Instant` (`Instant::now`) | `tokio::time::Instant` / `fsfast_core::clock::monotonic_now()` (virtual under the paused clock) |
| Wall-clock time | `SystemTime::now()` | `fsfast_core::clock::wall_now()` |
| Randomness | fastrand's global functions, `getrandom`, `aws_lc_rs::rand`, `rand::rng()`, `RandomState::new()` as a random source | `fsfast_core::entropy::{u64, u64_in, fill, fill_secure}` |
| Process identity | `std::process::id`, `getuid`, `/etc/passwd` | values injected through the options struct (user, home); the entropy seam for unique names |
| Environment | `std::env::var`, `var_os`, `vars` | the backend's environment seam (`EnvFn`, `GcsEnv`, ...), read once in `from_options` |
| Network connect | `tokio::net::TcpStream::connect`, `lookup_host` | the backend's connector seam |
| Local files | `std::fs`, `tokio::fs` | `fsfast_core::localio` (or `fsfast-local` through its `Sys` trait) |
| Threads | `std::thread::spawn`, `tokio::task::spawn_blocking` | `fsfast_core::blocking::{blocking, blocking_deferrable, spawn_blocking, spawn_thread}` |
| Task spawn | `tokio::spawn`, `Handle::spawn`, `JoinSet::spawn` | `fsfast_core::task::{spawn, spawn_on, spawn_into}` (and `AbortOnDrop::spawn`, which uses it) |
| Ordering | iterating a default-hashed `HashMap`/`HashSet` where order matters | `BTreeMap`/`BTreeSet`, or sort before acting |
| `select!` | unbiased `tokio::select!` where the branch order is observable | `biased;`, or a `// dst: order-independent` comment saying why order does not matter |
| Global state | process-wide statics that affect behaviour or appear in names, ids or on the wire | per-instance state |
| Fork safety (`fsfast-py` sync-call path) | `std::thread::park` and anything built on it (`mpsc` blocking receive, contended `Once`) | the bridge's own mutex-and-condvar waker through `crate::sync` |

Test code (`#[cfg(test)]`, `tests/`, `benches/`) is exempt: it may use real
clocks and real files on purpose.

## The seams

All five live in `fsfast-core` and are additive: nothing in the existing API
changed. Each function mirrors the call it replaces (same arguments, same
error type), so converting a call site is a change of path.

| Module | Production code calls | Replaces | Simulator hook (feature `sim`) |
|---|---|---|---|
| `clock` | `wall_now()`, `monotonic_now()` | `SystemTime::now()`, `Instant::now()` | `WallClock` (`install_wall_clock`); `VirtualWallClock` follows tokio's paused clock with a settable skew |
| `entropy` | `u64()`, `u64_in(range)`, `fill(buf)`, `fill_secure(buf)` | fastrand globals; `getrandom::fill` | `EntropySource` (`install_source`); `SeededEntropy` is a SplitMix64 stream that counts its draws |
| `task` | `spawn(fut)`, `spawn_on(&handle, fut)`, `spawn_into(&mut set, fut)`, `wrap(fut)` | `tokio::spawn`, `Handle::spawn`, `JoinSet::spawn` | `SpawnHook` (`install_spawn_hook`): sees each spawn with its source location (per-world task ordinals) and may return a `PollGate` that delays polls (poll perturbation, panic at poll N) |
| `blocking` | `blocking(f)`, `blocking_deferrable(f)`, `spawn_blocking(f)`, `spawn_thread(f)` | `tokio::task::spawn_blocking`, `std::thread::spawn` | `BlockingHook` (`install_hook`): receives each closure as a `BlockingJob` (run it anywhere, inline, later, or drop it: a dropped job is `ErrorKind::Cancelled`, as when the pool shuts down; panics reach the awaiting future) |
| `localio` | `open`, `create`, `OpenOptions::open`, `read`, `read_to_string`, `write`, `remove_file`, `rename`, `metadata`, `create_dir_all`, `File` (tokio `AsyncRead`/`AsyncWrite`/`AsyncSeek`, `metadata`, `set_len`, `sync_all`), `localio::sync::{read, read_to_string, metadata}` | `tokio::fs::*`, `std::fs::*` | `LocalIo` + `LocalFile` (`install`); `MemLocalIo` is an in-memory disk with a fault hook (fails any operation before its effect; doubles as an observer), yield points (every operation is a cancellation point) and a short-read/short-write cap |

`fsfast_core::sim::Hooks` bundles the five hooks of one world;
`Hooks::install()` installs them on the current thread and returns a guard
that restores the previous hooks when dropped.

### Cost in production

* Without the `sim` feature each seam *is* the call it replaces, inlined:
  `wall_now()` is `SystemTime::now()`, `task::spawn` is `tokio::spawn` with
  the same future type, `localio::File` is a single-variant enum over
  `tokio::fs::File` (every `match` compiles away). No allocation, no lock,
  no extra branch.
* With the feature (Cargo's feature unification can switch it on in an
  ordinary `cargo test --workspace`), each path-level call reads one
  thread-local slot that is empty unless a simulator filled it, then does
  the same call. Per-byte I/O on an open `localio::File` has no check at all
  (the variant is chosen at open). `blocking()` checks only on the pool
  path, never on the inline path.
* Release wheels and binaries are built without the feature (CI checks
  this once `fsfast-sim` exists as an optional dependency).

### How a simulator installs hooks

Hooks are per thread, because a world is one thread (DST_PLAN 4.1): the
simulator calls `Hooks::install()` on the world thread before it builds the
world's runtime, and on every helper thread it creates for blocking
closures. A thread without hooks, including every thread of a production
runtime, sees the production defaults. Any number of worlds can therefore
run one after another, or side by side on different threads, in one
process. The hooks see only fsfast's own calls; dependencies are covered by
the interposer and the custom getrandom backend (DST_PLAN 4.2).

Enable the hooks with the `sim` feature: `fsfast-core/sim` (the engine
forwards it as `fsfast-engine/sim` for its own seam tests). The feature is
test-only.

## How to comply

* Converting a call: replace the path (`tokio::fs::File::open(p)` becomes
  `fsfast_core::localio::open(p)`, `tokio::spawn(f)` becomes
  `fsfast_core::task::spawn(f)`, `set.spawn(f)` becomes
  `fsfast_core::task::spawn_into(&mut set, f)`, `fastrand::u64(a..=b)`
  becomes `fsfast_core::entropy::u64_in(a..=b)`). The behaviour in
  production is unchanged by construction.
* Do not convert in a way that changes behaviour (for example `HashMap` to
  `BTreeMap` on a hot path, or a process-wide cache to per-instance state)
  without measuring; those are listed per crate in DST_PLAN 4.2 and done in
  the crate's phase with its benchmarks.
* A justified exception gets a waiver on the line (or the line above):
  `// dst-allow(<rule>): <reason>`, where `<rule>` is the name the grep lint
  prints (`wall-time`, `task-spawn`, ...). For clippy, use
  `#[allow(clippy::disallowed_methods)] // <reason>` on the statement.
* A new type holding a sync lock, an atomic or an `UnsafeCell` that more
  than one task can reach is a new shared-state site: run
  `scripts/dst/sites.py --write` and give it a status (see below).

## The checks

| Tool | What it checks |
|---|---|
| `scripts/dst/clippy.toml` | clippy `disallowed-methods`/`disallowed-types` for every banned API above that clippy can name |
| `scripts/dst/lint.py` | the grep lint: the same bans textually (no build needed), plus what clippy cannot see: unbiased `select!`, process-global statics, `thread_local!`, iteration over default-hashed maps, `/etc/passwd`, fork-unsafe parking in `fsfast-py` |
| `scripts/dst/sites.py` | the shared-state site list (DST_PLAN 4.6), compared with `docs/dst/shared-state-sites.txt` |
| `scripts/dst/lint.sh [--clippy]` | runs all three; CI runs it in the `clippy` job as the warn-only `dst-lint` step |
| `scripts/dst/release-features.sh` | resolves the features of the wheel (`fsfast-py`) and of `fsf` (`fsfast-cli`), default and all features, and of `--workspace --exclude fsfast-sim`, and fails if fsfast-core's `sim` feature or fsfast-sim is reachable (DST_PLAN section 10); `lint.sh` runs it too, and CI runs it as a **blocking** step of the `clippy` job |

Allowances: `scripts/dst/lint-allow.txt` lists the files where banned calls
are the point (the seam modules, the existing environment seams, the
simulator crate). Keep it short.

Shared-state site statuses in `docs/dst/shared-state-sites.txt`: `todo`,
`planned: <where>`, `model: <path to the shuttle/loom model>`,
`waiver: <reason>`. Only the status column is edited by hand;
`sites.py --write` keeps it when it regenerates the file.

### Why clippy.toml is not at the repository root

clippy reads a root `clippy.toml` in every run, including the blocking
`cargo clippy --workspace --all-targets -- -D warnings`, where the
(warn-level) disallowed lints would become errors in every crate not yet
converted. The dst configuration therefore lives in `scripts/dst/` and is
used through `CLIPPY_CONF_DIR` by `lint.sh`, restricted to production
targets (`--lib --bins`) and to the two dst lints.

### Promotion (deny level)

When a crate's simulated world lands, in the same change:

1. fix the crate's findings (or waive them with a reason);
2. add the crate to `scripts/dst/deny-crates.txt`: its grep-lint findings
   then fail `lint.py`, and `lint.sh --clippy` runs clippy on it with the
   two lints at deny level;
3. once a crate is deny-level, make the `dst-lint` CI step blocking for it
   (drop `continue-on-error` and run `lint.sh` for the deny-level crates
   only, or keep the step advisory and add a blocking step with
   `lint.py <crate paths>`).

When every crate is converted, `scripts/dst/clippy.toml` can move to the
repository root.

## Migration status

Converted in Phase 0:

* `fsfast-core`: the default `FileSystem::put_file`/`get_file` use
  `localio` (their local side is simulated from Phase 1 on `MemLocalIo`);
  `blocking::spawn_blocking` (and through it `blocking` and
  `blocking_deferrable`) dispatches through the blocking hook.
* `fsfast-engine`: retry jitter (`RetryPolicy::delay_for`) and the mock
  handles' latency jitter (`testing.rs`) use `entropy::u64_in`;
  `AbortOnDrop::spawn` (reader prefetch and readahead), the part uploader's
  `JoinSet` and the parallel reader's `JoinSet` spawn through `task`. AIMD,
  retry deadlines and stats already used `tokio::time::Instant`.

Still open (warnings), by the phase that converts them (DST_PLAN 4.2 and
section 12): in the engine, `MemoryBudget::global()` with its environment
variable and `/proc` reads, and the `HashMap` in `reader/blocks.rs`
(Phase 1); memory's private `spawn_blocking` and global store (Phase 1);
testkit's `unique_suffix` (Phase 1); SMB, SFTP (Phase 2); object stores and
HTTP (Phase 3); local (Phase 4); the Python bridge and the CLI (Phase 6).
`scripts/dst/lint.sh` prints the current list per crate.

Note for the getrandom custom backend (DST_PLAN 4.2): `Cargo.lock` lists
getrandom 0.2.17 only as a dependency of `ring`, which only `quinn-proto`
and `rustls-webpki` reference; `cargo tree -i ring --workspace -e all
--target all` prints nothing, so no workspace build reaches it today.
