# WebDAV (incl. Nextcloud / ownCloud): specifications

Retrieved 2026-12-17. Used by: planned `crates/fsfast-webdav` (replaces `webdav4`); docs/PLAN.md §5 Tier 2 and §6.7 ("PROPFIND (Depth 1, plus Depth infinity when allowed), MOVE, COPY, MKCOL, ranged GET, and the Nextcloud chunked-upload protocol").

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc4918-webdav.txt | WebDAV core: PROPFIND/PROPPATCH (§9.1-9.2), MKCOL (§9.3), DELETE/PUT (§9.6-9.7), COPY/MOVE (§9.8-9.9), Depth/Destination/Overwrite headers (§10), multistatus XML, live properties (§15) | https://www.rfc-editor.org/rfc/rfc4918.txt | IETF Trust (unmodified copy) |
| rfc4331-quota.txt | `DAV:quota-available-bytes` / `DAV:quota-used-bytes` properties | https://www.rfc-editor.org/rfc/rfc4331.txt | IETF Trust (unmodified copy) |
| rfc5689-extended-mkcol.txt | Extended MKCOL (MKCOL with a body setting properties) | https://www.rfc-editor.org/rfc/rfc5689.txt | IETF Trust (unmodified copy) |
| rfc8144-prefer.txt | `Prefer: return=minimal` and `depth-noroot` for WebDAV (smaller PROPFIND responses; listing without the parent entry) | https://www.rfc-editor.org/rfc/rfc8144.txt | IETF Trust (unmodified copy) |
| nextcloud-webdav-basic.rst | Nextcloud WebDAV: endpoints (`/remote.php/dav/files/{user}/`), PROPFIND properties (`oc:fileid`, `oc:permissions`, `oc:size`, `nc:*`), PUT/GET/MOVE/COPY, `OC-Checksum` | https://github.com/nextcloud/documentation/blob/master/developer_manual/client_apis/WebDAV/basic.rst | CC BY 3.0 (© Nextcloud documentation contributors; unmodified copy) |
| nextcloud-chunked-upload.rst | Nextcloud chunked upload v1 and v2 (`/remote.php/dav/uploads/{user}/{id}`, MKCOL + numbered PUTs + MOVE `.file`, `Destination`, `OC-Total-Length`) | https://github.com/nextcloud/documentation/blob/master/developer_manual/client_apis/WebDAV/chunking.rst | CC BY 3.0 (as above) |
| nextcloud-bulk-upload.rst | Nextcloud bulk upload of many small files in one multipart request | https://github.com/nextcloud/documentation/blob/master/developer_manual/client_apis/WebDAV/bulkupload.rst | CC BY 3.0 (as above) |
| nextcloud-webdav-search.rst | Nextcloud SEARCH (RFC 5323 DASL) for server-side find/glob | https://github.com/nextcloud/documentation/blob/master/developer_manual/client_apis/WebDAV/search.rst | CC BY 3.0 (as above) |
| tus-protocol.md | tus resumable upload protocol 1.0 (used by ownCloud Infinite Scale uploads) | https://github.com/tus/tus-resumable-upload-protocol/blob/main/protocol.md | MIT (see tus-LICENSE.txt) |
| tus-LICENSE.txt | MIT license text for tus-protocol.md | https://github.com/tus/tus-resumable-upload-protocol/blob/main/LICENSE.txt | MIT |

Nextcloud documentation license verified from the repository's `COPYING` (CC BY 3.0 Unported) and README "License" section. Attribution: "Nextcloud documentation, https://github.com/nextcloud/documentation, CC BY 3.0, https://creativecommons.org/licenses/by/3.0/".

Errata (links only): [4918](https://www.rfc-editor.org/errata/rfc4918), [4331](https://www.rfc-editor.org/errata/rfc4331); 5689 and 8144 had none on the retrieval date. Not fetched: RFC 3744 (WebDAV ACL; only `DAV:current-user-privilege-set` would matter and Nextcloud exposes `oc:permissions` instead), RFC 2518 (obsoleted by 4918), RFC 5323 (SEARCH/DASL, only if server-side search is implemented). HTTP semantics (conditional requests, Range/206, ETag) come from RFC 9110, which obsoletes RFC 7232/7233; it is not duplicated here (see the http specs group).

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/webdav/ocis-webdav.md | ownCloud Infinite Scale WebDAV API (spaces endpoints `/dav/spaces/{id}`, properties) | https://owncloud.dev/apis/http/webdav/ | Site states no license; source file no longer at the edit link in the Apache-2.0 ocis repo |
| .cache/webdav/ocis-tus-upload.md | ownCloud Infinite Scale resumable upload (tus) and its capabilities | https://owncloud.dev/apis/http/tus_upload/ | As above |

ownCloud Classic (OC10) docs (https://doc.owncloud.com, sources in github.com/owncloud/docs-server and owncloud/docs.owncloud.com) are AGPL-3.0 and have no developer page for file operations or chunking; OC10 "new chunking" (`/remote.php/dav/uploads/`) is the same protocol as Nextcloud chunking v1, so nothing was fetched from there.

## Notes for implementers
- Listing and info: PROPFIND with `Depth: 1` and an explicit `<prop>` list (`resourcetype`, `getcontentlength`, `getlastmodified`, `getetag`, `getcontenttype`); `Depth: infinity` is optional and servers may refuse it with 403 `propfind-finite-depth` (RFC 4918 §9.1). Nextcloud refuses it unless the admin enabled it (not covered by the fetched docs; verify against a live server). `Prefer: depth-noroot, return=minimal` (RFC 8144) trims responses where supported.
- Ranged reads are plain HTTP `Range` GETs (RFC 9110 §14); reuse `fsfast-http-transport` and the engine's parallel ranged reads. Check `ETag` with `If-Match` to detect changes between ranges.
- COPY/MOVE take an absolute `Destination` URL and `Overwrite: T|F` (RFC 4918 §10.3, §10.6); MKCOL fails with 409 when the parent is missing (so `makedirs` walks up) and 405 when it exists.
- Large uploads: Nextcloud chunking v2 needs the `Destination` header on every request, chunk numbers 1-10000 and chunks 5 MB-5 GB (except the last), upload dirs expire after 24 h idle; chunks can upload in parallel, then `MOVE .file` assembles. Clients commonly set mtime with the `X-OC-Mtime` header (not in the fetched docs; check webdav4 and Nextcloud server sources). oCIS uses tus instead (`Tus-Resumable`, `Upload-Offset`, PATCH).
- Reference client: `webdav4` 0.11.0 (MIT; https://github.com/skshetry/webdav4, `webdav4/fsspec.py`, protocols `webdav`/`dav`). It is not installed in `.venv`; install it in a scratch venv to read its option names and `info()` keys rather than copying code.
