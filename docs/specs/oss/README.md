# Alibaba Cloud OSS (native API): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-oss` crate / PLAN.md §5 Tier 3 ("Native ... Alibaba OSS ... signing").

No committed documents: all Alibaba Cloud documentation is proprietary.

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/oss/signature-v4.md | V4 signature (`OSS4-HMAC-SHA256`, `x-oss-content-sha256`, credential scope `<date>/<region>/oss/aliyun_v4_request`, canonical request) | https://www.alibabacloud.com/help/en/oss/developer-reference/recommend-to-use-signature-version-4 | Alibaba Cloud docs, proprietary |
| .cache/oss/signature-v1-legacy.md | Legacy V1 `OSS AccessKeyId:Signature` header signature | https://www.alibabacloud.com/help/en/oss/developer-reference/include-signatures-in-the-authorization-header | proprietary |
| .cache/oss/api-operations-list.md | API overview, operations by function | https://www.alibabacloud.com/help/en/oss/developer-reference/list-of-operations-by-function | proprietary |
| .cache/oss/common-http-headers.md | Common request/response headers | https://www.alibabacloud.com/help/en/oss/developer-reference/common-http-headers | proprietary |
| .cache/oss/api-getobject.md | GetObject (Range, `x-oss-range-behavior`) | https://www.alibabacloud.com/help/en/oss/developer-reference/getobject | proprietary |
| .cache/oss/api-headobject.md, api-getobjectmeta.md | HeadObject / GetObjectMeta | .../developer-reference/headobject, .../getobjectmeta | proprietary |
| .cache/oss/api-listobjectsv2.md | ListObjectsV2 (continuation-token, delimiter, fetch-owner) | https://www.alibabacloud.com/help/en/oss/developer-reference/listobjectsv2 | proprietary |
| .cache/oss/api-putobject.md, api-appendobject.md | PutObject, AppendObject | .../putobject, .../appendobject | proprietary |
| .cache/oss/api-copyobject.md | CopyObject | .../copyobject | proprietary |
| .cache/oss/api-deleteobject.md, api-deletemultipleobjects.md | DeleteObject, DeleteMultipleObjects | .../deleteobject, .../deletemultipleobjects | proprietary |
| .cache/oss/api-initiatemultipartupload.md, api-uploadpart.md, api-uploadpartcopy.md, api-completemultipartupload.md, api-abortmultipartupload.md, api-listparts.md, api-listmultipartuploads.md | Multipart upload family | .../developer-reference/<operation> | proprietary |
| .cache/oss/error-codes-c-sdk.md | Server error code table (Code, HTTP status, meaning) | https://www.alibabacloud.com/help/en/oss/developer-reference/error-handling-3 | proprietary |
| .cache/oss/oss-api-meta-2019-05-17.json | Machine-readable API metadata (ROA style, 146 APIs, parameters, `errorCodes`) used by Alibaba's OpenAPI explorer | https://api.aliyun.com/meta/v1/products/Oss/versions/2019-05-17/api-docs.json | proprietary |

The full list with exact URLs is in `fetch.tsv`. The page `developer-reference/error-responses` that the docs link to returns Alibaba's 404 page. The error table above comes from the C SDK error-handling page instead.

`fetch.tsv` lists the downloaded `.html` names. The cached `.md` files are their pandoc conversions, made from the `<article class="product-description markdown-body">` region.

## Notes for implementers
- OSS is close to S3 but not identical: XML bodies use different element names in places, headers are `x-oss-*`, and the V4 signature uses its own string-to-sign and scope (`aliyun_v4_request`). The V4 doc links reference signer implementations in github.com/aliyun/alibabacloud-oss-python-sdk-v2 (`signer/v4.py`, Apache-2.0) and the Go SDK v2.
- Ranged GET: per the GetObject page, an invalid range returns the whole object (200, no `Content-Range`), so always check the status. OSS also offers opt-in multi-range GET (`x-oss-multi-range-behavior: multi-range`, up to 50 ranges, billed per range). The `x-oss-range-behavior: standard` header (S3-style 416 handling) is not described in the cached pages, so verify it before relying on it.
- ListObjectsV2 uses `continuation-token` / `NextContinuationToken`, with an `encoding-type=url` option for keys with control characters.
- Multipart: parts 100 KB to 5 GB, up to 10,000 parts. UploadPartCopy supports server-side ranged copy, useful for `copy` of large objects.
- Reference fsspec implementation: **ossfs** (https://github.com/fsspec/ossfs, Apache-2.0; uses `oss2`). It is built on `oss2`/`aiooss2`, and `endpoint` is a constructor option. Read its source for the remaining option names and `info()` keys.
