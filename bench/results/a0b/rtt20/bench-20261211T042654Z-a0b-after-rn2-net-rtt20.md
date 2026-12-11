Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 348 (367) | 420 (451) | 0.83x |
| W1 seq-read-open | MB/s | 423 (447) |  |  |
| W2 seq-write | MB/s | 215 (225) | 229 (248) | 0.94x |
| W3 small-read | ops/s | 3,260 (3,430) | 1,280 (1,305) | 2.55x |
| W4 small-write | ops/s | 1,230 (1,364) | 1,019 (1,040) | 1.21x |

