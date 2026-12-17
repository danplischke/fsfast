# XRootD (root://): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-xrootd` crate (`root://`, docs/PLAN.md §5 Tier 3).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| XProtocol.hh | Authoritative binary definitions of the XRootD protocol (request/response codes, structs, flags); the spec says these supersede the PDF | https://github.com/xrootd/xrootd/blob/3b21bcc3833b868a6ee0fdfb00e5422f2f996034/src/XProtocol/XProtocol.hh (xrootd master 3b21bcc, latest release tag v5.9.9) | Modified BSD for the protocol definition (stated in the file header; the surrounding XRootD software is LGPL-3) |
| XPtypes.hh | `kXR_char`/`kXR_int32`/`kXR_int64` type definitions used by XProtocol.hh | https://github.com/xrootd/xrootd/blob/3b21bcc3833b868a6ee0fdfb00e5422f2f996034/src/XProtocol/XPtypes.hh | Modified BSD (same header) |

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/xrootd/xrootd-protocol-v5.2.0.pdf (+ .txt) | The XRootD Protocol, Version 5.2.0 (A. Hanushevsky, dated 16-June-2026, 202 pages): handshake, kXR_login/auth/protocol, all requests, TLS | https://xrootd.web.cern.ch/doc/dev6/XRdv520.pdf | Says "All Rights Reserved" but also "the protocol specification ... falls under BSD license terms ... may be used for any purpose"; redistribution of the document is not explicitly granted, so cached only |
| .cache/xrootd/xrootd-gsi-protocol.pdf (+ .txt) | XRootD GSI (X.509) authentication protocol | https://xrootd.web.cern.ch/doc/gsidocs/XRootD-GSI-Protocol-Specifications.pdf | No license stated |

## Notes for implementers
- Session setup: initial handshake (spec §2.1), `kXR_protocol` (§4.20, negotiates TLS and signing, §3), `kXR_login` (§4.12), then `kXR_auth` (§4.1) if the server lists security protocols (GSI, krb5, ztn tokens, unix/sss). Requests carry a 2-byte stream id, so many requests can be in flight on one connection: that is the concurrency knob.
- Ranged reads: `kXR_read` (§4.22), vectored `kXR_readv` (§4.23, many ranges in one request: use it for coalesced ranges, with the server's max chunk count/size limits) and `kXR_pgread` (§4.17, CRC32C-checked pages). Large responses come back as `kXR_oksofar` partials; servers may also answer `kXR_wait`/`kXR_redirect` (§2.4, §2.3.3), which a client must follow (redirectors are common in WLCG).
- Listing and metadata: `kXR_dirlist` with the `kXR_dstat` option returns stat info per entry (§4.7), `kXR_stat`/`kXR_statx` (§4.28/4.29), `kXR_locate` (§4.11) for replica lookup, `kXR_query` (§4.21) for checksums (`kXR_Qcksum`) and server config.
- Writes: `kXR_open` (§4.15) with create flags, `kXR_write`/`kXR_pgwrite`/`kXR_writev`, `kXR_sync`, `kXR_close`.
- Reference implementation: fsspec-xrootd (https://github.com/CoffeaTeam/fsspec-xrootd, BSD-3-Clause, `src/fsspec_xrootd/xrootd.py` at 37f9e8b; protocol `root`; not installed in `.venv`). It wraps the C++ XrdCl client via pyxrootd and uses `vector_read` for `cat_ranges`; follow its path handling (`root://host[:port]//path`) and `info()` keys. Cited, not copied.
