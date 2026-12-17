# Dropbox API v2: specifications

Retrieved 2026-12-17. Used by: planned `fsfast-dropbox` crate / PLAN.md §5 Tier 3 ("cloud drives (Dropbox, ...)").

| File | What it specifies | Source URL | License |
|---|---|---|---|
| stone/files.stone | Authoritative definition of the `files` namespace: every route (`download`, `get_metadata`, `list_folder`/`list_folder/continue`, `upload`, `upload_session/start|append_v2|finish|finish_batch_v2`, `copy_v2`, `move_v2`, `delete_v2`, `delete_batch`, `create_folder_v2`, `get_temporary_link`, ...), argument/result/error unions and `FileMetadata`/`FolderMetadata` fields (`content_hash`, `rev`, `server_modified`) | https://github.com/dropbox/dropbox-api-spec/blob/c6becae09b3a1ef7ffee71f9fe360550c0f2a591/files.stone | MIT (stone/LICENSE-dropbox-api-spec) |
| stone/common.stone, async.stone, auth.stone, users_common.stone, file_properties.stone, stone_cfg.stone | Namespaces imported by `files.stone` (path types, `PathRoot`, async job polling, auth errors / rate limits, route attributes `host`/`style`). One change from upstream: the example `oauth2_token` value in `auth.stone` (`TokenFromOAuth1Result`) is replaced by a placeholder, because GitHub's push protection rejects it as a Dropbox access token | same repo and commit | MIT |
| stone/LICENSE-dropbox-api-spec | MIT license text of the spec repo | https://github.com/dropbox/dropbox-api-spec/blob/c6becae09b3a1ef7ffee71f9fe360550c0f2a591/LICENSE | MIT |
| files.openapi.yaml | OpenAPI rendering of the `files` namespace generated in the same repo (`openapi/namespace/files.openapi.yaml`) | same repo and commit | MIT |
| auth.openapi.yaml | OpenAPI rendering of the `auth` namespace (token revoke, auth/rate-limit errors) | same repo and commit, `openapi/namespace/auth.openapi.yaml` | MIT |

Not copied: the combined `openapi/openapi.yaml` (3.8 MB, all namespaces incl. team/sharing/paper) and the team/sharing stones. These are not needed for a filesystem.

## Not committed (fetch with scripts/fetch-specs.sh)
Dropbox's HTTP documentation moved to docs.dropboxapi.com (old www.dropbox.com/developers/... and developers.dropbox.com/... URLs redirect there). Every page has a clean Markdown form at `<page>.md`, which is what is cached (`raw`).

| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/dropbox/request-response-formats.md | RPC vs content-upload vs content-download endpoints, `Dropbox-API-Arg`/`Dropbox-API-Result` headers, **Range requests on content-download endpoints** (single range, 206/416) | https://docs.dropboxapi.com/dropbox-api/docs/technical-reference/request-response-formats.md | Dropbox docs, proprietary (no license grant) |
| .cache/dropbox/json-encoding.md | Escaping non-ASCII in JSON-in-header arguments | .../docs/technical-reference/json-encoding.md | proprietary |
| .cache/dropbox/content-hash.md | `content_hash` algorithm (SHA-256 over the concatenated SHA-256s of 4,194,304-byte blocks) | .../docs/technical-reference/content-hash.md | proprietary |
| .cache/dropbox/data-transport-limit.md, path-root-header-modes.md | Upload data limits; `Dropbox-API-Path-Root` for team spaces | .../docs/technical-reference/... | proprietary |
| .cache/dropbox/guide-performance.md | Upload session batching, concurrent appends, chunk-size guidance | .../docs/performance.md | proprietary |
| .cache/dropbox/guide-error-handling.md | HTTP status meanings, 409 endpoint errors, 429 + `Retry-After` | .../docs/error-handling.md | proprietary |
| .cache/dropbox/guide-detecting-changes.md | Cursors, `list_folder/continue`, longpoll | .../docs/detecting-changes.md | proprietary |
| .cache/dropbox/guide-oauth.md | OAuth 2 flows, short-lived tokens + refresh tokens, PKCE, scopes | .../docs/oauth.md | proprietary |
| .cache/dropbox/http-overview.md | API reference entry page | .../api-reference/overview.md | proprietary |
| .cache/dropbox/files-*.md (15 files) | Per-endpoint pages: download, get_temporary_link, get_metadata, list_folder(+continue), upload, upload_session start/append_v2/finish/finish_batch_v2, copy_v2, move_v2, delete_v2, delete_batch, create_folder_v2 | .../api-reference/user-endpoints/files/<route>.md | proprietary |

## Notes for implementers
- Treat `stone/files.stone` as the source of truth for request/response shapes and error unions. The cached HTTP pages add transport rules the stone does not state: content-download endpoints take arguments in the `Dropbox-API-Arg` header and support one `Range` per request (206 / 416 / 200 when ignored). For parallel ranged reads, `get_temporary_link` returns a plain URL that the shared HTTP transport can hit with ranges.
- `files/upload` takes at most 150 MiB per request. Larger files need upload sessions. In *concurrent* upload sessions, offsets and chunk sizes must be multiples of 2^22 (4 MiB). Otherwise 4 MiB multiples are recommended (guide-performance). Use `upload_session/finish_batch_v2` to commit many files at once (avoids namespace lock contention, see guide-performance).
- Errors: HTTP 409 carries a stone error union in the JSON body (`error_summary`, `error.{".tag"}`). Map `path/not_found`, `path/conflict`, `insufficient_space` etc. to `ErrorKind`. 429/503 carry `Retry-After`.
- Paths are case-insensitive but case-preserving (`path_lower` vs `path_display`). Root is `""`, not `"/"`, in API arguments (e.g. `list_folder` path `""`), and `get_metadata` on the root is unsupported.
- Reference fsspec implementation: **dropboxdrivefs** (https://github.com/fsspec/dropboxdrivefs, BSD; built on the official `dropbox` Python SDK).
