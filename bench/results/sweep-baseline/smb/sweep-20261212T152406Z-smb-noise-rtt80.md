# Sweep 20261212T152406Z (smb-noise-rtt80)

target `smb`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 976 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 90% of the link: no knob can beat it here); load 0.2-0.5; 6.64 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.935 | 11.3 MB/s | 1.000 |  |  |  | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 2.37 |  |
| default-aa (same wire) | 5.933 | 11.3 MB/s | 1.004 | 0.999 ✓ | 0.999 | 0.8% | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 2.38 | 1.01 |

A/A noise: sd(log ratio) 0.0067 per pair (df 2, 80% upper limit 0.0142), A/A ratio 1.004 (lower 0.999); deadband for 5% false changes (t, df 2): 2.0% (1 pair), 0.7% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 20 rounds needed); needed 20; expected false-fail 11%); **CAPPED: target not reached**; **LINK-BOUND** (default at 89% of the link: no knob can beat it here); load 0.1-0.7; 6.85 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 6.068 | 11.1 MB/s | 1.000 |  |  |  | 4 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 0.945 |  |
| default-aa (same wire) | 5.938 | 11.3 MB/s | 1.011 | 0.985 ✓ | 0.985 | 3.8% | 4 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 90% | 0.945 | 0.99 |

A/A noise: sd(log ratio) 0.0448 per pair (df 3, 80% upper limit 0.0774), A/A ratio 1.011 (lower 0.985); deadband for 5% false changes (t, df 3): 11.1% (1 pair), 3.8% (8), 1.9% (32); pairs to detect a 5% gain (80% power): 10; rounds for ±3%: 12.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 91% of the link: no knob can beat it here); load 0.3-0.6; 6.57 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.895 | 11.4 MB/s | 1.000 |  |  |  | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 91% | 3.36 |  |
| default-aa (same wire) | 5.891 | 11.4 MB/s | 1.001 | 1.000 ✓ | 1.000 | 0.2% | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 91% | 3.28 | 0.98 |

A/A noise: sd(log ratio) 0.0013 per pair (df 2, 80% upper limit 0.0028), A/A ratio 1.001 (lower 1.000); deadband for 5% false changes (t, df 2): 0.4% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.1-0.3; 5.13 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.448 | 1.5 MB/s | 1.000 |  |  |  | 3 | 50.0 | 2.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 5.02 |  |
| default-aa (same wire) | 4.456 | 1.5 MB/s | 1.000 | 1.000 ✓ | 1.000 | 0.0% | 3 | 50.0 | 2.0 | 0.0 | 0.0 | 1.03 | 0.2 |  | 13% | 5.12 | 1.00 |

A/A noise: sd(log ratio) 0.0001 per pair (df 2, 80% upper limit 0.0003), A/A ratio 1.000 (lower 1.000); deadband for 5% false changes (t, df 2): 0.0% (1 pair), 0.0% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.0-0.1; 1.73 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.048 | 6.4 MB/s | 1.000 |  |  |  | 3 | 46.5 | 4.0 | 0.0 | 0.0 | 1.02 | 0.1 |  | 52% | 3.65 |  |
| default-aa (same wire) | 1.048 | 6.4 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.2% | 3 | 46.5 | 4.0 | 0.0 | 0.0 | 1.02 | 0.1 |  | 52% | 3.78 | 0.99 |

A/A noise: sd(log ratio) 0.0019 per pair (df 2, 80% upper limit 0.0040), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.6% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); load 0.0-0.2; 1.37 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.6886 | 290.5 ops/s | 1.000 |  |  |  | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 38% | 0.146 |  |
| default-aa (same wire) | 0.6876 | 290.9 ops/s | 1.003 | 0.992 ✓ | 0.992 | 1.7% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 38% | 0.148 | 1.00 |

A/A noise: sd(log ratio) 0.0204 per pair (df 3, 80% upper limit 0.0352), A/A ratio 1.003 (lower 0.992); deadband for 5% false changes (t, df 3): 4.9% (1 pair), 1.7% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 0.1-0.8; 1.80 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.6944 | 288.0 ops/s | 1.000 |  |  |  | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 38% | 0.147 |  |
| default-aa (same wire) | 0.7011 | 285.3 ops/s | 0.992 | 0.983 ✓ | 0.983 | 1.3% | 3 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 37% | 0.143 | 0.95 |

A/A noise: sd(log ratio) 0.0108 per pair (df 2, 80% upper limit 0.0230), A/A ratio 0.992 (lower 0.983); deadband for 5% false changes (t, df 2): 3.2% (1 pair), 1.1% (8), 0.6% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.5-0.7; 1.30 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.6194 | 3.2 ops/s | 1.000 |  |  |  | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.71 |  |
| default-aa (same wire) | 0.614 | 3.3 ops/s | 1.009 | 1.002 ✓ | 1.002 | 1.0% | 3 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.78 | 0.97 |

A/A noise: sd(log ratio) 0.0086 per pair (df 2, 80% upper limit 0.0183), A/A ratio 1.009 (lower 1.002); deadband for 5% false changes (t, df 2): 2.5% (1 pair), 0.9% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.3-0.5; 4.12 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 3.44 | 1.2 ops/s | 1.000 |  |  |  | 3 | 3.0 | 0.0 | 84.0 | 0.0 |  |  | 0.0 | 0% | 10.1 |  |
| default-aa (same wire) | 3.443 | 1.2 ops/s | 0.999 | 0.998 ✓ | 0.998 | 0.2% | 3 | 3.0 | 0.0 | 84.0 | 0.0 |  |  | 0.0 | 0% | 10.5 | 1.05 |

A/A noise: sd(log ratio) 0.0018 per pair (df 2, 80% upper limit 0.0039), A/A ratio 0.999 (lower 0.998); deadband for 5% false changes (t, df 2): 0.5% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.0-0.4; 9.68 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 8.983 | 11.1 ops/s | 1.000 |  |  |  | 3 | 100.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.508 |  |
| default-aa (same wire) | 8.996 | 11.1 ops/s | 0.998 | 0.995 ✓ | 0.995 | 0.5% | 3 | 100.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.525 | 1.05 |

A/A noise: sd(log ratio) 0.0045 per pair (df 2, 80% upper limit 0.0095), A/A ratio 0.998 (lower 0.995); deadband for 5% false changes (t, df 2): 1.3% (1 pair), 0.5% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt80-100m/W1w

