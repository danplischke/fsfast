#!/usr/bin/env bash
# Run the TLC configurations of the SMB connection model and compare each
# result with its expectation (docs/verification/tla.md).
#
#   specs/tla/run_tlc.sh [CONFIG ...]      # default: every config below
#
# Environment:
#   TLA2TOOLS_JAR  path to tla2tools.jar (default ~/.local/share/tla/tla2tools.jar)
#   TLC_WORKERS    TLC worker threads (default 2)
#   TLC_HEAP       JVM heap (default 3g)
#
# Expectations: "pass" = TLC finds no error. "violates:<Name>" = the config
# reproduces a recorded finding (docs/verification/findings.md): TLC must
# report exactly that invariant or property as violated. When the code is
# fixed, update the model and flip the expectation to "pass".
set -euo pipefail

cd "$(dirname "$0")"
JAR=${TLA2TOOLS_JAR:-$HOME/.local/share/tla/tla2tools.jar}
WORKERS=${TLC_WORKERS:-2}
HEAP=${TLC_HEAP:-3g}

declare -A EXPECT=(
  [MC_core]=pass
  [MC_window]=pass
  [MC_window3]=pass
  [MC_three]=pass
  [MC_faults]=pass
  [MC_starve]=pass
  [MC_liveness]=pass
  [MC_find_close_leak]=pass
  [MC_find_expiry]=pass
  [MC_find_tree_leak]=pass
  [MC_find_cancel_close]=pass
)
ORDER=(MC_find_close_leak MC_find_expiry MC_find_tree_leak MC_find_cancel_close
       MC_starve MC_faults MC_liveness MC_core MC_window MC_window3 MC_three)

if [ $# -gt 0 ]; then ORDER=("$@"); fi

meta=$(mktemp -d)
trap 'rm -rf -- "$meta"' EXIT
fail=0
printf '%-22s %-28s %-28s %12s %8s\n' CONFIG EXPECTED RESULT DISTINCT TIME
for cfg in "${ORDER[@]}"; do
  cfg=${cfg%.cfg}
  want=${EXPECT[$cfg]:?unknown config $cfg}
  log="$meta/$cfg.log"
  start=$(date +%s)
  set +e
  java -XX:+UseParallelGC "-Xmx$HEAP" -cp "$JAR" tlc2.TLC -workers "$WORKERS" -noGenerateSpecTE \
    -metadir "$meta/$cfg" -config "$cfg.cfg" MC_SmbConnection.tla >"$log" 2>&1
  set -e
  secs=$(( $(date +%s) - start ))
  if grep -q 'Model checking completed. No error has been found.' "$log"; then
    got=pass
  elif v=$(grep -oE 'Invariant [A-Za-z_]+ is violated' "$log" | head -1) && [ -n "$v" ]; then
    got="violates:$(echo "$v" | awk '{print $2}')"
  elif grep -q 'Temporal properties were violated' "$log"; then
    got="violates:temporal"
  elif grep -q 'Deadlock reached' "$log"; then
    got=deadlock
  else
    got=error
  fi
  distinct=$(grep -oE '[0-9,]+ distinct states found' "$log" | tail -1 | awk '{print $1}')
  printf '%-22s %-28s %-28s %12s %7ss\n' "$cfg" "$want" "$got" "${distinct:-?}" "$secs"
  if [ "$got" != "$want" ]; then
    fail=1
    echo "---- $cfg: unexpected result; TLC output:" >&2
    grep -v 'JAVA_TOOL_OPTIONS\|_JAVA_OPTIONS' "$log" | tail -80 >&2
  fi
done
exit $fail
