# gcs baseline sweep summary

Generated from the sweep documents in this directory (and the earlier `../sweep-*-gcs-rtt20` document). Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T113210Z-gcs-rtt20` | rtt20-1g | W1r W1w W2 W3 | request_size=16M,32M, open.block_size=8M,32M | size=134217728, w2_ranges=32, w3_reads=100, w4_files=500, w5_entries=2000, w6_ops=1000, w5d_fanout=8 | 7.5 min |
| `sweep-20261212T143753Z-gcs-noise-rtt20` | rtt20-1g | W3c W4r W4w W5 W5d W6 | - | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 3.1 min |
| `sweep-20261212T144058Z-gcs-noise-rtt80` | rtt80-100m | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 14.0 min |
| `sweep-20261212T160535Z-gcs-knobs-rtt80` | rtt80-100m | W1r W1w | request_size=16M,32M, open.block_size=8M,32M | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 6.4 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 112.5 MB/s | 1.0% | 90% | 8 (4) | 0.012 (0.021, 3) | 1.002 (0.994) | 6 | 17 GET | ok (21.6 ms) | 0/8 | 0.5-1.9 |  |
| rtt20-1g | W1w | 26.8 MB/s | 8.0% | 21% | 10 (5) | 0.118 (0.184, 4) | 0.982 (0.927) | 48 | 10 PUT | ok (229.4 ms) | 0/10 | 0.9-1.6 | capped |
| rtt20-1g | W2 (LB) | 108.4 MB/s | 0.2% | 87% | 6 (3) | 0.010 (0.020, 2) | 0.998 (0.991) | 6 | 4 GET | ok (23.2 ms) | 0/6 | 1.2-1.5 |  |
| rtt20-1g | W3 | 5.8 MB/s | 0.6% | 5% | 6 (3) | 0.002 (0.005, 2) | 1.002 (1.000) | 4 | 101 GET | ok (21.9 ms) | 0/6 | 0.4-1.1 |  |
| rtt20-1g | W3c | 46.2 MB/s | 3.8% | 41% | 8 (4) | 0.025 (0.043, 3) | 0.997 (0.983) | 8 | 94.5 GET | ok (22.2 ms) | 4/8 | 1.3-1.4 |  |
| rtt20-1g | W4r | 787.2 ops/s | 1.8% | 10% | 6 (3) | 0.017 (0.036, 2) | 1.005 (0.992) | 6 | 200 GET | ok (22.6 ms) | 6/6 | 1.3-1.3 |  |
| rtt20-1g | W4w | 525.9 ops/s | 7.7% | 7% | 8 (4) | 0.062 (0.107, 3) | 1.030 (0.994) | 16 | 200 PUT | ok (30.6 ms) | 8/8 | 1.3-1.5 | capped |
| rtt20-1g | W5 | 13.3 ops/s | 6.1% | 11% | 8 (4) | 0.061 (0.105, 3) | 0.980 (0.946) | 16 | 2 LIST | ok (46.7 ms) | 0/8 | 1.3-1.5 | capped |
| rtt20-1g | W5d | 16.0 ops/s | 5.0% | 10% | 8 (4) | 0.036 (0.062, 3) | 1.014 (0.993) | 10 | 3 LIST | ok (54.4 ms) | 0/8 | 1.8-1.9 | capped |
| rtt20-1g | W6 | 39.5 ops/s | 0.4% | 0% | 6 (3) | 0.000 (0.001, 2) | 1.005 (1.005) | 4 | 250 GET + 62 LIST | ok (22.5 ms) | 0/6 | 1.1-2.0 |  |
| rtt80-100m | W1r (LB) | 11.6 MB/s | 0.6% | 93% | 6 (3) | 0.006 (0.013, 2) | 1.005 (1.001) | 4 | 9 GET | ok (82.3 ms) | 0/6 | 0.4-1.0 |  |
| rtt80-100m | W1w | 8.8 MB/s | 2.7% | 71% | 8 (4) | 0.035 (0.061, 3) | 0.989 (0.969) | 8 | 6 PUT | ok (1441.8 ms) | 0/8 | 0.3-0.7 | capped |
| rtt80-100m | W2 (LB) | 11.7 MB/s | 0.0% | 94% | 6 (3) | 0.001 (0.001, 2) | 1.000 (0.999) | 4 | 2 GET | ok (82.5 ms) | 0/6 | 0.3-0.5 |  |
| rtt80-100m | W3 | 1.5 MB/s | 0.9% | 13% | 6 (3) | 0.003 (0.006, 2) | 1.000 (0.998) | 4 | 51 GET | ok (82.1 ms) | 0/6 | 0.1-0.3 |  |
| rtt80-100m | W3c | 5.4 MB/s | 11.2% | 50% | 8 (4) | 0.051 (0.087, 3) | 0.966 (0.938) | 12 | 44.5 GET | ok (82.2 ms) | 0/8 | 0.0-0.1 | capped |
| rtt80-100m | W4r | 218.7 ops/s | 0.4% | 29% | 6 (3) | 0.004 (0.008, 2) | 1.001 (0.999) | 4 | 200 GET | ok (88.4 ms) | 0/6 | 0.0-0.3 |  |
| rtt80-100m | W4w | 210.8 ops/s | 1.1% | 28% | 6 (3) | 0.008 (0.018, 2) | 1.007 (1.001) | 4 | 200 PUT | ok (90.5 ms) | 0/6 | 0.2-0.5 |  |
| rtt80-100m | W5 | 4.9 ops/s | 3.1% | 39% | 6 (3) | 0.004 (0.009, 2) | 1.009 (1.005) | 4 | 2 LIST | ok (106.5 ms) | 0/6 | 0.4-0.5 |  |
| rtt80-100m | W5d | 6.4 ops/s | 1.8% | 39% | 6 (3) | 0.018 (0.039, 2) | 0.991 (0.977) | 6 | 3 LIST | ok (109.2 ms) | 0/6 | 0.6-0.8 |  |
| rtt80-100m | W6 | 11.7 ops/s | 0.2% | 0% | 6 (3) | 0.002 (0.004, 2) | 1.000 (0.998) | 4 | 100 GET + 25 LIST | ok (84.9 ms) | 0/6 | 0.2-0.6 |  |

## Knob configs against the default

ratio = throughput config ÷ default (geometric mean over blocks); lower = one-sided 90% bound; adj = Bonferroni-adjusted for the cell's grid. Exploratory: a pick from this table needs a `--candidate` confirmation sweep.

| profile | cell | config | ratio | lower 90% | adj | requests/iter (default → config) | notes |
|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r | `request_size=16M` | 1.003 | **0.993** | 0.989 | 17 GET → 9 GET | LB |
| rtt20-1g | W1r | `request_size=32M` | 0.995 | **0.984** | 0.979 | 17 GET → 6 GET | LB |
| rtt20-1g | W1w | `open.block_size=8M` | 0.873 | **0.823** | 0.804 | 10 PUT → 18 PUT | capped |
| rtt20-1g | W1w | `open.block_size=32M` | 1.352 | **1.297** | 1.276 | 10 PUT → 6 PUT | capped |
| rtt20-1g | W2 | `request_size=16M` | 0.997 | **0.988** | 0.982 | 4 GET → 4 GET | same wire, LB |
| rtt20-1g | W2 | `request_size=32M` | 0.998 | **0.985** | 0.979 | 4 GET → 4 GET | same wire, LB |
| rtt20-1g | W3 | `request_size=16M` | 1.006 | **0.999** | 0.994 | 101 GET → 101 GET | same wire |
| rtt20-1g | W3 | `request_size=32M` | 1.001 | **0.997** | 0.995 | 101 GET → 101 GET | same wire |
| rtt80-100m | W1r | `request_size=16M` | 1.005 | **0.994** | 0.987 | 9 GET → 5 GET | LB |
| rtt80-100m | W1r | `request_size=32M` | 1.000 | **0.993** | 0.989 | 9 GET → 4 GET | LB |
| rtt80-100m | W1w | `open.block_size=8M` | 0.920 | **0.913** | 0.909 | 6 PUT → 10 PUT |  |
| rtt80-100m | W1w | `open.block_size=32M` | 1.073 | **1.056** | 1.047 | 6 PUT → 4 PUT |  |

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| gcs all cells | 20 | 0.0448 | 49 | 0.0492 | 7.8 / 2.7 / 1.34% | 1.47% | 6 / 7 | 7 / 8 |
| gcs rtt20-1g | 10 | 0.0563 | 27 | 0.0643 | 10.1 / 3.5 / 1.71% | 1.96% | 9 / 12 | 11 / 14 |
| gcs rtt80-100m | 10 | 0.0238 | 22 | 0.0276 | 4.2 / 1.5 / 0.72% | 0.84% | 2 / 3 | 2 / 3 |
| gcs writes (W1w, W4w) | 4 | 0.0772 | 12 | 0.0957 | 14.7 / 5.0 / 2.46% | 3.06% | 18 / 28 | 22 / 34 |
| gcs reads + metadata | 16 | 0.0268 | 37 | 0.0300 | 4.6 / 1.6 / 0.80% | 0.90% | 2 / 3 | 3 / 3 |
