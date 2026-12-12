# Sweep 20261212T103514Z (s3-write-meta-rtt20)

target `s3`, scale `default`, knobs default_block_size=8M,16M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 12, budget 40 min; wall 567 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 12 = 6 blocks (capped by max_rounds (12 < 42 rounds needed); needed 42; expected false-fail 17%); **CAPPED: target not reached**; 12 contended round(s); load 1.5-3.7; 2.64 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 2.671 | 100.5 MB/s | 1.000 |  |  |  | 6 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 80% | 3.79 |  |
| default-aa (same wire) | 2.569 | 104.5 MB/s | 1.044 | 1.016 ✓ | 1.000 | 3.8% | 6 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 3.73 | 0.98 |
| default_block_size=8M (best, exploratory) | 2.404 | 111.7 MB/s | 1.105 | 1.071 ✓ | 1.052 | 4.4% | 6 | 0.0 | 34.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 2.88 | 0.75 |
| default_block_size=16M | 2.421 | 110.9 MB/s | 1.115 | 1.088 ✓ | 1.072 | 3.4% | 6 | 0.0 | 18.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 3.38 | 0.89 |
| default_block_size=32M | 2.508 | 107.0 MB/s | 1.067 | 1.036 ✓ | 1.019 | 4.1% | 6 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 3.69 | 0.99 |

A/A noise: sd(log ratio) 0.0638 per pair (df 5, 80% upper limit 0.0933), A/A ratio 1.044 (lower 1.016); deadband for 5% false changes (t, df 5): 13.7% (1 pair), 4.7% (8), 2.3% (32); pairs to detect a 5% gain (80% power): 15; rounds for ±3%: 18.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); 6 contended round(s); load 3.3-3.5; 0.26 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2163 | 2,312 ops/s | 1.000 |  |  |  | 3 | 500.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 8000.0 | 30% | 0.159 |  |
| default-aa (same wire) | 0.2176 | 2,298 ops/s | 0.996 | 0.986 ✓ | 0.986 | 1.7% | 3 | 500.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 8000.0 | 30% | 0.149 | 1.00 |

A/A noise: sd(log ratio) 0.0139 per pair (df 2, 80% upper limit 0.0295), A/A ratio 0.996 (lower 0.986); deadband for 5% false changes (t, df 2): 4.2% (1 pair), 1.5% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 12 = 6 blocks (capped by max_rounds (12 < 62 rounds needed); needed 62; expected false-fail 30%); **CAPPED: target not reached**; 12 contended round(s); load 2.9-4.6; 1.04 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.394 | 1,269 ops/s | 1.000 |  |  |  | 6 | 0.0 | 500.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 17% | 0.217 |  |
| default-aa (same wire) | 0.3755 | 1,332 ops/s | 1.048 | 1.017 ✓ | 1.017 | 4.3% | 6 | 0.0 | 500.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 17% | 0.21 | 0.99 |

A/A noise: sd(log ratio) 0.0718 per pair (df 5, 80% upper limit 0.1049), A/A ratio 1.048 (lower 1.017); deadband for 5% false changes (t, df 5): 15.6% (1 pair), 5.2% (8), 2.6% (32); pairs to detect a 5% gain (80% power): 19; rounds for ±3%: 20.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 12 = 6 blocks (capped by max_rounds (12 < 34 rounds needed); needed 34; expected false-fail 13%); **CAPPED: target not reached**; load 4.2-4.6; 0.25 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2182 | 9.2 ops/s | 1.000 |  |  |  | 6 | 0.0 | 0.0 | 4.0 | 0.0 |  |  | 782.8 | 3% | 10.1 |  |
| default-aa (same wire) | 0.2143 | 9.3 ops/s | 1.009 | 0.981 ✓ | 0.981 | 3.9% | 6 | 0.0 | 0.0 | 4.0 | 0.0 |  |  | 782.8 | 3% | 10 | 0.98 |

A/A noise: sd(log ratio) 0.0659 per pair (df 5, 80% upper limit 0.0962), A/A ratio 1.009 (lower 0.981); deadband for 5% false changes (t, df 5): 14.2% (1 pair), 4.8% (8), 2.4% (32); pairs to detect a 5% gain (80% power): 16; rounds for ±3%: 18.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 3.4-4.2; 0.65 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.6213 | 6.4 ops/s | 1.000 |  |  |  | 3 | 1.0 | 0.0 | 79.0 | 0.0 |  |  | 1220.6 | 2% | 15 |  |
| default-aa (same wire) | 0.6073 | 6.6 ops/s | 1.018 | 1.011 ✓ | 1.011 | 1.2% | 3 | 1.0 | 0.0 | 79.0 | 0.0 |  |  | 1220.6 | 2% | 14.7 | 1.01 |

A/A noise: sd(log ratio) 0.0097 per pair (df 2, 80% upper limit 0.0205), A/A ratio 1.018 (lower 1.011); deadband for 5% false changes (t, df 2): 2.9% (1 pair), 1.0% (8), 0.5% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.3-2.3; 14.43 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 14.42 | 34.7 ops/s | 1.000 |  |  |  | 3 | 500.0 | 0.0 | 125.0 | 0.0 |  |  | 42.6 | 0% | 0.711 |  |
| default-aa (same wire) | 14.4 | 34.7 ops/s | 1.001 | 0.999 ✓ | 0.999 | 0.3% | 3 | 500.0 | 0.0 | 125.0 | 0.0 |  |  | 42.6 | 0% | 0.707 | 0.98 |

A/A noise: sd(log ratio) 0.0022 per pair (df 2, 80% upper limit 0.0048), A/A ratio 1.001 (lower 0.999); deadband for 5% false changes (t, df 2): 0.7% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt20-1g/W1w, rtt20-1g/W4w, rtt20-1g/W5

