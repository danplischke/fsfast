# Specifications for planned filesystems

Protocol and API specifications for the filesystems that `docs/PLAN.md`
schedules but fsfast does not implement yet (§5 tiers 2 and 3, §6.7, and the
archive/compression layer of issue #11). Retrieved 2026-12-17. Each
directory has a `README.md` that lists every document, its source URL and
its license, plus notes for implementers (the sections that matter for
ranged reads, listing, metadata, auth and uploads, and the reference fsspec
implementation to compare against).

**Committed vs. fetched.** The repository is public, so only documents whose
license allows redistribution are committed (IETF RFCs as unmodified text,
Apache-2.0, MIT, BSD, CC-BY, GFDL, public domain). Proprietary or unlicensed
documents (Oracle, Alibaba, Tencent, BytePlus/Volcengine, PKWARE, The Open
Group, ...) are listed in each directory's `fetch.tsv` and downloaded into
`docs/specs/.cache/<fs>/`, which git ignores:

```bash
scripts/fetch-specs.sh
```

`scripts/fetch-specs.sh oss cos` fetches only those directories; files
already present are kept.

| Directory | Filesystem (PLAN) | Committed | Fetched to `.cache` |
|---|---|---|---|
| [`ftp/`](ftp/) | FTP/FTPS (Tier 2 #10, issue #7) | RFC 959, 1123, 2228, 2389, 2428, 2640, 3659, 4217, 7151 | D. J. Bernstein's LIST format notes and `ftpparse.c` |
| [`webdav/`](webdav/) | WebDAV (Tier 2 #11, issue #7) | RFC 4918, 4331, 5689, 8144; Nextcloud WebDAV, chunked upload, bulk upload and search docs (CC BY 3.0); tus protocol | ownCloud Infinite Scale WebDAV and tus upload pages |
| [`zip/`](zip/) | Zip (Tier 2 #8, issue #11) | Info-ZIP extra-field list | PKWARE APPNOTE 6.3.11 |
| [`tar/`](tar/) | Tar (Tier 2 #8, issues #11, #19) | GNU tar manual format chapters (GFDL), libarchive `tar(5)`, WebDataset README | POSIX.1-2024 `pax` (ustar/pax formats), WebDataset format spec |
| [`compression/`](compression/) | Codecs for `compression=` and issue #11 | RFC 1950, 1951, 1952, 8878; zstd seekable format, xz, lz4 frame, snappy, bzip2 (unofficial) | SAM spec (BGZF), lz4 block format |
| [`reference/`](reference/) | Reference FS (Tier 2 #7, issue #18) | kerchunk spec, VirtualiZarr manifests, Icechunk spec v2.1, Zarr v2/v3 core + sharding, Parquet format + thrift | — |
| [`huggingface/`](huggingface/) | Hugging Face `hf://` (Tier 2 #9) | Hub API pages, Xet protocol spec v1.1.0, Git LFS batch/transfer specs, HfFileSystem guide | Hub OpenAPI 3.1 spec |
| [`hdfs/`](hdfs/) | HDFS (Tier 2 #12) | WebHDFS REST API, architecture, erasure coding, HA docs (Hadoop 3.5.0); RPC and data-transfer `.proto` files; hdfs-native README | — |
| [`nfs/`](nfs/) | NFSv4.1 (Tier 3) | RFC 8881, 5662, 7862, 7863, 7530, 5531, 4506, 2203, 5403; extracted `nfs4_1.x` and `nfs4_2.x` | — |
| [`xrootd/`](xrootd/) | XRootD `root://` (Tier 3) | `XProtocol.hh`, `XPtypes.hh` (normative binary definitions, BSD) | XRootD protocol v5.2.0 and GSI PDFs |
| [`oci/`](oci/) | OCI Object Storage (Tier 3) | draft-cavage-http-signatures-12 | Request signatures, Object Storage Swagger spec, multipart, errors |
| [`oss/`](oss/) | Alibaba OSS (Tier 3) | — | V4/V1 signatures, object and multipart APIs, error codes, API metadata JSON |
| [`cos/`](cos/) | Tencent COS (Tier 3) | — | Signature, object and multipart APIs, error codes (Chinese pages) |
| [`tos/`](tos/) | Volcengine TOS (Tier 3) | — | V4 signature, object, multipart and HNS APIs, error codes (BytePlus edition) |
| [`dropbox/`](dropbox/) | Dropbox (Tier 3) | `files` and `auth` stone and OpenAPI specs (MIT) | HTTP docs: Range, content hash, upload sessions, errors |
| [`gdrive/`](gdrive/) | Google Drive (Tier 3) | Drive v3 discovery document; download, upload, search, shared-drive, error and limit guides (CC BY 4.0) | — |
| [`onedrive/`](onedrive/) | OneDrive/SharePoint via Graph (Tier 3) | — | driveItem, upload session, delta, copy/move, errors, throttling pages |

## License judgement calls

Recorded here so they can be revisited; each directory's README has the
detail.

- **Treated as not redistributable:** the XRootD protocol PDF ("All Rights
  Reserved" alongside BSD-style use terms), the Hugging Face Hub OpenAPI
  spec (no license stated), the lz4 block format (no notice of its own; the
  repository default outside `lib/` is GPL-2.0+), the SAM/BGZF spec and the
  WebDataset format doc (no license), and the Microsoft Graph docs (the
  repository carries both a CC BY 4.0 `LICENSE` and a CC BY-NC-ND 3.0
  `LICENSE.md`).
- **Committed on a judgement:** the Google Drive discovery document (no
  footer of its own; Google ships these documents in Apache-2.0 client
  libraries).

## Not covered here

The filesystems fsfast already implements (local, memory, HTTP, S3, SMB,
SFTP, GCS, Azure) were built against their reference implementations and
public documentation; their specifications are not collected in this
directory.
