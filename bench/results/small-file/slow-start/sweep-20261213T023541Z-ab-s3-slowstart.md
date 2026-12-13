# Sweep 20261213T023541Z (ab-s3-slowstart)

target `s3`, scale `default`, knobs build=after; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 16, budget 20 min; wall 144 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 10 = 5 blocks (target reached; needed 10; expected false-fail 1%); 10 contended round(s); load 2.2-2.3; 0.13 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.1006 | 1,987 ops/s | 1.000 |  |  |  | 5 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 26% | 0.137 |  |
| default-aa (same wire) | 0.09757 | 2,050 ops/s | 1.016 | 1.001 ✓ | 1.001 | 2.0% | 5 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 27% | 0.135 | 0.99 |
| build=after (best, exploratory; same wire) | 0.08404 | 2,380 ops/s | 1.207 | 1.190 ✓ | 1.190 | 2.0% | 5 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 31% | 0.153 | 1.10 |

A/A noise: sd(log ratio) 0.0301 per pair (df 4, 80% upper limit 0.0468), A/A ratio 1.016 (lower 1.001); deadband for 5% false changes (t, df 4): 6.6% (1 pair), 2.3% (8), 1.1% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 8.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 122 rounds needed); needed 122; expected false-fail 41%); **CAPPED: target not reached**; 16 contended round(s); load 2.3-5.4; 0.59 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2096 | 954.9 ops/s | 1.000 |  |  |  | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 13% | 0.204 |  |
| default-aa (same wire) | 0.2042 | 979.5 ops/s | 1.017 | 0.965 ✓ | 0.965 | 7.4% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 13% | 0.204 | 1.01 |
| build=after (same wire) | 0.2117 | 944.9 ops/s | 1.013 | 0.983 ✓ | 0.983 | 4.0% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 12% | 0.21 | 1.02 |

A/A noise: sd(log ratio) 0.1499 per pair (df 7, 80% upper limit 0.2029), A/A ratio 1.017 (lower 0.965); deadband for 5% false changes (t, df 7): 32.9% (1 pair), 10.6% (8), 5.2% (32); pairs to detect a 5% gain (80% power): 74; rounds for ±3%: 74.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 30 rounds needed); needed 30; expected false-fail 4%); **CAPPED: target not reached**; 10 contended round(s); load 4.6-5.9; 0.53 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4026 | 496.8 ops/s | 1.000 |  |  |  | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 65% | 0.298 |  |
| default-aa (same wire) | 0.3982 | 502.3 ops/s | 1.013 | 0.994 ✓ | 0.994 | 2.5% | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 66% | 0.287 | 0.96 |
| build=after (same wire) | 0.538 | 371.8 ops/s | 0.714 | 0.683 | 0.683 | 6.1% | 8 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 49% | 0.342 | 1.14 |

A/A noise: sd(log ratio) 0.0524 per pair (df 7, 80% upper limit 0.0709), A/A ratio 1.013 (lower 0.994); deadband for 5% false changes (t, df 7): 10.4% (1 pair), 3.6% (8), 1.8% (32); pairs to detect a 5% gain (80% power): 9; rounds for ±3%: 14.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 16 = 8 blocks (capped by max_rounds (16 < 126 rounds needed); needed 126; expected false-fail 42%); **CAPPED: target not reached**; 16 contended round(s); load 3.3-5.1; 0.89 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4624 | 432.5 ops/s | 1.000 |  |  |  | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 57% | 0.229 |  |
| default-aa (same wire) | 0.4868 | 412.4 ops/s | 0.996 | 0.968 ✓ | 0.968 | 3.8% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 54% | 0.232 | 1.02 |
| build=after (same wire) | 0.5237 | 381.9 ops/s | 0.983 | 0.960 ✓ | 0.960 | 3.2% | 8 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 50% | 0.233 | 1.01 |

A/A noise: sd(log ratio) 0.0796 per pair (df 7, 80% upper limit 0.1077), A/A ratio 0.996 (lower 0.968); deadband for 5% false changes (t, df 7): 16.3% (1 pair), 5.5% (8), 2.7% (32); pairs to detect a 5% gain (80% power): 21; rounds for ±3%: 24.

**Cells capped or missing their target:** rtt20-1g/W4w, rtt80-100m/W4r, rtt80-100m/W4w


## Builds (A/B harness)

* `default`, `default-aa`: before — `{'pythonpath': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before', 'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/before/fsfast/_core.abi3.so', 'sha1': '1e64f6cedcb478616c9f1305c9a896bca3fb6e38'}`
* `build=after`: after — `{'core': '/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/after/fsfast/_core.abi3.so', 'sha1': 'afbd5897a1ae7c9b78c871edfad4e3b7fbbc682b'}`

