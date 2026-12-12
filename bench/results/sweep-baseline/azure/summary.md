# azure baseline sweep summary

Generated from the sweep documents in this directory. Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T145456Z-azure-noise-rtt20` | rtt20-1g | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 7.7 min |
| `sweep-20261212T150241Z-azure-noise-rtt80` | rtt80-100m | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 15.0 min |
| `sweep-20261212T161158Z-azure-bs-rtt20` | rtt20-1g | W1r W1w | blocksize=4M,16M,32M | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 3.1 min |
| `sweep-20261212T162510Z-azure-mc-rtt20` | rtt20-1g | W1r W2 W4r | max_concurrency=8,32 | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 4.8 min |
| `sweep-20261212T162959Z-azure-mc-rtt80` | rtt80-100m | W1r W2 W4r | max_concurrency=8,32 | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 6.0 min |
| `sweep-20261212T170157Z-azure-bs-rtt80` | rtt80-100m | W1w | blocksize=4M,16M,32M | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 3.6 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 111.5 MB/s | 0.8% | 89% | 6 (3) | 0.018 (0.039, 2) | 1.005 (0.991) | 6 | 17 GET | ok (23.0 ms) | 6/6 | 0.3-0.9 |  |
| rtt20-1g | W1w | 44.6 MB/s | 3.0% | 36% | 8 (4) | 0.076 (0.132, 3) | 0.997 (0.954) | 22 | 17 PUT | ok (1267.0 ms) | 3/8 | 1.5-2.7 | capped |
| rtt20-1g | W2 | 104.7 MB/s | 7.9% | 84% | 8 (4) | 0.070 (0.121, 3) | 1.018 (0.978) | 20 | 17 GET | ok (22.7 ms) | 8/8 | 1.7-3.0 | capped |
| rtt20-1g | W3 | 5.2 MB/s | 0.4% | 4% | 6 (3) | 0.014 (0.030, 2) | 1.001 (0.990) | 6 | 101 GET | ok (22.7 ms) | 0/6 | 1.6-2.7 |  |
| rtt20-1g | W3c | 30.9 MB/s | 5.3% | 28% | 6 (3) | 0.017 (0.036, 2) | 0.995 (0.982) | 6 | 95 GET | ok (22.5 ms) | 6/6 | 1.4-1.6 |  |
| rtt20-1g | W4r | 617.7 ops/s | 5.2% | 8% | 8 (4) | 0.042 (0.073, 3) | 1.006 (0.982) | 10 | 200 GET | ok (27.2 ms) | 5/8 | 1.4-1.7 | capped |
| rtt20-1g | W4w | 477.6 ops/s | 4.7% | 6% | 8 (4) | 0.037 (0.064, 3) | 0.975 (0.954) | 10 | 200 PUT | ok (35.2 ms) | 2/8 | 1.5-1.8 | capped |
| rtt20-1g | W5 | 7.8 ops/s | 12.9% | 4% | 8 (4) | 0.125 (0.216, 3) | 1.033 (0.961) | 54 | 2 GET + 2 LIST | ok (23.0 ms) | 0/8 | 1.7-1.8 | capped |
| rtt20-1g | W5d | 1.7 ops/s | 2.6% | 1% | 8 (4) | 0.027 (0.047, 3) | 1.012 (0.996) | 8 | 76 GET + 76 LIST | ok (23.4 ms) | 0/8 | 1.1-1.6 | capped |
| rtt20-1g | W6 | 33.9 ops/s | 0.9% | 0% | 6 (3) | 0.012 (0.025, 2) | 1.002 (0.993) | 6 | 250 GET + 62 LIST | ok (22.5 ms) | 0/6 | 0.1-0.9 |  |
| rtt80-100m | W1r (LB) | 11.6 MB/s | 0.9% | 93% | 6 (3) | 0.004 (0.009, 2) | 0.994 (0.991) | 4 | 9 GET | ok (83.4 ms) | 0/6 | 0.3-1.1 |  |
| rtt80-100m | W1w (LB) | 10.7 MB/s | 1.5% | 86% | 6 (3) | 0.017 (0.036, 2) | 1.005 (0.992) | 6 | 9 PUT | ok (5242.9 ms) | 0/6 | 0.7-1.4 |  |
| rtt80-100m | W2 (LB) | 11.5 MB/s | 0.2% | 92% | 6 (3) | 0.004 (0.009, 2) | 1.000 (0.996) | 4 | 9 GET | ok (83.1 ms) | 0/6 | 0.5-1.4 |  |
| rtt80-100m | W3 | 1.5 MB/s | 0.9% | 12% | 6 (3) | 0.003 (0.007, 2) | 1.000 (0.998) | 4 | 51 GET | ok (83.3 ms) | 0/6 | 0.3-1.2 |  |
| rtt80-100m | W3c | 5.6 MB/s | 9.3% | 52% | 8 (4) | 0.110 (0.191, 3) | 0.991 (0.930) | 42 | 44.5 GET | ok (83.2 ms) | 0/8 | 0.2-0.3 | capped |
| rtt80-100m | W4r | 207.2 ops/s | 0.9% | 27% | 6 (3) | 0.011 (0.024, 2) | 0.990 (0.982) | 6 | 200 GET | ok (90.2 ms) | 0/6 | 0.2-0.2 |  |
| rtt80-100m | W4w | 194.2 ops/s | 1.7% | 25% | 8 (4) | 0.042 (0.073, 3) | 1.018 (0.993) | 10 | 200 PUT | ok (90.5 ms) | 0/8 | 0.2-0.6 | capped |
| rtt80-100m | W5 | 4.2 ops/s | 5.4% | 23% | 8 (4) | 0.075 (0.129, 3) | 1.013 (0.970) | 22 | 2 GET + 2 LIST | ok (83.5 ms) | 0/8 | 0.5-0.6 | capped |
| rtt80-100m | W5d | 1.5 ops/s | 3.4% | 9% | 8 (4) | 0.021 (0.036, 3) | 0.996 (0.984) | 6 | 24 GET + 24 LIST | ok (90.1 ms) | 0/8 | 0.3-0.5 |  |
| rtt80-100m | W6 | 9.5 ops/s | 0.2% | 0% | 6 (3) | 0.003 (0.006, 2) | 1.000 (0.998) | 4 | 100 GET + 25 LIST | ok (85.0 ms) | 0/6 | 0.1-0.3 |  |

## Knob configs against the default

ratio = throughput config ÷ default (geometric mean over blocks); lower = one-sided 90% bound; adj = Bonferroni-adjusted for the cell's grid. Exploratory: a pick from this table needs a `--candidate` confirmation sweep.

| profile | cell | config | ratio | lower 90% | adj | requests/iter (default → config) | notes |
|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r | `blocksize=4M` | 1.005 | **0.996** | 0.990 | 17 GET → 17 GET | same wire, LB |
| rtt20-1g | W1r | `blocksize=16M` | 0.998 | **0.987** | 0.979 | 17 GET → 17 GET | same wire, LB |
| rtt20-1g | W1r | `blocksize=32M` | 0.999 | **0.989** | 0.982 | 17 GET → 17 GET | same wire, LB |
| rtt20-1g | W1w | `blocksize=4M` | 1.060 | **1.022** | 0.996 | 17 PUT → 33 PUT | capped |
| rtt20-1g | W1w | `blocksize=16M` | 0.992 | **0.960** | 0.937 | 17 PUT → 9 PUT | capped |
| rtt20-1g | W1w | `blocksize=32M` | 0.936 | **0.904** | 0.882 | 17 PUT → 5 PUT | capped |
| rtt20-1g | W1r | `max_concurrency=8` | 1.000 | **0.989** | 0.984 | 17 GET → 17 GET | same wire, LB |
| rtt20-1g | W1r | `max_concurrency=32` | 0.996 | **0.990** | 0.987 | 17 GET → 17 GET | same wire, LB |
| rtt20-1g | W2 | `max_concurrency=8` | 1.011 | **0.998** | 0.993 | 17 GET → 17 GET | same wire, capped |
| rtt20-1g | W2 | `max_concurrency=32` | 1.007 | **0.994** | 0.988 | 17 GET → 17 GET | same wire, capped |
| rtt20-1g | W4r | `max_concurrency=8` | 1.002 | **0.958** | 0.939 | 200 GET → 200 GET | same wire, capped |
| rtt20-1g | W4r | `max_concurrency=32` | 1.039 | **1.008** | 0.994 | 200 GET → 200 GET | same wire, capped |
| rtt80-100m | W1r | `max_concurrency=8` | 1.003 | **0.997** | 0.993 | 9 GET → 9 GET | same wire, LB |
| rtt80-100m | W1r | `max_concurrency=32` | 1.001 | **1.000** | 0.999 | 9 GET → 9 GET | same wire, LB |
| rtt80-100m | W2 | `max_concurrency=8` | 1.001 | **0.999** | 0.998 | 9 GET → 9 GET | same wire, LB |
| rtt80-100m | W2 | `max_concurrency=32` | 1.000 | **0.999** | 0.999 | 9 GET → 9 GET | same wire, LB |
| rtt80-100m | W4r | `max_concurrency=8` | 1.001 | **0.999** | 0.998 | 200 GET → 200 GET | same wire |
| rtt80-100m | W4r | `max_concurrency=32` | 0.997 | **0.994** | 0.993 | 200 GET → 200 GET | same wire |
| rtt80-100m | W1w | `blocksize=4M` | 1.030 | **1.017** | 1.005 | 9 PUT → 17 PUT | LB |
| rtt80-100m | W1w | `blocksize=16M` | 0.974 | **0.967** | 0.960 | 9 PUT → 5 PUT | LB |
| rtt80-100m | W1w | `blocksize=32M` | 0.936 | **0.923** | 0.912 | 9 PUT → 3 PUT | LB |

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| azure all cells | 20 | 0.0554 | 50 | 0.0609 | 9.7 / 3.3 / 1.66% | 1.82% | 9 / 10 | 10 / 12 |
| azure rtt20-1g | 10 | 0.0598 | 26 | 0.0685 | 10.7 / 3.7 / 1.82% | 2.09% | 10 / 13 | 12 / 16 |
| azure rtt80-100m | 10 | 0.0503 | 24 | 0.0580 | 9.0 / 3.1 / 1.53% | 1.77% | 8 / 10 | 9 / 12 |
| azure writes (W1w, W4w) | 4 | 0.0501 | 11 | 0.0629 | 9.4 / 3.2 / 1.60% | 2.02% | 8 / 12 | 10 / 15 |
| azure reads + metadata | 16 | 0.0569 | 39 | 0.0633 | 10.1 / 3.4 / 1.71% | 1.90% | 9 / 11 | 11 / 14 |
