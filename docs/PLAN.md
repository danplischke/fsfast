# fsfast — Project Plan

> A Rust engine for the most important fsspec filesystems. It plugs into existing
> Python code without changes, has complete protocol support, and every
> performance claim is backed by a benchmark.

Status: draft v1 · 2026-11-24 · autotuner added 2026-12-09 (§4.9, §9.1)

---

## 0. Summary

- **What we ship:** a Rust core (a Cargo workspace) exposed to Python as a
  native extension (PyO3, built with maturin, abi3 wheels plus free-threaded
  wheels). It provides `fsspec.AbstractFileSystem` subclasses that replace
  `s3fs`, `gcsfs`, `adlfs` and fsspec's built-in `http`, `smb`, `sftp`, `ftp`
  and `local` filesystems without code changes. The same core also builds a
  standalone `fsf` CLI, which we use for benchmarks and copying.
- **The core idea:** speeding up the per-request calls alone gains almost
  nothing. obstore puts Rust behind fsspec's adapter, and its docs describe
  that integration as "best effort" that "may not provide the same
  performance as the rest of obstore", to be used only where its native API
  is not possible. fsspec's sync↔async bridge, its Python file
  objects and its Python caches use up the gains. **We therefore own the whole
  path in Rust:** the public sync methods, the async methods, the file objects,
  the caches and the I/O scheduling. Only a thin Python class stays, so that
  `isinstance` checks, the protocol registry and pickling keep working.
- **Handle-based core, not object-store-shaped.** SMB and SFTP get their speed
  from stateful handles, pipelining and compounding. A path-only object-store
  abstraction (the model used by object_store and OpenDAL) cannot express
  that. Object stores map onto handles cheaply: a handle is a key plus an
  ETag or generation.
- **The first filesystems, in order:** `local`/`memory` (the foundation), then
  **HTTP(S)**, **S3**, **SMB 2/3** (our flagship, on its own parallel track),
  **GCS**, **Azure Blob/ADLS Gen2** and **SFTP**. Tier 2 is the reference
  filesystem (kerchunk), zip/tar, Hugging Face, FTP/FTPS, WebDAV and HDFS.
- **Compliance has two layers:** (1) wire-protocol conformance, traced back to
  the specs (MS-SMB2, the RFCs, the cloud API docs), and (2) fsspec semantic
  conformance: we behave exactly like `s3fs`/`gcsfs`/… as user code observes
  it. We check this with fsspec's abstract test suite, the upstream projects'
  own test suites and differential testing.
- **Benchmarks come first.** Phase 0 measures and profiles today's fsspec
  stack before we write any backend code. Every later milestone has numeric
  exit criteria, compared both with fsspec and with the best native tool for
  that protocol (s5cmd/CRT, the kernel CIFS client, OpenSSH `sftp`, azcopy,
  and so on).
- **The settings tune themselves (§4.9).** An autotuner adjusts part
  sizes, stream counts, outstanding requests, coalescing gaps and readahead
  from measured throughput, RTT and throttling. It classifies each file's
  access pattern, remembers what it learned per endpoint for the next
  process, and `fsf tune` emits a pinned `storage_options` profile from a
  recorded trace. Explicit user options always win, and the objective
  counts requests (cloud cost) by price class, not only speed. The owner
  ranks it among the most important features. The parts outside the
  directories DST Phase 0 is editing start now; the engine loops follow
  DST Phase 1, and the object-store loops ship first (§9.1).

---

## 1. Goals and non-goals

### Goals
1. **Drop-in fsspec compatibility.** Same protocols, same `storage_options`
   names, the same `info()` dict keys, error types and directory semantics as
   the reference implementations. Works with pandas, xarray/zarr (v3 async
   store), pyarrow (through `FSSpecHandler`), dask, polars and duckdb (fsspec
   registration).
2. **Performance close to the hardware limit.** For large transfers, aim for
   line rate or the best native tool. For small operations, cut the
   per-operation CPU and round trips by an order of magnitude.
3. **Complete protocol support** for each backend we ship, written down as a
   traceability matrix from spec requirement to test.
4. **Secure defaults:** TLS verification on, strict SSH host-key checking, no
   SMB dialect downgrade, no NTLMv1 and no SMB1.
5. **Reproducible benchmarks**, published continuously, with regression gates
   in CI.
6. **Self-tuning without surprises.** Online control loops and per-endpoint
   learned profiles get close to the best static configuration without
   user effort. They are never more than 5% worse than the defaults, never
   override an explicit option, and count cloud cost (§4.9).

### Non-goals (for 1.0)
- SMB1/CIFS, SMB Direct (RDMA) and ADLS Gen1 (`adl://`, retired Feb 2024).
- A FUSE mount, a sync daemon or a GUI.
- Replacing obstore's native API. We are fsspec-first; a native Rust and
  Python API exists, but it is secondary.
- Wrapping GPL C libraries (for example `libsmbclient`). The wheel stays
  permissively licensed.

---

## 2. Why fsspec leaves performance on the table (hypotheses for Phase 0)

We profile each hypothesis with `py-spy --native`, request counters and
packet captures before building anything:

| # | Hypothesis | Where it shows up | How we fix it |
|---|---|---|---|
| H1 | **Per-request Python CPU.** For every request, botocore builds, serializes, signs and parses the XML response in Python (s3fs → aiobotocore). gcsfs and adlfs have similar layers. | small GET/HEAD/LIST, listings of millions of keys | Native request building, signing and XML/JSON parsing (≈µs per request) |
| H2 | **The sync bridge.** Each sync call goes through `fsspec.asyn.sync()`: the coroutine is posted to an event-loop thread, the caller waits on a threading event, and both sides contend for the GIL. | every sync API call, worse with many threads | The GIL is released and a Rust future is awaited directly. There is no asyncio on the sync path. |
| H3 | **File objects and caches in Python.** `AbstractBufferedFile` and its caches fetch one block at a time when a read misses the cache. They do not pipeline prefetches, and bytes are sliced and concatenated, which copies them. | `open()` and `read()` loops, Parquet footers, CSV streaming | A Rust file object with adaptive readahead, range coalescing and `readinto` with zero extra copies |
| H4 | **Concurrency limited to coarse batches.** Bulk calls use gather with `batch_size`. A single large object is never fetched as parallel ranged GETs. Uploads through file objects upload one part per flush. | large single-file reads, uploads through `open('wb')` | Automatic parallel ranged GETs, concurrent multipart upload under a global memory budget |
| H5 | **Protocol stacks written in pure Python** (smbprotocol, paramiko, ftplib): framing and credit/window handling happen in Python, with little or no request pipelining. | SMB and SFTP throughput, small-file storms | Native protocol clients with credit-window and request pipelining, compounding |
| H6 | **Round trips for metadata.** For example, `info()` on an object store can take HEAD followed by LIST. On SMB, an open-stat-close sequence costs several round trips. `glob` expands to a full `find`. | `exists`, `isdir`, `info`, `glob` | SMB compounding, speculative HEAD+LIST in parallel, glob that lists only the matching prefix |
| H7 | **Copies and allocations** along the path socket → aiohttp buffer → `bytes` → `BytesIO` → caller. | high-throughput reads | One copy into `bytes`, or zero extra copies into a caller buffer, with decryption in place for SMB |

Phase 0 output: a short report that attributes the time per workload (where
the time goes: network, Python CPU, waiting on the GIL, serialization). It
tells us which of these matter most for each backend.

---

## 3. Prior art and positioning

| Project | What it is | How fsfast relates |
|---|---|---|
| **obstore** (Development Seed, Rust `object_store`; ~13M downloads/mo) | Fast, stateless object-store API for S3, GCS and Azure; its fsspec adapter is "best effort" | It shows that Rust only pays off if fsspec's own machinery is bypassed. We aim for full fsspec fidelity and more protocols. It is a benchmark baseline. |
| **fsspec-rs** (1kbgz, v0.4) | fsspec classes backed by Rust; local + S3 only | Early-stage, narrow scope. Baseline only. |
| **rfsspec** (Martin Durant, the fsspec author) | Experimental Rust S3/GCS/Azure/HTTP for fsspec | Appears inactive. It confirms that the idea is sound (~4× faster on S3 in its own numbers). |
| **OpenDAL** (Python bindings) | Broad set of services, its own API; measured next to fsfast on S3, GCS and Azure (`bench/`, `opendal`) | Path-only, object-store-shaped model; no SMB. Its own API first: fsspec only through the separate, experimental `opendalfs` adapter. |
| **pyarrow.fs** | C++ S3, GCS, Azure and HDFS | Strong baseline for large reads. API built around Arrow, not fsspec. |
| **hdfs-native** | Pure-Rust HDFS client with an fsspec layer | **We reuse it** as our HDFS backend instead of writing our own. |
| **smb-rs** (`smb` crate 0.12) | Pure-Rust SMB2/3 client (TCP/NetBIOS/QUIC, NTLM/Kerberos through `sspi`) | We use it as a reference implementation and a differential-interop oracle. We evaluate it in Phase 0 (see §6.5). |
| **AWS CRT (`aws-c-s3`)**, s5cmd | State of the art for S3 throughput | The ceilings we compare against. We adopt their techniques: spreading connections across resolved IPs, automatic ranged GETs. |

**What makes fsfast different:** (1) end-to-end fsspec fidelity in Rust, not
just faster primitives; (2) a core built around file handles, which stateful
protocols need; (3) one shared I/O engine (coalescing, prefetch, caching,
adaptive concurrency) behind every backend; (4) compliance first, with a
published interop matrix and continuous benchmarks; (5) an autotuner that
adapts every size and concurrency knob to the measured endpoint, with cost
in its objective and learned profiles that persist between processes
(§4.9). CRT and s5cmd use static targets.

---

## 4. Architecture

### 4.1 Layers

```
 Python user code (pandas, xarray/zarr, pyarrow, dask, duckdb, …)
        │  fsspec API (sync + async)
 ┌──────▼─────────────────────────────────────────────────────────┐
 │ python/fsfast: thin AbstractFileSystem / AsyncFileSystem        │
 │ subclasses, registry hooks, pickling, option translation         │
 └──────┬─────────────────────────────────────────────────────────┘
        │  PyO3 (GIL released; async → asyncio futures)
 ┌──────▼─────────────────────────────────────────────────────────┐
 │ fsfast-py: Rust FileSystem/File objects, buffer protocol,       │
 │ error mapping, runtime ownership, fork safety                    │
 ├─────────────────────────────────────────────────────────────────┤
 │ fsfast-engine: range coalescing · adaptive readahead ·          │
 │ automatic ranged GET · multipart · memory budget · AIMD          │
 │ concurrency · retries/hedging · batch ops · autotuner (§4.9)     │
 │ fsfast-cache: memory block LRU · disk block cache · whole-file   │
 ├─────────────────────────────────────────────────────────────────┤
 │ fsfast-core: FileSystem / ReadHandle / WriteHandle traits,      │
 │ FileInfo, Capabilities, paths & URL chaining, errors, config     │
 ├──────────┬──────────┬──────────┬──────────┬──────────┬──────────┤
 │ local    │ http     │ s3       │ gcs      │ azure    │ smb      │ sftp · ftp · webdav · hdfs · zip/tar · reference
 │ memory   │  └─ fsfast-http-transport (hyper, rustls, multi-IP pool)│
 └──────────┴─────────────────────────────────────────────────────┘
```

### 4.2 Workspace layout

```
crates/
  fsfast-core/            traits, FileInfo, Capabilities, Path/URL model, errors, config
  fsfast-engine/          I/O scheduler (see 4.5), autotuner `tune` + endpoint registry (see 4.9)
  fsfast-cache/           memory + disk block caches, whole-file cache
  fsfast-http-transport/  hyper 1.x client, custom pool/connector, TLS, proxy, retry policy
  fsfast-local/  fsfast-memory/
  fsfast-http/   fsfast-s3/  fsfast-gcs/  fsfast-azure/  fsfast-webdav/
  fsfast-smb-proto/       I/O-free codec: MS-SMB2 messages, MS-FSCC info classes, MS-XCA compression
  fsfast-smb/             SMB client: transport, session, tree, credits, crypto, DFS, handles
  fsfast-ssh/             SSH client: transport, key exchange, authentication, channels, key files, agent
  fsfast-deflate/         deflate, zlib and gzip (SSH compression today)
  fsfast-text/            base64, hex, HTTP dates, percent-encoding, CRC-32C, JSON
  fsfast-sftp/            SFTP v3 codec + client on fsfast-ssh
  fsfast-ftp/  fsfast-archive/ (zip, tar)  fsfast-reference/  fsfast-hdfs/ (wraps hdfs-native)
  fsfast-testkit/         backend conformance suite, fault injection, golden FileInfo schemas
  fsfast-bench/           macro-benchmark runner (Rust side)
  fsfast-cli/             `fsf` binary: ls/cat/cp/sync/bench/tune
  fsfast-py/              PyO3 module `fsfast._core`
python/fsfast/            fsspec subclasses, registration, .pyi stubs
bench/                    workloads, docker-compose emulators, netem scripts, baseline runners
docs/                     this plan, ADRs (docs/adr/), compliance matrices
```

### 4.3 Core abstractions (sketch)

```rust
pub trait FileSystem: Send + Sync + 'static {
    fn capabilities(&self) -> &Capabilities;          // hierarchical? atomic rename? server copy?
    async fn info(&self, p: &FsPath) -> Result<FileInfo>;
    fn list(&self, p: &FsPath, o: ListOptions) -> BoxStream<'_, Result<FileInfo>>; // streaming; recursive or delimited
    async fn open_read(&self, p: &FsPath, o: ReadOptions) -> Result<Arc<dyn ReadHandle>>;
    async fn open_write(&self, p: &FsPath, o: WriteOptions) -> Result<Box<dyn WriteHandle>>;
    async fn delete_many(&self, ps: &[FsPath], o: DeleteOptions) -> Vec<Result<()>>; // batched natively where possible
    async fn copy(&self, src: &FsPath, dst: &FsPath, o: CopyOptions) -> Result<()>;   // server-side when possible
    async fn rename(&self, src: &FsPath, dst: &FsPath) -> Result<()>;
    async fn mkdir(&self, p: &FsPath, parents: bool) -> Result<()>;
    // Defaulted helpers that backends override when they can do better:
    async fn read_ranges(&self, p: &FsPath, r: &[Range<u64>]) -> Result<Vec<Bytes>>;
    async fn put_bytes(&self, p: &FsPath, data: Bytes, o: WriteOptions) -> Result<()>;
    async fn get_bytes(&self, p: &FsPath, r: Option<Range<u64>>) -> Result<Bytes>;
}

pub trait ReadHandle: Send + Sync {
    fn size(&self) -> u64;
    fn version(&self) -> Option<&Version>;            // ETag / generation / SMB file id: reads are pinned
    fn preferred_io(&self) -> IoHints;                // ideal request size, max in-flight requests
    async fn read_at(&self, off: u64, dst: &mut ReadBuf<'_>) -> Result<usize>; // writes into caller memory
    async fn read_vectored(&self, r: &[Range<u64>]) -> Result<Vec<Bytes>>;
}
```

Key decisions:
- **`FileInfo` is typed, plus a per-backend "native fields" map.** The Python
  layer turns it into exactly the dict keys the reference implementation
  returns: s3fs `ETag`/`LastModified`/`VersionId`, gcsfs
  `generation`/`md5Hash`, adlfs `etag`/`last_modified`, and so on. We check
  these against recorded "golden" schemas.
- **Reads are pinned to a version.** Once opened, a handle reads with
  `If-Match`/generation preconditions, so a concurrent overwrite produces a
  clean error instead of mixed bytes. fsspec does not do this today. It is
  on by default and can be turned off.
- **Capabilities drive strategy.** The engine picks coalescing gaps, request
  sizes, prefetch depth and the delete/copy paths from capabilities and IO
  hints, not from backend-specific code.
- **Paths and URLs** reproduce each fsspec protocol's
  `_strip_protocol`/`_get_kwargs_from_urls` behaviour, plus URL chaining
  (`blockcache::s3://…`, `zip://a.csv::s3://bucket/x.zip`) with storage
  options for each protocol in the chain.

### 4.4 Runtime and the Python bridge

- **One tokio multi-thread runtime per process**, created lazily. Its size
  follows the CPU count and can be configured. Fork safety: `os.register_at_fork`
  plus a PID check rebuild the runtime and the connection pools in the child,
  because Dask and multiprocessing fork.
- **Sync API:** release the GIL, run the Rust future, return. There is no
  event loop, no thread hop through Python, and no `fsspec.asyn.sync`.
  Phase 0 decides by measurement whether we drive the future on the calling
  thread with `Handle::block_on` or use a oneshot channel.
- **Async API:** the `_cat_file`, `_cat_ranges`, `_info`, … coroutines
  return asyncio futures through a bridge of our own. The class sets
  `async_impl = True`, so zarr v3's `FsspecStore` uses it natively. We
  override every public sync method, so fsspec's `mirror_sync_methods`
  never wraps them.
- **Batch APIs amortize the boundary crossing:** `cat(paths)`,
  `cat_ranges`, `info_many`, `rm(paths)`, `put/get(lists)`. Each is a single
  Rust call that fans out internally.
- **Buffers:**
  - Default `bytes` results are built with `PyBytes::new_with`: one copy,
    straight from the network buffer.
  - `readinto(buf)` and the opt-in `fsfast.Buffer` (buffer protocol over
    `Bytes`) avoid any extra copy.
  - SMB decrypts AES-GCM directly into the destination buffer.
- **Free-threaded CPython (3.13t/3.14t):** the module is declared
  `gil_used = false` from day one, and all state is `Send + Sync`.
- **The Python class layer is thin.** It inherits from fsspec's
  `AsyncFileSystem`, so instance caching/tokenization,
  `fsspec.filesystem()`, `url_to_fs`, `get_mapper` and pickling via
  `__reduce__` (with lazy reconnect) all keep working. Python never touches
  the data path.
- **Registration:** opt-in, so behaviour never changes by surprise:
  - `fsfast.install(["s3", "gcs", ...])` or the environment variable
    `FSFAST_OVERRIDE=s3,gcs` swaps the implementations in fsspec's registry.
  - The classes can also be imported directly (`fsfast.S3FileSystem`).
  - Entry points (`fsspec.specs`) register `fsfast-*` aliases.

### 4.5 I/O engine (the shared performance layer)

Today these features use settings fixed when the filesystem is built.
The autotuner (§4.9) turns the gaps, request sizes, readahead and
concurrency below into online control loops.

| Feature | Behaviour |
|---|---|
| **Range coalescing** | Merges vectored reads whose gap is under a threshold (backend-tuned, e.g. 1 MiB for S3, ~0 for SMB/local) and splits merged ranges larger than the ideal request size. Used by `cat_ranges`, Parquet footers, and zarr/kerchunk chunk reads. |
| **Adaptive readahead** | Detects sequential reads per file handle. The window doubles (Linux-style) up to a cap, with several requests in flight. It shrinks again on random access. |
| **Automatic ranged GET** | A large read is split into parts of 8–16 MiB, fetched over several connections and reassembled in order (the technique AWS CRT uses). Concurrency is derived from a configurable `target_throughput`. |
| **Multipart/parallel upload** | Parts upload concurrently under a memory budget. Part size adapts to the object size and stays within the API limits. Checksums (CRC32C/CRC64NVME) are computed while streaming, with hardware acceleration. |
| **Global memory budget** | A byte semaphore across prefetch, multipart and cache fills. Under pressure, the engine reduces concurrency instead of running out of memory. |
| **Adaptive concurrency** | AIMD per endpoint: 503 SlowDown / 429 / latency inflation lowers concurrency, success raises it. Separate limits apply per host and per bucket prefix. |
| **Retries** | The transport classifies errors as retryable or not; exponential backoff with full jitter; idempotency-aware. Server `Retry-After` hints are honoured. |
| **Hedged requests** | Optional (they cost extra requests): when a small GET is slower than p95, a duplicate request is sent and the first response wins. Reduces tail latency on object stores. |
| **Batching** | Native batch deletes (S3 DeleteObjects with 1000 keys), concurrent HEADs for `info_many`, SMB compound chains. |
| **Parallel listing** | Splits a listing by delimiter-discovered prefixes, or by key-range sharding with `start-after` for flat buckets. Results are merged into stable, sorted order and streamed to Python. |

### 4.6 Caching (`simplecache`, `filecache` and `blockcache`)

The three disk caches are Python subclasses of fsspec's over a store of their
own, not a native one: measured, native code has almost nothing left to win
(owner's decision of 2026-12-25; [`phases/cache-plan.md`](phases/cache-plan.md),
built as [`CACHING.md`](CACHING.md) describes). A later native store needs a
plan of its own and must beat the figures recorded for this one.

- **Memory block cache:** a sharded LRU shared by all open files, within the
  global memory budget. Not built; it is not part of the cache phase.
- **Disk store** (`python/fsfast/_cache_store.py`): one record per entry, named
  by a hash of the target's identity and the path. A block record names the
  version (size and token) and the blocks present. Atomic renames and lock
  files make a directory safe to share between processes on one machine, which
  suits several Dask workers, unlike fsspec's JSON index.
- **Freshness:** as fsspec: `simplecache` never validates; `filecache` and
  `blockcache` use `expiry_time` and, with `check_files`, the target's version.
- **Metadata cache:** directory listings and file info stay the target's
  `dircache` (`use_listings_cache`, `listings_expiry_time`,
  `invalidate_cache`), invalidated on our own writes.
- All of these are reachable through fsspec's chained-URL syntax once
  `install()` has registered the classes.

Where the caches are slower than a competitor (BENCHMARKS.md, "Disk caches"),
and what would close each gap:

- Warm hit, most for a complete `blockcache` entry, and against diskcache:
  each open reads the record and checks the store's directories. Keeping a
  record in memory with a cheap way to see that it changed, or a native store.
- Many small new files and batch `cat`, against fsspec and diskcache, and a
  large miss (1.7x fsspec's with the default): one
  flush per file, in turn. Flush the files of a batch together; `durable=False`
  is what a user can do now. What is left without the flush (records, locks,
  path checks) needs a native store.
- Filling `blockcache`: the blocks are flushed before the read returns. Flush
  and record after returning the data.

### 4.7 Errors, configuration, observability, security

- **Errors** map to `FileNotFoundError`, `PermissionError`,
  `FileExistsError`, `IsADirectoryError`, `NotADirectoryError`,
  `TimeoutError` and `OSError(errno)`, matching what each reference
  implementation raises. The backend detail (HTTP status, NTSTATUS, SFTP
  status) is attached as attributes.
- **Configuration:**
  - Each backend has a translation table from the reference package's
    `storage_options` (s3fs `key`/`secret`/`endpoint_url`/`client_kwargs`/
    `config_kwargs`/`requester_pays`/`version_aware`/
    `s3_additional_kwargs`, etc.) to typed Rust configuration.
  - **Unknown or unsupported options fail loudly** instead of being silently
    ignored.
  - The standard environment variables are respected (`AWS_*`, `HTTPS_PROXY`,
    `NO_PROXY`, `SSL_CERT_FILE`, …).
- **Observability:**
  - `tracing` spans for every operation and request.
  - `fs.stats()` exposes request, byte, retry and throttle counters and
    latency histograms per operation.
  - OpenTelemetry export is optional.
  - Request counts matter because they are cloud cost, and the benchmarks
    report them.
  - Every autotuner decision appears in `stats()["tuner"]` and in the
    `fsfast::tune` log target, with its reason (§4.9).
- **Security:**
  - TLS: rustls with aws-lc-rs and the OS trust store (`rustls-platform-verifier`).
    certifi or a custom CA can be used instead.
  - Credentials are zeroized and never logged.
  - Unsafe options (no TLS verify, accept unknown host keys, no SMB signing)
    are explicit and loud.

### 4.8 Key dependencies (recommended)

| Need | Choice | Notes |
|---|---|---|
| Async runtime | tokio | |
| HTTP | hyper 1.x + hyper-util, our own connector/pool | We need control over spreading connections across IPs (hickory-resolver), pool sizing and HTTP/2 for GCS |
| TLS | rustls + aws-lc-rs | Fast AES-GCM; a FIPS build is possible |
| AWS auth | `aws-sigv4` + `aws-config` (credential chain) | Complete chain: SSO, IRSA, ECS, IMDSv2, credential_process. Signing is ours, through the official crate. |
| GCP/Azure auth | official `google-cloud-auth`, `azure_identity` | Evaluated in Phase 0 for weight and completeness; fallback is a thin implementation of our own |
| XML/JSON | quick-xml (borrowed parsing), serde_json | Listing parse speed matters |
| SMB/NTLM/Kerberos | `sspi` (pure Rust SPNEGO/NTLM/Kerberos), optional system GSSAPI | Uses the existing `kinit` ticket cache and keytabs on Linux/macOS |
| SMB crypto | aws-lc-rs (AES-GCM), RustCrypto `aes`/`ccm`/`cmac` | Hardware AES |
| SMB compression | Our own MS-XCA implementation (LZ77, LZ77+Huffman, LZNT1, Pattern_V1) | No solid crates exist |
| SSH | Our own client, `fsfast-ssh`, on tokio and aws-lc-rs + our own SFTP codec (russh until 2026-12-22; it stays a test peer) | `docs/BENCHMARKS.md`, "Our own SSH client and deflate codec" |
| HDFS | `hdfs-native` | Reused, not reimplemented |
| Checksums | Our own CRC-32C (`fsfast-text`; the `crc32c` crate until 2026-12-25), `crc-fast` (CRC64NVME), `md-5`, `sha2` | |
| Python | pyo3, pyo3-async-runtimes, maturin | abi3 (3.10+) plus separate free-threaded wheels |
| Checksums | `crc32c`, `crc-fast` (CRC64NVME), `md-5`, `sha2` | |
| Python | pyo3, maturin | abi3 (3.10+) plus separate free-threaded wheels |
| Allocator | mimalloc (feature flag) | |
| Testing | proptest, cargo-fuzz, criterion, testcontainers; pytest, hypothesis | |

### 4.9 Autotuner

The owner calls this one of the most important features. It is numbered
4.9 only so that the existing §4.6–4.8 references in code stay valid; it
belongs with the engine (§4.5).

**Starting point (2026-12-09).** fsfast has about 55 user-facing tuning
options and about 60 hard-coded performance constants. Only three things
adapt at runtime:
- the per-host AIMD limiter in the HTTP transport
  (`crates/fsfast-http-transport/src/client.rs:165-188, 272-301`). It
  reacts to loss only: the latency signal exists (`latency_aimd`) but no
  option turns it on, and the limit is not shown in `stats()`. Decreases
  are de-duplicated by a decrease-generation counter (a CAS per decrease,
  `crates/fsfast-engine/src/aimd.rs:277-284`), not by a time-based epoch.
  Increases happen only when the limit is in use (`in_flight × 2 ≥ limit`,
  `aimd.rs:219, 241-243`). The limiter map drops idle hosts, and with them
  their learned limits, once it tracks `MAX_TRACKED_HOSTS` (1,024) hosts
  (`client.rs:283-285`);
- the Linux-style readahead window (`crates/fsfast-engine/src/reader/readahead.rs:60-120`),
  which only knows "sequential" or "random": any non-sequential read
  resets the window to 0 (`readahead.rs:115-118`), so it collapses instead
  of shrinking;
- the SFTP READ window (`crates/fsfast-sftp/src/handle.rs:220-240`), which
  only grows and does not use RTT, unlike what §6.6 promises.

Every size knob (part size, request size, chunk size, coalescing gap) is
fixed when the filesystem is built. `IoHints` is a `Copy` struct cached in
the instance and copied into each handle at open
(`crates/fsfast-s3/src/read.rs:222, 304-316`). Nothing is shared per
endpoint across instances. Only `MemoryBudget::global()` is process-wide.
Two promises in §4.5 do not exist yet: concurrency derived from
`target_throughput`, and AIMD per bucket prefix. The autotuner delivers
them, together with a readahead window that shrinks gradually.

The Python layer also hides today's real defaults. `S3FileSystem._open`
passes `block_size or self.default_block_size` (50 MiB, s3fs's
`default_block_size`) and `cache_type or self.default_cache_type`
(`python/fsfast/_s3.py:620-622`); GCS does the same with 16 MiB
(`_gcs.py:568`). `FsfastFile` forwards the block size as an explicit
value, defaults `cache_type="readahead"` and forwards
`cache_options["request_size"]`/`["concurrency"]` on every open
(`python/fsfast/_file.py:67-111`). The forwarded block size is only the
block size of the `blockcache`/`background` cache modes
(`CacheMode::from_fsspec`, `crates/fsfast-engine/src/reader/mod.rs`), and
those blocks are still fetched in `request_size` parts. The ranged-GET size
comes from `cache_options["request_size"]`: fsfast-py fills
`ReadOptions.block_size` from it, which `crates/fsfast-s3/src/read.rs:305-306`
turns into `hints.request_size`; unset, the backend's own
`IoHints.request_size` applies (8 MiB for S3). So a default Python S3
`open()` reads with **ranged GETs of at most 8 MiB, the same as Rust and the
CLI**, and its readahead maximum is clamp(8 × request size) = 64 MiB (`reader/mod.rs:497`); only
`cache_options={"request_size": …}` changes either (F-a0-011, pinned by
`tests/python/test_plan_s3_read_size.py`). The 50 MiB class default is
still visible on the wire as the block-cache block size and as the upload
part size (PUT bodies of 50 MiB). Phases A0a and A0b keep all of this
unchanged; any change to Python defaults is a separately benchmarked step
(§9.1, A0c).
*Status (A0c, 2026-12-12):* the Python S3 class default is now 32 MiB
(upload parts and block-cache blocks); ranged GETs are still 8 MiB and GCS
keeps 16 MiB; `put`/`pipe` parts keep the backend's 16 MiB. The pass on
"fewer bytes wasted" rests on reading it as the `blockcache` path (default
reads are wire-identical), which the owner confirmed on 2026-12-12 (§13,
decision 12). Evidence and gate: [autotune/a0c.md](autotune/a0c.md).

#### Goals and non-goals

Goals:
1. **Start tuned.** A second process that talks to the same endpoint
   starts from what earlier processes learned, including short-lived ones
   that never moved a knob (level 3 persists estimator state, not only
   knob values).
2. **Converge online.** On a stationary link, reach at least 90% of the
   best static configuration for the workload within a bounded number of
   epochs. Follow changes in RTT, bandwidth and throttling.
3. **Never be meaningfully worse than the defaults.** For runs of at least
   60 s or 1,000 requests, the lower 90% confidence bound of
   tuned ÷ defaults on the selected objective is at least 0.95. The regret
   guard below enforces this at runtime against the defaults themselves,
   not against whatever the session started from. Shorter runs and the
   STARTUP phase carry no such guarantee; they are bounded by the hard caps
   and the request bound instead.
4. **Count cost, not only speed.** Requests (by price class) and wasted or
   billed bytes are terms in the objective, and a hard request bound per
   objective holds whatever the throughput gain.
5. **Explain every decision**, in `stats()`, in the logs and in
   `fsf tune --explain`.
6. **Be deterministic under simulation.** Time comes only from the clock
   seam and randomness only from the entropy seam
   (`crates/fsfast-core/src/clock.rs`, `entropy.rs`). Learned state lives in
   an injected registry, not in process statics. Same seed, same decisions
   ([DST_PLAN.md](DST_PLAN.md) §4.2).

Non-goals:
- **No semantic changes, ever.** The tuner never touches consistency,
  checksums (`verify_crc32c`), version pinning, SSE, conditional writes,
  composite or parallel-composite uploads, `fixed_upload_size`,
  `strict_delete`, `speculative_info`, or the mechanism thresholds
  (`copy_threshold`, `simple_upload_threshold`, Azure's single-shot
  Put Blob threshold, which also decides whether Azure stores a
  Content-MD5). It tunes parameters within a mechanism. It never switches
  mechanisms (the gcloud composite-upload lesson: hidden billing and
  checksum changes). **Multipart ETags stay reproducible:** the same file
  uploaded twice with the same profile gets the same part layout, because
  the upload part size is decided once per upload from deterministic inputs
  (loop 4). Sync tools that compare ETags (rclone, `aws s3 sync`, user
  checksum scripts) therefore do not re-upload.
- No tuning of timeouts, retry counts, TLS, auth, SMB dialects, signing or
  encryption, or the runtime thread counts (`FSFAST_WORKER_THREADS`).
- No daemon and no coordination across hosts. Within one host, processes
  that tune the same endpoint see each other only through small heartbeat
  files in the profile directory (level 3), so N workers do not each claim
  the whole endpoint.
- No telemetry leaves the machine. No trained models are shipped.

#### Knob inventory

"Level" is the level of the tuner that owns the knob (see the next
subsection). Defaults are today's values. Every resource has exactly one
owning controller; other knobs that touch it are derived from that owner,
never probed on their own.

| Knob | Backends (option names) | Default today | Adaptive today? | What the tuner will do | Level |
|---|---|---|---|---|---|
| Concurrent requests per endpoint (**owner of total in-flight requests**) | S3/GCS/Azure/HTTP: `limit_per_host`, S3 `config_kwargs.max_pool_connections` (`crates/fsfast-http-transport/src/config.rs:390`, `crates/fsfast-s3/src/options.rs:325`) | AIMD starts at the cap of 64 in every backend (the HTTP backend since 2026-12-25, from 16 before; the transport's own default is 16, `config.rs:49`), S3 with a cap of 256 | Yes: loss-based AIMD per host, per client | Move the limiter into the per-endpoint registry so instances share it; keep learned state when an idle entry is evicted. Add a utilization-gated throughput hill climb (probe up and down on the delivered rate). Throttle governor in front of it | 1 |
| Throttle recovery / adaptive retry | S3 `retries.mode` (accepted, **ignored**: `crates/fsfast-s3/src/options.rs:407`); GCS retry delays (`crates/fsfast-gcs/src/options.rs:150-156`) | Retry with full jitter, 100 ms–20 s (`crates/fsfast-engine/src/retry.rs:43-50`); `Retry-After` honoured | Partly: one AIMD cut per decrease generation | Token-bucket rate governor with CUBIC-style recovery and a time-based epoch. Makes `retries.mode="adaptive"` real | 1 |
| HTTP connections per host (h2) | `http2` (`config.rs:213`, on by default); GCS and Azure negotiate h2 by ALPN | One h2 connection per host carries all streams | No | For h2 endpoints, the number of h2 connections is the knob that adds bandwidth (streams on one connection share one congestion window). Probed on the per-connection rate | 1 |
| Ranged-GET part size | S3/GCS/Azure `request_size`; HTTP `block_size`; Python `open(block_size=…)` | 8 MiB in Rust, the CLI and Python `open()` (Python's `block_size` class default, 50 MiB for S3 and 16 MiB for GCS, sizes only block-cache blocks and upload parts, not ranged GETs; F-a0-011); HTTP 5 MiB (`crates/fsfast-http/src/lib.rs:67`) | No | Part size from the single-connection rate × TTFB plus a retransmit-cost term, within [4 MiB, 64 MiB] in 1 MiB steps | 1 |
| Ranged-GET streams per read | `max_concurrency` (S3/GCS/Azure); HTTP fixed at 8 (`crates/fsfast-http/src/lib.rs:73`) | 16 | No (only the budget gates them: `crates/fsfast-engine/src/parallel.rs:43`) | **Derived, never probed:** min(endpoint limit ÷ active readers, ⌈2 × BDP ÷ part⌉), within the budget share | 1 |
| Upload part size | S3 `part_size`; Azure upload block; PartSizer (`crates/fsfast-engine/src/upload.rs:157-255`) | S3 16 MiB, Azure 8 MiB; fixed doubling schedule | No (a fixed schedule) | Decided once at upload start from (expected size, profile or pinned value), deterministic for that input; per-backend limits from `UploadConfig` (`min_part_size`, `max_part_size`, `max_parts`); optional equal-parts mode. Never changed during an upload | 3/4 |
| Upload concurrency | S3 `max_concurrency`; Azure `upload_concurrency` | 16 / 8 | No | Online, as a derived share of the endpoint limit, driven by PUT delivery rate | 1 |
| GCS resumable chunk | `upload_chunk_size` (`crates/fsfast-gcs/src/options.rs:222`) | 16 MiB (256 KiB steps, max 256 MiB) | No | The only GCS upload knob, because one chunk is in flight (`crates/fsfast-gcs/src/write.rs:1-30`). Chunk sizes do not change the stored object, so it is tuned online between chunks, with a retransmit-cost term | 1 |
| Coalescing gap | `IoHints.coalesce_gap`; every coalescing site (core `cat_ranges` `fs.rs:484`, GCS vectored read `read.rs:507`, local handles `handles.rs:230`, `plan_ranges` `crates/fsfast-py/src/ops.rs:754-816`) | 1 MiB object stores; 64 KiB SMB/local; 256 KiB SFTP; guard 64 KiB | No | One shared planner in fsfast-engine: Arrow's BDP rule plus price-weighted request and byte costs (loop 6) | 1 |
| Maximum coalesced range | `IoHints.max_coalesced` | 32 MiB (object stores) | No | gap × f/(1−f), f = 0.9, capped at 64 MiB | 1 |
| Readahead window | `ReaderConfig` (`crates/fsfast-engine/src/reader/mod.rs:131-161, 473`); Python `cache_options` | min 256 KiB, max 8 × request_size within [1, 128] MiB (128 MiB for Python S3 today) | Yes: per handle, binary, resets to 0 | The level 2 classifier picks the strategy; the maximum comes from the BDP; a cap on wasted bytes per file | 2 |
| Block cache size | `cache_options.maxblocks` | 32 blocks (`reader/mod.rs:57-75`) | No | ARC-style ghost hits size it within the budget | 2 |
| Write-behind buffer for small writes | `FsfastFile` write buffer (block size) | the block size | No | Sized per file from observed write sizes, within the budget share | 2 |
| Hedged-request delay | new (§4.5 "Hedged requests", not yet implemented) | off | No | Hedge a small GET after its size bucket's p95 TTFB; extra requests charged to the request bound; off under `"cost"` | 1 |
| Listing fan-out | `find`/`walk` prefix-parallel listing (§4.5) | fixed | No | Number of concurrent prefix listings, as a derived share of the endpoint limit | 1 |
| SFTP outstanding requests | `max_inflight` (`crates/fsfast-sftp/src/options.rs:308-309`, accepts 1–1024) | 64; slow start from 8 (`handle.rs:44`) | Grow only, per handle | Window = BDP ÷ request size, with Vegas-style decrease on RTT inflation | 1 |
| SFTP request size | `read_chunk_size`/`write_chunk_size` | Server `limits@openssh.com`, else 32 KiB (`crates/fsfast-sftp/src/session.rs:46`) | No | Stays at the server limit online; only `fsf tune` may lower it | 4 |
| SMB outstanding requests | `max_inflight`, `max_credits` (`crates/fsfast-smb/src/config.rs:242,251`) | 16 per operation; target 2048 credits | Server credits only | Window = BDP ÷ request size, capped by `credits.available() ÷ credit_charge(request size)` (⌈len ÷ 64 KiB⌉ credits per request). Credit starvation counts as a throttle signal | 1 |
| SMB read chunk | `read_chunk_size` (`config.rs:245`) | 2 MiB, clamped to MaxRead | No (clamped once) | A one-rung-at-a-time ladder {512 KiB … MaxRead} | 1 |
| SMB write chunk | `write_chunk_size` (`config.rs:248`) | 2 MiB | No | Offline only: writes swung up to 3× with no pattern (`docs/dev/wave2-reports.md:92`) | 4 |
| Connections (SMB, SFTP) | `connections` (`crates/fsfast-smb/src/config.rs:254`, `crates/fsfast-sftp/src/options.rs:305`) | 4, created lazily | Lazy growth to the cap | Add a connection when a probe shows the aggregate rate rises (per-channel crypto limit). The existing 5 s backoff (`crates/fsfast-sftp/src/pool.rs:28-30`) applies only after a failed connection attempt; probes have their own epoch | 1 |
| Batch fan-out | Python `batch_size` (`python/fsfast/_base.py:170, 218-227`); S3/GCS delete concurrency 16/32 (`crates/fsfast-s3/src/ops.rs:28-32`, `crates/fsfast-gcs/src/ops.rs:20`) | 1280 or `io_hints().max_concurrency` (16) | No | A derived share of the per-endpoint limit instead of a fixed 16. At 20 ms RTT, 16-way gives about 800 files/s against the references' about 6,400 (`docs/BENCHMARKS.md:594-612`) | 1 |
| Parquet footer prefetch | none (new) | none | No | Learned footer size per endpoint and suffix (level 2) | 2 |
| Pool idle size, `rotate_dns` | `pool_max_idle_per_host`, `rotate_dns` (`config.rs:158, 196`) | per-host maximum; off | No | Profile-only: set from the profile or `fsf tune`, never moved online | 3 |
| Copy part size | S3 `copy_part_size` | 64 MiB | No | Profile and `fsf tune` only | 3/4 |
| Memory budget | `FSFAST_MEMORY_BUDGET` (`crates/fsfast-engine/src/budget.rs:51`) | min(2 GiB, RAM/4) per process | Implicit pressure, not recorded | **Not tuned.** It is the hard cap for every controller, and controllers aim well below it (see "Memory"). When the user has not set it and level 3 sees N fsfast processes on the host, the default becomes min(2 GiB, RAM ÷ (4 × N)). It becomes visible in `stats()`, and Python can resize it (`budget.rs:156`) | — |

Knobs with no option name today (coalescing gap, maximum coalesced range,
readahead maximum, h2 connections per host, hedge delay) get fsfast-only
options (`coalesce_gap`, `max_coalesced`, `readahead_max`,
`http2_connections`, `hedge_after`) so that users and `fsf tune` can pin
them.

#### Structure: where it lives

- **`fsfast-engine::tune`** holds the controllers. Each one is a pure state
  machine, `(state, Observation) → (state, Decision)`, with no I/O,
  clock or RNG of its own. This makes the controllers unit-testable and
  able to replay traces, and lets shuttle and loom model them (DST_PLAN
  §4.6).
- **`EndpointRegistry`** is a value, not a process static. It is passed as
  `Arc<EndpointRegistry>` through the HTTP client builder and the backend
  constructors (SMB and SFTP pools take it the same way). Production code
  uses `EndpointRegistry::process_default()`, created lazily; a DST world
  installs its own through a seam modelled on `localio::install`
  (`crates/fsfast-core/src/localio.rs:537`), which returns a guard and
  drops the registry with the world, so no learned state leaks between
  worlds run one after another in one process. The lazily created default
  is listed explicitly in the DST lint allow-list (DST_PLAN §4.2, "Global
  state"). Two processes are modelled as two registries in one world.
- **Entries** are keyed by `EndpointKey { protocol, host, port, namespace
  (bucket, container or share), optional prefix, negotiated HTTP version }`.
  Each entry holds the shared limiter, the live `TunedHints`, aggregated
  Stats, the decision log and the profile state. S3, GCS and Azure
  filesystem instances are not bound to a bucket, and S3 resolves its host
  and region lazily (`crates/fsfast-s3/src/lib.rs:187-203`), so an entry is
  created on the **first request** to each (endpoint, namespace), after host
  and region resolution. That is when the registry loads the matching
  profile from the store and applies it. A client shared across buckets
  still gets one entry per bucket. Profiles therefore work identically for
  Python, the `fsf` CLI and Rust users; fsfast-py does no profile loading
  of its own. When the registry evicts an idle entry (the successor of
  today's `MAX_TRACKED_HOSTS` rule), it keeps the learned estimators in a
  compact cold map and hands them to the profile store, instead of
  dropping them.
- **Pins per instance.** The fsspec instance cache stays as it is. Two
  instances with different options that talk to one endpoint share its
  limiter; a per-instance pin (for example `max_concurrency=8`) is a local
  semaphore layered on top of the shared limiter, never a change to it.
- **Dynamic hints.** `TunedHints` holds atomics. Handles take a snapshot
  per operation, not per open, so long-lived handles follow the tuner.
  `FileSystem::io_hints()` is already a method, so making it return a live
  snapshot needs no core trait change; only the handle-level copies of
  `self.inner.hints` (for example `crates/fsfast-s3/src/read.rs:222, 304`)
  change. `IoHints` in core stays as it is.
- **One range planner.** The amplification guard and the cost-aware gap
  (loop 6) move into a shared planner in fsfast-engine (or into core as an
  additive function, decided in the core ADR). Every coalescing site
  (core's default `cat_ranges`, the GCS vectored read, local handles,
  `plan_ranges` in fsfast-py) calls it with the gap from the backend's live
  `io_hints()`, so Rust, CLI and Python callers get the same plan.
- **Observations.** `record_request` (`crates/fsfast-engine/src/stats.rs:295`)
  gains bytes, TTFB, the request's price class (GET/HEAD versus
  PUT/POST/LIST/COPY), the in-flight count and limit at issue, whether a
  caller was waiting for the result (the app-limited flag of level 1), and
  the negotiated HTTP version. This adds size-bucketed latency histograms.
  Without them, throughput per request size cannot be measured today.
- **Explicit options.** `OptionReader` (`crates/fsfast-core/src/options.rs:54-208`)
  gains an additive record of the keys that were present. Per-open values
  get the same treatment: the Python classes (S3, GCS, Azure, HTTP, SMB,
  SFTP, local) pass `None` for `block_size`, `cache_type` and each
  `cache_options` key unless the caller supplied it, and the class default
  travels next to it as a separate "effective default" value. A per-backend
  table maps option names to knobs and to their pin kind (below). Today
  only some options track this (S3's `default_block_size` flag,
  `crates/fsfast-s3/src/options.rs:125`).
- **The known "default looks explicit" bug blocks level 2.** Until A0a
  and A0b land, every Python open reports its `block_size` (`_s3.py:620`,
  `_gcs.py:568`), its `cache_type` (`_s3.py:622`, `_file.py:68, 107`) and
  its `cache_options` `request_size`/`concurrency` (`_file.py:110-111`) as
  user-set, so all of them would count as pins and level 2 would never run.
  A0a (Python) and A0b (Rust) fix the plumbing without changing the
  effective values; a test checks that a default `fs.open()` reports
  source `default`, not a `user-*` source, in `stats()["tuner"]`.

**Timescales and ownership.** Loops that share a bottleneck oscillate when
they react to each other. Each resource therefore has one owner, the loops
are separated by timescale, and only one size knob per endpoint probes in
any epoch. The scheduler hands out a probe token in turn, with a seeded
random phase per process so that processes do not probe in lockstep.

| Loop | Owns | Reacts every | Signal |
|---|---|---|---|
| Throttle governor | Request rate ceiling | Response (ms), at most one cut per time epoch | 429, 503 SlowDown, credit starvation, SFTP stall, timeouts |
| Per-endpoint limiter | Total in-flight requests (streams per read, upload concurrency, batch and listing fan-out are derived shares) | Time epoch: max(2 × min RTT, 100 ms) | Delivery rate (hill climb), utilization |
| Size knobs (part, request, chunk, gap, readahead maximum, h2 connections, SMB/SFTP connections) | Their own value | Size epoch: ≥ 2 s and ≥ 32 backlogged samples (constants calibrated, see "Objective") | Per-request efficiency |
| Per-file strategy | One file's readahead and cache | Per open file | Access pattern |
| Profiles | Starting values | Per session | Aggregated estimates |

#### Level 1: online control loops

All size and concurrency controllers share one shape, borrowed from BBR:
- **App-limited samples.** fsspec use is often app-limited: pandas or Arrow
  decode between reads, and a Python consumer drains slowly. A sample is
  tagged app-limited when, at issue, the in-flight count was below the
  limit or window or no caller was waiting (BBR's `is_app_limited`).
  App-limited samples never raise the BtlBw maximum and never enter probe
  comparisons; when most of an epoch is app-limited, the controller skips
  probes and growth for that epoch, and the knobs stay where they are
  instead of ratcheting down towards the consumer's pace.
- **Estimators:** the windowed maximum of the backlogged delivery rate over
  the last 10 epochs (BtlBw), the windowed minimum of TTFB or RTT over 10 s
  (RTprop), and a cached **single-connection rate**: the per-connection
  delivery rate measured while few requests were in flight, refreshed
  during floor re-measurement. These are not averages: cloud latency is
  heavy-tailed.
- **States:** STARTUP doubles the knob while the backlogged delivery rate
  grows at least 25% per epoch, and leaves after 3 epochs without growth.
  Then a probe cycle repeats: one epoch at ×1.25 (UP), one epoch at ×0.8
  (DRAIN), then six epochs holding. Its phase starts at a seeded random
  offset.
- **Comparison and hysteresis:** probes are interleaved as A/B/A sub-epochs
  and judged on per-request efficiency (see "Objective") with a paired test:
  Mann–Whitney on per-request rates, or a sequential probability ratio test
  that stops as soon as the evidence suffices. A new value is kept only if
  the test passes at the deadband. A decrease needs two failed comparisons
  in a row. Throttle reactions skip this and act at once.
- **Floor re-measurement:** if the minimum RTT has not been refreshed for
  10 s, concurrency drops to half for max(1 RTT, 200 ms). This keeps
  queueing delay that the tuner caused out of the baseline, and refreshes
  the single-connection rate.
- **Bounds:** each knob lives in [floor, ceiling]. The ceiling is the
  smallest of the user's cap, the hard cap and the knob's memory target
  (see "Memory" and "Safety rules").

The loops:

1. **Throttle governor (per endpoint).** A throttle cuts a token-bucket
   rate by 0.7, at most once per time epoch of max(2 × min RTT, 100 ms).
   This is deliberately time-based, unlike today's decrease-generation
   rule, so that a burst of 503s from requests issued before the cut counts
   once. The rate recovers along a CUBIC curve towards the rate where the
   throttle happened, plus a seeded jitter so that workers sharing a prefix
   do not recover in step. `Retry-After` is honoured. This governor is
   separate from throughput probing, so a 503 storm is never read as "the
   link is slow". S3 raises prefix capacity gradually, so a 503 burst right
   after a ramp changes the session's rate but not the saved profile,
   unless the throttling lasts more than 60 s. The retry total-deadline
   error is not congestion (see DST_PLAN §8.1, candidate 7: `retry.rs:201`,
   `aimd.rs:113`).
2. **Per-endpoint limiter** (the owner of total in-flight requests). AIMD
   stays for loss. A throughput hill climb is added (changed 2026-12-16;
   the first design was a Gradient2-style latency controller, which read a
   stationary mix of fast and slow operations as queueing and cut the limit
   to 1, and could not regrow without first-byte samples: findings F-a1a-5
   and F-a1a-7). STARTUP doubles the limit while the delivery rate keeps
   growing. The steady state holds the limit, then probes a larger one
   (+25%, doubling after each kept probe) and keeps it only if the
   delivered rate rose by at least 7% of the step (never less than 2%);
   otherwise it returns to the limit that was in place and waits twice as
   long (10 epochs, up to 600). After a rejected upward probe it tries a
   smaller limit (never below half the best limit seen, and compared with
   the rate at the start of the chain so that small losses cannot add up)
   and keeps it when the rate stays within 2%. It never lowers the limit
   by itself: cuts come from AIMD on throttles and timeouts, and the
   controller continues from the real limit. Probes run only on backlogged
   epochs (an app-limited epoch ends a probe at its old limit) and need no
   first-byte samples. The same utilization gate applies as before
   (`in_flight × 2 ≥ limit`). TTFB is no longer a control signal; it still
   feeds the RTT floor (which moves passively to the lowest recent sample
   after 10 s, on a rise of at least 1.5×), the epoch length and loop 7.
   This replaces the dormant `latency_aimd` path. On h2 endpoints, total
   streams and the number of h2 connections are separate: the limiter owns
   streams, and the connection count is a size knob probed on the
   per-connection rate. Derived shares (streams per read, upload
   concurrency, batch and listing
   fan-out, hedges) are recomputed from the limit each epoch, never probed.
3. **Ranged GET: part size, with derived streams** (S3, GCS, Azure, HTTP).
   The joint target is streams × part ≈ 2 × BDP, where BDP = BtlBw × min
   TTFB, within the memory target. Only the part size is probed. Its
   starting point is the smallest part whose TTFB overhead is at most 10%,
   computed from the cached single-connection rate r₁ (not from the rate
   per stream at the current stream count, which falls as streams rise on a
   shared bottleneck and would shrink parts and multiply requests):
   part ≥ 9 × TTFB × r₁, rounded up to 1 MiB and kept within [4 MiB,
   64 MiB]. The retransmit term (below) lowers it on lossy links. Streams
   per read = min(endpoint limit ÷ active readers, ⌈2 × BDP ÷ part⌉). On
   h2, r₁ is measured per connection and extra bandwidth comes from more
   h2 connections (loop 2), not from more streams. Reads below 2 × part
   are not split (today's rule in `crates/fsfast-s3/src/read.rs:219-235`,
   rclone's cutoff), because splitting a small object only adds requests.
4. **Uploads** (PartUploader, `crates/fsfast-engine/src/upload.rs:121-153`).
   **Part size is not tuned online.** At upload start it is a deterministic
   function of (expected size, profile value or pinned value): CRT-style
   max(min part, expected size ÷ 9,000, profile value), with the PartSizer
   schedule as the floor so the part limit holds when the size is unknown.
   Limits come from the backend's `UploadConfig` (`min_part_size`,
   `max_part_size`, `max_parts`: S3 [5 MiB, 5 GiB] and 10,000 parts; Azure
   up to 50,000 blocks of up to 4,000 MiB with no 5 MiB minimum), not from
   one global cap. An equal-parts mode (every part but the last the same
   size) can be turned on for S3-compatible stores that require it, and
   profiles for such endpoints record it. The same file with the same
   profile always gets the same layout and the same multipart ETag; a
   profile update changes the layout only for later uploads. Upload
   concurrency is tuned online as a derived share of the endpoint limit.
   For GCS, only the resumable chunk size is tuned, between chunks, because
   one chunk is in flight and chunk sizes do not affect the stored object:
   chunk ≥ 9 × RTT × bandwidth, in 256 KiB steps, at most 256 MiB, within
   the memory target and lowered by the retransmit term.
5. **SFTP and SMB windows.** outstanding = clamp(⌈gain × BtlBw × min RTT ÷
   request size⌉, 2, ceiling), where gain is 2 in STARTUP and follows the
   probe cycle afterwards. Vegas-style decrease: queue = window × (1 − min
   RTT ÷ RTT), shrink when the queue is more than 4 requests. This
   replaces the SFTP slow start that only grows. On SMB the ceiling is
   `credits.available() ÷ credit_charge(request size)`, since a request of
   len bytes costs ⌈len ÷ 64 KiB⌉ credits, and `max_inflight`. The window is
   per connection and shared by the handles on it. Connections grow by
   probe, as in the inventory.
6. **Coalescing gap** (the shared planner). Bridging a gap of g bytes saves
   one request and costs g wasted bytes. In seconds:
   bridge if g ÷ bw + λ_b·g ≤ TTFB + λ_GET, where λ_GET is seconds per GET
   request and λ_b seconds per byte, both derived from prices and the value
   of time (see "Objective"). With both λ at zero (`"throughput"`) this is
   Arrow's `MakeFromNetworkMetrics` rule: gap = TTFB × bandwidth. When
   egress is billed, λ_b dominates (one GET costs about as much as a few
   KiB of egress), so the gap shrinks to almost nothing; in-region it is
   close to Arrow's rule. The maximum coalesced range is gap × f/(1−f) with
   f = 0.9, capped at 64 MiB. The amplification guard (bridge only if the
   gap is at most the useful bytes it joins) stays as a hard bound, except
   under `"throughput"`. Evidence: with the 1 MiB gap, 500 random 64 KiB
   reads fetched 163 MiB to return 31 MiB. The guard took HTTP W6 from
   0.72× to 2.50× but made Azure W6 25% slower (`docs/BENCHMARKS.md:530-560`).
   A fixed gap cannot be right for both.
7. **Readahead maximum.** max_readahead = 2 × r₁ × TTFB, within [1 MiB,
   128 MiB]. The level 2 classifier decides whether readahead runs at all.
8. **Hedged requests.** For small GETs, a hedge is sent when a request
   exceeds its size bucket's p95 TTFB; the delay follows the p95. Hedges
   are charged to the request bound; when the bound is reached, hedging
   stops. Off under `"cost"`.
9. **Listing fan-out.** The number of concurrent prefix listings in
   `find`/`walk` is a derived share of the endpoint limit, with LIST priced
   in the PUT/POST/LIST class.

**Retransmit cost.** Bigger parts and chunks are not free on lossy or
throttled links: a failed 64 MiB part or a 256 MiB GCS chunk is resent in
full. Size controllers add the expected retransmit cost
p_fail(size) × size to their objective, with p_fail estimated from the
observed per-request mid-body error rate per byte, and step the size down
towards its floor when the request error rate exceeds 1% (calibrated in the
fault-proxy tier).

**Memory.** Controllers set targets. The budget still gates every buffer,
so a target can never exceed it. Controllers aim at no more than 50% of the
budget in total; a knob goes above its share of that 50% only when the
extra gain passes the deadband in the paired test. A buffer that fails
`try_acquire` because of budget pressure is an observation: if more than
10% of a probe's acquisitions fail, the controller stops raising the knob.
This does not count as congestion. Open files get a fair share: each gets
at least `min_readahead`, and the rest is divided by demand. The per-host
process count from level 3 shrinks the default budget (inventory), so 8
Dask workers on one host do not together reach 2× RAM. Peak budget use
caused by the tuner is shown in `stats()`.

**Instability.** An oscillation detector freezes a knob at its best median
value for 60 s if it reversed direction 4 times in 8 epochs, or if the
coefficient of variation of the **epoch means** of efficiency over the last
8 epochs exceeds a threshold calibrated from the netem and fault-proxy
noise (a starting guess of 30%; per-request CoV is not used, since it is
routinely far above that on S3). After 3 freezes in 10 minutes, the
endpoint falls back to the better of the profile values and the defaults,
for the rest of the session. A probe that raises the non-throttle error
rate more than 2× is reverted at once.

#### Level 2: access-pattern classifier

Each open read handle (`FileReader`, `reader/mod.rs`) and each vectored
call is classified from a sliding window of its last 16 reads: offsets,
lengths, distance from EOF, up to 4 interleaved stream cursors (as Linux
readahead and ZFS zfetch track them), and the file size. The path suffix
(`.parquet`, `.zarr` chunk keys) is a prior only.

| Class | Detected by | Strategy |
|---|---|---|
| Unknown (first 2 reads) | — | Today's behaviour (`min_readahead`) |
| Sequential scan | ≥ 3 reads that start where a cursor ended | Window grows ×4 then ×2 (Linux); the next fetch starts at half the window; reads ≥ 2 × request size bypass the cache (today's rule); blocks are not kept after use, so a scan does not evict the hot set. A non-sequential read halves the window instead of resetting it |
| Interleaved sequential (Parquet columns read in parallel, readers with lookahead) | 2–4 cursors, each sequential | One window per cursor; their total stays within the file's budget share |
| Footer then columns (Parquet, ORC, zip central directory) | First read within the last 64 KiB or at size − 8, then reads elsewhere | Fetch a learned footer size (per endpoint and suffix: starts at 64 KiB, follows the observed p95, at most 8 MiB); pin footer blocks in the cache; column ranges go through the shared range planner |
| Random lookups (zarr/COG chunks, index probes) | No sequential runs, small reads | Readahead off; read exactly the range, 4 KiB aligned (as `plan_ranges` does); small-block LRU; coalescing only within one call |
| Small whole file | Size ≤ max(`min_readahead`, 1 MiB) and first read at offset 0, or a second sequential read on a file ≤ 2 × request size | One request for the whole file. A first read on a larger file grows readahead geometrically from the read size instead, so format sniffing (xarray, `open_files`, magic-byte checks) costs one small request per file. Whole-file bytes count towards the waste cap |

Within a class, a few discrete strategies compete through discounted UCB
(γ = 0.95 per file), per (endpoint, class). Examples: footer of 64 KiB,
the learned p95, or the whole file if it is under 8 MiB; readahead maximum
×1 or ×2. The reward is the file's efficiency under the objective. Ties are
broken through the entropy seam. Ghost-hit counts (ARC) on recently evicted
blocks size the block cache within the budget. Wasted prefetch is capped:
when a file has wasted max(8 MiB, 25% of the bytes it consumed), prefetch
stops for that file.

Explicit hints win. A `cache_type`, `block_size` or `cache_options` key
that the caller actually supplied (after the A0a plumbing fix, not the class
default) is recorded and never overridden. `cache_type="none"` turns the
classifier off for that file. `fsspec.parquet.open_parquet_file` passes
known ranges, which count as explicit too.

#### Level 3: persistent profile store

| Aspect | Decision |
|---|---|
| Location | `$FSFAST_TUNE_DIR`, else the platform cache directory: `$XDG_CACHE_HOME/fsfast/tune/` (Linux), `~/Library/Caches/fsfast/tune/` (macOS), `%LOCALAPPDATA%\fsfast\tune\` (Windows). A cache, so deleting it is always safe. Directory mode 0700, files 0600. If the default directory is on NFS or another network filesystem (detected through the filesystem type where the platform reports it), the store runs memory-only unless `FSFAST_TUNE_DIR` names a local directory |
| Key | `EndpointKey` (protocol, host, port, bucket/container/share, optional prefix depth, default 0, negotiated HTTP version). The client network is **not** part of the key: a coarse fingerprint (default-route interface name and a hash of the gateway address or MAC, where available) is stored as a weak hint only. Each endpoint keeps up to 4 profiles, one per RTT bucket (< 2 ms, 2–20 ms, 20–80 ms, > 80 ms); the first requests' measured min RTT chooses among them, and the fingerprint only breaks ties. User names and credentials are never part of the key |
| Files | Per writer: `<first 16 hex of sha256(key)>.<pid>.<rand>.json`, the random part from the entropy seam. Plus heartbeat files `peers/<key hash>.<pid>.<rand>` refreshed every 10 s while a process tunes that endpoint |
| Contents | `schema`, fsfast version, key, created/updated/expires, `source` (`online` or `fsf-tune`), sample count; **estimator state** with intervals (BtlBw, min RTT, TTFB per size bucket, single-connection rate, error rate); per knob `{value, lo, hi, confidence}`, both the per-process value and the aggregate across concurrent tuners, with the number of concurrent tuners seen; per pattern class (footer size, chosen strategy); exploration arms (below); equal-parts requirement; last throttle rate and time; provenance (objective, trace hash for `fsf tune`, network hint) |
| Versioning | An integer `schema`. A newer schema than the reader knows: read nothing, never overwrite. An older one: migrate or discard. A new fsfast minor version: use as a prior with confidence halved. A new major version: discard |
| Expiry and validation | TTL 7 days after the last update for `online`, 30 days for `fsf-tune`. Confidence halves every 2 days of age. **Fast validation:** after the first 8 requests, if measured min RTT or BtlBw is outside the stored interval, the profile is dropped for this session at once and the defaults apply (the RTT bucket may select another profile). `fsf tune --forget` and `fsfast.tuning.forget()` delete entries |
| Trust | Profiles are untrusted input. On load (Unix), files not owned by the current uid or that are group- or world-writable are rejected; files are opened with `O_NOFOLLOW`; temp and heartbeat files are created with `O_EXCL` under random names; files over 64 KiB are rejected; the schema is validated strictly; every value is clamped to the hard caps and used only as a prior with bounded confidence. A profile whose values would raise requests or billed bytes above the default plan by more than 10% is ignored until online measurement confirms it. Each rejected file logs a WARN |
| Privacy | No paths, object keys, credentials, user names or payloads. Host and bucket names are stored in clear, so that users can audit and delete profiles; `FSFAST_TUNE_HASH_NAMES=1` hashes them too |
| Multi-process safety | Lock-free. Each process writes only its own fragment, by temp file + fsync + atomic rename. Readers merge all fresh fragments for a key (per knob, weighted by sample count and recency) and garbage-collect fragments older than the TTL, keeping the directory to at most 1,000 keys. No advisory locks are used, so NFS lock semantics do not matter. Saves happen at most every 60 s and at close or interpreter exit, **after any session with at least 32 backlogged samples**, even if no knob moved: the estimators let the next process compute starting values with the loop formulas. An unwritable directory means memory-only operation (a debug log line). After fork, the child resets its save timer and gets a fresh fragment name (§4.4 fork safety) |
| Concurrent tuners | The number of fresh heartbeat files for an endpoint is N, the tuners on this host. Starting concurrency is the stored aggregate ÷ N (never above the per-process value), ramping from there with STARTUP; a lone process after a contended run starts from the per-process value instead. N also shrinks the default memory budget (inventory). Where heartbeats cannot be written, N = 1 and starting concurrency is the per-process value halved |
| Short processes | Most fsspec processes open a few files and exit. Each may try one bounded perturbation (one knob, one √2 step) within its probe budget, chosen through the entropy seam; its result is stored as an arm in the profile, and arms are combined across processes as a bandit (discounted UCB), so many short runs together tune what none could alone |
| `localio` | Profile I/O goes through `fsfast_core::localio`, so simulated worlds can test the merges. The store needs `read_dir`, no-follow and exclusive open flags, and owner and mode in `metadata`, which `localio` lacks today. These are additive, backward-compatible extensions recorded in a core ADR and coordinated with DST Phase 0 (the seam) and Phase 4 (its simulated backing) |
| Use | Lazy, in fsfast-engine, on the first request to each (endpoint, namespace), after host and region resolution (see "Structure"). Values apply only to knobs the user did not pin. They are the controllers' starting points, with bounds from the stored interval. Online loops keep running unless `autotune="profile"` |

#### Level 4: offline `fsf tune`

- **Traces.** `fsfast.tuning.record(path)` (a context manager),
  `FSFAST_TRACE=path`, or `--record` on `fsf` commands. The workload trace
  schema is defined in `fsfast-engine::tune::trace`. The format is
  Darshan-like: zstd-compressed JSON lines. A header carries the schema,
  fsfast version, protocol and endpoint key. Each event holds a timestamp
  in µs, a task id, the op, a path id (salted hash), offset, length, bytes
  returned, error kind and duration. File sizes are recorded per path id.
  There are no payloads. `--keep-paths` stores real paths for in-place,
  read-only replay. A workload driver in `fsfast-sim` consumes this schema
  (DST workloads, DST_PLAN §4.4) and folds each replayed event into the
  simulation's trace hash (`crates/fsfast-sim/src/trace.rs`, which records
  event digests, not structured events). The W1–W8 workloads of `fsf bench`
  (`crates/fsfast-cli/src/bench.rs`) are built-in traces.
- **Replay.** By default, against synthetic objects of the recorded sizes
  in a scratch prefix (`--scratch s3://bucket/tmp/`), each run under its
  own `fsf-tune-<run id>/` sub-prefix. With `--keep-paths`, against the
  recorded objects, read-only. `fsf tune` refuses to write outside the
  scratch prefix. It deletes what it created and aborts multipart uploads
  on exit, including on Ctrl-C; because SIGKILL or OOM can skip that, every
  run starts by listing and aborting stale multipart uploads and deleting
  leftover objects under earlier `fsf-tune-*` sub-prefixes, and `--plan`
  suggests a lifecycle rule on the scratch prefix (abort incomplete
  multipart uploads after 1 day, expire objects after 1 day).
- **Billing traps.** Before an in-place replay, `fsf tune` HEADs a sample
  of the recorded objects and refuses non-Standard storage classes (S3
  Standard-IA, One Zone-IA and Glacier Instant Retrieval charge per GB
  retrieved; Glacier objects fail outright; GCS Nearline/Coldline/Archive
  and Azure Cool/Cold/Archive likewise) and requester-pays buckets, unless
  `--allow-retrieval-fees` is given. It asks whether egress is billed for
  this client (`--egress-billed`), which feeds the objective.
- **Search.**
  1. Classify the trace (level 2 classes, sizes, read/write mix).
  2. Start from the class prior and the stored profile.
  3. Select at most 6 relevant knobs: no upload knobs for a read trace, no
     coalescing knobs without vectored reads. Use ladders in steps of √2.
  4. Successive halving: 12–16 configurations (the prior plus a seeded
     Latin hypercube) on short replay slices (10% of the trace or 30 s).
     Keep the best third, triple the slice, and repeat until 2 remain.
  5. Optionally refine with Bayesian optimisation (GP, expected
     improvement). Stop when the expected improvement is under 5%
     (CherryPick).
  6. Validate the winner, the runner-up and the defaults on held-out trace
     segments, interleaved A/B/A/B three times, with the same paired test
     as the online loops. The winner is emitted only if it beats the
     defaults by more than the deadband at that test's confidence and stays
     within the objective's request bound. Otherwise the output is "keep
     the defaults".
- **Budgets.** `--max-requests` (default 20,000), `--max-bytes` (default
  2 GiB), `--max-time` (default 10 min) and `--max-cost` with
  `--price-per-1k-requests` (per class) and `--price-per-gb`. There are
  built-in price estimates for the standard tiers of S3, GCS and Azure,
  marked as estimates. `--plan` prints the expected requests by class,
  bytes, synthetic objects created (their PUT-class requests and storage)
  and the estimated cost before anything runs; `--max-cost` counts all of
  them. When a budget runs out, the best result so far is emitted and
  marked partial.
- **Burst credits.** A sustained drop of more than 30% for 30 s during the
  run triggers a warning, and the defaults are measured again at the end,
  as a control.
- **Output.** (1) A pinned `storage_options` dict, as JSON or a Python
  literal, using the reference option names where they exist
  (`max_concurrency`, `request_size`, `part_size`,
  `config_kwargs={"max_pool_connections": …}`, `max_credits`, …) and the
  fsfast-only names otherwise. (2) A profile file (`source: fsf-tune`),
  saved to the store with `--save` or written with `--out`. (3) A report:
  the trial table with efficiency, requests by class, bytes and intervals,
  and the winner against the defaults.

#### Objective

The controllers compare two settings, A and B, in interleaved sub-epochs
(online) or in replay trials (offline). Wall-clock throughput is not
compared directly: it depends on how fast the application asks for data,
which changes from epoch to epoch. The measure is **cost per useful byte,
expressed in seconds**, computed from requests issued while backlogged:

C = t + Σ_class λ_class · n_class + λ_e · F (+ w_l · p99 under `"latency"`)

- t is time per useful byte for backlogged requests issued at the same
  concurrency (the inverse of the backlogged delivery rate); useful bytes
  are bytes delivered to the caller, not bytes fetched.
- n_class is requests per useful byte, per price class: GET/HEAD, and
  PUT/POST/LIST/COPY (about 12.5× a GET on S3). Prices come from a
  per-provider table (S3, GCS, Azure; zero for SMB, SFTP, local and HTTP
  unless the user sets prices).
- F is fetched bytes per useful byte, so waste is counted; λ_e is non-zero
  only when egress is billed (`autotune_egress_billed`, default `False`,
  which suits in-region use; `fsf tune` asks). When billed, egress
  dominates request cost by roughly 100–200× per MiB of gap.
- λ_class = price_class ÷ V and λ_e = price_per_byte ÷ V, in seconds per
  request and seconds per byte, where V is the value of time
  (`autotune_value_of_time`, in currency per hour of wall time).
- Retransmit cost enters through t (resent bytes take time) and through
  the size controllers' p_fail term.

B wins if log(C_A ÷ C_B) passes the deadband in the paired test. Log
ratios make large steps symmetric: halving the part size doubles requests,
and that is judged by its real cost, not by a linear elasticity. On top of
the objective, every preset has a **hard request bound**:
R_max = default plan × (1 + probe budget + slack), where the default plan
is what today's fixed settings would have issued for the same useful bytes.
The same bound is used by the controllers, by the DST oracle and by the
benchmark acceptance.

| `autotune_objective` | V (default) | Slack in R_max | Extra rules |
|---|---|---|---|
| `"balanced"` (default) | 10 per hour | 3% (so R_max = defaults × 1.05 with the 2% probe budget) | — |
| `"throughput"` | 1,000 per hour | 25% | Amplification guard off |
| `"cost"` | 0.5 per hour | 0% | Prefetch only after a sequential run is detected; wasted-byte cap 10%; no hedging; must save requests or bytes where the default plan amplifies (below) |
| `"latency"` | 10 per hour | 10% | p99 of the dominant op weighted (w_l = 1); smaller parts allowed for small reads |
| dict | user V, prices, slack | user | — |

The deadband (starting guess 5%), the minimum samples per comparison
(starting guess 32) and the CoV freeze threshold are first guesses. Before
they are fixed, they are calibrated against the run-to-run and
per-request noise measured in the netem and fault-proxy tiers, so that a
real 5% gain is detected within a few epochs and noise below the deadband
causes no changes. Memory is a constraint (the 50% target), not a weight.

This replaces the `profile="throughput"` idea in §10. The option cannot be
called `profile`: s3fs already uses `profile` for the AWS profile name.

#### Safety rules

1. **User options win.** A user-set option is recorded with a pin kind,
   and the tuner logs what it did with it once per knob. Options that
   change what goes on the wire (`part_size`, `fixed_upload_size`,
   `request_size`, `upload_chunk_size`, a per-open `block_size`) are exact
   pins. Concurrency-type options (`max_pool_connections`,
   `limit_per_host`, `max_concurrency`, `upload_concurrency`, SMB/SFTP
   `max_inflight`, `max_credits`, `connections`) are **ceilings** (§13,
   decision 8, decided 2026-12-11): the tuner may stay below the user's
   value but never exceeds it, which avoids freezing fsfast at s3fs-era
   workaround values (many users copy `max_pool_connections=10–50`, and
   fsspec config files and wrapper libraries inject keys, so "key present"
   does not prove intent). The pin table supports both kinds from A0b; the
   switch is `DEFAULT_CONCURRENCY_PINS`. Either way, `stats()` reports the
   knob as `user-pinned` or `user-ceiling`, `autotune_bounds={"max_concurrency":
   (4, 64)}` gives an explicit range, and `autotune=False` restores
   exact pinning of everything. Per-instance pins are local semaphores on
   the shared limiter (see "Structure"). A pinned concurrency is still a
   ceiling for the throttle governor, which cuts below it on 429 or 503,
   as today.
2. **Hard caps** bound the tuner and profiles, not the user: concurrency
   per endpoint ≤ 256 (the AIMD maximum) and ≤ `max_connections_per_host`;
   upload parts within the backend's `UploadConfig` limits; ranged-GET
   parts within [4 MiB, 64 MiB]; gap within [0, 8 MiB]; readahead
   ≤ 128 MiB; SFTP outstanding requests ≤ 256; SMB within the granted
   credits divided by the credit charge. A user value outside a cap (for
   example SFTP `max_inflight=1024`, which the option accepts) is honoured
   as given; the tuner never moves a knob beyond a cap on its own.
3. **The memory budget is never exceeded,** and controllers aim at no more
   than half of it. Controllers request; the budget decides.
4. **Cost caps.** Probing, exploration and hedging may spend at most 2% of
   an endpoint's requests in any 10 minutes, and those requests are counted
   (`probe_requests`). The objective's request bound R_max holds at all
   times. Wasted bytes are capped per file (level 2) and per endpoint
   (`autotune_max_waste`: 25% balanced, 10% cost).
5. **No semantic changes** (see non-goals), including multipart ETag
   reproducibility.
6. **Fall back when unstable**: the freeze and fallback rules of level 1.
7. **Regret guard against the defaults.** Every 5 minutes or every 1,000
   requests, the tuner runs a control epoch at the defaults and, if the
   session started from a profile with different values, one at the
   profile values, as BBR's ProbeRTT does for RTT. If the tuned efficiency
   is worse than the better control by more than the deadband in 3 control
   rounds in a row, the session reverts to the better of the two and logs
   a WARN. A stale or bad profile can therefore never be the reference.
8. **Kill switch.** `autotune=False` or `FSFAST_AUTOTUNE=0` gives exactly
   today's knob values. The existing AIMD stays on, as it is today.
   *Decided 2026-12-15:* the limiter's slow start (threshold 64 in the
   HTTP transport) is a tuner behaviour: the kill switch sets its
   threshold to 0, so growth is additive from the backend's start value.
   There is no separate option for it.

#### Observability

- **`fs.stats()["tuner"]`** shows:
  - the mode, objective, V, egress flag and endpoint keys (one per
    namespace in use);
  - per knob: value, default, source (`default`, `profile`, `online`,
    `user-pinned`, `user-ceiling`), bounds, last change and reason;
  - estimators: BtlBw, min RTT, TTFB p50 per size bucket, single-connection
    rate, error rate, app-limited fraction, negotiated HTTP version;
  - counters: decisions, probes, `probe_requests`, hedges, reverts,
    freezes, fallbacks, `requests_saved` and requests by class against the
    default plan and R_max, `bytes_wasted`, `bytes_prefetched`, readahead
    hits and misses, cache ghost hits, peak budget use caused by the tuner,
    concurrent tuners seen on the host, profiles rejected;
  - files per pattern class.

  It also shows the signals that are hidden today: the AIMD limit and
  in-flight count per host (`aimd.rs:183-194`), budget capacity, in-use and
  over-commit (`budget.rs:128-145`), coalescing amplification (useful
  against fetched bytes), the SFTP window and SMB credits. The wire stats
  gain per-request bytes and size-bucketed TTFB histograms.
- **Logs** use the `tracing` target `fsfast::tune`:
  - INFO for accepted changes, at most one per knob per 10 s;
  - DEBUG for probes;
  - WARN for freezes, fallbacks, regret reverts and rejected profiles.

  Each event carries the endpoint, knob, old and new value, reason, the
  test statistic and log cost ratio, an estimator snapshot and the seed.
- **The decision log** is a ring buffer of the last 256 decisions per
  endpoint, read by `fsfast.tuning.decisions(fs)` and written into DST
  traces.
- **`fsf tune --explain [URL | profile.json]`** prints the profile and the
  knob table with sources and reasons, and the trial table for a trace run.
  `fsf bench --autotune on|off` compares the two.

#### Python API

These storage options are fsfast-only and accepted by every fsfast class.
They are read strictly through `OptionReader`, so unknown values are
errors.

| Option | Values | Meaning |
|---|---|---|
| `autotune` | `True`, `False`, `"online"`, `"profile"` | All levels; nothing (today's behaviour); online loops without persistence; apply the stored profile without online changes (reproducible runs) |
| `autotune_objective` | `"balanced"`, `"throughput"`, `"cost"`, `"latency"`, or a dict (V, prices, slack, w_l) | The objective preset |
| `autotune_value_of_time` | currency per hour | Overrides the preset's V |
| `autotune_egress_billed` | bool, default `False` | Whether fetched bytes are billed |
| `autotune_profile` | a path or a dict | Use this pinned profile (for example from `fsf tune`) instead of the store |
| `autotune_bounds` | dict: knob → (lo, hi) | Explicit ranges |
| `autotune_equal_parts` | bool | Equal-sized upload parts, for S3-compatible stores that require it |
| `autotune_seed` | int | Seed for the tuner's randomness (probe phase, jitter, tie-breaks, exploration, `fsf tune` sampling) |
| `coalesce_gap`, `max_coalesced`, `readahead_max`, `http2_connections`, `hedge_after` | bytes, count or seconds | New pinnable knobs that have no reference name |

Environment variables: `FSFAST_AUTOTUNE`, `FSFAST_TUNE_DIR`,
`FSFAST_TUNE_OBJECTIVE`, `FSFAST_TUNE_HASH_NAMES`, `FSFAST_TRACE`. The
`autotune*` keys take part in fsspec's instance tokenization like any other
option. Learned state lives in the registry, so it never changes a token.
Pickling carries the options, not the state; a worker loads the profile
from its own disk on its first request. The `fsfast.tuning` module
provides:
- `record(path)`;
- `profile(fs_or_url)`, which returns the learned profile as a dict;
- `pinned_options(fs_or_url)`, which turns the current learned state into a
  `storage_options` dict;
- `forget(url=None)`;
- `decisions(fs)` and `explain(fs)`;
- `set_memory_budget(nbytes)`, which calls `MemoryBudget::resize`.

#### Testing

- **Unit and property tests** on the pure controllers:
  - bounds are never violated and pinned knobs never move;
  - controllers converge on synthetic response surfaces;
  - noise smaller than the deadband causes zero changes;
  - app-limited samples never lower BtlBw or move a knob;
  - throttles always cut, at most once per time epoch;
  - the regret guard reverts a planted bad profile to the defaults;
  - the upload part layout is a pure function of (expected size, profile);
  - a default Python `fs.open()` reports source `default` for
    `block_size`, `cache_type` and `cache_options` in `stats()["tuner"]`,
    for every backend class;
  - planted, oversized, symlinked, foreign-owned and group-writable profile
    files are rejected with a WARN and change nothing.
- **Simulation performance model.** Today `SimNet` models per-write latency
  and bounded-buffer flow control only (`crates/fsfast-sim/src/net.rs:40-52`),
  and DST Phase 3 object stores run over a request-level wire with no byte
  timing; the byte-level wire comes in DST Phase 5. The bandwidth-dependent
  loops need a `PerfModel` in `fsfast-sim`, built with the DST owners: a
  shared bottleneck rate with a FIFO queue, a per-connection rate cap
  standing in for the TCP congestion window (with h2 streams sharing one
  connection's cap), TTFB as server time plus RTT, and the capacity and
  throttle model. It plugs into `SimFs` (request level) and `SimNet` (byte
  level). It is validated against the netem and fault-proxy tiers so that
  convergence in simulation means something. The DST oracles prove the
  controller logic (convergence, stability, bounds, determinism), not
  real-world optimality; that is the benchmarks' job.
- **DST worlds** (`crates/fsfast-sim/src/worlds/`, [DST_PLAN.md](DST_PLAN.md)
  §4.1, §7), each with its own injected `EndpointRegistry`. Scenarios:
  - a stationary link;
  - an RTT step from 1 to 50 ms;
  - a bandwidth step down by 10× (burst-credit depletion);
  - 1% loss or timeouts, and 1% mid-body resets;
  - 503 bursts from the capacity model;
  - two clients competing for one link;
  - 8 tuners (8 registries) on one capacity model, warm-started from one
    shared profile;
  - a slow consumer (app-limited reads);
  - h2 and HTTP/1.1 variants of the object-store worlds;
  - sequential, then random access in one file;
  - the memory budget shrunk mid-run;
  - a stale, wrong profile;
  - two processes (two registries) merging profile fragments over the
    simulated `localio`.

  Oracles:
  - convergence to within 10% of the best static configuration (found by
    sweeping the same world, which is cheap in simulation) within N epochs;
  - after convergence, no oscillation beyond the deadband;
  - fairness between competing clients (Jain index ≥ 0.9), and total 503s
    of the 8-tuner world no higher than 8 untuned clients at the defaults;
  - with a slow consumer, knobs do not ratchet down;
  - with mid-body resets, bytes sent ÷ useful bytes stays below a bound
    derived from the error rate;
  - requests ≤ R_max (the objective's bound);
  - no knob ever outside its bounds;
  - the same seed gives the same decision-trace hash under double run and
    regardless of world order in the process (DST_PLAN §4.7).
- **Fault proxy** ([DST_PLAN.md](DST_PLAN.md) §9, built in DST Phase 0
  track B). toxiproxy latency and bandwidth toxics run in front of RustFS,
  Samba, OpenSSH, fake-gcs-server and Azurite: 20 ms at 1 Gbit/s, 80 ms at
  100 Mbit/s, jitter, a bandwidth step and mid-body resets, over HTTP/1.1
  and h2. This tier is not deterministic; it also measures the noise from
  which the deadband, sample counts and run counts are calibrated.
- **Benchmark acceptance.** The `bench/` harness gains netem and toxiproxy
  profiles at the RTTs of §8.2; all runs so far are loopback only. Run
  counts per cell are chosen from the measured variance (writes have
  swung up to 3× between runs, `docs/dev/wave2-reports.md:92`). For each
  (backend, workload W1–W8, RTT) cell:
  - tuned ≥ 90% of the best static configuration, found by a grid sweep
    over at most 3 knobs per cell on a coarse √2 ladder;
  - the lower 90% confidence bound of tuned ÷ defaults is ≥ 0.95 (a
    one-sided test), and tuned beats the defaults on the 20 ms and 80 ms
    medians, except in cells whose bottleneck is the server (Samba
    writeback, Azurite), which are excluded from the "better than
    defaults" check;
  - requests ≤ R_max for the objective; under `"cost"`, cells where the
    default plan amplifies fetched bytes by more than 1.5× (W6 random
    reads) must also issue ≥ 20% fewer requests or fetch ≥ 20% fewer bytes;
  - a warm start from a profile reaches 90% of steady state within 2 s,
    or within the first 5% of the run;
  - a multi-worker run (8 processes on the 4-core box) stays within the
    host memory budget and shows N = 8 in `stats()`.
- **Determinism.** The `tune` module is under the DST lints (DST_PLAN §4.2):
  no `std::time`, no `rand` outside the entropy seam, no `HashMap`
  iteration order in decisions, no process statics apart from the
  allow-listed registry default.

---

## 5. Filesystem priorities

Ranking criteria: **(a) usage**, **(b) the size of today's performance gap**
(how much time goes to Python overhead or a pure-Python protocol stack),
**(c) strategic value** (it is the flagship, it underpins other backends, or
nobody else does it well), and **(d) effort**.

PyPI downloads, last 30 days (pypistats, 2026-11-24): s3fs **259M**, gcsfs
**30M**, adlfs **11M**, smbprotocol **8M** (not all of it through fsspec),
paramiko **113M** (mostly not through fsspec), webdav4 **0.4M**, ocifs 0.26M,
hdfs-native 14k. fsspec itself has 587M. HTTP and local are built in, so
there is no separate signal for them, but they are used everywhere.

### Tier 0: foundations (they ship first, other backends depend on them)

| FS | Protocols | Why |
|---|---|---|
| **Local** | `file`, `local` | The other end of every `get`/`put`, a performance reference, and the fixture for our conformance suite. Fast paths: `copy_file_range`/`clonefile`/reflink, large aligned I/O, parallel directory walk. |
| **Memory** | `memory` | The test oracle and a fast scratch space. |

### Tier 1: the launch set (in build order)

| # | FS | Replaces | Usage | Gap | Effort | Why this position |
|---|---|---|---|---|---|---|
| 1 | **HTTP(S)** | fsspec `http`/`https` (aiohttp) | built in, everywhere | Med | M | The simplest HTTP backend. It forces us to build the shared transport and engine (ranged reads, coalescing, readahead) on an easy target. Public datasets, presigned URLs, COG/Zarr over HTTP. |
| 2 | **S3** (+ S3-compatible: MinIO, R2, Ceph, Wasabi, OCI/OSS compatibility endpoints) | `s3fs` | **259M/mo** | **High** (botocore is CPU-heavy) | L | By far the most used. The biggest absolute win. |
| 3 | **SMB 2/3** | fsspec `smb` (smbprotocol) | 8M/mo, enterprise | **Very high** (pure Python, no pipelining) | **XL** | **The flagship.** The largest gap, nobody ships a fast and compliant SMB client for Python, and you asked for it. It runs on a parallel track from Phase 1 because it is the longest task. |
| 4 | **GCS** | `gcsfs` | 30M/mo | High | M | Reuses the transport and engine. Adds the JSON API, the XML multipart API, HTTP/2 and generations. |
| 5 | **Azure Blob + ADLS Gen2** | `adlfs` (`abfs`, `az`) | 11M/mo | High | M–L | Two APIs (Blob plus the DFS endpoint for the hierarchical namespace: real directories, atomic rename). Many authentication modes. |
| 6 | **SFTP** | fsspec `sftp` (paramiko), `sshfs` (asyncssh) | broad in ingestion pipelines | **High** (paramiko is far slower than OpenSSH) | L | A common pain point in ETL. Pipelined SFTP can match OpenSSH. |

Cross-cutting tier-1 features: the caching layer (§4.6), URL chaining, and
`compression=` codecs (gzip with zlib-rs, zstd, bz2, xz, lz4, snappy).

### Tier 2: after the launch set

| # | FS | Replaces | Why |
|---|---|---|---|
| 7 | **Reference FS** (kerchunk/VirtualiZarr) | fsspec `reference` | It is a meta-filesystem whose cost is almost entirely Python per-chunk overhead. Rust coalescing across thousands of chunk references gives very large wins for xarray/zarr. Parses JSON and Parquet reference files. |
| 8 | **Zip / Tar** (over any backend) | fsspec `zip`, `tar` | Reads the zip central directory with one ranged read from the end of the file (Zip64 supported). Stored entries are read directly with ranges. Makes Zarr-in-zip practical on remote storage. |
| 9 | **Hugging Face** (`hf://`) | `huggingface_hub.HfFileSystem` | Very high usage (~297M/mo for the package). Gains come from listing, metadata and HTTP ranged reads. For Xet-backed storage we coordinate with `hf_xet` (already Rust) instead of duplicating it. |
| 10 | **FTP/FTPS** | fsspec `ftp` (ftplib) | Older systems, but common in science and government (NOAA, NCBI) and in enterprises. Supports MLSD, EPSV, REST, AUTH TLS and parallel data connections. |
| 11 | **WebDAV** | `webdav4` | Nextcloud/ownCloud/generic DAV. Built cheaply on the shared transport: PROPFIND with Depth control, chunked uploads. |
| 12 | **HDFS** | fsspec `hdfs`/`arrow_hdfs`/`webhdfs` | **We wrap the `hdfs-native` crate** (Kerberos, HA, EC). The work is integration only. |

### Tier 3: opportunistic, driven by demand
Native OCI, Alibaba OSS, Tencent COS and Volcengine TOS signing (their
S3-compatible endpoints already work from Tier 1), **NFSv4.1** (a
user-space client; no fsspec implementation exists today, so this would be
new), XRootD (`root://`, physics), and cloud drives (Dropbox, Google Drive,
OneDrive/SharePoint through Graph).

### Explicitly not doing
SMB1, ADLS Gen1 (`adl`), `dask`/`jupyter`/`git`/`github` (performance does
not matter for them), and `libarchive` (zip/tar cover the common cases).

---

## 6. Per-filesystem plans

Each backend is finished when it meets the "Definition of done" in §6.8.

### 6.1 Local and memory
- `info` uses `statx`, `ls` uses `getdents` with a parallel walk for `find`
  and `du`. `copy` uses `copy_file_range`, or `clonefile` on macOS and
  reflink on Btrfs/XFS. Large `get`/`put` stream with aligned buffers.
  io_uring stays an experiment behind a flag.
- Windows: long paths (`\\?\`), UNC paths, case insensitivity, and the
  fsspec path conventions.

### 6.2 HTTP(S)
- `info` uses HEAD, falling back to `GET Range: bytes=0-0` when HEAD is
  missing or wrong. Fallback chain for the size: Content-Length, then
  Content-Range, then reading the whole body.
- Detects whether the server supports ranges (`Accept-Ranges` and a probe).
  Without range support, reads are buffered sequentially.
- Directory listing works like fsspec, by scraping links from HTML index
  pages, and the regex is compatible.
- Handles redirects (keeping authentication only on the same origin),
  `Content-Encoding` (fsspec semantics: compressed sizes), HTTP/2 when
  negotiated, cookies, and custom headers and auth per request through
  `client_kwargs`.

### 6.3 S3
- **Operations:** ListObjectsV2 and ListObjectVersions, Head/Get (ranges,
  `versionId`, SSE-C, requester pays), Put, the full multipart lifecycle,
  CopyObject and UploadPartCopy (for copies over 5 GB), DeleteObjects
  (1000 keys per call, concurrent), bucket list/create/delete, tagging,
  ACL get/put (s3fs parity) and presigned URLs (`sign`).
- **Modern S3 features:**
  - Conditional writes: `If-None-Match: *` backs mode `xb` atomically, and
    `If-Match` gives safe overwrites.
  - Default checksums (CRC64NVME/CRC32C, including full-object checksums
    for multipart).
  - S3 Express One Zone (session authentication, directory buckets).
  - Dual-stack, FIPS and Transfer Acceleration endpoints.
  - Path-style and virtual-hosted addressing.
  - SigV4a for Multi-Region Access Points (later).
- **Performance:**
  - Spread connections across all resolved IPs.
  - Automatic ranged GETs for large objects.
  - Parallel prefix listing.
  - Race HEAD and `LIST(prefix, max-keys=1)` in parallel to settle
    "file or directory?" in one round trip (configurable, because it costs
    an extra request).
  - Native batch delete.
  - Concurrent multipart uploads from `open('wb')`.
- **Semantics:** s3fs directory emulation exactly (empty `dir/` markers,
  `mkdir` behaviour, `ls` of prefixes), `version_aware`, the `info()` keys,
  transactions (`autocommit=False` completes multipart uploads at commit).
- **Compatibility matrix:** AWS, MinIO, Ceph RGW, Cloudflare R2, Wasabi,
  Backblaze B2, GCS's S3 interop and OCI's S3 compatibility. Each has a
  quirks table (no `ListObjectsV2`, no checksums, path-style only, and so
  on).

### 6.4 GCS and Azure
- **GCS:**
  - The JSON API for metadata and listing (as gcsfs uses).
  - The XML multipart API for parallel uploads, resumable uploads for
    streaming.
  - `compose` for `cat`/merge.
  - `ifGenerationMatch=0` for `xb`, generation-pinned reads, CRC32C
    verification.
  - HTTP/2 multiplexing.
  - Later: gRPC/DirectPath via tonic, if the benchmarks justify it.
- **Azure:**
  - Block blobs: Put Block and Put Block List, in parallel.
  - The ADLS Gen2 DFS endpoint for accounts with a hierarchical namespace:
    real directories, atomic rename and recursive delete.
  - Append blobs for mode `ab`.
  - Authentication: account key/shared key, SAS, connection strings, and
    Entra ID (client secret, certificate, managed identity, workload
    identity, Azure CLI). The `account_name`/`account_key`/
    `credential`/`anon` options are compatible with adlfs.
  - Tested against Azurite and real storage accounts, with and without a
    hierarchical namespace.

### 6.5 SMB 2/3: the flagship

**Build or adopt?** Our recommendation is to **build our own stack**
(`fsfast-smb-proto` plus `fsfast-smb`), reuse `sspi` for authentication and
use `smb-rs` as a reference and differential-interop oracle. The reason:
the performance we want depends on controlling credits, pipelining,
compounding and buffer ownership. Decrypting straight into the caller's
memory is the kind of thing that is hard to retrofit. **Phase 0 go/no-go
check:** benchmark `smb-rs` on our SMB workloads and review its design for
zero-copy I/O and credit management. If it meets about 80% of the targets
and its maintainers accept upstream work, we contribute upstream instead.

**Design points**
- **The codec has no I/O** (`fsfast-smb-proto`). It parses with zero copies
  where possible, payloads stay in `Bytes`, and it is fuzzed. Every message
  and info class traces back to a section of MS-SMB2 or MS-FSCC.
- **Credits drive pipelining.** The client asks for generous credit grants,
  keeps N reads/writes of the server's maximum size (typically 8 MiB)
  in flight per handle, and charges multi-credit (large MTU) requests
  correctly.
- **Compounding for everything that costs round trips:**
  - `info` = CREATE + QUERY_INFO + CLOSE, in one round trip.
  - `cat` of a small file = CREATE + READ + CLOSE.
  - `pipe` of a small file = CREATE + WRITE + CLOSE.
  - `ls` = CREATE + QUERY_DIRECTORY (large buffer, `FileIdBothDirectoryInformation`).
- **Connection, session and tree pooling** per (server, credentials,
  share), with reconnect and replay through durable handles.
- **Crypto is fast:** AES-128-GCM is preferred, with hardware AES and
  decryption in place into the destination buffer. Crypto can move to
  worker threads when one core cannot keep up with a 25/100 GbE line.

**Feature checklist by milestone**

| Milestone | Scope |
|---|---|
| **SMB-1: core** | TCP 445 (NetBIOS 139 optional). NEGOTIATE for 2.0.2/2.1/3.0/3.0.2/3.1.1 with negotiate contexts (preauth integrity SHA-512, encryption, signing). SESSION_SETUP through SPNEGO with NTLMv2; guest and anonymous with the correct signing rules. SP800-108 key derivation. Signing: HMAC-SHA256, AES-CMAC, AES-GMAC. TREE_CONNECT. CREATE (with contexts), CLOSE, READ, WRITE, FLUSH, QUERY_INFO, SET_INFO, QUERY_DIRECTORY, IOCTL, ECHO, LOGOFF, CANCEL. Interim/async responses (STATUS_PENDING). Message-ID and credit accounting. NTSTATUS → errno mapping. FSCTL_VALIDATE_NEGOTIATE_INFO for 3.0/3.0.2. |
| **SMB-2: throughput** | Encryption (TRANSFORM_HEADER) with AES-128/256-GCM/CCM. Large-MTU multi-credit I/O. Credit-window pipelining. Compound chains for every metadata operation. Server-side copy (FSCTL_SRV_COPYCHUNK_WRITE) for `copy`. `readinto` with zero extra copies. Delete and rename through SET_INFO, with POSIX semantics (`FileDispositionInformationEx`, `FileRenameInformationEx`) where supported. Truncate and sparse files. |
| **SMB-3: enterprise** | Kerberos (`sspi`, plus system ccache/keytab through GSSAPI). **DFS** (FSCTL_DFS_GET_REFERRALS, domain-based and standalone namespaces, referral cache, failover to another target). Durable handles v1/v2 with reconnect on network blips. Resilient handles. **Leases** (R/H/W) and lease/oplock break handling, so client caching is safe. Reparse points/symlinks. Alternate data streams (`path:stream`). Share flags (encrypt-data, continuous availability). A database of server quirks. |
| **SMB-4: advanced** | **Multichannel** (FSCTL_QUERY_NETWORK_INTERFACE_INFO, session binding, I/O spread across channels, channel failover). **Compression** (MS-XCA: LZ77, LZ77+Huffman, LZNT1, Pattern_V1, chained). **SMB over QUIC** (quinn, port 443; Windows Server 2025, and 2022 Azure Edition). SMB 3.1.1 POSIX extensions (Samba). Change notify (an extra `watch()` API outside fsspec). |
| Never / later | SMB1. SMB Direct (RDMA): it needs rdma-core and few users have the hardware. We revisit it if users ask. |

**Interop matrix (CI and nightly):**
- **Servers:** Windows Server 2019, 2022 and 2025 (GitHub Windows runners
  can host shares via `New-SmbShare`), Samba (latest plus the oldest
  version in a supported LTS distro), ksmbd, Azure Files (requires
  encryption), the macOS SMB server, and NAS appliances where we can get
  access (NetApp ONTAP simulator, TrueNAS/Synology).
- **Configurations:** signing required, encryption required, SMB2-only,
  Kerberos-only (a Samba AD DC container), a DFS namespace, guest disabled,
  and high latency through netem.

**How we verify compliance:**
- A spec traceability matrix: each client requirement in MS-SMB2 §3.2 maps
  to a test or to an explicit "not applicable".
- Every CI capture goes through `tshark` and fails on any malformed or
  expert-error packet.
- Codec fuzzing.
- Differential runs against `smb-rs` and the Linux kernel client.

### 6.6 SFTP
- **Transport:** our own client, `fsfast-ssh` (russh until 2026-12-22).
  AEAD ciphers are preferred (aes128-gcm@openssh.com,
  chacha20-poly1305@openssh.com), with large channel windows. Several
  channels or connections are used for parallel transfers of many files.
- **SFTP v3 (as OpenSSH implements it), plus these extensions:**
  `limits@openssh.com` (read/write lengths of up to ~256 KiB),
  `posix-rename@`, `statvfs@`, `fsync@`, `hardlink@`, `copy-data` (copying
  on the server) and `expand-path@`.
- **Pipelining:** many READ/WRITE requests in flight. OpenSSH's own client
  defaults to 64 × 32 KiB; we tune this adaptively by RTT (§4.9, level 1;
  today the window only grows). Out-of-order
  replies are reassembled.
- **Authentication and configuration:** password, public key (OpenSSH and
  PEM formats, encrypted keys; PPK later), ssh-agent, keyboard-interactive,
  certificates. `~/.ssh/config` support: Host aliases, IdentityFile,
  **ProxyJump** and Port.
- **Host keys:** strict checking against `known_hosts` (hashed entries
  supported) by default.
- **Phase 0 spike (historical, from when the transport was russh):** raw russh channel throughput against OpenSSH on a
  1 Gbps link with 20 ms RTT. If russh is the bottleneck, we fix it upstream
  (window and buffer handling).

### 6.7 Tier 2 notes
- **Reference FS (done, 2026-12-27):** a Python subclass of fsspec's class.
  It groups chunk reads by target URL and hands them to the Rust backend in
  one call, and loads Parquet partitions lazily with pyarrow or fastparquet.
  The Parquet reader in Rust that this section used to promise was decided
  against: the first partition takes 5 ms, half of fsspec's time, and a
  reader of our own would be a large dependency or a format to maintain.
  Behind others (`docs/BENCHMARKS.md`, "Reference sets"):
  - `cat_ranges` of 10,000 adjacent references on S3 takes four times as long
    as obstore's `get_ranges`: the work per reference is in Python, and a
    `HeadObject` goes before a path's ranges. Closing it needs that work in
    Rust and no `HeadObject`.
  - zarr asks for one chunk per call, so small chunks pay the Python of the
    class, the event loop and the binding each time: VirtualiZarr over obstore
    is 1.1 to 1.4 times as fast on 4 KiB chunks. Closing it needs a zarr store
    of our own that skips fsspec; not planned.
  - 1 MiB chunks on S3 at 20 ms: s3fs is about 1.1 times as fast. The gap is
    the same with fsspec's class over our `S3FileSystem`, so it is in the
    backend, not here. The cause is not known; to be looked into.
- **Zip/Tar:** zip uses the end-of-central-directory search, Zip64, and
  stored/deflate/zstd entries. Tar builds an index in one pass and can
  cache it next to the archive.
- **FTP:** passive and EPSV, MLSD/MLST with LIST parsing as a fallback,
  REST for ranged reads, AUTH TLS (RFC 4217) with session reuse on data
  connections, and a pool of control connections for parallelism.
- **WebDAV:** PROPFIND (Depth 1, plus Depth infinity when allowed), MOVE,
  COPY, MKCOL, ranged GET, and the Nextcloud chunked-upload protocol.

### 6.8 Definition of done (per backend)
1. **API coverage:** every public fsspec method, sync and async (the list is
   in Appendix A), works or raises the same error as the reference
   implementation.
2. **fsspec semantics:**
   - fsspec's abstract test suite (`fsspec.tests.abstract`) passes.
   - The upstream package's own test suite (s3fs/gcsfs/adlfs/sshfs/fsspec
     smb tests) runs against our class. Every exclusion is listed and
     explained, for example tests that reach into botocore internals.
3. **Differential testing:** hypothesis stateful tests run the same random
   sequence of operations against our implementation and the reference,
   then compare the normalized results.
4. **Protocol:** the traceability matrix is complete, the interop matrix is
   green, and the decoders have been fuzzed for at least 24 hours of CPU
   time with no findings.
5. **Performance:** the targets in §8.4 are met, measured on the standard
   hardware.
6. **Docs:** an options table (a mapping from the reference package's
   options), known differences, and tuning guidance.

---

## 7. Compliance strategy (summary)

| Layer | Source of truth | How we test |
|---|---|---|
| Wire protocol | MS-SMB2, MS-FSCC, MS-DTYP, MS-ERREF, MS-SPNG, MS-NLMP, MS-KILE, MS-DFSC, MS-XCA; SFTP draft-02 plus the OpenSSH PROTOCOL files; RFC 959/2228/2389/2428/3659/4217 (FTP); RFC 9110–9112 (HTTP); RFC 4918 (WebDAV); the AWS, GCS and Azure REST references | Traceability matrices, interop matrices, `tshark` validation, fuzzing, fault injection (resets, slow servers, partial responses, throttling) |
| fsspec semantics | The behaviour of fsspec plus s3fs/gcsfs/adlfs/sshfs, recorded | Abstract suite, upstream suites, differential hypothesis tests, golden `info()` schemas |
| Robustness | — | Chaos tests (toxiproxy/netem: latency, loss, resets), long soak tests (24 h of mixed load, with RSS and file-descriptor leak checks), fork and pickle tests, free-threaded stress tests |

---

## 8. Benchmarking methodology

### 8.1 Workloads

| ID | Workload | Represents |
|---|---|---|
| W1 | Large sequential read/write (1–50 GiB single object) | Bulk ETL, model checkpoints |
| W2 | Random ranged reads, 4 MiB, concurrency 1/16/64/256 | Parquet row groups |
| W3 | Random small ranged reads, 16–256 KiB | Zarr/COG chunks, kerchunk |
| W4 | Many small files (10k–1M × 4–64 KiB): cat, pipe, put, get | Image datasets, logs |
| W5 | Listing: 1M keys flat, deep trees; `ls`/`find`/`glob`/`walk`/`du` | Dataset discovery |
| W6 | Metadata storms: `info`/`exists`/`isdir` × 100k | Planner and catalog code |
| W7 | Copy/move within the backend (server-side) and across backends | Data management |
| W8 | Real stacks: `pd.read_parquet`, `xr.open_zarr` (v3), pyarrow dataset scan through `FSSpecHandler`, a dask read/write pipeline, duckdb through fsspec | End-to-end proof |

### 8.2 Environments
- **Local emulators** via docker-compose: MinIO, fake-gcs-server, Azurite,
  Samba (several configurations), ksmbd, OpenSSH, vsftpd/pure-ftpd, Apache
  mod_dav and an HDFS minicluster. **Latency is always shaped with `tc
  netem`** to RTTs of 0.2, 2, 20 and 80 ms, plus bandwidth caps. On
  loopback, emulators hide exactly the costs we are trying to remove.
- **Real cloud runs** use fixed instance types in the same region as the
  storage (for example a 25 Gbps instance), and all three clouds. For SMB:
  Windows Server and Azure Files, plus a bare-metal 10/25 GbE pair for
  line-rate tests.
- `iperf3` measures the network limit before every run.

### 8.3 Baselines and metrics
- **Baselines:**
  - The fsspec implementation each backend replaces (s3fs, gcsfs, adlfs,
    fsspec smb/smbprotocol, fsspec sftp/paramiko and sshfs/asyncssh, ftp,
    webdav4, http/aiohttp), on its latest release.
  - pyarrow.fs, obstore and OpenDAL.
- **Ceilings (the best native tool per protocol):** s5cmd and the AWS
  CRT-based CLI, `gcloud storage`, azcopy, the Linux kernel CIFS client and
  `smbclient`, OpenSSH `sftp -R 64+`, curl/aria2.
- **Metrics:**
  - Throughput, ops/s, p50/p99/p99.9 latency.
  - **CPU-seconds per GiB and per 1k operations.**
  - Peak RSS.
  - **Request count**, which is cloud cost.
  - Fraction of the network limit and fraction of the native-tool ceiling.
- **Tooling:**
  - criterion for micro-benchmarks (codec, signing, CRC, coalescing),
    tracked in CI with CodSpeed or Bencher.
  - A macro harness driven from Python (`fsf bench` plus pytest-benchmark
    runners).
  - flamegraphs and `perf`, tokio-console, `py-spy --native`.
- **Regression gates:**
  - Micro-benchmarks run on every PR.
  - Macro-benchmarks run nightly on dedicated runners.
  - Throughput more than 5% below the trailing median fails the run.
  - Results are published to a dashboard.

### 8.4 Initial targets (recalibrated after the Phase 0 baselines)

| Workload | Target |
|---|---|
| W1, S3/GCS/Azure, same region | ≥ 90% of NIC line rate, or ≥ s5cmd/CRT/azcopy, whichever is lower |
| W2, S3, concurrency 64 | ≥ 5× s3fs throughput at ≤ ⅕ of the CPU per GiB |
| W3, S3, 64 KiB | ≥ 10× s3fs ops/s |
| W5, 1M-key `find` | ≥ 5× s3fs; memory per page is constant (streaming) |
| W4, 10k × 16 KiB `pipe` | ≥ 5× s3fs |
| SMB W1, 10 GbE, 3.1.1 + AES-128-GCM | ≥ 90% of line rate; ≥ the kernel CIFS client |
| SMB W4/W6, 1 ms RTT | ≥ 10× fsspec `smb` |
| SFTP W1, 1 Gbps / 20 ms RTT | ≥ OpenSSH `sftp` defaults |
| Python boundary | Cached `info` < 5 µs; per-call overhead for a small operation < 20 µs plus the network |
| Autotuner, all backends, W1–W6 at 20/80 ms RTT | ≥ 90% of the best static configuration; lower 90% bound of tuned ÷ defaults ≥ 0.95 in every cell (server-bound cells excluded from "better than defaults"); requests ≤ R_max = defaults × 1.05 (balanced objective, §4.9) |

### 8.5 Where a competitor is ahead

- **pandas reading part of a Parquet file through fsfast: 2.3 to 3.3 times
  the time of `pyarrow.fs.S3FileSystem`** (emulator with 20 ms of delay,
  `docs/BENCHMARKS.md`, "Programs that read Parquet"). pyarrow holds a mutex
  around every read of a Python file object, so the reads go one after
  another. A prototype without the mutex was level with or ahead of the
  native client. What closes it, in order of preference: (1) pyarrow lets a
  Python file opt in to concurrent positional reads (report drafted, issue
  42); (2) a compiled add-on that hands pyarrow a C++ file, which has to be
  built against each pyarrow version and system, so it waits until after
  the first release and until (1) is declined or stalls. Guessing the reads
  in advance does not work (measured twice, same section).

---

## 9. Roadmap

Indicative schedule for **2 senior Rust engineers**. Double it for one. The
SMB track runs alongside the main track from Phase 1.

| Phase | Weeks | Scope | Exit criteria |
|---|---|---|---|
| **0: Foundations and baselines** | 0–3 | Workspace, CI (Linux/macOS/Windows), cargo-deny, the emulator compose file and netem scripts, the benchmark harness, **baseline measurements and the time-attribution report (§2)**. Spike: Rust↔Python call overhead (block_on vs channel). Spike: russh throughput. Evaluation of smb-rs. ADRs for the core traits, the HTTP stack and the authentication crates. | Baseline report published; ADRs accepted; the hypotheses in §2 confirmed or revised |
| **1: Core and the first read path** | 3–9 | `fsfast-core`, the engine (coalescing, readahead, automatic ranged GET, memory budget), the transport, local/memory/HTTP, the S3 read path (list/info/get/ranges), the Python layer (sync and async, file objects, error mapping, pickling, fork safety), the memory block cache | **v0.1 (internal):** abstract suite passes read-only for local/memory/http/s3; W1/W2/W3/W5 targets met on S3 |
| **SMB track S1–S2** | 4–14 | Core plus throughput milestones (§6.5) | Abstract suite green against Samba and Windows; SMB W1 and W4 targets met |
| **2: Complete S3 and alpha** | 9–14 | S3 writes, multipart, copy, delete, versioning, conditional writes, checksums, s3fs option translation, the s3fs test suite, differential tests, disk and whole-file caches, URL chaining | **v0.2 public alpha** on PyPI: S3, HTTP, local and memory; SMB in preview |
| **3: GCS and Azure; SMB enterprise** | 14–21 | GCS, Azure Blob plus ADLS Gen2. SMB S3 milestone (Kerberos, DFS, durable handles, leases). | **v0.3 beta:** all clouds plus SMB at definition-of-done level |
| **4: SFTP and the remaining tier-1 polish** | 21–27 | SFTP, compression codecs, free-threaded wheels, a Windows/macOS performance pass, SMB S4 (multichannel, compression, QUIC) | **v0.4:** the full tier-1 set |
| **5: Tier 2 and hardening, then 1.0** | 27–38 | Reference FS, zip/tar, HF, FTP/FTPS, WebDAV, HDFS (wrap). Sustained fuzzing, an external security review, docs site, published benchmarks. | **v1.0:** tier 1 + 2 stable; API frozen; semver |
| **6: Autotuner (track, §9.1)** | `bench/` and `python/` work starts now; in-crate plumbing after DST Phase 0; engine loops after DST Phase 1 | The autotuner of §4.9: signals, engine control loops, backend loops, persistent profiles, `fsf tune` | Tuned ≥ 90% of the best static configuration and lower 90% bound of tuned ÷ defaults ≥ 0.95 in every netem benchmark cell; requests ≤ R_max; DST convergence and stability worlds green; on by default (owner decision, §13) |

### 9.1 Autotuner track

The owner ranks the autotuner among the most important features, so it
comes before the remaining Tier 2 work in Phase 5. Its order relative to
the deterministic-simulation work in [DST_PLAN.md](DST_PLAN.md) §12
follows what each piece actually needs:
- work outside the directories DST Phase 0 is editing (`bench/`,
  `python/`, design documents) starts now;
- in-crate signals and plumbing wait for DST Phase 0 to land (crate
  conflicts; the clock, entropy and `localio` seams);
- the engine controllers are among the state machines that DST Phase 1
  extracts, and their convergence tests need the simulated clock and
  entropy plus a performance model that DST does not yet have (§4.9,
  "Testing");
- the object-store loops do **not** wait for DST Phase 3: its
  request-level wire carries no byte timing, so it adds nothing to
  bandwidth tuning. They are gated on A1, the fault-proxy tier (DST Phase 0
  track B) and netem acceptance; the DST Phase 3 object-store worlds come
  later as hardening.

The S3 ranged-GET and upload-concurrency loops ship first, because they
matter to the most users.

Effort is in engineer-days (ed), as in DST_PLAN; one agent wave delivers
about 15–20 ed. The total is about 130–160 ed.

| Phase | Deliverables | Exit criteria | Effort | Depends on |
|---|---|---|---|---|
| **A0a: start now** (no crate changes) | In `python/`: the explicit-flag plumbing for `block_size`, `cache_type` and `cache_options` in every backend class, passing `None` plus the class default as a separate effective value, so effective values (8 MiB ranged GETs, 50 MiB block-cache blocks and upload parts for Python S3) stay exactly as today. In `bench/`: netem and toxiproxy profiles (20 and 80 ms RTT, bandwidth caps, h2 and HTTP/1.1). The design ADR: core hooks (`OptionReader` key set, live `io_hints()` snapshot, shared range planner), the injectable `EndpointRegistry` seam, and the additive `localio` extension (`read_dir`, no-follow and exclusive open, owner and mode), coordinated with the DST owners | Python tests pass with identical requests on the wire; netem profiles reproduce their RTT and rate; ADR accepted by the DST owners | 5–6 ed | nothing |
| **Benchmark sweep infrastructure** | Grid sweeps limited to ≤ 3 knobs per cell on a coarse √2 ladder, run-count selection from measured variance, one-sided tuned ÷ default tests, request counts by price class; the static baseline sweep for S3 first | Baseline report for S3 W1–W6 at 20/80 ms with noise estimates that calibrate the deadband and sample counts | 5–8 ed | A0a netem profiles |
| **A0b: signals and plumbing** (no behaviour change) | Per-request bytes, TTFB, price class, in-flight and app-limited flag in `record_request`, with size-bucketed histograms. Hidden signals in `stats()`: AIMD limit and in-flight count, budget, readahead window and hits, coalescing amplification, SFTP window, SMB credits. `EndpointRegistry` as an injected value with HTTP limiters looked up there and eviction that keeps learned state. Rust side of explicit-option tracking and the pin table (both pin kinds). Workload trace schema in `fsfast-engine::tune::trace` and `--record` | `stats()` shows every signal in §4.9 "Observability"; a default `fs.open()` reports source `default`; benchmarks within noise of before; knob values identical to today's for every backend | 8–10 ed | DST Phase 0 landed; A0a |
| **A0c: Python S3 read-size default** (a behaviour change) | Decide the Python S3 and GCS `open()` sizes from the baseline sweep: the ranged-GET size is already the backend's 8 MiB (F-a0-011), so A0c is about whether the forwarded class default (50 / 16 MiB) should keep sizing block-cache blocks and upload parts, and whether s3fs-like larger reads are worth it; with its own netem run | Lower 90% bound of new ÷ old ≥ 0.95 in every read cell, with fewer bytes wasted on random reads; release note | 1–2 ed | Sweep infrastructure |
| **Simulation performance model** (in `fsfast-sim`, with the DST owners) | `PerfModel`: shared bottleneck rate with a FIFO queue, per-connection rate cap (h2 streams share one), TTFB as server time plus RTT, capacity and throttle; plugged into `SimFs` and `SimNet` | Validated against the netem and fault-proxy tiers on W1/W3/W6 (simulated and measured rates agree within a stated tolerance) | 5–8 ed | DST Phase 0; DST owners' agreement |
| **A1a: tuner framework** | `fsfast-engine::tune`: pure controllers, scheduler with probe tokens and seeded phase, app-limited tagging, objective (cost in seconds, price classes, R_max), paired tests, regret guard against the defaults, freeze and fallback. Loops 1 (throttle governor), 2 (per-endpoint limiter, utilization-gated) and 7 (readahead maximum). Dynamic `TunedHints` and live `io_hints()`. `autotune` options, default **off** (experimental) | Convergence, stability, slow-consumer and determinism oracles pass on `SimFs`/memory worlds for the swarm seed budget; property tests green; with `autotune=False`, behaviour identical | 20–24 ed | **DST Phase 1**; A0b; performance model |
| **A1b: read and upload controllers** | Loop 3 (part size with derived streams, single-connection rate), loop 4 (deterministic upload part layout, equal-parts mode, online upload concurrency), retransmit-cost term, the shared range planner with loop 6 at every coalescing site, hedging and listing fan-out. Level 2 classifier and discounted UCB in `FileReader` | Oracles of §4.9 pass on the simulated object-store and local worlds, including mid-body resets and h2/HTTP/1.1 variants; upload layout property test green | 18–22 ed | A1a |
| **A2b: object stores and HTTP** (S3 first) | Per-endpoint limiter shared across instances with per-instance pins as local semaphores; throttle governor (`retries.mode="adaptive"`); loops 3 and 4 wired into S3, then GCS, Azure and HTTP; GCS chunk loop; h2 connection count; batch and listing fan-out from the limiter | Fault proxy over RustFS, fake-gcs-server and Azurite with 503 bursts, bandwidth steps and resets; netem acceptance for W1–W6 met with requests ≤ R_max; S3 ranged-GET and upload concurrency can ship (opt-in) as soon as their cells pass | 22–26 ed | A1a, A1b; fault-proxy tier (DST Phase 0 track B); netem profiles. DST Phase 3 object-store worlds follow as hardening, not a gate |
| **A2a: SMB and SFTP loops** | Window = BDP ÷ request size with Vegas decrease (replaces the SFTP grow-only slow start); SMB ceiling of credits ÷ credit charge and credit starvation as a throttle; SMB read-chunk ladder; connection growth by probe | DST SMB/SFTP worlds with RTT steps and loss converge and stay stable; fault-proxy runs against Samba and OpenSSH at 20/80 ms meet the acceptance criteria (Samba writeback cells excluded from "better than defaults"); SFTP W1 at 20 ms ≥ OpenSSH `sftp` defaults (§8.4) | 12–14 ed | **DST Phase 2**; A1a |
| **A3: persistent profiles** | Lock-free fragment store through the extended `localio` (location, key, RTT buckets, schema, merge, expiry, privacy, trust checks, NFS detection); heartbeat-based concurrent-tuner count with 1/N starting concurrency and budget share; estimator persistence after short sessions; cross-process exploration arms; lazy load per (endpoint, namespace) in the engine; `fsfast.tuning` helpers; `autotune="profile"` | Two-registry merge and 8-tuner worlds in DST; warm start reaches 90% of steady state within 2 s in the benchmarks; a wrong profile is dropped within the first 8 requests; planted profiles are rejected; unwritable or NFS directories are harmless; multi-worker memory test passes | 14–16 ed | A1a; `localio` extension landed (DST Phase 0/4 coordination); can run in parallel with A2 |
| **A4: `fsf tune`** | Trace replay (synthetic scratch objects under per-run sub-prefixes, and in-place), storage-class and requester-pays checks, stale-upload cleanup at start, successive halving with seeded sampling, optional BO refinement, held-out validation with the paired test, budgets and `--plan` (including synthetic object creation), burst-credit detection, pinned `storage_options` and profile output, `--explain`; the `fsfast-sim` workload driver for recorded traces | On netem benchmarks the emitted configuration is ≥ the online tuner's steady state and ≥ the defaults (one-sided test); it never exceeds its request, byte, time or cost budget; it leaves no objects or open multipart uploads behind after being killed mid-run by the fault proxy and restarted | 18–20 ed | A1b, A3; a small real-cloud budget to validate on real endpoints (owner decision, §13) |
| **A5: default on** | Flip the default to `autotune=True` after the A2 and A3 acceptance, with release notes and the kill switch documented | The acceptance criteria of §4.9 hold for every backend; one release cycle with it opt-in and no regressions reported | 2–3 ed | A2a, A2b, A3; owner decision |

**A1a status (2026-12-16, final gate): implemented as an experimental
opt-in (default off); the exit criterion is not met as written.**
`fsfast-engine::tune` has the pure controllers, scheduler, stability and
regret guard, and the HTTP transport runs the throttle governor, the
per-host limiter loop and the readahead maximum behind `autotune`. With
`autotune` unset, `False` or `FSFAST_AUTOTUNE=0` no knob value changes
(verified; the explicit kill switch also sets the limiter's slow start to
0). The `tune` DST world (with a request-level `PerfModel` in `fsfast-sim`,
not validated against netem) checks bounds, throttle epochs, convergence,
stability, slow consumers, R_max, regret (against a plain limiter on the
same seed), the kill switch and leaks: 0 failing in 2000 seeds and in the
120 s budget, determinism clean. What keeps the criterion open: convergence
and regret pass only because 10.6% to 13% of the seeds are demoted to known
findings (`tune-strict` fails 27 of 200), the convergence and stability
oracles have no mutant proving their power, three of the six tune mutants
are stale after the review fixes, and seven controller findings are open:
F-a1a-1 (high, slow regrowth after loss cuts), F-a1a-5 (high, a mix of fast
and slow operations collapses the limit until the regret guard reverts),
F-a1a-2, -3, -4, -6 (a `readahead_max` range is not honoured by readers)
and -7 ([autotune/findings.md](autotune/findings.md)). The exit table, the
verdict on each review issue, the deviations that need the owner's sign-off
and the deferred items are in
[autotune/a1a-status.md](autotune/a1a-status.md) ("Final gate").

**Benchmark sweep infrastructure status (2026-12-12): baselines done for
every backend.** `bench/sweep.py` + `bench/sweepstats.py`
([autotune/sweep.md](autotune/sweep.md)); S3, GCS, Azure, SMB and SFTP
baselines (every W1-W6 cell at rtt20-1g and rtt80-100m with A/A noise; a
pooled calibration: σ 0.040 per pair, 32-pair deadband 1.2%, writes 1.7×
noisier) are in `bench/results/sweep-baseline/` and docs/BENCHMARKS.md.
The 16 MiB S3 upload timeout it found is fixed (F-a0-017; residual
~75-100 KB/s per-stream floor for tracked uploads). Remaining (reasons in
[autotune/a0-status.md](autotune/a0-status.md)): validating the
`sch_netem` backend on a runner whose kernel has it (all runs use
toxiproxy); re-running GCS rtt20-1g W1 with the fixed build and checking
the GCS 32 MiB upload-chunk flag on a non-emulator server; SMB W1w network
checks after F-a0-018; intermediate ladder points and 2-knob grids.

**A0c status (2026-12-12): done.** A fresh confirmation run at 20 and
80 ms (toxiproxy; `sch_netem` not validated) passed the gate for Python S3
`default_block_size` 50 → 32 MiB in all 10 read and write cells (lowest
lower bound 0.976), plus two 512 MiB upload cells. Default reads are
wire-identical, and sparse `blockcache` reads fetch fewer bytes. Larger
ranged GETs (`request_size` 16/32 MiB) failed. GCS is unchanged (emulator-only
evidence). The release note is in `CHANGELOG.md`; data and limitations are in
[autotune/a0c.md](autotune/a0c.md). The owner confirmed the reading of
"fewer bytes wasted" (§13, decision 12) and the rejection of 8 MiB parts
on PUT cost (outside the written gate) on 2026-12-12. Closed afterwards:
the `open('wb')` part size is reported as the `open_part_size` knob.

Release engineering: maturin wheels for manylinux and musllinux
(x86_64/aarch64), macOS (x86_64/arm64) and Windows (x86_64/arm64); abi3 for
3.10+, plus wheels for free-threaded 3.13t/3.14t. A conda-forge feedstock
follows from v0.2.

---

## 10. Risks and mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Server quirks in SMB (Windows vs Samba vs NAS) | Slips in the flagship | Interop matrix from SMB-1 onward, a quirks database, the smb-rs and kernel client as oracles, `tshark` validation |
| Kerberos across platforms | Enterprise adoption is blocked | `sspi` (pure Rust) everywhere, plus system GSSAPI on Unix; a Samba AD DC in CI |
| Drift in fsspec or upstream semantics (s3fs changes behaviour) | Breaks drop-in compatibility | Pinned upstream suites run against both the pinned and the latest versions, nightly; golden schemas; differential tests |
| The Python bridge eats the gains (the obstore lesson) | The value proposition fails | Spike in Phase 0; Rust owns the sync methods, file objects and caches; batch APIs; per-call overhead budget in CI |
| Aggressive parallelism raises memory use or cloud cost | Out-of-memory failures; billing surprises | Global memory budget; request counts in every benchmark; conservative defaults with selectable objectives (`autotune_objective="throughput"`, §4.9; not `profile`, which s3fs uses for the AWS profile) |
| Autotuner loops oscillate or fight each other | Throughput swings, worse than static defaults | Timescale separation, one probing knob per endpoint, deadband and hysteresis, oscillation freeze, regret guard against the defaults (§4.9); DST stability worlds |
| Autotuner spends money (probes, prefetch, tiny parts, retransmits, `fsf tune` replays) | Billing surprises | Requests by price class and billed bytes in the objective; a hard request bound R_max per objective; 2% probe budget; waste caps; retransmit-cost term on part sizes; `"cost"` objective; `fsf tune` storage-class, requester-pays and stale-upload checks; `probe_requests` and `bytes_wasted` in `stats()` |
| Many workers on one host tune the same endpoint | 503 storms, N× concurrency, memory exhaustion | Heartbeat count of concurrent tuners; starting concurrency ÷ N; seeded probe phase and recovery jitter; default memory budget shrinks with N; controllers aim at half the budget (§4.9); 8-tuner DST world |
| Learned profiles are stale, overfitted or planted (burst credits, a benchmark, another network, a hostile shared directory) | A bad start for the next process; request amplification | Profiles are priors with bounds, not pins; TTL and confidence decay; profiles chosen by measured RTT and dropped within 8 requests if they do not match; owner, mode, no-follow and size checks; values clamped to hard caps; cost-raising profiles ignored until confirmed; regret guard against the defaults; held-out validation and burst detection in `fsf tune` |
| Profile files on shared home directories (Dask on NFS) | Corrupt or stale files | Lock-free per-writer fragments with atomic rename; NFS detection with memory-only fallback; `FSFAST_TUNE_DIR` on local disk |
| Asyncio, fork and threading pitfalls | Hangs in Dask or multiprocessing | Fork hooks, runtime rebuild, dedicated tests (fork, spawn, forkserver, threads, free-threaded) |
| Scope (12+ backends) | The launch slips | Strict tier order; Tier 2 reuses the transport, engine and crates (HDFS is wrapped); each backend gated by the definition of done |
| Weight or gaps in auth crates (aws-config, Azure, GCP) | Wheel size; edge cases | Evaluate in Phase 0; feature-gate them; fall back to thin credential chains of our own |
| Licensing contamination | A permissive wheel cannot ship | cargo-deny license allowlist; no GPL dependencies (excludes libsmbclient-based crates) |

---

## 11. Engineering conventions
- **License:** Apache-2.0 OR MIT.
- **Code quality:** an MSRV policy (stable minus 2), and clippy (pedantic
  where sensible) and rustfmt in CI.
- **`unsafe`:** forbidden outside `fsfast-py` and explicitly audited
  modules. Every `unsafe` block carries a `// SAFETY:` comment.
- **Python tooling:** uv for development, ruff and mypy for the Python
  layer, `.pyi` stubs shipped.
- **Decisions:** ADRs in `docs/adr/`; every performance-motivated design
  change links a benchmark.
- **Tests:** each crate has unit tests plus property tests. Integration
  tests are gated by Cargo features and environment variables, so a plain
  `cargo test` never needs Docker.

---

## 12. The first two weeks (concrete)
1. Workspace skeleton (the crates in §4.2 as stubs), CI matrix, cargo-deny,
   rustfmt/clippy, maturin build of an empty `fsfast._core`.
2. `bench/compose.yml` with MinIO, fake-gcs-server, Azurite, Samba (with
   signing and encryption variants), OpenSSH and vsftpd, plus
   `bench/netem.sh`.
3. Baseline harness: W1–W6 against s3fs, gcsfs, adlfs, fsspec smb and
   fsspec sftp, and the native ceilings, recording throughput, CPU,
   requests and RSS.
4. Profiling pass: py-spy flamegraphs per workload, then a draft of the
   time-attribution report.
5. Spike A: a minimal Rust S3 GET exposed to Python three ways (fsspec
   `_cat_file` adapter, direct sync with the GIL released, direct asyncio),
   to measure the cost of the boundary.
6. Spike B: russh against OpenSSH SFTP throughput. Spike C: smb-rs on the
   SMB workloads, plus a design review.
7. ADR-0001 (core traits), ADR-0002 (HTTP stack and auth crates), ADR-0003
   (SMB: build or adopt).

---

## 13. Open decisions (owner input wanted)
1. **Default override:** should `import fsfast` take over the fsspec
   protocols automatically, or stay opt-in (`fsfast.install()`)?
   *Recommendation: opt-in.*
2. **The minimum Python version** and how much free-threading matters at
   launch.
3. **Test infrastructure budget:** Windows Server, Azure Files,
   NAS-appliance access, cloud accounts and a bare-metal 25 GbE pair for
   benchmarks.
4. **The `fsf` CLI:** a product of its own (rclone/s5cmd-like), or just a
   benchmark tool? *Recommendation: a benchmark tool until 1.0.*
5. **License:** Apache-2.0 OR MIT. *Recommended.*
6. **Autotuner default.** *Decided 2026-12-15: opt-in first, then on by default after one opt-in release; `FSFAST_AUTOTUNE=0` is the kill switch.* Should `autotune` be on by default once phase A5's
   criteria hold, or stay opt-in until 1.0? *Recommendation: on by default
   after one opt-in release; `FSFAST_AUTOTUNE=0` as the kill switch.*
7. **Profile persistence.** Should profiles be written to the user cache
   directory by default, or only when the user opts in (some clusters put
   home directories on NFS)? *Recommendation: opt-in until A3 has run on a
   multi-worker Dask setup, then on by default.*
8. **User-set concurrency limits.** *Decided 2026-12-11: ceiling.* Does an explicit `max_concurrency`
   (or `limit_per_host`, `max_pool_connections`, `upload_concurrency`) pin
   the knob exactly, or act as a ceiling for the tuner? This is a genuine
   trade-off, so both sides are stated. *Exact pin:* matches what fsspec
   users may expect and makes runs reproducible, but freezes fsfast at
   values copied from s3fs-era workarounds (`max_pool_connections=10–50`)
   and treats keys injected by fsspec config files and wrapper libraries as
   deliberate. *Ceiling:* lets fsfast stay below a user's limit when the
   endpoint is congested and never exceeds it, but a user who meant
   "exactly 32" sees fewer. Either way, wire-shaping size options
   (`part_size`, `fixed_upload_size`, `request_size`) stay exact pins,
   `stats()` reports `user-pinned` or `user-ceiling`, and `autotune_bounds`
   or `autotune=False` give exact control (§4.9, safety rule 1).
9. **New fsfast-only option names** for knobs the references lack
   (`coalesce_gap`, `max_coalesced`, `readahead_max`, `autotune*`). They
   make a `storage_options` dict unusable with the reference class.
   *Recommendation: accept this; `fsf tune` can emit a reference-only
   variant.*
10. **Objective presets and the 5% guarantees.** *Decided 2026-12-15: the values below as proposed (value of time 10 per hour balanced, 0.5 cost, 1,000 throughput; 3% request slack; `autotune_egress_billed=False`); deadband and sample counts are calibrated from the sweep noise (pooled σ 0.040, 5 to 32 pairs for a 5% gain).* The value of time per
    preset (10 per hour balanced, 0.5 cost, 1,000 throughput), the request
    slack in R_max (3% balanced, so defaults × 1.05), `autotune_egress_billed`
    defaulting to `False`, and the deadband and sample counts. The last two
    are calibrated from the netem and fault-proxy noise before they are
    fixed; the others are the owner's call on how much time is worth.
11. **Real-endpoint budget for the autotuner** (shared with DST_PLAN
    decision 9): emulators do not show S3 prefix scaling, burst credits or
    real egress costs.
12. **Python S3 read size.** *Decided 2026-12-11: yes, gated: a default size changes only when the baseline sweep supports it and its netem run passes, with a release note; explicit user values never change.* Python S3 `open()` reads with 8 MiB ranged
    GETs today (the backend's `IoHints.request_size`); s3fs's
    `default_block_size` (50 MiB), forwarded as explicit, sizes only
    block-cache blocks and upload parts (F-a0-011). A0a keeps all of that;
    A0c may move any of these sizes to the value the baseline sweep
    supports. Is that drop-in behaviour change acceptable before the
    autotuner is on by default? *Recommendation: yes, if its netem run passes, with a release
    note.*
    *Applied in A0c (2026-12-12), status note only; the decision text above
    is unchanged:* S3 `default_block_size` 50 → 32 MiB. The A0c gate's
    "fewer bytes wasted on random reads" was read as "identical on the
    default read path, fewer on `blockcache`", where a block size acts; the
    change rests on that reading. **Confirmed by the owner on 2026-12-12**,
    together with rejecting 8 MiB parts on PUT cost
    ([autotune/a0c.md](autotune/a0c.md), "Gate").

---

## Appendix A: the fsspec API surface to cover

**Filesystem, sync (each also has its async `_name` counterpart):**
`ls`, `info`, `exists`, `lexists`, `isdir`, `isfile`, `size`, `sizes`,
`cat`, `cat_file`, `cat_ranges`, `pipe`, `pipe_file`, `put`, `put_file`,
`get`, `get_file`, `open` (modes `rb`/`wb`/`ab`/`xb`, with text mode
through `TextIOWrapper`), `rm`, `rm_file`, `rmdir`, `mkdir`, `makedirs`,
`mv`, `copy`/`cp_file`, `find`, `glob` (including `**` and `maxdepth`),
`walk`, `du`, `expand_path`, `checksum`, `ukey`, `modified`, `created`,
`sign`, `touch`, `head`, `tail`, `read_block`, `read_text`/`write_text`,
`read_bytes`/`write_bytes`, `upload`/`download`, `transaction` and
`start_transaction`/`end_transaction`, `invalidate_cache`,
`to_json`/`from_json`, `to_dict`/`from_dict`, `get_mapper` (FSMap).

**File objects:**
`read`, `read1`, `readinto`, `readline(s)`, iteration, `seek`/`tell`,
`write`, `flush`, `close`, `commit`/`discard`, `readable`/`writable`/
`seekable`, context manager. Attributes: `path`, `fs`, `mode`, `size`,
`loc`, `blocksize`, `details`, `autocommit`, plus the cache types and
`cache_options`.

**Module level:** `fsspec.open`, `open_files`, `url_to_fs`, `filesystem`,
chained URLs, `fsspec.parquet.open_parquet_file` (through `cat_ranges`),
pickling, and instance caching.

---

## Status note (2026-11-26)

Appended after the wave-3 review. This note does not change the plan above.
The tier-1 launch set (local, memory, HTTP, S3, SMB 2/3, SFTP, GCS, Azure
Blob) is implemented and has Python drop-in classes and the `fsf` CLI. It
passes fsspec's abstract suite and the listed upstream suites against local
servers and emulators only. Tier 2, the SMB-3/SMB-4 milestones, full ADLS
Gen2, fuzzing, traceability and interop matrices, and real-network or cloud
benchmarks are not done. [STATUS.md](STATUS.md) has the per-item status and
evidence.

## Status note (2026-12-22): where the new SSH client and deflate codec are slower

Measured in `docs/BENCHMARKS.md`, "Our own SSH client and deflate codec".
What would close each gap:

- **A burst of 1,000 SFTP `info` calls after an idle gap, 5 to 13 % behind
  the russh-based client.** Cause not found. Next step: a packet capture
  of both clients for the first 10 ms of the burst, to compare how many
  requests go into each TCP segment and when the first window adjustment
  is sent.
- **zlib and gzip decode of incompressible data: closed the same day**
  by one `unsafe` checksum module (decision D14) and by reserving the
  decoder's output. Open: a run on a real x86-64 processor.
- **Inflate and levels 6 and 9, behind zlib-rs and libdeflate.** Those use
  unchecked copies and SIMD compares; libdeflate also has a whole-buffer
  API. In safe code: a whole-buffer inflate entry that skips the
  streaming checks, and a better parser at the lazy levels. Estimate, not
  measured: closes the zlib-rs gap, not all of libdeflate's.
- **Diffie-Hellman shared secret, 1.28 times OpenSSL at 2,048 bits.**
  OpenSSL's Montgomery multiplication is assembly. Not on the default
  key-exchange path; no work planned.
- **Loading an unencrypted RSA or ECDSA key, behind `ssh-key`.** aws-lc-rs
  validates at load. Deferring the parse to the first signature would
  close it and move a bad-key error from load to first use; not done.

## Status note (2026-12-23): where the text codecs are slower

Measured in `docs/BENCHMARKS.md`, "Text codecs". What would close each gap:

- **base64 decode of large inputs, 1.9 times the time of the `base64`
  crate's SIMD engine (1 MiB, Apple M1 Max, a busy machine).** A NEON and
  AVX2 decoder would close it, which needs an `unsafe` module like the
  checksums of D14. No work planned: what we decode is digests, keys, tokens
  and `known_hosts` fields, none near the size where it would show.
- **base64 of a 16 or 32 byte digest, 6 to 23 ns behind the crate's table
  lookups.** We compute the characters without a table because keys pass
  through the same code. Not planned.

## Status note (2026-12-25): where CRC-32C is slower

Measured in `docs/BENCHMARKS.md`, "CRC-32C". `crc-fast` takes a quarter to
two fifths of our time between 1 KiB and 1 MiB on a Xeon with AVX-512. Folding
with 512-bit carry-less multiplication (VPCLMULQDQ), as it does, would close
the gap, in the `unsafe` module that exists. Not planned for now: at 1 MiB we
hash about 20 GB/s per core, more than a download delivers, and at 16 MiB
memory is the limit for both.

## Status note (2026-12-25): where JSON is slower

Measured in `docs/BENCHMARKS.md`, "JSON". Our parser and writer are faster
than `serde_json` on what our backends read and send. Three gaps:

- **Parsing a listing page, 1.4 times the time of `sonic-rs`.** It finds the
  ends of strings and tokens with AVX2 and puts the tree into one arena, at
  nine times our memory. Skipping whitespace and scanning strings with
  `std::arch` would close part of it, in a new `unsafe` module; D9 does not
  name one. No work planned: turning the page into entries costs twice as
  much as parsing it.
- **Lines of an operation trace, 0.1 to 0.2 us each behind the derived code
  of `serde`** (read 1.4 times, written 1.5 times its time). A reader that
  hands out members without a tree would close the first. No work planned:
  only `fsf` traces pay it.
- **Long arrays of numbers** (integers 1.3 times to read and 1.5 to write,
  floats 1.6 and 4.7 times). A shortest-digits algorithm of our own instead
  of the standard library's formatting would close the last. No backend
  reads or writes such arrays.

## Status note (2026-12-26): where FTP is slower

Measured on loopback in `docs/BENCHMARKS.md`, "FTP"; the run at 20 ms RTT
that `docs/phases/ftp-plan.md` gates on is still open. What would close each
gap (none of it built, the causes marked "likely" not profiled):

- **`info` on an `MLSD` server, 0.4 of the reference, 0.6 of ftplib over
  TLS.** One `MLST` per call against a cached listing or a `SIZE`. Only a
  cache closes the first; there the answer is always current instead.
- **`ls` and `find`, down to about half of OpenDAL.** Likely the conversion
  of entries to Python dicts, and for OpenDAL a cheaper listing command; to
  be profiled.
- **Random reads in the clear, 0.6 to 0.8 of OpenDAL.** One of three runs on
  ProFTPD took four times as long as the others; to be repeated with more
  runs and profiled.
- **A large download over TLS, 0.74 to 0.93 of pycurl or ftplib.** Likely the
  cost of rustls's record handling on one stream against OpenSSL with large
  reads; to be profiled.
- **Large single files against `lftp pget` and `aria2c`** were expected to be
  slower (no segmented transfer); on loopback they are not.

### At 20 ms RTT (2026-12-26)

Figures in `docs/BENCHMARKS.md`, "FTP at 20 ms RTT"; measured with an
emulated delay, so the CI netem run has to confirm them.

- **`open().read()` on `LIST`-only servers, 0.86 to 0.88.** Before the first
  byte: [`TYPE A`], `EPSV`, `LIST`, `TYPE I`, `SIZE`, `EPSV`, `RETR`, against
  `PASV`, `RETR`. The listing is what says the file is there; the `SIZE` is
  plan decision D2. Sending `RETR` at open, before the size is known, would
  close most of it and changes what `open` promises; not tried.
- **Small writes over TLS on ProFTPD (0.81 in CI).** The hello of a data
  connection now goes out with `STOR` under TLS 1.2, which saves one round
  trip per file; the emulated link did not show the CI's gap before the
  change, so only a CI run can say whether it is closed. Under TLS 1.3 the
  round trip stays.
- **`info` on an `MLSD` server: 0.05 of fsspec's client**, which answers 100
  calls about one directory from one listing; ftplib, pycurl and the others
  are level with fsfast at one round trip per call over 4 connections.
  Unchanged: it is a decision (plan 6.5, H17). Options, costs estimated
  except the first:

  | Option | 100 `info` of siblings | A single `info` | Price |
  |---|---|---|---|
  | `MLST` per call (now) | 2.1 s (measured) | 1 round trip | none; always current |
  | keep parent listings on `MLSD` servers too (`info_expiry_time`) | one listing, about 0.1 s | a listing instead of a command; large directories are expensive | answers up to 1 s old for changes by others; would also match the reference for symbolic links (H17) |
  | list the parent only from the second `info` in a directory on | the first call and one listing | 1 round trip | the same staleness, and state to decide by |
  | more connections | scales with the number; 4 times as many is still short of 0.95 | unchanged | logins, and servers limit connections per address |
  | several `MLST` without waiting for replies | few round trips | unchanged | against RFC 959 5.4's command-reply sequence; a deviation that servers need not tolerate |

