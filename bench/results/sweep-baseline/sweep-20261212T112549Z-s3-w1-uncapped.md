# Sweep 20261212T112549Z (s3-w1-uncapped)

target `s3`, scale `default`, knobs request_size=16M,32M, default_block_size=8M,16M,32M; pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 12, budget 20 min; wall 232 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20 / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 12 = 6 blocks (capped by max_rounds (12 < 20 rounds needed); needed 20; expected false-fail 4%); **CAPPED: target not reached**; 12 contended round(s); load 0.1-1.7; 0.32 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2779 | 483.0 MB/s | 1.000 |  |  |  | 6 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.875 |  |
| default-aa (same wire) | 0.2823 | 475.5 MB/s | 0.985 | 0.971 ✓ | 0.967 | 1.9% | 6 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.893 | 1.03 |
| request_size=16M | 0.2906 | 461.9 MB/s | 0.954 | 0.935 | 0.928 | 2.8% | 6 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.925 | 1.05 |
| request_size=32M | 0.3168 | 423.7 MB/s | 0.875 | 0.858 | 0.852 | 2.8% | 6 | 6.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 1.06 | 1.20 |

A/A noise: sd(log ratio) 0.0329 per pair (df 5, 80% upper limit 0.0480), A/A ratio 0.985 (lower 0.971); deadband for 5% false changes (t, df 5): 6.8% (1 pair), 2.4% (8), 1.2% (32); pairs to detect a 5% gain (80% power): 4; rounds for ±3%: 8.

## rtt20 / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 12 = 6 blocks (capped by max_rounds (12 < 4220 rounds needed); needed 4220; expected false-fail 86%); **CAPPED: target not reached**; 12 contended round(s); load 1.7-3.3; 0.76 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.7129 | 188.5 MB/s | 1.000 |  |  |  | 6 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.69 |  |
| default-aa (same wire) | 0.8811 | 153.4 MB/s | 0.887 | 0.731 | 0.653 | 30.3% | 6 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.72 | 1.02 |
| default_block_size=8M (best, exploratory) | 0.4902 | 273.8 MB/s | 1.423 | 1.121 ✓ | 0.975 | 38.6% | 6 | 0.0 | 18.0 | 0.0 | 0.0 | 1.00 |  |  |  | 2.76 | 0.74 |
| default_block_size=16M | 0.5461 | 245.9 MB/s | 1.360 | 1.182 ✓ | 1.090 | 21.1% | 6 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.35 | 0.90 |
| default_block_size=32M | 0.5889 | 228.0 MB/s | 1.218 | 1.005 ✓ | 0.899 | 29.9% | 6 | 0.0 | 6.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.68 | 0.99 |

A/A noise: sd(log ratio) 0.4544 per pair (df 5, 80% upper limit 0.6639), A/A ratio 0.887 (lower 0.731); deadband for 5% false changes (t, df 5): 149.8% (1 pair), 38.2% (8), 17.6% (32); pairs to detect a 5% gain (80% power): 748; rounds for ±3%: 644.

## rtt80 / W1r (open('rb') + read(chunk) to EOF of the large object)

rounds 12 = 6 blocks (capped by max_rounds (12 < 22 rounds needed); needed 22; expected false-fail 5%); **CAPPED: target not reached**; 12 contended round(s); load 1.9-3.8; 0.62 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.5161 | 260.0 MB/s | 1.000 |  |  |  | 6 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.889 |  |
| default-aa (same wire) | 0.5151 | 260.6 MB/s | 1.013 | 0.982 ✓ | 0.971 | 4.4% | 6 | 17.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.868 | 0.90 |
| request_size=16M | 0.523 | 256.6 MB/s | 0.990 | 0.964 ✓ | 0.954 | 3.8% | 6 | 9.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.854 | 0.88 |
| request_size=32M | 0.5521 | 243.1 MB/s | 0.944 | 0.931 | 0.926 | 1.9% | 6 | 6.0 | 0.0 | 0.0 | 0.0 | 1.00 | 0.0 |  |  | 0.882 | 0.91 |

A/A noise: sd(log ratio) 0.0738 per pair (df 5, 80% upper limit 0.1079), A/A ratio 1.013 (lower 0.982); deadband for 5% false changes (t, df 5): 16.0% (1 pair), 5.4% (8), 2.7% (32); pairs to detect a 5% gain (80% power): 20; rounds for ±3%: 22.

## rtt80 / W1w (open('wb') + write(chunk) of a size-byte object)

rounds 12 = 6 blocks (capped by max_rounds (12 < 288 rounds needed); needed 288; expected false-fail 70%); **CAPPED: target not reached**; 12 contended round(s); load 2.6-3.5; 1.02 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 0.8386 | 160.1 MB/s | 1.000 |  |  |  | 6 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.75 |  |
| default-aa (same wire) | 0.8299 | 161.7 MB/s | 1.034 | 0.952 ✓ | 0.907 | 12.0% | 6 | 0.0 | 5.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.69 | 0.97 |
| default_block_size=8M | 0.6932 | 193.6 MB/s | 1.248 | 1.181 ✓ | 1.143 | 7.9% | 6 | 0.0 | 18.0 | 0.0 | 0.0 | 1.00 |  |  |  | 2.78 | 0.73 |
| default_block_size=16M (best, exploratory) | 0.6889 | 194.9 MB/s | 1.175 | 1.050 ✓ | 0.984 | 16.5% | 6 | 0.0 | 10.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.42 | 0.92 |
| default_block_size=32M | 0.7779 | 172.5 MB/s | 1.084 | 0.992 ✓ | 0.942 | 12.9% | 6 | 0.0 | 6.0 | 0.0 | 0.0 | 1.00 |  |  |  | 3.89 | 1.03 |

A/A noise: sd(log ratio) 0.1950 per pair (df 5, 80% upper limit 0.2849), A/A ratio 1.034 (lower 0.952); deadband for 5% false changes (t, df 5): 48.1% (1 pair), 14.9% (8), 7.2% (32); pairs to detect a 5% gain (80% power): 138; rounds for ±3%: 122.

**Cells capped or missing their target:** rtt20/W1r, rtt20/W1w, rtt80/W1r, rtt80/W1w

