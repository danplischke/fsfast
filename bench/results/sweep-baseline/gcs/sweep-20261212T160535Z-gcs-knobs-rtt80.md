# Sweep 20261212T160535Z (gcs-knobs-rtt80)

target `gcs`, scale `default`, knobs request_size=16M,32M, open.block_size=8M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 382 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 92% of the link: no knob can beat it here); load 0.1-0.4; 5.92 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 5.853 | 11.5 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.35 |  |
| request_size=16M (best, exploratory) | 5.812 | 11.5 MB/s | 1.005 | 0.994 ✓ | 0.987 | 1.8% | 3 | 5.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.01 | 0.88 |
| request_size=32M | 5.852 | 11.5 MB/s | 1.000 | 0.993 ✓ | 0.989 | 1.1% | 3 | 4.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 2.84 | 0.84 |

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); load 0.3-0.8; 7.88 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 7.585 | 8.8 MB/s | 1.000 |  |  |  | 3 | 0.0 | 6.0 | 0.0 | 0.0 | 1.00 |  |  | 71% | 1.09 |  |
| open.block_size=8M | 8.269 | 8.1 MB/s | 0.920 | 0.913 | 0.909 | 1.2% | 3 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 65% | 0.594 | 0.52 |
| open.block_size=32M (best, exploratory) | 7.086 | 9.5 MB/s | 1.073 | 1.056 ✓ | 1.047 | 2.4% | 3 | 0.0 | 4.0 | 0.0 | 0.0 | 1.00 |  |  | 76% | 1.26 | 1.26 |

