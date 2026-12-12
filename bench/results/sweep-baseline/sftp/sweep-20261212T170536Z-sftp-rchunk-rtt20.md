# Sweep 20261212T170536Z (sftp-rchunk-rtt20)

target `sftp`, scale `default`, knobs read_chunk_size=64K,128K; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 94 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 86% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.5-0.9; 1.78 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.246 | 107.7 MB/s | 1.000 |  |  |  | 3 | 34.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 1.48 |  |
| read_chunk_size=64K | 1.775 | 75.6 MB/s | 0.699 | 0.696 | 0.694 | 0.7% | 3 | 128.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 61% | 1.62 | 1.09 |
| read_chunk_size=128K | 1.49 | 90.1 MB/s | 0.832 | 0.828 | 0.825 | 0.8% | 3 | 64.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 72% | 1.52 | 1.02 |

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 86% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.4-0.5; 1.60 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.246 | 107.7 MB/s | 1.000 |  |  |  | 3 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.55 |  |
| read_chunk_size=64K (same wire) | 1.252 | 107.2 MB/s | 0.995 | 0.994 ✓ | 0.993 | 0.2% | 3 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 3.14 | 1.19 |
| read_chunk_size=128K (same wire) | 1.248 | 107.5 MB/s | 0.998 | 0.994 ✓ | 0.992 | 0.6% | 3 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.84 | 1.17 |

