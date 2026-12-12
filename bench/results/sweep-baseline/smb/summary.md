# smb baseline sweep summary

Generated from the sweep documents in this directory. Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T151743Z-smb-noise-rtt20` | rtt20-1g | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 6.4 min |
| `sweep-20261212T152406Z-smb-noise-rtt80` | rtt80-100m | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 16.3 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 110.4 MB/s | 0.2% | 88% | 6 (3) | 0.001 (0.002, 2) | 0.993 (0.992) | 4 | 64 GET + 2 PUT | ok (108.4 ms) | 0/6 | 0.1-0.6 |  |
| rtt20-1g | W1w (LB) | 109.9 MB/s | 3.7% | 88% | 8 (4) | 0.063 (0.109, 3) | 0.990 (0.954) | 18 | 65 PUT | ok (17.1 ms) | 0/8 | 0.5-0.8 | capped |
| rtt20-1g | W2 (LB) | 106.6 MB/s | 0.6% | 85% | 8 (4) | 0.022 (0.038, 3) | 0.998 (0.985) | 6 | 64 GET + 2 PUT | ok (589.8 ms) | 0/8 | 0.6-1.0 | capped |
| rtt20-1g | W3 | 5.8 MB/s | 1.1% | 5% | 8 (4) | 0.017 (0.030, 3) | 0.988 (0.978) | 6 | 100 GET + 2 PUT | ok (22.5 ms) | 0/8 | 0.4-0.9 |  |
| rtt20-1g | W3c | 35.0 MB/s | 0.9% | 29% | 6 (3) | 0.007 (0.014, 2) | 1.000 (0.995) | 4 | 94 GET + 8 PUT | ok (23.7 ms) | 0/6 | 0.4-0.4 |  |
| rtt20-1g | W4r | 1,061 ops/s | 1.9% | 14% | 6 (3) | 0.014 (0.030, 2) | 1.009 (0.998) | 6 | 200 GET | ok (23.3 ms) | 0/6 | 0.4-0.4 |  |
| rtt20-1g | W4w | 1,072 ops/s | 2.0% | 14% | 6 (3) | 0.009 (0.018, 2) | 0.996 (0.989) | 4 | 200 PUT | ok (23.3 ms) | 0/6 | 0.3-0.4 |  |
| rtt20-1g | W5 | 17.0 ops/s | 5.1% | 0% | 8 (4) | 0.049 (0.084, 3) | 0.996 (0.968) | 12 | 1 GET + 2 LIST | FAILED | 0/8 | 0.4-0.4 | capped |
| rtt20-1g | W5d | 1.9 ops/s | 0.5% | 0% | 6 (3) | 0.007 (0.016, 2) | 1.005 (0.999) | 4 | 3 GET + 292 LIST | FAILED | 0/6 | 0.3-0.4 |  |
| rtt20-1g | W6 | 43.8 ops/s | 0.9% | 0% | 6 (3) | 0.009 (0.020, 2) | 0.999 (0.992) | 6 | 250 GET | FAILED | 0/6 | 0.3-0.5 |  |
| rtt80-100m | W1r (LB) | 11.3 MB/s | 0.7% | 90% | 6 (3) | 0.007 (0.014, 2) | 1.004 (0.999) | 4 | 32 GET + 2 PUT | ok (917.5 ms) | 0/6 | 0.2-0.5 |  |
| rtt80-100m | W1w (LB) | 11.1 MB/s | 2.8% | 89% | 8 (4) | 0.045 (0.077, 3) | 1.011 (0.985) | 12 | 33 PUT | ok (179.7 ms) | 0/8 | 0.1-0.7 | capped |
| rtt80-100m | W2 (LB) | 11.4 MB/s | 0.1% | 91% | 6 (3) | 0.001 (0.003, 2) | 1.001 (1.000) | 4 | 32 GET + 2 PUT | ok (2971.0 ms) | 0/6 | 0.3-0.6 |  |
| rtt80-100m | W3 | 1.5 MB/s | 0.8% | 13% | 6 (3) | 0.000 (0.000, 2) | 1.000 (1.000) | 4 | 50 GET + 2 PUT | ok (89.0 ms) | 0/6 | 0.1-0.3 |  |
| rtt80-100m | W3c | 6.4 MB/s | 5.2% | 52% | 6 (3) | 0.002 (0.004, 2) | 1.000 (0.999) | 4 | 46.5 GET + 4 PUT | ok (166.6 ms) | 0/6 | 0.0-0.1 |  |
| rtt80-100m | W4r | 290.5 ops/s | 1.3% | 38% | 8 (4) | 0.020 (0.035, 3) | 1.003 (0.992) | 6 | 200 GET | ok (94.5 ms) | 0/8 | 0.0-0.2 |  |
| rtt80-100m | W4w | 288.0 ops/s | 1.2% | 38% | 6 (3) | 0.011 (0.023, 2) | 0.992 (0.983) | 6 | 200 PUT | ok (94.9 ms) | 0/6 | 0.1-0.8 |  |
| rtt80-100m | W5 | 3.2 ops/s | 0.6% | 0% | 6 (3) | 0.009 (0.018, 2) | 1.009 (1.002) | 4 | 1 GET + 2 LIST | FAILED | 0/6 | 0.5-0.7 |  |
| rtt80-100m | W5d | 1.2 ops/s | 0.2% | 0% | 6 (3) | 0.002 (0.004, 2) | 0.999 (0.998) | 4 | 3 GET + 84 LIST | FAILED | 0/6 | 0.3-0.5 |  |
| rtt80-100m | W6 | 11.1 ops/s | 0.1% | 0% | 6 (3) | 0.005 (0.010, 2) | 0.998 (0.995) | 4 | 100 GET | FAILED | 0/6 | 0.0-0.4 |  |

## Knob configs against the default

ratio = throughput config ÷ default (geometric mean over blocks); lower = one-sided 90% bound; adj = Bonferroni-adjusted for the cell's grid. Exploratory: a pick from this table needs a `--candidate` confirmation sweep.

| profile | cell | config | ratio | lower 90% | adj | requests/iter (default → config) | notes |
|---|---|---|---|---|---|---|---|

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| smb all cells | 20 | 0.0255 | 46 | 0.0282 | 4.4 / 1.5 / 0.76% | 0.84% | 2 / 3 | 3 / 3 |
| smb rtt20-1g | 10 | 0.0304 | 24 | 0.0351 | 5.3 / 1.9 / 0.92% | 1.07% | 3 / 4 | 4 / 5 |
| smb rtt80-100m | 10 | 0.0188 | 22 | 0.0219 | 3.3 / 1.2 / 0.57% | 0.67% | 1 / 2 | 2 / 2 |
| smb writes (W1w, W4w) | 4 | 0.0428 | 10 | 0.0544 | 8.1 / 2.8 / 1.38% | 1.76% | 6 / 10 | 7 / 12 |
| smb reads + metadata | 16 | 0.0180 | 36 | 0.0202 | 3.1 / 1.1 / 0.54% | 0.60% | 1 / 2 | 2 / 2 |
