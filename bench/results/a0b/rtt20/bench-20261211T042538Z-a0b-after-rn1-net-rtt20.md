Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 337 (353) | 462 (493) | 0.73x |
| W1 seq-read-open | MB/s | 427 (436) |  |  |
| W2 seq-write | MB/s | 215 (234) | 234 (272) | 0.92x |
| W3 small-read | ops/s | 3,378 (3,793) | 1,314 (1,338) | 2.57x |
| W4 small-write | ops/s | 1,240 (1,565) | 1,013 (1,059) | 1.22x |

