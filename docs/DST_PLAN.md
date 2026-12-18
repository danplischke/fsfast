# Deterministic simulation testing for fsfast: the plan

Status: proposal, 2026-12-08. Nothing in this plan has been built or run. Every
"candidate bug" below comes from reading the code and is a hypothesis until a
seed reproduces it. Statements about dependencies cite the sources in
`~/.cargo/registry/src`; turmoil, mad-turmoil and shuttle are not vendored
there, and what is said about them comes from their upstream sources and is
marked as such.

## 1. Summary

**Goal.** Find the hidden errors in fsfast: the ones that only appear under a
particular ordering of tasks, a particular fault at a particular byte, a
cancellation at a particular await point, a crash between two system calls, a
hostile or merely unusual peer, or an awkward file name. The conformance suite
and the live-service tests do not reach these. The review history shows they
exist in every layer (`docs/STATUS.md:286-362`,
`docs/dev/wave2-reports.md:57-62, 284-286, 413-420, 540-552`), and that 23 of
the 50 confirmed findings were in the Python layer and the CLI
(`docs/STATUS.md:291-298`).

**Approach.** Deterministic simulation testing (DST) means that one 64-bit seed
decides everything a test run does: the workload, the order tasks run in, the
passage of time, what the network and the disk do, every random number, and
every injected fault. The same seed always produces the same run, so any
failure is a reproducer. We build one simulator crate, `crates/fsfast-sim`,
that runs the real fsfast code on a single thread with virtual time, against
simulated peers (an S3 model, an SMB server model, a simulated disk, and so
on), and checks each run against the peers' ground truth and an independent
model of what the filesystem should contain. Production code gets a small
number of seams (clock, random numbers, network connect, local files, task
spawning, blocking work) through which the simulator is injected. The seams
are chosen so that production and simulation run the same code wherever
possible. Where a layer cannot be made deterministic at all (real `fork()`,
the Python interpreter lock, kernel behaviour, TLS library internals, true
parallel execution) we say so and give it the nearest substitute, and every
substitute has to prove it can catch a re-introduced bug of the kind it is
there for.

Simulation is the centre of the plan, not all of it. Four cheaper tools run
beside it because each finds errors the simulator cannot: structure-aware
fuzzing of every parser and codec; a fault proxy in front of the real
emulators; model checking (shuttle, loom) and a multi-threaded "parallel
chaos" run under ThreadSanitizer for races between threads; and platform jobs
on macOS and Windows.

**What is simulated per layer.**

| Layer | Deterministic simulation | Complement (not seed-exact) |
|---|---|---|
| core, engine, testkit, memory | Fault-injecting `FileSystem`/handle stack on virtual time, checked against a model | shuttle and loom on the extracted lock-free state machines; parallel chaos; Miri for memory's `unsafe` |
| Parsers and codecs (SMB, SFTP, XML/JSON listings, HTML index, ssh_config, known_hosts, CLI arguments) | "Mutate one field of a valid response" faults inside the worlds | Coverage-guided fuzz targets with no-panic, bounded-allocation and round-trip oracles |
| HTTP transport, HTTP backend | Request-level wire first; then the real hyper client over simulated byte streams, against a byte-level HTTP origin model | Real-socket tests kept for TLS and proxy; fault proxy against a real server |
| S3, GCS, Azure | Service models (objects, multipart, resumable sessions, block lists) plus identity/token servers, all on the simulated clock | Reference clients (botocore, gcsfs, adlfs) run against the models; fault proxy in front of RustFS, fake-gcs-server, Azurite; optional weekly real-cloud differential |
| SMB | Packet-level strict SMB2 server model over a simulated stream, real signing and encryption with seeded randomness, an adversary that forges frames | smbprotocol and `smbclient` run against the model; published MS-SMB2 test vectors; fault proxy in front of Samba |
| SFTP | Layer A: SFTP packet model under the existing `PacketTx`/`PacketRx` traits. Layer B: real russh client against a russh server over a simulated stream, byte-exact | paramiko and OpenSSH `sftp` run against the model; fault proxy in front of OpenSSH |
| Local filesystem | Simulated disk behind a trait: faults, a second "process", pre-emption between syscalls, crash with partial persistence | Same seeds replayed on the real Linux kernel and on the Windows runner; optional privileged nightly with real ENOSPC and a second mount |
| Python bridge (`fsfast-py`) | Tier A: model checking of the concurrency primitives without an interpreter. Tier B: a single-threaded simulated runtime driven from Python by hypothesis, with the real backends on the simulated wire | Tier C: failpoint-positioned real forks on Linux and macOS, ThreadSanitizer/AddressSanitizer, instrumented locks and a hang watchdog |
| Python layer (`python/fsfast`) | hypothesis state machines per backend class on the simulated runtime: listings cache, transactions, file objects, exception types | Existing fsspec parity and compliance suites |
| CLI (`fsf`) | Commands run against the simulated backends with injected Ctrl-C and a blast-radius oracle | Argument-parser fuzzing; existing smoke tests; the fault-proxy tier |

**Order of work.** The order follows two rules: start what needs no
refactoring at once, and go where the bugs were. Foundations (the simulator
skeleton, the seams in core, the determinism checks) are built together with
the tools that need no seams at all: parser fuzzing and the fault proxy. The
engine and core defaults come next, together with a cheap first tier for the
Python layer and the CLI. Then SMB and SFTP at packet level (small seams, a
history of cancellation bugs), the object stores and the HTTP backend over a
request-level wire (highest severity: silent data loss), the local disk, the
full HTTP wire and SSH layers, and finally the full Python bridge. The
replacement of reqwest starts early as a parallel track so that it soaks
behind a dual-client comparison for most of the project.

**Cost.** About 250-295 engineer-days of work in total (roughly 50-59
engineer-weeks, or sixteen to nineteen agent waves of three to four agents
each; section 12), not counting triage and fixes of what it finds. CI cost
is one 10-minute job per pull request, a nightly farm of about three hours on
a 4-core runner, a weekly job, and short macOS and Windows jobs; simulation
builds need their own build cache (section 10). The largest single items are
the local filesystem seam, scheduler and simulated disk (6-7 weeks), the
Python bridge and per-backend Python machines (8-9 weeks), the object-store
models with their validation (9-10 weeks), and the HTTP wire (about 3 weeks
across two phases). An optional commercial tier (Antithesis) would cost
roughly $36k a year at the entry price a search result quoted; the price is
not confirmed.

**What stays non-deterministic, and what covers it.**

| Not deterministic | Why | Covered instead by | What is lost |
|---|---|---|---|
| Races between threads, including between two synchronous critical sections | The simulation runs each world on one thread, so a function with no `await` is atomic there. Production uses a multi-thread runtime (`crates/fsfast-py/src/runtime.rs:180`, `crates/fsfast-cli/src/cli.rs:561`) | shuttle and loom on a mechanically derived site list; parallel chaos under ThreadSanitizer; mutants that these tiers must catch | Seed replay for chaos failures until they are ported to a shuttle model; atomics inside tokio and parking_lot are not explored |
| Real `fork()` with live threads, the GIL, free-threaded Python, garbage-collection timing | Owned by the kernel and CPython | Failpoint-positioned fork tests on Linux and macOS, sanitizers on a free-threaded build, switch-interval stress, lock instrumentation and a stack-dumping watchdog | Seed replay; a failure is a stack trace and a failpoint name, not a seed |
| Kernel filesystem internals (page cache, writeback, behaviour inside one syscall) | The simulated disk is our model of POSIX | Replaying the same seeds on the real kernel and diffing; optional privileged nightly | Crash results are relative to the model's persistence rules |
| TLS handshake bytes, OS trust store, real DNS | aws-lc takes entropy by raw `getrandom` syscall and from the CPU (section 4.2); it cannot be seeded | Existing real-socket tests (`tls.rs`, `live_https.rs`); TLS over simulated streams with a test CA for a fraction of seeds | Byte-exact wire traces on TLS seeds, permanently; control flow stays deterministic |
| Real Samba, OpenSSH, RustFS, fake-gcs, Azurite, and real AWS/Google/Azure | External programs | Reference clients against the models; model-versus-real differentials; the fault proxy; optional real-cloud differential | Faults are reproducible as a plan, timing is not |
| Windows and macOS kernels | Simulation jobs run on Linux | Replay of local-filesystem seeds through the real `RealSys` on `windows-latest`; fork and hypothesis tests on `macos-latest` (both runners already build and test wheels, `.github/workflows/ci.yml:241-247`) | Crash states on Windows come from a simulated personality only; the Windows job is advisory today (`docs/dev/ci.md:77`) |
| HTTP/2 reset-stream expiry, some dependency timers | h2 reads `std::time::Instant` (`h2-0.4.20/src/proto/streams/recv.rs:1049`) | Clock interposition in the `dst` binary (section 4.2) | Fidelity relies on the interposer, not on a seam |

## 2. Terms

- **Seed**: the single number from which a run derives all its choices.
- **World**: one simulated environment: fsfast clients, simulated peers,
  virtual clock, fault plan.
- **Seam**: a place in production code where the simulator substitutes its
  own implementation (for example, the function that opens a TCP connection).
- **Model** or **oracle**: a small, obviously correct implementation that
  says what the right answer is.
- **Linearizable**: the results of concurrent operations can be explained by
  running them one at a time in some order consistent with real time.
- **Quiescence**: the point at which no task can make progress without new
  input; background cleanup has finished.
- **Case file**: the stored form of a failure: seed, commit, operation list
  and fault schedule.
- **Swarm testing**: each seed randomly switches whole classes of faults off,
  so that rare paths are not always drowned by common failures.
- **Ground truth**: what a simulated peer actually received and applied,
  which the simulator can read directly and a real client never can.
- **Mutant**: a known bug deliberately put back into the code to check that
  a test tier catches it.
- **Tier**: one of the testing tools in this plan (simulator, model checker,
  fuzzer, fault proxy, platform job), each with its own kind of evidence.

## 3. Starting point

The engine is already most of the way there. Its tests run on a
single-threaded tokio runtime with paused time, and
`crates/fsfast-engine/src/reader/tests.rs:913-1149` is a model-based property
test with fault injection, cancellation and leak checks. What is missing
everywhere is: one seed for everything; faults richer than "return an error
before anything happened"; simulated peers for the network backends (today
they are hand-scripted fakes or real services); exploration of orderings other
than the one tokio happens to produce; and any tool that examines the
lock-free code under real interleavings. No loom, shuttle, turmoil, madsim,
Miri or sanitizer run exists in the workspace today; proptest is the only
randomised tool.

Past bugs cluster in eight classes, and the plan is built around them:

1. Cancellation safety (SMB cancelled CREATE leaked a handle; SFTP cancelled
   close lost WRITE statuses; GCS cancelled close committed a truncated
   object; local cancelled write left a hole).
2. Failure followed by reported success (a second `close()` returning Ok; an
   Azure append that saved a file with a hole).
3. Retry of a request whose first attempt was applied but whose response was
   lost (false `AlreadyExists`, false `NotFound`, a GCS chunk re-sent from a
   stale offset).
4. Resource leaks and liveness (handles, credits, pool slots, unbounded
   waits).
5. Assumptions about size and time (reads bounded by size at open,
   signatures reused after a long backoff).
6. Wasted or duplicated work with a correct final state (SMB `cat_file`
   reading the data twice, a credential provider called on every request,
   a failing token fetch repeated by every waiting request).
7. Trusting the peer or the configuration too much (a pinned host key
   skipped, an unsupported credential type falling back to anonymous
   access, a missing profile silently ignored).
8. Names, encodings and scope (non-UTF-8 names decoded lossily, a panic on
   multi-byte input, `rm -r` reaching through a symlink or up to every
   container).

Classes 1 to 5 are what fault injection and schedule exploration find.
Classes 6 to 8 leave the final state correct or need a hostile input, so
they need their own oracles (cost, security, blast radius) and generators
(adversary, names, configuration); sections 4.4 and 4.5 add them.

## 4. Architecture

### 4.1 One simulator crate

`crates/fsfast-sim` is a new workspace member. Backend crates use it as a
dev-dependency. `fsfast-py` and `fsfast-cli` take it as an optional dependency
behind a test-only `sim` feature that is never part of a wheel or a release
binary (CI checks this). Adding the member requires an edit to the root
`Cargo.toml`, which `CLAUDE.md` reserves for the orchestrator.

```
fsfast-sim
  world      seed, derived RNG streams, virtual clock (wall and monotonic,
             independently skewable), fault plan, trace log, gauges;
             one fresh OS thread per world
  sched      seeded runtime: tokio current_thread, start_paused, RngSeed,
             task hooks; poll-perturbation adapter; baton scheduler for
             blocking closures
  interpose  getrandom/getentropy/clock_gettime overrides for the dst binary;
             custom getrandom backend for the Python extension
  net        SimNet: hosts, listen/connect, DNS, in-memory streams with
             latency and flow control; FaultStream (byte-level faults);
             adversary actor
  disk       SimSys: simulated POSIX disk (fsfast-local and core localio)
  fs         SimFs, SimReadHandle, SimWriteHandle, SimPartSink
  model      ModelFs (the oracle), history recorder, linearizability checker
  peers/     http origin, s3, gcs, azure, identity, smb, sftp server models,
             each with a ground-truth request log
  workload   op and name generators, cancellation and fault scheduling,
             swarm config
  check      invariants at quiescence, cost bounds, liveness and lock
             watchdogs, trace hash
  bin/dst    run / replay / shrink / farm / serve commands
```

**Seed to everything.** The seed is expanded into separate random streams for
workload, schedule, latency, faults and data. Separate streams matter: when a
failing case is shrunk by removing operations, the fault and latency draws for
the remaining operations do not change.

**Runtime.** Each world is one tokio `current_thread` runtime with
`start_paused(true)`, built by `fsfast-sim` itself and holding everything in
the world: the fsfast clients, the simulated peers, the network and the
checkers. Because there is exactly one runtime with a paused clock, time is
virtual and jumps straight to the next timer when every task is idle. A
one-hour copy timeout, a token lifetime or a 15-minute signature skew window
costs one step, not millions. One run queue also gives a real quiescence
signal: the runtime is idle and no timer is pending.

Simulation jobs are compiled with `--cfg tokio_unstable`, which provides three
things on that builder: `rng_seed`, which seeds the branch choice of unbiased
`tokio::select!` (eleven of the fourteen `select!` sites are unbiased, for
example `crates/fsfast-smb/src/conn.rs:1362-1434`,
`crates/fsfast-s3/src/list.rs:275`, `crates/fsfast-gcs/src/list.rs:201`);
`on_task_spawn`; and `on_before_task_poll`
(`tokio-1.54.1/src/runtime/builder.rs:970, 1020, 1462`). The flag is set
through `RUSTFLAGS` in the simulation jobs only; it does not touch
`Cargo.toml` or release builds.

Every world runs on a freshly spawned OS thread that exits when the world
ends. This is a determinism requirement, not a convenience: several
dependencies keep per-thread state that is seeded once and never reset
(section 4.7).

**Network.** `SimNet` is implemented inside `fsfast-sim` on that one runtime:
named hosts, a listener registry, a DNS table, and TCP-like streams made of
two in-memory byte pipes with bounded buffers (flow control), per-link
latency drawn from the latency stream and applied with `tokio::time::sleep`,
and half-close. Every stream is wrapped in `FaultStream`: short reads and
writes, delay, stall, reset or EOF at byte N, bytes accepted and never
delivered. A partition is a set of links that black-hole; a peer crash drops
the peer's tasks and volatile state and restarts it from its durable state.

turmoil was considered as the network substrate and rejected. Its design (as
of 0.7.2, read upstream) gives each simulated host its own tokio runtime and
advances all of them by a fixed tick, 1 ms by default. That has three
consequences that defeat this plan: one virtual hour costs millions of steps
per host; the seeded builder, the `select!` seed and the task hooks above
cannot be installed on runtimes turmoil creates; and there is no quiescence
signal. madsim was rejected because it requires replacing tokio in every
dependency and has no hyper, rustls or russh shim. Real loopback sockets with
paused time were rejected because tokio's paused clock jumps to the next timer
while bytes sit in the kernel.

**Schedule exploration.** A single-threaded tokio runtime runs ready tasks in
first-in-first-out order, so one seed gives one ordering unless we perturb it.
Perturbation is structural: it does not depend on anyone guessing where the
interesting interleavings are, and it adds no test-only await points to
production code.

1. **Per-link and per-request latency** from the latency stream.
2. **Poll perturbation.** Every future created through the spawn seam
   (section 4.3) and every client-operation future the driver starts is
   wrapped, under simulation only, in an adapter that on each poll may return
   `Pending` and wake itself again a seeded number of times before polling
   the inner future, optionally following PCT-style task priorities. This
   reorders tasks at every await point they have. A future may always be
   polled later than it was woken, so the adapter cannot create behaviour
   production could not show. hyper's connection tasks are wrapped through
   its executor seam (section 5). Tasks that a dependency spawns with a bare
   `tokio::spawn` (russh's session task) are not wrapped; latency and the
   `select!` seed are what vary them.
3. **Cancellation by poll count.** The driver drops an in-flight operation
   after its N-th poll, N drawn from the schedule stream, so every await
   point of every operation is a possible cancellation point, not only
   those that happen to be pending at some virtual instant. The nightly
   report lists, per operation kind, the distinct poll indices cancelled at
   and the maximum poll count seen.
4. **Blocking work as schedulable steps.** Closures that production sends to
   the blocking thread pool become steps the seeded scheduler runs, with a
   pre-emption point at each simulated syscall. A synchronous closure cannot
   be suspended on the world's own thread, so each closure runs on its own OS
   thread and exactly one thread is runnable at a time (section 8.6).
5. **Runtime shutdown and task panic.** At a seed-chosen instant the world
   drops the runtime with detached tasks still queued, or the adapter of
   item 2 panics a chosen task at poll N (section 4.5, family 6).

`sim_yield()` exists only inside the simulated peers, to vary the order in
which a server answers.

Interleavings between threads are not reachable this way. That includes more
than lock-free loops: any two synchronous critical sections that production
may run on different worker threads are atomic with respect to each other
here. Section 4.6 covers them.

### 4.2 The determinism contract

These are rules for production code. They are enforced by clippy's
`disallowed-methods` and `disallowed-types` lists in a `clippy.toml` (none
exists today) plus a CI script that greps for the patterns clippy cannot see,
with an explicit allow-list for the seam modules themselves. A rule becomes
deny-level for a crate in the same change that lands that crate's world, so
that the interposer described below never hides a violation for long.

| Rule | Banned outside the seam | Use instead |
|---|---|---|
| Monotonic time | `std::time::Instant::now` | `tokio::time::Instant` (already virtual under paused time) |
| Wall-clock time | `SystemTime::now` | `fsfast_core::clock::wall_now()` |
| Randomness | `fastrand::*` on the global generator, `getrandom`, `aws_lc_rs::rand`, `rand::rng()`, `std::collections::hash_map::RandomState::new` used as an entropy source | `fsfast_core::entropy::{u64, fill}` |
| Process identity | `std::process::id`, `rustix::process::getuid`, reading `/etc/passwd` | values injected through the options struct (user, home), or the entropy seam for unique names |
| Environment | `std::env::var`, `var_os`, `vars` outside the existing `Env`/`GcsEnv`/`EnvFn` seams | the backend's environment seam |
| Network connect | `tokio::net::TcpStream::connect`, `lookup_host` | the backend's connector seam |
| Local files | `std::fs`, `tokio::fs` outside `fsfast-local`'s `RealSys` and `fsfast_core::localio` | `fsfast_core::localio`, or `fsfast-local` through its `Sys` trait |
| Threads | `std::thread::spawn`, `tokio::task::spawn_blocking` | `fsfast_core::blocking::*` |
| Task spawn | bare `tokio::spawn` (about 50 sites: 28 in the engine, 14 in SFTP, the rest in SMB, S3, Azure, core, testkit) | `fsfast_core::task::spawn` (the spawn seam), which `AbortOnDrop::spawn` and the detached-spawn registry build on |
| Ordering | iterating a `HashMap`/`HashSet` with the default hasher | `BTreeMap`, or sort before acting |
| `select!` | unbiased `tokio::select!` where the order is observable | `biased;` or a comment saying why the order does not matter |
| Global state | process-wide statics that affect behaviour or appear in names, ids or the wire | per-instance state |
| Fork safety (bridge sync-call path only) | `std::thread::park` and anything built on it (`std::sync::mpsc` blocking receive, contended `Once`), or any primitive not on the fork-safe list | the bridge's own mutex-and-condvar waker (`crates/fsfast-py/src/runtime.rs:350-369`) through the `crate::sync` facade |

The last row exists because of a bug that shipped: on Apple platforms
`std::thread::park` sleeps on a libdispatch semaphore that does not survive
`fork()`, and the child died with `SIGTRAP` (`docs/dev/ci.md:87`). Only a
lint and a macOS job (section 10) can hold that line.

Known violations to fix when each crate is converted:

- `std::time::Instant` that silently breaks virtual time:
  `crates/fsfast-smb/src/conn.rs:346, 443, 448` (keepalive never fires or
  fires on wall time), `crates/fsfast-sftp/src/pool.rs:168, 201` (grow
  backoff), `crates/fsfast-sftp/src/fs.rs:169, 658, 712, 1034` and
  `handle.rs:414`, `crates/fsfast-azure/src/ops.rs:706-709` (the 1-hour copy
  timeout can never fire under paused time),
  `crates/fsfast-gcs/src/auth/mod.rs:116, 234, 280, 291, 328` (the whole
  token cache), `crates/fsfast-s3/src/credentials/mod.rs:466, 470`.
- `SystemTime::now`: about 35 call sites in the object stores (for example
  `crates/fsfast-s3/src/client.rs:298, 455`,
  `crates/fsfast-azure/src/auth/mod.rs:121`,
  `crates/fsfast-gcs/src/auth/mod.rs:182`), plus
  `crates/fsfast-http-transport/src/error.rs:183`,
  `crates/fsfast-memory/src/store.rs:26-31`,
  `crates/fsfast-sftp/src/fs.rs:76`, `crates/fsfast-smb/src/ops.rs:668`.
- Unseeded randomness: `crates/fsfast-engine/src/retry.rs:102` and
  `testing.rs:82` (global fastrand), `crates/fsfast-gcs/src/write.rs:245`
  and `ops.rs:33`, `crates/fsfast-smb-proto/src/crypto/mod.rs:33`; and two
  sites that build random values from a `RandomState` hasher plus the wall
  clock, which no ban on random-number APIs would have found:
  `crates/fsfast-s3/src/write.rs:982-990` and
  `crates/fsfast-azure/src/write.rs:69-80` (the latter also a static
  counter).
- Process identity and static counters that end up in visible names or ids:
  `crates/fsfast-local/src/ops.rs:279-290` (`temp_sibling` is
  `.{name}.fsfast-{pid}-{static counter}.tmp`, which the second actor,
  `readdir` and the disk trace all see),
  `crates/fsfast-smb/src/conn.rs:305, 336` (`static NEXT_CONN_ID`). Name
  counters move to per-instance state fed by the entropy seam.
- User and home lookups: `crates/fsfast-sftp/src/ssh/mod.rs:13, 24, 36`
  (`HOME`, user variables, `getuid` plus `/etc/passwd`),
  `ssh/connect.rs:208`, `crates/fsfast-local/src/paths.rs:46-48`. They are
  resolved once in `from_options` and carried in the option structs.
- Iterated hash maps: `crates/fsfast-engine/src/reader/blocks.rs:39` (iterated
  at 148), `crates/fsfast-smb/src/conn.rs:433` and `client.rs:412-416`,
  `crates/fsfast-sftp/src/session.rs:147, 163`.
- Thread dispatch that bypasses the core wrapper:
  `crates/fsfast-local/src/handles.rs:454, 477, 601` and the raw
  `std::thread::spawn` at 607-609, `crates/fsfast-memory/src/lib.rs:118-127`.
- Process-global state: `MemoryBudget::global()`
  (`crates/fsfast-engine/src/budget.rs:109-125`, the silent default at
  `reader/mod.rs:481`, `upload.rs:307` and `crates/fsfast-smb/src/handle.rs:405`),
  `GLOBAL_STORE` and the static generation counter
  (`crates/fsfast-memory/src/lib.rs:55`, `store.rs:42`), the GCE detection
  cache (`crates/fsfast-gcs/src/auth/metadata.rs:110`), the learned host keys
  (`crates/fsfast-sftp/src/ssh/known_hosts.rs:321`).
- A blocking read on the async runtime, against `CLAUDE.md`:
  `crates/fsfast-sftp/src/ssh/connect.rs:523` (`KnownHosts::load` reads a file
  synchronously on every connection).

**Dependencies we do not control.** Seams cover fsfast's own code. Three
facts about the dependencies shape the rest:

- *aws-lc cannot be seeded.* It obtains entropy with the raw `getrandom`
  system call, not the libc function
  (`aws-lc-sys-0.47.0/aws-lc/crypto/rand_extra/urandom.c:181-187`), and mixes
  in CPU `rdrand` (`crypto/fipsmodule/rand/entropy/entropy_sources.c:19`).
  Consequences: every fsfast-owned use of it for randomness
  (`crates/fsfast-smb-proto/src/crypto/mod.rs:33`) goes through the entropy
  seam, and seeds that use TLS are reproducible in control flow only, never
  in wire bytes. That is permanent.
- *russh can be seeded.* All its key-exchange, cookie and padding randomness
  comes from `rand::rng()` (`russh-0.65.4/src/keys/key.rs:69-70`,
  `negotiation.rs:524`, `cipher/block.rs:244`, `kex/ecdh_nistp.rs:109, 128`,
  `kex/hybrid_mlkem.rs:92, 120`), which is seeded from getrandom 0.4.3.
- *Several crates keep per-thread or per-process generators*: rand's
  `ThreadRng` (`rand-0.10.4/src/rngs/thread.rs:36-66`, reseeded from the OS
  every 64 KiB), fastrand's global generator
  (`fastrand-2.5.0/src/global_rng.rs:30-31, 203-213`, seeded once from
  `Instant::now()` and the thread id), and std's `RandomState` keys.

fsfast-sim therefore owns a small interposer (about 100 lines, Linux only),
linked into the `dst` binary and nothing else. It defines `getrandom`,
`getentropy` and `clock_gettime`. Each consults a thread-local world context:
on a world thread (or one of its closure threads) random bytes come from the
world's dependency-entropy stream, `CLOCK_REALTIME` from the world's wall
clock and the monotonic clocks from the world's virtual clock; on any other
thread the call falls through to the real libc function. Because the context
is per world, any number of worlds can run one after another, or side by
side, in one process. mad-turmoil does the same job but takes its clock from
turmoil and (as read upstream) accepts a generator once per process, so it
cannot serve a farm that runs many seeds per process.

The interposer is a net under the lint, with two checks that it is not
hiding anything: the lint is deny-level per converted crate, and a fraction
of seeds runs with clock interposition switched off and must produce the
same trace hash as with it on. A difference means some code reads the real
clock and behaves differently because of it. Worlds whose dependencies
legitimately read the std clock (SFTP Layer B for russh's rekey clock, HTTP/2
seeds for h2) are exempt from that comparison and are listed.

The Python tier loads fsfast as an extension module, where overriding libc
symbols from the executable does not apply. Its simulation build uses
getrandom's own mechanism instead: `--cfg getrandom_backend="custom"`
(`getrandom-0.4.3/src/backends.rs:11`) with a backend that reads the same
per-world stream. `Cargo.lock` also contains getrandom 0.2.17 for one
dependent; Phase 0 identifies it and either registers the 0.2 custom hook
as well or shows the dependent is not reached.

### 4.3 How seams are injected, and the cost of each

Two principles. First, a seam is a value or a type parameter, never a second
copy of the logic behind `#[cfg]`. Second, hot paths use static dispatch
(generics that compile to today's machine code), and benchmarks are re-run
after each seam lands.

Cargo features are used only to expose test constructors and hooks. Because
Cargo unifies features across a workspace build, a `sim` feature will often be
switched on in ordinary `cargo test --workspace` runs. Every hook must
therefore be inert until a simulator installs it at run time. Release wheels
are built without the feature, and CI checks that.

| Seam | Mechanism | Production cost | Does simulation run the production code? |
|---|---|---|---|
| Wall clock | `fsfast_core::clock::wall_now()`; with the feature off it is `SystemTime::now()` inlined; with it on, one thread-local check | None in release | Yes |
| Monotonic clock | Use `tokio::time::Instant` everywhere | None | Yes |
| Randomness | `fsfast_core::entropy`; same pattern as the clock | None in release | Yes, except that cryptographic randomness is replaced by a seeded generator (section 4.5 adds uniqueness oracles for that reason) |
| Task spawn | `fsfast_core::task::spawn`; with the feature off it is `tokio::spawn` inlined; with it on, the future is wrapped in the perturbation adapter when a world is installed | None in release | Yes |
| Blocking work | Hook in `crates/fsfast-core/src/blocking.rs` (the existing single choke point, lines 86-140; `allow_inline` is already a partial seam) | None in release | The closures are the same; the thread pool hand-off is replaced by the baton scheduler |
| Local files outside `fsfast-local` | `fsfast_core::localio`: open, create, read, write, remove, rename, metadata on local paths; a direct std/tokio call unless a simulator is installed on the thread | None in release | Yes |
| Engine storage | Already injectable: `Arc<dyn ReadHandle>`, `PartSink`, `ReaderConfig.budget`, `UploadConfig.budget` | None | Yes |
| SMB stream | `Connection::start`, `reader_loop`, `writer_loop` generic over the stream (`crates/fsfast-smb/src/conn.rs:323, 1320, 1428, 1457`); connector held by `Client` (`client.rs:298-333`) | None (monomorphised; TCP keeps its owned halves and `set_nodelay`) | Yes |
| SFTP packets | Existing `PacketTx`/`PacketRx` (`crates/fsfast-sftp/src/session.rs:57-70`); a `Connector` at the pool (`pool.rs:236-270`); a dialer in `SshConnection::connect` (`ssh/connect.rs:543-553`) | One boxed call per connection, not per packet | Layer A: everything above the SSH channel. Layer B: everything |
| HTTP wire | Request-level `Wire` trait; then a hyper-util client generic over connector, executor and timer (section 5) | None expected; to be measured | Yes once reqwest is replaced; otherwise no (see the fallback) |
| Local disk | `trait Sys` with a zero-sized `RealSys`; `LocalFileSystem<S: Sys = RealSys>` (section 8.6) | None (static dispatch, one forwarding call per std call made today) | Yes for all logic; no for what happens inside one std call |
| Locks | `crate::sync` facade per crate: a re-export of today's lock types in production; instrumented under simulation (section 4.5, family 5) | None in release | Yes |
| Python runtime | `RuntimeSlot` (`crates/fsfast-py/src/runtime.rs:66-70`) gains a simulated variant under a test-only feature | None in release wheels | Partly. This is the weakest seam: see section 8.7 |

Five of these change `fsfast-core`: clock, entropy, task spawn, the blocking
hook and `localio`. All are additive and backwards compatible, but
`CLAUDE.md` treats core changes as cross-cutting, so they are listed as an
owner decision.

`localio` is in core, not in `fsfast-local`, for a structural reason. The
default `put_file`/`get_file` live in the `FileSystem` trait and call
`tokio::fs` directly (`crates/fsfast-core/src/fs.rs:358, 400, 416`); core
cannot depend on `fsfast-local`, which depends on core
(`crates/fsfast-local/Cargo.toml:11`); and the trait methods have no type
parameter that could carry a disk implementation. There are also about 60
direct `std::fs`/`tokio::fs` uses in the other backends' non-test code
(get/put paths in S3, GCS, HTTP and SFTP; credential, profile and ADC files;
ssh_config, known_hosts and key files; the CA bundle at
`crates/fsfast-http-transport/src/client.rs:130`; memory's `put_file`). All
of them move to `localio`. `fsfast-local`'s richer `Sys` trait stays private
to that crate. `SimSys` implements both, so one simulated disk backs a
backend's local side and `fsfast-local` itself. Until `SimSys` exists
(Phase 4), `localio` is backed by a minimal in-memory file map with fault
and cancellation support, which is enough to simulate the local side of
transfers from Phase 1.

### 4.4 Workloads

One generator per abstraction level, all driven by the workload stream:

- **Engine level**: N concurrent readers (every `CacheMode`, pinned and
  unpinned handles) and uploaders sharing one small `MemoryBudget`, one AIMD
  limiter and one retry policy. This generalises `run_ops`
  (`reader/tests.rs:968`) and `arbitrary_writes_reassemble` (`upload.rs:1034`).
- **FileSystem level**: N client tasks issuing random operations over a small
  key space (so they collide): `info`, `exists`, `ls`, `find`, `cat_file` with
  every range shape, `open_read` with concurrent `read_at`, `pipe_file`,
  `open_write` with write/flush/close/abort/drop, `put_file`, `get_file`,
  `cp_file`, `mv`, `rm`, `rm_files`, `mkdir`, `makedirs`, `rmdir`, `touch`.
  The same generator runs against every backend.
- **Second actor**: a simulated other client or other process that mutates
  the same paths between the backend's own steps.
- **Names.** The key space is small but its alphabet is adversarial, chosen
  per backend from what the protocol permits: space, `+ % ? # & ; = \ : * "
  < > |`, control characters, trailing dots and spaces, multi-byte and
  combining characters, names differing only by case or by Unicode
  normalisation, invalid UTF-8 where the protocol carries bytes (SFTP,
  local), very long components, and `a` coexisting with `a/` (a blob and a
  prefix, or a folder marker). The models store names as bytes. This is what
  reaches percent-encoding and SigV4 canonicalisation, XML escaping in
  listings and batch deletes, SMB reserved characters, and lossy decoding.
  Past bugs of this kind: non-UTF-8 SFTP names decoded lossily,
  `find(withdirs)` letting a directory shadow a blob, the CLI multi-byte
  panic (`docs/STATUS.md:321, 329, 351`).
- **Client configuration** varied per seed: retries, timeouts, concurrency,
  block size, HTTP/2 on or off, pool size, protocol dialect, signing and
  encryption policy, listings cache on or off.
- **Sizes.** Bodies stay small for throughput, so every size threshold must
  be reachable with small bodies. Each one is a per-seed configuration value
  shared by client and model: where it is a compile-time constant today it
  becomes a hidden option (S3 `MIN_PART` 5 MiB at
  `crates/fsfast-s3/src/write.rs:29`, the 16 MiB and 1 MiB constants at
  `crates/fsfast-http-transport/src/request.rs:22, 30` and `idle.rs:35`, GCS
  256 KiB granularity at `crates/fsfast-gcs/src/options.rs:44`), and where it
  is already an option the generator lowers it (S3 `copy_threshold`, 150 MiB
  by default at `crates/fsfast-s3/src/options.rs:24, 152`, and the copy part
  size; SMB negotiated max read, write and transact sizes and credit sizes;
  SFTP max packet and the `limits@openssh.com` values; Azure block and
  append limits).
- **Virtual large objects.** For offset arithmetic the models offer sparse
  objects defined by a length and a byte generator, with no stored bytes, so
  reads, ranged copies and part numbering cross 2^31, 2^32 and the
  10,000-part limit at no memory cost. Models store length plus a rolling
  hash for pattern-generated data.

### 4.5 Oracles and invariants

Every world checks the same nine families of property. A failed invariant
does not end the run: the remaining invariants are still checked and all
failures are reported together.

1. **Model equivalence.** `ModelFs` is an independent sequential model of
   about 300 lines: a map from path (bytes) to content plus a directory set,
   parameterised by the backend's capabilities and a semantics profile (does
   a file exist at open; does drop publish or abort; implied directories;
   atomic or non-atomic move). `fsfast-memory` is not the oracle. It is under
   test, it encodes fsspec-memory quirks (`store.rs:515-534`, `560-564`,
   `handles.rs:401-408`), and its versions and timestamps are process-global.
   Memory is used as the storage substrate under `SimFs` and as a
   differential peer: with no faults injected, the same operation sequence
   against memory and against any backend-on-simulation must give the same
   observable results.
2. **Exactly-once against ground truth.** The simulator sees both ends. Each
   peer model logs every request it received, whether and when it applied
   it, and what it answered. The oracle checks what the client reported
   against that log: an operation that returned Ok was applied exactly once;
   a logical write (one append, one part, one block, one commit) is applied
   at most once however many times it was retried; an error's kind is
   consistent with what really happened (no `NotFound` for a delete that the
   server applied, unless the decision in section 14 says so). This is what
   catches a retried append applied twice, which a client-side history
   cannot distinguish from a correct run. The client-side history (invocation
   time, return time, arguments, result) is still recorded and checked for
   linearizability. The weaker "applied or not, collapse at the next
   observation" rule is used only where there is no ground truth: the fault
   proxy tier.
3. **Read and write integrity.** Reads return exactly the bytes of one
   version or an error, never short data as success. `close()` returning Ok
   means the stored bytes equal the concatenation of accepted writes. Errors
   are sticky: after a failed write or close, no later call on that handle
   returns Ok unless the data is durable. A hole, a truncation, a mix of two
   versions or a duplicate is always a failure.
4. **No leaks at quiescence.** Open server handles, pooled connections, SMB
   credits (`available + outstanding` equals grants minus charges), memory
   budget (`available == capacity`), AIMD permits (`in_flight == 0`), spawned
   tasks, multipart uploads, resumable sessions, uncommitted blocks, probe
   objects, temp files, file descriptors; and on the server side, no
   operation still pending and no request unanswered (the SMB model keeps an
   async operation pending until a CANCEL arrives, which is the invariant
   behind a past bug, `docs/STATUS.md:305`). Documented leak cases are listed
   explicitly and excluded by name.
5. **Liveness.** Every operation completes or fails within a virtual-time
   bound computed from the configuration and the fault schedule. A world
   that reaches quiescence with an unresolved operation has found a deadlock
   or an unbounded wait. After faults stop, the next operation succeeds.
   Detached cleanup must finish within a bounded virtual time after the last
   operation returns; quiescence time is itself checked. Two detectors cover
   what virtual time cannot see, because a thread blocked on a real lock
   never reaches quiescence, it just hangs:
   - Locks taken through the `crate::sync` facade are instrumented under
     simulation. Each acquisition records owner and wait-for edges; a
     self-acquire of a non-reentrant lock or a cycle fails immediately with
     both stacks, and a lock-order inversion is reported even when it did
     not deadlock. In the Python tier the GIL is a node in that graph.
     parking_lot's `deadlock_detection` feature is switched on in simulation
     builds as a second net for locks that bypass the facade.
   - A wall-clock watchdog per seed dumps all Rust stacks and, in the Python
     tier, all Python stacks (`faulthandler.dump_traceback_later`), and
     writes a case file.
6. **Cancellation, shutdown and panic safety.** Any future may be dropped at
   any poll. The runtime may be dropped with detached cleanup still queued.
   A task may panic. Afterwards a fresh client is opened and families 2, 3
   and 4 must still hold against the documented contract (what a dropped
   write handle or an interrupted move may leave behind).
7. **Protocol and policy.** Attempts never exceed `max_retries + 1`;
   `Retry-After` is honoured; non-retryable errors are tried once; nothing is
   signed with expired credentials; each injected native error maps to the
   documented `ErrorKind` with its `Detail` and path, and in the Python tier
   to the exception class and `errno` the reference library raises; secrets
   generated by the simulator never appear in errors, logs or CLI output.
   Simulated servers are strict and check the client's protocol conduct on
   every frame. Because seeded randomness replaces cryptographic randomness,
   the peers also check uniqueness directly: AES-GCM/CCM nonces never repeat
   under one SMB session key; SMB MessageIds and SFTP request ids never
   collide while outstanding; multipart upload ids, block ids and temp names
   are unique within a world. A few seeds run with a degenerate generator
   (constant, or a very short period): a collision must then be handled
   (error or retry), never a silent overwrite.
8. **Cost.** Wasted or duplicated work leaves the final state correct, so
   none of the families above can see it. The peers count requests, bytes in
   each direction and identity-provider calls per client operation. In
   fault-free seeds the bounds are exact or tight: bytes read at most the
   bytes requested plus alignment slack; each part uploaded once; one commit
   per close. Under faults the bounds follow from the fault count: uploads
   of a part at most one plus the failures injected on it; identity-provider
   calls at most one per cool-down window of virtual time, however many
   requests are waiting. Peak memory-budget use and peak buffered bytes
   outside the budget are bounded per world. Past bugs this would have
   caught: SMB `cat_file` reading the data twice, an S3 provider with
   expired credentials called on every request, GCS concurrent requests each
   repeating a failing token fetch, S3 `get_file` bypassing the memory
   budget (`docs/STATUS.md:303, 310, 314, 333`).
9. **Security.** The client never delivers data, and never reports success,
   for bytes that were not authenticated under the configured policy; never
   falls back to anonymous or weaker authentication; never sends a request
   without the configured credentials (the service models reject and record
   unauthenticated requests). An adversary actor in `SimNet` supplies the
   attempts (sections 8.3 to 8.5). The matching configuration property,
   checked by per-backend configuration fuzzing, is: an unknown or unusable
   setting is an error, never silently ignored.

Layer-specific families: crash consistency for the local filesystem
(section 8.6) and blast radius for the CLI (section 8.9).

Contracts that are under-specified today must be decided before the oracle is
written, or the oracle will produce noise. They are listed in section 14.

### 4.6 Concurrency checkers for what one thread cannot see

Production runs on a multi-thread runtime; the simulator runs each world on
one thread. A function with no `await` in it is therefore atomic in
simulation and not in production. One of the confirmed past bugs is exactly
that shape: an SFTP request submitted during shutdown could hang because a
waiter was inserted after `fail` had drained the pending map
(`crates/fsfast-sftp/src/session.rs:155-200`; neither function awaits). The
main simulator can never produce that interleaving. Four measures cover the
class.

**1. A mechanically derived site list.** A script lists every type that
holds a `parking_lot` or `std` mutex, an atomic or an `UnsafeCell` and is
reachable from more than one task (shared through `Arc` or a static). The
list is checked in; CI fails when a new site appears with neither a model
nor a written waiver. The sites known today are the starting content, not
the definition: `crates/fsfast-engine/src/elastic.rs:54-86, 102-108,
141-144`, `aimd.rs:211-217, 247-255, 259-305, 330-343`, the
`budget.rs:159-168` resize path, `stats.rs:151-198`,
`crates/fsfast-http-transport/src/idle.rs:42-97`; the SMB credits and
pending-map protocol (`conn.rs:640-649`); the SFTP
`Shared::submit/fail/dispatch` and `PendingCall::drop`
(`session.rs:155-292`); the object-store credential and token caches; and
the Python bridge protocols (section 8.7).

**2. Model checking of extracted state machines.** Most of these sites are
built on tokio primitives and timers: `tokio::sync::Semaphore` with
`acquire_many` (`elastic.rs:34, 98`), `Notify` (`budget.rs:45`), a semaphore
plus `tokio::time::sleep` inside the acquire path
(`crates/fsfast-smb/src/credits.rs:48, 86, 95`), `tokio::sync::Mutex` in all
three credential caches (GCS also `OnceCell`), `tokio::time::Instant` in
`aimd.rs`. shuttle has no model of tokio's time, and whether its tokio
companion crate covers these primitives is not verified. The design
therefore does not depend on it. The pure state machines are extracted into
synchronous functions generic over an atomics-and-mutex facade: elastic debt
accounting (`elastic.rs:54-86`), the AIMD window compare-and-swap loops
(`aimd.rs:259-305`), budget resize, the SFTP pending-map
submit/fail/dispatch protocol, the SMB pending-map and credit arithmetic.
Those run under shuttle (randomised and PCT schedules, replayable by seed)
and, for the smallest, loom (exhaustive): the bridge's `ThreadWaker`, the
task spin flags, the fork gate, `OwnedMutex`. The tokio-facing wrappers
around them are left to the single-thread simulation, where they are
ordinary await-level code. A Phase 0 spike tests shuttle's tokio support
against a fixed list (`Semaphore::acquire_many`, `Notify`, `sync::Mutex`,
`time::sleep`, `spawn`); only if all pass are the wrappers and the
credential caches added as shuttle models as well.

**3. Parallel chaos.** Once worlds exist this is almost free: the same
workloads, peers and oracles run on a `multi_thread` runtime over the same
in-memory streams, with a seeded workload and fault plan but real thread
scheduling, under ThreadSanitizer weekly and without it nightly. It is not
deterministic. A failure reproduces as "plan P fails about one run in N" and
is then ported to a shuttle model so it becomes replayable. Its purpose is
to find races at sites nobody listed.

**4. Mutants with teeth.** The checkers above must catch re-introduced bugs,
by the same rule as the simulator (section 4.8): SFTP submit after drain;
an SMB pending-map insert racing the reader's drain; a lost wake-up in
`ThreadWaker`; an S3 concurrent refresh discarding another's result.

**Miri** runs `crates/fsfast-memory/src/handles.rs:77-170` (unsafe
`Region`/`AppendBuf`/`Prefix`) under the memory workload, and the pyo3-free
parts of the bridge.

What is lost: none of these tools sees inside tokio's `Semaphore` or
parking_lot, and section 11's "runs identically" claims hold for
await-level interleavings only.

### 4.7 Determinism self-check

A simulator that is not deterministic is worse than none, because its
failures do not reproduce. Every run folds into a running hash each client
operation and result, each simulated wire frame, each disk operation, the
count of random draws per stream, and each task poll. Polls are identified
by a per-world ordinal assigned in `on_task_spawn`, not by tokio's task id,
which comes from a process-global counter
(`tokio-1.54.1/src/runtime/task/id.rs:78`) and so depends on what ran
earlier in the process.

The unit of reproducibility is "seed X gives hash H wherever and whenever it
runs": alone under `dst replay`, or at position N of a farm batch. State
that lives inside dependencies would break this, and reset hooks cannot
reach it. The design removes it instead:

- Each world runs on a fresh OS thread, so rand's `ThreadRng`, fastrand's
  generator, std's `RandomState` keys and tokio's thread-locals all start
  from nothing; the interposer's context is installed, seeded from the world
  seed, before the thread runs any other code, so their first seeding draws
  come from the seed.
- fsfast's own process-global state becomes per-instance state as each crate
  is converted (section 4.2); nothing is left for a reset hook to do.

Checks:

- **Double run.** A fixed set of seeds per world runs twice on every pull
  request. A hash mismatch is its own failure class, distinct from an oracle
  failure, and the tool prints the first divergent trace event.
- **Position independence.** Seed X run alone must hash identically to seed X
  run in the same process after an unrelated seed Y, and to seed X run while
  another world runs on a second thread. This is the check that finds
  leftover global state, and it is stronger than the double run.
- **Clock-override comparison** (section 4.2): the same seed with and without
  clock interposition.
- **Canaries.** Tests deliberately introduce a leak (an unseeded `HashMap`
  iteration, a real `spawn_blocking`, a `std::process::id` in a file name, a
  static counter in an id, a call to `aws_lc_rs::rand::fill`) and must change
  the hash or fail position independence. They prove the detectors work. The
  aws-lc canary is expected to stay red by design and documents the TLS
  limit.
- **Cross-machine replay** of a seed sample, weekly.

### 4.8 Replay, shrinking, swarm, coverage, fuzzing, and proof of teeth

**Replay.** One command reruns a failure with full logs:

```
cargo run -p fsfast-sim --bin dst -- replay --world smb --seed 0x5EED1234 --trace
```

A failing run prints that exact line, with the commit hash, and writes a case
file (seed, commit, swarm configuration, operation list, fault schedule).
`dst replay --case path` replays from the stored operation list, so a case
stays meaningful after the generator changes.

**Shrinking.** `dst shrink --case path` minimises in a fixed order: remove
fault classes; remove individual faults; delta-debug the operation list;
reduce client count; reduce sizes; simplify names to ASCII. Because the
random streams are independent, removing an operation does not change the
faults of the others. proptest-state-machine is used where a world is
naturally a state machine. A spike on hegeltest (Hypothesis-style shrinking
for Rust) is optional.

**Swarm testing.** Each seed draws a configuration that disables a random
subset of fault classes and operation kinds, and picks intensities from a wide
range, including "no faults at all" (which must always pass and feeds the
differential and exact-cost checks).

**Coverage feedback.** Three levels. First, `sometimes!(name)` counters in
production fault paths and in the models record that a state was reached (a
retry after a lost response, a short read mid-file, a credit window of zero, a
crash between copy and rename). The nightly report lists counters never hit;
a counter at zero for a week is a bug in the simulator. Second,
`cargo llvm-cov` on the nightly farm gives line coverage per crate from
simulation alone, and the cancellation report of section 4.1 gives
await-point coverage per operation. Third, swarm weights are nudged toward
configurations that hit rare counters.

**Fuzzing of parsers and codecs** is mandatory and starts in Phase 0,
because it needs no seams and decoders facing a network peer are the
cheapest place to find panics, out-of-bounds offsets and allocations sized
by the attacker. Coverage-guided targets (cargo-fuzz or bolero; nightly
toolchain) for: every `fsfast-smb-proto` decoder including the compression
header codec and compound and transform framing; SFTP packet decoding; the
S3 and Azure XML and GCS JSON listing and error-body parsers; the HTTP
index-page link parser; `Retry-After` and date parsing; ssh_config and
known_hosts; AWS config and credentials files; ADC JSON; and the CLI's
`parse_location`, `parse_opt` and `parse_size`
(`crates/fsfast-cli/src/target.rs:100`, `options.rs:47`, `units.rs:11`).
Oracles: no panic; allocation bounded by a multiple of the input length;
`encode(decode(x))` round-trips where defined; for valid SMB frames, the
same field values as smbprotocol's Python structures decode. The worlds
carry the same idea into stateful code with a "mutate one field or byte of
an otherwise valid response" fault whose oracle is: typed error, connection
poisoned, no hang.

**Bug seeding.** A simulator is trusted only as far as it catches bugs that
are known to be real. Three mechanisms, because a fixed list alone can be
overfitted:

1. *One mutant per confirmed finding.* Every one of the 50 confirmed
   findings in `docs/STATUS.md:300-362` that is a behaviour bug (about 45;
   the rest are CI and script issues) is re-introduced as a patch under
   `crates/fsfast-sim/mutants/`, together with the bugs from the wave
   reports, each tagged with the tier expected to catch it: simulator,
   shuttle/loom, fuzz, Python tier, Tier C, or a platform job. The nightly
   report gives the kill rate per tier. The table below is the part of that
   set that fixes design requirements; the full set follows the findings
   list.
2. *A validation set.* A random third of the hand-written mutants is held
   back: workload and oracle authors do not see their results while tuning,
   and the set is run only at phase exits.
3. *Automated mutation testing.* cargo-mutants, restricted per crate to
   error-handling, retry, cancellation and cleanup functions, runs weekly
   with the simulation as the test suite. Surviving mutants point at oracle
   gaps nobody thought of. It is time-boxed, and its survivors are triaged,
   not gated.

| Layer | Re-introduced bug | Tier |
|---|---|---|
| Engine | A stale cached error in the reader; budget not restored on cancel | simulator |
| Local | Dropped handle writes its tail before earlier data; cancelled write leaves a hole; failed write through a symlink deletes the symlink (`crates/fsfast-local/src/tests.rs:995-1062, 1279`); `open('rb')` bounded by size at open | simulator |
| SMB | Cancelled CREATE leaks the server handle; signature check skipped when the response SessionId is 0 (`wave2-reports.md:57`); late interim not cancelled (needs the model to hold the operation pending); `cat_file` reads the data twice (cost oracle); LARGE_MTU ignored | simulator |
| SMB, SFTP, bridge, S3 | The four concurrency mutants of section 4.6 | shuttle/loom |
| SFTP | `reap_one` takes the pending WRITE off the queue before awaiting it (`wave2-reports.md:285`); `close()` races a pool grow (reachable through the await points at `pool.rs:180-196`); reads bounded by size at open; HostKeyAlias with a non-default port skips the pinned key (adversary); non-UTF-8 names decoded lossily (name generator) | simulator |
| S3 | Concurrent `ExpiredToken` rejections discard each other's refresh; a provider returning expired credentials is called on every request (cost oracle); multipart copy not pinned to the source ETag (needs `copy_threshold` lowered); missing `AWS_PROFILE` ignored (configuration fuzz) | simulator |
| GCS | Failed resumable chunk re-sent over persisted bytes (`wave2-reports.md:413`); cancelled close commits a truncated object; failing token fetch repeated per concurrent request (cost oracle); unsupported ADC type falls back to anonymous (security oracle); `find(withdirs)` shadowing (name generator) | simulator |
| Azure | Failed Append Block drops a chunk and close saves a hole; conditional Put Block List lost response reported as `AlreadyExists` (`wave2-reports.md:544`) | simulator |
| HTTP | Body-read failure not retried; empty PUT without Content-Length (`wave1-reports.md:359`) | simulator |
| Python | Stale cached listing after copy/put/mv; invalidation wrapper ignores a keyword destination; HTTP per-call options dropped; `readlines(hint)` one line short; `SSH_FX_BAD_MESSAGE` raised as `ValueError`; transaction temp files visible (`STATUS.md:338-347`) | Python tier |
| Python bridge | Signal handler re-entering a blocked file deadlocks (must be reported by the lock instrumentation, not as a hang) | Python tier |
| Python bridge | Sync executor parks with `std::thread::park` (`SIGTRAP` in a forked child) | macOS job, lint |
| CLI | `rm -r` through a symlink deletes the target's contents; `rm -r abfs://` deletes every container; multi-byte location panics; fail-fast `cp` leaves truncated files; URL password echoed | simulator (blast radius), fuzz |
| Testkit | The ten semantic faults in `crates/fsfast-memory/tests/testkit_detects_faults.rs` | simulator |

A mutant that survives is a gap in the workload, the fault catalogue or the
oracle, and is fixed before the layer's phase is closed. Mutants are stored
as patches, built per crate in the debug profile (only the one world binary
that links the patched crate is rebuilt), and run with a time budget, not a
fixed seed count (section 10).

## 5. The HTTP decision

**The question.** All of HTTP, S3, GCS and Azure sit on
`fsfast-http-transport`, which builds a `reqwest::Client` in exactly one
place (`crates/fsfast-http-transport/src/client.rs:88-164`). To simulate the
network, the client must talk over a simulated byte stream. Stock reqwest
cannot: `ClientBuilder::connector_layer` requires a service whose request and
response types are sealed (`reqwest-0.13.5/src/async_impl/client.rs:2475-2480`,
`src/connect.rs:1333-1348`), so a layer can delay or fail a connect but cannot
substitute the stream; the executor and timers are hard-wired to tokio
(`client.rs:942, 978-979`). ADR 0002's statement that a custom connector can
be plugged in through `connector_layer` is wrong for this purpose.

**Decision: replace reqwest inside `fsfast-http-transport` with the
components reqwest itself is assembled from, generic over connector,
executor and timer, in production as well as in simulation.** reqwest 0.13
is a thin assembly of hyper-util's legacy client, tower-http's
`FollowRedirect` (`client.rs:70, 1035`), and hyper-util's proxy matcher and
CONNECT tunnel (`hyper-util-0.1.21/src/client/proxy/matcher.rs`,
`src/client/legacy/connect/proxy/tunnel.rs`). fsfast composes the same
parts directly. It does not write its own redirect loop or proxy logic.

Reasons:

1. Production and simulation then run the same connection pool, the same
   HTTP/1 and HTTP/2 state machines, and the same redirect, proxy, timeout,
   retry, idle-timeout and AIMD code. Only the byte stream, DNS and executor
   differ. The riskiest code is exactly the glue to the real client (error
   classification, pool reuse after a truncated read, stale-connection retry,
   redirect resend), and any design that keeps reqwest in production leaves
   that glue outside the simulation.
2. The swap is contained. No other crate uses reqwest types; the transport
   re-exports only `Method`, `StatusCode`, `Url`, `Version` and `header`
   (`src/lib.rs:65`), which come from the `http` and `url` crates. Public
   types keep their signatures. hyper, hyper-util, tower, tower-http (0.6.11
   and 0.7.1), hyper-rustls, http-body-util and rustls-platform-verifier are
   already in `Cargo.lock` through reqwest, so no root `Cargo.toml` edit is
   needed; the transport's own `Cargo.toml` names them and enables
   hyper-util's `client-proxy` feature.
3. Because redirect following and proxy matching are the same library code
   reqwest runs, the regressions most to be feared from a rewrite (header
   stripping on cross-origin redirects, `NO_PROXY` semantics) are confined
   to a ported policy and to configuration, and the dual-client comparison
   below compares like with like.
4. It gives an executor seam, through which hyper's connection tasks get the
   poll perturbation of section 4.1. That is how ordering bugs such as the
   aborted-upload candidate (section 8.2, A) are reached on one thread.
5. Side benefit: socket access for `TCP_QUICKACK`, which would remove the
   page-alignment workaround at `crates/fsfast-http/src/handle.rs:40-62`.

**A determinism requirement of the replacement.** hyper and hyper-util's pool
fall back to the std clock when no timer is configured
(`hyper-util-0.1.21/src/client/legacy/pool.rs:344`,
`hyper-1.13.0/src/common/time.rs:57`). The wire therefore always sets both
`.timer()` and `.pool_timer()` to `TokioTimer`, whose `now` is
`tokio::time::Instant::now()` (`hyper-util-0.1.21/src/rt/tokio.rs:311-313`)
and so follows the paused clock in simulation. A canary test asserts that
pool idle expiry fires in virtual time.

What fsfast writes itself (about 500-700 lines): a redirect policy ported
from reqwest's `TowerRedirectPolicy`, preserving the transport's current
policy (`client.rs:98-103`); proxy configuration from the environment
feeding hyper-util's matcher, including the wildcard `NO_PROXY` handling at
`client.rs:143-158`; TLS configuration (platform verifier, extra roots,
accept-invalid); connect timeout and total timeout covering the body;
default headers and user agent; the HTTP/2 refused-stream retry; a body
type; error classification replacing `from_reqwest`
(`src/error.rs:220-263`); `RotatingResolver` as a tower service. No
decompression or cookie jar is enabled today, so neither is needed.

**Staging: two steps, both started early.**

Step 1 (Phase 1, 5-7 ed): an internal request-level `Wire` trait inside the
transport (send method, URL, headers and body stream; receive status,
headers and a body chunk stream). Retry, AIMD, idle timeout, error mapping
and stats stay above it. The reqwest implementation remains the production
default; a simulated implementation dispatches straight to the service
models. This is enough to find the object-store and HTTP-backend logic bugs
(lost responses, token expiry, pagination, range handling) in Phase 3.
Every internally built client must receive the injected wire:
`crates/fsfast-s3/src/lib.rs:379`, `credentials/imds.rs:24-25`,
`credentials/sts.rs:95`; `crates/fsfast-gcs/src/lib.rs:168`,
`auth/metadata.rs:83`; `crates/fsfast-azure/src/lib.rs:183-184, 229`.
Carrying the wire and the clock in `HttpConfig` covers all of them.

Step 2 (Phases 1-3 as a parallel track, 8-10 ed; promoted in Phase 5): the
hyper-util implementation of `Wire` is built as soon as the trait exists and
runs next to reqwest behind a dual-client comparison for the rest of the
project, so it has soaked for months, not weeks, when it becomes the
production default. In Phase 5 the byte-level origin model replaces the
request-level dispatch for most seeds and reqwest becomes a dev-dependency
only.

**Migration safety.** While both clients exist, both run the existing suites
(`fsfast-http-transport/tests/client.rs`, `env_proxy.rs`, `tls.rs`,
`faults.rs`, `live_https.rs`, `fsfast-http/tests/*`, and the S3/GCS/Azure
mock suites), plus a wire-transcript differential (request line, headers,
body bytes) on the redirect, proxy and auth cases, and the fault-proxy tier
runs with each.

**Fallback if the owner declines to replace reqwest in production.** Keep
reqwest as the production wire and use the hyper-util wire only in
simulation. The simulation then exercises everything above the `Wire` trait
and a real HTTP stack below it, but not reqwest's own configuration of
that stack. That gap is covered, without seed-exact replay, by the
fault-proxy tier (section 9) running real reqwest against real servers, and
optionally by Antithesis. This is strictly weaker: the differential between
the two wires becomes a permanent test obligation, because the simulated
client is no longer the shipped one.

**Rejected.** A reqwest fork exposing a stream constructor (about 20 lines,
but needs a `[patch]` in the root `Cargo.toml`, a maintained fork, and still
gives no executor seam). A hand-written redirect loop and proxy layer (more
code and more regression risk than composing the libraries reqwest uses).

**Limits that remain either way.** h2 reads `std::time::Instant` internally
(`h2-0.4.20/src/proto/streams/recv.rs:1049`, `stream.rs:585`), so its
time-based reset-stream expiry follows virtual time only through the clock
interposer of section 4.2; HTTP/2 seeds are exempt from the clock-override
comparison. TLS handshake bytes are not reproducible; most seeds use
plaintext, a fraction use tokio-rustls with a test CA so the TLS error
classification (`error.rs:267`) runs. Certificate verification stays with the
real-socket tests.

## 6. Simulated peers and how they are kept honest

A model that is wrong produces false alarms and false confidence. A model
checked only through fsfast's own client is checked only as far as the
client and the model's author disagree; an error they share is invisible.
That matters most for SMB, whose model reuses the client crate's codecs and
cryptography, and for the object-store models, which are promoted from test
mocks written from the same understanding as the clients. Every model is
therefore validated three ways: against the real server it imitates, by an
independent reference client, and, where published vectors exist, against
those.

| Peer | Built from | Validated against |
|---|---|---|
| `SimFs` over memory | New; reuses `MemReadHandle`/`MemPartSink` (`crates/fsfast-engine/src/testing.rs:91-385`) re-plumbed onto the world's RNG | `ModelFs`; the existing fsspec differential (`fsfast-memory/tests/fsspec_differential.rs`) |
| HTTP origin (byte level, hand-written so it can emit malformed responses) | Behaviours specified by `fsfast-http-transport/tests/faults.rs` and `fsfast-http/tests/common/mod.rs` | The same fault-free workload against the axum and tower-http servers used today; fsspec's `HTTPFileSystem` (aiohttp) against the model |
| S3 model | Promote `crates/fsfast-s3/tests/requests.rs:123-350` (already a pure in-memory S3 with a fault table) | Generated operation sequences replayed against RustFS and moto, responses diffed; s3fs/botocore run against the model, including the s3fs parity suite |
| GCS model | Promote `crates/fsfast-gcs/tests/common/mock.rs` and the strict resumable upload at `tests/mock.rs:606-960` | fake-gcs-server; gcsfs against the model |
| Azure Blob model | Promote `crates/fsfast-azure/tests/common/mock.rs`, `tests/review.rs:204-246, 542`, `tests/mock.rs:36, 119` | Azurite (no ADLS Gen2 there; the DFS rename endpoint is validated from documentation only); adlfs against the model |
| Identity servers (IMDS, ECS, STS, Google OAuth and metadata, Entra, managed identity) | Promote `crates/fsfast-s3/tests/credentials.rs:41-398`, `crates/fsfast-gcs/tests/mock.rs:76, 292`, `crates/fsfast-azure/tests/tokens.rs:53` | botocore's and google-auth's own credential providers against the models; documentation |
| SMB server model | New. Reuses the proto crate's response codecs, `Header::response_to`, `SessionKeys::server_view`, `Signer`, `SmbCipher`. NTLM server-side verification appears to be missing and must be written | Samba, by the testkit suite and `fsspec_differential` traces on both; smbprotocol/smbclient (Python) and Samba's `smbclient` binary against the model; the signing, key-derivation and encryption test vectors Microsoft published for SMB 3.0 and 3.1.1; captured Samba sessions (known password, so keys are derivable) replayed through the model's decoder and signature check; each semantic pinned to its MS-SMB2 section |
| SFTP server model | New, with an independent decoder so that codec bugs are not mirrored | The same seeded fault-free workload against OpenSSH on 127.0.0.1:2222, results and status codes diffed; paramiko and the OpenSSH `sftp` client against the model (over the Layer B russh server) |
| Simulated disk (`SimSys`) | New | The same seeded sequence on `RealSys` in a temp directory on Linux and Windows; results and final trees diffed. fsspec remains ground truth for semantics (`crates/fsfast-local/tests/fsspec_differential.rs:460-503`) |

The reference clients are already installed in `.venv` (s3fs, botocore,
gcsfs, adlfs, google-auth, smbprotocol, smbclient, paramiko) and
`/usr/bin/sftp` and `/usr/bin/smbclient` exist. `dst serve --model <name>`
puts a model behind a real listener for them; that run is not
deterministic and does not need to be.

Service models are written as pure state machines,
`handle(&mut self, request, sim_now) -> response`, independent of the wire.
The same model then sits behind the request-level seam, behind the byte-level
origin, and behind a real listener.

**Contested behaviours.** Where emulator, documentation and reference client
disagree, the behaviour is a model option and seeds run it both ways. The
initial list: object move (`objects.move` is missing from fake-gcs-server,
`docs/dev/wave2-reports.md:402`); object versioning and generation
preconditions; the `fields` projection; conditional headers (`If-Match`,
`If-None-Match: *`) on every mutating call; Object Lock and the Content-MD5
requirement (a past bug, `docs/STATUS.md:308`); ADLS Gen2 rename; listing
consistency after delete; SMB `LARGE_MTU` and multi-credit behaviour
(`docs/STATUS.md:306`); SFTP `limits@openssh.com` and short reads.

**Real clouds.** None of the object-store code has been run against real
AWS, Google or Azure (`wave2-reports.md:423, 559`), and no emulator
validation can close that. A small scheduled real-cloud differential (one
bucket or container per provider, a few hundred fault-free operations
weekly, results diffed against the model) is the only thing that can; it
needs accounts and a small budget and is an owner decision (section 14).

## 7. Fault catalogue (common part)

Every fault belongs to a class that swarm testing can switch off.

| Class | Faults |
|---|---|
| Timing | Latency (base, jitter, per byte), stall shorter or longer than each timeout, slow peer, backpressure |
| Error before effect | Any `ErrorKind`, with or without `Detail` and `Retry-After` |
| Error after effect | The operation is applied, the response is lost (reset, 5xx, timeout). The single most productive fault for retry bugs |
| Hang | No reply ever |
| Partial effect | Part of a batch applied; crash between the steps of a multi-step operation |
| Stream | Short read, short write, split and coalesced frames at chosen boundaries, reset or EOF at byte N, half-close, black hole |
| Contract violation by the peer | Short data not at EOF, oversized data, wrong offset, lying length, unknown or duplicate reply ids |
| Malformed response | One field or one byte of an otherwise valid response mutated (lengths, offsets, counts, enum values, truncated XML or JSON) |
| Adversary | Unsigned or mis-signed frames where signing is required; a different host key; credential types the client does not support; replies that try to downgrade authentication |
| Capacity | Throttling from a server-capacity model (in-flight above C), credit starvation, handle exhaustion, ENOSPC |
| Identity and time | Credential expiry mid-operation, token endpoint down or slow or returning expired tokens, wall clock stepping forward or back independently of the monotonic clock, server clock skew |
| Concurrent mutation | A second actor overwrites, grows, shrinks, deletes or replaces between our steps |
| Consistency | Listing lag, stale read after delete (S3-compatible servers) |
| Cancellation | Drop the future at poll N; client-side timeout |
| Shutdown and panic | Drop the runtime with detached work queued; panic a task at poll N |
| Crash | Peer crash and restart; for local, power loss with partial persistence |
| Degenerate randomness | The entropy seam returns a constant or a short cycle |

Layer-specific additions are listed under each layer.

## 8. Layer by layer

Each subsection gives what is simulated, the seams with their code locations,
the specific faults, the first targets, and what the simulation does not
cover.

### 8.1 Core, engine, testkit, memory

**Simulated.** `SimFs<F: FileSystem>` wraps any backend (default substrate: an
isolated `MemoryFileSystem`) and injects the common catalogue per call,
including error-after-effect, partial batch effects, a crash between the copy
and remove steps of the default `mv_file`, capability masking (`append`,
`atomic_rename`, `conditional_create`) to drive the default method bodies in
`crates/fsfast-core/src/fs.rs`, and throttling from a capacity model for the
AIMD closed loop. `SimReadHandle`, `SimWriteHandle` and `SimPartSink` add
contract violations, scripted grow/shrink/replace during a read, close
failures, a write-handle state-machine checker, and a registry of open
handles for leak detection. The testkit suite itself runs over `SimFs` as a
meta-test: zero faults must pass for every seed and `parallelism`, and each
injected semantic fault must be caught by a named check.


**Seams.** Existing: virtual time, injectable handles and budgets, and
`blocking::allow_inline` (`crates/fsfast-core/src/blocking.rs:86-96`). To add:
`BTreeMap` at `reader/blocks.rs:39`; an explicit jitter source at
`retry.rs:100-103` and `testing.rs:79-88`; the wall-clock seam at
`fsfast-memory/src/store.rs:26`; `SuiteConfig.run_id` replacing
`unique_suffix()` (`fsfast-testkit/src/lib.rs:301-309`); memory's private
`spawn_blocking` (`lib.rs:118`) routed through core; the engine's 28
`tokio::spawn` sites moved to the spawn seam; explicit budgets and isolated
stores in every world; the atomics facade and the extraction of the pure
state machines for shuttle (section 4.6). The default `put_file`/`get_file`
in core (`fs.rs:357-419`) move from `tokio::fs` to `fsfast_core::localio`
in Phase 0, so their cancellation and failure behaviour is simulated from
Phase 1 on the in-memory `localio` backing, long before the full simulated
disk exists.

**First targets** (candidates from reading):

1. `FileReader::close` sets `closed = true` before awaiting `handle.close()`
   (`reader/mod.rs:747-754`); a cancelled or failed close makes a second
   `close()` return Ok without closing.
2. Core defaults never validate the exact-length contract of `read_at`
   (`fs.rs:271`, `404-408`, `502`, `585-589`); with an unpinned handle and a
   concurrent truncate, a short middle chunk gives a silently shifted copy.
3. Core `get_file` (`fs.rs:395-419`): cancellation leaves a truncated local
   file; it holds up to 16 x 8 MiB outside any memory budget; the
   destination is truncated before the first byte arrives.
4. Check-then-act in `makedirs` (`fs.rs:322-335`) and `touch` (`424-432`).
5. Memory append handles: two appenders both get Ok from `close()` while one
   writer's bytes are discarded (`store.rs:517-524, 560-564`).
6. Elastic semaphore: sustained `force_acquire` can starve an `acquire`
   indefinitely (`elastic.rs:102-108`).
7. Retry's total-deadline error is `ErrorKind::Timeout` (`retry.rs:201`),
   which is retryable and counted as congestion by AIMD (`aimd.rs:113`).
8. `PartUploader.accepted` is incremented before dispatch can fail
   (`upload.rs:388`).

**Not covered by simulation.** Interleavings between threads, in the CAS
loops and between synchronous critical sections: section 4.6. Debug-only
assertions (`readahead.rs:219`, `reader/mod.rs:692`, `upload.rs:455`): the
pull-request and nightly jobs run the debug profile, the weekly job adds
release.

### 8.2 HTTP transport and HTTP backend

**Simulated, in two stages.** From Phase 3, the `fsfast-http` backend and
the transport's retry, AIMD, idle-timeout and error-mapping code run over
the request-level `Wire` against the origin model: this already covers
range handling, redirects as seen by the backend, `Retry-After`, lost
responses and mid-body failures. From Phase 5 (section 5), the real hyper
client runs over `SimNet` streams with a simulated resolver returning
seeded multi-address lists (for `RotatingResolver`, `resolver.rs:37-43`), a
perturbing executor, and the byte-level origin model. The origin holds
objects with version, strong, weak or absent ETag, Last-Modified and
content type; index pages with awkward link shapes; and an upload log
recording whether each request body completed, was aborted or mismatched
its length.

**Layer-specific faults.** Every Range behaviour (correct 206, 200 ignoring
Range, capped 206, a larger range than asked, `Content-Range` with total `*`,
416 variants, multipart/byteranges, missing or lying headers); HEAD refused
or without length; HTTP/1.0 close-delimited bodies; chunked responses;
HTTP/2 flow-control stalls, `RST_STREAM(REFUSED_STREAM)` and `GOAWAY`
mid-stream; redirects of every code, chains, loops and redirected uploads;
408/429/5xx with `Retry-After` as seconds or as a date; error bodies that
are empty, huge or dripped; an idle keep-alive connection closed exactly as
the next request is sent; an early response before the upload completes; a
forward proxy answering 407.

**Seams beyond the wire.** Clock for `parse_retry_after` (`error.rs:183`);
proxy environment read once into `HttpConfig` (`client.rs:143-148, 397-401`);
`RequestBody::File` (`request.rs:176-185`), the `get_file` sink
(`fsfast-http/src/lib.rs:938-1022`) and the CA bundle read (`client.rs:130`)
through `fsfast_core::localio`.

**First targets.**

- A. An aborted or dropped streaming upload may be committed as complete:
  `crates/fsfast-http/src/write.rs:122-125` drops the channel sender before
  the task, which hyper sees as a clean end of body. The existing test
  covers one schedule.
- B. `read_error_body` (`client.rs:411-430`) has a per-chunk timeout but no
  overall bound and holds the host permit.
- C. `get_file` cleanup runs only on error, not on cancellation
  (`fsfast-http/src/lib.rs:920`).
- D. Reusable bodies up to 16 MiB are not progress-tracked
  (`request.rs:24-30, 159-163`): a slow but progressing upload times out and
  is retried.
- E. A close-delimited body cut by a connection close is indistinguishable
  from EOF (`lib.rs:547-565, 439-454, 611-620`).
- F. `download()` does not retry a failure in the middle of a body
  (`lib.rs:577, 613`) while `cat_file` does.
- H. Concurrent `adopt_whole` versus `whole()` (`handle.rs:194-229`).
- Wire byte counters were never audited (`STATUS.md`); the model's byte
  counts are the oracle.
- Per-call request options: a mutant drops them (a past bug in the Python
  class, `docs/STATUS.md:341`); the origin model records every header it
  received per call.

**Not covered.** Certificate verification, the OS trust store, real DNS:
existing real-socket tests. The cross-task relaxed atomics in `idle.rs:42-97`:
the executor's perturbation, plus a shuttle model of the extracted counters.

### 8.3 S3, GCS, Azure

**Simulated.** The three service models and the identity servers of
section 6, all reading the simulated clock so that tokens and signatures
really expire. Server-side signature checks run against the simulated clock:
SigV4 with the 15-minute skew window, Azure Shared Key with the 15-minute
`x-ms-date` window, SAS start and expiry, bearer expiry.

**Seams.** The wire (section 5). The clock at about 35 call sites
(section 4.2); several functions already take `now` as a parameter and need
only the caller changed (`s3/src/sigv4.rs:230, 328`, `gcs/src/lib.rs:285`,
`gcs/src/auth/mod.rs:100`, `azure/src/auth/token.rs:102, 442`). Randomness
at the sites in section 4.2. Blocking work through core
(`s3/src/client.rs:353`, `read.rs:636`, `write.rs:876`,
`gcs/src/read.rs:681, 767`). The environment is already injectable (`Env`,
`GcsEnv`, `EnvFn`); credential, profile and ADC file reads and the local
side of `get_file`/`put_file` go through `fsfast_core::localio`;
process-based providers (`s3/src/credentials/process.rs:112`,
`azure/src/auth/token.rs:470`) are replaced by scripted providers through
the existing traits.

**Layer-specific faults.** Lost response after commit on every mutating
call; `SlowDown`/429/`ServerBusy` bursts; 200-with-error bodies; connection
reset mid-upload with partial persistence (GCS) or none (S3 part, Azure
block); credential expiry between parts, between pagination pages, between
retry attempts; pagination oddities (empty pages with a token, repeated or
cyclic tokens, mutation between pages); server-side expiry of resumable
sessions and multipart uploads; a region redirect appearing mid-run; a
second client on the same keys between HEAD and commit.
Malformed XML and JSON in listings and error bodies. From the adversary:
identity servers returning unsupported or malformed credential types, and
service responses that would only be acceptable to an unauthenticated
client.

**Configuration fuzzing.** A generator over `from_options` dictionaries,
AWS config and credentials files, and ADC JSON, with two oracles: a
differential against the reference library's own parser (botocore,
google-auth and adlfs are installed), and the property that an unknown or
unusable setting is an error, never ignored. Past bugs of this kind: a
missing `AWS_PROFILE` silently ignored, `s3_additional_kwargs` overriding
per-call headers, an unsupported ADC type falling back to anonymous access
(`docs/STATUS.md:311-312, 333`).

**First targets.** The documented open issues will fail first and need a
decision each (section 14): false `AlreadyExists` after a lost response on
create-only writes (`s3/src/write.rs:351-367, 200-236, 801-818`,
`gcs/src/write.rs:428`, `azure/src/write.rs:300-321`); false `NotFound`
after a lost DELETE response (`azure/src/ops.rs:546-564`,
`gcs/src/ops.rs:120-133`); signatures reused across delayed transport
retries. New candidates: the Azure token cache has no cool-down after a
failed refresh (`token.rs:650-697`); S3 `CompleteMultipartUpload` retried
after a lost response gets `NoSuchUpload`, and `close()` then reports
`NotFound` and aborts a committed object (`write.rs:200-236, 451-456`); GCS
`mv` falls through to copy+delete after a `moveTo` that actually succeeded
(`ops.rs:245-257`); the GCS rewrite loop is unbounded (`ops.rs:171-200`);
Azure listing guards only against an identical consecutive marker
(`list.rs:145-146, 174-175`); S3 small-object append has no `If-Match`
(`write.rs:709-717`); S3 `strict_delete` decides existence from a LIST
(`ops.rs:120-193`); a backwards wall-clock step keeps an expired token in
use.

**Not covered.** Fidelity to the real cloud services beyond what the
reference clients and emulators establish (section 6). Thread-level races in
the credential caches: parallel chaos, and shuttle if the Phase 0 spike
passes (section 4.6); their await-level races are in the simulation.

### 8.4 SMB

**Simulated.** A strict SMB2 server model over a `SimNet` stream: NEGOTIATE
for all five dialects with configurable limits, SESSION_SETUP with NTLMv2,
TREE_CONNECT with per-share encryption, strict credit accounting (a bitmap
of the MessageId window; the server kills the connection on a reused or
out-of-window id), compound handling with responses either compounded or
split, an in-memory tree with Windows semantics that doubles as oracle
state, async responses (`STATUS_PENDING` then a late final), CANCEL, and up
to four connections sharing one tree. Real signing and encryption run in the
main configuration with seeded randomness; a plaintext 2.1/3.0 configuration
gives fast, shrinkable schedules.
The server records every request and its apply state (ground truth for
family 2) and holds async operations pending until CANCEL (family 4).

**Seams.** S1 stream generics (`conn.rs:54-55, 323, 329-331, 1320, 1428,
1457`); S2 connector (`client.rs:298-333`); S3 `tokio::time::Instant` at
`conn.rs:346, 443, 448` and `handle.rs:121, 142, 278, 426`, wall clock for
`ops.rs:668`; S4 randomness through `crypto/mod.rs:33` (NTLM already has a
fixed-value override at `auth/ntlm.rs:1113, 1158`); S5 ordered drains at
`conn.rs:433` and `client.rs:412`, an injectable budget at `handle.rs:405`.
The sim stream must implement partial vectored writes, which exercises the
accounting at `conn.rs:1475-1488`. About 2-3 days for the seams.

**Layer-specific faults.** Reset at the byte boundaries the reader treats
specially (4, 4+80, `data_offset`); reordered, duplicated and unknown
responses; interim then never a final; CANCEL racing the final success;
credit grants of zero, fewer than charged, or a huge burst; unsigned
`NETWORK_SESSION_EXPIRED` mid-compound; short READ and WRITE counts;
signature and GCM tag corruption; unsolicited oplock breaks; copy-chunk
limit renegotiation mid-stream.
Any single header or body field of a valid response mutated. From the
adversary, with signing required: unsigned or mis-signed interim, final and
credit-granting frames, and frames signed with SessionId 0. The security
oracle requires a connection error and no effect: no data delivered, no
credits accepted, no state changed by an unauthenticated frame. This is the
oracle that decides candidates 2 and 8 below.

**First targets.**

1. Lost WRITE status on cancellation: `complete_one` pops the in-flight
   WRITE before awaiting its response (`handle.rs:422-446`). This is the
   pattern already fixed in SFTP and still present here.
2. Unbounded wait after an interim response (`conn.rs:1088`); interim
   responses are processed without signature verification (`conn.rs:736`).
3. Credit `acquire` can wait forever when abandoned requests keep
   `outstanding` above zero (`credits.rs:84-108`).
4. Session-expiry retry re-runs non-idempotent operations
   (`client.rs:378-391`).
5. A short READ before EOF is treated as EOF (`handle.rs:133-136, 152,
   298-300`); reads are bounded by size at open (`185-189`).
6. Copy cleanup after a mid-copy failure leaves a truncated destination
   (`copy.rs:219-238`).
7. Background work on drop reordered after later requests
   (`handle.rs:625-657`, `ops.rs:294-317`).
8. Unauthenticated credit grants (`conn.rs:714, 721, 915`).
9. The pool holds the `connecting` lock across retries with backoff
   (`client.rs:257-262`).

**Not covered.** Windows, ksmbd and Azure Files quirks, Kerberos: live
interop. Reader-versus-caller data races (`conn.rs:640-649`): shuttle on the
extracted pending-map protocol, and parallel chaos.

### 8.5 SFTP

**Simulated.** Layer A, the main vehicle: an SFTP v3 packet model beneath
`PacketTx`/`PacketRx`, with an in-memory POSIX tree whose names are bytes, a
handle table, a second client, and four personas (OpenSSH-faithful; minimal
v3 with no extensions; quirky but legal; hostile). Connector-level faults go
through the pool seam. Layer B, fewer seeds: the real russh client against
`russh::server::run_stream` over a `SimNet` stream, bridged to the same
model, to reach connect, auth, host keys, rekey, keepalive and window code.

**Seams.** Expose the in-memory packet pair (`session.rs:1139-1178`, today
`#[cfg(test)]`); `Connector` at `pool.rs:236-270`; dialer at
`ssh/connect.rs:543-553` with hooks for rekey limits (the config at
`connect.rs:525-541` uses defaults, so rekey happens only after 1 GiB);
`tokio::time::Instant` at `pool.rs:17, 168, 201`, `fs.rs:169, 658, 712,
1034` and `handle.rs:414`; wall clock at `fs.rs:75`; ordered pending map
(`session.rs:147, 163`); the 14 `tokio::spawn` sites moved to the spawn
seam; blocking work through core (`pool.rs:228`, `auth.rs:308, 348`,
`fs.rs:950, 977, 1025`); ssh_config, known_hosts and key files through
`localio`; home and user resolved into the options
(`ssh/mod.rs:13-37`); the learned host keys made per-instance; a request-id
seed (`session.rs:601`) to test wraparound. About 6 days.

**Layer B is byte-exact.** russh takes all its randomness from
`rand::rng()` (section 4.2), not from aws-lc, so with the entropy
interposer and the `select!` seed (its client loop uses an unbiased
`select!`, `russh-0.65.4/src/client/mod.rs:1435`) the whole SSH byte stream
is a function of the seed. Faults can therefore be placed at byte offsets as
well as message numbers, and byte-exact replay of Layer B is an exit
criterion of Phase 5.

One trap is designed around. russh measures time since the last rekey on
`std::time::Instant` (`russh-util-0.52.0/src/time.rs:2`,
`russh-0.65.4/src/session.rs:770`) but sleeps for the remainder on tokio
time, re-arming the sleep on every loop iteration
(`client/mod.rs:1432-1433`). Under a paused tokio clock with a real std
clock, the std clock barely moves, so a time-based rekey would fire only
after a full `rekey_time_limit` of idle virtual time and never "N seconds
after the last rekey under traffic" as in production. Layer B therefore (a)
triggers rekey through `Limits::rekey_write_limit` and the read limit
(`russh-0.65.4/src/lib_inner.rs:266`), which are byte counts and
deterministic, and (b) runs with the clock interposer, so that russh's std
clock is the virtual clock and time-based rekey behaves as in production.
Layer B is on the exemption list of the clock-override comparison for this
reason.

**Adversary.** The Layer B server presents a different host key on connect,
on a non-default port with `HostKeyAlias` set (a past bug: the pinned key
was skipped, `docs/STATUS.md:319`), and on rekey (reported open,
`docs/dev/wave2-reports.md:289`). Oracle: connection error, no request
sent. ssh_config is fuzzed with a differential against paramiko's and
sshfs's parsers; `IdentityAgent $VAR` (`docs/STATUS.md:326`) is one of its
seeds.

**First targets.** `close()` racing the foreground connect leaves a live
connection in a closed pool (`pool.rs:160-161`); a timed-out request does
not poison the session, so a black-holed connection is handed out forever
(`session.rs:738-745`); the detached writer task can outlive `fs.close()`
(`session.rs:603`); the `growing` flag stays set after a panic or shutdown
(`pool.rs:172, 206`); request-id reuse after wraparound (`session.rs:179-186,
275`); `cp_file` removes a destination that existed before
(`fs.rs:935-938`); `get_file` truncates first and leaves a partial file on
cancellation (`fs.rs:1026, 1057-1059`); rekey mid-pipeline with an unbounded
`out` queue (`session.rs:150`); an empty DATA reply mid-file treated as EOF
(`handle.rs:215-219`); operations that bypass `run()` get no retry
(`fs.rs:223-296, 657, 698, 1063`).

**Not covered.** Races between the synchronous sections of
`session.rs:155-292` on different threads: the shuttle model of the
extracted submit/fail/dispatch protocol, which replaces the sleep-based test
at `session.rs:1189`, with the submit-after-drain mutant as its proof.

### 8.6 Local filesystem

**The seam.** The crate has no abstraction today: `ops.rs`, `stat.rs`,
`handles.rs` and `lib.rs` call `std::fs` and rustix directly. `trait Sys`
is defined at the granularity of the calls production makes today, one
method per std or rustix call actually used, so that `RealSys` (a
zero-sized type) is a one-to-one forwarding shim and production behaviour
does not change at all. That matters because the crate leans on composite
std operations that are not single system calls and must not be
re-implemented in production code: `fs::remove_dir_all` (`ops.rs:324, 333,
336`; std's version is `openat`/`unlinkat`-based and hardened against
symlink races), `io::copy` between files (`ops.rs:142, 225`; std selects
`copy_file_range` or `sendfile`), `fs::canonicalize` (`ops.rs:73`), and
`create_dir_all`. `Sys` therefore has methods such as `remove_dir_all`,
`copy_file_contents` and `canonicalize` next to `open`, `read_at`, `write`
(returning a count, so short writes are expressible), `rename`, `unlink`,
`set_len` and the rest. Two types change in the crate's internal
signatures: `type File` becomes an associated type of `Sys` (there are 13
`OpenOptions` and 9 `FileExt::read_at` uses on `std::fs::File`, and
`lib.rs:301` returns `(std::fs::File, std::fs::Metadata)`), and a
crate-owned `Stat` replaces `&std::fs::Metadata`, which a simulator cannot
construct (`ops.rs:66-86`, `stat.rs:104, 138, 235, 248, 265`). The method
count from the current call sites is about 40.

**The simulated disk.** `SimSys` models inodes, directories, symlinks, hard
links, FIFOs, two mounts (for EXDEV), permissions, a logical clock,
seed-shuffled readdir order, free-space accounting, and two layers of state
per inode: volatile (page cache) and durable. The decomposition of the
composite operations into primitive steps lives here and only here:
`SimSys::remove_dir_all` is a sequence of readdir, unlink and rmdir steps,
`copy_file_contents` a loop of reads and writes with short counts, and so
on, each step a point where something else can happen. That decomposition
is a model of what std and the kernel do, and it is validated by the kernel
differential (section 6). `SimSys` also implements `fsfast_core::localio`,
so the same disk backs the local side of every other backend.

turmoil's filesystem shims were considered and not chosen: they give no
pre-emption between syscalls and no short writes, and they would be injected
by a `cfg` import alias, which is exactly the code fork this plan avoids.

**What can happen between two `Sys` calls, and how.** Three different things
need three mechanisms, and only the last is expensive.

- *The second actor* (another process) is a pure mutation of the model. It
  runs synchronously inside the `SimSys` call, before or after the call's own
  effect, chosen by the schedule stream. No suspension is needed.
- *A crash* is a flag: the chosen call and every later one return a sentinel
  error, the world discards whatever the closure then does, and the durable
  state at the chosen point is materialised.
- *Another fsfast operation* running between two calls of one blocking
  closure requires suspending a synchronous `FnOnce`
  (`crates/fsfast-core/src/blocking.rs:89-99, 120-140`; the crate has 36
  dispatch sites, and closures such as the cross-device move at
  `ops.rs:318-336` make several calls each). That cannot be done on the
  world's own thread. Under simulation the blocking hook therefore runs each
  closure on its own OS thread, and a baton (mutex and condition variable)
  ensures exactly one thread in the world is runnable at any time, as
  shuttle does. Each `SimSys` call hands the baton back to the world thread,
  where the seeded scheduler decides who runs next: the runtime, this
  closure, or another parked closure. A scheduler task stays ready while any
  closure is runnable, so the paused clock cannot jump over pending blocking
  work (tokio inhibits auto-advance only for its own `spawn_blocking`,
  `tokio-1.54.1/src/runtime/blocking/schedule.rs:25`). Closure threads carry
  the world context (interposer, clock, `SimSys` handle) and enter the
  world's runtime handle as pool threads do in production; like pool
  threads, they do not see the caller's `allow_inline` flag. The scheduler
  and its determinism tests (position independence with closures in flight)
  are budgeted at about a week.

Required first: route the three direct `spawn_blocking` calls
(`handles.rs:454, 477, 601`) and the `Drop` path's `rt.spawn` and raw thread
(`handles.rs:597, 607-609`) through the core wrapper. Every scenario runs in
both pool mode and inline mode (`blocking.rs:34-41`), because the same
operation has two execution shapes; in inline mode a closure runs to
completion on the world thread, as it does in production, and only the
second actor and the crash can intervene.

**Layer-specific faults.** ENOSPC that is sticky until space is freed, EIO,
EINTR, short write and short pread, EMFILE, EACCES, EXDEV, ENAMETOOLONG,
ELOOP, ESTALE, a FIFO open that blocks until a peer step runs, and crash.

**Crash consistency.** At seed-chosen points between primitive steps inside
`mv_file`, `cp_file`, `pipe_file`, `abort`, `close` and `Drop`, including
the steps inside a composite call, the world crashes, materialises a legal
durable state (ext4 ordered-mode rules: metadata operations ordered,
un-synced data any prefix or zero-filled), and reopens. The crate never
calls fsync, matching fsspec, so `close()` returning Ok promises nothing
after power loss today. The checker therefore starts with weak invariants
(after a move, source or destination holds the full old content, never
neither; no temp files or half-copied trees visible) and reports, rather
than fails on, lost un-synced data until a durability policy is decided
(section 14).

**First targets.**

- A. A write error is not sticky: after a failed drain, state stays `Open`
  and a second `close()` returns Ok with data missing
  (`handles.rs:512-524, 483-490, 449`). The same class as two bugs already
  fixed in GCS and Azure.
- B. A cancelled `abort()` leaks the file: state is set to `Aborted` before
  the first await (`handles.rs:535-537`).
- C. The cross-device temp name has no length check and is predictable
  (`ops.rs:279-290, 224, 324`).
- D. A cross-device directory move leaks the temp tree and has a window in
  which the destination does not exist (`ops.rs:330-332`).
- E. A cross-device move of a tree containing a FIFO hangs a pool thread
  forever (`ops.rs:261-267, 223`).
- F. Cross-device move durability (`ops.rs:345-354`).
- G. Append-mode undo truncates other writers' data (`handles.rs:547`,
  `lib.rs:570`, `ops.rs:146`).
- H. Check-then-act windows (`handles.rs:549-550`, `ops.rs:163-167, 121-136,
  449-452`, `lib.rs:113-117, 643-650`, `stat.rs:345-352, 380-382`).
- I, J, K. Drop during runtime shutdown (`handles.rs:597`); cleanup of
  read-only trees (`ops.rs:271, 324, 336`); reads racing shrink and grow
  (`handles.rs:183, 118-122`).

**Not covered.** Behaviour inside one syscall and real page-cache effects: an
optional privileged nightly on a size-limited tmpfs and a second mount
(`tests/cross_device.rs` skips today unless `FSFAST_TEST_LOCAL_XDEV_DIR` is
set).

**Windows.** The `cfg(windows)` logic (`ops.rs:53-62, 71-77, 437-444`,
`handles.rs:329-332`) is real code that only a Windows machine runs. The
fault-free local seeds are replayed through the real `RealSys` on the
`windows-latest` runner and diffed against the model's Windows personality,
so Windows findings are real findings; the name generator's reserved
characters, trailing dots and case-only differences matter most there. The
simulated Windows personality is kept for what the runner cannot do (faults
and crash states), and those findings are labelled "simulated Windows".

### 8.7 Python bridge

The bridge cannot be made deterministic end to end. Its job is to hand work
between Python threads, the interpreter lock, an event loop and a
multi-threaded runtime, and those hand-offs are the product. Three tiers.

**Tier A: model checking without an interpreter.** A `crate::sync` facade
(`runtime.rs:49, 367-368`, `gate.rs:43`, `owned.rs:13`); process-global
statics turned into instance state so a model can build a fresh one
(`gate.rs:61-71`, `runtime.rs:84-98`); clock and parker traits (precedent:
`run_with_signal_checks` already takes its interval and signal check as
parameters, `runtime.rs:444-450`); and the async completion machine
(`runtime.rs:692-1046`) extracted from pyo3 behind two small traits.
Properties: no lost wake-up in `ThreadWaker` (`runtime.rs:383-414`); every
wake after a pending poll leads to exactly one more poll
(`751-765, 790-828`); no stranded completion (`1000-1008, 1017-1021`); a
future is polled by one thread at a time and dropped exactly once after
cancel (`833-882, 899-914`); the fork gate's guarantee (`gate.rs:115-139,
172-232`); exactly one live runtime per fork generation (`runtime.rs:196-231`)
and the same for `FsInner::slot` (`ops.rs:91-106`). loom's model of timeouts
is "never", which is the point: the 100 ms re-poll (`runtime.rs:482-488`)
masks lost wake-ups in production exactly as it would in a test.

**Tier B: a simulated runtime mode, driven from Python.** Under a test-only
`sim` feature that never ships in wheels, `RuntimeSlot` gets a variant that
runs the future and the runtime driver on the calling thread with paused
time, sends blocking steps to the baton scheduler, delivers async
completions through an explicit `_core._sim_step()` called by a
virtual-time asyncio loop in the tests, and turns the busy-wait decisions
(`runtime.rs:971-989, 799-809`) into seeded booleans.
`_core._sim_fork()` advances the fork generation in-process, which
exercises every `generation != fork_generation()` branch
(`runtime.rs:200-224, 1167-1207`, `ops.rs:91-106`, `file.rs:116-134,
692-697, 752-758, 814-823`); it exercises nothing about the operating
system's fork, which is Tier C's job.

Tier B composes with the backend worlds. With the `sim` feature,
`make_filesystem` (`python/fsfast/_base.py:182`) builds the real S3, GCS,
Azure, HTTP, SMB, SFTP and local backends inside a world: the wire,
connector, clock, entropy and disk seams are the ones of sections 4.3 and
8.2 to 8.6, and the peers are the same service models. A generic
`SimFileSystem` over `SimFs` is registered next to memory
(`registry.rs:228`) for the cheap first tier. So each real Python class
runs against its real Rust backend and a faulty simulated service, which
is where the past Python bugs lived (section 8.8). hypothesis
`RuleBasedStateMachine` drives it from one seed; each example runs in a
fresh Python thread, `PYTHONHASHSEED` is fixed, and dependency entropy
comes from the custom getrandom backend (section 4.2).

*Re-entrancy.* A seeded injector can run a Python callable that re-enters
fsfast, as a signal handler or a `__del__` would. It fires not only at the
signal-check tick (`runtime.rs:426-428`) but at every point where the bridge
re-acquires the GIL (the returns of `py.detach` at `runtime.rs:248, 284,
300, 627, 657, 905, 1031`, and argument conversion, buffer handling, `close`
and `__del__`), and the callable may call any file or filesystem method,
including `close`. A re-entrant acquire of a non-reentrant lock on the only
thread would block forever, so Tier B depends on the lock instrumentation
and watchdog of section 4.5: the past signal-handler deadlock
(`docs/STATUS.md:340`) must be reported as "self-acquire of lock L at these
two stacks", not as a timeout.

Honest statement of the trade-off: Tier B diverges from the production
architecture, which relies on worker threads for I/O and timers and a real
blocking pool. Tier B tests the bridge's logic (argument conversion, batch
semantics, cancellation, file-object state, fork-epoch handling, signal
re-entrancy) and the Python classes. It does not test the thread hand-offs.
Those are covered by Tier A, which shares the extracted state machines with
production, and by Tier C.

**Tier C: what cannot be deterministic.** Named failpoints
(`sim::point("...")`, no-ops unless the feature is on) at
`file.rs:411, 433, 439-442`, `gate.rs:129-130`, `runtime.rs:810-826,
856-861, 894`; tests park a thread at a point, then fork, cancel or close
from another. This replaces "fork 40 times and hope"
(`tests/python/test_concurrency.py:365-407`). These tests and the
hypothesis machines run on Linux and on the `macos-latest` runner, because
fork behaviour is the operating system's: the `SIGTRAP` in forked children
(section 4.2) existed only on macOS, and the macOS wheel job is today the
only place forked children run there (`docs/dev/ci.md:87`). The fork-free
subset runs on `windows-latest`. ThreadSanitizer over the concurrency tests
on a free-threaded CPython, which needs a non-abi3 build (`Cargo.toml:47`
pins abi3; the `gil_used = false` declaration at `lib.rs:108` is
unexercised today). AddressSanitizer for `buffer.rs` and
`convert.rs:376-416`. `sys.setswitchinterval(1e-6)` stress on GIL builds.
Optionally `rr` chaos mode to record a failing stress run.

**First targets.** C1: a child process deadlocks, uninterruptibly, on a
file object another parent thread was using at fork (`file.rs:433-452,
415-417`). C3: a cancelled async `open_write` whose result arrives anyway is
dropped, and the writer's `Drop` commits in the background, so a timed-out
open can replace an existing object with an empty one (`runtime.rs:886-895`,
`file.rs:1054-1085`). C2: the child drops the parent's backend
(`ops.rs:91-106`). C5: inline blocking steps run inside the fork gate
(`runtime.rs:462-465`). C7-C10 as listed in the survey.
A cancelled Python call whose Rust result arrives anyway is checked in
general, not only for `open_write`: the ground-truth log shows what the
backend did after the caller was told the call was cancelled.

### 8.8 Python layer

The Python layer is not one generic class. It is `_base.py` (1,298 lines),
`_file.py`, `_objstore.py`, and eight backend classes with their own logic:
`_s3.py` (747 lines), `_azure.py` (721, with its own dircache handling and
about 15 `invalidate_cache` call sites, for example 363-424, 504-546,
595-701), `_gcs.py` (574, invalidation at 243-509), `_http.py` (437, a
separate dircache at 211-228), `_smb.py`, `_sftp.py`, `_local.py`, and
`_memory.py` (`MemoryRWFile` at 21-58); and on the Rust side
`crates/fsfast-py/src/ext.rs` (backend extras), `filesystem.rs`
(`invalidate_cache` at 973-979), `errors.rs`, `out.rs` and `registry.rs`.
The fixed Python bugs were in exactly this code (`docs/STATUS.md:338-347`).

**Simulated.** One hypothesis state machine per backend class on the Tier B
runtime, with a Python reference model extended for the listings cache,
transactions and file-object position. Injectable sources replace
`uuid.uuid4` (`_base.py:1279`), the spool name (`_file.py:120`) and the
cache expiry clock. Filesystems are built with `skip_instance_cache=True`.

**Oracles specific to this layer.**

- *Listings cache.* With the cache on, every `ls`, `info`, `exists` and
  `find` result must equal the model's state at some instant after the last
  mutation this client completed. After every operation the cached answer is
  compared with a fresh, uncached one.
- *Call shapes.* Every mutating method is generated in all the shapes fsspec
  accepts: positional and keyword destinations, single paths and lists,
  recursive or not, with and without trailing slashes. The mutant
  "invalidation wrapper ignores a keyword destination" must be caught.
- *Exception types.* Each injected native error must surface as the
  exception class and `errno` that the reference library raises for it
  (s3fs, gcsfs, adlfs, fsspec's smb, sftp, http and local). The mutant is
  `SSH_FX_BAD_MESSAGE` raised as `ValueError`.
- *Per-call options.* Options passed to a single call must reach the
  service model on that call and no other.
- *File objects.* Position, `readline`/`readlines(hint)`, `seek` shapes,
  `_fetch_range`, growth of the underlying object after open.

**First targets.** C4: an `ls` in flight across a concurrent mutation
stores a pre-mutation listing after the invalidation
(`_objstore.py:200-201, 210-211, 304-321` against `58-79`); the same class
as the fixed stale-listing bug. C6: a spooled transaction commit that fails
sets `_spool` to `None` anyway, and a later `commit()` returns silently with
the data gone (`_file.py:429-442`).

**Not covered.** fsspec's own machinery (instance cache, IO thread at
`_base.py:199-200`). The existing parity and compliance suites remain.

### 8.9 CLI

The CLI is a thin layer of about 5,000 lines over the backends, and it had
more confirmed findings than any other area: 14, three of them critical
(`fsf rm -r` on a symlink deleted the link target's contents; `rm -r
abfs://` deleted every container; location parsing panicked on multi-byte
UTF-8; `docs/STATUS.md:348-362`). Its own nondeterminism is small: a
multi-thread runtime built at `crates/fsfast-cli/src/cli.rs:561`, Ctrl-C
handling at `cli.rs:487`, the environment at `cli.rs:403`, the global
fastrand at `commands.rs:460`, and a timer at `commands.rs:335`. The
benchmark already takes a `--seed`.

**Simulated.** A `sim` backend set registered in `backends.rs` behind a
feature (the file already has one constructor per backend at lines 64-172),
a runtime-builder parameter so `run(cli)` can execute on the simulated
runtime, and an injectable cancel future in place of `ctrl_c()`. The CLI
world runs over the backend worlds, not only over memory, because memory
has no symlinks, no bucket or container root and no folder markers, and
those are where the critical bugs were: `SimSys` local with symlinks and
two mounts; the S3, GCS and Azure models with several buckets and
containers and with folder markers. The workload is random command lines
(`ls`, `cat`, `cp`, `mv`, `rm`, recursive copies, the eight benchmark
workloads) with faults and an injected Ctrl-C at a seed-chosen poll.

**Adversarial arguments.** Empty path, bare scheme (`abfs://`, `s3://`),
trailing slashes, `.` and `..`, the name alphabet of section 4.4 including
multi-byte and non-UTF-8 names, and URLs carrying credentials. The parsers
(`parse_location` at `target.rs:100`, `parse_opt`, `parse_size`) also have
fuzz targets with a no-panic oracle (section 4.8).

**Oracles.** The model's final state; exit code and stderr consistent with
the result; partial-failure reporting for recursive operations; after a
cancel or a fail-fast error, no handle or upload left open and no partial
destination beyond what the backend's contract allows; seeded secrets never
appear in stdout or stderr. And **blast radius**: a command may change only
paths under its destination or removal arguments after symlink-aware
resolution. Every world is pre-populated with tripwires (sibling buckets
and containers, the targets of symlinks, files outside the argument
prefixes) whose content must be unchanged at the end.

The cheap first tier (Phase 1) needs no simulated backends for the worst
bugs: the blast-radius property runs the real `fsf` logic against a real
temporary directory with symlinks and against `SimFs` with several roots.

**Not covered.** Real signal delivery and process exit: the existing
`tests/cli.rs` and `tests/regressions.rs`, and the CI smoke benchmark, which
will also run through the fault proxy.

## 9. The fault proxy: a complementary, non-deterministic tier

**What.** toxiproxy (a TCP proxy with a control API for latency, bandwidth
limits, connection resets, timeouts and data slicing) placed in front of the
emulators that `scripts/test-services.sh` already starts: RustFS, Samba,
OpenSSH, fake-gcs-server, Azurite. A seeded driver derives a fault plan,
applies it through the control API while running the FileSystem-level
workload with the adversarial name generator, and checks the result. The
proxy is a new listener; the shared services themselves are never stopped
or reconfigured.

**Where it fits.** It is the only tier that tests the unmodified shipped
client (real reqwest until the swap, real russh crypto, real kernel
sockets) against real server implementations. It needs no refactoring, so
it is built in Phase 0 and produces findings on all five network backends
while their seams are still being built. In the same spirit, Phase 0 adds
lost-response faults to the mocks the crates already have (the S3 mock at
`crates/fsfast-s3/tests/requests.rs` already has a fault table). The proxy
is also the standing cross-check that the models have not drifted from the
real servers, and it is the main coverage for reqwest's own code if the
HTTP fallback is chosen.

**What it cannot do.** The fault plan is reproducible; the timing is not, so
a failure is a statistical reproducer ("fails about one run in N with plan
P"), not a seed. There is no ground truth from inside the server, so this
tier uses the weaker oracle: an operation that failed or was cancelled
after its request could have left may or may not have been applied, and
the set of admissible states collapses at the next observation. It cannot
inject server-side faults (lost response after commit is approximated by
cutting the response direction), credential expiry, or anything about the
clock. It works at TCP level, which is sufficient because every local
emulator speaks plaintext. Any failure it finds is ported into the
simulator as a fault-class or model addition so it becomes deterministic.

**Antithesis** (a commercial deterministic hypervisor) is the only option
that would make this tier seed-exact, including CPython and the kernel
filesystem. It is optional and listed as a decision.

## 10. CI

No throughput has been measured. The budgets below are therefore expressed
as time, not as seed counts: each world gets a number of minutes, runs as
many seeds as fit, and the job reports the count. Fixed counts would be
fiction: SFTP Layer B and SMB with encryption run real key exchange and AES
in a debug build, the Python tier runs an interpreter, and seeds per second
will differ between worlds by one or two orders of magnitude. Phase 0
replaces the allocations below with measured ones.

**Build cost.** Simulation builds set `--cfg tokio_unstable` through
`RUSTFLAGS`, which changes the fingerprint of every crate including the
aws-lc-sys C build, so they cannot share a build cache with the existing
jobs. They get their own `CARGO_TARGET_DIR` and cache key. A cold cache
means one more full dependency build, comparable to the existing clippy and
test jobs (which carry 45 and 60 minute timeouts,
`.github/workflows/ci.yml:57, 114`); the 10-minute pull-request budget
assumes a warm cache. The Python simulation build
(`getrandom_backend="custom"`) is a third configuration and is built only
in the nightly and platform jobs.

| Job | When | Content | Budget (4 cores) |
|---|---|---|---|
| `dst-pr` | Every pull request | All corpus cases; fresh seeds for a fixed time per world (seed base = commit hash, so each PR explores new ground); double-run and position-independence checks on 20 seeds per world; debug profile | 10 minutes wall with a warm cache, 4 worlds in parallel |
| `dst-lint` | Every pull request | clippy `disallowed-methods`/`disallowed-types`; the grep lint; the shared-state site list (section 4.6); check that release features exclude `sim` | 2 minutes on top of existing clippy |
| `dst-models` | Pull requests touching the listed files | shuttle models, 1,000 schedules each; loom models | 5 minutes |
| `dst-nightly` | Nightly | Seed farm in the debug profile, a time slice per world; a rotating subset of mutants; fuzz targets, a few minutes each, corpora kept; parallel chaos without sanitizer; clock-override comparison; coverage and cancellation-point reports; model-versus-real differentials and reference clients against the models; fault-proxy runs | 3 hours |
| `dst-platform` | Nightly | `macos-latest`: Tier C failpoint fork tests and the Python hypothesis machines. `windows-latest`: `RealSys` replay of local seeds and the fork-free Python subset | About 30 minutes each |
| `dst-weekly` | Weekly | Farm in the release profile; the full mutant set; cargo-mutants, time-boxed; Miri on memory and the pyo3-free bridge modules; parallel chaos under ThreadSanitizer; ThreadSanitizer and AddressSanitizer on the free-threaded build; cross-machine replay of a seed sample; the real-cloud differential if approved | 4-6 hours |

How the nightly three hours divide (43,200 core-seconds on 4 cores), as a
starting allocation: about 60% to the farm, which over roughly twelve
worlds is some 35 core-minutes per world per night; about 20% to mutants;
about 20% to fuzzing, differentials and the fault proxy. Mutants are stored
as source patches, so each one costs a rebuild of the patched crate and of
the one world binary that links it (debug profile, `-p`), then a few
minutes of seeds. That allows on the order of eight mutants a night, so the
full set of fifty or more rotates through in about a week, and runs
complete in the weekly job. The validation set (section 4.8) runs only at
phase exits.

Rules:

- A failing seed from any job is written as a case file. Once the bug is
  fixed the case joins `crates/fsfast-sim/corpus/<world>/` and replays on
  every pull request forever. The existing `proptest-regressions/` files are
  the precedent.
- The farm records commit and seed for every failure and deduplicates by
  failed invariant and first divergent event.
- Known-open issues live in an expected-failure list. An entry is keyed
  narrowly, by invariant, operation, fault class and code site (the first
  divergent trace event), so that a new bug with the same symptom on another
  path does not hide behind it. Each entry links to its decision and carries
  a budget of seeds per night; a rise above the budget turns the job red.
  An expected failure never ends a seed: the remaining invariants are still
  checked on that run. A seed that fails only expected entries is reported,
  not red. The list may only shrink without owner sign-off.
- Task panics are caught and reported as findings (`join_error` re-raises
  them, `crates/fsfast-engine/src/concurrency.rs:107`).
- Existing real-time tests that the simulation subsumes (for example
  `crates/fsfast-smb/src/tests.rs:377, 424, 920, 1012`,
  `fsfast-http-transport/tests/faults.rs:254-350`,
  `crates/fsfast-sftp/src/session.rs:1189-1223`) are retired only after the
  corresponding mutant is caught by the tier that replaces them.

## 11. Per-layer honesty table: same code or different code?

"Runs identically" below means: the same source, with interleavings explored
at await points. Interleavings between threads are explored only by the
tools of section 4.6.

| Layer | Code that runs identically in simulation and production | Code that differs or is skipped |
|---|---|---|
| Engine, core | All of it, at await level | Thread interleavings (shuttle on extracted state machines, parallel chaos); the blocking pool hand-off |
| Memory | All of it, at await level | Thread interleavings |
| HTTP over the request-level wire | Backend logic, retry, idle, AIMD, error mapping | The whole HTTP client below the `Wire` trait |
| HTTP (after swap) | Pool, HTTP/1 and HTTP/2 state machines, redirects, proxy logic, timeouts, retry, idle, AIMD | TCP socket options, real DNS, TLS verification, connection-task threading; h2's clock only through the interposer |
| HTTP (fallback) | Everything above the `Wire` trait | reqwest's assembly of the client |
| Object stores | All request building, signing, parsing, retry, multipart, auth caches | Cryptographic randomness is seeded; process-based credential providers are scripted |
| SMB | Framing, credits, signing, encryption, compound, retry, pool | `TcpStream` tuning; randomness is seeded |
| SFTP Layer A | Session, handles, fs operations, pool | SSH transport, auth, host keys |
| SFTP Layer B | Everything | russh's rekey clock runs on the interposed clock |
| Local | All logic above the std calls, both dispatch modes | The std calls themselves and what std does inside composite ones (modelled in `SimSys`, checked by the kernel differential); the pool hand-off is replaced by baton threads |
| Python bridge | Conversion, batch, cancellation, file objects, fork-epoch logic (Tier B); wake/poll/gate state machines (Tier A) | Thread hand-offs, eventfd, real fork, the GIL (Tier C and platform jobs only) |
| Python layer | Every backend class against its real Rust backend | fsspec's instance cache and IO thread |
| CLI | Command logic and output | Process exit and real signals |

## 12. Roadmap

Effort is in engineer-days (ed). An agent wave is one round of three to four
agents working in parallel on disjoint crates, followed by review; a wave
delivers roughly 15-20 ed. Phases overlap where their crates are disjoint.
The order puts first what needs no refactoring and what has the worst
record: of the 50 confirmed review findings, 23 were in the Python layer
and the CLI, and the parsers and the real emulators can be attacked before
any seam exists.

### Phase 0: foundations and the no-seam tools (20-24 ed, 1-2 waves)

Track A, the simulator (12-14 ed): `fsfast-sim` skeleton (world on its own
thread, the single seeded paused runtime, `SimNet` with `FaultStream`, the
interposer, poll perturbation and cancellation by poll count, trace hash,
`dst run/replay`); the five core seams (clock, entropy, task spawn, blocking
hook, `localio` with its in-memory backing) and core's `put_file`/`get_file`
moved onto `localio`; `clippy.toml`, the grep lint and the site-list script
in warn-only mode; `ModelFs`; the history recorder. Three spikes with
written pass/fail results:

1. hyper-util, tokio-rustls and russh `connect_stream` run over `SimNet`
   streams and give the same trace hash under double run and position
   independence (TLS excepted, by design).
2. shuttle's tokio support against the list in section 4.6.
3. Seeds per second per world type and profile, and cold and warm build
   times, to replace the allocations of section 10.

Track B, no seams needed (8-10 ed): the toxiproxy driver with the
ambiguity-aware oracle against all five emulators; fuzz targets for every
parser and codec of section 4.8; lost-response faults added to the existing
in-crate mocks.

Exit: one trivial world (memory under `ModelFs`, no faults) passes its time
budget of seeds with identical hashes under double run and position
independence; the canary tests behave as section 4.7 says; the spike
results are written down; the fault proxy and the fuzz targets run nightly
and their first findings are filed.

Depends on: owner decisions 1 and 2 (section 14).
Expected findings: decoder panics and unbounded allocations; lost-response
and retry bugs against the real emulators; residual nondeterminism.

### Phase 1: engine, core defaults, memory, testkit; first Python and CLI tier (28-33 ed, 2 waves)

Deliverables. Engine and core (12-14 ed): `SimFs` and the three handle
wrappers; engine and FileSystem workload drivers with the name generator and
virtual large objects; testkit meta-driver; the engine seams of section 8.1;
the cost oracle; Miri job for memory. Concurrency (4-5 ed): extraction of
the engine's pure state machines, their shuttle and loom models, and the
concurrency mutants. Python and CLI cheap tier (9-10 ed): the generic
`SimFileSystem`; failpoints; lock instrumentation and the watchdog;
reproductions of C1, C3, C4 and C6; the listings-cache state machine with
all call shapes on `SimFileSystem`; the CLI blast-radius property on a real
temporary directory and on multi-root `SimFs`, with adversarial arguments.
First mutants for each.

Exit: all engine, testkit and first-tier Python and CLI mutants caught
(including the three CLI criticals); every candidate in section 8.1 has a
reproducing seed or a written reason why it is not a bug; `sometimes!`
counters for each fault class non-zero; cancellation has hit every await
point of the core default methods.

Depends on: Phase 0.
Expected findings: close-after-failure in `FileReader`, short-read handling
in core defaults, `makedirs` race, truncated local files after a cancelled
`get_file`, memory append data loss, semaphore starvation, testkit checks
that pass broken backends, stale listings under concurrency, silent success
after a failed transaction commit, fork-child deadlock on a busy file
object.

### HTTP wire track (14-18 ed, parallel with Phases 1 to 3)

Deliverables: the request-level `Wire` trait with reqwest as the production
default (5-7 ed, early in Phase 1); the hyper-util/tower-http wire with
both timers set (8-10 ed); the dual-client comparison in CI (existing
suites and the wire-transcript differential on both clients; the fault
proxy with each).

Exit: both wires pass every existing suite; the pool-idle canary fires in
virtual time; transcript differences are zero or individually explained.

Depends on: owner decision 1.

### Phase 2: SMB and SFTP at packet level (35-41 ed, 2-3 waves)

Deliverables: SMB seams S1-S5 and the server model in plaintext, then with
signing and encryption, with ground-truth log and pending-operation
tracking; SFTP seams and the Layer A model with four personas; shuttle
models for the extracted SMB pending-map/credit and SFTP session protocols;
model validation (6-7 ed): Samba and OpenSSH differentials, smbprotocol,
`smbclient`, paramiko and `sftp` against the models, the published SMB
test vectors, replay of captured Samba sessions, NTLM server-side
verification; the adversary and the security oracle for SMB (3-4 ed).

Exit: both worlds in the pull-request job; all SMB and SFTP mutants caught,
each by its tagged tier; the reference clients complete their suites
against the models; candidates 1-9 (SMB) and the SFTP list have verdicts;
`tests/bench.rs` shows no throughput regression from the seams.

Depends on: Phase 0. Parallel with Phase 1.
Expected findings: lost WRITE status on cancel (SMB), unbounded waits after
interim responses and on credits, unauthenticated interim responses and
credit grants accepted, non-idempotent retry on session expiry, short read
as EOF, pool close races, black-holed sessions reused, id reuse.

### Phase 3: object stores and the HTTP backend over the request-level wire (44-51 ed, 3 waves)

Deliverables: clock and randomness conversion in the three crates; S3, GCS
and Azure models with ground-truth logs, and the identity servers;
the `fsfast-http` world over the request-level wire with the origin model
(4-5 ed); model validation (4-5 ed): emulator differentials and s3fs,
botocore, gcsfs and adlfs against the models, with the contested-behaviour
options of section 6; configuration fuzzing and the identity adversary
(4-5 ed); cost bounds on identity calls, parts and bytes; the
expected-failure list seeded with the documented open issues.

Exit: four worlds in the pull-request job; all object-store and HTTP
mutants reachable at request level caught; each documented open issue
reproduced by a named seed and either fixed or entered in the
expected-failure list with a decision; HTTP candidates B to F have
verdicts.

Depends on: Phase 0; the `Wire` trait; owner decision 3 for the
retry-ambiguity policy.
Expected findings: false `AlreadyExists`/`NotFound` after lost responses,
committed objects reported as failed, appends applied twice, refresh
storms, signatures expiring across backoff, unbounded rewrite and listing
loops, leaked uploads and sessions after cancellation, encoding errors on
awkward names, silently ignored settings.

### Phase 4: local filesystem (30-36 ed, 2 waves)

Deliverables: the `Sys` trait at today's call granularity (about 40
methods), `RealSys`, and the `File`/`Stat` change in internal signatures
(8-9 ed; behaviour-preserving, guarded by the 137-case conformance run and
the fsspec differential); `SimSys` with composite-call decomposition,
faults and the second actor (9-11 ed); the baton scheduler for blocking
closures with its determinism tests (about 5 ed); the crash checker with
weak invariants (3-4 ed); the kernel differential on Linux and the
`RealSys` replay on Windows (3-4 ed); `SimSys` as the backing of
`fsfast_core::localio` (2-3 ed).

Exit: local world in the pull-request job in pool and inline modes;
candidates A-K have verdicts; local mutants caught; local benchmarks
unchanged; the kernel differential shows no unexplained difference; every
backend's `get_file`/`put_file` now runs against the full simulated disk.

Depends on: Phase 0 blocking hook and `localio`. Can run parallel with
Phase 3.
Expected findings: non-sticky write errors, cancelled abort leaks,
cross-device move defects (temp name, FIFO hang, leaked tree), append undo
truncating other writers, Windows path and name handling.

### Phase 5: full wire layers (22-27 ed, 2 waves)

Deliverables: simulated connector, perturbing executor and resolver; the
byte-level HTTP origin model; the hyper-util wire promoted to the
production default and reqwest reduced to a dev-dependency; the object
store models moved behind the byte-level origin for most seeds; SFTP
Layer B with byte-exact replay, write-limit rekey and the host-key
adversary; SMB negotiate and session setup against the model for every
dialect and cipher.

Exit: the byte-level HTTP world in the pull-request job; reqwest is a
dev-dependency only (or the fallback is recorded); HTTP candidates A and H
have verdicts; Layer B replays byte for byte and covers the auth and
host-key matrix and a forced rekey mid-pipeline.

Depends on: the wire track; Phases 2 and 3.
Expected findings: aborted upload committed as complete, stale pooled
connection handling, truncated close-delimited bodies accepted at the
wire, host key not re-verified on rekey, CCM and low-credit SMB paths.

### Phase 6: full Python bridge, per-backend Python machines, CLI over the backend worlds (40-46 ed, 3 waves)

Deliverables: the sync facade and Tier A models (10-12 ed); the simulated
runtime mode and the deterministic asyncio loop (10-12 ed); composition
with the backend worlds, one hypothesis machine per backend class, the
exception-type and per-call-option oracles, re-entrancy injection at every
GIL re-acquisition point (10-12 ed); the non-abi3 free-threaded build with
sanitizer jobs, and the macOS and Windows platform jobs (5-6 ed); the CLI
world over `SimSys` and the object-store models (4-5 ed).

Exit: Tier A models green; Tier B machines for every backend class in the
nightly job and a subset in the pull-request job; Python and CLI mutants
caught; failpoint fork tests replace the probabilistic one and run on
macOS; `bench_overhead.py` unchanged.

Depends on: Phases 1 to 4; owner decisions 6 and 7.
Expected findings: background commit after a cancelled open, per-backend
cache invalidation gaps, wrong exception types, lost wake-ups masked by the
100 ms re-poll, re-entrancy deadlocks.

### Phase 7: hardening (14-18 ed, 1 wave, then ongoing)

Deliverables: the mutant set completed to one per confirmed behaviour
finding, with per-tier kill rates; cargo-mutants triage; parallel chaos
under ThreadSanitizer; full nightly farm with deduplication; coverage
report and swarm weighting; any lint still at warn level switched to deny;
retirement of subsumed real-time tests; a `docs/dev/dst.md` guide on
adding a world, a fault and an invariant; optional Antithesis trial.

Exit: every layer in the table of section 1 has a world in CI; no
`sometimes!` counter at zero; every mutant, including the validation set,
caught by its tagged tier; the expected-failure list is empty or every
entry carries an owner decision.

**Total: about 250-295 engineer-days (50-59 weeks of one engineer; sixteen
to nineteen agent waves, fewer in calendar terms because Phases 1 to 4 and
the wire track overlap).** Triage and fixing of findings are open-ended and
not included.

## 13. Risks and open questions

1. **Model fidelity.** A simulated peer finds bugs relative to our belief
   about the protocol. Mitigation is the three-way validation of section 6
   (real server, independent reference client, published vectors) and
   contested behaviours as options. The real cloud services cannot be
   validated from this setup without the real-cloud differential.
2. **Single-thread blindness.** Anything that needs two threads is invisible
   to the main simulator, and that includes plain mutex-protected code with
   no `await`. Section 4.6 is part of the plan, not an extra, and it is the
   weakest part: the site list is mechanical but the models are hand-made,
   and parallel chaos is probabilistic.
3. **Exploration quality.** Poll perturbation reorders tasks at every await
   point, but tasks spawned inside dependencies are outside it, and nothing
   proves a schedule space was covered. The evidence is the `sometimes!`
   counters, the cancellation-point report and the mutant kill rate.
4. **The baton scheduler** adds real threads to a deterministic simulator.
   If it cannot be made position-independent in Phase 4, the fallback is
   coarser: closures run atomically and only the second actor and the crash
   intervene, which loses fsfast-versus-fsfast interleavings inside a
   closure.
5. **Residual entropy in dependencies.** aws-lc is known to be unseedable
   and is designed around. The interposer covers libc-level clock and
   entropy reads on Linux; a dependency that issues other raw syscalls would
   show up in the position-independence check, not before.
6. **Hot-path regressions from seams.** SMB reader/writer, SFTP session, the
   local inline stat path and the Python call overhead are benchmarked
   features. Static dispatch everywhere, one-to-one forwarding in `RealSys`,
   and benchmarks re-run per seam.
7. **Replacing reqwest** can still regress proxy configuration, `NO_PROXY`
   wildcard handling and ALPN selection, even though redirect and proxy
   logic are the libraries reqwest uses. Mitigated by the long dual-client
   period and by keeping the real-socket tests.
8. **First runs will fail on known issues.** Without the expected-failure
   list and prompt decisions, new findings are buried.
9. **Throughput and build cost** are unmeasured. If a world manages only a
   few hundred seeds a night it needs a cheaper configuration (plaintext
   SMB, Layer A) for volume and the expensive one for depth.
10. **Feature unification.** A `sim` feature can be switched on by an
    unrelated crate in a workspace build. Hooks are inert until installed;
    CI verifies wheel features. parking_lot's `deadlock_detection` must be
    enabled only in the simulation target directory.
11. **Shrinking long asynchronous schedules is slow.** The case-file format
    and independent streams are designed for it; quality is unknown until
    tried.
12. **Mutants can be overfitted** and cargo-mutants can be slow. The
    validation set and the time box are the answers; the kill rate is a
    floor on confidence, not a measure of it.
13. **Unverified tooling facts.** shuttle's tokio coverage (Phase 0 spike),
    the upstream behaviour of turmoil and mad-turmoil described in
    section 4 (read upstream, not vendored here), which crate depends on
    getrandom 0.2, the availability of the published SMB test vectors in a
    usable form, hegeltest's maturity, and Antithesis pricing.
14. **Open question: detached work.** Drop-time cleanup tasks
    (`s3/src/write.rs:477-493`, `gcs/src/write.rs:1112-1129`,
    `smb/src/handle.rs:639-656`, `local/src/handles.rs:597`) make "the
    operation is finished" ambiguous. The simulator now tests both ends of
    it (bounded cleanup time at quiescence; runtime shutdown before cleanup
    ran), but what the contract should be is a product question
    (section 14, decision 4).

## 14. Decisions needed from the owner

1. **Replace reqwest in production** with the hyper-util and tower-http
   components it is built from (superseding ADR 0002), or keep reqwest and
   accept the weaker fallback of section 5.
2. **Permit the cross-cutting changes**: five additive modules in
   `fsfast-core` (clock, entropy, task spawn, blocking hook, and `localio`
   for local file access by core defaults and by the backends); root
   `Cargo.toml` edits by the orchestrator (the new `fsfast-sim` member, lint
   configuration); `fsfast-sim` as an optional dependency of `fsfast-py`
   and `fsfast-cli` behind a test-only feature; and `--cfg tokio_unstable`
   and a custom getrandom backend in simulation builds only.
3. **Retry ambiguity policy.** After a lost response on a create-only write
   or a delete, should fsfast (a) disambiguate (re-read and compare, or use
   idempotency tokens where the service has them), or (b) keep today's false
   `AlreadyExists`/`NotFound` and document it? This decides whether the
   known-open issues are bugs or expected failures.

   **Decided by the owner on 2026-12-18, for create-only writes: neither.**
   A create-only write is retried only when the service refused it: a 429,
   S3's 503 `SlowDown` and 409 `ConditionalRequestConflict`, Azure's 503
   `ServerBusy`. After any other failure that would have been retried (a
   lost connection, a timeout, another 5xx) the write is not sent again and
   the error says that the outcome is unknown. Reasons: create-only writes
   are used as locks, so telling the writer that created the object that it
   already exists is the one answer that must never be wrong; comparing the
   content afterwards cannot tell two writers of the same lock file apart;
   a metadata token could, but would leave a key on the user's objects that
   the reference implementations never write. Cost: a create-only write
   whose response is lost now fails with an error although the object may
   exist. The services' documentation does not state that a throttle
   response means "not applied" (Azure: "The server is currently unable to
   receive requests"; the S3 page could not be read when this was decided),
   so the list is kept to throttles and S3's explicit conflict; a GCS 503
   counts as unknown. Azure's Put Block List keeps its retries: it
   recognises its own commit by the block IDs. Implemented as
   `Request::retry_refused_only` in `fsfast-http-transport`; tests
   `lost_create_only_put_is_not_retried_and_never_already_exists` and
   `throttled_create_only_put_is_retried` (S3),
   `create_only_uploads_are_retried_only_when_refused` (GCS),
   `create_only_put_blob_is_retried_only_when_refused` (Azure). The delete
   half of this decision (a false `NotFound` after a lost response) is still
   open.
4. **Contracts the oracle must encode**: what dropping a `WriteHandle`
   without close or abort means (memory publishes, object stores abort);
   what may be left behind when the runtime shuts down before detached
   cleanup ran, and how long cleanup may take; whether core default methods
   must reject short reads; whether two append handles on memory may
   silently lose one writer's data; what a failed copy or move may leave at
   the destination.
5. **Local durability.** Keep fsspec parity (no fsync; `close()` and `mv`
   promise nothing after power loss) or add opt-in fsync on close and on the
   cross-device rename, with its performance cost. The crash checker is
   strict or advisory accordingly.
6. **Reference parity versus correctness.** Where fsfast reproduces a
   weakness of the reference library (the listings-cache race that s3fs
   also has, check-then-act windows that Python's `shutil` also has,
   settings the reference silently ignores), fix it or keep parity? One
   rule is better than a decision per finding.
7. **Python build and toolchain.** Add a non-abi3, free-threaded build and
   nightly-toolchain jobs (sanitizers, fuzzing), or drop the
   `gil_used = false` claim until then.
8. **Platform jobs.** Spend macOS and Windows runner minutes nightly on
   `dst-platform`, and decide whether Windows results stay advisory as the
   wheel job is today.
9. **Real-cloud differential.** Provide one account and a small budget per
   provider for a weekly few-hundred-operation comparison of the models
   with real AWS, Google and Azure, or accept that the models are validated
   against emulators and reference clients only.
10. **Antithesis.** Spend on a commercial tier for seed-exact testing of the
    unmodified stack and CPython, or rely on the fault proxy and sanitizers
    for those parts.
11. **Gating.** May the DST job block merges from the phase it lands in, with
    the expected-failure list as the escape valve, or does it stay advisory
    until Phase 7?
