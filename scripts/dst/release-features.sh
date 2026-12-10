#!/usr/bin/env bash
# Check that release builds never compile the simulation hooks
# (DST_PLAN section 10, dst-lint: "release features exclude `sim`").
#
# The shipped artifacts are the fsfast-py wheel (built with
# `maturin build -m crates/fsfast-py/Cargo.toml`) and the fsf binary
# (`cargo build -p fsfast-cli`). Both are package-scoped builds, so Cargo
# resolves features for that package alone. This script resolves the
# normal and build dependencies of each, with default features and with
# every feature, and fails if fsfast-core's `sim` feature (or fsfast-sim
# itself) is reachable. It also checks the production selection CI tests
# (`--workspace --exclude fsfast-sim`).
#
# No build: `cargo tree` only resolves. Extra arguments go to cargo
# (e.g. --locked). Exit status 1 on any violation.
set -uo pipefail
cd "$(dirname "$0")/../.."

status=0

check() {
    local what="$1"
    shift
    local out
    if ! out=$(cargo tree "$@" -e normal,build -e features -i fsfast-core 2>&1); then
        echo "error: cargo tree failed for $what:" >&2
        echo "$out" >&2
        status=1
        return
    fi
    if grep -q 'fsfast-core feature "sim"' <<<"$out"; then
        echo "FAIL: $what compiles fsfast-core with feature \"sim\":" >&2
        echo "$out" >&2
        status=1
    else
        echo "ok:   $what: fsfast-core without \"sim\""
    fi
    if cargo tree "$@" -e normal,build --prefix none 2>/dev/null | grep -q '^fsfast-sim '; then
        echo "FAIL: $what depends on fsfast-sim" >&2
        status=1
    fi
}

echo "== release features exclude sim (scripts/dst/release-features.sh)"
check "fsfast-py (wheel features)" -p fsfast-py --features extension-module "$@"
check "fsfast-py (all features)" -p fsfast-py --all-features "$@"
check "fsfast-cli (default features)" -p fsfast-cli "$@"
check "fsfast-cli (all features)" -p fsfast-cli --all-features "$@"
# The production selection the blocking CI jobs build and test. Dev
# dependencies count here: tests must exercise the production seams.
out=$(cargo tree --workspace --exclude fsfast-sim -e features -i fsfast-core "$@" 2>&1)
if grep -q 'fsfast-core feature "sim"' <<<"$out"; then
    echo "FAIL: --workspace --exclude fsfast-sim enables fsfast-core/sim:" >&2
    echo "$out" >&2
    status=1
else
    echo "ok:   --workspace --exclude fsfast-sim: fsfast-core without \"sim\""
fi
exit $status
