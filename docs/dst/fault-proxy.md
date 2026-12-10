# Fault proxy tier and lost-response mocks

This document covers Phase 0 track B of `docs/DST_PLAN.md` (sections 4.5, 7,
9, 12). It has two parts:

1. A **toxiproxy tier**. Real backends (RustFS S3, Samba, OpenSSH SFTP,
   fake-gcs-server, Azurite, and an in-process HTTP origin) run behind
   toxiproxy. A seeded workload runs while network faults are switched on and
   off, and an ambiguity-aware oracle checks the results.
2. **Lost-response faults** in the in-crate mock servers: the server applies a
   request, then drops the connection, cuts the body, or answers 500.

Bugs found are recorded in `docs/dst/findings.md` (F-chaos-NNN / F-mock-NNN).

## 1. Toxiproxy tier

### Running it

```sh
scripts/test-services.sh start proxy      # starts only the toxiproxy container
eval "$(scripts/test-services.sh env)"
eval "$(scripts/test-services.sh env proxy)"
export NO_PROXY=127.0.0.1,localhost
cargo test -p fsfast-chaos --test chaos -- --nocapture
# one backend, one seed:
FSFAST_CHAOS_SEED=0xc8 FSFAST_CHAOS_SEEDS=1 \
  cargo test -p fsfast-chaos --test chaos chaos_gcs -- --nocapture
```

If `FSFAST_TEST_TOXIPROXY` is unset, each test prints a skip message and passes,
so a plain `cargo test` needs no services. A backend whose upstream variables
are missing is skipped the same way.

### `scripts/test-services.sh proxy`

- `start proxy` runs `ghcr.io/shopify/toxiproxy:2.12.0` as container
  `fsfast-toxiproxy` with `--network host`, API on `127.0.0.1:8474`. Override
  the image with `FSFAST_TOXIPROXY_IMAGE`. A bare `start` is unchanged and does
  not start the proxy.
- `start proxy` also creates named proxies for manual experiments:
  `fsfast-s3` 19000→9000, `fsfast-smb` 10445→445, `fsfast-sftp` 12222→2222,
  `fsfast-gcs` 14443→4443, `fsfast-azure` 20000→10000.
- `env proxy` exports `FSFAST_TEST_TOXIPROXY=http://127.0.0.1:8474` and
  `FSFAST_TEST_PROXY_<NAME>=127.0.0.1:<port>`. A plain `env` is unchanged.
- `status` reports `proxy up`, or `proxy off (optional: start proxy)`. It never
  reports the proxy as DOWN, because the proxy is optional.
- `stop` and `diagnose` include the container.

### Architecture (`crates/fsfast-chaos`)

| module | role |
|---|---|
| `rng.rs` | SplitMix64 RNG; `content(id, len)` gives deterministic bytes per write id |
| `toxiproxy.rs` | minimal HTTP/1.1 client for the toxiproxy API (no extra deps); `Toxic`, `ToxicKind` (latency, bandwidth, slow_close, timeout, reset_peer, limit_data, slicer) |
| `plan.rs` | `FaultPlan`: the op stream is split into phases of `phase_len` ops; the first phase and ~25% of the others are clean, the rest get 1–2 random toxics (direction, toxicity, attributes). `timeout=0` (black hole) is drawn 15% of the time the timeout kind is chosen |
| `workload.rs` | seeded op list over 6 file names: write (buffered or streamed through a `WriteHandle`), create_new, read, ranged read, info, ls, rm, cp, mv |
| `oracle.rs` | ambiguity-aware model (below) |
| `backends.rs` | builds each backend against the proxy listener, with short client timeouts; leak checks |
| `origin.rs` | in-process axum HTTP origin (GET/HEAD with Range, atomic PUT/POST, If-None-Match, DELETE) for the `http` backend |
| `lib.rs` | `run(kind, cfg, api)`: one seed against one backend |

Each run creates a **private proxy** on an ephemeral port (`listen
127.0.0.1:0`), named `chaos-<backend>-<seed>-<run id>`. Runs never share
toxics, and the named `fsfast-*` proxies stay untouched. One run:

1. Create the proxy and the backend; make a unique directory.
2. For each phase, replace the toxics, then run its ops. Each op runs in a
   spawned task with a time bound. A panic or a timeout counts as a violation.
3. Clear the toxics. Final checks: every file must read back on the first
   attempt with an admissible content, and `ls` must match the model.
4. Leak check. S3: `ListMultipartUploads` on the run prefix, sent directly and
   not through the proxy. SMB/SFTP: scan `/proc/*/fd` of the server processes
   for open files under the run directory (needs root; otherwise skipped
   with a note).
5. `close()` must return within the bound. Then clean up and delete the proxy.

Every run writes a log (`$FSFAST_CHAOS_OUT/<backend>-<seed>.log`, default
`target/tmp/chaos/`). The log holds the fault plan, every op with its latency
and outcome, and the violations.

### Knobs

| variable | meaning |
|---|---|
| `FSFAST_CHAOS_SEED` | first seed, hex (`0x..`) or decimal; default: from the clock, printed |
| `FSFAST_CHAOS_SEEDS` | seeds per backend (default 1) |
| `FSFAST_CHAOS_OPS` | ops per seed (default 40) |
| `FSFAST_CHAOS_TOXICS` | comma-separated subset of toxic kinds (default all) |
| `FSFAST_CHAOS_MINUTES` | keep drawing new seeds for this long (nightly); overrides `SEEDS` |
| `FSFAST_CHAOS_OUT` | log directory |

### Oracle semantics

The model keeps one `State` per path: `Absent`, `Present(bytes)`, or
`Unknown`. A mutating op that **fails** may still have taken effect (a lost
response). So after a failure the state becomes the set of admissible outcomes
(old or new), and the next successful observation collapses it. Checks:

- **Hard** violations (test failure):
  - content that matches no admissible state, i.e. corruption, a partial
    object, or a write applied twice (a stale value after a newer one);
  - a successful op whose result contradicts a known state;
  - an unexpected `ls` entry;
  - a final read that fails with no faults active;
  - a panic, or an op exceeding its bound;
  - a leaked handle.
- **Known** violations (printed, not failing). These are the issues tracked
  under DST_PLAN section 14, decision 3, and in F-mock-003:
  - `false-already-exists`: create_new reports AlreadyExists when its own
    earlier attempt created the file;
  - `false-not-found`: rm reports NotFound when its own earlier attempt
    deleted the file;
  - `orphaned-multipart-upload` (F-mock-002).

SMB and SFTP write in place. A failed write there can leave a truncated or
partly written file, so the oracle marks the path `Unknown` instead of
"old or new". This tier cannot detect torn writes on those two backends; it
does still detect corruption of a file that was written successfully.

### Timeouts

The bound per op is 150 s, plus 3 × bytes / bandwidth during bandwidth
phases. Backend defaults (HTTP read timeout 120 s × 5 attempts) would exceed
that under a black-hole `timeout` toxic. That is configuration, not a bug, so
`backends.rs` sets explicit timeouts: connect 5 s, read 10 s, SMB/SFTP request
15 s. Seeds 0x64 (GCS, Azure) first exposed this.

### Limitations

- Timing is not reproducible. A seed fixes the plan and the ops, but not where
  a toxic cuts a given request. To reproduce a failure, re-run its seed a few
  times and read its log.
- GCS resumable uploads go through the proxy only for the initiation request.
  fake-gcs-server returns its own address in the session URL, so chunk uploads
  bypass the proxy.
- Leak checks for SMB/SFTP need root to read other processes' `/proc/*/fd`. The
  nightly workflow runs the binary with `sudo -E`.
- Toxiproxy 2.12's `slicer` toxic panics, which kills the whole proxy
  process (`slice bounds out of range` in `toxics/slicer.go:65`), when
  `size_variation` is large compared with `average_size`. The plan keeps
  `size_variation <= average_size / 4`, and a unit test checks this. If the
  proxy dies anyway, the run fails as an infrastructure error, not as an
  fsfast violation. Restart it with `scripts/test-services.sh start proxy`.
- Toxiproxy works at the TCP level. It cannot create a "server committed, then
  answered 500" fault. `limit_data` and `reset_peer` in the downstream
  direction come closest to a lost response. The mock tests below cover the
  exact cases.

### Nightly workflow (`.github/workflows/chaos.yml`)

- Schedule: `43 3 * * *`, plus `workflow_dispatch` with inputs `minutes`,
  `seed`, `backends` and `toxics`.
- One matrix job per backend. Steps: build; start services through
  `scripts/ci-services.sh`; `start proxy`; export `env` + `env proxy` into
  `GITHUB_ENV`.
- Runs the test binary for `FSFAST_CHAOS_MINUTES` with seed = run number ×
  1000003. Writes the per-seed summary to the step summary, and uploads
  `target/tmp/chaos` as an artifact. On failure, runs `diagnose`.

### Results so far

Two local runs, both with the proxy up:

- Seeds 100–102, 40 ops, all six backends.
- Seeds 200–205, 50 ops, all six backends: 36 runs, 0 hard and 0 known
  violations, total 1484 s. An earlier attempt of this run was cut short when
  the slicer bug above crashed toxiproxy.

No hard violations attributable to fsfast, so there are no F-chaos entries
yet. Two failures were in the harness, and both are fixed in its
configuration: the timeout liveness case described above, and the slicer
crash. Under `timeout` toxics, a single GCS op can take 50–85 s while it
retries: within the bound, but slow.

## 2. Lost-response faults in the mocks

A mock drops the connection by panicking inside the axum handler with
`std::panic::resume_unwind`: hyper aborts that connection, and the panic hook
does not run. A mid-body cut uses `Body::from_stream`: the stream yields half
of the body and then an I/O error, while `Content-Length` advertises the full
length. Each fixture asserts on drop that every queued fault actually fired.

| crate / file | cases | result |
|---|---|---|
| `fsfast-s3/tests/requests.rs` | PutObject, create-only PUT, UploadPart, CreateMultipartUpload, CompleteMultipartUpload, DeleteObject(s), CopyObject (mv), ranged GET cut mid-body | Put/UploadPart/Delete/Copy/reads correct. Create-only gives AlreadyExists (F-mock-003, ambiguous). **F-mock-001** (Complete) is fixed (the test runs); **F-mock-002** (Create) is a real bug, its test is `#[ignore]` with the finding id |
| `fsfast-gcs/tests/lost_response.rs` (stateful model) | media upload, `ifGenerationMatch=0`, resumable initiate/chunk/final chunk, delete, rewrite, move with and without idempotency-token support, mid-body reads | Resumable path correct. Create-only, delete and move without token support are ambiguous (F-mock-003) |
| `fsfast-azure/tests/lost_response.rs` (stateful model) | Put Blob, If-None-Match create, Put Block / Put Block List, append blob + appendpos, delete, copy, mid-body reads | Block-list commit and append recognise their own earlier effect. Create-only gives a 409 and delete a NotFound (F-mock-003) |
| `fsfast-http/tests/lost_response.rs` | PUT retried, create-only PUT sent once, POST put_file sent once, mid-body reads | Correct; non-idempotent requests are not retried, so the caller sees an error although the server stored the file (documented ambiguity) |

SMB and SFTP have no FileSystem-level mock server, so they have no mock
lost-response tests. The proxy tier covers them (`limit_data`/`reset_peer`
downstream).
