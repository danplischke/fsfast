# Sweep 20261212T154804Z (sftp-noise-rtt80)

target `sftp`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 1038 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.0-0.3; 6.95 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 6.093 | 11.0 MB/s | 1.000 |  |  |  | 3 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 2.97 |  |
| default-aa (same wire) | 6.089 | 11.0 MB/s | 1.001 | 0.998 ✓ | 0.998 | 0.4% | 3 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 2.9 | 0.99 |

A/A noise: sd(log ratio) 0.0030 per pair (df 2, 80% upper limit 0.0064), A/A ratio 1.001 (lower 0.998); deadband for 5% false changes (t, df 2): 0.9% (1 pair), 0.3% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 93% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.2-0.4; 6.94 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.778 | 11.6 MB/s | 1.000 |  |  |  | 3 | 0.0 | 259.0 | 0.0 | 0.0 | 1.00 |  |  | 93% | 2.27 |  |
| default-aa (same wire) | 5.781 | 11.6 MB/s | 0.998 | 0.997 ✓ | 0.997 | 0.2% | 3 | 0.0 | 259.0 | 0.0 | 0.0 | 1.00 |  |  | 93% | 2.21 | 0.98 |

A/A noise: sd(log ratio) 0.0014 per pair (df 2, 80% upper limit 0.0030), A/A ratio 0.998 (lower 0.997); deadband for 5% false changes (t, df 2): 0.4% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 91% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.2-0.5; 6.78 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.891 | 11.4 MB/s | 1.000 |  |  |  | 3 | 16.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 91% | 4.04 |  |
| default-aa (same wire) | 5.893 | 11.4 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.0% | 3 | 16.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 91% | 4.14 | 1.02 |

A/A noise: sd(log ratio) 0.0004 per pair (df 2, 80% upper limit 0.0008), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.1% (1 pair), 0.0% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.1-0.4; 5.33 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.448 | 1.5 MB/s | 1.000 |  |  |  | 3 | 50.0 | 1.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 5.74 |  |
| default-aa (same wire) | 4.45 | 1.5 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 50.0 | 1.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 5.76 | 1.01 |

A/A noise: sd(log ratio) 0.0008 per pair (df 2, 80% upper limit 0.0016), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.1-0.3; 2.35 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.454 | 4.5 MB/s | 1.000 |  |  |  | 3 | 44.5 | 2.0 | 0.0 | 0.0 | 1.06 | 0.4 |  | 39% | 4.8 |  |
| default-aa (same wire) | 1.455 | 4.5 MB/s | 0.999 | 0.997 ✓ | 0.997 | 0.3% | 3 | 44.5 | 2.0 | 0.0 | 0.0 | 1.06 | 0.4 |  | 39% | 4.86 | 1.00 |

A/A noise: sd(log ratio) 0.0024 per pair (df 2, 80% upper limit 0.0052), A/A ratio 0.999 (lower 0.997); deadband for 5% false changes (t, df 2): 0.7% (1 pair), 0.3% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.1-0.4; 2.62 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.739 | 115.0 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.321 |  |
| default-aa (same wire) | 1.732 | 115.5 ops/s | 1.002 | 1.002 ✓ | 1.002 | 0.1% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.338 | 1.04 |

A/A noise: sd(log ratio) 0.0010 per pair (df 2, 80% upper limit 0.0021), A/A ratio 1.002 (lower 1.002); deadband for 5% false changes (t, df 2): 0.3% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.2-0.4; 2.54 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.154 | 173.4 ops/s | 1.000 |  |  |  | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.185 |  |
| default-aa (same wire) | 1.16 | 172.4 ops/s | 0.995 | 0.991 ✓ | 0.991 | 0.6% | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.187 | 0.99 |

A/A noise: sd(log ratio) 0.0049 per pair (df 2, 80% upper limit 0.0104), A/A ratio 0.995 (lower 0.991); deadband for 5% false changes (t, df 2): 1.4% (1 pair), 0.5% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.1-0.2; 1.63 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.7509 | 2.7 ops/s | 1.000 |  |  |  | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 5.14 |  |
| default-aa (same wire) | 0.7507 | 2.7 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.2% | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 5.05 | 1.00 |

A/A noise: sd(log ratio) 0.0019 per pair (df 2, 80% upper limit 0.0041), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.6% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.1-0.2; 6.11 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.207 | 0.8 ops/s | 1.000 |  |  |  | 3 | 3.0 | 0.0 | 84.0 | 0.0 |  |  | 0.0 | 0% | 15.6 |  |
| default-aa (same wire) | 5.215 | 0.8 ops/s | 0.999 | 0.998 ✓ | 0.998 | 0.2% | 3 | 3.0 | 0.0 | 84.0 | 0.0 |  |  | 0.0 | 0% | 16.2 | 1.03 |

A/A noise: sd(log ratio) 0.0016 per pair (df 2, 80% upper limit 0.0035), A/A ratio 0.999 (lower 0.998); deadband for 5% false changes (t, df 2): 0.5% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.0-0.1; 9.11 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 8.215 | 12.2 ops/s | 1.000 |  |  |  | 3 | 100.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.504 |  |
| default-aa (same wire) | 8.215 | 12.2 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.0% | 3 | 100.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.511 | 1.02 |

A/A noise: sd(log ratio) 0.0003 per pair (df 2, 80% upper limit 0.0006), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.1% (1 pair), 0.0% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

