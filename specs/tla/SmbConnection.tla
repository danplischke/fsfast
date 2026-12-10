--------------------------- MODULE SmbConnection ---------------------------
(***************************************************************************)
(* The SMB2 client connection lifecycle of crates/fsfast-smb, modelled from *)
(* what the code does (not from what [MS-SMB2] says it should do).         *)
(*                                                                         *)
(* Code map (crates/fsfast-smb/src/):                                      *)
(*   credits.rs  Credits: semaphore of available credits, `outstanding`    *)
(*               (charges not yet settled), `next_mid` counter.            *)
(*   conn.rs     Shared::send_inner (acquire, commit, pending insert),     *)
(*               on_message (settle once, interim -> AsyncId, auto-CANCEL),*)
(*               abandon/send_cancel (dropped Response), close_orphan,     *)
(*               fail (drain pending, close the credit semaphore).         *)
(*   client.rs   Slot/live_in (lazy reconnect), Live::tree/drop_tree,      *)
(*               Client::run (3 attempts; retry on NotSent, tree gone,     *)
(*               session gone (kill the connection), idempotent+ConnFail). *)
(*   handle.rs   SmbReadHandle: Ctx pins the Live (connection incarnation),*)
(*               read_at, close (closed.swap(true) then CLOSE), Drop       *)
(*               (close_detached unless closed or the connection is dead). *)
(*   lib.rs      open_handle/read_via_handle: run(open) -> read -> close.  *)
(*                                                                         *)
(* Abstractions (see docs/verification/tla.md):                            *)
(*  - one connection slot, one share; NEGOTIATE/SESSION_SETUP/TREE_CONNECT *)
(*    are atomic steps that do not consume model MessageIds (the window    *)
(*    after the handshake is InitCredits);                                 *)
(*  - signing/encryption are not modelled (session keys are implied by     *)
(*    `up`); keepalive and request_timeout are off (the defaults: no       *)
(*    request_timeout; keepalive only matters for silent peers);           *)
(*  - every frame is a single request (compounds are covered by the trace  *)
(*    checker, which handles chains);                                      *)
(*  - the credit semaphore is not FIFO in the model (a superset of the     *)
(*    code's behaviours for safety; commits get strong fairness).          *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, Sequences, TLC

CONSTANTS
    Callers,      \* concurrent client operations (model values)
    InitCredits,  \* credit window right after the handshake
    Grants,       \* CreditResponse values the server may put in a response
    ReadWant,     \* CreditCharge of a full READ chunk (before credit_limited)
    InterimCmds,  \* commands the server may answer with STATUS_PENDING first
    MaxInc,       \* connection incarnations the pool may establish
    MaxDisc,      \* connection losses the environment may inject
    MaxExp,       \* session expiries the environment may inject
    MaxTreeDel,   \* server-side tree disconnects the environment may inject
    MaxDrops,     \* caller futures the environment may drop (cancel)
    MaxAttempts,  \* Client::run ATTEMPTS (3 in client.rs)
    DoRead        \* callers READ between open and close

ASSUME InitCredits \in Nat \ {0} /\ Grants \subseteq Nat /\ ReadWant \in Nat \ {0}
ASSUME MaxInc \in Nat \ {0} /\ MaxAttempts \in Nat \ {0}

NoTree == [inc |-> 0, n |-> 0]
NoFid  == [inc |-> 0, n |-> 0, tree |-> NoTree]
NoMsg  == [status |-> "NONE", fid |-> NoFid]
ConnFail == [status |-> "CONNFAIL", fid |-> NoFid]
Min(a, b) == IF a < b THEN a ELSE b
Max(a, b) == IF a > b THEN a ELSE b

VARIABLES
    \* ---- connection core (credits.rs + conn.rs Shared), current incarnation
    up,           \* the current connection is alive (not `dead`)
    inc,          \* incarnation number of the current connection (0: none yet)
    avail,        \* Credits.sem available permits
    outstanding,  \* Credits.outstanding
    nextMid,      \* Credits.next_mid
    granted,      \* ghost: credits granted on this incarnation (incl. initial)
    pend,         \* Shared.pending: MessageId -> Pending
    cancelQ,      \* CANCELs decided (abandon / interim of an abandoned request)
    \* ---- network and server
    net,          \* requests in flight to the server (current incarnation)
    rsp,          \* responses in flight to the client
    srvAsync,     \* requests the server turned async (interim sent)
    srvFids,      \* open handles on the server
    srvTrees,     \* tree connects on the server
    srvExpired,   \* the server considers the session expired
    srvGranted,   \* ghost: credits the server granted on this incarnation
    nextFid, nextTree,
    \* ---- pool (client.rs)
    treeMap,      \* Live.trees entry for the share (NoTree: not connected)
    \* ---- callers (one Client::run(open) -> read_at -> close per caller)
    pc, att, cctx, hnd, hclosed, rmid, rchg, mbox, res, failInc,
    \* ---- spawned background CLOSEs (close_detached / close_orphan)
    bg,
    \* ---- environment budgets
    nDisc, nExp, nTDel, nDrop

coreVars   == <<up, inc, avail, outstanding, nextMid, granted, pend, cancelQ>>
srvVars    == <<net, rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid, nextTree>>
callerVars == <<pc, att, cctx, hnd, hclosed, rmid, rchg, mbox, res, failInc>>
envVars    == <<nDisc, nExp, nTDel, nDrop>>
vars == <<coreVars, srvVars, treeMap, callerVars, bg, envVars>>

Window == avail + outstanding
EmptyPend == [m \in {} |-> 0]

(***************************************************************************)
(* Connection core: operators over coreVars only, so that the trace       *)
(* checker (TraceSmbConnection.tla) can drive them from logged events.    *)
(***************************************************************************)

\* Credits::new + handshake: `w` credits, MessageIds from `mid0`.
CoreInit(w, mid0) ==
    /\ avail' = w /\ granted' = w + mid0 /\ outstanding' = 0 /\ nextMid' = mid0
    /\ pend' = EmptyPend /\ cancelQ' = {}

PendRec(o, k, ch, w) ==
    [owner |-> o, kind |-> k, charge |-> ch, settled |-> FALSE,
     async |-> FALSE, cancelled |-> FALSE, waiting |-> w]

\* Shared::send_inner after `acquire(total)` succeeded: Credits::commit takes
\* `total` consecutive MessageIds; one Pending per message of the chain
\* `chs` (a sequence of charges), all inserted before the frame is queued.
RECURSIVE ChainPend(_, _, _, _, _)
ChainPend(o, ks, chs, mid, w) ==
    IF chs = <<>> THEN EmptyPend
    ELSE (mid :> PendRec(o, Head(ks), Head(chs), w))
         @@ ChainPend(o, Tail(ks), Tail(chs), mid + Head(chs), w)

RECURSIVE SumSeq(_)
SumSeq(s) == IF s = <<>> THEN 0 ELSE Head(s) + SumSeq(Tail(s))

CoreCommitChain(o, ks, chs, w) ==
    LET total == SumSeq(chs) IN
    /\ up
    /\ avail >= total                       \* the semaphore permit is held
    /\ avail' = avail - total
    /\ outstanding' = outstanding + total
    /\ nextMid' = nextMid + total
    /\ pend' = pend @@ ChainPend(o, ks, chs, nextMid, w)
    /\ UNCHANGED <<up, inc, granted, cancelQ>>

CoreCommit(o, k, ch, w) == CoreCommitChain(o, <<k>>, <<ch>>, w)

Settle(m) == IF pend[m].settled THEN 0 ELSE pend[m].charge

\* Pending::no_cancel (V-TLA-004 fix): a CLOSE is never CANCELled, even when
\* nobody waits for it, because a cancelled CLOSE leaves the handle open.
\* (TraceSmbConnection maps logged command codes to these kind names.)
NoCancel(k) == k = "CLOSE"

\* on_message for a MessageId nobody waits for (or UNSOLICITED): credits only.
CoreRecvUnknown(m, g) ==
    /\ m \notin DOMAIN pend
    /\ avail' = avail + g /\ granted' = granted + g
    /\ UNCHANGED <<up, inc, outstanding, nextMid, pend, cancelQ>>

\* on_message, interim STATUS_PENDING: settle the charge once, record the
\* AsyncId; if the caller already left and no CANCEL was sent, CANCEL now.
CoreRecvInterim(m, g) ==
    /\ m \in DOMAIN pend
    /\ LET p == pend[m]
           auto == ~p.waiting /\ ~p.cancelled /\ ~NoCancel(p.kind)
       IN /\ avail' = avail + g /\ granted' = granted + g
          /\ outstanding' = outstanding - Settle(m)
          /\ pend' = [pend EXCEPT ![m] = [@ EXCEPT !.settled = TRUE, !.async = TRUE,
                                                  !.cancelled = @ \/ auto]]
          /\ cancelQ' = IF auto THEN cancelQ \cup {m} ELSE cancelQ
    /\ UNCHANGED <<up, inc, nextMid>>

\* on_message / deliver_direct / route_sealed, final response.
CoreRecvFinal(m, g) ==
    /\ m \in DOMAIN pend
    /\ avail' = avail + g /\ granted' = granted + g
    /\ outstanding' = outstanding - Settle(m)
    /\ pend' = [x \in DOMAIN pend \ {m} |-> pend[x]]
    /\ UNCHANGED <<up, inc, nextMid, cancelQ>>

\* Shared::abandon (Drop for Response with nothing delivered): forget the
\* caller; CANCEL if the request went async and the connection is alive.
\* A CLOSE is never CANCELled (NoCancel).
CanCancel(m) == pend[m].async /\ ~NoCancel(pend[m].kind)
WouldCancel(m) == m \in DOMAIN pend /\ CanCancel(m) /\ up
CoreAbandon(m) ==
    /\ IF m \in DOMAIN pend
       THEN /\ pend' = [pend EXCEPT ![m] = [@ EXCEPT !.waiting = FALSE,
                                                    !.cancelled = @ \/ CanCancel(m)]]
            /\ cancelQ' = IF WouldCancel(m) THEN cancelQ \cup {m} ELSE cancelQ
       ELSE UNCHANGED <<pend, cancelQ>>
    /\ UNCHANGED <<up, inc, avail, outstanding, nextMid, granted>>

\* send_cancel: the CANCEL frame is queued (no credits, same MessageId).
CoreEmitCancel(m) ==
    /\ m \in cancelQ
    /\ cancelQ' = cancelQ \ {m}
    /\ UNCHANGED <<up, inc, avail, outstanding, nextMid, granted, pend>>

\* Shared::fail: dead, semaphore closed, every pending request failed.
CoreFail ==
    /\ up
    /\ up' = FALSE
    /\ pend' = EmptyPend /\ cancelQ' = {}
    /\ UNCHANGED <<inc, avail, outstanding, nextMid, granted>>

(***************************************************************************)
(* Full model                                                              *)
(***************************************************************************)

\* Everything but the connection core (shared with the trace checker).
InitNonCore ==
    /\ net = {} /\ rsp = {} /\ srvAsync = {} /\ srvFids = {} /\ srvTrees = {}
    /\ srvExpired = FALSE /\ srvGranted = 0 /\ nextFid = 1 /\ nextTree = 1
    /\ treeMap = NoTree
    /\ pc = [c \in Callers |-> "start"]
    /\ att = [c \in Callers |-> 1]
    /\ cctx = [c \in Callers |-> NoTree]
    /\ hnd = [c \in Callers |-> NoFid]
    /\ hclosed = [c \in Callers |-> FALSE]
    /\ rmid = [c \in Callers |-> 0]
    /\ rchg = [c \in Callers |-> 0]
    /\ mbox = [c \in Callers |-> NoMsg]
    /\ res = [c \in Callers |-> "none"]
    /\ failInc = [c \in Callers |-> 0]
    /\ bg = {}
    /\ nDisc = 0 /\ nExp = 0 /\ nTDel = 0 /\ nDrop = 0

Init ==
    /\ up = FALSE /\ inc = 0 /\ avail = 0 /\ outstanding = 0 /\ nextMid = 0
    /\ granted = 0 /\ pend = EmptyPend /\ cancelQ = {}
    /\ InitNonCore

\* A request sent on the current incarnation: CoreCommit + the frame.
Send(o, k, ch, t, f, w) ==
    /\ CoreCommit(o, k, ch, w)
    /\ net' = net \cup {[type |-> k, mid |-> nextMid, charge |-> ch,
                         inc |-> inc, tree |-> t, fid |-> f]}

\* The connection of incarnation `i` is the live one.
Alive(i) == up /\ inc = i

\* lib.rs read_via_handle -> read_at -> send_read: `ctx.credit_limited(len)`
\* fixes the charge from the window of the handle's connection right after
\* the open (no await in between) and BEFORE acquiring the credits.
ReadCharge(f) == IF Alive(f.inc) THEN Min(ReadWant, Max(1, Window \div 2)) ELSE 1

\* Mailboxes after Shared::fail: every waiting caller gets ConnectionFailed.
FailedMbox(base) ==
    [o \in Callers |-> IF \E m \in DOMAIN pend : pend[m].owner = o /\ pend[m].waiting
                       THEN ConnFail ELSE base[o]]

\* Kill the live connection (Shared::fail); the server drops everything of
\* that connection (handles, trees, async requests). `mb` = mailboxes to fail.
Kill(mb) ==
    /\ CoreFail
    /\ mbox' = FailedMbox(mb)
    /\ net' = {} /\ rsp' = {} /\ srvAsync' = {} /\ srvFids' = {} /\ srvTrees' = {}
    /\ srvExpired' = FALSE
    /\ UNCHANGED <<srvGranted, nextFid, nextTree>>

Finish(c, why) ==
    /\ pc' = [pc EXCEPT ![c] = "done"]
    /\ res' = [res EXCEPT ![c] = why]
    /\ failInc' = [failInc EXCEPT ![c] = inc]

\* Client::run: another attempt (fresh ctx) or give up.
RetryOr(c, why) ==
    IF att[c] < MaxAttempts
    THEN /\ att' = [att EXCEPT ![c] = @ + 1]
         /\ pc' = [pc EXCEPT ![c] = "start"]
         /\ UNCHANGED <<res, failInc>>
    ELSE /\ Finish(c, why) /\ UNCHANGED att

---------------------------------------------------------------------------
(* Pool: Client::ctx -> live_for/live_in (reconnect) -> Live::tree.        *)

\* live_in: no live connection in the slot -> establish a new incarnation.
Connect(c) ==
    /\ pc[c] = "start" /\ ~up /\ inc < MaxInc
    /\ up' = TRUE /\ inc' = inc + 1
    /\ CoreInit(InitCredits, 0)
    /\ srvGranted' = InitCredits /\ srvExpired' = FALSE
    /\ treeMap' = NoTree
    /\ UNCHANGED <<net, rsp, srvAsync, srvFids, srvTrees, nextFid, nextTree,
                   callerVars, bg, envVars>>

\* establish_with_retries gives up: ctx() fails, run returns the error.
ConnectFails(c) ==
    /\ pc[c] = "start" /\ ~up /\ inc = MaxInc
    /\ Finish(c, "err")
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, cctx, hnd, hclosed, rmid, rchg,
                   mbox, bg, envVars>>

\* Live::tree with the share already connected.
UseTree(c) ==
    /\ pc[c] = "start" /\ up /\ treeMap # NoTree
    /\ cctx' = [cctx EXCEPT ![c] = treeMap]
    /\ pc' = [pc EXCEPT ![c] = "cr_acq"]
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, hnd, hclosed, rmid, rchg, mbox,
                   res, failInc, bg, envVars>>

\* Live::tree, first use: TREE_CONNECT. An error here (e.g.
\* STATUS_NETWORK_SESSION_EXPIRED) is returned by `self.ctx(p).await?` in
\* Client::run BEFORE run's status checks: no kill, no retry.
TreeConnect(c) ==
    /\ pc[c] = "start" /\ up /\ treeMap = NoTree
    /\ IF srvExpired
       THEN \* Live::tree: session_gone -> live.conn.kill("session expired");
            \* Client::run retries on a fresh connection (fix of V-TLA-002).
            /\ Kill(mbox)
            /\ RetryOr(c, "expired")
            /\ UNCHANGED <<treeMap, cctx, hnd, hclosed, rmid, rchg, bg, envVars>>
       ELSE LET t == [inc |-> inc, n |-> nextTree] IN
            /\ srvTrees' = srvTrees \cup {t}
            /\ nextTree' = nextTree + 1
            /\ treeMap' = t
            /\ cctx' = [cctx EXCEPT ![c] = t]
            /\ pc' = [pc EXCEPT ![c] = "cr_acq"]
            /\ UNCHANGED <<res, failInc>>
            /\ UNCHANGED <<coreVars, net, rsp, srvAsync, srvFids, srvExpired, srvGranted,
                           nextFid, att, hnd, hclosed, rmid, rchg, mbox, bg, envVars>>

---------------------------------------------------------------------------
(* Caller: ops::open (CREATE) inside Client::run(idempotent = true).        *)

CrCommit(c) ==
    /\ pc[c] = "cr_acq" /\ Alive(cctx[c].inc) /\ avail >= 1
    /\ Send(c, "CREATE", 1, cctx[c], NoFid, TRUE)
    /\ rmid' = [rmid EXCEPT ![c] = nextMid]
    /\ pc' = [pc EXCEPT ![c] = "cr_wait"]
    /\ UNCHANGED <<rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, att, cctx, hnd, hclosed, rchg, mbox, res, failInc,
                   bg, envVars>>

\* acquire fails: the connection is dead (semaphore closed) or the charge can
\* never be granted (Throttled). Both carry NotSent: run retries.
CrNotSent(c) ==
    /\ pc[c] = "cr_acq"
    /\ \/ ~Alive(cctx[c].inc)
       \/ 1 > Window /\ outstanding = 0
    /\ RetryOr(c, "err")
    /\ UNCHANGED <<coreVars, srvVars, treeMap, cctx, hnd, hclosed, rmid, rchg, mbox,
                   bg, envVars>>

\* The CREATE's outcome reaches the caller (Response::recv + decode).
CrResult(c) ==
    /\ pc[c] = "cr_wait" /\ mbox[c] # NoMsg
    /\ LET s == mbox[c].status IN
       CASE s = "OK" ->
              /\ hnd' = [hnd EXCEPT ![c] = mbox[c].fid]
              /\ IF DoRead
                 THEN /\ rchg' = [rchg EXCEPT ![c] = ReadCharge(mbox[c].fid)]
                      /\ hclosed' = [hclosed EXCEPT ![c] = FALSE]
                      /\ pc' = [pc EXCEPT ![c] = "rd_acq"]
                 ELSE /\ hclosed' = [hclosed EXCEPT ![c] = TRUE]
                      /\ pc' = [pc EXCEPT ![c] = "cl_acq"]
                      /\ UNCHANGED rchg
              /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
              /\ UNCHANGED <<coreVars, srvVars, treeMap, att, res, failInc>>
         [] s = "EXPIRED" ->
              \* session_gone: live.conn.kill("session expired"), then retry.
              /\ IF Alive(cctx[c].inc)
                 THEN Kill([mbox EXCEPT ![c] = NoMsg]) /\ treeMap' = NoTree
                 ELSE /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
                      /\ UNCHANGED <<coreVars, srvVars, treeMap>>
              /\ RetryOr(c, "expired")
              /\ UNCHANGED <<hnd, hclosed, rchg>>
         [] s = "NAMEDEL" ->
              \* tree_gone: live.drop_tree(&p.share, &tree) removes the map
              \* entry only while it still holds the tree this request used
              \* (fix of V-TLA-003: a stale NAMEDEL keeps a newer tree).
              /\ treeMap' = IF Alive(cctx[c].inc) /\ treeMap = cctx[c]
                             THEN NoTree ELSE treeMap
              /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
              /\ RetryOr(c, "err")
              /\ UNCHANGED <<coreVars, srvVars, hnd, hclosed, rchg>>
         [] s = "CONNFAIL" ->
              \* idempotent && ConnectionFailed: retry.
              /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
              /\ RetryOr(c, "err")
              /\ UNCHANGED <<coreVars, srvVars, treeMap, hnd, hclosed, rchg>>
         [] OTHER ->
              /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
              /\ Finish(c, "err")
              /\ UNCHANGED <<coreVars, srvVars, treeMap, att, hnd, hclosed, rchg>>
    /\ UNCHANGED <<cctx, rmid, bg, envVars>>

---------------------------------------------------------------------------
(* Caller: SmbReadHandle::read_at (no retry: handles do not use run).      *)

\* read_via_handle then calls h.close(): `closed.swap(true)` and ops::close
\* up to the credit acquire run without an await in between.
ToClose(c) ==
    /\ hclosed' = [hclosed EXCEPT ![c] = TRUE]
    /\ pc' = [pc EXCEPT ![c] = "cl_acq"]

RdCommit(c) ==
    /\ pc[c] = "rd_acq" /\ Alive(hnd[c].inc) /\ avail >= rchg[c]
    /\ Send(c, "READ", rchg[c], hnd[c].tree, hnd[c], TRUE)
    /\ rmid' = [rmid EXCEPT ![c] = nextMid]
    /\ pc' = [pc EXCEPT ![c] = "rd_wait"]
    /\ UNCHANGED <<rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, att, cctx, hnd, hclosed, rchg, mbox, res, failInc,
                   bg, envVars>>

\* The READ fails before sending (dead connection / Throttled): the error
\* goes to the caller, read_via_handle then closes the handle.
RdNotSent(c) ==
    /\ pc[c] = "rd_acq"
    /\ \/ ~Alive(hnd[c].inc)
       \/ rchg[c] > Window /\ outstanding = 0
    /\ ToClose(c)
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, cctx, hnd, rmid, rchg,
                   mbox, res, failInc, bg, envVars>>

RdResult(c) ==
    /\ pc[c] = "rd_wait" /\ mbox[c] # NoMsg
    /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
    /\ ToClose(c)
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, cctx, hnd, rmid, rchg,
                   res, failInc, bg, envVars>>

---------------------------------------------------------------------------
(* Caller: SmbReadHandle::close: `closed.swap(true)` FIRST (ToClose), then  *)
(* acquire a credit, send CLOSE (this clears `server_open`), wait.         *)

ClCommit(c) ==
    /\ pc[c] = "cl_acq" /\ Alive(hnd[c].inc) /\ avail >= 1
    /\ Send(c, "CLOSE", 1, hnd[c].tree, hnd[c], TRUE)
    /\ rmid' = [rmid EXCEPT ![c] = nextMid]
    /\ pc' = [pc EXCEPT ![c] = "cl_wait"]
    /\ UNCHANGED <<rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, att, cctx, hnd, hclosed, rchg, mbox, res, failInc,
                   bg, envVars>>

\* SmbReadHandle::drop: CLOSE in the background unless a CLOSE was already
\* committed (`server_open` cleared, i.e. pc = "cl_wait") or the handle's
\* connection is dead. Fixed V-TLA-001: this used to test `hclosed`, which
\* close() sets BEFORE its credit acquire, so a close() dropped in "cl_acq"
\* leaked the FileId.
HandleDropBg(c) ==
    IF pc[c] # "cl_wait" /\ hnd[c] # NoFid /\ Alive(hnd[c].inc)
    THEN {[fid |-> hnd[c], inc |-> hnd[c].inc]} ELSE {}

\* close() fails before sending (dead connection / Throttled): no CLOSE was
\* committed, so the handle, dropped right after, still owes one and sends it
\* in the background (fixed V-TLA-001; HandleDropBg is still at "cl_acq").
ClNotSent(c) ==
    /\ pc[c] = "cl_acq"
    /\ \/ ~Alive(hnd[c].inc)
       \/ 1 > Window /\ outstanding = 0
    /\ Finish(c, "err")
    /\ bg' = bg \cup HandleDropBg(c)
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, cctx, hnd, hclosed, rmid, rchg,
                   mbox, envVars>>

ClResult(c) ==
    /\ pc[c] = "cl_wait" /\ mbox[c] # NoMsg
    /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
    /\ Finish(c, IF mbox[c].status = "OK" THEN "ok" ELSE "err")
    /\ UNCHANGED <<coreVars, srvVars, treeMap, att, cctx, hnd, hclosed, rmid, rchg,
                   bg, envVars>>

---------------------------------------------------------------------------
(* The caller's future is dropped (tokio task aborted, select! lost, ...). *)

\* Response::drop with nothing delivered -> abandon(mid).
AbandonOrNoop(c) ==
    IF mbox[c] = NoMsg THEN CoreAbandon(rmid[c])
    ELSE UNCHANGED <<coreVars>>

\* A future can only be dropped while it is suspended. In the *_acq states
\* the only suspension point is the credit acquire, which suspends only while
\* the connection is alive and the credits are short (a dead connection fails
\* the acquire at once, enough credits complete it in the same poll).
Suspended(c) ==
    CASE pc[c] = "cr_acq" -> Alive(cctx[c].inc) /\ avail < 1
      [] pc[c] = "rd_acq" -> Alive(hnd[c].inc) /\ avail < rchg[c]
      [] pc[c] = "cl_acq" -> Alive(hnd[c].inc) /\ avail < 1
      [] OTHER -> TRUE

Drop(c) ==
    /\ nDrop < MaxDrops /\ pc[c] # "done" /\ Suspended(c)
    /\ nDrop' = nDrop + 1
    /\ pc' = [pc EXCEPT ![c] = "done"]
    /\ res' = [res EXCEPT ![c] = "dropped"]
    /\ mbox' = [mbox EXCEPT ![c] = NoMsg]
    /\ CASE pc[c] \in {"start", "cr_acq"} ->
              UNCHANGED <<coreVars, bg>>
         [] pc[c] = "cr_wait" ->
              \* Response::drop: a delivered successful CREATE is closed
              \* (close_orphan, skipped on a dead connection); otherwise abandon.
              /\ AbandonOrNoop(c)
              /\ bg' = IF mbox[c].status = "OK" /\ Alive(mbox[c].fid.inc)
                       THEN bg \cup {[fid |-> mbox[c].fid, inc |-> mbox[c].fid.inc]}
                       ELSE bg
         [] pc[c] \in {"rd_acq", "cl_acq"} ->
              /\ UNCHANGED coreVars
              /\ bg' = bg \cup HandleDropBg(c)
         [] pc[c] \in {"rd_wait", "cl_wait"} ->
              /\ AbandonOrNoop(c)
              /\ bg' = bg \cup HandleDropBg(c)
    /\ UNCHANGED <<srvVars, treeMap, att, cctx, hnd, hclosed, rmid, rchg, failInc,
                   nDisc, nExp, nTDel>>

---------------------------------------------------------------------------
(* Background CLOSE (close_detached / close_orphan): spawned `send`; its   *)
(* Response is dropped at once, so nobody waits for the answer.            *)

BgCommit(b) ==
    /\ b \in bg /\ Alive(b.inc) /\ avail >= 1
    /\ Send("bg", "CLOSE", 1, b.fid.tree, b.fid, FALSE)
    /\ bg' = bg \ {b}
    /\ UNCHANGED <<rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, callerVars, envVars>>

BgNotSent(b) ==
    /\ b \in bg
    /\ \/ ~Alive(b.inc)
       \/ 1 > Window /\ outstanding = 0
    /\ bg' = bg \ {b}
    /\ UNCHANGED <<coreVars, srvVars, treeMap, callerVars, envVars>>

---------------------------------------------------------------------------
(* Client receive path (reader task).                                      *)

CliRecv(r) ==
    /\ up /\ r \in rsp
    /\ rsp' = rsp \ {r}
    /\ IF r.mid \notin DOMAIN pend
       THEN CoreRecvUnknown(r.mid, r.grant) /\ UNCHANGED <<mbox, bg>>
       ELSE IF r.interim
       THEN CoreRecvInterim(r.mid, r.grant) /\ UNCHANGED <<mbox, bg>>
       ELSE LET p == pend[r.mid] IN
            /\ CoreRecvFinal(r.mid, r.grant)
            /\ IF p.waiting
               THEN /\ mbox' = [mbox EXCEPT ![p.owner] = [status |-> r.status, fid |-> r.fid]]
                    /\ UNCHANGED bg
               ELSE /\ UNCHANGED mbox
                    \* close_orphan: a CREATE that succeeded for nobody.
                    /\ bg' = IF p.kind = "CREATE" /\ r.status = "OK"
                             THEN bg \cup {[fid |-> r.fid, inc |-> inc]} ELSE bg
    /\ UNCHANGED <<net, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, pc, att, cctx, hnd, hclosed, rmid, rchg, res,
                   failInc, envVars>>

EmitCancel(m) ==
    /\ up /\ m \in cancelQ
    /\ CoreEmitCancel(m)
    /\ net' = net \cup {[type |-> "CANCEL", mid |-> m, charge |-> 0, inc |-> inc,
                         tree |-> NoTree, fid |-> NoFid]}
    /\ UNCHANGED <<rsp, srvAsync, srvFids, srvTrees, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, callerVars, bg, envVars>>

---------------------------------------------------------------------------
(* Server ([MS-SMB2] 3.3.5): answers every request once (optionally after  *)
(* an interim STATUS_PENDING); an expired session refuses everything but   *)
(* CLOSE (3.3.5.2.9); a deleted tree refuses requests on it.               *)

Status(m) ==
    IF srvExpired /\ m.type # "CLOSE" THEN "EXPIRED"
    ELSE IF m.tree \notin srvTrees THEN "NAMEDEL"
    ELSE IF m.type \in {"READ", "CLOSE"} /\ m.fid \notin srvFids THEN "CLOSED"
    ELSE "OK"

Reply(m, g) ==
    LET s == Status(m)
        f == [inc |-> inc, n |-> nextFid, tree |-> m.tree]
        opened == m.type = "CREATE" /\ s = "OK"
    IN /\ rsp' = rsp \cup {[mid |-> m.mid, interim |-> FALSE, status |-> s, grant |-> g,
                            fid |-> IF opened THEN f ELSE NoFid]}
       /\ srvFids' = IF opened THEN srvFids \cup {f}
                     ELSE IF m.type = "CLOSE" /\ s = "OK" THEN srvFids \ {m.fid}
                     ELSE srvFids
       /\ nextFid' = IF opened THEN nextFid + 1 ELSE nextFid
       /\ srvGranted' = srvGranted + g

SrvProcess(m, g) ==
    /\ m \in net /\ m.type # "CANCEL"
    /\ net' = net \ {m}
    /\ Reply(m, g)
    /\ UNCHANGED <<coreVars, srvAsync, srvTrees, srvExpired, nextTree, treeMap,
                   callerVars, bg, envVars>>

SrvInterim(m, g) ==
    /\ m \in net /\ m.type \in InterimCmds
    /\ net' = net \ {m}
    /\ srvAsync' = srvAsync \cup {m}
    /\ rsp' = rsp \cup {[mid |-> m.mid, interim |-> TRUE, status |-> "PENDING",
                         grant |-> g, fid |-> NoFid]}
    /\ srvGranted' = srvGranted + g
    /\ UNCHANGED <<coreVars, srvFids, srvTrees, srvExpired, nextFid, nextTree, treeMap,
                   callerVars, bg, envVars>>

SrvFinish(m, g) ==
    /\ m \in srvAsync
    /\ srvAsync' = srvAsync \ {m}
    /\ Reply(m, g)
    /\ UNCHANGED <<coreVars, net, srvTrees, srvExpired, nextTree, treeMap, callerVars,
                   bg, envVars>>

\* CANCEL: an async request with that MessageId ends with STATUS_CANCELLED;
\* a CANCEL for anything else is ignored (no response, [MS-SMB2] 3.3.5.16).
SrvCancel(x, g) ==
    /\ x \in net /\ x.type = "CANCEL"
    /\ net' = net \ {x}
    /\ IF \E m \in srvAsync : m.mid = x.mid
       THEN LET m == CHOOSE m \in srvAsync : m.mid = x.mid IN
            /\ srvAsync' = srvAsync \ {m}
            /\ rsp' = rsp \cup {[mid |-> m.mid, interim |-> FALSE, status |-> "CANCELLED",
                                 grant |-> g, fid |-> NoFid]}
            /\ srvGranted' = srvGranted + g
       ELSE UNCHANGED <<srvAsync, rsp, srvGranted>>
    /\ UNCHANGED <<coreVars, srvFids, srvTrees, srvExpired, nextFid, nextTree, treeMap,
                   callerVars, bg, envVars>>

---------------------------------------------------------------------------
(* Environment faults (not fair).                                          *)

Disconnect ==
    /\ up /\ nDisc < MaxDisc
    /\ nDisc' = nDisc + 1
    /\ Kill(mbox)
    /\ treeMap' = NoTree
    /\ UNCHANGED <<pc, att, cctx, hnd, hclosed, rmid, rchg, res, failInc, bg, nExp, nTDel,
                   nDrop>>

ExpireSession ==
    /\ up /\ ~srvExpired /\ nExp < MaxExp
    /\ nExp' = nExp + 1
    /\ srvExpired' = TRUE
    /\ UNCHANGED <<coreVars, net, rsp, srvAsync, srvFids, srvTrees, srvGranted, nextFid,
                   nextTree, treeMap, callerVars, bg, nDisc, nTDel, nDrop>>

\* The server disconnects a tree (share removed / admin action): its opens die.
TreeDelete(t) ==
    /\ up /\ t \in srvTrees /\ nTDel < MaxTreeDel
    /\ nTDel' = nTDel + 1
    /\ srvTrees' = srvTrees \ {t}
    /\ srvFids' = {f \in srvFids : f.tree # t}
    /\ UNCHANGED <<coreVars, net, rsp, srvAsync, srvExpired, srvGranted, nextFid,
                   nextTree, treeMap, callerVars, bg, nDisc, nExp, nDrop>>

---------------------------------------------------------------------------

Quiescent ==
    /\ \A c \in Callers : pc[c] = "done"
    /\ bg = {} /\ net = {} /\ rsp = {} /\ srvAsync = {} /\ cancelQ = {}

\* Terminal stuttering, so that TLC's deadlock check flags only real hangs.
Terminated == Quiescent /\ DOMAIN pend = {} /\ UNCHANGED vars

CallerStep(c) ==
    \/ Connect(c) \/ ConnectFails(c) \/ UseTree(c) \/ TreeConnect(c)
    \/ CrNotSent(c) \/ CrResult(c)
    \/ RdNotSent(c) \/ RdResult(c)
    \/ ClNotSent(c) \/ ClResult(c)

CallerCommit(c) == CrCommit(c) \/ RdCommit(c) \/ ClCommit(c)

ServerStep ==
    \E g \in Grants :
        \/ \E m \in net : SrvProcess(m, g) \/ SrvInterim(m, g) \/ SrvCancel(m, g)
        \/ \E m \in srvAsync : SrvFinish(m, g)

ClientIO ==
    \/ \E r \in rsp : CliRecv(r)
    \/ \E m \in cancelQ : EmitCancel(m)
    \/ \E b \in bg : BgNotSent(b)

Env ==
    \/ Disconnect \/ ExpireSession \/ \E t \in srvTrees : TreeDelete(t)
    \/ \E c \in Callers : Drop(c)

Next ==
    \/ \E c \in Callers : CallerStep(c) \/ CallerCommit(c)
    \/ \E b \in bg : BgCommit(b)
    \/ ServerStep
    \/ ClientIO
    \/ Env
    \/ Terminated

Fairness ==
    /\ \A c \in Callers : WF_vars(CallerStep(c)) /\ SF_vars(CallerCommit(c))
    /\ SF_vars(\E b \in bg : BgCommit(b))
    /\ WF_vars(ServerStep)
    /\ WF_vars(ClientIO)

Spec == Init /\ [][Next]_vars
FairSpec == Spec /\ Fairness

(***************************************************************************)
(* Properties                                                              *)
(***************************************************************************)

TypeOK ==
    /\ up \in BOOLEAN /\ inc \in 0..MaxInc
    /\ avail \in Nat /\ outstanding \in Nat /\ nextMid \in Nat
    /\ \A c \in Callers : pc[c] \in {"start", "cr_acq", "cr_wait", "rd_acq", "rd_wait",
                                    "cl_acq", "cl_wait", "done"}

\* Credits: never negative; the client's view is "granted minus consumed";
\* outstanding is exactly the unsettled charges and never exceeds what was
\* granted; the server never sees more credits used than it granted.
CreditsOK ==
    /\ avail >= 0 /\ outstanding >= 0
    /\ up => avail = granted - nextMid
    /\ outstanding <= granted
    /\ up => granted <= srvGranted
    /\ \A m \in DOMAIN pend : pend[m].settled \/ pend[m].charge <= outstanding

RECURSIVE UnsettledSum(_)
UnsettledSum(D) ==
    IF D = {} THEN 0
    ELSE LET m == CHOOSE x \in D : TRUE IN
         (IF pend[m].settled THEN 0 ELSE pend[m].charge) + UnsettledSum(D \ {m})

OutstandingExact == up => outstanding = UnsettledSum(DOMAIN pend)

\* MessageIds: every request in flight lies inside the window the server
\* granted and below next_mid; ranges of live requests never overlap
\* (CANCEL reuses its target's MessageId by design and is excluded).
Reqs == {m \in net : m.type # "CANCEL"} \cup srvAsync
MidsOK ==
    /\ nextMid <= granted
    /\ \A m \in Reqs : m.mid + m.charge <= nextMid /\ m.mid + m.charge <= srvGranted
    /\ \A a, b \in Reqs : a # b => (a.mid + a.charge <= b.mid \/ b.mid + b.charge <= a.mid)
    /\ \A a, b \in DOMAIN pend :
          a # b => (a + pend[a].charge <= b \/ b + pend[b].charge <= a)
    /\ \A m \in DOMAIN pend : m + pend[m].charge <= nextMid

\* Within one incarnation MessageIds only grow (never reused).
MidMonotonic == [][(inc' = inc) => nextMid' >= nextMid]_vars

\* No request carries a FileId/TreeId/SessionId of another incarnation.
NoStaleIds ==
    \A m \in net \cup srvAsync :
        /\ m.inc = inc
        /\ m.type # "CANCEL" => m.tree.inc = inc
        /\ m.type \in {"READ", "CLOSE"} => m.fid.inc = inc

\* CANCEL only for a request that went async, and only once its caller is
\* gone: a cancelled request's outcome is never reported to a caller.
CancelOK ==
    /\ \A m \in DOMAIN pend : pend[m].cancelled => ~pend[m].waiting
    /\ \A m \in cancelQ : m \in DOMAIN pend => pend[m].async
    /\ \A x \in net : x.type = "CANCEL" =>
          \/ \E m \in srvAsync : m.mid = x.mid
          \/ \E r \in rsp : r.mid = x.mid /\ ~r.interim
          \/ x.mid \notin DOMAIN pend          \* the final answer already arrived

\* No leaked server handles once everything is quiet.
NoLeakedHandles == Quiescent => srvFids = {}

\* No leaked tree connects once everything is quiet (the client's map is the
\* only thing that will ever TREE_DISCONNECT, in Client::close).
NoLeakedTrees == Quiescent /\ up => srvTrees \subseteq {treeMap}

\* An operation that failed because the session expired has caused the
\* expired session to be discarded (the next operation re-authenticates).
ExpiryRecovers == \A c \in Callers : res[c] = "expired" => ~Alive(failInc[c])

Safety == TypeOK /\ CreditsOK /\ OutstandingExact /\ MidsOK /\ NoStaleIds /\ CancelOK

\* Liveness: every operation ends; pending requests and background CLOSEs drain.
AllFinish == \A c \in Callers : <>(pc[c] = "done")
PendingDrains == <>[](DOMAIN pend = {} /\ bg = {})
=============================================================================
