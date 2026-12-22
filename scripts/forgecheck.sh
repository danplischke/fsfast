#!/usr/bin/env bash
# Runs the pinned version of forgecheck (specification coverage and source
# lints; CLAUDE.md, "Specification coverage") from the repository root:
#
#   scripts/forgecheck.sh spec check
#   scripts/forgecheck.sh lint
#
# The first run builds it into target/tools (a few seconds, no dependencies).
# The gate and CI both come through here, so this is the only place that says
# which version is used: to update, change `rev` and run scripts/gate.sh.
set -euo pipefail
cd "$(dirname "$0")/.."

# main on 2026-12-21, three fixes after v0.10.0.
rev=b6a173d7ee4cc2aa8d211f017dc636de00d76402
root="${CARGO_TARGET_DIR:-target}/tools/forgecheck-$rev"
if [ ! -x "$root/bin/forgecheck" ] && [ ! -x "$root/bin/forgecheck.exe" ]; then
  cargo install --quiet --locked --root "$root" \
    --git https://github.com/danplischke/forgecheck --rev "$rev" forgecheck >&2
fi
exec "$root/bin/forgecheck" "$@"
