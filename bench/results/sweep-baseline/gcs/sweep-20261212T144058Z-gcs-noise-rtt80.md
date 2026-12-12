# Sweep 20261212T144058Z (gcs-noise-rtt80)

target `gcs`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 839 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 93% of the link: no knob can beat it here); load 0.4-1.0; 5.89 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.794 | 11.6 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 93% | 3.6 |  |
| default-aa (same wire) | 5.773 | 11.6 MB/s | 1.005 | 1.001 ✓ | 1.001 | 0.7% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 93% | 3.42 | 0.94 |

A/A noise: sd(log ratio) 0.0061 per pair (df 2, 80% upper limit 0.0129), A/A ratio 1.005 (lower 1.001); deadband for 5% false changes (t, df 2): 1.8% (1 pair), 0.6% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 18 rounds needed); needed 18; expected false-fail 9%); **CAPPED: target not reached**; load 0.3-0.7; 7.86 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 7.609 | 8.8 MB/s | 1.000 |  |  |  | 4 | 0.0 | 6.0 | 0.0 | 0.0 | 1.00 |  |  | 71% | 1.15 |  |
| default-aa (same wire) | 7.736 | 8.7 MB/s | 0.989 | 0.969 ✓ | 0.969 | 3.0% | 4 | 0.0 | 6.0 | 0.0 | 0.0 | 1.00 |  |  | 69% | 1.05 | 0.83 |

A/A noise: sd(log ratio) 0.0355 per pair (df 3, 80% upper limit 0.0613), A/A ratio 0.989 (lower 0.969); deadband for 5% false changes (t, df 3): 8.7% (1 pair), 3.0% (8), 1.5% (32); pairs to detect a 5% gain (80% power): 6; rounds for ±3%: 8.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 94% of the link: no knob can beat it here); load 0.3-0.5; 5.83 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.734 | 11.7 MB/s | 1.000 |  |  |  | 3 | 2.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 94% | 7.71 |  |
| default-aa (same wire) | 5.736 | 11.7 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 2.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 94% | 7.9 | 1.01 |

A/A noise: sd(log ratio) 0.0006 per pair (df 2, 80% upper limit 0.0013), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.1-0.3; 4.48 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.376 | 1.5 MB/s | 1.000 |  |  |  | 3 | 51.0 | 0.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 8.54 |  |
| default-aa (same wire) | 4.377 | 1.5 MB/s | 1.000 | 0.998 ✓ | 0.998 | 0.3% | 3 | 51.0 | 0.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 8.53 | 1.02 |

A/A noise: sd(log ratio) 0.0027 per pair (df 2, 80% upper limit 0.0057), A/A ratio 1.000 (lower 0.998); deadband for 5% false changes (t, df 2): 0.8% (1 pair), 0.3% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 8 = 4 blocks (capped by max_rounds (8 < 22 rounds needed); needed 22; expected false-fail 15%); **CAPPED: target not reached**; load 0.0-0.1; 1.40 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.228 | 5.4 MB/s | 1.000 |  |  |  | 4 | 44.5 | 0.0 | 0.0 | 0.0 | 1.13 | 0.9 |  | 50% | 9.79 |  |
| default-aa (same wire) | 1.369 | 5.1 MB/s | 0.966 | 0.938 | 0.938 | 4.3% | 4 | 44.5 | 0.0 | 0.0 | 0.0 | 1.13 | 0.9 |  | 49% | 9.83 | 1.00 |

A/A noise: sd(log ratio) 0.0506 per pair (df 3, 80% upper limit 0.0875), A/A ratio 0.966 (lower 0.938); deadband for 5% false changes (t, df 3): 12.7% (1 pair), 4.3% (8), 2.1% (32); pairs to detect a 5% gain (80% power): 12; rounds for ±3%: 12.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.0-0.3; 1.01 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.9144 | 218.7 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 29% | 0.297 |  |
| default-aa (same wire) | 0.9146 | 218.7 ops/s | 1.001 | 0.999 ✓ | 0.999 | 0.4% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 29% | 0.302 | 1.01 |

A/A noise: sd(log ratio) 0.0037 per pair (df 2, 80% upper limit 0.0079), A/A ratio 1.001 (lower 0.999); deadband for 5% false changes (t, df 2): 1.1% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.2-0.5; 1.72 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.9487 | 210.8 ops/s | 1.000 |  |  |  | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 198.8 | 28% | 0.38 |  |
| default-aa (same wire) | 0.9446 | 211.7 ops/s | 1.007 | 1.001 ✓ | 1.001 | 1.0% | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 198.8 | 28% | 0.369 | 0.98 |

A/A noise: sd(log ratio) 0.0083 per pair (df 2, 80% upper limit 0.0176), A/A ratio 1.007 (lower 1.001); deadband for 5% false changes (t, df 2): 2.5% (1 pair), 0.9% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.4-0.5; 0.50 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4081 | 4.9 ops/s | 1.000 |  |  |  | 3 | 0.0 | 0.0 | 2.0 | 0.0 |  |  | 1946.7 | 39% | 23.2 |  |
| default-aa (same wire) | 0.4055 | 4.9 ops/s | 1.009 | 1.005 ✓ | 1.005 | 0.5% | 3 | 0.0 | 0.0 | 2.0 | 0.0 |  |  | 1946.7 | 39% | 21.4 | 0.92 |

A/A noise: sd(log ratio) 0.0044 per pair (df 2, 80% upper limit 0.0094), A/A ratio 1.009 (lower 1.005); deadband for 5% false changes (t, df 2): 1.3% (1 pair), 0.5% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); load 0.6-0.8; 0.73 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.629 | 6.4 ops/s | 1.000 |  |  |  | 3 | 0.0 | 0.0 | 3.0 | 0.0 |  |  | 2987.4 | 39% | 17.3 |  |
| default-aa (same wire) | 0.6315 | 6.3 ops/s | 0.991 | 0.977 ✓ | 0.977 | 2.2% | 3 | 0.0 | 0.0 | 3.0 | 0.0 |  |  | 2987.4 | 39% | 18.1 | 1.02 |

A/A noise: sd(log ratio) 0.0184 per pair (df 2, 80% upper limit 0.0390), A/A ratio 0.991 (lower 0.977); deadband for 5% false changes (t, df 2): 5.5% (1 pair), 1.9% (8), 1.0% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.2-0.6; 8.65 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 8.548 | 11.7 ops/s | 1.000 |  |  |  | 3 | 100.0 | 0.0 | 25.0 | 0.0 |  |  | 57.8 | 0% | 1.2 |  |
| default-aa (same wire) | 8.548 | 11.7 ops/s | 1.000 | 0.998 ✓ | 0.998 | 0.2% | 3 | 100.0 | 0.0 | 25.0 | 0.0 |  |  | 57.8 | 0% | 1.18 | 1.00 |

A/A noise: sd(log ratio) 0.0020 per pair (df 2, 80% upper limit 0.0042), A/A ratio 1.000 (lower 0.998); deadband for 5% false changes (t, df 2): 0.6% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt80-100m/W1w, rtt80-100m/W3c

