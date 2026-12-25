# Phase plan: fsfast's own HTTP client (tier 3 of the dependencies plan)

Status: **reviewed 2026-12-22; findings worked in (section 17); approved by the owner on 2026-12-22 with the recommendations of section 12. Implementation starts with step 3.0.** Step 3.2 is done (2026-12-22; the note below the table of section 8). Written 2026-12-22 by the planning agent of the phase gate (CLAUDE.md, "Phase gate", step 1) and reviewed the same day by an agent that did not write it (step 2). Section 17 answers every finding (step 3). Section 12 says what the owner decided on 2026-12-22 and what is still open; the owner's approval (step 4) comes before the first code. A change of scope goes into this file first.

Parent: `docs/phases/dependencies-plan.md` (approved 2026-12-22). This plan is its "Tier 3" (section 6, steps 3.1 to 3.5) and inherits its decisions D1, D3, D4, D6, D7, D8, D9, D10. Section 14 of this file lists every place where it differs from the parent.

Statements that were not checked against a source or a run are marked **(not verified)**. Sizes of code that does not exist are **estimates**.

What was read: `CLAUDE.md`; the parent plan in full; `docs/PLAN.md` 4.8, 4.9 (knob inventory, loops 7 and 8, safety rules), 6.2, 8.2 to 8.5; `docs/DST_PLAN.md` section 5; `docs/adr/0002-http-client.md`; all of `crates/fsfast-http-transport` (src and tests); the transport's call sites in `fsfast-http`, `fsfast-s3`, `fsfast-gcs`, `fsfast-azure`, `fsfast-chaos`; `crates/fsfast-sim/src/net.rs` and `tests/spike_wire.rs`; `spec-coverage/documents.tsv` and the row files of RFC 9110, 9112, 9113, 7541, 3986, 3492, 7617, 8305; `docs/resource-ledger.tsv`; `docs/BENCHMARKS.md` (method, netem); `bench/README.md`, `bench/netem/profiles.toml`; `docs/dst/fuzzing.md`, `.github/workflows/fuzz.yml`; `crates/fsfast-ssh` (layout, manifests, test names); `forgecheck.deps`, `forgecheck.toml`, `scripts/gate.sh`, `scripts/test-services.sh`; `cargo tree` for reqwest; the sources of reqwest 0.13.5, hyper 1.13.0, hyper-util 0.1.21, h2 0.4.20 and tower-http 0.6.11 in the local cargo registry, for the defaults cited below. For the revision after the review: the review report; `.github/workflows/bench-competitors.yml`; `docs/dev/real-cloud-tests.md`; h2's `proto/streams/counts.rs`; `rustls-platform-verifier` 0.7.1 (`verification/others.rs`); the passages of `specs/text/RFC9113.txt`, `RFC9112.txt` and `RFC7541.txt` quoted below; `cargo metadata --locked --offline`.

---

## 1. Scope

In scope:

1. An HTTP/1.1 client (RFC 9112, RFC 9110) and an HTTP/2 client (RFC 9113, RFC 7541) of our own, on tokio, `tokio-rustls` and `rustls-platform-verifier` (D7), behind the existing `HttpClient`/`Request`/`Response` API of `fsfast-http-transport`.
2. Our own value types for what reqwest re-exports into public signatures: `Method`, `StatusCode`, `Version`, `HeaderName`, `HeaderValue`, `HeaderMap`, the `header` constants (step 3.2).
3. Everything reqwest, hyper, hyper-util, h2 and tower-http do for us today (section 2.3): pool, connector, address fallback, TLS setup and ALPN, proxies, redirects, error classification.
4. The four items of D10/section 14 item 6 of the parent: fallback on `HTTP_1_1_REQUIRED`, a PING liveness probe, more than one HTTP/2 connection per origin (step 3.4e), and HTTP/2 to a proxy (step 3.6; when it is built is decision O14).
5. The specification rows, tests, fuzz targets, simulation tests, ledger rows and benchmarks of sections 3 to 5 and 9.
6. The removal of reqwest (and with it hyper, hyper-util, h2, http, tower, tower-http from the non-test graph), an ADR that supersedes ADR-0002, and updates of `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5.

Out of scope:

- **HTTP/3 and QUIC.** Not used today (`reqwest` is built with `rustls`, `http2`, `stream` only: `crates/fsfast-http-transport/Cargo.toml:22`).
- **A URL parser.** D6 keeps `url` and `idna` for now, so `Url` stays `url::Url` (section 14, difference 1). The RFC 3986 and RFC 3492 rows stay `planned` for the later D6 work.
- **Content decoding** (gzip, br, zstd). Off on purpose today (ADR-0002); stays off.
- **A cookie jar, a cache (RFC 9111), WebSockets and extended CONNECT (RFC 8441), server push, priorities (RFC 9218), Alt-Svc, 0-RTT, SOCKS proxies, TLS client certificates.** None is in use today. reqwest is built without its `socks` feature, so a `socks5://` proxy URL does not work today either (what exactly happens today is pinned by a test in step 3.0).
- **Hedged requests.** PLAN 4.9 loop 8 describes them; no code implements them (`grep -rn hedge crates/*/src` has no hit). This plan only guarantees what a hedge needs from the client: cancelling a request is cheap and safe (tests F6, J9).
- **The engine**: `fsfast-engine`'s retry, AIMD limiter, tuner, readahead and statistics are used as they are. No change to `fsfast-core`.
- **New user-visible features.** The only new options are the ones D10 makes necessary (section 12, decisions O4 to O6). During the migration the client is chosen by an environment variable, not by a storage option (section 8).
- **Tiers 1 and 2 of the parent.** They have not started (`crates/fsfast-text` does not exist; `base64`, `httpdate`, `futures`, `parking_lot`, `tracing` are still direct dependencies). This plan does not depend on them, with one exception named in step 3.5b.

### 1.1 What parent criterion E3 needs, and what is deferred

The parent's scope rule: "A replacement does what the dependency was used for and no more" (parent section 5). Each item of the first draft that is a change or an addition, with its status. "Deferred" means: not built by steps 3.0 to 3.5, today's value or behaviour is kept, and the item is a change of its own afterwards.

| Item | Needed by E3 | Status |
|---|---|---|
| Our own value types (step 3.2) | Yes, as E3 is written (`http` not reachable) | In scope. Keeping the `http` crate's types instead is decision O13 |
| Fallback on `HTTP_1_1_REQUIRED`, `http2_connections`, the PING probe | No | In scope because D10 (owner, 2026-12-22) puts them into the 3.x steps, "not narrowed and not left out". The probe is built and off by default (O5) |
| CONNECT over HTTP/2 to a proxy | No; reqwest cannot do it today | In scope because of D10; built as step 3.6 after the default has changed, if the owner agrees (O14) |
| The simulator seams (2.4) and group N | No | In scope because the seams cannot be added afterwards without rewriting the connector, and N2 is the only test that puts a fault at every octet of a pooled connection |
| `Response::range_into` reading from the socket straight into the caller's memory | No | Deferred to after 3.5. The body is copied into `dst` as today |
| 250 ms between connection attempts | No | Deferred to after 3.5. 300 ms as today (`hyper-util-0.1.21/src/client/legacy/connect/http.rs:228`) |
| An HTTP/2 header list limit above hyper's 16 KiB | No | Deferred to after 3.5. 16,384 as today |
| A smaller `TAIL` in the idle timeout (4 MiB for 6 MiB) | No | Deferred to after 3.5. 6 MiB as today (`src/idle.rs:67`) |
| `SETTINGS_MAX_FRAME_SIZE` above the default | No | Deferred to after 3.5. 16,384 as today (`hyper-1.13.0/src/proto/h2/client.rs:50`) |
| Counting the resends reqwest and hyper-util do inside themselves in `stats().retries` | No | Dropped. They stay inside the wire and uncounted, as today (7.9) |
| Micro-benchmarks with criterion in `fsfast-http-proto/benches` | No | Deferred to after 3.5; no `criterion` line is added |
| Redirects as RFC 9110 15.4 where reqwest differs on the wire | No | Deferred to after 3.5 (O7) |
| A window estimate from PING round trips | Only if a cell of section 9 requires it | Not built unless the measurement of O2 says so |
## 2. Where we are

### 2.1 Size and shape

`crates/fsfast-http-transport`: 5,001 lines of source in 9 files, 3,055 lines of tests; 58 integration tests (`tests/client.rs` 24, `autotune.rs` 19, `faults.rs` 11, `env_proxy.rs` 2, `tls.rs` 1, `live_https.rs` 1, environment-gated) and 41 unit tests. None carries a `// spec:` tag.

Backends on top of it: `fsfast-http` (36 integration tests), `fsfast-s3` (65), `fsfast-gcs` (54), `fsfast-azure` (65); mock servers are axum (HTTP/1.1; the transport's own tests also use axum with `http2`). `fsfast-chaos` uses the transport in one place (`src/backends.rs:481-501`). `fsfast-py`, `fsfast-cli`, `fsfast-engine`, `fsfast-core`, `fsfast-testkit` and `fsfast-sim` do not name the transport or reqwest in their sources.

reqwest's normal-edge tree on this host (macOS arm64) has 98 distinct packages including the kept ones (`cargo tree -p reqwest -e normal`). Its direct dependencies: `base64`, `bytes`, `futures-core`, `futures-util`, `h2`, `http`, `http-body`, `http-body-util`, `hyper`, `hyper-rustls`, `hyper-util`, `log`, `percent-encoding`, `pin-project-lite`, `rustls`, `rustls-pki-types`, `rustls-platform-verifier`, `sync_wrapper`, `tokio`, `tokio-rustls`, `tokio-util`, `tower`, `tower-http`, `tower-service`, `url`. Measured for this revision (command at X2, section 11): the closure over normal and build edges from `fsfast-py` and `fsfast-cli`, workspace members not counted, is 252 packages for all platforms and 209 for Linux x86-64 today (russh left the graph in b3f5220, after the parent's limits were summed). Without reqwest, and with `url`, `tokio-rustls`, `rustls-platform-verifier` and `socket2` as direct dependencies of the transport, the same graph gives 213 and 171. The whole lockfile graph, dev edges included, is 419 packages and 409 without reqwest: hyper, h2, `http`, tower and axum stay as test peers under D4.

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
Also in use, and missing from the list above until the review (finding 6): `HeaderValue::from_str`, `HeaderName::from_static` and `from_bytes`, `HeaderValue::from(u64)` (`src/client.rs:434`), `Index<&str>` on the map (`crates/fsfast-http/src/lib.rs:1279`) and `AsHeaderName`. The list is a survey; the proof that nothing but imports changes is test B7.

### 2.3 Behaviour we rely on, and who provides it today

Step 3.0 ran the tests of section 4.A against this client on 2026-12-22 (`crates/fsfast-http-transport/tests/baseline/`); "A<n>" in the last column names the test. What a run contradicted is corrected in place.

| Behaviour | Today | Evidence |
|---|---|---|
| Pool: idle connections kept per host 64 (S3 256), idle timeout 90 s | hyper-util pool, configured at `src/client.rs:108-109`; `config.rs:240-241`; `fsfast-s3/src/options.rs:191` | A6: 100 sequential requests use 1 connection, 100 concurrent HTTP/1.1 requests with the limiter at 64 use 64, 100 concurrent HTTP/2 requests on a warm connection use 1 whether the server allows 100 streams or 10. **A cold burst over TLS opens one connection per request of the first window (16 with the default limiter), also when the origin then selects h2**; with prior knowledge it opens 1 |
| A pooled connection the server closed: the request fails and is retried by the engine if retry-safe, a POST is not | hyper error + `fsfast_engine::retry` | `tests/faults.rs:598-624` (4 connections, `retries == 3`, POST fails with `ConnectionFailed`) |
| `TCP_NODELAY`; TCP keepalive after 15 s idle, probes every 15 s, 3 probes; `TCP_USER_TIMEOUT` 30 s on Linux, Android and Fuchsia. A dead peer is noticed by the kernel after about 60 s on an idle connection and after 30 s with unacknowledged data on Linux | reqwest (`client.rs:107`; defaults at `reqwest-0.13.5/src/async_impl/client.rs:304-308`) | not tested |
| Connect timeout 30 s (S3 5 s) | reqwest | `tests/client.rs` `timeouts_and_refused_connections` |
| Address fallback: next address family after 300 ms | hyper-util (`connect/http.rs:228`) | not tested |
| Resolver hook; rotation of the address list per lookup | `src/resolver.rs` | 4 unit tests; `construction_errors_and_dns_rotation` |
| TLS: rustls with aws-lc-rs, OS trust store through `rustls-platform-verifier`, extra roots from `ca_bundle`, "do not verify" | reqwest | `tests/tls.rs` (one test), `live_https.rs` (gated) |
| `SSL_CERT_FILE` and `SSL_CERT_DIR` are honoured on Unix systems other than Apple's and Android (promised by `docs/adr/0002-http-client.md:51-52` and `docs/PLAN.md:322-323`) | `rustls-platform-verifier` calls `rustls_native_certs::load_native_certs()` there (`rustls-platform-verifier-0.7.1/src/verification/others.rs:92`), which reads both variables from the process environment (`rustls-native-certs-0.8.5/src/lib.rs:191-201`). The verifier is kept (D7), so the behaviour is kept with it | `SSL_CERT_FILE`: A9 (run on Linux arm64); `SSL_CERT_DIR`: no test |
| TLS sessions are resumed across connections of one client (one shared `ClientConfig`) | rustls, reqwest | A12: the second and third connection of a client resume (TLS 1.3); another client does not |
| TLS records without application data (TLS 1.3 session tickets, KeyUpdate) arrive on idle pooled connections and do not make them unusable | rustls under hyper | A12 (tickets and a KeyUpdate) |
| ALPN: `h2` and `http/1.1` offered; `http2=false` offers HTTP/1.1 only; prior knowledge speaks HTTP/2 in clear text and, for an `https` URL, offers `h2` alone (`reqwest-0.13.5/src/async_impl/client.rs:828-834`) | reqwest (`connect.rs:1538` ff.) | prior knowledge in clear text: `tests/client.rs:1100`; ALPN selection: A3; prior knowledge over TLS: A5 (a server with only `http/1.1` ends the handshake, `ConnectionFailed`, not retried; to a server without ALPN HTTP/2 is spoken all the same) |
| HTTP/2 use by backend | S3 `http2: false` (`fsfast-s3/src/options.rs:189`), also its IMDS and STS clients and GCS's metadata client; GCS, Azure and `fsfast-http` take the default `http2: true` | `config.rs:244` |
| HTTP/2 flow control: `http2_adaptive_window(true)` | hyper (BDP estimate by PING, limit 16 MiB: `hyper-1.13.0/src/proto/h2/ping.rs:364`) | not tested |
| HTTP/2: `REFUSED_STREAM` and `GOAWAY(NO_ERROR)` are retried inside reqwest: up to twice per request, at once, for any method whose body can be sent again, without backoff, without a signal to the tuner, not counted in our statistics | `reqwest-0.13.5/src/retry.rs:200, 305-311` | not tested |
| A request that was not started on a **reused** connection (the connection turned out to be closed) is sent again at once on another connection: any method, any body (it was never polled), uncounted, in a loop that ends with the first fresh connection. It does not use an engine attempt, so it also works with `max_retries=0` and under `send_once` (`crates/fsfast-gcs/src/auth/metadata.rs:149`) | hyper-util (`client/legacy/client.rs:248-268`, `retry_canceled_requests: true` at `:1034`) | A8 |
| HTTP/2 flood limits: 1,024 RST_STREAM frames sent because of the peer's errors per connection (never decremented); 100 empty DATA frames without END_STREAM per connection; a budget for buffered DATA frames under 256 octets, given back when they are read and by larger frames | h2 (`h2-0.4.20/src/proto/mod.rs:35, 38-40`, `proto/streams/counts.rs:120-143, 169-179`); hyper passes 1,024 (`hyper-1.13.0/src/proto/h2/client.rs:98`) | A7: 100 empty DATA frames pass and 101 end the connection; the 1,025th reset ends it. If the malformed responses end their streams no RST_STREAM is sent, they count all the same, and **the 1,025th request is not told: it waits for `read_timeout`** |
| Limits on what a server may send: 100 header fields and about 408 KiB of head for HTTP/1.1, 16 KiB of chunk extensions and of trailers, 16 KiB header list for HTTP/2, 100 streams before the server's SETTINGS | hyper (`proto/h1/role.rs:31`, `io.rs:23`, `decode.rs:20-25`, `proto/h2/client.rs:52, 61`) | A7. 100 fields pass, 101 do not. The 408 KiB (417,792) are looked at only between reads: a head within them always passes, 420 KiB and 440 KiB passed too, 800 KiB did not. Chunk extensions: 16,384 octets pass. Trailers: 16,383 with the final empty line, and 100 fields. HTTP/2 header list: **16,383 passes, 16,384 does not** (the request fails, the connection goes on). Six CONTINUATION frames pass, the seventh ends the connection (h2 `codec/framed_read.rs:106`). 100 streams before the SETTINGS |
| A line of the response head that ends in a bare LF is accepted | httparse (row RFC9112:2.2:3, "as httparse does today") | A5 |
| Redirects: limit 10 (none for S3, IMDS, STS, GCS metadata); 301/302 turn POST into GET, 303 turns everything but HEAD into GET, 307/308 keep method and body; `content-type`, `content-length`, `content-encoding`, `transfer-encoding` removed when the body is dropped; `authorization`, `cookie`, `cookie2`, `proxy-authorization`, `www-authenticate` removed on another scheme, host or port; no `Referer`. A 3xx without a usable `Location` is returned as it is (`tower-http-0.6.11/src/follow_redirect/mod.rs:300-308`); so is a 307 or 308, and a 301 or 302 that keeps its method, when the body is a stream (`:293-298`; ADR-0002's "fails with an error" is wrong). A redirect to a scheme other than http and https is an error, `InvalidInput`, "invalid request" (`reqwest-0.13.5/src/redirect.rs:320-322`) | tower-http (`follow_redirect/mod.rs:265-291`), reqwest (`redirect.rs:239-250`), `client.rs:111-116` | `authorization_is_dropped_on_cross_origin_redirects`; A4 (ten transcripts); A5 (without a usable `Location`, stream bodies, another scheme, a loop: 11 requests, then `Protocol`, not retried) |
| 307/308 resend only an in-memory body of at most 16 MiB of a client that follows redirects | `src/request.rs:34, 204-212` | `request_bodies_are_sized_without_copies` (partly) |
| Proxies: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` in both cases, read when the client is built; `NO_PROXY=*` bypasses every host including IP literals (our own correction, `client.rs:143-148, 572-582`); explicit proxy URL with Basic credentials; `CONNECT` tunnels, inside which ALPN selects HTTP/2 or HTTP/1.1 as on a direct connection (the path of every developer machine here); no proxy variable is used at all when `REQUEST_METHOD` is set (CGI; `hyper-util-0.1.21/src/client/proxy/matcher.rs:230, 305-311`: the review says only `HTTP_PROXY`, the code empties the `https` slot too); with a `socks5://` proxy URL, explicit or in `ALL_PROXY`, **the client is built and every request fails** with `ConnectionFailed`, retryable, "unsupported scheme socks5", without a connection to the proxy (this row said that the build fails; the line cited for it, `reqwest-0.13.5/src/proxy.rs:741`, is in a block that is commented out). An `https://` proxy works: for an http origin it is offered `h2` and `http/1.1`, and **HTTP/2 is spoken to it if it selects `h2`**; for an https origin it is offered no ALPN and gets an HTTP/1.1 `CONNECT` | hyper-util matcher and tunnel, reqwest | `tests/env_proxy.rs` (2 tests, child processes), `explicit_proxy_and_default_headers`; tunnels: A1, A2, A10; the other cases: A5. A 407 to the `CONNECT` is `ConnectionFailed`, retryable (so it is retried), and only its source chain names the proxy |
| Headers added on the wire: `accept: */*`, `user-agent`, `host`; `user-agent` on the `CONNECT` too | reqwest (`client.rs:285`), hyper | `explicit_proxy_and_default_headers` (partly); A4 |
| `Content-Length: 0` on an empty PUT, POST, PATCH | ours (`client.rs:373-381`) | `empty_uploads_carry_content_length_zero` |
| Request bodies: `Bytes`, chunk lists, files and streams without copies; exact `Content-Length` or chunked; a stream of the wrong length fails | ours over `reqwest::Body` (`request.rs:176-246, 280-331`) | 4 unit tests, `request_bodies_are_sized_without_copies` |
| Response bodies: chunks as `Bytes`; one pre-sized buffer; window cut out of a 200 | ours over `reqwest::Response::chunk` | `collects_bodies_...`, `range_bytes_handles_206_200_and_416`, `range_into_matches_range_bytes`, `window_stops_early_and_truncation` |
| No content decoding | reqwest built without decoders | `fsfast-http` tests |
| Idle (read) timeout in both directions, tuned to how hyper polls bodies | ours (`src/idle.rs`, 509 lines) | 11 tests in `faults.rs` |
| Total timeout per client and per request | reqwest `.timeout` | `timeouts_and_refused_connections` |
| Waiting has two rules: the wait for a permit of the per-host limit is not timed (`src/client.rs:402`); everything inside reqwest's `send`, including the wait for a connection, for the handshake another request started and for an HTTP/2 stream slot, counts against `read_timeout` (`idle::until_idle(rb.send(), ..)`, `src/client.rs:449`) | ours over reqwest | A11. A request that timed out while it waited for a stream slot is still opened, and reset at once, when the slot is free |
| IPv6 literals in URLs: bracketed in `Host`, in absolute-form and in the CONNECT authority; no SNI | reqwest, hyper | A4, for http direct and through a proxy. **An https URL with an IPv6 literal does not work through a proxy today:** the `CONNECT` is right, then the TLS step fails with "Invalid Server Name", because reqwest takes the address with its brackets for the name |
| **A request with a body of unknown length on a connection that answered HTTP/1.0 with `Connection: keep-alive` loses its body:** hyper writes the head as HTTP/1.0 without `Transfer-Encoding` or `Content-Length`, sends no octet of the body, and the caller gets the server's 200. **Fixed for today's client on 2026-12-22 (O16 line 8): refused.** After an HTTP/1.0 response without keep-alive the request goes to a new connection as HTTP/1.1, chunked | hyper (`proto/h1/conn.rs:703`) | A5; line 8 of O16 |
| Retries with backoff, `Retry-After`, "refused only" | ours + engine (`client.rs:248-275`, `604-637`) | `retries_only_retry_safe_requests`, `retry_after_...` |
| Per-host AIMD limit, tuner tickets, statistics | ours + engine (`client.rs:333-560`) | `tests/autotune.rs`, 8 tests in `client.rs` |
| Error classification: timeout, TLS (not retried), connect, body lost (retried), redirect, builder | `src/error.rs:220-263`; the rows are in section 7.9 | `faults.rs`, `tls.rs` |
| Cancellation: dropping a request or a response releases the permit and the tuner ticket | ours (`response.rs` `TuneGuard`, `Drop`) | `autotune.rs` |

### 2.4 The simulator

`fsfast-sim` substitutes the network with `SimNet`: in-memory TCP-like streams with latency, bounded buffers and half-close, wrapped in `FaultStream` (short reads and writes, stalls, reset or EOF at byte N, black hole), and a `Dialer` trait: `dial(host, port) -> impl AsyncRead + AsyncWrite + Unpin + Send` (`crates/fsfast-sim/src/net.rs:625-668`). No HTTP world exists: reqwest cannot take a stream (`docs/DST_PLAN.md:846-855`). The spike `tests/spike_wire.rs` showed that hyper, tokio-rustls and russh run deterministically over `SimStream`.

What a new client must offer the simulator: (1) a connect seam that takes any `AsyncRead + AsyncWrite` stream, as a value held by the client, not a second code path; (2) a resolver seam; (3) no clock but `tokio::time` and `fsfast_core::clock`; (4) every task spawned through `fsfast_core::task::spawn`; (5) randomness only from `fsfast_core::entropy`; (6) no read of the process environment outside a snapshot value (today `client.rs:575`, reqwest and, for `SSL_CERT_FILE` and `SSL_CERT_DIR`, `rustls-platform-verifier` read it directly; the last one stays outside our code, see 7.3); (7) no global state. `DST_PLAN.md` section 5 decided to compose hyper-util; D3 supersedes that, and the section is rewritten in step 3.5b.

### 2.5 Test services, tools and benchmarks that exist

- `scripts/test-services.sh` starts RustFS (S3), fake-gcs-server, Azurite, Samba, sshd, and optionally toxiproxy. It starts **no plain web server, no HTTP/2 server over TLS and no forward proxy**. RustFS speaks h2c with prior knowledge; fake-gcs-server and Azurite speak only HTTP/1.1 in clear text (`docs/BENCHMARKS.md:1670-1682`).
- On the planning host (macOS, Apple M1 Max) on 2026-12-22: the docker daemon answers; `test-services.sh status` reports S3, GCS, Azure and SFTP down; `h2spec`, `nginx`, `caddy`, `h2o`, `nghttpd`, `squid`, `cargo-fuzz` are not installed; `curl` 8.14.1 with nghttp2 1.69.0 is.
- `bench/run.py` measures `fsfast`, the reference (aiohttp, s3fs, gcsfs, adlfs), `fsf` (Rust only), `native` (`curl` for http), `obstore`, `opendal` and `s5cmd` (S3), and can run against real services with a transfer cap (`bench/README.md:40-44`, `bench/run.py:1924-1931`). The http target is a private nginx.
- `bench/netem` shapes `s3 gcs azure smb smb-enc sftp`; **an `http` target under a profile is an error** (`docs/BENCHMARKS.md:1697-1699`). It needs Linux network namespaces and root, so it does not run on the planning host. It does run on GitHub's `ubuntu-latest` runners with `sudo`: `.github/workflows/bench-competitors.yml:176-188` runs `bench/netem/netem.py exec` for `rtt20-1g`, and the same workflow reads public data from real S3 and GCS (`:75`). Its header says "Shared runners are noisy, so nothing here is a gate".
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
| RFC9113:8.5:1 to 8.5:12 | CONNECT over HTTP/2 "is not generated" | Generated when the connection to a proxy negotiated `h2` (step 3.6, decisions O6 and O14) |
| RFC9113:8.7:7, 6.7:1 | PING probe "not used by default" | Built and off by default (step 3.4e, decision O5); the note stays true for the default |
| RFC9113:9.1:2, 9.1:5 | one connection per pool key | More than one is possible; the default stays one (step 3.4e, decision O4) |
| RFC9113:9.2.1:8 | `HTTP_1_1_REQUIRED` "is not retried automatically over HTTP/1.1" | Retried on a connection that offers only `http/1.1` (step 3.4e) |
| RFC9113:10.5:1 | receive windows "charged to the engine's memory budget" | A fixed bound per connection that counts the buffers the unread octets keep alive, not charged: the transport holds no `MemoryBudget` (no use in `crates/fsfast-http-transport/src`). Section 7.7 |
| RFC9112:6.3:10 | a final coding other than chunked "fails with an unsupported-transfer-coding error" | The quoted text says the opposite: "the message body length is determined by reading the connection until it is closed by the server" (`specs/text/RFC9112.txt:945-948`). The body is read to the close and delivered as received, and the connection is not reused (C6). hyper does the same today (the review's reading; A5 records it by a run). Refusing instead is an entry of O16 |
| RFC9112:7.1.1:4 | the chunk-size line with its extensions is limited to "4 KiB" | hyper's limit, 16 KiB of extensions in total per body (7.8). 4 KiB per line would be narrower than today |
| RFC9112:6.1:12 | a chunked request "fails with an error before sending" once an HTTP/1.0 response was seen | Decided (O16 line 8): refused after an HTTP/1.0 response that kept its connection open, where the body would be lost. After one that closed it, today's client sends the request chunked on a new connection as HTTP/1.1, and that stays: the row becomes a `deviation` for that case in step 3.3d (C12) |
| RFC9110:15.4:14 | "these seven fields are removed" | With O7 (a) four are removed, as today. The row becomes `deviation`, its evidence the transcripts of A4 and its test E5, until the change of O7 (b) |
| RFC9113:5.5:3 | unknown frames "count towards the per-connection limit on frames that do no work" | Kept; the first draft's 7.8 had no such limit. Now in 7.8, test I12 |
| RFC9113:6.5.2:13 | (correct) | Tested by H5 with the value 1. The first draft's H5 named only "other than 0 or 1" |
| RFC7541:4.2:2 | our encoder's table is "min(server's SETTINGS_HEADER_TABLE_SIZE, 4096)" | Kept; the first draft's 7.8 did not carry it. Now in 7.8, test I13 |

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
| 3.6 proxy over HTTP/2 | RFC 9113 8.5 (13; 12) | These rows stay `planned` until step 3.6 and are excepted from X6 if O14 puts 3.6 after 3.5 |

A row that this plan decides not to follow becomes `deviation` with its evidence and its test, as CLAUDE.md requires. Known in advance: RFC9110:9.2.2:9 (the engine retries more than once; parent D10, item 5); the 21 planned deviations of RFC 8305 (no separate AAAA and A queries through `getaddrinfo`); `rotate_dns` against RFC8305:4:2.

## 4. Tests, written before the design

Rules for the whole list:

- A test of our client against our own server proves agreement, not correctness. Every codec test therefore has an oracle that is not ours: octets written out in the RFC, a table parsed from the RFC text, a peer that is not ours (hyper and h2 through axum, kept as dev-dependencies under D4; nginx, Caddy, nghttpd; curl), or reqwest itself while it is in the tree.
- Scripted peers are raw sockets or in-memory streams that send exact octets; they do not use our encoder to produce what our decoder reads, unless the test is about the round trip only and says so.
- Timing tests run on tokio's paused clock. No new test sleeps real time for a margin. The existing `tests/faults.rs` sleeps real time; it stays unedited as a regression suite, and each of its cases gets a paused-clock twin (F7).
- A memory bound is measured as peak live bytes. `fsfast_testkit::ledger::CountingAllocator` exposes only `allocations()` (`crates/fsfast-testkit/src/ledger.rs:92-105`). The measuring allocator of the fuzz targets (`fuzz/targets/src/alloc.rs`: `measure` returns the peak of the calling thread) is moved into `fsfast-testkit` in step 3.0, an addition to the testkit. It measures per thread, so the bound tests of a crate share one test binary on a current-thread runtime (`tests/bounds.rs` in `fsfast-http-proto` and in the transport) and do not need a binary each.
- A limit is tested from both sides: the largest accepted input and the smallest refused one.
- Tests that need a service are gated on environment variables and print a skip message (CLAUDE.md, "Testing").

"Fails if" names a wrong implementation the test would catch.

### A. Safety net on the current client (step 3.0, before any new code)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| A1 | A successful `CONNECT` tunnel: HTTPS origin reached through an HTTP proxy; the origin sees the request, the proxy sees `CONNECT host:port` and nothing of the request | An in-process proxy on a raw socket that records its input and splices bytes; a rustls origin with the test certificate | The client sends the request to the proxy in clear text, or verifies the certificate against the proxy's name |
| A2 | `Proxy-Authorization: Basic` goes on the `CONNECT` and not to the origin; a 407 is an error that names the proxy (observed: only in its source chain, 2.3) | The recorded bytes of proxy and origin | Credentials leak to the origin, or the origin's `Authorization` goes to the proxy |
| A3 | ALPN: the client offers `h2` then `http/1.1`; a server that selects `h2` gets HTTP/2, one that selects `http/1.1` or nothing gets HTTP/1.1; with `http2=false` only `http/1.1` is offered | A rustls server that records the ClientHello's ALPN list and selects per test; `Response::version()` | HTTP/2 is spoken to a server that did not select it, or `http2=false` still offers `h2` |
| A4 | The wire transcripts of reqwest, recorded once and committed: request line, header names and values in order, body framing, for 42 cases (each method; empty, `Bytes`, chunked-list, file and stream bodies; default headers; Basic auth; cookies; `params`; each redirect status with each method and body kind; same-origin and cross-origin redirects; explicit proxy for http and https targets; an IPv6 literal as host, direct and through a proxy) | A raw recording server; the recorded files are the oracle for section K | (they are the baseline) |
| A5 | What today's client does in the cases nobody pinned. Expected from reading the sources (2.3), to be confirmed by the run: an explicit `socks5://` proxy URL fails when the client is built (**the run showed otherwise:** the client is built and its requests fail, 2.3); a redirect to a non-HTTP scheme is `InvalidInput`; a 3xx without `Location` and a 307 or 308 with a stream body are returned as they are. Not known before the run: an `https://` proxy URL and the ALPN offered to it; a `socks5://` URL in `ALL_PROXY`; a redirect loop; a chunked request after an HTTP/1.0 response; `Transfer-Encoding: gzip` and `gzip, chunked` in a response; a head line ending in a bare LF; prior knowledge with an `https` URL against a server that offers only `http/1.1` | The observed result is written into the test with `// spec: none` and its source | (baseline; section K compares, and O16 lists what may differ) |
| A6 | Connections opened: 100 sequential requests, 100 concurrent HTTP/1.1 requests, 100 concurrent requests to one HTTP/2 origin that allows 100 streams, and to one that allows 10 | A raw accept counter | (baseline for the ledger rows of section 5; recorded as a measurement, not a row) |
| A7 | Each limit of section 2.3 as today's client enforces it: 100 and 101 header fields, a head of 400 KiB and of 420 KiB, a 17 KiB HTTP/2 header list; and the HTTP/2 flood limits: 100 and 101 empty DATA frames without END_STREAM, 1,024 and 1,025 malformed responses that each make the client send RST_STREAM, 10,000 late WINDOW_UPDATE frames on closed streams | Scripted responses | (baseline: our limits must not be narrower, D6) |
| A8 | The resend of an unstarted request: a server closes an idle connection; the next request on it, a POST with a one-shot stream body, with `max_retries=0`, succeeds on a second connection; `stats().retries` stays 0; the server saw the body once | Scripted server, accept counter | (baseline for F12) |
| A9 | `SSL_CERT_FILE` naming the test CA makes a server with a certificate of that CA trusted, in a child process as `env_proxy.rs` does; `#[cfg(all(unix, not(target_vendor = "apple")))]`, because the verifier reads the variable only there (2.3) | A rustls server | (baseline for E11) |
| A10 | HTTP/2 inside an HTTP/1.1 `CONNECT` tunnel: 100 concurrent requests to an HTTPS origin that selects `h2`, through the recording proxy of A1, use one tunnel and one connection (observed on a warm connection; **a cold burst opens 16 tunnels**, 2.3) | The proxy's count of `CONNECT` requests; the origin's accept count | (baseline for J13) |
| A11 | Waits inside `send`: with a server that allows one stream and does not answer it, a second request ends as `Timeout` after `read_timeout`; so does a request that waits for a handshake the server never completes | Scripted HTTP/2 server; a short timeout, the assertion is on the kind only | (baseline for J14) |
| A12 | TLS: whether the second connection of a client to one origin resumes the session, and that an idle TLS 1.3 connection on which the server sent session tickets is reused | A rustls server reporting `handshake_kind()`; accept counter | (baseline for E13) |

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
| C4 | Field lines: optional whitespace around the value is removed; an empty value is kept; no whitespace before the colon (RFC9112:5.1:2); obs-fold replaced by SP before the value is interpreted (RFC9112:5.2:5); a bare CR makes the element invalid (RFC9112:2.2:5); a line starting with whitespace before the first field is refused (RFC9112:2.2:10); a status line or field line ending in a bare LF is accepted (RFC9112:2.2:3), a bare LF inside chunked framing is not | Hand-written octets per row; differential against `httparse` with an allow-list of the cases where we are stricter | `Content-Length : 5` is read as a length, or a folded line becomes two fields |
| C5 | The parser gives the same result for every split of the input: the head fed whole, octet by octet, and at every single split point | Self-consistency over the corpora of C3, C4 and the valid transcripts | State is lost at a read boundary (the commonest parser bug) |
| C6 | Body length rules in the order of RFC 9112 6.3: HEAD, 1xx, 204, 304 have no body whatever the fields say (6.3:1 to 6.3:5); `Transfer-Encoding` overrides `Content-Length` (6.3:6) and the connection is not reused; a final coding other than chunked reads to the close (6.3:10); `Content-Length` lists of equal values are one value, differing values are an error (6.3:12, 6.3:13); neither field reads to the close (6.3:20) | One scripted response per rule and per conflict; expected body and "reusable" flag written out | A response with both fields leaves octets on the connection that the next request reads as its response |
| C7 | `Content-Length` is 1*DIGIT: a sign, a space inside, hex, an empty value, a value above 2^64-1 and a value above the octets that follow are each refused or reported as incomplete (6.3:17, 6.3:18) | Enumerated values | `+5`, `5 5` or `0x5` is parsed as a number |
| C8 | Chunked decoding: sizes in hex of either case, extensions ignored (7.1.1:4), the last chunk, trailers parsed and dropped without merging (7.1.2:4), the final CRLF; overflow of the size refused (7.1:9); a missing CRLF after chunk data refused | The examples of RFC 9112 7.1 written out; a reference decoder of about 30 lines inside the test module that shares no code with ours; the split-invariance of C5 | A 17-digit chunk size wraps to a small number and the rest is read as a new response |
| C9 | Chunked encoding of a stream body of unknown length: every chunk framed, the zero chunk and final CRLF sent once, nothing after | Decoded by the reference decoder of C8 and by hyper's server (axum) | A body ending on a chunk boundary sends two terminators |
| C10 | A truncated body is an error for a length-delimited and a chunked response, and a normal end for a close-delimited one over clear text; over TLS a close-delimited body without `close_notify` is an error (RFC9112:9.8:5) | Scripted server that closes at each point; a rustls server that closes with and without the alert | A cut-off download is returned as complete |
| C11 | 1xx responses: any number up to the limit of 7.8 before the final response are skipped; a 101, which we never ask for, is returned as status 101 without content and its connection is not used again (O16 line 10); a 100 after we sent no `Expect` is skipped | Scripted | A 103 with fields is returned as the response |
| C12 | A stream body of unknown length to an origin whose last response was HTTP/1.0 (RFC9112:6.1:12): refused before anything is sent if that response kept the connection open, sent chunked on a new connection if it closed it (O16 line 8, and the tests of A5) | Scripted HTTP/1.0 server; the recorded octets | The behaviour changes without a decision |
| C13 | 426 and an `Upgrade` field in a response are a status and a field like any other: nothing is upgraded, the caller's status mapping sees the 426, and the connection is reused if the framing allows | Scripted | A 426 is treated like 101, or the client waits for a protocol switch |
| C14 | `Transfer-Encoding: gzip, chunked`: chunked is the final coding, so the chunked framing is removed and the gzip octets are delivered undecoded, as A5 recorded (refusing is an entry of O16). `Transfer-Encoding: gzip` alone reads to the close (C6) | Scripted; the reference decoder of C8 | The framing decision looks at the first coding instead of the last |

### D. HTTP/1.1 security shapes

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| D1 | Each limit of section 7.8 for HTTP/1.1 (head size, field count, chunk-size digits, extension total, padding per chunk-size line, trailer size and lines, number of 1xx): the largest accepted input passes, one more octet or item fails with an error naming the limit, and memory stays within the bound | Scripted peers; peak live bytes from the measuring allocator | A server can make the client allocate without bound by never ending a line |
| D2 | Octets that arrive on an idle pooled connection, or after a complete response, are never a response: the connection is closed and the next request uses another (RFC9112:9.2:5, 6.3:28) | Scripted server that sends two responses to one request | The second response answers the next request (response queue poisoning) |
| D3 | A response with conflicting framing is delivered at most once and its connection is closed (6.1:17, 6.3:16) | Scripted, with a second request following | The connection goes back to the pool |
| D4 | A value we received is never written back into a request without passing B1/B2: `Location` with CR LF, a cookie option with CR LF, a URL with a raw CR | Scripted redirect to a recording server | A redirect target injects a header into the next request |
| D5 | A server that sends its head one octet per interval shorter than the idle timeout is cut off by the head deadline; a body sent that way does not grow memory | Paused clock; the head rule of section 7.10 | A slow server holds a permit and a connection for ever while "making progress" |
| D6 | A server that accepts the connection and never reads: the upload stops within the idle timeout and holds at most one write buffer of body | Paused clock, in-memory stream with a bounded buffer | The request body is buffered in full |

### E. Connector, TLS, redirects, proxies (steps 3.3c, 3.3e, 3.3f)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| E1 | Address fallback: families interleaved in the resolver's order; the next attempt starts after 300 ms (today's value) or when the previous one fails; the first success wins and the others are cancelled; the connect timeout bounds all of it | A scripted dialer and resolver on the paused clock that record attempt times | A dead first address costs the full connect timeout (RFC 8305 section 5 rows) |
| E2 | The resolver hook is called once per connection attempt, never for an IP literal; `rotate_dns` rotates within each family | Counting resolver | A pooled connection triggers a lookup, or rotation mixes families |
| E3 | TLS: unknown issuer fails as a TLS error that is not retried; `ca_bundle` adds roots; `tls_verify=false` accepts; the name is checked for host names and IP addresses; SNI is sent for names and not for IP literals | The existing `tests/tls.rs` unchanged, plus a server with a certificate for another name | Verification is skipped, or the SNI of the proxy is sent for the origin |
| E4 | A3 again for the new client, plus: with `http2=false` an HTTP/2 preface is never sent; prior knowledge on an `http` URL writes the preface at once, and on an `https` URL offers `h2` alone and fails if the server does not select it, as today (RFC9113:3.3:2; A5) | As A3 | The preface is written on a TLS connection that negotiated `http/1.1` |
| E5 | Redirect policy: every cell of A4's redirect cases (status by method by body kind by same or other origin) gives the request reqwest gives, except the listed differences | The transcripts of A4; the allow-list of section 7.11 | `Authorization` survives a hop to another port, or a POST body is resent on a 303 |
| E6 | The redirect limit: exactly `max_redirects` hops are followed and the next is an error of kind `Protocol`, not retried; `max_redirects=None` returns the 3xx | Scripted chain of n and n+1 hops | An endless redirect loop spins |
| E7 | Proxy selection from an environment snapshot: each variable in both cases and their precedence; `NO_PROXY` entries: exact host, domain suffix with and without a leading dot, IP, CIDR, port forms, `*`; IP-literal URLs, IPv6 with and without brackets; `REQUEST_METHOD` set means no proxy variable is used | Property test against hyper-util's matcher (dev-dependency) with our one documented difference (`*` covers IP literals); the two tests of `env_proxy.rs` unchanged; a table of cases with curl's result recorded | A local service is sent to the proxy, or an internal host bypasses it |
| E8 | A1 and A2 for the new client; a `CONNECT` answered with a non-2xx status is an error carrying that status; octets after the proxy's 2xx head belong to the tunnel; no `Transfer-Encoding` or `Content-Length` in a 2xx to CONNECT is interpreted (RFC 9110 9.3.6 rows) | As A1 | The first octets of the TLS handshake are lost, or a proxy error page is parsed as the origin's response |
| E9 | An `http://` target through a proxy is sent in absolute-form with `Proxy-Authorization`; an `https://` target never is | Recording proxy | Credentials for the proxy reach an origin |
| E10 | Socket options of a dialed connection: `TCP_NODELAY`; keepalive after 15 s, every 15 s, 3 probes; `TCP_USER_TIMEOUT` 30 s where the system has it | Read back from the socket with `socket2::SockRef`; the user timeout `#[cfg]`-gated to Linux and Android with the reason; the values of 2.3 | A dead peer holds a request until the read timeout (120 s by default) where today the kernel ends it after 30 to 60 s |
| E11 | A9 unchanged under the new client | As A9 | Our TLS setup builds its roots in a way that loses the variables |
| E12 | An IPv6 literal: `Host: [::1]:8080`, the same in absolute-form and as the CONNECT authority; no SNI; the certificate is checked against the address | Octets written out from RFC 9112 3.2 and RFC 3986 3.2.2; the transcript cases of A4 | The brackets are missing, or the zone or port is cut at the first colon |
| E13 | A12 under the new client; the HTTP/1.1-only configuration of J5 uses the same session store, so a fallback connection can resume; the checkout probe of 7.4 goes through rustls: 100 sequential requests over TLS 1.3 to a server that sends tickets, and to one that sends a KeyUpdate while the connection is idle, use one connection; application data on an idle TLS connection discards it (D2 over TLS) | rustls server; accept counter | A probe that peeks at the raw socket discards every TLS connection, and F1, F5 and D2 on plain TCP still pass |

### F. Pool, timeouts, cancellation (step 3.3d)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| F1 | Reuse: 100 sequential requests open one connection; the most recently used idle connection is taken first; at most `pool_max_idle_per_host` stay idle; an idle connection is closed after `pool_idle_timeout` on the paused clock | Accept counter, close observed by the server | Every request opens a connection, or idle sockets are never closed |
| F2 | A connection is reused only after its response was read to the end; a response dropped with unread body closes the connection unless the rest was already received | Scripted server that counts requests per connection | A half-read body is followed by a request on the same connection |
| F3 | `Connection: close` in either direction and an HTTP/1.0 response without `keep-alive` end reuse (RFC9112:9.3:2 to 9.3:5, 9.6:5, 9.6:10) | Scripted | A request is written to a connection the server said it would close |
| F4 | `tests/faults.rs:598` unchanged: a connection the server closed while idle fails the request, the engine retries a GET (`retries == 3`, 4 connections) and does not retry a POST | The existing test | The pool hides the failure differently and the counts change |
| F5 | A closed idle connection that is noticed at checkout (end of file readable) is discarded without failing any request | Server closes, the client waits, then sends; `retries == 0` | A detectable stale connection still costs a retry |
| F6 | Cancellation at each point (waiting for a permit, connecting, in the TLS handshake, writing the head, in the body, waiting for the head, reading the body): the permit and the tuner ticket are released, no task and no socket is left, and an HTTP/1.1 connection in an unknown state is closed, not pooled | A harness that drops the future at the n-th poll for every n; counters of live tasks and open sockets | A cancelled request leaves its connection in the pool with a response on the way |
| F7 | (a) The eleven tests of `tests/faults.rs` pass unedited with the new client. They sleep real time and are tuned to hyper's buffers and a 6 MiB `TAIL` (`tests/faults.rs:465-500, 628-651`), so they are a regression suite and not the acceptance test. (b) Each of the eleven has a twin on the paused clock over a bounded in-memory stream (the stream of D6), with the same scenario and exact virtual times: the request ends at `read_timeout` after the last progress, not earlier and not later | (a) the existing tests; (b) virtual time read from the clock, the octets the stream accepted | The idle timeout cuts off a slow but steady upload, or misses a dead server; a twin fails where the real-time test passes by its margin |
| F8 | While a request body is being sent, an early final response is read, the upload stops, and the connection is not reused (RFC9112:9.5:6, 9.5:7) | Scripted server that answers 403 after the head | The client writes 5 GiB to a server that already said no |
| F9 | The total timeout covers the response body; the per-request timeout overrides it | Paused clock | A stalled body outlives `total_timeout` |
| F10 | Pipelining is never used: a second request is written only after the previous response ended | Scripted server that fails if it reads two heads | |
| F11 | One test per row of the table in 7.9: kind, retry flag and leading words. Rows marked "as today" are also run against reqwest, and both results are compared | The table of 7.9; `src/error.rs:220-263`; the existing tests of `faults.rs`, `tls.rs`, `client.rs` unchanged | A TLS failure becomes retryable and is tried five times, or a malformed response stops being retried |
| F12 | A8 under the new client, and its limits: the resend happens only on a reused connection and only if no octet of the body was taken from the caller; a failure on a fresh connection is not resent; a request whose head was written and whose connection then closed is not resent for a POST | Scripted server that closes at each point; the count of requests and of body octets the server saw | The GCS metadata probe (`send_once`) starts to fail on a stale connection, or a POST the server may have read is sent twice |

### G. HPACK (step 3.4a; I/O-free)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| G1 | Integer coding with every prefix length 1 to 8: the examples of RFC 7541 C.1; the largest value; a continuation longer than the limit and a value above 2^32-1 are errors (RFC 7541 5.1 rows) | Octets from the text | A long run of 0x80 octets overflows or loops |
| G2 | The static table equals Appendix A and the Huffman code equals Appendix B | Both parsed from `specs/text/RFC7541.txt` at test time | One wrong entry: undetected by any round trip, since encoder and decoder share the table |
| G3 | All of Appendix C: C.2 (literals), C.3 and C.4 (requests without and with Huffman), C.5 and C.6 (responses with eviction): decoded fields, dynamic table contents and table size after each block; our encoder produces the octets of C.3 and C.4 when given the same choices | Octets and table states from the text | Eviction order or the 32-octet entry overhead is wrong |
| G4 | Huffman decoding: padding longer than 7 bits, padding that is not all ones, and the EOS symbol inside a string are errors (RFC 7541 5.2 rows) | Hand-built bit strings | A string with EOS is accepted |
| G5 | Dynamic table size update: allowed only at the start of a block; above the size we advertised is an error; a reduction evicts; after we lower `SETTINGS_HEADER_TABLE_SIZE` the peer's block must begin with an update (RFC 7541 4.2, 6.3 rows) | Hand-built blocks | The peer can grow our table beyond what we allowed |
| G6 | An index of 0 and an index beyond both tables are errors (RFC 7541 2.3.3, 6.1) | Hand-built | Out-of-range read |
| G7 | Differential in both directions against a peer that is not ours: our encoder's blocks are decoded by h2 (an axum server echoes the fields it saw), h2's blocks by ours, over generated field lists including repeated names, empty values, values up to the limit and never-indexed fields | hyper and h2. Its reach is limited: our decoder sees only what h2's encoder chooses to emit, and the fields pass through `http::HeaderMap` | Our encoder and decoder agree with each other and with nobody else |
| G8 | Sensitive fields (`authorization`, `proxy-authorization`, `cookie`, anything marked sensitive) are written as never-indexed literals and never enter the dynamic table (RFC7541:6.2.3:6, 7.1.3) | The encoded octets, inspected | A token becomes guessable through the table |
| G9 | The decoder's output is capped by the header list limit: a block of 4 KiB that expands to more than the limit through table references stops at the limit, the table stays consistent, and later blocks decode | A block built by hand from one large entry referenced many times | An HPACK bomb allocates the product |
| G10 | A second foreign encoder without a download: `curl` built with nghttp2 (8.14.1 with nghttp2 1.69.0 on the planning host) sends several requests with long and repeated fields on one prior-knowledge connection to a raw recording server; the recorded HEADERS and CONTINUATION payloads go through our decoder and must give the fields curl was told to send. Skipped with a message where `curl --version` shows no nghttp2 | nghttp2's encoder: Huffman strings, indexing and table reuse across blocks | A decoder bug in a form h2's encoder never emits |
| G11 | The stories of the `hpack-test-case` corpus (blocks from several implementations with the expected fields; **from memory, not verified**) decode to their expected fields, and our encoder's output for the same fields decodes back | The corpus, committed with its licence. **A download: needs the owner's permission (O17).** nghttp2's `inflatehd` and `deflatehd` are the same kind of oracle and are not installed; no Python `hpack` package is in `.venv` | As G10, for more encoders |

### H. HTTP/2 frames and connection state machine (steps 3.4b, 3.4c; I/O-free)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| H1 | Every frame type encodes and decodes against octets written out from the layouts of RFC 9113 section 6, including flags, padding and the reserved bit ignored on receipt | Octet strings in the test | A layout error that our own peer would mirror |
| H2 | Each size rule: a frame above the size we advertised, PING not 8, RST_STREAM not 4, WINDOW_UPDATE not 4, SETTINGS not a multiple of 6, SETTINGS ACK with a payload, PRIORITY not 5, padding at least the payload: the error named by the row (connection or stream, with its code) | One scripted frame per row | A short frame is read past its end |
| H3 | Frames split at every octet position give the same events as whole frames | Self-consistency over the corpus of H1 | |
| H4 | The preface: the 24 octets of RFC9113:3.4:3, then SETTINGS, before anything else; a server whose first frame is not SETTINGS is a connection error | A raw recording peer | |
| H5 | SETTINGS: each parameter's range (ENABLE_PUSH from a server: 0 is accepted and every other value is a connection error PROTOCOL_ERROR, the value 1 by RFC9113:6.5.2:13 "A client MUST treat receipt of a SETTINGS frame with SETTINGS_ENABLE_PUSH set to 1 as a connection error", larger values by "Any value other than 0 or 1 MUST be treated as a connection error", `specs/text/RFC9113.txt:1675-1686`; INITIAL_WINDOW_SIZE above 2^31-1, MAX_FRAME_SIZE outside 2^14 to 2^24-1) is the error of its row; unknown parameters are ignored; every SETTINGS is acknowledged once; our own settings take effect only when acknowledged | Scripted, one case per value 0, 1, 2 and 2^32-1 | We act on a setting the peer has not acknowledged, or accept ENABLE_PUSH=1 because 1 is in the parameter's range |
| H6 | Stream states for a client: every frame in every state of RFC 9113 5.1 gives the action of the rows of that section (a table-driven test, one case per row) | The rows | DATA on an idle stream is accepted |
| H7 | Stream identifiers: odd, increasing; a frame on an even stream we did not reserve is a connection error; near 2^31-1 the connection takes no new stream (RFC9113:5.1.1 rows) | Scripted | Identifiers wrap |
| H8 | Flow control, sending: nothing beyond the stream window or the connection window; a window of zero stalls the stream and an update resumes it; the vector of RFC9113:6.9.2:9 (60 KB sent, initial size set to 16 KB: window -44 KB; 44 KB of credit leaves it blocked, one more octet unblocks); a window above 2^31-1 is the error of the row | A scripted peer that counts DATA octets against the windows it granted | A negative window is clamped to zero and the stream sends early |
| H9 | Flow control, receiving: the peer exceeding the stream or connection window is FLOW_CONTROL_ERROR; WINDOW_UPDATE is sent when half the window was consumed by the reader, not on receipt; DATA on a stream we reset still counts against the connection window; padding counts | Scripted peer; the reader paced by the test | A stalled reader's stream keeps getting credit and memory grows |
| H10 | Field blocks: HEADERS without END_HEADERS must be followed by CONTINUATION on the same stream and nothing else (RFC 9113 6.10 rows); a block decodes only when complete | Scripted, including an interleaved PING | Interleaving is accepted and the HPACK state is corrupted |
| H11 | Malformed responses are stream errors of type PROTOCOL_ERROR and the connection goes on: an upper-case field name, a pseudo-header after a regular field, an unknown or repeated pseudo-header, a missing `:status`, connection-specific fields (`connection`, `transfer-encoding`, `keep-alive`, `upgrade`), `content-length` that disagrees with the DATA octets (RFC 9113 8.1.1, 8.2, 8.3 rows) | One scripted response per row, with a second healthy stream on the same connection that must complete | A response with two `:status` fields is delivered |
| H12 | Requests: `:method`, `:scheme`, `:authority`, `:path` first and once; no `host` and no connection-specific field; `cookie` values may be split; the body ends with END_STREAM on the last DATA or on an empty DATA | Decoded by h2 (axum) and inspected raw | A `transfer-encoding` field goes out and a strict server resets the stream |
| H13 | RST_STREAM: on one stream it fails that request with the class of its code and leaves the others running; frames for a stream we reset are ignored within the allowance of section 7.8 | Scripted with three streams | A reset poisons the connection |
| H14 | GOAWAY: streams above the last stream id fail as "not processed", streams at or below it run to completion, no new stream is opened, a second GOAWAY may lower the id; our own GOAWAY carries last stream id 0 | Scripted with five streams around the id | A stream the server will still answer is retried, and a non-idempotent request runs twice |
| H15 | PUSH_PROMISE is a connection error (we send ENABLE_PUSH=0); PRIORITY is length-checked and ignored; unknown frame types are discarded (RFC9113:5.5:3), also on stream 0 and on closed streams, but not inside a field block, and count against the allowance of 7.8 (I12) | Scripted | |
| H16 | 1xx responses in HTTP/2 (HEADERS without END_STREAM, then the final HEADERS) and trailers (HEADERS with END_STREAM after DATA, dropped) | Scripted and against h2 | Trailers are taken for a second response |
| H17 | A differential arm for the state machine: every server script of H2 and H4 to H16, and every script in the corpus of the fuzz target `h2_conn`, is played to `h2::client` over `tokio::io::duplex` and to our `h2::conn`. Compared: per stream "response delivered, stream error or nothing", the error code we would put on the wire, and whether the connection ended and with which code | The `h2` crate (a dev-dependency under D4). A difference is fixed or entered in an allow-list file with the row that justifies it; where a limit of 7.8 differs from h2's on purpose the entry names both values | The expected table of H6 and the flow-control model of `h2_conn` are ours; without this arm no foreign implementation checks the state machine unless group L runs |

### I. HTTP/2 limits and floods

Each limit is a value in section 7.8, a row of RFC 9113 10.5 and one test here; each test also asserts, with the measuring allocator of this section's rules, that the peak of live bytes stayed within the stated bound while the peer misbehaved.

| ID | Attack | Proves | Fails if |
|---|---|---|---|
| I1 | Header list above the limit, in one HEADERS and spread over CONTINUATION frames | The stream fails with an error naming the limit; the block is still run through the decoder so the next block decodes (RFC9113:10.5.1:4, 10.5.1:5); above the hard cap on compressed octets the connection ends | The client buffers the block without bound |
| I2 | CONTINUATION flood: frames without END_HEADERS for ever, full and empty | The connection ends with ENHANCE_YOUR_CALM at the frame-count or size limit | Memory or CPU grows with the peer's patience |
| I3 | Reset flood: the server resets every stream at once | The engine's retry budget bounds the requests sent (attempts times requests, with backoff); the count of RST_STREAM frames we send in answer to the server's errors is capped and beyond it the connection ends | The client and server exchange resets in a loop |
| I4 | SETTINGS flood and PING flood while the server does not read | Acknowledgements owed are bounded; at the limit the connection ends with ENHANCE_YOUR_CALM; the write queue never exceeds its bound | A queue of acknowledgements grows without bound |
| I5 | Frames that do no work, in bulk and without requests completing in between: empty DATA without END_STREAM, DATA frames of 1 octet to a reader that has stopped, zero-length HEADERS fragments, PRIORITY, frames on closed streams | Above the allowance the connection ends. The legitimate uses pass on one connection: 10,000 responses ending in an empty DATA with END_STREAM (RFC9113:10.5:11); **10,000 uploads, each followed by a late WINDOW_UPDATE and a late RST_STREAM(NO_ERROR) on the closed stream** (RFC 9113 5.1, `specs/text/RFC9113.txt:855-858`); 10,000 responses of 100 DATA frames of 100 octets each, read promptly | Legitimate servers are cut off after 1,024 requests (the first draft's lifetime count would do that), or a frame storm costs CPU for ever |
| I6 | WINDOW_UPDATE of one octet at a time | The upload completes, with one DATA frame pending per stream at most (RFC9113:10.5:5) | Frames are queued per update |
| I7 | HPACK bomb (G9) and a table-size update flood | Bounded by the header list limit and the table size we advertised | |
| I8 | A window of 2^31-1 from a server that then stops reading TCP | We hold at most one write buffer; the idle timeout ends the request (RFC9113:10.5:9) | Flow-control credit makes us buffer the body |
| I9 | More streams than the server's MAX_CONCURRENT_STREAMS; a server that lowers the limit while streams run; no SETTINGS yet (we assume 100) | We never exceed the limit in force (RFC9113:5.1.2:7), counted at a scripted server with limits 1, 3 and 100 and 100 requests | Requests are refused in a loop instead of waiting |
| I10 | A server that never acknowledges our SETTINGS, never answers our PING, or sends nothing after the preface | The request ends by the PING timeout or the idle timeout; the connection is not reused | A half-dead connection stays in the pool and eats requests |
| I11 | Buffers kept alive by small payloads: DATA frames of 1 octet interleaved with PING frames and unknown frames on 16 stalled streams; and one stalled stream among 15 that are read promptly, in 16 KiB frames | The peak of live bytes stays within the bound of 7.7, which counts buffers and not payload octets; the stalled stream's octets arrive intact when it resumes | Each window octet pins a 256 KiB read buffer and the "bound" is exceeded by three orders of magnitude |
| I12 | Unknown frame types in bulk, on stream 0, on open and on closed streams | Discarded; above the allowance of 7.8 the connection ends with ENHANCE_YOUR_CALM; 16 unknown frames per response for 10,000 responses pass (extensions and greasing servers) | An unlimited stream of frames we promised to count (RFC9113:5.5:3 note) |
| I13 | The server announces `SETTINGS_HEADER_TABLE_SIZE` of 2^32-1, of 65,536 and of 0 | Our encoder's table never exceeds min(the server's value, 4,096) (RFC7541:4.2:2); a change is signalled at the start of the next block (RFC7541:4.2:3); with 0 nothing is indexed. Octets inspected, and decoded by h2 (axum) with the same setting | The server makes us hold a table of its choosing for every connection |

### J. HTTP/2 driver, pool and the D10 items (steps 3.4d, 3.4e and 3.6)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| J1 | 100 concurrent requests on a cold pool to a server that allows 100 streams are all served on one connection. With prior knowledge, or where the origin spoke `h2` before, one connection is opened and the 99 wait for the one handshake, each within its own timeouts (J14). Over TLS with the protocol unknown (O3 (b)) each may connect; one connection is kept and carries every request, the others are dropped or closed with `GOAWAY` before a request goes out on them, and a second burst opens none | Accept counter; the connection of each request; streams left open; `GOAWAY` per surplus connection | A request per connection (RFC9113:9.1:5), a surplus connection left open, a request lost or sent twice |
| J2 | With a server limit of 10 and `http2_connections=1`, 100 requests use one connection and at most 10 streams at a time; with `http2_connections=4` they use at most 4 connections and each stays within the server's limit | Counters at a scripted server and at h2 (axum) | The option opens connections without need, or exceeds the stream limit |
| J3 | `tests/client.rs:1100` unchanged: 16 ranged reads multiplex over prior knowledge and report `Version::HTTP_2` | The existing test | |
| J4 | "Not processed" (`REFUSED_STREAM`, a stream above GOAWAY's last id after GOAWAY(NO_ERROR)) is sent again inside the wire, at once, at most twice per request, for any method whose body can be replayed, without backoff, without an error signal to the tuner and without counting in `stats().retries`, as reqwest does today; a third refusal is the error of 7.9. Any other reset or a lost connection is retried by the engine for retry-safe requests only. A one-shot stream body of which an octet was taken is never sent again | Scripted; the request count and arrival times at the server on the paused clock; the tuner's signal count | A POST the server may have processed is sent again, or a routine GOAWAY costs a backoff and lowers the concurrency limit |
| J5 | `HTTP_1_1_REQUIRED` (on RST_STREAM and on GOAWAY): the request is sent again on a new connection that offers only `http/1.1`; later requests to that pool key use HTTP/1.1 for the life of the client; with prior knowledge it is an error naming the code | A rustls server that records the ALPN list of each connection | The client retries over HTTP/2 for ever |
| J6 | PING probe: a connection idle longer than the threshold gets a PING with its next request; no acknowledgement within the timeout fails its streams as "connection lost" and discards it; an acknowledgement changes nothing; a PING from the server is answered before the next DATA frame (RFC9113:6.7:7, 6.7:8) | Paused clock, scripted peer that swallows frames | A dead connection costs each request on it the kernel's detection time (30 s with `TCP_USER_TIMEOUT` on Linux, about 60 s by keepalive elsewhere, 2.3) instead of 10 s. The first draft said 120 s; that held only because it had dropped those socket options |
| J7 | The idle timeout closes an HTTP/2 connection with no streams after `pool_idle_timeout`, with GOAWAY first (RFC9113:9.1:6); a connection with streams is never closed for idleness | Paused clock | |
| J8 | Backpressure end to end: a reader that stops makes the server stop after one stream window; other streams on the connection continue until the connection window is used; the numbers match section 7.7 | A scripted server that sends as fast as flow control allows and counts | Memory grows with the response size, or one slow reader stalls the connection at once |
| J9 | Cancelling a request sends RST_STREAM(CANCEL), frees the stream slot at once, and the other streams complete | Scripted and h2 | The slot is held until the server finishes a 5 GiB response nobody reads |
| J10 | Zero-copy: DATA payloads reach the caller as slices of the read buffer, and a request body of `Bytes` is written without being copied into a frame buffer | An allocation count and pointer identity of the payload slices | A copy per chunk in either direction |
| J11 | (step 3.6) CONNECT over HTTP/2 to a proxy that negotiated `h2`: `:method CONNECT` and `:authority` only; the tunnel is one stream; TLS to the origin runs inside it; two origins share the proxy connection; a reset of the tunnel is a connection-reset error for its user only (RFC9113:8.5:2 to 8.5:12) | A scripted HTTP/2 proxy; nghttpx or Envoy in the real-server group | `:scheme` or `:path` is sent and the proxy refuses the tunnel |
| J12 | The HTTP version is reported per response and per host as today (`Response::version()`, `HostHandle::note_http_version`) | Existing assertions | Statistics say HTTP/1.1 for HTTP/2 traffic |
| J13 | A10 under the new client: HTTP/2 to the origin inside an HTTP/1.1 `CONNECT` tunnel; 100 requests share one tunnel and one connection; the pool key is the origin with its proxy route. A cold burst may ask for a tunnel per request (O3 (b)), of which one is kept and used; the others are closed | The proxy's `CONNECT` count and lines, the tunnel of each request, streams left open | Requests spread over tunnels, a tunnel left open, or the tunnel is pooled under the proxy's key and reused for another origin |
| J14 | Waiting has a rule (7.10): a request that waits for another request's handshake, or for a stream slot (`MAX_CONCURRENT_STREAMS` below the AIMD limit, lowered while streams run, or 0), fails as `Timeout` after `read_timeout` of waiting, as today; it holds its permit while it waits, as today; when a slot frees, the longest waiter gets it | Paused clock; a scripted server with limits 0 and 1 that never answers | 99 requests hang for ever behind a handshake that never completes, or behind `MAX_CONCURRENT_STREAMS=0` |

### K. Differential against reqwest, while it is in the tree

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| K1 | Request transcripts: for the cases of A4 the new client writes the same request line, the same header names and values (order compared with an allow-list), the same body octets and framing | The committed transcripts and a live run of reqwest in the same test binary | A header reqwest adds (`accept: */*`) is missing and a server answers differently |
| K2 | Response interpretation: scripted responses from a generator of the HTTP/1.1 grammar and from valid responses with small mutations (not random octets) go to both clients; status, header map, body octets, error kind, retry flag and "connection reused" are compared. The HTTP/2 counterpart is H17 | reqwest. Every disagreement is fixed, or entered in an allow-list file. **An entry where we accept less than today is not the plan's to make:** it is a line of decision O16 or a `deviation` row with its evidence, and the file names which | An interpretation differs silently, or the allow-list becomes the way behaviour gets narrower without the owner (D6) |
| K3 | The complete existing suites of the five crates run under both clients in CI until step 3.5b. The choice is read from `FSFAST_HTTP_CLIENT` once, when `HttpClient` is built, into the environment snapshot of 7.3; not in `HttpConfig::default()` and not as a field of `HttpConfig`, so the tests that write `HttpConfig { .. }` by hand (39 places in the transport's tests) run under either client unedited, and a simulator world passes its own snapshot | 58 + 36 + 65 + 54 + 65 integration tests and the unit tests, unedited; a test that the built client reports which wire it uses, so that a run "under native" cannot silently use reqwest | Any behaviour the suites already pin |
| K4 | The emulator suites (RustFS, fake-gcs-server, Azurite) and the Python differential suites run under both clients | The services of `scripts/test-services.sh` | |

When reqwest leaves the workspace's non-test graph (3.5b), K1 keeps its committed transcripts, and K2 keeps hyper and h2 as the peer where the oracle was the server side. reqwest itself is not kept as a dev-dependency unless the owner wants it (decision O9).

### L. Real servers and services

None of these is available through `scripts/test-services.sh` today. Step 3.0 adds an optional group `web` (like `proxy`: not started by a bare `start`), with containers and `FSFAST_TEST_WEB_*` variables; the tests skip without them. Pulling the images is a download and needs the owner's permission (O17). Because a skipped test proves nothing, exit criterion X14 requires the log of a run in which L1 to L3, L5 and L6 were not skipped.

| ID | Against | Proves |
|---|---|---|
| L1 | nginx (its own HTTP/1.1 and HTTP/2), TLS with the test CA | Ranged reads, large downloads and uploads (WebDAV PUT), keep-alive limits (`keepalive_requests` forces GOAWAY and `Connection: close` in the middle of a run), `http2_max_concurrent_streams` set to 8, HEAD, 304, chunked responses, redirects |
| L2 | Caddy (Go's HTTP/2) | The same list; Go sends GOAWAY and uses flow control differently from nginx |
| L3 | nghttpd (nghttp2) | The same list; small windows by option, to exercise H8 and H9 against a third implementation |
| L4 | hyper and h2 through axum (already a dev-dependency) | The implementation we replace as a peer: every test of J runs against it as well as against the scripted peer. It needs no service and always runs, and it is not a server our users meet |
| L5 | squid (HTTP proxy, CONNECT, Basic authentication) and nghttpx or Envoy (HTTPS proxy speaking HTTP/2) | E8, E9, J11 against proxies that are not ours |
| L6 | curl as a second client against the same servers, in the transcript tests | That a difference between us and the transcript is ours and not the server's |
| L7 | RustFS over h2c with prior knowledge; fake-gcs-server and Azurite behind the TLS front of step 3.1 | The backend suites over HTTP/2 against the emulators, which does not exist today |
| L8 | The real services: S3, GCS, Azure Blob | The conformance suite of each backend and the benchmark of section 9, once, before the default changes. The owner provides credentials from 2026-12-23 (O8); `docs/dev/real-cloud-tests.md` says how the suites take them. Nothing before step 3.4g depends on these runs (section 8) |
| L9 | `live_https.rs` unchanged, through the environment's real proxy | The path every developer machine here uses (CLAUDE.md: outbound HTTPS goes through `HTTPS_PROXY`) |

**h2spec** tests servers: it connects to a server and sends it frames. It cannot test a client **(not verified by running it; it is not installed)**. No client conformance tool was found in the tree or on the host. The equivalent here is groups H and I (one case per row of RFC 9113, from scripted peers) together with the differential arm H17 and three independent server implementations (L1 to L3). The reviewer knew none either.

### M. Fuzz targets

In `fuzz/targets` with the oracles "no panic" and "bounded allocation" that every target has (`docs/dst/fuzzing.md`), a seed corpus from the test vectors, a replay test in the ordinary gate, and a new group `http-wire` in `.github/workflows/fuzz.yml`. Each target exists before the parser it tests is reachable from `HttpClient`. `fuzz/targets` is one crate that already depends on the transport and the backends (`fuzz/targets/Cargo.toml:14-26`), so the targets gain nothing from the cores being a crate of their own.

| Target | Code under test | Input | Oracles beyond the two |
|---|---|---|---|
| `h1_response` | status line, field lines, body framing decision | Octets 0 and 1 seed the chunking; the rest is a server's stream | Same result for every chunking; never more buffered than the head limit; a response that parses re-serialises to an equivalent head; **differential** with `httparse` on the head (allow-list: where we are stricter) |
| `h1_body` | chunked decoder, length-delimited and close-delimited readers | Mode, chunking seed, octets | Same result for every chunking; **differential** with the reference decoder of C8; output never exceeds input; an error is final |
| `http_fields` | `HeaderName`, `HeaderValue`, the list parsers of `Content-Length`, `Transfer-Encoding`, `Connection`, the request-head encoder | Field lines | **Differential** with the `http` crate on acceptance; whatever the encoder writes parses back to the same fields and contains CR LF only as line ends |
| `hpack_decode` | decoder with table sizes from octet 0 | A sequence of blocks | Table size never above the advertised size; output never above the header list limit; **differential** with a second decoder written for the test, table-driven and with a bit-by-bit Huffman reader, that shares no code with ours (independent in code, not in authorship: weaker than a foreign decoder, which no crate in the tree offers. h2's `fuzz_bridge` exists only under `cfg(fuzzing)`, its `fuzz_hpack` discards the result and `hpack` is private: `h2-0.4.20/src/fuzz_bridge.rs`). The foreign oracles are G7, G10 and, with permission, G11 |
| `hpack_roundtrip` | encoder and decoder, structure-aware | `Unstructured` builds field lists and encoder choices | `decode(encode(v)) == v` across many blocks with evictions; sensitive fields never in the table |
| `h2_frames` | frame decoder | Chunking seed, octets | Same events for every chunking; a frame that decodes re-encodes to the same octets apart from padding and reserved bits; never buffers more than one frame of the advertised size |
| `h2_conn` | the connection state machine with the fuzzer as the server, as `ssh_transport` does for SSH: the input is a script of server frames (valid, mutated, out of order) and client operations (open, send body, read, cancel, the clock) | Script | A model of flow control kept by the target: we never send beyond the windows the script granted; never more streams than the limit in force; after a connection error nothing is written but GOAWAY; every limit of section 7.8 holds, and the peak of live bytes stays within the bound of 7.7; the corpus is replayed against `h2::client` by H17; the result does not depend on chunking |
| `no_proxy` | the NO_PROXY matcher and the proxy URL parser | Line 1 the list, line 2 the host | **Differential** with hyper-util's matcher while it is a dev-dependency, with the one documented difference |

### N. Simulation (`fsfast-sim`)

| ID | Proves | Oracle | Fails if |
|---|---|---|---|
| N1 | Determinism: a world that runs `HttpClient` over `SimNet` (through the adapter of 7.13) against a hyper server (HTTP/1.1 and HTTP/2), with redirects and a proxy, gives the same trace hash twice and under the position-independence check | The checks of `fsfast_sim::check`, as `tests/spike_wire.rs` uses them | The client reads a clock, spawns a task or draws a number outside the seams |
| N2 | Under `FaultStream` plans (short reads and writes, stalls, reset or EOF at byte N, black hole) for the swarm seed budget: every request ends in success with the right octets or in an error of the documented kind; no request hangs past its timeouts in virtual time; no connection in an unknown state is reused; permits and tickets all return | A model: the server records what it served, the world compares bodies by hash | A reset at one particular octet of a chunk header leaves the pool poisoned |
| N3 | The pool's timers fire in virtual time (idle expiry, PING timeout, address fallback) | A canary test, as `DST_PLAN.md` section 5 asks | A timer on the std clock |
| N4 | Poll perturbation of the connection tasks: with the spawn hook reordering polls, the invariants of N2 hold | The spawn seam | An ordering bug between the HTTP/2 reader and a cancelled stream |

### O. The existing suites, unchanged

Parent section 8, item 3: a replacement that needs an existing test edited, other than imports, stops and is reported. Known in advance: tests that name `reqwest` types or construct `http::HeaderMap` directly (to be listed by step 3.2; none was found in the backends' test imports by a search for `reqwest`), and the comment-level references to hyper in `faults.rs`.

### Tests that would pass on a wrong implementation, and what is done instead

- A round trip through our own encoder and decoder: every codec has octets from the RFC and a foreign peer (G2, G3, G7, H1, C8).
- A concurrency or stream limit that the test never reaches: I9 and J2 count at the server and assert that the limit was reached and never exceeded.
- A flood test that only checks "an error came back": I1 to I13 also bound the peak of live bytes, measured, and I5 and I12 include the legitimate traffic that must survive.
- A timeout test with a real sleep and a margin: paused clock only; the eleven real-time tests of `faults.rs` have twins (F7).
- A differential test on random octets, which compares two rejections: K2 and the fuzz corpora start from valid messages.
- A "connections opened" count taken at the client: counted at the server's accept.
- A state-machine test whose expected table we wrote: H17 plays the same scripts to `h2::client`.
- A pool test over plain TCP that a TLS-blind implementation passes: E13.
- A test that exists and is skipped: X14 asks for the run log of group L.
- A suite "under the native client" that runs reqwest because the variable was not read: K3 asserts the wire in use.

## 5. Ledger rows

Existing rows that must not change (measured by the existing tests, which run under both clients): `http.read_range.small.requests` 1, `http.open_read.known.requests` 0, `http.read_range.full.wire_bytes_per_1000` 1000, `s3.read_range.small.requests` 1, `s3.open_read.known.requests` 0, `gcs.read_range.small.requests` 1, `gcs.open_read.known.requests` 0, `gcs.read_range.5mib_in_1mib_parts.requests` 6, `azure.read_range.small.requests` 1, `azure.rm_files.1000.requests` 4, `azure.open_read.known.requests` 0, `azure.read_range.5mib_in_1mib_parts.requests` 6, and `engine.read_parallel_into.native_8x1mib.allocations` 27.

New rows. Values are recorded by the first measurement of our client and held from then on; where reqwest can be measured the same way, its value is written next to ours in `docs/BENCHMARKS.md`, and a value of ours above reqwest's needs the owner's decision before the row is written.

| Key | Measured how | Expected |
|---|---|---|
| `http1.request.small.allocs` | One GET with a 1 KiB response through our client over an in-memory stream with a scripted response, current-thread runtime, connection already pooled; `CountingAllocator`, alone in its test binary (parent section 8) | recorded |
| `http2.request.small.allocs` | The same over HTTP/2 on an established connection | recorded |
| `http.connections.sequential_100.connects` | 100 sequential requests, accept count | 1 |
| `http1.concurrent_100.connects` | 100 concurrent HTTP/1.1 requests on a cold pool with the limiter pinned (`initial_connections_per_host` = `max_connections_per_host` = 64, tuner off; the default starts at 16 and ramps, `src/config.rs:51, 240-242`), against a server that holds every response until it has accepted 64 connections and then answers all; accept count | 64 exactly: the server's hold makes reuse before the 64th connection impossible, the limit makes a 65th impossible |
| `http2.concurrent_100.connects` | 100 concurrent requests to a server that allows 100 streams | 1 |
| `http2.concurrent_100.limit_10.connects` | The same with a server limit of 10 and the default `http2_connections` | 1 |
| `http2.download.64mib.window_updates` | WINDOW_UPDATE frames sent for one 64 MiB response read without pause, counted by the scripted peer, with the windows of 7.7 | Size / (stream window / 2) for the stream plus size / (connection window / 2) for the connection: 8 + 2 = 10 with 16 MiB and 64 MiB (32 + 2 with a 4 MiB stream window). The stream's last update may be unnecessary once END_STREAM arrived, so the first measurement decides between 9 and 10; recorded |
| `http1.read_range.8mib.wire_bytes_per_1000` | Octets read from the socket per 1000 octets delivered for an 8 MiB ranged read over HTTP/1.1 | recorded (head overhead only) |
| `http2.read_range.8mib.wire_bytes_per_1000` | The same over HTTP/2 with 16 KiB frames (9 octets per frame) | recorded; about 1001 (an estimate) |
| `http1.upload.8mib.body_copies` | Octets copied by the client per octet of an 8 MiB `Bytes` body (an instrumented in-memory stream compares pointers) | 0 |
| `http.retry.stale_connection.requests` | Requests on the wire for one GET that meets a connection closed while idle and noticed at checkout | 1 |
| `http.resend.unstarted.requests` | Request heads the server sees for one POST that meets a reused connection closed after the checkout probe (F12) | 1: the head never reached the closed connection's peer; recorded |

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
| Put everything into `fsfast-http-transport` | No new crate | The I/O-free cores could then not be checked for Windows by the local gate (`windows_crates` in `scripts/gate.sh` takes crates that compile no C), and "no I/O, no clock" would be a convention instead of a manifest without tokio. The precedent is `fsfast-ssh` beside `fsfast-sftp` and `fsfast-smb-proto` beside `fsfast-smb`. (The first draft also said the fuzz targets would be spared tokio and rustls; they are not, `fuzz/targets` already depends on the transport) |
| Keep the `http` crate's value types (`Method`, `StatusCode`, `Version`, `HeaderName`, `HeaderValue`, `HeaderMap`) as a direct dependency | No step 3.2, no group B, no fuzz target `http_fields`, no conversion at the `wire/legacy` boundary; an estimated 1,500 to 2,500 lines of source and their tests less (section 13). `http` 1.5.0 needs `bytes` and `itoa`, and stays in the lockfile in any case as the dev-dependency of hyper, h2 and axum | Parent E3 names `http` among the crates that must not be reachable from a non-test crate, so it needs E3 changed: the owner's call, decision O13. It also keeps `http`'s validation rules as the ones our encoders rely on, outside our tests |
| A blocking or `io_uring` client | | Another I/O model than every other backend |

## 7. Design

### 7.1 Crates

**`fsfast-http-proto`** (new; on the workspace lints; no `unsafe`; normal dependency: `bytes`; dev-dependencies for the differential tests: `http`, `httparse`, `h2`, `tokio`). No I/O, no clock, no tokio. Added to `windows_crates` in `scripts/gate.sh` (it compiles no C).

| Module | What |
|---|---|
| `types` | `Method`, `StatusCode`, `Version` |
| `header` | `HeaderName`, `HeaderValue`, `HeaderMap`, the name constants in use |
| `validate` | The checks of B1, B2, C2, shared by both encoders |
| `h1` | Request head encoder; response head parser; body decoder (length, chunked, close); chunked encoder. Push-style: `feed(&mut BytesMut) -> Event`, as `fsfast-ssh`'s transport |
| `hpack` | Static table, Huffman, dynamic table, decoder, encoder |
| `h2::frame` | Frame header and the ten frame types |
| `h2::conn` | The client connection state machine: preface, settings, streams, both directions of flow control, field block assembly, the limits and counters of 7.8, among them the cap on our own encoder's table. Input: octets from the peer and commands (open stream, body data, consume n octets, cancel, tick with the current time). Output: octets to write and events (response head, data, stream end, stream error with its retry class, connection error) |

**`fsfast-http-transport`** keeps its public API and gains an internal module `wire`:

| Module | What |
|---|---|
| `wire/mod.rs` | The seam between policy and stack: `send(WireRequest) -> Result<WireResponse>`, where the response is status, version, headers and a source of `Bytes` chunks. Everything in `client.rs` above it (permits, tuner, statistics, retries, status mapping) is unchanged |
| `wire/legacy.rs` | Today's reqwest code, moved; deleted in 3.5b |
| `wire/native/connect.rs` | Resolver trait, dialer trait, address fallback, socket options, TLS, ALPN, proxy tunnels, the environment snapshot |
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
| `HttpConfig` | Two fields more (section 12, O4 and O5). No field for the choice of client: that is the environment variable of section 8, read when the client is built | Code that builds `HttpConfig` without `..Default::default()`. The backends use the spread form (`fsfast-s3/src/options.rs:182-195`, `fsfast-gcs/src/options.rs:167-179`); IMDS, STS and GCS metadata are checked by step 3.3a |

The Python layer names no transport type (no reference in `crates/fsfast-py/src`), so nothing breaks there. Storage options: none for the choice of client (a storage option that disappears in 3.5b would turn into an "unknown option" error for whoever set it); `http2_connections` and the PING option as O4 and O5 say. The changelog states the Rust API changes (CLAUDE.md asks for backwards compatibility of core only; the transport's API is not core's).

### 7.3 Connector

- **Resolve.** Our `Resolve` trait; the default calls `tokio::net::lookup_host` (getaddrinfo on the blocking pool), as today. IP literals skip it. No cache, as today.
- **Dial.** A `Dial` trait, `dial(SocketAddr) -> BoxFuture<io::Result<Box<dyn Stream>>>`, held by the client as a value. Production dials TCP and sets, through `socket2` (kept under D1; a new normal line of the transport in `forgecheck.deps`, today only a dev-dependency of `fsfast-ftp`), with no `unsafe`: `TCP_NODELAY`; keepalive after 15 s, every 15 s, 3 probes; `TCP_USER_TIMEOUT` 30 s on Linux and Android. These are today's values (2.3, test E10). One boxed call per connection, none per request. The simulator's side is in 7.13.
- **Address fallback.** The resolver's order is kept and families are interleaved; attempt n+1 starts 300 ms after attempt n, as today, or when it fails; the first success cancels the rest; `connect_timeout` bounds the whole (RFC 8305 section 5 rows; the 21 planned deviations stand).
- **TLS.** One `rustls::ClientConfig` per client: aws-lc-rs provider, `rustls-platform-verifier` plus the roots of `ca_bundle`, or a verifier that accepts everything when `tls_verify=false` (with today's warning). ALPN `["h2", "http/1.1"]`; `["http/1.1"]` when `http2=false` or the pool key is marked HTTP/1.1-only (J5); `["h2"]` alone with prior knowledge on an `https` URL, as today. The variants are clones of the one configuration and share its session store, so resumption works across them (E13). The platform verifier reads `SSL_CERT_FILE` and `SSL_CERT_DIR` from the process environment on the systems of 2.3 when it is built: the one read of the environment that stays outside the snapshot, because it is inside a kept crate. A simulator world gives explicit roots and never builds the platform verifier (N1 checks that no world reads the environment). `tokio-rustls` over the dialed stream, so TLS also runs over `SimNet`. `close_notify` is sent on every orderly close (RFC9112:9.8:7).
- **Proxy.** The environment is read once into a snapshot value when the client is built (a seam, like `AutotuneEnv`); the matcher is ours (E7); the snapshot also holds `REQUEST_METHOD` and `FSFAST_HTTP_CLIENT`. An `http` target goes to the proxy in absolute-form; an `https` target through `CONNECT`, over HTTP/1.1 (and from step 3.6 over an HTTP/2 stream when the proxy connection negotiated `h2` and O6 allows it). `Proxy-Authorization` only to the proxy. A tunnel is a `Stream` like any other, so TLS and either protocol run inside it.

### 7.4 Pool

- **Key:** scheme, host, port, and the proxy route (direct, forward proxy, tunnel through proxy with its credentials' identity). The TLS configuration is per client and the pool is per client, so it is not in the key.
- **HTTP/1.1:** a LIFO list of idle connections per key, at most `pool_max_idle_per_host`, each with the time it became idle. Checkout pops, drops entries older than `pool_idle_timeout`, and tests the connection with one non-blocking read **through the TLS layer** (F5, D2, E13): end of file, a `close_notify` or application data discards it; TLS records without application data (session tickets, KeyUpdate) are processed by rustls and the connection stays. A request with a permit never waits for a connection: it opens one. Connections in use are therefore bounded by the AIMD limit, as today (plus streams handed out by `into_stream`, as today). A task per pool closes expired idle connections so that sockets do not outlive the timeout; it is spawned through `fsfast_core::task::spawn` and ends with the pool.
- **Resend of an unstarted request (as hyper-util today, 2.3):** if a reused connection fails before it took any octet of the request, head included (corrected by step 3.3d: this said "of the caller's body", which F4 and F12 rule out, since a server may act on a head alone), and the failure is a closed or reset connection, the request is sent again at once on another connection, whatever the method. The body is still whole: the wire takes a one-shot stream out of its slot only when it writes the first body octet, not when the request is handed over (today `attempt()` takes it before the wire is called, `src/request.rs:216-223`; that moves below the seam). The loop ends with the first fresh connection, whose failure is reported. It uses no engine attempt, no backoff and no counter (F12, ledger row `http.resend.unstarted.requests`).
- **HTTP/2:** up to `http2_connections` connections per key (default 1). A request takes the connection with the fewest streams that has a free slot; if none has a slot it opens another when the cap allows, else it waits for a slot. A connection that received GOAWAY, failed, or is near the end of its identifiers takes no new stream and is replaced on demand (RFC9113:9.1:3).
- **Protocol unknown** (an `https` key with `http2=true` and no connection yet; decision O3 (b)): every request connects, as many as the limiter lets through, and none waits for another's handshake. As soon as one handshake selects `h2` and its connection is kept, the requests still connecting drop their attempt, which closes it, and share that connection. A handshake that has finished is not thrown away: of those that select `h2`, at most `http2_connections` are kept, and a surplus one is sent `GOAWAY` and closed with no request on it. A handshake that selects `http/1.1` changes nothing for the others. A request whose own attempt fails uses an `h2` connection if there is one by then, and fails otherwise. The key remembers what the last handshake chose, a hint for how many connections to open and never for which protocol to speak (RFC9113:3.3:4): after `h2` (and with prior knowledge) the next cold burst opens one connection and the others wait for it (J1); after `http/1.1` it opens in parallel. **Cost:** the first burst to an HTTP/2 HTTPS origin makes up to one handshake per request of the first window (16 with the default limiter), as reqwest does (2.3); ledger row `http2.tls.cold_burst_64.connects`. A server that refuses connections beyond a number fails those requests, which the engine retries, where (a) would have failed none.

### 7.5 HTTP/1.1 driver

No task per connection. The request future owns the connection it checked out: it writes head and body and reads the response at the same time (one `select`), so an early response stops the upload (F8). The `Response` keeps the connection until the body is read to its end, then returns it; dropped earlier, the connection is closed unless the rest of the message is already in the read buffer (F2).

Reading: the head is parsed out of one `BytesMut`; body octets are split off it as `Bytes` without copying. `Response::range_into(dst)` copies each chunk into the caller's memory, as today; reading from the socket straight into `dst` is deferred to after 3.5 (1.1).

Writing: head and the first body slice go out in one vectored write; `Bytes` and chunk lists are written from the caller's buffers; a file is read in 1 MiB pieces as today; a stream of unknown length is chunk-encoded with the chunk header and the data in one vectored write.

### 7.6 HTTP/2 driver

One task per connection owns the socket and the `h2::conn` state machine. Requests talk to it through a bounded command channel and one shared slot per stream (received chunks, wakers). The task's loop: read what the socket has into the read buffer, feed the state machine, deliver events; write control frames first, then DATA, round-robin over the streams that have window and data.

- **Receiving:** a DATA payload of at least 4 KiB is a slice of the read buffer handed to the stream's queue; a smaller one is copied into the queue's tail buffer, so that a small frame cannot keep a 256 KiB buffer alive. The queue is bounded by the stream window because credit is returned only when the reader takes the octets (H9, J8). What the slices keep alive is bounded separately (7.7, I11).
- **Sending:** at most one DATA frame per stream is prepared, when the socket is writable and both windows allow; frame header and payload slice in one vectored write (J10, I6, I8).
- **Control queue:** PING and SETTINGS acknowledgements, RST_STREAM and WINDOW_UPDATE, bounded (7.8); when it is full the task stops reading the socket until it drains.
- **Cancellation:** dropping the request or the response sends a cancel command; the task writes RST_STREAM(CANCEL) and frees the slot (J9).

### 7.7 Flow control and the memory bound

Today hyper estimates the window from PING round trips. With `http2_adaptive_window(true)` both the stream and the connection window start at the protocol's 65,535 octets (`hyper-1.13.0/src/client/conn/http2.rs:382-390`) and grow to at most 16 MiB (`proto/h2/ping.rs:364`). This plan starts with fixed windows, because they give a bound that can be stated and tested, and moves to an estimate only if the measurement named below requires it.

**What a window allows.** With WINDOW_UPDATE sent when half of the window W has been consumed, a sender at rate r is never stalled only while r x RTT + W/2 <= W, so r <= W / (2 x RTT):

| Stream window | Rate without stalls at 20 ms | at 80 ms |
|---|---|---|
| 4 MiB | 100 MiB/s | 25 MiB/s |
| 16 MiB | 400 MiB/s | 100 MiB/s |

1 Gbit/s is about 119 MiB/s and 100 Mbit/s about 12 MiB/s. (The first draft said 4 MiB carries 50 MiB/s at 80 ms; that ignored the half window that is not yet returned.) So on `rtt80-1g` one stream with a 4 MiB window gets about a fifth of the link, while hyper at its 16 MiB ceiling gets about 100 MiB/s if h2 returns credit at half a window too (**not verified**). On `rtt80-100m` no window of 1 MiB or more binds, which is why that profile cannot show the difference. For 16 parallel streams the connection window binds: 64 MiB allows 400 MiB/s at 80 ms, above the link.

| Quantity | Starting value (decision O2 is open) | Why |
|---|---|---|
| `SETTINGS_INITIAL_WINDOW_SIZE` (per stream) | 16 MiB | hyper's ceiling, so in steady state one stream cannot be slower than today because of the window; and it applies from the first octet, where hyper ramps up from 65,535 |
| Connection receive window | 64 MiB, set by a WINDOW_UPDATE after the preface | Four full streams; 16 streams of the default 8 MiB ranged request read promptly never fill it |
| WINDOW_UPDATE | when half of a window has been consumed by the reader | As `fsfast-ssh`'s channel does; one update per 8 MiB per stream |
| `SETTINGS_MAX_FRAME_SIZE` | 16,384 (the default, and hyper's value today) | 9 octets per 16 KiB is 0.05 % |
| `SETTINGS_HEADER_TABLE_SIZE` | 4,096 (the default) | |
| `SETTINGS_ENABLE_PUSH` | 0 | |

**Expected on `rtt80-1g`, one large stream (an estimate from the arithmetic above, not a measurement):** with 16 MiB, on par with reqwest in steady state, both near 100 MiB/s, and ahead while hyper's estimate still grows; with 4 MiB, about a quarter of reqwest's rate. That cell is in 9.2 for this reason.

**Bound.** Flow control bounds the unread payload octets of a connection at min(64 MiB, open streams x 16 MiB). It does not bound memory by itself: a `Bytes` slice keeps its whole 256 KiB read buffer alive, and a server can put one small DATA payload between frames that are not flow-controlled, or one stalled stream's frames between those of streams that are read. Two rules make it a bound:

1. A DATA payload under 4 KiB is copied into the stream's queue (7.6); only larger payloads are slices.
2. The driver counts the read buffers that still have a slice in some stream's queue (its own bookkeeping: a count per buffer, raised when a slice is queued and lowered when the reader takes it). Above 512 such buffers (128 MiB, twice the connection window) it copies the queued slices of the stream with the oldest unread octets into buffers of their exact size, until the count is below the limit.

The memory a connection holds for unread responses is then at most 128 MiB, plus one read buffer (256 KiB), the two HPACK tables (4 KiB each at most, 7.8) and one field block in progress (7.8). A chunk already handed to the caller keeps its read buffer alive for as long as the caller keeps the chunk; that is the caller's memory, as it is with hyper's chunks today. The copies of rule 2 are paid only when a reader lags behind others on the same connection; a connection whose streams are read promptly copies nothing. The 4 KiB and the 512 are **estimates** to be fixed by step 3.4d with test I11 and the allocation rows. The bound is fixed, not charged to the engine's memory budget, because the transport has no budget today and reqwest's buffers are not charged either.

**Known weakness:** credit is returned on consumption, so 4 readers that all stop with full 16 MiB windows use the whole connection window and stall the other streams of that connection until one of them reads or is dropped (16 readers with 4 MiB windows). Test J8 pins the numbers. The alternative (return connection credit on receipt, as Go's client does with a 1 GiB connection window, **from memory, not verified**) removes the stall and makes the payload bound open streams x 16 MiB. Decision O2.

The values are constants in one place. Step 3.4d builds with the starting values. The measurement that decides them needs netem and real GCS, which arrive in step 3.4g: stream windows of 4, 8 and 16 MiB, and connection credit on receipt, under `rtt80-1g` and `rtt20-1g`, for one large stream and for 16 parallel ranged reads, against reqwest's adaptive window. A change of the constants there changes the ledger row `http2.download.64mib.window_updates` in the same commit, with the reasons CLAUDE.md asks for.

### 7.8 Limits on what a peer may send

Values equal hyper's and h2's where they have one, so that nothing gets narrower (D6); test A7 records today's behaviour first. Where today's stack has no limit, the limit is ours and must let the legitimate traffic named in the test pass. A count over the life of a connection is used only where today's stack has the same count.

| Quantity | Limit | Beyond it | Source of the value |
|---|---|---|---|
| HTTP/1.1 response head | 417,792 octets | class "malformed or over a limit" of 7.9, connection closed | hyper (`io.rs:23`) |
| HTTP/1.1 field lines per head | 100 | the same | hyper (`role.rs:31`) |
| 1xx responses per request | 1,000 (**decided 2026-12-25** by the owner: O16 line 11 says "as today", and today has no limit) | the same | the most the baseline shows today's client skipping (A5) |
| Chunk-size line | 16 hex digits of size; extensions 16,383 octets per body, counted after the first ";" of each line; SP and HTAB before it 16,384 per line | the same | hyper (`decode.rs:20`) counts extensions so and takes any octet but CR and LF in them; the note of RFC9112:7.1.1:4 is corrected (3.2). The padding limit is ours: hyper skips any amount |
| Trailer section | 16 KiB | the same | hyper (`decode.rs:25`) |
| Error body read for a message | 64 KiB | truncated | `src/error.rs:48`, unchanged |
| HTTP/2 header list, decoded (name + value + 32 per field) | 16,384, advertised as `SETTINGS_MAX_HEADER_LIST_SIZE` (today 16,383 passes and 16,384 does not, A7) | stream error, request fails, connection continues (I1) | hyper (`client.rs:52`), as today. A wider limit is deferred (1.1) |
| HTTP/2 field block, compressed, over HEADERS and CONTINUATION | 262,144 octets and 64 CONTINUATION frames | connection error ENHANCE_YOUR_CALM (I2) | ours, and wider than today: A7 shows that h2 takes six CONTINUATION frames and ends the connection at the seventh |
| HPACK integer | value at most 2^32-1, at most 5 continuation octets | COMPRESSION_ERROR | RFC 7541 5.1 rows |
| HPACK string | at most the remaining header list budget | as the header list | ours |
| **Our encoder's dynamic table** | min(the server's `SETTINGS_HEADER_TABLE_SIZE`, 4,096) | not exceeded; a change is signalled in the next block (I13) | RFC7541:4.2:2, whose note already says so. "The HPACK encoder at that endpoint can set the dynamic table to any size up to the maximum value set by the decoder" (`specs/text/RFC9113.txt:614-615`): up to, so a smaller table is allowed |
| Streams before the server's SETTINGS | 100 | wait (7.10) | hyper (`client.rs:61`), RFC9113:10.5:15 |
| Unwritten PING acknowledgements; unwritten SETTINGS acknowledgements | 32 each | ENHANCE_YOUR_CALM (I4) | ours; a count of what is queued, not of a lifetime |
| Control queue | 64 frames; WINDOW_UPDATE is merged per stream and not queued | the reader waits | ours |
| RST_STREAM we send because of the server's errors | 1,024 per connection, over its life | ENHANCE_YOUR_CALM (I3) | as today: h2's `DEFAULT_LOCAL_RESET_COUNT_MAX` (`h2-0.4.20/src/proto/mod.rs:35`), which hyper passes (`hyper-1.13.0/src/proto/h2/client.rs:98`) and h2 never decrements (`proto/streams/counts.rs:169-179`). (The first draft had 50 and cited `DEFAULT_RESET_STREAM_MAX`, `proto/mod.rs:43`; that constant is how many reset streams h2 remembers) |
| **Frames that do no work:** empty DATA without END_STREAM, zero-length HEADERS or CONTINUATION fragments without END_HEADERS, PRIORITY, **frames of unknown type**, and WINDOW_UPDATE, RST_STREAM or HEADERS on a stream that is closed | An allowance of 1,024 that is used up by one per such frame and **filled again by work**: 16 for every response that ends, 1 for every 16 KiB of DATA payload delivered, never above 1,024. Not a count over the connection's life | ENHANCE_YOUR_CALM (I5, I12) | ours. It ends a connection that receives 1,024 such frames more than its traffic explains, and never one that receives up to 16 per response (the late WINDOW_UPDATE and RST_STREAM that RFC 9113 5.1 calls normal). h2 counts 100 empty DATA frames over the connection's life (`proto/mod.rs:40`), which is narrower |
| DATA on a stream we reset or cancelled | Not counted while its octets fit the stream's window at the moment of the reset (they count against the connection window, H9); beyond that window it is a frame on a closed stream, above | | flow control already bounds it; the first draft counted frames (512 per cancelled stream), which a server sending small frames exceeds |
| **Small DATA frames** (under 256 octets, without END_STREAM) | The sum of (256 - payload) over such frames that are queued unread is at most max(25,600, connection window / 2); given back when the reader takes them | ENHANCE_YOUR_CALM (I5) | as today: h2 (`proto/mod.rs:38-39`, `proto/streams/counts.rs:120-143`, `proto/connection.rs:99-108`). A stream of small frames that is read promptly never reaches it; in our design the payloads are copied (7.6), so the limit is kept for equal behaviour, not for memory |
| Read buffers kept alive by queued slices | 512 per connection | slices are copied (7.7); not an error | ours (I11) |
| Received frame size | 16,384 as advertised | FRAME_SIZE_ERROR | RFC 9113 4.2 rows |
| Stream identifiers | no new stream above 2^31 - 2^20 | the connection is replaced | RFC9113:5.1.1 rows |

### 7.9 Retries, AIMD, tuner, and the one table of error classes

Unchanged above the seam: permits are acquired before the wire is called and held as today (`response.rs` is unchanged above the chunk source); the engine's retry sees the same kinds and flags.

**Resends inside the wire, as today.** Two things are sent again below the seam, at once, without backoff, without an engine attempt, without an error signal to the tuner and without counting in `stats().retries`, because reqwest and hyper-util do exactly that today (2.3): an unstarted request on a reused connection (7.4, F12), in a loop that ends with a fresh connection; and a request refused by `REFUSED_STREAM` or cut off by GOAWAY(NO_ERROR), at most twice (J4). The first draft moved both into the engine's retry, which would have added backoff, used attempts, lowered the concurrency limit, failed under `max_retries=0` and `send_once`, and could not replay a one-shot stream.

**Error classes.** `from_reqwest` (`src/error.rs:220-263`) is the specification; the native wire returns an error with a class and the transport maps it to the same kind, retry flag and leading words. Test F11 has one case per row. "Default" means the engine's default for the kind. Every row is as today; the two changes the first draft made without saying so are the last two rows, and they are not made unless the owner decides (O18).

| # | Failure | Kind, retry flag, leading words | Status |
|---|---|---|---|
| 1 | Our request stream produced another length than declared | `Io`, not retryable, the mismatch message | as today |
| 2 | Timeout: connect, idle (upload, head, body, waiting: 7.10), total, per request | `Timeout`, default, "request timed out" | as today |
| 3 | Any `rustls::Error`: handshake, certificate, **and a TLS failure after the handshake**, also in the middle of a body | `ConnectionFailed`, not retryable, "TLS handshake failed" | as today (`error.rs:229-234`, checked before the body rows; the words are wrong for a failure in mid-body and are kept) |
| 4 | Connect: refused, unreachable, name not resolved, the proxy refused the tunnel | `ConnectionFailed`, default, "connection failed" | as today (a 407 on CONNECT: A2 records where it falls) |
| 5 | Invalid request: a URL or header the encoder refuses (C2), a redirect to a scheme other than http and https, an invalid proxy URL when the client is built | `InvalidInput`, default, "invalid request" (or "invalid proxy URL") | as today |
| 6 | Redirect limit reached | `Protocol`, not retryable, "redirect error" | as today |
| 7 | Failure while the response body is read: reset, end of file before the declared length, broken chunked framing, RST_STREAM or a connection error after the head, the PING timeout of J6 | `ConnectionFailed`, default, "connection lost while reading the response body" | as today |
| 8 | Failure after the request was started and before a response head: reset or end of file; **a response head that cannot be parsed; a limit of 7.8**; an HTTP/2 connection error or GOAWAY with an error code; RST_STREAM other than a refusal; a third refusal after the two resends of J4; `HTTP_1_1_REQUIRED` under prior knowledge | `ConnectionFailed`, default, "connection error" | as today (`error.rs:250-251`: hyper's parse errors arrive there). New causes (the limits hyper does not have) join the class their nearest existing cause has |
| 9 | Anything else | `Io`, default, "HTTP error" | as today; the native wire should never produce it, and a test asserts that no scripted failure of groups C to J does |
| 8a | A malformed response or a limit of 7.8 as `Protocol`, not retryable (the first draft's 7.9; its 7.8 said `Protocol` and its 7.9 also put limits under "connection lost") | | changed: owner decides (O18). Default: row 8 |
| 8b | A refusal (`REFUSED_STREAM`, above GOAWAY's last id) that outlives the resends, retried by the engine for any method and counted | | changed: owner decides (O18). Default: row 8, retry-safe requests only |

`retry_refused_only` (`client.rs:248-275`) sees the same kinds as today, so its behaviour does not change.

### 7.10 Timeouts

`src/idle.rs` is tuned to how hyper takes body chunks (its module comment, lines 3 to 41) and is redesigned, as the parent says. With our own socket, progress is what the socket accepted or delivered:

- **Upload:** each successful socket write marks activity; time spent waiting for the caller's producer does not count, as today. The allowance for octets still in the kernel's send buffer (`TAIL`) stays, because seeing the socket's queue needs `unsafe` (`TCP_INFO`), which D9 does not grant. It stays 6 MiB, as today; a smaller value is deferred (1.1), since the unedited tests of `faults.rs` are tuned to it. The allowance for "untracked" bodies (`UNTRACKED_MIN_RATE`, `request.rs:36-49`) disappears: every body's progress is visible. The known floor of `idle.rs:28-41` (a steady upload below about 1.1 MB per timeout looks idle) is re-measured in step 3.3d with the same loopback experiment and its new value is written into the module.
- **Head:** must arrive within `read_timeout` of the last upload progress, as today (octets of a slow head do not extend the wait: D5).
- **Body:** fails after `read_timeout` without a chunk, as today; for HTTP/2, per stream.
- **Waiting:** as today (2.3). The wait for a permit of the per-host limit is not timed. Every wait below the seam counts against `read_timeout`: for the handshake another request started (7.4, J1), for an HTTP/2 stream slot when `MAX_CONCURRENT_STREAMS` is below the AIMD limit or 0, and for the 100 assumed streams before the server's SETTINGS. A waiter holds its permit, as today. Test J14.
- **Connect, total, per-request:** as today.
- The acceptance test is the set of paused-clock twins of F7; the eleven tests of `faults.rs` run unedited beside them.

### 7.11 Redirects

Our own loop over the wire, with today's policy: limit 10 by default; 301 and 302 turn POST into GET; 303 turns everything but HEAD into GET; 307 and 308 keep method and body; when the body is dropped, `content-type`, `content-length`, `content-encoding` and `transfer-encoding` go; on another scheme, host or port, `authorization`, `cookie`, `cookie2`, `proxy-authorization` and `www-authenticate` go; no `Referer`; a body is resent only if it is a `Bytes` of at most 16 MiB, and with any other body the 3xx is returned to the caller, as today (2.3); a 3xx without a usable `Location` is returned as it is, as today. `Location` is resolved with `Url::join` and checked by B2 before use (D4).

The one difference from reqwest that the RFC asks for, a row and an entry in K1's allow-list (parent section 14, "Redirects"): the fragment is inherited (RFC9110:10.2.2:5; it changes `Response::url()`, not the wire). The two other items of that list (resending content on 301/302 for PUT and DELETE, and removing seven content fields instead of four) would change what goes on the wire; they are decision O7, "as today". (The first draft also listed "a 308 without `Location` is returned untouched" as a difference; tower-http does that already.)

### 7.12 D10 items

- **More than one HTTP/2 connection per origin:** section 7.4; `http2_connections`, default 1, which PLAN 4.9 already names as a future pinnable knob (`docs/PLAN.md:512-514`). The tuner's use of it is not part of this plan.
- **`HTTP_1_1_REQUIRED`:** test J5.
- **PING:** sent with the first request on a connection that was idle longer than 10 s; timeout 10 s; no periodic PING while idle. Test J6. Built and off by default (O5): reqwest sends none today, the kernel's keepalive and `TCP_USER_TIMEOUT` already end a dead connection after 30 to 60 s (2.3), and whether any cloud penalises PING frames is known only after L8.
- **HTTP/2 to a proxy:** section 7.3; test J11; step 3.6; default O6, timing O14.

### 7.13 What the simulator gets

The dialer and resolver are values on `HttpClientBuilder`; the environment is a snapshot; clocks are `tokio::time` and `fsfast_core::clock`; tasks go through `fsfast_core::task::spawn`; the only random draw (none is planned; PING payloads are a counter) would go through `fsfast_core::entropy`. Group N runs the shipped client, not a stand-in.

**The adapter.** The seams do not fit as they are: our `Dial` takes a `SocketAddr`, and the simulator's `Dialer` takes `(host, port)` and knows no addresses (`crates/fsfast-sim/src/net.rs:633-638`). Dialing by name in our trait would move the resolver and the address fallback out of what the simulator runs. So `fsfast-sim` gets two small values (an **estimate** of 100 to 150 lines, in `fsfast-sim`, with no change to `SimNet` or its `Dialer` trait):

- `SimResolve` implements our `Resolve`: a table gives each simulated host one or more synthetic addresses (from 10.0.0.0/8 and fd00::/8, in the order the world configures), so a world can give a host two families and a dead first address.
- `SimDial` implements our `Dial`: it maps the address back to its `(host, port)`, calls `SimDialer::dial` and boxes the `DialedStream`; an address the table marks dead never completes or is refused, as the world says.

With them the resolver hook, the fallback timers (N3) and TLS over the dialed stream all run in virtual time on the shipped code.

## 8. Migration

Rules: each step is one pull request or a short series, passes `scripts/gate.sh` for its crates, changes `forgecheck.deps` only by the lines it names, and leaves reqwest the default until 3.5a.

**How the client is chosen.** From 3.3a to 3.5b by the environment variable `FSFAST_HTTP_CLIENT` (`reqwest` or `native`; another value is an error when a client is built), read once per `HttpClient` into the environment snapshot (K3). There is no storage option and no `HttpConfig` field: unknown options are errors (CLAUDE.md), so an option that exists for one release would break whoever set it when it goes. Every `HttpClient` in the process follows the variable, including the IMDS and STS clients of S3 and the metadata client of GCS; they are `http2=false` clients without redirects, so they are among the first that can run natively (step 3.3d). After 3.5b the variable is no longer read; if it is set, one warning is logged.

**No step waits for a result that comes later.** Netem runs (O15) and real-service runs (credentials from 2026-12-23, O8) are used by steps 3.1 (baselines with reqwest) and 3.4g. Steps 3.2 to 3.4e are gated on loopback, emulators and the scripted and foreign peers only. Where a value will be decided by a later measurement, the step uses the value named here until then: the flow-control windows of 7.7 (16 MiB and 64 MiB), PING off (O5), one HTTP/2 connection per origin (O4).

**CI.** A second job runs the five crates with `FSFAST_HTTP_CLIENT=native` on Linux; until step 3.4d it carries a list of the tests that need a feature not built yet, and the list may only shrink. `os-tests` (macOS and Windows, `timeout-minutes: 90`, `.github/workflows/ci.yml:185-190`) runs only `fsfast-http-proto` and `fsfast-http-transport` a second time under the native client, not the whole job twice; step 3.3a measures the added minutes and reports them. The duplication ends with 3.5b.

**Wheel size.** For one release the wheel carries both clients. Not estimated; measured (the size of the built wheel for Linux x86-64 and macOS arm64) after 3.3d, 3.4d and 3.5a and after 3.5b, and reported with X2.

| Step | What | Exit check |
|---|---|---|
| **3.0** | Tests A1 to A12 against the current client. The measuring allocator moves into `fsfast-testkit` (section 4). `scripts/package-count.py`, the closure script of X2. `scripts/test-services.sh start web` and `env web` (nginx, Caddy, nghttpd, squid, an HTTP/2 proxy), optional like `proxy`; the image pulls wait for O17. No change in `src` | `scripts/gate.sh fsfast-http-transport fsfast-testkit` green; the transcripts of A4 committed; the results of A5 written into this file's O16; `test-services.sh status` lists the new group |
| **3.1** | Baselines with reqwest (section 9): the harness passes `FSFAST_HTTP_CLIENT` through; a TLS front for fake-gcs-server and Azurite so that HTTP/2 can be measured; the `http` target added to `bench/netem`; the cold-start, many-small-requests and one-large-stream cells; runs recorded in `docs/BENCHMARKS.md`. Loopback at once; netem where O15 says; real S3 and GCS from 2026-12-23 | The baseline tables exist for every loopback cell of 9.2; each netem and real-service cell has its baseline or is listed as "baseline still owed", and X10 cannot be met while one is owed |
| **3.2** (done) | `fsfast-http-proto` with `types`, `header`, `validate`; the transport re-exports them and converts to the `http` crate's types only inside `wire/legacy`. `forgecheck.deps`: `url` becomes a direct normal line of the transport; the new crate's `bytes` (normal) and `http` (dev). Root `Cargo.toml`: the new member, in a change made for that purpose. Rows of RFC 9110 sections 2, 5, 9.1, 15. (Not done if O13 keeps the `http` crate's types: then the transport takes `http` as a direct line and this step is the re-export only) | Tests B1 to B7; `fuzz` target `http_fields`; every existing test of the five crates unedited; existing ledger rows unchanged; W3 and W4 (small requests) on loopback not slower than before the step, since the conversion at the boundary is a cost on reqwest's path until 3.5b |
| **3.3a** | The `wire` seam; `wire/legacy` is today's code moved; the environment variable (selecting `native` is an error "not built"); the second CI job | Every existing test unedited; `http1.request.small` benchmark and W1 to W8 on loopback not slower; the CI minutes reported |
| **3.3b** | `h1` codec. Rows of RFC 9112 sections 2 to 8. `forgecheck.deps`: `httparse` (dev) for `fsfast-http-proto` | Tests C1 to C14, D1 (codec part); fuzz targets `h1_response`, `h1_body` with corpora and replay; nothing reachable from `HttpClient` yet |
| **3.3c** | Connector: resolver and dialer traits, address fallback, socket options, TLS, ALPN. `forgecheck.deps` gains for the transport the direct normal lines `tokio-rustls`, `rustls-platform-verifier` (`rustls` is there; parent step 3.3) and `socket2`; no new package | Tests E1 to E4, E10 to E13; `tests/tls.rs` under `native` |
| **3.3d** | HTTP/1.1 driver, pool, timeouts, error mapping: `native` serves direct HTTP/1.1 requests without redirects | Tests F1 to F12, D2 to D6; `client.rs`, `faults.rs`, `autotune.rs`, `tls.rs` under `native` except the redirect, proxy and HTTP/2 tests (named in the list); ledger rows `http1.*`, `http.connections.*`, `http.resend.*` recorded; S3 suite (RustFS) under `native`, with its IMDS and STS clients; W1 to W8 for S3 on loopback not slower |
| **3.3e** | Redirects | Tests E5, E6, D4; K1 for the redirect cases |
| **3.3f** | Proxies. `forgecheck.deps`: `hyper-util` with its proxy feature (dev) for the transport, for E7 and the fuzz target | Tests E7 to E9, A1 and A2 under `native`; `env_proxy.rs` and `live_https.rs` under `native`; fuzz target `no_proxy`; **exit of parent step 3.3:** every test of the five crates passes under `native` except those that need HTTP/2 (the list has only those), K2 has no unexplained difference and no entry that O16 has not decided, and the HTTP/1.1 cells of section 9 are not slower on loopback |
| **3.4a** | `hpack`. Rows of RFC 7541 and the extraction of 3.2 | Tests G1 to G10 (G11 if O17 allows the corpus); fuzz targets `hpack_decode`, `hpack_roundtrip` |
| **3.4b** | `h2::frame`. Rows of RFC 9113 sections 4, 6, 7 | Tests H1 to H3; fuzz target `h2_frames` |
| **3.4c** | `h2::conn`. Rows of RFC 9113 sections 3, 5, 8, 10. `forgecheck.deps`: `h2` and `tokio` (dev) for `fsfast-http-proto` | Tests H4 to H17, I1 to I13 against the I/O-free core; fuzz target `h2_conn` |
| **3.4d** | HTTP/2 driver and pool; ALPN selects it; prior knowledge; the windows of 7.7 as constants | Tests J1 to J4, J7 to J10, J12 to J14; the list of excluded tests is empty; GCS and Azure suites under `native` over HTTP/2 (L7); ledger rows `http2.*` recorded; the HTTP/2 cells of section 9 not slower **on loopback** |
| **3.4e** | `HTTP_1_1_REQUIRED` fallback, PING probe (off), `http2_connections` | Tests J2 (cap above 1), J5, J6 |
| **3.4g** | Simulation worlds; the foreign servers; netem; the real services. The window measurement of 7.7 | Group N for the swarm seed budget; L1 to L6 and L9 with the run log (X14); the netem and real-service cells of 9.2 (X10); L8; O2 and O5 confirmed or changed by the owner on these results |
| **3.5a** | `native` becomes the default; `FSFAST_HTTP_CLIENT=reqwest` remains for one release | All of section 11 except X1 to X3; the changelog names the switch and the way back |
| **3.6** | CONNECT over HTTP/2 to a proxy (was 3.4f), decided by O14 | Test J11, L5 with the HTTP/2 proxy; rows RFC9113:8.5 |
| **3.5b** | One release later: `wire/legacy` and the variable are removed; `reqwest` and `tokio-util` leave `forgecheck.deps`; `futures` leaves the transport if parent step 2.2 has landed, and otherwise stays one direct line until it does (E3 does not name `futures`). ADR-0005 supersedes ADR-0002; `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5 are rewritten | X1 to X3 of section 11 |

**Step 3.2, done 2026-12-22.** What differs from the text above:

- The conversion is `src/wire/legacy.rs`; the rest of the seam is step 3.3a. No production source of a backend changed. Tests: the import of `AUTHORIZATION` in `crates/fsfast-http-transport/tests/client.rs`, and three lines in `crates/fsfast-azure/tests/mock.rs` (section 16).
- `StatusCode` holds 100 to 999, as B5 says, so RFC9110:15:5 is a `deviation`. `HeaderValue` keeps whitespace at its ends, as the `http` crate's does (B2), so RFC9110:5.5:2 and 5.5:5 wait for the parser of 3.3b.
- `canonical_reason` keeps the phrases of RFC 6585. Its text is not in the tree and nothing was downloaded, so it is not registered; the phrases are compared with the `http` crate's.
- `http_fields` covers names, values, methods, status codes and the map. The list parsers and the encoder join it in 3.3b. `fsfast-fuzz-targets` has `http` as a direct line of `forgecheck.deps` for the comparison, as it has `flate2`.
- **W3 and W4 themselves were not run:** S3, GCS and Azure services were down and nginx is not installed. Measured instead: the S3 backend, 4 KiB `cat_file` and `pipe_file`, 32 in flight, against a minimal HTTP/1.1 server on loopback. Release build, 10-core Mac shared with other work (load about 20), nine alternating runs of 20,000 operations each, medians before and after: reads 19.2 and 19.5 us per operation, 40.0 and 42.0 us of CPU, 219,000 and 228,000 instructions; writes 28.8 and 28.7 us, 57.5 and 56.5 us of CPU, 276,000 and 282,000 instructions; allocations equal (115 and 113). Time and CPU differ by less than their spread between runs; the instructions say the conversion costs about 2 to 4 % on a server that answers at once. The exit check on W3 and W4 stays open until the services run.

**Step 3.3a, done 2026-12-23.** What differs from the text above:

- `send` has two stages: `Stack::send` builds the request (and takes a one-shot body), `Pending::response` sends it. Their failures were treated differently before and still are: the first is returned at once, the second is counted and reported to the tuner and the limiter. The stacks are named by enums with one variant each (`Stack`, `Pending`, `Body`), so the seam adds no allocation and no dynamic dispatch.
- `RotatingResolver` stays in `resolver.rs`; its implementation of reqwest's `Resolve` is in `wire/legacy`. A test-only import of the trait stays behind, because an existing test calls it.
- The snapshot holds `FSFAST_HTTP_CLIENT` only; `REQUEST_METHOD` and the proxy variables join it with the code that reads them. An empty value counts as unset. A test passes its own snapshot through a `#[cfg(test)]` method of the builder; no world builds an `HttpClient` today, so there is no public way yet.
- CI: the job `native-client` and a step of `os-tests` run `scripts/http-native-tests.py`. The list, `scripts/http-native-excluded.txt`, names every test that builds a client (whole test targets as `*`); the script runs those too and fails if one passes. The job starts no services: the service-backed tests skip. **3.3d adds them.**
- **CI minutes** (one run of the pull request, 2026-12-23): the job `cargo test (native HTTP client)` takes 3 minutes; the added step of `os-tests` 1.2 minutes on macOS and 0.8 on Windows, where the whole job takes 10.
- **W1 to W8 were not run:** the S3, GCS and Azure services were down, their images are not on the machine and nothing was downloaded, and nginx is not installed. The `http1.request.small` benchmark does not exist: it is the ledger key of 3.3d, which counts our client over an in-memory stream. Measured instead, as in 3.2: the S3 backend, 4 KiB `cat_file` and `pipe_file`, 32 in flight, against a minimal HTTP/1.1 server on loopback. Release build, 10-core Mac (M1 Max) shared with other work (load about 11 to 17), eleven alternating runs of 20,000 operations each, before (`1ba1c3d`) and after: median reads 22.77 and 22.75 us per operation, 65.0 and 68.2 us of CPU, 198,700 and 197,900 instructions; writes 25.9 and 25.1 us, 80.5 and 79.6 us of CPU, 249,700 and 248,200 instructions; allocations equal (113 and 110). The median of the paired ratios after/before is between 0.98 and 1.02 for all three. The spread between runs (reads 18 to 42 us) is far wider than 3 %, so this shows no slowdown and could not resolve a small one. An earlier series of the same runs at load 22 to 32 is not used: its medians (reads 54.9 and 68.2 us, writes 85.2 and 98.0 us, instructions within 1 %) spread over more than a factor of three within one build. The exit check on W1 to W8 stays open until the services run.

**Step 3.3b, done 2026-12-23, and changed the same day after review.** `fsfast_http_proto::h1`: `ResponseParser`, `BodyDecoder`, `encode_request_head`, `ChunkedEncoder`, the limits of 7.8 that concern HTTP/1.1 (`h1::limits`). Nothing is reachable from `HttpClient`.

- **Decided 2026-12-25 by the owner:** the limit of 1,000 interim responses (7.8). O16 line 11 is "as today", which has no limit; 1,000 is what the baseline shows. A 101 follows O16 line 10, and C11 is corrected to it.
- **Deviations** (the rows name the test): HTTP/1.2 to 1.9 is refused (line 5); a final coding other than `chunked`, including `chunked` with a parameter, reads to the close (line 6); `gzip, chunked` is de-chunked and delivered (line 7); a 101 is returned (line 10); `Transfer-Encoding` with `Content-Length` is not an error (RFC9112:6.3:7).
- **Differences from today's decoder (hyper 1.13.1).** Run side by side:
  - `Transfer-Encoding: chunked, ,`, `chunked` followed by an empty line, and `\xff, chunked`: we read them as chunked, as RFC 9110 5.5 and 5.6.1 have it; hyper looks at the text after the last comma of the last line and reads all three to the close, undecoded.
  - A chunk size of more than 16 digits, leading zeros included: hyper takes it, we refuse.
  - More than 16,384 SP or HTAB after one chunk size: hyper skips them, we refuse (7.8).
  - A folded field line: joined (RFC 9112, 5.2); `httparse` refuses it (compared as a parser, not through hyper).
- **From reading, not run:** a response with `Transfer-Encoding` and `Content-Length` is delivered without the latter, as today, but its connection is not used again, where the baseline shows today's client reusing it. A caller's `Host` with a space, user information or a path is refused, as are a caller's `Transfer-Encoding` or `TE`, a `Content-Length` that is not the body's length and two `Host` fields; 3.3d must check that no backend or `storage_options` header needs any of these.
- **Left for 3.3d:** C9's decoding of our chunked requests by hyper's and axum's server; C10's scripted TLS endings (the codec is told by `eof(clean)` and then decodes to the end or to an error); closing the connection on every codec error and on `persistent == false`; C12's memory of an HTTP/1.0 origin before a chunked upload (RFC9112:6.1:12, 6.3:26); C13 on a pooled connection; D2 to D6; composing the request target from the URL. **For 3.3f:** the absolute and authority forms from a proxy URL, the reader of challenges (quoted-string, RWS: RFC9110:5.6.3:11, 5.6.4).
- Fuzz targets `h1_response` and `h1_body` (group `http1-parse` of `fuzz.yml`); `http_fields` covers `has_option`, the two framing lists through the parser, and the request head. They ran as replay and under a random mutation loop on stable, not under libFuzzer (cargo-fuzz is not installed here). `fsfast-fuzz-targets` has `httparse` as a direct line of `forgecheck.deps` beside that of `fsfast-http-proto`.
- Measured (release, Apple M1 Max, 10 cores, load about 11, best of 7 x 200,000, two sessions): a 620-octet response head with 16 fields, 1,120 ns with our parser and map; `httparse` alone 380 ns; `httparse` plus building an `http::HeaderMap` of shared values 1,010 ns. **We are about 11 % slower than that.** What would close the gap, none of it measured: one pass per field line that finds the colon, checks the name, lowers it and checks the value (now five passes, for a bare CR, the colon, the name, the value and the case, after the one that finds the line end); noting `Connection`, `Transfer-Encoding` and `Content-Length` while the lines are read (now up to five lookups in the map afterwards); a smaller entry in `HeaderMap`. Chunked decoding of 4,096 chunks of 64 octets, with the copy into the buffer: 80 us, about 19 ns a chunk; with 8 KiB and 64 KiB chunks the copy is most of the time. hyper's chunk decoder is not public and was not compared.

**Step 3.4a, done 2026-12-25.** `fsfast_http_proto::hpack`: `Decoder`, `Encoder`, `huffman`, `primitive`, `STATIC_TABLE`, `limits`. Nothing is reachable from `HttpClient`. No new package and no new line of `forgecheck.deps`.

- **What differs from the text above:** a header list above the limit is reported after the whole block (`ListSize::TooLarge`), not by stopping, so that the tables stay in step (G9). The limit is met at 16,384 octets (A7: 16,383 passes). A Huffman string longer than both the limit and the table is checked and not stored. A third table size update in a block is refused (h2's behaviour in this was not looked at). Table entries are copies, so the table pins no receive buffer; raw strings handed to the caller are slices of the block.
- **Tests:** G1 to G6, G8, G9, G10 (curl 8.5.0, nghttp2 1.59.0, on the implementing host) and G11 are in `tests/hpack/` and `tests/bounds/hpack.rs`. G11 commits stories 00, 01, 02, 06, 16 and 24 of each of the 14 encoders of `hpack-test-case` (commit 8a1406e, 1.4 MB, MIT); the whole corpus, 47,142 blocks, passed once with `FSFAST_HPACK_CORPUS` set to a checkout. **G7 (differential with h2) is not done:** it needs `h2` and `tokio` dev-dependencies, which step 3.4c adds. Until then no foreign decoder reads our encoder's output; it is checked against the octets of C.2 to C.6 only.
- **Rows:** RFC 7541 134 tested, 9 not applicable, 4 planned for 3.4c (the SETTINGS wiring and RFC7541:7.1.1:1). Four rows were extracted from 7.1.2; 7.1 itself describes the attack and binds nothing.
- Fuzz targets `hpack_decode` and `hpack_roundtrip` (group `http-wire` of `fuzz.yml`). Replay, and 60 s each of a random mutation loop on stable (dev profile; 3.4 million and 145 thousand inputs, no failure). Not run under libFuzzer (cargo-fuzz is not installed here).
- **Measured** (release, `cargo test --release -p fsfast-http-proto --test hpack -- --ignored`; a shared 4-core Intel Xeon VM at 2.1 GHz, load 7 to 9; best of 7 x 200,000, two sessions; an S3 range response of 12 fields and 400 octets, a first block of 267 octets and a later one of 74 from our encoder). Ours, then libnghttp2 1.59.0 called from C on the same blocks and fields: decode first block with a new decoder 2.5 to 2.7 us against 2.0 to 2.3 us; decode later block 780 to 790 ns against 575 to 620 ns; encode first block 1.0 us against 1.5 us (266 octets); encode later block 400 to 420 ns against 380 to 405 ns (50 octets: nghttp2 indexes `date`, `etag`, `content-range` and `content-length`, which we leave out for requests). **Our decoder is about 25 to 35 % slower than nghttp2.** What would close the gap, none of it measured: a Huffman table that yields two symbols per load, and one buffer per block for the copies the table keeps (now one allocation per name and value). h2's HPACK is not public and was not compared.

**Step 3.3c, done 2026-12-25.** `wire/native/{connect,tls}.rs`: `Resolve`, `Dial`, `Connector` (lookup, address fallback, socket options, TLS, ALPN) and their tests. Nothing calls it yet: `FSFAST_HTTP_CLIENT=native` is still "not built". What differs from the text above:

- `Resolve` returns `Vec<SocketAddr>`, not `Vec<IpAddr>` (7.2): an IPv6 zone from `getaddrinfo` (a link-local name) would be lost, which hyper-util keeps. The port is overwritten with the URL's.
- The traits are crate-private; the public builder methods for the simulator (7.13) are not there yet. **Left for 3.4g.**
- Socket options are set before `connect`, as hyper-util does, so `TCP_USER_TIMEOUT` also bounds a connect with no `connect_timeout`.
- `connect_timeout` bounds lookup, attempts and handshake together (as reqwest's). It is not divided among the addresses, as hyper-util divides it: attempts run beside one another.
- RFC 8305: a failed attempt starts the next one, not less than 10 ms after the previous start; the delay is 300 ms (1.1), so RFC8305:5:9 and 8:3 are `deviation` rows. RFC 8305 rows: 22 tested, 24 deviation, 10 not applicable. RFC 9112: 9.7 tested; 9.8 stays `planned` for 3.3d. RFC 9113 9.2: 7 tested, 11 not applicable; the others are the HTTP/2 connection's (3.4). **Appendix A has no row** (3.2): forgecheck takes no section number without a digit; the test is tagged RFC9113:9.2.2:1.
- **Found by reading, not run** (RFC9113:9.2.1:4, a MUST): rustls 0.23.46 answers a TLS 1.2 `HelloRequest` with a `no_renegotiation` warning and goes on, without telling its caller, so no `PROTOCOL_ERROR` can be raised. 3.4c has to record a `deviation`.
- Appendix A lists `TLS_EMPTY_RENEGOTIATION_INFO_SCSV`, which rustls offers: it is a signalling value, not a suite, and the test exempts it.
- **Waits for later steps:** E3 and `tests/tls.rs` under `native` (3.3d; the connector's test covers its cases); E4's "no preface" on HTTP/1.1 and the preface under prior knowledge (3.3d, 3.4d); E12's `Host` and absolute-form (3.3d, 3.3f) and the authority of `CONNECT`, and E3's SNI through a proxy (3.3f); E13's checkout probe and `close_notify` on close (3.3d).
- **Not run:** macOS and Windows (no target installed here; the `socket2` cfgs were read, not compiled). E11 ran on Linux only, where the variable is read. No benchmark: nothing on the request path changed.

**Step 3.4b, done 2026-12-25.** `fsfast_http_proto::h2::frame`: `FrameDecoder` (payloads are slices of the read buffer), `data_header` and the `write_*` functions, `ErrorCode`, `Settings`, `FrameError` with its scope (stream or connection) and code. Nothing is reachable from `HttpClient`.

- **Choices.** The client's side only: `PUSH_PROMISE` is refused from its header, `SETTINGS_ENABLE_PUSH` can be read and written only as 0 or absent, and nothing writes `PRIORITY` or padding. Every frame above the advertised size is a connection error, `DATA` included. A `PADDED` frame without its Pad Length octet is `FRAME_SIZE_ERROR` (RFC 9113, 4.2), not the `PROTOCOL_ERROR` of padding that does not fit; 3.4c's H17 compares this with h2.
- **For 3.4c.** A stream error of the decoder (a `PRIORITY` of a wrong length, a `WINDOW_UPDATE` of 0) is a connection error inside a field block, and no `RST_STREAM` may be sent for an idle stream. Frames of unknown type are returned, to be counted and refused inside a field block. `flow_len` of `Data` is what flow control is charged. The server's `SETTINGS_MAX_FRAME_SIZE` must be given to the writers, and ours to the decoder once acknowledged.
- **Tests** H1 to H3 and the value checks of H5 (`tests/h2_frame/`), against octets written out from the layouts. The `h2` crate is not added: H1 to H3 do not name it, and H17 of 3.4c does.
- **Rows** of RFC 9113 sections 4, 6 and 7: the planned ones that the codec alone proves are `tested`; those that need stream or connection state stay `planned`, their notes now naming 3.4c.
- Fuzz target `h2_frames` (new group `http-wire` of `fuzz.yml`). It ran as replay and under a random mutation loop on stable (6.8 million inputs in 60 s, debug build, Linux, 4 shared cores), not under libFuzzer. No benchmark and no ledger row: the codec is on no path yet.

**Step 3.4c, done 2026-12-25.** `fsfast_http_proto::h2::conn`: `Connection`, the client's HTTP/2 connection without I/O (`receive`, `poll_event`, `open`, `send_data`, `consume`, `cancel`, `take_output`, `ping`, `handle_timeout`, `close`, `eof`; time is an argument), with the limits of 7.8 in `conn::limits`. Nothing is reachable from `HttpClient`.

- **As today, not as the RFC says** (O16 line 12, compared with h2 in H17): a request's pseudo-header field in a response or in trailers is ignored, whitespace at the ends of a value is taken, a 101 head is skipped like any interim response. Deviation rows name each.
- **Differs from h2** (`tests/h2_conn/h2-differences.txt` gives the row for each): stream errors where h2 ends the connection or hangs, `COMPRESSION_ERROR` for a bad block, and `PROTOCOL_ERROR` when the server's first frame is not `SETTINGS`, which is stricter than h2.
- **Not in the core.** Rule 2 of 7.7 (512 read buffers) and stopping the read while 64 control frames are queued are the driver's to act on (`receive` returns `Ok(true)`). The server's `SETTINGS_MAX_HEADER_LIST_SIZE` is not enforced on requests. The advertised table size is never below 4,096. `GOAWAY` debug data is discarded, so an error cannot quote it. No `CONNECT`. No PING probe is started by itself (3.4e).
- **For 3.4d.** ALPN, TLS, ports, one connection per origin, waiting for a stream slot, the idle close and `GOAWAY` after the last stream, `INTERNAL_ERROR` on a failed connection task, the retry after `HTTP_1_1_REQUIRED`, the URL to `:authority` and `:path` cases. Their rows of RFC 9113 stay `planned`.
- **Tests** H4 to H17 and I1 to I13 in `tests/h2_conn/` and `tests/bounds/h2.rs`; `h2::server` over an in-memory stream decodes what we write (G7). I8 has no test of its own: the core buffers no request content, `send_data` returns one frame.
- Fuzz target `h2_conn` (group `http-wire`, now four targets of 180 s), seed corpus, replayed also against `h2::client` (H17). It ran as replay and under a mutation loop on stable (2.4 million inputs in 100 s, debug build, Linux, 4 shared cores), not under libFuzzer. No service, socket or TLS test was run. No benchmark and no ledger row: the connection is on no path yet.

**Step 3.3d, done 2026-12-25.** `wire/native/{mod,h1,pool,proxy}.rs`: `FSFAST_HTTP_CLIENT=native` serves direct HTTP/1.1, over TCP and TLS (ALPN offers `http/1.1` alone until 3.4d). One request owns its connection; there is no task per connection. What differs from the text above:

- **Resending (7.4).** A request is sent again, without counting as a retry, only if the connection was a kept one, it was closed or reset, and it took **no octet of the request**. The text's "before any octet of the caller's body was taken" would also resend a request the server may have read (`faults.rs`, F4, F12 say it must not). Over TLS an octet counts as taken once rustls accepted it.
- **What is refused** with `Unsupported`, not retried: a redirect today's client would follow (3.3e; its rules of 2.3 decide, so a 3xx it would hand out is handed out); any request a proxy applies to (3.3f; `wire/native/proxy.rs` reads the variables as hyper-util does, and a configured URL applies to everything); HTTP/2 by prior knowledge (3.4d).
- **Early responses (7.5).** A final status of 300 or above, or a 101, stops the upload. A 2xx is handed out only when the upload is complete; if it cannot be, the request fails.
- The request head differs from today's in order: `Host` is first. A caller's `Transfer-Encoding` or `TE` is refused; no backend sets one.
- RFC 9112: 6.1:12, 6.3:26 (chunked to an origin nothing is known about) and 9.5:3 (an idle connection is checked at checkout, not watched) are `deviation` rows. With the RFC 9110 rows of section 7, 9.2.2, 10.1.1 and 15.2 touched: 59 rows became `tested`, 3 `deviation`, 11 `not-applicable`; 9.2:7, 9.3:9 and RFC9110:7.2:5 stay `planned` with reasons, as do rows of 6.3, 11.2 and RFC 9110 that no test here proves.
- `baseline/limits.rs`: one wait is now bounded (60 s), since the test hung, rather than failed, under a client that opens no stream. `scripts/http-native-excluded.txt` now lists only redirect, proxy and HTTP/2 tests and one deliberate difference (both framing fields: the connection is not reused, D3). The `s3`, `gcs` and `azure` crates' tests all pass under `native`.
- Ledger (debug build): `http1.request.small.allocs` 29 (30 since the client's future is boxed: at 4 KiB inline, with either client, it overflowed a 2 MiB stack in the S3 backend), `http.connections.sequential_100.connects` 1, `http1.concurrent_100.connects` 64, `http1.read_range.8mib.wire_bytes_per_1000` 1000, `http1.upload.8mib.body_copies` 0, `http.retry.stale_connection.requests` 1, `http.resend.unstarted.requests` 1. The small request is counted over TCP on loopback, not over an in-memory stream.
- CI: `native-client` now starts the test services. **That job has never run so**: a service-backed test may fail under `native` and need a line in the list.
- **Measured** on loopback: S3 backend, 4 KiB `cat_file` and `pipe_file`, 32 in flight, 20,000 operations, against a minimal HTTP/1.1 server in another process; release build, 4-core Linux VM shared with other work (load about 3.5), seven alternating runs of `reqwest` and `native`. Median wall time per operation: reads 36.7 and 26.8 us, writes 52.5 and 31.9 us; client CPU: reads 58.5 and 27.5 us, writes 72.0 and 31.0 us. Median paired ratios native/reqwest: 0.71 and 0.47 (reads), 0.62 and 0.43 (writes). Taken before one allocation per request was removed. It says nothing about TLS, large bodies or a network.
- **Not run:** W1 to W8 and the RustFS suite (no services here); macOS and Windows; wheel size. **Not done:** the re-measurement of the idle floor (7.10); the allowance for buffered octets is unchanged, so a slow producer still delays the timeout by up to two periods. D1's memory bound is checked by what a server can get rid of, not by peak allocation. F6 drops requests after n polls on loopback, not at every await point under simulation.

**Step 3.3e and 3.3f, done 2026-12-25.** `wire/native/{redirect,proxy}.rs`: redirects and proxies under `FSFAST_HTTP_CLIENT=native`; also what 3.3d left open (C13, F6, the F7 twins, the idle floor). What differs from the text above, and from today's client:

- **Redirects.** What was removed for another origin stays removed for the rest of the chain. Also removed there: `Host`. A fragment is inherited. A chunked upload is not sent on a kept HTTP/1.0 connection after a redirect either (O16).
- **Proxies.** Any 2xx opens a tunnel (today: 200 only) and octets after its head are kept. The head of the answer to `CONNECT` has the limits of any response head (today: 8 KiB). The refusal's status is in the error's source. `Proxy-Authorization` of a caller never goes to an origin. A configured proxy URL with a scheme that cannot be used fails its requests (today: `ftp://` connects directly). `*` in `NO_PROXY` covers IP literals. An IPv6 literal through a proxy works over https. The `Debug` of `ProxyConfig` hides user information, on both clients.
- **Not built:** a reader of challenges (no behaviour depends on one; the `auth-param` rows stay `planned`), L5 (squid and Envoy need images).
- `scripts/http-native-excluded.txt` lists only tests that need HTTP/2 and decided differences (D3, O16). `tests/baseline/transcripts.rs` compares, under `native`, the field lines of a head in any order, and allows one case (IPv6 https through a proxy, which fails today). `hyper-util` (dev) is the oracle of E7.
- **Idle floor (7.10)** measured again: unchanged (the numbers are in `idle.rs`).
- `tests/live_https.rs` passes under `native` and the default through this environment's HTTP proxy (a dead proxy address makes it fail, so it was used).
- **Not run:** service-backed suites (no services here), macOS, Windows, L5, W1 to W8. `no_proxy` ran as corpus replay only, not under libFuzzer.

**Step 3.4d, done 2026-12-25.** `wire/native/h2.rs` and the HTTP/2 part of `pool.rs`: under `FSFAST_HTTP_CLIENT=native` HTTP/2 is spoken where ALPN selects it (directly, to an `https` proxy for `http` origins, inside a `CONNECT` tunnel) and by prior knowledge. Tests J1 to J4, J7 to J10, J12 to J14 and I11 in `wire/native/tests_h2.rs` and `tests/h2_memory.rs`; J3 is the existing test, J12 is covered by the version each response reports.

- **Differs from 7.6.** No command channel: a request takes the connection's lock, changes the state machine and wakes the task, so a cancel is never queued behind anything. A write batch of up to 256 KiB takes one DATA frame per stream in turn, several rounds if there is room, and is built only when the last one has been written. Small received payloads are copied per frame by the core; there is no tail buffer. A request with no one waiting ahead of it takes a free stream without the origin's queue.
- **As today.** Prior knowledge on an `https` URL speaks HTTP/2 to a server that selects no protocol (RFC9113:3.3:2 is a `deviation` row). `OPTIONS` on an empty path sends `/` (8.3.1:20). A 2xx is handed out when the upload is complete, as by the HTTP/1.1 driver: a server that echoes a body larger than the windows while it reads it would stall until `read_timeout`.
- **Left to 3.4e:** the public `http2_connections` option (the cap is inside, at 1), J2 above 1, J5, J6. `HTTP_1_1_REQUIRED` is the error of 7.9.
- **Baseline** tests still listed in `scripts/http-native-excluded.txt` record what the plan or RFC 9113 changes; the list says which. One is narrower than today (D6): more than about 1,024 `WINDOW_UPDATE` frames on closed streams with no work between end the connection (7.8); the empty `DATA` and `CONTINUATION` limits are wider. The list is not empty, which section 8's exit asked.
- **Ledger:** `http2.concurrent_100.connects` 1, `.limit_10.connects` 1, `http2.download.64mib.window_updates` 8 (section 5 expected 9 or 10), `http2.read_range.8mib.wire_bytes_per_1000` 1001, `http2.request.small.allocs` 26 (reqwest, same test: 54). Rule 2 of 7.7: with 16 KiB frames and one stalled stream of 16, peak live bytes 141 MiB with the rule, 266 MiB without.
- **Measured** (loopback comparison, not section 9): prior knowledge against an axum (h2) server in another process, release build, 4-core Linux VM shared with other work, four alternating runs each. 10,000 sequential 2-octet GETs: ours 3,700 to 4,100 req/s, reqwest 2,400 to 3,000. 32 concurrent: ours 26,000 to 37,000, reqwest 30,000 to 34,000 (no difference shown). One 256 MiB response, mean of four: ours 1,400 to 1,800 MiB/s, reqwest 120 to 155; why reqwest is that slow here was not looked into, so no claim rests on it.
- **Not run:** L7 and the RustFS suite (no services here), the GCS and Azure emulators, macOS and Windows, section 9's cells. I3 has no driver test of its own. A port taken by one test of `tests_h1` can be given to another's server, which fails `close_and_http_1_0_end_reuse` and the class test once in a while (seen once).

**Decision O3 (b), done 2026-12-25.** The cold burst of 7.4; tests in `wire/native/tests_h2.rs`: the HTTP/1.1 and HTTP/2 bursts, a stalled first handshake, a request dropped at any await point, and the burst after a known `h2` connection closed. J1 and J13 changed with it. The two cold-burst tests of `tests/baseline/` now pass under `native` and left `scripts/http-native-excluded.txt`. Not run: netem, real services, macOS, Windows.

**Step 3.4e, done 2026-12-25.** `HTTP_1_1_REQUIRED` fallback, the PING probe and the options `http2_connections` (default 1) and `http2_ping` (default off), read with `http2` in `apply_fsfast_options`, so every HTTP backend takes them. Tests J2 (cap above 1), J5, J6 and the fallback half of E13 in `wire/native/tests_h2.rs`.

- **Fallback.** Resent over HTTP/1.1 at once, any method, not counted as a retry: a request reset with the code before a response head, above the last stream of the `GOAWAY`, or of which the socket took nothing. One the `GOAWAY` names as possibly processed, or reset after its head, fails as row 8 or 7 of 7.9 (the engine retries what is retry-safe, over HTTP/1.1). A one-shot body crosses only if no octet was taken from it, which for a ready stream means it usually fails. The driver marks the origin also when no request fails.
- **The mark** is a set in the pool, apart from the origins it forgets, of at most 4,096 keys. When one more key asks, every key of that client is HTTP/1.1 from then on: nothing is forgotten and memory is bounded.
- **More connections.** One more only when all streams of the others are in use and each of them has had its server's `SETTINGS`; it assumes their smallest limit until its own, or the refused requests would use up their two resends. A further connection that cannot be opened fails no request; none is tried for 1 s. While one is being opened, the requests behind it wait for it, also if a stream frees meanwhile. The cap does not spread load while streams are free.
- **The default client** (reqwest) accepts both options and logs a warning if either is set: the plan says nothing about it.
- **`fsfast-http-proto`:** `Connection` gained `http1_required`, `settled` and `assume_max_streams`.
- **Not run:** service-backed suites, L5, macOS, Windows, a real server that sends the code. Nothing was measured; the probe is one comparison per stream opened and is off.

**Step 3.4g, foreign servers, done in part 2026-12-25.** Group L in `fsfast-http-transport/tests/web/` (and a line in `tests/live_https.rs`), gated on `FSFAST_TEST_WEB_*`; run log `docs/dev/http-web-servers-run.md`. The rest of 3.4g (group N, netem, real services, windows) is not part of this.

- **Run, under `native` and reqwest:** L1 (nginx), L2 (Caddy), L3 (nghttpd), L5 with squid and Envoy (`CONNECT` over HTTP/1.1 and forwarding), L6 (curl), L9. All pass; nothing in `src` changed.
- **Images.** On 2026-12-25 the owner allowed Canonical's `ubuntu/squid` and Ubuntu's nghttp2 package (O17). J11 and L5 over HTTP/2 wait for 3.6.
- **A bug of nghttpd's.** Over TLS it leaves the end of an upload unread when its last record is longer than 8 KiB; with windows of 16 KiB the upload then hangs, with either client. The upload test therefore uses its clear-text port (details in the run log).
- **Differences found.** reqwest against nginx's `keepalive_requests` (HTTP/2, 32 reads or 16 uploads at a time): 1 to 13 requests of a run fail as "connection closed" with `max_retries=0`, where ours sends them again; the tests print and accept exactly this for reqwest. A refused `CONNECT` names its status only in ours.
- **Differs from the table.** Caddy takes no WebDAV PUT without a plugin: uploads are echoed back by it. Its "GOAWAY" is its idle timeout, set to 2 s. Only what a server says about the connection (added response fields) shows GOAWAY and stream limits; frames are not inspected.
- **Script:** nginx names the connection and its request number, serves `/chunked/` and `/echo-proxy-auth`; Caddy has the idle timeout, the connection's port, `/echo-body` and `/chunked/`; nghttpd gets `--echo-upload -w 14 -W 16 -m 8`, on one port with TLS and one without.

Order inside 3.4: a, b, c can be written in parallel (they share only `validate`); d needs all three.

**Step 3.4g, simulation, done 2026-12-25.** Group N: the worlds `http`, `http-octets` and `http-timers` (`crates/fsfast-sim`, `docs/dst/simulator.md`) and `tests/http_world.rs`. The transport has a `sim` feature with the builder methods of 7.13 (`resolver`, `dialer`, `environment_vars`) and counters for the oracles. What differs from the text above, and what was not done:

- `forgecheck.deps` gains `hyper`, `hyper-util` and `http-body-util` as direct normal lines of `fsfast-sim` (the dst binary serves the worlds); no new package. The step names no such line.
- Found: the pool and the HTTP/2 task walked `HashMap`s with a random key, so the order of closes and wakes differed between runs of a seed (N1, `http` seed 7 with two origins). Now a fixed hasher; `ledger_http1` and `ledger_http2` pass unchanged.
- Accepted by the oracle, beyond "something was lost": a `read_timeout` on a link both delayed and fragmented; `REFUSED_STREAM` for a one-shot body sent before the server's `SETTINGS` allow one stream (133 of 23,087 seeds).
- The servers' window is never below 65,535: `h2` 0.4.20 (hyper's server, and reqwest's client) sends no `WINDOW_UPDATE` when shrinking its window frees capacity, and an upload stalls until the timeout (22 of 3,000 seeds with 1,024; none with `h2` 0.4.21). Updating `h2` is left to a change of its own.
- Not simulated: TLS, so no `CONNECT` tunnel.

**Specification rows of the client, done 2026-12-25.** The rows of RFC 9110, 9112 and 7617 that were still `planned` were read against the code; most tests are in `wire/native/tests_semantics.rs` (the grammar and the exact fields of every request the client makes, every status from 200 to 599, what is repeated, what is ignored, what is logged). Changed because the code did not comply:

- A `TRACE` with content or credentials, and an `OPTIONS` with content but no valid `Content-Type`, are refused before anything is dialled (RFC 9110, 9.3.8 and 9.3.7; native client only).
- A URL with an empty host (`http:///path`) is refused, and a `Location` like it is not followed: the `url` crate took the first path segment as the host (4.2.1). For the caller's URL this holds under either client, but not for `Request::from_url`, which S3, GCS and Azure use.
- A refused certificate is logged as an error with host, port and reason (4.3.4; native client only).

What is kept as today, against the specification, is a `deviation` row with the test that pins it. Left `planned`: 67 rows of RFC 9110, all but 2.4:1 of a consumer named in the note; RFC 9113 8.5 (step 3.6) and 9.2.3:2 (needs a foreign server).

## 9. Performance

### 9.1 What "on par or better everywhere" means here

The owner's standing requirement, with the parent's definition of "not slower" (parent section 11): old and new run alternately in one session, at least ten runs each, on the machine named in the result; for every cell of 9.2 the new median is within 3 % of the old one, or within the spread two builds of the old code show against each other in that session if that is larger. "Everywhere" means every cell, and three measures per cell: throughput or operations per second, CPU seconds per GiB or per 1,000 operations, and peak RSS. Request counts must be equal (they are the ledger's and `stats()`'s).

"Old" is the same commit with `FSFAST_HTTP_CLIENT=reqwest`, so the comparison isolates the client.

### 9.2 Cells

Backends and protocols: `fsfast-http` over HTTP/1.1 and HTTP/2 (nginx with TLS), S3 over HTTP/1.1 (RustFS; `http2=false` is S3's default), GCS over HTTP/2 and with `http2=false`, Azure over HTTP/2 and with `http2=false` (both behind the TLS front of step 3.1).

Workloads: W1 to W8 of `bench/benchcfg.py` (`docs/BENCHMARKS.md`, "Method"), plus three that isolate the client: **cold start** (a new filesystem object, 64 small reads at once: handshakes and the pool's first burst), **many small requests on warm connections** (10,000 x 1 KiB GET at concurrency 64: per-request overhead), **one large stream** (a 4 GiB download and upload on one connection: copies and flow control).

Environments: loopback; `bench/netem` profiles `rtt20-1g` and `rtt80-100m` (the two reference points of PLAN 4.9) for every HTTP/2 and HTTP/1.1 cell, and **`rtt80-1g`** (`bench/netem/profiles.toml:60-63`) for "one large stream" and for W1 over HTTP/2, because that is the only profile of the three where a receive window can bind (7.7); the real service for S3 and GCS (parent E3), and Azure when its credentials are there (O8). Netem needs Linux and root; where it runs is decision O15.

A cell that did not run is not a pass. For each netem and real-service cell, X10 asks for the result or the owner's written waiver for that cell.

Implementations in every table, as CLAUDE.md requires: fsfast with reqwest, fsfast with the native client, the reference (aiohttp, s3fs, gcsfs, adlfs) and the strongest real competitor that `bench/run.py` has for the target, which its report names per workload ("Against the fastest competitor"): among obstore, OpenDAL and s5cmd for S3, obstore and OpenDAL for GCS and Azure, obstore and curl for http. Where the native client is slower than a competitor, the result says so and `docs/PLAN.md` gets the note CLAUDE.md asks for, whether or not reqwest was slower too.

Micro-measurements, reported but not part of the gate: the allocation rows of section 5. Timings per parsed head, HPACK block and DATA frame against `httparse` and h2 with criterion are deferred to after 3.5 (1.1).

### 9.3 What a loopback number may be used for

Loopback measures CPU and request overhead. A statement about a cloud backend cites the netem profile or the real run and says which (CLAUDE.md, "Benchmarks"). HTTP/2 flow control in particular is decided under netem and against real GCS, not on loopback, where windows never fill; until those runs exist (step 3.4g) the windows are the starting values of 7.7 and no claim is made about them.

### 9.4 If a cell is slower

1. The step does not merge as "done". The cell, both medians and the spread go into the pull request.
2. One round of work: a profile of the cell (`perf` or a flamegraph, `py-spy --native` from Python), a change, a new measurement.
3. If it is still slower, the effort stops and goes to the owner (parent "Stop" rule), with the cell, the profile and the options: accept with a line in `docs/BENCHMARKS.md` and a note in `docs/PLAN.md`; keep reqwest as the default for that backend or protocol; or the fallback of O10.

### 9.5 Baselines still owed

The setup of step 3.1 is built (`bench/README.md`: "HTTP/2 and TLS", "Old against new"); its measurements are not taken. On 2026-12-23 **every cell is owed**; what has run so far were smoke tests at reduced size on a busy machine, and none of them is a result. A line goes when its table is in `docs/BENCHMARKS.md`. Step 3.1 is not done while a loopback line is here, and X10 cannot be met while any line is.

| Environment | Targets | Cells | Waits for |
|---|---|---|---|
| loopback | `http-h1`, `http-h2`, `s3`, `gcs-h1`, `gcs-h2`, `azure-h1`, `azure-h2` | W1 to W8 where the target has them, C1 to C4 | a quiet machine with the emulators, two builds, obstore, OpenDAL and s5cmd |
| netem `rtt20-1g` | the same seven | the same | a run of `.github/workflows/bench-http-client.yml` (O15), once with `workloads=cells`, once with `all` |
| netem `rtt80-100m` | the same seven | the same | the same |
| netem `rtt80-1g` | the same seven for C3 and C4; `http-h2`, `gcs-h2`, `azure-h2` for W1 | C3, C4, W1 | the same, with `workloads=C3`, `C4` and `W1` |
| real S3 | `s3` (HTTP/1.1) | W1 to W8, C1 to C4 | the owner's credentials and transfer cap (O8) |
| real GCS | `gcs-h1`, `gcs-h2` | the same | the same |
| real Azure | `azure-h1`, `azure-h2` | the same | the same, if Azure is included (O8) |

The size of C3 and C4 is 4 GiB (9.2). At 100 Mbit/s one such stream takes about six minutes (calculated, not measured), so ten runs of two arms do not fit in a hosted runner's six hours. The workflow defaults to 256 MiB; a baseline at another size than 4 GiB says so and needs the owner's agreement for X10.

fsfast's C3 is a sequence of 64 MiB ranged GETs and not one GET: its download holds each request in memory (`crates/fsfast-http/src/lib.rs`, `download`). Both clients do the same, so the comparison of 9.1 holds; the row against a competitor compares it with one GET.

## 10. Risks

| Risk | What is done |
|---|---|
| We maintain the security of our own HTTP/2: an advisory against h2 or hyper no longer means a fix arrives with an update (parent 7.3) | Every peer-controlled quantity has a limit, a row, a test and a fuzz target (7.8, group I, group M) before the code is reachable; hyper and h2 stay as test peers (D4); h2 and hyper stay in `Cargo.lock` as dev-dependencies, so `cargo audit` and `cargo deny` (`.github/workflows/supply-chain.yml`) still report their advisories: each such report is the trigger to check our own code for the same fault, and the person of O11 also reads the advisories of nghttp2 and Go's `x/net/http2`, which no tool reports to us |
| A parser bug that reqwest did not have | Fuzz targets with differential oracles; K2; the I/O-free cores take the workspace lints (no `unwrap`, no panicking index) |
| Real cloud endpoints behave in ways no emulator does (S3's `Connection: close` after an error, GCS's GOAWAY after a fixed number of requests or minutes, Azure's limits on streams) | L8, a run of the conformance suites and the benchmark against the real services before the default changes; credentials come from 2026-12-23 (O8), and without the runs of X10 and X12 the default does not change. One release with the old client selectable (3.5a) |
| Middleboxes and corporate proxies: TLS interception, proxies that answer CONNECT with HTTP/1.0, add headers or fold lines, or require NTLM or Negotiate (which we, like reqwest, do not speak) | `live_https.rs` through this environment's own proxy (L9); squid and an HTTP/2 proxy (L5); HTTP/2 to a proxy off by default (O6); the lenient parsing RFC 9112 allows a client (bare LF, obs-fold) is implemented and tested (C4, which now names bare LF) rather than refused; the variable that selects reqwest for one release |
| Slower than reqwest somewhere | Section 9; reqwest stays the default until every cell passes; the stop rule |
| The fixed flow-control windows are worse than hyper's adaptive ones on some path | The starting value equals hyper's ceiling (7.7); measured in 3.4g under `rtt80-1g` and `rtt20-1g` and against real GCS; an estimate from PING round trips is the second design, built only if a cell requires it |
| The idle timeout changes behaviour for slow uploads | The eleven tests of `faults.rs` unedited and their paused-clock twins (F7); `TAIL` unchanged; the floor re-measured (7.10) |
| The effort is larger than the parent's estimate (section 13) | Small steps behind the variable of section 8; 3.3 has an exit of its own; O10 names the fallback |
| Tier 2 lands in the middle and touches the same files (`futures`, `parking_lot`, `tracing`) | New code uses std's `Future` and `poll_fn`, `fsfast_core::task` and its own small bounded queue, and needs none of the three, except `futures::Stream` at the two public boundaries of 7.2 |
| Platform differences (Windows sockets, macOS trust store) | `fsfast-http-proto` is in the gate's Windows check; the transport's tests run in CI's `os-tests` on the three systems with both clients; no errno or socket constant is written out (CLAUDE.md, "Operating systems") |
| A user depends on something reqwest did that nobody listed | A4, A5 and K2 exist to find those before users do; the review found thirteen such behaviours (2.3, section 17 finding 6), which says the list is still not complete; the changelog lists the known differences of 7.11 and whatever O16 and O18 decide |
| The foreign-server tests and the netem cells exist and never run | X14 and X10 require the run logs, or the owner's waiver per cell |
| CI time doubles while two clients are tested | Only the five crates on Linux and two crates in `os-tests` run twice (section 8); measured in 3.3a |

## 11. Exit criteria

Each is a command or a number, reported as met or not met with the output. A cell, a test or a run that did not happen is "not met", unless the owner has waived that one item in writing; a waiver is recorded in this file with its date and names the cell or test.

| | Criterion | How it is checked |
|---|---|---|
| X1 | reqwest, hyper, hyper-util, h2, http, tower, tower-http are not reachable from a non-test crate by a normal or build edge (`http` is excepted if O13 keeps it) | `cargo tree -p fsfast-py -e normal,build -i <crate>` and the same for `fsfast-cli` print "did not match any packages" for each; `scripts/forgecheck.sh deps check` passes with the lines of 3.5b removed |
| X2 | Package count, measured: at most **218** for all platforms and **176** on Linux x86-64. That is the 213 and 171 measured on 2026-12-22 for today's graph without reqwest (2.1), plus a margin of 5 for packages a step adds on purpose, each a named line in `forgecheck.deps`. The parent's recounted E3 (265 and 210) is no test: today's tree, with reqwest in it, has 252 and 209 | `python3 scripts/package-count.py` (written in step 3.0): the closure over normal and build edges from `fsfast-py` and `fsfast-cli` in the output of `cargo metadata --locked --offline --format-version 1`, and of the same with `--filter-platform x86_64-unknown-linux-gnu`, workspace members not counted (the numbers of 2026-12-22 come from the same closure, run from a scratch script in the worktree of this plan). The wheel sizes of section 8 are reported with it |
| X3 | ADR-0005 exists and ADR-0002 says "superseded"; `docs/PLAN.md` 4.8 and `docs/DST_PLAN.md` section 5 describe the client that ships | `grep -n "superseded" docs/adr/0002-http-client.md` |
| X4 | Every existing integration and unit test of `fsfast-http-transport`, `fsfast-http`, `fsfast-s3`, `fsfast-gcs`, `fsfast-azure` passes with the native client, unedited except for imports and the tests named in section 4, group O | `git diff --stat <base> -- 'crates/fsfast-*/tests'` lists only named files; `scripts/gate.sh` on the five crates; the wire assertion of K3 |
| X5 | The emulator suites and the Python suites pass with the native client | `eval "$(scripts/test-services.sh env)"` then the gate and `pytest` |
| X6 | No `planned` row is left in RFC 9112, RFC 9113, RFC 7541, RFC 7617, RFC 8305, and none in the sections of RFC 9110 that section 3.3 assigns; each is `tested`, `not-applicable` or `deviation`. If O14 puts step 3.6 after 3.5b, the 12 rows of RFC 9113 8.5 are excepted until 3.6 and named | `grep -c $'\tplanned\t' spec-coverage/RFC9113.tsv` and the others print 0 (or 12); `scripts/forgecheck.sh spec check` passes |
| X7 | Every test of section 4 exists and carries the ID of this plan in a comment | `grep -rhoE "plan: [A-N][0-9]+" crates fuzz \| sort -u \| wc -l` equals the number of IDs in section 4. This proves existence only; X14 proves that the gated ones ran |
| X8 | Eight fuzz targets exist, replay in the gate, and each has run for at least one hour without a crash, a timeout or an allocation above budget in the code under test. The nightly schedule gives 180 s per target (`.github/workflows/fuzz.yml:16, 79`) and is not that run. The targets are four groups of two in the workflow's matrix (`http1-parse`: `h1_response`, `h1_body`; `http-fields`: `http_fields`, `no_proxy`; `hpack`: `hpack_decode`, `hpack_roundtrip`; `h2`: `h2_frames`, `h2_conn`), and the hour is a `workflow_dispatch` of `fuzz.yml` with `seconds=3600`: `fuzz/run.sh -t 3600 -p 2` runs a group's two targets side by side, one hour per group plus the build, inside the job's `timeout-minutes: 120`. (One group of eight would need four hours. The build time on the runner is not measured; a group that does not fit is dispatched per target with the `targets` input) | `cargo test -p fsfast-fuzz-targets`; the URL and the summary of that dispatched run |
| X9 | The existing ledger rows of section 5 are unchanged and the new rows exist and pass | `git diff <base> -- docs/resource-ledger.tsv` shows additions only; the gate |
| X10 | Every cell of 9.2 is "not slower" in the three measures: all loopback cells; the netem cells (`rtt20-1g`, `rtt80-100m`, and `rtt80-1g` for "one large stream" and W1 over HTTP/2); real S3 and real GCS. A netem or real-service cell without a result needs the owner's written waiver **for that cell**; a reason alone does not meet the criterion | The tables in `docs/BENCHMARKS.md`, each with machine, profile, runs and date; the waivers in this file |
| X11 | Group N passes for the swarm seed budget, and a seed gives the same trace hash twice | `cargo test -p fsfast-sim` with the budget of `docs/dst` |
| X12 | The conformance suites of S3 and GCS passed against the real services with the native client (L8), recorded with date, commit and request counts; Azure too, or the owner's waiver for Azure | `docs/dev/real-cloud-tests.md`, "Found on the real services"; `docs/BENCHMARKS.md` |
| X13 | `fsfast-http-proto` has no `unsafe`, no normal dependency but `bytes`, and takes the workspace lints | `grep -rn unsafe crates/fsfast-http-proto/src` is empty; `cargo tree -p fsfast-http-proto -e normal --depth 1` |
| X14 | The foreign-server tests ran against the native client: L1 to L3, L5 (the HTTP/2 proxy part with step 3.6), L6 and L9, none skipped | The log of one run, committed under `docs/dev/` with date, commit and the image digests: each test prints a line when it runs and another when it skips, and the log has no skip line for these IDs. Or the owner's waiver per ID |
| X15 | No allow-list narrows behaviour on its own: every entry of the K2 and H17 allow-lists cites a `deviation` row or a decided line of O16 or O18 | A test that parses both files and fails on an entry without such a reference |
| Stop | A step that misses its exit check after one further round stops and goes to the owner. After 3.3f and after 3.4d the loopback performance cells are a gate of their own, after 3.4g the netem and real-service cells (parent "Stop" rule) | |

## 12. Decisions

On 2026-12-22 the owner answered the first draft's twelve questions with "Go with your best recommendations", and said that credentials for real S3, GCS and Azure can be provided from 2026-12-23, not before. A decision is recorded as made where the recommendation the owner saw still stands on the facts. Where the review showed that the stated evidence was wrong, the corrected facts and the recommendation that follows from them are given and the owner confirmed it the same day by approving the plan with the recommendations (O2, O5, O9, O11, and the new O13 to O18). Still needed from the owner: the transfer cap of O8 and whether Azure is included.

| | Decision | Options | Status |
|---|---|---|---|
| O1 | A new crate `fsfast-http-proto` for the I/O-free cores and the value types | (a) new crate; (b) modules inside `fsfast-http-transport` | **Decided: (a).** One of the two reasons given was wrong (the fuzz targets already depend on the transport, `fuzz/targets/Cargo.toml:14-26`); the other stands: the cores are in the gate's Windows check and cannot name tokio. The precedent is `fsfast-ssh` and `fsfast-smb-proto` |
| O2 | HTTP/2 receive windows and when connection credit is returned | (a) fixed windows, both returned on consumption; (b) stream credit on consumption, connection credit on receipt: no stall by stopped readers, payload bound of open streams x stream window; (c) an estimate from PING round trips as hyper does today | **Decided 2026-12-22: (a), 16 MiB and 64 MiB as starting values.** The draft recommended (a) with 4 MiB per stream on the claim of 50 MiB/s at 80 ms. The rate is 25 MiB/s (7.7), a fifth of a 1 Gbit/s link and by the same arithmetic a quarter of hyper at its 16 MiB ceiling. New recommendation: (a) with **16 MiB per stream and 64 MiB per connection** as starting values; the bound of 7.7 is 128 MiB per connection, and 4 stopped readers stall a connection. The measurement of step 3.4g decides: one large stream and 16 parallel ranged reads under `rtt80-1g` and `rtt20-1g` and against real GCS, with 4, 8 and 16 MiB, against reqwest. The smallest window that is "not slower" in every cell is taken; if 16 MiB is slower than reqwest in a cell, (c) is built; (b) if the stall of J8 shows in a workload |
| O3 | The first burst to an HTTPS origin whose protocol is unknown | (a) wait for the first handshake, then share it (HTTP/2) or open the rest (HTTP/1.1); (b) open several at once and close the surplus if it is HTTP/2 | **Decided: (a)**; (b) only if the cold-start cell is slower than reqwest. **It was, so (b) is built (2026-12-25):** 64 requests on a cold pool to an HTTPS server that speaks only HTTP/1.1, 10 runs each on three netem profiles, the native client under (a) one round trip slower than reqwest (-10.7, -11.9 and -12.1 %). On the paused clock, with 100 ms per handshake and per answer, the burst took 304 ms under (a) and takes 202 ms under (b), as one request alone does (`wire/native/tests_h2.rs`). The netem cells have not been run again with (b) |
| O4 | More than one HTTP/2 connection per origin | (a) built, default 1, raised by `http2_connections` (PLAN 4.9's name); (b) default above 1; (c) opened automatically when all streams are in use | **Decided: (a).** The tuner's use of the knob is a later plan |
| O5 | The PING probe | (a) on by default: with the first request after 10 s idle, 10 s timeout; (b) built and off by default (reqwest sends none today) | **Decided 2026-12-22: (b), built and off.** The draft recommended (a) "on condition that the real-service runs of L8 show no penalty", which without those runs is (b); and its benefit was overstated: with today's socket options the kernel ends a dead connection after 30 to 60 s, not after the 120 s read timeout (2.3). New recommendation: **(b)**, and on by default only after the runs of L8 show no penalty on any of the three clouds and a measured gain |
| O6 | HTTP/2 to a proxy | (a) built, and used when an `https://` proxy selects `h2`; (b) built, off unless an option asks for it | **Decided: (b).** When it is built: O14 |
| O7 | Redirect behaviour where the RFC and reqwest differ on the wire (resend content on 301/302 for PUT and DELETE; remove seven content fields on a method change, not four) | (a) as reqwest today; (b) as RFC 9110 15.4 | **Decided: (a)** for the migration; RFC9110:15.4:14 becomes a `deviation` row (3.2); (b) is a separate change after 3.5b |
| O8 | Runs against real S3, GCS and Azure | | **Decided: the owner provides credentials from 2026-12-23.** Waiting for them: the real-service baselines of step 3.1; in step 3.4g the runs of L8, the real cells of X10, X12, and the confirmation of O2 and O5; and so step 3.5a. Not waiting: steps 3.0, 3.2 to 3.4f, and 3.1's loopback and netem baselines. Still needed with the credentials: a transfer cap for `bench/run.py` and whether an Azure account is included (X12 takes a waiver for Azure otherwise) |
| O9 | reqwest after 3.5b | (a) gone from the workspace; hyper, h2 and axum stay as test peers (D4); (b) reqwest kept as a dev-dependency for K2 and F11 | **Decided 2026-12-22: (a).** The draft said (b) "keeps 98 packages in the lockfile for one test". Measured: removing reqwest takes 10 packages out of the lockfile (419 to 409: `hyper-rustls`, `quinn` and its two, `lru-slab`, `rand_pcg`, `rustc-hash`, `tinyvec`, `wasm-streams`, `reqwest`), none of them shipped either way. The recommendation stays **(a)**, for another reason: by 3.5b what reqwest did is written out (the transcripts of A4, the table of 7.9, the results of A5), and a kept reqwest would also need `wire/legacy` kept as test code. (b) is cheap if the owner wants a living oracle |
| O10 | The fallback if HTTP/2 (3.4) misses its exit while HTTP/1.1 (3.3) has met its own | (a) stop and keep reqwest for everything; (b) ship the native client for `http2=false` (S3 and its credential clients) and keep reqwest for the rest; (c) the `h2` crate under our HTTP/1.1 client and pool, against D3 | **Decided: only if it happens.** (b) stays possible: the choice is made in one place when a client is built, and a rule "native when `http2=false`" there is a few lines (an estimate). The draft's "by construction (the client is chosen per `HttpConfig`)" no longer holds with the environment variable |
| O11 | Who follows the advisories of the HTTP/2 implementations we no longer inherit fixes from | A named person or a scheduled task | **Decided 2026-12-22: the owner**, with a line in `docs/dev` saying where the list is. `cargo audit` on h2 and hyper, which stay as dev-dependencies, is the cheap trigger (section 10) |
| O12 | The static table and the Huffman code of RFC 7541 as one row and one test each that read the table from the specification text, instead of 318 rows | (a) as proposed; (b) a row per entry | **Decided: (a)** |
| O13 | **New.** The value types | (a) our own (step 3.2), as E3 is written; (b) keep the `http` crate's types as a direct dependency for good; (c) keep them "for now", as D6 did with `url`, and replace them after 3.5 | **Decided 2026-12-22: (a).** (b) and (c) save step 3.2, group B, the fuzz target `http_fields`, the conversion at the `wire/legacy` boundary, the one breaking change of 7.2 for code outside the workspace, and an estimated 1,500 to 2,500 lines of source with their tests. They cost: E3 and X1 change by one name; `http` and `itoa` stay in the shipped graph (`bytes` is there already), about 215 and 173 packages instead of 213 and 171 (an estimate); the rules that decide which header names and values may go on the wire stay in a crate we do not test. Recommendation: **(a)**, because E3 names `http` and the goal of the parent (E4) is a direct-dependency list without it; (c) if the owner wants the smaller tier 3 |
| O14 | **New.** When CONNECT over HTTP/2 to a proxy is built | (a) before the default changes (the draft's 3.4f); (b) as step 3.6, after 3.5a and before the tier is reported closed; (c) in a later plan | **Decided 2026-12-22: (b), step 3.6.** It is off by default (O6), E3 does not need it, reqwest cannot do it today, and its only foreign peer is the least available test service (an HTTP/2 proxy image, O17). D10 says it is "not left out", which (b) keeps. Recommendation: **(b)**. The three items of step 3.4e stay before 3.5a: they are tested on the I/O-free core and need no service |
| O15 | **New.** Where the netem cells run. They need Linux and root; the planning host is macOS | (a) a `workflow_dispatch` job on GitHub's `ubuntu-latest`, as `.github/workflows/bench-competitors.yml` already runs `bench/netem` with `sudo`; (b) a Linux machine of the owner's with root (whether the "4 cores, 15 GB" machine of CLAUDE.md is one is not known); (c) a rented machine | **Decided 2026-12-22: (a).** Recommendation: **(a)**, with old and new alternating for at least ten runs each as 9.1 says. Shared runners are noisy, so the "spread of two builds of the old code" of 9.1 will be wide; a cell whose spread exceeds 10 % is reported as inconclusive and is repeated on (b) or waived by the owner (X10). No venue other than (a) is known |
| O16 | **New.** Input accepted today that the rows or the first draft would refuse. D6 says behaviour does not get narrower; the allow-list of K2 must not decide this (X15) | Per line: as today, or refuse (a `deviation` or `tested` row with the evidence) | **Decided 2026-12-22: lines 1 to 4 are refused, lines 5 to 13 stay as today, except line 8, where an upload that would lose its body is refused.** **Today, observed in step 3.0 (A5, A7):** (1), (2), (3) refused already (`ConnectionFailed`, "connection error", retryable), except that (3) equal values, `2, 2` or two lines, are taken as one; (4) the response is delivered, the octets after it are dropped and the connection is not used again (octets that arrive later on an idle connection were not tried); (5) refused already: HTTP/1.2, HTTP/2.0, `http/1.1`, `ICY`, two and four digits, and 099; 600 to 999 are accepted as error statuses; (6) read to the close, and a `Content-Length` next to it is ignored; (7) de-chunked and delivered still coded; (8) sent chunked as HTTP/1.1 if the HTTP/1.0 response closed its connection, but on a kept-alive HTTP/1.0 connection the body was silently lost and the upload reported as done (2.3). **Decided 2026-12-22: such an upload is refused, by today's client and by ours** (`Unsupported`, not retried, before anything is sent; today's client also refuses to report success when reqwest followed the HTTP/1.0 response itself and the body was never read); (9) an error already, `ConnectionFailed`, "connection lost while reading the response body", retryable; (10) returned to the caller as status 101 without a body, connection not used again; (11) no limit found, 1,000 were skipped; (12) **still not observed**, except that a response without `:status` fails its request and is reset with PROTOCOL_ERROR; (13) today is narrower than the proposal: six CONTINUATION frames, and a decoded list below 16,384 octets. Recommendation: refuse where RFC 9112 gives the recipient a MUST and the shape is a smuggling vector (lines 1 to 4); stay as today elsewhere. The lines: (1) whitespace between field name and colon (RFC9112:5.1:2); (2) a bare CR in a field value (RFC9112:2.2:5); (3) `Content-Length` that is not 1*DIGIT, or a list of differing values (RFC9112:6.3:12, 6.3:13, 6.3:17); (4) octets after a complete response on a connection (RFC9112:9.2:5); (5) a status line with a version other than HTTP/1.0 and HTTP/1.1, or a status of other than three digits; (6) a final transfer coding other than chunked: read to the close as today, or refuse as the old note of RFC9112:6.3:10 said; (7) `Transfer-Encoding: gzip, chunked`: de-chunk and deliver, or refuse (parent section 14, "refusing transfer codings other than chunked"); (8) a chunked request to an origin that answered HTTP/1.0 (RFC9112:6.1:12); (9) a close-delimited body over TLS without `close_notify` as an error (RFC9112:9.8:5); (10) a 101 response as an error; (11) more than 16 responses of class 1xx; (12) HTTP/2 responses H11 calls malformed, where h2 accepts them today; (13) a compressed field block above 262,144 octets or 64 CONTINUATION frames, if A7 shows today's client accepts more; (14) **added by step 3.2 (2026-12-23), not among the lines decided on 2026-12-22:** an HTTP/2 response field whose name holds a `"`. HTTP/2's minimal check allows it (RFC 9113 8.2.1) and the `http` crate takes it, but it is no token (RFC9110:5.1:1) and our `HeaderName` refuses it. Before 3.2 the field was delivered; now: field left out, request succeeds (`tests/baseline/fields.rs`). **Accepted by the owner 2026-12-25** |
| O17 | **New.** Downloads | (a) allowed: the container images of group L (nginx, Caddy, nghttp2's nghttpd, squid, nghttpx or Envoy), pinned by digest in `scripts/test-services.sh`, and the `hpack-test-case` corpus, committed with its licence; (b) not allowed | **Decided 2026-12-22: (a).** Recommendation: **(a)**. Without the images X14 cannot be met and needs a waiver per test; then the foreign peers are hyper and h2 (L4, H17) and curl (G10, L6) only. Without the corpus G11 is dropped and G10 stays |
| O18 | **New.** Error classes that the first draft, or the parent's section 14, would change | (a) as today (7.9 rows 1 to 9); (b) a malformed response or an exceeded limit becomes `Protocol`, not retryable (row 8a); (c) a refusal that outlives the two resends is retried by the engine for any method and counted (row 8b); (d) a 407 from a proxy gets an error kind of its own (parent section 14) | **Decided 2026-12-22: (a) until 3.5b.** Recommendation: **(a)** until 3.5b, so that F11 and K2 compare like with like; (b) to (d) are changes of their own afterwards, each with its changelog line |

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
Not estimated again after the review: the revision adds tests (A8 to A12, E10 to E13, F12, the twins of F7, G10, G11, H17, I11 to I13, J13, J14), the buffer accounting of 7.7, the resend of 7.4 and the simulator adapter (100 to 150 lines), and removes the direct `range_into` path and the criterion benchmarks. With O13 (b) or (c) the first row of the table falls away.

## 14. Where this plan differs from the parent

1. **`Url` is not replaced.** Parent step 3.2 lists `Url` among "our own types" and says "URL parsing is RFC 3986 with D6". D6 of 2026-12-22 keeps `url` and `idna` for now and E3 was edited to match, so the transport takes `url` as a direct dependency (a `forgecheck.deps` line named by step 3.2) and writes no parser.
2. **A new crate**, `fsfast-http-proto` (O1). The parent places the client "behind the existing `Client` wrapper" and does not say where the cores live.
3. **Step 3.0** is the parent's "Tier 3 starts by adding both tests against the current client", made a step with an exit, and widened by the transcripts, the baselines A5 to A12 and the server group.
4. **Steps 3.3 and 3.4 are split** into 3.3a to 3.3f and 3.4a to 3.4g, and CONNECT over HTTP/2 becomes step 3.6 after the default has changed, if O14 says so (D10: "not left out").
5. **Row notes** that D10 overruled, and four that contradicted their own quote, today's limits or O7, are corrected (section 3.2).
6. **Ledger rows:** the parent's four tier-3 rows are kept; eight are added (section 5), among them the WINDOW_UPDATE row parent section 14 asks for.
7. **The parent's HTTP/2 estimate** is too low by this plan's count (section 13).
8. **Step 3.5 and `futures`:** the parent removes the transport's `futures` line in 3.5. That needs parent step 2.2 first; tier 2 has not started.
9. **E3's "under netem and against the real service" is kept in full** (X10, X12): a cell without a result needs the owner's waiver. Step 3.1 builds what is missing to measure it (HTTP/2 against the emulators, the `http` target under netem). Real S3 measures HTTP/1.1 only (S3's default is `http2=false`). The first draft let "could not run, with the reason" meet the criterion, which weakened E3 without saying so.
10. **The package limit is lower than the parent's.** The recounted E3 (265 and 210) was a sum made while russh was in the graph and is met by today's tree; X2 uses 218 and 176 from the measured graph.
11. **The client is chosen by an environment variable, not by an option.** Parent step 3.3 says "selectable by an option so both run the same tests"; a storage option that is removed again would become an error for its users (section 8).
12. **The two retry classes of parent section 14** ("not processed" retried for any method) are met inside the wire, by the same two immediate resends reqwest makes today, and not by the engine; nothing is counted that is not counted today (7.9). Changing that is O18.
13. **Parent section 14, "HTTP/1.1 items with no step":** each now has a test (F8, C10, C12 to C14, E8, A2). Three of them narrow or change today's behaviour and are therefore not done without a decision: refusing transfer codings other than chunked and chunked requests only to known HTTP/1.1 servers (O16), a 407 with a kind of its own (O18).
14. **`DST_PLAN.md` section 5** decided to compose hyper-util and "not write its own redirect loop or proxy logic". D3 supersedes it; the section is rewritten in 3.5b and its `Wire` trait is this plan's `wire` seam.
15. **No limit is wider than today's** (the first draft widened the HTTP/2 header list to 256 KiB), and none is narrower except by a decided line of O16.
16. **Parent step 3.1's real-service baselines** start on 2026-12-23 (O8); no step before 3.4g waits for them.

## 15. To verify

Settled by the review and removed from this list: h2's `fuzz_bridge` is not an HPACK oracle (group M); hyper's adaptive window starts at 65,535 (7.7); what today's client does with a 3xx without `Location`, a stream body on 307 and 308, a redirect to another scheme (2.3; A5 confirmed them by a run). Settled by step 3.0: an explicit `socks5://` proxy URL (the review had it wrong), an `https://` proxy and its ALPN, `socks5://` in `ALL_PROXY`, transfer codings other than chunked, a bare LF, session resumption (2.3).

- That h2spec has no client mode, and whether a client conformance tool exists (group L). The review could not check it offline either.
- That rustls answers a TLS 1.2 renegotiation request without our code seeing it (the note of RFC9113:9.2.1:4 already asks).
- Go's client window sizes, cited in 7.7 from memory.
- That h2 returns stream credit when half a window is consumed; the comparison "100 MiB/s for hyper at 16 MiB" in 7.7 rests on it.
- That clones of a `rustls::ClientConfig` with another ALPN list share the session store (7.3).
- h2's limit on the compressed field block (7.8). Its limit on CONTINUATION frames is six (A7).
- That fake-gcs-server and Azurite work behind a TLS-terminating front without changes to the backends' endpoint options beyond `ca_bundle`.
- Whether any code outside the workspace uses the transport's Rust API (7.2).
- The build time of the fuzz job on the runner, on which the dispatch of X8 depends.
- The `src/client.rs` line numbers in 2.2 and 2.3: some are from an earlier state of the file (the builder starts at line 109, `Content-Length: 0` is set at 426-434, the request is sent at 449). Step 3.0 re-reads them; the three this revision added (402, 434, 449) were checked.
- Every "ours" value of 7.7 and 7.8 (the copy threshold, the buffer count, the allowance and what fills it): starting points, fixed by the step that tests them.

## 16. Could not determine

Now answered: credentials for the real services come from the owner from 2026-12-23 (O8); `bench/netem` has a venue, GitHub's Linux runners, where `bench-competitors.yml` already runs it (O15); hyper's adaptive window (7.7); h2's `fuzz_bridge` (group M).

- Whether a quiet Linux machine with root exists for the netem cells that come out inconclusive on a shared runner (O15).
- Whether a conformance tool for HTTP/2 **clients** can be run. `h2spec` is not installed and, as far as the planner and the reviewer know, tests servers only.
- Which images to use for nghttpd and squid: **answered 2026-12-25**, Canonical's `ubuntu/squid`, pinned by digest, and Ubuntu's nghttp2 package on the host. nginx, Caddy and Envoy (as the HTTP/2 proxy) are pinned in `scripts/test-services.sh`.
- Which competitor is the strongest per backend and workload today. `bench/run.py` reports it per run; this plan names the candidates and did not run the benchmark.
- Exact row counts per step for RFC 9110: its sections are shared between steps 3.2, 3.3b, 3.3d, 3.3e and 3.3f. Step 3.2 took 25 rows of sections 2, 5, 9.1 and 15 (24 `tested`, 1 `deviation`); the notes of the rows it left name their step. Section 3.3 gives counts per top-level section only.
- (Answered by step 3.2.) One existing test needed an edit beyond imports: `verify_signature` in `crates/fsfast-azure/tests/mock.rs` copies header fields from axum's map into a `Request` and now converts them.
- The CI minutes and the wheel size with two clients (section 8): measured in steps 3.3a and 3.3d, not estimated.
- Whether the tuner receives an error signal for the resends of J4 today (the review cites `src/client.rs:404-410`; not re-read). J4 asserts "no signal", and A7's run against reqwest shows whether that is today's behaviour.

## 17. Review (2026-12-22)

One independent review, by an agent that did not write the plan (phase gate, step 2). Its 12 findings are split here into their sub-items; each was checked against the tree or the registry before it was acted on. "Changed" names where; nothing was left as a correction appended after a wrong statement.

| # | Finding | What was done |
|---|---|---|
| 1a | X10 let "could not run, with the reason" pass for netem and the real services, against parent E3, and section 14 did not list it | Changed: X10 and X12 (results or the owner's waiver per cell), 9.2, 14 item 9 |
| 1b | X7 proves that tests exist, not that group L ran | Changed: X14 (run log, no skip line), X7's wording, group L's preamble |
| 1c | X2's 265 and 210 are met by today's tree with reqwest in it (252 and 209); about 213 and 171 after | Re-measured with `cargo metadata --locked --offline`: the same four numbers. Changed: 2.1, X2 (218 and 176), 14 item 10 |
| 1d | X8's hour per target does not fit the nightly job (180 s, two at a time, 120 minutes) | Changed: X8 names four groups of two and the `workflow_dispatch` with `seconds=3600` |
| 2a | 4 MiB at 80 ms is 25 MiB/s, not 50 | Changed: 7.7 (the rule and a table) |
| 2b | The gate cells were `rtt20-1g` and `rtt80-100m`; a window cannot bind at 100 Mbit/s | Changed: 9.2 adds `rtt80-1g` for the large-stream and W1 HTTP/2 cells |
| 2c | hyper's window starts at 65,535 and grows to 16 MiB; state the expected result before choosing O2 (a) | Changed: 7.7 (starting value 16 MiB, expected result stated as an estimate), O2 open |
| 3a | A slice pins its 256 KiB buffer, so the 7.7 "bound" was not one | Changed: 7.6 (copy below 4 KiB), 7.7 (count of buffers with queued slices, copy above 512), 7.8, test I11 |
| 3b | Unknown frame types had no limit, against the note of RFC9113:5.5:3 | Changed: 7.8 (in the no-work allowance), H15, test I12 |
| 3c | 1-octet DATA frames had no limit; h2 has one | Changed: 7.8 takes h2's rule as it is, a budget on frames that are queued unread (`counts.rs:120-143`), not a count of frames received; I5 |
| 3d | Our encoder's dynamic table had no cap | Changed: 7.8 (min(server's value, 4,096), which RFC7541:4.2:2's note already said), test I13 |
| 3e | `CountingAllocator` cannot measure bytes; eleven or more binaries | Changed: section 4 rules (the fuzz targets' per-thread measuring allocator moves to the testkit; one `tests/bounds.rs` per crate), D1, group I, step 3.0 |
| 4a | The 1,024 allowance was a lifetime count and would end a healthy connection after 1,024 uploads with a late WINDOW_UPDATE | Changed: 7.8, an allowance filled again by completed responses and delivered DATA. The reviewer's "exempt WINDOW_UPDATE and RST_STREAM on recently closed streams" was not taken as written: an exempt class is an unlimited one; the refill gives the same result for healthy traffic |
| 4b | "50 RST_STREAM" cited the wrong h2 constant; today's value is 1,024 | Changed: 7.8 (1,024 over the connection's life, as h2: verified that it is never decremented), 2.3, A7 |
| 4c | I5 would pass on the wrong design | Changed: I5 adds 10,000 uploads with late WINDOW_UPDATE and RST_STREAM, and promptly read small frames |
| 5a | "Malformed response is `Protocol`, not retried" contradicts today (`ConnectionFailed`, "connection error", retried) and F11 | Changed: 7.9 row 8 as today; the change is row 8a, decision O18 |
| 5b | 7.8 said over-limit heads are `Protocol`, 7.9 put limits under "connection lost" | Changed: one table in 7.9; 7.8 refers to it |
| 5c | Any `rustls::Error`, also in mid-body, is "TLS handshake failed" and not retried today | Changed: 7.9 row 3 |
| 6a | `TCP_USER_TIMEOUT` 30 s, keepalive interval 15 s and 3 probes were dropped; no `socket2` line | Changed: 2.3, 7.3, test E10, step 3.3c names `socket2`; J6's "fails if" and O5 corrected |
| 6b | hyper-util resends unstarted requests on a reused connection, outside the engine | Changed: 2.3, 7.4, 7.9, tests A8 and F12, a ledger row |
| 6c | reqwest retries GOAWAY(NO_ERROR) and REFUSED_STREAM twice, at once, uncounted; the plan added backoff and a tuner signal | Changed: 2.3, 7.9, J4; 14 item 12. Whether the tuner gets a signal today was not re-read (section 16) |
| 6d | `SSL_CERT_FILE` and `SSL_CERT_DIR` are promised and read from the process environment; no mention, no test | Partly as stated: they are read by `rustls-native-certs` through `rustls-platform-verifier` on Unix other than Apple's and Android only, and the verifier is kept (D7), so the behaviour was not lost. Missing were the row, the test and the note on seam 6. Changed: 2.3, 2.4, 7.3, tests A9 and E11 |
| 6e | `REQUEST_METHOD` makes hyper-util ignore `HTTP_PROXY` | Changed: 2.3, E7, 7.3. The code goes further than the review says: under CGI no proxy variable is used (`matcher.rs:305-311`) |
| 6f | Bare LF is accepted today and by row RFC9112:2.2:3; C4 did not contain it | Changed: C4, 2.3, section 10 |
| 6g | HTTP/2 to the origin inside an HTTP/1.1 CONNECT tunnel had only the gated live test | Changed: 2.3, tests A10 and J13 |
| 6h | Prior knowledge on `https` offers `h2` alone today; E4 restricted prior knowledge to `http` | Changed: E4 and 7.3 keep today's behaviour, so there is no difference to list; A5 records the failure case |
| 6i | Chunked requests to an HTTP/1.0 server, 426, `Transfer-Encoding: gzip, chunked` had no test | Changed: C12, C13, C14; the two that would narrow are lines of O16 |
| 6j | Waiting requests had no timeout rule | Changed: 7.10 "Waiting", 2.3, tests A11 and J14. The citation is `src/client.rs:449` (`until_idle` around `send`), not `:397`; the permit wait at `:402` is not timed |
| 6k | The checkout probe must go through rustls; a raw peek would pass F1, F5, D2 | Changed: 7.4, test E13 |
| 6l | Resumption needs one shared configuration; J5's second ALPN list; no test | Changed: 7.3, tests A12 and E13 |
| 6m | IPv6 literals were touched only by E7 | Changed: 2.3, A4, test E12 |
| 6n | 2.2's method inventory was incomplete | Changed: 2.2 |
| 7a | The notes of RFC9112:6.3:10, RFC9112:7.1.1:4 and RFC9110:15.4:14 contradict C6, 7.8 and O7 and were not in 3.2's table | Changed: 3.2 (with the quote of 6.3:10 read in `specs/text/RFC9112.txt`), and RFC9112:6.1:12 added for the same reason |
| 7b | H5 would accept ENABLE_PUSH=1 | Changed: H5, with both sentences quoted from `specs/text/RFC9113.txt:1675-1686` |
| 7c | "A 308 without `Location` is returned untouched" is not a difference from reqwest | Changed: 7.11, 2.3 |
| 7d | Section 14 said one header list limit serves both protocols; 7.8 had two values | Changed: the widening is deferred (1.1), 7.8 has hyper's 16,384, 14 item 15 |
| 7e | K2's allow-list lets behaviour get narrower without the owner | Changed: K2, O16 (thirteen lines), X15 |
| 8a | F7's acceptance test sleeps real time and is tuned to hyper's buffers; `TAIL` was to shrink under it | Changed: F7 (b) paused-clock twins as the acceptance test; `TAIL` stays 6 MiB (7.10, 1.1) |
| 8b | H6 and `h2_conn` have only our own expectations | Changed: test H17 against `h2::client` over a duplex; the fuzz corpus is replayed through it |
| 8c | The `hpack_decode` differential through h2's `fuzz_bridge` is refuted | Changed: group M (a second decoder in the test, said to be weaker), G10 (curl with nghttp2, no download), G11 (corpus, needs O17) |
| 8d | `http1.concurrent_100.connects` = 64 is not deterministic | Changed: section 5 (limiter pinned, server holds responses until 64 connections) |
| 8e | The WINDOW_UPDATE count formula was wrong for unequal windows | Changed: section 5 (8 + 2 with the windows of 7.7) |
| 8f | The plan did not say where `FSFAST_HTTP_CLIENT` is read | Changed: K3, section 8 (when the client is built, into the snapshot) |
| 9a | 3.4d fixed the windows by a measurement that arrives in 3.4g | Changed: section 8 ("No step waits"), 7.7, 3.4d and 3.4g |
| 9b | O5's recommendation was in fact (b) | Changed: O5 open with (b), 7.12 |
| 9c | `Dial` takes a `SocketAddr`, the simulator's `Dialer` a host and port | Changed: 7.13 describes the adapter (`SimResolve`, `SimDial`) |
| 9d | The `http_client` storage option is added and removed; credential clients not mentioned | Changed: section 8, 7.2, section 1 (environment variable only; IMDS, STS and GCS metadata follow it) |
| 10a | O1's fuzz-target reason does not hold | Changed: O1, section 6, group M. The decision stands on the Windows check |
| 10b | O9's "98 packages" is 10 | Re-measured: 419 to 409. Changed: O9 (open, same recommendation for another reason), 2.1 |
| 10c | `cargo audit` still reports h2 and hyper as dev-dependencies | Changed: section 10, O11 |
| 10d | Missing options: keep the `http` crate's types; defer CONNECT over HTTP/2 | Changed: section 6, O13, O14, step 3.6 |
| 11a | `forgecheck.deps` lines the steps did not name | Changed: steps 3.2, 3.3b, 3.3c, 3.3f, 3.4c name them; `criterion` is not added (deferred) |
| 11b | CI: a second job and `os-tests` twice against a 90-minute limit | Changed: section 8 "CI" (two crates in `os-tests`, measured in 3.3a) |
| 11c | Wheel size with two clients | Changed: section 8 "Wheel size" (measured and reported, not estimated), X2 |
| 12a | `range_into` straight from the socket | Deferred: 1.1, 7.5 |
| 12b | 250 ms in place of 300 ms | Deferred: 1.1, 7.3, E1 |
| 12c | PING on by default | Changed: off (O5); built because of D10 (1.1) |
| 12d | The wider HTTP/2 header list | Deferred: 1.1, 7.8 |
| 12e | criterion micro-benchmarks | Deferred: 1.1, 9.2 |
| S1 | Settled: hyper's adaptive window starts at 65,535 | 7.7; removed from section 16 |
| S2 | Settled: `fuzz_bridge` is no oracle | Group M; removed from sections 15 and 16 |
| S3 | Settled: a 307 or 308 (and 301/302 on a non-POST) with a stream body returns the 3xx | 2.3, 7.11, A5 |
| S4 | Settled: a 3xx without `Location` is returned today | 2.3, 7.11 |
| S5 | Settled: a redirect to a non-HTTP scheme is `InvalidInput` | 2.3, 7.9 row 5 |
| S6 | Settled: an explicit `socks5://` proxy URL fails at build; the environment case was not traced | 2.3, A5 (still open for `ALL_PROXY`) |
| S7 | Not settled: h2spec's lack of a client mode and Go's windows could not be checked offline | Stay in section 15 |

Where the review was wrong or incomplete: 6e (all proxy variables, not only `HTTP_PROXY`); 6d (the reader of the variables and the systems it applies to); 6j (the line cited); and its statement, with the first draft's, that no place to run netem is known: `.github/workflows/bench-competitors.yml` runs it on GitHub's runners (2.5, O15). What it "checked and found sound" was not checked again; what it lists as "not checked" (section 13's line counts, `bench/run.py` and the competitor claims, `docs/DST_PLAN.md`, the Python layer, the rows of RFC 7541, 7617 and 3986 beyond those cited, the TLS front) is still unchecked by a second reader.
