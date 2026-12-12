# Sweep 20261212T150241Z (azure-noise-rtt80)

target `azure`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 902 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 93% of the link: no knob can beat it here); load 0.3-1.1; 5.91 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.779 | 11.6 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 93% | 3.66 |  |
| default-aa (same wire) | 5.86 | 11.5 MB/s | 0.994 | 0.991 ✓ | 0.991 | 0.5% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.57 | 0.95 |

A/A noise: sd(log ratio) 0.0040 per pair (df 2, 80% upper limit 0.0085), A/A ratio 0.994 (lower 0.991); deadband for 5% false changes (t, df 2): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **LINK-BOUND** (default at 86% of the link: no knob can beat it here); load 0.7-1.4; 6.38 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 6.272 | 10.7 MB/s | 1.000 |  |  |  | 3 | 0.0 | 9.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 0.609 |  |
| default-aa (same wire) | 6.234 | 10.8 MB/s | 1.005 | 0.992 ✓ | 0.992 | 2.1% | 3 | 0.0 | 9.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 0.602 | 0.99 |

A/A noise: sd(log ratio) 0.0172 per pair (df 2, 80% upper limit 0.0364), A/A ratio 1.005 (lower 0.992); deadband for 5% false changes (t, df 2): 5.1% (1 pair), 1.8% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 92% of the link: no knob can beat it here); load 0.5-1.4; 5.95 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.847 | 11.5 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 5.63 |  |
| default-aa (same wire) | 5.851 | 11.5 MB/s | 1.000 | 0.996 ✓ | 0.996 | 0.5% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 5.8 | 1.07 |

A/A noise: sd(log ratio) 0.0041 per pair (df 2, 80% upper limit 0.0088), A/A ratio 1.000 (lower 0.996); deadband for 5% false changes (t, df 2): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.3-1.2; 4.65 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.545 | 1.5 MB/s | 1.000 |  |  |  | 3 | 51.0 | 0.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 12% | 9.54 |  |
| default-aa (same wire) | 4.555 | 1.5 MB/s | 1.000 | 0.998 ✓ | 0.998 | 0.4% | 3 | 51.0 | 0.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 12% | 9.3 | 1.00 |

A/A noise: sd(log ratio) 0.0033 per pair (df 2, 80% upper limit 0.0071), A/A ratio 1.000 (lower 0.998); deadband for 5% false changes (t, df 2): 1.0% (1 pair), 0.3% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 8 = 4 blocks (capped by max_rounds (8 < 34 rounds needed); needed 34; expected false-fail 28%); **CAPPED: target not reached**; load 0.2-0.3; 1.32 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.215 | 5.6 MB/s | 1.000 |  |  |  | 4 | 44.5 | 0.0 | 0.0 | 0.0 | 1.13 | 0.9 |  | 52% | 10.2 |  |
| default-aa (same wire) | 1.222 | 5.6 MB/s | 0.991 | 0.930 | 0.930 | 9.6% | 4 | 44.5 | 0.0 | 0.0 | 0.0 | 1.13 | 0.9 |  | 53% | 10.4 | 0.99 |

A/A noise: sd(log ratio) 0.1104 per pair (df 3, 80% upper limit 0.1907), A/A ratio 0.991 (lower 0.930); deadband for 5% false changes (t, df 3): 29.7% (1 pair), 9.6% (8), 4.7% (32); pairs to detect a 5% gain (80% power): 57; rounds for ±3%: 42.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 0.2-0.2; 1.07 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.9653 | 207.2 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.34 |  |
| default-aa (same wire) | 0.9751 | 205.2 ops/s | 0.990 | 0.982 ✓ | 0.982 | 1.3% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.352 | 1.04 |

A/A noise: sd(log ratio) 0.0112 per pair (df 2, 80% upper limit 0.0237), A/A ratio 0.990 (lower 0.982); deadband for 5% false changes (t, df 2): 3.3% (1 pair), 1.2% (8), 0.6% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 24 rounds needed); needed 24; expected false-fail 16%); **CAPPED: target not reached**; load 0.2-0.6; 2.23 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.03 | 194.2 ops/s | 1.000 |  |  |  | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 25% | 0.327 |  |
| default-aa (same wire) | 1.003 | 199.4 ops/s | 1.018 | 0.993 ✓ | 0.993 | 3.6% | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 26% | 0.339 | 1.04 |

A/A noise: sd(log ratio) 0.0423 per pair (df 3, 80% upper limit 0.0731), A/A ratio 1.018 (lower 0.993); deadband for 5% false changes (t, df 3): 10.5% (1 pair), 3.6% (8), 1.8% (32); pairs to detect a 5% gain (80% power): 9; rounds for ±3%: 10.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 8 = 4 blocks (capped by max_rounds (8 < 56 rounds needed); needed 56; expected false-fail 46%); **CAPPED: target not reached**; load 0.5-0.6; 0.58 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4774 | 4.2 ops/s | 1.000 |  |  |  | 4 | 2.0 | 0.0 | 2.0 | 0.0 |  |  | 1360.0 | 23% | 18.7 |  |
| default-aa (same wire) | 0.4629 | 4.3 ops/s | 1.013 | 0.970 ✓ | 0.970 | 6.4% | 4 | 2.0 | 0.0 | 2.0 | 0.0 |  |  | 1360.0 | 24% | 20.7 | 1.11 |

A/A noise: sd(log ratio) 0.0746 per pair (df 3, 80% upper limit 0.1289), A/A ratio 1.013 (lower 0.970); deadband for 5% false changes (t, df 3): 19.2% (1 pair), 6.4% (8), 3.2% (32); pairs to detect a 5% gain (80% power): 26; rounds for ±3%: 22.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); load 0.3-0.5; 2.74 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.634 | 1.5 ops/s | 1.000 |  |  |  | 4 | 24.0 | 0.0 | 24.0 | 0.0 |  |  | 2739.1 | 9% | 29 |  |
| default-aa (same wire) | 2.638 | 1.5 ops/s | 0.996 | 0.984 ✓ | 0.984 | 1.7% | 4 | 24.0 | 0.0 | 24.0 | 0.0 |  |  | 2739.1 | 9% | 29.6 | 1.01 |

A/A noise: sd(log ratio) 0.0208 per pair (df 3, 80% upper limit 0.0359), A/A ratio 0.996 (lower 0.984); deadband for 5% false changes (t, df 3): 5.0% (1 pair), 1.7% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.1-0.3; 10.69 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 10.57 | 9.5 ops/s | 1.000 |  |  |  | 3 | 100.0 | 0.0 | 25.0 | 0.0 |  |  | 7.6 | 0% | 1.02 |  |
| default-aa (same wire) | 10.58 | 9.5 ops/s | 1.000 | 0.998 ✓ | 0.998 | 0.3% | 3 | 100.0 | 0.0 | 25.0 | 0.0 |  |  | 7.6 | 0% | 1.03 | 1.00 |

A/A noise: sd(log ratio) 0.0027 per pair (df 2, 80% upper limit 0.0057), A/A ratio 1.000 (lower 0.998); deadband for 5% false changes (t, df 2): 0.8% (1 pair), 0.3% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt80-100m/W3c, rtt80-100m/W4w, rtt80-100m/W5

