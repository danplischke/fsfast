# Sweep 20261212T093943Z (f11-immediate)

target `s3`, scale `default`, knobs (none); pilot 8, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 60 min; wall 29 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## none / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 224 rounds needed); needed 224; expected false-fail 79%); **CAPPED: target not reached**; 8 contended round(s); load 1.2-2.7; 1.15 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.9476 | 288.7 MB/s | 1.000 |  |  |  | 4 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.52 |  |
| default-aa (same wire) | 1.009 | 266.1 MB/s | 0.817 | 0.724 | 0.724 | 18.8% | 4 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.46 | 0.99 |

A/A noise: sd(log ratio) 0.2076 per pair (df 3, 80% upper limit 0.3586), A/A ratio 0.817 (lower 0.724); deadband for 5% false changes (t, df 3): 63.0% (1 pair), 18.8% (8), 9.0% (32); pairs to detect a 5% gain (80% power): 201; rounds for ±3%: 138.

**Cells capped or missing their target:** none/W1w

