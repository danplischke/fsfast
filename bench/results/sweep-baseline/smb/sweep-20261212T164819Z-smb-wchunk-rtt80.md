# Sweep 20261212T164819Z (smb-wchunk-rtt80)

target `smb`, scale `default`, knobs write_chunk_size=1M,4M,8M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 237 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 89% of the link: no knob can beat it here); load 0.1-0.5; 6.93 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 6.064 | 11.1 MB/s | 1.000 |  |  |  | 3 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 0.912 |  |
| write_chunk_size=1M | 6.066 | 11.1 MB/s | 1.002 | 0.990 ✓ | 0.980 | 1.8% | 3 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 1.06 | 1.17 |
| write_chunk_size=4M | 6.075 | 11.1 MB/s | 0.997 | 0.993 ✓ | 0.989 | 0.6% | 3 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 88% | 0.8 | 0.87 |
| write_chunk_size=8M (best, exploratory) | 6.037 | 11.1 MB/s | 1.003 | 0.997 ✓ | 0.992 | 0.8% | 3 | 0.0 | 9.0 | 0.0 | 0.0 | 1.00 |  |  | 89% | 0.766 | 0.86 |

