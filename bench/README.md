# bench/: fsfast against the reference implementations

`run.py` runs the same workloads against every local test service through
fsfast's Python classes, the reference fsspec implementations, the `fsf`
CLI (Rust only) and native tools, and writes one JSON document plus a
Markdown summary. Method, environment, results and caveats are in
[docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

| file | purpose |
|---|---|
| `run.py` | the harness: targets × implementations × workloads, JSON + Markdown output, `--report` re-renders the tables of a document |
| `pyworker.py` | one Python implementation against one target, in a fresh interpreter (started by `run.py`) |
| `benchcfg.py` | profiles (workload parameters shared by every implementation), targets, storage options |
| `test_bench.py` | harness tests without services (`.venv/bin/python -m pytest bench/test_bench.py`) |
| `sweep.py` | static knob sweeps for the autotuner baseline: ≤ 3 knobs per cell on a √2 ladder (only in the cells they act on), workloads W1-W6 (PLAN §8), toxiproxy profiles, randomised mirrored blocks of rounds, run counts for power against the 0.95 margin, paired one-sided config ÷ default test (Bonferroni-adjusted for the grid; `--candidate` for the pre-specified cross-cell verdict), requests by price class, bytes wasted, link utilisation, CPU per unit, network and CPU-pressure checks, a runtime estimate with a `--budget` ([docs/autotune/sweep.md](../docs/autotune/sweep.md)) |
| `sweepstats.py` | the sweep's pure statistics and planning functions (t and chi-square quantiles, paired log-ratio bound, bootstrap, Bonferroni, power-based run counts, deadband calibration, ladder, round order) |
| `test_sweep.py` | tests of the statistics, planner, analysis (one per review finding) and a memory/local smoke sweep (`.venv/bin/python -m pytest bench/test_sweep.py -q`) |
| `compare.py` | compare a document with a baseline document or with the trailing median of a history directory; exit 1 on a regression beyond the threshold (default 5%) |
| `stacks.py` | real programs on top of the filesystems: pandas, a pyarrow dataset, DuckDB, dask, xarray with zarr; against the reference, the program's own S3 reader and the local disk, with requests, bytes and peak memory (`requirements-programs.txt`); `--record` writes down what they read (`record_reads.py`) |
| `netem/` | network emulation profiles (20/80 ms RTT, 100 Mbit/s and 1 Gbit/s caps) on a private network namespace: `netem.py` applies/removes them, `validate.py` measures them, `run.py --net-profile NAME` benchmarks under one (root; see docs/BENCHMARKS.md, "Network emulation profiles") |
| `results/` | documents kept with the repository (the ones docs/BENCHMARKS.md quotes); `results/raw/` (git-ignored) is the default output |

## Rule: the strongest competitor is in every benchmark

"Fastest" is a claim about the fastest alternative, not about the reference
fsspec implementation (CLAUDE.md, "Benchmarks"). A workload added here, or a
number quoted in docs/BENCHMARKS.md, runs the strongest real competitor for
that backend on the same input and machine. Every report ends with a table
"Against the fastest competitor", which compares fsfast with the best of all
others per workload and marks the cells where it is slower.

## Implementations (`--impls`)

| impl | what runs |
|---|---|
| `fsfast` | `fsfast.<Name>FileSystem` from Python |
| `reference` | the implementation fsfast replaces: fsspec's local/memory/http/smb/sftp, s3fs, gcsfs, adlfs |
| `sshfs` | sshfs (asyncssh), a second SFTP reference |
| `fsf` | `fsf bench --json` (crates/fsfast-cli), the Rust engine without Python |
| `native` | coreutils (local), `smbclient`, OpenSSH `sftp`, `curl` (http) |
| `obstore` | obstore (the Rust `object_store` crate) for s3, gcs, azure and http reads, through its async API; large reads use the faster of one streamed GET and parallel ranged GETs |
| `opendal` | Apache OpenDAL's Python binding for s3, gcs and azure: the asynchronous operator for requests that run many at once, the blocking one for file handles and listings; large reads use the faster of one read and OpenDAL's concurrent chunks |
| `mount` | the Linux kernel's CIFS client for smb, through a thread pool. `FSFAST_BENCH_SMB_MOUNT` and `FSFAST_BENCH_SMB_ENC_MOUNT` name the mount points of the two shares; the page cache is dropped before every iteration (`FSFAST_BENCH_DROP_CACHES`, default: `sudo -n` with `drop_caches`) |
| `s5cmd` | s5cmd, for s3 |
| `awscrt` | the AWS CLI with Amazon's CRT client, for s3 (W1 and W2 only) |

`competitors.py` holds `obstore`, `opendal` and `mount`. An implementation that is not
installed is skipped with a message. `--rounds N` lets the implementations
take turns, so that noise hits all of them alike; use it for every number
that is quoted. `.github/workflows/bench-competitors.yml` runs the
comparison on Linux runners.

## Real services

**Public data, no account.** `--targets s3-public gcs-public` reads public
data sets from the real S3 and GCS (W1, W3, W5, W6):

```sh
python bench/run.py --targets s3-public gcs-public --profile default --rounds 3 --location "laptop, Berlin"
```

**Your own bucket.** Set the bucket and the same targets use the real
service instead of the emulator. Nothing else changes:

```sh
export FSFAST_BENCH_S3_ROOT=my-bucket/bench      # an existing bucket, optional prefix
export FSFAST_BENCH_S3_OPTIONS='{"client_kwargs": {"region_name": "eu-central-1"}}'
export FSFAST_BENCH_GCS_ROOT=my-bucket
export FSFAST_BENCH_AZURE_ROOT=my-container
export FSFAST_BENCH_AZURE_OPTIONS='{"account_name": "myaccount"}'
python bench/run.py --targets s3 --profile default --rounds 3 --location "eu-central-1, c7gn.4xlarge"
```

* Credentials come from the usual places (environment variables, profiles,
  instance roles). Options that hold a credential are refused.
* The benchmark works below a unique prefix and removes only that. After a
  run that was killed, look for prefixes starting with `fsbench-`.
* Before it starts, the run prints an upper estimate of the traffic and
  stops above `--max-gb` (default 20). Requests and stored data cost money
  too and are not part of that estimate.
* Use a machine in the bucket's region. From anywhere else the internet
  connection is the limit, and every implementation looks the same.
* Bucket names are replaced in the written documents.

## Workloads (`-w`)

| id | name | Python call that is timed | fsf |
|---|---|---|---|
| W1 | `seq-read` | `cat_file(path)` of a `size` object | parallel ranged reads |
| W1 | `seq-read-open` | `open(path, "rb")` + `read(chunk)` until EOF | (none) |
| W2 | `seq-write` | `open(path, "wb")` + `write(chunk)` (http: `put_file`) | write handle, chunked |
| W3 | `small-read` | `cat([small_count paths])` | `cat_file`, `-c` in flight |
| W4 | `small-write` | `pipe({path: data})` | `pipe_file`, `-c` in flight |
| W5 | `metadata-info` | `info()` on `info_count` files, one after another | `-c 1` |
| W5 | `metadata-ls` | `ls(dir, detail=True)` of an `ls_entries` directory | same |
| W5 | `metadata-find` | `find(dir)` of that directory | same |
| W6 | `random-read` | `cat_ranges([path]*ranges, starts, ends)`, `range_size` each | `read_at` on one handle |
| W7 | `copy` | `copy(srcs, dsts)` of `copy_count` × `copy_size` | server-side `cp_file` |
| W8 | `delete` | `rm([delete_count paths])` | `rm_files` |

Every workload runs `warmup` untimed and `repeat` timed iterations;
setup, verification and cleanup are untimed. Caches (`invalidate_cache`)
are cleared and the garbage collector runs before each iteration. Results
are verified (byte and entry counts). Profiles: `tiny` (smoke test, CI),
`default` (the documented numbers), `large` (1 GiB objects, 5 repeats);
`--set name=value` overrides any parameter (`--set size=1G`).

## Examples

```sh
eval "$(scripts/test-services.sh env)"
cargo build --release -p fsfast-cli
. .venv/bin/activate && maturin develop --release -m crates/fsfast-py/Cargo.toml

python bench/run.py --targets all --profile default --out bench/results --label baseline
python bench/run.py --targets s3 smb --impls fsfast,reference -w W1,W3 --profile default
python bench/run.py --report bench/results/bench-<stamp>-baseline.json
python bench/compare.py NEW.json --baseline OLD.json
```

The `http` target needs an `nginx` binary (WebDAV PUT, autoindex
listings); without root it can come from the distribution package:
`apt-get download nginx && dpkg -x nginx_*.deb DIR`, then
`--nginx DIR/usr/sbin/nginx`. `run.py` starts its own nginx on a free
loopback port and stops it afterwards.

Each run works under unique names (`fsbench-<stamp>-<pid>-<impl>`) and
removes them; a sweep with `fsf rm -r` removes what a crashed worker left.
`fsf bench` can also be run by hand (`fsf --test-services bench s3://bucket
--create -w W1,W6 --size 1GiB`); arguments after `--` on the `run.py`
command line are passed to it.

`python bench/http_midpage.py [--nginx PATH]` is a microbenchmark of 64 KiB
HTTP ranged reads at aligned and unaligned offsets against a private nginx
(sendfile, tcp_nopush); it showed the 44 ms mid-page stall that fsfast-http
now avoids (see docs/BENCHMARKS.md).
