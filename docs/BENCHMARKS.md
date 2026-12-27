# Benchmarks: fsfast against the reference implementations

This page compares fsfast's Python classes with the fsspec implementations
they replace, with the `fsf` CLI (the Rust engine without Python) and with
native tools. Every number below comes from `bench/run.py`, run against
the local test services on one shared 4-core VM. The raw documents are in
[`bench/results/`](../bench/results). Read the [caveats](#caveats) before
quoting a number: the services run on loopback, and three of them are
emulators. [Network emulation profiles](#network-emulation-profiles-benchnetem)
describes how to run the same benchmarks at 20 and 80 ms RTT with a
bandwidth cap.

**These tables compare with the references, not with the fastest
alternative.** The comparison with obstore, s5cmd, the AWS CRT client and the
kernel's SMB client is in the harness since 2026-12-19
([bench/README.md](../bench/README.md)); until its results are recorded
here, nothing on this page supports "fastest".

## Summary

The table shows fsfast's median speedup over the reference implementation
(fsfast ÷ reference, median of 3 timed iterations each, `default` profile).
Values below 1 mean fsfast is slower. "n/a" means the reference cannot do
the workload. **Bold** cells were re-measured on 2026-11-26 after the fixes
for the findings ([before and after](#after-the-fixes-2026-11-26)); the
others are the 2026-11-25 run. For smb, smb-enc and sftp only fsfast and
fsf were re-run (the references are unchanged and slow), so those bold
ratios divide the new fsfast figure by the 2026-11-25 reference figure.

| workload | s3 | smb | smb-enc | sftp | http | gcs | azure | local | memory |
|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | **1.81x** | **7.03x** | **6.31x** | **119.56x** | **1.70x** | **1.76x** | **1.81x** | **1.80x** | **2.48x** |
| W1 seq-read-open | **2.02x** | **7.96x** | **5.28x** | **175.31x** | **4.80x** | **1.54x** | **1.73x** | **1.09x** | **0.71x** |
| W2 seq-write | 2.81x | 6.00x | 6.73x | 747.25x | 1.12x | 1.33x | 1.19x | 0.81x | 1.05x |
| W3 small-read | **17.08x** | 46.85x | 55.26x | 52.60x | **6.05x** | **4.70x** | **4.92x** | 0.82x | 1.18x |
| W4 small-write | **3.83x** | 16.69x | 5.38x | 2.97x | **3.93x** | **1.44x** | **1.62x** | 1.13x | 2.18x |
| W5 metadata-info | 4.09x | 20.68x | 16.47x | 1.59x | 2.77x | 1.70x | 2.40x | 0.92x | 31.48x |
| W5 metadata-ls | 2.81x | 228.70x | 216.34x | 2.37x | 0.88x | 0.94x | 3.45x | 0.89x | 0.78x |
| W5 metadata-find | 2.56x | 207.42x | 201.83x | 2.36x | 0.98x | 0.85x | 3.56x | 1.74x | 1.23x |
| W6 random-read | **3.08x** | **36.10x** | **24.96x** | **124.43x** | **2.50x** | **3.99x** | **1.76x** | **1.16x** | **4.15x** |
| W7 copy | **1.35x** | **8.28x** | **10.20x** | **5156.55x** | n/a | **1.09x** | **2.57x** | **3.66x** | **0.63x** |
| W8 delete | **1.12x** | **50.00x** | **51.06x** | **43.56x** | n/a | **1.90x** | **3.87x** | **1.20x** | **76.67x** |

Against sshfs (the second SFTP reference), fsfast is 3.2–4.9× faster on large reads and writes, 3–4× on metadata, 21× on small reads, 5× on small writes and 25× on deletes; sshfs cannot do W6 (its ranged reads return whole objects) or W7 at this concurrency (see [findings](#findings-and-follow-ups)). The sftp W7 ratio compares fsfast's server-side copy with the client-side copy paramiko forces (it has no `cp_file`).

What the numbers say:

* **Network backends.** fsfast is faster than the reference on almost
  every workload. The largest gains come where the reference makes one
  blocking round trip per call: fsspec's smb (smbprotocol) is 5–230× slower
  than fsfast, and fsspec's sftp (paramiko) 1.6–750× slower. On S3, GCS
  and Azure the gains are 1.2–12×, because s3fs, gcsfs and adlfs are
  already asynchronous. The exceptions:
  * Before the fixes of 2026-11-26, GCS W8 delete was 5× slower than
    gcsfs (0.18×, finding 3) and HTTP W6 random reads were slower than
    fsspec (0.72×, finding 2); both are now faster (1.90× and 2.50×).
  * **Azure W6 random reads lost 25%** with the coalescing guard (finding
    2): Azurite answers 325 small requests more slowly than 61 large ones
    on loopback; fsfast is still 1.76× adlfs.
  * **Ties, within the noise of this machine:**
    * S3 W7 (1.35×) and W8 (1.12×): RustFS's CopyObject and DeleteObjects
      are the limit, and `fsf` is no faster. Before the 2026-11-26 fixes
      these were 1.03× and 0.87×.
    * GCS W7 (1.09×), and GCS ls/find (0.94×/0.85×): fake-gcs-server is
      CPU-bound, and `fsf` is no faster.
    * HTTP ls/find (0.88×/0.98×): the HTML parsing. HTTP W4 was a tie
      (0.96×) before the batch-size fix; it is now 3.93×.
* **Local and memory.** The reference is a thin wrapper around the
  operating system or a Python dict. fsfast's per-call bridge (about
  2–5 µs) shows in the metadata loops, and its extra copy shows in
  `open().read()`. fsfast is ahead on writes of many files, on copies and
  deletes, and on `find`.
* **fsfast against fsf.** fsfast from Python reaches 0.4–1.3× of the
  Rust-only CLI, and 0.6–1.0× on most workloads. The large gaps:
  * `cat_file` of a 256 MiB object, 0.25–0.9× (finding 1; fsf discards its
    chunks instead of building one buffer);
  * `cat_ranges` on SFTP, SMB and GCS, 0.38–0.63×: one Python `bytes` per
    range, plus the coalescing differences of finding 2;
  * `rm` of many files on SMB, SFTP, GCS and Azure (finding 3).

## After the fixes (2026-11-26)

The findings below were fixed in python/fsfast, crates/fsfast-py,
crates/fsfast-smb (counters only) and crates/fsfast-local (FIFO), and the
affected rows re-run with `bench/run.py` (same method and `default`
profile; documents `bench/results/bench-20261126T*-fixes-*.json`, load
average 0.5–4.6, apart from one burst to 9.7 during the GCS run; the W6
rows come from the `fixes-w6-*` documents, memory W1/W6 from
`fixes-w1w6-memory`). "÷ ref" columns divide by the reference measured in
the same document, except where marked * (the 2026-11-25 reference figure).
The last column is fsfast's `stats()["requests"]` for the last iteration,
which now counts wire requests (finding 5).

| target | workload | unit | fsfast before | fsfast after | ÷ ref before | ÷ ref after | ÷ fsf after | wire requests (last iter) |
|---|---|---|---|---|---|---|---|---|
| azure | W1 seq-read | MB/s | 421 | 406 | 1.70x | 1.81x | 0.50x | 34 |
| azure | W1 seq-read-open | MB/s | 513 | 551 | 1.79x | 1.73x |  | 33 |
| azure | W3 small-read | ops/s | 1,057 | 1,272 | 4.17x | 4.92x | 0.89x | 1000 |
| azure | W4 small-write | ops/s | 807 | 751 | 1.74x | 1.62x | 1.25x | 1000 |
| azure | W6 random-read | MB/s | 73.0 | 54.8 | 2.18x | 1.76x | 0.86x | 325 |
| azure | W7 copy | MB/s | 2,722 | 4,150 | 1.76x | 2.57x | 0.88x | 64 |
| azure | W8 delete | ops/s | 442 | 714 | 2.40x | 3.87x | 1.08x | 5000 |
| gcs | W1 seq-read | MB/s | 608 | 1,217 | 1.17x | 1.76x | 0.82x | 35 |
| gcs | W1 seq-read-open | MB/s | 1,713 | 1,658 | 2.08x | 1.54x |  | 33 |
| gcs | W3 small-read | ops/s | 7,081 | 10,975 | 3.48x | 4.70x | 1.25x | 1000 |
| gcs | W4 small-write | ops/s | 340 | 318 | 1.39x | 1.44x | 1.02x | 1000 |
| gcs | W6 random-read | MB/s | 179 | 460 | 1.46x | 3.99x | 1.17x | 325 |
| gcs | W7 copy | MB/s | 151 | 151 | 1.00x | 1.09x | 1.01x | 64 |
| gcs | W8 delete | ops/s | 167 | 2,047 | 0.18x | 1.90x | 0.96x | 5000 |
| http | W1 seq-read | MB/s | 943 | 1,581 | 1.71x | 1.70x |  | 57 |
| http | W1 seq-read-open | MB/s | 2,473 | 3,222 | 3.53x | 4.80x |  | 53 |
| http | W3 small-read | ops/s | 26,405 | 39,698 | 3.41x | 6.05x |  | 1000 |
| http | W4 small-write | ops/s | 2,050 | 16,762 | 0.96x | 3.93x |  | 1000 |
| http | W6 random-read | MB/s | 210 | 747 | 0.72x | 2.50x |  | 325 |
| local | W1 seq-read | MB/s | 2,174 | 3,074 | 1.33x | 1.80x | 0.36x | 3 |
| local | W1 seq-read-open | MB/s | 5,187 | 6,552 | 0.90x | 1.09x |  | 1 |
| local | W6 random-read | MB/s | 1,428 | 1,383 | 0.93x | 1.16x | 0.45x | 1 |
| local | W7 copy | MB/s | 7,173 | 7,266 | 2.93x | 3.66x | 1.04x | 128 |
| local | W8 delete | ops/s | 166,555 | 173,370 | 1.47x | 1.20x | 0.46x | 1 |
| memory | W1 seq-read | MB/s | 4,331 | 4,093 | 2.94x | 2.48x | 0.00x | 1 |
| memory | W1 seq-read-open | MB/s | 6,492 | 6,993 | 0.70x | 0.71x |  | 1 |
| memory | W6 random-read | MB/s | 4,939 | 6,980 | 2.17x | 4.15x | 0.02x | 1 |
| memory | W7 copy | MB/s | 925,898 | 911,384 | 0.74x | 0.63x | 0.16x | 128 |
| memory | W8 delete | ops/s | 167,525 | 214,643 | 61.33x | 76.67x | 0.06x | 10001 |
| s3 | W1 seq-read | MB/s | 533 | 623 | 1.85x | 1.81x | 0.71x | 35 |
| s3 | W1 seq-read-open | MB/s | 892 | 880 | 2.12x | 2.02x |  | 33 |
| s3 | W3 small-read | ops/s | 5,327 | 7,295 | 12.01x | 17.08x | 1.02x | 1000 |
| s3 | W4 small-write | ops/s | 1,610 | 2,313 | 2.68x | 3.83x | 1.18x | 1000 |
| s3 | W6 random-read | MB/s | 140 | 135 | 2.91x | 3.08x | 1.28x | 325 |
| s3 | W7 copy | MB/s | 370 | 497 | 1.03x | 1.35x | 1.12x | 128 |
| s3 | W8 delete | ops/s | 824 | 868 | 0.87x | 1.12x | 0.89x | 5 |
| sftp | W1 seq-read | MB/s | 673 | 507 | 158.68x | 119.56x* | 0.63x | 62 |
| sftp | W1 seq-read-open | MB/s | 839 | 796 | 184.70x | 175.31x* |  | 67 |
| sftp | W6 random-read | MB/s | 401 | 584 | 85.36x | 124.43x* | 0.63x | 334 |
| sftp | W7 copy | MB/s | 4,160 | 4,514 | 4752.34x | 5156.55x* | 0.76x | 65 |
| sftp | W8 delete | ops/s | 40,147 | 95,583 | 18.30x | 43.56x* | 0.79x | 1 |
| smb | W1 seq-read | MB/s | 866 | 1,273 | 4.78x | 7.03x* | 0.75x | 133 |
| smb | W1 seq-read-open | MB/s | 1,909 | 2,157 | 7.04x | 7.96x* |  | 130 |
| smb | W6 random-read | MB/s | 818 | 878 | 33.63x | 36.10x* | 0.68x | 401 |
| smb | W7 copy | MB/s | 6,170 | 5,010 | 10.20x | 8.28x* | 1.06x | 65 |
| smb | W8 delete | ops/s | 8,365 | 9,436 | 44.33x | 50.00x* | 0.78x | 5000 |
| smb-enc | W1 seq-read | MB/s | 821 | 1,112 | 4.66x | 6.31x* | 0.75x | 133 |
| smb-enc | W1 seq-read-open | MB/s | 1,465 | 1,510 | 5.12x | 5.28x* |  | 130 |
| smb-enc | W6 random-read | MB/s | 738 | 603 | 30.55x | 24.96x* | 0.58x | 401 |
| smb-enc | W7 copy | MB/s | 4,215 | 6,350 | 6.77x | 10.20x* | 1.36x | 65 |
| smb-enc | W8 delete | ops/s | 7,442 | 10,295 | 36.92x | 51.06x* | 0.89x | 5000 |

What changed, by finding:

* **1. `cat_file` copy.** The sync `cat_file` reads results of 16 MiB or
  more straight into the final `bytes` object (`ops::cat_file_start` +
  `DirectCat::fill`, the engine's `read_parallel_into` through a read
  handle). Network backends first read 16 MiB with the backend's
  `cat_file`, so smaller files remain one call (one GET on object stores);
  local looks the size up with a `stat`. Backends whose handles pin a
  version (S3, GCS, Azure, HTTP) read that first part again through the
  pinned handle, so the result is one consistent object version, at the
  cost of 16 MiB and one HEAD per large read. The memory store keeps the
  plain path (its `cat_file` is already a zero-copy slice). W1 `cat_file`
  went from 0.4–0.6× of `open().read()` to 0.9–1.0× on SMB and SFTP
  (direct probe: SMB 1,229–1,416 against 1,305–1,544 MB/s; S3 716
  against 873). The async `_cat_file` still copies (see gaps).
* **2. Coalescing.** The backends' gap and maximum (`IoHints`) are kept,
  plus an amplification guard in fsfast-py (`ops::plan_ranges`): a hole is
  bridged only if it is no larger than the requested bytes it joins (or
  64 KiB). Dense ranges merge exactly as before; when the guard splits a
  group the backend would have merged, the planned requests go through one
  read handle (4 KiB-aligned, `max_concurrency` in flight), otherwise the
  backend's `cat_ranges` runs unchanged. On W6's offsets this fetches
  about 42 MiB in about 320 requests instead of 163 MiB in 61, for 31 MiB
  requested. Loopback results: HTTP 3.6× faster (0.72× → 2.50× of
  fsspec), GCS 2.6× faster, S3 unchanged, Azure 25% slower (Azurite's
  per-request cost).
* **3. rm/copy/get.** `_expand_kinds` expands paths exactly like fsspec's
  `expand_path` but keeps the types its `find`/`glob` listings already
  returned; paths given literally are not looked up. Deletes, copies and
  downloads run as files first, and only the paths that fail are looked
  up (a directory then gets the directory step: `rmdir`, `makedirs` or a
  local directory; anything else raises the original error). Reference
  semantics and exceptions are unchanged: the parity tests (tests/python)
  and every compliance suite pass as before. GCS W8: 167 → 2,047 files/s
  (0.18× → 1.90× of gcsfs); Azure W8 442 → 714 (now 1.08× of fsf); SFTP
  W8 40k → 96k files/s.
* **4. Batch sizes.** Classes whose reference is an fsspec
  `AsyncFileSystem` (S3, GCS, Azure, HTTP) now default to
  `fsspec.asyn._get_batch_size()`, honouring `conf["gather_batch_size"]`,
  `conf["nofiles_gather_batch_size"]`, the instance's `batch_size` and the
  calls' `batch_size` arguments (remote-only batches: 1280; transfers with
  local files: `RLIMIT_NOFILE // 8`). Wire concurrency stays bounded by the
  HTTP transport's per-host connection limit (64). SMB, SFTP, local and
  memory, whose references are synchronous, keep the backend hints. HTTP
  W4 went from 2,050 to 16,762 files/s; S3 W3/W4 +37%/+44%.
* **5. `stats()`.** For network backends the top-level counters are the
  backend's wire counters (`source: "wire"`): a 256 MiB `cat_file` now
  shows 33–35 requests on S3/GCS/Azure, 62 SFTP and 133 SMB messages;
  `calls` keeps the per-call counters. fsfast-smb now counts the inline
  compound read of `cat_file` (it counted nothing), every READ message of
  a pipelined read (it counted one per call) and handle opens/closes, and
  no longer counts the bytes of a handle read twice. Local and memory
  report calls (`source: "calls"`).
* **Local FIFO.** `cat_file` of a FIFO or character device reads it as a
  stream (it returned `b""`, its stat size). Note: fsspec's own
  `LocalFileSystem.cat_file` (2026.9.0) raises `io.UnsupportedOperation`
  on a FIFO (it seeks to the end); fsfast deliberately returns the content.
* **HTTP ranged reads that start mid-page stalled ~44 ms (fixed 2026-12-05).**
  Against nginx (sendfile, tcp_nopush), a ranged GET such as
  `bytes=1234-66769` took 44 ms with fsfast's HTTP client and 0.3 ms with
  urllib; page-aligned starts never stalled. Root cause: not the client's
  socket options (`TCP_NODELAY` was already set); nginx leaves Nagle on for
  the response's short tail segment on a kept-alive connection, and the
  client's delayed ACK (40 ms) releases it. Python's `http.client` on a
  kept-alive socket shows the same 44 ms; urllib only escaped because it
  opens a new connection per request (quick-ACK mode). `TCP_QUICKACK` after
  each request write fixes it in a probe but reqwest has no socket hook, so
  fsfast-http now starts ranged GETs of 16 KiB or more on a 4 KiB boundary
  and drops the leading bytes. `python bench/http_midpage.py`
  (nginx 1.24, 64 KiB reads, loopback, 90 reads per case):

  | case | before (median / p90 ms) | after (median / p90 ms) |
  |---|---|---|
  | fsfast `cat_file`, aligned start | 0.21 / 0.31 | 0.15 / 0.20 |
  | fsfast `cat_file`, unaligned start | **43.99 / 44.15** | **0.14 / 0.18** |
  | `http.client` keep-alive, unaligned (control, unchanged) | 44.01 / 47.98 | 44.00 / 47.95 |

  The W1/W3/W6 HTTP rows cannot show a difference at this noise level.
  The before/after runs above moved 20-40% in both directions
  (W1 1,552 then 1,229; W1 open 2,465 then 3,625; W3 29,889 then 24,322;
  W6 588 then 653). To measure the noise itself, the same binary was run
  four times in a row (`bench/run.py --targets http --impls fsfast,reference
  -w W1,W3,W6`, 2026-12-05, results in `bench/results/*-rep{1,2,3}.*` and
  `*-t.*`); fsfast medians (MB/s, ops/s for W3):

  | workload | run 1 | run 2 | run 3 | run 4 | spread |
  |---|---|---|---|---|---|
  | W1 seq-read | 589 | 566 | 402 | 595 | 1.5x |
  | W1 seq-read-open | 638 | 1,036 | 762 | 863 | 1.6x |
  | W3 small-read | 20,700 | 26,813 | 21,295 | 29,521 | 1.4x |
  | W6 random-read | 188 | 316 | 208 | 304 | 1.7x |

  The reference implementation spreads as much (W1 486-861). So the
  before/after W1/W3/W6 figures are not evidence of a regression or a gain;
  the alignment adds one mask and a slice to each ranged read, and the
  stall measurement above (`bench/http_midpage.py`) is the result that
  carries the claim. A tighter A/B of W1 would need many alternating runs
  of old and new binaries, which was not done.
  `cat_ranges` stays because it also bounds read amplification.

## A0b before/after (2026-12-11)

A0b (ADR-0004: explicit knobs, pin tables, `stats()` signals, the endpoint
registry, trace recording) must not change performance. This run compares
the last commit before A0a/A0b (`d45cbfe`) with the close-out tree
(`f277ff0`), both release builds made the same way, on memory, local, s3,
sftp and smb, small and large reads and writes (W1-W4 of the `default`
profile), through fsfast's Python classes and through `fsf`. Raw documents,
scripts and build notes: [`bench/results/a0b/`](../bench/results/a0b/).

**Verdict: every cell is within noise; no regression was found.** Cells
whose medians moved by 10% or more in the first run were measured again
(more rounds, back-to-back before/after pairs and in-process loops), and
none of the moves reproduced.

Method:

* 5 rounds per side on loopback and 3 per side at 20 ms RTT (s3,
  toxiproxy delay backend), each round `repeat=5` timed iterations after
  one warm-up, rounds interleaved ABBA (`before1 after1 after2 before2
  ...`) so drift hits both sides alike.
* `bench/a0b_compare.py` pools the iterations of each cell per side.
  **within noise** means the change of the medians is no larger than the
  larger interquartile range of the two sides (relative to its median),
  and the two min-max ranges overlap.
* Machine load: no build ran during a round (the round script waits for
  `rustc`/`cargo`/`cbmc`), but other engineers' DST runs (`dst run --jobs
  2`, about 1.5 cores) ran during most rounds. Load averages were 6-11 on
  4 cores (`contention-*.txt`). Interleaving spreads this over both sides;
  it widens the spreads below. Absolute figures are therefore lower than in
  the tables above and are not comparable with them.
* An earlier attempt (before the session restart) was discarded: two of
  its after-rounds failed on a full disk (SMB and SFTP W2), and its after
  build predated the last change to `fsfast-core`'s range planner.
* One before-round of the repeat set lost its s3 fsfast W4 cell to RustFS
  answering `503 ServiceUnavailable` after the retries (hence 25/30).

### Loopback, 5 rounds per side (25 iterations per cell and side)

| net | target | impl | workload | unit | n before/after | median before | median after | change | spread before (min-max, CV) | spread after (min-max, CV) | verdict |
|---|---|---|---|---|---|---|---|---|---|---|---|
| loopback | local | fsf | W1 seq-read | MB/s | 25/25 | 6342 | 6572 | +3.6% | 4018-9399, 24.3% | 4339-9158, 20.0% | within noise |
| loopback | local | fsf | W2 seq-write | MB/s | 25/25 | 4444 | 4273 | -3.8% | 2104-4746, 11.7% | 3464-5018, 9.1% | within noise |
| loopback | local | fsf | W3 small-read | ops/s | 25/25 | 8.054e+04 | 7.55e+04 | -6.3% | 3.953e+04-1e+05, 21.0% | 3.994e+04-1.027e+05, 16.5% | within noise |
| loopback | local | fsf | W4 small-write | ops/s | 25/25 | 3501 | 3129 | -10.6% | 2941-1.311e+04, 60.2% | 2440-1.267e+04, 67.4% | within noise |
| loopback | local | fsfast | W1 seq-read | MB/s | 25/25 | 2229 | 2118 | -5.0% | 1947-2748, 9.3% | 1584-2608, 13.3% | within noise |
| loopback | local | fsfast | W1 seq-read-open | MB/s | 25/25 | 5236 | 4886 | -6.7% | 3901-6930, 13.0% | 4271-6004, 10.9% | within noise |
| loopback | local | fsfast | W2 seq-write | MB/s | 25/25 | 4583 | 4534 | -1.1% | 1161-5105, 19.3% | 2218-4843, 12.7% | within noise |
| loopback | local | fsfast | W3 small-read | ops/s | 25/25 | 4.782e+04 | 4.837e+04 | +1.2% | 3.619e+04-7.587e+04, 20.1% | 3.16e+04-6.199e+04, 14.7% | within noise |
| loopback | local | fsfast | W4 small-write | ops/s | 25/25 | 3575 | 3155 | -11.8% | 2351-3.905e+04, 128.8% | 2397-3894, 12.0% | within noise |
| loopback | memory | fsf | W1 seq-read | MB/s | 25/25 | 2.618e+07 | 2.547e+07 | -2.7% | 8.032e+06-2.75e+07, 15.7% | 8.729e+06-2.676e+07, 18.7% | within noise |
| loopback | memory | fsf | W2 seq-write | MB/s | 25/25 | 2264 | 2129 | -6.0% | 1930-2343, 4.5% | 2004-2270, 3.7% | within noise |
| loopback | memory | fsf | W3 small-read | ops/s | 25/25 | 2.519e+06 | 1.956e+06 | -22.3% | 1.803e+06-2.942e+06, 15.4% | 1.604e+06-2.98e+06, 20.8% | within noise |
| loopback | memory | fsf | W4 small-write | ops/s | 25/25 | 5.523e+05 | 5.315e+05 | -3.8% | 5.187e+05-6e+05, 3.6% | 2.998e+05-5.995e+05, 27.3% | within noise |
| loopback | memory | fsfast | W1 seq-read | MB/s | 25/25 | 3174 | 3324 | +4.7% | 880.6-4462, 25.7% | 2354-4018, 13.3% | within noise |
| loopback | memory | fsfast | W1 seq-read-open | MB/s | 25/25 | 6529 | 6648 | +1.8% | 5663-7211, 5.3% | 4379-6839, 7.7% | within noise |
| loopback | memory | fsfast | W2 seq-write | MB/s | 25/25 | 2119 | 2103 | -0.7% | 1719-2269, 6.1% | 1587-2190, 6.8% | within noise |
| loopback | memory | fsfast | W3 small-read | ops/s | 25/25 | 4.99e+05 | 5.084e+05 | +1.9% | 4.067e+05-5.479e+05, 8.1% | 3.291e+05-5.615e+05, 14.8% | within noise |
| loopback | memory | fsfast | W4 small-write | ops/s | 25/25 | 4.055e+05 | 3.96e+05 | -2.3% | 2.354e+05-4.419e+05, 21.7% | 2.229e+05-4.55e+05, 15.7% | within noise |
| loopback | s3 | fsf | W1 seq-read | MB/s | 25/25 | 706.6 | 673.5 | -4.7% | 643.2-824.9, 6.7% | 587.6-773.6, 8.4% | within noise |
| loopback | s3 | fsf | W2 seq-write | MB/s | 25/25 | 270.2 | 301.4 | +11.5% | 154.7-336.2, 16.7% | 167.5-343.6, 16.7% | within noise |
| loopback | s3 | fsf | W3 small-read | ops/s | 25/25 | 5685 | 5935 | +4.4% | 4877-7392, 13.5% | 4585-6975, 10.1% | within noise |
| loopback | s3 | fsf | W4 small-write | ops/s | 25/25 | 1420 | 1368 | -3.7% | 1124-2002, 20.5% | 942.9-2092, 24.0% | within noise |
| loopback | s3 | fsfast | W1 seq-read | MB/s | 25/25 | 514.8 | 511.4 | -0.6% | 438.9-625.5, 8.9% | 400.9-725.7, 18.8% | within noise |
| loopback | s3 | fsfast | W1 seq-read-open | MB/s | 25/25 | 720.6 | 648.4 | -10.0% | 574.5-799.5, 8.7% | 514.9-952.3, 17.8% | within noise |
| loopback | s3 | fsfast | W2 seq-write | MB/s | 25/25 | 260.2 | 257.5 | -1.1% | 128.9-316.7, 24.9% | 113.2-310.4, 18.4% | within noise |
| loopback | s3 | fsfast | W3 small-read | ops/s | 25/25 | 6770 | 5946 | -12.2% | 5514-7736, 8.1% | 4660-7524, 15.1% | within noise |
| loopback | s3 | fsfast | W4 small-write | ops/s | 25/25 | 1523 | 1363 | -10.5% | 1141-1887, 10.9% | 1049-1720, 12.2% | within noise |
| loopback | sftp | fsf | W1 seq-read | MB/s | 25/25 | 623.3 | 633.7 | +1.7% | 559.3-843.2, 10.4% | 537.2-880.6, 13.2% | within noise |
| loopback | sftp | fsf | W2 seq-write | MB/s | 25/25 | 626.3 | 660.2 | +5.4% | 557.7-760.3, 6.8% | 514.4-910.2, 14.4% | within noise |
| loopback | sftp | fsf | W3 small-read | ops/s | 25/25 | 2.161e+04 | 2.31e+04 | +6.9% | 1.704e+04-2.842e+04, 13.0% | 1.579e+04-3.007e+04, 16.4% | within noise |
| loopback | sftp | fsf | W4 small-write | ops/s | 25/25 | 3468 | 3850 | +11.0% | 2618-2.275e+04, 102.9% | 2689-5581, 19.4% | within noise |
| loopback | sftp | fsfast | W1 seq-read | MB/s | 25/25 | 494 | 536.6 | +8.6% | 370-588.1, 11.6% | 218.2-740.3, 23.2% | within noise |
| loopback | sftp | fsfast | W1 seq-read-open | MB/s | 25/25 | 630.8 | 609.6 | -3.4% | 476.3-876.6, 15.5% | 503.3-983.2, 19.2% | within noise |
| loopback | sftp | fsfast | W2 seq-write | MB/s | 25/25 | 605.4 | 602.1 | -0.5% | 443.4-778.4, 9.0% | 452.2-989.9, 20.7% | within noise |
| loopback | sftp | fsfast | W3 small-read | ops/s | 25/25 | 1.425e+04 | 1.477e+04 | +3.7% | 1.153e+04-2.123e+04, 16.9% | 9574-2.03e+04, 19.3% | within noise |
| loopback | sftp | fsfast | W4 small-write | ops/s | 25/25 | 3137 | 3165 | +0.9% | 2165-6055, 38.9% | 2511-2.126e+04, 102.1% | within noise |
| loopback | smb | fsf | W1 seq-read | MB/s | 25/25 | 1627 | 1648 | +1.3% | 1419-1939, 8.0% | 1301-2033, 10.0% | within noise |
| loopback | smb | fsf | W2 seq-write | MB/s | 25/25 | 1951 | 1786 | -8.4% | 1286-2699, 17.7% | 915.3-2345, 19.5% | within noise |
| loopback | smb | fsf | W3 small-read | ops/s | 25/25 | 1.439e+04 | 1.377e+04 | -4.3% | 9784-2.338e+04, 24.5% | 1.038e+04-1.933e+04, 16.6% | within noise |
| loopback | smb | fsf | W4 small-write | ops/s | 25/25 | 1686 | 1537 | -8.9% | 1468-2309, 13.0% | 1267-1755, 7.8% | within noise |
| loopback | smb | fsfast | W1 seq-read | MB/s | 25/25 | 1096 | 1108 | +1.1% | 904.7-1299, 9.5% | 871.8-1323, 9.5% | within noise |
| loopback | smb | fsfast | W1 seq-read-open | MB/s | 25/25 | 1700 | 1808 | +6.3% | 1421-1925, 6.4% | 1417-2150, 9.9% | within noise |
| loopback | smb | fsfast | W2 seq-write | MB/s | 25/25 | 1763 | 1888 | +7.1% | 645.2-2303, 22.5% | 1485-2699, 14.2% | within noise |
| loopback | smb | fsfast | W3 small-read | ops/s | 25/25 | 1.451e+04 | 1.526e+04 | +5.2% | 1.008e+04-2.109e+04, 19.3% | 9349-1.83e+04, 15.3% | within noise |
| loopback | smb | fsfast | W4 small-write | ops/s | 25/25 | 2453 | 1560 | -36.4% | 1197-3424, 31.3% | 1197-1791, 9.1% | within noise |

### s3 at 20 ms RTT (`--net-profile rtt20`), 3 rounds per side

| net | target | impl | workload | unit | n before/after | median before | median after | change | spread before (min-max, CV) | spread after (min-max, CV) | verdict |
|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20 | s3 | fsf | W1 seq-read | MB/s | 15/15 | 421.8 | 429.1 | +1.7% | 371.2-478.7, 6.1% | 387.1-493.4, 6.5% | within noise |
| rtt20 | s3 | fsf | W2 seq-write | MB/s | 15/15 | 222.6 | 233.6 | +4.9% | 191.3-253.1, 7.0% | 173.9-272.4, 10.2% | within noise |
| rtt20 | s3 | fsf | W3 small-read | ops/s | 15/15 | 1285 | 1283 | -0.1% | 1245-1315, 1.8% | 1271-1338, 1.6% | within noise |
| rtt20 | s3 | fsf | W4 small-write | ops/s | 15/15 | 934.3 | 1001 | +7.1% | 816.8-1035, 6.0% | 884.8-1059, 5.1% | within noise |
| rtt20 | s3 | fsfast | W1 seq-read | MB/s | 15/15 | 327.5 | 328.5 | +0.3% | 304-356.3, 4.8% | 308.5-366.6, 5.0% | within noise |
| rtt20 | s3 | fsfast | W1 seq-read-open | MB/s | 15/15 | 406.8 | 421.4 | +3.6% | 372.2-437.3, 4.6% | 346.9-447, 6.2% | within noise |
| rtt20 | s3 | fsfast | W2 seq-write | MB/s | 15/15 | 214.6 | 215 | +0.2% | 141.3-226.3, 9.5% | 156-233.8, 9.7% | within noise |
| rtt20 | s3 | fsfast | W3 small-read | ops/s | 15/15 | 3222 | 3260 | +1.2% | 2658-3717, 9.6% | 2505-3793, 10.1% | within noise |
| rtt20 | s3 | fsfast | W4 small-write | ops/s | 15/15 | 1323 | 1240 | -6.3% | 1001-1559, 11.0% | 973.7-1565, 12.0% | within noise |

### Follow-up of the largest median changes

The rule above calls every cell within noise, but some medians moved by 10%
or more. Each was measured again; none held up:

| cell | first run | follow-up | result |
|---|---|---|---|
| smb fsfast W4 small-write | -36.4% | 6 more rounds: -15.4%; 10 back-to-back pairs: **+1.2%** (1471 vs 1488 ops/s) | The before side had a fast mode (2,500-3,100 ops/s) in 5 of its first 11 rounds, all in the first 40 minutes; once it was gone, both builds ran at 1,300-1,800. In tight alternation the two are equal: Samba's state, not the client. |
| smb fsf W3/W4 (Rust only) | -4.3% / -8.9%; repeat -16.5% / -8.0% | 12 back-to-back `fsf bench` pairs: paired after/before ratio 1.07 (W3) and 0.99 (W4); after faster in 7/12 and 5/12 pairs | equal; both sides drifted down together during the session (W4 from 1,890 to 1,400 ops/s) |
| memory fsf W3 small-read | -22.3% | 6 rounds: -1.2%; 8 pairs: -2.6% | bimodal on both sides (round medians at about 1.9-2.1M and 2.7-2.9M ops/s; 3 of 5 before rounds and 2 of 5 after rounds in the fast mode) |
| memory fsfast W3/W4 | +1.9% / -2.3%; repeat -8.6% / -1.2%; 8 pairs -9.2% / -15.9% | in-process loop of `cat`/`pipe` of 1000 x 4 KiB (80 iterations per process, 12 alternating processes, fresh paths): per-file cost 2.68 vs 2.74 µs for `cat` (min 2.51 vs 2.49) and 1.93 vs 1.95 µs for `pipe` (min 1.84 vs 1.85); after slower in 7/12 pairs | the per-call cost is unchanged to within 2%; the workload figures swing with machine load (the Rust-only fsf rows swing the same way) |
| s3 fsfast W3/W4 | -12.2% / -10.5% | 6 rounds: -1.0% / +3.0% | equal |
| s3 fsfast W1 seq-read-open | -10.0% | 6 pairs: -7.0% (seq-read -16.1%; round medians 443-659 before, 418-714 after; after ahead in 3 of 6 pairs); at 20 ms RTT +3.6%; client CPU of `cat_file` of 128 MiB, 12 iterations x 8 alternating processes: median 201 vs 204 ms, min 195.0 vs 195.6 ms | RustFS is the bottleneck on loopback (50-60% of a core) and swings with load; the client does the same work |
| local W4 small-write (both impls) | -11.8% / -10.6% | 8 pairs: -0.5% (fsfast), +10.3% (fsf) | CV over 100% (writeback); equal |

Client CPU per iteration (`cpu_s` of the fsfast rows, median of round
medians) moved by -7% to +10% across cells with no consistent sign. The two
larger increases in the first run were not confirmed: smb W4 (+21%) was
-0.6% in the 10 alternating pairs, local W3 (+10%) was +1.3% in the 8
pairs.

What A0b adds on the request path, for reference: one `RequestRecord`
(a few relaxed atomic adds) per request in place of the old
`record_request`, one uncontended mutex lock to read the live `IoHints`
once per operation, the endpoint registry's lookup in place of the old
per-client host map (same lock pattern), a byte counter per HTTP body
chunk, and a read of the speculative-scope task-local per request. None of
this shows at the resolution of these measurements.

## Baseline sweep (2026-12-12)

The static S3 baseline of docs/PLAN.md §9.1 ("Benchmark sweep
infrastructure"), measured with `bench/sweep.py` (method:
docs/autotune/sweep.md) through the Python `fsfast.S3FileSystem` (the path
A0c changes) against RustFS, at the toxiproxy reference profiles
`rtt20-1g` (20 ms, 1 Gbit/s) and `rtt80-100m` (80 ms, 100 Mbit/s), plus an
exploratory uncapped W1 run, a small GCS (fake-gcs-server) grid and a Rust
`fsf` reference. Full report with every cell, config and the list of
reduced cells: [`bench/results/sweep-baseline/baseline-report.md`](../bench/results/sweep-baseline/baseline-report.md);
raw documents next to it. 1 h 45 min of sweeps on an otherwise idle 4-core
VM (load 0.0-2.3 in read cells, up to 4.6 in the 20 ms small-file and
listing cells from RustFS's own work); every cell passed the TTFB network
check.

**Current Python S3 defaults (the baseline):** 8 MiB ranged GETs, readahead
maximum 64 MiB, `default_block_size` 50 MiB (upload parts), 10 streams.
Every S3 W1-W6 cell ran at both profiles; W6 was reduced to 500 / 250 calls
and W5d to 16 leaf directories at 80 ms. Not swept: intermediate ladder
points (11.25, 22.75 MiB), `max_concurrency`, W2 thread concurrency. GCS
at 80 ms, GCS W3c-W6, Azure, SMB and SFTP followed in a second pass
("Other backends" below).

### Defaults: throughput and noise per cell (S3)

CV and IQR are of the default's per-iteration throughput; A/A σ is the
per-pair sd of log(A/A ÷ default) from blocks of mirrored rounds (80%
upper limit, df); "±3%" is the rounds a 3% CI half-width at 90% needs;
LB = link-bound (≥ 85% of the profile's rate).

| profile | cell | default | CV | IQR/med | A/A σ (upper, df) | rounds ±3% | requests / iter | bytes moved / asked |
|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 114.4 MB/s | 1.2% | 2.0% | 0.020 (0.035, 3) | 6 | 33 GET | 256.0 / 256.0 MiB |
| rtt20-1g | W1w | 100.5 MB/s | 6.0% | 9.7% | 0.064 (0.093, 5) | 18 | 8 PUT | 256.0 / 256.0 MiB |
| rtt20-1g | W2 (LB) | 107.0 MB/s | 1.8% | 1.7% | 0.023 (0.040, 3) | 6 | 28 GET | 130.5 / 128.0 MiB |
| rtt20-1g | W3 | 5.2 MB/s | 0.8% | 0.6% | 0.009 (0.020, 2) | 6 | 201 GET | 26.4 / 25.3 MiB |
| rtt20-1g | W3c | 34.7 MB/s | 2.3% | 2.5% | 0.026 (0.038, 5) | 8 | 198 GET | 27.9 / 25.1 MiB |
| rtt20-1g | W4r | 2,312 files/s | 1.5% | 1.4% | 0.014 (0.030, 2) | 6 | 500 GET | 7.8 / 7.8 MiB |
| rtt20-1g | W4w | 1,269 files/s | 9.5% | 13.1% | 0.072 (0.105, 5) | 20 | 500 PUT | 7.8 / 7.8 MiB |
| rtt20-1g | W5 | 9.2 (ls+find)/s | 3.3% | 3.7% | 0.066 (0.096, 5) | 18 | 4 LIST | resp 0.8 MiB |
| rtt20-1g | W5d | 6.4 /s | 1.6% | 2.7% | 0.010 (0.021, 2) | 6 | 1 GET + 79 LIST | resp 1.2 MiB |
| rtt20-1g | W6 | 34.7 calls/s | 0.4% | 0.7% | 0.002 (0.005, 2) | 4 | 500 GET + 125 LIST | - |
| rtt80-100m | W1r (LB) | 11.8 MB/s | 0.3% | 0.5% | 0.004 (0.009, 2) | 4 | 33 GET | 256.0 / 256.0 MiB |
| rtt80-100m | W1w (LB) | 11.7 MB/s | 0.1% | 0.1% | 0.002 (0.004, 4) | 4 | 8 PUT | 256.0 / 256.0 MiB |
| rtt80-100m | W2 (LB) | 11.5 MB/s | 0.8% | 1.4% | 0.001 (0.003, 2) | 4 | 26 GET | 130.1 / 128.0 MiB |
| rtt80-100m | W3 | 1.5 MB/s | 0.4% | 0.5% | 0.003 (0.006, 2) | 4 | 201 GET | 26.4 / 25.3 MiB |
| rtt80-100m | W3c | 6.1 MB/s | 3.8% | 5.4% | 0.047 (0.068, 5) | 12 | 198 GET | 27.9 / 25.1 MiB |
| rtt80-100m | W4r | 579 files/s | 1.0% | 1.2% | 0.020 (0.042, 2) | 6 | 500 GET | 7.8 / 7.8 MiB |
| rtt80-100m | W4w | 554 files/s | 0.9% | 1.0% | 0.004 (0.009, 2) | 4 | 500 PUT | 7.8 / 7.8 MiB |
| rtt80-100m | W5 | 4.1 (ls+find)/s | 3.1% | 3.0% | 0.013 (0.027, 2) | 6 | 4 LIST | resp 0.8 MiB |
| rtt80-100m | W5d (16 dirs) | 3.6 /s | 0.5% | 0.4% | 0.003 (0.007, 2) | 4 | 1 GET + 27 LIST | resp 1.2 MiB |
| rtt80-100m | W6 (250) | 9.6 calls/s | 0.3% | 0.3% | 0.004 (0.009, 2) | 4 | 250 GET + 62 LIST | - |

W1-W3 use a 256 MiB object; W4 500 × 16 KiB; W5 2000 keys. LIST is billed
in the PUT class. The 125 / 62 LISTs of W6 are the missing-key probes.

### Candidates against the current defaults (lower 90% bound of candidate ÷ default)

| cell | `request_size` 16 MiB | `request_size` 32 MiB | GETs 8 → 16 → 32 MiB |
|---|---|---|---|
| rtt20-1g W1r (LB) | 0.995 (**0.984**) | 0.995 (**0.986**) | 33 → 17 → 10 |
| rtt20-1g W2 (LB) | 1.003 (**0.996**) | 0.996 (**0.994**) | 28, same wire |
| rtt20-1g W3 | 0.999 (**0.986**) | 0.996 (**0.987**) | 201, same wire |
| rtt20-1g W3c | 1.001 (**0.986**) | 0.995 (**0.982**) | 198, same wire |
| rtt80-100m W1r (LB) | 1.001 (**0.998**) | 1.000 (**0.997**) | 33 → 17 → 10 |
| rtt80-100m W2 (LB) | 1.000 (**0.999**) | 1.000 (**0.999**) | 26, same wire |
| rtt80-100m W3 | 0.998 (**0.998**) | 0.999 (**0.998**) | 201, same wire |
| rtt80-100m W3c | 0.994 (**0.972**) | 0.986 (**0.964**) | 198, same wire |
| uncapped rtt20 W1r (128 MiB) | 0.954 (**0.935**) | 0.875 (**0.858**) | 17 → 9 → 6 |
| uncapped rtt80 W1r (128 MiB) | 0.990 (**0.964**) | 0.944 (**0.931**) | 17 → 9 → 6 |

| cell | `default_block_size` 8 MiB | 16 MiB | 32 MiB | PUTs 50 → 8 / 16 / 32 MiB |
|---|---|---|---|---|
| rtt20-1g W1w | 1.105 (**1.071**) | 1.115 (**1.088**) | 1.067 (**1.036**) | 8 → 34 / 18 / 10 |
| rtt80-100m W1w (LB) | 0.981 (**0.966**) | 0.447 (**0.392**), 25 retries/iter | 1.004 (**1.003**) | 8 → 34 / 43 / 10 |
| uncapped rtt20 W1w (128 MiB) | 1.423 (**1.121**) | 1.360 (**1.182**) | 1.218 (**1.005**) | 5 → 18 / 10 / 6 |
| uncapped rtt80 W1w (128 MiB) | 1.248 (**1.181**) | 1.175 (**1.050**) | 1.084 (**0.992**) | 5 → 18 / 10 / 6 |

GCS (rtt20-1g, 128 MiB): `request_size` 16 / 32 MiB on W1r (LB) 0.993 /
0.984, W2 0.988 / 0.985, W3 0.999 / 0.997 (lower bounds; W2/W3 same
wire); upload chunk (`open.block_size`, default 16 MiB) 8 MiB 0.873
(**0.823**), 32 MiB 1.352 (**1.297**), PUTs 10 → 18 / 6; fake-gcs uploads
are server-bound (26.8 MB/s).

Rust `fsf` reference (rtt20-1g, `bench/run.py`, fsf built 2026-12-11):
`cat_file` 256 MiB 103 (Python) vs 115 MB/s (Rust); 256 MiB write 104 vs
111 MB/s (Rust default 16 MiB parts, 16 streams); `cat_ranges` 500 ×
64 KiB 37.1 vs 67.5 MB/s (Python `max_concurrency=10` vs `fsf -c 32`).

What this means for A0c (exploratory; the confirmatory run is still due):

* **Reads: keep 8 MiB.** Larger ranged GETs change nothing on the wire for
  W2/W3/W3c, are equal in link-bound W1r (half or a third of the GETs) and
  slower when the link is not the limit (up to −12.5% at 32 MiB). The
  pre-specified candidate `request_size=16M` passes the A0c read rule in all
  8 reference read cells (min lower bound 0.972) but not in the uncapped
  W1r cell (0.935).
* **Bytes wasted on random reads do not move with any size candidate** (W2
  2.1-2.5 MiB per 128 MiB, W3 1.1 MiB per 25.3 MiB, W3c 2.8 MiB per
  25.1 MiB, identical for every candidate). "Fewer bytes wasted" needs the
  coalescing/readahead loops, not a size default.
* **Uploads: 32 MiB parts are the only candidate that is no worse in every
  write cell** (lower bounds 1.036, 1.003, 1.005, 0.992) at +25% PUT
  requests; 16 MiB is faster at 20 ms but 2.25× the PUTs and collapses at
  80 ms (below); 8 MiB is 4.25× the PUTs. A 32 MiB part default needs a
  `--candidate default_block_size=32M` confirmation sweep and its netem
  run (decision 12) before it can change.
* **16 MiB upload parts hit the S3 backend's 15 s idle `read_timeout` at
  80 ms / 100 Mbit/s:** every part failed once and was re-sent (512 MiB
  sent per 256 MiB, 2.2× the time). The Rust/CLI default (16 MiB parts,
  16 streams) reproduces it with `fsf cp` (15 errors, 41.3 s vs 22.9 s with
  32 MiB parts). **Fixed** (F-a0-017, 19900b0 plus a drain-paced
  follow-up): re-run of the same sweep cell with the fixed build
  (`bench/results/sweep-baseline/s3/`, default now 32 MiB parts): 16 MiB
  1.003, 50 MiB 0.996, 0 retries, 256 MiB sent per 256 MiB in every arm.
  Only 2 blocks (df 1), so read it as "no regression, n = 2": its printed
  lower bound (1.003) is degenerate; with the pooled S3 write σ (0.054,
  df 16) it would be ≈ 0.95. Residual: tracked uploads need ~1.1-1.5 MB of
  drain per `read_timeout` (≈ 75-100 KB/s per stream at 15 s), F-a0-017.

### Deadband and sample-count calibration (§13 decision 10)

| pool (S3 reference cells) | σ per pair | df | 80% upper | deadband n = 1 / 8 / 32 | pairs to detect 5% (σ / upper) |
|---|---|---|---|---|---|
| all 20 cells | 0.038 | 59 | 0.042 | 6.6 / 2.3 / 1.1% | 4 / 5 |
| reads and metadata | 0.031 | 43 | 0.034 | 5.3 / 1.8 / 0.9% | 3 / 4 |
| writes (W1w, W4w) | 0.054 | 16 | 0.064 | 9.8 / 3.4 / 1.7% | 9 / 12 |
| rtt20-1g | 0.047 | 34 | 0.053 | 8.3 / 2.8 / 1.4% | 6 / 8 |
| rtt80-100m | 0.022 | 25 | 0.025 | 3.8 / 1.3 / 0.7% | 2 / 2 |
| worst cell (rtt20-1g W4w) | 0.072 | 5 | 0.105 | 15.6 / 5.2 / 2.6% (3.8% at upper) | 19 / 40 |

* The 5% deadband stands: the 32-pair deadband is ≤ 2.6% in every
  reference cell (3.8% at the worst cell's upper σ limit).
* 32 samples suffice to detect a 5% gain everywhere at the point σ; the
  three noisiest cells (rtt20-1g W4w, W5, W1w) need 32-40 at their upper
  limits. Recommendation: 32 samples for reads and metadata, 40 (or a
  per-endpoint deadband from measured σ) for writes.
* These σ are per whole iteration (0.2-26 s). A sub-epoch of 1/k of that
  has about √k × σ; at k = 4 the worst cell's 32-sample deadband is ≈ 7.6%.
  Confirm against A1a's sub-epoch samples before fixing the constants.
* Rounds for a ±3% half-width: 4-8 for most cells, 12 for rtt80-100m W3c,
  18-20 for rtt20-1g W1w/W4w/W5: plan future sweeps with these.
* 4 of 28 A/A controls had a lower bound above 1.0 (rtt20-1g W1w 1.016,
  W4w 1.017, W5d 1.011; rtt80-100m W4w 1.003), roughly the chance rate of
  a 90% bound; the rtt20-1g W1w ratios above may be inflated by up to ~4%
  for that reason. None of the 20 S3 reference A/A controls fell below 0.95.

### Other backends: GCS, Azure, SMB, SFTP (2026-12-12, second pass)

The same method for the remaining backends, so every backend has a
baseline with noise estimates: `default` + `default-aa` for W1-W6 at
`rtt20-1g` and `rtt80-100m` (the deadband calibration input), then the
knobs that matter for each backend's defaults on coarse √2-ladder points
(≤ 3 values per knob, one knob per sweep, `--no-aa`). Python path, fresh
instance per iteration, release `_core.abi3.so` built 14:12 (contains the
F-a0-017 upload fix), pilot 6 rounds, at most 8 rounds per cell, toxiproxy
delay backend for every service (SMB and SFTP are plain TCP forwards
through the same veth/TBF path; nothing stopped a profile from carrying a
backend). Per-backend tables (every cell, config, request count, load,
contended rounds) are in `bench/results/sweep-baseline/<backend>/summary.md`
(+ `summary.json`, raw sweep documents beside them); the pooled table is
`bench/results/sweep-baseline/calibration-all-backends.json`.

* **Scale** (smaller than the S3 pass, to fit the time budget): rtt20-1g
  128 MiB object, W2 32 × 4 MiB, W3/W3c 100 reads, W4 200 files, W5 1000
  keys, W6 250 calls; rtt80-100m 64 MiB, W2 16 × 4 MiB, W3/W3c 50 reads,
  W4 200 files, W5 1000 keys, W5d fanout 4, W6 100 calls.
* **Wall and load.** 2 h 48 min from the first to the last sweep (S3
  re-check included), about 2 h 40 min of it sweeping; no cargo/rustc
  build was running when each sweep started (the runner checked only
  then, not during the rounds, so builds by other engineers during a sweep
  cannot be ruled out); two `azure-bs-rtt80` launches at 16:55 exited at
  once (0 s, exit 1, nothing measured) before the 17:01 re-run; 1-minute load
  0.0-3.5; CPU-contended rounds (PSI ≥ 0.10, not excluded): Azure 62/204
  (Azurite is one busy Node.js process), GCS 18/150, SMB 0/186, SFTP 0/194.
* **Network check.** Every GCS and Azure cell passed (min TTFB ≥ 0.8 × RTT).
  SMB W5, W5d, W6 (both profiles) and SFTP (all cells) report no per-op
  TTFB in `stats()`, so the sweep marks them "NETWORK CHECK FAILED (0
  iterations below the floor, min None)" and exits 1; that is missing
  evidence, not a failed profile. **SMB W1w is different:** the SMB write
  latency was measured wrongly in this build (F-a0-018: the timer started
  when the handle began waiting for the oldest in-flight WRITE, not when
  the WRITE was sent), so SMB write TTFB tracked chunk transmission time
  (≈ 8.5 / 17.6 / 36.5 / 70 ms for 1/2/4/8 MiB at 1 Gbit/s) and contained
  no RTT. The `smb-wchunk-rtt20` W1w failure (min 8.45 ms) is that
  artefact, and the SMB W1w checks that passed (e.g. noise rtt20 at
  17.07 ms against a 16 ms floor) are not evidence either; fixed after the
  sweep (the latency now runs from sending the WRITE to the reply's
  arrival). **Re-run 2026-12-13 with the fix: SMB W1w passes at both
  profiles** (min write TTFB 285.7 ms against the 16 ms floor, 2,680 ms
  against 64 ms); the values are mostly the wait behind the other ~15
  2 MiB WRITEs in flight on the capped link (≈ 252 ms / 2.5 s) plus the
  RTT, so they show the profile and its rate cap were in effect rather
  than isolating the RTT (bench/results/sweep-baseline/baseline-report.md,
  "Re-runs with the current build"). The serial cells show the delay was in effect: W6 takes
  22.8 / 90 ms per call on SMB and 21.9 / 82 ms on SFTP at 20 / 80 ms.
  Recording a TTFB for SMB metadata compounds and for SFTP would let the
  check pass.
* **Errors in the metadata cells are expected not-found replies.** W6
  calls `info`/`exists`/`isdir` on a missing key 1 time in 4: 62 per
  iteration at 250 calls, i.e. 744 per 12 iterations (GCS, Azure, SMB;
  SFTP counts 2 per missing path, 1488). The Azure W5 (32) and W5d
  (1216 / 384) error counts are the 404s of the HEAD that Azure `ls`/`find`
  sends for the path next to its LIST (one per `ls`/`find` of a
  directory: 2 per W5 iteration, 76 / 24 per W5d iteration; verified
  2026-12-12, see bench/results/sweep-baseline/baseline-report.md).

* **sch_netem (re-checked 2026-12-12 14:30): still unavailable, so the
  netem backend cannot be validated here.** The kernel (6.18.44-fc-v1607)
  is built with `# CONFIG_NET_SCH_NETEM is not set` and `# CONFIG_MODULES
  is not set` (`/proc/config.gz`): there is no `/proc/modules`, no
  `/lib/modules/<release>`, no `modprobe`, and `tc qdisc add dev lo root
  netem delay 10ms` in a scratch namespace fails with "Specified qdisc kind
  is unknown". `bench/netem/validate.py --backend netem` stops at
  "this kernel has no sch_netem". Only TBF, HTB and ingress qdiscs are
  built in. A runner for the netem backend needs a kernel with
  `CONFIG_NET_SCH_NETEM=y` (or `=m` plus module loading and the module
  installed), root/`CAP_NET_ADMIN`, and `ip`/`tc`/`iptables`; then run
  `bench/netem/validate.py --backend netem` and keep its JSON next to the
  toxiproxy validation.

Default throughput and noise (A/A σ per pair; ±3% = rounds for a 3% CI
half-width; LB = link-bound):

| backend | profile | W1r | W1w | W2 | W3 | W3c | W4r | W4w | W5 | W5d | W6 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| gcs | rtt20-1g | 113.1 MB/s LB, σ 0.017 | 29.1 MB/s, σ 0.077 | 109.0 LB, 0.006 | 5.9, 0.004 | 46.2, 0.025 | 787 files/s, 0.017 | 526, 0.062 | 13.3 /s, 0.061 | 16.0, 0.036 | 39.5 calls/s, 0.000 |
| gcs | rtt80-100m | 11.6 LB, 0.006 | 8.8, 0.035 | 11.7 LB, 0.001 | 1.5, 0.003 | 5.4, 0.051 | 219, 0.004 | 211, 0.008 | 4.9, 0.004 | 6.4, 0.018 | 11.7, 0.002 |
| azure | rtt20-1g | 111.5 LB, 0.018 | 44.6, 0.076 | 104.7, 0.070 | 5.2, 0.014 | 30.9, 0.017 | 618, 0.042 | 478, 0.037 | 7.8, 0.125 | 1.7, 0.027 | 33.9, 0.012 |
| azure | rtt80-100m | 11.6 LB, 0.004 | 10.7 LB, 0.017 | 11.5 LB, 0.004 | 1.5, 0.003 | 5.6, 0.110 | 207, 0.011 | 194, 0.042 | 4.2, 0.075 | 1.5, 0.021 | 9.5, 0.003 |
| smb | rtt20-1g | 110.4 LB, 0.001 | 112.2 LB, 0.019 | 106.6 LB, 0.022 | 5.8, 0.017 | 35.0, 0.007 | 1,061, 0.014 | 1,072, 0.009 | 17.0, 0.049 | 1.9, 0.007 | 43.8, 0.009 |
| smb | rtt80-100m | 11.3 LB, 0.007 | 11.4 LB, 0.015 | 11.4 LB, 0.001 | 1.5, 0.000 | 6.4, 0.002 | 291, 0.020 | 288, 0.011 | 3.2, 0.009 | 1.2, 0.002 | 11.1, 0.005 |
| sftp | rtt20-1g | 108.4 LB, 0.017 | 86.4, 0.047 | 107.0 LB, 0.031 | 5.8, 0.011 | 18.2, 0.001 | 426, 0.009 | 629, 0.028 | 9.6, 0.013 | 1.0, 0.004 | 45.7, 0.003 |
| sftp | rtt80-100m | 11.0 LB, 0.003 | 11.6 LB, 0.001 | 11.4 LB, 0.000 | 1.5, 0.001 | 4.5, 0.002 | 115, 0.001 | 173, 0.005 | 2.7, 0.002 | 0.8, 0.002 | 12.2, 0.000 |

(GCS rtt20-1g W1r/W1w/W2/W3 and SMB W1w at both profiles are the
2026-12-13 re-runs with the current build (b80aad0 plus the small-file
fixes): `gcs/sweep-20261213T004451Z-gcs-rtt20` replaces the 8da1285
document of 2026-12-12 11:32 (pre-F-a0-017), and the SMB W1w rows come
from `smb/sweep-20261213T005148Z-smb-w1w-recheck-rtt20` /
`...005217Z-...-rtt80` (with the F-a0-018 latency fix; 6 rounds each, not
capped). Every other second-pass cell ran with the
14:12 build (b323214, F-a0-017 fixed) or, from 16:25 on, ceb22de (adds
only the `open_part_size` report); the S3 rows of the pooled table are
the first pass (8da1285, pre-fix) except rtt80-100m W1w.) Per backend:

* **GCS (fake-gcs-server).** Pooled σ 0.037 (df 48; rtt20-1g 0.045,
  rtt80-100m 0.024); rounds for ±3%: 4-8 for most cells, 10-16 for the
  20 ms listing/write cells, 24 for rtt20-1g W1w (σ 0.077, the emulator's
  serial uploads; 0.118 and 48 rounds in the 8da1285 run). Knobs at rtt80-100m (64 MiB): `request_size` 16 / 32 MiB
  on W1r 1.005 (lower **0.994**) / 1.000 (**0.993**), GETs 9 → 5 → 4,
  link-bound; upload chunk `open.block_size` 8 MiB 0.920 (**0.913**),
  **32 MiB 1.073 (lower 1.056)**, PUTs 6 → 10 / 4 (rtt20-1g, re-run 2026-12-13:
  32 MiB 1.323, lower 1.247; 8 MiB 0.902, lower 0.884; the 8da1285 run had
  1.352 / 1.297 and 0.873 / 0.823). W1w is not link-bound at either profile (21% / 71%):
  fake-gcs takes a resumable upload's chunks one after another.
* **Azure (Azurite).** Noisiest backend: pooled σ 0.055 (df 50; rtt20-1g
  0.060, rtt80-100m 0.050), worst cell rtt20-1g W5 σ 0.125 (upper 0.216);
  rounds for ±3%: 4-10 for most cells, 20-54 for rtt20-1g W1w/W2/W5 and
  rtt80-100m W3c and W5 (9 of 20 cells capped at 8 rounds). `blocksize`
  (default: 8 MiB upload blocks) acts on uploads only: W1r is the same wire
  (17 GETs of 8 MiB) for 4/16/32 MiB. W1w: 4 MiB 1.060 (**1.022**) /
  1.030 (**1.017**), 16 MiB 0.992 (**0.960**) / 0.974 (**0.967**), 32 MiB
  0.936 (**0.904**) / 0.936 (**0.923**) at 20 / 80 ms; PUTs per 128 / 64 MiB
  17 → 33 / 9 → 17 at 4 MiB. `max_concurrency` 8 / 32 on W1r, W2, W4r
  (same wire): within ±4%, unadjusted lower bounds 0.958-1.008; one is
  above 1 (32 on rtt20-1g W4r: 1.039, lower 1.008, Bonferroni-adjusted
  0.994; exploratory, capped).
* **SMB (Samba, share `data`).** Pooled σ 0.017 (df 44; rtt20-1g 0.022,
  rtt80-100m 0.010), worst rtt20-1g W5 σ 0.049; rounds for ±3%: 4-6 for
  19 of 20 cells, 12 for rtt20-1g W5 (W1w re-run 2026-12-13: σ 0.019 /
  0.015, 6 rounds; the second pass had 0.063 / 0.045, capped at 8). `read_chunk_size`
  (default 2 MiB): 1 MiB 0.817 (**0.808**) / 0.938 (**0.931**) on W1r at
  20 / 80 ms; 4 MiB 1.001 / 1.003, 8 MiB 1.018 (**1.011**) / 1.011
  (**0.996**) on W1r but 0.959 (**0.941**) on rtt20-1g W2.
  1 MiB on rtt20-1g W2: 1.011 (lower 1.004, adjusted 1.000; twice the
  GETs, link-bound). `write_chunk_size` 1/4/8 MiB and `max_inflight` 8/32
  (rtt20-1g W1r/W1w, and `write_chunk_size` on rtt80-100m W1w): within
  ±2%, unadjusted lower bounds 0.968-0.997 (the 0.963 quoted before was
  the adjusted bound of `max_inflight=32`; 1.011 was a ratio). Every SMB
  W1/W2 cell is link-bound at the default.
* **SFTP (OpenSSH).** Quietest: pooled σ 0.018 (df 43; rtt20-1g 0.024,
  rtt80-100m 0.002); rounds for ±3%: 4 for 13 of 20 cells, 6-12 for the
  rest. Request size (default: the server's `limits@openssh.com` maximum,
  255 KiB): `read_chunk_size` 64 KiB 0.699 (**0.696**), 128 KiB 0.832
  (**0.828**) on rtt20-1g W1r; `write_chunk_size` 64/128 KiB no change
  (W1w 0.975-0.987). `max_inflight` (default 64): 16 and 32 lose 17% on
  W1r (lower 0.831 / 0.829), 128 gains 0.7% (**1.006**, link-bound). On
  rtt20-1g W1w all three are slightly *faster* (16: 1.012, lower 1.004;
  32: 1.015, 1.002; 128: 1.014, 1.007, adjusted 0.998 / 0.992 / 1.002;
  same wire, exploratory). `connections` 1/2/8 (default 4) on W2, W4r,
  W4w at either profile (same wire): within ±2%, unadjusted lower bounds
  0.970-1.004, two above 1 (2 on rtt20-1g W2: 1.018, lower 1.001; on
  W4r: 1.005, lower 1.004); the 0.952 quoted before was the adjusted bound
  of `connections=1` on W4r.

### Combined noise and deadband (all backends, reference profiles)

Pooled A/A σ per pair (df-weighted over cells; S3 = the 20 reference cells
of the first pass with rtt80-100m W1w replaced by the re-check):

| pool | cells | σ pair | df | 80% upper | deadband n = 1 / 8 / 32 | n = 32 at upper | pairs to detect 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| S3 (RustFS) | 20 | 0.039 | 56 | 0.043 | 6.8 / 2.4 / 1.2% | 1.3% | 5 / 5 | 5 / 6 |
| GCS (fake-gcs) | 20 | 0.037 | 48 | 0.041 | 6.4 / 2.2 / 1.1% | 1.2% | 4 / 5 | 5 / 6 |
| Azure (Azurite) | 20 | 0.055 | 50 | 0.061 | 9.7 / 3.3 / 1.7% | 1.8% | 9 / 10 | 10 / 12 |
| SMB (Samba) | 20 | 0.017 | 44 | 0.019 | 3.0 / 1.0 / 0.5% | 0.6% | 1 / 1 | 2 / 2 |
| SFTP (OpenSSH) | 20 | 0.018 | 43 | 0.019 | 3.0 / 1.0 / 0.5% | 0.6% | 1 / 2 | 2 / 2 |
| all backends | 100 | 0.037 | 241 | 0.039 | 6.3 / 2.2 / 1.1% | 1.1% | 4 / 4 | 5 / 5 |
| all backends, writes (W1w, W4w) | 20 | 0.048 | 54 | 0.052 | 8.3 / 2.9 / 1.4% | 1.6% | 7 / 8 | 8 / 9 |
| all backends, reads + metadata | 80 | 0.034 | 187 | 0.035 | 5.7 / 2.0 / 1.0% | 1.0% | 3 / 4 | 4 / 4 |
| worst cells (one each) | | GCS rtt20 W1w 0.077 (up 0.120); Azure rtt20 W5 0.125 (0.216); SMB rtt20 W5 0.049 (0.084); SFTP rtt20 W1w 0.047 (0.081) | | | | | | |

* The S3 conclusions carry over: the 5% deadband with 32 samples holds for
  every backend pool (32-pair deadband ≤ 1.8% at the upper σ limit). Writes
  are 1.4× noisier than reads and metadata pooled (1.7× before the
  2026-12-13 GCS/SMB re-runs), and the 20 ms
  profile is noisier than 80 ms (server CPU shows at 20 ms).
* The emulators are the noisy servers: Azurite's worst cell (σ 0.125)
  needs ≈ 40-75 pairs to detect a 5% gain, fake-gcs W1w ≈ 24 (σ 0.077; 58 at its upper limit; 56 in the 8da1285
  run). A tuner
  that uses one deadband for all endpoints should take it from the
  per-endpoint measured σ rather than a constant, or at least 40 samples
  for writes (as for S3).

### Defaults that look mis-sized (flags only; any change is a separate gated decision)

* **GCS upload chunk (16 MiB class default): 32 MiB looks better** —
  lower bounds 1.247 (rtt20-1g, 128 MiB, re-run 2026-12-13 with the
  current build; 1.297 on 8da1285) and 1.056 (rtt80-100m, 64 MiB),
  PUTs −40-50%; 8 MiB is worse (0.902, lower 0.884 / 0.920, lower 0.913).
  Emulator evidence only
  (fake-gcs serialises resumable chunks); needs a real-endpoint or
  second-server check, then a `--candidate open.block_size=32M` sweep and
  its netem run before decision 12 allows a change.
* **Azure upload blocks (8 MiB): not mis-sized.** 4 MiB is slightly faster
  on Azurite (lower 1.022 / 1.017) at 2× the PUTs; 16 and 32 MiB are worse
  (32 MiB lower 0.904 / 0.923), so adlfs's 50 MiB would be a regression
  here and the 8 MiB backend default is the right side.
* **SMB 2 MiB chunks, 16 in flight; SFTP 255 KiB requests, 64 in flight,
  4 connections: well sized.** Smaller requests or fewer requests in
  flight lose 6-30%; larger ones are within -4% to +2% (link-bound; SMB
  8 MiB reads lose 4% on rtt20-1g W2, lower 0.941).
* **Small-file reads (fixed 2026-12-13, not a size knob).** `cat` of
  200 × 16 KiB at 80 ms reached only 219 files/s on GCS, 207 on Azure, 291
  on SMB and 115 on SFTP (17, 17, 23 and 9 files per round trip) against
  S3's 471 at the same 200 files (579 was the first pass's 500 files). The
  causes were the GCS/Azure starting connection limit (16, now 64 as for
  S3), SMB's lazily connected slots (the others now connect in the
  background after the first logon) and SFTP's READ sizing (3 → 2 round
  trips per file) with 32 files in flight (now 64). Paired before/after,
  same 200 files: see "Small-file before/after (2026-12-13)" below.

### Dropped or reduced cells (second pass; no silent caps)

* **Interrupted:** `smb-inflight-rtt80` (W1r/W1w, `max_inflight` 8/32) was
  killed at 16:55 by the runner's 2 h background limit during its W1r
  pilot; not re-run (rtt20-1g showed no effect and both cells are
  link-bound at the default). Its scratch directory was removed (with the
  reference client; see the SMB `rm` finding below).
* **Aborted and re-run:** the first `azure-bs-rtt80` (W1r+W1w) stopped on
  the disk guard (Azurite keeps deleted blob extents until its own GC;
  free disk fell to 3.0 GB and stayed there for the 600 s wait). Re-run
  with W1w only (`--disk-wait 1500`); W1r was dropped because `blocksize`
  is the same wire on reads (rtt20-1g).
* **Not run for time:** SFTP `read_chunk_size`, `write_chunk_size`,
  `max_inflight` at rtt80-100m (W1r/W1w/W2 are link-bound at the default,
  88-93%); SFTP `connections` on rtt80-100m W2 (link-bound, 91%).
* **Not swept:** GCS rtt80-100m `request_size` on W2/W3 (same wire by
  construction: W2/W3 ranges are ≤ 4 MiB; shown at rtt20-1g and on S3);
  GCS `max_concurrency`, `upload_chunk_size`; Azure `upload_concurrency`,
  `request_size`, `max_concurrency` on W1w/W3c/W4w/W5d; SMB
  `max_credits`, `connections`, the encrypted share `enc`; SFTP requests
  above 255 KiB (the server's limit); intermediate ladder points (only
  ×2 steps were run); 2-knob grids.
* **Capped at 8 rounds** (bounds reported as achieved): A/A cells GCS
  rtt20-1g W4w, W5, W5d, rtt80-100m W1w, W3c (GCS rtt20-1g W1w is capped
  at 10 rounds, also in the 2026-12-13 re-run); Azure rtt20-1g W1w, W2, W4r, W4w,
  W5, W5d, rtt80-100m W3c, W4w, W5; SMB rtt20-1g W2, W5 (W1w at both
  profiles was capped in the second pass; its 2026-12-13 re-run reached
  the target in 6 rounds); SFTP rtt20-1g W1w, W2, W4w. Knob cells: `azure-bs-rtt20` W1w,
  `azure-mc-rtt20` W2 and W4r, `smb-rchunk-rtt20` W2, `smb-wchunk-rtt20`
  W1w, `smb-inflight-rtt20` W1w, `sftp-conn-rtt20` W2 and W4r.
* **Reduced scale** as listed above (W4 200 files instead of 500, W6
  250/100 calls, 128/64 MiB objects).
* **SMB recursive `rm` bug found while cleaning up:** `fsfast.SMBFileSystem.rm(path,
  recursive=True)` fails with `STATUS_DIRECTORY_NOT_EMPTY` on a directory
  that contains only an empty subdirectory (`makedirs('data/x/b');
  rm('data/x', recursive=True)`); fsfast memory, local and SFTP remove it.
  Narrowed afterwards: it happens only for a share-relative path *without*
  the leading `/` (`/data/x` and `smb://host/data/x` work, deep trees
  included). `find` names the children `/data/x/b/` while the expansion
  keeps the root as given (`data/x`), so the deepest-first order of the
  sorted expansion puts the root first. fsspec's reference SMB filesystem
  cannot use that path form at all (it builds the UNC path
  `\\127.0.0.1data\...` and fails to connect), so this is fsfast
  accepting a form the reference rejects, then mishandling it. Fixed
  2026-12-12 (F-a0-019): `_strip_protocol` names `data/x` as `/data/x`,
  so both forms behave the same (`test_recursive_rm_of_a_share_relative_path`).

## Small-file before/after (2026-12-13)

Paired before/after of the W4 small-file fixes (GCS/Azure start at 64
connections per host instead of 16, SMB connects its other slots in the
background after the first logon, SFTP sizes the READ of a file to its
size seen at open and keeps 64 files in flight instead of 32), all five
backends at **200 × 16 KiB**, both reference profiles. Harness
`bench/results/small-file/ab_sweep.py`: `bench/sweep.py` unchanged, but
two workers per profile, the `default` and A/A arms importing the b80aad0
package with its release extension and the `build=after` arm the current
release build, so every ratio is after ÷ before, paired in mirrored blocks
(one-sided 90% bounds; fresh instance per iteration; at most 16 rounds).
No build was running at any start; the 20 ms S3 and GCS cells and S3
rtt80-100m W4w were CPU-contended in every round (server CPU), the others
in 0-4 rounds.
Details, method and reproduction: `bench/results/small-file/README.md`.
Review follow-up (same README, "Review follow-up"): the SFTP batch
concurrency of 64 also widened large-read fan-out past `max_inflight`
(F-a0-020, fixed: a handle's READs are capped at `max_inflight`); SFTP
W1r/W2/W3 before/after at both profiles show no change (lower bounds
0.992-1.000), and a 256 MiB loopback `cat_file` peaks ~50 MB below the
b80aad0 build. The SMB tree pre-connect (F-a0-021) leaves rtt80-100m W4r
unchanged (0.997, lower 0.992).

| backend | profile | cell | before files/s | after files/s | ratio | lower 90% | A/A ratio (lower) | requests per file (both) | files per RTT before → after | rounds | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|
| s3 | rtt20-1g | W4r | 1,979 | 1,915 | 0.983 | **0.974** | 1.006 (0.992) | 1 GET | 40 → 38 | 14 |  |
| s3 | rtt20-1g | W4r | 1,936 | 1,915 | 0.987 | **0.974** | 0.984 (0.974) | 1 GET | 39 → 38 | 24 | repeat, capped |
| s3 | rtt20-1g | W4w | 1,485 | 1,513 | 0.999 | **0.984** | 1.003 (0.994) | 1 PUT | 30 → 30 | 16 | capped |
| s3 | rtt80-100m | W4r | 471 | 471 | 1.002 | **0.992** | 0.987 (0.982) | 1 GET | 38 → 38 | 6 |  |
| s3 | rtt80-100m | W4w | 379 | 380 | 1.013 | **0.979** | 1.016 (0.958) | 1 PUT | 30 → 30 | 16 | capped |
| gcs | rtt20-1g | W4r | 793 | 2,035 | 2.545 | **2.516** | 0.996 (0.989) | 1 GET | 16 → 41 | 16 | capped |
| gcs | rtt20-1g | W4w | 561 | 571 | 0.999 | **0.956** | 1.015 (0.989) | 1 PUT | 11 → 11 | 16 | capped |
| gcs | rtt80-100m | W4r | 219 | 488 | 2.235 | **2.213** | 1.001 (1.000) | 1 GET | 17 → 39 | 6 |  |
| gcs | rtt80-100m | W4w | 212 | 385 | 1.814 | **1.801** | 1.006 (1.005) | 1 PUT | 17 → 31 | 6 |  |
| azure | rtt20-1g | W4r | 660 | 1,069 | 1.624 | **1.583** | 1.007 (0.978) | 1 GET | 13 → 21 | 16 | capped |
| azure | rtt20-1g | W4w | 554 | 788 | 1.407 | **1.349** | 1.010 (0.971) | 1 PUT | 11 → 16 | 16 | capped |
| azure | rtt80-100m | W4r | 209 | 472 | 2.264 | **2.237** | 1.006 (0.997) | 1 GET | 17 → 38 | 10 |  |
| azure | rtt80-100m | W4w | 199 | 423 | 2.076 | **2.044** | 0.996 (0.985) | 1 PUT | 16 → 34 | 16 | capped |
| smb | rtt20-1g | W4r | 1,086 | 1,725 | 1.591 | **1.574** | 0.997 (0.994) | 1 GET | 22 → 34 | 8 |  |
| smb | rtt20-1g | W4w | 1,088 | 1,744 | 1.597 | **1.583** | 1.005 (0.994) | 1 PUT | 22 → 35 | 8 |  |
| smb | rtt80-100m | W4r | 287 | 454 | 1.562 | **1.537** | 1.002 (0.993) | 1 GET | 23 → 36 | 14 |  |
| smb | rtt80-100m | W4w | 289 | 447 | 1.540 | **1.520** | 0.998 (0.990) | 1 PUT | 23 → 36 | 8 |  |
| sftp | rtt20-1g | W4r | 428 | 1,112 | 2.593 | **2.577** | 1.001 (0.992) | 1 GET | 9 → 22 | 6 | no TTFB (net check n/a) |
| sftp | rtt20-1g | W4w | 636 | 1,118 | 1.697 | **1.646** | 0.998 (0.993) | 2 PUT | 13 → 22 | 16 | capped, no TTFB (net check n/a) |
| sftp | rtt80-100m | W4r | 115 | 302 | 2.622 | **2.617** | 1.001 (1.000) | 1 GET | 9 → 24 | 6 | no TTFB (net check n/a) |
| sftp | rtt80-100m | W4w | 173 | 302 | 1.710 | **1.679** | 1.005 (1.000) | 2 PUT | 14 → 24 | 16 | capped, no TTFB (net check n/a) |

* GCS, Azure, SMB and SFTP are 1.4-2.6× faster in every cell (lower
  bounds 1.35-2.62), except GCS rtt20-1g W4w (fake-gcs serialises uploads;
  0.999, lower 0.956). Requests per file are unchanged (1 GET per `cat`,
  1 PUT per `pipe`, SFTP 2).
* At 80 ms, `cat` now reaches 454-488 files/s on GCS, Azure and SMB,
  level with S3 (471 at 200 files); SFTP 302 (was 115). S3 itself is
  unchanged (no code change; 0.983-1.013, and the 20 ms W4r repeat's own
  A/A control showed the same −1.6%).
* SFTP records no per-op TTFB, so its network check cannot pass (missing
  evidence); every other cell passed (22.5-29.9 ms at 20 ms, 88.7-94.9 ms
  at 80 ms).

## Slow start and TTFB: current build vs ceb2b8c (2026-12-13)

Re-measurement of the uncommitted tree over ceb2b8c (AIMD slow start up
to a threshold of 64 in the HTTP transport; TTFB recorded for SFTP and SMB
metadata compounds, F-a0-022; SMB READ budget, F-a0-023) against a release
build of ceb2b8c, in the cells where the slow start can act (HTTPFileSystem
starts at 16 with a maximum of 64) and in controls where it must not.
Harness `bench/results/slow-start/http_ab.py`: the small-file A/B harness
(`default`/A/A on the ceb2b8c build, `build=after` on the current build,
mirrored blocks, one-sided 90% bounds, fresh instance per iteration) plus
a local range-capable HTTP server behind toxiproxy (no nginx here). W1r and
S3 W1w at 64 MiB, W2 32 × 1 MiB ranges, W4r 200 × 16 KiB. No build ran
during any measurement, no round was CPU-contended, no iteration failed,
and every cell passed the network check. 33 min of measurement; nothing
dropped. Details and reproduction: `bench/results/slow-start/README.md`.

| backend | profile | cell | before | after | ratio | lower 90% | A/A ratio (lower) | AIMD limit at end, before → after |
|---|---|---|---|---|---|---|---|---|
| http | rtt20-1g | W4r | 308 files/s | 781 files/s | 2.531 | **2.499** | 1.004 (0.991) | 25 → 64 |
| http | rtt80-100m | W4r | 218 files/s | 423 files/s | 1.939 | **1.935** | 1.001 (0.995) | 25 → 64 |
| http | rtt20-1g | W2 (`cat_ranges`, 13 GETs) | 81.8 MB/s | 81.6 MB/s | 0.996 | **0.991** | 0.997 (0.996) | 16 → 20 |
| http | rtt80-100m | W2 (`cat_ranges`, 13 GETs) | 9.0 MB/s | 9.0 MB/s | 1.000 | **0.999** | 0.999 (0.999) | 16 → 20 |
| http | rtt20-1g | W2 (32 threads) | 110.4 MB/s | 111.7 MB/s | 1.010 | **1.007** | 1.005 (0.997) | 17 → 41 |
| http | rtt80-100m | W2 (32 threads) | 11.6 MB/s | 11.6 MB/s | 1.000 | **1.000** | 1.000 (1.000) | 17 → 41 |
| http | rtt20-1g | W1r | 107.0 MB/s | 107.4 MB/s | 1.007 | **1.003** | 1.001 (0.996) | 16 → 17 |
| http | rtt80-100m | W1r | 11.6 MB/s | 11.5 MB/s | 0.998 | **0.990** | 0.996 (0.986) | 16 → 17 |
| http, `limit_per_host=32` | rtt20-1g | W4r | 310 files/s | 469 files/s | 1.515 | **1.502** | 0.999 (0.994) | 25 → 32 |
| http, `limit_per_host=32` | rtt80-100m | W4r | 217 files/s | 325 files/s | 1.499 | **1.489** | 1.007 (1.000) | 25 → 32 |
| s3 | rtt80-100m | W4r | 467 files/s | 466 files/s | 1.003 | **0.991** | 1.003 (0.997) | 66 → 66 |
| s3 | rtt80-100m | W1w | 11.2 MB/s | 11.2 MB/s | 0.999 | **0.998** | 1.000 (0.999) | 64 → 64 |
| s3, `limit_per_host=32` | rtt80-100m | W4r | 343 files/s | 341 files/s | 0.996 | **0.996** | 0.999 (0.996) | 32 → 32 |
| gcs, `limit_per_host=32` | rtt80-100m | W4r | 345 files/s | 345 files/s | 0.999 | **0.996** | 1.001 (1.000) | 32 → 32 |
| azure, `limit_per_host=32` | rtt80-100m | W4r | 327 files/s | 327 files/s | 1.002 | **0.994** | 1.002 (0.989) | 32 → 32 |

* HTTP `cat` of small files: ×2.53 at 20 ms and ×1.94 at 80 ms (lower
  bounds 2.50 and 1.94); the limit reaches 64 instead of 25. At 20 ms the
  single-process Python test server probably limits the after side.
* HTTP large reads are unchanged: `cat_ranges` (13 GETs) and W1r (14) never
  have more than the starting 16 in flight; 32 threads of `cat_file` grow
  the limit to 41 but are link-bound (1.010, lower 1.007; 1.000).
* An explicit `limit_per_host` stays a ceiling (owner decision 8): HTTP with
  32 stops at exactly 32 in every iteration and still gains ×1.50; S3, GCS
  and Azure with 32 start at their maximum and are unchanged (lower bounds
  0.994-0.996).
* S3 defaults at 80 ms / 100 Mbit/s: unchanged (W4r lower 0.991, W1w
  0.998). Requests per iteration are identical in both builds in every cell.

**Network check with real TTFB** (current build, `bench/sweep.py`, default
and A/A only, 4 rounds): every SMB W5/W5d/W6 and SFTP W5/W5d/W6/W1r cell
passes at both profiles, 0 iterations below the floor. Min per-op median
TTFB: SMB 21.0-22.4 ms and 81.1-81.2 ms, SFTP 21.0-21.9 ms and
80.8-81.1 ms, against floors of 16 and 64 ms. A/A ratios 0.998-1.010
(lower ≥ 0.989).

## Large downloads (2026-12-19)

`cat_file` of a large file over HTTP ran at 0.51x the speed of `curl -o
/dev/null` on the CI runner (2,247 against 4,404 MB/s), while it was the
fastest of those that return the data (obstore: 1,863 MB/s). What it spent
its time on was memory, not HTTP:

* The result is a new `bytes` object, and the first write to each of its
  4 KiB pages is a page fault. `curl` writes to the same small buffer again
  and again. Buffers of 4 MiB and more now ask for 2 MiB pages
  (`madvise(MADV_HUGEPAGE)`, Linux only; NumPy does the same).
* One thread copied everything out of the receive buffers. `cat_file` now
  has a second thread for it, with backends that receive into the caller's
  buffer (HTTP, S3, GCS, Azure, SFTP).

A 256 MiB file in the page cache, best / median of 12 runs in ms. This is a
model in Rust of the steps that `cat_file` takes, not a run of the benchmark:
a Linux container on an Apple silicon Mac (4 cores, kernel 7.0, 4 KiB pages),
loopback, and a server that uses `sendfile`:

| | best | median |
|---|---|---|
| before | 107.0 | 110.5 |
| huge pages | 72.0 | 73.4 |
| second thread | 83.8 | 89.4 |
| both | 52.4 | 54.5 |
| both, four threads | 50.1 | 51.7 |
| one plain connection, into new memory (huge pages) | 61.0 | 63.0 |
| one plain connection, data thrown away (what `curl -o /dev/null` does) | 40.8 | 42.0 |

The last line remains out of reach for anything that returns the data. Where
the network is slower than the copying was (about 2 GB/s), the time should
not change, only the CPU use; that was not measured.

## Programs that read Parquet (2026-12-19)

`bench/stacks.py` runs whole programs against a table on S3: fsfast as the
filesystem on one side, the program's own S3 client ("native":
`pyarrow.fs.S3FileSystem` for pandas and pyarrow, DuckDB's `httpfs`) on the
other. Medians in seconds of 20 runs (10 rounds of 2) on a GitHub runner
(4 cores of an AMD EPYC 9V45, 15.6 GiB, Linux 7.0, Python 3.13, pandas
3.1.2, pyarrow 26.0.1, DuckDB 2.0.1). The server is the RustFS emulator
behind 20 ms of round-trip delay at 1 Gbit/s (`bench/netem` profile
`rtt20-1g`). This is not a run against AWS: it shows what the requests and
their order cost, not what a real network does.

The build was `fewer-details` (details of a file remembered for one second)
plus the forecast of jumping reads that was measured and then dropped; the
forecast changed no row by more than noise (pandas, 2 of 20 columns: 0.753 s
with it, 0.752 s without, 20 runs each on another runner).

| program | fsfast | native | fsfast ÷ native |
|---|---|---|---|
| DuckDB, aggregate | 0.296 | 0.279 | 1.06 (slower) |
| pyarrow dataset, filtered | 0.149 | 0.149 | 1.00 |
| pandas, all 20 columns | 2.007 | 1.904 | 1.05 (slower) |
| pandas, 2 of 20 columns, 10 row groups | 0.681 | 0.300 | 2.27 (slower) |
| pandas, 3 of 8 columns, 10 of 24 uneven row groups | 0.695 | 0.211 | 3.29 (slower) |

**fsfast is slower than the native client in the two pandas rows that read
part of a file, by more than a factor of two.** The cause is in pyarrow, not
in the requests: `PyReadableFile::ReadAt` holds a mutex per file around
`seek` and `read`, so a Python file object gets its reads one after another,
whatever `pre_buffer` and the I/O threads say. Recordings of the reads show
pandas asking for one piece at a time (21 reads of about 25 ms for the two
columns), while DuckDB, which does not go through that class, has up to 19
in flight. Every fsspec filesystem pays this; a file object cannot work
around it because it never sees the waiting requests.

To size it, a prototype replaced the Python file by a C++
`RandomAccessFile` that calls fsfast's positional read without the mutex
(branch `measure-learned-reads`, `bench/unlocked/`; not part of fsfast, and
it skips the check that the file has not changed). Same runner type, same
profile, 20 runs:

| program | fsfast, prototype | native | paired ratio |
|---|---|---|---|
| pandas, 2 of 20 columns | 0.256 | 0.295 | 0.87 (0.84 to 1.19 per round) |
| pandas, 3 of 8 columns, uneven row groups | 0.158 | 0.211 | 0.76 (every round won) |
| pandas, all 20 columns | 1.845 | 1.933 | 0.97 (within noise) |
| pyarrow dataset, filtered | 0.149 | 0.148 | 1.00 |

So the gap is the mutex, and without it fsfast is level with or ahead of
pyarrow's own client on this profile. The report for pyarrow with a
reproducer that needs no network is
[issue 42](https://github.com/danplischke/fsfast/issues/42); what would
close the gap is in [PLAN.md](PLAN.md).

Two approaches that were measured and dropped:

* **Forecasting the next read from the jumps seen so far.** pyarrow's
  threads ask in an order that differs from run to run: a replay of six
  recorded runs gave 0, 0, 4, 0, 16 and 1 useful forecasts of 20.
* **Remembering which pieces a file's readers asked for and using that for
  similar files.** Twelve monthly files of the New York taxi data (50 to
  64 MB, 3 or 4 row groups): the best rule guessed 47 % of the bytes read
  and 77 % of what it fetched was wasted, against a gate of 80 % and 20 %
  (`bench/results/similar-files/`).

## Our own SSH client and deflate codec (2026-12-22)

`fsfast-sftp` runs on `fsfast-ssh` instead of russh since this date, and
`fsfast-deflate` exists next to flate2 (nothing in the wheel uses it yet
except SSH compression). These numbers are **not** from `bench/run.py` and
not from the 4-core VM of the rest of this page: they come from scratch
harnesses on an Apple M1 Max (10 cores), macOS, rustc 1.100, release build
with thin LTO and one codegen unit, while other builds were running (load
average 3 to 30, stated per table). Loopback only: they measure CPU and
request overhead, not a network.

### Trace recording to `.gz`: fsfast-deflate against flate2

What `fsfast.tuning.record("t.jsonl.gz")` does: JSON lines, a sync flush
every 64 lines, level 6. 22.9 MiB of generated lines, release build, best
of 5, Apple M1 Max, load average 28 (other work on the machine).

| encoder | MiB/s | output bytes |
|---|---|---|
| flate2 1.1.11 (miniz_oxide), what the wheel used | 44.4 | 4,819,759 |
| fsfast-deflate | 95.1 | 4,809,706 |

flate2's default backend is the alternative here because it is what the
wheel shipped; libdeflate has no streaming encoder with sync flush, and
zlib-ng was not measured.

### SFTP end to end: fsfast on fsfast-ssh against fsfast on russh

Rootless OpenSSH 10.6 `sshd` with `internal-sftp` on loopback, key
authentication, 15 interleaved rounds per side, load average 3 to 6.
Milliseconds, minimum / median; lower is better. `tests/bench.rs` itself
was not run (it logs in with a password, which a rootless sshd cannot
check); a scratch harness did the same operations with a key.

| operation | on russh | on fsfast-ssh |
|---|---|---|
| connect + `info` | 44.0 / 47.0 | 30.5 / 34.6 |
| write stream, 256 MiB | 229 / 239 | 208 / 226 |
| `put_file`, 256 MiB | 195 / 219 | 188 / 211 |
| sequential read, 256 MiB | 199 / 207 | 199 / 203 |
| `cat_file`, 256 MiB | 176 / 185 | 176 / 185 |
| `get_file`, 256 MiB | 169 / 187 | 168 / 184 |
| `ls` of 1,000 entries | 429 / 455 | 417 / 455 |
| `cat` of 1,000 files of 16 KiB | 30.2 / 35.1 | 30.8 / 33.1 |
| write 1,000 files of 16 KiB | 159 / 175 | 139 / 168 |
| `rm` of 1,000 files | 60.5 / 61.7 | 60.5 / 62.1 |
| `info` of 1,000 files, 32 in flight | 9.0 / 9.5 | **9.5 / 10.7** |

**Slower in one row:** a burst of 1,000 `info` calls after an idle gap is
5 to 13 % slower (5 % at the minimum, 13 % at the median of the row
above; 11 % at the median in an earlier run). Back to back the same burst is faster
(5.7 against 6.1 ms mean); 32 calls after idle are equal and 200 are 4 %
slower. A CPU profile of the client shows no hot spot; merging small
writes and yielding before the write were tried, measured without effect
and removed. The cause is not found (`docs/PLAN.md`, status note of
2026-12-22).

Other clients, same server, 256 MiB get / put in ms: OpenSSH `sftp`
1,366 / 1,250, paramiko 1,269 / 1,168, asyncssh 869 / 923. asyncssh is the fastest of the three on this input;
against it fsfast (184 / 211 ms median) is 4.7 times faster on get and 4.4
times on put. Against OpenSSH `sftp`, the competitor `docs/PLAN.md` names,
it is 7.4 and 5.9 times. Loopback, so this compares CPU and request
overhead.

### SSH packet layer

One direction, in memory, no socket; 0 allocations per packet after the
handshake. Throughput in MiB/s: `aes128-gcm@openssh.com` about 6,000,
`chacha20-poly1305@openssh.com` about 930, `aes128-ctr` with
`hmac-sha2-256` about 1,800. Against russh's ciphers on the same input:
equal on the two AEAD ciphers, 10 to 34 % faster on CTR with HMAC-SHA-256.

### Key exchange, signatures and key files

Minimum of 21 runs, microseconds; lower is better.

| operation | fsfast-ssh | russh's path | OpenSSL 4.1.1 |
|---|---|---|---|
| DH key pair, group 14 / 16 / 18 | 164 / 535 / 1,900 | 3,477 / 26,474 / 229,989 | 436 / 1,622 / 6,392 |
| DH shared secret, group 14 / 16 / 18 | 558 / 1,831 / 6,427 | | 436 / 1,622 / 6,392 |
| ECDH, curve25519 / P-256 / P-384 / P-521 | 29 / 47 / 177 / 270 | 51 / 250 / 841 / 591 | |
| `mlkem768x25519-sha256` | 52 | 144 | |
| sign, Ed25519 / P-256 / RSA-2048 | 7.9 / 19 / 519 | 31 / 105 / 2,060 | |
| six session keys (`KeyDeriver`) | 0.74 | 0.83 | |
| `bcrypt_pbkdf`, 16 rounds | 127,148 | 129,582 | |
| load an OpenSSH RSA-2048 key | 146 | 3.6 (`ssh-key`) | |

**Slower in two rows.** The Diffie-Hellman shared secret is 1.28 times
slower than OpenSSL's constant-time exponentiation at 2,048 bits, falling
to equal at 8,192 bits (OpenSSL's inner loop is assembly). Loading an
unencrypted RSA or ECDSA key is 20 to 100 times slower than `ssh-key`,
because aws-lc-rs validates the key at load and `ssh-key` does not; load
plus first signature is 665 against 2,064 microseconds for RSA-2048.
Neither is on the path of the default key exchange
(`mlkem768x25519-sha256`, then `curve25519-sha256`).

### Deflate, inflate, zlib and gzip

16 MiB inputs, 9 interleaved runs, best run in MiB/s (medians within about
3 %), load average about 30; `r` is compressed size ÷ input size. The
zlib-rs column is from a separate run. miniz_oxide 0.9.1 is flate2's
default backend and what the wheel used; libdeflate is the strongest real
competitor.

| row | fsfast-deflate | miniz_oxide | zlib-rs | libdeflate |
|---|---|---|---|---|
| text, level 1 | 260 r .303 | 204 r .354 | 314 r .376 | 252 r .280 |
| text, level 6 | 75 r .2504 | 45.5 r .2494 | 88 r .2507 | 124 r .2511 |
| text, level 9 | 31 r .2490 | 24 r .2485 | 49 r .2484 | 52 r .2475 |
| log, level 1 / 6 / 9 | 461 / 155 / 75 | 392 / 74 / 45 | 477 / 140 / 89 | 432 / 208 / 73 |
| mixed, level 1 / 6 / 9 | 356 / 100 / 67 | 291 / 33 / 17 | 222 / 94 / 28 | 226 / 152 / 86 |
| random, level 1 / 6 | 1,161 / 61 | 280 / 50 | 110 / 62 | 143 / 104 |
| text inflate | 530–840 | 300–400 | 680–880 | 940–1,540 |
| log inflate | 1,000–1,220 | 700–855 | 1,270–1,390 | 2,280–2,900 |
| SSH compress, 100 B / 1 KiB / 32 KiB | 36 / 57 / 76 | 22 / 37 / 46 | 25 / 54 / 83 | |
| SSH decompress, 100 B / 1 KiB / 32 KiB | 320 / 345 / 676 | 36 / 146 / 345 | 410 / 338 / 704 | |
| zlib decode of random bytes | **6,600** | 9,700 | 9,400 | |
| gzip decode of random bytes | **2,560** | 10,200 | 6,900 | |

**Update, later the same day: the two checksum rows are closed.** One
`unsafe` module (`src/simd.rs`, plan decision D14) computes CRC-32 by
carry-less folding and Adler-32 with NEON, and the one-call zlib and gzip
decoders reserve their output up front (the larger part of the gap: the
output was copied again on every doubling). Same machine and inputs, 9
interleaved runs, load average 16 to 30, fastest / median MiB/s:

| row | before | after | flate2 |
|---|---|---|---|
| CRC-32, 16 MiB at once | 3,645 / 3,496 | 52,373 / 50,328 | 52,423 / 50,190 (crc32fast) |
| CRC-32, 4 KiB pieces | 3,694 / 3,505 | 50,800 / 45,262 | 51,310 / 43,617 |
| Adler-32, 16 MiB at once | 24,035 / 23,833 | 33,859 / 33,412 | not exported |
| gzip decode of random bytes | 2,616 / 2,564 | 23,724 / 19,897 | 9,900 / 7,633 |
| zlib decode of random bytes | 6,770 / 6,286 | 18,462 / 17,994 | 9,588 / 9,461 |
| gzip decode of text | 625 / 608 | 707 / 673 | 331 / 326 |
| zlib decode of text | 723 / 700 | 736 / 719 | 347 / 342 |

CRC-32 is equal to crc32fast, not ahead. The x86-64 kernels (PCLMULQDQ,
SSSE3, AVX2) pass their tests under Rosetta 2 only: no x86 processor ran
them and no x86 speed was measured. zlib-rs and libdeflate were not
measured again. The paragraph below describes the state before this.

Faster than miniz_oxide on every deflate, inflate and SSH row, with a
ratio at most 1 % worse at the same level. **Slower than miniz_oxide** on
the two container rows where the checksum is nearly all the work: flate2
computes Adler-32 and CRC-32 with NEON and PMULL intrinsics, and calling
those needs `unsafe`, which this crate forbids. **Slower than zlib-rs** by
0 to 15 % at inflate, 10 to 15 % at text levels 1 and 6 and 36 % at level
9, and **slower than libdeflate** by about 1.8 times at inflate and 1.6
times at levels 6 and 9. What would close each gap is in `docs/PLAN.md`
(status note of 2026-12-22).

## GCS cold start and stream upload (2026-12-25)

Why the HTTP client's C1 and C4 cells on `gcs-h1` / `gcs-h2` (GitHub
runner) trail gcsfs and OpenDAL. Measured here on a shared 4-core VM
(release build without LTO, wall clock noisy), fake-gcs-server behind the
`front` nginx (OpenSSL 3.5), with a local forwarder that delays every byte
by 40 ms each way (dialling is free), median of 6 runs, default `reqwest`
client. A new filesystem object, then `cat`:

| 1 KiB objects | HTTP | fsfast | fsfast, front offering only X25519 | gcsfs |
|---|---|---|---|---|
| 1 read | 2 | 248 ms (3.1 RTT) | 166 ms (2.1) | 169 ms (2.1) |
| 64 reads | 1.1 | 283 ms (3.5) | 196 ms (2.5) | 258-264 ms (3.2) |
| 64 reads | 2 | 358 ms (4.5) | 266 ms (3.3) | (HTTP/1.1 only) |

* **Requests are not the cause**: one media GET per object, nothing else.
* **One round trip per new connection is a TLS HelloRetryRequest.** The
  client offers an X25519 key share only; a server that prefers
  X25519MLKEM768 (OpenSSL 3.5 by default) asks for a second ClientHello.
  The cure is in `fsfast-http-transport` (rustls `prefer-post-quantum`), not
  in this backend. Whether Google's front end does the same was not checked.
* **HTTP/2 with `reqwest` takes one more**: 64 reads of 1 KiB are 65,536
  bytes of DATA on one connection whose window starts at 65,535
  (`http2_adaptive_window`). With 64 reads of 16 KiB it is 9.4 RTT; the
  native client needs 3.2.

**Stream upload (C4, 256 MiB `put_file`)** is not like for like against this
emulator: fsfast and gcsfs send a session start and six 50 MiB chunks, each
waiting for the previous one's answer, while OpenDAL sends the object in
one request (the method column says so). fake-gcs-server also takes longer
over every further chunk of a session, apparently redoing work on all it
holds. Directly on loopback, without a client library, 3 runs:

| 256 MiB | total | waiting for answers, sum |
|---|---|---|
| one request | 0.8-1.2 s | 0.2-0.3 s |
| resumable, 50 MiB chunks | 4.1-4.3 s | 3.9-4.2 s (0.1 s for the first chunk, 2 s for the last) |
| resumable, 16 MiB chunks | 6.1-6.5 s | 5.9-6.4 s |
| resumable, 8 MiB chunks | 9.6-10.4 s | 9.5-10.3 s |

fsfast's `put_file` took 3.5-4.2 s on the same loopback. The difference of
about 3 s between the first two rows is close to what separates it from
OpenDAL in the runner's 20 ms, 1 Gbit/s cell (about 6 s against 3 s), an
inference across two machines. So the C4 cell says little about real
GCS, and it must not be used to choose a chunk size. There, the chunks cost
at least the five extra round trips (0.4 s at 80 ms); what a chunk's commit
costs on the real service was not measured.

## Method

`bench/run.py` (see [bench/README.md](../bench/README.md)) runs each
workload through every implementation, against the same service and with
the same parameters:

| impl | what runs |
|---|---|
| `fsfast` | `fsfast.<Name>FileSystem`, from Python |
| `reference` | fsspec `LocalFileSystem`, `MemoryFileSystem`, `HTTPFileSystem` (aiohttp), `SMBFileSystem` (smbprotocol), `SFTPFileSystem` (paramiko); s3fs; gcsfs; adlfs |
| `sshfs` | sshfs (asyncssh), a second SFTP reference |
| `fsf` | `fsf bench --json` (crates/fsfast-cli), Rust only |
| `native` | coreutils `cat`/`cp`/`ls`/`find`/`rm` (local), `smbclient`, OpenSSH `sftp`, `curl` |

Workloads, `default` profile (`bench/benchcfg.py`):

| id | name | timed call (Python) | size |
|---|---|---|---|
| W1 | seq-read | `cat_file(path)` | one 256 MiB object |
| W1 | seq-read-open | `with open(path, "rb")`: `read(8 MiB)` until EOF | same object |
| W2 | seq-write | `with open(path, "wb")`: `write(8 MiB)` × 32 (http: `put_file` from a local file) | 256 MiB |
| W3 | small-read | `cat([...])` | 1000 × 4 KiB |
| W4 | small-write | `pipe({path: data, ...})` | 1000 × 4 KiB |
| W5 | metadata-info | `info()` on 1000 files, one call after another | a 1000-file directory, removed before the next one is created |
| W5 | metadata-ls | `ls(dir, detail=True)` | 10,000 entries |
| W5 | metadata-find | `find(dir)` | 10,000 entries |
| W6 | random-read | `cat_ranges([path]*500, starts, ends)` | 500 × 64 KiB at seeded random offsets of the 256 MiB object |
| W7 | copy | `copy(srcs, dsts)` | 64 × 4 MiB, within the filesystem |
| W8 | delete | `rm([...])` | 5000 files |

How the runs are done:

* **Iterations.** Every workload runs one untimed warm-up iteration and
  three timed ones. The tables show the **median (best)** iteration. MB/s
  are decimal (10^6 bytes/s). ops/s count files or calls, and entries/s count
  listing entries.
* **Untimed work.** Setup (writing the test data), verification and cleanup
  are not timed. Before every iteration the listing caches are cleared
  (`invalidate_cache()`) and the garbage collector runs.
* **Verification.** Byte and entry counts are checked after every
  iteration, so a broken implementation fails instead of reporting a fast
  number. This caught sshfs returning whole objects for ranged reads.
* **Isolation.** Each (target, implementation) pair runs in a fresh
  interpreter (`bench/pyworker.py`) under its own unique root (bucket,
  container or directory), which is removed afterwards. A sweep with
  `fsf rm -r` removes whatever a crashed worker left behind.
* **CPU.** The document also records client CPU seconds per iteration (user
  + system, all threads of the worker process) and fsfast's per-call
  counters (`stats()`). In the 2026-11-25 documents those counters count
  calls into the Rust layer, not wire requests; since 2026-11-26 they are
  wire requests for network backends (finding 5), like `fsf`'s.
* **The fsf CLI** cannot vary file sizes within one invocation, so
  `run.py` calls `fsf bench` once per group with the same parameters: W1/W2/W6;
  W3/W4; W5 info with 1000 files and `-c 1` (sequential, like the Python
  loop); W5 ls/find of a 10,000-entry directory; W7; W8. Its multi-operation
  workloads use 32 operations in flight (`-c 32`). The Python
  implementations use their own defaults (fsspec's batch size for the
  async references, fsfast's backend concurrency hints). fsf's W1 is a
  parallel ranged read whose chunks are discarded. It never builds one
  contiguous buffer, so it is an upper bound for `cat_file`. fsf's W6 calls
  `read_at` per range on one handle, with no coalescing.
* **Native tools** run once per iteration as a subprocess. Their times include
  process start, connection and authentication. The measured connect-only
  time is recorded in each result's `note` (about 30 ms for smbclient and
  about 315 ms for sftp through sshpass), which matters at 256 MiB.
* **Exceptions to the default sizes.** Paramiko (fsspec's sftp) writes at
  about 1 MB/s because it does not pipeline. For it, W1/W2/W6 use a 32 MiB
  object and W7 uses 64 × 1 MiB, which is recorded as `params_override` in
  the document. Its MB/s figures are still comparable.
* **Missing cells.** `fsf bench` needs a writable directory target, so it
  does not run on http. fsspec's http has no `cp_file`/`rm_file`, so W7 and
  W8 are n/a there. sshfs's `_cat_file` ignores `start`/`end`, so its W6
  is not run: the harness found that it returns the whole object for every
  range, and gathering 500 whole objects ran the machine out of memory.

## Environment

Measured on 2026-11-25 between 22:12 and 23:34 UTC. The documents are `bench/results/bench-20261125T2*-default-*.json`; their `meta` holds everything below.

* **Machine.** A shared KVM VM: Intel Xeon @ 2.10 GHz, 4 vCPUs, 15.7 GB RAM, Linux 6.18.44, Ubuntu 24.04 userland, Python 3.13.18.
* **Load.** The 1-minute load average was 0.5–9.4 across the runs (per run: `loadavg_before`/`loadavg_after`). The S3 and SMB runs started right after a burst at 9.4; every other run was below 5.5.
* **Builds.** fsfast at commit 10cff48 plus the uncommitted working tree of that evening (the Wave 3 bridge and compliance work in progress), as noted in `meta.git.dirty`. Release builds: `cargo build --release -p fsfast-cli` (thin LTO) and `maturin develop --release` (abi3 wheel).
* **Reference packages.** fsspec 2026.9.0, s3fs 2026.9.0 (aiobotocore 3.10.0, botocore 1.43.117), gcsfs 2026.8.2, adlfs 2026.8.0 (azure-storage-blob 12.31.1), smbprotocol 1.17.0, paramiko 5.1.0, sshfs 2026.11.0 (asyncssh 2.24.1), aiohttp 3.14.5.
* **Services**, all on 127.0.0.1, started by `scripts/test-services.sh`:

  | service | version | storage |
  |---|---|---|
  | S3 | RustFS 1.0.6 (`rustfs/rustfs` image) | docker volume |
  | GCS | fake-gcs-server 1.56.1 | `-data /data` |
  | Azure | Azurite 3.38.0 (blob) | — |
  | SMB | Samba 4.19.5, SMB 3.1.1; share `data` with signing required (AES-GMAC), share `enc` with encryption required (AES-128-GCM) | ext4 |
  | SFTP | OpenSSH 9.6p1 `internal-sftp` | ext4 (`/tmp`) |
  | HTTP | nginx 1.24.0, started by `run.py`: 2 workers, sendfile, autoindex listings, WebDAV PUT | ext4 (`/tmp`) |
* **Local target.** `/dev/shm` (tmpfs). The VM's ext4 disk creates new files at only 2–3k/s, and that rate swung by 20× between runs.
* **Native tools.** smbclient 4.19.5, OpenSSH 9.6p1 `sftp` (through `sshpass`), curl 8.5.0, GNU coreutils.

## Locks and log events (2026-12-25)

`fsfast_core::sync` against `parking_lot` 0.12.5 and `fsfast_core::log`
against `tracing` 0.1.44 with `tracing-subscriber` 0.3.23 (what we use until
the callers are migrated). Linux x86-64 VM, Xeon at 2.1 GHz, 4 cores,
release build, load average 3 to 12 from other builds. One process, 15
alternating runs of each side; the table gives the least and the
greatest median of four such processes. The machine was busy: single runs vary by a factor of 2, under
contention by up to 10.
`cargo test -p fsfast-core --release --test log_sync_throughput -- --ignored --nocapture`

| Operation | Ours | Replaced |
|---|---|---|
| `Mutex`, free, lock and unlock | 20.2 to 31.5 ns | 20.8 to 32.0 ns |
| `ForkMutex`, free, against `Mutex` | 18.8 to 26.7 ns | 19.6 to 26.4 ns |
| `RwLock`, free, read | 19.9 to 29.6 ns | 21.2 to 30.5 ns |
| `RwLock`, free, write | 18.8 to 29.7 ns | 19.9 to 29.4 ns |
| `Mutex`, 2 threads, nothing else done | 25 to 48 M/s | 30 to 56 M/s |
| `Mutex`, 2 threads, short work in and between | 3.9 to 8.8 M/s | 4.9 to 8.9 M/s |
| `Mutex`, 4 threads, nothing else done | 13 to 33 M/s | 19 to 43 M/s |
| `Mutex`, 4 threads, short work in and between | 4.5 to 7.8 M/s | 3.9 to 9.9 M/s |
| `RwLock`, 2 threads, one writes | 5.3 to 8.0 M/s | 6.0 to 11.0 M/s |
| `RwLock`, 4 threads, one writes | 4.8 to 10.4 M/s | 4.8 to 9.7 M/s |
| event below the wanted level | 0.33 to 0.45 ns, once 1.9 | 0.34 to 0.37 ns |
| event whose target is filtered out | 0.70 to 0.93 ns | 0.68 to 1.03 ns |
| event rendered and thrown away | 428 to 598 ns | 1,141 to 1,296 ns |

`parking_lot` was ahead in most, not all, medians under contention
(at most 2.3 times, in one of four processes with four threads that do
nothing but lock; behind in another). It spins longer before it sleeps. No
caller does that: our locks are held for a few instructions once per request.

## Text codecs (2026-12-23)

`fsfast-text` against the crates it replaced (`base64` 0.23.1, `hex` 0.4.3,
`percent-encoding` 2.3.2, `httpdate` 1.0.3). For base64 there are two
columns: the crate's `general_purpose::STANDARD` engine, which we used and
which is scalar, and its SIMD engine (`engine::Simd`, NEON here), the
strongest competitor. Apple M1 Max, release build, load average 28 to 30
from other builds; one process, 15 alternating runs of each, median time per
call. The machine was busy: the numbers are noisy (in an earlier run of the
same build the scalar 16 B encode took 80 ns instead of 42). x86-64 was not
measured.

| Operation | Ours | Replaced (scalar) | `base64` SIMD |
|---|---|---|---|
| base64 encode, 16 B (Content-MD5) | 56.5 ns | 41.8 ns | 42.4 ns |
| base64 decode, 16 B | 60.1 ns | 37.4 ns | 38.5 ns |
| base64 encode, 32 B (HMAC-SHA256) | 49.9 ns | 44.1 ns | 41.4 ns |
| base64 decode, 32 B | 62.2 ns | 41.1 ns | 40.6 ns |
| base64 encode, 1 MiB | 187 us (5.6 GB/s) | 420 us | 197 us |
| base64 decode, 1 MiB | 325 us (3.2 GB/s) | 385 us | 170 us (6.2 GB/s) |

| Operation | Ours | Replaced crate |
|---|---|---|
| hex encode, 32 B | 28.4 ns | 108 ns |
| hex decode, 32 B | 29.5 ns | 197 ns |
| percent-encode a key without escapes, 61 B | 59.8 ns | 65.8 ns |
| percent-encode a key with `=` twice, 61 B | 160 ns | 160 ns |
| percent-encode a UTF-8 key | 202 ns | 320 ns |
| percent-decode the same three, with `+` | 91 to 165 ns | 237 to 251 ns |
| format a date | 46.5 ns | 53.7 ns |
| parse an IMF-fixdate | 22.8 ns | 39.4 ns |

Slower, in base64 only:

- A digest (16 or 32 B), by 6 to 23 ns against either engine of the crate
  (below its input minimum the SIMD engine runs scalar code). It happens
  once or twice per request (Content-MD5, the Azure signature,
  `x-goog-hash`) and once per blob of an Azure listing. The crate looks
  characters up in a table; ours are computed, because account and private
  keys pass through the same code.
- Decoding 1 MiB, 1.9 times the time of the SIMD engine. We decode nothing
  that large: digests, keys, tokens and `known_hosts` fields (`docs/PLAN.md`,
  status note on the text codecs). Encoding 1 MiB is level with it.

Reproduce: `cargo test -p fsfast-text --release --test throughput --
--ignored --nocapture`.

## CRC-32C (2026-12-25)

`fsfast_text::crc32c` against the crate it replaced (`crc32c` 0.6.9) and the
strongest competitor (`crc-fast` 1.10.0, which folds with AVX-512 here).
"Table" is the path for a CPU without CRC-32C instructions. Intel Xeon at
2.1 GHz (Sapphire Rapids, 4 virtual cores), Linux, rustc 1.100.0, release
build with thin LTO, load average 7 from other builds. One process, 151
rounds in changing order, three runs; median of the three medians, per call.

| Size | Ours | `crc32c` | `crc-fast` | Ours, table | `crc32c`, table |
|---|---|---|---|---|---|
| 64 B | 5.7 ns | 8.5 ns | 6.1 ns | 19.8 ns | 25.0 ns |
| 1 KiB | 47.9 ns | 55.9 ns | 18.8 ns | 493 ns | 625 ns |
| 64 KiB | 2.93 us | 2.95 us | 0.72 us | 32.2 us | 40.3 us |
| 1 MiB | 49.7 us (21 GB/s) | 57.1 us | 18.4 us | 567 us | 699 us |
| 16 MiB | 1.33 ms | 1.46 ms | 1.50 ms | 10.5 ms | 12.4 ms |

The spread between the quartiles is 5 to 15% up to 1 MiB and 40 to 60% at
16 MiB, where neighbours share the memory: ours and `crc32c` are level from
64 KiB on, whatever the medians say. Slower than `crc-fast` from 1 KiB to
1 MiB (`docs/PLAN.md`, status note of 2026-12-25). `combine` takes 1.0 to
1.2 us for 8 MiB, the old crate 66 to 94 us. aarch64 was not measured.

Reproduce ours against `crc32c`: `cargo test -p fsfast-text --release --test
throughput -- --ignored --nocapture crc32c`. `crc-fast` and the table paths
were measured in a throwaway program that is not in the tree.

## JSON (2026-12-25)

`fsfast_text::json` against `serde_json` 1.0.157, which it is to replace,
and the strongest competitors, `sonic-rs` 0.5.12 and `simd-json` 0.19.0
(which writes into its input, so the copy it needs is included). The input is
a made-up `objects.list` page of 1,000 objects with 18 members each, indented
as the service sends it, 1,168,085 bytes. Intel Xeon at 2.1 GHz (4 virtual
cores), Linux, rustc 1.100.0, release build with full LTO and without
`target-cpu`, load average 6 from other builds. One process, 15 alternating
rounds, three runs; median of the three medians. "Allocations" counts
reallocations too.

| | Ours | `serde_json` | `sonic-rs` | `simd-json` |
|---|---|---|---|---|
| Parse the page into a tree | 1.36 ms | 3.79 ms | 0.98 ms | 1.58 ms |
| allocations | 3,013 | 43,017 | 15 | 4,011 |
| bytes allocated | 1.24 MB | 3.55 MB | 11.6 MB | 7.4 MB |
| Parse it and make an owned map of each item | 4.13 ms | 5.14 ms | | |
| allocations | 45,014 | 49,018 | | |
| Write the tree | 0.55 ms | 1.14 ms | 0.54 ms | 0.86 ms |
| Read one trace line (`serde`: derived) | 0.93 us | 0.71 us | | |
| Write one trace line (`serde`: derived) | 0.37 us | 0.23 us | | |

The medians of one contender differ by up to 40% between the runs, the order
only between ours and `sonic-rs` when writing. A token response of 75 bytes
takes 154 ns to parse (`serde_json` 240 ns) and 72 ns to write (level). Arrays
of 400 numbers are slower than with `serde_json`: integers 12.5 us against
9.6 to read and 5.8 against 4.2 to write, floats 22 against 14 and 42 against
10. What would close the gaps: `docs/PLAN.md`, status note of 2026-12-25.
aarch64 was not measured, nor a listing from the real service.

Reproduce ours against `serde_json`: `cargo test -p fsfast-text --release
--test throughput -- --ignored --nocapture json`. The table comes from a
throwaway program that is not in the tree.

## Link and ARN matchers (2026-12-25)

The matchers for fsspec's link patterns and s3fs's ARN patterns against the
`regex` crate (1.13.2) they replaced, with the same patterns. Intel Xeon
2.10 GHz (4-core VM), Linux, release build, load average about 6 from other
builds; one process, 15 alternating runs of each, median (fastest to
slowest). An S3 run is 20,000 calls; the time is per call of `split_path`.

| Input | Ours | `regex` |
|---|---|---|
| nginx-like listing, 10,000 links, 910 KB | 0.94 ms (0.82 to 1.04) | 8.7 ms (7.9 to 9.8) |
| HTML table listing, 10,000 links, 2.2 MB | 2.1 ms (1.9 to 2.3) | 7.9 ms (7.4 to 8.4) |
| 10,000 absolute links, 840 KB | 2.1 ms (2.0 to 2.4) | 18.2 ms (17.4 to 18.8) |
| `bucket/key` | 88 ns (85 to 90) | 96 ns (90 to 102) |
| `s3://bucket/key` | 89 ns (84 to 93) | 96 ns (91 to 102) |
| access point ARN | 145 ns (133 to 154) | 1,423 ns (1,329 to 1,466) |
| access point ARN, 0.9 KB key | 529 ns (500 to 608) | 20.5 us (19.9 to 21.3) |
| Outposts ARN | 158 ns (152 to 183) | 1,898 ns (1,833 to 1,950) |
| Object Lambda ARN | 140 ns (132 to 149) | 2,191 ns (2,051 to 2,248) |
| ARN that no pattern matches | 118 ns (116 to 126) | 164 ns (161 to 169) |

Ordinary paths never reached the patterns, before or now; the difference
there is within what two versions of the surrounding code show.

Reproduce: `cargo test --release -p fsfast-http --test link_patterns --
--ignored --nocapture`, and `-p fsfast-s3 --test arn_patterns`.

## Stream combinators (2026-12-25)

`fsfast_core::stream` against the `futures` crate 0.3.34, which it replaces
and which is also the strongest competitor in the lockfile (tokio's
`JoinSet` spawns a task per future; `futures-buffered` is not a dependency
and was not measured). Intel Xeon 2.1 GHz, 4 cores, shared with other builds
(load average 9 to 17), release build. One process, 31 alternating runs of
each, three times; the cells are the ranges of the three medians of
*ours / futures*, time per future. The machine was busy: the middle half of
one side's runs often spans a factor of 1.5, so only differences above some
10 % mean something.

| Futures in flight | Size | Ready at once | Woken one by one, 1 and 3 waits | All woken at once, 3 waits |
|---|---|---|---|---|
| `buffered`, 16 | 16 B | 0.80-0.86 | 0.72-0.90 | 0.53-0.93 |
| `buffered`, 16 | 4 KiB | 0.46-0.88 | 0.82-0.93 | 0.67-0.85 |
| `buffered`, 64 | 16 B | 0.77-0.82 | 0.82-0.93 | 0.66-0.76 |
| `buffered`, 64 | 4 KiB | 0.95-1.00 | 0.86-1.12 | 0.80-0.96 |
| `buffered`, 1,000 | 16 B | 0.81-0.83 | 0.85-0.92 | 0.71-0.78 |
| `buffered`, 1,000 | 4 KiB | 0.98-1.18 | 0.93-1.06 | 0.87-0.91 |
| `buffer_unordered`, 16 | 16 B | 0.62-0.69 | 0.42-0.84 | 0.58-0.78 |
| `buffer_unordered`, 16 | 4 KiB | 0.46-0.90 | 0.73-0.90 | 0.76-0.79 |
| `buffer_unordered`, 64 | 16 B | 0.68-0.70 | 0.83-0.88 | 0.63-0.75 |
| `buffer_unordered`, 64 | 4 KiB | 0.92-0.98 | 0.84-1.13 | 0.73-0.81 |
| `buffer_unordered`, 1,000 | 16 B | 0.66-0.69 | 0.78-0.87 | 0.64-0.69 |
| `buffer_unordered`, 1,000 | 4 KiB | 1.00-1.05 | 0.83-1.03 | 0.90-0.93 |

In absolute numbers a small future costs 58 to 100 ns when it is ready (the
crate: 85 to 129) and 184 to 458 ns when it waits once (235 to 511).

Slower:

- `join_all` of 16 small futures: 1.26 to 1.33 (57 ns instead of 44 per
  future in the quietest run, 0.2 us per call). Without `unsafe` an array of
  futures cannot be pinned as a whole, so it takes five allocations instead of
  two. fsfast calls it to close connections and to await responses.
- 1,000 futures of 4 KiB in flight: up to 1.18 in one cell, and `join_all`
  of 1,000 of them 1.04 to 1.11. Above 512 B a future and its waker are two
  allocations instead of one; a place that is used again allocates nothing.
  The spread of these cells is larger than the difference.

Allocations are in `docs/resource-ledger.tsv`, `core.buffered.*`.

Reproduce: `cargo test -p fsfast-core --release --test stream_bench --
--ignored --nocapture`.

## Python bridge (2026-12-25)

Steps 1.8, 1.9 and 4.1 of `docs/phases/dependencies-plan.md`. Intel Xeon
2.10 GHz (4 shared cores, load average 4 to 13 from other builds), release
builds, x86-64. The machine was busy, so the numbers are noisy.

Reading the runtime slot, in one process, 11 alternating runs of 2 million
reads, median (2nd to 10th value):

| Threads | `arc-swap` (before) | Ours | `RwLock<Arc>` |
|---|---|---|---|
| 1 | 32.4 ns (31.6 to 36.8) | 2.5 ns (2.4 to 2.5) | 24.9 ns |
| 2 | 123 ns (63 to 237) | 4.5 ns (2.6 to 5.3) | 228 ns |
| 4 | 207 ns (128 to 482) | 10.4 ns (7.2 to 14.6) | 203 ns |

Whole calls from Python, old and new wheel in alternating processes, 15 runs
each; "old again" is a second set of runs of the old wheel, i.e. the noise:

| Call | New / old | Old again / old |
|---|---|---|
| `info`, memory, sync | 0.94 | 0.93 |
| `info`, local, sync | 0.98 | 0.95 |
| `cat_file`, 100 B, local, sync | 1.07 (0.90 and 1.00 in two other sessions) | 1.01 |
| `_cat_file`, 100 B, local, async | 1.05 | 1.04 |
| the same, `gather` of 100 | 0.99 | 1.02 |
| async through `call_soon_threadsafe` | 0.90 | 0.94 |
| the same, `gather` of 100 | 1.03 | 0.89 |

Finding a delimiter in safe code against the `memchr` crate (**not adopted**).
In one process, 15 alternating runs, median:

| Delimiter and distance | Safe code | `memchr` |
|---|---|---|
| 1 B after 20 B | 4.0 ns | 4.0 ns |
| 1 B after 100 B | 8.4 ns | 6.3 ns |
| 1 B after 1000 B | 21 ns | 12 ns |
| 1 B after 1 MiB, in cache | 17 us | 11 us |
| 1 B not in 1 MiB, just copied | 65 to 69 us | 39 to 41 us |
| 2 B after 20 B | 9 ns | 41 ns |
| 2 B after 1 MiB | 39 us | 35 us |
| 31 B after 100 B | 21 ns | 79 ns |

`readline` through the wheel, new / old: 0.99 to 1.10 for lines of 20 B to
1000 B and 0.92 for 8 KiB (the old wheel against itself: 0.95 to 1.05), but
1.12 and 1.13 for lines of 1 MiB in a local file in two sessions (1.01 in a
third, very busy one) and 1.29 in the memory filesystem.

## Results per backend

Each cell shows **median (best)** of 3 timed iterations. The ratio
columns divide medians. `n/a`: the implementation does not offer the
operation. An empty cell means the workload has no equivalent for that
implementation.

### S3 (RustFS)

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 533 (566) | 288 (305) | 897 (930) |  | 1.85x | 0.59x |
| W1 seq-read-open | MB/s | 892 (900) | 420 (423) |  |  | 2.12x |  |
| W2 seq-write | MB/s | 350 (375) | 125 (128) | 343 (366) |  | 2.81x | 1.02x |
| W3 small-read | ops/s | 5,327 (5,355) | 444 (452) | 8,832 (8,953) |  | 12.01x | 0.60x |
| W4 small-write | ops/s | 1,610 (1,613) | 600 (608) | 1,884 (2,019) |  | 2.68x | 0.85x |
| W5 metadata-info | ops/s | 1,613 (1,772) | 394 (397) | 2,045 (2,303) |  | 4.09x | 0.79x |
| W5 metadata-ls | entries/s | 24,275 (25,856) | 8,650 (9,205) | 21,746 (24,305) |  | 2.81x | 1.12x |
| W5 metadata-find | entries/s | 22,675 (23,289) | 8,853 (9,218) | 24,587 (24,903) |  | 2.56x | 0.92x |
| W6 random-read | MB/s | 140 (143) | 48.0 (48.3) | 113 (116) |  | 2.91x | 1.23x |
| W7 copy | MB/s | 370 (397) | 359 (363) | 430 (434) |  | 1.03x | 0.86x |
| W8 delete | ops/s | 824 (836) | 942 (1,018) | 803 (909) |  | 0.87x | 1.03x |

### SMB, signed share `data`

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 866 (907) | 181 (182) | 1,713 (2,079) | 887 (920) | 4.78x | 0.51x |
| W1 seq-read-open | MB/s | 1,909 (2,050) | 271 (290) |  |  | 7.04x |  |
| W2 seq-write | MB/s | 1,499 (2,619) | 250 (342) | 1,395 (2,492) | 706 (848) | 6.00x | 1.07x |
| W3 small-read | ops/s | 17,372 (18,956) | 371 (376) | 25,678 (27,171) |  | 46.85x | 0.68x |
| W4 small-write | ops/s | 4,971 (5,425) | 298 (305) | 1,781 (2,006) |  | 16.69x | 2.79x |
| W5 metadata-info | ops/s | 6,979 (7,041) | 337 (338) | 4,137 (4,263) |  | 20.68x | 1.69x |
| W5 metadata-ls | entries/s | 82,498 (87,384) | 361 (368) | 85,269 (91,551) | 59,199 (60,290) | 228.70x | 0.97x |
| W5 metadata-find | entries/s | 70,874 (82,198) | 342 (343) | 82,711 (91,318) |  | 207.42x | 0.86x |
| W6 random-read | MB/s | 818 (893) | 24.3 (24.6) | 1,297 (1,303) |  | 33.63x | 0.63x |
| W7 copy | MB/s | 6,170 (6,179) | 605 (646) | 4,766 (5,134) |  | 10.20x | 1.29x |
| W8 delete | ops/s | 8,365 (8,776) | 189 (195) | 10,349 (11,926) |  | 44.33x | 0.81x |

### SMB, encrypted share `enc`

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 821 (889) | 176 (181) | 1,321 (1,384) | 714 (756) | 4.66x | 0.62x |
| W1 seq-read-open | MB/s | 1,465 (1,480) | 286 (314) |  |  | 5.12x |  |
| W2 seq-write | MB/s | 1,326 (1,440) | 197 (218) | 1,494 (1,499) | 449 (494) | 6.73x | 0.89x |
| W3 small-read | ops/s | 19,195 (21,966) | 347 (347) | 21,972 (22,502) |  | 55.26x | 0.87x |
| W4 small-write | ops/s | 1,595 (1,600) | 297 (307) | 1,869 (1,912) |  | 5.38x | 0.85x |
| W5 metadata-info | ops/s | 6,173 (6,699) | 375 (396) | 5,404 (5,796) |  | 16.47x | 1.14x |
| W5 metadata-ls | entries/s | 77,649 (82,153) | 359 (367) | 91,540 (92,559) | 54,109 (59,561) | 216.34x | 0.85x |
| W5 metadata-find | entries/s | 72,883 (72,928) | 361 (394) | 89,821 (89,938) |  | 201.83x | 0.81x |
| W6 random-read | MB/s | 738 (846) | 24.2 (24.2) | 1,198 (1,257) |  | 30.55x | 0.62x |
| W7 copy | MB/s | 4,215 (4,652) | 622 (652) | 4,331 (5,106) |  | 6.77x | 0.97x |
| W8 delete | ops/s | 7,442 (7,503) | 202 (217) | 12,054 (12,629) |  | 36.92x | 0.62x |

### SFTP (OpenSSH)

| workload | unit | fsfast | reference | sshfs | fsf | native | fsfast / ref | fsfast / sshfs | fsfast / fsf |
|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 673 (675) | 4.24 (4.27) | 212 (216) | 750 (761) | 291 (307) | 158.68x | 3.18x | 0.90x |
| W1 seq-read-open | MB/s | 839 (873) | 4.54 (4.60) | 170 (174) |  |  | 184.70x | 4.94x |  |
| W2 seq-write | MB/s | 834 (983) | 1.12 (1.12) | 190 (199) | 872 (918) | 238 (241) | 747.25x | 4.40x | 0.96x |
| W3 small-read | ops/s | 30,374 (32,138) | 578 (586) | 1,452 (1,491) | 33,448 (42,034) |  | 52.60x | 20.92x | 0.91x |
| W4 small-write | ops/s | 2,195 (2,294) | 740 (754) | 421 (439) | 2,403 (2,446) |  | 2.97x | 5.21x | 0.91x |
| W5 metadata-info | ops/s | 6,975 (7,694) | 4,376 (4,824) | 1,963 (2,132) | 6,926 (6,984) |  | 1.59x | 3.55x | 1.01x |
| W5 metadata-ls | entries/s | 180,068 (191,319) | 76,015 (80,485) | 44,443 (49,043) | 157,600 (183,874) | 16,437 (17,265) | 2.37x | 4.05x | 1.14x |
| W5 metadata-find | entries/s | 144,867 (190,500) | 61,316 (65,140) | 46,018 (52,645) | 153,810 (193,628) |  | 2.36x | 3.15x | 0.94x |
| W6 random-read | MB/s | 401 (442) | 4.69 (4.73) | n/a | 1,058 (1,091) |  | 85.36x |  | 0.38x |
| W7 copy | MB/s | 4,160 (4,235) | 0.88 (0.88) | error | 5,856 (6,401) |  | 4752.34x |  | 0.71x |
| W8 delete | ops/s | 40,147 (46,045) | 2,194 (2,214) | 1,594 (1,817) | 79,903 (90,540) |  | 18.30x | 25.18x | 0.50x |

Note: reference: run with {'size': 33554432, 'copy_size': 1048576} (too slow for the profile's sizes).

### HTTP (nginx)

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 943 (1,004) | 551 (553) |  | 2,339 (2,562) | 1.71x |  |
| W1 seq-read-open | MB/s | 2,473 (2,511) | 701 (741) |  |  | 3.53x |  |
| W2 seq-write | MB/s | 2,181 (2,333) | 1,944 (2,088) |  | 790 (1,018) | 1.12x |  |
| W3 small-read | ops/s | 26,405 (28,543) | 7,750 (8,321) |  |  | 3.41x |  |
| W4 small-write | ops/s | 2,050 (2,145) | 2,142 (2,165) |  |  | 0.96x |  |
| W5 metadata-info | ops/s | 6,428 (6,711) | 2,317 (2,386) |  |  | 2.77x |  |
| W5 metadata-ls | entries/s | 226,933 (228,184) | 256,719 (264,996) |  |  | 0.88x |  |
| W5 metadata-find | entries/s | 193,212 (218,714) | 197,991 (201,657) |  |  | 0.98x |  |
| W6 random-read | MB/s | 210 (213) | 292 (297) |  |  | 0.72x |  |
| W7 copy |  | n/a | n/a |  |  |  |  |
| W8 delete |  | n/a | n/a |  |  |  |  |

### GCS (fake-gcs-server)

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 608 (671) | 519 (606) | 1,311 (1,489) |  | 1.17x | 0.46x |
| W1 seq-read-open | MB/s | 1,713 (1,724) | 823 (901) |  |  | 2.08x |  |
| W2 seq-write | MB/s | 28.2 (28.2) | 21.2 (21.5) | 31.7 (31.7) |  | 1.33x | 0.89x |
| W3 small-read | ops/s | 7,081 (7,453) | 2,037 (2,317) | 7,193 (8,005) |  | 3.48x | 0.98x |
| W4 small-write | ops/s | 340 (380) | 245 (258) | 270 (290) |  | 1.39x | 1.26x |
| W5 metadata-info | ops/s | 545 (548) | 321 (333) | 573 (594) |  | 1.70x | 0.95x |
| W5 metadata-ls | entries/s | 4,246 (4,529) | 4,512 (4,656) | 3,254 (3,437) |  | 0.94x | 1.30x |
| W5 metadata-find | entries/s | 3,950 (4,404) | 4,622 (4,797) | 4,220 (4,305) |  | 0.85x | 0.94x |
| W6 random-read | MB/s | 179 (183) | 123 (131) | 414 (432) |  | 1.46x | 0.43x |
| W7 copy | MB/s | 151 (154) | 152 (159) | 174 (174) |  | 1.00x | 0.87x |
| W8 delete | ops/s | 167 (167) | 909 (953) | 1,915 (2,012) |  | 0.18x | 0.09x |

### Azure Blob (Azurite)

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 421 (435) | 247 (254) | 895 (934) |  | 1.70x | 0.47x |
| W1 seq-read-open | MB/s | 513 (525) | 287 (328) |  |  | 1.79x |  |
| W2 seq-write | MB/s | 54.9 (55.8) | 45.9 (46.1) | 59.0 (59.3) |  | 1.19x | 0.93x |
| W3 small-read | ops/s | 1,057 (1,074) | 253 (268) | 1,243 (1,384) |  | 4.17x | 0.85x |
| W4 small-write | ops/s | 807 (886) | 463 (463) | 658 (705) |  | 1.74x | 1.23x |
| W5 metadata-info | ops/s | 755 (801) | 315 (326) | 869 (963) |  | 2.40x | 0.87x |
| W5 metadata-ls | entries/s | 10,017 (12,428) | 2,907 (3,114) | 10,733 (12,463) |  | 3.45x | 0.93x |
| W5 metadata-find | entries/s | 11,101 (11,224) | 3,122 (3,240) | 12,328 (12,460) |  | 3.56x | 0.90x |
| W6 random-read | MB/s | 73.0 (77.7) | 33.5 (35.1) | 58.3 (60.8) |  | 2.18x | 1.25x |
| W7 copy | MB/s | 2,722 (2,724) | 1,549 (1,766) | 4,359 (4,842) |  | 1.76x | 0.62x |
| W8 delete | ops/s | 442 (460) | 184 (186) | 671 (752) |  | 2.40x | 0.66x |

### local (tmpfs)

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 2,174 (2,284) | 1,633 (1,709) | 8,665 (9,334) | 5,355 (5,492) | 1.33x | 0.25x |
| W1 seq-read-open | MB/s | 5,187 (5,761) | 5,739 (6,560) |  |  | 0.90x |  |
| W2 seq-write | MB/s | 2,918 (3,229) | 3,582 (3,617) | 2,361 (2,591) | 2,098 (2,381) | 0.81x | 1.24x |
| W3 small-read | ops/s | 49,810 (69,167) | 61,000 (69,503) | 84,053 (84,449) | 71,709 (73,590) | 0.82x | 0.59x |
| W4 small-write | ops/s | 61,453 (65,191) | 54,174 (55,050) | 93,729 (106,856) |  | 1.13x | 0.66x |
| W5 metadata-info | ops/s | 224,574 (225,191) | 244,020 (247,559) | 25,575 (28,209) |  | 0.92x | 8.78x |
| W5 metadata-ls | entries/s | 182,401 (183,764) | 205,612 (208,393) | 219,698 (279,360) | 242,444 (246,732) | 0.89x | 0.83x |
| W5 metadata-find | entries/s | 320,688 (346,851) | 183,784 (186,464) | 272,163 (349,381) | 1,058,194 (1,112,397) | 1.74x | 1.18x |
| W6 random-read | MB/s | 1,428 (1,853) | 1,537 (1,540) | 3,013 (5,220) |  | 0.93x | 0.47x |
| W7 copy | MB/s | 7,173 (7,273) | 2,448 (2,572) | 7,764 (7,808) | 2,518 (2,571) | 2.93x | 0.92x |
| W8 delete | ops/s | 166,555 (166,664) | 113,508 (122,000) | 363,070 (371,795) | 29,057 (36,016) | 1.47x | 0.46x |

### memory

| workload | unit | fsfast | reference | fsf | native | fsfast / ref | fsfast / fsf |
|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 4,331 (4,352) | 1,473 (1,484) | 20,922,483 (21,090,152) |  | 2.94x | 0.00x |
| W1 seq-read-open | MB/s | 6,492 (6,578) | 9,301 (9,497) |  |  | 0.70x |  |
| W2 seq-write | MB/s | 1,975 (2,011) | 1,875 (1,907) | 2,015 (2,093) |  | 1.05x | 0.98x |
| W3 small-read | ops/s | 426,620 (464,802) | 361,510 (368,545) | 2,773,240 (2,899,921) |  | 1.18x | 0.15x |
| W4 small-write | ops/s | 294,485 (402,039) | 135,137 (136,479) | 549,396 (570,403) |  | 2.18x | 0.54x |
| W5 metadata-info | ops/s | 494,426 (498,003) | 15,704 (15,776) | 795,117 (822,477) |  | 31.48x | 0.62x |
| W5 metadata-ls | entries/s | 1,143,883 (1,186,238) | 1,469,461 (1,487,780) | 1,246,772 (1,263,596) |  | 0.78x | 0.92x |
| W5 metadata-find | entries/s | 1,649,491 (1,683,949) | 1,346,392 (1,352,317) | 1,547,988 (1,571,657) |  | 1.23x | 1.07x |
| W6 random-read | MB/s | 4,939 (5,196) | 2,277 (2,370) | 303,444 (305,957) |  | 2.17x | 0.02x |
| W7 copy | MB/s | 925,898 (938,736) | 1,249,560 (1,418,575) | 5,555,370 (5,769,455) |  | 0.74x | 0.17x |
| W8 delete | ops/s | 167,525 (211,325) | 2,731 (2,857) | 6,423,400 (6,654,821) |  | 61.33x | 0.03x |


## Findings and follow-ups

Investigated with the request counters of `fsf --json`, fsfast's `stats()`,
direct timing probes (`cat_file` against `open().read()` on the same
object) and the source code. py-spy was installed, but no Python-level
hotspot was needed: every gap below is explained by what the code does.

**1. `cat_file` of a large object costs one extra copy (fsfast-py).**

*Status:* Fixed on 2026-11-26 for the sync `cat_file` (see [after the fixes](#after-the-fixes-2026-11-26)).

* **Symptom.** W1 `cat_file` runs at 0.4–0.6× of `open().read()` on the
  same object (median MB/s, cat_file / open().read()):

  | backend | cat_file | open().read() |
  |---|---|---|
  | SMB | 866 | 1,909 |
  | S3 | 533 | 892 |
  | GCS | 608 | 1,713 |
  | HTTP | 943 | 2,473 |

  It is also 0.25–0.9× of fsf's W1.
* **Cause.** The backends' `cat_file` already uses parallel ranged reads into
  one buffer: S3/GCS `fetch_window`, SMB `read_pipelined`, both in one
  freshly allocated buffer. fsfast-py's `cat_file` then copies that buffer
  into a new Python `bytes` (`bytes_to_py`). That is a second 256 MiB
  allocation with its page faults, plus one memcpy. `RustReader.read`
  avoids both: above `DIRECT_READ_MIN` it reads straight into the `bytes`
  object (`read_direct`).
* **Probe** (SMB, same object, 4 runs each): `cat_file` took 300–363 ms.
  `open().read()` of the whole object took 195–221 ms. `cat_file` of the
  first 200 MiB took 234–249 ms.
* **Suggested fix.** In fsfast-py's `cat_file`, read large objects the way
  `read_direct` does. Make a first bounded read (which also reveals the
  size, as `fetch_window` does), then read the rest straight into a
  pre-sized `bytes`. Alternatively, add a `cat_file_into` to the core
  `FileSystem` trait.
* **Not changed here.** The bindings are another engineer's area and were
  being modified during this task.

**2. Range coalescing reads 5× the requested bytes on random 64 KiB
reads (S3, GCS, Azure, HTTP).**

*Status:* addressed on 2026-11-26 with an amplification guard on top of the backend gaps (HTTP W6 0.72× → 2.50×; Azure W6 25% slower on loopback).

* **Settings.** These backends merge ranges whose gap is at most 1 MiB, into
  requests of up to 32 MiB (HTTP inherits `IoHints::default()`).
* **Effect on W6.** For the 500 random 64 KiB ranges of the 256 MiB object,
  that rule makes 61 requests that fetch 163 MiB in order to return
  31 MiB. SMB and local, with a 64 KiB gap, make 392 requests for 31.4 MiB.
  The numbers were computed with the same rule on the benchmark's seeded
  offsets.
* **Loopback results.** On loopback this is cheap for S3, GCS and Azure: W6
  is still 1.8–2.9× faster than the reference. On HTTP it makes fsfast
  slower than fsspec's http (0.72×), which sends 500 small GETs to a fast
  nginx.
* **Trade-off.** On a real network the trade-off reverses for latency
  (PLAN.md §4.5 chose 1 MiB for S3 on purpose: a round trip costs 10–30 ms).
  However, it multiplies egress bytes and caps parallelism at the number
  of merged groups.
* **Suggestion.** Make the gap adaptive, for example no larger than the mean
  requested range (Arrow uses 8 KiB holes), or expose it as an option.
  Measure with `tc netem` before changing the defaults. No change was made
  here, because it is a design decision.

**3. `rm()` and `copy()` of many files do one `info()` per path first
(python/fsfast).**

*Status:* Fixed on 2026-11-26 (rm, copy and get).

* **Where.** `FsfastFileSystem.rm` (used by SMB and SFTP) and
  `ObjectStoreFileSystem._rm_expanded` (used by GCS and Azure; S3 overrides
  it and does not) call `_kinds(paths)`. `_kinds` is one `info_many`, that
  is one metadata request per path, made to decide which paths are
  directories. Only then do they batch-delete. `copy()` does the same for
  its sources.
* **References.** s3fs, gcsfs and adlfs delete lists of paths without
  per-path lookups.
* **Measured.**
  * GCS W8: fsfast 167 files/s against gcsfs 909. In the first
    run, where the bucket also held the W5 tree of 10,000 objects,
    fsfast reached 62 files/s against gcsfs's 1,059: fake-gcs-server
    answers `info` more slowly as a bucket grows.
  * Azure W8: 442 against fsf's 671.
  * SMB W8: 8,365 against fsf's 10,349.
  * SFTP W8: 40,147 against fsf's 79,903.
  * A direct probe on GCS (500 files, small bucket): `fs.rm(list)` deleted
    703 files/s with 500 `info` calls, `fs.rust.rm_files(list)` 2,034
    files/s, and gcsfs 872 files/s.
* **Suggested fix.** Delete everything as files first, and look up only the
  paths that fail (`NotFoundError`/`IsADirectoryError`). Azure needs care:
  a directory-marker blob deleted as a file would skip the "directory not
  empty" check that `rmdir` makes.
* **Not changed here.** This code (rm semantics, `_rm_skips_nonempty_dirs`)
  was being edited by the compliance work in the same files.

**4. Batch concurrency defaults to the per-transfer hint.**

*Status:* Fixed on 2026-11-26: fsspec's batch sizes for the async-reference classes.

* **Behaviour.** With `batch_size=None`, fsfast's many-file calls (`cat`,
  `pipe`, `copy`, `info_many`, `rm_files` on backends without a batch API)
  run `io_hints().max_concurrency` operations at a time (fsfast-py
  `ops::concurrency`). That is 16 for S3, GCS, Azure and HTTP, and 8 for
  local. fsspec's async implementations gather 128 at a time
  (`gather_batch_size`).
* **Loopback.** No difference: on Azure, `batch_size=128` was not faster
  than the default for `copy` of 64 × 4 MiB or `cat` of 1000 × 4 KiB,
  because Azurite is the bottleneck.
* **Expected on a real network.** At 20 ms RTT the 16-way limit caps W3/W4
  at about 800 files/s, against about 6,400 for the references. This
  needs a netem run to confirm.

**5. fsfast's `stats()` counts calls, not wire requests.**

*Status:* Fixed on 2026-11-26: `stats()` reports wire requests for network backends.

* **Behaviour.** The Python `stats()` counters come from the bindings' own
  `Stats`. A 256 MiB `cat_file` (32 ranged GETs) counts as 1 request, and
  an `rm` of 5000 keys (5 DeleteObjects) counts as 1 `delete`.
* **Impact.** The docstring says "request counters". The engine's wire
  counters, which `fsf --json` reports, are not reachable from Python.
* **Benchmark consequence.** The documents call them `stats_last_iter` and
  use fsf's counters for request counts.

**6. The local and memory references are hard to beat per call.**

* **Local.** fsspec's `LocalFileSystem` calls `os.stat` and `open`
  directly. fsfast is 0.8–0.93× of it on:
  * `info` (W5), `cat` of small files (W3), `ls` and `cat_ranges` (W6),
    where it pays its bridge (about 2–5 µs per call; see the bridge
    report of wave 3);
  * `open().read()` and `open().write()` (W1-open, W2), where it reads
    into a zero-filled `bytes` and writes through the Rust buffer.
* **Memory.** fsspec's memory store is a dict. `open().read()` and
  `copy` share the stored `bytes` without copying, and `ls` is a dict
  scan, so the reference wins W1-open (0.70×), W7 (0.74×) and ls (0.78×).
* **Where fsfast wins.** fsfast wins W4 (1.1–2.2×) and `find` (1.2–1.7×) on
  both targets, and also `cat_file` (W1), W7 and W8 on local.
* **fsf's own W5 info on local** (about 25,000/s) is the CLI's tokio
  `spawn_blocking` hop per call; the Python bindings run such steps inline.

**7. Reference implementation defects found by the harness.**

* **sshfs.** `_cat_file` ignores `start`/`end`. `cat_ranges` returned the
  whole object for each range, and gathering 500 of them was killed by the
  kernel at 13.8 GB RSS, so W6 is not run for sshfs. sshfs's `copy` runs
  `cp` through one SSH exec channel per file, and 64 concurrent copies
  exceed OpenSSH's default `MaxSessions` of 10 (`ChannelOpenError`).
* **paramiko (fsspec sftp).** It writes at about 1 MB/s because it does
  not pipeline, and has no `cp_file`; the harness copies through the
  client.
* **fsspec smb.** Its `copy()` takes one pair only. With lists it fails
  inside `_as_unc_path`, so the harness calls `copy(src, dst)` per file;
  that copy is server-side.

**Fixes made in this task.** These are all in the harness: none of the
findings above needed, or was safe to make, a backend-crate change during
this task.

* Each workload's data is removed once the workload is done. W5 `info` runs
  on its own 1000-file directory, so Python and fsf see buckets of the same
  size. Without this, emulator costs that grow with the bucket size made
  fsfast look up to 4× slower than fsf.
* The local target runs on tmpfs. New-file creation on the VM's ext4 disk
  ran at 2–3k files/s and swung by 20× between runs.
* W6 is not run for sshfs (see item 7).
* The paramiko size override.

## Disk caches

fsfast's `simplecache`, `filecache` and `blockcache`
([CACHING.md](CACHING.md)) against fsspec's, measured 2026-12-26.

**Machine and method.** 4 cores (Xeon, 2.1 GHz), 15 GB, Linux 6.18. The cost
of a flush differs a lot between disks, and this one is fast. CPython 3.13.18,
release build of the extension. fsspec 2026.9.0 (PyPI), fsspec `master` as
fetched that day, diskcache 5.6.4, s3fs 2026.9.0, pyarrow 27.0.0. The sides alternate; figures are medians of 5 to 9 runs, ranges in
brackets. Targets are in-process filesystems or local files, so these are the
caches' own costs. The one service test is against RustFS on loopback.
**Nothing here is a claim about a network or a cloud service.** No
`bench/netem` profile was run.

```sh
python bench/cache_baseline.py --impl both --runs 5 --files 100 5000
python bench/cache_bench.py warm large small partial files batch durable \
    --master-python /path/to/venv-with-fsspec-master/bin/python
python bench/cache_bench.py parquet     # needs the S3 test service
```

### Warm hit, open and read 4 KiB (microseconds per read, wall time; 7 runs)

| | 1 thread | 8 threads | 8 processes |
|---|---|---|---|
| plain `open()` | 4.3 (4.2-6.0) | 79 (64-156) | 2.2 (2.0-3.3) |
| diskcache (`get`) | 5.8 (5.0-8.0) | 234 (161-244) | 3.6 (3.4-4.6) |
| `simplecache` fsfast | 45.6 (42.8-67.4) | 413 (352-471) | 22.3 (18.2-25.0) |
| `simplecache` fsspec | 34.8 (32.9-53.3) | 377 (340-389) | 15.6 (13.6-16.5) |
| `simplecache` master | 32.9 (32.3-35.1) | 368 (353-382) | 17.2 (14.4-20.5) |
| `filecache` fsfast | 48.1 (43.9-77.9) | 435 (410-461) | 20.6 (19.3-24.9) |
| `filecache` fsspec | 45.7 (42.8-51.4) | 424 (417-436) | 17.1 (14.4-22.2) |
| `filecache` master | 28.4 (26.6-36.2) | 304 (298-319) | 11.4 (10.6-17.6) |
| `blockcache` fsfast | 55.8 (51.8-79.9) | 509 (484-574) | 19.2 (17.6-30.7) |
| `blockcache` fsspec | 28.7 (26.7-40.6) | 303 (297-347) | 10.9 (10.3-17.2) |
| `blockcache` master | 28.8 (26.6-39.0) | 308 (302-344) | 11.0 (9.9-15.8) |

**fsfast is slower on warm hits**: than fsspec everywhere (about equal for
`filecache`), up to 2x for a complete `blockcache` entry, and about 8x slower
than diskcache, which returns bytes from a key-value store and gives no file or
path. fsspec looks an entry up in an index in memory; we read its record from
disk on each open, so that other processes' changes are seen.

### 256 MiB file, seconds (9 runs)

| | miss `simplecache` | miss `filecache` | hit |
|---|---|---|---|
| fsfast | 0.351 (0.33-0.39) | 0.352 (0.32-0.70) | 0.111 / 0.115 |
| fsfast, `durable=False` | 0.210 (0.20-0.23) | 0.213 (0.21-0.23) | 0.116 / 0.119 |
| fsspec | 0.207 (0.20-0.22) | 0.205 (0.19-0.24) | 0.111 / 0.112 |
| master | 0.202 (0.19-0.23) | 0.205 (0.20-0.26) | 0.113 / 0.114 |
| diskcache | 0.243 (0.23-0.29) | | 0.111 |
| plain copy and read | 0.206 (0.19-0.24) | | 0.108 |

`durable` costs about 0.14 s per 256 MiB here. Hits are equal.

### 1,000 new 1 KiB files, one at a time, ms per file (5 runs)

| | 10 ms per request | no latency |
|---|---|---|
| `simplecache` fsfast | 24.6 (24.3-24.7) | 1.26 (1.21-1.42) |
| `simplecache` fsfast, `durable=False` | 22.9 (22.6-22.9) | 0.21 (0.20-0.22) |
| `simplecache` fsspec | 22.6 (22.4-22.7) | 0.065 (0.063-0.067) |
| `simplecache` master | 22.6 (22.6-22.9) | 0.097 (0.093-0.10) |
| diskcache (one request, no metadata) | 11.3 (11.3-11.5) | 0.096 (0.092-0.10) |
| `filecache` fsfast | 24.6 (23.9-24.7) | 1.41 (1.21-1.69) |
| `filecache` fsspec | 39.3 (39.1-39.8) | 4.46 (4.07-4.64) |
| `filecache` master | 39.5 (39.2-40.5) | 4.22 (3.99-4.52) |
| `blockcache` fsfast | 24.8 (24.1-25.3) | 1.45 (1.37-1.51) |
| `blockcache` fsspec | 47.4 (44.7-49.4) | 12.3 (10.8-13.0) |
| `blockcache` master | 46.2 (45.5-48.2) | 11.7 (10.8-13.4) |

The `durable=False` figures are from a second session (the same command with
`durable`), in which the default ones were 24.6 and 1.2 to 1.6.

### 5,000 new 1 KiB files, no latency, ms per file (5 runs)

| | one at a time | one `cat` of all |
|---|---|---|
| `simplecache` fsfast | 1.45 (1.19-1.72) | 0.84 (0.82-0.86) |
| `simplecache` fsspec | 0.076 (0.073-0.089) | 0.042 (0.041-0.053) |
| `simplecache` master | 0.105 (0.10-0.14) | 0.066 (0.066-0.069) |
| diskcache | 0.129 (0.124-0.130) | |
| `filecache` fsfast | 1.17 (0.89-1.58) | 1.12 (0.92-1.20) |
| `filecache` fsspec | 21.5 (20.6-23.9) | 0.051 (0.049-0.059) |
| `filecache` master | 22.3 (20.8-24.2) | 0.075 (0.071-0.079) |
| `blockcache` fsfast | 1.17 (1.05-1.37) | 1.53 (1.25-1.93) |
| `blockcache` fsspec | 58.4 (53.2-58.6) | 53.2 (51.8-56.2) |
| `blockcache` master | 58.2 (55.1-66.5) | 55.5 (54.2-61.2) |

fsfast's cost per file does not grow with the number of files. **It is 15x to
22x slower than fsspec where fsspec writes its index rarely or never**
(`simplecache`, and a batch `cat` through `filecache`), mostly the flush per
file: `durable=False` takes `simplecache` and `filecache` batches to 0.18, still
3x to 4x fsspec's.

### `blockcache` open of a partial entry, 100,000 entries, 32 MiB blocks (5 runs)

| | new instance and open | next open |
|---|---|---|
| fsfast | 1.02 ms (0.76-1.17) | 0.21 ms |
| fsspec | 3,674 ms (3,607-4,737) | 4,296 ms |
| master | 3,793 ms (3,650-4,924) | 3,509 ms |

### Parquet through `blockcache`, RustFS on loopback, seconds (5 runs)

256 MB, 8 columns, 8 row groups, 2 columns read by pyarrow, 32 MiB blocks.
"over" names the filesystem under the cache.

| | cold, 1 row group | warm, 1 row group | then all 8 groups | warm, all 8 |
|---|---|---|---|---|
| fsfast over fsfast S3 | 0.104 | 0.005 | 0.488 | 0.035 |
| fsfast over s3fs | 0.144 | 0.007 | 0.666 | 0.036 |
| fsfast over s3fs, `durable=False` | 0.122 | 0.006 | 0.555 | 0.035 |
| fsspec over s3fs | 0.111 | 0.010 | 0.511 | 0.036 |
| master over s3fs | 0.118 | 0.010 | 0.503 | 0.036 |
| no cache, fsfast S3 | 0.039 | 0.030 | 0.207 | 0.203 |
| no cache, s3fs | 0.108 | 0.100 | 0.624 | 0.513 |

Over the same filesystem **fsfast's cache is slower to fill**: 30% with the
default, about 10% with `durable=False`. On loopback a cold read through any of
these caches costs more than reading without one, since it fetches whole
32 MiB blocks.

### The plan's exit figures

| figure ([plan](phases/cache-plan.md), section 10) | result |
|---|---|
| `filecache` cold at 5,000 files at most 1.5x of 100, and a fifth of fsspec's | met: 1.28 against 1.62 ms, fsspec 22.6 (`cache_baseline.py`) |
| warm hit at most 1.5x fsspec, 1 and 8 threads | met for `simplecache` (1.30, 1.14) and `filecache` (0.98, 1.01); **not met for a complete `blockcache` entry** (2.04, 1.62) |
| `cat` of 100 new paths, 10 ms: at most 0.3 of fsspec | met: 0.12 |
| 1,000 new files, 10 ms, default options: at most 1.1x | met: 1.09 `simplecache`, 0.62 `filecache`, 0.52 `blockcache`. `simplecache` has little margin, and a disk with a slower flush can miss it |
| partial open, 100,000 entries: under 2 ms | met: 1.0 ms |
| 256 MiB miss, `durable=False`: at most 1.1x | met: 1.01 and 1.04 |

### Competitors that were not run

- **OpenDAL** (Python package 0.48.0) has no cache layer.
- **mountpoint-s3**, **rclone mount** and **JuiceFS** are mounted file systems
  (FUSE), not a cache for a Python filesystem object; none was installed or run.
  From their documentation: mountpoint-s3 has a disk cache that it rechecks by
  `ETag` after a metadata lifetime, one directory per process; rclone's full
  VFS cache uses sparse files, and two instances must not share it; JuiceFS
  keeps files in its own block format.
- **DuckDB**'s built-in external file cache is in memory and serves DuckDB's
  own reads; a community extension (`cache_httpfs`) caches on disk. Not run.

So these results support no "fastest" claim.

## Reference sets

`fsfast.ReferenceFileSystem`, measured 2026-12-26 with
`bench/reference_bench.py`.

**Machine and method.** 4 cores, 15 GB, Linux, CPython 3.13.18, fsspec
2026.9.0, s3fs 2026.9.0, obstore 0.12.1, release build of the extension;
load average up to 4 during the local runs. The sides alternate; figures are
medians (min to max). Except where a delay is named, S3 is RustFS on loopback,
so these are client and request costs, not a network's. No run against a real
service was made.

**`cat` of keys 16 KiB apart, one local file, `max_gap=0`** (per key, 5 runs).

| Keys | fsfast | fsspec | fsspec's class over fsfast |
|---|---|---|---|
| 1,000 | 10.4 us (9.9 to 15.3) | 80.1 us | 73.6 us |
| 8,000 | 13.5 us (12.1 to 18.3) | 772 us | 941 us |

**`cat_ranges` of 10,000 adjacent 1 KiB references into one S3 object**
(requests counted by a forwarding proxy; 5 runs without it).

| Side | Requests | Time |
|---|---|---|
| fsfast | 2 (`HEAD`, `GET`) | 75 ms (64 to 90) |
| obstore `get_ranges` | 1 | 20 ms (17 to 24) |
| fsspec's class over fsfast | 10,000 | 3.8 s |
| fsspec (s3fs) | 10,000 | 15.0 s |

obstore is nearly four times as fast: our call resolves each reference in
Python and asks for the object's size first (`docs/PLAN.md`, 6.7).

**Local references, against the class before these changes** (10,000 chunks of
4 KiB and 2,000 of 39 KB, one file, 9 runs).

| Call | 4 KiB: now / before / fsspec | 39 KB: now / before / fsspec |
|---|---|---|
| `_cat_file`, 10 at a time | 456 / 424 / 4,018 ms | 104 / 101 / 859 ms |
| `cat_file`, one by one | 98 / 91 / 4,552 ms | 69 / 67 / 1,090 ms |
| `cat` | 77 / 75 / 84 ms | 95 / 94 / 112 ms |
| `cat_ranges` | 65 / 522 / 6,213 ms | 58 / 136 / 1,378 ms |

Reads of single small keys take up to 8% longer than before (the length and
range checks); the ranges of the two builds overlap.

**A whole array through zarr** (`bench/reference_bench.py zarr`, 2026-12-27;
zarr 3.5.0, VirtualiZarr 2.9.0 over obstore, icechunk with virtual chunks;
medians of 5 runs, of 9 for local 4k at 10; milliseconds; zarr's
`async.concurrency` in the first column). Chunks before compression: 4 KiB
uncompressed (4,000 local, 500 on S3), 64 KiB with zlib (1,000 and 500), 1 MiB
with zlib (100). The S3 runs are RustFS over a link in a network namespace
that a program delays to 20 ms RTT at 1 Gbit/s; it is an emulation, not
`bench/netem`. "Memory" is zarr over its `MemoryStore`: what zarr itself
costs. Bold: the fastest, memory aside.

| Where, chunk, concurrency | fsfast | fsspec's class over fsfast | fsspec | VirtualiZarr | icechunk | memory | fsfast / fsspec's class over fsfast |
|---|---|---|---|---|---|---|---|
| local, 4k, 10 | 1,186 | 1,171 | 2,476 | **860** | 1,093 | 902 | 1.01 |
| local, 4k, 128 | 792 | 863 | 2,110 | **683** | 875 | 689 | 0.92 |
| local, 64k, 10 | **448** | 466 | 826 | 746 | 751 | 410 | 0.96 |
| local, 64k, 128 | **358** | 369 | 611 | 508 | 519 | 292 | 0.97 |
| local, 1m, 10 | **125** | 130 | 154 | 158 | 154 | 114 | 0.97 |
| local, 1m, 128 | **125** | 129 | 156 | 184 | 175 | 112 | 0.97 |
| S3, 20 ms, 4k, 10 | 1,194 | 1,189 | 1,245 | **1,170** | 1,288 | 113 | 1.00 |
| S3, 20 ms, 4k, 128 | 201 | 218 | 1,259 | **180** | 774 | 78 | 0.92 |
| S3, 20 ms, 64k, 10 | 1,602 | 1,582 | 1,638 | 1,637 | **1,480** | 193 | 1.01 |
| S3, 20 ms, 64k, 128 | **332** | 344 | 1,555 | 382 | 939 | 170 | 0.96 |
| S3, 20 ms, 1m, 10 | 479 | 471 | **434** | 482 | 527 | 121 | 1.02 |
| S3, 20 ms, 1m, 128 | 494 | 458 | **430** | 611 | 748 | 122 | 1.08 |

Our class is within 10% of fsspec's over the same targets everywhere, the exit
criterion of its plan. The first run of local 4k at 10 gave 1.09 with 5 runs.

**Where another is ahead by more than 5%:** VirtualiZarr on 4 KiB chunks (1.38
times as fast on local files at 10, 1.16 at 128, 1.12 on S3 at 128); icechunk
on local 4 KiB chunks at 10 (1.08) and on S3 with 64 KiB at 10 (1.08); fsspec
with s3fs on S3 with 1 MiB chunks (1.10 and 1.15, with overlapping spreads at
128). `docs/PLAN.md` 6.7 says what would close it.

**Parquet sets** (`bench/reference_bench.py parquet --runs 7`, 2026-12-27; 20
variables of 150,000 references, 100,000 per partition, written with
fastparquet; pyarrow 27.0.0, fastparquet 2026.11.0, pandas 3.1.2; local disk).
The sets are opened with `fs=`, imports done before. "Async" is the first
`_cat_file`, which loads the partition in a thread. fsfast reads with pyarrow
if it is installed; fsspec's class needs fastparquet.

| | fsfast (pyarrow) | fsfast (fastparquet) | fsspec | fsspec's class over fsfast |
|---|---|---|---|---|
| Open, ms | 0.42 (0.38 to 0.61) | 0.43 (0.40 to 0.54) | 4.74 (2.64 to 9.61) | 0.43 (0.37 to 0.47) |
| First `ls('')`, ms | 0.15 (0.13 to 0.26) | 0.14 (0.13 to 0.26) | 0.15 (0.13 to 0.21) | 0.14 (0.13 to 0.15) |
| First partition, ms | 4.90 (4.32 to 6.41) | 7.03 (6.49 to 8.84) | 8.96 (7.72 to 9.73) | 9.93 (8.96 to 10.59) |
| First partition, async, ms | 5.60 (4.71 to 7.96) | 7.32 (6.90 to 10.95) | not run | 11.08 (10.27 to 12.37) |
| A lookup after it, us | 4.05 (3.96 to 6.72) | 4.05 (3.99 to 4.24) | 3.62 (3.53 to 3.81) | 3.62 (3.50 to 3.72) |

One variable of 100,000 references gave similar figures. Lookups are about 12%
slower than fsspec's (the grid check and the reading of a row).

VirtualiZarr 2.9.0 (`KerchunkParquetParser`) reads and converts every
partition when it opens a set, so it has no first partition to compare: the
whole of one variable of 100,000 references took 1.4 s, of 20 variables of
150,000 about 74 s (5 runs each). Its reads after that were not compared.

## Network emulation profiles (`bench/netem`)

Every number above was measured on loopback. `bench/netem/` adds network
profiles with a set RTT and bandwidth cap between the benchmark client and
the shared test services. The services and the host's `lo` stay untouched,
so other engineers' tests against the same services keep running at
loopback speed. This is the autotuner's phase A0a benchmark prerequisite
(PLAN.md §9.1). The tooling only adds options: a run without
`--net-profile` behaves exactly as before.

| file | purpose |
|---|---|
| `bench/netem/profiles.toml` | profile definitions, service ports, addresses |
| `bench/netem/netem.py` | `list`, `apply NAME`, `remove`, `status`, `exec NAME -- CMD`, `netns` (all idempotent) |
| `bench/netem/validate.py` | measures every profile and checks it against its definition (±15%) |
| `bench/netem/test_netem.py` | tests that need no root (`.venv/bin/python -m pytest bench/netem/test_netem.py`) |
| `bench/results/netem/` | the recorded validation runs |

### Profiles

| profile | RTT | rate (down = up) | note |
|---|---:|---:|---|
| `rtt20` | 20 ms | no cap | latency only |
| `rtt80` | 80 ms | no cap | latency only |
| `rtt20-1g` | 20 ms | 1 Gbit/s | fault-proxy reference point (PLAN §4.9) |
| `rtt20-100m` | 20 ms | 100 Mbit/s | |
| `rtt80-1g` | 80 ms | 1 Gbit/s | |
| `rtt80-100m` | 80 ms | 100 Mbit/s | fault-proxy reference point |

A profile has these fields: `rtt_ms`; `rate_mbit`, the download rate in
Mbit/s of IP packets, shared by all connections; `rate_up_mbit`, which
defaults to `rate_mbit`; `jitter_ms`; and `queue_ms`, the bottleneck queue
depth (default 25 ms). Unknown keys are errors. To add a profile, add a
`[profile.NAME]` table, then run `validate.py NAME` to check it.

### How it works

```
netns fsfast-net0                               host netns
client -> 127.0.0.1:9000 (unchanged env)        toxiproxy (docker, host network)
   | iptables DNAT -> 10.213.77.1:39000         listener 10.213.77.1:39000 (fsfast-net0-s3)
   v                                               | latency toxics, rtt/2 each way (toxiproxy backend)
fsfn0n 10.213.77.2 ====== veth ====== fsfn0h 10.213.77.1
  egress TBF: upload rate                 egress TBF: download rate
                                                   v
                                        RustFS / Samba / sshd / fake-gcs / Azurite on 127.0.0.1
```

* The client runs in its own network namespace. Inside it, iptables DNAT
  sends `127.0.0.1:<service port>` across a veth pair to one toxiproxy
  forwarder per service (`s3` 9000→39000, `smb` 445→30445, `sftp`
  2222→32222, `gcs` 4443→34443, `azure` 10000→40000). The forwarders listen
  only on the veth address. As a result, `scripts/test-services.sh env`
  works unchanged inside the namespace. So do URLs that a server sends back
  (fake-gcs-server's resumable upload `Location` is `127.0.0.1:4443`) and
  SFTP host names.
* **Rate.** A TBF qdisc sits on each veth end: the host end limits
  downloads and the namespace end limits uploads. There is one qdisc per
  direction, so all connections share the cap, as they would on a real
  bottleneck link. They do not each get their own cap. (toxiproxy's
  `bandwidth` toxic works per connection, which is why it is not used.)
* **Delay.** The `netem` backend puts `netem delay rtt/2` on both veth ends
  when the kernel has `sch_netem`. Otherwise the `toxiproxy` backend uses
  `latency` toxics of rtt/2 on each forwarder's upstream and downstream.
  `--backend auto` (the default) probes for `sch_netem` on a throwaway veth
  pair in the slot's namespace (never on the slot's own veth, whose root
  qdisc is occupied once a profile is applied) and picks one; the choice is
  recorded as `backend`.
* **Slots.** `--slot N` (in `netem.py`, `validate.py` and `run.py
  --net-slot`) runs N independent paths side by side: namespace
  `fsfast-netN`, addresses `10.213.77.(4N+1)/(4N+2)`, proxies
  `fsfast-netN-*`. `remove` deletes the slot's proxies and its namespace,
  which also removes both veth ends and their qdiscs. It never touches
  other proxies on the shared toxiproxy, such as the fault-proxy tier's
  `fsfast-s3` and the chaos driver's private ones. `apply` can switch a
  live slot from one profile to another in place: it replaces the qdiscs
  and updates the toxics.

Requirements: root, plus `ip`/`tc` (iproute2), `iptables` and docker for
toxiproxy. `netem.py` runs `scripts/test-services.sh start proxy` when the
toxiproxy API on 127.0.0.1:8474 is down; that command is idempotent and
safe for shared services. In this container iproute2 was not installed
(`apt-get install -y iproute2`). The kernel (6.18, `/proc/config.gz`) has
`CONFIG_NET_SCH_TBF`, `CONFIG_VETH` and `CONFIG_NET_NS` but **no
`CONFIG_NET_SCH_NETEM`**, and it cannot load modules. Every number below
was therefore measured with the **toxiproxy delay backend**. The `netem`
backend's command plan is unit tested, but it has not been run against a
kernel here.

### What the toxiproxy backend does and does not reproduce

* **Reproduced:** every application-level round trip pays the RTT: HTTP
  request→response, SMB2 request→response (so SMB credits work as a
  window per RTT), SFTP request→response (so the 64 × 32 KiB request window
  limits throughput per RTT), and S3/GCS/Azure listing pages. The shared
  bottleneck rate and its queue are reproduced as well.
* **Not reproduced: TCP-level effects.** toxiproxy ends the client's TCP
  connection on the host, so TCP sees a near-zero RTT through the shaper:
  - A new connection costs 0 extra RTTs. On a real link the TCP handshake
    costs 1 RTT, and TLS costs more. Connection-pool and h2-vs-HTTP/1.1
    connection-setup effects are therefore understated.
  - There is no slow start, and the congestion window is never limited by
    the bandwidth-delay product. One TCP stream reaches the cap at any RTT.
    On a real 80 ms / 1 Gbit/s link one stream needs a 10 MB window. The
    advantage of parallel streams that comes from per-connection BDP limits
    is therefore missing. Application windows (above) are still
    reproduced.
* **Systematic offset:** toxiproxy adds 0.8–1.7 ms per round trip on top
  of the configured latency (Go timer and scheduling cost, see the table).
  The toxiproxy backend also accepts only whole milliseconds, so `rtt_ms`
  must be even.
* **Rate is the IP-level rate.** TBF counts packet bytes, so TCP payload
  goodput is about 96% of the nominal rate.

The autotuner work in PLAN §9.1 should keep this in mind. Cells whose
outcome depends on per-connection BDP limits or on connection setup cost
need the `netem` backend: for example, streams per read at 80 ms / 1 Gbit/s,
or h2 connection count. Use a runner whose kernel has `sch_netem` (GitHub's
`ubuntu-latest` images normally ship it; this was not verified here), or
the simulator's `PerfModel` per-connection cap. Which tier gates those
cells is part of the open autotuner decisions in PLAN §13 (6–12). The
tooling supports either answer: `--backend netem` uses the same path and
the same commands.

### HTTP/1.1 and h2

Profiles shape at the TCP level, so they apply to any HTTP version.
RustFS speaks h2c (HTTP/2 over cleartext with prior knowledge).
fake-gcs-server and Azurite speak only HTTP/1.1 in cleartext. `validate.py`
measures the added RTT over both HTTP/1.1 and h2c wherever the endpoint
supports the protocol (curl, one connection per sample run). fsfast's
object-store backends offer HTTP/2 only via ALPN (`http2`, a TLS feature).
The transport's `http2_prior_knowledge` setting is not exposed as a
`storage_options` key. fsfast is therefore measured over HTTP/2 through a
TLS front: `scripts/test-services.sh start web front bench` and the targets
`gcs-h2`, `azure-h2` and `http-h2` (bench/README.md). No result has been
recorded with them yet; docs/phases/http-client-plan.md, 9.5, lists what is
owed.

### Benchmarks under a profile

```sh
eval "$(scripts/test-services.sh env)"
sudo -E .venv/bin/python bench/run.py --targets s3 sftp --profile default \
  --net-profile rtt20-1g --out bench/results --label default
# or any command:
sudo -E .venv/bin/python bench/netem/netem.py exec rtt80-100m -- \
  .venv/bin/python bench/run.py --targets smb --impls fsfast,reference -w W1
```

`--net-profile NAME` applies the profile and re-runs the same `run.py`
command inside the namespace. After the run it removes the profile, unless
you pass `--net-keep`. `s3 gcs azure smb smb-enc sftp` are shaped, and
`--targets all` means those six. `http` and the targets over TLS (`http-h1`
to `azure-h2`) are shaped as well, if named and served by
`scripts/test-services.sh start web front bench`; the private nginx of the
`http` target would run on the client's side of the path and is refused. An
explicit `local`, `memory` or URL target is an error. The document records
the profile and its delay backend as `meta.net_profile`. The file name ends
in `-net-<profile>`, and the Markdown report starts with a line naming the
profile. `compare.py` only compares documents made under the same
profile (or all on loopback): with `--history` it ignores documents whose
`meta.net_profile` differs from the current one, and a `--baseline` from
another profile is an error (exit status 2).

A smoke run (`--profile tiny -w W1,W5`, all five services, fsfast,
reference and native, `rtt20-100m`) behaved as the profile predicts.
Sequential `info()` ran at 39–47 ops/s, about 1/(20 ms + server time).
Reads of the 2 MiB object ran at 8–11 MB/s, under the 12.5 MB/s
(100 Mbit/s) cap.

### Validation

`validate.py` applies each profile in turn and measures from inside the
namespace. Afterwards it restores the slot's previous state and removes its
test objects.

* **Path (asserted):** a private echo/bulk server on the host's loopback
  sits behind a forwarder with the profile's toxics, on the same veth and
  qdiscs as the services. RTT is the median of 50 ping-pongs of 32 bytes on
  one connection. Download and upload rates come from one bulk transfer
  each, sized for about 3 s at the cap (64 MiB without a cap). The download
  is timed from its first byte. The upload is timed until the server's
  acknowledgement, minus one RTT.
* **Services (RTT asserted):** the RTT a profile adds to a real protocol
  exchange through each service's forwarder, computed as median(shaped) −
  median(direct, from the host). The exchanges are 30 HTTP/1.1 requests on
  one keep-alive connection (plus h2c on RustFS), SMB2 ECHO after NEGOTIATE
  (smbprotocol) and SFTP `stat('.')` (paramiko).
* **Services (rate):** the download rate of one object through the native
  client (curl for S3 with `--aws-sigv4`, GCS and Azure with an account
  SAS; `smbclient`; OpenSSH `sftp`). It is computed as (size − 64 KiB) /
  (t(large) − t(64 KiB)), the best of two runs each, which removes session
  setup. The rate is asserted for the HTTP services when the direct rate is
  at least 1.15× the cap. For SMB and SFTP it is only reported, because
  their clients' request windows limit throughput per round trip.

```sh
eval "$(scripts/test-services.sh env)"
sudo -E .venv/bin/python bench/netem/validate.py --out bench/results/netem   # all profiles, ~8 min
sudo -E .venv/bin/python bench/netem/validate.py rtt20-1g --services none    # path only, seconds
```

It exits with status 1 when an asserted check is off by more than
`--tolerance` (default 0.15).

**Recorded run** (`bench/results/netem/netem-validate-20261210T194034Z.{json,md}`,
toxiproxy delay backend, all 6 profiles × 5 services, about 8 minutes, exit
status 0). All 62 asserted checks pass (84 rows in all; the other 22 are reported only). RTT columns show the RTT the profile
added. The direct (unshaped) RTTs were 0.15–1.1 ms. Rates are in Mbit/s.

| profile | path RTT | path down / up | S3 h1 / h2c RTT | GCS h1 RTT | Azure h1 RTT | SMB echo RTT | SFTP stat RTT | S3 / GCS / Azure download | SMB / SFTP download (reported) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `rtt20` | 20.8 | 9716 / 11933 | 21.1 / 21.4 | 20.9 | 21.7 | 21.5 | 21.1 | 6015 / 6703 / 2473 | 3989 / 745 |
| `rtt80` | 81.3 | 6121 / 6616 | 82.0 / 82.1 | 81.3 | 81.8 | 81.3 | 81.7 | 5769 / 5015 / 2145 | 1481 / 199 |
| `rtt20-1g` | 20.8 | 958 / 958 | 21.1 / 20.9 | 21.0 | 21.4 | 21.0 | 21.1 | 956 / 957 / 958 | 957 / 743 |
| `rtt20-100m` | 20.9 | 96.0 / 96.0 | 21.5 / 21.2 | 21.0 | 21.5 | 21.3 | 21.1 | 95.6 / 95.7 / 95.7 | 95.4 / 95.2 |
| `rtt80-1g` | 80.9 | 958 / 957 | 81.5 / 81.7 | 81.1 | 81.9 | 81.4 | 81.8 | 956 / 959 / 957 | 881 / 200 |
| `rtt80-100m` | 81.4 | 96.0 / 96.0 | 81.8 / 81.7 | 81.0 | 81.9 | 81.4 | 81.4 | 95.6 / 95.8 / 95.8 | 95.8 / 92.7 |

How to read the table:
* **RTT errors.** The errors range from +1.2% to +8.6%. The positive bias
  is toxiproxy's 0.8–1.7 ms per round trip. It is largest relative to the
  RTT at 20 ms, and largest in absolute terms on Azurite (+1.4–1.7 ms).
* **Capped rates.** The capped rates are −4.0% to −4.6% below the nominal
  value. That gap is TCP/IP header overhead, because TBF counts IP bytes.
* **SFTP.** OpenSSH `sftp` reaches about 200 Mbit/s at 80 ms and about
  745 Mbit/s at 20 ms whatever the cap. That matches its window of 64 × 32
  KiB requests per round trip (64 × 32 KiB / 81 ms ≈ 207 Mbit/s). The
  emulation reproduces exactly this protocol-window effect. It is why the
  SMB and SFTP rates are reported rather than asserted. smbclient falls to
  881 Mbit/s at 80 ms / 1 Gbit/s for the same reason.
* **h2c** was measured on RustFS only. fake-gcs-server and Azurite refused
  prior-knowledge HTTP/2 (curl reported version 0); the JSON records this
  as `h2c_unavailable`.

### In CI or the bench workflow

The workflows were not changed: they are outside this track. To run a
profile matrix in `.github/workflows/bench.yml`, add these steps after
"Start test services":

```yaml
      - name: Network emulation tooling
        run: |
          sudo apt-get install -y iproute2 iptables
          scripts/test-services.sh start proxy
          sudo -E env "PATH=$PATH" python bench/netem/validate.py --out bench-results/netem
      - name: Benchmarks under a profile
        run: |
          sudo -E env "PATH=$PATH" python bench/run.py --fsf target/release/fsf \
            --profile "$PROFILE" --targets s3 smb sftp --net-profile rtt20-1g \
            --out bench-results --label "$PROFILE"
```

Make the profile a matrix axis (`rtt20-1g`, `rtt80-100m`, ...), and keep
one history per profile (compare.py skips documents from other profiles,
but `--keep` prunes the whole directory, so separate directories keep each
history at full length). Run the validation step first: if it fails, it shows that the
runner cannot reproduce the profile (a noisy neighbour, or a missing qdisc)
before any benchmark number is trusted. On a runner with `sch_netem`,
`--backend auto` picks the kernel backend. Also add `bench/netem/test_netem.py`
to the `pytest bench/test_bench.py` step of `ci.yml`; it needs no root.

## Caveats

* **Loopback understates network latency.** Every service runs on the same
  VM as the client. Round trips cost 50–300 µs instead of 1–80 ms, and
  bandwidth is a memory copy. The reference implementations that pay one
  round trip per call (paramiko, smbprotocol, sequential `info()`) would
  fall further behind on a real network. Conversely, fsfast's 1 MiB
  coalescing gap for object stores pays off only when round trips are
  expensive (finding 2). PLAN.md §8.2 asks for `tc netem` shaping (0.2, 2,
  20 and 80 ms). The tooling for 20 and 80 ms profiles with bandwidth caps
  now exists ([Network emulation profiles](#network-emulation-profiles-benchnetem)),
  but every result on this page is still from loopback.
* **Emulators are not the cloud.** RustFS (S3), fake-gcs-server (GCS) and
  Azurite (Azure) have their own bottlenecks. fake-gcs-server is CPU bound
  (it used up to 3.5 cores during listings of 10,000 objects). Azurite's
  block commit limits uploads to about 50–60 MB/s. RustFS's DeleteObjects
  handles about 800–1000 keys/s. These ceilings flatten the differences between
  clients on W2, W7 and W8, so they say little about AWS, GCS or Azure.
* **Shared 4-core machine.** The services, the client and the native tools
  share 4 cores and 15 GB with other engineers' builds and tests. The
  document records the load average before and after each run. It ranged
  from about 0.5 to 9.4 (the S3 and SMB runs started right after a burst at
  9.4). Run-to-run variation is about ±20% for throughput on this machine,
  and up to 2× for disk-backed writes (Samba, local), which depend on page
  cache writeback. Small ratios (0.8–1.25×) should be read as ties.
* **Page cache and tmpfs.** The services' disks are warm, so W1 reads come
  from memory, and Samba/OpenSSH writes land in the page cache. The local
  target is tmpfs (`/dev/shm`), so it measures the client's overhead, not
  a disk.
* **Bucket sizes and fsf.** `fsf` runs each workload group in its own
  bucket or directory; the Python worker removes each workload's data when
  it finishes, so the bucket sizes roughly match. They still differ by the
  one 256 MiB object, which stays until W6 is done. On fake-gcs-server and
  Azurite, whose per-request cost grows with the bucket size, compare
  fsfast with fsf only within about ±20%.
* **Memory fsf numbers** (TB/s for W1, W6 and W7) are zero-copy slices of
  the in-process store. They show that the engine adds nothing, not a
  throughput anyone can reach.
* **One client process.** Each Python implementation runs in one process
  with its default concurrency. Nothing was tuned for either side, beyond
  the paramiko size override above.
* **Not measured:** 1 GiB objects (the `large` profile exists but was not
  run, for time); PLAN.md §8's W8 (pandas/xarray/duckdb stacks); peak RSS
  per workload (only per process: `max_rss_mib`); pyarrow.fs, obstore,
  s5cmd, azcopy and aws-cli (not installed).

## Reproducing

```sh
# services (shared; start only starts what is down)
scripts/test-services.sh status
eval "$(scripts/test-services.sh env)"

# builds
cargo build --release -p fsfast-cli
. .venv/bin/activate && maturin develop --release -m crates/fsfast-py/Cargo.toml

# nginx for the http target (no root needed)
mkdir -p /tmp/nginx && (cd /tmp/nginx && apt-get download nginx && dpkg -x nginx_*.deb root)

# every target, one document per target (about 2.5 hours in total)
for t in s3 smb smb-enc sftp http gcs azure local memory; do
  extra=(); [ $t = local ] && extra=(--local-dir /dev/shm)
  .venv/bin/python bench/run.py --targets $t --profile default --timeout 5400 "${extra[@]}" \
    --nginx /tmp/nginx/root/usr/sbin/nginx --out bench/results --label default-$t
done

# tables from the documents (later documents replace earlier runs of the
# same target and implementation)
.venv/bin/python bench/run.py --report bench/results/bench-*-default-*.json

# a quick subset
.venv/bin/python bench/run.py --targets s3 smb --impls fsfast,reference -w W1,W3,W5 --profile default
```

`bench/run.py --help` lists every option. `--set size=1G --set repeat=5`
overrides profile parameters, and `--full-size` turns off the paramiko size
override. `bench/compare.py NEW.json --baseline OLD.json` reports
regressions between two documents.

## FTP

**Loopback, shared machine**: what a client costs in CPU and commands, not
what it does on a network. Not the gate of [the plan](phases/ftp-plan.md)
(exit criterion 7), which is 20 ms RTT with 10 runs and is still to be run by
`bench-competitors.yml`.

- Machine: 4 cores of a Xeon at 2.10 GHz (a virtual machine), 16 GiB, Linux
  6.18, Python 3.13.18; other work may have run on it.
- Build: `maturin develop --release` of `d053d2f` on `wip/ftp`, the first with
  the kept parent listings (`info_expiry_time`, default 1 s).
- Servers: ProFTPD 1.3.8b (`ftp`, `MLSD`) and vsftpd 3.0.5 (`ftp-list`,
  `LIST` only) in containers (`scripts/ftp-services/`) on the host's network;
  `-tls` is explicit TLS 1.2 with session reuse required.
- Input: profile `default` with `size=64M small_count=200 info_count=200
  ls_entries=1000 ranges=20 copy_count=8 delete_count=200`; 1 warm-up and
  **3** measured runs in one round, so a difference of some 10 % says nothing.
  Each workload runs in a process of its own.
- Clients: fsspec 2026.9.0, ftplib, pycurl 7.49.1 (libcurl 8.24.0), aioftp
  0.28.3, opendal 0.48.0, each with 4 connections like fsfast; curl, lftp,
  aria2c (times include process start and login).
- Data: `bench/results/ftp-20261226-loopback.json` (tables:
  `ftp-20261226-loopback.md`).

fsfast against the fastest **Python-callable** competitor, medians:

| workload | ftp | ftp-list | ftp-tls | ftp-list-tls |
|---|---|---|---|---|
| W1 `cat_file` | 1.39x pycurl | 1.23x pycurl | **0.80x** pycurl | **0.93x** ftplib |
| W1 `open().read()` | 1.56x ftplib | 1.60x ftplib | 1.10x ftplib | 1.04x pycurl |
| W1 `get_file` | **0.99x** ftplib | 1.13x ftplib | **0.74x** pycurl | **0.86x** pycurl |
| W2 write | 1.61x ftplib | 1.29x reference | 1.19x pycurl | 1.03x ftplib |
| W3 200 small reads | 1.41x pycurl | 1.09x pycurl | 2.03x pycurl | 1.36x pycurl |
| W4 200 small writes | 1.26x pycurl | 1.24x pycurl | 1.87x pycurl | 1.19x pycurl |
| W5 `info` | **0.36x** reference | 1.42x reference | **0.57x** ftplib | 4.45x ftplib |
| W5 `ls` | **0.69x** opendal | **0.81x** pycurl | 1.02x pycurl | **0.81x** pycurl |
| W5 `find` | **0.48x** opendal | **0.73x** pycurl | **0.99x** ftplib | **0.81x** pycurl |
| W6 random reads | **0.63x** opendal | **0.80x** opendal | 16.48x ftplib | 1.04x opendal |
| W7 copy | 1.05x ftplib | 1.21x ftplib | 1.52x ftplib | 3.39x ftplib |
| W8 delete | 1.84x pycurl | 1.04x opendal | 1.96x pycurl | 1.29x opendal |

Read with these:

- **fsfast is slower** in the bold cells; what would close each is in
  [PLAN.md](PLAN.md), "where FTP is slower". `curl`, `lftp` and `aria2c` are
  behind fsfast in every cell that has them.
- **`info` on a `LIST`-only server** was 0.01x (0.06x over TLS) before the
  parent's listing was kept for a second. 200 calls in a separate
  measurement, 10 runs of each in turn, medians: 460 ms with
  `info_expiry_time=0`, 3.8 ms with the default, 5.8 ms with the reference.
- W6 on `ftp`: fsfast's three runs are 12, 16 and 62 ms for the same 20 reads;
  the cause of the slow one is not known.
- Errors in the other clients, left as errors: the reference times out on
  `open().read()` and ranged reads of ProFTPD (its `ABOR`), and does not work
  over TLS against these servers; aioftp cannot resume the TLS session and is
  not run over TLS; aioftp, curl and aria2c met `425` when the server's 20
  passive ports were used up; OpenDAL and curl failed in several cells over
  TLS on ProFTPD.
- curl's `error` cells over TLS came from `--parallel`: its connections share
  TLS sessions, which these servers refuse on data connections. Later runs
  give curl one connection over TLS and stop any tool that hangs.
- An earlier run (2026-12-25) went through docker's port proxy (plan
  H23). It is not comparable and was replaced.
- The competitors' adapters are in `bench/ftp_competitors.py`. pycurl's and
  aioftp's ranged reads cost a new connection each; neither is the fastest
  competitor in W6.

## FTP at 20 ms RTT (2026-12-26)

Exit criterion 7 of [the plan](phases/ftp-plan.md): fsfast at least 0.95x the
best Python-callable competitor at 20 ms RTT and 1 Gbit/s.

### The CI runs, before the changes below

`bench-competitors.yml`, netem 20 ms, medians of 10, seconds, fsfast / best
rival. 20 of 48 cells were below 0.95x:

| workload | ftp | ftp-list | ftp-tls | ftp-list-tls |
|---|---|---|---|---|
| W1 `cat_file` | 0.838 / 0.778 | 1.005 / 0.780 | 0.882 / 0.825 | 1.164 / 0.847 |
| W1 `get_file` | 0.842 / 0.782 | 1.012 / 0.784 | 0.880 / 0.824 | 1.170 / 0.850 |
| W1 `open().read()` | 0.814 / 0.782 | 0.896 / 0.784 | 0.859 / 0.833 | 0.998 / 0.849 |
| W4 small writes | level | level | 2.587 / 2.068 | 2.547 / 2.064 |
| W5 `info` | 2.074 / 0.111 | ahead | level | ahead |
| W5 `ls` | level | 0.150 / 0.109 | 0.177 / 0.157 | 0.209 / 0.148 |
| W5 `find` | 0.167 / 0.149 | 0.252 / 0.110 | 0.195 / 0.162 | 0.371 / 0.148 |

### Before and after, delay emulated

**Not netem.** The machine has no `sch_netem`, so a userspace link in a
network namespace added 10 ms each way and limited it to 1 Gbit/s; the
servers are the two containers of `scripts/ftp-services/`. It reproduces
roughly the CI ratios of the old build for W1 and W5, and the W4 gap on vsftpd, but
**not the W4 gap on ProFTPD over TLS**. Release builds, 4 cores, old and new
in turn, 2 warm-ups, 10 measured runs (two processes of 5), medians with
range, seconds. The ratio is rival over fsfast, below 0.95x in bold; the rivals measured
here are ftplib and pycurl (pycurl alone over TLS), the two that led in CI. "With binding" is what
is in the tree: the new crate, and Python's `cat_file` and `get_file` asking
nothing before the transfer. Two later changes were not measured again:
`get_file` writes beside its target and renames, and a download over TLS that
ends without `close_notify` and without a size in the 150 asks for the size.

| target, workload | old | new | with binding | best rival |
|---|---|---|---|---|
| ftp `cat_file` | 0.868 (0.864-0.882) **0.94x** | 0.867 (0.862-0.891) **0.94x** | 0.829 (0.822-0.835) 0.98x | 0.816 (0.814-0.835) ftplib |
| ftp-list `cat_file` | 1.082 (1.075-1.262) **0.74x** | 1.040 (1.033-1.213) **0.77x** | 0.809 (0.800-0.831) 0.98x | 0.797 (0.792-0.829) ftplib |
| ftp-tls `cat_file` | 0.913 (0.906-1.207) **0.95x** | 0.886 (0.885-0.907) 0.98x | 0.854 (0.847-0.874) 1.01x | 0.866 (0.856-0.900) pycurl |
| ftp-list-tls `cat_file` | 1.227 (1.217-1.538) **0.70x** | 1.120 (1.105-1.158) **0.77x** | 0.855 (0.844-0.873) 1.01x | 0.860 (0.856-0.883) pycurl |
| ftp `get_file` | 0.874 (0.863-0.894) **0.94x** | 0.849 (0.837-0.872) 0.97x | 0.824 (0.821-0.849) 1.00x | 0.820 (0.815-0.825) ftplib |
| ftp-list `get_file` | 1.084 (1.075-1.112) **0.74x** | 0.937 (0.932-0.958) **0.85x** | 0.811 (0.791-0.822) 0.99x | 0.800 (0.789-0.817) ftplib |
| ftp-tls `get_file` | 0.909 (0.906-0.932) **0.95x** | 0.861 (0.857-0.900) 1.00x | 0.836 (0.834-0.856) 1.03x | 0.859 (0.855-0.883) pycurl |
| ftp-list-tls `get_file` | 1.235 (1.216-1.296) **0.71x** | 0.992 (0.989-1.035) **0.88x** | 0.837 (0.835-0.857) 1.04x | 0.871 (0.858-0.883) pycurl |
| ftp `open().read()` | 0.850 (0.835-1.012) 0.98x | 0.841 (0.832-0.865) 0.99x | 0.837 (0.831-0.843) 1.00x | 0.833 (0.829-0.839) ftplib |
| ftp-list `open().read()` | 0.946 (0.941-1.432) **0.86x** | 0.946 (0.941-0.964) **0.86x** | 0.948 (0.942-1.112) **0.86x** | 0.814 (0.802-0.847) ftplib |
| ftp-tls `open().read()` | 0.881 (0.878-1.167) 0.99x | 0.875 (0.858-0.905) 1.00x | 0.860 (0.856-1.149) 1.02x | 0.876 (0.868-0.898) pycurl |
| ftp-list-tls `open().read()` | 1.246 (1.032-1.496) **0.70x** | 0.998 (0.990-1.017) **0.88x** | 0.994 (0.991-1.013) **0.88x** | 0.877 (0.869-0.913) pycurl |

| target, workload | old | new | best rival |
|---|---|---|---|
| ftp W4 small writes | 2.216 (2.164-2.267) 0.98x | 2.206 (2.171-2.276) 0.99x | 2.180 (2.162-2.194) pycurl |
| ftp-list W4 small writes | 2.172 (2.153-2.184) 1.00x | 2.171 (2.164-2.184) 1.00x | 2.179 (2.175-2.185) pycurl |
| ftp-tls W4 small writes | 2.766 (2.736-2.845) 1.00x | 2.241 (2.205-2.303) 1.24x | 2.769 (2.748-2.951) pycurl |
| ftp-list-tls W4 small writes | 2.751 (2.730-2.769) **0.88x** | 2.198 (2.190-2.212) 1.10x | 2.420 (2.384-2.451) pycurl |
| ftp `info` | 2.225 (2.213-2.257) 1.00x | 2.235 (2.227-2.257) 0.99x | 2.218 (2.208-2.233) ftplib |
| ftp-list `info` | 0.132 (0.131-0.134) 16.56x | 0.089 (0.089-0.090) 24.57x | 2.190 (2.176-2.200) ftplib |
| ftp-tls `info` | 2.245 (2.235-2.257) 1.00x | 2.246 (2.231-2.251) 1.00x | 2.239 (2.227-2.250) pycurl |
| ftp-list-tls `info` | 0.177 (0.176-0.180) 25.13x | 0.112 (0.112-0.114) 39.60x | 4.447 (4.432-4.467) pycurl |
| ftp `ls` | 0.185 (0.182-0.189) 1.03x | 0.188 (0.185-0.192) 1.01x | 0.190 (0.183-0.193) pycurl |
| ftp-list `ls` | 0.165 (0.164-0.170) **0.73x** | 0.121 (0.121-0.123) 0.99x | 0.120 (0.119-0.120) pycurl |
| ftp-tls `ls` | 0.233 (0.228-0.236) **0.89x** | 0.208 (0.204-0.211) 1.00x | 0.209 (0.203-0.216) pycurl |
| ftp-list-tls `ls` | 0.231 (0.228-0.232) **0.71x** | 0.165 (0.163-0.167) 1.00x | 0.164 (0.162-0.168) pycurl |
| ftp `find` | 0.207 (0.204-0.225) **0.92x** | 0.187 (0.182-0.193) 1.02x | 0.191 (0.186-0.198) pycurl |
| ftp-list `find` | 0.296 (0.294-0.298) **0.41x** | 0.121 (0.120-0.123) 1.00x | 0.121 (0.120-0.122) pycurl |
| ftp-tls `find` | 0.252 (0.248-0.259) **0.84x** | 0.205 (0.203-0.211) 1.03x | 0.212 (0.208-0.217) pycurl |
| ftp-list-tls `find` | 0.406 (0.403-0.408) **0.40x** | 0.165 (0.164-0.166) 0.99x | 0.164 (0.162-0.167) pycurl |

The other workloads, old against new only (10 measured runs), to see that nothing got slower:

| target, workload | old | new |
|---|---|---|
| ftp W2 write | 0.783 (0.782-0.805) | 0.784 (0.782-0.807) |
| ftp-list W2 write | 0.784 (0.783-0.808) | 0.783 (0.782-0.786) |
| ftp-tls W2 write | 0.804 (0.803-0.854) | 0.781 (0.781-0.802) |
| ftp-list-tls W2 write | 0.804 (0.803-0.868) | 0.783 (0.781-0.865) |
| ftp W3 small reads | 2.195 (2.161-2.257) | 2.214 (2.170-2.262) |
| ftp-list W3 small reads | 2.177 (2.150-2.187) | 2.171 (2.156-2.179) |
| ftp-tls W3 small reads | 3.279 (3.255-3.380) | 2.744 (2.704-2.916) |
| ftp-list-tls W3 small reads | 3.250 (3.226-3.264) | 2.724 (2.705-2.748) |
| ftp W6 random reads | 0.983 (0.879-1.360) | 0.977 (0.906-1.026) |
| ftp-list W6 random reads | 1.072 (1.011-1.125) | 1.077 (1.026-1.831) |
| ftp-tls W6 random reads | 1.768 (1.599-2.249) | 1.866 (1.047-2.542) |
| ftp-list-tls W6 random reads | 1.217 (1.174-1.270) | 1.153 (1.079-1.269) |
| ftp W7 copy | 1.386 (1.339-1.410) | 1.384 (1.344-1.420) |
| ftp-list W7 copy | 1.465 (1.421-1.504) | 1.381 (1.323-1.468) |
| ftp-tls W7 copy | 1.524 (1.483-1.528) | 1.440 (1.428-1.591) |
| ftp-list-tls W7 copy | 1.684 (1.667-1.848) | 1.483 (1.431-1.536) |
| ftp W8 delete | 0.541 (0.536-0.545) | 0.542 (0.540-0.546) |
| ftp-list W8 delete | 0.548 (0.545-0.551) | 0.548 (0.543-0.553) |
| ftp-tls W8 delete | 0.540 (0.537-0.542) | 0.543 (0.540-0.546) |
| ftp-list-tls W8 delete | 0.554 (0.548-0.577) | 0.555 (0.547-0.591) |

**Where fsfast is still slower**, and what would close it, is in
[PLAN.md](PLAN.md), "where FTP is slower".

