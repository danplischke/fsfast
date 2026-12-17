# Native engines (Arrow, DuckDB, GDAL, rasterio): filesystem integration specifications

Retrieved 2026-12-17. Used by: issue #1 (native engines: let pyarrow, DuckDB, GDAL/rasterio read
through fsfast without fsspec's Python machinery in the hot path), PLAN §1 goal 1 (pyarrow via
`FSSpecHandler`, duckdb via fsspec), PLAN §2 comparison table (pyarrow.fs baseline), PLAN W8
real-stack tests; `python/fsfast/`, `crates/fsfast-py`.

Versions: Apache Arrow **26.0.1** (tag `apache-arrow-26.0.1`, matches `pyarrow-26.0.1` in `.venv`);
DuckDB docs **2.0** (current stable section of duckdb-web, commit `64f0555` of 2026-12-17);
GDAL **3.13.4** (tag `v3.13.4`); rasterio **1.5.2** (tag `1.5.2`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| arrow-python-filesystems.rst | pyarrow.fs user guide: `FileSystem` interface, native Local/S3/GCS/Azure/HDFS filesystems and their options, **"Using fsspec-compatible filesystems with Arrow": `PyFileSystem(FSSpecHandler(fs))`**, and using Arrow filesystems with fsspec | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/docs/source/python/filesystems.rst | Apache-2.0 |
| arrow-python-api-filesystems.rst | pyarrow.fs API index (`FileSystem`, `FileInfo`, `FileSelector`, `PyFileSystem`, `FileSystemHandler`, `FSSpecHandler`, ...) | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/docs/source/python/api/filesystems.rst | Apache-2.0 |
| arrow-cpp-io.rst | C++ I/O and filesystem user guide (`arrow::fs::FileSystem`, `RandomAccessFile`, `ReadAt`, URI resolution, filesystem registration) | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/docs/source/cpp/io.rst | Apache-2.0 |
| arrow-cpp-api-filesystem.rst | C++ filesystem API reference index (doxygen directives) | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/docs/source/cpp/api/filesystem.rst | Apache-2.0 |
| arrow-cpp-filesystem.h | The C++ `arrow::fs::FileSystem` interface itself (header; the doxygen source for the page above) incl. `FileSystemFactory` / `RegisterFileSystemFactory` | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/cpp/src/arrow/filesystem/filesystem.h | Apache-2.0 |
| NOTICE-arrow.txt | Arrow NOTICE (Apache-2.0 §4) | https://raw.githubusercontent.com/apache/arrow/apache-arrow-26.0.1/NOTICE.txt | Apache-2.0 |
| LICENSE-apache-2.0.txt | Apache License 2.0 text (copied from `docs/specs/reference/`) | https://www.apache.org/licenses/LICENSE-2.0.txt | Apache-2.0 |
| duckdb-python-filesystems.md | DuckDB Python: `duckdb.register_filesystem(fsspec_fs)` and querying through it | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/docs/2.0/guides/python/filesystems.md | MIT |
| duckdb-httpfs-overview.md | httpfs extension overview (HTTP(S), S3, R2, GCS via S3 API) | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/docs/2.0/core_extensions/httpfs/overview.md | MIT |
| duckdb-httpfs-https.md | httpfs HTTP(S): range requests, HEAD, settings | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/docs/2.0/core_extensions/httpfs/https.md | MIT |
| duckdb-httpfs-s3api.md | httpfs S3 API: secrets, globbing/listing, partial reads, multipart writes, settings | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/docs/2.0/core_extensions/httpfs/s3api.md | MIT |
| duckdb-httpfs-authentication.md | httpfs credential providers / secrets | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/docs/2.0/core_extensions/httpfs/authentication.md | MIT |
| LICENSE-duckdb-web.txt | duckdb-web license | https://raw.githubusercontent.com/duckdb/duckdb-web/64f05555427e08fc4204ecdada699ce5f993b142/LICENSE | MIT |
| gdal-virtual-file-systems.rst | GDAL VSI user docs: `/vsicurl/`, `/vsicurl_streaming/`, `/vsis3/`, `/vsigs/`, `/vsiaz/`, `/vsiadls/`, `/vsiswift/`, `/vsihdfs/`, `/vsiwebhdfs/`, `/vsizip/`, `/vsitar/`, `/vsimem/`, `/vsicached/`, chunk sizes, multi-range, caching | https://raw.githubusercontent.com/OSGeo/gdal/v3.13.4/doc/source/user/virtual_file_systems.rst | MIT (GDAL; `doc/source/license.rst`) |
| gdal-cpl_vsi.h | GDAL VSI C API incl. **plugin VSI**: `VSIFilesystemPluginCallbacksStruct`, `VSIAllocFilesystemPluginCallbacksStruct`, `VSIInstallPluginHandler` (open/read/read_multi_range/stat/read_dir/...); the plugin mechanism has no prose page in the user docs | https://raw.githubusercontent.com/OSGeo/gdal/v3.13.4/port/cpl_vsi.h | MIT (SPDX header) |
| LICENSE-gdal-license.rst | GDAL license page | https://raw.githubusercontent.com/OSGeo/gdal/v3.13.4/doc/source/license.rst | MIT |
| rasterio-vsi.rst | rasterio "Virtual Filesystems" topic incl. **"Python file and filesystem openers"** (`rasterio.open(path, opener=fs)`, required methods) | https://raw.githubusercontent.com/rasterio/rasterio/1.5.2/docs/topics/vsi.rst | BSD-3-Clause |
| rasterio-_vsiopener.pyx | rasterio's opener implementation: registers a GDAL plugin VSI handler (`/vsiriopener/`) whose callbacks call the opener's `open`/`isdir`/`isfile`/`ls`/`mtime`/`size`/`rm` and the file's `read`/`seek`/`tell`/`write`/`get_byte_ranges`; defines the opener ABCs (`FileContainer`, `MultiByteRangeResource`) | https://raw.githubusercontent.com/rasterio/rasterio/1.5.2/rasterio/_vsiopener.pyx | BSD-3-Clause |
| LICENSE-rasterio.txt | rasterio license | https://raw.githubusercontent.com/rasterio/rasterio/1.5.2/LICENSE.txt | BSD-3-Clause |

Installed reference source (cite, do not copy), under `.venv/lib/python3.13/site-packages/`:
`pyarrow/fs.py` (`FSSpecHandler`: calls `fs.info`, `find`, `isdir`, `isfile`, `exists`, `listdir`,
`mkdir`, `rm`, `mv`, `copy`, `open`), `pyarrow/_fs.pyx` (`PyFileSystem`, `FileSystemHandler`).

## Not committed / not fetched
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| (none) | Arrow C Data / C Stream interface | https://arrow.apache.org/docs/format/CDataInterface.html | Not relevant: it exchanges in-memory arrays, not files/filesystems. Skipped on purpose. |

## Notes for implementers
- pyarrow: the zero-effort path is `PyFileSystem(FSSpecHandler(fsfast_fs))`; every Arrow read then
  goes `open_input_file` -> fsfast file object `read`/`seek` with the GIL held per call. A native
  engine (issue #1) means implementing Arrow's C++ `arrow::fs::FileSystem` (`arrow-cpp-filesystem.h`:
  `GetFileInfo`, `OpenInputFile` returning a `RandomAccessFile` with thread-safe `ReadAt`
  (`arrow-cpp-io.rst`; `ReadAsync` lives in `arrow/io/interfaces.h`, not copied), `OpenOutputStream`) or registering a URI scheme through `FileSystemFactory`; the
  Rust side already has the matching pieces (`ReadHandle::read_at` in `crates/fsfast-core/src/fs.rs`,
  parallel ranged reads in `crates/fsfast-engine/src/parallel.rs`). Check: Arrow's `FileInfo`
  wants `mtime` as a timestamp and type NotFound/File/Directory, i.e. a mapping from fsfast `FileInfo`.
- DuckDB: `register_filesystem` accepts any fsspec `AbstractFileSystem`; DuckDB then globs and opens
  through it from Python, so throughput is bounded by the Python file object. Native httpfs is the
  competitor baseline; its S3 settings (`s3_region`, `s3_endpoint`, `s3_url_style`, secrets) are what
  users will compare fsfast's `storage_options` against.
- GDAL: plugin VSI (`VSIInstallPluginHandler` in `gdal-cpl_vsi.h`) is the native hook: a C callback
  table, including `read_multi_range`, so an fsfast handler can serve GDAL's batched range reads
  with `coalesce_ranges` (`crates/fsfast-core/src/range.rs`) and the parallel reader. `/vsis3/`,
  `/vsigs/`, `/vsiaz/`, `/vsicurl/` chunking (`CPL_VSIL_CURL_CHUNK_SIZE`, growing to 128x on
  sequential reads, `VSI_CACHE`) are the baseline behaviour to match or beat.
- rasterio >= 1.4 `opener=` already installs such a plugin handler and calls
  `file_obj.get_byte_ranges(offsets, sizes)` when the opened file has it
  (`MultiByteRangeResource` in `rasterio-_vsiopener.pyx`). Check: adding `get_byte_ranges` to fsfast's
  Python file object (`python/fsfast/_file.py`) would let GDAL's multi-range reads reach fsfast's
  parallel `cat_ranges` path instead of serial `seek`+`read`.
- GDAL's VSI docs also describe `/vsizip/`, `/vsitar/` and `/vsigzip/` semantics, which are useful as a
  second reference for the archive layer (issue #11; see also `docs/specs/zip`, `docs/specs/tar`).
