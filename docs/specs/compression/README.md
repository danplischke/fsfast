# Compression codecs: specifications

Retrieved 2026-12-17. Used by: the compressed/archive layer with random access (GitHub issue #11: tar.gz, zip and friends), fsspec `compression=` support, and the zip/tar crates (../zip, ../tar).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc1950-zlib.txt | zlib container (2-byte header, Adler-32) | https://www.rfc-editor.org/rfc/rfc1950.txt | IETF (unmodified copy) |
| rfc1951-deflate.txt | DEFLATE bit stream (used by gzip, zlib, zip method 8) | https://www.rfc-editor.org/rfc/rfc1951.txt | IETF (unmodified copy) |
| rfc1952-gzip.txt | gzip member format (FEXTRA subfields, CRC-32, ISIZE; multi-member files) | https://www.rfc-editor.org/rfc/rfc1952.txt | IETF (unmodified copy) |
| rfc8878-zstd.txt | Zstandard frames, skippable frames, dictionaries | https://www.rfc-editor.org/rfc/rfc8878.txt | IETF (unmodified copy) |
| zstd-seekable-format.md | Zstandard seekable format: seek table in a trailing skippable frame | https://raw.githubusercontent.com/facebook/zstd/dev/contrib/seekable_format/zstd_seekable_compression_format.md | Permissive notice in file (copy/distribute with notice kept); zstd repo BSD, LICENSE-zstd.txt |
| xz-file-format.txt | .xz container 1.2.1: stream header/footer, blocks, index (random access by block) | https://tukaani.org/xz/xz-file-format.txt | Public domain (stated in §0) |
| lz4-frame-format.md | LZ4 frame format (frame descriptor, block independence flag, content size, checksums) | https://raw.githubusercontent.com/lz4/lz4/dev/doc/lz4_Frame_format.md | Permissive notice in file ("Distribution of this document is unlimited") |
| snappy-format-description.txt | Snappy raw block format | https://raw.githubusercontent.com/google/snappy/main/format_description.txt | BSD-3-Clause, LICENSE-snappy.txt |
| snappy-framing-format.txt | Snappy framing format (stream identifier, chunk types, masked CRC-32C) | https://raw.githubusercontent.com/google/snappy/main/framing_format.txt | BSD-3-Clause, LICENSE-snappy.txt |
| bzip2-format.pdf, bzip2-format.txt | Unofficial bzip2 format specification by Joe Tsai (reverse-engineered from bzip2 1.0.6; there is no official spec). Text copy via `pdftotext -layout` | https://raw.githubusercontent.com/dsnet/compress/master/doc/bzip2-format.pdf | BSD-3-Clause (dsnet/compress repo), LICENSE-dsnet-compress.txt |
| LICENSE-zstd.txt, LICENSE-snappy.txt, LICENSE-dsnet-compress.txt | Licenses for the above | repo LICENSE/COPYING files | — |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/compression/samv1.pdf, .cache/compression/samv1.txt | SAM/BAM spec; §4.1 "The BGZF compression format" (gzip members of at most 64 KiB with a `BC` extra subfield holding the block size, 28-byte EOF block) | https://samtools.github.io/hts-specs/SAMv1.pdf | hts-specs repo has no license file and the document states none |
| .cache/compression/lz4-block-format.md | LZ4 block format (sequences, literals, match offsets, end-of-block rules) | https://raw.githubusercontent.com/lz4/lz4/dev/doc/lz4_Block_format.md | No notice in the file, so the lz4 repo default applies (GPL-2.0-or-later for files outside `lib/`); kept out of the tree to be conservative |

Links only (index ideas for random access into plain gzip, not specs):
- zlib `examples/zran.c` (checkpoint index: 32 KiB window + bit offset every N bytes): https://github.com/madler/zlib/blob/develop/examples/zran.c
- indexed_gzip (Python, seekable gzip via zran-style index, exportable index file): https://github.com/pauldmccarthy/indexed_gzip
- gztool (`.gzi` index files, can index while the file grows): https://github.com/circulosmeos/gztool
- bgzip `.gzi` index (BGZF block offsets, htslib): https://www.htslib.org/doc/bgzip.html

## Notes for implementers
- Which formats are cheaply seekable: BGZF (every block is a standalone gzip member, block size in the `BC` subfield, so a `.gzi`/scan gives an offset map), zstd seekable format (seek table in the final skippable frame: read the 9-byte footer, then the table), xz (stream footer gives index size; the index lists every block's unpadded and uncompressed size, so multi-block xz files from `xz -T`/`--block-size` are seekable), lz4 frames only when blocks are independent *and* you index them yourself. Plain gzip/deflate, single-frame zstd, bzip2 and snappy framing need a checkpoint index built in one pass (zran approach) or a full sequential decode.
- Multi-member gzip (RFC 1952 §2.2) and concatenated zstd/xz/bzip2 streams are legal; decoders must continue after the first member. Gzip ISIZE is size mod 2^32, so it cannot give the uncompressed size of large files.
- fsspec `compression=` names and extensions come from `register_compression` in `.venv/lib/python3.13/site-packages/fsspec/compression.py`: `zip`, `bz2` (.bz2), `gzip` (.gz), `lzma`/`xz` (.lzma/.xz), `snappy` (no extension; framing format), `lz4` (.lz4, frame format via `lz4.frame`), `zstd` (.zst); `fsspec.utils.infer_compression` maps extensions. Match these names and the `infer` behaviour.
- Snappy in fsspec is the framing format (`snappy.StreamCompressor`), not raw blocks; Hadoop/Parquet snappy is raw blocks with their own framing, so do not mix them.
- bzip2 blocks start on bit (not byte) boundaries with a 48-bit magic (π digits), so parallel/random-access bzip2 needs a bit-level scan; the Tsai document §2.2-2.3 covers this.
