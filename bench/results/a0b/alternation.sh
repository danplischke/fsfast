#!/bin/bash
# usage: BEFORE=dir AFTER=dir alternation.sh OUTDIR PAIRS run.py-args...
: "${BEFORE:?set BEFORE to the before build dir (fsf, py/fsfast)}" "${AFTER:?set AFTER to the after build dir}" "${OUT:=bench/results/a0b}"
out=$1; n=$2; shift 2; mkdir -p $out
cd "$(git rev-parse --show-toplevel)" && eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
for i in $(seq 1 $n); do
  for side in before after; do
    [ $side = before ] && B=$BEFORE || B=$AFTER
    PYTHONPATH=$B/py .venv/bin/python bench/run.py --fsf $B/fsf --profile default --set repeat=5 --out $out --label a0b-$side-alt$i "$@" > $out/$i-$side.log 2>&1
    echo "$i $side rc=$? load=$(cut -d' ' -f1 /proc/loadavg) $(pgrep -fa 'rustc|/dst run|pytest' | wc -l)"
  done
done
echo DONE
