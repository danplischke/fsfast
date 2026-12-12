# Sweep 20261212T170805Z (sftp-inflight-rtt20)

target `sftp`, scale `default`, knobs max_inflight=16,32,128; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 144 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 86% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.5-0.8; 1.67 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.246 | 107.7 MB/s | 1.000 |  |  |  | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 1.51 |  |
| max_inflight=16 (same wire) | 1.486 | 90.3 MB/s | 0.835 | 0.831 | 0.828 | 0.7% | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 72% | 1.51 | 0.99 |
| max_inflight=32 (same wire) | 1.487 | 90.3 MB/s | 0.834 | 0.829 | 0.825 | 0.9% | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 72% | 1.51 | 1.00 |
| max_inflight=128 (best, exploratory; same wire) | 1.229 | 109.2 MB/s | 1.007 | 1.006 ✓ | 1.005 | 0.1% | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 1.52 | 1.04 |

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.9-2.2; 1.92 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.535 | 87.4 MB/s | 1.000 |  |  |  | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 70% | 1.54 |  |
| max_inflight=16 (same wire) | 1.524 | 88.1 MB/s | 1.012 | 1.004 ✓ | 0.998 | 1.2% | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 70% | 1.53 | 0.98 |
| max_inflight=32 (best, exploratory; same wire) | 1.505 | 89.2 MB/s | 1.015 | 1.002 ✓ | 0.992 | 1.9% | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 71% | 1.58 | 1.00 |
| max_inflight=128 (same wire) | 1.511 | 88.8 MB/s | 1.014 | 1.007 ✓ | 1.002 | 1.0% | 4 | 0.0 | 516.0 | 0.0 | 0.0 | 1.00 |  |  | 71% | 1.54 | 1.00 |

