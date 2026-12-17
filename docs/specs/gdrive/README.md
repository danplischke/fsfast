# Google Drive API v3: specifications

Retrieved 2026-12-17. Used by: planned `fsfast-gdrive` crate / PLAN.md §5 Tier 3 ("cloud drives (... Google Drive ...)").

| File | What it specifies | Source URL | License |
|---|---|---|---|
| drive-v3-discovery.json | Machine-readable Drive v3 API (Google discovery document, `revision` 20261215): all resources/methods (`files.get` with `alt=media`, `files.list` with `q`/`pageToken`/`fields`/`supportsAllDrives`/`includeItemsFromAllDrives`/`corpora`/`driveId`, `files.create`/`update` incl. `mediaUpload` resumable protocol paths, `files.copy`, `files.delete`, `drives.*`, `changes.*`) and the `File` schema | https://www.googleapis.com/discovery/v1/apis/drive/v3/rest | Google developer content under CC-BY 4.0 (judgement call, see below) |
| guide-downloads.md | Downloading blob content (`alt=media`), **partial download with `Range`**, exporting Workspace docs, `acknowledgeAbuse`, revisions | https://developers.google.com/workspace/drive/api/guides/manage-downloads | CC-BY 4.0 (code samples Apache-2.0) |
| guide-uploads.md | Simple / multipart / **resumable** uploads (session URI, `PUT` chunks in 256 KiB multiples, `308 Resume Incomplete`, resuming with `Content-Range: */N`) | https://developers.google.com/workspace/drive/api/guides/manage-uploads | CC-BY 4.0 |
| guide-search.md | `files.list` search, `q` queries, **pagination with `pageToken`/`nextPageToken`**, `fields` | https://developers.google.com/workspace/drive/api/guides/search-files | CC-BY 4.0 |
| guide-ref-search-terms.md | Query-term reference (`'<id>' in parents`, `name = '...'`, `trashed = false`, `mimeType`) | https://developers.google.com/workspace/drive/api/guides/ref-search-terms | CC-BY 4.0 |
| guide-folder.md | Folders as `application/vnd.google-apps.folder`, `parents`, moving files between folders (`addParents`/`removeParents`) | https://developers.google.com/workspace/drive/api/guides/folder | CC-BY 4.0 |
| guide-about-files.md | File types: blobs vs Google Workspace docs vs shortcuts, IDs | https://developers.google.com/workspace/drive/api/guides/about-files | CC-BY 4.0 |
| guide-shareddrives.md, guide-enable-shareddrives.md | Shared drives and the `supportsAllDrives`/`includeItemsFromAllDrives`/`corpora`/`driveId` parameters | https://developers.google.com/workspace/drive/api/guides/about-shareddrives, .../enable-shareddrives | CC-BY 4.0 |
| guide-errors.md | Error responses (400/401/403 `rateLimitExceeded`/`userRateLimitExceeded`/`storageQuotaExceeded`, 404, 429, 5xx) and exponential backoff | https://developers.google.com/workspace/drive/api/guides/handle-errors | CC-BY 4.0 |
| guide-performance.md | `fields` partial responses, gzip, batching | https://developers.google.com/workspace/drive/api/guides/performance | CC-BY 4.0 |
| guide-limits.md | Usage quotas and limits (per-user and per-project request quotas) | https://developers.google.com/workspace/drive/api/guides/limits | CC-BY 4.0 |

Attribution: Markdown files are © Google LLC, licensed under CC-BY 4.0 (https://creativecommons.org/licenses/by/4.0/), with code samples under Apache-2.0. They were converted from HTML with pandoc and site navigation was removed. Each file starts with a source/attribution line. The footer of every fetched developers.google.com page reads: "Except as otherwise noted, the content of this page is licensed under the Creative Commons Attribution 4.0 License, and code samples are licensed under the Apache 2.0 License" (verified 2026-12-17; the downloads page says "Last updated 2026-09-03 UTC").

License judgement call for `drive-v3-discovery.json`: the discovery document is served from googleapis.com, not developers.google.com, so it carries no footer. It was committed because it is Google's published API description (the same descriptions appear on developers.google.com under the CC-BY footer), and Google itself redistributes discovery documents in Apache-2.0 client libraries (e.g. `googleapiclient/discovery_cache/documents/` in google-api-python-client). If stricter handling is wanted, move it to `.cache/gdrive/` and re-fetch from the URL above.

## Not committed
Nothing. Everything needed is redistributable.

## Notes for implementers
- Drive is ID-addressed, not path-addressed. A path must be resolved segment by segment with `files.list q="'<parentId>' in parents and name = '<seg>' and trashed = false"`. Names are not unique within a folder, so the backend must define what happens with duplicates (compare gdrive-fsspec's behaviour). Cache ID lookups aggressively.
- Ranged reads: `GET https://www.googleapis.com/drive/v3/files/<id>?alt=media` with a single `Range` header (guide-downloads, "Partial download"). Google Workspace documents (Docs/Sheets) have no bytes and must be exported, so give them size `None` or skip them.
- Resumable uploads: chunk sizes must be multiples of 256 KiB except the last chunk. Status 308 means continue, and an interrupted session is resumed by sending an empty `PUT` with `Content-Range: */<total>` and reading the `Range` of the 308 reply.
- Always send `supportsAllDrives=true` (and `includeItemsFromAllDrives=true` + `corpora`/`driveId` on list) or shared-drive items are invisible. Request only the needed `fields` (e.g. `nextPageToken, files(id,name,mimeType,size,modifiedTime,md5Checksum,parents)`) for listing speed.
- Reference fsspec implementation: **gdrive-fsspec** (https://github.com/fsspec/gdrive-fsspec, BSD-3-Clause, PyPI `gdrive-fsspec`, formerly `fsspec/gdrivefs`; not to be confused with the unrelated FUSE project `gdrivefs` on PyPI).
