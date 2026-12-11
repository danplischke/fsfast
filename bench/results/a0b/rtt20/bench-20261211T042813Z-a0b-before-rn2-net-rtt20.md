Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 340 (356) | 422 (439) | 0.81x |
| W1 seq-read-open | MB/s | 430 (431) |  |  |
| W2 seq-write | MB/s | 216 (224) | 217 (225) | 0.99x |
| W3 small-read | ops/s | 3,193 (3,350) | 1,282 (1,298) | 2.49x |
| W4 small-write | ops/s | 1,306 (1,384) | 993 (1,035) | 1.31x |

