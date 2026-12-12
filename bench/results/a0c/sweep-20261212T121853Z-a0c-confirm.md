# Sweep 20261212T121853Z (a0c-confirm)

target `s3`, scale `default`, knobs default_block_size=32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 10, budget 120 min; wall 2769 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

**Candidate `default_block_size=32M`: passes in every cell** (min lower 0.976, margin 0.95):
* rtt20-1g/W1r: `default_block_size=32M` lower 0.996 ✓
* rtt20-1g/W1w: `default_block_size=32M` lower 1.007 ✓
* rtt20-1g/W2: `default_block_size=32M` lower 0.992 ✓
* rtt20-1g/W3: `default_block_size=32M` lower 0.994 ✓
* rtt20-1g/W3c: `default_block_size=32M` lower 0.976 ✓
* rtt80-100m/W1r: `default_block_size=32M` lower 0.999 ✓
* rtt80-100m/W1w: `default_block_size=32M` lower 1.003 ✓
* rtt80-100m/W2: `default_block_size=32M` lower 0.999 ✓
* rtt80-100m/W3: `default_block_size=32M` lower 0.997 ✓
* rtt80-100m/W3c: `default_block_size=32M` lower 0.991 ✓

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 10 = 5 blocks (target reached; needed 10; expected false-fail 1%); **LINK-BOUND** (default at 91% of the link: no knob can beat it here); load 0.4-1.9; 2.38 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 2.347 | 114.4 MB/s | 1.000 |  |  |  | 5 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 91% | 1.55 |  |
| default-aa (same wire) | 2.335 | 115.0 MB/s | 1.006 | 0.997 ✓ | 0.997 | 1.3% | 5 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 1.52 | 1.01 |
| default_block_size=32M (best, exploratory; same wire) | 2.346 | 114.4 MB/s | 1.005 | 0.996 ✓ | 0.996 | 1.3% | 5 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 1.5 | 0.98 |

A/A noise: sd(log ratio) 0.0196 per pair (df 4, 80% upper limit 0.0305), A/A ratio 1.006 (lower 0.997); deadband for 5% false changes (t, df 4): 4.3% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 10 = 5 blocks (capped by max_rounds (10 < 134 rounds needed); needed 134; expected false-fail 61%); **CAPPED: target not reached**; 10 contended round(s); load 2.2-3.8; 2.68 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 2.596 | 103.4 MB/s | 1.000 |  |  |  | 5 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 83% | 4.01 |  |
| default-aa (same wire) | 2.57 | 104.5 MB/s | 1.034 | 0.996 ✓ | 0.996 | 5.3% | 5 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 4.03 | 0.96 |
| default_block_size=32M (best, exploratory) | 2.496 | 107.5 MB/s | 1.055 | 1.007 ✓ | 1.007 | 6.7% | 5 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 3.76 | 0.91 |

A/A noise: sd(log ratio) 0.0770 per pair (df 4, 80% upper limit 0.1199), A/A ratio 1.034 (lower 0.996); deadband for 5% false changes (t, df 4): 17.8% (1 pair), 6.0% (8), 2.9% (32); pairs to detect a 5% gain (80% power): 24; rounds for ±3%: 24.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 86% of the link: no knob can beat it here); 6 contended round(s); load 2.0-3.2; 1.32 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.276 | 105.2 MB/s | 1.000 |  |  |  | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 86% | 4.05 |  |
| default-aa (same wire) | 1.278 | 105.0 MB/s | 0.995 | 0.984 ✓ | 0.984 | 1.7% | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 86% | 3.91 | 0.99 |
| default_block_size=32M (same wire) | 1.288 | 104.2 MB/s | 0.997 | 0.992 ✓ | 0.992 | 0.8% | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 86% | 4.1 | 1.02 |

A/A noise: sd(log ratio) 0.0140 per pair (df 2, 80% upper limit 0.0297), A/A ratio 0.995 (lower 0.984); deadband for 5% false changes (t, df 2): 4.2% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); load 0.3-2.3; 5.29 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.204 | 5.0 MB/s | 1.000 |  |  |  | 4 | 201.0 | 0.0 | 0.0 | 0.0 | 1.05 | 1.3 |  | 4% | 6.29 |  |
| default-aa (same wire) | 5.246 | 5.0 MB/s | 1.007 | 0.997 ✓ | 0.997 | 1.4% | 4 | 201.0 | 0.0 | 0.0 | 0.0 | 1.05 | 1.3 |  | 4% | 6.3 | 0.97 |
| default_block_size=32M (same wire) | 5.238 | 5.0 MB/s | 1.007 | 0.994 ✓ | 0.994 | 1.8% | 4 | 201.0 | 0.0 | 0.0 | 0.0 | 1.05 | 1.3 |  | 4% | 6.37 | 0.98 |

A/A noise: sd(log ratio) 0.0173 per pair (df 3, 80% upper limit 0.0298), A/A ratio 1.007 (lower 0.997); deadband for 5% false changes (t, df 3): 4.1% (1 pair), 1.4% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 8 = 4 blocks (capped by time budget (8 < 10 rounds needed); needed 10; expected false-fail 2%); **CAPPED: target not reached**; 8 contended round(s); load 0.5-0.7; 0.83 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.783 | 33.0 MB/s | 1.000 |  |  |  | 4 | 196.5 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 30% | 4.29 |  |
| default-aa (same wire) | 0.7945 | 33.4 MB/s | 0.991 | 0.981 ✓ | 0.981 | 1.5% | 4 | 196.5 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 30% | 4.26 | 1.01 |
| default_block_size=32M (best, exploratory; same wire) | 0.7935 | 33.1 MB/s | 0.990 | 0.976 ✓ | 0.976 | 2.2% | 4 | 196.5 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 30% | 4.22 | 1.00 |

A/A noise: sd(log ratio) 0.0177 per pair (df 3, 80% upper limit 0.0306), A/A ratio 0.991 (lower 0.981); deadband for 5% false changes (t, df 3): 4.3% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 95% of the link: no knob can beat it here); load 0.0-0.5; 22.82 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 22.72 | 11.8 MB/s | 1.000 |  |  |  | 3 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 95% | 3.4 |  |
| default-aa (same wire) | 22.73 | 11.8 MB/s | 1.000 | 0.996 ✓ | 0.996 | 0.6% | 3 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 94% | 3.32 | 0.98 |
| default_block_size=32M (best, exploratory; same wire) | 22.68 | 11.8 MB/s | 1.002 | 0.999 ✓ | 0.999 | 0.5% | 3 | 33.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 95% | 3.39 | 1.00 |

A/A noise: sd(log ratio) 0.0048 per pair (df 2, 80% upper limit 0.0101), A/A ratio 1.000 (lower 0.996); deadband for 5% false changes (t, df 2): 1.4% (1 pair), 0.5% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 94% of the link: no knob can beat it here); load 0.4-0.9; 23.12 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 22.95 | 11.7 MB/s | 1.000 |  |  |  | 3 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.14 |  |
| default-aa (same wire) | 22.95 | 11.7 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.06 | 0.98 |
| default_block_size=32M (best, exploratory) | 22.87 | 11.7 MB/s | 1.004 | 1.003 ✓ | 1.003 | 0.1% | 3 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.02 | 1.00 |

A/A noise: sd(log ratio) 0.0010 per pair (df 2, 80% upper limit 0.0021), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.3% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 94% of the link: no knob can beat it here); load 0.3-0.7; 11.83 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 11.73 | 11.4 MB/s | 1.000 |  |  |  | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 94% | 11.1 |  |
| default-aa (same wire) | 11.73 | 11.4 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 94% | 10.7 | 0.98 |
| default_block_size=32M (same wire) | 11.73 | 11.4 MB/s | 1.001 | 0.999 ✓ | 0.999 | 0.2% | 3 | 26.5 | 0.0 | 0.0 | 0.0 | 1.02 | 3.0 |  | 94% | 11.2 | 1.04 |

A/A noise: sd(log ratio) 0.0008 per pair (df 2, 80% upper limit 0.0017), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 2): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3 (one open('rb'), w3_reads random seek+read of 16-256 KiB, serially)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.1-0.2; 18.08 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 18 | 1.5 MB/s | 1.000 |  |  |  | 3 | 201.0 | 0.0 | 0.0 | 0.0 | 1.04 | 1.1 |  | 12% | 8.69 |  |
| default-aa (same wire) | 17.97 | 1.5 MB/s | 1.002 | 0.997 ✓ | 0.997 | 0.8% | 3 | 201.0 | 0.0 | 0.0 | 0.0 | 1.04 | 1.1 |  | 12% | 8.66 | 0.99 |
| default_block_size=32M (best, exploratory; same wire) | 17.99 | 1.5 MB/s | 1.001 | 0.997 ✓ | 0.997 | 0.6% | 3 | 201.0 | 0.0 | 0.0 | 0.0 | 1.04 | 1.1 |  | 12% | 8.61 | 1.00 |

A/A noise: sd(log ratio) 0.0066 per pair (df 2, 80% upper limit 0.0139), A/A ratio 1.002 (lower 0.997); deadband for 5% false changes (t, df 2): 1.9% (1 pair), 0.7% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 10 = 5 blocks (capped by max_rounds (10 < 24 rounds needed); needed 24; expected false-fail 9%); **CAPPED: target not reached**; load 0.2-1.2; 4.49 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 4.499 | 5.8 MB/s | 1.000 |  |  |  | 5 | 197.0 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 52% | 8.26 |  |
| default-aa (same wire) | 4.379 | 5.9 MB/s | 1.008 | 0.990 ✓ | 0.990 | 2.5% | 5 | 197.0 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 53% | 8.18 | 0.99 |
| default_block_size=32M (best, exploratory; same wire) | 4.372 | 6.0 MB/s | 1.019 | 0.991 ✓ | 0.991 | 4.0% | 5 | 197.0 | 0.0 | 0.0 | 0.0 | 1.12 | 3.0 |  | 54% | 8.29 | 1.00 |

A/A noise: sd(log ratio) 0.0371 per pair (df 4, 80% upper limit 0.0578), A/A ratio 1.008 (lower 0.990); deadband for 5% false changes (t, df 4): 8.2% (1 pair), 2.8% (8), 1.4% (32); pairs to detect a 5% gain (80% power): 6; rounds for ±3%: 10.

**Cells capped or missing their target:** rtt20-1g/W1w, rtt20-1g/W3c, rtt80-100m/W3c

