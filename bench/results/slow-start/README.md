# Slow start and TTFB: re-measurement against ceb2b8c (2026-12-13)

Two checks of the uncommitted tree over ceb2b8c (AIMD slow start in the
shared limiter with threshold 64 in the HTTP transport, F-a0-022 TTFB
recording for SFTP and SMB metadata compounds, F-a0-023 SMB read budget):

1. **A/B, current build ÷ ceb2b8c**, for every cell where the slow start
   can act (HTTPFileSystem: start 16, maximum 64) and the controls where
   it must not (S3 starts at the threshold; S3, GCS and Azure with an
   explicit `limit_per_host` below the start).
2. **Network check** of the SMB and SFTP metadata cells (W5, W5d, W6) and
   SFTP W1r with the current build: every iteration's smallest per-op
   median TTFB must be ≥ 0.8 × RTT (docs/autotune/sweep.md, F7).

Everything is in `summary-table.md` / `summary.json` (`summarize.py`).

## Builds

* **after**: `maturin develop --release` of the working tree (ceb2b8c plus
  the uncommitted slow-start, TTFB and SMB read-budget changes, and other
  tracks' uncommitted edits), `python/fsfast/_core.abi3.so`, sha1
  `ac01d056…`, built 03:05 UTC.
* **before**: release wheel built from a clean `git worktree` of ceb2b8c
  (separate target directory), its `python/fsfast` plus that
  `_core.abi3.so` (sha1 `be88d85d…`), loaded via `PYTHONPATH` by the
  before worker only. The Python package is identical in both (no diff
  under `python/fsfast` since ceb2b8c).
* No cargo, rustc or maturin process ran during any measurement; the
  1-minute load at the run starts was 0.0-1.5, and no round of any cell was
  CPU-contended (PSI < 0.10).

## Method

* **A/B harness:** `http_ab.py` = `../small-file/ab_sweep.py` (two sweep
  workers per profile: `default` and the A/A control `default-aa` on the
  before build, `build=after` on the after build; every ratio is
  after ÷ before, paired in blocks of two mirrored rounds with an untimed
  pad; one-sided 90% t bounds) plus the pieces `bench/sweep.py` lacks for
  the `http` target (this machine has no nginx):
  * `http_server.py`: threaded static file server with single-range GETs
    (`sendfile`) on host 127.0.0.1:18090, documents in
    `/dev/shm/fsfast-slowstart-http`;
  * that server added to the netem slot as one more toxiproxy service
    (`http = [18090, 48090]`), so the profile's delay and rate cap apply;
  * `http_worker.py`: runs the unchanged sweep worker with the document
    directory for setup writes, removes it on exit, and with
    `FSFAST_AB_EXTRA_OPTS` (JSON) adds storage options to every
    filesystem of **both** builds (the `limit_per_host=32` cells).
* **Settings:** toxiproxy, netem slot 4, `--instances fresh` (a new
  filesystem per iteration warmed by one `exists(root)`, so each iteration
  starts from the limiter's initial state), pilot 6, at most 16 rounds, CI
  target ±3%. Scale: W4r 200 × 16 KiB; W1r and S3 W1w 64 MiB (instead of
  256 MiB, to fit the time budget at 100 Mbit/s); W2 32 non-overlapping
  1 MiB ranges of the 64 MiB object, as one `cat_ranges` (default) and as
  32 threads of `cat_file` (`w2threads`).
* **Network check:** plain `bench/sweep.py` (default + A/A only) with the
  current build, as the Task B run: `-w W5,W5d,W6 --scale-set w6_ops=200
  --pilot 4 --max-rounds 4`, SFTP also W1r at 64 MiB.
* **Wall:** 03:09-03:46 UTC, 37 min for all runs, 33 min of it measuring (HTTP 5.6 min,
  HTTP W2 threads 1.5, HTTP `limit_per_host=32` 0.7, S3 3.4, S3/GCS/Azure
  `limit_per_host=32` 0.4 each, SMB check 8.1, SFTP check 12.7). Nothing
  asked for was dropped; the GCS and Azure ceiling cells and the HTTP W2
  thread variant were added.

## Results: A/B (current ÷ ceb2b8c)

| run | profile | cell | before | after | ratio | lower 90% | A/A ratio (lower) | AIMD limit at end, before → after | requests (both) | rounds |
|---|---|---|---|---|---|---|---|---|---|---|
| HTTP | rtt20-1g | W4r | 308 files/s | 781 files/s | 2.531 | **2.499** | 1.004 (0.991) | 25 → 64 | 200 GET | 6 |
| HTTP | rtt80-100m | W4r | 218 files/s | 423 files/s | 1.939 | **1.935** | 1.001 (0.995) | 25 → 64 | 200 GET | 6 |
| HTTP | rtt20-1g | W2 (`cat_ranges`) | 81.8 MB/s | 81.6 MB/s | 0.996 | **0.991** | 0.997 (0.996) | 16 → 20 | 13 GET | 6 |
| HTTP | rtt80-100m | W2 (`cat_ranges`) | 9.0 MB/s | 9.0 MB/s | 1.000 | **0.999** | 0.999 (0.999) | 16 → 20 | 13 GET | 6 |
| HTTP | rtt20-1g | W2 (32 threads) | 110.4 MB/s | 111.7 MB/s | 1.010 | **1.007** | 1.005 (0.997) | 17 → 41 | 32 GET | 6 |
| HTTP | rtt80-100m | W2 (32 threads) | 11.6 MB/s | 11.6 MB/s | 1.000 | **1.000** | 1.000 (1.000) | 17 → 41 | 32 GET | 6 |
| HTTP | rtt20-1g | W1r | 107.0 MB/s | 107.4 MB/s | 1.007 | **1.003** | 1.001 (0.996) | 16 → 17 | 14 GET | 6 |
| HTTP | rtt80-100m | W1r | 11.6 MB/s | 11.5 MB/s | 0.998 | **0.990** | 0.996 (0.986) | 16 → 17 | 14 GET | 6 |
| HTTP `limit_per_host=32` | rtt20-1g | W4r | 310 files/s | 469 files/s | 1.515 | **1.502** | 0.999 (0.994) | 25 → 32 | 200 GET | 6 |
| HTTP `limit_per_host=32` | rtt80-100m | W4r | 217 files/s | 325 files/s | 1.499 | **1.489** | 1.007 (1.000) | 25 → 32 | 200 GET | 6 |
| S3 | rtt80-100m | W4r | 467 files/s | 466 files/s | 1.003 | **0.991** | 1.003 (0.997) | 66 → 66 | 200 GET | 16 |
| S3 | rtt80-100m | W1w | 11.2 MB/s | 11.2 MB/s | 0.999 | **0.998** | 1.000 (0.999) | 64 → 64 | 4 PUT | 6 |
| S3 `limit_per_host=32` | rtt80-100m | W4r | 343 files/s | 341 files/s | 0.996 | **0.996** | 0.999 (0.996) | 32 → 32 | 200 GET | 6 |
| GCS `limit_per_host=32` | rtt80-100m | W4r | 345 files/s | 345 files/s | 0.999 | **0.996** | 1.001 (1.000) | 32 → 32 | 200 GET | 6 |
| Azure `limit_per_host=32` | rtt80-100m | W4r | 327 files/s | 327 files/s | 1.002 | **0.994** | 1.002 (0.989) | 32 → 32 | 200 GET | 6 |

"AIMD limit at end" is the median over iterations of the host limit after
the timed call (`endpoint_limit_after`); requests per iteration are equal
in both builds in every cell. No iteration failed; every A/B cell also
passed the network check.

* **HTTP small files:** ×2.53 at 20 ms (lower 2.50) and ×1.94 at 80 ms
  (lower 1.94), the same as the Task A measurement with its own harness
  (×2.57, ×1.93). The limit reaches the threshold/maximum 64 in every
  iteration instead of 25. At 20 ms the after side is probably bounded by
  the single-process Python test server (Task A measured ~1,400 files/s
  for it on loopback), so 781 files/s is a lower bound for a real server.
* **HTTP large reads are unchanged:** `cat_ranges` coalesces the 32
  ranges into 13 GETs and W1r issues 14, never more than the starting 16
  in flight, so slow start has nothing to do (the limit grows a little
  in both builds); with 32 concurrent `cat_file` calls the limit reaches
  41 instead of 17 but the cell is link-bound (88-93%): 1.010 (lower
  1.007) and 1.000.
* **Explicit ceilings hold** (PLAN §4.9, owner decision 8):
  `limit_per_host=32` on HTTP stops at exactly 32 in every iteration (min
  = max = 32 across all after iterations), and still gains ×1.50 because
  the start is 16. S3, GCS and Azure with `limit_per_host=32` start at
  32 = their maximum, so slow start never applies: 0.996-1.002 (lower
  bounds 0.994-0.996), limit 32 in both builds.
* **S3 defaults unchanged at 80 ms / 100 Mbit/s** (start 64 = threshold):
  W4r 1.003 (lower 0.991, 16 rounds), W1w 0.999 (lower 0.998,
  link-bound); limit 66 / 64 in both builds. The 29% loss of the
  unthresholded version (`../small-file/slow-start/`) does not occur.

## Results: network check (current build)

| target | profile | cell | floor (0.8 × RTT) | min per-op median TTFB | iterations below | check | A/A ratio (lower) |
|---|---|---|---|---|---|---|---|
| SMB | rtt20-1g | W5 / W5d / W6 | 16 ms | 21.0 / 21.4 / 22.4 ms | 0 | pass | 0.998-1.001 (≥ 0.992) |
| SMB | rtt80-100m | W5 / W5d / W6 | 64 ms | 81.2 / 81.2 / 81.1 ms | 0 | pass | 1.000-1.002 (≥ 0.997) |
| SFTP | rtt20-1g | W5 / W5d / W6 / W1r | 16 ms | 21.1 / 21.3 / 21.9 / 21.0 ms | 0 | pass | 0.999-1.010 (≥ 0.989) |
| SFTP | rtt80-100m | W5 / W5d / W6 / W1r | 64 ms | 81.1 / 80.8 / 80.9 / 81.1 ms | 0 | pass | 1.000-1.003 (≥ 0.994) |

All 14 cells pass with real TTFB samples (before F-a0-022 SFTP recorded
none and SMB metadata none, so these checks could only fail for missing
evidence). The minima sit 1-2 ms above the profile RTT at both profiles.
SFTP W1r, not covered by the Task B run, records its READs' TTFB (81.1 ms
at 80 ms, at 11.1 MB/s, link-bound). No iteration failed.

## Files

* `sweep-20261213T030922Z-ab-http.*`: HTTP W4r/W2/W1r, both profiles.
* `sweep-20261213T031836Z-ab-http-w2threads.*`: HTTP W2 with 32 threads.
* `sweep-20261213T032009Z-ab-http-lph32.*`: HTTP W4r, `limit_per_host=32`.
* `sweep-20261213T032054Z-ab-s3.*`: S3 W4r/W1w at rtt80-100m.
* `sweep-*-ab-{s3,gcs,azure}-lph32.*`: the explicit-ceiling controls.
* `sweep-20261213T032443Z-netcheck-smb.*`, `sweep-20261213T033250Z-netcheck-sftp.*`.
* `http_ab.py`, `http_worker.py`, `http_server.py`: the harness;
  `summarize.py`: the tables.

## Reproduce

    eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
    # BEFORE: python/fsfast of ceb2b8c + its release _core.abi3.so
    git worktree add --detach /tmp/wt ceb2b8c
    (cd /tmp/wt && CARGO_TARGET_DIR=/tmp/wt-target maturin build --release -o /tmp/whl)
    mkdir -p BEFORE && cp -r /tmp/wt/python/fsfast BEFORE/ && \
        unzip -j /tmp/whl/*.whl 'fsfast/_core.abi3.so' -d BEFORE/fsfast/
    .venv/bin/python bench/results/slow-start/http_ab.py --before-path BEFORE \
        --target http --profiles rtt20-1g,rtt80-100m -w W4r,W2,W1r \
        --scale-set w4_files=200 --scale-set size=64M --scale-set w2_range=1M \
        --scale-set w2_ranges=32 --max-rounds 16 --net-slot 4 --budget 25 \
        --out bench/results/slow-start --label ab-http
    # explicit ceiling (both builds): FSFAST_AB_EXTRA_OPTS='{"limit_per_host": 32}' ...
    .venv/bin/python bench/sweep.py --target sftp --profiles rtt20-1g,rtt80-100m \
        -w W5,W5d,W6,W1r --scale-set w6_ops=200 --scale-set size=64M --pilot 4 \
        --max-rounds 4 --net-slot 4 --budget 20 --out bench/results/slow-start \
        --label netcheck-sftp
