# A0c: Python S3 and GCS `open()` size defaults

Autotuner phase A0c (docs/PLAN.md §9.1), decided under owner decision 12
(§13, decided 2026-12-11: "yes, gated"). Run on 2026-12-12.

**Verdict.**
- **S3: `S3FileSystem.default_block_size` changes from 50 MiB (s3fs's value)
  to 32 MiB.** The gate passed in all 10 reference cells of a fresh
  confirmation run at 20 and 80 ms (lowest bound 0.976), and in 2 extra
  512 MiB upload cells.
- **The ranged-GET size stays 8 MiB.** The `request_size` 16 and 32 MiB
  candidates fail the gate.
- **GCS stays at 16 MiB.** The only evidence for a change comes from the
  emulator, and there is no 80 ms run.
- Explicit user values are never changed.
- Release note: `CHANGELOG.md`, "Unreleased".

## What the size knobs do (F-a0-011)

| knob (Python S3) | default before / after | acts on |
|---|---|---|
| `request_size` (backend `IoHints.request_size`) | 8 MiB / 8 MiB | Ranged-GET size of `cat_file`, `cat_ranges` and `open('rb')` reads without `cache_options`. Readahead maximum is 8 × that (64 MiB). |
| `default_block_size` (class default, forwarded per `open()` as a default, not a pin) | 50 MiB / **32 MiB** | `open('wb')` multipart part size. Block size of the `blockcache`/`background` read modes, whose blocks are still fetched in `request_size` parts. **Not** the default `readahead` read path. |
| backend `part_size` (not a Python class default) | 16 MiB / 16 MiB | Part size of `put`/`put_file`/`pipe_file`. Unchanged by A0c. A constructor `default_block_size` is forwarded to the backend and replaces it (and pins it); the class attribute is not. |
| GCS `default_block_size` | 16 MiB / 16 MiB | Resumable-upload chunk size of `open('wb')`. Block-cache blocks. |

## Candidates

All candidates come from the baseline sweep (`bench/results/sweep-baseline/`,
docs/BENCHMARKS.md "Baseline sweep (2026-12-12)"):

1. **`request_size=16M`** (pre-specified in the baseline) and 32M, the
   "s3fs-like larger reads". Rejected:
   - The uncapped rtt20 W1r cell fails "no worse": lower bound 0.935 for
     16 MiB and 0.858 for 32 MiB.
   - W2, W3 and W3c send exactly the same requests, so wasted bytes are
     unchanged (W2 2.1-2.5 MiB, W3 1.1 MiB, W3c 2.8 MiB). The "fewer bytes
     wasted" clause cannot be met.
   - The only gain is fewer GETs in W1r.

   No confirmation run was needed: the baseline already shows the failure.
2. **S3 `default_block_size` 8 / 16 / 32 MiB.**
   - 16 MiB fails at rtt80-100m: 0.392, because every part times out once.
   - 8 MiB passes the speed test (baseline lower bounds 1.071 / 0.966 /
     1.121 / 1.181) but sends 4.25× the PUTs. **This rejection is a cost
     judgement outside the written gate**, which has no request-cost term;
     8 MiB was not taken to a confirmation run. PLAN §8 does report requests
     by price class, and 4.25× PUTs for a ≤ 7% gain at 20 ms was judged not
     worth a default change. The owner agreed on 2026-12-12.
   - 32 MiB was the only size no worse in every write cell (1.036 / 1.003 /
     1.005 / 0.992).

   It was picked from that grid, so its baseline bounds are exploratory.
   The adjusted bounds were 0.899 and 0.942 in the uncapped cells. It became
   **the leading candidate**, confirmed below on new rounds.
3. **GCS `open.block_size` 8 / 32 MiB.** Not taken further (see "GCS").

## Gate

A default changes only if all of these hold for the candidate against the
current defaults:

- **Reads:** the one-sided lower 90% bound of throughput new ÷ old is
  ≥ 0.95 in every read cell (W1r, W2, W3, W3c) at both reference profiles.
- **Writes:** the same test holds in the write cells (W1w), because part size
  acts on uploads.
- No iteration failed.
- **Fewer bytes wasted on random reads.**
- **Its own netem run:** a new, interleaved confirmation run at 20 and 80 ms.
  It reuses none of the sweep's samples and uses `--candidate`, so the
  verdict is an intersection-union test across all cells.
- A release note.

**How "fewer bytes wasted" applies to a block-size candidate.** This is how
I read the clause; the owner confirmed this reading on 2026-12-12. A block size does not act on
the default `readahead` read path. There, wasted bytes must stay the same,
and the run shows they do: identical requests and bytes. The block size does
act on `blockcache` reads, and there the wasted bytes must fall. They do (see
below). If the clause is read as "fewer wasted bytes on the default read
path", no size default can ever meet it, `request_size` included. The
baseline showed that only the coalescing and readahead controllers (loops 6
and 7) can.

Support for this reading: the PLAN §9.1 A0c row itself frames the question
as "whether the forwarded class default ... should keep sizing block-cache
blocks and upload parts", which is the `blockcache` path. **The change
rests on this reading, which the owner confirmed on 2026-12-12** (recorded
under decision 12 in PLAN §13). Under the strict reading the verdict would
have been (b), with the class default staying at 50 MiB.

**Netem.** Delay and rate shaping use the validated **toxiproxy** backend of
`bench/netem/`.
- The kernel's `sch_netem` qdisc is **not validated** and is not available on
  this machine, so it was not used.
- With toxiproxy, handshakes do not pay the RTT and TCP sees a near-zero RTT
  (docs/BENCHMARKS.md, "Network emulation profiles").
- Rate caps are TBF qdiscs on the veth.

## Data: the confirmation run (fresh rounds)

`bench/sweep.py --target s3 -w W1r,W1w,W2,W3,W3c --profiles rtt20-1g,rtt80-100m --knob default_block_size=32M --all-knobs --candidate default_block_size=32M --max-rounds 10 --seed 20261213`
→ `bench/results/a0c/sweep-20261212T121853Z-a0c-confirm.{json,md}`.
- Python `fsfast.S3FileSystem` path, a fresh instance per iteration.
- 3 configs per cell: default, the A/A control and the candidate.
- Mirrored randomised blocks, 46 min wall time.
- Read cells use `--all-knobs`, so the candidate also runs where it cannot
  act; this checks that it really does nothing there.

| profile | cell | default thr | ratio | **lower 90%** | requests (default → cand) | wasted MiB (default = cand) | notes |
|---|---|---|---|---|---|---|---|
| rtt20-1g | W1r | 114.4 MB/s | 1.005 | **0.996** | GET 33 → 33 | 0.0 | same wire, link-bound |
| rtt20-1g | W1w | 103.4 MB/s | 1.055 | **1.007** | PUT 8 → 10 | - | capped (A/A 1.034, see limitations) |
| rtt20-1g | W2 | 105.2 MB/s | 0.997 | **0.992** | GET 26.5 → 26.5 | 3.0 | same wire, link-bound |
| rtt20-1g | W3 | 5.0 MB/s | 1.007 | **0.994** | GET 201 → 201 | 1.3 | same wire |
| rtt20-1g | W3c | 33.0 MB/s | 0.990 | **0.976** | GET 196.5 → 196.5 | 3.0 | same wire, capped by time |
| rtt80-100m | W1r | 11.8 MB/s | 1.002 | **0.999** | GET 33 → 33 | 0.0 | same wire, link-bound |
| rtt80-100m | W1w | 11.7 MB/s | 1.004 | **1.003** | PUT 8 → 10 | - | link-bound, no retries |
| rtt80-100m | W2 | 11.4 MB/s | 1.001 | **0.999** | GET 26.5 → 26.5 | 3.0 | same wire, link-bound |
| rtt80-100m | W3 | 1.5 MB/s | 1.001 | **0.997** | GET 201 → 201 | 1.1 | same wire |
| rtt80-100m | W3c | 5.8 MB/s | 1.019 | **0.991** | GET 197 → 197 | 3.0 | same wire, capped |

Candidate verdict: **passes in every cell**, minimum lower bound 0.976
(rtt20-1g W3c, a same-wire cell, so that bound is noise). There were no
failed iterations and no retries, and the network check passed everywhere:
minimum TTFB 22.1-22.4 ms at 20 ms and 82.3-82.8 ms at 80 ms.

### Extra cells: 512 MiB uploads (more parts than streams)

At 256 MiB, 50 MiB parts make 6 parts and 32 MiB parts make 8. Both are
fewer than the 10 upload streams. The baseline's 16 MiB failure (every part
hit the 15 s `read_timeout` at 80 ms / 100 Mbit/s, finding
`task_f27b7ea9`) raised the question of whether more parts than streams
exposes larger parts too. A separate fresh run used a 512 MiB object: 11
parts at 50 MiB, 16 at 32 MiB.
`bench/results/a0c/sweep-20261212T114853Z-a0c-w1w-512m.{json,md}`.

| profile | default thr | ratio | lower 90% | PUT (default → cand) | notes |
|---|---|---|---|---|---|
| rtt20-1g | 111.1 MB/s | 1.005 | **0.985** | 13 → 18 | link-bound (89%), capped |
| rtt80-100m | 11.8 MB/s | 1.001 | **1.001** | 13 → 18 | link-bound (95%), no retries |

Neither size times out with 10 concurrent parts. The 16 MiB failure is
specific to that size (mechanism still open, `task_f27b7ea9`); it does not
come from "more parts than streams".

### Bytes wasted on random reads

- **Default `readahead` path (W2, W3, W3c above):** identical requests and
  bytes for both arms.
- **`blockcache` path:** sparse random reads of 16-256 KiB from a 200 MiB
  object, 5 seeds each, loopback RustFS behind the recording proxy. Bytes
  only, deterministic. Script `bench/results/a0c/blockcache_waste.py`, data
  `bench/results/a0c/blockcache-waste.json`.

| reads per open | asked | fetched, 50 MiB blocks | fetched, 32 MiB blocks | wasted 50 → 32 |
|---|---|---|---|---|
| 4 | 2.8 MiB | 750 MiB | 544 MiB | 747 → 541 MiB (-28%) |
| 16 | 10.8 MiB | 1000 MiB | 944 MiB | 989 → 933 MiB (-6%) |
| 64 | 43.9 MiB | 1000 MiB | 1000 MiB | equal (whole object fetched) |

Per case, 32 MiB fetched no more than 50 MiB in 15 of 15 cases, and fewer
in 9.

### Supporting numbers from the baseline (exploratory, not used for the verdict)

- **Uncapped rtt20 / rtt80 W1w:** 32 MiB at 1.218 / 1.084 (lower 1.005 /
  0.992). These cells are server-bound on RustFS, with A/A noise of 0.45 /
  0.20.
- **Rust `fsf` reference:** 16 MiB parts with 16 streams run 6-7% faster
  than the Python 50 MiB default at 20 ms.

## Effect, in short

- **Uploads (`open('wb')`):**
  - Link-bound cells: no change (ratio 1.000-1.005).
  - rtt20-1g at 256 MiB: +5.5% raw, but about +2% against the A/A control.
  - Server-bound loopback cells in the baseline were faster.
  - **Request count:** +25% PUT-class requests per object at 256 MiB (8 →
    10) and +38% at 512 MiB (13 → 18). At S3's PUT price that is about
    $0.00001 per 256 MiB.
  - **Memory:** buffered part memory per upload falls, with up to 10 parts
    in flight: at most 320 MiB instead of 500 MiB. This follows from the
    design and was not measured.
- **Default reads:** unchanged; same requests and bytes.
- **`blockcache`/`background` reads without a `block_size`:** 32 MiB blocks
  instead of 50 MiB, with fewer or equal bytes fetched.

## Code and test changes

- `python/fsfast/_s3.py`:
  - `S3FileSystem.default_block_size = 32 * 2**20`.
  - A `default_block_size` given to the constructor is now reported
    `instance` on `open()` even when it equals the class default. This is the
    F-a0-016 pattern; before, an explicit 50 MiB looked like the default.
  - The Rust side already reported such a value `user-pinned`.
- `tests/python/test_a0c_s3_block_size.py` (new):
  - The new default.
  - An explicit `default_block_size` of 50, 32 or 8 MiB wins and is
    `user-pinned` (Rust) and `instance` (per open).
  - An explicit `open(block_size=)` wins.
  - `cache_options` win unchanged.
  - A class-attribute assignment still applies.
  - Live RustFS: 72 MiB uploads send parts of 32 + 32 + 8 MiB by default and
    50 + 22 MiB with an explicit 50 MiB, either way.
- `tests/python/test_a0a_explicit_knobs.py`: the pre-A0a baselines are
  **kept as recorded**, and the single A0c change is applied to them in the
  test, explicitly and narrowly:
  - `test_effective_values_identical_to_before`: S3 values that came from
    the class default are now 32 MiB, every other probed value is unchanged.
  - `test_s3_class_default_travels_separately`: expects 32 MiB.
  - `test_wire_identical[s3]`:
    - A new variant, `explicit_previous`, gives exactly the old default's
      requests.
    - `read/blockcache` and `write` with the defaulted spellings differ from
      the old baseline on purpose.
    - Every other scenario (sequential and random reads, explicit sizes) is
      identical to the baseline.
    - The new default uploads 32 + 24 MiB parts for 56 MiB.
- `tests/python/wire_scenarios.py`: the S3 `class_default` is 32 MiB, plus
  a `previous_default` field and the `explicit_previous` variant.
- `tests/python/test_plan_s3_read_size.py`: the wire test also checks that
  the new 32 MiB default and an explicit 32 MiB leave ranged GETs at 8 MiB or
  less.
- `tests/compliance/upstream/triage.py`: s3fs's
  `test_change_defaults_only_subsequent` asserts the literal 50 MiB class
  default and becomes an expected failure (`xfail`). The override mechanism
  it exercises still works and is tested in
  `test_class_attribute_assignment_still_applies`.
- `docs/dev/python-parity.md`: deviation entry.

**Mutation check:**
- With the class default put back to 50 MiB: 8 tests fail.
- With the `instance` fix removed: the per-open provenance test fails.

### Follow-up from verification (2026-12-12)

- `CHANGELOG.md`, the `_s3.py` comment and `python-parity.md` now say
  which restore spelling is exact. The class attribute and
  `open(block_size=)` restore the `open()` sizes only. The constructor
  option also sets `put`/`put_file`/`pipe_file` parts to 50 MiB (16 MiB
  otherwise) and pins `part_size`; this predates A0c. Pinned by
  `test_put_and_pipe_parts_per_restore_option` (live RustFS: 60 MiB gives
  12+16+16+16 MiB parts by default and with the class attribute, 10+50 MiB
  with the constructor option, for both `put_file` and `pipe_file`).
- `test_class_attribute_change_only_affects_later_instances` restores the
  coverage of s3fs's `test_change_defaults_only_subsequent` beyond its
  first (literal 50 MiB) assert.
- `S3FileSystem(default_block_size=0)` is no longer forwarded to the
  backend, which reported it as a user pin of 16 MiB while Python treated
  it as unset (`test_zero_default_block_size_means_not_given`). Pre-existing.
- `GCSFileSystem(block_size=16 MiB)` (equal to the class default) is now
  reported `instance` per open, matching the backend's `user-pinned`
  (`tests/python/test_a0c_gcs_provenance.py`). Pre-existing, the F-a0-016
  pattern.
- `bench/results/a0c/blockcache_waste.py` now passes 50 MiB explicitly for
  its "50MiB" arm, so it reproduces its comparison after the default
  changed. The recorded data was taken while the class default was still
  50 MiB (fetched sizes are multiples of 50 MiB) and stays valid.
- Known, not changed: for a defaulted S3 filesystem
  `stats()["tuner"]["knobs"]["part_size"]` reports 16 MiB, the backend's
  put/pipe part size, while `open('wb')` uploads 32 MiB parts (50 MiB
  before A0c). The tuner's knob table has no entry for the Python
  per-open default; per-open values are in `f._knobs`. The A0c test now
  asserts the 16 MiB value with that explanation.
  Fixed afterwards (report only): the `open('wb')` part size is reported
  as its own knob, `knobs["open_part_size"]` (ADR-0004 note 22).

## GCS: no change (16 MiB)

- Reads: the GCS block size does not act on default reads either. Its
  `request_size` 16/32 MiB candidates were within noise in the baseline but
  only cut GET counts.
- Uploads are the only case for a change: 32 MiB chunks ran at 1.352 (lower
  1.297) on fake-gcs-server at rtt20-1g. But:
  1. fake-gcs takes the resumable chunks serially and stays at 26.8 MB/s,
     21% of the link. The gain measures the emulator's per-chunk cost, not
     GCS.
  2. The baseline has no 80 ms GCS run, and there was no confirmation run.
     The gate's "own netem run" is missing.
  3. A real-endpoint check is owner decision 11 (budget).

  GCS therefore keeps gcsfs's 16 MiB until a real-endpoint or second-server
  run supports a change.

## Limitations

- **Emulator, single machine.** RustFS (`rustfs/rustfs:latest`) runs on
  loopback with toxiproxy delays and TBF rate caps, on a 4-core machine.
  Real S3 differs in several ways: per-prefix scaling, a server-side part
  pipeline, and real TCP windows at real RTTs (toxiproxy hides window and BDP
  effects and handshake RTTs).
- **Load.** The 1-minute load was 0.0-3.9. The rtt20-1g W1w, W2 and W3c
  cells had contended rounds (CPU PSI ≥ 0.10 in 10/10, 6/6 and 8/8 rounds),
  caused by the sweep's own RustFS work. Whole-round load hits every arm of
  a block alike, and those rounds were not excluded.
- **rtt20-1g W1w is noisy:** A/A sd 0.077 per pair, and 134 rounds would be
  needed for ±3%. Its A/A control came out at 1.034 (lower 0.996), as in
  the baseline (1.044). The candidate's 1.055 is therefore about +2% over
  the control. Its pass (lower 1.007) rests on 5 blocks. The 512 MiB cell
  (link-bound, lower 0.985) and the 80 ms cells (lower 1.001-1.003) do not
  depend on that noise.
- **Caps.** rtt20-1g W1w (rounds), rtt20-1g W3c (time budget) and
  rtt80-100m W3c (rounds) were capped; each is reported with the bound it
  reached. All of them pass.
- **Scale.** Objects were 256 and 512 MiB, not PLAN's 1-50 GiB. Larger
  objects have more parts, and the 512 MiB cell covers more parts than
  streams.
- **Untested profiles.** The 16 MiB timeout shows that some part sizes
  interact badly with a 100 Mbit/s / 80 ms bottleneck. 32 MiB was clean at
  both object sizes, but other rates and RTTs (for example 10 Mbit/s) were
  not run.
- **Scope.** The Python `S3FileSystem` path only. Rust/CLI callers keep the
  backend's own `part_size` (16 MiB).
