#!/usr/bin/env bash
# Determinism-contract lint (docs/dst/contract.md). Warn-only in Phase 0:
# exits 0 unless a crate listed in scripts/dst/deny-crates.txt has findings
# or a release build would compile the `sim` feature.
#
#   scripts/dst/lint.sh            grep lint + shared-state site list +
#                                  release-features check
#   scripts/dst/lint.sh --clippy   also clippy with scripts/dst/clippy.toml
#                                  (production targets only; a full clippy
#                                  build of the workspace)
#
# Extra arguments after --clippy are passed to cargo (e.g. -j 2, -p crate).
set -uo pipefail
cd "$(dirname "$0")/../.."

status=0
gh=()
[ -n "${GITHUB_ACTIONS:-}" ] && gh=(--github)

echo "== dst grep lint (scripts/dst/lint.py)"
python3 scripts/dst/lint.py "${gh[@]}" || status=1

echo
echo "== dst shared-state site list (scripts/dst/sites.py)"
python3 scripts/dst/sites.py "${gh[@]}" || status=1

echo
# Release builds must not compile the simulation hooks (no build; also a
# blocking step of its own in CI).
scripts/dst/release-features.sh || status=1

if [ "${1:-}" = "--clippy" ]; then
    shift
    echo
    echo "== dst clippy (scripts/dst/clippy.toml, warn-only)"
    # Only the two dst lints, as warnings, on production targets. The lint
    # levels are not part of the build fingerprint of dependencies, so this
    # reuses the ordinary clippy build of all dependencies.
    deny=()
    while read -r c; do
        c="${c%%#*}"; c="${c// /}"
        [ -n "$c" ] && deny+=("$c")
    done < scripts/dst/deny-crates.txt
    CLIPPY_CONF_DIR="$PWD/scripts/dst" cargo clippy --workspace --lib --bins "$@" -- \
        -A clippy::all -W clippy::disallowed_methods -W clippy::disallowed_types \
        || status=1
    if [ ${#deny[@]} -gt 0 ]; then
        args=()
        for c in "${deny[@]}"; do args+=(-p "$c"); done
        CLIPPY_CONF_DIR="$PWD/scripts/dst" cargo clippy "${args[@]}" --lib --bins "$@" -- \
            -A clippy::all -D clippy::disallowed_methods -D clippy::disallowed_types \
            || status=1
    fi
fi
exit $status
