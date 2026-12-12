Network profile `rtt20-1g`: RTT 20 ms, 1000 Mbit/s (delay backend toxiproxy, bench/netem)

### s3

| workload | unit | fsfast | fsf | fsfast / fsf |
|---|---|---|---|---|
| W1 seq-read | MB/s | 103 (104) | 115 (115) | 0.89x |
| W1 seq-read-open | MB/s | 114 (115) |  |  |
| W2 seq-write | MB/s | 104 (105) | 111 (112) | 0.94x |
| W6 random-read | MB/s | 37.1 (38.4) | 67.5 (69.4) | 0.55x |

