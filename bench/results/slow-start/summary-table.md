## A/B: current build ÷ ceb2b8c (one-sided 90% lower bounds)

| run | profile | cell | before | after | ratio | lower 90% | A/A ratio (lower) | AIMD limit at end, before → after | requests (both) | rounds (contended) | notes |
|---|---|---|---|---|---|---|---|---|---|---|---|
| ab-http | rtt20-1g | W4r | 308 files/s | 781 files/s | 2.531 | **2.499** | 1.004 (0.991) | 25 → 64 | 200 | 6 (0) |  |
| ab-http | rtt20-1g | W2 | 81.8 MB/s | 81.6 MB/s | 0.996 | **0.991** | 0.997 (0.996) | 16 → 20 | 13 | 6 (0) |  |
| ab-http | rtt20-1g | W1r | 107.0 MB/s | 107.4 MB/s | 1.007 | **1.003** | 1.001 (0.996) | 16 → 17 | 14 | 6 (0) | link-bound (86%) |
| ab-http | rtt80-100m | W4r | 218 files/s | 423 files/s | 1.939 | **1.935** | 1.001 (0.995) | 25 → 64 | 200 | 6 (0) |  |
| ab-http | rtt80-100m | W2 | 9.0 MB/s | 9.0 MB/s | 1.000 | **0.999** | 0.999 (0.999) | 16 → 20 | 13 | 6 (0) | link-bound (91%) |
| ab-http | rtt80-100m | W1r | 11.6 MB/s | 11.5 MB/s | 0.998 | **0.990** | 0.996 (0.986) | 16 → 17 | 14 | 6 (0) | link-bound (93%) |
| ab-http-w2threads | rtt20-1g | W2 | 110.4 MB/s | 111.7 MB/s | 1.010 | **1.007** | 1.005 (0.997) | 17 → 41 | 32 | 6 (0) | link-bound (88%) |
| ab-http-w2threads | rtt80-100m | W2 | 11.6 MB/s | 11.6 MB/s | 1.000 | **1.000** | 1.000 (1.000) | 17 → 41 | 32 | 6 (0) | link-bound (93%) |
| ab-http-lph32 | rtt20-1g | W4r | 310 files/s | 469 files/s | 1.515 | **1.502** | 0.999 (0.994) | 25 → 32 | 200 | 6 (0) |  |
| ab-http-lph32 | rtt80-100m | W4r | 217 files/s | 325 files/s | 1.499 | **1.489** | 1.007 (1.000) | 25 → 32 | 200 | 6 (0) |  |
| ab-s3 | rtt80-100m | W4r | 467 files/s | 466 files/s | 1.003 | **0.991** | 1.003 (0.997) | 66 → 66 | 200 | 16 (0) |  |
| ab-s3 | rtt80-100m | W1w | 11.2 MB/s | 11.2 MB/s | 0.999 | **0.998** | 1.000 (0.999) | 64 → 64 | 4 | 6 (0) | link-bound (90%) |
| ab-s3-lph32 | rtt80-100m | W4r | 343 files/s | 341 files/s | 0.996 | **0.996** | 0.999 (0.996) | 32 → 32 | 200 | 6 (0) |  |
| ab-gcs-lph32 | rtt80-100m | W4r | 345 files/s | 345 files/s | 0.999 | **0.996** | 1.001 (1.000) | 32 → 32 | 200 | 6 (0) |  |
| ab-azure-lph32 | rtt80-100m | W4r | 327 files/s | 327 files/s | 1.002 | **0.994** | 1.002 (0.989) | 32 → 32 | 200 | 6 (0) |  |

## Network check (current build; min per-op median TTFB vs 0.8 × RTT)

| target | profile | cell | floor | min TTFB | iterations below | check | default | A/A ratio (lower) | rounds (contended) | errors |
|---|---|---|---|---|---|---|---|---|---|---|
| smb | rtt20-1g | W5 | 16 ms | 21.0 ms | 0 | pass | 13.81 ops/s | 0.999 (0.995) | 4 (0) | 0 |
| smb | rtt20-1g | W5d | 16 ms | 21.4 ms | 0 | pass | 2.06 ops/s | 0.998 (0.992) | 4 (0) | 0 |
| smb | rtt20-1g | W6 | 16 ms | 22.4 ms | 0 | pass | 45.96 ops/s | 1.001 (0.997) | 4 (0) | 0 |
| smb | rtt80-100m | W5 | 64 ms | 81.2 ms | 0 | pass | 4.35 ops/s | 1.002 (0.997) | 4 (0) | 0 |
| smb | rtt80-100m | W5d | 64 ms | 81.2 ms | 0 | pass | 0.56 ops/s | 1.000 (0.999) | 4 (0) | 0 |
| smb | rtt80-100m | W6 | 64 ms | 81.1 ms | 0 | pass | 12.10 ops/s | 1.000 (0.999) | 4 (0) | 0 |
| sftp | rtt20-1g | W5 | 16 ms | 21.1 ms | 0 | pass | 7.93 ops/s | 1.010 (0.990) | 4 (0) | 0 |
| sftp | rtt20-1g | W5d | 16 ms | 21.3 ms | 0 | pass | 1.12 ops/s | 0.999 (0.998) | 4 (0) | 0 |
| sftp | rtt20-1g | W6 | 16 ms | 21.9 ms | 0 | pass | 47.32 ops/s | 1.000 (0.997) | 4 (0) | 0 |
| sftp | rtt20-1g | W1r | 16 ms | 21.0 ms | 0 | pass | 101.2 MB/s | 1.008 (0.989) | 4 (0) | 0 |
| sftp | rtt80-100m | W5 | 64 ms | 81.1 ms | 0 | pass | 2.19 ops/s | 1.001 (0.998) | 4 (0) | 0 |
| sftp | rtt80-100m | W5d | 64 ms | 80.8 ms | 0 | pass | 0.29 ops/s | 1.000 (0.999) | 4 (0) | 0 |
| sftp | rtt80-100m | W6 | 64 ms | 80.9 ms | 0 | pass | 12.27 ops/s | 1.000 (0.999) | 4 (0) | 0 |
| sftp | rtt80-100m | W1r | 64 ms | 81.1 ms | 0 | pass | 11.1 MB/s | 1.003 (0.994) | 4 (0) | 0 |
