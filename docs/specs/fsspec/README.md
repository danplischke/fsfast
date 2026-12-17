# fsspec: API contract specifications

Retrieved 2026-12-17. Used by: `python/fsfast/` (every fsfast Python class is a drop-in
fsspec replacement, CLAUDE.md), `crates/fsfast-py`, PLAN §1 goal 1, §4.6 caching, §6 API
coverage; issue #1 (native engines/UPath build on the fsspec surface), issue #16 (shared block
cache: `simplecache`/`filecache`/`blockcache`).

All files below are from github.com/fsspec/filesystem_spec at tag **`2026.9.0`**, the version
installed in `.venv` (`fsspec-2026.9.0.dist-info`), path `docs/source/<file>`.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| api.rst | API reference index: `AbstractFileSystem`, `AsyncFileSystem`, callbacks, caches, built-in and known implementations | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/api.rst | BSD-3-Clause |
| features.rst | Feature overview: serialisation, instance caching (`skip_instance_cache`), listings cache (`DirCache`), read buffering (`cache_type`), URL chaining (`a::b`), **local file caching: `filecache`/`simplecache`/`blockcache`** (section "Caching Files Locally"), transactions, `cat_ranges`, callbacks, mappers | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/features.rst | BSD-3-Clause |
| developer.rst | Guide for implementers of a new backend (which methods to override, `_strip_protocol`, info dict keys) | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/developer.rst | BSD-3-Clause |
| async.rst | `AsyncFileSystem`: `_`-prefixed coroutines, `mirror_sync_methods`, loop handling, `asynchronous=True`, batch sizes | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/async.rst | BSD-3-Clause |
| intro.rst | Background and design goals | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/intro.rst | BSD-3-Clause |
| usage.rst | `fsspec.open`, `open_files`, `filesystem`, `url_to_fs` usage | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/usage.rst | BSD-3-Clause |
| copying.rst | **Normative `copy`/`get`/`put` semantics**: trailing slashes, existing vs. new targets, `recursive`, `maxdepth`, globs, lists of paths (1a..1i, 2a..2e, 3a..3c cases) | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/docs/source/copying.rst | BSD-3-Clause |
| LICENSE-fsspec.txt | fsspec license text | https://raw.githubusercontent.com/fsspec/filesystem_spec/2026.9.0/LICENSE | BSD-3-Clause |

Link only: changelog, https://filesystem-spec.readthedocs.io/en/latest/changelog.html
(source `docs/source/changelog.rst` at the same tag).

## Normative behaviour: installed source (cite, do not copy)
The docs describe intent; the installed code and the abstract test suite define the behaviour that
fsfast must match. Paths are relative to `.venv/lib/python3.13/site-packages/`:

| Path | What it defines |
|---|---|
| `fsspec/spec.py` | `AbstractFileSystem` (all sync methods and defaults: `find`/`walk`/`glob`/`expand_path`, `cat_ranges`, `copy`/`get`/`put` path expansion, `info` dict shape) and `AbstractBufferedFile` (block-wise reads, `cache_type`, write buffering, `_upload_chunk`/`_initiate_upload`) |
| `fsspec/asyn.py` | `AsyncFileSystem`, `sync()`, `_run_coros_in_chunks`, `mirror_sync_methods`, default batch sizes |
| `fsspec/caching.py` | Read caches selected by `cache_type`: `none`, `mmap`, `readahead`, `adaptive`(`AdaptiveReadaheadCache`), `first`, `blockcache`, `bytes`, `parts`, `background`, `all`; `register_cache` |
| `fsspec/callbacks.py` | `Callback`, `TqdmCallback`, `branched` callbacks used by `get`/`put`/`copy` |
| `fsspec/implementations/cached.py` (+ `cache_mapper.py`, `cache_metadata.py`) | `CachingFileSystem` (`blockcache`), `WholeFileCacheFileSystem` (`filecache`), `SimpleCacheFileSystem` (`simplecache`): options `cache_storage`, `cache_check`, `check_files`, `expiry_time`, `same_names`/`cache_mapper`, `compression` |
| `fsspec/tests/abstract/` (`common.py`, `copy.py`, `get.py`, `put.py`, `mv.py`, `open.py`, `pipe.py`) | The executable form of copying.rst; reusable fixtures any implementation can run |

## Notes for implementers
- copying.rst plus `fsspec/tests/abstract/{copy,get,put}.py` are the conformance target for
  `cp_file`/`copy`/`put`/`get` in `python/fsfast/_base.py` (`copy` ~L1009, `put` ~L1117,
  `get` ~L1221). Check: trailing-slash-on-target and "target exists as directory" cases, and
  `maxdepth` with globs; running the abstract suite against fsfast classes is the cheapest proof.
- Listings cache semantics (features.rst "Listings Caching", `fsspec/dircache.py`) are reproduced in
  `python/fsfast/_objstore.py`; compare `use_listings_cache`, `listings_expiry_time`, `max_paths`.
- `cat_ranges` / `cache_type` / `block_size` (features.rst, `spec.py`, `caching.py`) are what
  pyarrow, zarr and dask drive; fsfast's range coalescing lives in
  `crates/fsfast-core/src/range.rs` (`coalesce_ranges`) and the readahead reader in
  `crates/fsfast-engine/src/reader/`; `python/fsfast/_base.py` `cat_ranges` (~L604) is the bridge.
- Issue #16 / PLAN §4.6: fsspec's `blockcache` stores sparse files plus a JSON/pickle metadata
  file per cache dir that is not multi-process safe; PLAN's native disk block cache intentionally
  differs there, but option names (`cache_storage`, `cache_check`, `expiry_time`, `check_files`,
  `same_names`) and chained-URL syntax (`blockcache::s3://...`, `target_protocol`,
  `target_options`) must carry over unchanged.
- async.rst: fsfast's classes must also work with `asynchronous=True` and expose `_`-prefixed
  coroutines where the reference is an `AsyncFileSystem` (s3fs, gcsfs, adlfs, http); check
  `python/fsfast/_base.py` against `mirror_sync_methods` expectations.
