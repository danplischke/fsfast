# Sweep 20261213T034613Z (ab-azure-lph32)

target `azure`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 6 min; wall 25 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); load 0.4-0.9; 0.71 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.611 | 327.3 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 43% | 0.258 |  |
| default-aa (same wire) | 0.6136 | 326.0 ops/s | 1.002 | 0.989 ✓ | 0.989 | 2.0% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 43% | 0.261 | 1.00 |
| build=after (same wire) | 0.6116 | 327.0 ops/s | 1.002 | 0.994 ✓ | 0.994 | 1.3% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 43% | 0.259 | 1.00 |

A/A noise: sd(log ratio) 0.0169 per pair (df 2, 80% upper limit 0.0358), A/A ratio 1.002 (lower 0.989); deadband for 5% false changes (t, df 2): 5.1% (1 pair), 1.8% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/ceb2b8c', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/ceb2b8c/fsfast/_core.abi3.so', 'sha1': 'be88d85db2179831d3a83b784a095d8867914e7b'}`
* `build=after`: after — `{'core': '/home/user/fsfast/python/fsfast/_core.abi3.so', 'sha1': 'ac01d05640dbd0c2c693a9532f069cd58984fd06'}`

