# Sweep 20261213T005148Z (smb-w1w-recheck-rtt20)

target `smb`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 10, budget 12 min; wall 28 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **LINK-BOUND** (default at 90% of the link: no knob can beat it here); load 0.4-0.5; 1.38 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.197 | 112.2 MB/s | 1.000 |  |  |  | 3 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 90% | 0.617 |  |
| default-aa (same wire) | 1.207 | 111.2 MB/s | 0.994 | 0.979 ✓ | 0.979 | 2.3% | 3 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 0.597 | 0.97 |

A/A noise: sd(log ratio) 0.0191 per pair (df 2, 80% upper limit 0.0405), A/A ratio 0.994 (lower 0.979); deadband for 5% false changes (t, df 2): 5.7% (1 pair), 2.0% (8), 1.0% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

