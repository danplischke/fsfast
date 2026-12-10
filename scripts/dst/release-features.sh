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

# Every feature of a package except the test-only `sim` (fsfast-py and
# fsfast-cli have one: the Python/CLI DST tier, scripts/dst/py-sim.sh and
# crates/fsfast-cli/tests/blast_radius.rs). Release artifacts may use any
# combination of the others.
release_features() {
    cargo metadata --no-deps --format-version 1 2>/dev/null | python3 -c '
import json, sys
pkg = sys.argv[1]
meta = json.load(sys.stdin)
feats = next(p["features"] for p in meta["packages"] if p["name"] == pkg)
print(",".join(sorted(f for f in feats if f not in ("sim", "default"))))
' "$1"
}

echo "== release features exclude sim (scripts/dst/release-features.sh)"
check "fsfast-py (wheel features)" -p fsfast-py --features extension-module "$@"
check "fsfast-py (all release features)" -p fsfast-py --features "$(release_features fsfast-py)" "$@"
check "fsfast-cli (default features)" -p fsfast-cli "$@"
check "fsfast-cli (all release features)" -p fsfast-cli --features "$(release_features fsfast-cli)" "$@"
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
