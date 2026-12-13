# SMB per-handle READ budget (F-a0-023), 2026-12-13

Raw output behind `docs/autotune/findings.md` F-a0-023. Before = ceb2b8c,
after = ceb2b8c plus the working-tree fixes (the handle's shared
`max_inflight` READ budget, `crates/fsfast-smb/src/handle.rs`).

## `read_fanout` (Rust, `crates/fsfast-smb/examples/read_fanout.rs`)

One 256 MiB read split into 2 MiB `read_at` calls, `conc` at a time
(`fsfast_engine::read_parallel_into`, as fsfast-py's `DirectCat`), with a
given `max_inflight`; an `info` of the same path every 100 ms during the
read; peak credits outstanding sampled every millisecond (1 credit =
64 KiB of READ in flight). Release builds of the same example source:
before from `git archive ceb2b8c` (sha1 `55373134…`), after from the
working tree (sha1 `c948b8e1…`).

* `read_fanout-loopback.jsonl`: Samba on 127.0.0.1, 3 reps per process,
  two rounds of before/after × (conc, max_inflight) = (64, 16), (16, 16),
  (64, 2).
* `read_fanout-rtt80-100m.jsonl`: the same configurations, 1 rep each,
  inside `bench/netem/netem.py --slot 5 exec rtt80-100m` (toxiproxy).

| profile | build | conc / max_inflight | MB/s | peak credits | `info` median |
|---|---|---|---|---|---|
| loopback | before | 64 / 16 | 1510-1828 | 2,048 | 32-36 ms |
| loopback | before | 16 / 16 | 1596-1970 | 512 | 5-7 ms |
| loopback | before | 64 / 2 | 1484-1956 | 2,048 | 32-34 ms |
| loopback | after | 64 / 16 | 1661-1935 | 514 | 15-18 ms |
| loopback | after | 16 / 16 | 1560-2060 | 513 | 2-11 ms |
| loopback | after | 64 / 2 | 1356-1540 | 66 | 1 ms |
| rtt80-100m | before | 64 / 16 | 11.9 | 2,051 | 11.2 s |
| rtt80-100m | before | 16 / 16 | 11.9 | 515 | 2.7 s |
| rtt80-100m | before | 64 / 2 | 11.9 | 2,051 | 11.2 s |
| rtt80-100m | after | 64 / 16 | 11.9 | 515 | 2.7 s |
| rtt80-100m | after | 16 / 16 | 11.9 | 515 | 2.7 s |
| rtt80-100m | after | 64 / 2 | 11.9 | 67 | 0.25 s |

At rtt80-100m the `info` waits behind the READ bytes queued in the
100 Mbit/s link: 128 MiB at 11.9 MB/s is ~11 s, 32 MiB ~2.7 s, 4 MiB
~0.3 s.

## Python `cat_file` (`catprobe.py`)

`catprobe.py 256 '<options>'`: one `SMBFileSystem.cat_file` of the same
256 MiB file through the extension; prints MB/s, `ru_maxrss` and the peak
`credits_outstanding` from `stats()` (sampled every 2 ms). Before: release
`_core` of ceb2b8c (sha1 `be88d85d…`, its `python/fsfast` beside it);
after: `maturin develop --release` of the working tree (sha1 `69484d0a…`).
Alternating before/after, 3 runs each, loopback
(`catfile-loopback.jsonl`; `build` is `ceb2b8c` for before and `python`
for after):

| options | before MB/s | after MB/s | maxrss MB | peak credits |
|---|---|---|---|---|
| default | 1293-1515 | 1524-1668 | 325-329 / 329-344 | 2,048 / 512 |
| `max_inflight=2` | 1318-1546 | 1049-1107 | 324-328 / 315-323 | 2,048 / 64 |

`max_inflight=2` is ~27% slower on loopback (medians 1437 → 1052 MB/s)
because the user's ceiling now holds (2 READs of 2 MiB in flight instead
of the whole 128 MiB window); the default is unchanged or faster.

## Reproduce

    eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
    cargo build --release -p fsfast-smb --example read_fanout
    target/release/examples/read_fanout --mb 256 --conc 64 --part 2097152 --max-inflight 16 --reps 3
    .venv/bin/python bench/netem/netem.py --slot 5 exec rtt80-100m -- \
        target/release/examples/read_fanout --mb 256 --conc 64 --max-inflight 16 --reps 1
    PYTHONPATH=<dir with fsfast/> .venv/bin/python bench/results/smb-read-budget/catprobe.py 256 '{"max_inflight": 2}'
