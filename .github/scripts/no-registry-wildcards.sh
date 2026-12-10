#!/usr/bin/env bash
# Fail if any workspace crate declares a registry (crates.io) dependency with
# a `*` version requirement. See docs/verification/supply-chain.md.
#
# Why not cargo-deny's `bans.wildcards = "deny"`: cargo-deny also counts the
# workspace's own path dependencies (`fsfast-core = { path = ... }`, no
# version) as wildcards for every crate that does not set `publish = false`.
# Those can never reach crates.io (`cargo publish` refuses a path dependency
# without a version), so deny.toml only warns about wildcards and this check
# enforces the real rule: no `*` on registry or git dependencies.
#
# Usage: .github/scripts/no-registry-wildcards.sh [--manifest-path PATH]
set -euo pipefail

bad=$(cargo metadata --format-version 1 --no-deps --locked "$@" |
  jq -r '.packages[] as $p | $p.dependencies[]
         | select(.path == null and (.req == "*" or .req == ""))
         | "\($p.name): \(.name) = \"\(.req)\" (\(.kind // "normal"))"')

if [ -n "$bad" ]; then
  echo "::error::wildcard version requirements on registry/git dependencies:"
  echo "$bad"
  exit 1
fi
echo "no wildcard registry/git dependencies"
