# s3 baseline sweep summary

Generated from the sweep documents in this directory. Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T142837Z-s3-w1w-recheck-rtt80` | rtt80-100m | W1w | default_block_size=16M,50M | size=268435456, w2_ranges=32, w3_reads=200, w4_files=500, w5_entries=2000, w6_ops=1000, w5d_fanout=8 | 9.3 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt80-100m | W1w (LB) | 11.7 MB/s | 0.1% | 94% | 4 (2) | 0.002 (0.007, 1) | 1.000 (0.997) | 4 | 10 PUT | ok (8388.6 ms) | 0/4 | 0.4-1.4 |  |

## Knob configs against the default

ratio = throughput config ÷ default (geometric mean over blocks); lower = one-sided 90% bound; adj = Bonferroni-adjusted for the cell's grid. Exploratory: a pick from this table needs a `--candidate` confirmation sweep.

| profile | cell | config | ratio | lower 90% | adj | requests/iter (default → config) | notes |
|---|---|---|---|---|---|---|---|
| rtt80-100m | W1w | `default_block_size=16M` | 1.003 | **1.003** | 1.003 | 10 PUT → 18 PUT | LB |
| rtt80-100m | W1w | `default_block_size=50M` | 0.996 | **0.994** | 0.992 | 10 PUT → 8 PUT | LB |

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| s3 all cells | 1 | 0.0018 | 1 | 0.0072 | 1.2 / 0.4 / 0.20% | 0.81% | 1 / 2 | 2 / 3 |
| s3 rtt80-100m | 1 | 0.0018 | 1 | 0.0072 | 1.2 / 0.4 / 0.20% | 0.81% | 1 / 2 | 2 / 3 |
| s3 writes (W1w, W4w) | 1 | 0.0018 | 1 | 0.0072 | 1.2 / 0.4 / 0.20% | 0.81% | 1 / 2 | 2 / 3 |
