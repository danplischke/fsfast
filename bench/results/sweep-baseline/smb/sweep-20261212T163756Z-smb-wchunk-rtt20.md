# Sweep 20261212T163756Z (smb-wchunk-rtt20)

target `smb`, scale `default`, knobs write_chunk_size=1M,4M,8M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 64 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 8 = 4 blocks (capped by max_rounds (8 < 30 rounds needed); needed 30; expected false-fail 22%); **CAPPED: target not reached**; **NETWORK CHECK FAILED** (8 iteration(s) with TTFB below 16.0 ms, min 8452.0); load 0.3-0.4; 1.44 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.278 | 105.0 MB/s | 1.000 |  |  |  | 4 | 0.0 | 65.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 0.687 |  |
| write_chunk_size=1M | 1.279 | 104.9 MB/s | 1.002 | 0.968 ✓ | 0.944 | 5.1% | 4 | 0.0 | 129.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 0.743 | 1.10 |
| write_chunk_size=4M | 1.28 | 104.8 MB/s | 0.991 | 0.977 ✓ | 0.968 | 2.0% | 4 | 0.0 | 33.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 0.582 | 0.86 |
| write_chunk_size=8M | 1.284 | 104.5 MB/s | 1.003 | 0.976 ✓ | 0.957 | 4.0% | 4 | 0.0 | 17.0 | 0.0 | 0.0 | 1.00 |  |  | 84% | 0.534 | 0.81 |

**Cells capped or missing their target:** rtt20-1g/W1w

