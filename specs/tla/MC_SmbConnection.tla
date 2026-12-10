------------------------- MODULE MC_SmbConnection --------------------------
(* TLC wrapper: model values for the callers and a symmetry set over them. *)
(* Configurations: MC_*.cfg (see docs/verification/tla.md).                *)
EXTENDS SmbConnection, TLC

CONSTANTS c1, c2, c3

CallerSym == Permutations(Callers)
=============================================================================
