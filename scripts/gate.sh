#!/usr/bin/env bash
# The local gate (CLAUDE.md, "Build hygiene"): format check, specification
# coverage, clippy and tests.
#
#   scripts/gate.sh fsfast-s3 fsfast-engine   # only these crates
#   scripts/gate.sh                           # the whole workspace
#
# Service-backed tests skip themselves unless their FSFAST_TEST_* variables
# are set (`eval "$(scripts/test-services.sh env)"`).
set -euo pipefail
cd "$(dirname "$0")/.."
export NO_PROXY="${NO_PROXY:-127.0.0.1,localhost}"

if [ "$#" -eq 0 ]; then
  # fsfast-sim turns on fsfast-core's test-only `sim` feature for every crate
  # of the same invocation; it is checked on its own (see ci.yml).
  select=(--workspace --exclude fsfast-sim)
else
  select=()
  for crate in "$@"; do select+=(-p "$crate"); done
fi

step() { printf '\n== %s\n' "$*"; "$@"; }

step cargo fmt --all --check
step cargo run -q -p spec-coverage
step cargo clippy "${select[@]}" --all-targets -- -D warnings
step cargo test "${select[@]}"
if [ "$#" -eq 0 ]; then
  step cargo clippy -p fsfast-sim --all-targets -- -D warnings
  step cargo test -p fsfast-sim
fi
printf '\ngate: ok\n'
