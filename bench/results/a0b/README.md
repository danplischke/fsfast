# A0b before/after benchmark (2026-12-11)

Evidence for the ADR-0004 A0b exit criterion "benchmarks within noise of
before". The tables and the verdict are in
[docs/BENCHMARKS.md, "A0b before/after"](../../../docs/BENCHMARKS.md#a0b-beforeafter-2026-12-11).

## Builds

| side | source | how |
|---|---|---|
| before | commit `d45cbfe` (last commit before A0a/A0b), `git worktree` in a scratch directory | `cargo build --release -p fsfast-cli` and `cargo build --release -p fsfast-py --features extension-module` with their own `CARGO_TARGET_DIR`; `lib_core.so` copied to `py/fsfast/_core.abi3.so` beside that commit's `python/fsfast/*.py` |
| after | commit `f277ff0` (clean `crates/` and `python/` at build time), this tree | the same two commands, same profile (`release`: thin LTO, 1 codegen unit, `debug = 1`), `-j 2` |

Each side is a directory holding `fsf` and `py/fsfast/`; the scripts take
them as `BEFORE=` and `AFTER=` and put `py/` first on `PYTHONPATH`, so the
same `.venv` (fsspec, harness) runs both. `meta.git` in the documents is
the harness checkout, not the measured build.

## Directories

| directory | what | how |
|---|---|---|
| `loopback/` | 5 rounds per side, interleaved ABBA (`before1 after1 after2 before2 before3 after3 ...`); targets memory, local, s3, sftp, smb; impls fsfast (Python) and fsf (Rust CLI); W1-W4 of the `default` profile (256 MiB object, 1000 x 4 KiB files, concurrency 32), `repeat=5` | `round.sh SIDE N --targets memory local s3 sftp smb` |
| `rtt20/` | 3 rounds per side, ABBA, s3 only, `--net-profile rtt20` (20 ms RTT, toxiproxy delay backend; `bench/netem`) | `round.sh SIDE nN --targets s3 --net-profile rtt20` |
| `small-repeat/` | 6 more rounds per side of W3/W4 on memory, s3, smb (cells with the largest median changes in `loopback/`) | `round.sh SIDE sN --targets memory s3 smb -w W3,W4` |
| `alternation-smb-py/` | 10 back-to-back pairs (before, after) of fsfast smb W3/W4 | `alternation.sh` with `--impls fsfast --targets smb -w W3,W4` |
| `alternation-smb-fsf/` | 12 pairs of `fsf bench` smb W3/W4 (raw `fsf bench --json` output) | `alternation-smb-fsf/run.sh` |
| `alternation-memory-local/` | 8 pairs, memory and local W3/W4, fsfast and fsf | `alternation.sh ... --targets memory local -w W3,W4` |
| `alternation-s3-w1/` | 6 pairs, fsfast s3 W1 | `alternation.sh ... --impls fsfast --targets s3 -w W1` |
| `micro/` | in-process loops, many iterations, alternating processes: memory `cat`/`pipe` of 1000 x 4 KiB per call (existing and fresh paths), and client CPU of S3 `cat_file` of 128 MiB | the `.py` files; output in the `.out` files |

`contention-*.txt` record the time, load average, free disk and any
`rustc`/`cargo`/`cbmc`/`dst`/`pytest` process at the start and end of each
round (`round.sh` waits up to 30 min while one runs).

## Tables

    python bench/a0b_compare.py bench/results/a0b/loopback
    python bench/a0b_compare.py bench/results/a0b/rtt20

pools the timed iterations of each cell per side and prints the median,
min-max, coefficient of variation and a verdict (`within noise` when the
change of the medians is within the larger interquartile range and the
min-max ranges overlap). Pass a parent directory to pool several sets.
