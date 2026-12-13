# S3 baseline sweep (2026-12-12)

The static baseline sweep of docs/PLAN.md §9.1 ("Benchmark sweep
infrastructure", exit criterion: a baseline report for S3 W1-W6 at 20/80 ms
with noise estimates that calibrate the deadband and sample counts), and
the data A0c needs (§9.1 A0c, §13 decision 12). Method: `bench/sweep.py`
(docs/autotune/sweep.md), version 2 documents, unchanged code. The summary
section of docs/BENCHMARKS.md, "Baseline sweep (2026-12-12)", has the
conclusions; this file has every number. `baseline-summary.json` holds the
per-cell figures below, extracted from the sweep documents (`analysis`,
`noise`, `rounds_decision`, per-round `results`) of this directory.

## What ran

* **Path:** the Python `fsfast.S3FileSystem` (the path A0c changes), fresh
  instance per iteration (`--instances fresh`), release `_core.abi3.so`
  built from the tree at 8da1285 (no crate source is newer than the build).
  Server RustFS (`rustfs/rustfs:latest`) on loopback; network profiles
  through toxiproxy (`rtt20-1g` = 20 ms / 1 Gbit/s, `rtt80-100m` = 80 ms /
  100 Mbit/s, the fault-proxy reference points; `rtt20`/`rtt80` = no rate
  cap, exploratory).
* **Current Python S3 defaults (the `default` arm):** ranged GETs of 8 MiB
  (backend `request_size`), readahead maximum 64 MiB, `default_block_size`
  50 MiB forwarded (upload parts of `open('wb')`, block-cache blocks),
  `max_concurrency=10` forwarded, `cache_type="readahead"`.
* **Candidates** (√2-ladder points; at most 2 knobs per cell, each knob only
  where it acts, `KNOB_ACTS`):
  * reads (W1r, W2, W3, W3c): `request_size` ∈ {16, 32} MiB (8 MiB is the
    default arm; 16/32 MiB also raise the readahead maximum to 128 MiB, its
    clamp). Pre-specified candidate `request_size=16M` (`--candidate`).
  * writes (W1w): `default_block_size` ∈ {8, 16, 32} MiB (50 MiB is the
    default arm).
  * W4r, W4w, W5, W5d, W6: no size knob acts; default + A/A only (noise).
  * GCS (fake-gcs-server, smaller grid): `request_size` ∈ {16, 32} MiB on
    W1r/W2/W3, `open.block_size` ∈ {8, 32} MiB on W1w (the 16 MiB class
    default is the default arm).
* **Sweeps** (pilot 6 rounds = 3 blocks, power 80% at ratio 1.00 against
  margin 0.95, CI target ±3%, one-sided 90%):

| document | target / profile | cells | scale changes from `default` | max rounds | wall |
|---|---|---|---|---|---|
| `sweep-20261212T095322Z-s3-read-rtt20` | s3 / rtt20-1g | W1r W2 W3 W3c | none | 12 | 6.5 min |
| `sweep-20261212T100010Z-s3-read-rtt80` | s3 / rtt80-100m | W1r W2 W3 W3c | none | 12 | 35 min |
| `sweep-20261212T103514Z-s3-write-meta-rtt20` | s3 / rtt20-1g | W1w W4r W4w W5 W5d W6 | `w6_ops=500` | 12 | 9.5 min |
| `sweep-20261212T104500Z-s3-write-meta-rtt80` | s3 / rtt80-100m | W1w W4r W4w W5 W5d W6 | `w6_ops=250`, `w5d_fanout=4` | 10 | 41 min |
| `sweep-20261212T112549Z-s3-w1-uncapped` | s3 / rtt20, rtt80 | W1r W1w | `size=128 MiB` | 12 | 4 min |
| `gcs/sweep-20261213T004451Z-gcs-rtt20` (re-run 2026-12-13 with the current build; replaces `sweep-20261212T113210Z-gcs-rtt20`, built from 8da1285) | gcs / rtt20-1g | W1r W1w W2 W3 | `size=128 MiB`, `w3_reads=100` | 10 | 7.0 min |
| `bench-20261212T114004Z-fsf-ref-rtt20-net-rtt20-1g` | s3 / rtt20-1g, `bench/run.py` | run.py W1, W2, W6 | `default` profile, `repeat=5` | - | 1.5 min |

Total measured wall time 1 h 45 min (sweeps) + 1.5 min (fsf reference) +
2 min (diagnosis of the 16 MiB upload retries, below).

* **Machine load.** 4 cores, nothing else running: `top` before the first
  sweep and between sweeps showed only the services; the 1-minute load
  average was 0.0-2.3 in the read sweeps and up to 4.6 in the rtt20-1g
  small-file/listing cells, which is the sweep's own server work (RustFS
  serving 500 PUTs/GETs per iteration; "other cores busy" 1.4-2.3 counts
  RustFS and toxiproxy). Rounds with CPU PSI ≥ 0.10 are counted as
  "contended" per cell below and were **not** excluded (whole-round load
  hits every arm of a block alike).
* **Network check:** every cell passed (minimum per-op TTFB ≥ 0.8 × RTT:
  21.6-23.2 ms at 20 ms, 82-107 ms at 80 ms).
* **Cleanup:** no buckets left in RustFS or fake-gcs after the runs; the
  netem slot is removed. The RustFS trash grew to ~10 GB after the loopback
  W1 sweep (free disk 19 → 5.4 GB) and was purged by the server about
  10 minutes later (back to 16 GB).

## Dropped or reduced cells (no silent caps)

* **None of S3 W1-W6 was dropped** at the two reference profiles. Reduced
  scales: W6 500 calls at 20 ms and 250 at 80 ms (instead of 1000; it is
  serial, ≈ 1.25 requests × RTT per call); W5d at 80 ms with fanout 4
  (16 leaf directories instead of 64, so its LIST count is 27 instead of
  79). W4 cells are 500 × 16 KiB, W5 2000 keys (`default` scale).
* **Not swept:** explicit `request_size=8M` and `default_block_size=50M`
  (identical to the default arm), the intermediate ladder points 11.25 and
  22.75 MiB, `cache.request_size` (same mechanism as `request_size` for
  `open()` reads, F-a0-011), `max_concurrency` and W2 at thread
  concurrency 16/64/256 (`w2_concurrency`; W2 here is one `cat_ranges`).
* **GCS:** rtt20-1g only (rtt80-100m dropped for time), W1r/W1w/W2/W3 only
  (W3c, W4-W6 dropped), 128 MiB object. *Completed in the second pass*
  (rtt80-100m W1-W6 and rtt20-1g W3c-W6, `gcs/`), together with Azure,
  SMB and SFTP (`azure/`, `smb/`, `sftp/`; each directory has a
  `summary.md`/`summary.json`) and the S3 W1w re-check (`s3/`). Results,
  pooled noise and the second pass's dropped cells: docs/BENCHMARKS.md,
  "Other backends"; pooled calibration over all five backends:
  `calibration-all-backends.json`.
* **Rust/fsf reference:** rtt20-1g only, `bench/run.py`'s W1/W2/W6 (its
  W6 = random ranged reads), with the existing `target/release/fsf`
  (built 2026-12-11 03:56, before the A0b close-out; A0b claims no wire
  change). Not rebuilt, to avoid a heavy build during the sweep.
* **Capped cells** (target not reached within max rounds; all are
  reported with their achieved bounds): rtt20-1g W1w, W3c, W4w, W5;
  rtt80-100m W1w, W3c; all four uncapped W1 cells; gcs W1w. At rtt80-100m
  W1w the cap comes from the noisy `default_block_size=16M` arm (see the
  retry finding); the default's own noise there is 0.2%.

## Results for A0c: candidates against the current defaults

Ratio = throughput candidate ÷ default (geometric mean over blocks);
**lower 90%** = one-sided lower bound (t on block log ratios); adj =
Bonferroni-adjusted for the cell's grid (use it for a value *picked* from
this table). Request counts are per iteration (medians). LB = link-bound
(default ≥ 85% of the profile's rate); "same wire" = identical requests
and bytes to the default.

| target | profile | cell | default thr (CV, IQR/med) | link | candidate | ratio | lower 90% | adj | PUT or GET / iter (default → cand) | notes |
|---|---|---|---|---|---|---|---|---|---|---|
| s3 | rtt20-1g | W1r | 114.4 MB/s (1.2%, 2.0%) | 92% | `request_size=16M` | 0.995 | **0.984** | 0.980 | GET 33 → 17 | link-bound |
| s3 | rtt20-1g | W1r | 114.4 MB/s (1.2%, 2.0%) | 92% | `request_size=32M` | 0.995 | **0.986** | 0.983 | GET 33 → 10 | link-bound |
| s3 | rtt20-1g | W2 | 107.0 MB/s (1.8%, 1.7%) | 87% | `request_size=16M` | 1.003 | **0.996** | 0.992 | GET 28 → 28 | same wire, link-bound |
| s3 | rtt20-1g | W2 | 107.0 MB/s (1.8%, 1.7%) | 87% | `request_size=32M` | 0.996 | **0.994** | 0.993 | GET 28 → 28 | same wire, link-bound |
| s3 | rtt20-1g | W3 | 5.2 MB/s (0.8%, 0.6%) | 4% | `request_size=16M` | 0.999 | **0.986** | 0.980 | GET 201 → 201 | same wire |
| s3 | rtt20-1g | W3 | 5.2 MB/s (0.8%, 0.6%) | 4% | `request_size=32M` | 0.996 | **0.987** | 0.982 | GET 201 → 201 | same wire |
| s3 | rtt20-1g | W3c | 34.7 MB/s (2.3%, 2.5%) | 30% | `request_size=16M` | 1.001 | **0.986** | 0.981 | GET 198 → 198 | same wire, capped |
| s3 | rtt20-1g | W3c | 34.7 MB/s (2.3%, 2.5%) | 30% | `request_size=32M` | 0.995 | **0.982** | 0.976 | GET 198 → 198 | same wire, capped |
| s3 | rtt80-100m | W1r | 11.8 MB/s (0.3%, 0.5%) | 95% | `request_size=16M` | 1.001 | **0.998** | 0.996 | GET 33 → 17 | link-bound |
| s3 | rtt80-100m | W1r | 11.8 MB/s (0.3%, 0.5%) | 95% | `request_size=32M` | 1.000 | **0.997** | 0.996 | GET 33 → 10 | link-bound |
| s3 | rtt80-100m | W2 | 11.5 MB/s (0.8%, 1.4%) | 94% | `request_size=16M` | 1.000 | **0.999** | 0.999 | GET 26 → 26 | same wire, link-bound |
| s3 | rtt80-100m | W2 | 11.5 MB/s (0.8%, 1.4%) | 94% | `request_size=32M` | 1.000 | **0.999** | 0.999 | GET 26 → 26 | same wire, link-bound |
| s3 | rtt80-100m | W3 | 1.5 MB/s (0.4%, 0.5%) | 12% | `request_size=16M` | 0.998 | **0.998** | 0.997 | GET 201 → 201 | same wire |
| s3 | rtt80-100m | W3 | 1.5 MB/s (0.4%, 0.5%) | 12% | `request_size=32M` | 0.999 | **0.998** | 0.997 | GET 201 → 201 | same wire |
| s3 | rtt80-100m | W3c | 6.1 MB/s (3.8%, 5.4%) | 54% | `request_size=16M` | 0.994 | **0.972** | 0.965 | GET 198 → 198 | same wire, capped |
| s3 | rtt80-100m | W3c | 6.1 MB/s (3.8%, 5.4%) | 54% | `request_size=32M` | 0.986 | **0.964** | 0.956 | GET 198 → 198 | same wire, capped |
| s3 | rtt20-1g | W1w | 100.5 MB/s (6.0%, 9.7%) | 80% | `default_block_size=8M` | 1.105 | **1.071** | 1.052 | PUT 8 → 34 | capped |
| s3 | rtt20-1g | W1w | 100.5 MB/s (6.0%, 9.7%) | 80% | `default_block_size=16M` | 1.115 | **1.088** | 1.072 | PUT 8 → 18 | capped |
| s3 | rtt20-1g | W1w | 100.5 MB/s (6.0%, 9.7%) | 80% | `default_block_size=32M` | 1.067 | **1.036** | 1.019 | PUT 8 → 10 | capped |
| s3 | rtt80-100m | W1w | 11.7 MB/s (0.1%, 0.1%) | 94% | `default_block_size=8M` | 0.981 | **0.966** | 0.957 | PUT 8 → 34 | link-bound, capped |
| s3 | rtt80-100m | W1w | 11.7 MB/s (0.1%, 0.1%) | 94% | `default_block_size=16M` | 0.447 | **0.392** | 0.360 | PUT 8 → 43 | 25 retries/iter, link-bound, capped |
| s3 | rtt80-100m | W1w | 11.7 MB/s (0.1%, 0.1%) | 94% | `default_block_size=32M` | 1.004 | **1.003** | 1.003 | PUT 8 → 10 | link-bound, capped |
| s3 | rtt20 | W1r | 483.0 MB/s (3.7%, 5.1%) | 0% | `request_size=16M` | 0.954 | **0.935** | 0.928 | GET 17 → 9 | capped |
| s3 | rtt20 | W1r | 483.0 MB/s (3.7%, 5.1%) | 0% | `request_size=32M` | 0.875 | **0.858** | 0.852 | GET 17 → 6 | capped |
| s3 | rtt20 | W1w | 188.5 MB/s (31.2%, 33.1%) | 0% | `default_block_size=8M` | 1.423 | **1.121** | 0.975 | PUT 5 → 18 | capped |
| s3 | rtt20 | W1w | 188.5 MB/s (31.2%, 33.1%) | 0% | `default_block_size=16M` | 1.360 | **1.182** | 1.090 | PUT 5 → 10 | capped |
| s3 | rtt20 | W1w | 188.5 MB/s (31.2%, 33.1%) | 0% | `default_block_size=32M` | 1.218 | **1.005** | 0.899 | PUT 5 → 6 | capped |
| s3 | rtt80 | W1r | 260.0 MB/s (5.6%, 5.8%) | 0% | `request_size=16M` | 0.990 | **0.964** | 0.954 | GET 17 → 9 | capped |
| s3 | rtt80 | W1r | 260.0 MB/s (5.6%, 5.8%) | 0% | `request_size=32M` | 0.944 | **0.931** | 0.926 | GET 17 → 6 | capped |
| s3 | rtt80 | W1w | 160.1 MB/s (17.8%, 6.9%) | 0% | `default_block_size=8M` | 1.248 | **1.181** | 1.143 | PUT 5 → 18 | capped |
| s3 | rtt80 | W1w | 160.1 MB/s (17.8%, 6.9%) | 0% | `default_block_size=16M` | 1.175 | **1.050** | 0.984 | PUT 5 → 10 | capped |
| s3 | rtt80 | W1w | 160.1 MB/s (17.8%, 6.9%) | 0% | `default_block_size=32M` | 1.084 | **0.992** | 0.942 | PUT 5 → 6 | capped |
| gcs | rtt20-1g | W1r | 113.1 MB/s (0.8%, 1.1%) | 90% | `request_size=16M` | 0.997 | **0.994** | 0.992 | GET 17 → 9 | link-bound |
| gcs | rtt20-1g | W1r | 113.1 MB/s (0.8%, 1.1%) | 90% | `request_size=32M` | 0.997 | **0.994** | 0.992 | GET 17 → 6 | link-bound |
| gcs | rtt20-1g | W1w | 29.1 MB/s (5.2%, 3.5%) | 23% | `open.block_size=8M` | 0.902 | **0.884** | 0.877 | PUT 10 → 18 | capped |
| gcs | rtt20-1g | W1w | 29.1 MB/s (5.2%, 3.5%) | 23% | `open.block_size=32M` | 1.323 | **1.247** | 1.219 | PUT 10 → 6 | capped |
| gcs | rtt20-1g | W2 | 109.0 MB/s (0.2%, 0.2%) | 87% | `request_size=16M` | 1.001 | **1.000** | 0.999 | GET 4 → 4 | same wire, link-bound |
| gcs | rtt20-1g | W2 | 109.0 MB/s (0.2%, 0.2%) | 87% | `request_size=32M` | 1.001 | **0.995** | 0.991 | GET 4 → 4 | same wire, link-bound |
| gcs | rtt20-1g | W3 | 5.9 MB/s (0.4%, 0.5%) | 5% | `request_size=16M` | 1.000 | **0.997** | 0.995 | GET 101 → 101 | same wire |
| gcs | rtt20-1g | W3 | 5.9 MB/s (0.4%, 0.5%) | 5% | `request_size=32M` | 1.003 | **1.001** | 0.999 | GET 101 → 101 | same wire |

### Reading

* **Larger ranged GETs (`request_size` 16/32 MiB, "s3fs-like") buy
  nothing in time and only act on W1r.** W2 (4 MiB ranges), W3 and W3c
  (16-256 KiB) are byte-for-byte the same wire: the request size only
  caps a range, it never merges separate ranges or shortens small ones. In
  W1r it halves (16 MiB) or thirds (32 MiB) the GET count (33 → 17 → 10 per
  256 MiB) at the same speed at both reference profiles, which are
  link-bound (lower bounds 0.984-0.998). Where the link is not the limit
  (uncapped `rtt20`/`rtt80`, server-bound on RustFS), larger requests are
  **slower**: 16 MiB 0.954 / 0.990 (lower 0.935 / 0.964), 32 MiB 0.875 /
  0.944 (lower 0.858 / 0.931): fewer, larger GETs mean less parallelism
  inside the 64 → 128 MiB readahead window. The pre-specified candidate
  `request_size=16M` passes the A0c read rule in all 8 reference read
  cells (min lower 0.972, rtt80-100m W3c) but fails "no worse" in the
  uncapped rtt20 W1r cell; its only benefit is GET-count (cost) in W1r.
* **Bytes wasted on random reads are not moved by any size knob.** W2
  fetches 130.1-130.5 MiB for 128 MiB asked (2.1-2.5 MiB), W3 26.4 for
  25.3 MiB (1.1 MiB, 4%), W3c 27.9 for 25.1 MiB (2.8 MiB, 11%, coalescing
  gaps), identical for every candidate. A0c's "fewer bytes wasted on random
  reads" therefore cannot come from `request_size`; it needs the
  coalescing gap / readahead policy (loops 6 and 7 of §4.9).
* **Upload part size (`default_block_size`, today 50 MiB) is the knob that
  matters**, with three different regimes:
  * rtt20-1g (not link-bound, 80%): smaller parts are faster, 16 MiB
    1.115 (lower 1.088), 8 MiB 1.105 (1.071), 32 MiB 1.067 (1.036). A
    256 MiB upload has only 6 parts at 50 MiB, so 10-way concurrency is
    not used. Caveat: the A/A control of this cell came out 1.044 (lower
    1.016): the default arm had 5 slow iterations out of 12 (2.7-3.0 s vs
    2.4-2.6 s), so these ratios are inflated by up to ~4% (relative to the
    A/A arm: 16 MiB ≈ +7%, 32 MiB ≈ +3%).
  * rtt80-100m (link-bound, 94%): 32 MiB 1.004 (lower 1.003), 8 MiB 0.981
    (0.966), and **16 MiB 0.447 (lower 0.392)**: every 16 MiB part timed
    out once and was re-sent (25 retries and 512 MiB sent per 256 MiB
    iteration), see "16 MiB uploads hit the 15 s idle timeout" below.
  * uncapped (server-bound): 8 MiB 1.42 / 1.25, 16 MiB 1.36 / 1.18,
    32 MiB 1.22 / 1.08 at rtt20 / rtt80 (lower bounds 1.12 / 1.18, 1.18 /
    1.05, 1.005 / 0.992), but the A/A noise there is 0.45 / 0.20 per pair
    (RustFS trash purges), so only the ordering is reliable.
  * **Request cost:** PUT-class requests per 256 MiB go from 8 (50 MiB) to
    10 (32 MiB, +25%), 18 (16 MiB, 2.25×) and 34 (8 MiB, 4.25×). Under the
    balanced objective's R_max = defaults × 1.05 (§8.4) only 32 MiB is
    close; 16 and 8 MiB are not.
  * **The only part size that passes "no worse" (lower ≥ 0.95, no errors)
    in every S3 write cell is 32 MiB** (1.036, 1.003, 1.005, 0.992). It is
    an exploratory pick from this grid (adjusted bounds 1.019, 1.003,
    0.899, 0.942: it does *not* pass the adjusted test in the two uncapped
    cells); per decision 12 it must be confirmed in a fresh `--candidate
    default_block_size=32M` sweep, with its netem run, before the default
    may change.
* **GCS** (fake-gcs-server, rtt20-1g; re-run 2026-12-13 with the current
  build, which has the F-a0-017 upload fix and A0c): reads behave as S3
  (link-bound W1r/W2, same-wire W2/W3, fewer GETs with larger requests).
  Uploads are server-bound at 29.1 MB/s (23% of the link; fake-gcs's
  resumable upload takes the chunks serially): 32 MiB chunks 1.323 (lower
  1.247, PUT 10 → 6), 8 MiB 0.902 (lower 0.884). The 8da1285 run had
  26.8 MB/s, 1.352 (lower 1.297) and 0.873 (lower 0.823): same direction,
  within each other's intervals. This favours raising the 16 MiB class default
  for uploads, but it is emulator behaviour; it needs a real-endpoint or at
  least a second-server check before it is used for decision 12.

### Rust/fsf reference (rtt20-1g, `bench/run.py --profile default`, 5 iterations)

| run.py workload | fsfast (Python) | fsf (Rust CLI) | Python / Rust | defaults that differ |
|---|---|---|---|---|
| W1 seq-read (`cat_file` 256 MiB) | 103 MB/s | 115 MB/s | 0.89 | none for reads (8 MiB GETs) |
| W1 seq-read-open (`open` + `read`) | 114 MB/s | - | - | |
| W2 seq-write (256 MiB, 8 MiB writes) | 104 MB/s | 111 MB/s | 0.94 | parts 50 MiB / 10 streams (Python) vs 16 MiB / 16 (Rust) |
| W6 random-read (`cat_ranges`, 500 × 64 KiB) | 37.1 MB/s | 67.5 MB/s | 0.55 | `max_concurrency` 10 (Python, s3fs parity) vs `fsf bench -c 32` |

The Rust upload default (16 MiB parts, 16 streams) is 6-7% faster than
the Python 50 MiB default at 20 ms, consistent with the sweep. The W6 gap is
concurrency, not request size: Python forwards s3fs's `max_concurrency=10`.

### Finding: 16 MiB uploads hit the 15 s idle timeout at 80 ms / 100 Mbit/s

At rtt80-100m every 16 MiB part of a 256 MiB upload failed once with
`waiting for the response: no progress for 15s (read_timeout)` and was
re-sent, doubling the bytes sent and more than doubling the time (median 22.9 s → 57.9 s, ratio 0.447). It
reproduces outside the sweep with the Rust CLI (`fsf cp` of 256 MiB through
`netem.py exec rtt80-100m`, debug log): `-o part_size=16M -o
max_concurrency=10` → 16 errors, 496 MiB written, 43.9 s; **the Rust/CLI
default (16 MiB parts, 16 streams) → 15 errors, 480 MiB written, 41.3 s**;
`part_size=32M` → no error, 22.9 s. 8, 32 and 50 MiB parts were unaffected
in the sweep. The S3 backend's `read_timeout` default is 15 s (idle time
while waiting for the response head, `crates/fsfast-s3/src/options.rs`).

**Cause and fix (F-a0-017, fixed in 19900b0):** not a toxiproxy/TBF
artefact. In-memory request bodies of up to 16 MiB went to reqwest as one
reusable buffer (kept resendable for 307/308), whose upload progress the
idle clock could not see, so `read_timeout` acted as a 15 s deadline for
the whole part: 16 MiB needs more than 1.1 MB/s, and 10-16 streams sharing
100 Mbit/s get 0.8-1.2 MB/s each. Larger parts (32, 50 MiB) were already
sent as tracked 1 MiB slices, hence unaffected. Commit 19900b0
(`fix(http-transport): track upload progress of in-memory bodies up to 16
MiB`) sends every in-memory body of a client that does not follow
redirects (S3) as tracked slices, gives untracked bodies of
redirect-following clients a `len / 64 KiB/s` allowance, and defers the
idle clock after the last handover by the time the last 6 MiB took to drain
(a later review counted only drain-paced time, so a slow body producer
cannot stretch it; a second review found that this cut off a producer a
little faster than a slow link, and the allowance is now the wall-clock tail
time capped at the drain-paced time plus two `read_timeout`s).
Residual: tracked bodies still need roughly 1.1-1.5 MB of drain per
`read_timeout` to show progress (Linux signals the socket writable only
after about a third of the send buffer has drained), i.e. a floor of about
75-100 KB/s per stream at 15 s; see F-a0-017. Re-run with `fsf cp` of 256 MiB under `rtt80-100m`
(release builds): the Rust/CLI default (16 MiB, 16 streams) went from
*failed after 76.0 s with 54 retries* (pre-fix binary, this run) to 22.8 s
with 0 retries; `part_size=16M max_concurrency=10` from 38.3 s / 11 retries
/ 432 MiB sent to 22.9 s / 0 retries; 8, 32 and 50 MiB parts take 22.8-23.0
s with 0 retries (the link's line rate). See
`docs/autotune/findings.md` F-a0-017.

**Sweep re-check with the fixed build (2026-12-12 14:28,
`s3/sweep-20261212T142837Z-s3-w1w-recheck-rtt80`):** the same cell
(rtt80-100m W1w, 256 MiB, Python path, fresh instances) with the release
`_core.abi3.so` built at 14:12 from the tree that contains 19900b0 and the
drain-paced follow-up. The default arm is now the A0c default of 32 MiB
parts. 4 rounds (2 blocks; the pilot already met the ±3% target):

| config | ratio vs default (32 MiB) | lower 90% | PUT / iter | retries / iter | bytes sent / iter | old run (default 50 MiB) |
|---|---|---|---|---|---|---|
| `default_block_size=16M` | 1.003 | 1.003 (n = 2 blocks, df 1: degenerate; ≈ 0.95 with the pooled S3 write σ 0.054, df 16) | 18 | 0 | 256.0 MiB | 0.447 (lower 0.392), 43 PUT, 25 retries, 512 MiB |
| `default_block_size=50M` | 0.996 | **0.994** | 8 | 0 | 256.0 MiB | (was the default arm) |
| `default-aa` | 1.000 | 0.997 | 10 | 0 | 256.0 MiB | 1.000 (0.999) |

Every arm ran at 11.7-11.8 MB/s (93-94% of the 100 Mbit/s link, 22.8-23.0 s
per 256 MiB) with no retry and no error. The bounds rest on 2 blocks
(df 1) whose two ratios agree almost exactly, so the printed lower bounds
are degenerate; read the 16 MiB arm as "no regression, n = 2" (PUT 18,
0 retries and 268,437,136 bytes sent in every round). In the pooled
calibration (docs/BENCHMARKS.md, "Combined noise") this run's A/A cell
(df 1) *replaces* the first pass's rtt80-100m W1w cell (df 4), which is why
that pool's df is 56, not 59. **The 16 MiB part timeout is gone**
in the sweep as well as in the `fsf cp` re-run; at 80 ms / 100 Mbit/s part
sizes 16, 32 and 50 MiB are now equal (link-bound), so the 16 vs 32 MiB
choice rests on the 20 ms and uncapped cells and on the request count
(18 vs 10 PUTs).

## Noise and calibration of the deadband and sample counts

Per-cell figures: CV and IQR/median of the default's iteration throughput;
A/A σ = per-pair equivalent of the block sd of log(A/A ÷ default), its 80%
upper confidence limit and df; rounds for a ±3% CI half-width at 90%.

| target | profile | cell | default thr | CV | IQR/med | rounds (blocks) | A/A σ/pair (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | bytes moved / distinct | contended rounds | load 1m |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| s3 | rtt20-1g | W1r (LB) | 114.4 MB/s | 1.2% | 2.0% | 8 (4) | 0.020 (0.035, 3) | 1.002 (0.991) | 6 | 33 GET | 256.0 / 256.0 MiB | 0/8 | 0.2-2.1 |
| s3 | rtt20-1g | W2 (LB) | 107.0 MB/s | 1.8% | 1.7% | 8 (4) | 0.023 (0.040, 3) | 0.990 (0.977) | 6 | 28 GET | 130.5 / 128.0 MiB | 4/8 | 1.6-2.3 |
| s3 | rtt20-1g | W3 | 5.2 MB/s | 0.8% | 0.6% | 6 (3) | 0.009 (0.020, 2) | 0.999 (0.992) | 6 | 201 GET | 26.4 / 25.3 MiB | 0/6 | 0.3-2.2 |
| s3 | rtt20-1g | W3c (cap) | 34.7 MB/s | 2.3% | 2.5% | 12 (6) | 0.026 (0.038, 5) | 1.001 (0.990) | 8 | 198 GET | 27.9 / 25.1 MiB | 11/12 | 0.2-1.0 |
| s3 | rtt80-100m | W1r (LB) | 11.8 MB/s | 0.3% | 0.5% | 6 (3) | 0.004 (0.009, 2) | 0.999 (0.995) | 4 | 33 GET | 256.0 / 256.0 MiB | 0/6 | 0.0-0.6 |
| s3 | rtt80-100m | W2 (LB) | 11.5 MB/s | 0.8% | 1.4% | 6 (3) | 0.001 (0.003, 2) | 1.000 (0.999) | 4 | 26 GET | 130.1 / 128.0 MiB | 0/6 | 0.2-0.6 |
| s3 | rtt80-100m | W3 | 1.5 MB/s | 0.4% | 0.5% | 6 (3) | 0.003 (0.006, 2) | 0.999 (0.997) | 4 | 201 GET | 26.4 / 25.3 MiB | 0/6 | 0.0-0.2 |
| s3 | rtt80-100m | W3c (cap) | 6.1 MB/s | 3.8% | 5.4% | 12 (6) | 0.047 (0.068, 5) | 0.978 (0.958) | 12 | 198 GET | 27.9 / 25.1 MiB | 0/12 | 0.1-1.2 |
| s3 | rtt20-1g | W1w (cap) | 100.5 MB/s | 6.0% | 9.7% | 12 (6) | 0.064 (0.093, 5) | 1.044 (1.016) | 18 | 8 PUT | sent 256.0 / 256.0 MiB | 12/12 | 0.9-3.7 |
| s3 | rtt20-1g | W4r | 2,311.6 ops/s | 1.5% | 1.4% | 6 (3) | 0.014 (0.030, 2) | 0.996 (0.986) | 6 | 500 GET | 7.8 / 7.8 MiB | 6/6 | 3.3-3.5 |
| s3 | rtt20-1g | W4w (cap) | 1,269.1 ops/s | 9.5% | 13.1% | 12 (6) | 0.072 (0.105, 5) | 1.048 (1.017) | 20 | 500 PUT | sent 7.8 / 7.8 MiB | 12/12 | 2.9-4.5 |
| s3 | rtt20-1g | W5 (cap) | 9.2 ops/s | 3.3% | 3.7% | 12 (6) | 0.066 (0.096, 5) | 1.009 (0.981) | 18 | 4 LIST | resp 783 KiB | 0/12 | 4.2-4.6 |
| s3 | rtt20-1g | W5d | 6.4 ops/s | 1.6% | 2.7% | 6 (3) | 0.010 (0.021, 2) | 1.018 (1.011) | 6 | 1 GET + 79 LIST | resp 1221 KiB | 0/6 | 3.7-4.2 |
| s3 | rtt20-1g | W6 | 34.7 ops/s | 0.4% | 0.7% | 6 (3) | 0.002 (0.005, 2) | 1.001 (0.999) | 4 | 500 GET + 125 LIST | resp 43 KiB | 0/6 | 0.4-3.4 |
| s3 | rtt80-100m | W1w (LB, cap) | 11.7 MB/s | 0.1% | 0.1% | 10 (5) | 0.002 (0.004, 4) | 1.000 (0.999) | 4 | 8 PUT | sent 256.0 / 256.0 MiB | 0/10 | 0.6-1.2 |
| s3 | rtt80-100m | W4r | 578.7 ops/s | 1.0% | 1.2% | 6 (3) | 0.020 (0.042, 2) | 1.007 (0.992) | 6 | 500 GET | 7.8 / 7.8 MiB | 0/6 | 0.6-1.3 |
| s3 | rtt80-100m | W4w | 553.7 ops/s | 0.9% | 1.0% | 6 (3) | 0.004 (0.009, 2) | 1.006 (1.003) | 4 | 500 PUT | sent 7.8 / 7.8 MiB | 6/6 | 1.1-2.0 |
| s3 | rtt80-100m | W5 | 4.1 ops/s | 3.1% | 3.0% | 6 (3) | 0.013 (0.027, 2) | 1.009 (0.999) | 6 | 4 LIST | resp 783 KiB | 0/6 | 1.9-2.1 |
| s3 | rtt80-100m | W5d | 3.6 ops/s | 0.5% | 0.4% | 6 (3) | 0.003 (0.007, 2) | 1.000 (0.997) | 4 | 1 GET + 27 LIST | resp 1200 KiB | 0/6 | 1.5-1.9 |
| s3 | rtt80-100m | W6 | 9.6 ops/s | 0.3% | 0.3% | 6 (3) | 0.004 (0.009, 2) | 1.000 (0.997) | 4 | 250 GET + 62 LIST | resp 21 KiB | 0/6 | 0.0-1.5 |
| s3 | rtt20 | W1r (cap) | 483.0 MB/s | 3.7% | 5.1% | 12 (6) | 0.033 (0.048, 5) | 0.985 (0.971) | 8 | 17 GET | 128.0 / 128.0 MiB | 12/12 | 0.1-1.7 |
| s3 | rtt20 | W1w (cap) | 188.5 MB/s | 31.2% | 33.1% | 12 (6) | 0.454 (0.664, 5) | 0.887 (0.731) | 644 | 5 PUT | sent 128.0 / 128.0 MiB | 12/12 | 1.7-3.3 |
| s3 | rtt80 | W1r (cap) | 260.0 MB/s | 5.6% | 5.8% | 12 (6) | 0.074 (0.108, 5) | 1.013 (0.982) | 22 | 17 GET | 128.0 / 128.0 MiB | 12/12 | 1.9-3.8 |
| s3 | rtt80 | W1w (cap) | 160.1 MB/s | 17.8% | 6.9% | 12 (6) | 0.195 (0.285, 5) | 1.034 (0.952) | 122 | 5 PUT | sent 128.0 / 128.0 MiB | 12/12 | 2.6-3.8 |
| gcs | rtt20-1g | W1r (LB) | 113.1 MB/s | 0.8% | 1.1% | 6 (3) | 0.017 (0.037, 2) | 0.999 (0.985) | 6 | 17 GET | 128.0 / 128.0 MiB | 0/6 | 0.1-0.3 |
| gcs | rtt20-1g | W1w (cap) | 29.1 MB/s | 5.2% | 3.5% | 10 (5) | 0.077 (0.120, 4) | 0.996 (0.959) | 24 | 10 PUT | sent 128.0 / 128.0 MiB | 0/10 | 0.5-1.6 |
| gcs | rtt20-1g | W2 (LB) | 109.0 MB/s | 0.2% | 0.2% | 6 (3) | 0.006 (0.012, 2) | 1.000 (0.996) | 4 | 4 GET | 128.0 / 128.0 MiB | 0/6 | 1.2-1.5 |
| gcs | rtt20-1g | W3 | 5.9 MB/s | 0.4% | 0.5% | 6 (3) | 0.004 (0.009, 2) | 1.001 (0.998) | 4 | 101 GET | 13.5 / 12.7 MiB | 0/6 | 0.4-1.2 |

Calibration (pooled A/A per-pair σ, df-weighted):

| pool | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|
| s3 reference profiles (all cells) | 0.0384 | 59 | 0.0418 | 6.6 / 2.3 / 1.14% | 1.24% | 4 / 5 | 5 / 6 |
| s3 reference, not link-bound | 0.0432 | 45 | 0.0477 | 7.5 / 2.6 / 1.29% | 1.43% | 6 / 7 | 7 / 8 |
| s3 reference, reads + metadata (no W1w/W4w) | 0.0308 | 43 | 0.0341 | 5.3 / 1.8 / 0.92% | 1.02% | 3 / 4 | 4 / 4 |
| s3 reference, writes (W1w, W4w) | 0.0537 | 16 | 0.0644 | 9.8 / 3.4 / 1.67% | 2.01% | 9 / 12 | 11 / 15 |
| s3 rtt20-1g | 0.0469 | 34 | 0.0527 | 8.3 / 2.8 / 1.41% | 1.59% | 6 / 8 | 8 / 10 |
| s3 rtt80-100m | 0.0220 | 25 | 0.0253 | 3.8 / 1.3 / 0.67% | 0.77% | 2 / 2 | 2 / 3 |
| s3 uncapped W1 (server-bound, exploratory) | 0.2505 | 20 | 0.2934 | 54.0 / 16.5 / 7.94% | 9.36% | 177 / 242 | 214 / 294 |
| gcs rtt20-1g (4 cells, 2026-12-13 re-run) | 0.0493 | 10 | 0.0628 | 9.4 / 3.2 / 1.59% | 2.03% | 8 / 12 | 10 / 15 |

Derived calibration (§13 decision 10; formulas in docs/autotune/sweep.md,
"Noise and calibration"; σ per whole iteration of 0.2-26 s):

* **Deadband.** The tuner's 5% guess stands at iteration granularity: the
  deadband a null comparison averaged over 32 pairs crosses with ≤ 5%
  probability is 1.1% for the pooled S3 reference cells (σ 0.038, df 59;
  1.2% at the upper limit), 1.7-2.0% for writes, and 3.8% in the noisiest
  cell (rtt20-1g W4w at its upper σ 0.105). A single-pair decision would
  need 6.6% (pooled) to 15.6% (W4w).
* **Sample counts.** Pairs to detect a real 5% gain with 80% power at 5%:
  4-5 pooled, 9-12 for writes, 16-19 in the noisiest cells at their point
  σ and 29-40 at their upper limit (rtt20-1g W4w, W5, W1w). **32 samples
  cover every reference cell at its point σ and all but the worst one at
  its upper limit; 40 would cover all.**
* **Rounds for ±3%** (planning sweeps): 4-8 rounds for most cells, 12 for
  rtt80-100m W3c, 18-20 for rtt20-1g W1w/W4w/W5 (write and listing cells
  at 20 ms are where RustFS's own CPU work and trash purges show).
* **Sub-epochs are noisier.** These σ are for whole iterations; a tuner
  sub-epoch of 1/k of an iteration has roughly √k × σ. At k = 4 the worst
  cell's 32-sample deadband becomes ≈ 7.6%, above the 5% guess. Fix the
  final numbers from A1a's per-sub-epoch samples; until then, use 5% / 32
  for reads and metadata and 5% / 40 (or a per-cell deadband from the
  measured σ) for writes.
* **A/A sanity:** 4 of 28 A/A controls had a lower bound above 1
  (rtt20-1g W1w 1.016, W4w 1.017, W5d 1.011; rtt80-100m W4w 1.003), about
  what a 90% one-sided bound gives by chance (≈ 2.8 expected), but three of
  them are rtt20-1g write/listing cells, which is where to look first if
  the default arm turns out to be systematically disadvantaged. No A/A
  control of the 20 S3 reference cells fell below 0.95 (lowest 0.958,
  rtt80-100m W3c); the server-bound uncapped W1w (0.731) did (gcs W1w
  was 0.927 in the 8da1285 run; 0.959 in the 2026-12-13 re-run). The `errors` in W5d/W6 request counts are the intended
  404s for missing keys.
* **Azure W5/W5d `errors` (second pass, `azure/`) are benign 404 probes**
  (explained 2026-12-12). W5 reports 2 errors per iteration and W5d 76
  (rtt20-1g, fanout 8) / 24 (rtt80-100m, fanout 4); each equals the cell's
  GET count. The Azure backend answers `ls` and `find` of a path below a
  container with a LIST and, concurrently, a HEAD of the path itself, so a
  file path costs one round trip (`crates/fsfast-azure/src/ops.rs`,
  `ls_impl`/`find_impl`). For a directory (no blob of that name) the HEAD
  is a 404, counted in `errors`: one per `ls`/`find` call. W5 = `ls` +
  `find` = 2; W5d = `walk`'s `ls` of 1 + f + f² directories (73 / 21) plus
  `find`, `glob` and `du` = 76 / 24. Live on Azurite (`stats()` deltas):
  `ls`/`find` of a directory 2 requests, 1 error; `ls` of a file 2, 0;
  `ls` of a container 1, 0. No retries, no iteration failed, `errors`
  drives nothing (AIMD reacts to throttles). S3/GCS list a directory
  without the probe, hence no errors there. Cost note, not a defect: the
  HEAD is a billable read per listing, and Azure `walk` lists each
  directory (152 requests per W5d iteration at fanout 8, GCS 3); see
  docs/autotune/findings.md ("Fix-stage triage verdicts").


## Re-runs with the current build (2026-12-13)

Release `_core.abi3.so` built 2026-12-13 00:16 from the working tree on
b80aad0 plus the W4r small-file fixes (no Rust source newer than it); no
cargo/rustc/maturin process at the start of any run; 1-minute load at the
starts 0.1-0.5; toxiproxy on netem slot 2.

* **GCS rtt20-1g W1r/W1w/W2/W3** (`gcs/sweep-20261213T004451Z-gcs-rtt20`,
  same arguments as the 8da1285 document it replaces, 7.0 min): the
  rows above and `gcs/summary.md` now come from it, and
  `baseline-summary.json` was regenerated with it (the five S3 documents
  unchanged). Defaults: W1r 113.1 MB/s (was 112.5), W1w 29.1 (26.8), W2
  109.0 (108.4), W3 5.9 (5.8). Upload chunk 32 MiB 1.323 (lower **1.247**),
  8 MiB 0.902 (**0.884**); `request_size` 16/32 MiB on reads within
  0.994-1.001. A/A σ of W1w fell from 0.118 to 0.077 (lower bound of the
  A/A ratio 0.927 → 0.959), so the GCS pool is now σ 0.037 (df 48; was
  0.045). Network check passed in all four cells (min TTFB 21.8-22.5 ms;
  W1w 229 ms).
* **SMB W1w network check with the F-a0-018 fix** (`smb/sweep-20261213T005148Z-
  smb-w1w-recheck-rtt20`, `...005217Z-smb-w1w-recheck-rtt80`, default +
  A/A, 6 rounds each, noise-pass scale 128 / 64 MiB): **passes in both** —
  min per-op median write TTFB 285.7 ms against a 16 ms floor at 20 ms and
  2,679.7 ms against 64 ms at 80 ms (before the fix: 17.1 ms and 179.7 ms,
  i.e. about one 2 MiB chunk's transmission time). The latency is now
  measured from the send, so it contains the RTT; at these values it is
  dominated by the WRITE's wait behind the ~15 other 2 MiB WRITEs in flight
  on the capped link (15 × 2 MiB at 125 MB/s ≈ 252 ms, at 12.5 MB/s ≈
  2.5 s, plus the RTT), so the check shows that the profile and its rate
  cap were in effect, not the RTT alone. Throughput 112.2 MB/s (90% of the
  link) and 11.4 MB/s (91%), A/A 0.994 (lower 0.979) and 0.996 (0.984), σ
  0.019 / 0.015. These replace the second pass's SMB W1w noise rows in
  `smb/summary.md` (SMB pool σ 0.026 → 0.017; all-backend pool 0.040 →
  0.037, `calibration-all-backends.json`).
* **S3 W4r at 200 files** (comparable with the other backends): 1,915
  files/s at rtt20-1g and 471 at rtt80-100m (W4w 1,513 / 380), from the
  after arm of the small-file before/after run below; the 500-file
  first-pass values above (2,312 / 579) stay as they were.
* **Small-file before/after** for all five backends:
  `bench/results/small-file/README.md`.
