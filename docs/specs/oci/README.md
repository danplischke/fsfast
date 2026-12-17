# Oracle Cloud Infrastructure Object Storage (native API): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-oci` crate / PLAN.md §5 Tier 3 ("Native OCI ... signing"; the S3-compatible endpoint already works through Tier 1 `fsfast-s3`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| draft-cavage-http-signatures-12.txt | "Signing HTTP Messages" (Cavage/Sporny draft 12): the `Signature` header scheme (`keyId`, `algorithm`, `headers`, `signature`) and signing-string construction that OCI request signing is based on | https://www.ietf.org/archive/id/draft-cavage-http-signatures-12.txt | IETF Internet-Draft, BCP 78/79 (unmodified copy) |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/oci/request-signatures.md | OCI "Request Signatures": required headers per method (`date`/`x-date`, `(request-target)`, `host`, plus `content-length`, `content-type`, `x-content-sha256` for PUT/POST), `keyId` format `<tenancy>/<user>/<fingerprint>`, rsa-sha256, Object Storage exceptions (PutObject/UploadPart body is not hashed) | https://docs.oracle.com/en-us/iaas/Content/API/Concepts/signingrequests.htm | Oracle documentation, proprietary |
| .cache/oci/objectstorage-api-20160918.yaml | Machine-readable Object Storage API (Swagger 2.0, version 20160918): GetObject (`range` header), HeadObject, ListObjects (`prefix`, `start`, `delimiter`, `fields`, `nextStartWith`), PutObject, CreateMultipartUpload/UploadPart/CommitMultipartUpload, CopyObject (async work request), RenameObject, DeleteObject, error models | https://docs.oracle.com/en-us/iaas/api/specs/c69b18d689f4a8981c8e382754fcdec5e5724348bd146172f4c0d20fe94f0a0d.yaml | `info.license: Oracle Corporation`, proprietary |
| .cache/oci/multipart-uploads.md | Multipart upload concepts and limits (when to use multipart, part numbering, commit/abort semantics) | https://docs.oracle.com/en-us/iaas/Content/Object/Tasks/usingmultipartuploads.htm | Oracle documentation, proprietary |
| .cache/oci/api-errors.md | Common API error codes (HTTP status + `code` string) for all OCI services, incl. 429 TooManyRequests and retry guidance | https://docs.oracle.com/en-us/iaas/Content/API/References/apierrors.htm | Oracle documentation, proprietary |

The spec URL is content-addressed and changes when Oracle republishes. If it 404s, look up `objectstorage.specs[0]` in https://docs.oracle.com/en-us/iaas/api/specs/index.json (the API explorer at https://docs.oracle.com/en-us/iaas/api/#/en/objectstorage/20160918/ is a JS app that loads that file).

`fetch.tsv` lists the downloaded `.html` names. The cached `.md` files are their pandoc conversions, made from the `<article>` region with site navigation removed.

## Notes for implementers
- Signing is draft-cavage with OCI-specific rules: read the cached "Request Signatures" page before the draft. For Object Storage PutObject/UploadPart only `(request-target)`, `host` and `date`/`x-date` must be signed (no mandatory `x-content-sha256`), so uploads can be streamed without hashing the body first. The `keyId` and key material come from `~/.oci/config` (profile, `user`, `fingerprint`, `tenancy`, `key_file`, `region`). The same config is read by ocifs `config=`.
- Endpoint: `https://objectstorage.<region>.oraclecloud.com/n/<namespace>/b/<bucket>/o/<object>`. Object names must be percent-encoded in the path. The namespace is per tenancy (GetNamespace `GET /n/`).
- Ranged reads use the standard `Range` header on GetObject. ListObjects pages with `start` and `nextStartWith`, not a continuation token. Set `fields=name,size,etag,md5,timeCreated,timeModified,storageTier` or listings return names only.
- CopyObject is asynchronous (returns `opc-work-request-id`) and copies across regions as well. Within a bucket, use RenameObject for `mv`.
- Machine-readable alternative: the OCI SDKs embed the same models (github.com/oracle/oci-python-sdk, dual-licensed UPL-1.0/Apache-2.0, `src/oci/object_storage/` and `src/oci/signer.py`). They are redistributable, but the SDK tree was deliberately not copied here. Use them as a reference only.
- Reference fsspec implementation: **ocifs** (https://github.com/oracle/ocifs, PyPI `ocifs`, UPL-licensed, URLs `oci://<bucket>@<namespace>/<path>`). Match its option names and `FileInfo` keys.
