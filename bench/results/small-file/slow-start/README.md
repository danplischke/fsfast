# AIMD slow start (2026-12-13)

Paired before/after of the shared per-host AIMD limiter's slow start
(`crates/fsfast-engine/src/sm/window.rs`, `aimd.rs`;
`HttpConfig::aimd_slow_start_threshold`, default 64, in
`crates/fsfast-http-transport`). Until the first throttle or timeout, and
while the limit is below the threshold, every utilized success adds one
(the limit doubles per window); from the threshold on, growth is additive
as before. `max_connections_per_host` (an explicit `limit_per_host`) is
never passed.

Builds: both release `_core` builds come from the same tree (the working
tree over ceb2b8c, including other tracks' uncommitted changes); they
differ only in the transport default `aimd_slow_start_threshold`: 0 (no
slow start; the window code is the old additive one, checked by
`sm::equivalence::aimd_window_matches_old`) for **before**, 64 for
**after** (sha1 `295a15e9…` / `1054b6a0…`, recorded in the logs).

## HTTPFileSystem (start 16, maximum 64)

`driver.py`: a local threaded HTTP/1.1 server (`server.py`, 16 KiB
bodies) behind toxiproxy (slot 3, the profile's rate and delay; the
server is added as a proxied service on the fly), `client.py` inside the
namespace: a fresh `HTTPFileSystem` per iteration, one `info()` warm-up,
then `cat()` of 200 URLs (fsspec batch: all 200 in flight, so the per-host
limit is the bound). Blocks of before/after/after/before, one untimed pad
iteration per process, 8 blocks.

| profile | before files/s | after files/s | ratio (median of 8 blocks) | min-max | limit at the end before → after |
|---|---|---|---|---|---|
| rtt80-100m | 220 | 424 | 1.927 | 1.916-1.935 | 25 → 64 |
| rtt20-1g | 314 | 806 | 2.569 | 2.520-2.606 | 25 → 64 |

(`http-rtt80-100m.log`, `http-rtt20-1g.log`.) Before, 200 requests grow
the limit additively from 16 to 25; after, it reaches 64 in about 3 round
trips. At 20 ms the Python test server limits the after side (it serves
~1,400 files/s on loopback).

## S3 (start 64, maximum 256): why the threshold exists

The first version slow-started up to the maximum. `ab_sweep.py` (the
small-file A/B harness, `--target s3 -w W4r,W4w --scale-set w4_files=200`)
showed it hurts S3 at 80 ms / 100 Mbit/s
(`sweep-20261213T023541Z-ab-s3-slowstart.md`):

| profile | cell | ratio | lower 90% | A/A (lower) | limit at the end, before → after (both start at 64) |
|---|---|---|---|---|---|
| rtt20-1g | W4r | 1.207 | 1.190 | 1.016 (1.001) | |
| rtt20-1g | W4w | 1.013 | 0.983 | 1.017 (0.965) | |
| rtt80-100m | W4r | **0.714** | **0.683** | 1.013 (0.994) | 66 → 233 |
| rtt80-100m | W4w | 0.983 | 0.960 | 0.996 (0.968) | |

No throttle, retry or error in any iteration: the limit doubled from its
start of 64 to ~233 (before: additive, 64 → 66), all 200 GETs went out at
once, and the 100 Mbit/s bottleneck (25 ms queue) took 0.54 s instead of
0.40 s (medians; link use 65% → 49%). The limiter has
no loss or queueing signal (only 429/503 and timeouts; `latency_aimd` is
off), so nothing stops exponential growth into a saturated link. Hence
TCP's ssthresh: slow start only up to 64, the limit S3/GCS/Azure already
start at and were measured with (`../README.md`).

With the threshold (`sweep-20261213T024602Z-ab-s3-slowstart-threshold.md`)
S3 is unchanged, as it should be (it starts at 64):

| profile | cell | ratio | lower 90% | A/A (lower) |
|---|---|---|---|---|
| rtt20-1g | W4r | 1.027 | 1.014 | 1.009 (0.989) |
| rtt20-1g | W4w | 1.018 | 1.002 | 1.012 (0.995) |
| rtt80-100m | W4r | 0.998 | 0.993 | 0.987 (0.978) |
| rtt80-100m | W4w | 1.009 | 0.967 | 0.995 (0.962) |

Both builds run the same code path here: S3 starts at 64 = the
threshold, so `in_slow_start()` is false from the first request and the
window is additive in both. The ratios above are therefore a control, and
the two lower bounds above 1 at rtt20-1g are a **false positive**: every
round of those cells was CPU-contended (W4r 12/12, W4w 16/16; rtt80-100m
W4w 16/16), and the first run (`...023541Z`) had 10/16 contended rounds at
rtt80-100m W4r too.

Re-run of S3 rtt20-1g after the review, nothing else running (load
average 0.1-0.2 before every round,
`sweep-20261213T040209Z-ab-s3-slowstart-threshold-rtt20-clean.*`, same two
builds): W4r 0.993 (lower 0.983; A/A 0.994, lower 0.981), W4w 1.000
(lower 0.969; A/A 0.999, lower 0.978); 0 errors, network check passes
(min TTFB 23.4 / 28.5 ms). Neutral, as the identical path predicts. Its
rounds are still flagged contended (16/16 each, PSI cpu "some" 0.19-0.31
of the wall time): at ~2,000 requests/s the RustFS container and toxiproxy
keep 1.2-2.0 of the 4 cores busy, so the contention is the workload's own
and an unflagged S3 rtt20-1g W4 cell cannot be had on this machine. The
rtt80-100m S3 cells are covered by the uncontended re-measurement in
`../../slow-start/` (`sweep-20261213T032054Z-ab-s3`).

GCS and Azure start at their maximum (64), so slow start never applies to
them. The unthresholded HTTP runs (`http-*-unthresholded.log`) are
identical to the final ones because HTTP's maximum is the threshold.

## Reproduce

    eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
    # BEFORE/AFTER: dirs with python/fsfast + a release _core.abi3.so each
    .venv/bin/python bench/results/small-file/slow-start/driver.py rtt80-100m BEFORE AFTER 8 200 3
    PYTHONPATH=AFTER .venv/bin/python bench/results/small-file/ab_sweep.py --before-path BEFORE \
        --target s3 --profiles rtt20-1g,rtt80-100m -w W4r,W4w --scale-set w4_files=200 \
        --scale-set size=8M --max-rounds 16 --net-slot 2 --budget 20 --out DIR --label ab-s3

Load: another track's release build overlapped the first S3 run (load
4.6-5.9 at rtt80; its A/A controls stayed within 1.4%); the final runs ran
at load 0.8-3.5. Contended rounds (sweep.py's PSI flag): `023541Z` rtt20-1g
W4r 10/10, W4w 16/16, rtt80-100m W4r 10/16, W4w 16/16; `024602Z` rtt20-1g
W4r 12/12, W4w 16/16, rtt80-100m W4w 16/16; `040209Z` 16/16 in both cells
(see above).
