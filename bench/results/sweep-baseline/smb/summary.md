# smb baseline sweep summary

Generated from the sweep documents in this directory. Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T151743Z-smb-noise-rtt20` | rtt20-1g | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 6.4 min |
| `sweep-20261212T152406Z-smb-noise-rtt80` | rtt80-100m | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 16.3 min |
| `sweep-20261212T163559Z-smb-rchunk-rtt20` | rtt20-1g | W1r W2 | read_chunk_size=1M,4M,8M | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 1.9 min |
| `sweep-20261212T163756Z-smb-wchunk-rtt20` | rtt20-1g | W1w | write_chunk_size=1M,4M,8M | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 1.1 min |
| `sweep-20261212T163900Z-smb-inflight-rtt20` | rtt20-1g | W1r W1w | max_inflight=8,32 | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 1.5 min |
| `sweep-20261212T164033Z-smb-rchunk-rtt80` | rtt80-100m | W1r W2 | read_chunk_size=1M,4M,8M | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 7.8 min |
| `sweep-20261212T164819Z-smb-wchunk-rtt80` | rtt80-100m | W1w | write_chunk_size=1M,4M,8M | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 3.9 min |
| `sweep-20261213T005148Z-smb-w1w-recheck-rtt20` | rtt20-1g | W1w | - | size=134217728, w2_ranges=32, w3_reads=200, w4_files=500, w5_entries=2000, w6_ops=1000, w5d_fanout=8 | 0.5 min |
| `sweep-20261213T005217Z-smb-w1w-recheck-rtt80` | rtt80-100m | W1w | - | size=67108864, w2_ranges=32, w3_reads=200, w4_files=500, w5_entries=2000, w6_ops=1000, w5d_fanout=8 | 2.3 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 110.4 MB/s | 0.2% | 88% | 6 (3) | 0.001 (0.002, 2) | 0.993 (0.992) | 4 | 64 GET + 2 PUT | ok (108.4 ms) | 0/6 | 0.1-0.6 |  |
| rtt20-1g | W1w (LB) | 112.2 MB/s | 1.0% | 90% | 6 (3) | 0.019 (0.040, 2) | 0.994 (0.979) | 6 | 65 PUT | ok (285.7 ms) | 0/6 | 0.4-0.5 |  |
| rtt20-1g | W2 (LB) | 106.6 MB/s | 0.6% | 85% | 8 (4) | 0.022 (0.038, 3) | 0.998 (0.985) | 6 | 64 GET + 2 PUT | ok (589.8 ms) | 0/8 | 0.6-1.0 | capped |
| rtt20-1g | W3 | 5.8 MB/s | 1.1% | 5% | 8 (4) | 0.017 (0.030, 3) | 0.988 (0.978) | 6 | 100 GET + 2 PUT | ok (22.5 ms) | 0/8 | 0.4-0.9 |  |
| rtt20-1g | W3c | 35.0 MB/s | 0.9% | 29% | 6 (3) | 0.007 (0.014, 2) | 1.000 (0.995) | 4 | 94 GET + 8 PUT | ok (23.7 ms) | 0/6 | 0.4-0.4 |  |
| rtt20-1g | W4r | 1,061 ops/s | 1.9% | 14% | 6 (3) | 0.014 (0.030, 2) | 1.009 (0.998) | 6 | 200 GET | ok (23.3 ms) | 0/6 | 0.4-0.4 |  |
| rtt20-1g | W4w | 1,072 ops/s | 2.0% | 14% | 6 (3) | 0.009 (0.018, 2) | 0.996 (0.989) | 4 | 200 PUT | ok (23.3 ms) | 0/6 | 0.3-0.4 |  |
| rtt20-1g | W5 | 17.0 ops/s | 5.1% | 0% | 8 (4) | 0.049 (0.084, 3) | 0.996 (0.968) | 12 | 1 GET + 2 LIST | FAILED | 0/8 | 0.4-0.4 | capped |
| rtt20-1g | W5d | 1.9 ops/s | 0.5% | 0% | 6 (3) | 0.007 (0.016, 2) | 1.005 (0.999) | 4 | 3 GET + 292 LIST | FAILED | 0/6 | 0.3-0.4 |  |
| rtt20-1g | W6 | 43.8 ops/s | 0.9% | 0% | 6 (3) | 0.009 (0.020, 2) | 0.999 (0.992) | 6 | 250 GET | FAILED | 0/6 | 0.3-0.5 |  |
| rtt80-100m | W1r (LB) | 11.3 MB/s | 0.7% | 90% | 6 (3) | 0.007 (0.014, 2) | 1.004 (0.999) | 4 | 32 GET + 2 PUT | ok (917.5 ms) | 0/6 | 0.2-0.5 |  |
| rtt80-100m | W1w (LB) | 11.4 MB/s | 0.8% | 91% | 6 (3) | 0.015 (0.033, 2) | 0.996 (0.984) | 6 | 33 PUT | ok (2679.7 ms) | 0/6 | 0.3-0.6 |  |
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
| rtt20-1g | W1r | `read_chunk_size=1M` | 0.817 | **0.808** | 0.800 | 64 GET + 2 PUT → 128 GET + 2 PUT | LB |
| rtt20-1g | W1r | `read_chunk_size=4M` | 1.001 | **0.993** | 0.986 | 64 GET + 2 PUT → 32 GET + 2 PUT | LB |
| rtt20-1g | W1r | `read_chunk_size=8M` | 1.018 | **1.011** | 1.005 | 64 GET + 2 PUT → 16 GET + 2 PUT | LB |
| rtt20-1g | W2 | `read_chunk_size=1M` | 1.011 | **1.004** | 1.000 | 64 GET + 2 PUT → 128 GET + 2 PUT | LB, capped |
| rtt20-1g | W2 | `read_chunk_size=4M` | 0.995 | **0.971** | 0.954 | 64 GET + 2 PUT → 32 GET + 2 PUT | LB, capped |
| rtt20-1g | W2 | `read_chunk_size=8M` | 0.959 | **0.941** | 0.927 | 64 GET + 2 PUT → 16 GET + 2 PUT | LB, capped |
| rtt20-1g | W1w | `write_chunk_size=1M` | 1.002 | **0.968** | 0.944 | 65 PUT → 129 PUT | capped |
| rtt20-1g | W1w | `write_chunk_size=4M` | 0.991 | **0.977** | 0.968 | 65 PUT → 33 PUT | capped |
| rtt20-1g | W1w | `write_chunk_size=8M` | 1.003 | **0.976** | 0.957 | 65 PUT → 17 PUT | capped |
| rtt20-1g | W1r | `max_inflight=8` | 1.002 | **0.991** | 0.985 | 64 GET + 2 PUT → 64 GET + 2 PUT | same wire, LB |
| rtt20-1g | W1r | `max_inflight=32` | 1.000 | **0.995** | 0.992 | 64 GET + 2 PUT → 64 GET + 2 PUT | same wire, LB |
| rtt20-1g | W1w | `max_inflight=8` | 1.011 | **0.983** | 0.971 | 65 PUT → 65 PUT | same wire, LB, capped |
| rtt20-1g | W1w | `max_inflight=32` | 0.997 | **0.973** | 0.963 | 65 PUT → 65 PUT | same wire, LB, capped |
| rtt80-100m | W1r | `read_chunk_size=1M` | 0.938 | **0.931** | 0.925 | 32 GET + 2 PUT → 64 GET + 2 PUT | LB |
| rtt80-100m | W1r | `read_chunk_size=4M` | 1.003 | **0.995** | 0.987 | 32 GET + 2 PUT → 16 GET + 2 PUT | LB |
| rtt80-100m | W1r | `read_chunk_size=8M` | 1.011 | **0.996** | 0.982 | 32 GET + 2 PUT → 8 GET + 2 PUT | LB |
| rtt80-100m | W2 | `read_chunk_size=1M` | 1.000 | **0.999** | 0.998 | 32 GET + 2 PUT → 64 GET + 2 PUT | LB |
| rtt80-100m | W2 | `read_chunk_size=4M` | 0.997 | **0.993** | 0.989 | 32 GET + 2 PUT → 16 GET + 2 PUT | LB |
| rtt80-100m | W2 | `read_chunk_size=8M` | 0.997 | **0.996** | 0.996 | 32 GET + 2 PUT → 8 GET + 2 PUT | LB |
| rtt80-100m | W1w | `write_chunk_size=1M` | 1.002 | **0.990** | 0.980 | 33 PUT → 65 PUT | LB |
| rtt80-100m | W1w | `write_chunk_size=4M` | 0.997 | **0.993** | 0.989 | 33 PUT → 17 PUT | LB |
| rtt80-100m | W1w | `write_chunk_size=8M` | 1.003 | **0.997** | 0.992 | 33 PUT → 9 PUT | LB |

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| smb all cells | 20 | 0.0174 | 44 | 0.0192 | 3.0 / 1.0 / 0.52% | 0.57% | 1 / 1 | 2 / 2 |
| smb rtt20-1g | 10 | 0.0219 | 23 | 0.0254 | 3.8 / 1.3 / 0.67% | 0.77% | 2 / 2 | 2 / 3 |
| smb rtt80-100m | 10 | 0.0104 | 21 | 0.0121 | 1.8 / 0.6 / 0.32% | 0.37% | 1 / 1 | 2 / 2 |
| smb writes (W1w, W4w) | 4 | 0.0141 | 8 | 0.0186 | 2.7 / 0.9 / 0.46% | 0.61% | 1 / 2 | 2 / 2 |
| smb reads + metadata | 16 | 0.0180 | 36 | 0.0202 | 3.1 / 1.1 / 0.54% | 0.60% | 1 / 2 | 2 / 2 |
