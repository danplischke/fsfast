# HTTP(S): specifications

Retrieved 2026-12-17. Used by: `crates/fsfast-http` (replaces fsspec's `http`/`https` filesystem) and `crates/fsfast-http-transport` (the shared HTTP client of every HTTP-based backend); PLAN §6.8 traceability matrix, §7 compliance table ("RFC 9110–9112 (HTTP)").

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc9110-semantics.txt | HTTP semantics: methods, status codes, conditional requests (§13: `If-Match`, `If-None-Match`, `If-Range`, `If-(Un)modified-Since`, 412), range requests (§14: `Range`, `Content-Range`, `Accept-Ranges`, 206/416, multipart/byteranges), validators (§8.8: strong vs weak ETag), redirects (§15.4), `Retry-After` (§10.2.3) | https://www.rfc-editor.org/rfc/rfc9110.txt | IETF Trust (unmodified copy) |
| rfc9111-caching.txt | HTTP caching (`Cache-Control`, freshness, validation); reference for a future response/metadata cache | https://www.rfc-editor.org/rfc/rfc9111.txt | IETF Trust (unmodified copy) |
| rfc9112-http1.1.txt | HTTP/1.1 message syntax, framing (`Content-Length` vs chunked, §6.3 body length), connection reuse and persistence | https://www.rfc-editor.org/rfc/rfc9112.txt | IETF Trust (unmodified copy) |
| rfc9931-http1.1-optimistic-transitions.txt | Updates RFC 9112: security considerations for optimistic protocol transitions (Upgrade/CONNECT) | https://www.rfc-editor.org/rfc/rfc9931.txt | IETF Trust (unmodified copy) |
| rfc9113-http2.txt | HTTP/2 (ALPN `h2`, prior knowledge, flow control windows, stream limits) | https://www.rfc-editor.org/rfc/rfc9113.txt | IETF Trust (unmodified copy) |
| rfc9114-http3.txt | HTTP/3 over QUIC. Reference only: fsfast does not speak HTTP/3 | https://www.rfc-editor.org/rfc/rfc9114.txt | IETF Trust (unmodified copy) |
| rfc3986-uri.txt | URI syntax, percent-encoding, reference resolution (§5), normalization | https://www.rfc-editor.org/rfc/rfc3986.txt | IETF Trust (unmodified copy) |
| rfc6266-content-disposition.txt | `Content-Disposition` in HTTP (possible source of file names) | https://www.rfc-editor.org/rfc/rfc6266.txt | IETF Trust (unmodified copy) |
| rfc8187-header-param-encoding.txt | `filename*=UTF-8''...` parameter encoding used by RFC 6266 | https://www.rfc-editor.org/rfc/rfc8187.txt | IETF Trust (unmodified copy) |
| rfc9530-digest-fields.txt | `Content-Digest` / `Repr-Digest` / `Want-*-Digest` (obsoletes RFC 3230 `Digest`) | https://www.rfc-editor.org/rfc/rfc9530.txt | IETF Trust (unmodified copy) |
| rfc9651-structured-fields.txt | Structured Field Values (obsoletes RFC 8941); the syntax of the RFC 9530 fields | https://www.rfc-editor.org/rfc/rfc9651.txt | IETF Trust (unmodified copy) |
| rfc9846-tls13.txt | TLS 1.3 (July 2026; obsoletes RFC 8446, which the task named) | https://www.rfc-editor.org/rfc/rfc9846.txt | IETF Trust (unmodified copy) |

Links only (not downloaded):
- RFC 7230-7235 (HTTP/1.1, 2014) are obsoleted by RFC 9110/9111/9112; RFC 7233 (ranges) and 7232 (conditionals) are now 9110 §14 and §13. Older code comments citing them map there.
- RFC 8446 (TLS 1.3) is obsoleted by RFC 9846 (included). RFC 3230 (`Digest`, the header fsspec reports) is obsoleted by RFC 9530 (included).
- RFC 7838 (Alt-Svc) and RFC 9000 (QUIC): only matter for HTTP/3 discovery, which fsfast does not implement. https://www.rfc-editor.org/rfc/rfc7838.txt, https://www.rfc-editor.org/rfc/rfc9000.txt
- WHATWG HTML "links" / URL Standard (how browsers resolve `href`): https://html.spec.whatwg.org/, https://url.spec.whatwg.org/ (CC-BY-4.0, large living standards; not needed because fsspec does not parse HTML properly, see below).

## Not committed (fetch with scripts/fetch-specs.sh)
Nothing: every document here is an RFC, copied unmodified. No `fetch.tsv`.

## Notes for implementers
- Reference implementation: fsspec 2026.9.0 `.venv/lib/python3.13/site-packages/fsspec/implementations/http.py`. Options: `simple_links`, `block_size`, `same_scheme`, `size_policy` (deprecated), `cache_type`, `cache_options`, `client_kwargs`, `get_client`, `encoded`, and extra kwargs passed to every aiohttp request. Directory listing (`_ls_real`) is **not** an HTTP feature: it GETs the page and, when `Content-Type` is `text/html` or missing, scrapes links with two regexes (`ex` = `<a href="...">`; `ex2` = any bare `http(s)://...` text when `simple_links=True`), keeps links under the requested URL (`same_scheme` allows http<->https crossing), joins relative ones by plain string concatenation (not RFC 3986 §5 resolution: `./x`, `../x`, `?q`, `#f` are not resolved), drops `..`/`../`, marks names ending in `/` as directories with `size: None`, and retries without the trailing slash when nothing was found. `_file_info` does HEAD (or GET) with `Accept-Encoding: identity`, takes size from `Content-Length` (ignored when a non-identity `Content-Encoding` is present) or `Content-Range`, sets `partial: False` on `Accept-Ranges: none`, and copies `ETag`, `Content-MD5`, `Digest`, `Last-Modified` into the info.
- Where fsfast implements each piece: link scraping `crates/fsfast-http/src/links.rs`; `info` `crates/fsfast-http/src/info.rs`; reads pinned with `If-Match` on strong ETags `crates/fsfast-http/src/handle.rs`; writes `crates/fsfast-http/src/write.rs`; 206/200/416 and `Content-Range` interpretation (RFC 9110 §14) `crates/fsfast-http-transport/src/range.rs`; status-to-ErrorKind mapping and `Retry-After` (delta-seconds and HTTP-date) `crates/fsfast-http-transport/src/error.rs`; HTTP/2 via ALPN or prior knowledge, redirects (`max_redirects`), proxies `crates/fsfast-http-transport/src/client.rs` and `src/config.rs`; TLS is rustls (`crates/fsfast-http-transport/Cargo.toml`).
- Check: when the server gives only a weak ETag (or none), ranged reads are not pinned; RFC 9110 §13.1.4/§13.1.5 allow `If-Unmodified-Since` or an `If-Range` with a strong `Last-Modified` date (§8.8.2.2) as a fallback validator.
- Check: redirects of requests with a streamed body (`put_file` POST/PUT): RFC 9110 §15.4 lets clients rewrite POST to GET on 301/302 and requires 307/308 to repeat the body, which a one-shot stream cannot do; and credentials (`Authorization`, userinfo) should not follow a cross-origin redirect.
- Check: `info` reports the legacy `Digest` header only, as fsspec does; RFC 9530 servers send `Repr-Digest`/`Content-Digest` (structured fields, RFC 9651) instead, which could feed integrity checks.
- Known gaps between spec and real servers (handled or worth testing): servers that ignore `Range` and send 200 with the full body; `Content-Length` of the gzip-encoded body despite `Accept-Encoding: identity`; 206 without `Content-Range`; multipart/byteranges replies to single ranges; `Accept-Ranges` absent although ranges work (fsspec treats only `none` as a refusal).
