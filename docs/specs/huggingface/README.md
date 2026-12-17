# Hugging Face Hub (hf://): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-huggingface` crate (`hf://`, replaces `huggingface_hub.HfFileSystem`; docs/PLAN.md §5 Tier 2 #9).

Hub docs come from huggingface/hub-docs at commit 2bf36aac34c7e200ebc47e50114a6d2ef256c7f0; Git LFS docs from git-lfs/git-lfs at 70ab27b7190ed1ff46675cee08bcac90390f5072; HfFileSystem guide from huggingface/huggingface_hub at efaae9d6ae9eb24b03208a91480ed88c4a7be4e1 (latest tag v2.8.0).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| xet-protocol/api.md | Xet protocol specification (v1.1.0): api | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/api.md | Apache-2.0 |
| xet-protocol/auth.md | Xet protocol specification (v1.1.0): auth | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/auth.md | Apache-2.0 |
| xet-protocol/chunking.md | Xet protocol specification (v1.1.0): chunking | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/chunking.md | Apache-2.0 |
| xet-protocol/deduplication.md | Xet protocol specification (v1.1.0): deduplication | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/deduplication.md | Apache-2.0 |
| xet-protocol/download-protocol.md | Xet protocol specification (v1.1.0): download-protocol | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/download-protocol.md | Apache-2.0 |
| xet-protocol/file-id.md | Xet protocol specification (v1.1.0): file-id | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/file-id.md | Apache-2.0 |
| xet-protocol/file-reconstruction.md | Xet protocol specification (v1.1.0): file-reconstruction | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/file-reconstruction.md | Apache-2.0 |
| xet-protocol/hashing.md | Xet protocol specification (v1.1.0): hashing | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/hashing.md | Apache-2.0 |
| xet-protocol/index.md | Xet protocol specification (v1.1.0): index | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/index.md | Apache-2.0 |
| xet-protocol/shard.md | Xet protocol specification (v1.1.0): shard | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/shard.md | Apache-2.0 |
| xet-protocol/upload-protocol.md | Xet protocol specification (v1.1.0): upload-protocol | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/upload-protocol.md | Apache-2.0 |
| xet-protocol/xorb.md | Xet protocol specification (v1.1.0): xorb | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/xet/xorb.md | Apache-2.0 |
| hub/api.md | Hub API endpoints landing page (points to the OpenAPI spec) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/api.md | Apache-2.0 |
| hub/datasets-downloading.md | Downloading files (resolve URLs, hf:// usage) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/datasets-downloading.md | Apache-2.0 |
| hub/models-downloading.md | Downloading files (resolve URLs, hf:// usage) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/models-downloading.md | Apache-2.0 |
| hub/models-uploading.md | Uploading files to repos | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/models-uploading.md | Apache-2.0 |
| hub/rate-limits.md | API, resolver and Hub request rate limits | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/rate-limits.md | Apache-2.0 |
| hub/repositories.md | Repositories overview (git, LFS/Xet, revisions) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/repositories.md | Apache-2.0 |
| hub/security-tokens.md | User access tokens (Bearer auth, fine-grained scopes) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/security-tokens.md | Apache-2.0 |
| hub/storage-buckets-access.md | Storage Buckets access and permissions | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/storage-buckets-access.md | Apache-2.0 |
| hub/storage-buckets.md | Storage Buckets (hf://buckets/..., non-versioned Xet storage) | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/storage-buckets.md | Apache-2.0 |
| hub/storage-limits.md | Repository size and file count limits | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/storage-limits.md | Apache-2.0 |
| hub/xet-storage-deduplication.md | Hub Xet storage docs: deduplication | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/deduplication.md | Apache-2.0 |
| hub/xet-storage-index.md | Hub Xet storage docs: index | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/index.md | Apache-2.0 |
| hub/xet-storage-legacy-git-lfs.md | Hub Xet storage docs: legacy-git-lfs | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/legacy-git-lfs.md | Apache-2.0 |
| hub/xet-storage-overview.md | Hub Xet storage docs: overview | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/overview.md | Apache-2.0 |
| hub/xet-storage-security.md | Hub Xet storage docs: security | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/security.md | Apache-2.0 |
| hub/xet-storage-telemetry.md | Hub Xet storage docs: telemetry | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/telemetry.md | Apache-2.0 |
| hub/xet-storage-using-xet-storage.md | Hub Xet storage docs: using-xet-storage | https://github.com/huggingface/hub-docs/blob/2bf36aac34c7e200ebc47e50114a6d2ef256c7f0/docs/hub/xet/using-xet-storage.md | Apache-2.0 |
| git-lfs-batch.md | Git LFS Batch API (POST /info/lfs/objects/batch), used by the Hub's legacy LFS upload path | https://github.com/git-lfs/git-lfs/blob/70ab27b7190ed1ff46675cee08bcac90390f5072/docs/api/batch.md | MIT |
| git-lfs-basic-transfers.md | Git LFS basic transfer adapter (upload/download/verify actions) | https://github.com/git-lfs/git-lfs/blob/70ab27b7190ed1ff46675cee08bcac90390f5072/docs/api/basic-transfers.md | MIT |
| git-lfs-spec.md | Git LFS pointer file format | https://github.com/git-lfs/git-lfs/blob/70ab27b7190ed1ff46675cee08bcac90390f5072/docs/spec.md | MIT |
| hffilesystem-guide.md | HfFileSystem user guide (hf:// paths, revisions, buckets, integrations) | https://github.com/huggingface/huggingface_hub/blob/efaae9d6ae9eb24b03208a91480ed88c4a7be4e1/docs/source/en/guides/hf_file_system.md | Apache-2.0 |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/huggingface/hub-openapi.json | Hub OpenAPI 3.1 spec (333 paths: tree, paths-info, resolve, preupload, commit, lfs-files, xet-read/write-token, buckets) | https://huggingface.co/.well-known/openapi.json | No license stated (served from huggingface.co, not the Apache-2.0 docs repo) |
| .cache/huggingface/hub-openapi.md | Same OpenAPI spec rendered as Markdown | https://huggingface.co/.well-known/openapi.md | No license stated |

## Notes for implementers
- Reference implementation: `huggingface_hub/hf_file_system.py` (https://github.com/huggingface/huggingface_hub/blob/efaae9d6ae9eb24b03208a91480ed88c4a7be4e1/src/huggingface_hub/hf_file_system.py; huggingface_hub is **not** installed in `.venv`). Protocol `hf`; options `endpoint`, `token`, `block_size`, `expand_info`, `max_workers`, `live_follow`. Paths are `[datasets/|spaces/]<ns>/<repo>[@<rev>]/<path>` and `buckets/<ns>/<bucket>/<path>`; match its `info()` keys exactly (files: `size`, `type`, `blob_id`, `lfs`, `last_commit`, `security`, `xet_hash`; bucket files: `xet_hash`, `mtime`; directories: `tree_id`, `last_commit`).
- Listing and metadata (OpenAPI): `GET /api/{models|datasets|spaces}/{ns}/{repo}/tree/{rev}/{path}` (paginated via the `Link` header, `recursive`, `expand`) and `POST .../paths-info/{rev}` for batched stat of many paths in one request; `treesize` gives folder sizes.
- Ranged reads: `GET /{[datasets/|spaces/]}{ns}/{repo}/resolve/{rev}/{path}` with `Range`; it redirects (302) to a CDN/Xet bridge URL, so cache the redirect target and issue parallel ranges against it. Response headers `X-Repo-Commit`, `ETag`/`X-Linked-Etag`, `X-Xet-Hash` identify content. For Xet-backed files, faster native reads use `xet-read-token` + reconstruction (xet-protocol/download-protocol.md, file-reconstruction.md, api.md).
- Uploads: `POST .../preupload/{rev}` decides regular vs LFS/Xet per file, then upload via Xet (xet-protocol/upload-protocol.md: chunking, xorbs, shards, dedup, `xet-write-token`) or the legacy LFS batch API (git-lfs-batch.md), then `POST .../commit/{rev}` (NDJSON header/file/lfsFile/deletedFile lines; see the OpenAPI spec). Xet chunking/hashing must match the spec bit-for-bit (chunking.md, hashing.md) for dedup to work; PLAN says to coordinate with `hf_xet` (github.com/huggingface/xet-core, Apache-2.0) rather than reimplement.
- Auth is `Authorization: Bearer <token>` (security-tokens.md); respect rate limits and 429 `RateLimit` headers (rate-limits.md), especially for many small `paths-info`/`tree` calls.
