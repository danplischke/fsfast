#!/usr/bin/env bash
# The local gate (CLAUDE.md, "Build hygiene"): format check, specification
# coverage, source lints, the dependency list, clippy, a compile check for Windows and tests.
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
step scripts/forgecheck.sh spec check
step scripts/forgecheck.sh lint
step scripts/forgecheck.sh deps check
step cargo clippy "${select[@]}" --all-targets -- -D warnings

# Crates whose Windows code can be checked without a Windows C compiler (the
# others build aws-lc or have Windows-only dependencies; CI covers them).
windows_crates=(core local memory testkit smb-proto smb ftp engine deflate http-proto text)
windows=x86_64-pc-windows-msvc
# Any rustup toolchain that has the target, so that nothing needs installing;
# the `cargo` on PATH may not be rustup's.
toolchain=""
if command -v rustup >/dev/null; then
  while read -r t _; do
    libs=$(rustup run "$t" rustc --print target-libdir --target "$windows" 2>/dev/null || true)
    if [ -n "$libs" ] && [ -d "$libs" ]; then toolchain=$t; fi
  done < <(rustup toolchain list)
fi
for crate in "${windows_crates[@]}"; do
  if [ "$#" -gt 0 ] && [[ " $* " != *" fsfast-$crate "* ]]; then continue; fi
  if [ -z "$toolchain" ]; then
    printf '\n== skipped: no toolchain with the target %s for the Windows check\n' "$windows"
    break
  fi
  targets=(--tests)
  # The engine's dev-dependency criterion compiles C.
  if [ "$crate" = engine ]; then targets=(--lib); fi
  # A target directory of its own: another compiler version would otherwise
  # rebuild everything on each change between the two.
  step env RUSTC="$(rustup which --toolchain "$toolchain" rustc)" RUSTFLAGS="-D warnings" \
    rustup run "$toolchain" cargo check -q --locked --target "$windows" \
    --target-dir "${CARGO_TARGET_DIR:-target}/windows-check" -p "fsfast-$crate" "${targets[@]}"
done

step cargo test "${select[@]}"
if [ "$#" -eq 0 ]; then
  step cargo clippy -p fsfast-sim --all-targets -- -D warnings
  step cargo test -p fsfast-sim
fi
printf '\ngate: ok\n'
