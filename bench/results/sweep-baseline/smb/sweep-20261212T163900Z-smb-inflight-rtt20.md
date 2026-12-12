# Sweep 20261212T163900Z (smb-inflight-rtt20)

target `smb`, scale `default`, knobs max_inflight=8,32; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 93 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.5-0.7; 1.42 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.223 | 109.7 MB/s | 1.000 |  |  |  | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.34 |  |
| max_inflight=8 (best, exploratory; same wire) | 1.211 | 110.8 MB/s | 1.002 | 0.991 ✓ | 0.985 | 1.8% | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 89% | 1.32 | 0.99 |
| max_inflight=32 (same wire) | 1.217 | 110.3 MB/s | 1.000 | 0.995 ✓ | 0.992 | 0.8% | 3 | 64.0 | 2.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 88% | 1.35 | 1.00 |

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 28 rounds needed); needed 28; expected false-fail 20%); **CAPPED: target not reached**; **LINK-BOUND** (default at 86% of the link: no knob can beat it here); load 0.9-1.4; 1.49 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.246 | 107.8 MB/s | 1.000 |  |  |  | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 86% | 0.663 |  |
| max_inflight=8 (best, exploratory; same wire) | 1.213 | 110.6 MB/s | 1.011 | 0.983 ✓ | 0.971 | 4.1% | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 88% | 0.716 | 1.06 |
| max_inflight=32 (same wire) | 1.277 | 105.1 MB/s | 0.997 | 0.973 ✓ | 0.963 | 3.5% | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 0.712 | 1.04 |

**Cells capped or missing their target:** rtt20-1g/W1w

