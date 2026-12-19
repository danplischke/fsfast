# Verification findings

Real defects found by the formal + quality tracks (Kani, TLA+, coverage,
mutation testing, cargo-deny/audit). Each entry is `V-<track>-NNN` with a
title, severity, evidence, the affected code and its status. The Fix phase
fixes them test-first; until then the evidence reproduces them.

## TLA+ track (SMB connection lifecycle, `specs/tla/`, docs/verification/tla.md)

Every TLA+ finding has a TLC configuration that reproduces it; CI
(`.github/workflows/tla.yml`, `specs/tla/run_tlc.sh`) checks that each one is
still violated. After a fix, update the model and flip the expectation in
`run_tlc.sh` to `pass`.

### V-TLA-001: a cancelled `close()` (or `abort()`) leaks the server handle

- **Severity:** medium. The handle stays open on the server for the rest of
  the pooled connection's life. Its share-mode lock can block other openers,
  and a write handle's `abort()` also skips its undo step.
- **Affected code:**
  - `crates/fsfast-smb/src/handle.rs:207`: `SmbReadHandle::close` sets
    `closed` (`closed.swap(true)`) before `ops::close` acquires credits and
    sends the CLOSE.
  - `crates/fsfast-smb/src/handle.rs:322`: `Drop` sends `close_detached`
    only when `closed` is unset.
  - `SmbWriteHandle` has the same pattern. `close` sets `self.closed = true`
    (`handle.rs:576`) before `close_handle(...).await`. `abort` sets it
    (`handle.rs:598`) before `ops::set_end_of_file(...).await` (a whole round
    trip) and `ops::close(...).await` (`handle.rs:602-604`). `Drop` then
    returns early (`handle.rs:627`).
- **What happens:** the caller's future is dropped while `close()` is
  suspended before its CLOSE is committed. That is, while the credit acquire
  waits because the window is in use by concurrent requests. For a write
  handle's `abort()`, it is anywhere during the `SET_INFO` round trip. No
  CLOSE is ever sent: `close()` was cut off, and `Drop` sees `closed` set. A
  related path needs no cancellation: when `close()` fails before sending
  (`Throttled` on a credit-starved connection), the handle also stays open,
  with `closed` set.
- **Evidence:** `specs/tla/MC_find_close_leak.cfg` (2 callers, window 1).
  TLC reports `Invariant NoLeakedHandles is violated` after 43,449 distinct
  states. The shortest trace has 25 states:
  1. c1 opens F1, reads, and then (`RdResult`) sets `closed` and commits its
     CLOSE. The window is now in use.
  2. c2 opens F2 and reads. In `RdResult(c2)`, `hclosed[c2] = TRUE`,
     `pc[c2] = "cl_acq"`, and `avail = 0`: c2 is suspended in the credit
     acquire.
  3. `Drop(c2)` cancels it (`res[c2] = "dropped"`, `bg = {}`).
  4. c1's CLOSE completes and everything is quiet, with
     `srvFids = {F2}`.
- **Status:** fixed. Both handles now keep a separate `server_open` flag
  (next to the API-level `closed` flag). It is cleared only once
  `Shared::send` has committed the CLOSE (`send_close` in `handle.rs`). `Drop`
  sends the background CLOSE whenever `server_open` is still set, so a
  `close()`/`abort()` that is cancelled before the commit, or that fails
  before sending (`Throttled`), leaves the CLOSE to `Drop`. A closed write
  handle with an uncommitted CLOSE gets only `close_detached` (no tail flush).
  `abort()` after such a `close()` now runs its undo and CLOSE (it checks
  `server_open`, not `closed`).
  - Regression tests (`crates/fsfast-smb/src/tests.rs`, fake server; all
    three failed before the fix with "... leaked the server handle"):
    `cancelled_read_handle_close_before_send_still_closes_the_file`,
    `cancelled_write_handle_close_before_send_still_closes_the_file`,
    `cancelled_write_handle_abort_during_truncate_still_closes_the_file`.
  - Model: `specs/tla/SmbConnection.tla` was updated to the fixed code.
    `HandleDropBg` tests `pc # "cl_wait"` (CLOSE not committed) instead of
    `~hclosed`, and `ClNotSent` hands the handle to `Drop`.
    `MC_find_close_leak` is now expected to pass (`run_tlc.sh`). TLC: no
    error, 147,290 distinct states.

### V-TLA-002: a session expiry first seen at TREE_CONNECT is never recovered

- **Severity:** medium. One pool slot stays broken for every operation on
  that share until the TCP connection happens to die. Keepalive ECHOs carry
  no session, so they do not detect it, and `request_timeout` is off by
  default. The same applies to `STATUS_USER_SESSION_DELETED`.
- **Affected code:**
  - `crates/fsfast-smb/src/client.rs:371`: `Client::run` calls
    `let ctx = self.ctx(p).await?;`, so an error from `Live::tree`
    (TREE_CONNECT, `client.rs:55`) returns before run's status checks. Only
    those checks kill the connection on `USER_SESSION_DELETED` /
    `NETWORK_SESSION_EXPIRED` (`client.rs:379-389`) and retry.
  - The share's `OnceCell` stays empty, so the next operation repeats the
    failing TREE_CONNECT on the same live connection.
- **What happens:** the server expires or deletes the session. The next
  operation that needs a tree connect gets `NETWORK_SESSION_EXPIRED` from
  TREE_CONNECT and returns it to the caller. The connection, with its dead
  session, stays in the slot, and every later operation on that share fails
  the same way. Operations on shares already connected on that slot do kill
  and reconnect, so recovery depends on unrelated traffic.
- **Evidence:** `specs/tla/MC_find_expiry.cfg` (1 caller). TLC reports
  `Invariant ExpiryRecovers is violated` after 99 distinct states. The trace
  is: `Connect(c1)` → `ExpireSession` → `TreeConnect(c1)`, which ends with
  `res[c1] = "expired"` while `up = TRUE` and `inc = 1`, so the connection
  carrying the expired session is still the live one.
- **Status:** fixed. `Live::tree` (`crates/fsfast-smb/src/client.rs`) now
  kills the connection when TREE_CONNECT or the VNI ioctl reports
  `USER_SESSION_DELETED` / `NETWORK_SESSION_EXPIRED`, so this applies to every
  caller (`Client::ctx`, `ctx_pair`, `run`). `Client::run` also retries such a
  `ctx` error (within its 3 attempts) on a fresh connection, as it already did
  for an expiry reported to a later request. Regression test:
  `fsfast-smb` `tests::session_expiry_at_tree_connect_kills_the_connection_and_retries`
  (`crates/fsfast-smb/src/tests.rs`), which failed before the fix with the
  connection still alive and the raw `STATUS_NETWORK_SESSION_EXPIRED`
  returned. Model: `TreeConnect` in `specs/tla/SmbConnection.tla` now does
  `Kill` + `RetryOr`; `MC_find_expiry` passes (348 distinct states) and its
  `run_tlc.sh` expectation is `pass`; `MC_faults`, `MC_core` and
  `MC_liveness` still pass.
  Independent verification: removing the whole fix makes the test fail
  (connection not killed). The test's original retry check (`kind ==
  ConnectionFailed`) could not catch a missing retry, because
  `NETWORK_SESSION_EXPIRED` itself maps to `ConnectionFailed`. With only the
  `run` retry removed, the test still passed. It now also asserts that the
  returned error is not the raw expiry status. With that check, removing only
  the retry makes it fail too.

### V-TLA-003: `drop_tree` by share name forgets a newer tree connect

- **Severity:** low. One TREE_CONNECT leaks until LOGOFF or disconnect, and
  an extra TREE_CONNECT is sent. `Client::close` only disconnects the trees
  in the map.
- **Affected code:**
  - `crates/fsfast-smb/src/client.rs:72-73`: `Live::drop_tree` removes
    `trees[share]` whatever tree it holds now.
  - `crates/fsfast-smb/src/client.rs:385`: `Client::run` calls it for every
    `NETWORK_NAME_DELETED`, including a stale one that answers a request sent
    on an older TreeId.
- **What happens:** two operations use tree T1 when the server disconnects
  it. The first gets `NETWORK_NAME_DELETED`, drops T1 and connects T2. The
  second (still on T1) then gets its `NETWORK_NAME_DELETED`, drops T2 from
  the map and connects T3. The server keeps T2 connected, and nothing will
  ever disconnect it.
- **Evidence:** `specs/tla/MC_find_tree_leak.cfg`. TLC reports
  `Invariant NoLeakedTrees is violated` after 41,709 distinct states. In the
  31-state trace, `TreeDelete(T1)` happens with both CREATEs in flight on T1.
  `CrResult(c1)` sets `treeMap` from T1 to none, and `TreeConnect(c1)`
  connects T2. Later, `CrResult(c2)` (stale `NAMEDEL`) sets `treeMap` from T2
  to none, and `TreeConnect(c2)` connects T3. At quiescence,
  `srvTrees = {T2, T3}` and `treeMap = T3`.
- **Status:** fixed. `Live::drop_tree(share, tree)`
  (`crates/fsfast-smb/src/client.rs`) now removes the map entry only while it
  still holds the very tree (`Arc::ptr_eq`) the failing request used;
  `Client::run` passes the attempt's `ctx.tree`. A stale
  `NETWORK_NAME_DELETED` leaves a newer tree (or a tree connect still in
  progress) in place, and the retry uses it. Regression test (it failed
  before the fix with "the stale NETWORK_NAME_DELETED dropped tree 2 and sent
  TREE_CONNECT (tree 2 leaks)"):
  `fsfast-smb` `tests::stale_name_deleted_keeps_the_newer_tree`. The model's
  `CrResult` NAMEDEL branch now clears `treeMap` only when it equals
  `cctx[c]`; `MC_find_tree_leak` passes (31,208 distinct states) and its
  `run_tlc.sh` expectation is flipped to `pass`.

### V-TLA-004: a CLOSE that goes async is CANCELled once nobody waits for it

- **Severity:** low and theoretical with Samba. It needs a server that
  answers CLOSE with `STATUS_PENDING` and honours a CANCEL of it. When it
  happens, the handle leaks.
- **Affected code:**
  - `crates/fsfast-smb/src/conn.rs:825-834`: `on_message` CANCELs every
    request whose interim response arrives after its caller left.
  - `crates/fsfast-smb/src/conn.rs:1089` (`abandon`): CANCELs on drop.
  - Background CLOSEs (`ops::close_detached`, `ops.rs:294`, and
    `Shared::close_orphan`, `conn.rs:873`) drop their `Response` at once, so
    they are always "abandoned". A `close()` dropped after its CLOSE was sent
    is abandoned too.
- **What happens:** the background CLOSE gets an interim response. The
  reader sends CANCEL, the server cancels the CLOSE, and the handle stays
  open. CANCEL is meant for operations whose result nobody wants, but a CLOSE
  must complete even when nobody waits for its answer.
- **Evidence:** `specs/tla/MC_find_cancel_close.cfg`
  (`InterimCmds = {"CLOSE"}`). TLC reports
  `Invariant NoLeakedHandles is violated` after 3,920 distinct states. The
  22-state trace:
  1. c2's CREATE succeeds and is delivered.
  2. `Drop(c2)` triggers `close_orphan`, adding background CLOSE task F2.
  3. The server sends an interim for the CLOSE, which puts it in
     `cancelQ = {3}`. The CANCEL is sent and the server replies
     `STATUS_CANCELLED`.
  4. At quiescence, `srvFids = {F2}`.
- **Status:** fixed. `Pending` now carries `no_cancel`, set for every CLOSE
  message when it is sent (`Shared::send_inner`). Neither `on_message`
  (interim of an abandoned request) nor `abandon` CANCELs such a request; its
  final response is discarded as before. Regression test (it failed before
  the fix with "an orphaned async CLOSE must not be CANCELled"):
  `crates/fsfast-smb/src/tests.rs::abandoned_async_close_is_never_cancelled`.
  It covers both paths: a CLOSE abandoned before its interim (the
  background-CLOSE case) and one dropped after its interim. The model has the
  same rule (`NoCancel` / `CanCancel` in `specs/tla/SmbConnection.tla`).
  `MC_find_cancel_close` now passes (2,948 distinct states), and its
  expectation in `specs/tla/run_tlc.sh` is now `pass`.

## Supply-chain track (cargo-deny / cargo-audit, docs/verification/supply-chain.md)

### V-SC-001: vulnerable and yanked dependency versions in Cargo.lock

- **Severity:** medium (dependency advisories; none in fsfast's own code).
  RUSTSEC-2026-0650 (serde_json stack overflow on untrusted input) is
  reachable: the GCS backend parses server JSON with serde_json.
  RUSTSEC-2026-0620 (curve25519-dalek AVX-512 scalar multiplication) and
  RUSTSEC-2026-0662 (p521 key leak via prehash signing) sit in the SFTP
  backend's russh key exchange and host-key paths.
- **Affected file:** `Cargo.lock` (also the git-ignored `fuzz/Cargo.lock`):
  curve25519-dalek 5.0.0, p521 0.14.0, serde_json 1.0.154 (3 advisories),
  plus yanked ecdsa 0.17.0, pin-project-lite 0.2.18 and serde/serde_core/
  serde_derive 1.0.229.
- **Evidence:** `cargo audit` on the original lock reported
  `error: 5 vulnerabilities found!` and `7 allowed warnings` (1 unmaintained
  crate, 6 yanked). `cargo deny check` reported the same advisories and
  yanked crates.
- **Status:** fixed in the Build phase. These are lockfile-only patch updates
  (`cargo update -p <crate> --precise ...`): 8 version bumps, a 16-line
  `Cargo.lock` diff, and no manifest change. Afterwards `cargo audit` exits 0
  and `cargo deny check` reports `advisories ok, bans ok, licenses ok,
  sources ok`. The full no-services workspace test run (instrumented,
  `cargo llvm-cov --workspace --exclude fsfast-sim --locked`) passed on the
  updated lock. The daily supply-chain workflow guards against regressions.

### V-SC-002: chrono is unmaintained (RUSTSEC-2026-0543), no fix available

- **Severity:** low. chrono is a transitive dependency only
  (russh -> russh-util), fsfast does not call it, and no vulnerability is
  reported against it.
- **Affected file:** `Cargo.lock` (chrono 0.4.45).
- **Evidence:** `cargo audit` reports
  `Warning: unmaintained ... chrono is unmaintained ... No fixed upgrade is available!`
- **Status:** not a bug (Fix phase review, 2026-12-10). No code change.
  Reasoning: chrono is not a code defect in fsfast, and it is not even
  compiled into any fsfast build. `russh-util` 0.52.0 declares it only under
  `[target.'cfg(target_arch = "wasm32")'.dependencies.chrono]`. Evidence:
  `cargo tree -i chrono --offline` (host target) prints "nothing to print";
  only `cargo tree -i chrono --target all` shows the path
  chrono -> russh-util -> russh -> fsfast-sftp. It appears in `Cargo.lock`
  because lockfiles cover all targets, which is why `cargo audit` (lockfile
  based) reports it. fsfast does not target wasm32, so no shipped binary or
  wheel contains chrono, and the advisory is "unmaintained", not a
  vulnerability. There is nothing to reproduce with a failing test. The
  existing justified ignores in `deny.toml` and `.cargo/audit.toml` stay as
  the correct handling. Revisit if fsfast ever targets wasm32 or russh-util
  makes chrono a non-wasm dependency.

## Mutation-testing track (cargo-mutants, docs/verification/mutants.md)

### V-MUT-001: `parse_size` accepts exactly 2^64 bytes in fractional form and saturates it

- **Severity:** low. The only caller is the `FSFAST_MEMORY_BUDGET` override.
  An absurd value is clamped to the semaphore maximum either way, but the
  same quantity is rejected or accepted depending on how it is spelled.
- **Affected code:** `crates/fsfast-engine/src/budget.rs:386`,
  `if !b.is_finite() || b < 0.0 || b > u64::MAX as f64`. `u64::MAX as f64`
  rounds up to 2^64, so `b == 2^64` passes the check, and `b as u64`
  saturates to `u64::MAX`. The integer path (`checked_mul`) rejects the
  same value.
- **Evidence:** the surviving mutant `budget.rs:386:43: replace > with >= in
  parse_size` led to this probe (a temporary test, since removed):
  `parse_size("18446744073709551616.0") = Ok(18446744073709551615)` but
  `parse_size("18446744073709551616") = Err(invalid size)`, and
  `parse_size("16777216.0t") = Ok(18446744073709551615)` but
  `parse_size("16777216t") = Err(invalid size)`.
- **Status:** fixed. The bound is now `b >= u64::MAX as f64`
  (`crates/fsfast-engine/src/budget.rs`, `parse_size`), so 2^64 is rejected
  in every spelling, matching the integer path. Regression test:
  `fsfast-engine` `budget::tests::parse_size_rejects_two_pow_64_in_every_spelling`
  (failed before the fix with `18446744073709551616.0 =
  Ok(18446744073709551615)`, passes after; it also checks that
  `16777215t`/`16777215.0t` still parse). This also kills mutant
  `budget.rs:386:43`.
- **Independent review (2026-12-10):** confirmed by re-running the probe
  against the current tree: `parse_size("18446744073709551616.0")` and
  `parse_size("16777216.0t")` return `Ok(18446744073709551615)`, while
  `parse_size("18446744073709551616")` and `parse_size("16777216t")` return
  `Err(InvalidInput "invalid size ...")`.

## Coverage track

No product defects found. Coverage gaps are listed in
docs/verification/coverage.md.

## Kani track, SMB2 (`crates/fsfast-smb-proto`, docs/verification/kani.md "SMB2")

Within the bounds, Kani found no panic, overflow or out-of-bounds access in
any verified decoder on the 64-bit target. The entries below are
allocation/canonicality observations and verification gaps.

### V-KANI-SMB-001: decompression pre-allocates up to the 16 MiB frame limit from a header field

- **Severity:** low.
- **Location:** `crates/fsfast-smb-proto/src/crypto/compression.rs:143`
  (`BytesMut::with_capacity(size)`).
- **Evidence:** `compression_size_guard` proves that every
  `OriginalCompressedSegmentSize` above `MAX_TRANSPORT_FRAME_LEN` is
  rejected before allocating. Below that limit, the allocation is the
  announced size, not the payload size. A 24-byte frame from a malicious
  server can make the client reserve 16 MiB per message. That is bounded
  by a documented constant (property (b) holds), but it is not bounded by
  the input length.
- **Status:** fixed. `decompress` now reserves
  `CompressionTransform::initial_capacity()`: the announced size capped by
  what the payloads can produce (their length for `NONE`/unsupported
  algorithms, the repetition count for `Pattern_V1`). Valid messages still
  get one exact allocation; the 24-byte frame announcing 16 MiB now
  reserves 8 bytes and fails with "decompressed size does not match the
  header".
  Since F-fuzz-007 (docs/dst/findings.md) `checked_size` takes its place: a
  frame whose sizes disagree is refused before anything is reserved.
  - Test: `crypto::compression::tests::decompress_reservation_bounded_by_input`
    (failed before the fix with `16777215`, the full reservation; passes
    after).
  - Kani: `kani_proofs::crypto::compression_reservation_bounded` (fully
    symbolic `u32` size) verifies, as do `compression_size_guard` and
    `compression_decompress_{unchained,chained}`
    (`cargo kani -p fsfast-smb-proto -Z stubbing --harness ...`: 4 of 4
    harnesses verified).

### V-KANI-SMB-002: compound NextCommand 8-byte alignment is not enforced

- **Severity:** info.
- **Location:** `crates/fsfast-smb-proto/src/compound.rs:132-141`.
- **Evidence:** `compound_split` proves that every `NextCommand` in
  `HEADER_LEN..=rest.len()` is accepted, aligned or not. [MS-SMB2] §3.2.5.1
  requires 8-byte alignment. Members stay in bounds either way, so this is
  leniency, not a memory-safety issue.
- **Status:** not a bug (reviewed in the Fix phase; no code changed).
- **Reasoning:**
  - [MS-SMB2] §2.2.1 puts the 8-byte alignment MUST on the *sender*
    ("the offset ... to the start of the subsequent 8-byte aligned SMB2
    header"). The receiver-side rule that rejects a misaligned NextCommand
    (STATUS_INVALID_PARAMETER) is in the server's request processing. The
    client's compound-response handling has no such check. We build
    requests with `CompoundBuilder::finish`, which always pads to 8 (unit
    tests and the doctest check this), so the sender side is met.
  - Behaviour parity: the reference client, smbprotocol
    (`.venv/lib/python3.13/site-packages/smbprotocol/connection.py:1385-1390`),
    splits responses on `next_command` with no alignment check. The Linux
    cifs client checks only the bounds, not the alignment. fsfast's check
    (`HEADER_LEN <= next <= rest.len()`) is already stricter than
    smbprotocol's.
  - Making it strict would hurt and help nothing. `split_compound` errors are
    fatal in `crates/fsfast-smb/src/conn.rs:747-755` (`self.fail(...)` tears
    down the whole connection and every in-flight request). A non-conforming
    server that packs members unpadded would go from working to unusable.
    Memory safety does not depend on alignment (the `compound_split` harness
    proves that members stay in bounds), and signing covers each member's
    exact bytes, so verification is unaffected.
  - The leniency is deliberate. The `compound_split` harness explores every
    NextCommand value, unaligned ones included, and proves that members stay
    in bounds.

### V-KANI-SMB-003: the DER reader accepts non-minimal long-form lengths

- **Severity:** info.
- **Location:** `crates/fsfast-smb-proto/src/auth/der.rs:231-245`.
- **Evidence:** `der_read` accepts `81 05` and `82 00 05` for the same
  5-byte length, which DER forbids (BER-style leniency). Because of this,
  `encode(decode(b)) == b` holds only for minimally encoded input, and the
  round-trip harness `rt_der_tlv` proves the encode-then-decode direction
  only.
- **Status:** not a bug (Fix phase review, no code change). The observed
  behaviour is accurate, but it is deliberate BER-style leniency on the
  *decode* side, and it matches the reference implementation:
  - Reference parity: smbprotocol does SPNEGO through pyspnego, whose
    `spnego/_asn1.py::unpack_asn1` (installed in
    `.venv/lib/python3.13/site-packages/spnego/_asn1.py`, ~lines 444-454)
    folds the long-form length octets with no check for leading zeros or a
    long form under 0x80. That means it accepts both `81 05` and `82 00 05`,
    exactly as `DerReader::read` does. If we rejected them, an
    fsfast `storage_options` setup that works with fsspec's smb backend
    could fail against a peer (some GSS/Kerberos stacks emit non-minimal
    lengths).
  - No security or canonicalisation impact: `DerReader` only parses tokens
    received from the server. Every slice it returns (`Tlv::content`,
    `Tlv::raw`) points at the original input bytes. Nothing is re-encoded
    and then compared or MACed (the mechListMIC is computed over the
    client's own encoded mechTypes). Truncation and overflow are still
    rejected: the length has at most 4 octets and `p + len` goes through
    `checked_add`, and the `der_read` harness proves this.
  - All encoding goes through `put_length`, which always emits the minimal
    form (unit test `auth::der::tests::lengths`). So everything fsfast
    *sends* is valid DER. Only the decode-then-encode round trip
    `encode(decode(b)) == b` is limited to minimal input, and that is a
    property of the harness's specification, not a defect. `rt_der_tlv`
    correctly proves the encode-then-decode direction.

### V-KANI-SMB-004: unchecked `pos += next` in four chain walkers (32-bit targets)

- **Severity:** medium on 32-bit targets; not applicable on 64-bit.
- **Location:**
  - `crates/fsfast-smb-proto/src/fscc/info.rs:667` (FILE_STREAM_INFORMATION)
  - `crates/fsfast-smb-proto/src/msg/ioctl.rs:836` (NETWORK_INTERFACE_INFO)
  - `crates/fsfast-smb-proto/src/msg/create.rs:522` (create contexts)
  - `crates/fsfast-smb-proto/src/msg/notify.rs:153` (FILE_NOTIFY_INFORMATION)
- **Evidence:** `next` is a wire `u32` converted to `usize`. On 64-bit,
  `pos + next` cannot overflow: `pos` is at most the buffer length, and
  Kani proves that the walk ends with an error when `pos` passes the end.
  On a 32-bit target, `pos + next` can wrap: the walk revisits earlier
  offsets and can loop forever, or panics in debug builds. The directory
  iterator (`fscc/dir.rs`) already uses `checked_add`.
- **Status:** fixed. The four walkers now advance through a shared helper,
  `wire::next_entry_pos(pos, next, what)`, which uses `pos.checked_add(next)`
  and returns `Malformed { reason: "NextEntryOffset out of range" }` on
  overflow (the `next < min` checks are unchanged). Regression test:
  `wire::tests::next_entry_pos_rejects_overflow`. It was written first
  against a helper with the old `pos + next` semantics and failed with an
  overflow panic at `wire.rs` (`cargo test -p fsfast-smb-proto --lib
  next_entry_pos`); after the fix it passes. A 32-bit end-to-end test is not
  possible on the x86_64 CI host (no 32-bit target installed), so the
  helper's behaviour is pinned instead by the unit test at the `usize::MAX`
  boundary and by a new Kani harness over the full `usize` range,
  `wire::kani_next_entry_pos::next_entry_pos_never_wraps` (no overflow; `Ok`
  is the exact sum; overflow is a malformed error; both covers satisfied).
  Re-verified with `cargo kani -p fsfast-smb-proto -Z stubbing --harness
  next_entry_pos_never_wraps --harness file_stream_chain --harness
  notify_information_chain --harness network_interfaces --harness
  create_context_chain`: 5 of 5 harnesses verified, all covers satisfied.
- **Review (independent, confirmed by reading the code):** a concrete
  cycle on a 32-bit `usize`, FILE_STREAM_INFORMATION (`info.rs:646-667`):
  entry at offset 0 with `NextEntryOffset = 24`, entry at offset 24 with
  `NextEntryOffset = 0xFFFF_FFE8` (2^32 - 24, which passes the `next < 24`
  check). `24 + 0xFFFF_FFE8` wraps to 0, `buf.get(0..)` succeeds, and the
  loop alternates between the two entries forever, pushing a `StreamEntry`
  each time: unbounded memory growth in release builds, an overflow panic
  in debug builds, from a 48-byte server reply. The same shape applies to
  the other three walkers (minimum `next` 152, 16 and 12). No 32-bit target
  is built in CI or packaged today, so the practical impact is currently
  nil; the severity stands for any 32-bit build.

### V-KANI-SMB-005: `DfsReferralResponse::decode` is not machine-verified

- **Severity:** info (verification gap).
- **Location:** `crates/fsfast-smb-proto/src/msg/ioctl.rs:672-760`.
- **Evidence:** every harness formulation passed 6.5 GB within three
  minutes. That included 24 bytes split by entry version, concrete
  count/version/flags bytes, and models for `decode_utf16z`,
  `decode_utf16le`, `Bytes::drop` and `Vec::with_capacity`. Reviewed
  manually: pre-allocations are clamped to 64, entry size is at least 8,
  string offsets go through `decode_utf16z` (proven for every offset by
  `wire::utf16z_decode`), and the name-list offset grows by at least 2 per
  name. Unit tests and proptests cover it.
- **Status:** open.

### V-KANI-SMB-006: the SPNEGO NegTokenInit / NegTokenResp field decoders are not machine-verified

- **Severity:** info (verification gap).
- **Location:** `crates/fsfast-smb-proto/src/auth/spnego.rs:137-174`,
  `264-284`.
- **Evidence:** split by first byte, with the other choice modelled and
  `to_vec` replaced by an empty `Vec`, these passed 6.5 GB even on 6
  symbolic bytes, and the NegTokenResp round trip ran past 6 minutes.
  The GSS wrapper and the choice dispatch are proven (`spnego_gss_token`,
  `spnego_token_other`), and so is every TLV read they make
  (`der_read`). Covered by the Samba integration tests and proptests.
- **Review (independent):** reproduced. A direct in-module harness on
  `NegTokenResp::decode_seq` with only 5 symbolic bytes (no stubs) ended
  after 111 s with the unwinding assertions in status ERROR at unwind 5,
  and CBMC exited with status 6 (out of memory under a 6.8 GB cap) at
  unwind 7. Panic freedom rests on review: every read goes through the
  proven `DerReader`, the only arithmetic is the proven
  `decode_small_uint`, and `to_vec` copies in-bounds slices.
- **Status:** open.

### V-KANI-SMB-007: strict UTF-16 decoding of symbolic text is not machine-verified

- **Severity:** info (verification gap).
- **Location:** `crates/fsfast-smb-proto/src/wire.rs:229-236`
  (`decode_utf16le`).
- **Evidence:** every harness that builds a `String` from symbolic
  characters passed 6.5 GB within 30 to 40 seconds. That includes
  `decode_utf16le` on one 2-byte code unit, a UTF-16 round trip of one
  BMP `char`, and info-class round trips with one symbolic ASCII
  character. Composite harnesses use an over-approximating model, and
  round trips use the concrete name "a". The lossy variant is proven on
  3 bytes (`wire::utf16_decode_lossy`). The function is a thin wrapper
  over `char::decode_utf16` and `collect`, covered by
  `wire::tests::utf16_round_trip`.
- **Status:** open.
