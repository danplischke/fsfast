# Sweep 20261212T104500Z (s3-write-meta-rtt80)

target `s3`, scale `default`, knobs default_block_size=8M,16M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 10, budget 60 min; wall 2440 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt80-100m / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 10 = 5 blocks (capped by max_rounds (10 < 848 rounds needed); needed 848; expected false-fail 82%); **CAPPED: target not reached**; **LINK-BOUND** (default at 94% of the link: no knob can beat it here); load 0.6-1.2; 29.15 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 22.94 | 11.7 MB/s | 1.000 |  |  |  | 5 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 3.97 |  |
| default-aa (same wire) | 22.94 | 11.7 MB/s | 1.000 | 0.999 ✓ | 0.998 | 0.2% | 5 | 0.0 | 8.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 3.87 | 0.99 |
| default_block_size=8M (best, exploratory) | 22.77 | 11.8 MB/s | 0.981 | 0.966 ✓ | 0.957 | 2.2% | 5 | 0.0 | 34.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 3.15 | 0.79 |
| default_block_size=16M | 57.89 | 4.6 MB/s | 0.447 | 0.392 | 0.360 | 20.2% | 5 | 0.0 | 43.0 | 0.0 | 0.0 | 2.56 |  |  | 95% | 4.44 | 1.10 |
| default_block_size=32M | 22.86 | 11.7 MB/s | 1.004 | 1.003 ✓ | 1.003 | 0.0% | 5 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  | 94% | 3.89 | 0.99 |

A/A noise: sd(log ratio) 0.0024 per pair (df 4, 80% upper limit 0.0038), A/A ratio 1.000 (lower 0.999); deadband for 5% false changes (t, df 4): 0.5% (1 pair), 0.2% (8), 0.1% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); load 0.6-1.3; 0.96 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.864 | 578.7 ops/s | 1.000 |  |  |  | 3 | 500.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 8000.0 | 76% | 0.339 |  |
| default-aa (same wire) | 0.8556 | 584.4 ops/s | 1.007 | 0.992 ✓ | 0.992 | 2.4% | 3 | 500.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 8000.0 | 77% | 0.342 | 1.01 |

A/A noise: sd(log ratio) 0.0199 per pair (df 2, 80% upper limit 0.0421), A/A ratio 1.007 (lower 0.992); deadband for 5% false changes (t, df 2): 6.0% (1 pair), 2.1% (8), 1.0% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 6.

## rtt80-100m / W4w (pipe() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); 6 contended round(s); load 1.1-2.0; 1.65 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.903 | 553.7 ops/s | 1.000 |  |  |  | 3 | 0.0 | 500.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 73% | 0.258 |  |
| default-aa (same wire) | 0.9001 | 555.5 ops/s | 1.006 | 1.003 ✓ | 1.003 | 0.5% | 3 | 0.0 | 500.0 | 0.0 | 0.0 | 1.00 |  | 0.0 | 73% | 0.26 | 1.01 |

A/A noise: sd(log ratio) 0.0042 per pair (df 2, 80% upper limit 0.0089), A/A ratio 1.006 (lower 1.003); deadband for 5% false changes (t, df 2): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 1%); load 1.9-2.1; 0.58 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.4824 | 4.1 ops/s | 1.000 |  |  |  | 3 | 0.0 | 0.0 | 4.0 | 0.0 |  |  | 782.8 | 13% | 12.1 |  |
| default-aa (same wire) | 0.4837 | 4.1 ops/s | 1.009 | 0.999 ✓ | 0.999 | 1.5% | 3 | 0.0 | 0.0 | 4.0 | 0.0 |  |  | 782.8 | 13% | 11.3 | 0.93 |

A/A noise: sd(log ratio) 0.0128 per pair (df 2, 80% upper limit 0.0272), A/A ratio 1.009 (lower 0.999); deadband for 5% false changes (t, df 2): 3.8% (1 pair), 1.3% (8), 0.7% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt80-100m / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 1.5-1.9; 1.21 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 1.113 | 3.6 ops/s | 1.000 |  |  |  | 3 | 1.0 | 0.0 | 27.0 | 0.0 |  |  | 1200.1 | 9% | 11.5 |  |
| default-aa (same wire) | 1.112 | 3.6 ops/s | 1.000 | 0.997 ✓ | 0.997 | 0.4% | 3 | 1.0 | 0.0 | 27.0 | 0.0 |  |  | 1200.1 | 9% | 11.2 | 0.97 |

A/A noise: sd(log ratio) 0.0031 per pair (df 2, 80% upper limit 0.0065), A/A ratio 1.000 (lower 0.997); deadband for 5% false changes (t, df 2): 0.9% (1 pair), 0.3% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

## rtt80-100m / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 0.0-0.7; 26.08 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 26 | 9.6 ops/s | 1.000 |  |  |  | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 21.1 | 0% | 0.753 |  |
| default-aa (same wire) | 25.98 | 9.6 ops/s | 1.000 | 0.997 ✓ | 0.997 | 0.5% | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 21.1 | 0% | 0.752 | 1.00 |

A/A noise: sd(log ratio) 0.0041 per pair (df 2, 80% upper limit 0.0086), A/A ratio 1.000 (lower 0.997); deadband for 5% false changes (t, df 2): 1.2% (1 pair), 0.4% (8), 0.2% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt80-100m/W1w

