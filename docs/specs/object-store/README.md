# Rust `object_store` (and OpenDAL, obstore): specifications

Retrieved 2026-12-17. Used by: issue #6 (object_store adapter: expose fsfast backends as an
`object_store::ObjectStore`, and/or accept one as a backend), `crates/fsfast-core`
(`FileSystem`/`ReadHandle`/`WriteHandle` in `src/fs.rs`), PLAN §2 comparison table (obstore,
OpenDAL as baselines) and PLAN W-series benchmarks.

Versions: `object_store` **0.14.3** (latest stable on crates.io; repo apache/arrow-rs-object-store, tag
`v0.14.3`); OpenDAL **0.60.0** (tag `v0.60.0`; its `object_store_opendal` integration crate at that
tag is 0.61.0); obstore **0.12.1** (tag `py-v0.12.1`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| object_store-lib.rs | **The `ObjectStore` trait** (required: `put_opts`, `put_multipart_opts`, `get_opts`, `get_ranges`, `delete_stream`, `list`, `list_with_offset`, `list_with_delimiter`, `copy_opts`, `rename_opts`) and `ObjectStoreExt` convenience methods; `GetOptions` (`if_match`/`if_none_match`/`if_modified_since`/`if_unmodified_since`/`range`/`version`/`head`), `GetResult`, `ObjectMeta`, `PutOptions`, `PutResult`, **`PutMode` (`Overwrite`/`Create`/`Update(UpdateVersion)`)**, `UpdateVersion`, `Error` (`NotFound`, `AlreadyExists`, `Precondition`, `NotModified`, ...); crate docs sections "Conditional Fetch" and **"Conditional Put"** (optimistic concurrency loop) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/lib.rs | Apache-2.0 |
| object_store-README.md | Crate README: scope, supported stores | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/README.md | Apache-2.0 |
| object_store-multipart.rs | `MultipartUpload` trait (`put_part`, `complete`, `abort`) and `MultipartStore` | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/multipart.rs | Apache-2.0 |
| object_store-upload.rs | `WriteMultipart` (buffering, part size, concurrency) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/upload.rs | Apache-2.0 |
| object_store-path_mod.rs | `object_store::path::Path`: delimiter, percent-encoding, disallowed segments (`.`, `..`, empty) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/path/mod.rs | Apache-2.0 |
| object_store-attributes.rs | `Attributes` (Content-Type, Cache-Control, Content-Disposition, Content-Encoding, Content-Language, user metadata) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/attributes.rs | Apache-2.0 |
| object_store-util.rs | `GetRange` and `coalesce_ranges` (`OBJECT_STORE_COALESCE_DEFAULT` = 1 MiB gap, 10 parallel fetches) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/util.rs | Apache-2.0 |
| object_store-list.rs | `PaginatedListStore` / list options | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/list.rs | Apache-2.0 |
| object_store-registry.rs | URL -> store registry (`ObjectStoreRegistry`) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/registry.rs | Apache-2.0 |
| object_store-aws_precondition.rs | S3 `S3ConditionalPut` / `S3CopyIfNotExists` modes (ETag match, DynamoDB lock, header-based) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/src/aws/precondition.rs | Apache-2.0 |
| LICENSE-object_store.txt, NOTICE-object_store.txt | object_store license and NOTICE (the Apache-2.0 text also covers the OpenDAL files below) | https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/LICENSE.txt, https://raw.githubusercontent.com/apache/arrow-rs-object-store/v0.14.3/NOTICE.txt | Apache-2.0 |
| opendal-concepts.rs | OpenDAL core concepts: `Builder` -> `Operator` -> `Reader`/`Writer`/`Lister`, services, layers | https://raw.githubusercontent.com/apache/opendal/v0.60.0/core/core/src/docs/concepts.rs | Apache-2.0 |
| opendal-vs-object_store.md | OpenDAL's own comparison with object_store (scope, API shape) | https://raw.githubusercontent.com/apache/opendal/v0.60.0/core/core/src/docs/comparisons/vs_object_store.md | Apache-2.0 |
| opendal-object_store-integration-README.md | `object_store_opendal`: `OpendalStore` (OpenDAL operator as an `ObjectStore`) | https://raw.githubusercontent.com/apache/opendal/v0.60.0/integrations/object_store/README.md | Apache-2.0 |
| obstore-README.md | obstore (Python on object_store) README, context only | https://raw.githubusercontent.com/developmentseed/obstore/py-v0.12.1/README.md | MIT |
| LICENSE-obstore.txt | obstore license | https://raw.githubusercontent.com/developmentseed/obstore/py-v0.12.1/LICENSE | MIT |

Links only: docs.rs https://docs.rs/object_store/0.14.3/object_store/ ,
OpenDAL docs https://opendal.apache.org/docs/ , obstore docs https://developmentseed.org/obstore/ .

## Not committed
Nothing; all sources are Apache-2.0 or MIT.

## Notes for implementers
- Trait mapping for an adapter (issue #6), `crates/fsfast-core/src/fs.rs` -> `ObjectStore`:
  `info` -> `head`/`get_opts(head)`; `find` -> `list` (recursive, unordered stream);
  `ls` -> `list_with_delimiter`; `open_read` + `ReadHandle::read_at`/`read_ranges` -> `get_opts(range)`
  / `get_ranges`; `open_write` -> `put_multipart_opts` + `MultipartUpload`; `pipe_file` -> `put_opts`;
  `rm_files` -> `delete_stream`; `cp_file`/`mv_file` -> `copy_opts`/`rename_opts`. object_store has no
  directories: `mkdir`/`rmdir` have no counterpart, and `ObjectMeta` carries only
  `location`/`last_modified`/`size`/`e_tag`/`version` (fsfast `FileInfo.extra` keys are lost).
- Conditional semantics: `PutMode::Create` corresponds to fsfast `WriteMode::CreateNew` (mode `xb`);
  `PutMode::Update(UpdateVersion{e_tag, version})` has **no fsfast equivalent** today (`WriteOptions`
  has `mode` but no if-match). Check before promising full trait coverage; the trait itself does not
  say how a store without conditional writes must answer, but `object_store::Error` has `NotSupported`
  and `NotImplemented` variants, and stores such as S3 make it configurable
  (`object_store-aws_precondition.rs`). Also note `put_opts` must be atomic (no partially visible
  object), which matches fsfast's single-PUT / completed-multipart writes.
  Reads: `ReadOptions.version`/`pin_version` map to `GetOptions.version`/`if_match`.
- Path model differs: `object_store::path::Path` rejects empty, `.` and `..` segments and
  percent-encodes; fsspec/s3fs keys may legally contain them, so an adapter needs an explicit
  escaping policy (see `object_store-path_mod.rs`). Paths are bucket-relative (bucket is store config),
  whereas fsfast paths include the bucket (s3fs convention).
- Range coalescing: object_store's `coalesce_ranges` (`object_store-util.rs`, 1 MiB gap, 10 parallel)
  vs fsfast's `crates/fsfast-core/src/range.rs` (`coalesce_ranges(ranges, max_gap, max_len)`) and
  `crates/fsfast-engine/src/parallel.rs`; worth matching or documenting the difference for benchmarks.
- OpenDAL's `object_store_opendal` shows the "foreign engine as ObjectStore" direction and its known
  gaps; obstore (on object_store) is the PLAN §2 benchmark baseline and "best effort" fsspec adapter.
