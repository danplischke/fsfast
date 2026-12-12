# Sweep 20261212T170157Z (azure-bs-rtt80)

target `azure`, scale `default`, knobs blocksize=4M,16M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 219 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.1-1.0; 6.38 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 6.091 | 11.0 MB/s | 1.000 |  |  |  | 3 | 0.0 | 9.0 | 0.0 | 0.0 | 1.00 |  |  | 88% | 0.549 |  |
| blocksize=4M (best, exploratory) | 5.93 | 11.3 MB/s | 1.030 | 1.017 ✓ | 1.005 | 2.0% | 3 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 91% | 0.622 | 1.07 |
| blocksize=16M | 6.267 | 10.7 MB/s | 0.974 | 0.967 ✓ | 0.960 | 1.1% | 3 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 1.92 | 3.61 |
| blocksize=32M | 6.516 | 10.3 MB/s | 0.936 | 0.923 | 0.912 | 2.1% | 3 | 0.0 | 3.0 | 0.0 | 0.0 | 1.00 |  |  | 82% | 2.98 | 4.57 |

