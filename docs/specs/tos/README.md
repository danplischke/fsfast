# Volcengine TOS (Torch Object Storage, native API): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-tos` crate / PLAN.md §5 Tier 3 ("Native ... Volcengine TOS signing").

No committed documents: Volcengine and BytePlus documentation is proprietary.

## Not committed (fetch with scripts/fetch-specs.sh)
The pages come from the **BytePlus** English documentation (docs.byteplus.com/en/docs/tos). BytePlus is the international edition of the same TOS service and API. The Volcengine originals (www.volcengine.com/docs/6349/...) are Chinese and use numeric page IDs that are hard to discover.

**Conversion note:** these pages are JavaScript apps, so `pandoc` on the HTML yields only the shell. The page markdown is embedded in the HTML as `window._ROUTER_DATA` → `loaderData[...].curDoc.MDContent` (or `.Content` when that is markdown rather than a JSON delta). The cached `.md` files are that field verbatim, with a source comment and title added. Under load, the site sometimes returns an 11.5 KB stub page without that data. A fetch script should check for this and retry after a pause.

| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/tos/signature-v4.md | Header signature: `TOS4-HMAC-SHA256`, `x-tos-date`, `x-tos-content-sha256`, scope `<date>/<region>/tos/request`, canonical request, signing-key derivation | https://docs.byteplus.com/en/docs/tos/reference-signature-mechanism_1 | BytePlus/Volcengine docs, proprietary |
| .cache/tos/presigned-url.md | Query-string signature (`X-Tos-Algorithm`, `X-Tos-Credential`, ...) | .../reference-including-a-signature-in-the-url | proprietary |
| .cache/tos/api-overview.md, common-parameters.md | API list, common headers | .../reference-api-overview, .../reference-common-parameters | proprietary |
| .cache/tos/error-codes-overview.md, codes-in-response.md | Error response format (JSON body with `Code`, `Message`, `EC`; `x-tos-ec` header) and code table | .../Error-code-overview, .../reference-codes-in-response | proprietary |
| .cache/tos/api-getobject.md, api-headobject.md | GetObject (Range), HeadObject | .../reference--getobject, .../reference-headobject | proprietary |
| .cache/tos/api-putobject.md, api-appendobject.md, api-setobjectmeta.md | PutObject, AppendObject, SetObjectMeta | .../reference-putobject, ... | proprietary |
| .cache/tos/api-listobjectsv2.md | ListObjectsV2 (`list-type=2`, `continuation-token`, `delimiter`, `max-keys`) | .../reference-listobjectsv2 | proprietary |
| .cache/tos/api-copyobject.md, api-uploadpartcopy.md | Server-side copy | .../reference-copyobject, .../reference-uploadpartcopy | proprietary |
| .cache/tos/api-deleteobject.md, api-deletemultiobjects.md | Delete | .../reference-deleteobject, .../reference-deletemultiobjects | proprietary |
| .cache/tos/api-createmultipartupload.md, api-uploadpart.md, api-completemultipartupload.md, api-abortmultipartupload.md, api-listparts.md, api-listmultipartuploads.md | Multipart upload | .../reference-<operation> | proprietary |
| .cache/tos/api-renameobject.md, hns-overview.md, hns-api-list.md | Hierarchical-namespace (HNS) buckets: atomic RenameObject, directory semantics, API differences | .../Renameobject, .../What-is-hierarchical-namespace, .../API-list-hierarchical-bucket | proprietary |
| .cache/tos/hns-fsp-overview.md | TOS file-system-protocol (FSP) overview | .../tos-fsp-overview | proprietary |

`fetch.tsv` lists the downloaded `.html` names. See the conversion note above: use the embedded `MDContent`, not pandoc.

## Notes for implementers
- TOS signing is structurally SigV4 with TOS names: `TOS4-HMAC-SHA256`, `x-tos-*` headers and a `tos/request` scope terminator. An AWS SigV4 signer can be parameterised rather than rewritten. Endpoints look like `https://<bucket>.tos-<region>.volces.com` (native). TOS also has a separate S3-compatible endpoint (`tos-s3-<region>...`), which Tier 1 already covers.
- GetObject `Range` requires a lower bound (`bytes=start-end` or `bytes=start-`). Suffix ranges (`bytes=-N`) are not documented, so footer reads (Parquet, zip) need the size from HEAD first.
- UploadPart: every part except the last must be at least 5 MB. Errors carry an `EC` code (also in `x-tos-ec`) that is more specific than `Code`. Attach it as a `Detail`.
- HNS buckets support real directories and an atomic `RenameObject`, which matters for fsspec `mv`. Flat buckets do not.
- Reference fsspec implementation: **tosfs** (https://github.com/fsspec/tosfs, Apache-2.0; options `key`, `secret`, `endpoint_url`, `region`). BytePlus documents it under "tosfsspec overview".
