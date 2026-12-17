# Reference filesystem (kerchunk / VirtualiZarr / Icechunk): specifications

Retrieved 2026-12-17. Used by: planned Reference FS crate (PLAN §5 Tier 2 #7 "parses JSON and Parquet reference files"; PLAN §6.7 "Reference FS"; GitHub issue #18).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| kerchunk-spec.rst | Reference set spec: Version 0 (`{key: data \| [url] \| [url, offset, length]}`), Version 1 (`version`, `templates`, `gen`, `refs`, base64 `base64:` inline data), and the Parquet reference layout (`.zmetadata` + `<field>/refs.<n>.parq` with `path`/`offset`/`size`/`raw` columns) | https://raw.githubusercontent.com/fsspec/kerchunk/main/docs/source/spec.rst | MIT, LICENSE-kerchunk.txt |
| kerchunk-advanced.rst | kerchunk "advanced" topics: Parquet storage usage, combining, preffs | https://raw.githubusercontent.com/fsspec/kerchunk/main/docs/source/advanced.rst | MIT, LICENSE-kerchunk.txt |
| virtualizarr-data-structures.md | VirtualiZarr `ChunkManifest` / `ManifestArray` (paths, offsets, lengths arrays per chunk grid) | https://raw.githubusercontent.com/zarr-developers/VirtualiZarr/main/docs/explanation/data_structures.md | Apache-2.0, LICENSE-apache-2.0.txt |
| icechunk-spec-v2.1.md | Icechunk on-disk spec 2.1 (current): repo/snapshot/manifest/transaction-log files, virtual chunk refs, storage layout | https://raw.githubusercontent.com/earth-mover/icechunk/main/icechunk-python/docs/docs/reference/spec-v2-1.md | Apache-2.0 (icechunk repo), LICENSE-apache-2.0.txt |
| icechunk-manifest.fbs | Icechunk manifest FlatBuffers schema (`ChunkRef`: inline / native / virtual location, offset, length, checksum) | https://raw.githubusercontent.com/earth-mover/icechunk/main/icechunk-format/flatbuffers/manifest.fbs | Apache-2.0 |
| zarr-v2.0.rst | Zarr storage spec v2 (`.zarray`, `.zgroup`, `.zattrs`, chunk keys `0.0`, dimension separator) | https://raw.githubusercontent.com/zarr-developers/zarr-specs/main/docs/v2/v2.0.rst | CC-BY 4.0 (repo LICENSE), LICENSE-zarr-specs-cc-by-4.0.txt |
| zarr-v3-core.rst | Zarr v3 core spec (`zarr.json`, codecs pipeline, chunk grid, stores abstract interface) | https://raw.githubusercontent.com/zarr-developers/zarr-specs/main/docs/v3/core/index.rst | CC-BY 3.0 per file header / CC-BY 4.0 repo LICENSE |
| zarr-v3-sharding-indexed.rst | Zarr v3 `sharding_indexed` codec (shard index at start/end, inner chunk offset/nbytes pairs: partial reads) | https://raw.githubusercontent.com/zarr-developers/zarr-specs/main/docs/v3/codecs/sharding-indexed/index.rst | CC-BY 3.0 per file header |
| zarr-v3-chunk-key-encoding-default.rst, zarr-v3-chunk-key-encoding-v2.rst | v3 chunk key encodings (`c/0/0` vs `0.0`) | https://raw.githubusercontent.com/zarr-developers/zarr-specs/main/docs/v3/chunk-key-encodings/{default,v2}/index.rst | CC-BY 3.0 per file header |
| parquet-format-readme.md | Apache Parquet file layout (magic, footer length, FileMetaData, row groups, column chunks, pages) | https://raw.githubusercontent.com/apache/parquet-format/master/README.md | Apache-2.0, LICENSE-apache-2.0.txt |
| parquet.thrift | Parquet metadata Thrift IDL (normative definitions) | https://raw.githubusercontent.com/apache/parquet-format/master/src/main/thrift/parquet.thrift | Apache-2.0 |
| LICENSE-apache-2.0.txt, LICENSE-kerchunk.txt, LICENSE-zarr-specs-cc-by-4.0.txt | Licenses for the above (Apache-2.0 text taken from parquet-format; VirtualiZarr and Icechunk use the same license) | repo LICENSE files | — |

## Not committed (fetch with scripts/fetch-specs.sh)
None: every source here is redistributable.

fsspec's own `ReferenceFileSystem` / `LazyReferenceMapper` documentation is the docstrings in `.venv/lib/python3.13/site-packages/fsspec/implementations/reference.py` (fsspec 2026.9.0, BSD-3-Clause); not copied, read it there. Rendered API docs: https://filesystem-spec.readthedocs.io/en/latest/api.html#fsspec.implementations.reference.ReferenceFileSystem

## Notes for implementers
- The behaviour to match is fsspec `ReferenceFileSystem` (`reference.py`, class at line ~606): option names (`fo`, `target_protocol`, `target_options`, `remote_protocol`, `remote_options`, `fs`, `template_overrides`, `simple_templates`, `max_gap`, `max_block`, `cache_size`, ...), Jinja-style `{{u}}` templates in V1, `base64:` inline values, and how `cat_ranges` groups by target and merges with `max_gap`/`max_block`. PLAN §6.7 wants the same grouping done in Rust in one call per target URL.
- Parquet references: `LazyReferenceMapper` reads `.zmetadata` (JSON with `metadata` and `record_size`) and then `<field>/refs.<n>.parq` where `n = chunk_index // record_size` (C-order chunk index). The kerchunk spec text says ">10000,<=20000 would be in refs.2"; the code (`reference.py` lines ~151, ~349) is 0-based, so that range is `refs.1.parq`. Trust the code. Rows: `path` (null = no target), `offset`, `size` (0 with a path = whole file), `raw` (inline bytes).
- Reading Parquet references needs only the footer (last 8 bytes = metadata length + `PAR1`), then the `path/offset/size/raw` column chunks of one row group: two ranged reads per refs file. `parquet.thrift` `FileMetaData`/`ColumnChunk` define those offsets.
- VirtualiZarr and Icechunk are the modern producers: VirtualiZarr can still write kerchunk JSON/Parquet (`to_kerchunk`), and Icechunk virtual chunk refs carry the same (location, offset, length) triple plus optional checksum/etag/last-modified; supporting Icechunk itself is a separate, larger task (snapshots, manifests in FlatBuffers, spec 2.1).
- Zarr v3 sharding means one "chunk" key can itself need a second index lookup (shard index of `offset,nbytes` uint64 pairs, `0xFFFFFFFFFFFFFFFF` for empty); only relevant if the Reference FS is asked to resolve sub-chunk reads.
