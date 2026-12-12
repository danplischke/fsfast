# Sweep 20261212T171030Z (sftp-conn-rtt20)

target `sftp`, scale `default`, knobs connections=1,2,8; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 142 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 12 rounds needed); needed 12; expected false-fail 3%); **CAPPED: target not reached**; **LINK-BOUND** (default at 87% of the link: no knob can beat it here); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 1.1-1.4; 1.56 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.239 | 108.3 MB/s | 1.000 |  |  |  | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 2.38 |  |
| connections=1 (same wire) | 1.238 | 108.4 MB/s | 1.015 | 0.997 ✓ | 0.983 | 2.7% | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 2.31 | 0.91 |
| connections=2 (best, exploratory; same wire) | 1.237 | 108.5 MB/s | 1.018 | 1.001 ✓ | 0.989 | 2.4% | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 2.3 | 0.91 |
| connections=8 (same wire) | 1.239 | 108.3 MB/s | 1.016 | 0.999 ✓ | 0.986 | 2.5% | 4 | 32.0 | 1.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 87% | 2.33 | 0.93 |

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 26 rounds needed); needed 26; expected false-fail 18%); **CAPPED: target not reached**; **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.7-1.1; 0.79 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.4699 | 425.7 ops/s | 1.000 |  |  |  | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.119 |  |
| connections=1 (same wire) | 0.4652 | 429.9 ops/s | 0.995 | 0.970 ✓ | 0.952 | 3.8% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.109 | 0.90 |
| connections=2 (same wire) | 0.4674 | 427.9 ops/s | 1.005 | 1.004 ✓ | 1.004 | 0.1% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.117 | 0.97 |
| connections=8 (best, exploratory; same wire) | 0.465 | 430.1 ops/s | 1.003 | 0.990 ✓ | 0.981 | 1.8% | 4 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 6% | 0.129 | 1.07 |

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); **NETWORK CHECK FAILED** (0 iteration(s) with TTFB below 16.0 ms, min None); load 0.6-0.7; 0.77 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.3133 | 638.3 ops/s | 1.000 |  |  |  | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.0861 |  |
| connections=1 (same wire) | 0.316 | 633.0 ops/s | 0.990 | 0.983 ✓ | 0.978 | 1.0% | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.0784 | 0.91 |
| connections=2 (same wire) | 0.3148 | 635.3 ops/s | 0.995 | 0.983 ✓ | 0.974 | 1.8% | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.0835 | 1.00 |
| connections=8 (same wire) | 0.3144 | 636.2 ops/s | 0.998 | 0.994 ✓ | 0.992 | 0.5% | 4 | 0.0 | 400.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 8% | 0.0845 | 0.96 |

**Cells capped or missing their target:** rtt20-1g/W2, rtt20-1g/W4r

