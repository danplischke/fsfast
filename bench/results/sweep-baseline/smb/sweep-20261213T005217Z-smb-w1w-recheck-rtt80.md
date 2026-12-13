# Sweep 20261213T005217Z (smb-w1w-recheck-rtt80)

target `smb`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 10, budget 12 min; wall 135 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 91% of the link: no knob can beat it here); load 0.3-0.6; 6.67 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 5.894 | 11.4 MB/s | 1.000 |  |  |  | 3 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 91% | 0.792 |  |
| default-aa (same wire) | 5.934 | 11.3 MB/s | 0.996 | 0.984 ✓ | 0.984 | 1.8% | 3 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 90% | 0.79 | 1.00 |

A/A noise: sd(log ratio) 0.0154 per pair (df 2, 80% upper limit 0.0325), A/A ratio 0.996 (lower 0.984); deadband for 5% false changes (t, df 2): 4.6% (1 pair), 1.6% (8), 0.8% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

