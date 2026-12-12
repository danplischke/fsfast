# Sweep 20261212T171252Z (sftp-conn-rtt80)

target `sftp`, scale `default`, knobs connections=1,2,8; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 182 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.2-0.6; 2.61 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.735 | 115.3 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.321 |  |
| connections=1 (best, exploratory; same wire) | 1.731 | 115.5 ops/s | 1.001 | 1.000 ✓ | 1.000 | 0.1% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.267 | 0.86 |
| connections=2 (same wire) | 1.734 | 115.4 ops/s | 1.000 | 0.999 ✓ | 0.998 | 0.2% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.302 | 0.93 |
| connections=8 (same wire) | 1.732 | 115.4 ops/s | 1.001 | 0.998 ✓ | 0.995 | 0.4% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 15% | 0.305 | 0.96 |

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 64.0 ms, min None); load 0.2-0.5; 2.53 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.157 | 172.9 ops/s | 1.000 |  |  |  | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.183 |  |
| connections=1 (best, exploratory; same wire) | 1.155 | 173.2 ops/s | 1.003 | 1.001 ✓ | 0.999 | 0.3% | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.164 | 0.89 |
| connections=2 (same wire) | 1.157 | 172.8 ops/s | 0.997 | 0.993 ✓ | 0.989 | 0.6% | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.174 | 0.93 |
| connections=8 (same wire) | 1.155 | 173.1 ops/s | 1.002 | 1.001 ✓ | 1.001 | 0.1% | 3 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 23% | 0.174 | 0.94 |

