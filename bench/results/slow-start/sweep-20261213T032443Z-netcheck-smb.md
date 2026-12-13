# Sweep 20261213T032443Z (netcheck-smb)

target `smb`, scale `default`, knobs (none); pilot 4, CI target ±3.0%, power 80% at ratio 1.00, max rounds 4, budget 18 min; wall 487 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); load 0.5-0.5; 0.27 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1449 | 13.8 ops/s | 1.000 |  |  |  | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.22 |  |
| default-aa (same wire) | 0.1451 | 13.8 ops/s | 0.999 | 0.995 ✓ | 0.995 | 0.8% | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 3.96 | 0.93 |

A/A noise: sd(log ratio) 0.0027 per pair (df 1, 80% upper limit 0.0105), A/A ratio 0.999 (lower 0.995); deadband for 5% false changes (t, df 1): 1.7% (1 pair), 0.6% (8), 0.3% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); load 0.5-0.7; 2.07 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.939 | 2.1 ops/s | 1.000 |  |  |  | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 15.5 |  |
| default-aa (same wire) | 1.949 | 2.1 ops/s | 0.998 | 0.992 ✓ | 0.992 | 1.2% | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 15.9 | 1.03 |

A/A noise: sd(log ratio) 0.0039 per pair (df 1, 80% upper limit 0.0154), A/A ratio 0.998 (lower 0.992); deadband for 5% false changes (t, df 1): 2.5% (1 pair), 0.9% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); load 0.2-0.6; 4.48 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.351 | 46.0 ops/s | 1.000 |  |  |  | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.301 |  |
| default-aa (same wire) | 4.353 | 45.9 ops/s | 1.001 | 0.997 ✓ | 0.997 | 0.7% | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.297 | 0.99 |

A/A noise: sd(log ratio) 0.0021 per pair (df 1, 80% upper limit 0.0083), A/A ratio 1.001 (lower 0.997); deadband for 5% false changes (t, df 1): 1.3% (1 pair), 0.5% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); load 0.2-0.3; 0.88 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4595 | 4.4 ops/s | 1.000 |  |  |  | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.44 |  |
| default-aa (same wire) | 0.4577 | 4.4 ops/s | 1.002 | 0.997 ✓ | 0.997 | 1.1% | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.5 | 0.99 |

A/A noise: sd(log ratio) 0.0035 per pair (df 1, 80% upper limit 0.0138), A/A ratio 1.002 (lower 0.997); deadband for 5% false changes (t, df 1): 2.2% (1 pair), 0.8% (8), 0.4% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.1-0.3; 7.63 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 7.206 | 0.6 ops/s | 1.000 |  |  |  | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 18.1 |  |
| default-aa (same wire) | 7.205 | 0.6 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 18.2 | 1.00 |

A/A noise: sd(log ratio) 0.0003 per pair (df 1, 80% upper limit 0.0014), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 1): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 0.0-0.1; 16.96 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 16.53 | 12.1 ops/s | 1.000 |  |  |  | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.384 |  |
| default-aa (same wire) | 16.53 | 12.1 ops/s | 1.000 | 0.999 ✓ | 0.999 | 0.2% | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.385 | 1.00 |

A/A noise: sd(log ratio) 0.0005 per pair (df 1, 80% upper limit 0.0019), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 1): 0.3% (1 pair), 0.1% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

