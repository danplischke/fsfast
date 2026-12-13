# Sweep 20261213T031836Z (ab-http-w2threads)

target `http`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 10 min; wall 92 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 88% of the link: no knob can beat it here); load 0.1-0.5; 0.34 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.304 | 110.4 MB/s | 1.000 |  |  |  | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 88% | 3.24 |  |
| default-aa (same wire) | 0.303 | 110.8 MB/s | 1.005 | 0.997 ✓ | 0.997 | 1.3% | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 89% | 3.18 | 0.97 |
| build=after (best, exploratory; same wire) | 0.3005 | 111.7 MB/s | 1.010 | 1.007 ✓ | 1.007 | 0.5% | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 89% | 3.44 | 1.04 |

A/A noise: sd(log ratio) 0.0105 per pair (df 2, 80% upper limit 0.0222), A/A ratio 1.005 (lower 0.997); deadband for 5% false changes (t, df 2): 3.1% (1 pair), 1.1% (8), 0.5% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 6.

## rtt80-100m / W2 (w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), or cat_file() from w2_concurrency threads)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); **LINK-BOUND** (default at 93% of the link: no knob can beat it here); load 0.1-0.4; 2.98 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 2.887 | 11.6 MB/s | 1.000 |  |  |  | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 93% | 7.42 |  |
| default-aa (same wire) | 2.887 | 11.6 MB/s | 1.000 | 1.000 ✓ | 1.000 | 0.1% | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 93% | 7.75 | 1.05 |
| build=after (same wire) | 2.887 | 11.6 MB/s | 1.000 | 1.000 ✓ | 1.000 | 0.1% | 3 | 32.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.1 |  | 93% | 9.32 | 1.28 |

A/A noise: sd(log ratio) 0.0008 per pair (df 2, 80% upper limit 0.0018), A/A ratio 1.000 (lower 1.000); deadband for 5% false changes (t, df 2): 0.2% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/ceb2b8c', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/ceb2b8c/fsfast/_core.abi3.so', 'sha1': 'be88d85db2179831d3a83b784a095d8867914e7b'}`
* `build=after`: after — `{'core': '/home/user/fsfast/python/fsfast/_core.abi3.so', 'sha1': 'ac01d05640dbd0c2c693a9532f069cd58984fd06'}`

