# Tencent Cloud COS (native XML API): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-cos` crate / PLAN.md §5 Tier 3 ("Native ... Tencent COS ... signing").

No committed documents: Tencent Cloud documentation is proprietary.

## Not committed (fetch with scripts/fetch-specs.sh)
All pages are from the Chinese documentation site cloud.tencent.com (product 436, COS XML API). The English site (www.tencentcloud.com/document/product/436/...) serves a JavaScript bot challenge to non-browser clients, so only the Chinese originals could be fetched. The page IDs are the same on both sites, so a browser can open the English version for any page.

| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/cos/request-signature.md | 请求签名: `q-sign-algorithm=sha1&q-ak&q-sign-time&q-key-time&q-header-list&q-url-param-list&q-signature` (HMAC-SHA1 SignKey/HttpString/StringToSign) | https://cloud.tencent.com/document/product/436/7778 | Tencent docs, proprietary |
| .cache/cos/api-introduction.md, api-operations-list.md, creating-requests-overview.md | API intro, operation list, request construction (endpoints `<bucket>-<appid>.cos.<region>.myqcloud.com`) | .../436/7751, .../436/10111, .../436/31315 | proprietary |
| .cache/cos/common-request-headers.md, common-response-headers.md | Common headers | .../436/7728, .../436/7729 | proprietary |
| .cache/cos/error-codes.md | Error codes (HTTP status, Code) | .../436/7730 | proprietary |
| .cache/cos/api-get-object.md | GET Object (Range) | .../436/7753 | proprietary |
| .cache/cos/api-head-object.md | HEAD Object | .../436/7745 | proprietary |
| .cache/cos/api-put-object.md | PUT Object | .../436/7749 | proprietary |
| .cache/cos/api-get-bucket-list-objects.md | GET Bucket (List Objects: prefix, delimiter, marker, max-keys) | .../436/7734 | proprietary |
| .cache/cos/api-put-object-copy.md, api-upload-part-copy.md | Server-side copy | .../436/10881, .../436/8287 | proprietary |
| .cache/cos/api-delete-object.md, api-delete-multiple-objects.md | Delete | .../436/7743, .../436/8289 | proprietary |
| .cache/cos/api-initiate-multipart-upload.md, api-upload-part.md, api-complete-multipart-upload.md, api-abort-multipart-upload.md, api-list-parts.md | Multipart upload | .../436/7746, 7750, 7742, 7740, 7747 | proprietary |

Not fetched: the whole-product PDF (https://main.qcloudimg.com/raw/document/intl/product/pdf/436_10009_en.pdf, 2905 pages / 62 MB, and the 74 MB Chinese edition). It is a giant aggregate, far over the size budget.

`fetch.tsv` lists the downloaded `.html` names. The cached `.md` files are pandoc conversions of the `J-markdown-box` element (up to the "上一篇" pager), after stripping the site's `span`/`div` wrapper markup so tables survive.

## Notes for implementers
- COS's native signature is **not** SigV4: it is an HMAC-SHA1 scheme with an explicit key time window (`q-key-time`) and lists of signed headers and URL parameters (all lowercased, sorted, URL-encoded). The cached page links each SDK's signer (e.g. `cos-python-sdk-v5/qcloud_cos/cos_auth.py`, MIT). COS also accepts AWS SigV4 on its S3-compatible endpoint, which Tier 1 already covers.
- Bucket names carry the APPID suffix (`examplebucket-1250000000`). Listing is V1-style marker paging (`marker`/`NextMarker`, `IsTruncated`). A ListObjects V2 is not documented in this set.
- Ranged GET and multipart (1 MB to 5 GB parts, up to 10,000 parts) follow S3 semantics. `x-cos-hash-crc64ecma` is returned for integrity checks.
- Reference fsspec implementation: **cosfs** (PyPI `cosfs`, Apache-2.0, "fsspec-compatible filesystem interface for Tencent Cloud COS", built on `cos-python-sdk-v5`; no repository URL is published on PyPI).
