# Sweep 20261213T024602Z (ab-s3-slowstart-threshold)

target `s3`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 20 min; wall 110 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 12 = 6 blocks (target reached; needed 12; expected false-fail 0%); 12 contended round(s); load 1.0-1.1; 0.13 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.1012 | 1,976 ops/s | 1.000 |  |  |  | 6 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 26% | 0.138 |  |
| default-aa (same wire) | 0.09897 | 2,021 ops/s | 1.009 | 0.989 ✓ | 0.989 | 2.7% | 6 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 26% | 0.137 | 0.99 |
| build=after (best, exploratory; same wire) | 0.09837 | 2,033 ops/s | 1.027 | 1.014 ✓ | 1.014 | 1.6% | 6 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.139 | 1.00 |

A/A noise: sd(log ratio) 0.0464 per pair (df 5, 80% upper limit 0.0677), A/A ratio 1.009 (lower 0.989); deadband for 5% false changes (t, df 5): 9.8% (1 pair), 3.4% (8), 1.7% (32); pairs to detect a 5% gain (80% power): 8; rounds for ±3%: 12.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 16 = 8 blocks (target reached; needed 16; expected false-fail 0%); 16 contended round(s); load 1.0-3.0; 0.34 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.1251 | 1,599 ops/s | 1.000 |  |  |  | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 21% | 0.192 |  |
| default-aa (same wire) | 0.1223 | 1,635 ops/s | 1.012 | 0.995 ✓ | 0.995 | 2.3% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 21% | 0.19 | 0.99 |
| build=after (best, exploratory; same wire) | 0.1208 | 1,656 ops/s | 1.018 | 1.002 ✓ | 1.002 | 2.2% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 22% | 0.183 | 0.96 |

A/A noise: sd(log ratio) 0.0476 per pair (df 7, 80% upper limit 0.0644), A/A ratio 1.012 (lower 0.995); deadband for 5% false changes (t, df 7): 9.4% (1 pair), 3.2% (8), 1.6% (32); pairs to detect a 5% gain (80% power): 8; rounds for ±3%: 12.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 3.1-3.4; 0.52 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4234 | 472.4 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 62% | 0.32 |  |
| default-aa (same wire) | 0.4292 | 466.0 ops/s | 0.987 | 0.978 ✓ | 0.978 | 1.5% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 61% | 0.315 | 0.98 |
| build=after (same wire) | 0.4244 | 471.2 ops/s | 0.998 | 0.993 ✓ | 0.993 | 0.9% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 62% | 0.318 | 0.99 |

A/A noise: sd(log ratio) 0.0125 per pair (df 2, 80% upper limit 0.0265), A/A ratio 0.987 (lower 0.978); deadband for 5% false changes (t, df 2): 3.7% (1 pair), 1.3% (8), 0.6% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 94 rounds needed); needed 94; expected false-fail 33%); **CAPPED: target not reached**; 16 contended round(s); load 2.7-3.5; 0.89 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.526 | 380.2 ops/s | 1.000 |  |  |  | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 50% | 0.239 |  |
| default-aa (same wire) | 0.525 | 380.9 ops/s | 0.995 | 0.962 ✓ | 0.962 | 4.5% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 50% | 0.234 | 0.98 |
| build=after (same wire) | 0.5265 | 379.8 ops/s | 1.009 | 0.967 ✓ | 0.967 | 5.8% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 50% | 0.237 | 0.98 |

A/A noise: sd(log ratio) 0.0937 per pair (df 7, 80% upper limit 0.1268), A/A ratio 0.995 (lower 0.962); deadband for 5% false changes (t, df 7): 19.4% (1 pair), 6.5% (8), 3.2% (32); pairs to detect a 5% gain (80% power): 29; rounds for ±3%: 32.

**Cells capped or missing their target:** rtt80-100m/W4w


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before2', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before2/fsfast/_core.abi3.so', 'sha1': '295a15e915b580eef59c278d6195d4e27a1f2aa1'}`
* `build=after`: after — `{'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/after2/fsfast/_core.abi3.so', 'sha1': '1054b6a044d9735a8343a8fed34d7f33f7b8b42e'}`

