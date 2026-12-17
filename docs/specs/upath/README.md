# universal_pathlib (UPath): specifications

Retrieved 2026-12-17. Used by: issue #1 (full UPath integration), `python/fsfast/`
(fsspec-compatible classes that UPath will instantiate), PLAN §1 goal 1.

universal_pathlib files are from github.com/fsspec/universal_pathlib at tag **`v0.3.11`**
(latest on PyPI at retrieval; universal_pathlib is not installed in `.venv`). The API reference
pages under `docs/api/` are mkdocstrings stubs (`::: upath.registry...`), so the documented
modules are included as source (`src/`), which is where the docstrings live.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| universal-pathlib-README.md | Upstream README: supported protocols, class hierarchy, public `UPath` API, **"Advanced Usage": registry, subclassing, entry points, `_parse_storage_options`, `_fs_factory`, `_transform_init_args`, `ProxyUPath`**, v0.3 migration | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/README.md | MIT |
| docs-concepts-index.md, docs-concepts-fsspec.md, docs-concepts-upath.md, docs-concepts-special-paths.md | Concept pages: how UPath maps onto fsspec, path/protocol/storage_options model, special paths (local, `file://`, `memory`, chained URLs) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/docs/concepts/ | MIT |
| docs-usage.md | Usage guide | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/docs/usage.md | MIT |
| docs-migration.md | Migration guide (v0.2 -> v0.3 behaviour changes) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/docs/migration.md | MIT |
| docs-api-index.md, docs-api-registry.md, docs-api-implementations.md, docs-api-extensions.md, docs-api-types.md | API reference index pages (list of documented objects; bodies are mkdocstrings directives) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/docs/api/ | MIT |
| src/registry.py | `upath.registry`: `get_upath_class`, `register_implementation`, `available_implementations`, the built-in protocol->class table and the `universal_pathlib.implementations` entry-point group | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/registry.py | MIT |
| src/core.py | `upath.core.UPath`: constructor/protocol resolution, `fs`/`path`/`storage_options` properties, every pathlib method and the fsspec call it delegates to | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/core.py | MIT |
| src/extensions.py | `ProxyUPath` (extending UPath's interface without subclassing per protocol) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/extensions.py | MIT |
| src/_protocol.py | Protocol detection from URLs/paths (`get_upath_protocol`, compatibility checks) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/_protocol.py | MIT |
| src/_stat.py | `UPathStatResult.from_info`: maps fsspec `info()` dicts to `os.stat_result` fields (size, mtime/atime/ctime key lists) | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/_stat.py | MIT |
| src/types__init__.py, src/types__abc.py | `upath.types` protocols (`JoinablePath`, `ReadablePath`, `WritablePath`, `PathInfo`, `StatResultType`); `_abc` re-exports them from the `pathlib_abc` package | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/types/__init__.py, https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/upath/types/_abc.py | MIT |
| LICENSE-universal-pathlib.txt | License text | https://raw.githubusercontent.com/fsspec/universal_pathlib/v0.3.11/LICENSE | MIT |
| pep-0428.rst | PEP 428, the pathlib module (design of pure vs. concrete paths, flavours, semantics) | https://raw.githubusercontent.com/python/peps/main/peps/pep-0428.rst | Public domain (stated in the PEP) |

Links only:
- Python `pathlib` reference: https://docs.python.org/3/library/pathlib.html (PSF docs).
- `pathlib_abc` (the ABCs `upath.types` re-exports): https://github.com/barneygale/pathlib-abc
- Changelog: https://github.com/fsspec/universal_pathlib/blob/main/CHANGELOG.md

## Not committed
Nothing; all sources are MIT or public domain.

## Notes for implementers
- Resolution order (README "UPath's constructor, upath.registry, and subclassing"; `src/registry.py`
  `get_upath_class`): explicitly registered/entry-point class for the protocol, then the built-in
  table (`s3`->`S3Path`, `gs`/`gcs`->`GCSPath`, `az`/`abfs`->`AzurePath`, `sftp`, `smb`, `http`,
  `memory`, `file`/`local`...), then a plain `UPath` for any protocol known to fsspec's registry
  (with a warning). Every path method ends up in `self.fs.<method>` where `fs` comes from
  `fsspec.filesystem(protocol, **storage_options)` unless `_fs_factory` is overridden.
- Consequence for issue #1: if fsfast's classes are registered in fsspec's registry for the same
  protocols (the "default override" question, PLAN §13 open decision 1), UPath picks them up with no
  UPath subclass; only fsfast-specific behaviour (e.g. returning native fsfast objects) would need
  a `ProxyUPath` or a `register_implementation`/entry-point class. Check that fsfast classes
  satisfy what the protocol-specific classes in `upath/implementations/cloud.py` assume (bucket in
  `path`, `_strip_protocol`, `info()` keys `type`/`size`/`name`).
- `core.py` shows which fsspec calls dominate pathlib usage: `info` (`stat`, `is_file`, `is_dir`,
  `exists`), `ls`/`find`/`glob` (`iterdir`, `glob`, `rglob`, `walk`), `open`, `mkdir`, `rm`/`rmdir`,
  `mv` (`rename`), `touch`; these are the fsfast methods (`python/fsfast/_base.py`) to benchmark
  and conformance-test through UPath.
- `stat()` returns a `UPathStatResult` built from the `info()` dict: `mtime` is read from
  a fixed key list (`mtime`, `LastModified`, `last_modified`, `timeModified`, `modificationTime`, `modified_at`, `modify`; gcsfs's `updated` is not among them, `src/_stat.py`), so fsfast's `FileInfo.extra` key
  names must match the references exactly (CLAUDE.md) for UPath to report times.
- PEP 428 is background only; behavioural truth is `core.py` plus the stdlib `pathlib` docs link.
