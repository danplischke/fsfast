Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 326 (340) | 422 (479) | 0.77x |
| W1 seq-read-open | MB/s | 397 (423) |  |  |
| W2 seq-write | MB/s | 212 (226) | 243 (253) | 0.88x |
| W3 small-read | ops/s | 3,254 (3,432) | 1,306 (1,315) | 2.49x |
| W4 small-write | ops/s | 1,475 (1,559) | 921 (949) | 1.60x |

