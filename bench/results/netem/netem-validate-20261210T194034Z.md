Network profile validation 20261210T194034Z (delay backend toxiproxy, tolerance ±15%)

| profile | check | expected | measured | error | result |
|---|---|---:|---:|---:|---|
| rtt20 | path.rtt_ms | 20 | 20.8 | +4.0% | ok |
| rtt20 | path.down_mbit | - | 9715.5 |  | reported (no cap) |
| rtt20 | path.up_mbit | - | 11933.3 |  | reported (no cap) |
| rtt20 | s3.http/1.1.added_rtt_ms | 20 | 21.1 | +5.3% | ok |
| rtt20 | s3.h2c.added_rtt_ms | 20 | 21.4 | +7.1% | ok |
| rtt20 | s3.download_mbit | - | 6015.2 |  | reported (no cap) |
| rtt20 | gcs.http/1.1.added_rtt_ms | 20 | 20.9 | +4.7% | ok |
| rtt20 | gcs.download_mbit | - | 6702.7 |  | reported (no cap) |
| rtt20 | azure.http/1.1.added_rtt_ms | 20 | 21.7 | +8.6% | ok |
| rtt20 | azure.download_mbit | - | 2472.8 |  | reported (no cap) |
| rtt20 | smb.smb2-echo.added_rtt_ms | 20 | 21.5 | +7.6% | ok |
| rtt20 | smb.download_mbit | - | 3989.4 |  | reported (no cap) |
| rtt20 | sftp.sftp-stat.added_rtt_ms | 20 | 21.1 | +5.6% | ok |
| rtt20 | sftp.download_mbit | - | 744.8 |  | reported (no cap) |
| rtt80 | path.rtt_ms | 80 | 81.3 | +1.6% | ok |
| rtt80 | path.down_mbit | - | 6121.1 |  | reported (no cap) |
| rtt80 | path.up_mbit | - | 6616.3 |  | reported (no cap) |
| rtt80 | s3.http/1.1.added_rtt_ms | 80 | 82.0 | +2.4% | ok |
| rtt80 | s3.h2c.added_rtt_ms | 80 | 82.1 | +2.6% | ok |
| rtt80 | s3.download_mbit | - | 5768.5 |  | reported (no cap) |
| rtt80 | gcs.http/1.1.added_rtt_ms | 80 | 81.3 | +1.6% | ok |
| rtt80 | gcs.download_mbit | - | 5015.4 |  | reported (no cap) |
| rtt80 | azure.http/1.1.added_rtt_ms | 80 | 81.8 | +2.2% | ok |
| rtt80 | azure.download_mbit | - | 2145.0 |  | reported (no cap) |
| rtt80 | smb.smb2-echo.added_rtt_ms | 80 | 81.3 | +1.6% | ok |
| rtt80 | smb.download_mbit | - | 1480.6 |  | reported (no cap) |
| rtt80 | sftp.sftp-stat.added_rtt_ms | 80 | 81.7 | +2.1% | ok |
| rtt80 | sftp.download_mbit | - | 198.8 |  | reported (no cap) |
| rtt20-1g | path.rtt_ms | 20 | 20.8 | +4.2% | ok |
| rtt20-1g | path.down_mbit | 1000 | 957.6 | -4.2% | ok |
| rtt20-1g | path.up_mbit | 1000 | 957.5 | -4.2% | ok |
| rtt20-1g | s3.http/1.1.added_rtt_ms | 20 | 21.1 | +5.6% | ok |
| rtt20-1g | s3.h2c.added_rtt_ms | 20 | 20.9 | +4.6% | ok |
| rtt20-1g | s3.download_mbit | 1000 | 956.4 | -4.4% | ok |
| rtt20-1g | gcs.http/1.1.added_rtt_ms | 20 | 21.0 | +5.0% | ok |
| rtt20-1g | gcs.download_mbit | 1000 | 957.4 | -4.3% | ok |
| rtt20-1g | azure.http/1.1.added_rtt_ms | 20 | 21.4 | +7.2% | ok |
| rtt20-1g | azure.download_mbit | 1000 | 957.5 | -4.2% | ok |
| rtt20-1g | smb.smb2-echo.added_rtt_ms | 20 | 21.0 | +4.8% | ok |
| rtt20-1g | smb.download_mbit | 1000 | 956.5 | -4.4% | reported (reported only: the client's per-round-trip window limits it) |
| rtt20-1g | sftp.sftp-stat.added_rtt_ms | 20 | 21.1 | +5.3% | ok |
| rtt20-1g | sftp.download_mbit | 1000 | 742.6 | -25.7% | reported (reported only: the client's per-round-trip window limits it) |
| rtt20-100m | path.rtt_ms | 20 | 20.9 | +4.3% | ok |
| rtt20-100m | path.down_mbit | 100 | 96.0 | -4.0% | ok |
| rtt20-100m | path.up_mbit | 100 | 96.0 | -4.0% | ok |
| rtt20-100m | s3.http/1.1.added_rtt_ms | 20 | 21.5 | +7.4% | ok |
| rtt20-100m | s3.h2c.added_rtt_ms | 20 | 21.2 | +6.2% | ok |
| rtt20-100m | s3.download_mbit | 100 | 95.6 | -4.4% | ok |
| rtt20-100m | gcs.http/1.1.added_rtt_ms | 20 | 21.0 | +5.1% | ok |
| rtt20-100m | gcs.download_mbit | 100 | 95.7 | -4.3% | ok |
| rtt20-100m | azure.http/1.1.added_rtt_ms | 20 | 21.5 | +7.6% | ok |
| rtt20-100m | azure.download_mbit | 100 | 95.7 | -4.3% | ok |
| rtt20-100m | smb.smb2-echo.added_rtt_ms | 20 | 21.3 | +6.4% | ok |
| rtt20-100m | smb.download_mbit | 100 | 95.4 | -4.6% | reported (reported only: the client's per-round-trip window limits it) |
| rtt20-100m | sftp.sftp-stat.added_rtt_ms | 20 | 21.1 | +5.3% | ok |
| rtt20-100m | sftp.download_mbit | 100 | 95.2 | -4.8% | reported (reported only: the client's per-round-trip window limits it) |
| rtt80-1g | path.rtt_ms | 80 | 80.9 | +1.2% | ok |
| rtt80-1g | path.down_mbit | 1000 | 957.7 | -4.2% | ok |
| rtt80-1g | path.up_mbit | 1000 | 957.4 | -4.3% | ok |
| rtt80-1g | s3.http/1.1.added_rtt_ms | 80 | 81.5 | +1.9% | ok |
| rtt80-1g | s3.h2c.added_rtt_ms | 80 | 81.7 | +2.1% | ok |
| rtt80-1g | s3.download_mbit | 1000 | 955.7 | -4.4% | ok |
| rtt80-1g | gcs.http/1.1.added_rtt_ms | 80 | 81.1 | +1.4% | ok |
| rtt80-1g | gcs.download_mbit | 1000 | 959.3 | -4.1% | ok |
| rtt80-1g | azure.http/1.1.added_rtt_ms | 80 | 81.9 | +2.3% | ok |
| rtt80-1g | azure.download_mbit | 1000 | 957.4 | -4.3% | ok |
| rtt80-1g | smb.smb2-echo.added_rtt_ms | 80 | 81.4 | +1.8% | ok |
| rtt80-1g | smb.download_mbit | 1000 | 881.0 | -11.9% | reported (reported only: the client's per-round-trip window limits it) |
| rtt80-1g | sftp.sftp-stat.added_rtt_ms | 80 | 81.8 | +2.3% | ok |
| rtt80-1g | sftp.download_mbit | 1000 | 199.6 | -80.0% | reported (reported only: the client's per-round-trip window limits it) |
| rtt80-100m | path.rtt_ms | 80 | 81.4 | +1.7% | ok |
| rtt80-100m | path.down_mbit | 100 | 96.0 | -4.0% | ok |
| rtt80-100m | path.up_mbit | 100 | 96.0 | -4.0% | ok |
| rtt80-100m | s3.http/1.1.added_rtt_ms | 80 | 81.8 | +2.2% | ok |
| rtt80-100m | s3.h2c.added_rtt_ms | 80 | 81.7 | +2.1% | ok |
| rtt80-100m | s3.download_mbit | 100 | 95.6 | -4.4% | ok |
| rtt80-100m | gcs.http/1.1.added_rtt_ms | 80 | 81.0 | +1.2% | ok |
| rtt80-100m | gcs.download_mbit | 100 | 95.8 | -4.2% | ok |
| rtt80-100m | azure.http/1.1.added_rtt_ms | 80 | 81.9 | +2.3% | ok |
| rtt80-100m | azure.download_mbit | 100 | 95.8 | -4.2% | ok |
| rtt80-100m | smb.smb2-echo.added_rtt_ms | 80 | 81.4 | +1.7% | ok |
| rtt80-100m | smb.download_mbit | 100 | 95.8 | -4.2% | reported (reported only: the client's per-round-trip window limits it) |
| rtt80-100m | sftp.sftp-stat.added_rtt_ms | 80 | 81.4 | +1.8% | ok |
| rtt80-100m | sftp.download_mbit | 100 | 92.7 | -7.3% | reported (reported only: the client's per-round-trip window limits it) |
