------------------------ MODULE TraceSmbConnection -------------------------
(***************************************************************************)
(* Trace validation of the SMB connection core against real executions.   *)
(*                                                                         *)
(* fsfast-smb emits `tracing` events at target `fsfast_smb::tla` (conn.rs, *)
(* `tla_event!`): start / send / recv / abandon / cancel / fail, with the  *)
(* credit state after each change. trace/check_traces.py groups them per   *)
(* connection and generates the module TraceLog (Traces, TraceNames).      *)
(*                                                                         *)
(* TraceNext constrains SmbConnection's core actions to the logged event:  *)
(* the event must be enabled in the model with the logged parameters      *)
(* (MessageId = next_mid, settle = what the model would settle, abandon   *)
(* cancels iff the model would), and the model's credit state afterwards  *)
(* must equal the logged one. A trace is ACCEPTED iff a behaviour consumes *)
(* all its events; a rejected event leaves no successor, which TLC reports *)
(* as a deadlock whose last state names the trace (t) and event (l).      *)
(***************************************************************************)
EXTENDS Integers, SmbConnection, TraceLog

VARIABLES t, l

T == Traces[t]
E == T[l]

otherVars == <<srvVars, treeMap, callerVars, bg, envVars>>

\* Logged credit state after the step (-1: not logged).
\*
\* `outstanding` and `next_mid` must match exactly. `avail` is the logged
\* Semaphore::available_permits(), which excludes permits that
\* add_permits already handed to a queued acquire_many waiter whose task has
\* not run its commit yet (tokio assigns permits to FIFO waiters inside
\* add_permits). The model has no such "assigned, not committed" state (its
\* commit is atomic with the acquire), so its `avail` is free + assigned and
\* the logged value may only be lower: the difference is the credits
\* assigned to waiters at that instant. Over-counting (the client believing
\* it holds credits the server never granted) is still rejected.
\*
\* With StrictAvail = TRUE (check_traces.py --strict-avail) the logged avail
\* must equal the model's. That also rejects a client that LOSES credits
\* (logged avail below the model's for good), which the relaxed check cannot
\* tell apart from permits assigned to a queued waiter; use it for traces
\* where no request waited for credits.
CONSTANT StrictAvail

CreditsMatch(e) ==
    /\ e.avail < 0 \/ (IF StrictAvail THEN e.avail = avail' ELSE e.avail <= avail')
    /\ e.outstanding < 0 \/ outstanding' = e.outstanding
    /\ e.next_mid < 0 \/ nextMid' = e.next_mid

TraceInit ==
    /\ t \in 1..Len(Traces)
    /\ Traces[t][1].ev = "start"
    /\ l = 2
    /\ up = TRUE /\ inc = 1
    /\ avail = Traces[t][1].avail /\ outstanding = Traces[t][1].outstanding
    /\ nextMid = Traces[t][1].next_mid /\ granted = avail + nextMid
    /\ pend = EmptyPend /\ cancelQ = {}
    /\ InitNonCore

\* The model's kind name of a logged SMB2 command code (only CLOSE matters
\* to the connection core: it is never CANCELled, see NoCancel).
KindOf(c) == CASE c = 5 -> "CREATE" [] c = 6 -> "CLOSE" [] c = 8 -> "READ"
                  [] OTHER -> "OTHER"

TSend ==
    /\ E.ev = "send"
    /\ E.mid = nextMid                           \* MessageId = Credits.next_mid
    /\ CoreCommitChain("trace", [i \in DOMAIN E.cmds |-> KindOf(E.cmds[i])],
                       E.charges, TRUE)

TRecv ==
    /\ E.ev = "recv"
    /\ \/ /\ ~E.known
          /\ CoreRecvUnknown(E.mid, E.grant)
       \/ /\ E.known /\ E.interim
          /\ E.settle = Settle(E.mid)
          /\ CoreRecvInterim(E.mid, E.grant)
       \/ /\ E.known /\ ~E.interim
          /\ E.settle = Settle(E.mid)
          /\ CoreRecvFinal(E.mid, E.grant)

TAbandon ==
    /\ E.ev = "abandon"
    /\ E.known = (E.mid \in DOMAIN pend)
    /\ E.cancel = WouldCancel(E.mid)
    /\ CoreAbandon(E.mid)

TCancel ==
    /\ E.ev = "cancel"
    /\ CoreEmitCancel(E.mid)

TFail ==
    /\ E.ev = "fail"
    /\ CoreFail

\* Events with no effect on the connection core.
TOther ==
    /\ E.ev \notin {"start", "send", "recv", "abandon", "cancel", "fail"}
    /\ UNCHANGED coreVars

TraceStep ==
    /\ l <= Len(T)
    /\ TSend \/ TRecv \/ TAbandon \/ TCancel \/ TFail \/ TOther
    /\ CreditsMatch(E)
    /\ l' = l + 1
    /\ UNCHANGED <<t, otherVars>>

\* The whole trace was consumed: accept (stutter).
TraceDone == l > Len(T) /\ UNCHANGED <<vars, t, l>>

TraceNext == TraceStep \/ TraceDone

TraceSpec == TraceInit /\ [][TraceNext]_<<vars, t, l>>

\* Core invariants that must hold along every real trace.
CoreOK ==
    /\ avail >= 0 /\ outstanding >= 0
    /\ up => avail = granted - nextMid
    /\ OutstandingExact
    /\ \A a, b \in DOMAIN pend :
          a # b => (a + pend[a].charge <= b \/ b + pend[b].charge <= a)
    /\ \A m \in DOMAIN pend : m + pend[m].charge <= nextMid
    /\ \A m \in DOMAIN pend : pend[m].cancelled => ~pend[m].waiting
=============================================================================
