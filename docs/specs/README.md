# Specifications

The protocol, API, format and platform specifications fsfast is built
against: the backends it implements, the filesystems `docs/PLAN.md`
schedules (§5 tiers 2 and 3, §6.7), and the interfaces the PLAN and the
open GitHub issues depend on. Retrieved 2026-12-17. Each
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

## Implemented backends

For conformance work (PLAN §6.8 traceability matrices, §7). Each README also
maps the spec to the crate files that implement it and lists spec
requirements worth checking against the code (marked "check", not
confirmed bugs).

| Directory | Backend | Committed | Fetched to `.cache` |
|---|---|---|---|
| [`s3/`](s3/) | `fsfast-s3` | botocore S3 model (service, endpoint rules, paginators, waiters), SigV4 test suite (aws-c-auth) | AWS S3 API reference, SigV4 (incl. chunked and trailing checksums), checksums, conditional writes, directory buckets, consistency |
| [`gcs/`](gcs/) | `fsfast-gcs` | JSON API v1 discovery document; JSON and XML API, resumable/multipart upload, preconditions, retry, signed URL, HMAC and transcoding docs (CC BY 4.0); RFC 6749, 6750, 7519, 7523 | — |
| [`azure/`](azure/) | `fsfast-azure` | Blob (2025-01-05, 2027-03-07) and Data Lake (2026-06-06) OpenAPI specs (MIT) | Storage REST docs: Shared Key, SAS, blob and DFS operations, error codes; Entra ID token flows |
| [`http/`](http/) | `fsfast-http`, `fsfast-http-transport` | RFC 9110–9114, 9931, 3986, 6266, 8187, 9530, 9651, 9846 (TLS 1.3) | — |
| [`smb/`](smb/) | `fsfast-smb`, `fsfast-smb-proto` | SPNEGO, GSS-API, Kerberos and channel-binding RFCs | MS-SMB2, MS-FSCC, MS-DTYP, MS-ERREF, MS-SPNG, MS-NLMP, MS-KILE, MS-DFSC, MS-XCA |
| [`sftp/`](sftp/) | `fsfast-sftp` | SFTP drafts -02 (v3) and -13, OpenSSH `PROTOCOL` files, SSH RFCs 4250–4256 and extensions, current SSH drafts | — |

Local and memory have no protocol of their own; the OS interfaces behind
the local backend are in [`os-io/`](os-io/).

## Planned filesystems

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

## Interfaces, formats and platforms

| Directory | Used by | Committed | Fetched to `.cache` |
|---|---|---|---|
| [`fsspec/`](fsspec/) | Every Python class (the drop-in contract) | fsspec 2026.9.0 docs: API, features and caching, async, copying semantics | — |
| [`upath/`](upath/) | Issue #1 | universal_pathlib 0.3.11 docs and source of its registry/subclass API; PEP 428 | — |
| [`engines/`](engines/) | Issue #1 | Arrow filesystem docs and `filesystem.h`; DuckDB fsspec and httpfs docs; GDAL virtual file systems and `cpl_vsi.h`; rasterio opener | — |
| [`object-store/`](object-store/) | Issue #6 | `object_store` 0.14.3 trait and conditional semantics; OpenDAL and obstore context | — |
| [`packaging/`](packaging/) | Issue #8, PLAN §13 decision 2 | PEPs 384, 427, 517, 518, 621, 639, 652, 656, 703, 740, 779, 803; PyPA specs; CPython free-threading docs; PyO3 0.30.1 and maturin guides | PEP 600 |
| [`observability/`](observability/) | Issue #9 | OpenTelemetry spec 1.63.0, OTLP and protos, semantic conventions 1.46.0 (HTTP, RPC, object stores); W3C Trace Context and Baggage | — |
| [`gpu/`](gpu/) | Issue #12 | DLPack, CUDA Array Interface, array API interchange, KvikIO docs | GPUDirect Storage / cuFile, nvCOMP |
| [`encryption/`](encryption/) | Issue #17 | age v1, Tink streaming AEAD and wire format, AWS S3 Encryption Client v3 and Encryption SDK message format, RFC 5116/8439/5869/8452, NIST SP 800-38D | AWS S3EC guide pages, Azure client-side encryption |
| [`os-io/`](os-io/) | `fsfast-local`, issues #16, #20, #21 | Linux man-pages (copy_file_range, FICLONE, O_DIRECT, statx, memfd, unix(7), ...), liburing pages, macOS and Windows file APIs | io_uring paper, macOS clonefile/copyfile, POSIX pages |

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
  Also the Microsoft Open Specifications (copies are granted "to develop
  implementations", not for public redistribution), the AWS documentation
  site (AWS Site Terms), the Azure Storage REST pages (their source
  repository is private), and pages whose repositories state conflicting
  licenses (Entra/Azure docs).
- **Committed on a judgement:** the Google Drive and Cloud Storage discovery
  documents (no license of their own; Google ships them in Apache-2.0 and
  BSD client libraries).
- **Edited copies:** example credentials that GitHub push protection rejects
  are replaced by placeholders (Dropbox `auth.stone`, GCS `ya29.` tokens and
  HMAC keys, the age example identity); each README says where.
