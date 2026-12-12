# Benchmark sweep infrastructure

`bench/sweep.py` is the static knob sweep of docs/PLAN.md §9.1 ("Benchmark
sweep infrastructure"). It answers two questions for every (network
profile, workload) cell:

1. Which static configuration is best, and how far are the defaults from it
   (the autotuner's "≥ 90% of the best static configuration" target, §4.9)?
   This is **exploratory**: see "Selection and multiplicity".
2. Is a **pre-specified** candidate configuration no worse than the
   defaults in every cell, with a one-sided statistical test (A0c, owner
   decision 12: a Python default size may change only when the baseline
   sweep supports it and its netem run passes)?

It also measures the noise that calibrates the tuner's deadband and sample
counts (§4.9 "Objective", §13 decision 10). S3 is the first target; the code
is backend-generic and was also run against the memory and local backends.

Files: `bench/sweep.py` (planner, orchestrator, worker, analysis, report),
`bench/sweepstats.py` (pure statistics), `bench/test_sweep.py` (tests; one
or more per review finding, named `test_S*`/`test_F*`). It reuses the
existing harness: `pyworker.make_fs`/`Worker` for filesystem construction,
data setup and cleanup, `run.Target`/`run.service_problem`/`run.sweep` for
scratch names, service checks and leftover removal, and
`bench/netem/netem.py` for the network profiles.

## Design

```
sweep.py (host namespace)                          per network profile
  plan + estimate + budget check                   ------------------------------
  remove stale fsbench-sweep-* roots               worker: sweep.py --worker
  for each profile: netem.apply (toxiproxy) ------>  (in fsfast-netN via ip netns exec)
    for each workload (cell), if its pilot fits:     a fresh fsfast instance per
      reset, warm-up round, pilot, planned rounds -->  iteration (or one per config,
      per round: guards (disk, net profile), pad,      --instances warm), data set up
        configs in block order, flush, CPU/IO PSI      once per profile
    netem.remove
  JSON + Markdown document (also on a crash; data removed in every case)
```

* **Cells and configs.** A cell is (profile, workload). Every cell runs
  `default` (no knob set: exactly what a user who sets nothing gets),
  `default-aa` (the default again, an A/A control; `--no-aa` drops it) and
  the grid of the knobs **that act on that workload** (at most 3 knobs,
  `MAX_KNOBS`). Grid values come from a coarse √2 ladder
  (`--knob request_size=4M:32M` gives 4, 5.75, 8, 11.25, 16, 22.75,
  32 MiB; sizes round to 256 KiB, counts to 1) or an explicit list.
* **Knob namespaces.** `NAME` or `fs.NAME` is a storage option,
  `open.NAME` an `open()` keyword, `cache.NAME` a `cache_options` entry.
* **Which knob acts where** (`KNOB_ACTS`, from F-a0-011 and
  `tests/python/test_plan_s3_read_size.py`). A knob is swept only in the
  cells of the workloads it can move; elsewhere its configs would be the
  default under another name, which wastes budget and turns noise into a
  "best static" (review F3). A knob that acts on none of the selected
  workloads is refused; `--all-knobs` turns the table off.

  | knob | acts on | why |
  |---|---|---|
  | `request_size` | W1r, W2, W3, W3c | the backend's ranged-GET size (8 MiB): `cat_file`, `cat_ranges`, `open()` reads without `cache_options` |
  | `cache.*` (e.g. `cache.request_size`) | W1r, W3 | `cache_options` of `open('rb')`: ranged-GET size and readahead maximum of that handle; `cat_ranges` ignores it |
  | `open.block_size`, `default_block_size` | W1w (+ W1r, W3 when `open.cache_type` is swept) | multipart part size of `open('wb')`; block size of the `blockcache`/`background` read modes only |
  | other `open.*` | W1r, W1w, W3 | `open()` keywords |
  | `max_concurrency` | W1r, W1w, W2, W3c, W4r, W4w, W5d | a ceiling on requests in flight (owner decision 8): parallel reads, uploads, batches, listing fan-out; not the serial W3/W5/W6 |
  | `part_size` | (none on the Python path) | Rust/CLI upload part size; Python `open('wb')` passes its own block size |
  | other storage options | all (assumed) | unknown |

  After the run, a config whose requests and bytes equal the default's is
  marked "(same wire)" in the report: the knob did nothing on the wire (it
  may still change timing, e.g. a concurrency ceiling).
* **Filesystem instances** (`--instances`, review F1). The HTTP host
  limiters are adaptive (AIMD): an instance's limit grows with its traffic,
  and its speed with it. Measured under `rtt20-1g`, W4r
  (`bench/results/sweep/sweep-20261212T093850Z-f1-warm.*`): with one
  instance per config, the default's limit went 83 → 139 over 8 rounds and
  its time 0.18 → 0.12 s, the A/A control's 77 → 111 and 0.18 → 0.15 s, so
  the A/A ratio was 0.889 (lower bound 0.84): "different history", not
  noise. The default is therefore **`fresh`**: a new instance per
  iteration, warmed by one identical untimed request (`exists(root)`), so
  every arm starts from the same client state
  (`...093856Z-f1-fresh.*`: limit 71 after every iteration of both arms,
  A/A ratio 0.966, per-pair sd 0.032). `warm` keeps one instance per
  config id (the A/A control and the pad have their own) and drops them at
  every cell start; it models a long-lived process but is
  history-dependent, so use it only to study that. With `fresh`, the
  sweep measures a newly created filesystem (the first seconds of a
  process); the endpoint limit before and after each iteration is in the
  document (`endpoint_limit_before/after`).
* **Interleaving in blocks** (review S3). Rounds come in blocks of two:
  round 2k runs the configs in a random permutation drawn from
  (`--seed`, k), round 2k+1 in the mirror order
  (`sweepstats.round_order`). Within a block each config's two positions
  sum to N − 1, so an additive linear drift adds the same total time to
  every config and cancels in the block ratio; the random permutation
  spreads slot effects over all configs instead of pinning the default to
  an edge (the earlier rotation put the default at positions 0, 10, 10, 0
  in rounds 0-3 of an 11-config cell). Every timed round starts with an
  untimed **pad** iteration (the default's settings under the id `pad`,
  `--no-pad` drops it) that absorbs round-boundary effects. A warm-up
  round (one untimed iteration per config) precedes the pilot. Orders,
  pads and seeds are in the document.
* **Teardown.** Written data is deleted right after the timing
  (`--teardown immediate`, the default) or at the end of the round
  (`deferred`). See "Server-side delete work" below for why deferring is
  not the default.
* **Guards before every round.** The free space of the disk that holds the
  services must be at least `--min-free-gb` (default 6 GB; the sweep waits
  up to `--disk-wait` s for the server to free space, then aborts), and
  under a network profile the slot's state file and its toxiproxy toxics
  must be the ones `netem.apply` set up (another engineer's
  `netem.py apply` on the same slot would otherwise switch the profile in
  place unnoticed; review F7). Either failure aborts the sweep (exit 1)
  with the document written.
* **Network check** (F7). Every iteration records the smallest per-op
  median TTFB from `stats()`. Under a profile every request pays at least
  the RTT, so a cell whose iterations show a TTFB below 0.8 × RTT is marked
  NETWORK CHECK FAILED (and the sweep exits 1).
* **CPU and I/O pressure** (F9). For every round the sweep records the
  share of wall time some task waited for a CPU (`/proc/pressure/cpu`
  "some") and for I/O, the cores kept busy in total and by processes other
  than the sweep's own two (the S3 server and toxiproxy count as "other").
  A round with CPU PSI ≥ `--contention-psi` (default 0.10) is counted as
  contended in the report; `--exclude-contended` leaves the blocks with a
  contended round out of the analysis (whole blocks, so pairing is kept).
  The 1-minute load average is still recorded but cannot attribute
  interference to a round.
* **Cleanup** (F12). The worker removes its data when it quits. When it
  could not (an exception, a kill, Ctrl-C: any `BaseException`), the
  orchestrator removes the scratch root with the Python filesystem (no
  `fsf` binary needed) and then with `run.sweep` if `fsf` exists, writes
  the document, and re-raises an interrupt. At start-up it removes
  `fsbench-sweep-<stamp>-<pid>` roots older than `--stale-hours` (12) that
  a killed orchestrator left behind.

### Workloads (PLAN §8.1, scaled to this machine)

The ids follow PLAN §8.1, not `bench/run.py`'s (whose W2 is a sequential
write and W6 random reads). W1 and W4 are split into read and write cells
because their knobs differ; W3c and W5d add the concurrent small-read and
deep-tree variants (review F8).

| id | PLAN | what is timed | `default` scale | `smoke` | `large` |
|---|---|---|---|---|---|
| W1r | W1 | `open('rb')` + `read(chunk)` to EOF | 256 MiB, 8 MiB reads | 2 MiB | 1 GiB |
| W1w | W1 | `open('wb')` + `write(chunk)` | 256 MiB | 2 MiB | 1 GiB |
| W2 | W2 | **non-overlapping** random 4 MiB ranges: one `cat_ranges`, or `cat_file` from `w2_concurrency` threads | 32 × 4 MiB | 4 × 128 KiB | 64 × 4 MiB |
| W3 | W3 | one `open('rb')`, random `seek`+`read` of 16-256 KiB, serially | 200 reads | 16 × 4-32 KiB | 500 |
| W3c | W3 | the same reads as `cat_ranges` batches of `w3c_batch` (Zarr/kerchunk style) | 200 in batches of 32 | 16 in 4s | 500 |
| W4r | W4 | `cat()` of small files | 500 × 16 KiB | 10 × 4 KiB | 2000 |
| W4w | W4 | `pipe()` of small files | 500 × 16 KiB | 10 | 2000 |
| W5 | W5 | `ls(detail=True)` + `find()` of one flat directory | 2000 keys | 20 | 10,000 |
| W5d | W5 | `find` + `walk` + `glob` + `du` of a tree (`w5d_fanout`^`w5d_depth` leaf dirs) | 2000 keys, 8² dirs | 20, 2² | 10,000, 8³ |
| W6 | W6 | `info`/`exists`/`isdir` in turn, one after another, 1 in 4 on a missing key | 1000 calls | 30 | 3000 |

* **W2** (review F2) draws its ranges without overlap (random gaps,
  `sweep.w2_ranges`). The earlier draw of 32 random starts in a 256 MiB
  object overlapped heavily: the union was 103-117 MB of the 134 MB
  "useful" bytes, so reported throughput exceeded the link (125 MB/s at
  1 Gbit/s) and amplification fell below 1. Throughput and waste now use
  the **distinct** bytes asked for (the union of the requested ranges).
  PLAN's concurrency levels 1/16/64/256 are `--scale-set w2_concurrency=N`
  (threads issuing one range each; set `w2_ranges` ≥ N).
* **W3 is a serial RTT counter**: one handle, one exact-range GET per read
  (≈ 200 × RTT); size knobs act on it only when they are smaller than the
  reads. W3c is the concurrent counterpart.
* **W5 is 4 LIST requests**; listing fan-out (§4.9 knob 9) shows only in
  W5d. 1M keys need dedicated hardware.
* **W6 is serial** (≈ 1.25 requests × RTT per call): useful for noise and
  for metadata caching, not for size or concurrency knobs.

`--scale-set FIELD=N` overrides any size. Offsets and sizes come from a
seed per round, identical for all configs of the round (pairs see the same
reads).

### Network profiles

`--profiles rtt20-1g,rtt80-100m` (the fault-proxy reference points of
`bench/netem/profiles.toml`); `none` is plain loopback. The delay backend is
**toxiproxy** (`--net-backend toxiproxy`, the default here): it is the
validated one (`bench/results/netem/netem-validate-*.json`); this kernel has
no `sch_netem`. With toxiproxy every application-level round trip pays the
RTT but the TCP handshake does not, and TCP sees a near-zero RTT (no
window/BDP effects), so connection-count and window effects are
under-represented; see docs/BENCHMARKS.md, "Network emulation profiles".
The rate caps are TBF qdiscs on the veth, shared by all connections. The
sweep refuses to start if the netem slot (`--net-slot`, default 0) is
already in use, re-checks it before every round (above), and removes the
profile when the profile's cells are done.

## Statistics

### The paired, one-sided test on blocks

For a config C against the default D, block k gives two rounds with the
times (t_C, t_D) of each. The block's statistic is the log ratio of
throughputs over the block,

  d_k = log((t_D,2k + t_D,2k+1) / (t_C,2k + t_C,2k+1)),  k = 1..n,

(summed times: an additive linear drift adds the same total to both sums;
`test_S3_linear_drift_cancels_within_mirrored_blocks`). With mean m and
standard deviation s over n blocks, the ratio estimate is exp(m) and the
**one-sided lower bound** at `--conf` (default 90%) is

  L = exp(m − t_{conf, n−1} · s / √n).

C **passes** "no worse than the defaults" when L ≥ `--margin` (default
0.95; §4.9 goal 3, §8.4) **and none of its iterations failed** (review S1:
an iteration that errors is excluded from the blocks, so a config that
times out whenever it would be slow would otherwise be graded on its fast
rounds; it is now FAIL (errors), never "best", and the candidate verdict
fails). With n < 2 there is no variance estimate and the test fails. An
incomplete trailing block is not used.

Why this method:

* **Paired.** Load from other engineers' jobs, RustFS compactions and trash
  purges and page-cache state move all configs of a round together;
  pairing removes that shared component.
* **Blocks, not rounds.** Within a mirrored pair of rounds the per-round
  log ratios carry ± the position difference × drift; treating them as
  independent pairs inflated s and failed true nulls at even n and left a
  bias at odd n (review S3). The block is the unit whose errors are
  independent; the price is half the degrees of freedom.
* **Randomised order** makes slot effects noise instead of bias, the pad
  absorbs the round boundary.
* **Log ratios.** Performance effects are multiplicative; the bound is a
  bound on a ratio, which is what the acceptance criterion is stated in.
* **t rather than bootstrap.** With 2-8 blocks the percentile bootstrap
  under-covers. `bootstrap_ratio` is reported next to the t bound
  (`vs_default_bootstrap`) from 5 blocks on (below that its resampled
  means take a handful of values); when the two bounds fall on opposite
  sides of the margin the report says "(t/bootstrap disagree)": the
  verdict stays the t verdict, and the cell needs more blocks before it is
  relied on.

### Selection and multiplicity (review S2)

Two different questions, two procedures:

* **Exploratory (the grid).** Every grid config is tested against the
  default at the one-sided level, and `best_static` is the config with the
  highest median throughput, excluding the A/A control and configs with
  failed iterations. Picking the best of K configs and judging it on the
  same rounds inflates its false-pass rate (7 configs exactly at the
  margin, 8 blocks: the pre-specified one passes 10% of the time, the
  best-looking one about 48%; `test_S2_selection_from_the_grid_is_adjusted`).
  The report therefore labels `best_static` *exploratory* and gives every
  config a **Bonferroni-adjusted** bound (`adj`, `lower_adjusted`,
  `passes_adjusted`: one-sided level 1 − (1 − conf)/K, K = grid configs of
  the cell), which keeps the false-pass rate of the selected config at or
  below 1 − conf. `default_vs_best` is likewise upward-biased: the best
  static is a maximum over noisy medians (winner's curse).
* **Confirmatory (A0c, decision 12).** The candidate is fixed *before* the
  run: `--candidate CONFIG_ID` (a config id of the grid, e.g.
  `cache.request_size=16M`). Its verdict `candidate_verdict` is an
  **intersection-union test**: it passes only if it passes in **every**
  cell, each at the unadjusted level (L ≥ margin, no failed iteration,
  network check passed). An intersection-union test needs no correction
  across cells: its overall false-pass rate is at most the per-cell rate.
  A candidate chosen from an earlier sweep's results must be confirmed in
  a **new** sweep (new rounds; typically only default, A/A and the
  candidate), never on the rounds it was chosen from. In cells where none
  of the candidate's knobs acts the verdict is "n/a"; where some act, the
  candidate is the config with those knobs.

### Run-count selection (review S4, F4)

After the pilot (`--pilot` rounds, default 6 = 3 blocks; even, ≥ 4) each
comparison has a block-level sd s with pilot − 1 degrees of freedom. The
cell gets the largest of, over its comparisons:

* **power**: the smallest n with
  (t_{conf,n−1} + t_{power,n−1}) · s_u / √n ≤ log(plan_ratio / margin),
  where s_u is the upper `--sd-conf` (80%) confidence limit of s
  (s · √(df / χ²_{1−0.8,df}), a Stein-type two-stage plan, because a
  3-block pilot sd is below half the true sd in a sizeable share of runs)
  and `--plan-ratio` (1.0) is the true ratio at which a config should pass
  with probability `--power` (0.8);
* **precision**: the smallest n with t_{(1+conf)/2,n−1} · s / √n ≤
  log(1 + `--target-pct`) (3%; 0 turns it off);

capped by `--max-rounds` (12) and the cell's share of the time budget. The
decision records both needs, the planning sd and the **expected false-fail
rate** at the planned blocks (P(L < margin) for a config at the planning
ratio, shifted-t approximation); the report prints it per cell. Across
the 6+ cells of an A0c verdict the chance that an acceptable candidate
fails somewhere is 1 − Π(1 − p_cell): with 80% power per cell and six
cells, about 1 − 0.8⁶ ≈ 74% in the worst case, which is why the power
plan uses an upper sd limit and why a failed verdict should be read cell
by cell (a narrow miss at a capped cell is not evidence of a regression).
`test_S4_power_planning_keeps_false_fails_low`: at true ratio 1.0 and
per-block sd 0.03 the full pipeline fails ≤ 15% per cell (the earlier
CI-width plan failed a 2%-loss config in at least one of 6 cells 60% of
the time).

After the planned blocks the sweep **re-checks** both targets with the
final sd (review F4: a quiet pilot under-plans). If a comparison misses,
the cell is extended once within the caps; if it still misses, the
decision says `target_missed` and "TARGET MISSED (sd grew after the
pilot …)", the report header says so and the cell is listed with the
capped cells. A cell capped already at planning stays "CAPPED" (its miss
is the cap's).

### Requests, bytes, link and CPU

Per iteration, from `stats()` of the config's instance (wire counters for
S3): `requests_by_class` with LIST split out of `put` (S3 bills LIST in the
PUT class; get/put/list/free add up to `requests`), retries, throttles and
errors; `bytes_fetched` (wire `bytes_read`) and `bytes_written`.

* **distinct** = the union of the byte ranges the workload asked for;
  **amplification** = bytes moved ÷ distinct (fetched for reads, sent for
  writes); **wasted** = fetched − distinct, reported **only for data reads**
  (W1r, W2, W3, W3c): it is the A0c "bytes wasted on random reads" input.
  For the metadata workloads (W4r counts ops, W5, W5d, W6) the response
  bodies (LIST XML, 404 bodies) are reported as **resp**, not as waste
  (review F10).
* **link** = max(fetched ÷ (download rate × time), written ÷ (upload rate
  × time)) per config (PLAN §8.3 "fraction of the network limit"). A cell
  whose default reaches ≥ 85% of the profile's rate is **LINK-BOUND**: no
  knob can beat the default there, so it is excluded from any "better than
  the defaults" reading (§8.4 excludes bound cells) while still counting
  for "no worse" (review F5). To discover knob effects without the cap,
  run the latency-only profiles `rtt20`/`rtt80`.
* **CPU** (PLAN §8.3, review F13): client CPU seconds (`RUSAGE_SELF`: the
  Rust runtime threads included) per GiB of distinct data, or per 1000 ops
  for the metadata workloads, and a paired **CPU ratio** config ÷ default
  (geometric mean over blocks of summed CPU).

### Noise and calibration of the deadband and sample counts

The A/A control is the default run again as a separate config in every
round, at random positions (it is no longer always adjacent to the
default; review S5). Its block log ratios against the default are pure
noise. The report gives the **per-pair equivalent** σ = √2 × block sd, its
df (blocks − 1) and its 80% upper confidence limit, and derives, with
**t quantiles at that df** (the A/A σ comes from a few blocks; the normal
quantile understated the deadband by ~1.4× at df 3):

* the **deadband** that a null comparison averaged over n pairs crosses
  with probability ≤ 5% (one-sided): exp(t_{0.95,df} · σ / √n) − 1, for
  n = 1, 8 and 32 (`deadband_from_noise`);
* the **pairs needed to detect a real 5% gain** with 80% power at the 5%
  level: ((t_{0.95,df} + t_{0.80,df}) · σ / log 1.05)²
  (`samples_to_detect`);
* the rounds needed for the CI target.

How to use them for §13 decision 10: the tuner's starting guesses are a 5%
deadband and 32 samples per comparison. If the measured σ (prefer its
upper limit when df is small) gives a 32-sample deadband below 5% and a 5%
gain is detectable in ≤ 32 samples, the guesses stand; otherwise the
deadband goes up to the measured value (noise must not move knobs) or the
sample count up to `pairs_to_detect_5pct`. The sweep measures **run-to-run**
noise of whole iterations; the tuner's sub-epochs are shorter, so their
noise is larger: scale σ by √(iteration length ÷ sub-epoch length) as a
first approximation, and confirm with the per-request histograms in
`stats()` once A1a records sub-epoch samples. With `--instances fresh` the
A/A noise includes per-iteration client start-up (one connection pool,
limiter at its initial value); that is the honest noise of comparing
equal-state arms, and larger than the warm-instance σ of the timing run.

### Server-side delete work (review F11)

On RustFS a delete moves the object to `.rustfs.sys/tmp/.trash` inside the
server's volume; the trash is purged **in bulk on the server's own timer**.
Observed on 2026-12-12: two loopback W1w runs (≈ 52 × 256 MiB written and
deleted in ≈ 2 min) left 14 GB in the trash, which disappeared in one purge
about 3 minutes later (free disk 19 → 5.9 → 19 GB). So the server's delete
work lands wherever the purge timer fires, not after the client's delete,
and moving deletes to the round end cannot keep it out of the timings:
measured A/A per-pair σ of loopback W1w (default scale, 8 rounds each)
was 0.21 with immediate deletes and 0.33 with deferred ones
(`bench/results/sweep/sweep-20261212T0939*-f11-*`). Deferred teardown
stays an option (`--teardown deferred`) but is not the default, because it
also keeps a round's output on the server longer. What helps:

* the pad iteration and block pairing (the purge hits whole rounds);
* the I/O-pressure share per round (`psi_io_some_share`) shows purge
  rounds; `--exclude-contended` works on CPU PSI only, so check the I/O
  share before trusting a loopback write cell;
* treat loopback write cells as server-bound (as §4.9 does) and judge
  writes under the network profiles, where 256 MiB takes 2.7-23 s and the
  write rate, hence the trash growth, is far lower;
* the **disk guard** (`--min-free-gb`): a loopback W1w cell at the default
  scale writes ≈ 100+ MB/s into the trash and can fill this disk before a
  purge; the sweep waits for the purge and aborts if space does not come
  back.

## Planning and the runtime budget

Before anything starts, the sweep prints a table of cells × configs ×
rounds × estimated wall seconds per config-iteration, the one-off setup
per profile and the total at `--max-rounds` (and for the pilots only), and
**refuses to start** (exit 2) when the total exceeds `--budget` (minutes,
default 60) unless `--force`. `--plan` prints the plan and exits.

The estimate (review F6) prices every round as: warm-up round + rounds ×
(default-like configs × s/iter + knob configs × `--knob-cost-factor`
(1.5) × s/iter) + one pad per round, plus setup. s/iter comes from the
model (`iter_model`, fixed cost + serial round trips × RTT + bytes ÷
min(link rate, loopback rate), with the untimed prep/teardown of the
small-file and listing cells folded in) or, with `--estimates DOC...`, from
earlier documents' **wall** seconds per config-iteration
(`iter_wall_s_median`: round wall ÷ iterations per round, so prep,
teardown, pad and flush are included; older documents only have the
timed `iter_s_median`, which is 1.5-3.7× too low for W4/W5).

At run time, before each cell, the sweep checks that the cell's data
setup, warm-up and pilot still fit the remaining budget; a cell that does
not is **skipped** and listed (`doc["skipped"]`, exit 3) instead of
overrunning. A cell's share of the remaining budget then caps its rounds
(reported as CAPPED).

Exit status: 0 done; 1 an iteration failed, a network check failed, or the
sweep aborted (network profile changed, disk guard, worker crash); 2
refused by the budget; 3 cells skipped for the budget.

## How to run

```sh
eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
. .venv/bin/activate   # fsfast built: maturin develop --release -m crates/fsfast-py/Cargo.toml

# plan only
python bench/sweep.py --target s3 --profiles rtt20-1g,rtt80-100m \
    -w W1r,W3 --knob cache.request_size=4M:32M --plan

# A0c, exploratory (root: the profiles need a network namespace): the
# open() request size where it acts (W1r, W3) and the backend request size
# where cat_ranges reads (W2, W3c); separate sweeps, separate budgets
python bench/sweep.py --target s3 --profiles rtt20-1g,rtt80-100m -w W1r,W3 \
    --knob cache.request_size=4M:32M --label a0c-open --out bench/results/sweep
python bench/sweep.py --target s3 --profiles rtt20-1g,rtt80-100m -w W2,W3c \
    --knob request_size=4M:32M --label a0c-ranges --out bench/results/sweep

# A0c, confirmatory: one candidate picked from the exploratory sweeps,
# fresh rounds, the verdict over every cell
python bench/sweep.py --target s3 --profiles rtt20-1g,rtt80-100m -w W1r,W3 \
    --knob cache.request_size=16M --candidate cache.request_size=16M \
    --label a0c-confirm --out bench/results/sweep

# upload part size
python bench/sweep.py --target s3 --profiles rtt20-1g,rtt80-100m -w W1w \
    --knob open.block_size=8M:64M --knob max_concurrency=5,10,20

# re-render a document's tables
python bench/sweep.py --report bench/results/raw/sweep-...json

# tests (no services, ~15 s)
.venv/bin/python -m pytest bench/test_sweep.py -q
```

Output: `--out` (default `bench/results/raw/`, git-ignored)
`sweep-<stamp>[-label].json` (every round, order, pad, flush, CPU/IO
pressure, load average, per-config time, wall, CPU, TTFB, endpoint limits,
requests, bytes; the plan; the analysis; the candidate verdict) and a `.md`
summary; a `.partial.json` is kept up to date during the run. Documents
worth keeping go to `bench/results/sweep/`.

## Measured seconds per round (planning the real sweep)

Measured on 2026-12-12 with the first version of the sweep
(`bench/results/sweep/sweep-20261212T085822Z-timing.{json,md}`): S3
(RustFS) at the `default` scale except W6 at 250 calls, configs `default`
and `default-aa` only, 2 rounds per cell, **warm instances**, release
build of the tree at 8da1285, load average 0.1-2.8. "s/iter" is the median
*timed* seconds of one config-iteration (add the untimed prep/teardown:
1.5-3.7× for W4/W5; new documents record the wall time). σ is the old
per-round A/A sd from 2 rounds with warm instances: an order of magnitude
only (it is not the block sd of the current method, and fresh instances
add start-up noise). The W2 row predates the non-overlapping ranges: its
throughput at 20/80 ms exceeded the link because overlapping bytes were
counted twice (review F2), and its fetched/returned 0.82 is that artefact.

| workload | loopback s/iter | rtt20-1g s/iter | rtt80-100m s/iter | default throughput (loopback / 20 ms / 80 ms) | requests per iter (default) | σ loopback / 20 / 80 |
|---|---|---|---|---|---|---|
| W1r 256 MiB | 0.28 | 2.33 | 22.8 | 996 / 115 / 11.8 MB/s (link-bound at both profiles) | 33 GET | 0.012 / 0.032 / 0.003 |
| W1w 256 MiB | 1.77 | 2.73 | 22.9 | 214 / 100 / 11.7 MB/s | 8 PUT (6 parts of 50 MiB + create + complete) | 0.90 / 0.061 / 0.000 |
| W2 32 × 4 MiB | 0.19 | 1.08 | 9.5 | (overlap artefact, re-measure) | 20.5 GET | 0.106 / 0.006 / 0.001 |
| W3 200 reads | 0.54 | 4.98 | 17.8 | 50 / 5.8 / 1.6 MB/s | 201 GET (one per read + HEAD; no waste) | 0.049 / 0.001 / 0.002 |
| W4r 500 files | 0.05 | 0.19 | 0.86 | 9,680 / 2,544 / 576 files/s | 500 GET | 0.029 / 0.001 / 0.035 |
| W4w 500 files | 0.18 | 0.26 | 0.95 | 2,778 / 1,845 / 554 files/s | 500 PUT | 0.047 / 0.005 / 0.027 |
| W5 2000 keys | 0.12 | 0.20 | 0.47 | 17 / 9.9 / 4.2 (ls+find)/s | 4 LIST | 0.006 / 0.024 / 0.002 |
| W6 250 calls | 0.21 | 7.04 | 25.9 | 1,165 / 35.6 / 9.6 calls/s | 250 GET + 62 LIST (missing keys) | 0.21 / 0.001 / 0.001 |

Setup per profile (untimed, once): the 256 MiB object (≈ W1w time), 500
small files and the 2000-key directory (≈ 1-20 s). Planning rules of thumb:

* At 80 ms / 100 Mbit/s every 256 MiB transfer costs ≈ 23 s, so a W1r or
  W1w cell with a 7-value ladder plus the two defaults costs
  ≈ (9 + 1 pad) × 23 s ≈ 4 min per round before the knob-cost factor; with
  a 6-round pilot and a warm-up, ≈ 28 min per cell. W1r and W1w are
  link-bound at both reference profiles (92-94% of the cap): use them for
  "no worse" only, and `rtt20`/`rtt80` (no cap) to find knob effects.
* W6 is latency-bound: ≈ 1.25 requests × RTT per call, so the default 1000
  calls take ≈ 28 s at 20 ms and ≈ 104 s at 80 ms per config-iteration. It
  has no S3 size knob; run it with the defaults (noise only) or reduce
  `w6_ops`.
* Loopback write cells are dominated by RustFS's trash purges (above);
  judge writes under the profiles.
* A full S3 W1-W6 × {20, 80 ms} baseline with one 3-knob grid does not fit
  60 min; split it into per-workload sweeps with the knobs that act
  (table above; the sweep drops the others itself), and plan each with
  `--estimates` from an earlier document of the same version.

## Review log (2026-12-12)

What the review of the first version found and what changed (tests in
`bench/test_sweep.py` carry the finding id):

| id | finding | change |
|---|---|---|
| S1 | failed iterations dropped, config still passed / won | pass requires no failed iteration; never best; FAIL (errors) |
| S2 | selection from the grid not adjusted; cross-cell rule unstated | Bonferroni `adj` bound, best labelled exploratory, `--candidate` IUT verdict |
| S3 | rotation unbalanced, mirrored rounds analysed as independent | blocks of random + mirrored rounds, block-level test, pad |
| S4 | run counts for CI width from a point sd | power-based plan from an upper sd limit, expected false-fail reported |
| S5 | A/A adjacent to default; z-based deadband | random A/A position, t-based deadband with df, sd upper limit |
| S6 | 90% / 0.95 hard-coded; t/bootstrap rule not implemented | labels from `--conf`, `--margin`, disagreement flagged |
| F1 | shared, history-dependent instances | fresh instance per iteration (default), per-id warm option, limits recorded |
| F2 | overlapping W2 ranges | non-overlapping ranges, distinct-byte throughput and waste |
| F3 | knobs swept where they do nothing | `KNOB_ACTS` per cell, refusal, "(same wire)" flag, A/A excluded from best |
| F4 | missed CI target silent | re-check, one extension, TARGET MISSED in decision, report, caps |
| F5 | link-bound cells not flagged | link utilisation per config, LINK-BOUND cells |
| F6 | estimate not a bound | wall-based estimates, knob-cost factor, pads, per-cell pilot check and skip |
| F7 | network profile not verified per iteration | TTFB floor check per cell, slot/toxics guard per round |
| F8 | workloads cannot exercise tunables | W3c, W5d, W2 concurrency; which knob acts where |
| F9 | load average cannot attribute interference | CPU/IO PSI and other-process cores per round, contended flag, opt-in exclusion |
| F10 | metadata response bytes reported as waste | waste for data reads only, resp column |
| F11 | deletes may overlap next timing | measured: RustFS purges deletes on its own timer; deferral did not help, kept as option; disk guard |
| F12 | narrow crash cleanup | cleanup for any exception/interrupt via the Python fs, stale-root sweep |
| F13 | CPU not reported | CPU s/GiB or s/1k ops, paired CPU ratio |

## Limitations

* **toxiproxy only.** No `sch_netem` on this kernel: no handshake delay, no
  TCP window/BDP effects; cells where the number of connections matters
  (W1/W2 concurrency) are optimistic for small concurrency at high RTT.
* **RustFS on loopback** is the server: no prefix scaling, throttling or
  burst credits (§13 decision 11); its compactions and trash purges are
  part of the measured noise.
* **Fresh instances measure a new filesystem.** The default
  `--instances fresh` gives every arm the same start, at the price of not
  measuring the steady state a long-lived process reaches (its AIMD limit
  keeps growing: 83 → 139 in 8 W4r rounds); `--instances warm` measures
  that, with history-dependent arms.
* **Iteration-level noise only.** The A/A noise is per whole iteration; the
  tuner's sub-epoch noise needs the per-request signals (see above).
* **Run counts follow the noisiest comparison** of a cell, so a clearly
  worse but noisy config can force a cap (reported).
* **Shared machine.** Load from other jobs is recorded, not prevented;
  contended blocks can be excluded.
* Only S3, memory and local have been run; the other bench targets should
  work through the same `pyworker` paths but are untested here. `http`
  (needs a private nginx) is not supported.
