Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 315 (350) | 419 (450) | 0.75x |
| W1 seq-read-open | MB/s | 423 (437) |  |  |
| W2 seq-write | MB/s | 220 (225) | 218 (234) | 1.01x |
| W3 small-read | ops/s | 3,222 (3,717) | 1,280 (1,310) | 2.52x |
| W4 small-write | ops/s | 1,257 (1,452) | 913 (944) | 1.38x |

