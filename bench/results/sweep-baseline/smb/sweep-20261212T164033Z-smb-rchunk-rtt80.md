# Sweep 20261212T164033Z (smb-rchunk-rtt80)

target `smb`, scale `default`, knobs read_chunk_size=1M,4M,8M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 465 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); **LINK-BOUND** (default at 89% of the link: no knob can beat it here); load 0.0-0.8; 6.79 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 6.051 | 11.1 MB/s | 1.000 |  |  |  | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 2.34 |  |
| read_chunk_size=1M | 6.453 | 10.4 MB/s | 0.938 | 0.931 | 0.925 | 1.1% | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 83% | 2.36 | 1.01 |
| read_chunk_size=4M | 6.021 | 11.1 MB/s | 1.003 | 0.995 ✓ | 0.987 | 1.3% | 3 | 16.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 2.48 | 1.03 |
| read_chunk_size=8M (best, exploratory) | 5.988 | 11.2 MB/s | 1.011 | 0.996 ✓ | 0.982 | 2.3% | 3 | 8.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 2.43 | 1.04 |

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 90% of the link: no knob can beat it here); load 0.0-0.1; 6.65 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 5.97 | 11.2 MB/s | 1.000 |  |  |  | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 3.15 |  |
| read_chunk_size=1M (best, exploratory) | 5.966 | 11.2 MB/s | 1.000 | 0.999 ✓ | 0.998 | 0.2% | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 3.16 | 1.01 |
| read_chunk_size=4M | 5.98 | 11.2 MB/s | 0.997 | 0.993 ✓ | 0.989 | 0.6% | 3 | 16.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 3.22 | 1.08 |
| read_chunk_size=8M | 5.986 | 11.2 MB/s | 0.997 | 0.996 ✓ | 0.996 | 0.1% | 3 | 8.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 3.36 | 1.06 |

