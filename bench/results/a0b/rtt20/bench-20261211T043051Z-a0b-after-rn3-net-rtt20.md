Network profile `rtt20`: RTT 20 ms, no rate cap (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 323 (328) | 421 (469) | 0.77x |
| W1 seq-read-open | MB/s | 389 (421) |  |  |
| W2 seq-write | MB/s | 211 (224) | 234 (242) | 0.90x |
| W3 small-read | ops/s | 3,024 (3,381) | 1,282 (1,295) | 2.36x |
| W4 small-write | ops/s | 1,277 (1,387) | 946 (1,030) | 1.35x |

