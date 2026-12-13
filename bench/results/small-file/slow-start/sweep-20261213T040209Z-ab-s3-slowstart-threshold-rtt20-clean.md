# Sweep 20261213T040209Z (ab-s3-slowstart-threshold-rtt20-clean)

target `s3`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 15 min; wall 36 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 18 rounds needed); needed 18; expected false-fail 1%); **CAPPED: target not reached**; 16 contended round(s); load 0.1-0.2; 0.13 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.09853 | 2,030 ops/s | 1.000 |  |  |  | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.132 |  |
| default-aa (same wire) | 0.09923 | 2,015 ops/s | 0.994 | 0.981 ✓ | 0.981 | 1.8% | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 26% | 0.134 | 0.99 |
| build=after (same wire) | 0.09981 | 2,004 ops/s | 0.993 | 0.983 ✓ | 0.983 | 1.3% | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 26% | 0.138 | 1.03 |

A/A noise: sd(log ratio) 0.0368 per pair (df 7, 80% upper limit 0.0498), A/A ratio 0.994 (lower 0.981); deadband for 5% false changes (t, df 7): 7.2% (1 pair), 2.5% (8), 1.2% (32); pairs to detect a 5% gain (80% power): 5; rounds for ±3%: 10.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 32 rounds needed); needed 32; expected false-fail 5%); **CAPPED: target not reached**; 16 contended round(s); load 0.1-2.3; 0.37 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.1301 | 1,537 ops/s | 1.000 |  |  |  | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 20% | 0.199 |  |
| default-aa (same wire) | 0.1311 | 1,526 ops/s | 0.999 | 0.978 ✓ | 0.978 | 2.9% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 20% | 0.2 | 1.02 |
| build=after (best, exploratory; same wire) | 0.1299 | 1,539 ops/s | 1.000 | 0.969 ✓ | 0.969 | 4.2% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 20% | 0.193 | 0.97 |

A/A noise: sd(log ratio) 0.0600 per pair (df 7, 80% upper limit 0.0813), A/A ratio 0.999 (lower 0.978); deadband for 5% false changes (t, df 7): 12.0% (1 pair), 4.1% (8), 2.0% (32); pairs to detect a 5% gain (80% power): 12; rounds for ±3%: 16.

**Cells capped or missing their target:** rtt20-1g/W4r, rtt20-1g/W4w


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before2', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before2/fsfast/_core.abi3.so', 'sha1': '295a15e915b580eef59c278d6195d4e27a1f2aa1'}`
* `build=after`: after — `{'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/after2/fsfast/_core.abi3.so', 'sha1': '1054b6a044d9735a8343a8fed34d7f33f7b8b42e'}`

