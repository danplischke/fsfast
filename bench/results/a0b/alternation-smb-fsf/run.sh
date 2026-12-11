#!/bin/bash
# BEFORE/AFTER: build dirs holding fsf and py/fsfast (see README.md).
: "${BEFORE:?set BEFORE to the before build dir (fsf, py/fsfast)}" "${AFTER:?set AFTER to the after build dir}" "${OUT:=bench/results/a0b}"
cd "$(git rev-parse --show-toplevel)" && eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
for i in $(seq 1 12); do
  for side in before after; do
    [ $side = before ] && B=$BEFORE/fsf || B=$AFTER/fsf
    $B bench smb://127.0.0.1/data/fsbench-ab-$side-$i --json -q -w W3,W4 --count 1000 --file-size 4096 -c 32 -n 5 --warmup 1 --seed 24301 --test-services --create > $OUT/$i-$side.json 2>$OUT/$i-$side.err
    echo "$i $side rc=$? load=$(cut -d' ' -f1 /proc/loadavg)"
  done
done
echo DONE
