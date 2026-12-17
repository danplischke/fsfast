# Zip archive filesystem: specifications

Retrieved 2026-12-17. Used by: planned `fsfast-zip` crate (PLAN §6.7 "Zip/Tar": end-of-central-directory search, Zip64, stored/deflate/zstd entries; GitHub issue #11 compressed/archive layer with random access).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| infozip-extrafld.txt | Info-ZIP catalogue of zip extra fields (Zip64 0x0001, extended timestamp 0x5455 "UT", Unix UID/GID 0x7875 "ux", Info-ZIP Unicode path 0x7075 "up", NTFS 0x000a, ...) | https://raw.githubusercontent.com/madler/unzip/master/proginfo/extrafld.txt (mirror of Info-ZIP UnZip 6.0 `proginfo/extrafld.txt`) | Info-ZIP license (BSD-like), see LICENSE-infozip.txt |
| LICENSE-infozip.txt | Info-ZIP license (2009-Jan-02) | https://raw.githubusercontent.com/madler/unzip/master/LICENSE | — |
| ../compression/rfc1951-deflate.txt | DEFLATE (compression method 8) | https://www.rfc-editor.org/rfc/rfc1951.txt | IETF (unmodified copy) |
| ../compression/rfc8878-zstd.txt | Zstandard (compression method 93) | https://www.rfc-editor.org/rfc/rfc8878.txt | IETF (unmodified copy) |
| ../compression/bzip2-format.txt, ../compression/xz-file-format.txt, ../compression/lz4-frame-format.md | Other method payloads (12 bzip2, 95 xz) if ever supported | see ../compression/README.md | see there |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/zip/appnote.txt | PKWARE APPNOTE.TXT 6.3.11 (rev. 2026-11-06): the .ZIP file format specification (local headers, central directory, EOCD, Zip64 EOCD record/locator, data descriptors, compression method ids, extra-field ids) | https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT | "All Rights Reserved"; §1.3 says use is permitted only by reference and reproduction without written permission from PKWARE is prohibited |

## Notes for implementers
- Opening an archive = find the EOCD record (APPNOTE §4.3.16, signature `PK\x05\x06`) by reading the last 22 + 65535 bytes (max comment) in one ranged read, then, if any field is 0xFFFF/0xFFFFFFFF, the Zip64 EOCD locator (§4.3.15) sitting just before it and the Zip64 EOCD record (§4.3.14); then read the whole central directory in one ranged read. Never scan local headers.
- Entry data offset: the central directory gives the local header offset, but the local header's own filename/extra lengths can differ from the central one, so the real data start needs one small read of the 30-byte local header (fetch it together with the first data range to save a round trip). Zip64 sizes/offsets live in extra field 0x0001 and only the fields that overflowed are present, in fixed order (APPNOTE §4.5.3).
- Random access: method 0 (stored) is directly seekable; method 8 (deflate, RFC 1951 raw, no zlib header) and 93 (zstd) need streaming decode from the entry start (zstd entries with multiple frames could be indexed). Note APPNOTE lists method 20 as deprecated zstd; 93 is current.
- Filenames: general-purpose bit 11 means UTF-8; otherwise CP437 unless the Info-ZIP Unicode Path extra field (0x7075) is present. Use the extended-timestamp field 0x5455 for mtime when present (DOS time is local time, 2-second resolution).
- Reference implementations: fsspec `ZipFileSystem` in `.venv/lib/python3.13/site-packages/fsspec/implementations/zip.py` (paths, `info()` keys, directory synthesis) on top of CPython `zipfile` at `/usr/local/lib/python3.13/zipfile/` (EOCD search in `_EndRecData`, Zip64 handling in `_decodeExtra`).
