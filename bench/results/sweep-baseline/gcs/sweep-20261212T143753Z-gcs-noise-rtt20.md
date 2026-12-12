# Sweep 20261212T143753Z (gcs-noise-rtt20)

target `gcs`, scale `default`, knobs (none); pilot 6, CI target ±3.0%, power 80% at ratio 1.00, max rounds 8, budget 40 min; wall 185 s.

Ratio = throughput config / default (geometric mean over blocks of two mirrored rounds); lower = one-sided 90% lower bound (t on block log ratios); ✓ when lower ≥ 0.95 and no iteration failed, FAIL (errors) when one did. adj = the bound at 90% Bonferroni-adjusted for the cell's grid (the level for a config picked from this grid). (best) is exploratory: confirm it in a new sweep with `--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / distinct bytes asked for; wasted = fetched bytes not asked for (data reads); resp = response bytes of metadata calls; link = share of the profile's rate.

## rtt20-1g / W3c (the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk))

rounds 8 = 4 blocks (target reached; needed 8; expected false-fail 1%); 4 contended round(s); load 1.3-1.4; 0.32 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/GiB | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2844 | 46.2 MB/s | 1.000 |  |  |  | 4 | 94.5 | 0.0 | 0.0 | 0.0 | 1.11 | 1.3 |  | 41% | 4.77 |  |
| default-aa (same wire) | 0.2854 | 46.0 MB/s | 0.997 | 0.983 ✓ | 0.983 | 2.1% | 4 | 94.5 | 0.0 | 0.0 | 0.0 | 1.11 | 1.3 |  | 41% | 4.69 | 0.98 |

A/A noise: sd(log ratio) 0.0250 per pair (df 3, 80% upper limit 0.0433), A/A ratio 0.997 (lower 0.983); deadband for 5% false changes (t, df 3): 6.1% (1 pair), 2.1% (8), 1.0% (32); pairs to detect a 5% gain (80% power): 3; rounds for ±3%: 8.

## rtt20-1g / W4r (cat() of w4_files small files)

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 2%); 6 contended round(s); load 1.3-1.3; 0.29 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2541 | 787.2 ops/s | 1.000 |  |  |  | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 10% | 0.193 |  |
| default-aa (same wire) | 0.2537 | 788.5 ops/s | 1.005 | 0.992 ✓ | 0.992 | 2.0% | 3 | 200.0 | 0.0 | 0.0 | 0.0 | 1.00 |  | 3200.0 | 10% | 0.192 | 0.95 |

A/A noise: sd(log ratio) 0.0168 per pair (df 2, 80% upper limit 0.0355), A/A ratio 1.005 (lower 0.992); deadband for 5% false changes (t, df 2): 5.0% (1 pair), 1.7% (8), 0.9% (32); pairs to detect a 5% gain (80% power): 2; rounds for ±3%: 6.

## rtt20-1g / W4w (pipe() of w4_files small files)

rounds 8 = 4 blocks (capped by max_rounds (8 < 28 rounds needed); needed 28; expected false-fail 22%); **CAPPED: target not reached**; 8 contended round(s); load 1.3-1.5; 0.61 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.3805 | 525.9 ops/s | 1.000 |  |  |  | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 198.8 | 7% | 0.377 |  |
| default-aa (same wire) | 0.3753 | 532.9 ops/s | 1.030 | 0.994 ✓ | 0.994 | 5.3% | 4 | 0.0 | 200.0 | 0.0 | 0.0 | 1.00 |  | 198.8 | 7% | 0.375 | 0.99 |

A/A noise: sd(log ratio) 0.0620 per pair (df 3, 80% upper limit 0.1072), A/A ratio 1.030 (lower 0.994); deadband for 5% false changes (t, df 3): 15.7% (1 pair), 5.3% (8), 2.6% (32); pairs to detect a 5% gain (80% power): 18; rounds for ±3%: 16.

## rtt20-1g / W5 (ls(detail=True) + find() of a flat w5_entries directory)

rounds 8 = 4 blocks (capped by max_rounds (8 < 44 rounds needed); needed 44; expected false-fail 36%); **CAPPED: target not reached**; load 1.3-1.5; 0.19 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.1503 | 13.3 ops/s | 1.000 |  |  |  | 4 | 0.0 | 0.0 | 2.0 | 0.0 |  |  | 1946.8 | 11% | 18.8 |  |
| default-aa (same wire) | 0.1513 | 13.2 ops/s | 0.980 | 0.946 | 0.946 | 5.2% | 4 | 0.0 | 0.0 | 2.0 | 0.0 |  |  | 1946.8 | 11% | 21.6 | 1.14 |

A/A noise: sd(log ratio) 0.0609 per pair (df 3, 80% upper limit 0.1052), A/A ratio 0.980 (lower 0.946); deadband for 5% false changes (t, df 3): 15.4% (1 pair), 5.2% (8), 2.6% (32); pairs to detect a 5% gain (80% power): 18; rounds for ±3%: 16.

## rtt20-1g / W5d (find() + walk() + glob() + du() of a w5_entries tree)

rounds 8 = 4 blocks (capped by max_rounds (8 < 16 rounds needed); needed 16; expected false-fail 7%); **CAPPED: target not reached**; load 1.8-1.9; 0.29 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 0.2504 | 16.0 ops/s | 1.000 |  |  |  | 4 | 0.0 | 0.0 | 3.0 | 0.0 |  |  | 2987.5 | 10% | 16.5 |  |
| default-aa (same wire) | 0.2431 | 16.5 ops/s | 1.014 | 0.993 ✓ | 0.993 | 3.0% | 4 | 0.0 | 0.0 | 3.0 | 0.0 |  |  | 2987.5 | 10% | 16 | 0.99 |

A/A noise: sd(log ratio) 0.0361 per pair (df 3, 80% upper limit 0.0623), A/A ratio 1.014 (lower 0.993); deadband for 5% false changes (t, df 3): 8.9% (1 pair), 3.0% (8), 1.5% (32); pairs to detect a 5% gain (80% power): 7; rounds for ±3%: 10.

## rtt20-1g / W6 (w6_ops info/exists/isdir calls (1 in 4 on a missing key))

rounds 6 = 3 blocks (target reached; needed 6; expected false-fail 0%); load 1.1-2.0; 6.35 s wall per config-iteration

| config | median s | thr | ratio | lower 90% | adj | ±CI | n | GET | PUT | LIST | free | ampl | wasted MiB | resp KiB | link | CPU s/1k ops | CPU ratio |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default (best, exploratory) | 6.331 | 39.5 ops/s | 1.000 |  |  |  | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 145.0 | 0% | 1.09 |  |
| default-aa (same wire) | 6.293 | 39.7 ops/s | 1.005 | 1.005 ✓ | 1.005 | 0.1% | 3 | 250.0 | 0.0 | 62.0 | 0.0 |  |  | 145.0 | 0% | 1.08 | 0.99 |

A/A noise: sd(log ratio) 0.0005 per pair (df 2, 80% upper limit 0.0010), A/A ratio 1.005 (lower 1.005); deadband for 5% false changes (t, df 2): 0.1% (1 pair), 0.1% (8), 0.0% (32); pairs to detect a 5% gain (80% power): 1; rounds for ±3%: 4.

**Cells capped or missing their target:** rtt20-1g/W4w, rtt20-1g/W5, rtt20-1g/W5d

