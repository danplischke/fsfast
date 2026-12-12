# Sweep 20261212T170711Z (sftp-wchunk-rtt20)

target `sftp`, scale `default`, knobs write_chunk_size=64K,128K; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 54 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.5-0.9; 1.96 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.539 | 87.2 MB/s | 1.000 |  |  |  | 3 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 70% | 1.67 |  |
| write_chunk_size=64K | 1.557 | 86.2 MB/s | 0.989 | 0.987 ✓ | 0.986 | 0.2% | 3 | 0.0 | 2049.0 | 0.0 | 0.0 | 1.00 |  |  | 69% | 1.98 | 1.18 |
| write_chunk_size=128K | 1.544 | 87.0 MB/s | 0.990 | 0.975 ✓ | 0.967 | 2.4% | 3 | 0.0 | 1025.0 | 0.0 | 0.0 | 1.00 |  |  | 70% | 1.84 | 1.09 |

