#!/usr/bin/env bash
# DST Phase 1, Python cheap tier (docs/DST_PLAN.md sections 8.7 and 8.8):
# build the extension with the test-only `sim` feature into an overlay
# package and run the Python DST tests against it.
#
#   scripts/dst/py-sim.sh build          # target/sim/py/fsfast (+ sim _core)
#   scripts/dst/py-sim.sh test [ARGS]    # pytest tests/python/test_dst_*.py
#   scripts/dst/py-sim.sh mutants        # first Python mutants (overlay only)
#
# The overlay is a *copy* of python/fsfast plus the sim build of `_core`,
# put first on PYTHONPATH. The editable install (`maturin develop`) that
# everybody else's pytest uses is never touched, and Python mutants are
# applied to the overlay copy only, so concurrent test runs in this tree
# are unaffected. Builds go to target/sim with the simulator's flags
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

# Each mutant: (file in the overlay, python replacement old -> new, test
# that must fail). Applied to a fresh overlay copy, then restored.
mutants() {
    local failed=0
    sync_python
    while IFS='|' read -r file old new test; do
        [ -z "$file" ] && continue
        sync_python
        "$PY" - "$OVERLAY/fsfast/$file" "$old" "$new" <<'EOF'
import sys
p, old, new = sys.argv[1:4]
s = open(p).read()
assert s.count(old) >= 1, f"mutant anchor not found in {p}: {old!r}"  # every occurrence is mutated
open(p, "w").write(s.replace(old, new))
EOF
        if PYTHONPATH="$OVERLAY" "$PY" -m pytest "$test" -q -p no:cacheprovider -x >/dev/null 2>&1; then
            echo "MISSED: $file: $old -> $new ($test)"
            failed=1
        else
            echo "caught: $file: $old -> $new ($test)"
        fi
    done <<'MUTANTS'
_objstore.py|            self._invalidate_paths(touched(self, args, kwargs))|            self._invalidate_paths(touched(self, args, {}))|tests/python/test_dst_listings.py::test_call_shapes_invalidate
_objstore.py|    cp_file = _invalidating(FsfastFileSystem.cp_file, "path2")|    cp_file = FsfastFileSystem.cp_file|tests/python/test_dst_listings.py::test_listings_cache_machine
_file.py|            raise ValueError("Cannot commit a file that was discarded")|            return|tests/python/test_dst_candidates.py::test_c6_discard_then_commit_raises
_objstore.py|                p = self._parent(p)|                break|tests/python/test_dst_listings.py::test_listings_cache_machine
_objstore.py|    makedirs = _invalidating(FsfastFileSystem.makedirs)|    makedirs = FsfastFileSystem.makedirs|tests/python/test_dst_listings.py
_objstore.py|        for k in [k for k in self.dircache if k.startswith(prefix) and k != key]:|        for k in []:|tests/python/test_dst_listings.py::test_listings_cache_machine
MUTANTS
    sync_python
    return $failed
}

case "${1:-}" in
    build) build ;;
    test) shift; run_tests "$@" ;;
    mutants) mutants ;;
    *) echo "usage: $0 build|test [pytest args]|mutants" >&2; exit 2 ;;
esac
