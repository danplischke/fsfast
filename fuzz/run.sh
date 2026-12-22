#!/usr/bin/env bash
# Run the libFuzzer targets for a bounded time each.
#
#   fuzz/run.sh [-t SECONDS] [-p PARALLEL] [TARGET...]
#
# Builds the fuzz binaries (nightly, cargo-fuzz) into target/fuzz unless
# FUZZ_NO_BUILD=1, then runs each TARGET (default: all) for SECONDS
# (default 240) with PARALLEL targets at a time (default 1). The committed
# corpus fuzz/corpus/<target> is read; new inputs go to
# target/fuzz/work/<target>; crashers go to target/fuzz/artifacts/<target>/.
# Exit status is non-zero if any target found a crash. FUZZ_EXTRA_ARGS is
# appended to the libFuzzer flags (e.g. "-fork=1 -ignore_crashes=1" to keep
# going past known crashers). See docs/dst/fuzzing.md.
set -euo pipefail

cd "$(dirname "$0")/.."
secs=240
par=1
while getopts "t:p:" o; do
    case "$o" in
        t) secs="$OPTARG" ;;
        p) par="$OPTARG" ;;
        *) echo "usage: $0 [-t SECONDS] [-p PARALLEL] [TARGET...]" >&2; exit 2 ;;
    esac
done
shift $((OPTIND - 1))

if [ "$#" -eq 0 ]; then
    set -- $(sed -n 's/^name = "\([a-z0-9_]*\)"$/\1/p' fuzz/Cargo.toml | grep -v '^fsfast-fuzz$')
fi

triple="$(rustc +nightly -vV | sed -n 's/^host: //p')"
bindir="target/fuzz/$triple/release"
if [ "${FUZZ_NO_BUILD:-0}" != 1 ]; then
    # Same dependency versions as the main workspace.
    cp Cargo.lock fuzz/Cargo.lock
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo +nightly fuzz build --fuzz-dir fuzz --target-dir target/fuzz -O
fi

run_one() {
    local t="$1"
    local work="target/fuzz/work/$t" art="target/fuzz/artifacts/$t/"
    mkdir -p "$work" "$art" "fuzz/corpus/$t"
    # -rss_limit_mb / -malloc_limit_mb: an attacker-sized allocation is a
    # crash, not a slowdown. -timeout: a single input taking > 10 s is a hang.
    # -max_len: 16 KiB is enough for every parser; deflate_roundtrip, whose
    # encoder needs more than 64 KiB to slide its buffer, expands its input
    # itself (fuzz/targets/src/deflate.rs, `expand`).
    # shellcheck disable=SC2086 # FUZZ_EXTRA_ARGS is a list of flags.
    "$bindir/$t" "$work" "fuzz/corpus/$t" \
        -max_total_time="$secs" -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=1024 \
        -max_len=16384 -artifact_prefix="$art" -print_final_stats=1 \
        ${FUZZ_EXTRA_ARGS:-} >"target/fuzz/$t.log" 2>&1
}

mkdir -p target/fuzz
status=0
running=0
pids=()
names=()
for t in "$@"; do
    run_one "$t" &
    pids+=("$!")
    names+=("$t")
    running=$((running + 1))
    if [ "$running" -ge "$par" ]; then
        wait -n || true
        running=$((running - 1))
    fi
done
wait || true

for t in "${names[@]}"; do
    n=$(find "target/fuzz/artifacts/$t" -type f | wc -l)
    execs=$(sed -n 's/^stat::number_of_executed_units: *//p' "target/fuzz/$t.log" | tail -1)
    cov=$(grep -o 'cov: [0-9]*' "target/fuzz/$t.log" | tail -1)
    echo "$t: ${execs:-?} execs, ${cov:-cov: ?}, $n artifact(s)"
    if [ "$n" -gt 0 ]; then
        status=1
    fi
done
exit "$status"
