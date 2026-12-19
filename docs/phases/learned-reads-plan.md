# Phase plan: learned reads

Status: **step 0 approved on 2026-12-19 and running; the later steps wait for its results.** One independent review
(16 findings; section 12 says what was done with each). Approval is asked for
step 0 only: it measures whether the rest is worth building. A change of scope
goes into this file first.

Builds on PR #37 (a file's details are remembered for a second) and PR #39
(reads that jump in a pattern are fetched ahead).

## 1. Goal

A program that reads a file the way the same file was read before gets
its data without waiting for a round trip per read. fsfast remembers **which
parts** were read, never the data, and requests the remaining parts early.

It is generic: no knowledge of Parquet or any other format.

Not the goal: caching data. The bytes always come from the server, from the
version of the file that is open.

## 2. What we know, and what we do not

Recorded calls of six programs on S3 with 20 ms delay and 1 Gbit/s, three runs
each, 2026-12-19. **The recording is older than the commit that lets threads
read one file at the same time (f6b58b9)** and than PR #37 and #39, so its
times are for orientation only; step 0 records again.

| Program | Reads per run | Same (file, offset, length) set in every run? | Where the time goes |
|---|---|---|---|
| pandas, 2 of 20 columns | 21 | yes; the order differs | 20 reads of 1 MB one after another, about 30 ms each |
| DuckDB query | 21 | yes | asks for the 20 pieces from several threads |
| pandas, all columns | 8 | yes | bandwidth: 207 MB |
| pyarrow dataset, filtered | 9 in 5 files | yes | footer, then one piece, in each file |
| dask read and write | 244 in 96 files | yes for the 48 input files; the output files have new names in every run | bandwidth, and repeated footer reads |
| xarray + zarr | 1028 whole objects | yes | no file handles; already concurrent |

The sets are equal because the benchmark runs the same query on the same file.
That shows the idea can work, not how often it would. Open questions:

1. **How often is the same version of a file read again in the same way?** Not
   known.
2. **Does one file predict the next?** A daily job usually reads new files. The
   benchmark's files all have the same size, so they cannot answer this.
3. **What is left to gain after PR #39?** Not measured yet.

Expected gain, where there is one, for pandas with 2 columns. Lower bound:
details 21 ms + footer 22 ms + two columns 60 ms + the other 18 MB at 1 Gbit/s
144 ms + pandas itself 12 ms = 0.26 s, with the link full from the first byte.
**Realistic: 0.28 to 0.35 s** (an estimate). For comparison: 0.75 s today, about
0.4 s estimated for PR #39, 0.30 s for pyarrow's own S3 client.

## 3. Scope

| In scope | Reason |
|---|---|
| Step 0: measurements and a study of similar files; no production code | Answers the three questions above |
| Step 1: memory inside the process, exact file version | The cheapest form |
| `cache_type` readahead (the default), one thread per open file | Programs that read from several threads are concurrent already |

| Needs its own section here and a new approval | Why |
|---|---|
| Similar files | **Dropped, 2026-12-19.** On twelve monthly files of public taxi data the best guess found 47 % of the bytes and fetched 77 % in vain; the gate is 80 % and 20 % (`bench/results/learned-reads/README.md`, comes with the pull request of step 0) |
| Memory on disk, for the next process | A store with safe files does not exist yet (the autotuner's is planned in `docs/PLAN.md` 4.9, not built, and needs additions to `localio`). Build it once, for both |

| Out of scope | Reason |
|---|---|
| Keeping data between opens | The block cache of `docs/PLAN.md` 4.6 |
| Opening files nobody asked for yet | A wrong guess costs whole files |
| `cat`, `cat_ranges`, whole objects (zarr), writes | Nothing to predict |

## 4. Design of step 1

### 4.1 What is recorded

Per open file, the exact (offset, length) pairs the program asked for, sorted
and without duplicates. They are **not** merged: whether a program reads two
neighbours in one order or the other must not change the memory, and PR #39's
requests serve one read each.

Nothing is stored for an open that

- read from start to end (its reads, joined, form one range),
- made more than 1,024 different reads, or
- had a read beside the reader (several threads).

Otherwise the recording is stored when the file is closed or dropped. One
recording per file version: the last one with at least three reads.

**Key:** the filesystem instance's endpoint, the path, the size and the
version.

| Backend | Version |
|---|---|
| S3, Azure | `ETag` |
| GCS | generation |
| HTTP | strong `ETag`; off without one |
| Local, SMB, SFTP, FTP | size and modification time; off if the server gives no time |

A weak version costs speed, never correctness: the bytes come from the open
file.

### 4.2 When it is used

1. Nothing is requested at open or at the first read. Many programs open a file
   only for its size, or only for the footer.
2. When **two** different reads of this open are in the recording, the rest is
   requested, in the recorded order of offsets.
3. The first read that is not in the recording ends it for this open: what is on
   its way is dropped, and the pattern search of PR #39 takes over.
4. At close, if more than a quarter of the requested bytes were not used, the
   recording is deleted.

The second read costs one more round trip than starting at the first, about
30 ms in the pandas case. In exchange a footer-only open never wastes anything.
For the filtered pyarrow dataset (two reads per file) there is nothing to gain.

### 4.3 Limits

The reader's concurrency, the memory budget and the readahead window, as today.
Additionally at most as many bytes on their way as the program has read from
this file so far, at least 1 MiB, so a wrong memory costs little and a right one
doubles quickly.

Only where a read takes 1 ms or more; the filesystem keeps that time across
files, because a new file has not measured anything yet.

All recordings together: at most 8 MiB, the least recently used go first
(16 bytes per read, so about 500,000 reads).

### 4.4 Where the code goes

| Place | What |
|---|---|
| `crates/fsfast-engine/src/sm/learned.rs` | Recording and matching: pure, no I/O |
| `crates/fsfast-engine/src/reader/jumps.rs` | One more source of forecasts for the same requests |
| `crates/fsfast-engine/src/learned.rs` | The store in memory |
| `crates/fsfast-py` | The key, the option `learned_reads`, `fsfast.forget_reads()`, counters in `stats()` |

A forked child starts with the parent's recordings and adds its own; files
inherited from the parent record nothing, as their readers are abandoned.

## 5. Tests (written before the code)

| Test | Catches |
|---|---|
| The recorded pandas reads, second run, in five shuffled orders: the **exact set** of ranges requested equals the set read; at most 6 round trips | Half the requests wasted and as many missing, which a count alone would pass |
| 20 threads read 20 pieces of one file that has a recording: each range requested once | Fetching beside the program's own threads |
| A footer-only open of a file with a recording sends one request | The waste the review found |
| A recording of neighbouring columns, read in both orders: no range twice | Merging |
| Two programs take turns with different columns: never more than a quarter wasted, recording replaced or deleted | A bad memory that stays |
| Another version (`ETag` changed, same size): not used | A key without the version |
| Every byte equals the file, with random recordings, orders, faults and budgets (proptest) | **Wrong data** |
| A read beyond the recording, the 1,025th read, a file read from start to end: nothing stored or used | Limits |
| No budget, and reads under 1 ms: the same requests as without the memory | Over-commitment; local files |
| Python, on the S3, GCS and Azure test servers: second pandas-like read asks for the same ranges, several at once | The key is wrong for a backend |

## 6. Ledger rows

| Key | Expected |
|---|---|
| `engine.reader.learned.20_ranges.requests` | 20 |
| `engine.reader.learned.20_threads.requests` | 20 |
| `engine.reader.learned.footer_only.requests` | 1 |
| `engine.reader.record.allocations` | measured in step 0; paid by **every** open file |

## 7. Alternatives

| Alternative | Why not |
|---|---|
| Only PR #39's pattern search | Needs four reads and a regular layout. It stays as the fallback, and may be enough: section 9 |
| Several recordings per file, shared parts first, with scores | The first draft. More machinery, more ways to waste requests, one round trip better |
| Keep the data in a local block cache | Solves another problem and is planned anyway; both fit together |
| Read the Parquet footer and compute the columns | Exact even for new files, but for one format |
| A statistical model | Worth a thought only if similar files predict each other roughly but not exactly |

## 8. What has to come out of step 1

**Gated** (deterministic, with the mock handle and paused time): the tests and
ledger rows above.

**Reported** (timings): `bench/stacks.py` on S3 with 20 ms delay gets three named
modes: off; on, after `forget_reads()`; on, warm. Ten alternating rounds,
decided by the median of the paired differences. The benchmark has had two
samples per program so far, and pyarrow's own client alone varied by 5 %
between them.

| Program | Goal, warm |
|---|---|
| pandas, 2 of 20 columns | within 10 % of pyarrow's own S3 client |
| the irregular program of step 0 | at least 25 % faster than with the memory off |
| every other program | median difference to off at most 3 % |
| bytes received, every program | at most 5 % more than off |

The tables say which of our runs is a first and which a second one.

## 9. Order of work

| Step | What | Goes on if |
|---|---|---|
| 0a | Record the six programs again on main with PR #37 and #39. Add an **irregular** program: columns of very different sizes, and row groups picked by a filter | |
| 0b | The modes in `bench/stacks.py` (as far as they exist), ten rounds | |
| 0c | Study of similar files: files of different sizes and contents, at least one public data set. How many bytes does one file's recording predict for the next? | Done: similar files are dropped (section 3) |
| 0d | Report to the owner | **Step 1** only if the regular or the irregular program is more than 10 % behind the strongest competitor. **Similar files** only if at least 80 % of the bytes are predicted with at most 20 % waste |
| 1 | Memory in the process | The goals of section 8 |

Every step is its own pull request. A download of public data in 0c is asked for
first, with its size.

## 10. Risks

| Risk | What is done |
|---|---|
| Nobody reads the same version twice | Question 1 of section 2; `stats()` counts how often a recording existed, so real use can answer it |
| Extra requests cost money | Two matching reads first, the byte limit, deletion at a quarter wasted |
| Recordings cost every open file something | Measured in 0a, a ledger row, off if it shows |
| The gain is only in one benchmark program | Step 0 can end the plan |

## 11. Decisions for the owner

1. **Approve step 0** (measuring and the study, no production code)?
2. Later, with the numbers of step 0: build step 1, and is it on by default?

## 12. Review findings

| # | Finding | Result |
|---|---|---|
| 1 | Reads from other threads bypass the reader; the memory would fetch their data twice | Off for such opens (4.1); test and ledger row. **PR #39 had the same flaw and was fixed** |
| 2 | The recording is older than concurrent reads | Said in section 2; recorded again in 0a |
| 3 | A footer-only open would fetch everything, every time | Starts at the second matching read (4.2); waste at close deletes; test |
| 4 | Merged neighbours break reuse and depend on the order | Exact reads are stored (4.1); test |
| 5 | A read from disk cannot hide behind the open | The disk left this plan |
| 6 | Storing at close can be lost for the next process | As 5 |
| 7 | The benchmark cannot show a first run | Named modes (section 8, 0b) |
| 8 | "Inside the noise" can always be met | Deterministic gates; paired medians |
| 9 | The stop rule tests only PR #39's best case | An irregular program (0a); both count |
| 10 | 0.24 s was a lower bound | Section 2 gives both; the goal is within 10 % |
| 11 | Same query, same file proves little; study new files first | Section 2; the study moved to step 0 |
| 12 | The 1 ms rule does not cover a new file | Kept per filesystem (4.3). In PR #39 it does no harm, as it needs four timed reads first |
| 13 | The limits did not fit each other | One limit of 8 MiB, 1,024 reads (4.1, 4.3) |
| 14 | Not every backend has a version | Table in 4.1 |
| 15 | The store on disk does not exist yet | Section 3: built once, with the autotuner's |
| 16 | Tests that a wrong implementation passes | Exact sets of ranges; the missing cases; a tighter limit for waste |

The review's simpler design (one recording, start at the second read, no disk)
was taken over.
