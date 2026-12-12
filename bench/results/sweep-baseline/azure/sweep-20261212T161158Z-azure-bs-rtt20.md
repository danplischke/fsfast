# Sweep 20261212T161158Z (azure-bs-rtt20)

target `azure`, scale `default`, knobs blocksize=4M,16M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 188 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); **LINK-BOUND** (default at 90% of the link: no knob can beat it here); 8 contended round(s); load 0.7-3.5; 1.23 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 1.194 | 112.4 MB/s | 1.000 |  |  |  | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.69 |  |
| blocksize=4M (best, exploratory; same wire) | 1.188 | 113.0 MB/s | 1.005 | 0.996 ✓ | 0.990 | 1.2% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.64 | 1.00 |
| blocksize=16M (same wire) | 1.193 | 112.5 MB/s | 0.998 | 0.987 ✓ | 0.979 | 1.7% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.6 | 0.96 |
| blocksize=32M (same wire) | 1.196 | 112.3 MB/s | 0.999 | 0.989 ✓ | 0.982 | 1.4% | 4 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  | 90% | 1.59 | 0.96 |

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 40 rounds needed); needed 40; expected false-fail 35%); **CAPPED: target not reached**; 5 contended round(s); load 2.6-3.1; 2.94 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 2.864 | 46.9 MB/s | 1.000 |  |  |  | 4 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 37% | 0.354 |  |
| blocksize=4M (best, exploratory) | 2.68 | 50.1 MB/s | 1.060 | 1.022 ✓ | 0.996 | 5.3% | 4 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 40% | 0.448 | 1.23 |
| blocksize=16M | 2.892 | 46.4 MB/s | 0.992 | 0.960 ✓ | 0.937 | 4.9% | 4 | 0.0 | 9.0 | 0.0 | 0.0 | 1.00 |  |  | 37% | 1.18 | 3.70 |
| blocksize=32M | 3.082 | 43.6 MB/s | 0.936 | 0.904 | 0.882 | 5.1% | 4 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  | 35% | 1.88 | 5.46 |

**Cells capped or missing their target:** rtt20-1g/W1w

