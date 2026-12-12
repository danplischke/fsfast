# Sweep 20261212T154023Z (sftp-noise-rtt20)

target `sftp`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 461 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 87% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.3-0.7; 1.59 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.238 | 108.4 MB/s | 1.000 |  |  |  | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 1.61 |  |
| default-aa (same wire) | 1.247 | 107.6 MB/s | 0.994 | 0.982 ✓ | 0.982 | 2.0% | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 1.59 | 0.99 |

A/A noise: sd(log ratio) 0.0167 per pair (df 2, 80% upper limit 0.0353), A/A ratio 0.994 (lower 0.982); deadband for 5% false changes (t, df 2): 5.0% (1 pair), 1.7% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 26 rounds needed); needed 26; expected false-fail 18%); **CAPPED: target not reached**; **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.6-1.5; 2.00 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.553 | 86.4 MB/s | 1.000 |  |  |  | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 69% | 1.86 |  |
| default-aa (same wire) | 1.569 | 85.6 MB/s | 0.993 | 0.967 ✓ | 0.967 | 4.0% | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 68% | 1.94 | 1.03 |

A/A noise: sd(log ratio) 0.0467 per pair (df 3, 80% upper limit 0.0807), A/A ratio 0.993 (lower 0.967); deadband for 5% false changes (t, df 3): 11.6% (1 pair), 4.0% (8), 2.0% (32); pairs to detect a 5% gain (80% power): 11; rounds for ±3%: 12.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 12 rounds needed); needed 12; expected false-fail 3%); **CAPPED: target not reached**; **LINK-BOUND** (default at 86% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 1.2-1.7; 1.62 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.254 | 107.0 MB/s | 1.000 |  |  |  | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.84 |  |
| default-aa (same wire) | 1.247 | 107.6 MB/s | 1.013 | 0.995 ✓ | 0.995 | 2.6% | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.68 | 0.91 |

A/A noise: sd(log ratio) 0.0307 per pair (df 3, 80% upper limit 0.0530), A/A ratio 1.013 (lower 0.995); deadband for 5% false changes (t, df 3): 7.5% (1 pair), 2.6% (8), 1.3% (32); pairs to detect a 5% gain (80% power): 5; rounds for ±3%: 8.

## rtt20-1g / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.9-1.4; 2.61 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.274 | 5.8 MB/s | 1.000 |  |  |  | 3 | 100.0 | 1.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 5% | 4.62 |  |
| default-aa (same wire) | 2.28 | 5.8 MB/s | 0.999 | 0.991 ✓ | 0.991 | 1.3% | 3 | 100.0 | 1.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 5% | 4.67 | 1.00 |

A/A noise: sd(log ratio) 0.0105 per pair (df 2, 80% upper limit 0.0223), A/A ratio 0.999 (lower 0.991); deadband for 5% false changes (t, df 2): 3.1% (1 pair), 1.1% (8), 0.5% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt20-1g / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.6-0.9; 1.07 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.7257 | 18.2 MB/s | 1.000 |  |  |  | 3 | 91.5 | 4.0 | 0.0 | 0.0 | 1.08 | 1.0 |  | 16% | 2.71 |  |
| default-aa (same wire) | 0.7231 | 18.3 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 91.5 | 4.0 | 0.0 | 0.0 | 1.08 | 1.0 |  | 16% | 2.62 | 0.99 |

A/A noise: sd(log ratio) 0.0009 per pair (df 2, 80% upper limit 0.0020), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.3% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.5-0.6; 0.81 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4697 | 425.8 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.13 |  |
| default-aa (same wire) | 0.468 | 427.3 ops/s | 1.002 | 0.995 ✓ | 0.995 | 1.1% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.13 | 0.99 |

A/A noise: sd(log ratio) 0.0094 per pair (df 2, 80% upper limit 0.0200), A/A ratio 1.002 (lower 0.995); deadband for 5% false changes (t, df 2): 2.8% (1 pair), 1.0% (8), 0.5% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 12 rounds needed); needed 12; expected false-fail 3%); **CAPPED: target not reached**; **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.5-0.8; 0.79 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.318 | 629.0 ops/s | 1.000 |  |  |  | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.101 |  |
| default-aa (same wire) | 0.3163 | 632.2 ops/s | 1.008 | 0.991 ✓ | 0.991 | 2.4% | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.0968 | 0.96 |

A/A noise: sd(log ratio) 0.0284 per pair (df 3, 80% upper limit 0.0491), A/A ratio 1.008 (lower 0.991); deadband for 5% false changes (t, df 3): 6.9% (1 pair), 2.4% (8), 1.2% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 8.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.6-0.7; 0.55 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2085 | 9.6 ops/s | 1.000 |  |  |  | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.75 |  |
| default-aa (same wire) | 0.208 | 9.6 ops/s | 1.003 | 0.993 ✓ | 0.993 | 1.6% | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.31 | 0.96 |

A/A noise: sd(log ratio) 0.0130 per pair (df 2, 80% upper limit 0.0275), A/A ratio 1.003 (lower 0.993); deadband for 5% false changes (t, df 2): 3.9% (1 pair), 1.4% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.3-0.6; 4.15 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 3.811 | 1.0 ops/s | 1.000 |  |  |  | 3 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 29.6 |  |
| default-aa (same wire) | 3.809 | 1.1 ops/s | 1.000 | 0.997 ✓ | 0.997 | 0.5% | 3 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 29.9 | 1.01 |

A/A noise: sd(log ratio) 0.0041 per pair (df 2, 80% upper limit 0.0087), A/A ratio 1.000 (lower 0.997); deadband for 5% false changes (t, df 2): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.0-0.2; 5.83 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.473 | 45.7 ops/s | 1.000 |  |  |  | 3 | 250.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.466 |  |
| default-aa (same wire) | 5.478 | 45.6 ops/s | 1.001 | 0.999 ✓ | 0.999 | 0.4% | 3 | 250.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.461 | 0.98 |

A/A noise: sd(log ratio) 0.0032 per pair (df 2, 80% upper limit 0.0067), A/A ratio 1.001 (lower 0.999); deadband for 5% false changes (t, df 2): 0.9% (1 pair), 0.3% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt20-1g/W1w, rtt20-1g/W2, rtt20-1g/W4w

