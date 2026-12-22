# Phase plan: fsfast's own HTTP client (tier 3 of the dependencies plan)

Status: **draft for review**, written 2026-12-22 by the planning agent of the phase gate (CLAUDE.md, "Phase gate", step 1). No code exists for it. It needs the independent review (step 2), the answers to its findings (step 3) and the owner's approval (step 4) before the first code. A change of scope goes into this file first.

Parent: `docs/phases/dependencies-plan.md` (approved 2026-12-22). This plan is its "Tier 3" (section 6, steps 3.1 to 3.5) and inherits its decisions D1, D3, D4, D6, D7, D8, D9, D10. Section 14 of this file lists every place where it differs from the parent.

Statements that were not checked against a source or a run are marked **(not verified)**. Sizes of code that does not exist are **estimates**.

What was read: `CLAUDE.md`; the parent plan in full; `docs/PLAN.md` 4.8, 4.9 (knob inventory, loops 7 and 8, safety rules), 6.2, 8.2 to 8.5; `docs/DST_PLAN.md` section 5; `docs/adr/0002-http-client.md`; all of `crates/fsfast-http-transport` (src and tests); the transport's call sites in `fsfast-http`, `fsfast-s3`, `fsfast-gcs`, `fsfast-azure`, `fsfast-chaos`; `crates/fsfast-sim/src/net.rs` and `tests/spike_wire.rs`; `spec-coverage/documents.tsv` and the row files of RFC 9110, 9112, 9113, 7541, 3986, 3492, 7617, 8305; `docs/resource-ledger.tsv`; `docs/BENCHMARKS.md` (method, netem); `bench/README.md`, `bench/netem/profiles.toml`; `docs/dst/fuzzing.md`, `.github/workflows/fuzz.yml`; `crates/fsfast-ssh` (layout, manifests, test names); `forgecheck.deps`, `forgecheck.toml`, `scripts/gate.sh`, `scripts/test-services.sh`; `cargo tree` for reqwest; the sources of reqwest 0.13.5, hyper 1.13.0, hyper-util 0.1.21, h2 0.4.20 and tower-http 0.6.11 in the local cargo registry, for the defaults cited below.

---

## 1. Scope

In scope:

1. An HTTP/1.1 client (RFC 9112, RFC 9110) and an HTTP/2 client (RFC 9113, RFC 7541) of our own, on tokio, `tokio-rustls` and `rustls-platform-verifier` (D7), behind the existing `HttpClient`/`Request`/`Response` API of `fsfast-http-transport`.
2. Our own value types for what reqwest re-exports into public signatures: `Method`, `StatusCode`, `Version`, `HeaderName`, `HeaderValue`, `HeaderMap`, the `header` constants (step 3.2).
3. Everything reqwest, hyper, hyper-util, h2 and tower-http do for us today (section 2.3): pool, connector, address fallback, TLS setup and ALPN, proxies, redirects, error classification.
4. The four items of D10/section 14 item 6 of the parent: HTTP/2 to a proxy, fallback on `HTTP_1_1_REQUIRED`, a PING liveness probe, more than one HTTP/2 connection per origin.
5. The specification rows, tests, fuzz targets, simulation tests, ledger rows and benchmarks of sections 3 to 5 and 9.
6. The removal of reqwest (and with it hyper, hyper-util, h2, http, tower, tower-http from the non-test graph), an ADR that supersedes ADR-0002, and updates of `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5.

Out of scope:

- **HTTP/3 and QUIC.** Not used today (`reqwest` is built with `rustls`, `http2`, `stream` only: `crates/fsfast-http-transport/Cargo.toml:22`).
- **A URL parser.** D6 keeps `url` and `idna` for now, so `Url` stays `url::Url` (section 14, difference 1). The RFC 3986 and RFC 3492 rows stay `planned` for the later D6 work.
- **Content decoding** (gzip, br, zstd). Off on purpose today (ADR-0002); stays off.
- **A cookie jar, a cache (RFC 9111), WebSockets and extended CONNECT (RFC 8441), server push, priorities (RFC 9218), Alt-Svc, 0-RTT, SOCKS proxies, TLS client certificates.** None is in use today. reqwest is built without its `socks` feature, so a `socks5://` proxy URL does not work today either (what exactly happens today is pinned by a test in step 3.0).
- **Hedged requests.** PLAN 4.9 loop 8 describes them; no code implements them (`grep -rn hedge crates/*/src` has no hit). This plan only guarantees what a hedge needs from the client: cancelling a request is cheap and safe (tests F6, J9).
- **The engine**: `fsfast-engine`'s retry, AIMD limiter, tuner, readahead and statistics are used as they are. No change to `fsfast-core`.
- **New user-visible features.** The only new options are the ones the migration needs (`http_client`, removed again in 3.5b) and the ones D10 makes necessary (section 12, decisions O4 to O7).
- **Tiers 1 and 2 of the parent.** They have not started (`crates/fsfast-text` does not exist; `base64`, `httpdate`, `futures`, `parking_lot`, `tracing` are still direct dependencies). This plan does not depend on them, with one exception named in step 3.5b.

## 2. Where we are

### 2.1 Size and shape

`crates/fsfast-http-transport`: 5,001 lines of source in 9 files, 3,055 lines of tests; 58 integration tests (`tests/client.rs` 24, `autotune.rs` 19, `faults.rs` 11, `env_proxy.rs` 2, `tls.rs` 1, `live_https.rs` 1, environment-gated) and 41 unit tests. None carries a `// spec:` tag.

Backends on top of it: `fsfast-http` (36 integration tests), `fsfast-s3` (65), `fsfast-gcs` (54), `fsfast-azure` (65); mock servers are axum (HTTP/1.1; the transport's own tests also use axum with `http2`). `fsfast-chaos` uses the transport in one place (`src/backends.rs:481-501`). `fsfast-py`, `fsfast-cli`, `fsfast-engine`, `fsfast-core`, `fsfast-testkit` and `fsfast-sim` do not name the transport or reqwest in their sources.

reqwest's normal-edge tree on this host (macOS arm64) has 98 distinct packages including the kept ones (`cargo tree -p reqwest -e normal`). Its direct dependencies: `base64`, `bytes`, `futures-core`, `futures-util`, `h2`, `http`, `http-body`, `http-body-util`, `hyper`, `hyper-rustls`, `hyper-util`, `log`, `percent-encoding`, `pin-project-lite`, `rustls`, `rustls-pki-types`, `rustls-platform-verifier`, `sync_wrapper`, `tokio`, `tokio-rustls`, `tokio-util`, `tower`, `tower-http`, `tower-service`, `url`. The package counts before and after are the parent's (section 2 and "Recount for D6"); this plan does not recount them.

### 2.2 Every reqwest, hyper and http type in use

| Where | What |
|---|---|
| `src/lib.rs:65` | `pub use reqwest::{Method, StatusCode, Url, Version, header};` the only public leak of foreign types, and the source of every one below |
| `src/client.rs:43` | `reqwest::Client` (one per `HttpClient`) |
| `src/client.rs:101-164` | `reqwest::Client::builder()`: `default_headers`, `user_agent`, `pool_max_idle_per_host`, `pool_idle_timeout`, `tcp_nodelay(true)`, `referer(false)`, `redirect(Policy::limited(n) / none())`, `tls_danger_accept_invalid_certs`, `connect_timeout`, `timeout` (total), `http1_only`, `http2_prior_knowledge`, `http2_adaptive_window(true)`, `Certificate::from_pem_bundle` + `tls_certs_merge`, `no_proxy`, `Proxy::all(url)` + `basic_auth`, `dns_resolver` |
| `src/client.rs:383-395` | `client.request(method, url).headers(..).body(..).timeout(..).send()` |
| `src/client.rs:428-431` | `resp.version()` mapped to `HttpVersion::{Http1, Http2}` |
| `src/client.rs:583-602` | `reqwest::Response::chunk()` for error bodies |
| `src/request.rs:194, 207` | `reqwest::Body::wrap_stream`, `reqwest::Body::from(Bytes)`; `futures` stream combinators; `tokio_util::io::ReaderStream` (`:227`) |
| `src/response.rs:167, 343-375, 712, 755` | `reqwest::Response` (`status`, `headers`, `url`, `version`, `chunk`, `bytes_stream`); `BodyStream` wraps `BoxStream<reqwest::Result<Bytes>>` |
| `src/error.rs:220-263` | `reqwest::Error` predicates (`is_timeout`, `is_connect`, `is_builder`, `is_redirect`, `is_decode`, `is_body`, `is_request`, `without_url`); `rustls::Error` found in the source chain (`:268`) |
| `src/resolver.rs:18, 35` | `reqwest::dns::{Addrs, Name, Resolve, Resolving}`; `RotatingResolver` implements `Resolve` publicly |
| `src/config.rs:30`, `src/range.rs:13-14`, `src/error.rs:22-23` | `HeaderMap`, `HeaderName`, `HeaderValue`, `StatusCode`, header constants |

Public signatures that expose one of these types (all become our types in step 3.2):

- `HttpConfig::headers: HeaderMap` (public field), `HttpConfig::effective_headers() -> Result<HeaderMap>`, `BasicAuth::header_value() -> Result<HeaderValue>`.
- `Request::new(Method, &str)`, `from_url(Method, Url)`, `method() -> &Method`, `url() -> &Url`, `url_mut()`, `headers() -> &HeaderMap`, `headers_mut()`, `header(HeaderName, HeaderValue)`; `redact_url(&Url)`.
- `Response::status() -> StatusCode`, `headers() -> &HeaderMap`, `url() -> &Url`, `version() -> reqwest::Version`, `header_str(impl AsHeaderName)`.
- `ErrorParser::parse(&self, StatusCode, &HeaderMap, &[u8])` (implemented by S3, GCS, Azure).
- `range::{content_range, content_length, has_content_coding}(&HeaderMap)`, `classify_range_response(StatusCode, &HeaderMap, ByteRange)`.
- `HttpClient::host_limit(&Url)`, `host_tuner(&Url)`, `host_key(&Url)`.
- `RequestBody::stream<S: futures::Stream<..>>`, `BodyStream: futures::Stream` (bound to `futures`, not to reqwest).
- `impl reqwest::dns::Resolve for RotatingResolver`.

Use by the backends (source lines in `fsfast-http`, `-s3`, `-gcs`, `-azure`, `-chaos`): `HeaderValue` 100, `Method` 120, `HeaderMap` 72, `HeaderName` 55, `Url` 45, `StatusCode` 21. Methods in use across those crates and the transport: `HeaderValue::from_static` (73), `to_str` (32), `from_bytes` (9), `set_sensitive` (9), `is_sensitive` (2); `HeaderMap::entry` (11), `append` (10), `get_all` (4), plus `insert`/`get`/`remove`/`contains_key`/iteration; `StatusCode::from_u16` (3), `canonical_reason` (2); `Url::parse` (22), `host_str` (9), `set_query` (6), `set_fragment` (4), `set_username` (3), `domain` (3), `query_pairs_mut`, `port_or_known_default`, `origin`.

### 2.3 Behaviour we rely on, and who provides it today

| Behaviour | Today | Evidence |
|---|---|---|
| Pool: idle connections kept per host 64 (S3 256), idle timeout 90 s | hyper-util pool, configured at `src/client.rs:108-109`; `config.rs:240-241`; `fsfast-s3/src/options.rs:191` | no test counts connections except `faults.rs:598` |
| A pooled connection the server closed: the request fails and is retried by the engine if retry-safe, a POST is not | hyper error + `fsfast_engine::retry` | `tests/faults.rs:598-624` (4 connections, `retries == 3`, POST fails with `ConnectionFailed`) |
| `TCP_NODELAY`; TCP keepalive 15 s | reqwest (`client.rs:107`; reqwest default `tcp_keepalive: Some(15 s)`, `reqwest-0.13.5/src/async_impl/client.rs:304`) | not tested |
| Connect timeout 30 s (S3 5 s) | reqwest | `tests/client.rs` `timeouts_and_refused_connections` |
| Address fallback: next address family after 300 ms | hyper-util (`connect/http.rs:228`) | not tested |
| Resolver hook; rotation of the address list per lookup | `src/resolver.rs` | 4 unit tests; `construction_errors_and_dns_rotation` |
| TLS: rustls with aws-lc-rs, OS trust store through `rustls-platform-verifier`, extra roots from `ca_bundle`, "do not verify" | reqwest | `tests/tls.rs` (one test), `live_https.rs` (gated) |
| ALPN: `h2` and `http/1.1` offered; `http2=false` offers HTTP/1.1 only; prior knowledge in clear text | reqwest (`connect.rs:1538` ff.) | prior knowledge: `tests/client.rs:1100`; **ALPN selection: no test** |
| HTTP/2 use by backend | S3 `http2: false` (`fsfast-s3/src/options.rs:189`), also its IMDS and STS clients and GCS's metadata client; GCS, Azure and `fsfast-http` take the default `http2: true` | `config.rs:244` |
| HTTP/2 flow control: `http2_adaptive_window(true)` | hyper (BDP estimate by PING, limit 16 MiB: `hyper-1.13.0/src/proto/h2/ping.rs:364`) | not tested |
| HTTP/2: `REFUSED_STREAM` and `GOAWAY(NO_ERROR)` retried inside reqwest, not counted in our statistics | `reqwest-0.13.5/src/retry.rs:305-311` | not tested |
| Limits on what a server may send: 100 header fields and about 408 KiB of head for HTTP/1.1, 16 KiB of chunk extensions and of trailers, 16 KiB header list for HTTP/2, 100 streams before the server's SETTINGS | hyper (`proto/h1/role.rs:31`, `io.rs:23`, `decode.rs:20-25`, `proto/h2/client.rs:52, 61`) | not tested |
| Redirects: limit 10 (none for S3, IMDS, STS, GCS metadata); 301/302 turn POST into GET, 303 turns everything but HEAD into GET, 307/308 keep method and body; `content-type`, `content-length`, `content-encoding`, `transfer-encoding` removed when the body is dropped; `authorization`, `cookie`, `cookie2`, `proxy-authorization`, `www-authenticate` removed on another scheme, host or port; no `Referer` | tower-http (`follow_redirect/mod.rs:265-291`), reqwest (`redirect.rs:239-250`), `client.rs:111-116` | `authorization_is_dropped_on_cross_origin_redirects` |
| 307/308 resend only an in-memory body of at most 16 MiB of a client that follows redirects | `src/request.rs:34, 204-212` | `request_bodies_are_sized_without_copies` (partly) |
| Proxies: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` in both cases, read when the client is built; `NO_PROXY=*` bypasses every host including IP literals (our own correction, `client.rs:143-148, 572-582`); explicit proxy URL with Basic credentials; `CONNECT` tunnels | hyper-util matcher and tunnel, reqwest | `tests/env_proxy.rs` (2 tests, child processes), `explicit_proxy_and_default_headers`; **a successful CONNECT tunnel only in the gated `live_https.rs`** |
| Headers added on the wire: `accept: */*`, `user-agent`, `host` | reqwest (`client.rs:285`), hyper | `explicit_proxy_and_default_headers` (partly) |
| `Content-Length: 0` on an empty PUT, POST, PATCH | ours (`client.rs:373-381`) | `empty_uploads_carry_content_length_zero` |
| Request bodies: `Bytes`, chunk lists, files and streams without copies; exact `Content-Length` or chunked; a stream of the wrong length fails | ours over `reqwest::Body` (`request.rs:176-246, 280-331`) | 4 unit tests, `request_bodies_are_sized_without_copies` |
| Response bodies: chunks as `Bytes`; one pre-sized buffer; window cut out of a 200 | ours over `reqwest::Response::chunk` | `collects_bodies_...`, `range_bytes_handles_206_200_and_416`, `range_into_matches_range_bytes`, `window_stops_early_and_truncation` |
| No content decoding | reqwest built without decoders | `fsfast-http` tests |
| Idle (read) timeout in both directions, tuned to how hyper polls bodies | ours (`src/idle.rs`, 509 lines) | 11 tests in `faults.rs` |
| Total timeout per client and per request | reqwest `.timeout` | `timeouts_and_refused_connections` |
| Retries with backoff, `Retry-After`, "refused only" | ours + engine (`client.rs:248-275`, `604-637`) | `retries_only_retry_safe_requests`, `retry_after_...` |
| Per-host AIMD limit, tuner tickets, statistics | ours + engine (`client.rs:333-560`) | `tests/autotune.rs`, 8 tests in `client.rs` |
| Error classification: timeout, TLS (not retried), connect, body lost (retried), redirect, builder | `src/error.rs:220-263` | `faults.rs`, `tls.rs` |
| Cancellation: dropping a request or a response releases the permit and the tuner ticket | ours (`response.rs` `TuneGuard`, `Drop`) | `autotune.rs` |

### 2.4 The simulator

`fsfast-sim` substitutes the network with `SimNet`: in-memory TCP-like streams with latency, bounded buffers and half-close, wrapped in `FaultStream` (short reads and writes, stalls, reset or EOF at byte N, black hole), and a `Dialer` trait: `dial(host, port) -> impl AsyncRead + AsyncWrite + Unpin + Send` (`crates/fsfast-sim/src/net.rs:625-668`). No HTTP world exists: reqwest cannot take a stream (`docs/DST_PLAN.md:846-855`). The spike `tests/spike_wire.rs` showed that hyper, tokio-rustls and russh run deterministically over `SimStream`.

What a new client must offer the simulator: (1) a connect seam that takes any `AsyncRead + AsyncWrite` stream, as a value held by the client, not a second code path; (2) a resolver seam; (3) no clock but `tokio::time` and `fsfast_core::clock`; (4) every task spawned through `fsfast_core::task::spawn`; (5) randomness only from `fsfast_core::entropy`; (6) no read of the process environment outside a snapshot value (today `client.rs:575` and reqwest read it directly); (7) no global state. `DST_PLAN.md` section 5 decided to compose hyper-util; D3 supersedes that, and the section is rewritten in step 3.5b.

### 2.5 Test services, tools and benchmarks that exist

- `scripts/test-services.sh` starts RustFS (S3), fake-gcs-server, Azurite, Samba, sshd, and optionally toxiproxy. It starts **no plain web server, no HTTP/2 server over TLS and no forward proxy**. RustFS speaks h2c with prior knowledge; fake-gcs-server and Azurite speak only HTTP/1.1 in clear text (`docs/BENCHMARKS.md:1670-1682`).
- On the planning host (macOS, Apple M1 Max) on 2026-12-22: the docker daemon answers; `test-services.sh status` reports S3, GCS, Azure and SFTP down; `h2spec`, `nginx`, `caddy`, `h2o`, `nghttpd`, `squid`, `cargo-fuzz` are not installed; `curl` 8.14.1 with nghttp2 1.69.0 is.
- `bench/run.py` measures `fsfast`, the reference (aiohttp, s3fs, gcsfs, adlfs), `fsf` (Rust only), `native` (`curl` for http), `obstore`, `opendal` and `s5cmd` (S3), and can run against real services with a transfer cap (`bench/README.md:40-44`, `bench/run.py:1924-1931`). The http target is a private nginx.
- `bench/netem` shapes `s3 gcs azure smb smb-enc sftp`; **an `http` target under a profile is an error** (`docs/BENCHMARKS.md:1697-1699`). It needs Linux network namespaces and root, so it does not run on the planning host.
- No benchmark exercises HTTP/2 through fsfast: "A fsfast h2 benchmark against these local endpoints therefore needs either a TLS-terminating front end or a new option, and neither exists yet" (`docs/BENCHMARKS.md:1676-1682`).

## 3. Specifications and rows

### 3.1 What is registered, by status

Counted with `grep -c` on the row files (header line excluded):

| Document | Rows | tested | planned | not applicable | deviation | of the planned: "planned deviation" |
|---|---|---|---|---|---|---|
| RFC 9110 | 1,039 | 23 | 692 | 324 | 0 | 2 |
| RFC 9112 | 270 | 0 | 201 | 69 | 0 | 0 |
| RFC 9113 | 722 | 0 | 628 | 94 | 0 | 0 |
| RFC 7541 | 143 | 0 | 138 | 5 | 0 | 0 |
| RFC 7617 (Basic) | 36 | 0 | 28 | 8 | 0 | 0 |
| RFC 8305 (address fallback) | 62 | 0 | 56 | 6 | 0 | 21 |
| RFC 3986 | 279 | 0 | 206 | 73 | 0 | 2 |
| RFC 3492 | 112 | 0 | 91 | 21 | 0 | 1 |

(The parent's table says 8 tested for RFC 9110; 15 more were tagged by the fixes of its section 15.)

Not registered: RFC 9111 (caching), RFC 6265 (cookies), RFC 8441, RFC 7301 (ALPN), RFC 6585, RFC 5789, RFC 6724, RFC 9218, RFC 7838, RFC 8470. Needed by this plan: none of them as a document to implement. RFC 9111 and RFC 6265: we have no cache and no jar. RFC 7301 is implemented by rustls; our use of the identifiers `h2` and `http/1.1` is covered by RFC9113:3.3:2 and the rows of RFC 9113 section 3.2. RFC 6585 is registered in step 3.2 only if `StatusCode::canonical_reason` keeps the phrases for 428, 429, 431 and 511 (decision of that step; two call sites use `canonical_reason`).

### 3.2 Sections with no row, and what must be extracted

Found by comparing the section headings of each text with the sections cited by row IDs. Most are headings whose text is in their subsections. The ones with content:

| Section | Content | What the step does |
|---|---|---|
| RFC 7541 Appendix A | the static table, 61 entries | Not 61 rows. One row quoting the sentence that introduces the table, proved by a test that parses the table out of `specs/text/RFC7541.txt` and compares it with our constant entry by entry (the precedent: the Diffie-Hellman primes are compared with the text of RFC 3526 at test time, parent section 15). Step 3.4a |
| RFC 7541 Appendix B | the Huffman code, 257 entries | The same: one row, one test that parses all 257 lines (code and bit length) from the text. Step 3.4a |
| RFC 7541 7.1, 7.1.2 | probing of the dynamic table; mitigation | To extract in step 3.4a: every statement that binds an encoder. The rows of 7.1.3 and 6.2.3 exist (RFC7541:6.2.3:6: a sensitive field is always a never-indexed literal) |
| RFC 9113 Appendix A | TLS 1.2 cipher suites an endpoint MAY refuse | One row for the MAY (no row has section `A`; count 0). Not taken; a test compares the TLS 1.2 suites of our `ClientConfig` with the list parsed from the text and asserts that none is on it. Step 3.3c |
| RFC 9113 5.3.1, RFC 9110 17.16, RFC 9112 11.4 | background and considerations without a requirement keyword | Read again by the step that implements the section around them; a row only if a statement binds a client |

Limits stated only in prose or not at all (parent section 14, "Every peer-controlled quantity needs a named limit") get their values in section 7.8 of this plan. The rows that say "value fixed in the http-client plan" (RFC9113:10.5:6, 10.5:7, 10.5:8, 10.5:10, 10.5.1:1) take them from there.

**The notes of existing rows state design choices that D10 has since overruled.** They are corrected by the step that implements them, in the same change:

| Rows | Note today | This plan |
|---|---|---|
| RFC9113:8.5:1 to 8.5:12 | CONNECT over HTTP/2 "is not generated" | Generated when the connection to a proxy negotiated `h2` (step 3.4f, decision O6) |
| RFC9113:8.7:7, 6.7:1 | PING probe "not used by default" | Built (step 3.4e, decision O5) |
| RFC9113:9.1:2, 9.1:5 | one connection per pool key | More than one is possible; the default stays one (step 3.4e, decision O4) |
| RFC9113:9.2.1:8 | `HTTP_1_1_REQUIRED` "is not retried automatically over HTTP/1.1" | Retried on a connection that offers only `http/1.1` (step 3.4e) |
| RFC9113:10.5:1 | receive windows "charged to the engine's memory budget" | A fixed bound per connection, not charged: the transport holds no `MemoryBudget` (no use in `crates/fsfast-http-transport/src`). Section 7.7 |

### 3.3 Rows per step

Each step turns the `planned` rows of the sections it implements into `tested`, or writes why not, and extracts what section 3.2 names. A row is `tested` only with a test that carries its ID.

| Step | Document and sections | Rows there (planned) |
|---|---|---|
| 3.2 types | RFC 9110 section 2 (15; 13), 5 (107; 101), 9.1 (methods; part of section 9: 87; 47), 15 (165; 118): field names, values, list syntax, method tokens, status codes, version | about 280 planned in those sections; the step splits them from what 3.3 proves |
| 3.3b HTTP/1.1 codec | RFC 9112 sections 2 to 8 (173 rows; 125 planned), appendix C (12; 9); RFC 9110 6 (43; 32), 8.6 | |
| 3.3c connector, TLS | RFC 8305 (62; 56, 21 of them planned deviations); RFC 9112 9.7, 9.8; RFC 9113 9.2 (TLS rows), Appendix A (to extract) | |
| 3.3d driver, pool | RFC 9112 section 9 (66; 48), 11 (5; 5); RFC 9110 7 (84; 39), 9.2.2, 10.1.1 (Expect), 15.2 (1xx) | |
| 3.3e redirects | RFC 9110 10.2.2, 15.4 (within sections 10 and 15) | |
| 3.3f proxies | RFC 7617 (36; 28); RFC 9110 9.3.6 (CONNECT), 11.7, 15.5.8 (407); RFC 9112 3.2.2 to 3.2.4 (request target forms), 9.9? none | NO_PROXY and the proxy variables have no specification: `// spec: none`, with curl's and CPython's behaviour as the stated source |
| 3.4a HPACK | RFC 7541 all (143; 138) + Appendix A, B, 7.1 to extract | |
| 3.4b frames | RFC 9113 section 4 (50; 49), 6 (248; 225), 7 (18; 18) | |
| 3.4c connection state machine | RFC 9113 section 3 (27; 24), 5 (148; 126), 8.1 to 8.4, 8.6, 8.7 (part of 137; 106), 10 (42; 33) | |
| 3.4d driver, pool | RFC 9113 section 9 (38; 36) | |
| 3.4f proxy over HTTP/2 | RFC 9113 8.5 (13; 12) | |

A row that this plan decides not to follow becomes `deviation` with its evidence and its test, as CLAUDE.md requires. Known in advance: RFC9110:9.2.2:9 (the engine retries more than once; parent D10, item 5); the 21 planned deviations of RFC 8305 (no separate AAAA and A queries through `getaddrinfo`); `rotate_dns` against RFC8305:4:2.

## 4. Tests, written before the design

Rules for the whole list:

- A test of our client against our own server proves agreement, not correctness. Every codec test therefore has an oracle that is not ours: octets written out in the RFC, a table parsed from the RFC text, a peer that is not ours (hyper and h2 through axum, kept as dev-dependencies under D4; nginx, Caddy, nghttpd; curl), or reqwest itself while it is in the tree.
- Scripted peers are raw sockets or in-memory streams that send exact octets; they do not use our encoder to produce what our decoder reads, unless the test is about the round trip only and says so.
- Timing tests run on tokio's paused clock. No test sleeps real time for a margin.
- A limit is tested from both sides: the largest accepted input and the smallest refused one.
- Tests that need a service are gated on environment variables and print a skip message (CLAUDE.md, "Testing").

"Fails if" names a wrong implementation the test would catch.

### A. Safety net on the current client (step 3.0, before any new code)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| A1 | A successful `CONNECT` tunnel: HTTPS origin reached through an HTTP proxy; the origin sees the request, the proxy sees `CONNECT host:port` and nothing of the request | An in-process proxy on a raw socket that records its input and splices bytes; a rustls origin with the test certificate | The client sends the request to the proxy in clear text, or verifies the certificate against the proxy's name |
| A2 | `Proxy-Authorization: Basic` goes on the `CONNECT` and not to the origin; a 407 is an error that names the proxy | The recorded bytes of proxy and origin | Credentials leak to the origin, or the origin's `Authorization` goes to the proxy |
| A3 | ALPN: the client offers `h2` then `http/1.1`; a server that selects `h2` gets HTTP/2, one that selects `http/1.1` or nothing gets HTTP/1.1; with `http2=false` only `http/1.1` is offered | A rustls server that records the ClientHello's ALPN list and selects per test; `Response::version()` | HTTP/2 is spoken to a server that did not select it, or `http2=false` still offers `h2` |
| A4 | The wire transcripts of reqwest, recorded once and committed: request line, header names and values in order, body framing, for 40 cases (each method; empty, `Bytes`, chunked-list, file and stream bodies; default headers; Basic auth; cookies; `params`; each redirect status with each method and body kind; same-origin and cross-origin redirects; explicit proxy for http and https targets) | A raw recording server; the recorded files are the oracle for section K | (they are the baseline) |
| A5 | What today's client does with a `socks5://` proxy URL, an `https://` proxy URL, a redirect to a non-HTTP scheme, a redirect loop, a 307 with a stream body, a 308 without `Location` | The observed result is written into the test with `// spec: none` and its source | (baseline; section K compares) |
| A6 | Connections opened: 100 sequential requests, 100 concurrent HTTP/1.1 requests, 100 concurrent requests to one HTTP/2 origin that allows 100 streams, and to one that allows 10 | A raw accept counter | (baseline for the ledger rows of section 5; recorded as a measurement, not a row) |
| A7 | Each limit of section 2.3, row "Limits on what a server may send", as today's client enforces it: 100 and 101 header fields, a head of 400 KiB and of 420 KiB, a 17 KiB HTTP/2 header list | Scripted responses | (baseline: our limits must not be narrower, D6) |

### B. Types (step 3.2)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| B1 | `HeaderName`: exactly the `token` characters are accepted; names compare and hash without case; the wire form is lower case | RFC 9110 5.1 and 5.6.2 grammar, enumerated over all 256 octets; differential against `http::HeaderName` on generated names | A name containing `:`, space, CR, LF or NUL is accepted (request smuggling through a header name) |
| B2 | `HeaderValue`: CR, LF and NUL are refused in every position; other control characters as `http::HeaderValue` treats them; obs-text (0x80 to 0xFF) is accepted; `to_str` fails on non-visible-ASCII as today | Differential against `http::HeaderValue::from_bytes` over all single octets and over generated values with one mutated octet | A value with `\r\n` is accepted (response splitting, RFC9112:11.1:2), or S3 metadata with obs-text starts to fail |
| B3 | `HeaderMap`: `insert` replaces all values of a name, `append` keeps them in order, `get` returns the first, `get_all` all in insertion order, `remove` all, `entry().or_insert` as before; iteration order equals that of `http::HeaderMap` for the same operations | Property test: random operation sequences applied to ours and to `http::HeaderMap`, results compared after every operation | Signing (SigV4, SharedKey) sees headers in another order or loses a repeated value |
| B4 | `sensitive` survives clone, insertion and removal, and `Debug` of a map prints no sensitive value | Assertions on the formatted output with a known secret | A token appears in a log line |
| B5 | `StatusCode`: 100 to 999 accepted, everything else refused; class predicates; `canonical_reason` equal to `http`'s for every code | Differential over 0..=65535 | `from_u16(1000)` is accepted, or a reason phrase changes in an error message |
| B6 | `Method`: the standard methods are constants; any other token is accepted, lower case stays lower case | RFC 9110 9.1; differential against `http::Method::from_bytes` | `get` is folded to `GET`, or a method with a space is accepted |
| B7 | The backends compile with no change other than imports, and every existing test of the five crates passes unedited | `scripts/gate.sh` on the five crates | A signature changed in a way the backends notice |

### C. HTTP/1.1 codec (step 3.3b; I/O-free)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| C1 | Request head: `method SP target SP HTTP/1.1 CRLF`, `host` first, fields as given, one CRLF after the last; origin-form, absolute-form (to a proxy), authority-form (CONNECT), `*` | Octet strings written out in the test from RFC 9112 3 and 3.2; the transcripts of A4 | The target is re-encoded or normalised (a pre-signed URL breaks: parent section 14), or the port is missing from `host` on a non-default port |
| C2 | The encoder refuses, before a byte is written: a method that is not a token, a target with an octet at or below 0x20 or 0x7F, a header name or value B1/B2 refuse, `transfer-encoding` or `content-length` set by the caller in conflict with the body | Enumerated bad inputs | A caller-supplied string can end the head early and start a second request |
| C3 | Status line: `HTTP/1.1` and `HTTP/1.0` accepted, other versions refused; three digits exactly; reason phrase optional and ignored (RFC9112:4:1 to 4:8) | Hand-written octets, valid and one-octet mutations | `HTTP/1.1 2000 OK` or `HTTP/2.0 200` is accepted |
| C4 | Field lines: optional whitespace around the value is removed; an empty value is kept; no whitespace before the colon (RFC9112:5.1:2); obs-fold replaced by SP before the value is interpreted (RFC9112:5.2:5); a bare CR makes the element invalid (RFC9112:2.2:5); a line starting with whitespace before the first field is refused (RFC9112:2.2:10) | Hand-written octets per row; differential against `httparse` with an allow-list of the cases where we are stricter | `Content-Length : 5` is read as a length, or a folded line becomes two fields |
| C5 | The parser gives the same result for every split of the input: the head fed whole, octet by octet, and at every single split point | Self-consistency over the corpora of C3, C4 and the valid transcripts | State is lost at a read boundary (the commonest parser bug) |
| C6 | Body length rules in the order of RFC 9112 6.3: HEAD, 1xx, 204, 304 have no body whatever the fields say (6.3:1 to 6.3:5); `Transfer-Encoding` overrides `Content-Length` (6.3:6) and the connection is not reused; a final coding other than chunked reads to the close (6.3:10); `Content-Length` lists of equal values are one value, differing values are an error (6.3:12, 6.3:13); neither field reads to the close (6.3:20) | One scripted response per rule and per conflict; expected body and "reusable" flag written out | A response with both fields leaves octets on the connection that the next request reads as its response |
| C7 | `Content-Length` is 1*DIGIT: a sign, a space inside, hex, an empty value, a value above 2^64-1 and a value above the octets that follow are each refused or reported as incomplete (6.3:17, 6.3:18) | Enumerated values | `+5`, `5 5` or `0x5` is parsed as a number |
| C8 | Chunked decoding: sizes in hex of either case, extensions ignored (7.1.1:4), the last chunk, trailers parsed and dropped without merging (7.1.2:4), the final CRLF; overflow of the size refused (7.1:9); a missing CRLF after chunk data refused | The examples of RFC 9112 7.1 written out; a reference decoder of about 30 lines inside the test module that shares no code with ours; the split-invariance of C5 | A 17-digit chunk size wraps to a small number and the rest is read as a new response |
| C9 | Chunked encoding of a stream body of unknown length: every chunk framed, the zero chunk and final CRLF sent once, nothing after | Decoded by the reference decoder of C8 and by hyper's server (axum) | A body ending on a chunk boundary sends two terminators |
| C10 | A truncated body is an error for a length-delimited and a chunked response, and a normal end for a close-delimited one over clear text; over TLS a close-delimited body without `close_notify` is an error (RFC9112:9.8:5) | Scripted server that closes at each point; a rustls server that closes with and without the alert | A cut-off download is returned as complete |
| C11 | 1xx responses: any number up to the limit before the final response are skipped; 101 is an error (we never ask for an upgrade); a 100 after we sent no `Expect` is skipped | Scripted | A 103 with fields is returned as the response |

### D. HTTP/1.1 security shapes

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| D1 | Each limit of section 7.8 for HTTP/1.1 (head size, field count, line length, chunk-size line, extension total, trailer size, number of 1xx): the largest accepted input passes, one more octet or item fails with an error naming the limit, and memory stays within the bound | Scripted peers; a counting allocator for the bound | A server can make the client allocate without bound by never ending a line |
| D2 | Octets that arrive on an idle pooled connection, or after a complete response, are never a response: the connection is closed and the next request uses another (RFC9112:9.2:5, 6.3:28) | Scripted server that sends two responses to one request | The second response answers the next request (response queue poisoning) |
| D3 | A response with conflicting framing is delivered at most once and its connection is closed (6.1:17, 6.3:16) | Scripted, with a second request following | The connection goes back to the pool |
| D4 | A value we received is never written back into a request without passing B1/B2: `Location` with CR LF, a cookie option with CR LF, a URL with a raw CR | Scripted redirect to a recording server | A redirect target injects a header into the next request |
| D5 | A server that sends its head one octet per interval shorter than the idle timeout is cut off by the head deadline; a body sent that way does not grow memory | Paused clock; the head rule of section 7.10 | A slow server holds a permit and a connection for ever while "making progress" |
| D6 | A server that accepts the connection and never reads: the upload stops within the idle timeout and holds at most one write buffer of body | Paused clock, in-memory stream with a bounded buffer | The request body is buffered in full |

### E. Connector, TLS, redirects, proxies (steps 3.3c, 3.3e, 3.3f)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| E1 | Address fallback: families interleaved in the resolver's order; the next attempt starts after 250 ms or when the previous one fails; the first success wins and the others are cancelled; the connect timeout bounds all of it | A scripted dialer and resolver on the paused clock that record attempt times | A dead first address costs the full connect timeout (RFC 8305 section 5 rows) |
| E2 | The resolver hook is called once per connection attempt, never for an IP literal; `rotate_dns` rotates within each family | Counting resolver | A pooled connection triggers a lookup, or rotation mixes families |
| E3 | TLS: unknown issuer fails as a TLS error that is not retried; `ca_bundle` adds roots; `tls_verify=false` accepts; the name is checked for host names and IP addresses; SNI is sent for names and not for IP literals | The existing `tests/tls.rs` unchanged, plus a server with a certificate for another name | Verification is skipped, or the SNI of the proxy is sent for the origin |
| E4 | A3 again for the new client, plus: with `http2=false` an HTTP/2 preface is never sent; prior knowledge is used only for `http` URLs (RFC9113:3.3:2) | As A3 | The preface is written on a TLS connection that negotiated `http/1.1` |
| E5 | Redirect policy: every cell of A4's redirect cases (status by method by body kind by same or other origin) gives the request reqwest gives, except the listed differences | The transcripts of A4; the allow-list of section 7.11 | `Authorization` survives a hop to another port, or a POST body is resent on a 303 |
| E6 | The redirect limit: exactly `max_redirects` hops are followed and the next is an error of kind `Protocol`, not retried; `max_redirects=None` returns the 3xx | Scripted chain of n and n+1 hops | An endless redirect loop spins |
| E7 | Proxy selection from an environment snapshot: each variable in both cases and their precedence; `NO_PROXY` entries: exact host, domain suffix with and without a leading dot, IP, CIDR, port forms, `*`; IP-literal URLs | Property test against hyper-util's matcher (dev-dependency) with our one documented difference (`*` covers IP literals); the two tests of `env_proxy.rs` unchanged; a table of cases with curl's result recorded | A local service is sent to the proxy, or an internal host bypasses it |
| E8 | A1 and A2 for the new client; a `CONNECT` answered with a non-2xx status is an error carrying that status; octets after the proxy's 2xx head belong to the tunnel; no `Transfer-Encoding` or `Content-Length` in a 2xx to CONNECT is interpreted (RFC 9110 9.3.6 rows) | As A1 | The first octets of the TLS handshake are lost, or a proxy error page is parsed as the origin's response |
| E9 | An `http://` target through a proxy is sent in absolute-form with `Proxy-Authorization`; an `https://` target never is | Recording proxy | Credentials for the proxy reach an origin |

### F. Pool, timeouts, cancellation (step 3.3d)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| F1 | Reuse: 100 sequential requests open one connection; the most recently used idle connection is taken first; at most `pool_max_idle_per_host` stay idle; an idle connection is closed after `pool_idle_timeout` on the paused clock | Accept counter, close observed by the server | Every request opens a connection, or idle sockets are never closed |
| F2 | A connection is reused only after its response was read to the end; a response dropped with unread body closes the connection unless the rest was already received | Scripted server that counts requests per connection | A half-read body is followed by a request on the same connection |
| F3 | `Connection: close` in either direction and an HTTP/1.0 response without `keep-alive` end reuse (RFC9112:9.3:2 to 9.3:5, 9.6:5, 9.6:10) | Scripted | A request is written to a connection the server said it would close |
| F4 | `tests/faults.rs:598` unchanged: a connection the server closed while idle fails the request, the engine retries a GET (`retries == 3`, 4 connections) and does not retry a POST | The existing test | The pool hides the failure differently and the counts change |
| F5 | A closed idle connection that is noticed at checkout (end of file readable) is discarded without failing any request | Server closes, the client waits, then sends; `retries == 0` | A detectable stale connection still costs a retry |
| F6 | Cancellation at each point (waiting for a permit, connecting, in the TLS handshake, writing the head, in the body, waiting for the head, reading the body): the permit and the tuner ticket are released, no task and no socket is left, and an HTTP/1.1 connection in an unknown state is closed, not pooled | A harness that drops the future at the n-th poll for every n; counters of live tasks and open sockets | A cancelled request leaves its connection in the pool with a response on the way |
| F7 | The eleven tests of `tests/faults.rs` pass unedited with the new client | The existing tests | The idle timeout cuts off a slow but steady upload, or misses a dead server |
| F8 | While a request body is being sent, an early final response is read, the upload stops, and the connection is not reused (RFC9112:9.5:6, 9.5:7) | Scripted server that answers 403 after the head | The client writes 5 GiB to a server that already said no |
| F9 | The total timeout covers the response body; the per-request timeout overrides it | Paused clock | A stalled body outlives `total_timeout` |
| F10 | Pipelining is never used: a second request is written only after the previous response ended | Scripted server that fails if it reads two heads | |
| F11 | The error of each failure has the kind, the retry flag and the leading words it has today (timeout; "TLS handshake failed", not retried; "connection failed"; "connection lost while reading the response body", retried; redirect error; invalid request) | The existing tests of `faults.rs`, `tls.rs`, `client.rs` unchanged, plus one test per row of the table in `src/error.rs:220-263` | A TLS failure becomes retryable and is tried five times |

### G. HPACK (step 3.4a; I/O-free)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| G1 | Integer coding with every prefix length 1 to 8: the examples of RFC 7541 C.1; the largest value; a continuation longer than the limit and a value above 2^32-1 are errors (RFC 7541 5.1 rows) | Octets from the text | A long run of 0x80 octets overflows or loops |
| G2 | The static table equals Appendix A and the Huffman code equals Appendix B | Both parsed from `specs/text/RFC7541.txt` at test time | One wrong entry: undetected by any round trip, since encoder and decoder share the table |
| G3 | All of Appendix C: C.2 (literals), C.3 and C.4 (requests without and with Huffman), C.5 and C.6 (responses with eviction): decoded fields, dynamic table contents and table size after each block; our encoder produces the octets of C.3 and C.4 when given the same choices | Octets and table states from the text | Eviction order or the 32-octet entry overhead is wrong |
| G4 | Huffman decoding: padding longer than 7 bits, padding that is not all ones, and the EOS symbol inside a string are errors (RFC 7541 5.2 rows) | Hand-built bit strings | A string with EOS is accepted |
| G5 | Dynamic table size update: allowed only at the start of a block; above the size we advertised is an error; a reduction evicts; after we lower `SETTINGS_HEADER_TABLE_SIZE` the peer's block must begin with an update (RFC 7541 4.2, 6.3 rows) | Hand-built blocks | The peer can grow our table beyond what we allowed |
| G6 | An index of 0 and an index beyond both tables are errors (RFC 7541 2.3.3, 6.1) | Hand-built | Out-of-range read |
| G7 | Differential in both directions against a peer that is not ours: our encoder's blocks are decoded by h2 (an axum server echoes the fields it saw), h2's blocks by ours, over generated field lists including repeated names, empty values, values up to the limit and never-indexed fields | hyper and h2 | Our encoder and decoder agree with each other and with nobody else |
| G8 | Sensitive fields (`authorization`, `proxy-authorization`, `cookie`, anything marked sensitive) are written as never-indexed literals and never enter the dynamic table (RFC7541:6.2.3:6, 7.1.3) | The encoded octets, inspected | A token becomes guessable through the table |
| G9 | The decoder's output is capped by the header list limit: a block of 4 KiB that expands to more than the limit through table references stops at the limit, the table stays consistent, and later blocks decode | A block built by hand from one large entry referenced many times | An HPACK bomb allocates the product |

### H. HTTP/2 frames and connection state machine (steps 3.4b, 3.4c; I/O-free)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| H1 | Every frame type encodes and decodes against octets written out from the layouts of RFC 9113 section 6, including flags, padding and the reserved bit ignored on receipt | Octet strings in the test | A layout error that our own peer would mirror |
| H2 | Each size rule: a frame above the size we advertised, PING not 8, RST_STREAM not 4, WINDOW_UPDATE not 4, SETTINGS not a multiple of 6, SETTINGS ACK with a payload, PRIORITY not 5, padding at least the payload: the error named by the row (connection or stream, with its code) | One scripted frame per row | A short frame is read past its end |
| H3 | Frames split at every octet position give the same events as whole frames | Self-consistency over the corpus of H1 | |
| H4 | The preface: the 24 octets of RFC9113:3.4:3, then SETTINGS, before anything else; a server whose first frame is not SETTINGS is a connection error | A raw recording peer | |
| H5 | SETTINGS: each parameter's range (ENABLE_PUSH other than 0 or 1, INITIAL_WINDOW_SIZE above 2^31-1, MAX_FRAME_SIZE outside 2^14 to 2^24-1) is the error of its row; unknown parameters are ignored; every SETTINGS is acknowledged once; our own settings take effect only when acknowledged | Scripted | We act on a setting the peer has not acknowledged |
| H6 | Stream states for a client: every frame in every state of RFC 9113 5.1 gives the action of the rows of that section (a table-driven test, one case per row) | The rows | DATA on an idle stream is accepted |
| H7 | Stream identifiers: odd, increasing; a frame on an even stream we did not reserve is a connection error; near 2^31-1 the connection takes no new stream (RFC9113:5.1.1 rows) | Scripted | Identifiers wrap |
| H8 | Flow control, sending: nothing beyond the stream window or the connection window; a window of zero stalls the stream and an update resumes it; the vector of RFC9113:6.9.2:9 (60 KB sent, initial size set to 16 KB: window -44 KB; 44 KB of credit leaves it blocked, one more octet unblocks); a window above 2^31-1 is the error of the row | A scripted peer that counts DATA octets against the windows it granted | A negative window is clamped to zero and the stream sends early |
| H9 | Flow control, receiving: the peer exceeding the stream or connection window is FLOW_CONTROL_ERROR; WINDOW_UPDATE is sent when half the window was consumed by the reader, not on receipt; DATA on a stream we reset still counts against the connection window; padding counts | Scripted peer; the reader paced by the test | A stalled reader's stream keeps getting credit and memory grows |
| H10 | Field blocks: HEADERS without END_HEADERS must be followed by CONTINUATION on the same stream and nothing else (RFC 9113 6.10 rows); a block decodes only when complete | Scripted, including an interleaved PING | Interleaving is accepted and the HPACK state is corrupted |
| H11 | Malformed responses are stream errors of type PROTOCOL_ERROR and the connection goes on: an upper-case field name, a pseudo-header after a regular field, an unknown or repeated pseudo-header, a missing `:status`, connection-specific fields (`connection`, `transfer-encoding`, `keep-alive`, `upgrade`), `content-length` that disagrees with the DATA octets (RFC 9113 8.1.1, 8.2, 8.3 rows) | One scripted response per row, with a second healthy stream on the same connection that must complete | A response with two `:status` fields is delivered |
| H12 | Requests: `:method`, `:scheme`, `:authority`, `:path` first and once; no `host` and no connection-specific field; `cookie` values may be split; the body ends with END_STREAM on the last DATA or on an empty DATA | Decoded by h2 (axum) and inspected raw | A `transfer-encoding` field goes out and a strict server resets the stream |
| H13 | RST_STREAM: on one stream it fails that request with the class of its code and leaves the others running; frames for a stream we reset are ignored within the allowance of section 7.8 | Scripted with three streams | A reset poisons the connection |
| H14 | GOAWAY: streams above the last stream id fail as "not processed", streams at or below it run to completion, no new stream is opened, a second GOAWAY may lower the id; our own GOAWAY carries last stream id 0 | Scripted with five streams around the id | A stream the server will still answer is retried, and a non-idempotent request runs twice |
| H15 | PUSH_PROMISE is a connection error (we send ENABLE_PUSH=0); PRIORITY is length-checked and ignored; unknown frame types are ignored, also in the middle of nothing (but not inside a field block) | Scripted | |
| H16 | 1xx responses in HTTP/2 (HEADERS without END_STREAM, then the final HEADERS) and trailers (HEADERS with END_STREAM after DATA, dropped) | Scripted and against h2 | Trailers are taken for a second response |

### I. HTTP/2 limits and floods

Each limit is a value in section 7.8, a row of RFC 9113 10.5 and one test here; each test also asserts with a counting allocator that the client's memory stayed within the stated bound while the peer misbehaved.

| ID | Attack | Proves | Fails if |
|---|---|---|---|
| I1 | Header list above the limit, in one HEADERS and spread over CONTINUATION frames | The stream fails with an error naming the limit; the block is still run through the decoder so the next block decodes (RFC9113:10.5.1:4, 10.5.1:5); above the hard cap on compressed octets the connection ends | The client buffers the block without bound |
| I2 | CONTINUATION flood: frames without END_HEADERS for ever, full and empty | The connection ends with ENHANCE_YOUR_CALM at the frame-count or size limit | Memory or CPU grows with the peer's patience |
| I3 | Reset flood: the server resets every stream at once | The engine's retry budget bounds the requests sent (attempts times requests, with backoff); the count of RST_STREAM frames we send in answer to the server's errors is capped and beyond it the connection ends | The client and server exchange resets in a loop |
| I4 | SETTINGS flood and PING flood while the server does not read | Acknowledgements owed are bounded; at the limit the connection ends with ENHANCE_YOUR_CALM; the write queue never exceeds its bound | A queue of acknowledgements grows without bound |
| I5 | Empty DATA frames without END_STREAM, 1-octet DATA frames, zero-length HEADERS fragments, PRIORITY and frames on closed streams, in bulk | Above the allowance the connection ends; the legitimate uses of RFC9113:10.5:11 (10,000 responses ending in an empty DATA with END_STREAM) pass | Legitimate servers are cut off, or a frame storm costs CPU for ever |
| I6 | WINDOW_UPDATE of one octet at a time | The upload completes, with one DATA frame pending per stream at most (RFC9113:10.5:5) | Frames are queued per update |
| I7 | HPACK bomb (G9) and a table-size update flood | Bounded by the header list limit and the table size we advertised | |
| I8 | A window of 2^31-1 from a server that then stops reading TCP | We hold at most one write buffer; the idle timeout ends the request (RFC9113:10.5:9) | Flow-control credit makes us buffer the body |
| I9 | More streams than the server's MAX_CONCURRENT_STREAMS; a server that lowers the limit while streams run; no SETTINGS yet (we assume 100) | We never exceed the limit in force (RFC9113:5.1.2:7), counted at a scripted server with limits 1, 3 and 100 and 100 requests | Requests are refused in a loop instead of waiting |
| I10 | A server that never acknowledges our SETTINGS, never answers our PING, or sends nothing after the preface | The request ends by the PING timeout or the idle timeout; the connection is not reused | A half-dead connection stays in the pool and eats requests |

### J. HTTP/2 driver, pool and the D10 items (steps 3.4d to 3.4f)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| J1 | 100 concurrent requests on a cold pool to a server that allows 100 streams open one connection; the 99 wait for the one handshake | Accept counter | A connection per request (RFC9113:9.1:5) |
| J2 | With a server limit of 10 and `http2_connections=1`, 100 requests use one connection and at most 10 streams at a time; with `http2_connections=4` they use at most 4 connections and each stays within the server's limit | Counters at a scripted server and at h2 (axum) | The option opens connections without need, or exceeds the stream limit |
| J3 | `tests/client.rs:1100` unchanged: 16 ranged reads multiplex over prior knowledge and report `Version::HTTP_2` | The existing test | |
| J4 | The two retry classes: `REFUSED_STREAM` and a stream above GOAWAY's last id are retried for a POST with a replayable body and counted as a retry; any other reset or a lost connection is retried only for retry-safe requests; a one-shot stream body is never retried | Scripted; the request count at the server | A POST the server may have processed is sent again |
| J5 | `HTTP_1_1_REQUIRED` (on RST_STREAM and on GOAWAY): the request is sent again on a new connection that offers only `http/1.1`; later requests to that pool key use HTTP/1.1 for the life of the client; with prior knowledge it is an error naming the code | A rustls server that records the ALPN list of each connection | The client retries over HTTP/2 for ever |
| J6 | PING probe: a connection idle longer than the threshold gets a PING with its next request; no acknowledgement within the timeout fails its streams as "connection lost" and discards it; an acknowledgement changes nothing; a PING from the server is answered before the next DATA frame (RFC9113:6.7:7, 6.7:8) | Paused clock, scripted peer that swallows frames | A dead connection costs the full read timeout per request (120 s by default) |
| J7 | The idle timeout closes an HTTP/2 connection with no streams after `pool_idle_timeout`, with GOAWAY first (RFC9113:9.1:6); a connection with streams is never closed for idleness | Paused clock | |
| J8 | Backpressure end to end: a reader that stops makes the server stop after one stream window; other streams on the connection continue until the connection window is used; the numbers match section 7.7 | A scripted server that sends as fast as flow control allows and counts | Memory grows with the response size, or one slow reader stalls the connection at once |
| J9 | Cancelling a request sends RST_STREAM(CANCEL), frees the stream slot at once, and the other streams complete | Scripted and h2 | The slot is held until the server finishes a 5 GiB response nobody reads |
| J10 | Zero-copy: DATA payloads reach the caller as slices of the read buffer, and a request body of `Bytes` is written without being copied into a frame buffer | An allocation count and pointer identity of the payload slices | A copy per chunk in either direction |
| J11 | CONNECT over HTTP/2 to a proxy that negotiated `h2`: `:method CONNECT` and `:authority` only; the tunnel is one stream; TLS to the origin runs inside it; two origins share the proxy connection; a reset of the tunnel is a connection-reset error for its user only (RFC9113:8.5:2 to 8.5:12) | A scripted HTTP/2 proxy; nghttpx or Envoy in the real-server group | `:scheme` or `:path` is sent and the proxy refuses the tunnel |
| J12 | The HTTP version is reported per response and per host as today (`Response::version()`, `HostHandle::note_http_version`) | Existing assertions | Statistics say HTTP/1.1 for HTTP/2 traffic |

### K. Differential against reqwest, while it is in the tree

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| K1 | Request transcripts: for the 40 cases of A4 the new client writes the same request line, the same header names and values (order compared with an allow-list), the same body octets and framing | The committed transcripts and a live run of reqwest in the same test binary | A header reqwest adds (`accept: */*`) is missing and a server answers differently |
| K2 | Response interpretation: scripted responses from a generator of the HTTP/1.1 grammar and from valid responses with small mutations (not random octets) go to both clients; status, header map, body octets, error kind, retry flag and "connection reused" are compared | reqwest; every disagreement is fixed or entered in an allow-list file with the row that justifies it (we are stricter on smuggling shapes) | An interpretation differs silently |
| K3 | The complete existing suites of the five crates run under both clients in CI until step 3.5b | 58 + 36 + 65 + 54 + 65 integration tests and the unit tests, unedited | Any behaviour the suites already pin |
| K4 | The emulator suites (RustFS, fake-gcs-server, Azurite) and the Python differential suites run under both clients | The services of `scripts/test-services.sh` | |

When reqwest leaves the workspace's non-test graph (3.5b), K1 keeps its committed transcripts, and K2 keeps hyper and h2 as the peer where the oracle was the server side. reqwest itself is not kept as a dev-dependency unless the owner wants it (decision O9).

### L. Real servers and services

None of these is available through `scripts/test-services.sh` today. Step 3.0 adds an optional group `web` (like `proxy`: not started by a bare `start`), with containers and `FSFAST_TEST_WEB_*` variables; the tests skip without them.

| ID | Against | Proves |
|---|---|---|
| L1 | nginx (its own HTTP/1.1 and HTTP/2), TLS with the test CA | Ranged reads, large downloads and uploads (WebDAV PUT), keep-alive limits (`keepalive_requests` forces GOAWAY and `Connection: close` in the middle of a run), `http2_max_concurrent_streams` set to 8, HEAD, 304, chunked responses, redirects |
| L2 | Caddy (Go's HTTP/2) | The same list; Go sends GOAWAY and uses flow control differently from nginx |
| L3 | nghttpd (nghttp2) | The same list; small windows by option, to exercise H8 and H9 against a third implementation |
| L4 | hyper and h2 through axum (already a dev-dependency) | The implementation we replace as a peer: every test of J runs against it as well as against the scripted peer |
| L5 | squid (HTTP proxy, CONNECT, Basic authentication) and nghttpx or Envoy (HTTPS proxy speaking HTTP/2) | E8, E9, J11 against proxies that are not ours |
| L6 | curl as a second client against the same servers, in the transcript tests | That a difference between us and the transcript is ours and not the server's |
| L7 | RustFS over h2c with prior knowledge; fake-gcs-server and Azurite behind the TLS front of step 3.1 | The backend suites over HTTP/2 against the emulators, which does not exist today |
| L8 | The real services: S3, GCS, Azure Blob | The conformance suite of each backend and the benchmark of section 9, once, before the default changes. **Whether credentials and a budget exist is not known to this plan** (decision O8). Without it the claim "works against the real service" is not made |
| L9 | `live_https.rs` unchanged, through the environment's real proxy | The path every developer machine here uses (CLAUDE.md: outbound HTTPS goes through `HTTPS_PROXY`) |

**h2spec** tests servers: it connects to a server and sends it frames. It cannot test a client **(not verified by running it; it is not installed)**. No client conformance tool was found in the tree or on the host. The equivalent here is groups H and I (one case per row of RFC 9113, from scripted peers) together with three independent server implementations (L1 to L3). If the reviewer knows a client-side tool that can be run, it is added to L.

### M. Fuzz targets

In `fuzz/targets` with the oracles "no panic" and "bounded allocation" that every target has (`docs/dst/fuzzing.md`), a seed corpus from the test vectors, a replay test in the ordinary gate, and a new group `http-wire` in `.github/workflows/fuzz.yml`. Each target exists before the parser it tests is reachable from `HttpClient`.

| Target | Code under test | Input | Oracles beyond the two |
|---|---|---|---|
| `h1_response` | status line, field lines, body framing decision | Octets 0 and 1 seed the chunking; the rest is a server's stream | Same result for every chunking; never more buffered than the head limit; a response that parses re-serialises to an equivalent head; **differential** with `httparse` on the head (allow-list: where we are stricter) |
| `h1_body` | chunked decoder, length-delimited and close-delimited readers | Mode, chunking seed, octets | Same result for every chunking; **differential** with the reference decoder of C8; output never exceeds input; an error is final |
| `http_fields` | `HeaderName`, `HeaderValue`, the list parsers of `Content-Length`, `Transfer-Encoding`, `Connection`, the request-head encoder | Field lines | **Differential** with the `http` crate on acceptance; whatever the encoder writes parses back to the same fields and contains CR LF only as line ends |
| `hpack_decode` | decoder with table sizes from octet 0 | A sequence of blocks | Table size never above the advertised size; output never above the header list limit; **differential** with h2's decoder through its `fuzz_bridge` module if that exposes one (**not verified**; h2's `unstable` feature makes `frame`, `proto` and `fuzz_bridge` public, `hpack` stays private: `h2-0.4.20/src/lib.rs:110-141`) |
| `hpack_roundtrip` | encoder and decoder, structure-aware | `Unstructured` builds field lists and encoder choices | `decode(encode(v)) == v` across many blocks with evictions; sensitive fields never in the table |
| `h2_frames` | frame decoder | Chunking seed, octets | Same events for every chunking; a frame that decodes re-encodes to the same octets apart from padding and reserved bits; never buffers more than one frame of the advertised size |
| `h2_conn` | the connection state machine with the fuzzer as the server, as `ssh_transport` does for SSH: the input is a script of server frames (valid, mutated, out of order) and client operations (open, send body, read, cancel, the clock) | Script | A model of flow control kept by the target: we never send beyond the windows the script granted; never more streams than the limit in force; after a connection error nothing is written but GOAWAY; every limit of section 7.8 holds; the result does not depend on chunking |
| `no_proxy` | the NO_PROXY matcher and the proxy URL parser | Line 1 the list, line 2 the host | **Differential** with hyper-util's matcher while it is a dev-dependency, with the one documented difference |

### N. Simulation (`fsfast-sim`)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| N1 | Determinism: a world that runs `HttpClient` over `SimNet` against a hyper server (HTTP/1.1 and HTTP/2), with redirects and a proxy, gives the same trace hash twice and under the position-independence check | The checks of `fsfast_sim::check`, as `tests/spike_wire.rs` uses them | The client reads a clock, spawns a task or draws a number outside the seams |
| N2 | Under `FaultStream` plans (short reads and writes, stalls, reset or EOF at byte N, black hole) for the swarm seed budget: every request ends in success with the right octets or in an error of the documented kind; no request hangs past its timeouts in virtual time; no connection in an unknown state is reused; permits and tickets all return | A model: the server records what it served, the world compares bodies by hash | A reset at one particular octet of a chunk header leaves the pool poisoned |
| N3 | The pool's timers fire in virtual time (idle expiry, PING timeout, address fallback) | A canary test, as `DST_PLAN.md` section 5 asks | A timer on the std clock |
| N4 | Poll perturbation of the connection tasks: with the spawn hook reordering polls, the invariants of N2 hold | The spawn seam | An ordering bug between the HTTP/2 reader and a cancelled stream |

### O. The existing suites, unchanged

Parent section 8, item 3: a replacement that needs an existing test edited, other than imports, stops and is reported. Known in advance: tests that name `reqwest` types or construct `http::HeaderMap` directly (to be listed by step 3.2; none was found in the backends' test imports by a search for `reqwest`), and the comment-level references to hyper in `faults.rs`.

### Tests that would pass on a wrong implementation, and what is done instead

- A round trip through our own encoder and decoder: every codec has octets from the RFC and a foreign peer (G2, G3, G7, H1, C8).
- A concurrency or stream limit that the test never reaches: I9 and J2 count at the server and assert that the limit was reached and never exceeded.
- A flood test that only checks "an error came back": I1 to I10 also bound memory with a counting allocator.
- A timeout test with a real sleep and a margin: paused clock only.
- A differential test on random octets, which compares two rejections: K2 and the fuzz corpora start from valid messages.
- A "connections opened" count taken at the client: counted at the server's accept.

## 5. Ledger rows

Existing rows that must not change (measured by the existing tests, which run under both clients): `http.read_range.small.requests` 1, `http.open_read.known.requests` 0, `http.read_range.full.wire_bytes_per_1000` 1000, `s3.read_range.small.requests` 1, `s3.open_read.known.requests` 0, `gcs.read_range.small.requests` 1, `gcs.open_read.known.requests` 0, `gcs.read_range.5mib_in_1mib_parts.requests` 6, `azure.read_range.small.requests` 1, `azure.rm_files.1000.requests` 4, `azure.open_read.known.requests` 0, `azure.read_range.5mib_in_1mib_parts.requests` 6, and `engine.read_parallel_into.native_8x1mib.allocations` 27.

New rows. Values are recorded by the first measurement of our client and held from then on; where reqwest can be measured the same way, its value is written next to ours in `docs/BENCHMARKS.md`, and a value of ours above reqwest's needs the owner's decision before the row is written.

| Key | Measured how | Expected |
|---|---|---|
| `http1.request.small.allocs` | One GET with a 1 KiB response through our client over an in-memory stream with a scripted response, current-thread runtime, connection already pooled; `CountingAllocator`, alone in its test binary (parent section 8) | recorded |
| `http2.request.small.allocs` | The same over HTTP/2 on an established connection | recorded |
| `http.connections.sequential_100.connects` | 100 sequential requests, accept count | 1 |
| `http1.concurrent_100.connects` | 100 concurrent HTTP/1.1 requests with the limiter at 64 | 64 (not more than the limit) |
| `http2.concurrent_100.connects` | 100 concurrent requests to a server that allows 100 streams | 1 |
| `http2.concurrent_100.limit_10.connects` | The same with a server limit of 10 and the default `http2_connections` | 1 |
| `http2.download.64mib.window_updates` | WINDOW_UPDATE frames sent for one 64 MiB response read without pause, counted by the scripted peer | 2 x 64 MiB / (window / 2) for stream and connection with the windows of 7.7; recorded |
| `http1.read_range.8mib.wire_bytes_per_1000` | Octets read from the socket per 1000 octets delivered for an 8 MiB ranged read over HTTP/1.1 | recorded (head overhead only) |
| `http2.read_range.8mib.wire_bytes_per_1000` | The same over HTTP/2 with 16 KiB frames (9 octets per frame) | recorded; about 1001 |
| `http1.upload.8mib.body_copies` | Octets copied by the client per octet of an 8 MiB `Bytes` body (an instrumented in-memory stream compares pointers) | 0 |
| `http.retry.stale_connection.requests` | Requests on the wire for one GET that meets a connection closed while idle and noticed at checkout | 1 |

Timings are not gated; they go to `docs/BENCHMARKS.md` (section 9).

## 6. Alternatives

| Alternative | What it gives | Why it is not this plan |
|---|---|---|
| Keep reqwest | No work; advisories arrive through `cargo audit` | The owner's instruction (parent section 1) and D3. It also keeps the simulator out of the HTTP stack (`DST_PLAN.md` section 5) and leaves the idle timeout guessing at hyper's buffers (`src/idle.rs:28-41`). The parent's fallback if tier 3 misses its exit is exactly this |
| hyper and hyper-util without reqwest (`DST_PLAN.md` section 5, PLAN 4.8's original choice) | A stream seam for the simulator, control over the connector, about 500 to 700 lines of ours | Still an external HTTP stack, and h2 with it; E3 of the parent requires hyper, h2, http and tower to be gone |
| HTTP/1.1 only | The smallest client; no HPACK, no flow control | Ruled out by D3: `http2` is a user option, GCS and Azure negotiate HTTP/2 today, the version is visible in statistics |
| Our own HTTP/1.1 with the `h2` crate for HTTP/2 | About half the code and the riskier half left to a maintained crate | **D3 decided that HTTP/2 is ours.** `h2` also depends on `http`, `tokio-util`, `futures-*`, `fnv`, `indexmap`, `slab`, `tracing`, which E3 removes. Recorded here because it is the cheaper design the reviewer will ask about: it is the fallback this plan proposes to the owner if step 3.4 misses its exit while 3.3 has met its own (decision O10) |
| HTTP/3 | Better behaviour on lossy links | Out of scope: not used today, needs QUIC |
| Write the URL type too | One fewer kept crate, 31 packages | D6 keeps `url` for now |
| Put everything into `fsfast-http-transport` | No new crate | The protocol cores would pull tokio, rustls and the engine into every fuzz target and could not be checked for Windows by the local gate. The precedent is `fsfast-ssh` beside `fsfast-sftp` and `fsfast-smb-proto` beside `fsfast-smb` |
| A blocking or `io_uring` client | | Another I/O model than every other backend |

## 7. Design

### 7.1 Crates

**`fsfast-http-proto`** (new; on the workspace lints; no `unsafe`; dependency: `bytes`). No I/O, no clock, no tokio. Added to `windows_crates` in `scripts/gate.sh` (it compiles no C).

| Module | What |
|---|---|
| `types` | `Method`, `StatusCode`, `Version` |
| `header` | `HeaderName`, `HeaderValue`, `HeaderMap`, the name constants in use |
| `validate` | The checks of B1, B2, C2, shared by both encoders |
| `h1` | Request head encoder; response head parser; body decoder (length, chunked, close); chunked encoder. Push-style: `feed(&mut BytesMut) -> Event`, as `fsfast-ssh`'s transport |
| `hpack` | Static table, Huffman, dynamic table, decoder, encoder |
| `h2::frame` | Frame header and the ten frame types |
| `h2::conn` | The client connection state machine: preface, settings, streams, both directions of flow control, field block assembly, the limits and counters of 7.8. Input: octets from the peer and commands (open stream, body data, consume n octets, cancel, tick with the current time). Output: octets to write and events (response head, data, stream end, stream error with its retry class, connection error) |

**`fsfast-http-transport`** keeps its public API and gains an internal module `wire`:

| Module | What |
|---|---|
| `wire/mod.rs` | The seam between policy and stack: `send(WireRequest) -> Result<WireResponse>`, where the response is status, version, headers and a source of `Bytes` chunks. Everything in `client.rs` above it (permits, tuner, statistics, retries, status mapping) is unchanged |
| `wire/legacy.rs` | Today's reqwest code, moved; deleted in 3.5b |
| `wire/native/connect.rs` | Resolver trait, dialer trait, address fallback, socket options, TLS, ALPN, proxy tunnels |
| `wire/native/pool.rs` | The pool |
| `wire/native/h1.rs`, `h2.rs` | The tokio drivers of the two cores |
| `wire/native/redirect.rs`, `proxy.rs`, `tls.rs` | Policy that reqwest, tower-http and hyper-util hold today |

The types of step 3.2 are re-exported from the transport under today's paths (`fsfast_http_transport::{Method, StatusCode, Version, Url, header}`), so the backends' imports do not change.

### 7.2 Public types and what breaks

| Today | After | Breaking for |
|---|---|---|
| `reqwest::{Method, StatusCode, Version}`, `reqwest::header::*` (the `http` crate's types) | Ours, with the subset of the `http` crate's API listed in 2.2 under the same names | Code outside the workspace that passes `http` crate values into the transport or implements `ErrorParser`. None is known (parent section 12 lists "no backend outside this workspace" as to verify). Inside the workspace: nothing but imports, by test B7 |
| `reqwest::Url` (= `url::Url`) | `url::Url`, a direct dependency of the transport (D6) | Nothing: the same type |
| `Response::version() -> reqwest::Version` | `-> Version` (ours) | As the first row |
| `impl reqwest::dns::Resolve for RotatingResolver` | `impl Resolve for RotatingResolver`, our trait: `resolve(&self, host: &str) -> BoxFuture<io::Result<Vec<IpAddr>>>` | Anyone who used `RotatingResolver` with reqwest directly. No use in the workspace |
| `RequestBody::stream<S: futures::Stream>`, `impl futures::Stream for BodyStream` | Unchanged until parent step 2.2 provides `fsfast_core::stream`; then that trait | Parent D8 already covers the stream change of step 2.2 |
| `HttpConfig` | Two fields more (section 12, O4 and O5) and, during the migration, `wire` | Code that builds `HttpConfig` without `..Default::default()`. The backends use the spread form (`fsfast-s3/src/options.rs:182-195`, `fsfast-gcs/src/options.rs:167-179`); IMDS, STS and GCS metadata are checked by step 3.3a |

The Python layer names no transport type (no reference in `crates/fsfast-py/src`), so nothing breaks there. Storage options: `http_client` exists from 3.3a to 3.5b; `http2_connections` and the PING option only if O4 and O5 say so. The changelog states the Rust API changes (CLAUDE.md asks for backwards compatibility of core only; the transport's API is not core's).

### 7.3 Connector

- **Resolve.** Our `Resolve` trait; the default calls `tokio::net::lookup_host` (getaddrinfo on the blocking pool), as today. IP literals skip it. No cache, as today.
- **Dial.** A `Dial` trait, `dial(SocketAddr) -> BoxFuture<io::Result<Box<dyn Stream>>>`, held by the client as a value; production dials TCP, sets `TCP_NODELAY` and a 15 s TCP keepalive through `socket2` (kept under D1), no `unsafe`. The simulator supplies `SimNet`. One boxed call per connection, none per request.
- **Address fallback.** The resolver's order is kept and families are interleaved; attempt n+1 starts 250 ms after attempt n or when it fails; the first success cancels the rest; `connect_timeout` bounds the whole (RFC 8305 section 5 rows; the 21 planned deviations stand). Today's value is 300 ms between families.
- **TLS.** One `rustls::ClientConfig` per client: aws-lc-rs provider, `rustls-platform-verifier` plus the roots of `ca_bundle`, or a verifier that accepts everything when `tls_verify=false` (with today's warning). ALPN `["h2", "http/1.1"]`, or `["http/1.1"]` when `http2=false` or the pool key is marked HTTP/1.1-only (J5). `tokio-rustls` over the dialed stream, so TLS also runs over `SimNet`. `close_notify` is sent on every orderly close (RFC9112:9.8:7).
- **Proxy.** The environment is read once into a snapshot value when the client is built (a seam, like `AutotuneEnv`); the matcher is ours (E7). An `http` target goes to the proxy in absolute-form; an `https` target through `CONNECT`, over HTTP/1.1, or over an HTTP/2 stream when the proxy connection negotiated `h2` and O6 allows it. `Proxy-Authorization` only to the proxy. A tunnel is a `Stream` like any other, so TLS and either protocol run inside it.

### 7.4 Pool

- **Key:** scheme, host, port, and the proxy route (direct, forward proxy, tunnel through proxy with its credentials' identity). The TLS configuration is per client and the pool is per client, so it is not in the key.
- **HTTP/1.1:** a LIFO list of idle connections per key, at most `pool_max_idle_per_host`, each with the time it became idle. Checkout pops, drops entries older than `pool_idle_timeout`, and tests the connection for end of file or unexpected octets with one non-blocking read (F5, D2). A request with a permit never waits for a connection: it opens one. Connections in use are therefore bounded by the AIMD limit, as today (plus streams handed out by `into_stream`, as today). A task per pool closes expired idle connections so that sockets do not outlive the timeout; it is spawned through `fsfast_core::task::spawn` and ends with the pool.
- **HTTP/2:** up to `http2_connections` connections per key (default 1). A request takes the connection with the fewest streams that has a free slot; if none has a slot it opens another when the cap allows, else it waits for a slot. A connection that received GOAWAY, failed, or is near the end of its identifiers takes no new stream and is replaced on demand (RFC9113:9.1:3).
- **Protocol unknown** (an `https` key with `http2=true` and no connection yet): the first request connects; the others wait for the outcome. If it is `h2` they share it (J1). If it is `http/1.1` each opens its own, and the key remembers "HTTP/1.1 last time" so that the next cold burst opens in parallel at once. The memory is a hint for how many connections to open, never for which protocol to speak (RFC9113:3.3:4). **Cost:** the first burst to an HTTP/1.1-only HTTPS origin waits one handshake longer than with reqwest; section 9 measures it (cell "cold start"), and decision O3 says what happens if it shows.

### 7.5 HTTP/1.1 driver

No task per connection. The request future owns the connection it checked out: it writes head and body and reads the response at the same time (one `select`), so an early response stops the upload (F8). The `Response` keeps the connection until the body is read to its end, then returns it; dropped earlier, the connection is closed unless the rest of the message is already in the read buffer (F2).

Reading: the head is parsed out of one `BytesMut`; body octets are split off it as `Bytes` without copying. `Response::range_into(dst)` reads from the socket straight into the caller's memory once the head is parsed, which saves the copy today's path makes from hyper's chunk into `dst`; it stays only if the benchmark shows it is not slower.

Writing: head and the first body slice go out in one vectored write; `Bytes` and chunk lists are written from the caller's buffers; a file is read in 1 MiB pieces as today; a stream of unknown length is chunk-encoded with the chunk header and the data in one vectored write.

### 7.6 HTTP/2 driver

One task per connection owns the socket and the `h2::conn` state machine. Requests talk to it through a bounded command channel and one shared slot per stream (received chunks, wakers). The task's loop: read what the socket has into the read buffer, feed the state machine, deliver events; write control frames first, then DATA, round-robin over the streams that have window and data.

- **Receiving:** a DATA payload is a slice of the read buffer handed to the stream's queue; the queue is bounded by the stream window because credit is returned only when the reader takes the octets (H9, J8).
- **Sending:** at most one DATA frame per stream is prepared, when the socket is writable and both windows allow; frame header and payload slice in one vectored write (J10, I6, I8).
- **Control queue:** PING and SETTINGS acknowledgements, RST_STREAM and WINDOW_UPDATE, bounded (7.8); when it is full the task stops reading the socket until it drains.
- **Cancellation:** dropping the request or the response sends a cancel command; the task writes RST_STREAM(CANCEL) and frees the slot (J9).

### 7.7 Flow control and the memory bound

Today hyper estimates the window from PING round trips, up to 16 MiB. This plan starts with fixed windows, because they give a bound that can be stated and tested, and moves to an estimate only if the benchmark of section 9 requires it.

| Quantity | Value | Why |
|---|---|---|
| `SETTINGS_INITIAL_WINDOW_SIZE` (per stream) | 4 MiB | Half the default 8 MiB ranged request; at 80 ms round trip one stream can carry 50 MiB/s |
| Connection receive window | 64 MiB, set by a WINDOW_UPDATE after the preface | 16 default streams of 4 MiB |
| WINDOW_UPDATE | when half of a window has been consumed by the reader | As `fsfast-ssh`'s channel does; one update per 2 MiB per stream |
| `SETTINGS_MAX_FRAME_SIZE` | 16,384 (the default) | 9 octets per 16 KiB is 0.05 %; larger frames are measured in 3.4d and adopted only with a gain |
| `SETTINGS_HEADER_TABLE_SIZE` | 4,096 (the default) | |
| `SETTINGS_ENABLE_PUSH` | 0 | |

**Bound:** the response octets one connection can hold unread are at most min(64 MiB, open streams x 4 MiB), plus one read buffer (256 KiB), the HPACK table (4 KiB) and one field block in progress (7.8). It is a fixed bound, not charged to the engine's memory budget, because the transport has no budget today and reqwest's buffers are not charged either. In ordinary use the engine reads promptly and the queues are near empty; the bound is what a reader that stops can cost.

**Known weakness:** credit is returned on consumption, so 16 readers that all stop with full windows use the whole connection window and stall the other streams of that connection until one of them reads or is dropped. Test J8 pins the numbers. The alternative (return connection credit on receipt, as Go's client does with a 1 GiB connection window **(from memory, not verified)**) removes the stall and makes the bound open streams x 4 MiB, 256 MiB at 64 streams. Decision O2.

The three values are constants in one place; step 3.4d measures 1, 2, 4, 8 and 16 MiB stream windows under `rtt80-1g` and `rtt20-1g` against reqwest's adaptive window before the values are fixed.

### 7.8 Limits on what a peer may send

HTTP/1.1 values equal hyper's where hyper has one, so that nothing gets narrower (D6); test A7 records today's behaviour first.

| Quantity | Limit | Beyond it | Source of the value |
|---|---|---|---|
| HTTP/1.1 response head | 417,792 octets | error `Protocol`, connection closed | hyper (`io.rs:23`) |
| HTTP/1.1 field lines per head | 100 | the same | hyper (`role.rs:31`) |
| 1xx responses per request | 16 | the same | ours |
| Chunk-size line | 16 hex digits of size; extensions 16 KiB in total per body | the same | hyper (`decode.rs:20`) |
| Trailer section | 16 KiB | the same | hyper (`decode.rs:25`) |
| Error body read for a message | 64 KiB | truncated | `src/error.rs:48`, unchanged |
| HTTP/2 header list, decoded (name + value + 32 per field) | 262,144, advertised as `SETTINGS_MAX_HEADER_LIST_SIZE` | stream error, request fails, connection continues (I1) | ours; hyper's is 16 KiB (`client.rs:52`), so wider than today |
| HTTP/2 field block, compressed, over HEADERS and CONTINUATION | 262,144 octets and 64 CONTINUATION frames | connection error ENHANCE_YOUR_CALM (I2) | ours |
| HPACK integer | value at most 2^32-1, at most 5 continuation octets | COMPRESSION_ERROR | RFC 7541 5.1 rows |
| HPACK string | at most the remaining header list budget | as the header list | ours |
| Streams before the server's SETTINGS | 100 | wait | hyper (`client.rs:61`), RFC9113:10.5:15 |
| Unwritten PING acknowledgements; unwritten SETTINGS acknowledgements | 32 each | ENHANCE_YOUR_CALM (I4) | ours |
| Control queue | 64 frames; WINDOW_UPDATE is merged per stream and not queued | the reader waits | ours |
| RST_STREAM we send because of the server's errors | 50 per connection | ENHANCE_YOUR_CALM (I3) | h2's `DEFAULT_RESET_STREAM_MAX` is 50 (`h2-0.4.20/src/proto/mod.rs:43`) |
| Frames on streams we closed or reset, empty DATA without END_STREAM, empty field fragments, PRIORITY | an allowance of 1,024 per connection, plus 512 for each stream we cancel (a full stream window in 16 KiB frames is 256) | ENHANCE_YOUR_CALM (I5) | ours; h2's local reset bookkeeping is 1,024 (`proto/mod.rs:35`) |
| Received frame size | 16,384 as advertised | FRAME_SIZE_ERROR | RFC 9113 4.2 rows |
| Stream identifiers | no new stream above 2^31 - 2^20 | the connection is replaced | RFC9113:5.1.1 rows |

### 7.9 Retries, AIMD, tuner

Unchanged above the seam. The wire returns an error with a class; the transport maps it to the same `ErrorKind`, retry flag and message prefix as `from_reqwest` does today (F11):

| Class | When | Kind, retry |
|---|---|---|
| timeout | connect, head, idle, total | `Timeout`, engine default |
| TLS | handshake or certificate | `ConnectionFailed`, not retryable |
| connect | refused, unreachable, proxy refused the tunnel | `ConnectionFailed` |
| not processed | `REFUSED_STREAM`; stream above GOAWAY's last id; a request of which no octet was written to a connection that turned out to be closed | `ConnectionFailed`, retryable **for any method** when the body can be replayed (RFC9113:8.7:3) |
| connection lost | reset or end of file after the request was written or while the body was read; other RST_STREAM codes; a connection error; a limit of 7.8 | `ConnectionFailed`, retried for retry-safe requests only, as today |
| protocol | malformed response, redirect limit | `Protocol`, not retryable |
| body length mismatch, invalid request | | as today |

"Not processed" is implemented in `HttpClient::send_with`: a request that is not retry-safe gets the retry policy only for errors of that class. Such a retry is counted in `stats().retries`; reqwest retried these cases inside itself and uncounted (`reqwest-0.13.5/src/retry.rs:305-311`), so the counter can be higher than today on a server that sends GOAWAY often. `retry_refused_only` treats the class as a refusal.

Permits: acquired before the wire is called and held as today (`response.rs` is unchanged above the chunk source).

### 7.10 Timeouts

`src/idle.rs` is tuned to how hyper takes body chunks (its module comment, lines 3 to 41) and is redesigned, as the parent says. With our own socket, progress is what the socket accepted or delivered:

- **Upload:** each successful socket write marks activity; time spent waiting for the caller's producer does not count, as today. The allowance for octets still in the kernel's send buffer (`TAIL`) stays, because seeing the socket's queue needs `unsafe` (`TCP_INFO`), which D9 does not grant; hyper's own write queue no longer has to be guessed, so `TAIL` shrinks from 6 MiB to the kernel's 4 MiB. The allowance for "untracked" bodies (`UNTRACKED_MIN_RATE`, `request.rs:36-49`) disappears: every body's progress is visible. The known floor of `idle.rs:28-41` (a steady upload below about 1.1 MB per timeout looks idle) is re-measured in step 3.3d with the same loopback experiment and its new value is written into the module.
- **Head:** must arrive within `read_timeout` of the last upload progress, as today (octets of a slow head do not extend the wait: D5).
- **Body:** fails after `read_timeout` without a chunk, as today; for HTTP/2, per stream.
- **Connect, total, per-request:** as today.
- The eleven tests of `faults.rs` are the acceptance test (F7).

### 7.11 Redirects

Our own loop over the wire, with today's policy: limit 10 by default; 301 and 302 turn POST into GET; 303 turns everything but HEAD into GET; 307 and 308 keep method and body; when the body is dropped, `content-type`, `content-length`, `content-encoding` and `transfer-encoding` go; on another scheme, host or port, `authorization`, `cookie`, `cookie2`, `proxy-authorization` and `www-authenticate` go; no `Referer`; a body is resent only if it is a `Bytes` of at most 16 MiB (otherwise the outcome is what A5 records today). `Location` is resolved with `Url::join` and checked by B2 before use (D4).

Differences from reqwest that the RFC asks for, each a row and an entry in K1's allow-list (parent section 14, "Redirects"): the fragment is inherited (RFC9110:10.2.2:5; it changes `Response::url()`, not the wire); a 308 without `Location` is returned untouched. The two other items of that list (resending content on 301/302 for PUT and DELETE, and removing seven content fields instead of four) would change what goes on the wire; they are decision O7, default "as today".

### 7.12 D10 items

- **More than one HTTP/2 connection per origin:** section 7.4; `http2_connections`, default 1, which PLAN 4.9 already names as a future pinnable knob (`docs/PLAN.md:512-514`). The tuner's use of it is not part of this plan.
- **`HTTP_1_1_REQUIRED`:** test J5.
- **PING:** sent with the first request on a connection that was idle longer than 10 s; timeout 10 s; no periodic PING while idle. Test J6. Whether it is on by default is O5.
- **HTTP/2 to a proxy:** section 7.3; test J11; default O6.

### 7.13 What the simulator gets

The dialer and resolver are values on `HttpClientBuilder`; the environment is a snapshot; clocks are `tokio::time` and `fsfast_core::clock`; tasks go through `fsfast_core::task::spawn`; the only random draw (none is planned; PING payloads are a counter) would go through `fsfast_core::entropy`. Group N runs the shipped client, not a stand-in.

## 8. Migration

Rules: each step is one pull request or a short series, passes `scripts/gate.sh` for its crates, changes `forgecheck.deps` only by the lines it names, and leaves reqwest the default until 3.5a. From 3.3a the client is chosen by `HttpConfig::wire`, set by the storage option `http_client` (`"reqwest"` or `"native"`) or the environment variable `FSFAST_HTTP_CLIENT`; an unknown value is an error. CI gets a second job that runs the five crates with `FSFAST_HTTP_CLIENT=native`; until step 3.4d it carries a list of the tests that need a feature not built yet, and the list may only shrink.

| Step | What | Exit check |
|---|---|---|
| **3.0** | Tests A1 to A7 against the current client. `scripts/test-services.sh start web` and `env web` (nginx, Caddy, nghttpd, squid, an HTTP/2 proxy), optional like `proxy`. No change in `src` | `scripts/gate.sh fsfast-http-transport` green; the transcripts of A4 committed; `test-services.sh status` lists the new group |
| **3.1** | Baselines (section 9): the harness passes `http_client` through; a TLS front for fake-gcs-server and Azurite so that HTTP/2 can be measured; the `http` target added to `bench/netem`; the cold-start and many-small-requests cells; runs with reqwest recorded in `docs/BENCHMARKS.md` | The baseline tables exist for every cell of 9.2 that can run, and every cell that cannot says why |
| **3.2** | `fsfast-http-proto` with `types`, `header`, `validate`; the transport re-exports them and converts to the `http` crate's types only inside `wire/legacy`. `forgecheck.deps`: `url` becomes a direct line of the transport; the new crate's `bytes`. Root `Cargo.toml`: the new member, in a change made for that purpose. Rows of RFC 9110 sections 2, 5, 9.1, 15 | Tests B1 to B7; `fuzz` target `http_fields`; every existing test of the five crates unedited; existing ledger rows unchanged; W3 and W4 (small requests) not slower than before the step, since the conversion at the boundary is a cost on reqwest's path until 3.5b |
| **3.3a** | The `wire` seam; `wire/legacy` is today's code moved; the option and the environment variable (selecting `native` is an error "not built") | Every existing test unedited; `http1.request.small` benchmark and W1 to W8 on loopback not slower |
| **3.3b** | `h1` codec. Rows of RFC 9112 sections 2 to 8 | Tests C1 to C11, D1 (codec part); fuzz targets `h1_response`, `h1_body` with corpora and replay; nothing reachable from `HttpClient` yet |
| **3.3c** | Connector: resolver and dialer traits, address fallback, socket options, TLS, ALPN. `forgecheck.deps` gains the direct lines `rustls` (already there), `tokio-rustls`, `rustls-platform-verifier` for the transport (parent step 3.3; no new package) | Tests E1 to E4; `tests/tls.rs` under `native` |
| **3.3d** | HTTP/1.1 driver, pool, timeouts, error mapping: `native` serves direct HTTP/1.1 requests without redirects | Tests F1 to F11, D2 to D6; `client.rs`, `faults.rs`, `autotune.rs`, `tls.rs` under `native` except the redirect, proxy and HTTP/2 tests (named in the list); ledger rows `http1.*` and `http.connections.*` recorded; S3 suite (RustFS) under `native`; W1 to W8 for S3 on loopback not slower |
| **3.3e** | Redirects | Tests E5, E6, D4; K1 for the redirect cases |
| **3.3f** | Proxies | Tests E7 to E9, A1 and A2 under `native`; `env_proxy.rs` and `live_https.rs` under `native`; fuzz target `no_proxy`; **exit of parent step 3.3:** every test of the five crates passes under `native` except those that need HTTP/2 (the list has only those), K2 has no unexplained difference, and the HTTP/1.1 cells of section 9 are not slower |
| **3.4a** | `hpack`. Rows of RFC 7541 and the extraction of 3.2 | Tests G1 to G9; fuzz targets `hpack_decode`, `hpack_roundtrip` |
| **3.4b** | `h2::frame`. Rows of RFC 9113 sections 4, 6, 7 | Tests H1 to H3; fuzz target `h2_frames` |
| **3.4c** | `h2::conn`. Rows of RFC 9113 sections 3, 5, 8, 10 | Tests H4 to H16, I1 to I10 against the I/O-free core; fuzz target `h2_conn` |
| **3.4d** | HTTP/2 driver and pool; ALPN selects it; prior knowledge; window values fixed by measurement | Tests J1 to J4, J7 to J10, J12; the list of excluded tests is empty; GCS and Azure suites under `native` over HTTP/2 (L7); ledger rows `http2.*` recorded; the HTTP/2 cells of section 9 not slower |
| **3.4e** | `HTTP_1_1_REQUIRED` fallback, PING probe, `http2_connections` | Tests J2 (cap above 1), J5, J6 |
| **3.4f** | CONNECT over HTTP/2 to a proxy | Test J11, L5 with the HTTP/2 proxy |
| **3.4g** | Simulation worlds; the real-server group; the real services (O8) | Group N for the swarm seed budget; L1 to L6, L9; L8 or the written statement that it could not run |
| **3.5a** | `native` becomes the default; `http_client="reqwest"` remains for one release | All of section 11 except X1; the changelog names the switch and the way back |
| **3.5b** | One release later: `wire/legacy`, the option and the variable are removed; `reqwest`, and `tokio-util` leave `forgecheck.deps`; `futures` leaves the transport if parent step 2.2 has landed, and otherwise stays one direct line until it does (E3 does not name `futures`). ADR-0005 supersedes ADR-0002; `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5 are rewritten | X1 to X3 of section 11 |

Order inside 3.4: a, b, c can be written in parallel (they share only `validate`); d needs all three.

## 9. Performance

### 9.1 What "on par or better everywhere" means here

The owner's standing requirement, with the parent's definition of "not slower" (parent section 11): old and new run alternately in one session, at least ten runs each, on the machine named in the result; for every cell of 9.2 the new median is within 3 % of the old one, or within the spread two builds of the old code show against each other in that session if that is larger. "Everywhere" means every cell, and three measures per cell: throughput or operations per second, CPU seconds per GiB or per 1,000 operations, and peak RSS. Request counts must be equal (they are the ledger's and `stats()`'s).

"Old" is the same commit with `http_client="reqwest"`, so the comparison isolates the client.

### 9.2 Cells

Backends and protocols: `fsfast-http` over HTTP/1.1 and HTTP/2 (nginx with TLS), S3 over HTTP/1.1 (RustFS; `http2=false` is S3's default), GCS over HTTP/2 and with `http2=false`, Azure over HTTP/2 and with `http2=false` (both behind the TLS front of step 3.1).

Workloads: W1 to W8 of `bench/benchcfg.py` (`docs/BENCHMARKS.md`, "Method"), plus three that isolate the client: **cold start** (a new filesystem object, 64 small reads at once: handshakes and the pool's first burst), **many small requests on warm connections** (10,000 x 1 KiB GET at concurrency 64: per-request overhead), **one large stream** (a 4 GiB download and upload on one connection: copies and flow control).

Environments: loopback; `bench/netem` profiles `rtt20-1g` and `rtt80-100m` (the two reference points of PLAN 4.9), which need a Linux machine with root; the real service for S3 and GCS (parent E3), and Azure if O8 provides it.

Implementations in every table, as CLAUDE.md requires: fsfast with reqwest, fsfast with the native client, the reference (aiohttp, s3fs, gcsfs, adlfs) and the strongest real competitor that `bench/run.py` has for the target, which its report names per workload ("Against the fastest competitor"): among obstore, OpenDAL and s5cmd for S3, obstore and OpenDAL for GCS and Azure, obstore and curl for http. Where the native client is slower than a competitor, the result says so and `docs/PLAN.md` gets the note CLAUDE.md asks for, whether or not reqwest was slower too.

Micro-measurements, reported but not part of the gate: the allocation rows of section 5; nanoseconds per parsed response head, per HPACK block and per DATA frame against `httparse` and h2 (criterion, in `fsfast-http-proto/benches`).

### 9.3 What a loopback number may be used for

Loopback measures CPU and request overhead. A statement about a cloud backend cites the netem profile or the real run and says which (CLAUDE.md, "Benchmarks"). HTTP/2 flow control in particular is decided under netem and against real GCS, not on loopback, where windows never fill.

### 9.4 If a cell is slower

1. The step does not merge as "done". The cell, both medians and the spread go into the pull request.
2. One round of work: a profile of the cell (`perf` or a flamegraph, `py-spy --native` from Python), a change, a new measurement.
3. If it is still slower, the effort stops and goes to the owner (parent "Stop" rule), with the cell, the profile and the options: accept with a line in `docs/BENCHMARKS.md` and a note in `docs/PLAN.md`; keep reqwest as the default for that backend or protocol; or the fallback of O10.

## 10. Risks

| Risk | What is done |
|---|---|
| We maintain the security of our own HTTP/2: no advisory reaches us through `cargo audit` any more (parent 7.3) | Every peer-controlled quantity has a limit, a row, a test and a fuzz target (7.8, group I, group M) before the code is reachable; hyper and h2 stay as test peers (D4); a named owner reads the advisories of h2, hyper, nghttp2 and Go's `x/net/http2` and checks each against our code (decision O11: who) |
| A parser bug that reqwest did not have | Fuzz targets with differential oracles; K2; the I/O-free cores take the workspace lints (no `unwrap`, no panicking index) |
| Real cloud endpoints behave in ways no emulator does (S3's `Connection: close` after an error, GCS's GOAWAY after a fixed number of requests or minutes, Azure's limits on streams) | L8, a run of the conformance suites and the benchmark against the real services before the default changes; if no credentials exist the plan says so and the default change waits for the owner (O8). One release with the old client selectable (3.5a) |
| Middleboxes and corporate proxies: TLS interception, proxies that answer CONNECT with HTTP/1.0, add headers or fold lines, or require NTLM or Negotiate (which we, like reqwest, do not speak) | `live_https.rs` through this environment's own proxy (L9); squid and an HTTP/2 proxy (L5); HTTP/2 to a proxy off by default (O6); the lenient parsing RFC 9112 allows a client (bare LF, obs-fold) is implemented and tested (C4) rather than refused; the option to select reqwest for one release |
| Slower than reqwest somewhere | Section 9; reqwest stays the default until every cell passes; the stop rule |
| The fixed flow-control windows are worse than hyper's adaptive ones on some path | Measured in 3.4d under two profiles and against real GCS before the values are fixed; an estimate from PING round trips is the prepared second design |
| The idle timeout changes behaviour for slow uploads | The eleven tests of `faults.rs` unedited; the floor re-measured (7.10) |
| The effort is larger than the parent's estimate (section 13) | Small steps behind an option; 3.3 has an exit of its own; O10 names the fallback |
| Tier 2 lands in the middle and touches the same files (`futures`, `parking_lot`, `tracing`) | New code uses std's `Future` and `poll_fn`, `fsfast_core::task` and its own small bounded queue, and needs none of the three, except `futures::Stream` at the two public boundaries of 7.2 |
| Platform differences (Windows sockets, macOS trust store) | `fsfast-http-proto` is in the gate's Windows check; the transport's tests run in CI's `os-tests` on the three systems with both clients; no errno or socket constant is written out (CLAUDE.md, "Operating systems") |
| A user depends on something reqwest did that nobody listed | A4, A5 and K2 exist to find those before users do; the changelog lists the known differences of 7.9 and 7.11 |

## 11. Exit criteria

Each is a command or a number, reported as met or not met with the output.

| | Criterion | How it is checked |
|---|---|---|
| X1 | reqwest, hyper, hyper-util, h2, http, tower, tower-http are not reachable from a non-test crate by a normal or build edge | `cargo tree -p fsfast-py -e normal,build -i <crate>` prints "did not match any packages" for each; `scripts/forgecheck.sh deps check` passes with the lines of 3.5b removed |
| X2 | Package count at most the parent's recounted E3: 265 for all platforms, 210 on Linux x86-64 | `cargo metadata --locked` as in the parent's "Recount for D6"; measured, not summed |
| X3 | ADR-0005 exists and ADR-0002 says "superseded"; `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5 describe the client that ships | `grep -n "superseded" docs/adr/0002-http-client.md` |
| X4 | Every existing integration and unit test of `fsfast-http-transport`, `fsfast-http`, `fsfast-s3`, `fsfast-gcs`, `fsfast-azure` passes with the native client, unedited except for imports and the tests named in section 4, group O | `git diff --stat <base> -- 'crates/fsfast-*/tests'` lists only named files; `scripts/gate.sh` on the five crates |
| X5 | The emulator suites and the Python suites pass with the native client | `eval "$(scripts/test-services.sh env)"` then the gate and `pytest` |
| X6 | No `planned` row is left in RFC 9112, RFC 9113, RFC 7541, RFC 7617, RFC 8305, and none in the sections of RFC 9110 that section 3.3 assigns; each is `tested`, `not-applicable` or `deviation` | `grep -c $'\tplanned\t' spec-coverage/RFC9113.tsv` and the others print 0; `scripts/forgecheck.sh spec check` passes |
| X7 | Every test of section 4 exists and carries the ID of this plan in a comment | `grep -rhoE "plan: [A-N][0-9]+" crates fuzz \| sort -u \| wc -l` equals the number of IDs in section 4 |
| X8 | Eight fuzz targets exist, replay in the gate, and each has run for at least one hour in the nightly job without a crash, a timeout or an allocation above budget in the code under test | `cargo test -p fsfast-fuzz-targets`; the run summary of `.github/workflows/fuzz.yml`, group `http-wire` |
| X9 | The existing ledger rows of section 5 are unchanged and the new rows exist and pass | `git diff <base> -- docs/resource-ledger.tsv` shows additions only; the gate |
| X10 | Every cell of 9.2 that can run is "not slower" in the three measures; every cell that could not run is named with the reason | The tables in `docs/BENCHMARKS.md` |
| X11 | Group N passes for the swarm seed budget, and a seed gives the same trace hash twice | `cargo test -p fsfast-sim` with the budget of `docs/dst` |
| X12 | The real-service run of L8 is recorded, or the owner has accepted in writing that it was not possible | `docs/BENCHMARKS.md` and this file |
| X13 | `fsfast-http-proto` has no `unsafe`, no dependency but `bytes`, and takes the workspace lints | `grep -rn unsafe crates/fsfast-http-proto/src` is empty; its `Cargo.toml` |
| Stop | A step that misses its exit check after one further round stops and goes to the owner. After 3.3f and after 3.4d the performance cells are a gate of their own (parent "Stop" rule) | |

## 12. Decisions for the owner

| | Decision | Options | Recommendation |
|---|---|---|---|
| O1 | A new crate `fsfast-http-proto` for the I/O-free cores and the value types | (a) new crate; (b) modules inside `fsfast-http-transport` | (a): the fuzz targets and the Windows check need no tokio, rustls or engine; the precedent is `fsfast-ssh` and `fsfast-smb-proto`. It adds a workspace member |
| O2 | HTTP/2 receive windows and when connection credit is returned | (a) 4 MiB per stream, 64 MiB per connection, both returned on consumption: a hard bound of 64 MiB per connection, and 16 stopped readers stall the connection; (b) stream credit on consumption, connection credit on receipt: no such stall, bound of open streams x 4 MiB (256 MiB at 64 streams); (c) an estimate from PING round trips as hyper does today | (a) to start, with the sizes fixed by the measurement of 3.4d; (c) only if a cell of section 9 requires it |
| O3 | The first burst to an HTTPS origin whose protocol is unknown | (a) wait for the first handshake, then share it (HTTP/2) or open the rest (HTTP/1.1); (b) open several at once and close the surplus if it is HTTP/2 | (a): it keeps `http2.concurrent_100.connects` at 1 and follows RFC9113:9.1:5; (b) only if the cold-start cell is slower than reqwest |
| O4 | More than one HTTP/2 connection per origin | (a) built, default 1, raised by `http2_connections` (PLAN 4.9's name); (b) default above 1; (c) opened automatically when all streams are in use | (a): the default follows the SHOULD NOT of RFC9113:9.1:2 and today's behaviour; a value above 1 is a recorded deviation chosen by the user. The tuner's use of the knob is a later plan |
| O5 | The PING probe | (a) on by default: with the first request after 10 s idle, 10 s timeout; (b) built and off by default (reqwest sends none today) | (a), on condition that the real-service runs of L8 show no penalty from any of the three clouds; otherwise (b) |
| O6 | HTTP/2 to a proxy | (a) built, and used when an `https://` proxy selects `h2`; (b) built, off unless an option asks for it, so that `http/1.1` is the only protocol offered to proxies as today | (b): proxies are where unlisted behaviour lives, and today's tunnel is HTTP/1.1 |
| O7 | Redirect behaviour where the RFC and reqwest differ on the wire (resend content on 301/302 for PUT and DELETE; remove seven content fields on a method change, not four) | (a) as reqwest today; (b) as RFC 9110 15.4 | (a) for the migration, so that K1 compares like with like; (b) as a separate change after 3.5b with its own rows |
| O8 | Runs against real S3, GCS and Azure | (a) the owner provides credentials and a transfer budget (`bench/run.py` has a cap); (b) no real run: X12 is "not met", stated, and the owner decides whether the default may change without it | (a); parent E3 already requires S3 and GCS |
| O9 | reqwest after 3.5b | (a) gone from the workspace; hyper, h2 and axum stay as test peers (D4); (b) reqwest kept as a dev-dependency for K2 | (a): the committed transcripts and the foreign servers cover what K needs; (b) keeps 98 packages in the lockfile for one test |
| O10 | The fallback if HTTP/2 (3.4) misses its exit while HTTP/1.1 (3.3) has met its own | (a) stop and keep reqwest for everything; (b) ship the native client for `http2=false` (S3 and its credential clients) and keep reqwest for the rest; (c) the `h2` crate under our HTTP/1.1 client and pool, against D3 | To be decided only if it happens; this plan prepares (b) by construction (the client is chosen per `HttpConfig`) |
| O11 | Who follows the advisories of the HTTP/2 implementations we no longer inherit fixes from | A named person or a scheduled task | A named person, and a line in `docs/dev` saying where the list is |
| O12 | The static table and the Huffman code of RFC 7541 as one row and one test each that read the table from the specification text, instead of 318 rows | (a) as proposed; (b) a row per entry | (a) |

## 13. Size

Grounded in code that exists; **estimates**, in lines, no times.

Reference points, counted in the local registry and in the tree: h2 0.4.20 is 22,529 lines of source (frames 2,979, HPACK 4,740 including its tests, stream and connection logic 9,018, for client and server); hyper's HTTP/1.1 is 9,383 (client and server) and `httparse` 3,065; the `http` crate is 14,603 (headers 6,857); hyper-util's pool 1,125, its connectors 4,274, its proxy matcher 979; reqwest's `connect`, `proxy`, `redirect` and `tls` 4,463. Our own SSH client: `transport` 4,144, `client` 3,049, `channel` 971 lines of source, and 10,914 lines of tests for those three (1.3 times the source).

| Part | Source, estimate |
|---|---|
| `types`, `header`, `validate` | 1,500 to 2,500 |
| `h1` | 1,200 to 1,800 |
| `hpack` | 1,500 to 2,200 |
| `h2::frame` | 1,000 to 1,500 |
| `h2::conn` (client only, no priorities, no push) | 2,500 to 4,000 |
| Connector, TLS, pool, drivers, redirects, proxies, timeouts | 3,000 to 4,500 |
| **Source** | **10,700 to 16,500** |
| Tests at the SSH client's ratio of 1.3 | 14,000 to 21,000 |

The HTTP/2 share (HPACK, frames, state machine, driver, the D10 items) is about 6,000 to 9,000 lines of source, and about twice that with tests. **The parent's D3 says 5,000 to 8,000 lines with tests.** This plan's figure is higher because the precedent was: `fsfast-ssh` was estimated at 6,000 to 9,000 lines with tests (parent D2) and is 16,469 of source and 17,113 of tests (parent section 15).

## 14. Where this plan differs from the parent

1. **`Url` is not replaced.** Parent step 3.2 lists `Url` among "our own types" and says "URL parsing is RFC 3986 with D6". D6 of 2026-12-22 keeps `url` and `idna` for now and E3 was edited to match, so the transport takes `url` as a direct dependency (a `forgecheck.deps` line named by step 3.2) and writes no parser.
2. **A new crate**, `fsfast-http-proto` (O1). The parent places the client "behind the existing `Client` wrapper" and does not say where the cores live.
3. **Step 3.0** is the parent's "Tier 3 starts by adding both tests against the current client", made a step with an exit, and widened by the transcripts and the server group.
4. **Steps 3.3 and 3.4 are split** into 3.3a to 3.3f and 3.4a to 3.4g.
5. **Row notes** that D10 overruled are corrected (section 3.2).
6. **Ledger rows:** the parent's four tier-3 rows are kept; seven are added (section 5), among them the WINDOW_UPDATE row parent section 14 asks for.
7. **The parent's HTTP/2 estimate** is too low by this plan's count (section 13).
8. **Step 3.5 and `futures`:** the parent removes the transport's `futures` line in 3.5. That needs parent step 2.2 first; tier 2 has not started.
9. **E3 says "against the real service for S3 and GCS, with HTTP/2 for GCS and Azure".** Today no benchmark can measure fsfast over HTTP/2 against the emulators, and netem cannot shape the http target; step 3.1 builds both. Real S3 measures HTTP/1.1 only (S3's default is `http2=false`).
10. **Retries hidden inside reqwest become counted retries** (7.9).
11. **`DST_PLAN.md` section 5** decided to compose hyper-util and "not write its own redirect loop or proxy logic". D3 supersedes it; the section is rewritten in 3.5b and its `Wire` trait is this plan's `wire` seam.
12. **Limits are wider than today in one place:** the HTTP/2 header list (256 KiB against hyper's 16 KiB), so that one limit serves both protocols and nothing gets narrower.

## 15. To verify

- That `h2`'s `fuzz_bridge` exposes an HPACK decoder usable as an oracle (group M); otherwise `hpack_decode` has G7's peer test and no in-loop differential.
- That h2spec has no client mode, and whether a client conformance tool exists (group L).
- That rustls answers a TLS 1.2 renegotiation request without our code seeing it (the note of RFC9113:9.2.1:4 already asks).
- What reqwest does today with an `https://` proxy URL and whether it offers ALPN to it (A5 records it).
- Go's client window sizes, cited in 7.7 from memory.
- That fake-gcs-server and Azurite work behind a TLS-terminating front without changes to the backends' endpoint options beyond `ca_bundle`.
- Whether any code outside the workspace uses the transport's Rust API (7.2).
- The three flow-control values and every "ours" value of 7.8: starting points, fixed by the step that measures or tests them.

## 16. Could not determine

- Whether credentials and a transfer budget for real S3, GCS and Azure exist. The harness supports real services; nothing in the tree says they are available (decision O8).
- Whether a Linux machine with root is available for `bench/netem`. The planning host is macOS (Apple M1 Max, 10 cores, 64 GB), which differs from the "4 cores, 15 GB" of CLAUDE.md, and cannot run the profiles.
- Whether a conformance tool for HTTP/2 **clients** can be run. `h2spec` is not installed and, as far as I know, tests servers only.
- Whether the container images for nginx, Caddy, nghttpd, squid and an HTTP/2 proxy can be pulled in this environment. The docker daemon answers; no pull was attempted (a download needs permission). S3, GCS, Azure and SFTP test services were down when checked, so no emulator test was run for this plan.
- Whether `h2`'s `unstable` feature gives a usable HPACK oracle: `frame`, `proto` and `fuzz_bridge` become public, `hpack` stays private; `fuzz_bridge` was not read.
- What today's client does for the cases of test A5 (SOCKS and HTTPS proxy URLs, redirect to a non-HTTP scheme, 307 with a stream body, 308 without `Location`). `request.rs:27` says the redirect is returned to the caller, ADR-0002 says it fails; no test pins either.
- Which competitor is the strongest per backend and workload today. `bench/run.py` reports it per run; this plan names the candidates and did not run the benchmark.
- Exact row counts per step for RFC 9110: its sections are shared between steps 3.2, 3.3b, 3.3d, 3.3e and 3.3f, and the split is made by step 3.2. Section 3.3 gives counts per top-level section only.
- Whether hyper's adaptive window starts from the 65,535-octet default or from hyper's 2 MiB and 5 MiB constants; only the 16 MiB ceiling was read.
- The number of existing tests that will need edits beyond imports in step 3.2; a search for `reqwest` in the backends' sources found none, the test directories were not searched type by type.
