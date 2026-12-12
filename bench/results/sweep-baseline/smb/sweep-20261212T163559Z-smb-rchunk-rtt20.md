# Sweep 20261212T163559Z (smb-rchunk-rtt20)

target `smb`, scale `default`, knobs read_chunk_size=1M,4M,8M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 117 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.1-0.2; 1.47 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.218 | 110.2 MB/s | 1.000 |  |  |  | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.3 |  |
| read_chunk_size=1M | 1.491 | 90.0 MB/s | 0.817 | 0.808 | 0.800 | 1.7% | 3 | 128.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 72% | 1.32 | 1.03 |
| read_chunk_size=4M | 1.219 | 110.1 MB/s | 1.001 | 0.993 ✓ | 0.986 | 1.2% | 3 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.49 | 1.14 |
| read_chunk_size=8M (best, exploratory) | 1.198 | 112.0 MB/s | 1.018 | 1.011 ✓ | 1.005 | 1.1% | 3 | 16.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.58 | 1.22 |

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 8 = 4 blocks (capped by max_rounds (8 < 20 rounds needed); needed 20; expected false-fail 11%); **CAPPED: target not reached**; **LINK-BOUND** (default at 86% of the link: no knob can beat it here); load 0.2-0.5; 1.47 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.253 | 107.1 MB/s | 1.000 |  |  |  | 4 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.02 |  |
| read_chunk_size=1M (best, exploratory) | 1.247 | 107.6 MB/s | 1.011 | 1.004 ✓ | 1.000 | 0.9% | 4 | 128.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 86% | 2.07 | 1.00 |
| read_chunk_size=4M | 1.257 | 106.8 MB/s | 0.995 | 0.971 ✓ | 0.954 | 3.6% | 4 | 32.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 85% | 2.06 | 1.02 |
| read_chunk_size=8M | 1.305 | 102.9 MB/s | 0.959 | 0.941 | 0.927 | 2.8% | 4 | 16.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 82% | 2.35 | 1.24 |

**Cells capped or missing their target:** rtt20-1g/W2

