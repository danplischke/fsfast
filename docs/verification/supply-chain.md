# Supply chain: cargo-deny and cargo-audit

Part of the formal + quality wave. This page covers the policy files, the CI
job, the triage of every advisory found when the checks were first run
(2026-12-10), and how to run the checks locally.

## Files

| File | Purpose |
|---|---|
| `deny.toml` | cargo-deny policy (advisories, licenses, bans, sources), shared by the main workspace and `fuzz/` |
| `.cargo/audit.toml` | cargo-audit config: the same ignore list, plus `unmaintained`, `unsound` and `yanked` warnings fail the run |
| `.github/scripts/no-registry-wildcards.sh` | fails on `*` version requirements for registry/git dependencies (see "Wildcards" below) |
| `.github/workflows/supply-chain.yml` | CI: `cargo deny check` (workspace + fuzz) and `cargo audit` (workspace + fuzz). Runs on push/PR when a manifest, `Cargo.lock` or the policy changes, daily at 05:17 UTC, and by hand |

## Running locally

```sh
cargo deny check                                                 # main workspace
cargo deny --manifest-path fuzz/Cargo.toml --config deny.toml check
cargo audit                                                      # reads .cargo/audit.toml
cargo audit --file fuzz/Cargo.lock    # run from the repo root so .cargo/audit.toml applies
.github/scripts/no-registry-wildcards.sh
```

Tool versions are pinned in the workflow: cargo-deny 0.22.3 and cargo-audit
0.23.0. The toolchain is `RUST_TOOLCHAIN` (1.100.0).

## Policy

**Advisories.** Vulnerabilities always fail. Crates flagged unmaintained fail
whether they are direct or transitive (`unmaintained = "all"`). Yanked
versions fail too (`yanked = "deny"`). An advisory can only be accepted
through an entry in `advisories.ignore` (deny.toml) and `advisories.ignore`
(.cargo/audit.toml). Each entry needs a reason comment and a row in the
accepted-advisories table below.

**Licenses.** The allow list holds exactly the licenses the current graph
needs, computed with `cargo deny list`. For an `A OR B` expression only one
side has to be allowed:

`Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-3-Clause`,
`CDLA-Permissive-2.0` (webpki-root-certs), `ISC`, `MIT`, `Unicode-3.0` (ICU4X
via idna/url), `Zlib`.

Licenses that appear in `cargo deny list` but are not needed, because every
crate that carries them also offers an allowed alternative: `0BSD`,
`BSD-1-Clause`, `CC0-1.0`, `LGPL-2.1-or-later` (r-efi, which is
`MIT OR Apache-2.0 OR LGPL-2.1-or-later`), `MIT-0` and `Unlicense`. Since
`unused-allowed-license = "warn"`, the list stays tight as dependencies
change.

There is one exception: `NCSA` for `libfuzzer-sys`, which only the `fuzz/`
workspace uses and which is never distributed. Our own `publish = false`
crates are skipped (`licenses.private.ignore = true`), because `fuzz/`'s
`fsfast-fuzz` has no license field.

**Bans.** Duplicate versions only warn. Today the only duplicate is `syn`, at
2.x and 3.x, during the ecosystem migration. For wildcards, see below.

**Sources.** Only crates.io is allowed. There are no git dependencies, and
`allow-git = []`.

### Wildcards

The brief asked for wildcard dependencies to be denied. cargo-deny's
`wildcards = "deny"` cannot express that rule for this workspace. The root
`[workspace.dependencies]` declares the fsfast crates as versionless path
dependencies (`fsfast-core = { path = "crates/fsfast-core" }`), and cargo-deny
counts those as wildcards in every crate without `publish = false`.
`allow-wildcard-paths` only exempts private crates. The run produced 15
"errors" of this kind, all of them path dependencies inside the workspace,
none of them on a registry.

What we did instead:

- `bans.wildcards = "warn"` (with `allow-wildcard-paths = true`).
- `.github/scripts/no-registry-wildcards.sh` (`cargo metadata` + jq) fails
  when any registry or git dependency uses `*`. It runs in the supply-chain
  job for both workspaces. Today it reports none. A negative test on synthetic
  metadata (`serde = "*"`) is flagged, and a path dependency with `*` is not.

A follow-up for whoever owns the root manifest: add `version = "0.1.0"` to
the fsfast path entries in `[workspace.dependencies]`. Publishing needs that
anyway, and with it `wildcards` could become `"deny"`. We did not do it here,
because this track may not edit the root `Cargo.toml` beyond lint settings.

### fuzz/ workspace

`fuzz/` is a separate cargo workspace (cargo-fuzz, nightly-only). It is
checked too: it contains the same fsfast crates plus `libfuzzer-sys`, and it
is built in CI by fuzz.yml. Its `Cargo.lock` is git-ignored
(`fuzz/.gitignore`), so CI checks a fresh resolution. That catches
advisories in the newest semver-compatible versions, not in a pinned lock.
Locally it was checked against the existing `fuzz/Cargo.lock` after the same
updates as the main lock.

## Findings on the first run (2026-12-10)

`cargo audit` on the untouched `Cargo.lock` (advisory DB at 1631 advisories)
reported 5 vulnerabilities, 1 unmaintained crate and 6 yanked versions. The
git-ignored `fuzz/Cargo.lock` showed the same set. `cargo deny check` with
the new policy reported the same advisories and yanked crates, plus the
wildcard false positives described above.

### Fixed by a minimal `cargo update --precise` (patch releases only)

| Advisory | Crate | Locked | Fixed in lock | Title |
|---|---|---|---|---|
| RUSTSEC-2026-0620 | curve25519-dalek | 5.0.0 | 5.1.0 | Scalar multiplication arithmetic bug in AVX-512 backend |
| RUSTSEC-2026-0662 | p521 | 0.14.0 (yanked) | 0.14.1 | can leak private keys used with digest/prehash signing APIs |
| RUSTSEC-2026-0650 | serde_json | 1.0.154 | 1.0.157 | Parsing `Value` from untrusted input can overflow the stack |
| RUSTSEC-2026-0659 | serde_json | 1.0.154 | 1.0.157 | `bool` map key deserialization can produce a non-UTF-8 error message |
| RUSTSEC-2026-0649 | serde_json | 1.0.154 | 1.0.157 | Deserializing `RawValue` from a map skips JSON validation |
| yanked | ecdsa | 0.17.0 | 0.17.1 | (pulled in by the p521 update) |
| yanked | pin-project-lite | 0.2.18 | 0.2.19 | |
| yanked | serde, serde_core, serde_derive | 1.0.229 | 1.0.230 | |

Commands:

```sh
cargo update -p curve25519-dalek --precise 5.1.0
cargo update -p p521 --precise 0.14.1        # also ecdsa 0.17.0 -> 0.17.1
cargo update -p serde_json --precise 1.0.157
cargo update -p pin-project-lite --precise 0.2.19
cargo update -p serde --precise 1.0.230      # also serde_core, serde_derive
```

The `Cargo.lock` diff is 16 lines changed, in 8 version bumps. No other
package moved and no manifest changed. The same commands were applied to the
git-ignored `fuzz/Cargo.lock`. Afterwards `cargo audit`, `cargo deny check`
and the fuzz equivalents all exit 0. For the test runs on the updated lock,
see the track report (`cargo test` of the crates that use serde_json /
russh / p521).

Exposure before the fix: serde_json parses untrusted server responses in the
GCS backend (JSON listings, tokens) and in the fsspec differential harness.
curve25519-dalek and p521 are in the SSH (russh) key exchange and host key
paths of the SFTP backend.

### Accepted (ignored with justification)

| Advisory | Crate | Kind | Why accepted | Remove when |
|---|---|---|---|---|
| RUSTSEC-2026-0543 | chrono 0.4.45 | unmaintained (no fixed release) | Only a transitive dependency (`russh` -> `russh-util` -> `chrono`, SFTP backend). fsfast does not call chrono. No vulnerability is reported against it, and no patched release exists. | russh drops chrono, or a maintained fork appears |

Both `deny.toml` and `.cargo/audit.toml` carry this entry. cargo-deny warns
when an ignore entry stops matching, so a stale entry is noticed.

## Notes

- A new advisory can turn the daily job red with an unchanged lock. The fix is
  then either a `cargo update -p <crate> --precise <patched>`, or an ignore
  entry with a justification plus a row in the table above.

## Review notes (independent review, 2026-12-10)

- The first version of the workflow ran
  `cargo deny --manifest-path fuzz/Cargo.toml check --config deny.toml`.
  cargo-deny 0.22.3 rejects that (`error: unexpected argument '--config'
  found`, exit 2): `--config` is a global option and must precede `check`. The
  fuzz leg of the `deny` job would have failed on every run. Fixed in
  supply-chain.yml, deny.toml's header and the commands above; the corrected
  command exits 0 ("advisories ok, bans ok, licenses ok, sources ok").
- `curve25519-dalek` 5.0.0 -> 5.1.0 is a minor (semver-compatible) bump, not a
  patch bump; the others are patch bumps.
