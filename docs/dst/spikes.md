# Phase 0 spikes (DST_PLAN section 12)

The written results of the three Phase 0 spikes. Each one starts with a
verdict, then gives the evidence, what was not verified, and what the plan
has to change. Measurements were taken on the 4-core, 15 GB development
machine with toolchain 1.100.0 and `-j 2`, while other engineers' builds
were running. The load average is given next to each throughput figure,
and the numbers should be read as accurate to within about 30%.

| Spike | Verdict |
|---|---|
| 1. hyper-util, tokio-rustls and russh over `SimNet` | **Pass, with conditions.** hyper (h1 and h2) and TLS record framing pass in both builds. russh passes only with `--cfg tokio_unstable` and the interposer linked. TLS bytes vary by design. |
| 2. shuttle's tokio support (section 4.6 list) | **Fail on one item.** `time::sleep` is not modelled. `acquire_many`, `Notify`, `sync::Mutex` and `spawn` pass. Under the plan's own rule, the wrappers and credential caches do **not** get shuttle models. A working shuttle model of the production `ElasticSemaphore` is included. |
| 3. Seeds per second and build times | **Measured.** The section 10 budgets are proposed below, and the speed section of `simulator.md` is updated. |

## Spike 1: real protocol stacks over `SimNet`

The tests are in `crates/fsfast-sim/tests/spike_wire.rs`. Fixtures are in
`tests/spike_data/`: an Ed25519 CA and leaf certificate for `spike.sim`,
valid 2000-2200, and an OpenSSH Ed25519 host key.

Each stack runs as a world under the normal runner (`run_world`), in both
directions over `SimNet::connect`/`bind`. Both ends of every stream are
wrapped in `FaultStream` with a benign plan. That plan keeps the poll
perturbation (Pending injection, short reads and writes, delays) and drops
the lossy faults, because these tests measure determinism, not the
handling of faults. A `Wire` recorder sits on each stream end. It logs
every read and write as a `Net` event in the trace: connection, side,
direction and byte count, plus an FNV hash of the bytes when content is
tracked. The perturbation intensity (0, 0.3 or 1) and the `SimNet` buffer
(4, 16 or 64 KiB) are chosen per seed.

| World | Stack | Workload |
|---|---|---|
| `spike-hyper-h1` | hyper 1.x server (`http1::Builder`) and the hyper-util `client::legacy::Client`, with a `tower::Service<Uri>` connector dialling `SimNet`, the `fsfast_core::task::spawn` seam as hyper's `Executor`, and the `SimTimer` | 1-6 concurrent requests of 0-200 KiB bodies, echoed back with a digest header. Connections are pooled and reused. |
| `spike-hyper-h2` | Same, with `http2_only` and the h2 server | Same, multiplexed |
| `spike-tls-lengths` | tokio-rustls 0.26 / rustls 0.23 with aws-lc-rs. TLS 1.2 or 1.3 per seed. Ed25519 server certificate. | The client writes 1-256 KiB while reading concurrently. The server echoes and flushes after each write. close_notify ends the session. Only byte **counts** are hashed. |
| `spike-tls-content` | Same | Same, with byte **contents** hashed. Used only to show what varies. |
| `spike-russh` | russh 0.65 client (`connect_stream`) against a russh server, with password auth and server key verification (`key_data` compared) | 1-3 sessions on one connection. Each sends 0-256 KiB, sends EOF, and checks the server's "count hash" reply. |

### Results

The figures come from the `sweep` tool (`SPIKE_SEEDS=300`, double run per
seed) and from the tests themselves, which run double-run, position
independence and the cross-check on seeds `1, 2, 3, 0x5eed1234`. Times
are per world run, in the debug test profile.

| World | `tokio_unstable` build: 300 seeds, double run | Plain build: 300 seeds, double run | Position independence (4 seeds) | Clock override | Time per run |
|---|---|---|---|---|---|
| hyper h1 | 0 diverge | 0 diverge | same hash | same hash | 25 ms |
| hyper h2 | 0 diverge | 0 diverge | same hash | same hash | 13.5 ms |
| TLS (lengths) | 0 diverge | 0 diverge | same hash | same hash | 16 ms |
| russh | 0 diverge (after the F-spike-001 warm-up, see below) | **67 of 300 diverge** | same hash (`tokio_unstable` only) | **differs on some seeds** (rekey timer, see below) | 61 ms |

Tests:
- `hyper_http1_is_deterministic`, `hyper_http2_is_deterministic` and
  `tls_lengths_are_deterministic` run in every `cargo test`.
- `russh_is_deterministic` is `#[ignore]` unless `tokio_unstable` is set.
  Run it with
  `RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim cargo test -p fsfast-sim --test spike_wire`.
- `tls_ciphertext_varies_by_design` asserts that TLS has the same event
  count but a different content hash.
- `russh_needs_the_interposer` asserts that turning off
  `interpose_random` makes the hashes differ.
- `clock_override_report` prints the clock-override comparison.
- The ignored tools are `dump` (event log of one seed, using
  `SPIKE_WORLD`, `SPIKE_SEED` and `SPIKE_TAIL`), `sweep`, and `first_run`
  (the F-spike-001 reproducer).

### What varies in TLS, exactly

The `spike-tls-content` hash differs between two runs of the same seed.
**All ciphertext bytes differ.** aws-lc draws its randomness with the raw
`getrandom` syscall, which bypasses the libc interposer (the raw-syscall
canary of section 4.7). As a result, every value derived from randomness
differs:
- ClientHello and ServerHello random
- the session id
- the X25519 key shares, and so every derived traffic key
- TLS 1.3 session tickets
- the explicit nonces for TLS 1.2 AES-GCM

The following are deterministic and are hashed in `spike-tls-lengths`:
- the number, order and size of every read and write
- when the handshake completes
- the plaintext delivered to each side
- every result and error

Sizes stay fixed only because the certificate is **Ed25519**, whose
signatures are always 64 bytes. An ECDSA certificate gives DER signatures
of 70-72 bytes depending on the random nonce, so the CertificateVerify
length (and every byte count after it) would vary. RSA-PSS signatures are
fixed length. The ECDSA case is reasoned from the encoding and was not
run. World authors must use Ed25519 or RSA certificates, or hash only
plaintext-level events.

### Why russh needs `tokio_unstable` and the interposer

- **Scheduler RNG.** russh's session loops (`client/mod.rs`,
  `server/session.rs`) use `tokio::select!` without `biased`, which
  chooses branches with tokio's thread-local RNG. Without
  `--cfg tokio_unstable` the runner cannot seed that RNG
  (`rng_seed` is unstable), so branch order varies between runs: 67 of
  300 seeds diverged under the double run. hyper and rustls do not
  `select!` on this path, which is why they pass in a plain build.
- **Interposer.** russh draws keys, padding and cookies from
  `rand::rng()`, which reads `getrandom(2)` through libc. Interposition
  makes that seeded. The ssh-encoding of an Ed25519 signature is fixed
  length and SSH padding comes from the same RNG, so bytes and lengths
  repeat even though the crypto backend is aws-lc. aws-lc is used only for
  ciphers, not as the randomness source on this path. With
  `--no-interpose-random` the run diverges (test
  `russh_needs_the_interposer`).
- **Linking.** Interposition only works in a binary that exports the
  overrides. `build.rs` now adds the same `--export-dynamic-symbol` link
  arguments to the package's integration tests (`rustc-link-arg-tests`)
  as to `dst`. The spike test includes `src/bin/dst/interpose.rs` with
  `#[path]`. The interposer counted 0 calls before that link argument was
  added.
- **Clock override.** russh's rekey timer reads
  `russh_util::time::Instant`, which is `std::time::Instant`
  (`russh/src/session.rs:750, 770`, the `rekey_time` checks). That bypasses
  the clock seam. The interposed `clock_gettime` returns simulated time,
  so the double run is unaffected. Under the clock-override check, though,
  the elapsed-time comparison can take the other branch, and some seeds
  change their trace. This is the same clock exception section 4.7
  already allows for third-party crates. Setting a very large rekey time
  in fsfast's SFTP config would remove the branch; the default is one
  hour.

### Problems found while making the stacks run

These are not fsfast bugs. They are constraints that peer models and worlds
must follow:

1. **Buffers of 4 KiB or more for SSH.** With a 512-byte `SimNet` buffer
   both russh ends write their whole KEXINIT before reading, and the world
   deadlocks. Real kernels buffer at least 64 KiB. The swarm minimum is
   now 4 KiB. `LinkConfig` defaults are unaffected.
2. **russh-to-russh bulk traffic in both directions deadlocks.** After
   each `select!`, russh's session loop flushes its output
   (`flush_or_timeout`, around `client/mod.rs:1545`) and does not read
   while it flushes. If both ends do this with full buffers, neither
   reads. The world was changed to send data one way and reply with a
   digest. OpenSSH reads while it writes, so this is not a problem against
   real `sshd`. Peer models of SSH servers (section 6) must not inherit
   it, because a peer that reads only between writes would make
   fsfast-sftp look broken.
3. **tokio-rustls needs `flush()` after `write_all`.** Records stay
   buffered otherwise. A sequential write-then-read echo also deadlocks,
   because TLS records are larger than the plaintext chunks. The client
   reads and writes concurrently, as fsfast's HTTP transport does.
4. **hyper's server adds a `Date` header** from `SystemTime::now()`, which
   broke the clock-override comparison. `auto_date_header(false)` fixes
   it. Every hyper-based peer must set it.

### Simulator finding

**F-spike-001** is in `findings.md`. The first world in a process that
reaches the `getrandom` crate counts one extra interposed random call:
getrandom 0.4's once-per-process `getrandom(NULL, 0, 0)` probe. The
counter feeds the trace hash, so that first world's hash differs. This is
a false positive in the simulator, not an fsfast bug, but it would show up
as an intermittent "nondeterministic" seed in every SFTP world.
`spike_wire.rs` works around it by running one throwaway russh world
before the checks. It was not fixed, per the findings rule. (Since fixed:
the interposer no longer counts zero-length requests, the warm-up world is
gone, and `first_run` now fails if the first run of a process diverges.)

### What the plan must change

- Section 3 / 4.7: `--cfg tokio_unstable` is **required** for any world
  whose dependencies `select!` (russh for SFTP Layer B, and probably h2
  under load). It is not merely recommended. `simulator.md` now says so.
- Section 4.7: the TLS exception is narrower than "TLS excepted".
  Lengths, ordering and results are deterministic and can stay in the
  hash, provided certificates have fixed-length signatures (Ed25519 or
  RSA, not ECDSA). Only ciphertext bytes must be left out.
- Section 6 (peers): SSH peers must read while writing. hyper peers must
  disable the Date header. `SimNet` buffers in SSH worlds must be at least
  4 KiB.
- Interposer: zero-length `getrandom` calls must not be counted
  (F-spike-001). Integration tests that need interposition must keep the
  `rustc-link-arg-tests` export, which is in place now.

## Spike 2: shuttle and its tokio support

The tests are in `crates/fsfast-sim/tests/spike_shuttle.rs`. The crates
are shuttle 0.9.11 and shuttle-tokio 1.0.0 (features `shuttle`, `sync`,
`rt`, `time`; implementation crate `shuttle-tokio-impl-inner` 0.1.8). All
8 tests take about 6 s in the debug profile.

| Item (section 4.6) | Verdict | Evidence |
|---|---|---|
| `Semaphore::acquire_many` | **Pass, with gaps** | `shuttle_tokio_semaphore_acquire_many`. Gaps: there is no `forget_permits`. The model is a strictly fair `BatchSemaphore` that grants all-or-nothing, so it cannot show tokio's partial grant to a waiter at the head of the queue (tokio assigns permits to the front waiter as they are released). `elastic.rs` uses `forget_permits`, so it does not compile against shuttle-tokio unchanged. |
| `Notify` | **Pass** | `shuttle_tokio_notify` (both `notify_one` and `notify_waiters`). `shuttle_tokio_notify_lost_wakeup_is_found` checks that a lost wake-up from `notify_waiters` sent before `notified()` is created is found as a deadlock. |
| `sync::Mutex` | **Pass** | `shuttle_tokio_mutex`, with contention across tasks. |
| `spawn` | **Pass** | `shuttle_tokio_spawn` covers join, `JoinHandle::abort`, and `JoinError::is_cancelled`. `OnceCell` is also present (needed by the GCS cache). |
| `time::sleep` | **Fail** | `shuttle_tokio_time_is_not_modelled`. `sleep(1 h)` returns as soon as it is scheduled, with no virtual time. `Instant` is the real clock. `timeout` fires only through an explicit `trigger_timeouts()`, so a `timeout` around a future that never completes ends in a reported deadlock, not an elapsed error. A timer-driven path such as `credits.rs:86-95` (sleep, then recheck) cannot be explored faithfully. |

Other limits that bear on the plan:
- Using shuttle-tokio means renaming the whole crate
  (`tokio = { package = "shuttle-tokio" }`) in the crate under test.
- It pulls criterion and tracing-subscriber in as normal dependencies.
  That is acceptable for a dev-dependency, but it adds to build time.
- Only `SeqCst` is modelled for atomics. A `Relaxed` bug does not show up.

**Verdict, per the rule in section 4.6.** Not every item passes, so the
tokio-facing wrappers and the credential caches are **not** added as
shuttle models. They stay in the single-thread simulation. The design was
written not to depend on this, so nothing else in the plan moves.

### The working model: `ElasticSemaphore`

The plan's route is to extract each pure state machine into functions
generic over a facade. The spike tried a cheaper route that works for
files whose only shared state is atomics plus one tokio semaphore:

- `build.rs` reads the **production** `crates/fsfast-engine/src/elastic.rs`
  and strips its `#[cfg(test)]` tail.
- It rewrites exactly two imports: `std::sync::atomic` becomes
  `shuttle::sync::atomic`, and `tokio::sync::Semaphore` becomes a local
  `semaphore::Semaphore`.
- It writes the result to `OUT_DIR/elastic_model.rs`.
- Each rewrite must match exactly once. Otherwise the build emits
  `compile_error!` naming the rewrite, so drift in the production file
  breaks the model loudly instead of silently testing stale code.

The model is therefore the production debt-accounting code, unmodified.

`spike_shuttle.rs::semaphore` is a small tokio-semantics semaphore built
on `shuttle::sync::Mutex` and shuttle's future primitives:
- a FIFO queue
- incremental grants to the head waiter
- release of a cancelled waiter's partial grant on drop
- `forget_permits`, `try_acquire_many`, `add_permits`, `MAX_PERMITS`

This avoids both shuttle-tokio gaps above.

The scenario runs with capacity 4. Concurrent tasks hold 3 and 2 permits
(so one goes into debt), call `try_acquire(1)`, and race
`acquire(4)` against a cancellation (a `select!` with yields, so
cancellation can land after a partial grant). A resize loop calls
`take(2)` and then `give(1)`. At the end the test asserts
`raw_available - debt == capacity` and `available() == 3`.

- `elastic_semaphore_model`: 10,000 random schedules, then 10,000 PCT
  schedules at depth 3, all passing.
- `elastic_semaphore_mutant_is_caught`: the same file with the excess
  permits not returned in `acquire_many` (a generated
  `elastic_mutant.rs`). The checker must find a failure within 50,000
  random schedules, then within 50,000 PCT schedules. Measured catch
  rate: about 3 in 200 random schedules, found as a deadlock or an
  accounting assertion. 0 in 200 PCT schedules at depth 3; PCT needed
  more. A budget of 1,000 schedules per model (section 10) would catch
  this mutant with probability above 0.9999 under random scheduling.

Plan change: section 4.6.2 can offer the import-rewrite route as an
alternative to extraction for files that touch only atomics and
semaphores (`elastic.rs`, probably `aimd.rs` with the Instant factored
out). Extraction is still needed for files that hold `parking_lot` locks
or call `sleep`. The model semaphore lives in the test today. If more
models use it, it moves into `fsfast-sim` (or a `fsfast-sim-models` crate)
under its own unit tests.

## Spike 3: throughput and build times

### Build times of `dst`

Measured on a fresh target directory with
`RUSTFLAGS="--cfg tokio_unstable" -j 2`:
- **Cold**: no artifacts at all.
- **Warm**: dependencies cached; `fsfast-core`, `fsfast-engine` and
  `fsfast-sim` touched (a typical PR that changes engine code).
- **Touch sim**: only `fsfast-sim` changed.

| Profile | Cold | Warm | Touch sim | Target size |
|---|---|---|---|---|
| debug | 14.9 s | 4.4 s | 3.2 s | 265 MB |
| release (thin LTO, `codegen-units = 1`) | 34.1 s | 20.5 s | 19.6 s | 617 MB total |

`dst` currently links only the memory and net worlds, so it does not
build aws-lc. With the spike's TLS and SSH dev-dependencies (hyper,
rustls/aws-lc-rs, russh), the cold debug build of the test binaries took
**1 min 30 s**, with some aws-lc objects already cached. A `dst` that
links SFTP, SMB-encryption and object-store worlds will be in that range
or above, dominated by `aws-lc-sys`. One more warning: `RUSTFLAGS` must be
spelled the same everywhere. `--cfg=tokio_unstable` and
`--cfg tokio_unstable` fingerprint differently, and switching between them
rebuilds everything.

### Seeds per second

`dst run --world W --time-budget 30s --jobs J`, fresh seed bases, all runs
with 0 failing:

| World | Profile | jobs 1 | jobs 4 | Load avg at start |
|---|---|---|---|---|
| memory | release | 535/s | 2,668/s | 1.2 / 1.1 |
| net | release | 1,662/s | 8,712/s | 3.5 / 2.4 |
| memory | debug | 128/s | 558/s | 4.5 / 3.1 |
| net | debug | 220/s | 927/s | 4.3 / 3.0 |

Spike worlds, per core, debug test profile: hyper h1 40/s, hyper h2 74/s,
TLS 62/s, russh 16/s.

`--check-determinism` (every seed twice) halves throughput, as expected:
283/s against 607/s for memory, debug, jobs 4, 15 s runs.

What the numbers say:
- Release is 4x (memory) to 7.5x (net) faster per seed than debug.
- Scaling from 1 to 4 jobs is close to linear (4.2-5.2x; the jobs-1 runs
  had a heavier machine).
- Worlds that run real crypto are about 10x slower than the memory world
  in the same profile (russh 16/s against memory 128/s, debug).
  Section 10's guess of one to two orders of magnitude holds at the
  bottom end.

### Proposed CI budgets (section 10)

All figures are for 4 cores.

**dst-pr (10 minutes wall, warm cache).**
- Build: release profile with `debug-assertions = true` and
  `overflow-checks = true`, as a new `[profile.dst]` inheriting
  `release`. Up to 1 minute warm (20 s for today's binary, more once aws-lc
  worlds link).
- Corpus replay plus the double-run and position checks on 20 seeds per
  world: up to 1 minute. At about 16 ms per checked seed, even the slowest
  world uses under a second for this.
- Fresh seeds: 7 minutes, four worlds in parallel at one job each.
- Slack: 1 minute.

Release is proposed instead of debug because one PR run in release covers
4-7x more seeds than in debug, for 15-20 s more build. The debug-assertion
and overflow checks the plan wanted from the debug profile are kept by
the profile flags. That profile has not been built or measured yet.
At the measured release rates, 7 minutes gives about 220,000 memory
seeds, about 700,000 net seeds, and an estimated 30,000-40,000 seeds for
an SFTP Layer B world (russh rate scaled by the release speed-up). If
debug is kept, divide by 4-7.

**dst-models (5 minutes).** The plan's 1,000 schedules per model is too
small for PCT on the elastic mutant. Proposed: 10,000 random plus 10,000
PCT schedules per model. That takes about 5 s for the elastic model, so
five minutes covers dozens of models, and most of the time goes to the
build.

**dst-nightly (3 hours).** Keep the 60/20/20 split. 60% of 43,200
core-seconds over about 12 worlds is 36 core-minutes per world. In debug
that is about 280,000 memory seeds or about 35,000 russh-class seeds per
world per night, and 4-7x more in release. Proposed: run the nightly farm
in the `dst` profile above. Keep a 10% slice in plain debug as a check that
debug-only code paths stay deterministic. Each mutant costs about 20 s of
warm build plus its seed slice, so the plan's "about eight mutants a
night" can become about 16 at 5 minutes each.

**dst-weekly.** The release farm moves to nightly under this proposal. The
weekly job keeps the sanitizers, Miri, cargo-mutants and the full mutant
set.

**Cache keys.** `target/sim` with `RUSTFLAGS="--cfg tokio_unstable"`,
spelled the same way in every job. The cold build (about 1.5-3 minutes once
aws-lc worlds link) fits inside the PR budget only with a warm cache, as
section 10 assumed.

### Not measured

- The `[profile.dst]` proposal itself (build time and seed rate). Expect
  it between debug and release.
- Worlds that do not exist yet (SMB, S3, the Python tier). The spike
  worlds stand in for the crypto-heavy ones.
- The figures come from a machine shared with other builds, with load
  averages of 1-4.5. Rates on a dedicated CI runner should be equal or
  higher.
