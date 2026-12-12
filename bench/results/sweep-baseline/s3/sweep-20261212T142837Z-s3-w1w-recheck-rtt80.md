# Sweep 20261212T142837Z (s3-w1w-recheck-rtt80)

target `s3`, scale `default`, knobs default_block_size=16M,50M; pilot 4, CI target ±3.0%, power 80% at ratio 1.00, max rounds 6, budget 40 min; wall 555 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 4 = 2 blocks (target reached; needed 4; expected false-fail 1%); **LINK-BOUND** (default at 94% of the link: no knob can beat it here); load 0.4-1.4; 23.08 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 22.89 | 11.7 MB/s | 1.000 |  |  |  | 2 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.29 |  |
| default-aa (same wire) | 22.87 | 11.7 MB/s | 1.000 | 0.997 ✓ | 0.994 | 0.6% | 2 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.7 | 1.03 |
| default_block_size=16M (best, exploratory) | 22.81 | 11.8 MB/s | 1.003 | 1.003 ✓ | 1.003 | 0.0% | 2 | 0.0 | 18.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 4.35 | 0.99 |
| default_block_size=50M | 22.99 | 11.7 MB/s | 0.996 | 0.994 ✓ | 0.992 | 0.4% | 2 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 93% | 4.15 | 0.95 |

A/A noise: sd(log ratio) 0.0018 per pair (df 1, 80% upper limit 0.0072), A/A ratio 1.000 (lower 0.997); deadband for 5% false changes (t, df 1): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

