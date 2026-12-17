# OneDrive / SharePoint via Microsoft Graph (driveItem): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-onedrive` crate / PLAN.md §5 Tier 3 ("cloud drives (... OneDrive/SharePoint through Graph)").

No committed documents. See the license note below.

## Not committed (fetch with scripts/fetch-specs.sh)
All files are the Markdown sources of the Microsoft Graph docs from github.com/microsoftgraph/microsoft-graph-docs-contrib, pinned to commit `4bb998e74812261d145795aca75e6ad15d43b6a2` (2026-12-17) and fetched as `raw` from raw.githubusercontent.com. They are the source of learn.microsoft.com/graph. Note that `[!INCLUDE ...]` directives (permissions tables, SDK snippets) are not expanded.

**License judgement call:** the repository root has **two conflicting license files**. `LICENSE` is the CC-BY-4.0 text (with `LICENSE-CODE` = MIT for code), but `LICENSE.md` says the documentation is licensed under **Creative Commons Attribution-NonCommercial-NoDerivs 3.0 United States**. CC BY-NC-ND does not allow redistributing modified or converted copies. Because the grant is ambiguous, these files are treated as not redistributable and kept in `.cache/`. If Microsoft resolves the conflict in favour of CC-BY-4.0, the files can be committed as-is with attribution.

| Cache path | What | Source URL (repo path at the pinned commit) | Why not committed |
|---|---|---|---|
| .cache/onedrive/resource-driveitem.md | `driveItem` resource: properties (`id`, `name`, `size`, `eTag`/`cTag`, `file.hashes`, `folder.childCount`, `parentReference`, `lastModifiedDateTime`), `@microsoft.graph.downloadUrl`, relationships | api-reference/v1.0/resources/driveitem.md | conflicting license (see above) |
| .cache/onedrive/resource-drive.md, resource-onedrive.md | `drive` resource (quota, driveType) and the OneDrive API overview/addressing | api-reference/v1.0/resources/drive.md, onedrive.md | same |
| .cache/onedrive/resource-uploadsession.md, resource-driveitemuploadableproperties.md, resource-hashes.md | Upload session object, properties settable at session creation, hash facet (`quickXorHash`, `sha1Hash`, `sha256Hash`, `crc32Hash`) | api-reference/v1.0/resources/... | same |
| .cache/onedrive/api-drive-get.md | Get drive (`/me/drive`, `/drives/{id}`, `/sites/{id}/drive`, `/groups/{id}/drive`) | api-reference/v1.0/api/drive-get.md | same |
| .cache/onedrive/api-driveitem-get.md | Get item by id or by path (`/root:/path/to/file`) | api-reference/v1.0/api/driveitem-get.md | same |
| .cache/onedrive/api-driveitem-list-children.md | List children, paging via `@odata.nextLink`, `$top`, `$select` | api-reference/v1.0/api/driveitem-list-children.md | same |
| .cache/onedrive/api-driveitem-get-content.md | Download (`/content` → 302 to a pre-authenticated URL), **partial range downloads with `Range` on the `downloadUrl`** | api-reference/v1.0/api/driveitem-get-content.md | same |
| .cache/onedrive/api-driveitem-put-content.md | Simple upload (small files) | api-reference/v1.0/api/driveitem-put-content.md | same |
| .cache/onedrive/api-driveitem-createuploadsession.md | Large-file upload: `createUploadSession`, sequential `PUT` of byte ranges (multiples of 320 KiB, < 60 MiB per request), resume, cancel, conflict behaviour | api-reference/v1.0/api/driveitem-createuploadsession.md | same |
| .cache/onedrive/api-driveitem-post-children.md | Create folder (`@microsoft.graph.conflictBehavior`) | api-reference/v1.0/api/driveitem-post-children.md | same |
| .cache/onedrive/api-driveitem-update.md, api-driveitem-move.md | Rename / move (PATCH `parentReference`/`name`) | api-reference/v1.0/api/driveitem-update.md, driveitem-move.md | same |
| .cache/onedrive/api-driveitem-copy.md | Asynchronous copy (202 + monitor URL) | api-reference/v1.0/api/driveitem-copy.md | same |
| .cache/onedrive/api-driveitem-delete.md, api-driveitem-permanentdelete.md | Delete (recycle bin) and permanent delete | api-reference/v1.0/api/driveitem-delete.md, driveitem-permanentdelete.md | same |
| .cache/onedrive/api-driveitem-delta.md | Delta query: `@odata.nextLink` / `@odata.deltaLink` change enumeration | api-reference/v1.0/api/driveitem-delta.md | same |
| .cache/onedrive/api-driveitem-search.md | Search | api-reference/v1.0/api/driveitem-search.md | same |
| .cache/onedrive/concept-onedrive-concept-overview.md, concept-onedrive-addressing-driveitems.md | Drive/item concepts; path-based addressing and encoding rules | concepts/onedrive-concept-overview.md, concepts/onedrive-addressing-driveitems.md | same |
| .cache/onedrive/concept-errors.md | Graph error response format (`error.code`, `innerError`) and HTTP status table | concepts/errors.md | same |
| .cache/onedrive/concept-throttling.md, concept-throttling-limits.md | 429 / 503 with `Retry-After`; service-specific limits | concepts/throttling.md, concepts/throttling-limits.md | same |
| .cache/onedrive/concept-paging.md, concept-json-batching.md, concept-long-running-actions-overview.md | Paging, `$batch` (up to 20 requests), monitoring async actions (copy) | concepts/paging.md, json-batching.md, long-running-actions-overview.md | same |

Not downloaded: the full Microsoft Graph OpenAPI description (very large, all of Graph). Its location is https://raw.githubusercontent.com/microsoftgraph/msgraph-metadata/master/openapi/v1.0/openapi.yaml, and the CSDL is at https://graph.microsoft.com/v1.0/$metadata. If a machine-readable model is needed, slice the `drives`/`driveItem` paths out of it.

## Notes for implementers
- Address items by path (`/drives/{drive-id}/root:/a/b.txt:`) to avoid ID resolution per segment. Listing is `.../root:/dir:/children` with `$select` and `@odata.nextLink` paging. `drive-id` selects OneDrive personal/business vs a SharePoint document library (`/sites/{site-id}/drive`).
- Ranged reads: fetch the item's `@microsoft.graph.downloadUrl` (short-lived, pre-authenticated) and send `Range` to that URL, **not** to `/content`. The URL needs no `Authorization` header and may expire within minutes. The server may ignore the range and return 200.
- Large uploads: `createUploadSession`, then `PUT` fragments **sequentially** (out-of-order fragments fail), each a multiple of 320 KiB and under 60 MiB. Do not send `Authorization` on the fragment PUTs (it can cause 401). Parallelism has to come from uploading multiple files, not parts.
- Copy is asynchronous (202 + `Location` monitor URL), so poll it. Move/rename is a synchronous PATCH. Throttling is 429/503 with `Retry-After`; honour it via fsfast-engine retry.
- Reference fsspec implementation: **msgraphfs** (https://github.com/acsone/msgraphfs, MIT, PyPI `msgraphfs`).
