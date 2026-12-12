# Sweep 20261212T162959Z (azure-mc-rtt80)

target `azure`, scale `default`, knobs max_concurrency=8,32; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 359 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 92% of the link: no knob can beat it here); load 0.2-1.7; 5.92 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 5.857 | 11.5 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.55 |  |
| max_concurrency=8 (best, exploratory; same wire) | 5.818 | 11.5 MB/s | 1.003 | 0.997 ✓ | 0.993 | 1.0% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.63 | 0.99 |
| max_concurrency=32 (same wire) | 5.856 | 11.5 MB/s | 1.001 | 1.000 ✓ | 0.999 | 0.2% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 3.39 | 0.96 |

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 92% of the link: no knob can beat it here); load 0.1-0.4; 5.93 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 5.838 | 11.5 MB/s | 1.000 |  |  |  | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 5.37 |  |
| max_concurrency=8 (best, exploratory; same wire) | 5.832 | 11.5 MB/s | 1.001 | 0.999 ✓ | 0.998 | 0.3% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 5.24 | 0.99 |
| max_concurrency=32 (same wire) | 5.834 | 11.5 MB/s | 1.000 | 0.999 ✓ | 0.999 | 0.1% | 3 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 92% | 5.29 | 0.98 |

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.1-0.2; 1.06 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.9658 | 207.1 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.335 |  |
| max_concurrency=8 (best, exploratory; same wire) | 0.9573 | 208.9 ops/s | 1.001 | 0.999 ✓ | 0.998 | 0.3% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.34 | 1.02 |
| max_concurrency=32 (same wire) | 0.9689 | 206.4 ops/s | 0.997 | 0.994 ✓ | 0.993 | 0.4% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.334 | 0.99 |

