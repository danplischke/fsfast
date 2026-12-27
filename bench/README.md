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
| `oldnew.py` | an old against a new build or HTTP client, taking turns, with a verdict per cell ("Old against new" below) |
| `test_http_cells.py` | tests of the client cells, the TLS targets and `oldnew.py` (`.venv/bin/python -m pytest bench/test_http_cells.py`) |
| `cache_baseline.py` | the three go/no-go figures of the cache plan (cold `filecache` per file, warm hit, `cat` over 100 new paths) for fsspec or fsfast's cache classes, on in-process targets |
| `compare.py` | compare a document with a baseline document or with the trailing median of a history directory; exit 1 on a regression beyond the threshold (default 5%) |
| `stacks.py` | real programs on top of the filesystems: pandas, a pyarrow dataset, DuckDB, dask, xarray with zarr; against the reference, the program's own S3 reader and the local disk, with requests, bytes and peak memory (`requirements-programs.txt`); `--record` writes down what they read (`record_reads.py`) |
| `reference_bench.py` | the reference filesystem: `cat` of 1,000 against 8,000 keys, its calls on local data against fsspec's class and an older class of ours, `cat_ranges` of 10,000 references on S3 with requests counted, beside obstore; opening a Parquet set, its first partition and lookups in it; a whole array through zarr beside VirtualiZarr and icechunk (docs/BENCHMARKS.md, "Reference sets") |
| `cache_bench.py` | the disk caches against fsspec's, diskcache and plain `open()` (docs/BENCHMARKS.md, "Disk caches") |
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
| `ftplib`, `pycurl`, `aioftp` | Python FTP clients, each with four connections (`ftp_competitors.py`); `aioftp` not over TLS, where it cannot resume the session |
| `curl`, `lftp`, `aria2c` | command-line FTP clients; times include process start and login |

The FTP targets are `ftp ftp-list ftp-tls ftp-list-tls` (the servers of
`scripts/ftp-services/run.sh`; `eval "$(scripts/ftp-services/run.sh env)"`).
`opendal` runs for them too.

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

## HTTP/2 and TLS: `http-h1 http-h2 gcs-h1 gcs-h2 azure-h1 azure-h2`

fake-gcs-server and Azurite speak HTTP/1.1 in clear text only. The optional
service `front` puts nginx with TLS and HTTP/2 before them, and `bench` is an
nginx for the http targets:

```sh
scripts/test-services.sh start web front bench    # "stop web" stops them
eval "$(scripts/test-services.sh env)"
eval "$(scripts/test-services.sh env web)"
python bench/run.py --targets http-h1 http-h2 gcs-h1 gcs-h2 azure-h1 azure-h2 -w cells,W1 --rounds 3
```

* `-h1` and `-h2` are the same server at the same address. For fsfast the
  suffix sets `http2=false` or `http2=true`, for `curl` `--http1.1` or
  `--http2`. **The others keep their own default in both**: aiohttp, s3fs,
  gcsfs and adlfs speak HTTP/1.1 only, and object_store (obstore) offers
  HTTP/1.1 unless told otherwise. Their two rows should measure the same
  thing; the report's protocol column shows what the server saw.
* Both servers log the protocol of every request (`FSFAST_TEST_WEB_FRONT_LOG`,
  `FSFAST_TEST_WEB_BENCH_LOG`), and both answer `/_fsfast_status`, on 18447
  (Azure) too: no storage path starts with an underscore there.
* The front sends on path, query and signed headers as they came and does not
  collect bodies. One exception: fake-gcs-server serves its XML API
  (`/bucket/object`, used by obstore and OpenDAL) only under its own public
  host, so `Host` is replaced on those paths. It checks no signatures.
* With `FSFAST_BENCH_GCS_ROOT` or `FSFAST_BENCH_AZURE_ROOT` set, `gcs-h1` etc.
  use the real service and no front.
* The targets are not part of `--targets all`.
* The plain `http` target uses the server of `bench` too when
  `FSFAST_TEST_WEB_BENCH_HTTP` is set. Under a network profile it has to.
* The test of the front itself needs two free ports instead of the emulators:
  start `front` with `FSFAST_WEB_GCS_UPSTREAM` and `FSFAST_WEB_AZURE_UPSTREAM`
  set to them, keep both set and run `bench/test_http_cells.py`.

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

`-w cells` runs four more that isolate the HTTP client. They exist for the
http, s3, gcs and azure targets, `all` does not include them, and each has a
process of its own:

| id | name | what is timed |
|---|---|---|
| C1 | `cold-start` | a new filesystem object and `cold_count` (64) reads of 1 KiB at once |
| C2 | `many-small` | `many_count` (10,000) reads of 1 KiB, `many_concurrency` (64) at a time, on warm connections |
| C3 | `stream-read` | one download of `stream_size` (4 GiB) on one connection, thrown away |
| C4 | `stream-write` | one upload of the same size on one connection |

* The report has a table of their own: throughput, CPU per GiB or per 1,000
  operations, peak memory of the process, the requests, connections and
  protocols of the last iteration, and what each client was asked to do
  (`method`). The server counts on the nginx targets and behind the front, so
  every Python implementation has the figures there; on `s3`, `gcs` and
  `azure` without the front only fsfast's own request count is shown. `curl`
  and `s5cmd` have no counts. Nothing else may use that nginx then.
* Below the table, a C1 that opened no new connection is flagged (it was not a
  cold start), and so is an `-h1` cell in which the server saw HTTP/2. A log
  line is written when nginx is done with a request, so the last one of an
  iteration can be missing from the protocol column.
* OpenDAL (0.48.0) keeps its connections for the whole process: measured on
  `s3`, the first operator opened 64 connections for 64 reads and five later
  ones none. Its C1 therefore runs every iteration in a new process, which
  times the same two steps itself. Unlike the others' iterations after the
  warm-up, that includes the start of its runtime. C1 figures of OpenDAL from
  before 2026-12-25 are warm and must not be compared.
* On the plain `s3` target there is no server count, so a warm C1 of another
  client would not be seen there.
* The tasks are not all alike:
  * C3 is one GET for obstore (OpenDAL: one reader; the requests column says
    how many GETs that made). fsfast has no download that streams one GET to
    a file: it sends GETs of 64 MiB, one after another, and holds each one in
    memory before it is thrown away. Its peak memory therefore includes at
    least 64 MiB of data, and its CPU the copy of every segment into a Python
    object (both follow from the code; neither was measured apart).
  * C4 against the fake GCS server: it has no multipart upload, so obstore
    and OpenDAL send one request. OpenDAL's Python binding takes the whole
    object as `bytes` then: the harness reads the file into memory, so that
    cell's peak memory is at least `stream_size` and says nothing about
    OpenDAL elsewhere. (Its writer streams in parts, and is used where the
    service takes them.)
  * C1 and C2 of `s5cmd` are `cp prefix/*`: it lists the prefix first (more
    requests than the reads) and writes every object to a file (below
    `/dev/shm` where there is one).
* The CPU and memory of `curl` and `s5cmd` are those of the command, which a
  small launcher process starts: Linux keeps the parent's peak memory across
  `exec`. A command that stays below the launcher's own peak is shown as "not
  measurable, at most N".
* The competitors' buckets are made and removed by the reference
  implementation in a separate process, so that it is not in their peak
  memory.
* `--set stream_size=256M` and `--set many_count=1000` make them smaller. The
  profile `tiny` is for smoke tests.

Every workload runs `warmup` untimed and `repeat` timed iterations;
setup, verification and cleanup are untimed. Caches (`invalidate_cache`)
are cleared and the garbage collector runs before each iteration. Results
are verified (byte and entry counts). Profiles: `tiny` (smoke test, CI),
`default` (the documented numbers), `large` (1 GiB objects, 5 repeats);
`--set name=value` overrides any parameter (`--set size=1G`).

## Which HTTP client runs

`--http-client NAME` (default: `$FSFAST_HTTP_CLIENT`) is handed to fsfast's
process as `FSFAST_HTTP_CLIENT` and recorded as `meta.http_client`: `reqwest`
(what runs when nothing is asked for) or `native`, fsfast's own client.

## Old against new

`oldnew.py` answers whether a change made fsfast slower, by the rule of
[docs/phases/http-client-plan.md](../docs/phases/http-client-plan.md), 9.1.
`old`, `old2` (a second build of the old code) and `new` take turns, at least
ten runs each, one process per workload and run:

```sh
# the baseline: old against old
python bench/oldnew.py --targets http-h1 http-h2 -w cells --old2-python OLD2/bin/python
# two builds
python bench/oldnew.py --targets s3 -w cells,all --old2-python OLD2/bin/python --new-python NEW/bin/python
# two clients of one build, once there are two
python bench/oldnew.py --targets gcs-h2 -w cells --old-client reqwest --new-client native
```

For throughput, CPU and peak memory, `new` is "not slower" if its median is
within 3 % of that of `old`, or within the distance of `old` and `old2` if
that is larger. Fewer than ten good runs, or `old` and `old2` more than 10 %
apart, is "inconclusive", which is not a pass. The requests must be equal: no
run of `new` may send a count that no old run sent, nor more or fewer on
average than either old arm, so that retries in a few runs show. The exit
status is 1 if a run failed, a cell is slower or its requests differ; an
inconclusive cell is only reported. A run in which **no** cell is conclusive
says so in a heading and in a GitHub `::warning::`, and still exits 0.

Without `--old2-python` both old arms are the same binary, and the report says
that the spread is that of the machine only. A `new` whose extension module
has the same hash as that of `old` or `old2`, with the same client, is refused
(`--self-check` allows it); a run that imported another module than its arm's
fails. The tables are written after every round, marked "Partial", so a job
that is killed leaves what it had. The competitors are not in it: run `run.py`
on the same cells next to it.

Under a network profile (Linux, root): `sudo -E python bench/netem/netem.py
exec rtt80-1g -- python bench/oldnew.py --targets gcs-h2 -w C3,C4`. On GitHub,
the workflow "Benchmark of the HTTP client" does both for every target:

```sh
gh workflow run bench-http-client.yml -f net=rtt20-1g -f workloads=cells -f stream_size=256M -f runs=10
```

Both tables use `--profile default`, the sizes of the plan's section 9.

### Does a job fit in 350 minutes?

One job is one target. **These are estimates from the sizes, not
measurements**: they count the time on the wire of the defaults
(`rtt20-1g`, `cells`, 256 MiB, 10 runs), for the target with the most
implementations (`s3`, five).

* `oldnew.py`: 2 arms x 10 runs = 20 processes per cell. C3 moves the object
  three times (setup, warm-up, timed) and C4 twice, 2.15 s each at 1 Gbit/s:
  11 s. C2 reads 10,000 objects twice, 64 at a time at 20 ms (3.1 s each), and
  writes them once, 32 at a time (6.3 s): 13 s. 20 x 24 s = 8 min.
* `run.py`: 5 implementations x 3 rounds. C3 and C4 move the object 7 times
  (15 s), C2 is setup plus 3 reads (16 s). 15 x 31 s = 8 min.

That is about 16 minutes on the wire, plus about 10 to install (a guess). CPU
time, the emulator and process starts come on top and were not measured; the
job still fits if they make it twenty times slower than the wire.

Larger choices do not all fit. C3 and C4 alone move the object about 205 times
in a job (100 in `oldnew.py`, 105 in `run.py`):

| `stream_size` | 1 Gbit/s | 100 Mbit/s |
|---|---|---|
| 256M | 7 min | 73 min |
| 1G | 29 min | 4.9 h: does not fit |
| 4G | 2 h | 20 h: does not fit |

(Arithmetic on the wire time only.) `runs` 20 adds half as much again.
`workloads=all` has not been estimated.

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
loopback port and stops it afterwards (unless `start web bench` is up, see
above).

Each run works under unique names (`fsbench-<stamp>-<pid>-<impl>`) and
removes them; a sweep with `fsf rm -r` removes what a crashed worker left.
`fsf bench` can also be run by hand (`fsf --test-services bench s3://bucket
--create -w W1,W6 --size 1GiB`); arguments after `--` on the `run.py`
command line are passed to it.

`python bench/http_midpage.py [--nginx PATH]` is a microbenchmark of 64 KiB
HTTP ranged reads at aligned and unaligned offsets against a private nginx
(sendfile, tcp_nopush); it showed the 44 ms mid-page stall that fsfast-http
now avoids (see docs/BENCHMARKS.md).
