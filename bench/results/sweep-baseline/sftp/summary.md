# sftp baseline sweep summary

Generated from the sweep documents in this directory. Method: docs/autotune/sweep.md; overview: docs/BENCHMARKS.md, "Baseline sweep".

## Documents

| document | profile | cells | knobs | scale (changed) | wall |
|---|---|---|---|---|---|
| `sweep-20261212T154023Z-sftp-noise-rtt20` | rtt20-1g | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 7.7 min |
| `sweep-20261212T154804Z-sftp-noise-rtt80` | rtt80-100m | W1r W1w W2 W3 W3c W4r W4w W5 W5d W6 | - | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 17.3 min |
| `sweep-20261212T170536Z-sftp-rchunk-rtt20` | rtt20-1g | W1r W2 | read_chunk_size=64K,128K | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 1.6 min |
| `sweep-20261212T170711Z-sftp-wchunk-rtt20` | rtt20-1g | W1w | write_chunk_size=64K,128K | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 0.9 min |
| `sweep-20261212T170805Z-sftp-inflight-rtt20` | rtt20-1g | W1r W1w | max_inflight=16,32,128 | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 2.4 min |
| `sweep-20261212T171030Z-sftp-conn-rtt20` | rtt20-1g | W2 W4r W4w | connections=1,2,8 | size=134217728, w2_ranges=32, w3_reads=100, w4_files=200, w5_entries=1000, w6_ops=250, w5d_fanout=8 | 2.4 min |
| `sweep-20261212T171252Z-sftp-conn-rtt80` | rtt80-100m | W4r W4w | connections=1,2,8 | size=67108864, w2_ranges=16, w3_reads=50, w4_files=200, w5_entries=1000, w6_ops=100, w5d_fanout=4 | 3.0 min |

## Noise (A/A controls)

A/A σ = per-pair sd of log(A/A ÷ default) (√2 × block sd), 80% upper limit, df = blocks − 1. LB = link-bound (default ≥ 85% of the profile's rate).

| profile | cell | default thr | CV | link | rounds (blocks) | A/A σ (80% up, df) | A/A ratio (lower) | rounds for ±3% | requests/iter (default) | net check (min TTFB) | contended | load 1m | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r (LB) | 108.4 MB/s | 0.8% | 87% | 6 (3) | 0.017 (0.035, 2) | 0.994 (0.982) | 6 | 34 GET + 1 PUT | FAILED | 0/6 | 0.3-0.7 |  |
| rtt20-1g | W1w | 86.4 MB/s | 1.5% | 69% | 8 (4) | 0.047 (0.081, 3) | 0.993 (0.967) | 12 | 516 PUT | FAILED | 0/8 | 0.6-1.5 | capped |
| rtt20-1g | W2 (LB) | 107.0 MB/s | 2.6% | 86% | 8 (4) | 0.031 (0.053, 3) | 1.013 (0.995) | 8 | 32 GET + 1 PUT | FAILED | 0/8 | 1.2-1.7 | capped |
| rtt20-1g | W3 | 5.8 MB/s | 0.9% | 5% | 6 (3) | 0.011 (0.022, 2) | 0.999 (0.991) | 6 | 100 GET + 1 PUT | FAILED | 0/6 | 0.9-1.4 |  |
| rtt20-1g | W3c | 18.2 MB/s | 6.9% | 16% | 6 (3) | 0.001 (0.002, 2) | 1.000 (0.999) | 4 | 91.5 GET + 4 PUT | FAILED | 0/6 | 0.6-0.9 |  |
| rtt20-1g | W4r | 425.8 ops/s | 0.4% | 6% | 6 (3) | 0.009 (0.020, 2) | 1.002 (0.995) | 6 | 200 GET | FAILED | 0/6 | 0.5-0.6 |  |
| rtt20-1g | W4w | 629.0 ops/s | 2.0% | 8% | 8 (4) | 0.028 (0.049, 3) | 1.008 (0.991) | 8 | 400 PUT | FAILED | 0/8 | 0.5-0.8 | capped |
| rtt20-1g | W5 | 9.6 ops/s | 0.7% | 0% | 6 (3) | 0.013 (0.028, 2) | 1.003 (0.993) | 6 | 1 GET + 2 LIST | FAILED | 0/6 | 0.6-0.7 |  |
| rtt20-1g | W5d | 1.0 ops/s | 0.2% | 0% | 6 (3) | 0.004 (0.009, 2) | 1.000 (0.997) | 4 | 3 GET + 292 LIST | FAILED | 0/6 | 0.3-0.6 |  |
| rtt20-1g | W6 | 45.7 ops/s | 0.4% | 0% | 6 (3) | 0.003 (0.007, 2) | 1.001 (0.999) | 4 | 250 GET | FAILED | 0/6 | 0.0-0.2 |  |
| rtt80-100m | W1r (LB) | 11.0 MB/s | 0.8% | 88% | 6 (3) | 0.003 (0.006, 2) | 1.001 (0.998) | 4 | 18 GET + 1 PUT | FAILED | 0/6 | 0.0-0.3 |  |
| rtt80-100m | W1w (LB) | 11.6 MB/s | 0.0% | 93% | 6 (3) | 0.001 (0.003, 2) | 0.998 (0.997) | 4 | 259 PUT | FAILED | 0/6 | 0.2-0.4 |  |
| rtt80-100m | W2 (LB) | 11.4 MB/s | 0.1% | 91% | 6 (3) | 0.000 (0.001, 2) | 1.000 (0.999) | 4 | 16 GET + 1 PUT | FAILED | 0/6 | 0.2-0.5 |  |
| rtt80-100m | W3 | 1.5 MB/s | 0.6% | 13% | 6 (3) | 0.001 (0.002, 2) | 1.000 (0.999) | 4 | 50 GET + 1 PUT | FAILED | 0/6 | 0.1-0.4 |  |
| rtt80-100m | W3c | 4.5 MB/s | 3.4% | 39% | 6 (3) | 0.002 (0.005, 2) | 0.999 (0.997) | 4 | 44.5 GET + 2 PUT | FAILED | 0/6 | 0.1-0.3 |  |
| rtt80-100m | W4r | 115.0 ops/s | 0.3% | 15% | 6 (3) | 0.001 (0.002, 2) | 1.002 (1.002) | 4 | 200 GET | FAILED | 0/6 | 0.1-0.4 |  |
| rtt80-100m | W4w | 173.4 ops/s | 0.4% | 23% | 6 (3) | 0.005 (0.010, 2) | 0.995 (0.991) | 4 | 400 PUT | FAILED | 0/6 | 0.2-0.4 |  |
| rtt80-100m | W5 | 2.7 ops/s | 0.2% | 0% | 6 (3) | 0.002 (0.004, 2) | 1.000 (0.999) | 4 | 1 GET + 2 LIST | FAILED | 0/6 | 0.1-0.2 |  |
| rtt80-100m | W5d | 0.8 ops/s | 0.1% | 0% | 6 (3) | 0.002 (0.003, 2) | 0.999 (0.998) | 4 | 3 GET + 84 LIST | FAILED | 0/6 | 0.1-0.2 |  |
| rtt80-100m | W6 | 12.2 ops/s | 0.1% | 0% | 6 (3) | 0.000 (0.001, 2) | 1.000 (0.999) | 4 | 100 GET | FAILED | 0/6 | 0.0-0.1 |  |

## Knob configs against the default

ratio = throughput config ÷ default (geometric mean over blocks); lower = one-sided 90% bound; adj = Bonferroni-adjusted for the cell's grid. Exploratory: a pick from this table needs a `--candidate` confirmation sweep.

| profile | cell | config | ratio | lower 90% | adj | requests/iter (default → config) | notes |
|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r | `read_chunk_size=64K` | 0.699 | **0.696** | 0.694 | 34 GET + 1 PUT → 128 GET + 1 PUT | LB |
| rtt20-1g | W1r | `read_chunk_size=128K` | 0.832 | **0.828** | 0.825 | 34 GET + 1 PUT → 64 GET + 1 PUT | LB |
| rtt20-1g | W2 | `read_chunk_size=64K` | 0.995 | **0.994** | 0.993 | 32 GET + 1 PUT → 32 GET + 1 PUT | same wire, LB |
| rtt20-1g | W2 | `read_chunk_size=128K` | 0.998 | **0.994** | 0.992 | 32 GET + 1 PUT → 32 GET + 1 PUT | same wire, LB |
| rtt20-1g | W1w | `write_chunk_size=64K` | 0.989 | **0.987** | 0.986 | 516 PUT → 2049 PUT |  |
| rtt20-1g | W1w | `write_chunk_size=128K` | 0.990 | **0.975** | 0.967 | 516 PUT → 1025 PUT |  |
| rtt20-1g | W1r | `max_inflight=16` | 0.835 | **0.831** | 0.828 | 34 GET + 1 PUT → 34 GET + 1 PUT | same wire, LB |
| rtt20-1g | W1r | `max_inflight=32` | 0.834 | **0.829** | 0.825 | 34 GET + 1 PUT → 34 GET + 1 PUT | same wire, LB |
| rtt20-1g | W1r | `max_inflight=128` | 1.007 | **1.006** | 1.005 | 34 GET + 1 PUT → 34 GET + 1 PUT | same wire, LB |
| rtt20-1g | W1w | `max_inflight=16` | 1.012 | **1.004** | 0.998 | 516 PUT → 516 PUT | same wire |
| rtt20-1g | W1w | `max_inflight=32` | 1.015 | **1.002** | 0.992 | 516 PUT → 516 PUT | same wire |
| rtt20-1g | W1w | `max_inflight=128` | 1.014 | **1.007** | 1.002 | 516 PUT → 516 PUT | same wire |
| rtt20-1g | W2 | `connections=1` | 1.015 | **0.997** | 0.983 | 32 GET + 1 PUT → 32 GET + 1 PUT | same wire, LB, capped |
| rtt20-1g | W2 | `connections=2` | 1.018 | **1.001** | 0.989 | 32 GET + 1 PUT → 32 GET + 1 PUT | same wire, LB, capped |
| rtt20-1g | W2 | `connections=8` | 1.016 | **0.999** | 0.986 | 32 GET + 1 PUT → 32 GET + 1 PUT | same wire, LB, capped |
| rtt20-1g | W4r | `connections=1` | 0.995 | **0.970** | 0.952 | 200 GET → 200 GET | same wire, capped |
| rtt20-1g | W4r | `connections=2` | 1.005 | **1.004** | 1.004 | 200 GET → 200 GET | same wire, capped |
| rtt20-1g | W4r | `connections=8` | 1.003 | **0.990** | 0.981 | 200 GET → 200 GET | same wire, capped |
| rtt20-1g | W4w | `connections=1` | 0.990 | **0.983** | 0.978 | 400 PUT → 400 PUT | same wire |
| rtt20-1g | W4w | `connections=2` | 0.995 | **0.983** | 0.974 | 400 PUT → 400 PUT | same wire |
| rtt20-1g | W4w | `connections=8` | 0.998 | **0.994** | 0.992 | 400 PUT → 400 PUT | same wire |
| rtt80-100m | W4r | `connections=1` | 1.001 | **1.000** | 1.000 | 200 GET → 200 GET | same wire |
| rtt80-100m | W4r | `connections=2` | 1.000 | **0.999** | 0.998 | 200 GET → 200 GET | same wire |
| rtt80-100m | W4r | `connections=8` | 1.001 | **0.998** | 0.995 | 200 GET → 200 GET | same wire |
| rtt80-100m | W4w | `connections=1` | 1.003 | **1.001** | 0.999 | 400 PUT → 400 PUT | same wire |
| rtt80-100m | W4w | `connections=2` | 0.997 | **0.993** | 0.989 | 400 PUT → 400 PUT | same wire |
| rtt80-100m | W4w | `connections=8` | 1.002 | **1.001** | 1.001 | 400 PUT → 400 PUT | same wire |

## Calibration (pooled A/A σ, df-weighted)

| pool | cells | σ pair | df | 80% upper | deadband n=1/8/32 (σ) | deadband n=32 (upper) | pairs for 5% (σ / upper) | pairs for ±3% (σ / upper) |
|---|---|---|---|---|---|---|---|---|
| sftp all cells | 20 | 0.0175 | 43 | 0.0194 | 3.0 / 1.0 / 0.52% | 0.58% | 1 / 2 | 2 / 2 |
| sftp rtt20-1g | 10 | 0.0239 | 23 | 0.0277 | 4.2 / 1.5 / 0.73% | 0.84% | 2 / 3 | 2 / 3 |
| sftp rtt80-100m | 10 | 0.0022 | 20 | 0.0026 | 0.4 / 0.1 / 0.07% | 0.08% | 1 / 1 | 2 / 2 |
| sftp writes (W1w, W4w) | 4 | 0.0300 | 10 | 0.0382 | 5.6 / 1.9 / 0.97% | 1.23% | 3 / 5 | 4 / 6 |
| sftp reads + metadata | 16 | 0.0113 | 33 | 0.0127 | 1.9 / 0.7 / 0.34% | 0.38% | 1 / 1 | 2 / 2 |
