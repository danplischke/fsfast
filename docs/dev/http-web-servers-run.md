# Run log: foreign servers and proxies (HTTP client plan, group L, exit criterion X14)

- Date: 2026-12-25 (UTC).
- Commit: 4b71a62 plus the uncommitted change of step 3.4g, foreign servers.
- Machine: Linux x86-64, 4 cores, everything on loopback; debug build. Not a benchmark.
- Images (`scripts/test-services.sh start web`):
  - `nginx:1.30.9-alpine@sha256:83cc137be6094da4a311e2882a048eb15d463ff06250f4c05dd611d27468bdce`
  - `caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0`
  - `envoyproxy/envoy:distroless-v1.39.6@sha256:1cac8b3a2f72d5a0918f54d7b49e68aae0b0ba325c2d50c8a9a3fff7a4d1f994`
  - `ubuntu/squid:latest@sha256:6a097f68bae708cedbabd6188d68c7e2e7a38cedd05a176e1cc0ba29e3bbe029`
- curl 8.5.0 (nghttp2 1.59.0, OpenSSL 3.5.10).
- L9: `FSFAST_TEST_HTTPS_URL=https://static.crates.io/crates/bytes/bytes-1.0.0.crate`
  through the environment's `HTTPS_PROXY`. With a dead proxy address the test
  fails under both clients, so the proxy was used. The OS store already trusts
  the proxy's CA here, so the test's strict-TLS arm was not exercised.
- nghttpd 1.59.0 (Ubuntu's package nghttp2-server 1.59.0-1ubuntu0.5), on the host.
- Not run: `CONNECT` over HTTP/2 (J11)
  is step 3.6.

Command, once per client:

    eval "$(scripts/test-services.sh env web)"
    FSFAST_HTTP_CLIENT=native|reqwest cargo test -p fsfast-http-transport \
      --test web --test live_https -- --nocapture --test-threads=1

The output, reduced to the `L<n>` lines, the findings and the results:

```text
## FSFAST_HTTP_CLIENT=native
exit 0
L9 ran [native] live_https
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s
L2 ran [native] basics
L2 ran [native] downloads and chunked
L2 ran [native] idle timeout
L2 ran [native] large uploads
L2 ran [native] concurrent reads
L2 native h1: 1000 reads on 64 connections
L2 native h1-tls: 1000 reads on 64 connections
L2 native h2: 1000 reads on 1 connections
L2 ran [native] ranges
L6 ran [native] curl against Caddy
L6 ran [native] curl against nginx
L6 ran [native] curl through Envoy
L6 ran [native] curl uploads
L5 ran [native] Envoy forwarding
L5 ran [native] Envoy, proxy credentials
L5 ran [native] Envoy refusal
L5 native refusal: Error { kind: ConnectionFailed, message: "connection failed", path: "https://no-such-host.invalid/hello.txt", source: Custom { kind: Other, error: Refused(Custom { kind: Other, error: "tunnel error: unsuccessful: status 503" }) } }
L5 ran [native] Envoy CONNECT to Caddy
L5 ran [native] Envoy CONNECT
L3 ran [native] reads
L3 ran [native] uploads
L1 ran [native] early response
L1 ran [native] basics
L1 ran [native] cold burst of uploads
L1 ran [native] keepalive_requests, uploads
L1 ran [native] keepalive_requests, concurrent
L1 native h1: 2000 reads on 32 connections
L1 native h1-tls: 2000 reads on 32 connections
L1 native h2: 2000 reads on 20 connections
L1 native h2c: 2000 reads on 20 connections
L1 ran [native] keepalive_requests, sequential
L1 ran [native] downloads and chunked
L1 ran [native] large uploads
L1 ran [native] ranges
L1 ran [native] http2_max_concurrent_streams
L1 native h2 round 0: 64 cold reads on 1 connections
L1 native h2 round 1: 64 cold reads on 1 connections
L1 native h2 round 2: 64 cold reads on 1 connections
L1 native h2 round 3: 64 cold reads on 1 connections
L1 native h2 round 4: 64 cold reads on 1 connections
L1 native h2c round 0: 64 cold reads on 1 connections
L1 native h2c round 1: 64 cold reads on 1 connections
L1 native h2c round 2: 64 cold reads on 1 connections
L1 native h2c round 3: 64 cold reads on 1 connections
L1 native h2c round 4: 64 cold reads on 1 connections
L5 ran [native] squid
L5 ran [native] squid, no credentials
test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 63.80s
## FSFAST_HTTP_CLIENT=reqwest
exit 0
L9 ran [reqwest] live_https
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.38s
L2 ran [reqwest] basics
L2 ran [reqwest] downloads and chunked
L2 ran [reqwest] idle timeout
L2 ran [reqwest] large uploads
L2 ran [reqwest] concurrent reads
L2 reqwest h1: 1000 reads on 64 connections
L2 reqwest h1-tls: 1000 reads on 64 connections
L2 reqwest h2: 1000 reads on 1 connections
L2 ran [reqwest] ranges
L6 ran [reqwest] curl against Caddy
L6 ran [reqwest] curl against nginx
L6 ran [reqwest] curl through Envoy
L6 ran [reqwest] curl uploads
L5 ran [reqwest] Envoy forwarding
L5 ran [reqwest] Envoy, proxy credentials
L5 ran [reqwest] Envoy refusal
L5 reqwest refusal: Error { kind: ConnectionFailed, message: "connection failed", path: "https://no-such-host.invalid/hello.txt", source: reqwest::Error { kind: Request, source: hyper_util::client::legacy::Error(Connect, TunnelUnsuccessful) } }
L5 ran [reqwest] Envoy CONNECT to Caddy
L5 ran [reqwest] Envoy CONNECT
L3 ran [reqwest] reads
L3 ran [reqwest] uploads
L1 ran [reqwest] early response
L1 ran [reqwest] basics
L1 ran [reqwest] cold burst of uploads
L1 ran [reqwest] keepalive_requests, uploads
finding: L1 uploads [reqwest] h2: 3 of 350 failed, the first: Error { kind: ConnectionFailed, message: "connection error", path: "https://127.0.0.1:18443/dav/reqwest-16464/h2-limit-107", source: reqwest::Error { kind: Request, source: hyper_util::client::legacy::Error(SendRequest, hyper::Error(Canceled, "connection closed")) } }
L1 ran [reqwest] keepalive_requests, concurrent
L1 reqwest h1: 2000 reads on 32 connections
L1 reqwest h1-tls: 2000 reads on 32 connections
finding: L1 reads [reqwest] h2: 9 of 2000 failed, the first: Error { kind: ConnectionFailed, message: "connection error", path: "https://127.0.0.1:18443/8mib.bin", source: reqwest::Error { kind: Request, source: hyper_util::client::legacy::Error(SendRequest, hyper::Error(Canceled, "connection closed")) } }
L1 reqwest h2: 2000 reads on 20 connections
finding: L1 reads [reqwest] h2c: 7 of 2000 failed, the first: Error { kind: ConnectionFailed, message: "connection error", path: "http://127.0.0.1:18080/8mib.bin", source: reqwest::Error { kind: Request, source: hyper_util::client::legacy::Error(SendRequest, hyper::Error(Canceled, "connection closed")) } }
L1 reqwest h2c: 2000 reads on 20 connections
L1 ran [reqwest] keepalive_requests, sequential
L1 ran [reqwest] downloads and chunked
L1 ran [reqwest] large uploads
L1 ran [reqwest] ranges
L1 ran [reqwest] http2_max_concurrent_streams
L1 reqwest h2 round 0: 64 cold reads on 1 connections
L1 reqwest h2 round 1: 64 cold reads on 1 connections
L1 reqwest h2 round 2: 64 cold reads on 1 connections
L1 reqwest h2 round 3: 64 cold reads on 1 connections
L1 reqwest h2 round 4: 64 cold reads on 1 connections
L1 reqwest h2c round 0: 64 cold reads on 1 connections
L1 reqwest h2c round 1: 64 cold reads on 1 connections
L1 reqwest h2c round 2: 64 cold reads on 1 connections
L1 reqwest h2c round 3: 64 cold reads on 1 connections
L1 reqwest h2c round 4: 64 cold reads on 1 connections
L5 ran [reqwest] squid
L5 ran [reqwest] squid, no credentials
test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 72.68s
```

## nghttpd over TLS hangs uploads

Uploads run against nghttpd in clear text. Over TLS, with the windows of 16 KiB
used here, the same test hung with both clients: 9 of 33 rounds with ours, 1 of
36 with reqwest. nghttpd reads at most 8 KiB of a TLS record per event and does
not ask OpenSSL for the rest (`Http2Handler::read_tls` in `HttpServer.cc`,
1.59.0). When the last record of an upload is longer, nothing more arrives and
the upload never ends. During a hang the kernel's queues were empty on both
sides, and nghttpd logged the missing DATA frame only when the client was
killed. In clear text 40 of 40 rounds passed with each client.
