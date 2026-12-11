#!/usr/bin/env bash
# DST Phase 1, Python cheap tier (docs/DST_PLAN.md sections 8.7 and 8.8):
# build the extension with the test-only `sim` feature into an overlay
# package and run the Python DST tests against it.
#
#   scripts/dst/py-sim.sh build          # target/sim/py/fsfast (+ sim _core)
#   scripts/dst/py-sim.sh test [ARGS]    # pytest tests/python/test_dst_*.py
#   scripts/dst/py-sim.sh mutants        # first Python mutants (stored patches)
#
# The overlay is a *copy* of python/fsfast plus the sim build of `_core`,
# put first on PYTHONPATH. The editable install (`maturin develop`) that
# everybody else's pytest uses is never touched, and Python mutants are
# applied to a private copy (scripts/dst/mutants.py), so concurrent test
# runs in this tree are unaffected. Builds go to target/sim with the simulator's flags
# (docs/dst/simulator.md), never to the normal target directory.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$PWD
export RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR="$ROOT/target/sim"
export CARGO_INCREMENTAL=0
PY="${PYTHON:-$ROOT/.venv/bin/python}"
export PYO3_PYTHON="$PY"
OVERLAY="$ROOT/target/sim/py"

sync_python() {
    mkdir -p "$OVERLAY/fsfast"
    find "$OVERLAY/fsfast" -maxdepth 1 -name '*.py' -delete
    cp python/fsfast/*.py python/fsfast/py.typed "$OVERLAY/fsfast/"
    rm -rf "$OVERLAY/fsfast/__pycache__"
}

build() {
    cargo build -j "${JOBS:-2}" -p fsfast-py --features sim,extension-module
    local so
    so="$CARGO_TARGET_DIR/debug/lib_core.so"
    [ -f "$so" ] || so="$CARGO_TARGET_DIR/debug/lib_core.dylib"
    sync_python
    cp "$so" "$OVERLAY/fsfast/_core.abi3.so"
    PYTHONPATH="$OVERLAY" "$PY" -c 'import fsfast, fsfast._core as c; assert c._sim_enabled, "not a sim build"; print("sim build:", fsfast.__file__)'
}

run_tests() {
    sync_python
    PYTHONPATH="$OVERLAY" "$PY" -m pytest tests/python/test_dst_*.py -q -p no:cacheprovider "$@"
}

# The first Python mutants are stored patches under crates/fsfast-sim/mutants
# (py-*.patch, DST_PLAN section 4.5); scripts/dst/mutants.py applies each to
# a private copy of the tree and runs its pytest node against an overlay of
# that copy plus the sim `_core` built above. Neither this tree nor the
# overlay above is modified.
mutants() {
    "$PY" "$ROOT/scripts/dst/mutants.py" run py-
}

case "${1:-}" in
    build) build ;;
    test) shift; run_tests "$@" ;;
    mutants) mutants ;;
    *) echo "usage: $0 build|test [pytest args]|mutants" >&2; exit 2 ;;
esac
