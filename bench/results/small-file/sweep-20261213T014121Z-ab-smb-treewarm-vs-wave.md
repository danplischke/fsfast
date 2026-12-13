# Sweep 20261213T014121Z (ab-smb-treewarm-vs-wave)

target `smb`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 10 min; wall 29 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 0.0-0.1; 0.94 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.5089 | 393.0 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 52% | 0.122 |  |
| default-aa (same wire) | 0.523 | 382.4 ops/s | 0.974 | 0.964 ✓ | 0.964 | 1.6% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 50% | 0.114 | 0.95 |
| build=after (same wire) | 0.509 | 392.9 ops/s | 0.997 | 0.992 ✓ | 0.992 | 0.8% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 51% | 0.121 | 1.00 |

A/A noise: sd(log ratio) 0.0137 per pair (df 2, 80% upper limit 0.0290), A/A ratio 0.974 (lower 0.964); deadband for 5% false changes (t, df 2): 4.1% (1 pair), 1.4% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/pkg-mid', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/pkg-mid/fsfast/_core.abi3.so', 'sha1': '43949912f9289d0e766a505bcc9e95806bb9e63f'}`
* `build=after`: after — `{'core': '/home/user/fsfast/python/fsfast/_core.abi3.so', 'sha1': 'e6cb6d637242453621d5714ff2b96f2994bcff3c'}`

