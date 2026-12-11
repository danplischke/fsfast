#!/bin/bash
# usage: round.sh SIDE ROUND [extra run.py args...]
side=$1; round=$2; shift 2
: "${BEFORE:?set BEFORE to the before build dir (fsf, py/fsfast)}" "${AFTER:?set AFTER to the after build dir}" "${OUT:=bench/results/a0b}"
cd "$(git rev-parse --show-toplevel)" && eval "$(scripts/test-services.sh env)"
export NO_PROXY=127.0.0.1,localhost
if [ "$side" = before ]; then BIN=$BEFORE; else BIN=$AFTER; fi
export PYTHONPATH=$BIN/py
# Wait (up to 30 min) while heavy builds/proofs run on the machine.
for i in $(seq 180); do pgrep -f "rustc|cbmc|cargo-kani|kani-compiler|cargo (build|test|clippy)|release/dst |pytest" >/dev/null || break; sleep 10; done
{ date -u +%FT%TZ; uptime; df -h / | tail -1; pgrep -fa "rustc|cbmc|kani|cargo|release/dst |pytest" | cut -c1-100; } > $OUT/contention-$side-$round.txt
.venv/bin/python -c "import fsfast; print(fsfast.__file__)"
.venv/bin/python bench/run.py --impls fsfast,fsf -w W1,W2,W3,W4 --profile default --set repeat=5 --fsf $BIN/fsf --out $OUT --label a0b-$side-r$round "$@"
rc=$?
{ echo END; date -u +%FT%TZ; uptime; pgrep -fa "rustc|cbmc|kani|cargo|release/dst |pytest" | cut -c1-100; } >> $OUT/contention-$side-$round.txt
exit $rc
