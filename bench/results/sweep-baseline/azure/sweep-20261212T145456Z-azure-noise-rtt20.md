# Sweep 20261212T145456Z (azure-noise-rtt20)

target `azure`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 465 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **LINK-BOUND** (default at 89% of the link: no knob can beat it here); 6 contended round(s); load 0.3-0.9; 1.23 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.204 | 111.5 MB/s | 1.000 |  |  |  | 3 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 1.88 |  |
| default-aa (same wire) | 1.196 | 112.2 MB/s | 1.005 | 0.991 ✓ | 0.991 | 2.2% | 3 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.88 | 1.01 |

A/A noise: sd(log ratio) 0.0183 per pair (df 2, 80% upper limit 0.0388), A/A ratio 1.005 (lower 0.991); deadband for 5% false changes (t, df 2): 5.5% (1 pair), 1.9% (8), 1.0% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 44 rounds needed); needed 44; expected false-fail 37%); **CAPPED: target not reached**; 3 contended round(s); load 1.5-2.7; 3.04 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 3.013 | 44.6 MB/s | 1.000 |  |  |  | 4 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 36% | 0.39 |  |
| default-aa (same wire) | 3.01 | 44.6 MB/s | 0.997 | 0.954 ✓ | 0.954 | 6.6% | 4 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 36% | 0.385 | 1.00 |

A/A noise: sd(log ratio) 0.0764 per pair (df 3, 80% upper limit 0.1320), A/A ratio 0.997 (lower 0.954); deadband for 5% false changes (t, df 3): 19.7% (1 pair), 6.6% (8), 3.2% (32); pairs to detect a 5% gain (80% power): 28; rounds for ±3%: 22.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 54 rounds needed); needed 54; expected false-fail 44%); **CAPPED: target not reached**; 8 contended round(s); load 1.7-3.0; 1.32 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.282 | 104.7 MB/s | 1.000 |  |  |  | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 84% | 3.29 |  |
| default-aa (same wire) | 1.293 | 103.8 MB/s | 1.018 | 0.978 ✓ | 0.978 | 6.0% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 83% | 3.31 | 0.91 |

A/A noise: sd(log ratio) 0.0700 per pair (df 3, 80% upper limit 0.1209), A/A ratio 1.018 (lower 0.978); deadband for 5% false changes (t, df 3): 17.9% (1 pair), 6.0% (8), 3.0% (32); pairs to detect a 5% gain (80% power): 23; rounds for ±3%: 20.

## rtt20-1g / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 1.6-2.7; 2.61 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.572 | 5.2 MB/s | 1.000 |  |  |  | 3 | 101.0 | 0.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 4% | 6.58 |  |
| default-aa (same wire) | 2.578 | 5.2 MB/s | 1.001 | 0.990 ✓ | 0.990 | 1.7% | 3 | 101.0 | 0.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 4% | 6.64 | 1.00 |

A/A noise: sd(log ratio) 0.0143 per pair (df 2, 80% upper limit 0.0303), A/A ratio 1.001 (lower 0.990); deadband for 5% false changes (t, df 2): 4.3% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); 6 contended round(s); load 1.4-1.6; 0.46 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4209 | 30.9 MB/s | 1.000 |  |  |  | 3 | 95.0 | 0.0 | 0.0 | 0.0 | 1.10 | 1.3 |  | 28% | 4.82 |  |
| default-aa (same wire) | 0.4166 | 31.4 MB/s | 0.995 | 0.982 ✓ | 0.982 | 2.0% | 3 | 95.0 | 0.0 | 0.0 | 0.0 | 1.10 | 1.3 |  | 28% | 4.98 | 1.03 |

A/A noise: sd(log ratio) 0.0169 per pair (df 2, 80% upper limit 0.0358), A/A ratio 0.995 (lower 0.982); deadband for 5% false changes (t, df 2): 5.1% (1 pair), 1.8% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 14 rounds needed); needed 14; expected false-fail 6%); **CAPPED: target not reached**; 5 contended round(s); load 1.4-1.7; 0.36 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.3238 | 617.7 ops/s | 1.000 |  |  |  | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 8% | 0.306 |  |
| default-aa (same wire) | 0.3226 | 620.0 ops/s | 1.006 | 0.982 ✓ | 0.982 | 3.6% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 8% | 0.296 | 1.00 |

A/A noise: sd(log ratio) 0.0422 per pair (df 3, 80% upper limit 0.0729), A/A ratio 1.006 (lower 0.982); deadband for 5% false changes (t, df 3): 10.4% (1 pair), 3.6% (8), 1.8% (32); pairs to detect a 5% gain (80% power): 9; rounds for ±3%: 10.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 12 rounds needed); needed 12; expected false-fail 4%); **CAPPED: target not reached**; 2 contended round(s); load 1.5-1.8; 0.78 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4188 | 477.6 ops/s | 1.000 |  |  |  | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 6% | 0.326 |  |
| default-aa (same wire) | 0.4266 | 468.8 ops/s | 0.975 | 0.954 ✓ | 0.954 | 3.1% | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 6% | 0.331 | 1.01 |

A/A noise: sd(log ratio) 0.0371 per pair (df 3, 80% upper limit 0.0641), A/A ratio 0.975 (lower 0.954); deadband for 5% false changes (t, df 3): 9.1% (1 pair), 3.1% (8), 1.6% (32); pairs to detect a 5% gain (80% power): 7; rounds for ±3%: 10.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 8 = 4 blocks (capped by max_rounds (8 < 90 rounds needed); needed 90; expected false-fail 60%); **CAPPED: target not reached**; load 1.7-1.8; 0.30 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2549 | 7.8 ops/s | 1.000 |  |  |  | 4 | 2.0 | 0.0 | 2.0 | 0.0 |  |  | 1360.0 | 4% | 17 |  |
| default-aa (same wire) | 0.2547 | 7.9 ops/s | 1.033 | 0.961 ✓ | 0.961 | 11.0% | 4 | 2.0 | 0.0 | 2.0 | 0.0 |  |  | 1360.0 | 4% | 18.3 | 1.04 |

A/A noise: sd(log ratio) 0.1252 per pair (df 3, 80% upper limit 0.2163), A/A ratio 1.033 (lower 0.961); deadband for 5% false changes (t, df 3): 34.3% (1 pair), 11.0% (8), 5.3% (32); pairs to detect a 5% gain (80% power): 74; rounds for ±3%: 54.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 8 = 4 blocks (capped by max_rounds (8 < 10 rounds needed); needed 10; expected false-fail 2%); **CAPPED: target not reached**; load 1.1-1.6; 2.40 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.358 | 1.7 ops/s | 1.000 |  |  |  | 4 | 76.0 | 0.0 | 76.0 | 0.0 |  |  | 2758.4 | 1% | 42.8 |  |
| default-aa (same wire) | 2.351 | 1.7 ops/s | 1.012 | 0.996 ✓ | 0.996 | 2.3% | 4 | 76.0 | 0.0 | 76.0 | 0.0 |  |  | 2758.4 | 1% | 41.7 | 0.97 |

A/A noise: sd(log ratio) 0.0272 per pair (df 3, 80% upper limit 0.0470), A/A ratio 1.012 (lower 0.996); deadband for 5% false changes (t, df 3): 6.6% (1 pair), 2.3% (8), 1.1% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 8.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 0.1-0.9; 7.39 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 7.366 | 33.9 ops/s | 1.000 |  |  |  | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 18.8 | 0% | 0.855 |  |
| default-aa (same wire) | 7.339 | 34.1 ops/s | 1.002 | 0.993 ✓ | 0.993 | 1.4% | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 18.8 | 0% | 0.864 | 0.99 |

A/A noise: sd(log ratio) 0.0117 per pair (df 2, 80% upper limit 0.0247), A/A ratio 1.002 (lower 0.993); deadband for 5% false changes (t, df 2): 3.5% (1 pair), 1.2% (8), 0.6% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

**Cells capped or missing their target:** rtt20-1g/W1w, rtt20-1g/W2, rtt20-1g/W4r, rtt20-1g/W4w, rtt20-1g/W5, rtt20-1g/W5d

