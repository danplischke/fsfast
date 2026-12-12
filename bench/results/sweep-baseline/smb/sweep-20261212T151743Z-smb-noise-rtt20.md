# Sweep 20261212T151743Z (smb-noise-rtt20)

target `smb`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 382 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.1-0.6; 1.42 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.216 | 110.4 MB/s | 1.000 |  |  |  | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.54 |  |
| default-aa (same wire) | 1.224 | 109.7 MB/s | 0.993 | 0.992 ✓ | 0.992 | 0.1% | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.5 | 0.97 |

A/A noise: sd(log ratio) 0.0008 per pair (df 2, 80% upper limit 0.0018), A/A ratio 0.993 (lower 0.992); deadband for 5% false changes (t, df 2): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 20 rounds needed); needed 20; expected false-fail 11%); **CAPPED: target not reached**; **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.5-0.8; 1.51 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.221 | 109.9 MB/s | 1.000 |  |  |  | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 88% | 0.756 |  |
| default-aa (same wire) | 1.252 | 107.3 MB/s | 0.990 | 0.954 ✓ | 0.954 | 5.4% | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 0.781 | 1.08 |

A/A noise: sd(log ratio) 0.0629 per pair (df 3, 80% upper limit 0.1087), A/A ratio 0.990 (lower 0.954); deadband for 5% false changes (t, df 3): 16.0% (1 pair), 5.4% (8), 2.7% (32); pairs to detect a 5% gain (80% power): 19; rounds for ±3%: 18.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 10 rounds needed); needed 10; expected false-fail 2%); **CAPPED: target not reached**; **LINK-BOUND** (default at 85% of the link: no knob can beat it here); load 0.6-1.0; 1.46 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.26 | 106.6 MB/s | 1.000 |  |  |  | 4 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 85% | 2.2 |  |
| default-aa (same wire) | 1.258 | 106.7 MB/s | 0.998 | 0.985 ✓ | 0.985 | 1.8% | 4 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 85% | 2.14 | 0.98 |

A/A noise: sd(log ratio) 0.0218 per pair (df 3, 80% upper limit 0.0376), A/A ratio 0.998 (lower 0.985); deadband for 5% false changes (t, df 3): 5.3% (1 pair), 1.8% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt20-1g / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); load 0.4-0.9; 2.48 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.277 | 5.8 MB/s | 1.000 |  |  |  | 4 | 100.0 | 2.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 5% | 3.91 |  |
| default-aa (same wire) | 2.309 | 5.8 MB/s | 0.988 | 0.978 ✓ | 0.978 | 1.4% | 4 | 100.0 | 2.0 | 0.0 | 0.0 | 1.07 | 0.9 |  | 5% | 4.05 | 1.04 |

A/A noise: sd(log ratio) 0.0173 per pair (df 3, 80% upper limit 0.0298), A/A ratio 0.988 (lower 0.978); deadband for 5% false changes (t, df 3): 4.1% (1 pair), 1.4% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.4-0.4; 0.58 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.3776 | 35.0 MB/s | 1.000 |  |  |  | 3 | 94.0 | 8.0 | 0.0 | 0.0 | 1.05 | 0.6 |  | 29% | 2.37 |  |
| default-aa (same wire) | 0.3795 | 35.1 MB/s | 1.000 | 0.995 ✓ | 0.995 | 0.8% | 3 | 94.0 | 8.0 | 0.0 | 0.0 | 1.05 | 0.6 |  | 29% | 2.44 | 0.98 |

A/A noise: sd(log ratio) 0.0067 per pair (df 2, 80% upper limit 0.0143), A/A ratio 1.000 (lower 0.995); deadband for 5% false changes (t, df 2): 2.0% (1 pair), 0.7% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 0.4-0.4; 0.39 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1885 | 1,061 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 14% | 0.0921 |  |
| default-aa (same wire) | 0.1875 | 1,067 ops/s | 1.009 | 0.998 ✓ | 0.998 | 1.7% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 14% | 0.0887 | 1.00 |

A/A noise: sd(log ratio) 0.0140 per pair (df 2, 80% upper limit 0.0296), A/A ratio 1.009 (lower 0.998); deadband for 5% false changes (t, df 2): 4.2% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.3-0.4; 0.50 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1866 | 1,072 ops/s | 1.000 |  |  |  | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 14% | 0.107 |  |
| default-aa (same wire) | 0.1866 | 1,072 ops/s | 0.996 | 0.989 ✓ | 0.989 | 1.0% | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 14% | 0.108 | 1.00 |

A/A noise: sd(log ratio) 0.0087 per pair (df 2, 80% upper limit 0.0184), A/A ratio 0.996 (lower 0.989); deadband for 5% false changes (t, df 2): 2.6% (1 pair), 0.9% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 8 = 4 blocks (capped by max_rounds (8 < 30 rounds needed); needed 30; expected false-fail 24%); **CAPPED: target not reached**; **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.4-0.4; 0.31 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1179 | 17.0 ops/s | 1.000 |  |  |  | 4 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 3.31 |  |
| default-aa (same wire) | 0.1188 | 16.8 ops/s | 0.996 | 0.968 ✓ | 0.968 | 4.1% | 4 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 3.25 | 0.99 |

A/A noise: sd(log ratio) 0.0486 per pair (df 3, 80% upper limit 0.0839), A/A ratio 0.996 (lower 0.968); deadband for 5% false changes (t, df 3): 12.1% (1 pair), 4.1% (8), 2.0% (32); pairs to detect a 5% gain (80% power): 12; rounds for ±3%: 12.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.3-0.4; 2.26 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.066 | 1.9 ops/s | 1.000 |  |  |  | 3 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 18.4 |  |
| default-aa (same wire) | 2.058 | 1.9 ops/s | 1.005 | 0.999 ✓ | 0.999 | 0.9% | 3 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 17.5 | 0.94 |

A/A noise: sd(log ratio) 0.0074 per pair (df 2, 80% upper limit 0.0156), A/A ratio 1.005 (lower 0.999); deadband for 5% false changes (t, df 2): 2.2% (1 pair), 0.8% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.3-0.5; 5.91 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.707 | 43.8 ops/s | 1.000 |  |  |  | 3 | 250.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.404 |  |
| default-aa (same wire) | 5.714 | 43.8 ops/s | 0.999 | 0.992 ✓ | 0.992 | 1.1% | 3 | 250.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.403 | 1.00 |

A/A noise: sd(log ratio) 0.0094 per pair (df 2, 80% upper limit 0.0199), A/A ratio 0.999 (lower 0.992); deadband for 5% false changes (t, df 2): 2.8% (1 pair), 1.0% (8), 0.5% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

**Cells capped or missing their target:** rtt20-1g/W1w, rtt20-1g/W2, rtt20-1g/W5

