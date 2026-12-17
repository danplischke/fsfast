# Packaging and free-threading: specifications

Retrieved 2026-12-17. Used by: GitHub issue #8 (release readiness: abi3 wheels for CPython 3.10+,
free-threaded wheels, musllinux, PyPI publishing), PLAN §13 open decision 2 (minimum Python version and
free-threading at launch), PLAN §4 "Free-threaded CPython" bullet and §11 release plan; crates
`fsfast-py` (`crates/fsfast-py/Cargo.toml`, `src/lib.rs`), `pyproject.toml`, `.github/workflows/ci.yml` (job `wheels`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| pep-0384.rst | Stable ABI / limited API (`abi3`), `Py_LIMITED_API` | https://raw.githubusercontent.com/python/peps/main/peps/pep-0384.rst | Public domain (stated in PEP) |
| pep-0652.rst | How the stable ABI is maintained (`Misc/stable_abi.toml`, guarantees) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0652.rst | Public domain or CC0-1.0 (stated in PEP) |
| pep-0803.rst | `abi3t`: stable ABI for free-threaded builds (Python 3.15+, wheel tag `abi3.abi3t`), Final | https://raw.githubusercontent.com/python/peps/main/peps/pep-0803.rst | Public domain or CC0-1.0 |
| pep-0427.rst | Wheel 1.0 format (historical; living spec is pypa-binary-distribution-format.rst) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0427.rst | Public domain |
| pep-0517.rst | Build backend interface (`build_wheel`, `build_sdist`, hooks) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0517.rst | Public domain |
| pep-0518.rst | `[build-system] requires` in pyproject.toml | https://raw.githubusercontent.com/python/peps/main/peps/pep-0518.rst | Public domain |
| pep-0621.rst | `[project]` metadata in pyproject.toml (historical; living spec is pypa-pyproject-toml.rst) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0621.rst | Public domain or CC0-1.0 |
| pep-0639.rst | SPDX `license` expressions, `license-files`, deprecation of `License ::` classifiers | https://raw.githubusercontent.com/python/peps/main/peps/pep-0639.rst | Public domain or CC0-1.0 |
| pep-0656.rst | `musllinux_x_y` platform tags | https://raw.githubusercontent.com/python/peps/main/peps/pep-0656.rst | Public domain or CC0-1.0 |
| pep-0703.rst | Optional GIL / free-threaded CPython (`t` ABI flag, `Py_GIL_DISABLED`, `Py_mod_gil`) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0703.rst | Public domain or CC0-1.0 |
| pep-0779.rst | Criteria for "supported" (phase II) free-threaded Python (3.14) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0779.rst | Public domain or CC0-1.0 |
| pep-0740.rst | Index-hosted digital attestations (Trusted Publishing provenance on PyPI) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0740.rst | Public domain or CC0-1.0 |
| pypa-platform-compatibility-tags.rst | Living spec: wheel tags, manylinux (PEP 600 rules), musllinux, macOS/Windows tags, abi3 | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/platform-compatibility-tags.rst | CC-BY-SA-3.0 (PyPA User Guide) |
| pypa-binary-distribution-format.rst | Living spec: wheel file format, RECORD, WHEEL metadata | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/binary-distribution-format.rst | CC-BY-SA-3.0 |
| pypa-source-distribution-format.rst | Living spec: sdist format | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/source-distribution-format.rst | CC-BY-SA-3.0 |
| pypa-core-metadata.rst | Living spec: METADATA fields (Requires-Python, License-Expression, ...) | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/core-metadata.rst | CC-BY-SA-3.0 |
| pypa-pyproject-toml.rst | Living spec: `[build-system]`, `[project]`, `[tool]` tables | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/pyproject-toml.rst | CC-BY-SA-3.0 |
| pypa-license-expression.rst | Living spec: accepted SPDX license expressions | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/license-expression.rst | CC-BY-SA-3.0 |
| pypa-index-hosted-attestations.rst | Living spec: attestation objects/provenance (from PEP 740) | https://github.com/pypa/packaging.python.org/blob/main/source/specifications/index-hosted-attestations.rst | CC-BY-SA-3.0 |
| cpython-free-threading-extensions.rst | CPython howto: C API extensions on the free-threaded build (`Py_mod_gil`, critical sections, borrowed refs) | https://raw.githubusercontent.com/python/cpython/main/Doc/howto/free-threading-extensions.rst | PSF License v2 (Python docs) |
| cpython-free-threading-python.rst | CPython howto: using free-threaded Python (`PYTHON_GIL`, `sys._is_gil_enabled`, perf caveats) | https://raw.githubusercontent.com/python/cpython/main/Doc/howto/free-threading-python.rst | PSF License v2 |
| cpython-stable.rst | C API reference: stable ABI / limited API (incl. `abi3t` on main) | https://raw.githubusercontent.com/python/cpython/main/Doc/c-api/stable.rst | PSF License v2 |
| pyo3-0.30.1-free-threading.md | PyO3 guide: free-threaded support, `gil_used`, thread-safe pyclasses, attaching/detaching threads | https://github.com/PyO3/pyo3/blob/v0.30.1/guide/src/free-threading.md | Apache-2.0 OR MIT |
| pyo3-0.30.1-building-and-distribution.md | PyO3 guide: building and distribution, `abi3`/`abi3t` features, cross-compiling; concatenated with its sub-page `building-and-distribution/multiple-python-versions.md` | https://github.com/PyO3/pyo3/blob/v0.30.1/guide/src/building-and-distribution.md | Apache-2.0 OR MIT |
| maturin-distribution.md | maturin: building/publishing wheels, manylinux/musllinux, zig, sdist, `maturin publish`/`generate-ci` | https://github.com/PyO3/maturin/blob/v1.16.0/guide/src/distribution.md | Apache-2.0 OR MIT |
| maturin-config.md | maturin: `[tool.maturin]` options | https://github.com/PyO3/maturin/blob/v1.16.0/guide/src/config.md | Apache-2.0 OR MIT |
| maturin-metadata.md | maturin: how Cargo.toml/pyproject.toml map to core metadata | https://github.com/PyO3/maturin/blob/v1.16.0/guide/src/metadata.md | Apache-2.0 OR MIT |
| maturin-platform-support.md | maturin: supported platforms/targets policy | https://github.com/PyO3/maturin/blob/v1.16.0/guide/src/platform_support.md | Apache-2.0 OR MIT |

Versions: pyo3 guide at tag v0.30.1 (matches `Cargo.lock`, commit f168538672f2); maturin guide at
v1.16.0 (latest tag; `pyproject.toml` requires `maturin>=1.7,<2`); packaging.python.org at commit
7e6fead22943 (2026-12-16); PEPs and CPython docs from `main` on 2026-12-17.

Links only (not copied):
- PyPI Trusted Publishers docs: https://docs.pypi.org/trusted-publishers/
- PyPA publish action (Trusted Publishing + PEP 740 attestations): https://github.com/pypa/gh-action-pypi-publish
- maturin-action (used by ci.yml): https://github.com/PyO3/maturin-action
- Free-threading compatibility guide / status tracker: https://py-free-threading.github.io/
- PEP 809 ("Stable ABI for the Future") was withdrawn; not fetched.

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/packaging/pep-0600.rst | PEP 600 `manylinux_x_y` (glibc-versioned) tags | https://raw.githubusercontent.com/python/peps/main/peps/pep-0600.rst | The PEP has no Copyright section and the python/peps repo has no LICENSE file; treated as unclear. Its normative content lives on in pypa-platform-compatibility-tags.rst (committed). |

## Notes for implementers
- Today's build: `crates/fsfast-py/Cargo.toml` enables pyo3 `abi3-py310`, `crates/fsfast-py/src/lib.rs`
  declares `#[pymodule(gil_used = false)]`, and the `wheels` job in `.github/workflows/ci.yml` builds
  abi3 wheels with `PyO3/maturin-action` for manylinux_2_28 x86_64/aarch64, macOS universal2 and Windows x64.
  **Check:** free-threaded CPython cannot load `abi3` wheels (PEP 703, PEP 803; pyo3 guide
  "`Py_LIMITED_API`/`abi3`/`abi3t`"), so 3.13t/3.14t need separate version-specific `cp313t`/`cp314t` wheels,
  and from 3.15 an `abi3t` wheel (pyo3 0.30.1 features `abi3t`/`abi3t-py315`; enabling `abi3` + `abi3t`
  picks per target, see pyo3-0.30.1-building-and-distribution.md). No musllinux leg exists yet (PEP 656;
  maturin `--manylinux musllinux_1_2` or `--zig`).
- PLAN §13 decision 2: PEP 779 sets the criteria for free-threading being "supported" (3.14); PEP 703's
  `Py_mod_gil` is what `gil_used = false` sets. The cpython-free-threading-extensions.rst howto and
  pyo3-0.30.1-free-threading.md list the hazards (shared mutable state in pyclasses, borrowed references,
  `PyDict` iteration) to review in `crates/fsfast-py/src/` (`filesystem.rs`, `file.rs`, `buffer.rs`, `runtime.rs`).
- Metadata: **check** `pyproject.toml` uses `license = { text = "Apache-2.0 OR MIT" }` plus `License ::`
  classifiers; PEP 639 / pypa-pyproject-toml.rst deprecate both in favour of `license = "Apache-2.0 OR MIT"`
  (SPDX) and `license-files`. maturin-metadata.md shows how maturin fills `license` (from pyproject or Cargo `package.license`); confirm the built wheel's METADATA carries `License-Expression`.
- Publishing: use PyPI Trusted Publishing (OIDC, no stored token) with PEP 740 attestations
  (pypa-index-hosted-attestations.rst); `maturin publish` or `pypa/gh-action-pypi-publish` both work.
  manylinux tag rules (glibc symbol versions, allowed libs) are in pypa-platform-compatibility-tags.rst;
  `auditwheel`/maturin's built-in check enforces them.
- Reference projects to compare against: other PyO3/maturin projects shipping abi3 + free-threaded wheels
  (e.g. `cryptography`, `pydantic-core`, `orjson`) and `maturin generate-ci github` output.
