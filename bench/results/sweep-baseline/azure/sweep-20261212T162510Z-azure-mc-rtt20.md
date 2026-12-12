# Sweep 20261212T162510Z (azure-mc-rtt20)

target `azure`, scale `default`, knobs max_concurrency=8,32; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 288 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); **LINK-BOUND** (default at 90% of the link: no knob can beat it here); 8 contended round(s); load 1.5-2.5; 1.23 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.188 | 113.0 MB/s | 1.000 |  |  |  | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.62 |  |
| max_concurrency=8 (same wire) | 1.19 | 112.8 MB/s | 1.000 | 0.989 ✓ | 0.984 | 1.7% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.56 | 0.95 |
| max_concurrency=32 (same wire) | 1.198 | 112.1 MB/s | 0.996 | 0.990 ✓ | 0.987 | 0.9% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.62 | 0.97 |

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 10 rounds needed); needed 10; expected false-fail 2%); **CAPPED: target not reached**; 8 contended round(s); load 1.7-2.4; 1.31 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.272 | 105.5 MB/s | 1.000 |  |  |  | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 84% | 2.78 |  |
| max_concurrency=8 (best, exploratory; same wire) | 1.269 | 105.7 MB/s | 1.011 | 0.998 ✓ | 0.993 | 1.9% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 85% | 2.83 | 1.00 |
| max_concurrency=32 (same wire) | 1.276 | 105.2 MB/s | 1.007 | 0.994 ✓ | 0.988 | 1.9% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 84% | 2.81 | 0.97 |

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 72 rounds needed); needed 72; expected false-fail 54%); **CAPPED: target not reached**; 3 contended round(s); load 2.1-2.3; 0.34 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.3065 | 652.6 ops/s | 1.000 |  |  |  | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 9% | 0.243 |  |
| max_concurrency=8 (same wire) | 0.3119 | 641.3 ops/s | 1.002 | 0.958 ✓ | 0.939 | 6.8% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 8% | 0.247 | 1.02 |
| max_concurrency=32 (best, exploratory; same wire) | 0.2983 | 670.5 ops/s | 1.039 | 1.008 ✓ | 0.994 | 4.5% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 9% | 0.248 | 1.02 |

**Cells capped or missing their target:** rtt20-1g/W2, rtt20-1g/W4r

