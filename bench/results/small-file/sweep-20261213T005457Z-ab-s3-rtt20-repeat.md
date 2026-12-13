# Sweep 20261213T005457Z (ab-s3-rtt20-repeat)

target `s3`, scale `default`, knobs build=after; pilot 8, CI target ±3.0%, power 80% at ratio 1.00, max rounds 24, budget 10 min; wall 17 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 24 = 12 blocks (capped by max_rounds (24 < 28 rounds needed); needed 28; expected false-fail 2%); **CAPPED: target not reached**; 24 contended round(s); load 0.3-1.4; 0.14 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1033 | 1,936 ops/s | 1.000 |  |  |  | 12 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 25% | 0.178 |  |
| default-aa (same wire) | 0.104 | 1,923 ops/s | 0.984 | 0.974 ✓ | 0.974 | 1.3% | 12 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 25% | 0.17 | 0.98 |
| build=after (same wire) | 0.1044 | 1,915 ops/s | 0.987 | 0.974 ✓ | 0.974 | 1.8% | 12 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 25% | 0.177 | 1.00 |

A/A noise: sd(log ratio) 0.0342 per pair (df 11, 80% upper limit 0.0429), A/A ratio 0.984 (lower 0.974); deadband for 5% false changes (t, df 11): 6.3% (1 pair), 2.2% (8), 1.1% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 8.

**Cells capped or missing their target:** rtt20-1g/W4r


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/pkg-before', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/pkg-before/fsfast/_core.abi3.so', 'sha1': '8bec3fc4d0c4921aee711dc29d17325f7579662e'}`
* `build=after`: after — `{'core': '/home/user/fsfast/python/fsfast/_core.abi3.so', 'sha1': '43949912f9289d0e766a505bcc9e95806bb9e63f'}`

