# TLA+ model of the SMB connection lifecycle

`specs/tla/SmbConnection.tla` models how **crates/fsfast-smb behaves**: its
credits, MessageIds, async operations, cancellation, reconnects and handle
cleanup. It follows the code, not [MS-SMB2]. Wherever the model and the
protocol's intent disagree, that is recorded as a finding
(`docs/verification/findings.md`, `V-TLA-NNN`).

TLC model-checks the model in small configurations. **Trace validation**
also checks it against real executions: the code emits structured `tracing`
events, and every recorded connection must be a behaviour of the model.

| File | Purpose |
|---|---|
| `specs/tla/SmbConnection.tla` | The model: connection core, pool, callers, server, environment faults, properties |
| `specs/tla/MC_SmbConnection.tla` | TLC wrapper: model values `c1..c3`, symmetry set `CallerSym` |
| `specs/tla/MC_*.cfg` | TLC configurations (see "Results") |
| `specs/tla/run_tlc.sh` | Runs the configurations and compares each result with its expectation |
| `specs/tla/TraceSmbConnection.tla` | Trace-validation spec (`TraceNext` constrains the core actions to logged events) |
| `specs/tla/trace/check_traces.py` | Records traces (mock-server tests, live Samba), converts them to TLA+, runs TLC |
| `crates/fsfast-smb/src/conn.rs` (`tla_event!`) | The trace hook: `tracing` events at target `fsfast_smb::tla` |
| `crates/fsfast-smb/tests/common/tla_trace.rs` | JSON-lines test subscriber (enabled by `FSFAST_TLA_TRACE`) |
| `crates/fsfast-smb/tests/tla_trace.rs` | Live Samba trace run (gated on `FSFAST_TEST_SMB_HOST` + `FSFAST_TLA_TRACE`) |
| `.github/workflows/tla.yml` | CI: TLC configurations plus mock-server trace validation |

## How to run

You need Java 11 or later and `tla2tools.jar` v1.7.4, TLC 2.19
(sha256 `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`,
default location `~/.local/share/tla/tla2tools.jar`, or set
`TLA2TOOLS_JAR`).

The pin was v1.8.0 until 2026-12-11. Upstream's v1.8.0 release asset is
rebuilt in place (its sha256 changed from `28db9aef…` to `f2f243b0…` with
no new tag), so a checksum pin on it breaks without warning. v1.7.4 is a
fixed release. Every configuration gives the same result and the same
distinct-state counts under both versions, and the trace checker accepts
the same 31 traces. TLC 2.19 has no `-noGenerateSpecTE` option, so the
scripts no longer pass it; error-trace files TLC writes on a violation are
git-ignored.

```sh
specs/tla/run_tlc.sh                      # every configuration (about 5 min with 2 workers)
specs/tla/run_tlc.sh MC_core              # one configuration
TLC_WORKERS=4 TLC_HEAP=6g specs/tla/run_tlc.sh

specs/tla/trace/check_traces.py --mock    # record and check the mock-server unit tests' traces
eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
specs/tla/trace/check_traces.py --mock --live   # plus a live Samba run (both shares)
specs/tla/trace/check_traces.py log.jsonl       # check an existing log
specs/tla/trace/check_traces.py --strict-avail log.jsonl  # exact credit match (traces without credit waits)
```

To record a trace from any run, set `FSFAST_TLA_TRACE=/path/log.jsonl`.
This works for the mock-server unit tests (`cargo test -p fsfast-smb --lib`)
and for `tests/tla_trace.rs`. Any other program can do the same by
installing a subscriber that keeps target `fsfast_smb::tla`.

`run_tlc.sh` puts TLC's state files under `$TMPDIR`. The larger
configurations write a few hundred MB there.

## What is modelled

**Connection core** (`credits.rs`, `conn.rs` `Shared`): these variables
belong to the current connection incarnation.

| Variable | Meaning |
|---|---|
| `avail` | Free permits of the credit semaphore |
| `outstanding` | Charges not yet settled |
| `nextMid` | `Credits::next_mid` |
| `pend` | `Shared::pending`, keyed by MessageId. Each entry has `charge`, `settled`, `async` (AsyncId known), `cancelled`, `waiting` (the caller's oneshot is still alive) and `kind` |
| `cancelQ` | CANCELs decided but not yet queued |

The core actions are written as separate operators (`CoreCommitChain`,
`CoreRecvInterim`, `CoreRecvFinal`, `CoreRecvUnknown`, `CoreAbandon`,
`CoreEmitCancel`, `CoreFail`), so the trace checker drives exactly the same
actions as the model checker:

- **Credit accounting.**
  - A request needs `max(1, CreditCharge)` permits. A compound chain takes
    the sum of its charges in one acquire.
  - `commit` consumes the permits and takes that many consecutive
    MessageIds.
  - The first response, interim or final, settles the charge exactly once.
  - Every response, interim, final or for an unknown MessageId, adds its
    `CreditResponse`.
  - A request waits for credits while `avail < charge`. The acquire fails
    with `Throttled` (NotSent) when `charge > window` and nothing is
    outstanding. It fails with ConnectionFailed (NotSent) once the
    connection is dead.
  - A READ's charge is fixed by `credit_limited` (`min(want, max(1,
    window/2))`) before the acquire.
- **MessageIds.** They come from `next_mid` and are never reused on a
  connection. CANCEL reuses its target's MessageId with no charge.
- **Async operations.**
  - An interim `STATUS_PENDING` records the AsyncId.
  - Dropping a `Response` (`abandon`) forgets the caller and CANCELs if the
    AsyncId is known.
  - An interim that arrives after the caller left triggers the reader's
    auto-CANCEL.
  - The final response is delivered to the caller's mailbox. A CREATE that
    succeeds for nobody is closed (`close_orphan`).
- **Connection loss** (`Shared::fail`): the connection becomes dead, every
  waiting caller gets ConnectionFailed, the semaphore closes, and the server
  drops the connection's handles, trees and async requests.

**Pool and callers** (`client.rs`, `lib.rs`, `handle.rs`). Each caller is one
`read_via_handle`:

1. `Client::run(open, idempotent)` goes through `live_in`, which reconnects
   lazily (bounded by `MaxInc`; it gives up when the budget is spent), then
   `Live::tree` (TREE_CONNECT on first use), then CREATE. Up to `MaxAttempts`
   (3) attempts follow run's retry rule:
   - retry on NotSent, `NETWORK_NAME_DELETED` (`drop_tree`, only if the map still holds the request's tree),
     `NETWORK_SESSION_EXPIRED` (`kill` the connection, then reconnect), and
     ConnectionFailed for idempotent operations;
   - errors from `ctx()` itself are returned at once.
2. `SmbReadHandle::read_at` sends one READ. There is no retry, because
   handles do not use `run`.
3. `SmbReadHandle::close`: `closed.swap(true)` comes first, then the credit
   acquire, CLOSE and the wait.

A caller's future may be dropped (`Drop`, bounded by `MaxDrops`) only where
it can be suspended:

- while connecting;
- while waiting for a response;
- in a credit acquire, which suspends only while the connection is alive and
  credits are short.

Dropping runs `Response::drop` (abandon, or `close_orphan` for a delivered
CREATE) and `SmbReadHandle::drop` (`close_detached` unless `closed` is set or
the connection is dead). Background CLOSEs (`bg`) are spawned `send`s whose
`Response` is dropped at once.

**Server and environment.**

- The server answers each request once, optionally after an interim
  (commands in `InterimCmds`). Each answer grants a value from `Grants`.
  CANCEL ends a pending async request with `STATUS_CANCELLED` and is ignored
  otherwise.
- An expired session refuses everything except CLOSE ([MS-SMB2] 3.3.5.2.9).
- A deleted tree refuses requests on it and closes its handles.
- The environment injects these faults, none of them fair:
  - connection loss (`MaxDisc`);
  - session expiry (`MaxExp`);
  - a server-side tree disconnect (`MaxTreeDel`);
  - dropped caller futures (`MaxDrops`).

**Identifiers.** FileIds and TreeIds are records tagged with their
connection incarnation (`inc`). The SessionId is implied by `inc`. This
makes "an identifier from a previous incarnation" checkable.

### Abstractions and their justification

- **One slot and one share.** Slots are independent connections
  (`client.rs`). Their interaction is through the shared `Stats` only.
- **The handshake is atomic** (NEGOTIATE, SESSION_SETUP), and so is
  TREE_CONNECT. Neither consumes model MessageIds or credits. The window
  after the handshake is `InitCredits`. The trace checker covers the real
  handshake: live traces start at MessageId 0 with one credit.
- **Signing and encryption** are reduced to "session keys present", implied
  by `up`. Bad signatures and failed decryption are connection failures, so
  `Disconnect` covers them.
- **Keepalive and `request_timeout` are off.** This is the default for
  `request_timeout`. Keepalive only probes silent connections and fails them,
  which is again `Disconnect`.
- **Every model frame is a single request.** Compound chains are covered by
  the trace checker: `CoreCommitChain` takes a sequence of charges, and
  traces contain chains of up to 5 messages.
- **The credit semaphore is not FIFO in the model.** That is a superset of
  the code's behaviours for safety. For liveness, commits get strong
  fairness. tokio hands permits to a queued waiter inside `add_permits`; the
  model's commit is atomic with the acquire instead. The trace checker
  accounts for the difference (see below), and so does observation O-2.
- **Only `SmbReadHandle` is modelled.** `SmbWriteHandle`'s close/abort have
  the same `closed`-before-CLOSE pattern; V-TLA-001 names both.
- **No durable handles.** fsfast-smb requests no durable or persistent
  handles. Every handle is bound to the `Live` (connection incarnation) its
  `Ctx` pins, and connection loss invalidates it. Handles are never reopened
  and never retargeted to a new connection. The model checks this with
  `NoStaleIds`.

## Properties

| Property | Kind | Meaning |
|---|---|---|
| `CreditsOK` | invariant | Credits never go negative. While connected, `avail = granted - nextMid`, `outstanding ≤ granted`, the client never counts more credits than the server granted, and every unsettled charge is covered by `outstanding` |
| `OutstandingExact` | invariant | `outstanding` equals the sum of the unsettled pending charges |
| `MidsOK` | invariant | Every request in flight lies below `next_mid` and inside the window the server granted (so nothing is sent with insufficient credits). MessageId ranges of live requests never overlap |
| `MidMonotonic` | action property | Within one incarnation `next_mid` never decreases. With `MidsOK`, MessageIds are never reused |
| `NoStaleIds` | invariant | No request carries a TreeId, FileId or SessionId from another connection incarnation |
| `CancelOK` | invariant | A CANCEL is only decided for a request that went async and whose caller is gone (a cancelled outcome is never reported to a caller). A CANCEL on the wire targets a request that is async on the server, already answered, or no longer pending |
| `Safety` | invariant | `TypeOK ∧ CreditsOK ∧ OutstandingExact ∧ MidsOK ∧ NoStaleIds ∧ CancelOK` |
| `NoLeakedHandles` | invariant | At quiescence (all callers done, nothing in flight) the server has no open handles |
| `NoLeakedTrees` | invariant | At quiescence on a live connection, the server's tree connects ⊆ the client's tree map |
| `ExpiryRecovers` | invariant | An operation that failed because the session expired has caused that connection to be discarded |
| `AllFinish` | liveness | Every operation eventually ends: success, error, or dropped |
| `PendingDrains` | liveness | Eventually the pending table and the background CLOSEs stay empty |

The liveness properties are checked under `FairSpec`:

- weak fairness for caller steps, server steps and client I/O;
- strong fairness for credit commits.

Environment faults are not fair. Deadlock checking is on. Only a quiescent
state may stutter (`Terminated`), so a request that waits forever shows up
as a deadlock.

## Results

TLC (tla2tools.jar v1.8.0, build banner 2026.12.06; re-checked with v1.7.4 on 2026-12-11 with identical counts) ran on this machine with `-workers 2`. "Expected"
is what `run_tlc.sh` enforces.

| Config | Scope | Expected | Result | Distinct states | Time |
|---|---|---|---|---|---|
| MC_find_close_leak | 2 callers, 1 initial credit, 1 drop | pass NoLeakedHandles (V-TLA-001, fixed; violated before the fix) | pass | 147,290 | 5s |
| MC_find_expiry | 1 caller, 2 incarnations, 1 expiry | pass ExpiryRecovers (V-TLA-002, fixed; violated before the fix) | pass | 348 | 1s |
| MC_find_tree_leak | 2 callers, 1 tree delete, open+close only | pass NoLeakedTrees (V-TLA-003, fixed; violated before the fix) | pass | 31,208 | 3s |
| MC_find_cancel_close | 2 callers, interim CLOSE, open+close only | pass (V-TLA-004 fixed; was: violates NoLeakedHandles) | pass | 2,948 | 2s |
| MC_starve | 2 callers, grants {0,1} (credit starvation) | pass Safety | pass | 246,046 | 8s |
| MC_faults | 2 callers, 2 incarnations, 1 disconnect, 1 expiry | pass Safety, NoLeakedHandles, NoLeakedTrees | pass | 1,173,036 (1,072,219 before the V-TLA-002 model fix) | 38s |
| MC_liveness | FairSpec, 2 callers, 1 credit, 2 incarnations, 1 disconnect | pass Safety, AllFinish, PendingDrains | pass | 367,252 (347,876 before the V-TLA-001 model fix) | 151s |
| MC_core | 2 callers, 2 credits, interim CREATE+READ, 1 drop | pass Safety, NoLeakedHandles, MidMonotonic | pass | 253,068 | 8s |
| MC_window | 2 callers, grants {1,2}, read charge 4 | pass Safety, NoLeakedHandles | pass | 1,483,507 | 38s |
| MC_three | 3 callers, interim CREATE | pass Safety, NoLeakedHandles | pass | 1,295,911 | 40s |
| MC_window3 | 3 callers, grants {1,2}, read charge 4, no interims (added in review) | pass Safety, NoLeakedHandles | pass | 1,666,432 | 44s |

The finding configurations reproduce their counterexamples in seconds. The
traces are in `docs/verification/findings.md`.
With `-workers 2` a violating run stops wherever the first worker hits the
violation, so the distinct-state counts of the `MC_find_*` configurations
vary a little from run to run (review re-run: 43,368 / 41 / 41,280 / 3,924).

### Mutation checks (review)

An independent review planted bugs in a copy of `SmbConnection.tla` and
checked that TLC catches each one (none of these edits is in the tree):

| Planted bug | Config | Result |
|---|---|---|
| `nextMid` not advanced on commit (MessageId reuse) | MC_core | Safety violated (MidsOK/CreditsOK) |
| `nextMid` advanced by 1 instead of the CreditCharge | MC_window | Safety violated |
| READ sent on a handle of an old incarnation (guard `up` instead of `Alive(hnd.inc)`) | MC_faults | Safety violated (NoStaleIds) |
| background CLOSE sent after a reconnect with the old FileId (guard `up` instead of `Alive(b.inc)`) | MC_liveness | Safety violated (NoStaleIds) |
| interim response does not mark the charge settled (double settle) | MC_core | Safety violated (OutstandingExact) |
| `abandon` CANCELs requests that never went async | MC_core | Safety violated (CancelOK) |
| `close_orphan` never closes the orphaned CREATE | MC_core | NoLeakedHandles violated |
| `Shared::fail` does not wake waiting callers | MC_liveness | deadlock (a caller waits forever) |
| a request may be sent with one credit too few (core and READ guards) | MC_window | **not caught**: with two callers a READ never waits with `0 < avail < charge` |
| same | MC_window3 | Safety violated |

The "too few credits" gap is why `MC_window3` exists: `MC_window` (two
callers) cannot reach the state where a multi-credit READ is short of
credits while others are in flight. The caller guards (`avail >= 1`,
`avail >= rchg`) duplicate the core guard, so a mutation must remove both.

`MC_starve` checks `Safety` only. With zero-credit grants the server can
shrink the window to 0; every later CLOSE then fails with `Throttled` and
`NoLeakedHandles` is violated. That is a non-conforming server ([MS-SMB2]
3.3.1.2: the server must not leave the client with zero credits), not a
client defect, so it is not a finding.

### Trace validation

| Source | Connections | Events | Accepted |
|---|---|---|---|
| Mock-server unit tests (`--mock`, 39 tests) | 25 | 254 | 25 / 25 |
| Live Samba, shares `data` (signing) and `enc` (encryption) (`--live`) | 2 | 313 | 2 / 2 |

`TraceSmbConnection.tla` starts from the logged `start` event: one credit,
MessageId 0. For each event, `TraceNext` requires the corresponding core
action to be enabled with the logged parameters:

- `send`: MessageId = model `nextMid`, using the logged chain charges.
- `recv`: the logged `known` and `interim` flags, and logged
  `settle` = the model's settle.
- `abandon`: logged `cancel` = what the model would decide.
- `cancel`: the CANCEL must have been decided.
- `fail`.

After each step the model's `outstanding` and `nextMid` must equal the
logged values exactly. The logged `avail` must be ≤ the model's free
credits. It may be lower because tokio's `Semaphore::add_permits` assigns
permits straight to a queued `acquire_many` waiter before that waiter's
commit runs, so `available_permits()` drops early. The first mock trace was
rejected for exactly this reason until the checker accounted for it (see
O-2). Over-counting is still rejected. **Under-counting is not**: a client that
loses credits (logged `avail` permanently below the model's) passes the
relaxed check, because it looks like permits assigned to a waiter. The
review added `--strict-avail` (`StrictAvail = TRUE` in the generated
config), which requires equality and catches a seeded "lost credit"
mutation. Strict mode accepts 24 of the 25 mock traces (the one rejected is
a test where requests queue for credits) and both live Samba traces, so use
it for traces without credit waits. The checker also rejects seeded
mutations of real traces:

- a reused MessageId;
- a second settle of the same charge;
- `avail` above what was granted;
- (review) a dropped `recv`, a flipped `abandon` cancel flag, a duplicated
  `cancel`, a changed chain charge, and (with `--strict-avail` only) a lost
  credit.

These are checked by hand with the script, as shown above.

`crates/fsfast-sim` (the DST simulator) has no SMB world, so the traces come
from the mock-server unit tests and the live Samba.

## Findings and observations

The findings are V-TLA-001..004 in `docs/verification/findings.md`:

1. A cancelled `close()`/`abort()` leaks the server handle.
2. A session expiry first seen at TREE_CONNECT is never recovered (fixed: `Live::tree` kills the connection, `Client::run` retries).
3. `drop_tree` by share name forgets a newer tree connect (fixed: it only removes the tree the failing request used).
4. A CLOSE that went async is CANCELled once nobody waits for it.

These observations are code/spec differences that are behaviour, not
defects:

- **O-1. Session expiry means a full reconnect.** [MS-SMB2] 3.2.5.1.6 and
  smbprotocol re-authenticate on the same connection. fsfast-smb instead
  kills the connection (`client.rs:389`), which fails every other request in
  flight on it with ConnectionFailed. Non-idempotent ones surface the error.
  Handles opened on that connection are invalidated (`NoStaleIds` holds:
  they are never reused on the new connection).
- **O-2. The credit window excludes assigned-but-uncommitted permits.**
  `Credits::window()` (`available + outstanding`) does not count permits
  that tokio has assigned to a woken waiter that has not committed yet.
  `max_charge`, `request_for` and the `Throttled` check (`credits.rs`) can
  therefore briefly see a smaller window than the real one. The effects are
  smaller READ/WRITE chunks or a larger CreditRequest. In theory a
  `Throttled` failure could happen if a waiter's 2 s timer fires in that gap
  with nothing outstanding. That is not reproducible in practice and is not
  modelled.
- **O-3. A READ's charge is fixed before the acquire.** If the window
  shrinks in between, which needs a server that grants fewer credits than
  charged, and nothing is outstanding, the READ fails with `Throttled`
  instead of being re-chunked. Handles do not retry. `MC_starve` explores
  zero-credit grants: safety holds, and callers fail with `Throttled`
  instead of hanging.
- **O-4. Requests on handles do not go through `Client::run`.** They have
  no retry and no session-expiry kill. A READ or CLOSE that gets
  `NETWORK_SESSION_EXPIRED` returns the error and leaves the connection in
  place. The next `run` operation on a connected tree kills it.
