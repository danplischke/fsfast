# Sweep 20261213T033250Z (netcheck-sftp)

target `sftp`, scale `default`, knobs (none); pilot 4, CI target ±3.0%, power 80% at ratio 1.00, max rounds 4, budget 20 min; wall 762 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 4 = 2 blocks (capped by max_rounds (4 < 8 rounds needed); needed 8; expected false-fail 7%); **CAPPED: target not reached**; load 0.1-0.2; 0.56 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2524 | 7.9 ops/s | 1.000 |  |  |  | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.89 |  |
| default-aa (same wire) | 0.2497 | 8.0 ops/s | 1.010 | 0.990 ✓ | 0.990 | 4.2% | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.65 | 0.93 |

A/A noise: sd(log ratio) 0.0131 per pair (df 1, 80% upper limit 0.0518), A/A ratio 1.010 (lower 0.990); deadband for 5% false changes (t, df 1): 8.6% (1 pair), 3.0% (8), 1.5% (32); pairs to detect a 5% gain (80% power): 5; rounds for ±3%: 6.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.1-0.3; 3.90 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 3.58 | 1.1 ops/s | 1.000 |  |  |  | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 21.3 |  |
| default-aa (same wire) | 3.584 | 1.1 ops/s | 0.999 | 0.998 ✓ | 0.998 | 0.2% | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 21.9 | 1.03 |

A/A noise: sd(log ratio) 0.0006 per pair (df 1, 80% upper limit 0.0023), A/A ratio 0.999 (lower 0.998); deadband for 5% false changes (t, df 1): 0.4% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); load 0.0-0.1; 4.54 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.226 | 47.3 ops/s | 1.000 |  |  |  | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.258 |  |
| default-aa (same wire) | 4.227 | 47.3 ops/s | 1.000 | 0.997 ✓ | 0.997 | 0.6% | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.253 | 0.99 |

A/A noise: sd(log ratio) 0.0019 per pair (df 1, 80% upper limit 0.0075), A/A ratio 1.000 (lower 0.997); deadband for 5% false changes (t, df 1): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 4 = 2 blocks (capped by max_rounds (4 < 8 rounds needed); needed 8; expected false-fail 6%); **CAPPED: target not reached**; load 0.1-0.3; 0.98 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.6628 | 101.2 MB/s | 1.000 |  |  |  | 2 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 81% | 1.15 |  |
| default-aa (same wire) | 0.6619 | 101.4 MB/s | 1.008 | 0.989 ✓ | 0.989 | 4.0% | 2 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 81% | 1.11 | 0.96 |

A/A noise: sd(log ratio) 0.0123 per pair (df 1, 80% upper limit 0.0485), A/A ratio 1.008 (lower 0.989); deadband for 5% false changes (t, df 1): 8.1% (1 pair), 2.8% (8), 1.4% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 6.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.3-0.3; 1.79 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.9128 | 2.2 ops/s | 1.000 |  |  |  | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 5.35 |  |
| default-aa (same wire) | 0.9119 | 2.2 ops/s | 1.001 | 0.998 ✓ | 0.998 | 0.5% | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 5.31 | 0.99 |

A/A noise: sd(log ratio) 0.0015 per pair (df 1, 80% upper limit 0.0059), A/A ratio 1.001 (lower 0.998); deadband for 5% false changes (t, df 1): 1.0% (1 pair), 0.3% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.0-0.1; 14.55 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 13.67 | 0.3 ops/s | 1.000 |  |  |  | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 27.7 |  |
| default-aa (same wire) | 13.68 | 0.3 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.2% | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 27.9 | 1.00 |

A/A noise: sd(log ratio) 0.0005 per pair (df 1, 80% upper limit 0.0020), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 1): 0.3% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.0-0.1; 17.17 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 16.3 | 12.3 ops/s | 1.000 |  |  |  | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.372 |  |
| default-aa (same wire) | 16.3 | 12.3 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.379 | 1.01 |

A/A noise: sd(log ratio) 0.0004 per pair (df 1, 80% upper limit 0.0015), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 1): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 4 = 2 blocks (capped by max_rounds (4 < 6 rounds needed); needed 6; expected false-fail 2%); **CAPPED: target not reached**; **LINK-BOUND** (default at 89% of the link: no knob can beat it here); load 0.1-0.3; 6.90 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 6.046 | 11.1 MB/s | 1.000 |  |  |  | 2 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 2.12 |  |
| default-aa (same wire) | 6.009 | 11.2 MB/s | 1.003 | 0.994 ✓ | 0.994 | 1.9% | 2 | 18.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 2.08 | 0.98 |

A/A noise: sd(log ratio) 0.0060 per pair (df 1, 80% upper limit 0.0236), A/A ratio 1.003 (lower 0.994); deadband for 5% false changes (t, df 1): 3.9% (1 pair), 1.3% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt20-1g/W5, rtt20-1g/W1r, rtt80-100m/W1r

