# Phase plan: our own code instead of external dependencies

Status: **approved by the owner on 2026-12-22**, with the decisions of
section 4 as they stand that day (CLAUDE.md, "Phase gate", step 4). A
change of scope goes into this file first. The HTTP client (tier 3)
still needs its own plan, review and approval. One independent review was
done on the first draft; it had 15 findings, and section 13 says what was
done with each. The owner's decisions D1, D3 and D5 and the HTTP/2 work
that follows from D3 were added after that review started and have not
been reviewed independently. A change of scope goes into this file first.
Statements that were not checked against a source or a run are marked
**(to verify)** and collected in section 12. Sizes of code that does not
exist yet are **estimates** and say so.

What was read: `CLAUDE.md`; every `Cargo.toml`; `cargo metadata` for the
locked workspace, for all platforms and for three targets;
`forgecheck.deps`; `docs/PLAN.md` 4.8; `docs/adr/0002-http-client.md`;
`crates/fsfast-http-transport` (source and tests); `crates/fsfast-sftp/src/ssh`
and russh 0.65.4's source; `crates/fsfast-py/src`; the public API of
`fsfast-core` and `fsfast-engine`; the call sites of every direct dependency.

---

## 1. Goal

The owner's instruction: **replace all external dependencies except tokio
and cryptography**, later extended: keep tokio's own dependencies and pyo3
(D1, D5), and write HTTP/2 ourselves (D3).

Stated so that it can be measured:

1. No workspace crate other than the test-only ones (`fsfast-sim`,
   `fsfast-chaos`, `fsfast-models`, `fsfast-testkit`, `fuzz/targets`) has a
   direct external dependency outside the kept set: tokio and what tokio
   needs, pyo3, and the cryptography crates of section 3. This includes
   `fsfast-ftp`, which neither the wheel nor the CLI links today.
2. `forgecheck.deps` lists what is left, and `forgecheck deps check` fails
   on any line a step did not name.

The plan does not know **why** the owner wants this (supply chain, build
time, control over performance, wheel size). Section 9 lists cheaper ways
to get each of those; if one of them is the real goal, it should be said
before step 1, because it changes which tiers are worth their cost.

## 2. Where we are

Measured on 2026-12-21 from `cargo metadata --locked` and
`forgecheck.deps`, with `tools/spec-coverage` already removed.

| | Packages |
|---|---|
| External packages in `Cargo.lock` | 419 |
| Reached by the non-test crates (normal and build dependencies, all platforms) | 334 |
| Reached only by tests, benchmarks and test-only crates | 85 |
| What tokio needs | 16 |

The non-test crates have 48 direct external dependencies. 16 more are used
only by tests and test-only crates.

**Three dependencies hold almost all of it.** The same graph with our
direct use of each group removed, and with what our replacement needs
added (our HTTP client depends directly on `rustls`, `tokio-rustls` and
`rustls-platform-verifier`, which arrive through reqwest today). "All" is
every platform `cargo metadata` resolves, including packages no wheel
links (WebAssembly, Android); the three targets are what a wheel links.

| Graph of the non-test crates | All | Linux x86-64 | macOS arm64 | Windows x86-64 |
|---|---|---|---|---|
| Today | 334 | 275 | 274 | 280 |
| Tiers 1 and 2 done (22 crates) | 302 | 242 | 243 | 249 |
| and reqwest replaced | 230 | 173 | 174 | 179 |
| and pyo3-async-runtimes replaced | 229 | 172 | 173 | 178 |
| and russh replaced (the floor: only the kept set) | 131 | 76 | 79 | 73 |

So the 22 small and medium replacements are most of the count of *direct*
dependencies and a tenth of the count of *packages*: reqwest and russh
depend on serde, tracing, futures, base64, percent-encoding, flate2 and
others themselves, and keep them in the lockfile until they go.

`Cargo.lock` as a whole shrinks less than these rows: the test-only crates
and the oracles of D4 keep their packages.

## 3. What "cryptography" means here

Kept, because they are cryptographic primitives:

- RustCrypto: `aes`, `aes-gcm`, `ccm`, `cmac`, `ctr`, `ghash`, `hmac`,
  `md-5`, `md4`, `rc4`, `sha1`, `sha2`, `subtle`, `zeroize`.
- `aws-lc-rs`, `getrandom`.

TLS is decision D7, russh is decision D2.

## 4. Decisions

### Made by the owner (2026-12-21)

**D1. tokio's own dependencies are kept.** tokio and the 15 packages it
needs stay, and we may use them directly. Four are direct dependencies
today: `bytes` (`Bytes` is in `fsfast-core`'s public API), `libc` and
`windows-sys` (system call declarations), `pin-project-lite`. `socket2` is
used by one test.

**D3. HTTP/2 is ours.** reqwest negotiates HTTP/2 by ALPN for GCS and
Azure; S3 turns it off; the option `http2=false`, prior knowledge in clear
text and the negotiated version are visible to users. Our client keeps all
of that: HTTP/2 (RFC 9113) with HPACK (RFC 7541). Estimate 5,000 to 8,000
lines with tests, on top of the HTTP/1.1 client. reqwest is not removed
before both protocols pass.

**D5. pyo3 is kept**, with the seven packages it needs.
`pyo3-async-runtimes` is a separate crate by other authors and is still
replaced (step 4.1).

**D2. russh is replaced, if the spike shows it is possible** (decided by
the owner on 2026-12-21). Our own SSH client transport on tokio and
`aws-lc-rs` (section 7.2), estimate 6,000 to 9,000 lines with tests, in a
plan of its own after tier 3. The spike of section 7.2 comes first; if it
shows a gap that cannot be closed with the kept crates, the question goes
back to the owner. We become the ones who fix its security bugs:
`cargo audit` no longer covers it. Its specification rows are extracted
now, with the others (step 0.4). **Done ahead of the tier order on
2026-12-22**, on the owner's instruction "build the SSH transport and
replace russh": section 15.

**D10. The items of section 14 are built by us** (decided by the owner on
2026-12-22: "Implement all these things", with leave to read the sources
of russh and OpenSSH). No further cryptography crate is admitted and the
set of servers and key files we work with does not get narrower. Read as:

- Items 1 to 3 (finite-field Diffie-Hellman and the big-number arithmetic
  under it, the ML-KEM hybrid, the elliptic-curve methods, legacy PEM and
  encrypted private keys with our own `bcrypt_pbkdf`, an inflater) are
  code now, ahead of the SSH transport that will use them: the crates
  `fsfast-ssh` and `fsfast-deflate` (section 15). This is the one part of
  the plan with code before the plan as a whole was approved. Since
  2026-12-22 `fsfast-sftp`, and so the wheel, runs on `fsfast-ssh`;
  nothing in the wheel uses `fsfast-deflate` outside SSH compression yet.
- The six defects in today's code are fixed now (section 15).
- Item 4 (narrower parsing) and item 6 (HTTP/2 to a proxy, the fallback
  on HTTP_1_1_REQUIRED, the PING probe, more than one connection per
  origin) are in scope of the steps that write those parsers and the
  HTTP/2 client (2.x and 3.x); they are not narrowed and not left out.
  There is nothing to write for them before those steps exist.
- Item 5 (the engine's repeated retries against a SHOULD NOT) is not a
  thing to build; it stays a recorded deviation until the owner says
  otherwise.

### Made by the owner (2026-12-22, second round)

The former open decisions D4, D6, D7, D8 and D9, and the rulings that
section 15 left open. The text of each option is in this file's history.

**D4. Dependencies used only by tests are kept**, under the rule "never
reachable from a non-test crate by a normal edge", enforced by a check
(step 0.3). The crate we replace stays as a dev-only oracle where it
checks our output: `crc32c`, `serde_json`, `hex`, `flate2`, axum and
hyper as the HTTP server, russh as an SSH peer.

**D6. Behaviour does not get narrower for now.**
- *Legacy text encodings:* **`encoding_rs` is kept for now**, staged for a
  later reimplementation. It is a named exception until then.
- *International domain names:* **`url` and `idna` are kept for now**,
  staged for a later reimplementation. Named exceptions until then.
- *SSH:* see D11 to D13.

**D7. `rustls`, `tokio-rustls` and `rustls-platform-verifier` are kept**
as part of "cryptography", with the 28 packages the platform verifier
brings. The operating system's trust store keeps working.

**D8. The two breaking changes to `fsfast-core`'s public API are
approved** (the `async_trait` re-export, step 2.1; the stream type of
`ls_pages`, step 2.2), stated in the changelog.

**D9. New `unsafe` is accepted in two places**: the `libc` calls that
replace `rustix` (step 1.7) and hardware CRC through `std::arch` that
replaces `crc32c` (step 1.12). Each gets a `// SAFETY:` comment and is
covered by the lint of `forgecheck.toml`. `arc-swap` (step 1.9) was not
ruled on: it comes back to the owner only if the lock-based design fails
its fork test.

**D11. Keyboard-interactive stays stricter than paramiko**: the password
goes only to a single prompt with echo off. A `deviation` from the
reference, pinned by its test.

**D12. The bcrypt rounds limit for key files stays 1,024.** The cost of a
hostile key file (8 to 9 s with a passphrase) is accepted.

**D13. `ssh-rsa` (SHA-1) is supported behind one option, off by default,
in both directions**: signing with an RSA user key and accepting an
`ssh-rsa` host key signature (the second added by the owner the same day,
after the security review). **Built on 2026-12-22**: option
`allow_ssh_rsa_sha1` in `fsfast-ssh` and as an `fsfast-sftp` storage
option (an fsfast extension: paramiko has none and offers `ssh-rsa` by
default). aws-lc-rs 1.19 has no SHA-1 signing and no raw RSA operation,
so the signature is ours (`keys/rsa_sha1.rs`): EMSA-PKCS1-v1_5, CRT on
`bignum` with base blinding, and a check with the public exponent before
a byte is released; equal byte for byte to `openssl dgst -sha1 -sign` for
2,048, 3,072 and 4,096 bits. `ssh-rsa` is sent only when the server lists
it and neither `rsa-sha2` name, or as a second attempt after `rsa-sha2`
was rejected. 2.2 to 3.0 times slower than aws-lc's `rsa-sha2-256`
(1.48 ms at 2,048 bits, M1 Max, median of 51). Constant time is argued,
not measured; the bit length of a secret prime is revealed. `ssh_config`
`+ssh-rsa` lines are not mapped to the option.

**D14. One audited `unsafe` module in `fsfast-deflate` for hardware
checksums** (Adler-32 and CRC-32 with SIMD): runtime feature detection, a
safe fallback, `// SAFETY:` comments and a differential test against the
safe code. **Built on 2026-12-22** (`src/simd.rs`; the crate repeats the
workspace lints with `unsafe_code = "deny"` and that one module allows
it). The gap is closed (`docs/BENCHMARKS.md`); the x86-64 kernels ran
only under Rosetta 2.

### Open

Nothing is open. The owner approved the plan as a whole on 2026-12-22.
The package limits of E2 to E4 were recounted for D6 (section 11).

Not Rust crates, and assumed out of scope unless the owner says otherwise:
the wheel's runtime dependency `fsspec`, the build tool `maturin`, and
`libfuzzer-sys` in the separate `fuzz/` workspace.

## 5. Scope

In scope: the direct dependencies of the non-test crates, in four tiers
(section 6); the checks that keep a removed dependency out; the
specification rows, tests, fuzz targets and ledger rows for every parser
and protocol we take over; `docs/PLAN.md` 4.8 and an ADR that supersedes
ADR-0002.

Out of scope:

- The kept set, and their own dependencies.
- The Python packages of the test environment and the benchmark
  competitors.
- New features. A replacement does what the dependency was used for and no
  more. A bridge from our logging to Python's `logging` would be easy after
  step 2.4 and is **not** part of this plan.
- Changing the behaviour of any backend, other than D6.

## 6. Steps

Every step is one pull request (or a short series), passes
`scripts/gate.sh` for its crates, and changes `forgecheck.deps` in the same
change, by the lines the step names. A step that touches a hot path
records its benchmark in `docs/BENCHMARKS.md`: the build before the step,
the build after it, and, as CLAUDE.md requires, the strongest real
competitor and the reference for that backend, on the same input.

Where shared code lives: a new crate **`fsfast-text`** (no dependencies, on
the workspace lints except the CRC module) for the encodings and formats
several backends need: base64, hex, HTTP dates, percent-encoding, JSON,
CRC-32C, gzip, URLs. `fsfast-core` gets only what its own API needs
(streams, sync, logging). The test-only crates and `fsfast-ftp` implement
core's traits, so tier 2 migrates them in the same steps.

### Tier 0: the rail (before any replacement)

| Step | What |
|---|---|
| 0.1 | Commit `forgecheck.deps`; add `scripts/forgecheck.sh deps check` to `scripts/gate.sh` and CI. From here a line is added or removed only by a step that names it. |
| 0.2 | Baselines, before anything changes: the benchmarks of section 8 with the thresholds of section 11. |
| 0.3 | A check that no dependency of D4 is reachable from a non-test crate by a normal edge, with default features and with each backend feature; the `sim` feature of `fsfast-py` is excluded by name, because it links the simulator on purpose. |
| 0.4 | Register the specification texts of section 7.4 and extract their rows. No row is written from memory. **Done on 2026-12-21 for every tier (section 7.4); the findings are section 14.** |

### Tier 1: small, self-contained (each is hours to a day or two)

15 crates. `thiserror` is already gone from the working tree.

| Step | Dependency | Replacement | Risk |
|---|---|---|---|
| 1.1 | `hex`, `base64` | **Done 2026-12-22 (section 21).** `fsfast-text`, RFC 4648 | Low |
| 1.2 | `httpdate` | **Done 2026-12-22 (section 21).** `fsfast-text`, RFC 9110 5.6.7 (all three date forms) | Low |
| 1.3 | `percent-encoding` | **Done 2026-12-22 (section 21).** `fsfast-text`, RFC 3986 2; S3 already has its own, which moves here | Low; signing depends on exact output |
| 1.4 | `bitflags` | **Done 2026-12-25 (section 22).** plain constants with hand-written impls | Low |
| 1.5 | `fastrand` | **Done 2026-12-25 (section 22).** a small seeded generator in `fsfast-core/src/entropy.rs`, seeded from `getrandom` | Low: its uses are retry jitter, tuning seeds and test names; secrets use `fill_secure` (checked by the review) |
| 1.6 | `tokio-util` | one call (`ReaderStream`); a file-chunk stream of our own | Leaves with reqwest (step 3.5): its stream feeds `reqwest::Body` |
| 1.7 | `rustix` | **Done 2026-12-25 (section 24).** `libc` calls (D9) | New `unsafe` at two sites |
| 1.8 | `memchr` | a word-at-a-time byte search and a substring search (`memmem`) in `fsfast-py/src/file.rs` | Medium: `readline` speed; benchmark decides |
| 1.9 | `arc-swap` | see below | Medium: fork safety, and it is on every call from Python |
| 1.10 | `regex` | **Done 2026-12-25 (section 23).** Hand-written matchers: fsspec's two link patterns, four S3 ARN patterns | Medium: Unicode whitespace must match what fsspec's patterns accept |
| 1.7 | `rustix` | `libc` calls (D9) | New `unsafe` at two sites |
| 1.8 | `memchr` | **Built and measured 2026-12-25, not adopted: the owner decides (section 25).** a word-at-a-time byte search and a substring search (`memmem`) in `fsfast-py/src/file.rs` | Medium: `readline` speed; benchmark decides |
| 1.9 | `arc-swap` | **Done 2026-12-25 (section 25)**, design (a); see below | Medium: fork safety, and it is on every call from Python |
| 1.10 | `regex` | hand-written matchers: fsspec's two link patterns, four S3 ARN patterns | Medium: Unicode whitespace must match what fsspec's patterns accept |
| 1.11 | `clap` | an argument parser in `fsfast-cli` | Low; help and error texts change. **Done on 2026-12-22: section 19** |
| 1.12 | `crc32c` | **Done 2026-12-25 (section 24).** `fsfast-text`: hardware CRC through `std::arch` with runtime detection, a table fallback, and `combine` | Medium: GCS checksums every byte; one audited `unsafe` module (D9) |
| 1.13 | `encoding_rs` | **Deferred** (D6, 2026-12-22): kept for now, staged for a later reimplementation | None while it is kept |
| 1.14 | `flate2` | a gzip **encoder** only (RFC 1952 container, DEFLATE with fixed Huffman codes and matching): its one use is writing `.gz` traces in `fsfast-py/src/record.rs` | Low. A decoder is written only if step 4.2 needs zlib. The crate stays in the lockfile while russh does |

Step 1.9 in detail. The runtime slot is an `ArcSwapOption` on purpose: "so
no lock can be held across a fork" (`fsfast-py/src/runtime.rs:16`). A
plain `RwLock` there can deadlock a forked child. Two designs, tried in
this order, each against a test that forks while other threads read the
slot: (a) a lock that the existing before-fork hook takes and both
after-fork hooks release, with the fork-generation counter covering forks
that bypass Python's hooks **(to verify that this covers them)**; (b) an
atomic pointer with deferred reclamation in `unsafe`. If neither passes
and benchmarks as fast, `arc-swap` becomes a named exception (D9).

### Tier 2: cross-cutting (each touches most crates)

| Step | Dependency | Replacement | Sites |
|---|---|---|---|
| 2.1 | `async-trait` | the same code written out: methods return a boxed future, impls use `Box::pin(async move { .. })` | 10 trait definitions and 84 impls (94 attributes), three of the traits in test-only crates. The traits are used as trait objects, so native `async fn` in traits does not serve at the minimum supported Rust 1.95 **(to verify)** |
| 2.2 | `futures` | `fsfast-core::stream`: a `Stream` trait, `BoxStream`, and the combinators in use (`buffered` 17, `buffer_unordered` 15, `FuturesUnordered` 5, `FuturesOrdered` 2, `join_all` 5, `Shared` 1, `abortable` 1, and the small ones); `tokio::join!`, `try_join!`, `select!` and `std::future::poll_fn` where they fit | 171 lines in 77 files |
| 2.3 | `parking_lot` | `fsfast-core::sync`: std's `Mutex` and `RwLock` behind a wrapper that does not poison | 41 locks. `force_unlock`, which std lacks, is used after `fork` in `fsfast-py/src/owned.rs:140` and in `fsfast-engine/src/tune/registry.rs:573`: both locks need a design of their own (re-creating the lock in the child) and a fork test each |
| 2.4 | `tracing`, `tracing-subscriber` | `fsfast-core::log`: leveled event macros with fields and targets, one atomic level check when disabled, a sink trait; the CLI's stderr sink with the filter syntax it accepts today | 166 lines in 68 files; events only, no spans are in use |
| 2.5 | `serde`, `serde_json` | `fsfast-text::json`, RFC 8259: a parser into a borrowed value tree and a writer | 158 lines in 38 files; two derives in `fsfast-engine` become hand-written |

Order: 2.1, 2.3, 2.4, 2.5, 2.2. `futures` is last, because
`FuturesUnordered` is the one piece where a simple implementation is slower
(polling every future on every wake-up) and it needs the baselines.

**`fsfast-http-transport` keeps `futures` until reqwest goes.**
`reqwest::Body::wrap_stream` (`src/request.rs:194`) and `bytes_stream()`
(`src/response.rs:712`) are bound to the `futures` stream trait. Step 2.2
converts every other crate and leaves an adapter at that boundary; the
`futures` and `tokio-util` lines of that one crate are removed in step 3.5.

### Tier 3: the HTTP client (replaces reqwest; a plan of its own)

This tier is larger than a week, so the phase gate applies to it
separately: `docs/phases/http-client-plan.md`, reviewed and approved before
its code, with an ADR that supersedes ADR-0002 and an update of
`docs/PLAN.md` 4.8. This file fixes its inputs and its exit.

| Step | What |
|---|---|
| 3.1 | Baselines for `fsfast-http`, S3, GCS and Azure, with HTTP/2 and with `http2=false`, on loopback, under a `bench/netem` profile and against the real service: what our client has to match. |
| 3.2 | Our own types for what reqwest re-exports today into public signatures: `Method`, `StatusCode`, `Version`, `Url`, `HeaderMap`, `HeaderName`, `HeaderValue`. The backends move to them while reqwest still does the transport. URL parsing is RFC 3986 with D6. |
| 3.3 | The HTTP/1.1 client on tokio and tokio-rustls, behind the existing `Client` wrapper, selectable by an option so both run the same tests. `forgecheck.deps` gains the direct lines `rustls`, `tokio-rustls` and `rustls-platform-verifier` for `fsfast-http-transport` (D7); no package is new. |
| 3.4 | HTTP/2 behind the same option: connection preface and settings, streams and their states, flow control in both directions, HPACK, `GOAWAY` and `RST_STREAM` mapped to our retry classes, many requests on one connection. |
| 3.5 | Make ours the default for both protocols; one release later, remove reqwest, and with it the last `futures` and `tokio-util` lines. |

What 3.3 must do, from the survey of `fsfast-http-transport` (4,830 lines):

- Connections: pooling with idle limits (64 per host, 256 for S3) and a
  90-second idle timeout; a stale pooled connection is retried; `TCP_NODELAY`;
  connect timeout; fallback across the addresses of a name, IPv6 to IPv4.
- Requests and responses: `Content-Length` and chunked bodies both ways;
  streamed bodies without copies; `Content-Length: 0` on empty
  PUT/POST/PATCH; no content decoding (deliberate today).
- Redirects: a limit of 10, none for S3; `Authorization` dropped across
  origins; 307/308 resend only in-memory bodies up to 16 MiB.
- Proxies: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` (IP, CIDR,
  domain, `*`), upper and lower case; `CONNECT` tunnels; Basic proxy
  authentication; credentials in the proxy URL.
- TLS: ALPN, the OS trust store, extra CA bundles, the "do not verify"
  switch. All through rustls.
- The pluggable resolver (`RotatingResolver`, whose public impl of
  `reqwest::dns::Resolve` becomes a trait of ours) and the error
  classification our retry logic depends on.
- The idle-read timeout in `idle.rs` is tuned to how hyper polls bodies and
  is redesigned, not ported.

Known gap to close first: a **successful** `CONNECT` tunnel is tested only
by the environment-gated `live_https.rs`, and no test covers ALPN
selection. Tier 3 starts by adding both tests against the current client.

### Tier 4: the Python async helper, and russh (D2)

- 4.1 **Done 2026-12-25 (section 25).** `pyo3-async-runtimes`: our own fallback for event loops without
  `add_reader` (Windows' proactor loop) and our own lookup of the running
  loop. Five uses, all in `fsfast-py/src/runtime.rs`. Can run any time
  after tier 0.
- 4.2 russh, if D2 is "replace": section 7.2, with its own plan.

## 7. Notes on the two large replacements

### 7.1 Why the HTTP client is tractable

Three things are already ours: retries and the per-host concurrency limit
(the AIMD limiter), the idle timeout, and the resolver. reqwest is wrapped:
`Client`, `Response` and `Body` do not leak. What leaks are the value types
of step 3.2. The safety net is large: 58 transport tests, about 226 backend
tests against axum mocks and emulators, and the request-count rows of the
ledger.

### 7.2 What an SSH transport of our own would be

Ours today: the SFTP codec, pipelining, the pool, `known_hosts`,
`ssh_config`, the order of authentication methods. russh does everything
below `PacketTx`/`PacketRx`: the binary packet protocol, key exchange,
rekeying (1 GiB or one hour), channels and flow control, the
authentication messages, parsing of private key files, the agent protocol,
zlib.

`aws-lc-rs` has the primitives for the algorithms we pin or default to:
X25519 and the NIST curves (`agreement`), Ed25519, ECDSA and RSA
(`signature`, `rsa`), AES-GCM and `chacha20_poly1305_openssh` (`aead`),
AES-CTR (`cipher`), HMAC, PBKDF2. Read from its module list, not tried
**(to verify by the spike)**.

Not covered by what is kept, so each is left out or needs a decision:

- Finite-field Diffie-Hellman (group 14 to 18, group exchange) needs
  big-number arithmetic.
- OpenSSH-format encrypted private keys need `bcrypt_pbkdf` (Blowfish): one
  more cryptography crate, or our own.
- The post-quantum hybrid `mlkem768x25519-sha256` **(to verify against
  `aws-lc-rs`'s `kem`)**.
- PuTTY `.ppk` keys: reachable today, no test.

The spike that feeds D2: a client that completes key exchange, verifies an
Ed25519 host key and authenticates with a password against the test sshd,
written against the RFC rows, with a count of the lines and of the rows it
needed. It is thrown away.

### 7.3 What we take on

- **Security maintenance.** Advisories against reqwest, hyper, h2, russh
  and serde_json reach us through `cargo audit` today. Bugs of the same
  kinds in our code reach us only through our own tests, fuzzing and users.
- **Fuzz targets** for every parser that reads bytes from a network or a
  file, before the parser is used: JSON, URL, HTTP/1.1 response head and
  chunked bodies, HTTP/2 frames and HPACK, HTTP dates, base64; for tier 4.2
  SSH packets and key files.
- **A differential test per replacement**, old against new, kept for as
  long as the old crate is an oracle under D4.

### 7.4 Specifications and rows

Per CLAUDE.md a protocol change comes with its rows: every MUST, SHOULD and
MAY, every field, every stated limit of the sections implemented, each
`tested` or saying why not. **The rows were extracted on 2026-12-21, before
any code** (step 0.4, widened by the owner to every specification of the
plan). 31 texts were fetched by `scripts/fetch-specs.sh` and registered in
`spec-coverage/documents.tsv`; RFC 9110 was already registered and went
from 8 rows to 1,039.

| Step | Document | Rows | planned | not applicable |
|---|---|---|---|---|
| 1.1 | RFC 4648 (base64, hex) | 59 | 49 | 10 |
| 1.3, 3.2 | RFC 3986 (percent-encoding, URLs) | 279 | 206 | 73 |
| 1.12 | RFC 7143, sections 13.1 and A.4 only (CRC32C) | 20 | 19 | 1 |
| 1.14 | RFC 1951 (DEFLATE), RFC 1952 (gzip) | 94, 100 | 64, 87 | 30, 13 |
| 2.5 | RFC 8259 (JSON) | 100 | 98 | 2 |
| 3.2 | RFC 3492 (Punycode) | 112 | 91 | 21 |
| 1.2, 3.2, 3.3 | RFC 9110 (HTTP semantics, all sections) | 1,039 | 707 (+ 8 tested) | 324 |
| 3.3 | RFC 9112 (HTTP/1.1) | 270 | 201 | 69 |
| 3.3 | RFC 7617 (Basic), RFC 8305 (address fallback) | 36, 62 | 28, 56 | 8, 6 |
| 3.4 | RFC 9113 (HTTP/2), RFC 7541 (HPACK) | 722, 143 | 628, 138 | 94, 5 |
| 4.2 | RFC 4250, 4251, 4252, 4253, 4254, 4256 (SSH) | 111, 144, 153, 359, 189, 82 | 90, 115, 90, 340, 158, 50 | 21, 29, 63, 19, 31, 32 |
| 4.2 | RFC 4344, 5647, 5656, 6668, 8308, 8332, 8709, 8731, 9142 (SSH algorithms and extensions) | 56, 54, 109, 14, 87, 29, 25, 28, 104 | 54, 53, 81, 11, 52, 25, 19, 24, 88 | 2, 1, 28, 3, 35, 4, 6, 4, 16 |
| 4.2 | RFC 1950 (zlib) | 67 | 54 | 13 |
| 4.2 | OpenSSH 10.0p2 `PROTOCOL`, `PROTOCOL.key`; draft-ietf-sshm-ssh-agent-05 | 174, 29, 134 | 134, 28, 77 | 40, 1, 57 |

In all: 4,984 rows in 32 documents (3,915 planned, 1,061 not applicable,
8 tested before). 74 of the planned rows are marked `planned deviation`:
places where we intend not to follow the text; each says why.

How completeness was checked: `scripts/forgecheck.sh spec check` accepts
every quote (it occurs exactly once in the cited section), and
`scripts/spec-audit.py uncovered <DOC>` finds no sentence with MUST,
SHOULD, MAY, SHALL, REQUIRED, RECOMMENDED or OPTIONAL that no row quotes
(lower-case words too for RFC 1950, 1951, 1952 and 3986, which predate the
capitals). Two sentences of RFC 3986 remain and are not requirements (a
reference dated "May 1997", the IPR notice). What this cannot prove:
requirements stated without a keyword (fields, grammar rules, limits) were
extracted by reading and are not machine-checked; and the notes were
written by the extractors and state design choices that sections 14 and
the tier plans must confirm before they become tests.

Texts a row needs that are **not** in the tree: OpenSSH's
`PROTOCOL.chacha20poly1305`, draft-miller-secsh-compression-delayed,
bcrypt_pbkdf, RFC 6585 (429, 431), RFC 5789 (PATCH), and for legacy PEM
keys RFC 7468, 8017, 5915, 5958; the WHATWG Encoding Standard (D6); RFC
6724 (address sorting). They are fetched by the step that needs them.

The audit also shows gaps in documents extracted earlier (keyword
sentences without a row: RFC 1123 218, RFC 3659 12, RFC 2428 10, RFC 4217
7, RFC 2389 3; MS-SMB2 has rows only for what was touched). Those belong
to the FTP and SMB work, not to this plan.

Behaviour that no specification defines (NO_PROXY matching, pool sizes,
fsspec's link patterns, the log filter syntax, CLI help texts) is tagged
`// spec: none` with its source.

## 8. Tests and ledger rows (written before the design)

Tests that exist before the code they test:

1. **Golden vectors** from each RFC's own examples (base64 section 10, the
   gzip examples, JSON's grammar cases, RFC 3986 section 5.4's
   reference-resolution table, HTTP date forms, the HPACK examples of
   RFC 7541 appendix C).
2. **Differential property tests**, old crate against ours. Inputs come
   from a generator of the format's grammar and from valid inputs with
   small mutations, not from arbitrary bytes, which almost never parse and
   would compare two rejections. Equal output on valid input, equal
   accept/reject on mutated input, every disagreement fixed or written down
   as intended. Our gzip output is decoded by `flate2` and by Python.
3. **The existing suites unchanged.** A replacement that needs an existing
   test edited (other than imports) stops and is reported: that is a
   behaviour change. Known in advance and rewritten with the step: CLI help
   texts (1.11); D6; the two tests that implement `tracing::Subscriber`
   (`fsfast-http/tests/logging.rs`, `fsfast-smb/tests/common/tla_trace.rs`).
4. **For 2.2**: order of `buffered` results; `buffer_unordered` reaches its
   limit and never exceeds it; a wake-up polls only the future that was
   woken (counted); cancellation drops every pending future; no result is
   lost when a future completes during a poll of another.
5. **For 1.9 and 2.3**: a fork test for each of the three places: the
   runtime slot, `owned.rs`, the tuning registry. A child forked while
   another thread holds or reads the lock can use it.
6. **For 2.4**: every filter directive the CLI accepts today
   (`fsfast-cli/src/cli.rs:397-405`) selects the same events; fields,
   targets and levels are rendered as before; a disabled event evaluates
   none of its arguments.
7. **For tier 3**, against axum, raw sockets and the emulators: every bullet
   of the list in section 6, plus a response split at every byte position,
   a successful `CONNECT` tunnel, a server that closes mid-body, pipelining
   never used, a pooled connection closed by the server while idle.
   For HTTP/2: ALPN picks `h2` and falls back to HTTP/1.1; a window of zero
   stalls the sender and an update resumes it; `GOAWAY` retries only the
   streams the server did not process; a reset stream does not disturb its
   siblings; frames split at every byte position; a peer that exceeds our
   limits (header list size, concurrent streams, frame size) is refused.
8. **Fuzz targets** of section 7.3, run in the existing nightly job.

Tests that would pass on a wrong implementation, and what is done instead:
a round trip (`decode(encode(x)) == x`) proves nothing about the format, so
every codec has vectors from the RFC and the old crate as oracle; a client
tested only against our own server proves agreement, not correctness,
hence D4.

Ledger rows (`docs/resource-ledger.tsv`). Existing rows must not change:
the request counts of `s3`, `gcs`, `azure` and `http`, and the engine's
allocation rows. New rows:

| Key | Guards | Measured how |
|---|---|---|
| `core.buffered.16.allocs` | step 2.2 | 16 ready futures through `buffered`; recorded with `futures` first, then held |
| `core.log.disabled.allocs` | step 2.4 | a disabled event; recorded with `tracing` first, then held |
| `text.json.gcs_list_page.allocs` | step 2.5 | one stored GCS listing page; recorded with `serde_json` first, then held |
| `http1.request.small.allocs` | tier 3 | one GET through our client over an in-memory stream with a scripted response, on a current-thread runtime, so no server and no socket timing is counted. reqwest cannot be measured this way; its figure goes to `docs/BENCHMARKS.md` as a measurement, not a row |
| `http.connections.sequential_100.connects` | tier 3 | 100 sequential requests open one connection |
| `http1.concurrent_100.connects` | tier 3 | 100 concurrent HTTP/1.1 requests open no more connections than the limiter allows |
| `http2.concurrent_100.connects` | tier 3 | 100 concurrent requests to one HTTP/2 origin open one connection |

A row that grows is changed in the same commit with the reasons CLAUDE.md
asks for. Timings go to `docs/BENCHMARKS.md`: `readline` (1.8), small sync
calls from Python (1.9, 2.3), GCS upload and download checksums (1.12),
listing a large bucket (2.5), small-range reads on every HTTP backend (2.2,
tier 3), large-object throughput (tier 3).

## 9. Alternatives

| Alternative | What it gives | Why it is not this plan |
|---|---|---|
| Keep the dependencies; `cargo deny`, `cargo audit` and `forgecheck deps check` | Every addition is reviewed; advisories are caught | Already in place, apart from the gate of step 0.1. It is the cheapest answer if the goal is supply-chain control. |
| `cargo vet` or a vendored tree with reviewed diffs | Reviewed code, no rewrite | Review effort recurs with every update; the amount of foreign code is unchanged. |
| Trim features only: tokio features, russh features | Fewer packages for a day's work | It does not reach the goal. Dropping reqwest's `http2` feature is ruled out by D3. |
| Tiers 1 and 2 only | 22 fewer direct dependencies | 32 of 334 packages. This is the fallback if tier 3 misses its exit. |
| hyper instead of reqwest (PLAN 4.8's original choice) | Control over pool and connector | Still an external HTTP stack, and the one HTTP/2 comes from. |
| Call `libssh2` or OpenSSH instead of russh | No Rust SSH stack | A C dependency or a child process; worse for wheels on three systems. |

## 10. Risks

| Risk | What is done |
|---|---|
| A parser of ours has a security bug the old crate did not | Fuzz targets before use; differential tests against the old crate (D4); new `unsafe` only where D9 names it |
| HTTP/2 is where clients have had denial-of-service bugs (floods of resets, settings, continuation frames; HPACK table growth) | Limits on every peer-controlled quantity, each with a test and a fuzz target; hyper and h2 stay as the test peer (D4) |
| Slower than the crate replaced (`FuturesUnordered`, CRC-32C, JSON, locks, the HTTP pool) | Baseline first; benchmark in the same pull request against the threshold of section 11; a slower replacement does not merge without the owner's decision |
| A forked child deadlocks on a lock that used to be lock-free or force-unlocked | The fork tests of section 8, item 5, on Linux and macOS |
| Behaviour drift from fsspec (dates, URL quoting, link extraction) | The differential tests against the Python reference implementations already exist and run unchanged |
| Tier 3 takes much longer than estimated | It is behind an option until it passes everything; reqwest is removed last; the exit gate of section 11 stops the effort instead of letting it grow |
| Several engineers work in the tree; tier 2 touches most files | One tier 2 step at a time, announced, merged quickly; mechanical steps are split per crate |
| The root `Cargo.toml` changes in many steps | Each such change is made "for that purpose" (a removed workspace dependency, the new `fsfast-text` member) and says so |

## 11. Exit criteria

Checked with `forgecheck deps list`, `cargo metadata` (all platforms and
`--filter-platform x86_64-unknown-linux-gnu`) and the gate; each is
reported as met or not met with the output.

**"Not slower"** means: old and new builds run alternately, at least ten
runs each, on the machine named in the result; the new median is within
3% of the old one, or within the spread that two builds of the *old* code
show against each other in the same session if that is larger.

| | Criterion |
|---|---|
| E0 | `forgecheck deps check` runs in the gate and in CI; the check of 0.3 passes; the baselines of 0.2 are in `docs/BENCHMARKS.md`. |
| E1 | None of the 15 crates of tier 1 is a direct dependency of a non-test crate, except `tokio-util` in `fsfast-http-transport` and any exception granted under D9. Existing tests pass unedited except those named in section 8, item 3. No benchmark of section 8 is slower. |
| E2 | The same for the 7 crates of tier 2, except `futures` in `fsfast-http-transport`. Existing ledger rows unchanged. At most 302 packages (242 on Linux). |
| E3 | reqwest, hyper, h2, http and tower are not reachable from a non-test crate (`url` was on this list until D6 of 2026-12-22 kept it for now). At most 229 packages (172 on Linux). Request-count rows unchanged. No HTTP backend is slower, on loopback, under netem and against the real service for S3 and GCS, with HTTP/2 for GCS and Azure. |
| E4 | With D2 "replace": at most 131 packages (76 on Linux); the full SFTP suite passes against the test sshd and the private sshd. In either case the direct dependencies of the non-test crates are exactly tokio, the four crates of D1, pyo3, the lists of section 3 and D7, any exception under D9, and russh if D2 is "keep". **After D6 of 2026-12-22**, `encoding_rs`, `url` and `idna` (with what they need) are named exceptions too; the limits of E2 to E4 are replaced by those of "Recount for D6" below. |
| Stop | A tier that misses its criterion stops and goes back to the owner. Tier 3 stops if, after step 3.3 or 3.4, any HTTP backend is slower and one further round of work does not close it. |

**Recount for D6 (2026-12-22).** `cargo metadata --locked` on the tree of
that day; closure over normal and build edges of the kept set (tokio, D1,
pyo3, section 3, D7) with and without `encoding_rs`, `url` and `idna`.
The kept set alone is 132 packages, 76 on Linux x86-64, 79 on macOS arm64
and 76 on Windows x86-64. The three crates add 36 (38 on Linux, 37 on
macOS, 38 on Windows): `encoding_rs` with 5 of its own, and `url`, whose
`idna` brings the 20-odd ICU data and `zerovec`/`yoke` packages, `serde`
and a second copy of percent-encoding's job (`form_urlencoded`,
`percent-encoding`).

| | Old limit (all / Linux) | New limit (all / Linux) | How |
|---|---|---|---|
| E2 | 302 / 242 | 308 / 248 | `encoding_rs` and its 5 stay; `url` is still there through reqwest at this tier |
| E3 | 229 / 172 | 265 / 210 | plus all 36 / 38 |
| E4 | 131 / 76 | 168 / 114 | the kept set plus 36 / 38 |

The new limits are sums, not a resolved graph: each is measured again
with `cargo metadata` when its tier ends (to verify). **`url` is the
expensive one**: about 31 of the 36. Keeping only an `xn--` check of our
own and refusing non-ASCII hosts would give them back; that was an option
the owner did not take on 2026-12-22.

## 12. To verify

- Native `async fn` in traits cannot be used through `dyn` at Rust 1.95,
  the workspace's minimum (step 2.1).
- No backend outside this workspace implements `fsfast_core::FileSystem`
  (D8).
- The before-fork hook and the fork-generation counter together cover
  every fork for a lock-based runtime slot (step 1.9).
- Hardware CRC-32C through `std::arch` needs exactly one `unsafe` module,
  and is not slower than the `crc32c` crate (1.12).
- What fsspec's own HTTP implementation does with legacy encodings, so that
  D6 is stated against the reference (1.13).
- Which document defines CRC-32C normatively (7.4).
- `aws-lc-rs` covers every primitive of section 7.2, and whether it has the
  post-quantum hybrid.
- The `force_unlock` site in `fsfast-engine/src/tune/registry.rs:573` was
  reported by the review and not re-read for this revision.

## 13. Review

One independent review, by an agent that did not write the plan, on the
first draft (before D1, D3 and D5 were decided).

| # | Finding | What was done |
|---|---|---|
| 1 | The package targets ignored what our HTTP client itself needs (`tokio-rustls`, `rustls-platform-verifier`), so 210/104/103 could not be reached; "the list only shrinks" was false | Section 2 recomputed with those added, for all platforms and three targets; E2 to E4 use the new numbers; step 0.1 allows lines a step names; step 3.3 names the three |
| 2 | `futures` and `tokio-util` cannot leave `fsfast-http-transport` before reqwest: its body and response streams are bound to the `futures` trait | Stated under tier 2 and in 1.6; both lines leave in step 3.5; E1 and E2 carry the exception |
| 3 | Replacing `arc-swap` with a lock breaks the documented fork invariant of the runtime slot | Step 1.9 rewritten with two designs, a fork test, and the fallback of a named exception (D9) |
| 4 | `force_unlock` is used in two places, not one | Step 2.3 and test 5 name both (not re-read: section 12) |
| 5 | `rustix` cannot be replaced by std without a behaviour change; the plan's claims about where `unsafe` is forbidden were wrong | Step 1.7 uses `libc`; D9 puts the new `unsafe` to the owner; the wrong claims are removed |
| 6 | Dropping HTTP/2 would remove a user option and was not listed as narrower behaviour | Superseded by D3: HTTP/2 is kept. `fsfast-http` added to the baselines of 3.1; concurrent-connection rows added |
| 7 | Removing the old crate after one step makes our mocks check our codecs with our codecs | D4 now keeps replaced crates as dev-only oracles; section 7.3 changed to match |
| 8 | Two existing tests implement `tracing::Subscriber` and must be rewritten; the log replacement had no behavioural tests | Named in section 8, item 3; item 6 added |
| 9 | Three tests would pass on a wrong implementation: a concurrency limit that is never reached, random bytes as parser input, an allocation row that counts the test server | Item 4 requires reaching the limit; item 2 uses grammar-based and mutated inputs; the allocation row is measured over an in-memory stream and reqwest's figure is a benchmark, not a row |
| 10 | Things were kept or excluded without being put to the owner: the TLS crates, `libfuzzer-sys`, `fsspec`, `maturin`, test-only crates' normal dependencies | D7 added; D4 lists them; the non-Rust ones are named at the end of section 4 for the owner to object |
| 11 | `fsfast-ftp` was in no category | The goal is defined over all non-test crates; tier 2 migrates it and the test-only crates |
| 12 | The plan broke CLAUDE.md's rules: core compatibility stated only in prose, "strongest competitor" redefined, no ADR to supersede ADR-0002 | D8 added; section 6 restores the benchmark rule; tier 3 writes the ADR and updates PLAN 4.8 |
| 13 | "Within noise" had no threshold; package counts measured no wheel; step 0.3 did not say which features | Section 11 defines "not slower"; counts are given per target; 0.3 names the features and the `sim` exclusion |
| 14 | A full DEFLATE decoder for writing gzip traces is scope creep | Step 1.14 is an encoder only |
| 15 | Miscounts: 23 crates, 94 impls, `memmem` omitted, "two call sites", the Rust version | Corrected: 22 crates (15 and 7), 10 traits and 84 impls, `memmem` in 1.8, five uses in 4.1, Rust 1.95 |

Settled by the review: `fastrand` is not used for secrets (1.5).

## 14. What the specifications say that this plan did not (2026-12-21)

Found while extracting the rows of section 7.4. Nothing here is decided;
each item changes a step, a test list or an open decision. Row IDs are in
`spec-coverage/`.

### For the owner

1. **Finite-field Diffie-Hellman (D2).** The kept crates have no
   big-number arithmetic, so `diffie-hellman-group*` cannot be built.
   RFC 9142 makes `diffie-hellman-group14-sha256` the one mandatory key
   exchange (RFC9142:4:8) and russh offers groups 14 to 18 and group
   exchange today. A server that offers only those connects today and
   would be refused. The same gap blocks RSA private keys in OpenSSH
   format (the file lacks dP and dQ; SSH-AGENT:3.2.4:3). Ways out: accept
   the narrower set; write modular arithmetic ourselves (constant-time
   big numbers: the riskiest code in the plan); or admit one more
   cryptography crate. The spike of 7.2 must measure how many real
   servers are affected.
2. **What our SSH client loses or gains against russh:** the
   `mlkem768x25519-sha256` hybrid (offered first today) has no step;
   `ecdh-sha2-nistp*` is new work, not carried over; legacy PEM private
   keys (PKCS#1, SEC1, PKCS#8: many `id_rsa` files) have no step;
   encrypted keys need bcrypt_pbkdf.
3. **SSH compression needs an inflater.** Step 1.14 is an encoder only;
   `zlib` and `zlib@openssh.com` need both directions (RFC4253:6.2).
   Either a decoder is added or compression is dropped from our client.
4. **Narrower behaviour not yet listed in D6:** rare IPv4 forms
   (`127.1`, `0x7f.0.0.1`) rejected (RFC3986:7.4:1); strict reference
   resolution (RFC3986:5.2.2:1); no Unicode normalisation of host names
   (RFC3492:8:2); control characters in Basic credentials refused
   (RFC7617:2:10); JSON with a byte order mark still refused
   (RFC8259:8.1:3).
5. **Engine retries against the text:** "A client SHOULD NOT
   automatically retry a failed automatic retry" (RFC9110:9.2.2:9); the
   engine retries several times with backoff. Recorded as a planned
   deviation; it is a decision of its own, not part of D6.
6. **HTTP/2 to a proxy, fallback on HTTP_1_1_REQUIRED, a PING liveness
   probe, more than one connection per origin** (RFC9113:8.5, 9.2.1:8,
   8.7:7, 9.1:2): none is decided.

### For the tier plans (limits, tests, ledger rows)

- **HTTP/2 flow control decides E3.** The default window is 65,535
  octets (RFC9113:6.9.2); without larger stream and connection windows in
  the preface, parallel ranged reads are throttled. Needs sizes, a
  WINDOW_UPDATE policy, signed send windows, and a ledger row for
  WINDOW_UPDATE frames per megabyte.
- **Every peer-controlled quantity needs a named limit**; the plan
  names three. Missing for HTTP/2: CONTINUATION count, SETTINGS and PING
  floods, RST_STREAM, empty frames, field block size, reset-stream
  bookkeeping, stream-id exhaustion (RFC9113:10.5, 5.1, 5.1.1:13). For
  HPACK: integer and string length caps (RFC7541:5.1, 7.4). For
  HTTP/1.1: response head size, field count, chunk-size line, number of
  1xx responses (RFC9110:17.5, RFC9112:3, 7.1). For JSON: depth and
  number range (RFC8259:9). For SSH: identification line, packet length,
  pre-banner bytes (RFC4253:4.2, 6.1).
- **Two retry classes** for HTTP/2: "not processed" (REFUSED_STREAM,
  above the GOAWAY stream id) is retried for any method; "connection
  lost" only for idempotent requests (RFC9113:8.7, 5.4.3).
  `http2.concurrent_100.connects` = 1 holds only if the server allows
  100 streams.
- **HTTP/1.1 items with no step:** reading while sending a body and
  stopping on an early response (RFC9112:9.5:6, RFC9110:7.5); TLS
  close_notify on every close and a truncated close-delimited body as an
  error (RFC9112:9.8); refusing transfer codings other than chunked;
  chunked request bodies only to servers known to speak HTTP/1.1;
  101 and 426; 407 mapped to its own error kind; CONNECT details
  (RFC9110:9.3.6); `Proxy-Authorization` on the CONNECT only.
- **Redirects:** the fragment is inherited (a MUST, RFC9110:10.2.2:5);
  content is also resent on 301/302 for PUT and DELETE; seven content
  fields are removed on a method change, four today (RFC9110:15.4:14);
  a 308 without Location is returned untouched (GCS resumable uploads).
- **Address fallback is more than "IPv6 then IPv4"** (RFC 8305):
  interleaved families, staggered attempts 250 ms apart, a 10 ms floor,
  the losers cancelled. Separate AAAA and A queries are impossible
  through getaddrinfo without `unsafe` (19 planned deviations), and
  `rotate_dns` conflicts with the sorting MUST (RFC8305:4:2).
- **Codecs:** gzip needs CRC-32 (IEEE), which has no step (1.12 is
  CRC-32C); the mid-stream flush of `fsfast-py/src/record.rs` needs
  stored blocks; fixed Huffman codes alone can expand input by 1/8.
  Neither RFC 1951/1952 nor RFC 4648 (for base64url) contains the test
  vectors section 8 assumed. Hex must be lower case (SigV4) though the
  RFC's alphabet is upper case. The request target must never be
  normalised (pre-signed URLs). `Authorization` values cannot be
  validated against the `credentials` grammar (SigV4, SharedKey).
- **Oracles differ from the text**, so differential tests need an
  allow-list: `httpdate` (two-digit years, second 60, years before
  1970; RFC9110:5.6.7), `serde_json` floats (one bit off without
  `float_roundtrip`), the `url` crate (several items of 4 above).
- **SSH:** strict key exchange and the AEAD and encrypt-then-MAC modes
  contradict RFC 4253 in six rows (the OpenSSH rows govern); rekeying
  also has a 2^28-packet bound and a MUST before the sequence number
  wraps (RFC4251:9.3.2); message 60 has three meanings, so the
  authentication state machine tracks the outstanding request.

### Defects in today's code that the rows exposed

Not fixed here (no code before approval); each should be an issue.

- `has_content_coding` compares the whole Content-Encoding value
  case-sensitively (RFC9110:8.4:1).
- `fsfast-http` reads Accept-Ranges by comparing with the exact bytes
  `none` (RFC9110:14.3:2); `multipart/x-byteranges` is not recognised
  (RFC9110:14.6:6).
- `Version::has` in `fsfast-sftp/src/proto/packet.rs` ignores an
  extension's version (OPENSSH-PROTOCOL:4.2:6).
- The SSH identification string takes `CARGO_PKG_VERSION` unchanged; a
  pre-release version containing `-` breaks the rule (RFC4253:4.2:19).
- The SSH banner is logged without filtering control characters
  (RFC4251:9.2:1).
- Keyboard-interactive answers every prompt with the password, also
  prompts that echo (RFC4256:3.3:14).

These were reported by the extractors from reading the code; they have
not been reproduced with a test.

## 15. What was built for decisions D10 and D2 (2026-12-22)

Code written before the plan as a whole is approved, on the owner's
instructions ("Implement all these things", "build the SSH transport and
replace russh", "add fuzz targets for the new parsers", "make sure we're
on par or better performance wise everywhere"). **`fsfast-sftp` now runs
on `fsfast-ssh`; russh is a test peer only** (decision D4) and is not
reachable from `fsfast-py` by a normal dependency edge. flate2 is still
what the wheel uses for `.gz` trace files; `fsfast-deflate` serves SSH
compression. Each piece was written by one agent and checked against an
implementation that is not ours; the orchestrator merged the rows, ran
the gate and checked the claims it could, and did not review the code
line by line.

### New crates

`fsfast-ssh` (16,469 lines of source, 17,113 of tests; workspace lints,
no `unsafe`; depends on `fsfast-deflate`, `tokio`, `bytes`, `aws-lc-rs`,
`sha1`, `sha2`, `md-5`, `subtle`, `zeroize`):

| Module | What | Checked against |
|---|---|---|
| `wire` | `uint32`, `string`, `mpint` | the examples of RFC 4251, section 5 |
| `bignum` | Montgomery exponentiation, fixed window, tables read by a full constant-time scan; a fixed-base comb for `g^x`; `d mod (p-1)` by constant-time long division; up to 16,384 bits | 837 `pow` and 235 `%` vectors from Python; property tests against a schoolbook reference |
| `kex::dh` | groups 14 to 18, group exchange with SHA-256, `group14-sha1`; messages 30 to 34; both exchange hashes | primes compared byte for byte with the text of RFC 3526 at test time; key pairs and K from OpenSSL 4.1.1, H from hashlib |
| `kex::ecdh` | `curve25519-sha256` (both names), `ecdh-sha2-nistp256/384/521` | RFC 7748 6.1; K, Q_C and H from OpenSSL for every mpint shape |
| `kex::hybrid_mlkem` | `mlkem768x25519-sha256` | a known answer from OpenSSL's key pair and ciphertext; round trips use aws-lc-rs on both sides |
| `kex` | method names, hashes, russh's default order, key derivation (RFC 4253 7.2) | 31 vectors, hashlib and `openssl kdf SSHKDF` agree |
| `bcrypt_pbkdf` | with our own Blowfish; tables generated from pi | Eric Young's 58 Blowfish vectors, OpenBSD's 11 regress vectors, OpenSSH's C files compiled unmodified, Python `bcrypt.kdf` |
| `keys` | OpenSSH format (five key types, every cipher OpenSSH writes), PKCS#1, SEC1, PKCS#8, PBES2, legacy `DEK-Info`; public key blob, fingerprint, signing, host-key signature verification | 154 key files from `ssh-keygen` and `openssl`; Ed25519 and RSA signatures equal theirs byte for byte; `ssh-keygen -Y verify` accepted 62 signatures |
| `transport` | I/O-free: identification, negotiation, the packet codec (AES-GCM, ChaCha20-Poly1305, AES-CTR with HMAC, encrypt-then-MAC), rekeying, strict key exchange, `ext-info`, compression | 59 tests, 9 of them against a real OpenSSH 10.6 `sshd`; groups 15 and 17 and plain `zlib` against a russh server |
| `auth`, `channel`, `agent` | I/O-free: `none`, `publickey`, `password`, `keyboard-interactive`; one session channel with flow control (window 64 MiB, packets 65,535); the agent protocol | scripted peers; OpenSSH and russh servers through `client` |
| `client` | the async driver on tokio, generic over the stream: connect, authenticate, open a subsystem, rekey, disconnect; agent over a Unix socket or a Windows named pipe | 12 tests against OpenSSH `sshd`, 11 against a russh server, 21 scripted; each run three times |

`fsfast-deflate` (4,283 lines of source, 4,110 of tests when first built;
no dependencies; `unsafe` only in `src/simd.rs`, the hardware checksums
of D14): inflate and deflate (stored, fixed and dynamic blocks,
levels 1 to 9, sync flush), zlib and gzip in both directions, Adler-32
and CRC-32 (IEEE), and one stream object per direction for SSH's `zlib`
and `zlib@openssh.com`. Differential property tests against flate2 in
both directions, hand-built bit streams for every error, checksums from
Python's `zlib`, files from the system `gzip`. This also covers the
CRC-32 and stored-block gaps of section 14.

### `fsfast-sftp` on `fsfast-ssh`

russh is gone from the crate's manifest and sources. No test file
changed; one unit-test helper in `src/ssh/known_hosts.rs` builds its key
with `PublicKey::from_blob` instead of russh's parser. What behaves
differently from the russh-based client (also in the crate's
documentation):

- `ssh-rsa` (SHA-1) is neither signed nor accepted as a host key
  signature unless `allow_ssh_rsa_sha1` is set (D13).
- Refused key files: PuTTY `.ppk`, triple-DES encrypted keys, DSA, more
  than 1,024 bcrypt rounds, **RSA keys under 2,048 bits** (user keys and
  host keys; OpenSSH's default minimum is 1,024 and russh had none for
  private keys, so 1,024 to 2,047 bit keys worked before), and a PKCS#8
  file whose public key field disagrees with its private key (OpenSSL
  ignores the field).
- The negotiated MAC is reported as `none` for an AEAD cipher; russh
  named one.
- A host key that changes in a later key exchange disconnects.
- Sending data after `eof()` is a usage error.
- Several protocol violations that OpenSSH tolerates are errors (rows
  with status `deviation` name each and the test that pins it).

### Defects fixed (each reproduced by a failing test first)

- `has_content_coding` reads every field line as a case-insensitive list;
  `size_from_headers` in `fsfast-http` had its own copy of the comparison
  and now calls it.
- `Accept-Ranges` is read as a case-insensitive list. Checked against
  fsspec 2025.9.0's `http.py`: the result is the same for the exact value
  `none`; `NONE` and `none,` now follow the RFC.
- A 206 `multipart/x-byteranges` reply is refused like
  `multipart/byteranges` (we never send a multi-range request).
- An SFTP extension is used only at the version the text names.
- The identification string maps `-` and non-printable characters to `_`;
  today's string is unchanged on the wire.
- Every string chosen by the server is escaped and capped before it is
  logged or put in an error (`fsfast-sftp/src/text.rs`).
- Keyboard-interactive sends the password only to a single prompt with
  echo off. **Stricter than paramiko**, which also answers a single
  echoing prompt: for the owner to confirm or relax.

### Specifications

54 documents are registered (14 added for this work: `SSH-MLKEM`,
`OPENSSH-CHACHA`, RFC 3526, 4419, 8268, 7468, 5915, 5958, 5208, 8410, and
named parts of RFC 8017, 8018, 1421, 1423). Rows: 2,206 tested, 2,561
planned, 1,295 not applicable, 49 deviations; 668 spec tags; `spec check`
passes. About 220 SSH and SFTP rows stay `planned` after the switch: the
SFTP extensions of `OPENSSH-PROTOCOL` section 4, parts of the wire codec
and the `known_hosts` policy (RFC 4251), and parts of RFC 5656 and 8709.

### Measured

The tables are in `docs/BENCHMARKS.md`, "Our own SSH client and deflate
codec (2026-12-22)"; what would close each gap is in `docs/PLAN.md`,
status note of the same date. In short, on an Apple M1 Max, loopback:

- SFTP end to end against the russh-based client: connect 26 % faster,
  equal or up to 6 % faster on reads, writes, listings and deletes, and
  **5 to 13 % slower on a burst of 1,000 `info` calls after an idle gap**
  (cause not found).
- Key exchange and signatures: faster than russh's path everywhere;
  the Diffie-Hellman shared secret is 1.28 times OpenSSL's at 2,048
  bits; loading an unencrypted RSA or ECDSA key is slower than `ssh-key`
  because the key is validated at load.
- Deflate: faster than flate2's default backend on every deflate,
  inflate and SSH row at a ratio within 1 %; **slower on zlib and gzip
  decode of incompressible data** (checksums need SIMD, which needs
  `unsafe`); behind zlib-rs by 0 to 36 % and behind libdeflate by about
  1.8 times at inflate.

No ledger row changed: `docs/resource-ledger.tsv` has no SFTP rows and
the SFTP request code was not touched.

### Fuzzing

16 coverage-guided targets for the new parsers (`docs/dst/fuzzing.md`
lists them; `.github/workflows/fuzz.yml` runs them in three new groups):
five for the deflate codec, each also compared with flate2; private
keys, public keys, the wire reader, the ECDH and ML-KEM replies, the
Diffie-Hellman decoders; the transport (raw stream and scripted server),
its packet codec, authentication, the channel, the agent codec and
host-key signature verification. One run each on this machine with the
installed nightly toolchain (`cargo fuzz` is not installed): 300 s for
the six protocol targets, 120 to 180 s for the others, between 6,000
(Diffie-Hellman, one exponentiation per input) and 1.35 million
executions. **No crash, timeout or slow input in the code under test.**
The corpus replay test (41 tests) runs in the ordinary gate. `client/`
is not fuzzed.

Two things the fuzzing agent saw and no target asserts, both open:

- `channel::Connection`'s sending methods do not check for an earlier
  receive error, though its documentation says everything is refused
  afterwards.
- `Transport::send_ignore` on a transport that failed before the first
  key exchange returns a usage error, not the error that ended it.

### Not done, and what is not verified

- The existing SFTP suite (`FSFAST_TEST_SFTP_HOST`) could not run against
  the shared OpenSSH server: it is down on this machine and cannot be
  started (it needs root and a Linux user). It ran against a scratch
  russh server in front of the real `sftp-server`: conformance,
  host keys, key authentication and the statistics tests pass; 3 of 15
  live tests and 1 of 3 resource tests fail, with the same messages as
  the russh-based copy of the client (artefacts of macOS and of that
  server). `private_sshd` and `fsspec_differential` were skipped.
  **Exit criterion E4's "full SFTP suite against the test sshd and the
  private sshd" is not met until that runs on Linux CI.**
- Constant time is argued from the source; nothing measures it.
- A group received in group exchange is checked for size only, as
  OpenSSH's client does.
- `.venv` does not exist in the tree; the independent implementations
  were OpenSSL, `ssh-keygen`, system `gzip`, and Python in scratch
  environments.
- `forgecheck.deps` was updated on the owner's instruction (14 edges
  added, two stale russh edges removed); `deps check` passes.
- The SSH compressor ends a packet with a sync flush; a partial flush, as
  OpenSSH sends, would save 2 to 3 bytes per packet.
- Ruled on by the owner on 2026-12-22 (D11 to D14); both `ssh-rsa`
  behind an option and the hardware checksum module were built that day.

## 16. Security review of the SSH client (2026-12-22)

One agent that had not written the code read all non-test source of
`fsfast-ssh` and the SSH part of `fsfast-sftp` (not: the inflate code, the
constant tables, most tests; no timing measurement). It found no way
around host key verification, strict key exchange, packet authentication
or the authentication state machine. Its findings, each reproduced by a
test before the fix:

| | Finding | Now |
|---|---|---|
| high | A host recorded in `known_hosts` with one key type was accepted with an unknown key of another type under `auto_add` and `warning` | A mismatch in every policy, as in paramiko (owner's decision) |
| medium | One non-UTF-8 byte or a permission error dropped a whole `known_hosts` file silently | Bytes are parsed line by line; a file that exists and cannot be read fails the connection (stricter than OpenSSH, which skips it) |
| medium | A server that sends and never reads made the client hold every answer | Input waits while more than about 1 MiB of answers is unsent |
| medium | The same during a key exchange the server never finishes | Other messages between the server's KEXINIT and NEWKEYS are a protocol error (RFC 4253 7.1); held payloads are capped at 1 MiB; a key exchange has 120 s |
| medium | The output buffer kept what was already sent for a whole upload | Compacted, amortised; shrunk when empty |
| low | A wrongly guessed key-exchange packet was dropped without inflating it | Inflated, then dropped |
| low | Two transport buffers that can hold a password were not wiped | Wiped; a test scans freed memory |
| low | Empty extended data did not count against the reader's queue | Not queued; every item has a fixed cost |
| low | SHA-1 `ssh-rsa` host key signatures were accepted by default | Behind `allow_ssh_rsa_sha1` (D13) |
| low | `Match !exec` and other negated unsupported criteria matched | A line with an unsupported criterion never matches |

Also: the authenticator's `Debug` no longer prints the session
identifier; a reader that is behind no longer makes a live server look
dead to the keepalive (a dead server is then not noticed while the
application does not read); `fsfast-sftp` warns when a cipher open to
prefix truncation is negotiated without strict key exchange. Packet-layer
throughput before and after is equal within noise (one run each, loaded
machine).

Closed later the same day (owner: "fix all of it"):

- `SignatureRequest` and the wire `Reader` print lengths, not bytes; every
  other type over secret or session-bound bytes was checked and already
  redacts.
- A payload built in place in the output buffer can only grow through an
  allocate-copy-wipe path, so no later growth leaves plaintext in a freed
  block. This was a real leak with the existing caller, not only a risk
  for a future one. A packet that cannot be sealed no longer leaves its
  plaintext at the end of the output buffer. Sending still allocates
  nothing once the buffer has grown (a test counts).
- A dead server is noticed on schedule while the application does not
  read: the driver keeps reading the socket and withholds only window
  adjustments, as OpenSSH does. **The price is memory**: a reader that
  stops can have its queue plus one channel window buffered (72 MiB with
  `fsfast-sftp`'s 8 MiB queue and 64 MiB window; about 8 MiB before), and
  any server is cut off at queue + two windows (136 MiB). A smaller
  default window is the knob; the owner keeps 64 MiB for now
  (2026-12-22).
- A `known_hosts` line with a key type we do not implement warns once per
  process.

Still open: `transport::Event::Payload` and `client::Incoming` derive
`Debug` over received file data (not key material); the deflater's window
holds plaintext when compression is on and is not wiped; the live SFTP
tests have not run against a real sshd.

## 17. Code review of the pull request (2026-12-22)

Four reviewers that had not written the code read the diff by area
(transport and client; keys, key exchange, big numbers and
authentication; the deflate codec and its fuzz targets; the SFTP switch,
HTTP fixes, scripts and documents). No critical finding. Fixed, each with
a test seen failing first unless noted:

- A write error hid the server's DISCONNECT and its reason.
- An EC key file from `openssl ecparam -genkey` (a parameters block before
  the key) was refused; russh and `ssh-keygen` load it.
- `forgecheck deps check` ran in neither the gate nor CI, against step 0.1
  and exit criterion E0.
- Tests that could not fail or ran on real time with margins of 30 to
  150 ms; sshd helpers that picked a port, released it and treated a
  failed start as a skip.
- Smaller: a keepalive count above 64, wakers kept by `closed()`, waiters
  hanging when the driver is dropped, two orderly ends reported as
  errors, a reused agent connection after a cancelled request, the
  advertised channel packet size, error kinds told by message text, the
  SSH disconnect reason missing from `fsfast-sftp` errors and a refused
  login being retried, gzip zero padding, a fuzz oracle that could fail
  on correct behaviour, PEM white space, a PKCS#8 public key field that
  was not checked, and the documents' own numbers.

Not read by any reviewer: the three large SSH fuzz target files, about
half of the SSH test files (searched only), `ssh_secret_wipe.rs`. Not
verified: the Windows named-pipe retry (never compiled), the AVX2
checksum kernel (never run), the live SFTP tests.

## 18. Step 1.14 done: `flate2` out of the wheel (2026-12-22)

`fsfast-py/src/record.rs` writes `.gz` traces with `fsfast-deflate`'s gzip
encoder through a small `Write` adapter (sync flush on `flush`, the
trailer on close, as before). `cargo tree -p fsfast-py -e normal` no
longer contains `flate2` or `miniz_oxide`. Both stay in the lockfile: the
russh test server (a dev-dependency of `fsfast-ssh` and of `fsfast-sim`)
and the fuzz oracle use them.

Measured (Apple M1 Max, release, best of 5, load average 28): 22.9 MiB of
trace-shaped JSON lines with a sync flush every 64 lines, level 6: ours
95.1 MiB/s and 4,809,706 bytes, flate2 44.4 MiB/s and 4,819,759 bytes.

Behaviour: the gzip header's OS byte is 255 (unknown) on every system;
flate2 wrote the build system's. Readers do not use it.

## 19. Step 1.11 done: `clap` out of `fsf` (2026-12-22)

`fsfast-cli/src/args.rs` is the parser: a table of commands and options
(`cli::PROGRAM`), a reader, and the help and error texts made from the same
table. `cargo tree -p fsfast-cli -e normal` no longer contains `clap`,
`clap_builder`, `clap_lex`, `anstyle` or `strsim` (537 lines before, 532
after). `strsim` left the lockfile (441 packages before, 440 after); the
other four stay in it, because `criterion` (a dev-dependency of
`fsfast-engine`) uses clap. `forgecheck.deps` loses the lines
`direct fsfast-cli normal clap@4.6.9` and `package strsim@0.11.1`.

Tests before the change: `fsfast-cli/tests/args.rs` pins what a command
line means (the parsed structure for valid lines; rejection, exit code and
stream for the others) and passed against clap first: 27 tests, about 330
command lines through the library and about 90 through the binary. Among them: options on both sides of the subcommand and of
positionals, `--`, repeated options, bundled short options, `--name=` with
an empty value, values that start with `-`, a missing value, arguments
that are not UTF-8, abbreviations and case. It then passed unchanged
against our parser. Seven assertions about help inside a bundle and help
as a value were added afterwards and checked by hand against the clap
binary, as were 120 further command lines whose exit code and stream are
equal for both binaries. Three tests are new with the parser: the help of
every command lists exactly the options the parser accepts (both
directions, with short form, value name, default and description); a
default the help states is the default the program uses; errors name the
argument and point to the command's help.

Rules of the old command line that are now ours on purpose, each pinned:
an argument that starts with `-` is never the value of the option before
it (`--start -5` is an error, `--start=-5` reaches the option); a program
option given on both sides of the subcommand is not added up (`-v ls -vv`
is 2), except `--opt`, which collects; `--record` twice on one side is an
error, once on each side is not; after `help` everything is a subcommand
name, so `help --help` is an error.

What a user notices: texts only (CHANGELOG.md). Help shows positionals in
upper case and a command's own options first; errors start with
`fsf: error:`, show a plain usage line and point to `fsf COMMAND --help`;
hints are worded differently; the program name in these texts no longer
follows a renamed binary.

Measured (Apple M1 Max, macOS, rustc 1.100.0, release profile with thin
LTO, `-j 4`, one build each; load average 9 to 18 from other builds):

| | with clap | ours |
|---|---|---|
| `fsf`, as built (debug = 1) | 20,027,008 bytes | 19,703,232 bytes |
| `fsf`, stripped | 15,245,408 bytes | 14,977,456 bytes |
| Compile units of the release build | 229 | 224 |
| Compiling the five packages | 4.79 s | none |
| Compiling the `fsfast-cli` library | 5.75 s | 5.74 s |
| `fsf --version`, median of 500 alternating runs | 5.34 ms | 5.31 ms |
| `fsf bench --help`, median of 300 alternating runs | 5.46 ms | 5.37 ms |

The stripped binary is 267,952 bytes (1.8%) smaller. Start-up is equal
within the noise: creating the process is what takes the time. The
compile times are from `cargo build --timings` of one build each; a clean
build of the whole binary was not timed twice.

Why not a small parser crate (`lexopt`, `pico-args`), the strongest real
alternative to clap here: either would take over the splitting of one
argument into names and values, which is under a third of the reader's
310 lines of code (an estimate: no such version was written), and
neither has help texts, the table that keeps help and parser together,
or the rules above, which are the rest of the 660 lines of `args.rs`.
Under D1 a crate outside the kept set needs a reason to stay, and a
parser crate would be a new direct dependency of a non-test crate for
that third. D4 would allow clap to stay as a dev-only oracle; it does
not, because the characterisation tests hold its behaviour as data, and
a second definition of the command line in clap would have to be kept in
step by hand.

Not verified: Windows. `std::env::args_os` does the splitting of the
command line there, as it did under clap, and an argument with an
unpaired surrogate takes the same path as one that is not UTF-8 on Unix
(`OsString::into_string` fails, a usage error with exit code 2); that is
reasoned, not run, and `fsfast-cli` is not among the crates the gate
checks for Windows. No test constructs such an argument on Windows.

## 20. After the merge: review of the SSH tests, and two decisions (2026-12-22)

**Owner's decision: a default known_hosts file that cannot be reached is
skipped with a warning.** `crates/fsfast-sftp/src/ssh/known_hosts.rs`
("Reading the files"). A default location whose path cannot be walked
(`ENOTDIR`: the home directory or a component is a file, as with
`HOME=/dev/null`; `EACCES`/`EPERM` on a directory above it, so that
whether the file exists cannot be found out) is left out; the warning
names the path and the error, once per path in a process and at debug
level after that. Still fatal: every file the user names (the
`known_hosts` option, `UserKnownHostsFile`, `GlobalKnownHostsFile`),
whatever the error, and a default file that exists and cannot be read
(`EACCES` on the file, `EISDIR`, an I/O error). The two refusals are told
apart by asking for the entry (`symlink_metadata`) after the failed read,
with `std::io::ErrorKind`, not error numbers. Windows reports a path
through a file as "path not found", which was already a silent skip.
`Target::known_hosts_files` carries for each file whether it is a default.

Not covered by the decision, and found while testing it: with the home
directory a file, the default `~/.ssh/config` is read first
(`ssh/config.rs`, `process_file`) and its `ENOTDIR` fails
`Target::resolve` before any known_hosts file is opened (run with
`HOME=/dev/null`: "Not a directory ... '/dev/null/.ssh/config'"). Such a
process connects only with `ssh_config=False` until the same question is
decided for the default ssh_config and the default identity files.

**Owner's decision: the RSA minimum of 2,048 bits stays**, for user keys
and host keys. It is now tested with genuine signatures of a 1,024-bit
key (which a verifier with a lower minimum accepts), not with garbage.

**The review of the SSH tests and fuzz oracles** (the files section 17
lists as not read). Each corrected test was run against a deliberately
wrong implementation and failed there:

- Fuzz oracles that failed on correct behaviour: the channel model after
  a stored protocol error (keepalive, EOF and the other calls return the
  stored error), and the login model for a bad message after
  `USERAUTH_SUCCESS`. Three regressions under `fuzz/regressions/`.
- Fuzz oracles that could not fail: the transport model now requires
  every payload of the caller to be sent or held, every ping answered,
  and a key exchange to complete only with the host key the caller
  accepted; the key-exchange targets compare against a second, plain
  implementation of modular exponentiation (`fuzz/targets/src/naive.rs`)
  instead of the code under test; the seed tests state for each seed what
  it reaches.
- Tests that asserted nothing or the wrong thing: padding lengths under
  the minimum, the reply to `IGNORE`, the disconnect table, the host key
  failures (each now reaches the check it names), the window arithmetic
  of the reply pipeline, agent identities of unknown types (a real
  certificate), the exposure warning, the OpenSSH log line.
- Spec tags moved to tests that prove the row (RFC 8332 5.1, RFC 9142
  3.1.3) or removed (RFC 4251 9.1: the randomness of the generator is
  not ours to test).
- The live OpenSSH tests skip loudly and fail on Linux CI when `sshd` is
  missing; they take the user name from the system.

## 21. Steps 1.1 to 1.3 done: `fsfast-text` (2026-12-22)

`hex`, `base64`, `httpdate` and `percent-encoding` are no longer direct
dependencies of any crate but `fsfast-text`, which keeps them as
dev-dependencies for its differential tests (D4). `hex` and `httpdate` are
gone from the wheel's dependency graph. In the lockfile all four stay:
`base64` through `reqwest` and `hyper-util`, `percent-encoding` through
`reqwest`, `hyper-util` and `url` (all in the wheel), `hex` through
`shuttle` and `ssh-key`, `httpdate` through `hyper` and `tower-http`.

Behaviour that differs from the old crates, all in HTTP dates and all
planned in the rows of RFC 9110, 5.6.7:

- Second 60 (a leap second) is read as the following instant; it was
  refused.
- Years before 1970 are read and written; reading refused them and writing
  panicked. Writing a year after 9999 also panicked: an S3 parameter with
  such a date is now an error.
- Reading gives years 1 to 9999 only, as httpdate did at the upper end:
  year 0 and the leap second that ends 9999 are refused, because the times
  go to Python.
- A two-digit year (the obsolete RFC 850 form) follows the 50-year rule of
  the RFC instead of a fixed pivot at 70. In 2026 that changes the years 70
  to 76. `Thursday, 01-Jan-70`, which a server might send for a file
  without a time, is now 2070, whose first day is a Wednesday, so the date
  is refused.
- An RFC 850 date needs a space between date and time; httpdate 1.0.3 took
  any character.

The text of a base64 error in a `known_hosts` warning is another one, and
no longer quotes the character. Encoded output is the same octet for octet
(differential tests over all short inputs and random ones; the S3 and GCS
signing vectors are unedited).

Kept apart: the constant-time decoder of `fsfast-ssh` for key files, which
wipes its output, and Azure's own `quote`/`unquote`, which never used the
crate.

Measured against the old crates: `docs/BENCHMARKS.md`, "Text codecs". Base64
of 16 and 32 bytes is slower, by 6 to 23 ns a call, and decoding 1 MiB
takes 1.9 times as long as the `base64` crate's SIMD engine, which we did
not use and never pass inputs of that size.

## 22. Steps 1.4 and 1.5 done: `bitflags`, `fastrand` (2026-12-25)

Both stay as dev-dependencies, as oracles (D4). `fastrand` is reached by
tests only now (`fsfast-core`, `fsfast-engine`, and `tempfile`). `bitflags`
stays in the wheel's graph: on Linux through `rustix` and `tower-http` (of
`reqwest`), on other systems also through `security-framework` and
`redox_syscall`. No package left the lockfile.

**1.4.** One crate-private macro, `flag_set!`
(`fsfast-smb-proto/src/flags.rs`), instead of 23 written-out copies. It
gives the methods and operators in use and no others: `empty`, `all`,
`is_empty`, `bits`, `from_bits_retain`, `contains`, `intersects`, `insert`,
`remove`, `set`, `|`, `|=`, `-` (only tests use `-`). The definitions of the
types are unedited. Every decoder used `from_bits_retain`, so every call
site keeps unknown bits, as before; `Debug` prints the same text, the
unknown rest in hexadecimal. In test builds the macro hands the same
definition to `bitflags` and compares the two: all values of the 8- and
16-bit types; for 32 bits all pairs of bits, their complements and 2,000
pseudo-random values. A type left out of that test fails clippy as dead code.
What callers outside this repository lose: the `bitflags::Flags` trait and
the methods not listed.

*Compared with the specifications:* MS-SMB2 (v20260928), MS-NLMP
(v20261110) and MS-FSCC (v20251121), for the flag types only. **Every value
and every width agrees.** The tables were extracted from the documents by a
script and are pinned in `src/flags/spec_tests.rs`; 27 rows in MS-SMB2, 5 in
MS-FSCC and 32 in MS-NLMP. MS-ERREF defines no flag of
these types and was not used. What was found:

- `RenameFlags` 0x4 had a wrong name, `SUPPRESS_PIDL_UPDATE`. MS-FSCC 2.4.43
  calls it `FILE_RENAME_SUPPRESS_PIN_STATE_INHERITANCE`. Renamed; nothing used
  it.
- **Violation, fixed:** MS-NLMP 2.2.2.5 says of ten bits "unused and MUST be
  zero" (one of them: SHOULD). Our AUTHENTICATE message repeated the flags of
  the challenge, so a server that set one got it back. They are masked now,
  as pyspnego does (test `unused_bits_of_the_challenge_are_not_repeated`).
- About undefined bits, MS-FSCC 2.5.1 (file system attributes) says any value
  MUST be ignored, which keeping them satisfies; MS-SMB2 2.2.5 says SHOULD be
  treated as reserved, and we send none there. Seven file system attributes
  have a name in the document and none here.
- `CACHING_MASK` (`ShareFlags`) is our own name for the two caching bits.

`scripts/fetch-specs.sh` fetches the two new documents and repairs poppler's
output (titles on a line of their own, prose that begins with a section
number), so the older MS-SMB2 rows pass on Linux too. With PDFKit's text the
new rows have not been checked. The three texts stay git-ignored.

**1.5.** `fsfast_core::entropy::Rng` is wyrand (wyhash 4.2), the algorithm
`fastrand` uses, with Lemire's unbiased ranges. The authority is the
author's `wyhash.h`, opened at github.com/wangyi-fudan/wyhash: constants and
step are the same, and a test holds outputs printed by that C code.
**Seeds give the same
benchmark data as before**, compared value for value with `fastrand`; the
panic on an empty range has the same text. It has `with_seed`, `u64(range)`
and `fill`, and is documented as not for secrets. Its users, all checked:
retry jitter, a tuning seed, the test jitter of the engine, FTP's temporary
name, `fsf`'s benchmark data and directory name, and names in tests. No key,
nonce or challenge.

- *Seed:* 8 bytes from `getrandom` on a thread's first draw; it was a hash
  of the time and the thread id. If `getrandom` fails, that hash (with the
  process id) is the fallback: no panic. By getrandom(2) (mirror of the Linux
  man-pages) 8 bytes come complete and uninterrupted, and the call waits only
  until the kernel's pool is initialised, early in the boot; the old seed
  never waited. `fill_secure` still reports the error.
- *Fork:* fixed after this step. The thread that called `fork` went on with
  its parent's numbers, with `fastrand` too, so temporary names could be the
  same in both. The child now forgets the state in the `pthread_atfork`
  handler and seeds itself on its next draw.
- `fsf`'s unique names now go through the entropy seam.

Measured against `fastrand` 2.5.0: Xeon 2.10 GHz, 4 cores, load average 5 to
6 from other builds, release build, one process, 31 alternating runs of each,
the process started three times or more; range of the medians.

| Operation | Ours | `fastrand` |
|---|---|---|
| `u64()` | 0.77 to 2.4 ns | 0.76 to 2.4 ns |
| `u64_in(0..=10^8)` | 1.1 to 2.1 ns | 1.1 to 2.3 ns |
| `fill`, 1 MiB | 80 to 93 us | 148 to 175 us |

`u64()` compiles to the same instructions for both. In the benchmark loop
one of the two took 2.4 ns and the other 0.8, and which one changed with
unrelated code in the program, so that is code placement and not a
difference. The first draw of a thread did not stand out from the cost of
starting it (12.6 us against 12.2 us at best). The flag types were not timed.

Not run: macOS and Windows, the Kani proofs, the nightly libFuzzer build (the
corpus replay on stable passes), the live Samba tests (the service is down).

## 23. Step 1.10 done: `regex` (2026-12-25)

`regex` is a dev-dependency of `fsfast-http` and `fsfast-s3` only, as the
oracle of their differential tests (D4). With it `regex-automata`,
`regex-syntax` and `aho-corasick` left the wheel's dependency graph. No
non-test crate has it on a normal or build edge. All four stay in the
lockfile, which did not change: `regex` also comes through `criterion` and
`shuttle`.

- `fsfast-http/src/link_scan.rs`: fsspec's `ex` and `ex2`. A tag without an
  `href` is skipped as a whole, because an `<a` inside it would search the
  same text again and fail too; that makes hostile pages linear.
- `fsfast-s3/src/arn.rs`: s3fs's four patterns in one pass over the `:` of
  the path. The third pattern is a subset of the second and is not tried.
- Linear time is tested by counting the bytes looked at on 28 hostile pages
  and 13 hostile paths of 200 KB, at most 12 and 60 times the length.

Tests: 73 pages and 52 paths whose results were printed by Python with the
patterns read out of the installed fsspec and s3fs; 10,000 generated pages
(about 55% with an `href` match) and 10,000 paths (about a third match an
ARN pattern) against `regex`. Broken variants of the matchers (6 and 10)
each failed at least one test. Run once and not kept: 200,000 random pages
against fsspec's patterns in Python, no difference; 200,000 ARN paths
against `S3FileSystem.split_path`, one kind of difference.

That difference was there before and is kept, pinned by
`a_final_line_feed_hides_the_arn`: Python's `$` also matches before a final
line feed. For `arn:aws:s3:r:123456789012:accesspoint/ap/k\n` s3fs gives the
access point `.../ap` and the key `k`, without the line feed; we split at
the first `/`, so the request goes to a bucket that does not exist. s3fs
reads a wrong key there, we fail; neither reaches the object.

**Checked against the specifications.** No specification defines link
scraping or `bucket/key` strings; the patterns of fsspec 2026.9.0
(`implementations/http.py:27-28`) and s3fs 2026.9.0 (`core.py:516-534`)
do. No row changed. Where they contradict the governing documents (all
kept):

- RFC 3986, 2.2 and 2.3 (read in `specs/text/`): `ex2` ends a bare URL at
  ten characters that a URL may hold, `!$'()*,;[]`, so `http://h/a(1).txt`
  is listed as `http://h/a`, and an IPv6 host is never found. The `href`
  pattern is not affected. Pinned by
  `bare_urls_end_at_ten_characters_of_rfc_3986`.
- RFC 3986, 3.1: "An implementation should accept uppercase letters as
  equivalent to lowercase in scheme names". `ex2` misses `HTTP://h/`.
- RFC 3986, 2.1: `pct-encoded = "%" HEXDIG HEXDIG`. `ex2` takes any `%`.
- Whitespace: Python's `re` documentation says that `\s` matches "the whole
  range of Unicode whitespace characters". Over all code points Python
  3.13 (Unicode 15.1) also matches U+001C to U+001F, which do not have the
  property `White_Space` in Perl's Unicode 15.0 tables; the other 25 are
  the same. We match Python. The Unicode file itself (`PropList.txt`) was
  not read: unicode.org is not reachable here.
- ARNs are governed by the Amazon S3 User Guide ("Referencing access
  points"). **Not checked**: docs.aws.amazon.com is not reachable. Read
  instead: botocore 1.43.117, which is AWS's own (`handlers.py:92-99`, and
  the S3 API model). It allows `.` in the name of an Object Lambda access
  point; s3fs's pattern 4 does not, so `accesspoint/my.ol/k` gives the
  bucket `.../my` and the key `.ol/k`. It limits names to 63 characters,
  which pattern 1 does not. The API model gives the ARN of an object as
  `accesspoint/<name>/object/<key>`; s3fs reads `object/<key>` as the key.

Measured: `docs/BENCHMARKS.md`, "Link and ARN matchers". Faster than `regex`
in every case. No fuzz target was added: the `http_links` target covers the
matcher, and the oracle would be one more dependency of the fuzz crate.
Not run: macOS and Windows (the code has nothing specific to a system).

## 24. Steps 1.7 and 1.12 done: `rustix` and `crc32c` (2026-12-25)

Neither crate is a normal dependency of ours any more, and neither is in the
wheel's dependency graph. Both stay in the lockfile: `crc32c` as a
dev-dependency of `fsfast-text` (oracle) and `fsfast-gcs` (the mock servers'
checksums, so that they check ours and not themselves, D4), `rustix`
through `tempfile`, which only tests use.

**1.12.** `fsfast_text::crc32c` has `checksum`, `append` and `combine`. The
new `unsafe` is one block in one module, `src/crc32c/hw.rs`: the call of the
kernel behind the run-time detection of SSE 4.2 or the aarch64 CRC
extension. The crate repeats the workspace lints with `unsafe_code = "deny"`,
as `fsfast-deflate` does. x86-64 and aarch64 share one kernel, three lanes
side by side joined with lookup tables, as in the old crate; PCLMULQDQ is
not used. All tables are computed from the generator at compile time.
`combine` takes a `u64` length. One difference: for length 0 the old crate
ignored the second checksum; ours adds it, which is the same for the only
checksum an empty piece has (0).

Specification: RFC 3720 is not in the tree; RFC 7143, which replaced it, is,
and its section A.4 has the examples. Its 19 planned rows are tested now.
Tests that broke as they should: a wrong lane distance (long and short), a
wrong join order, one wrong tail byte, one wrong table, the generator of
CRC-32, and a length cut to 32 bits.

Measured (`docs/BENCHMARKS.md`, "CRC-32C"): level with the old crate from
64 KiB on, faster below; the table path is a fifth faster than the old
one's. `crc-fast` is up to four times as fast where the data is in the CPU's
cache and level at 16 MiB (`docs/PLAN.md`, status note of the same day).

**1.7.** `utimensat` with `UTIME_NOW` is one `unsafe` block in
`fsfast-local/src/ops.rs`; `O_NONBLOCK` and `ESPIPE` are constants. For
`getuid`, `fsfast-sftp` calls `fsfast_core::localio::current_uid`, which
already wraps `libc::getuid`: no `unsafe` and no `libc` dependency there.
Errors are the same `errno` values, a NUL byte in the path included
(`EINVAL`). We only ever set "now", so no time before 1970 is passed; a file
that has one is tested. The permission rule (write access is enough) was run
as user `nobody` on `/dev/null`; as root its test cannot fail.

One difference, on macOS 10.12 only: rustix looked `utimensat` up at run
time and had a substitute, since that system lacks it. We link it, so there
the module would not load or `touch` would fail. No supported Python was
checked against that version.

Not run: macOS and Windows (type-checked: `fsfast-text` and `fsfast-local`
with their tests for aarch64 and x86-64 macOS, aarch64 Linux, x86-64
Windows and 32-bit x86 Linux). The aarch64 kernel ran under QEMU's user
emulation, all unit tests passing; it was never run on real hardware and its
speed is not measured. `fsfast-gcs` and `fsfast-sftp` were not checked for
other systems (they build aws-lc). SMB and SFTP services were down.

## 25. Steps 1.9 and 4.1 done, step 1.8 measured: `fsfast-py` (2026-12-25)

`arc-swap` and `pyo3-async-runtimes` are gone, from the lockfile too; no
other package left with them. `memchr` stays a direct dependency until the
owner decides. No new `unsafe` block and no ledger row changed.

**1.9, design (a).** The runtime and a filesystem's backend instance are
never swapped in a process, only made anew in a forked child. So they are
kept by fork generation in a list (`src/generations.rs`): reading takes no
lock at all, appending takes a flag for the moment of linking. The design
differs from section 6 in who holds that lock over a fork: Python's hooks
are not called for a `fork()` made by C code (documentation of
`os.register_at_fork`), and the generation counter alone does **not** cover
such a fork (without the lock the first test round hangs). The lock is
therefore taken by a `pthread_atfork` prepare handler and released by the
parent and child handlers, next to the one that counts forks. It is an atomic
flag and not a mutex, because the child may only do what is
async-signal-safe there.

- Not covered, as before: a raw `clone` system call, which no handler sees.
- Difference: a child keeps the inherited backend instance until the
  filesystem is dropped; it used to drop it when it built its own. Each
  inherited runtime adds one atomic load to a call.
- Tests: children forked by plain `fork()` while three threads append
  (500 forks, a hang fails after 10 s); in Python, grandchildren forked while
  four threads of a child make its runtime and HTTP client. Broken on purpose
  and caught: no lock taken before the fork, not released in the child, no
  lock when appending.

**4.1.** `future_into_py` in `src/runtime.rs`. What the old crate handled:

| Case | Here |
|---|---|
| Looking up the running loop, `RuntimeError` without one | covered |
| Cancelled asyncio future drops the Rust future | covered (the tokio task is aborted) |
| No result on a cancelled future | covered; any future that is done is left alone |
| Conversion without blocking a runtime worker | covered (blocking pool) |
| Exceptions with their types | covered |
| Panic becomes `RustPanic` | covered. The old crate always said "unknown error" (it inspected the box and not its content); ours has the message |
| Loop closed before the result | covered: the call is dropped when the loop closes (below), so nothing is printed |
| Interpreter shutdown | covered (`try_attach`); with abi3 for 3.10 PyO3 cannot ask whether the interpreter is finalizing, as before |
| Several loops and threads, uvloop | covered (the uvloop cases run only where it is installed; it is not among the test packages) |
| Context variables | covered, and new: the old crate ran the resolving callback in an empty context |
| Python awaitables as Rust futures, task-local loops, streams, `main` and test macros, async-std | not relevant: not used |

Broken on purpose and caught: no abort on cancel, no check before
`set_result`, panic not caught, context not passed, exception type lost.
Tests run both bridges, and a loop whose `add_reader` raises
`NotImplementedError` stands in for Windows' proactor loop.
`FSFAST_ASYNC_COMPLETION=pyo3` keeps its name.

**1.8.** A byte search and a substring search in safe code were written,
linear on adversarial input and equal to `memchr` in differential tests. Safe
code reaches only the baseline's vectors (SSE2); `memchr` uses AVX2. Through
`readline`, lines up to 8 KiB showed no difference beyond the noise, but lines
of 1 MiB took 12 to 13% longer (29% in memory), more than the 3% of
section 11 (`docs/BENCHMARKS.md`, "Python bridge"). As this plan says that the
benchmark decides, `memchr` was left in place. The package stays in the wheel
either way, through `regex` and `futures-util`. The owner can (1) keep it as
a named exception, (2) accept the slower long lines, or (3) allow one
`unsafe` call of an AVX2 function under D9.

**Checked against.** Python 3.13's documentation (`os`, `io`, `asyncio`
event loop, future and platform pages) and PEP 567, from the CPython and PEP
repositories; `Lib/asyncio` of 3.13.18; the source of `std::sync::OnceLock`
1.95. POSIX (`fork`, `pthread_atfork`) was **not** checked: its publisher is
not reachable from here. No rows: none of these is registered, the tests are
tagged `spec: none` with their source. One contradiction, older than this
step: Python's documentation of `os.fork` says it "has never been safe to mix
threading with `os.fork`", and fsfast supports exactly that, as a promise of
its own.

**Found and fixed.** The descriptor bridge (the usual one) did not catch a
panic: the asyncio future never completed, and other results of the same
batch were lost. Both bridges raise `RustPanic` now, also for a panic in the
first poll (test `a_panic_is_raised_where_the_result_is_awaited`).

**Found, fixed afterwards.** Closing a loop under pending calls kept their
share of the filesystem's concurrency limit: 16 such calls on one
`HTTPFileSystem` blocked every later call on it, on both bridges. Each loop
now has a list of its pending calls, and one object that the loop holds: the
`add_reader` callback, or without one a timer (`call_later`, about three
years). `loop.close()` drops it, which drops every pending call. It is also
the only Rust-side owner of the awaiting futures, and shows them to the
garbage collector, so an unclosed asyncio loop that nothing refers to is
collected and its calls go with it. No new `unsafe`.

- Not detected: an unclosed uvloop loop that has run is never collected
  (seen with uvloop 0.24, without fsfast too); a loop that is stopped but
  still referenced, which may run again.
- A loop that drops the reader or timer while open (a program cancelling all
  its timers) has its pending futures cancelled.
- A loop without `add_reader` (Windows' default) now carries one timer.
- Cost: a call that completes at once upgrades one weak reference; a pending
  call adds one entry to the list and removes it. No difference measured:
  async calls/s, release wheel, medians of 8 alternating runs pinned to two
  of 4 cores, best of 40 batches each: memory `cat_file` 665k before and 667k
  after, local `info` 86k and 89k; on the other bridge 720k and 724k, 34k and
  34k. The runs spread more than these differences.
- A forked child that closes an inherited asyncio loop unregisters the loop's
  self-pipe from the epoll instance the parent shares, so the parent's
  `call_soon_threadsafe` no longer wakes it. That is asyncio's, with or
  without fsfast; the descriptor bridge is not affected, the other one is.

**Not run:** macOS, Windows (so the real proactor loop) and free-threaded
builds; the SMB and SFTP tests, whose servers were down.

## 26. Step 2.5, first part: `fsfast_text::json` (2026-12-25)

The module only; no caller is migrated, and `serde` and `serde_json` are
where they were. New in the lockfile are two edges of `fsfast-text`, both for
tests: `serde_json` (oracle, D4) and `fsfast-testkit` (ledger).

**What it is.** `from_slice` and `from_str` give a `Value` whose strings and
names are slices of the text unless they hold escapes; `to_vec`, `to_string`
and `to_string_pretty` write one, `json!` builds one, and `ObjectWriter`
writes one object member by member without a tree. No `unsafe`, no
dependency. The parser recurses to at most 127 levels (64 KiB of stack in a
release build, 192 KiB in a debug build).

**Specification.** RFC 8259 was read section by section against its rows:
every MUST, SHOULD and MAY and every ABNF rule has one. Three rows were
missing and added (1:3, 12:1, 12:2). Of 103 rows 99 are tested, 3 not
applicable and one (11:2, no charset parameter) stays planned for the crates
that read responses. The tests take the examples out of `specs/text`. What
was *not* checked: ECMA-404, the RFC's other normative reference. RFC 3629
(UTF-8), which governs 8.1, was added later the same day, with rows for its
definition, its syntax and its examples. The decoder is the standard
library's; tests compare it with that syntax, and with the encoding of every
character, over all sequences of one to four edge bytes.

**`serde_json` and the RFC.** No contradiction: each narrowing is one that
section 9 allows ("An implementation may set limits on the maximum depth of
nesting", "on the range and precision of numbers", "on the length and
character contents of strings"). Ours has the same ones: 127 levels, no
number beyond f64, no lone surrogate, no byte order mark, the last of equal
names. The settled points: `preserve_order` is off, so members are iterated
and written in the order of their names; `-0` is a float; integers are exact
in the ranges of u64 and i64.

**What differs from `serde_json`**, all of it in floats and in messages:

- Numbers become the nearest f64. `serde_json`, without `float_roundtrip`,
  is off in the last bits at times; a differential test allows two.
- Where two shortest texts of a float are equally near (600000000000000.25),
  ours ends in 3 and theirs in 2. Both read back as the same value.
- The wording of errors. They name kind, line, column and offset, never the
  text. `Debug` of a `Value` shows names and shape, not strings or numbers;
  that of `serde_json` prints everything.

**Tests that broke as they should**, each with one deliberate fault: the
scanner missing 0x1F or a borrow, a 20-digit integer wrapping, `-0` as an
integer, a leading zero, one level more, the first of equal names, an
unstable sort, infinity accepted, zeros lost and 0x1F misnamed when writing,
form feed as whitespace, a wrong surrogate range, `g` as a digit.

**Ledger.** `text.json.gcs_list_page.allocs` is 3,013; `serde_json` makes
43,017 on the same page. The page is made up in the test, because no stored
one exists.

**Measured** (`docs/BENCHMARKS.md`, "JSON"): a page of 1,000 objects parses in
36% and is written in about half of the time of `serde_json`; with the
conversion to owned maps that follows, 80%. Slower: a trace line by 0.1 to
0.2 us against the derived code, long arrays of numbers, and parsing against
`sonic-rs` (`docs/PLAN.md`, status note of the same day). **For the owner:**
the trace line misses "not slower" of section 11, for `fsf` traces only.

### Migration

Lines that name `serde_json` or `json!`: 307, of them 186 in tests, which can
keep `serde_json` (D4). Counts below are lines in `src/`, unit tests included.

| Today | Lines | Becomes |
|---|---|---|
| `from_slice`, `from_str` (`::<Value>`) | 22 | the same names; the tree borrows from the text |
| `to_vec` | 2 | the same, without a `Result` |
| `to_writer_pretty(out, v)` | 2 | `out.write_all(to_string_pretty(v).as_bytes())` |
| `Value::to_string`, `{v}` | 4 | the same |
| `json!` | 43 | `fsfast_text::json!`; values are moved, so `&self.url` instead of `self.url` |
| `Map::new`, `insert`, `get`, `remove`, `contains_key`, iteration | 4 (`new`) | the same; `insert` takes `&str` too |
| `Number::from_f64(x).map_or(Null, ..)` | 3 | the same, or `Value::from(x)` |
| `as_*`, `get`, `v["a"]`, `== "x"`, `== 1` | many | the same |
| `v["a"] = x` | 3 | `as_object_mut()` and `insert` |
| `Serialize`, `Deserialize` derives | 2 | by hand, see below |

Sites that need thought:

- `fsfast-gcs/src/client.rs`, `json` and `parse_json_object`: they return a
  map that would now borrow from a body they own. Return the body and parse
  at the caller, or pass a closure. `into_owned` works everywhere but gives
  the saving back.
- `fsfast-gcs/src/info.rs` and `list.rs`: `Json::String(s)` moves a `String`
  into `FileInfo` today; it becomes `s.into_owned()`, one allocation that the
  parser no longer makes. The public functions get a lifetime.
- `fsfast-engine/src/tune/trace.rs`: write with `ObjectWriter`, because the
  tag `t` comes first (a test holds that) and a tree would sort it. Reading
  must ignore unknown members, refuse a number that does not fit its field,
  and refuse a repeated member, as the derive does; a tree keeps the last
  one instead, which is a change to decide on. `parse` returns
  `serde_json::Error`, so its public signature changes.
- `fsfast-cli/src/units.rs` and `bench.rs`: the last digit of some floats, as
  above.

**Secrets.** No tree is wiped today. Wiped are the texts of credential files
(`gcs/src/auth/adc.rs`, `read_json_file`) and of GCS token responses
(`auth/mod.rs`, `token_request`), and the fields taken out: tokens, client
secrets, refresh tokens, the PEM body, AWS secret keys. Not wiped are the
bodies of Azure token responses, ECS and IMDS credentials and the output of
`credential_process`. The migration has to keep each `Zeroizing`; since
strings without escapes are slices, wiping the text then leaves no copy in
the tree. `private_key` has escapes and is one allocation of its own: take it
with `remove` and put it into `Zeroizing`.

**Fuzzing.** Target `json` (a document through both parsers and writers); its
seeds are replayed on stable. It never ran under libFuzzer here (no nightly
toolchain). `gen-seeds` also writes a new `smb_transform` seed at every run,
which was there before and is not part of this step.

Not run: macOS, Windows, aarch64, the real service.

## 27. Steps 2.3 and 2.4, the modules: `fsfast_core::sync` and `fsfast_core::log` (2026-12-25)

The modules, their tests, a benchmark and one ledger row. No caller is
migrated. Neither module has `unsafe` (`forbid`) or a new package:
`parking_lot`, `tracing` and `tracing-subscriber` are now also
dev-dependencies of `fsfast-core`, as oracles (D4), and `fsfast-testkit`
for the ledger's gate.

Specifications: locks and logging have none, so every test is
`// spec: none` and names its source. The sink prints times in the form
`2026-12-25T09:30:00.000001Z`. The form is
that of RFC 3339, 5.6; its text and the rows for what we write were added
later the same day. The times that S3, Azure and GCS send are read by other
code, which has no rows for RFC 3339 yet.

### What is used, and what it becomes

`parking_lot`: 61 files, 36 of them production code.

| Used today | Count (production) | Becomes | Thought needed |
|---|---|---|---|
| `Mutex::new`, `Default`, statics | 111 (58), 9 in statics | `sync::Mutex`, `const fn new` | no |
| `RwLock::new` | 3 (3), 5 fields | `sync::RwLock` | the memory store: see "Order" |
| `lock()` | about 580 (219) | the same | the file state: see "Order" |
| `read()`, `write()` | 19, 23 | the same | no nested `read` found |
| `try_lock()` | 2 | the same, an `Option` | both in the two fork sites |
| `into_inner()`, `get_mut()` | a few | the same | no |
| `MutexGuard` | 1 file | std's, re-exported | `owned.rs` |
| `Debug` of a lock | derived | the same text (tested) | no |
| `force_unlock()` | 2 | see "Fork" | **yes** |
| `Condvar`, mapped or owned guards, timeouts, `unlock_fair`, `const_mutex` | 0 | not provided | `runtime.rs` uses std's `Condvar` with std's `Mutex` already |

`fsfast-models/build.rs` replaces the text `use parking_lot::Mutex;` of
`sm/budget.rs` by loom's or shuttle's mutex; that text changes in the step
that migrates `fsfast-engine`. Its two stand-ins have the same `new`,
`lock` and `Default`, so nothing else does. `fsfast-sim` has its own locks
over std and uses neither crate.

`tracing`: 169 calls (`debug!` 106, `warn!` 48, `trace!` 11, `info!` 3, one
`$lvl!`), no span, no `instrument`, no `event!`.

| Used today | Count | Becomes | Thought needed |
|---|---|---|---|
| `tracing::warn!(..)` and the others | 168 | `fsfast_core::log::warn!(..)` | no |
| `tracing::$lvl!(..)` in a macro | 1 (`tune/host.rs`) | `fsfast_core::log::$lvl!(..)` | no |
| `target: ".."` | 5 | the same | no |
| `tracing_subscriber::fmt()..` | 1 (`init_logging`, `fsfast-cli/src/cli.rs`) | `log::set_global_default(StderrSink::from_env(level))` | no |
| `impl tracing::Subscriber` | **3, not 2**: `fsfast-http/tests/logging.rs`, `fsfast-smb/tests/common/tla_trace.rs` and `fsfast-sftp/src/ssh/known_hosts.rs` (tests) | `impl log::Sink` | rewritten: they need a sink per thread that lives across `.await` (`set_default`, `with_default`), one per process (`set_global_default`), level, target, field names in order and typed values. All are there; a `Visit` becomes a `match` on `log::Value` |

Python users get no log output today: `fsfast._core` installs no
subscriber and nothing passes events to `logging`. That stays.

Tried on a throw-away copy: `sed` over the paths (`tracing::warn!` and
`parking_lot::`) and `ForkMutex` in the registry. `cargo check` of the
libraries of all sixteen crates (default features, Linux) then had one
error, the `force_unlock` of `owned.rs`. Their tests were not compiled or
run that way.

### `log`

- An event nobody wants costs one relaxed load. The process's sink is set
  once (a second try is refused, as in `tracing`) and read without a lock,
  so there is no exchange an event could meet and no lock a fork could
  leave locked.
- A sink that logs, or a `Display` impl it calls that logs, does not
  recurse: the inner event is dropped. (`tracing` delivered it, or recursed
  without end if it came from the sink's own code.) A panic in a sink
  reaches the caller as before, and logging works afterwards.
- Lines are those of `tracing-subscriber`, colours and times included,
  tested for every form of call in use. **One intended difference:**
  control characters but tab, and Unicode's line and direction marks, are
  escaped in the message *and* in every value. The old sink escaped ESC,
  BEL, BS, FF, DEL and C1 in the message only, so a server's text in a `%`
  field could send terminal commands, and a line break anywhere could forge
  a line.
- A plain field takes numbers, `bool`, strings and `format_args!` only;
  `Debug` is used for `?` alone, so no field shows more than today.
- `RUST_LOG` and `NO_COLOR` mean what they meant (tested in processes next
  to today's `init_logging`), with one difference: a directive with a field
  *value* that is not a valid regular expression was refused and is now
  accepted. Such directives select spans, and there are none.

Kept although it looks wrong, for the owner to decide:

- `RUST_LOG=""` turns off all output, warnings too.
- Colours are written also when standard error is not a terminal.
- A space after a comma (`warn, fsfast_s3=debug`) makes the filter invalid,
  and then the default is used without a word; `warn, info` is read as the
  target ` info`. The documented `[{a,b}]` cannot be written either.

**Lost with the migration of `fsf`:** `RUST_LOG=h2=debug`, `hyper_util=..`
print the events of those crates today, because they log through `tracing`.
Ours does not hear them. That matters until reqwest goes.

### Fork

- *The registry* (`tune/registry.rs`): `sync::ForkMutex<State>`. In the
  child, `renew_if_held()` puts a new lock and an empty value behind a held
  one; the old value is neither read nor dropped, which is what
  `force_unlock` and `mem::forget` do there now. No `unsafe`, so `after_fork`
  need not be an `unsafe fn` any more. One atomic load more per `lock`. Tested
  with threads that vanish while they hold the lock; also by a throw-away
  program with real forks (500 while the lock was held, 500 while it was
  free, another thread logging all the time: no failure). It is not in the
  tree, because `libc::fork` needs `unsafe`, which D9 does not cover; the
  fork test of section 8, item 5, comes with the migration. `after_fork` has
  no caller outside its test today (`docs/autotune/a0-status.md`).
- *The file state* (`fsfast-py/src/owned.rs`): the child must go on with the
  value, and **safe code cannot do that**: the vanished thread's guard is a
  live `&mut` as far as any safe type can know. Options for the owner:

  | | What | Costs |
  |---|---|---|
  | A | The child gets an error for a file that another thread was using at the fork ("open it again") | No `unsafe` at all; takes back what finding F-p1-015 gave |
  | B | A lock of our own in `owned.rs`: the owner word is the lock, the value is in an `UnsafeCell`, waiting is a `Condvar` and a mutex around `()`, re-created per fork generation | Behaviour as today; three or four `unsafe` sites instead of one, so an extension of D9; needs a model test |
  | C | `parking_lot` stays for this one lock, as a named exception | Nothing changes; its packages stay in the wheel |

  Recommended: B if the packages must go, else C. A narrows behaviour.

A lock a parent's thread held at the fork stays locked in the child with
both crates, for every other lock.

### Order: where `parking_lot` is fairer

Its documentation promises a fair hand-over about every 0.5 ms and after
every critical section longer than 1 ms, for both locks, and a task-fair
`RwLock`. std promises nothing. Callers this could matter to:

- **The file state** (`owned.rs`): held for a whole read or write. Two
  Python threads that loop over calls on one file now take turns; with std
  the one that unlocks may take the lock again at once, repeatedly. To be
  tested in the migration; option B can hand over by itself.
- **The memory store** (`fsfast-memory`, `RwLock<Inner>`): `find` and `ls`
  walk the store under `read`. A writer among looping readers, or readers
  among looping writers, have no promise any more.
- The rest hold a lock for a few instructions, once per request or
  completion (the completion queue of `runtime.rs`, the tuner's gate, the
  pending maps of SMB, SFTP and HTTP/2): no thread loops on them alone.

### Measured

`tests/log_sync_throughput.rs`, results in `docs/BENCHMARKS.md`, "Locks and
log events". A free lock costs the same as `parking_lot`'s. Under contention
the medians lie on both sides and the spread is larger than the difference.
A disabled event costs the same, a rendered line under half.
Ledger: `core.log.disabled.allocs` is 0, with `tracing` too.

### Not run, and left

macOS and Windows (only Linux here). The migration of the callers, the fork
tests in it, and the 0.3 check that the oracles stay out of the wheel: the
`cargo tree` of `fsfast-core` with normal edges does not show them.

## 28. Step 2.2, the module: `fsfast_core::stream` (2026-12-25)

The replacement of `futures` is there; no caller was migrated. `futures`
stays a normal dependency of `fsfast-core` until then (`fs.rs`, `localio.rs`)
and a dev-dependency afterwards, for the differential tests (D4). New is one
dev-dependency of `fsfast-core`, our own `fsfast-testkit`; `forgecheck.deps`
does not change.

**Design.** `FuturesUnordered` keeps its futures in blocks of 8 (one box each
above 512 B), pinned through `pin-project-lite`; no `unsafe`. Each future has
a waker of its own (`std::task::Wake` on an `Arc`), which puts it into a
queue behind a mutex. Only woken futures are polled. A place that is used
again keeps its memory, and its waker if nobody holds a clone. Everything
that runs on several threads is in `stream/ready.rs`, and `fsfast-models`
checks that text under loom, with four planted mutants, all caught.

**Order.** The traces are those of `futures` 0.3.34 in every respect the
differential tests see: which future is polled when, what comes out, when
`Pending` is returned to be fair, and in which order a dropped set drops its
futures (last polled first). So the simulator's schedules should not move
with the migration; that is to be checked then with its stored seeds.

**Checked against the documented contracts** (there is no other
specification): `Future::poll`, `Poll`, `Waker`, `Wake` and `Context` of
rust-lang/rust at tag 1.100.0, and `Stream` of futures-core 0.3.34. The tests
are tagged `// spec: none` with file and clause. `doc.rust-lang.org` is not
reachable here; the sources it is generated from were read. Where the
`futures` crate contradicts them, ours differs:

| `futures` 0.3.34 | The contract | Ours |
|---|---|---|
| `buffered(0)` and `buffer_unordered(0)` return `Pending` and nobody ever wakes the task | "Implementations will ensure that the current task will be notified" (`Stream::poll_next`) | 0 counts as 1. No caller passes 0 today: all use `.max(1)` or a constant |
| `Shared`: a clone that comes while another one polls misses a wake-up that came just before, and hangs if the other is dropped | "the function *must* also ensure that the current task is scheduled to be awoken" (`Poll::Pending`) | It is woken when that poll ends |
| `FuturesOrdered` reports the end after a future panicked and loses the outputs behind it | None: a panic is not covered | The outputs behind it are yielded |
| `Unfold` panics when it is polled after its end | Allowed ("may panic") | `Ready(None)` again, as all streams of the module |

Also different, and not visible to a correct caller: the task is woken only
when the set has returned `Pending`, not also for wake-ups during its poll.

**Migration table.** Lines, recounted: production code without
`fsfast-http-transport` and `fsfast-sim`, then tests, examples and the
simulator. `X` is `fsfast_core::stream`.

| Used | Src | Tests | Becomes |
|---|---|---|---|
| `StreamExt`, `stream::iter` | 33 | 33 | the same names in `X` |
| `.buffered(n)` | 17 | 1 | the same |
| `.buffer_unordered(n)` | 16 | 25 | the same |
| `.next()`, `.map`, `.collect()`, `.boxed()` | many | many | the same |
| `.try_collect()`, `.try_filter_map` | 3, 1 | 0 | the same (`X::TryStreamExt`) |
| `FuturesUnordered` | 5 | 0 | the same; `push` takes `&mut self`, which every caller has |
| `FuturesOrdered` (`push_back`) | 2 | 0 | the same, as above |
| `stream::once`, `stream::unfold` | 2, 1 | 0 | the same |
| `BoxFuture`, `BoxStream` | 16, 3 | 2, 1 | the same; `BoxStream` changes the type of `ls_pages` and `find_pages` (D8) |
| `join_all` | 5 | 26 | the same |
| `.shared()`, `Shared`, `.peek()` | 1 | 0 | the same; the future must be `Unpin` (it is a `BoxFuture`) |
| `.now_or_never()` | 4 | 6 | the same (`X::FutureExt`) |
| `.catch_unwind()` | 1 | 2 | the same |
| `executor::block_on` | 2 | 0 | `X::block_on` |
| `join!` | 4 | 4 | `tokio::join!(biased; ..)`. **`biased;` is needed**: tokio rotates which one it polls first |
| `future::try_join` | 1 | 0 | `tokio::try_join!(biased; a, b)` |
| `abortable`, `AbortHandle` | 1 | 0 | `tokio::sync::oneshot` and `tokio::select!` with `biased;` (tested as a recipe in `tests/stream/small.rs`) |
| `task::noop_waker` | 1 | 0 | `std::task::Waker::noop()` |
| `future::pending`, `ready`, `poll_fn` | few | few | `std::future` |
| `stream::poll_fn` | 1 | 0 | stays with the transport, below |
| `.fold` | 0 | 1 | a `while let` loop (`fsfast-smb` `tests/bench.rs`) |
| `select`, `Either` | 0 | 5 | `tokio::select! { biased; .. }`: `fsfast-sim` (`perf.rs`, `tests/spike_shuttle.rs`) |
| `select_all`, and `select` around it | 0 | 2 | `fsfast-models` keeps `futures`: a test-only crate |

Sites that need thought:

- `fsfast-http` `src/lib.rs:349` and `:718` (`Response::into_stream`) and
  `src/write.rs:220` (`RequestBody::stream`): streams of the transport, which
  keep the `futures` trait until step 3.5. The adapter belongs into
  `fsfast-http-transport`, which then has both traits in one place.
- `fsfast-py` `src/ops.rs:624`: `StopHelper` becomes the `oneshot` sender
  itself; its drop stops the helper.
- `fsfast-azure` `src/ops.rs:223`, `:294`, `:510` and `fsfast-local`
  `src/handles.rs:308`: the four `join!`.
- Test servers with `axum::Body::from_stream` need the `futures` trait: there
  the crate stays as a dev-dependency.
- `fsfast-memory` and `fsfast-chaos` list `futures` and do not use it.
- `engine.read_parallel_into.native_8x1mib.allocations` should fall when
  `fsfast-engine` moves; the row has to be lowered then.

`fsfast-http-transport` additionally uses `empty`, `try_unfold`, `map_ok`,
`try_flatten`, `filter_map`, `chain`, `Either` as a future, `poll!` and
`AtomicWaker`. They are not in the module: step 3.5 adds what is still used
when reqwest goes.

**Measured.** `core.buffered.16.allocs`: 18 with `futures`, 7 with ours (the
row). A second row, `core.buffered.960x16.waiting.allocs`: 963 against 24. A
single round of 16 futures that wait takes 24 against 19. Times:
`docs/BENCHMARKS.md`, "Stream combinators": as fast or faster for `buffered`
and `buffer_unordered`, with 1,000 futures of 4 KiB level within the noise;
`join_all` of 16 small futures is slower by about 13 ns each. By section 11
that one needs the owner's word, or an exception for `join_all`.

**Not run**: macOS and Windows, real backends, the simulator, Miri (no
`unsafe`). `Shared` has thread tests but no loom model, because `OnceLock` is
not in loom.

## 29. Decisions of the owner on sections 22 to 28 (2026-12-25)

1. `join_all` of our own is accepted at 13 to 18 ns per future more than that
   of `futures` (section 28).
2. Trace lines are accepted at 0.93 us to read and 0.37 us to write, against
   0.71 and 0.23 us with `serde`'s derives (section 26); they are only
   written when a trace is recorded.
3. `memchr` stays a direct dependency of `fsfast-py` (step 1.8, section 25):
   ours was slower on long lines, and other packages bring it anyway.
4. `parking_lot` stays for the one lock of an open file's state that a forked
   child must find with its value (section 27).
