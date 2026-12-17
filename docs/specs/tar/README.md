# Tar archive filesystem: specifications

Retrieved 2026-12-17. Used by: planned `fsfast-tar` crate (PLAN §6.7 "Zip/Tar": "builds an index in one pass and can cache it next to the archive"; GitHub issue #19 shard loader for tar shards, issue #11 compressed/archive layer).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| tar.5 | libarchive tar(5) man page (mdoc source): v7, ustar, pax, GNU, star, Solaris, AIX, Mac OS X variants; header layout, typeflags, pax keywords, GNU sparse/longname | https://raw.githubusercontent.com/libarchive/libarchive/master/libarchive/tar.5 | BSD-2-Clause (header of the file; LICENSE-libarchive.txt) |
| gnu-tar-manual-formats.md | GNU tar manual: "Basic Tar Format" (struct posix_header, star/GNU headers, typeflags), GNU extensions, sparse formats (old GNU, PAX 0.0/0.1/1.0), "Controlling the Archive Format", portability (v7/ustar/gnu/posix, PAX keywords, checksumming, large/negative values in base-256) | https://www.gnu.org/software/tar/manual/html_node/ pages Standard, Extensions, Sparse-Formats, Old-GNU-Format, PAX-0, PAX-1, Formats, Portability, old, ustar, gnu, posix, PAX-keywords, Checksumming, Large-or-Negative-Values, Other-Tars | GFDL 1.3+ (notice at top of file; LICENSE-gfdl-1.3.txt) |
| webdataset-readme.md | WebDataset format conventions (samples = files sharing a basename up to the first dot; shard naming with brace ranges) and library usage | https://raw.githubusercontent.com/webdataset/webdataset/main/README.md | BSD-3-Clause (NVIDIA), LICENSE-webdataset.txt |
| LICENSE-libarchive.txt, LICENSE-gfdl-1.3.txt, LICENSE-webdataset.txt | Licenses for the above | libarchive COPYING; https://www.gnu.org/licenses/fdl-1.3.txt; webdataset LICENSE | — |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/tar/posix-pax.html, .cache/tar/posix-pax.md | POSIX.1-2024 `pax` utility: normative ustar interchange format, pax extended header format and keywords, cpio format | https://pubs.opengroup.org/onlinepubs/9799919799/utilities/pax.html | The Open Group / IEEE copyright, no redistribution grant |
| .cache/tar/webdataset-format-spec.txt | "WebDataset File Format Specification" (longer spec linked from the README; Google Doc exported as text) | https://docs.google.com/document/d/18OdLjruFNX74ILmgrdiCI9J1fQZuhzzRBCHV9URWto0/export?format=txt | No license stated on the Google Doc |

## Notes for implementers
- Index pass: walk 512-byte headers and skip data by `round_up(size, 512)`; with a seekable backend this is one small ranged read per member (or batched readahead), never a full download. A pax `x` header or GNU `L`/`K` (long name/link) entry modifies the *next* header; `g` headers are global. The index (name, data offset, size, mtime, mode, type, link target) is what PLAN §6.7 caches next to the archive.
- Sizes > 8 GiB: pax `size` keyword, or GNU base-256 encoding (high bit of first byte set; GNU manual "Large or Negative Values"). Names > 100 bytes: ustar `prefix` field (155 bytes), pax `path`, or GNU `././@LongLink`. Checksums: some writers compute signed sums; accept both (GNU manual "Checksumming Problems").
- Sparse members (GNU old format, PAX 0.0/0.1/1.0) store a map; PAX 1.0 puts the map at the start of the data area. Decide whether to support or reject them.
- Compressed tar (`.tar.gz`, `.tar.zst`, ...) is only randomly accessible with a codec-level index; see ../compression/README.md (BGZF, zstd seekable, xz blocks, gzip checkpoint indexes).
- WebDataset (#19): a sample is all members sharing the key before the first `.` in the basename; shards are usually read sequentially, so prefer large streaming reads over the index for that path.
- Reference implementations: fsspec `TarFileSystem` in `.venv/lib/python3.13/site-packages/fsspec/implementations/tar.py` (builds an `index` dict; `index_store` option; `compression=` inference) and CPython `tarfile` at `/usr/local/lib/python3.13/tarfile.py`. fsspec also has `implementations/libarchive.py`.
