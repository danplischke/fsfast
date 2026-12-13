# Sweep 20261213T024111Z (ttfb-sftp)

target `sftp`, scale `default`, knobs (none); pilot 4, CI target ±3.0%, power 80% at ratio 1.00, max rounds 4, budget 30 min; wall 138 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 4 = 2 blocks (capped by max_rounds (4 < 6 rounds needed); needed 6; expected false-fail 4%); **CAPPED: target not reached**; load 0.6-0.9; 0.58 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.252 | 7.9 ops/s | 1.000 |  |  |  | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.52 |  |
| default-aa (same wire) | 0.2532 | 7.9 ops/s | 0.994 | 0.980 ✓ | 0.980 | 3.0% | 2 | 1.0 | 0.0 | 2.0 | 0.0 |  |  | 0.0 | 0% | 4.59 | 1.05 |

A/A noise: sd(log ratio) 0.0095 per pair (df 1, 80% upper limit 0.0374), A/A ratio 0.994 (lower 0.980); deadband for 5% false changes (t, df 1): 6.2% (1 pair), 2.1% (8), 1.1% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 2%); load 1.5-1.8; 3.91 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 3.59 | 1.1 ops/s | 1.000 |  |  |  | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 22.7 |  |
| default-aa (same wire) | 3.598 | 1.1 ops/s | 0.998 | 0.989 ✓ | 0.989 | 1.8% | 2 | 3.0 | 0.0 | 292.0 | 0.0 |  |  | 0.0 | 0% | 22.8 | 1.04 |

A/A noise: sd(log ratio) 0.0055 per pair (df 1, 80% upper limit 0.0218), A/A ratio 0.998 (lower 0.989); deadband for 5% false changes (t, df 1): 3.5% (1 pair), 1.2% (8), 0.6% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 0%); load 1.5-1.9; 4.55 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 4.257 | 47.0 ops/s | 1.000 |  |  |  | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.359 |  |
| default-aa (same wire) | 4.241 | 47.2 ops/s | 1.001 | 1.000 ✓ | 1.000 | 0.1% | 2 | 200.0 | 0.0 | 0.0 | 0.0 |  |  | 0.0 | 0% | 0.321 | 0.98 |

A/A noise: sd(log ratio) 0.0004 per pair (df 1, 80% upper limit 0.0016), A/A ratio 1.001 (lower 1.000); deadband for 5% false changes (t, df 1): 0.3% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt20-1g/W5

