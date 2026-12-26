# Phase plan: the caches `simplecache`, `filecache`, `blockcache`/`cached`

Status: **reviewed; approved by the owner on 2026-12-25** with the recommended
answers of the decisions section. Work starts after the FTP backend.

The reference is **fsspec 2026.9.0**, the newest release on PyPI on
2026-12-25. `cached.py:N`, `cache_metadata.py:N`, `cache_mapper.py:N` are in
`fsspec/implementations/`; `caching.py:N`, `spec.py:N`, `core.py:N` are in
`fsspec/`. "Observed" means a script reproduced it on that release with
Python 3.13.18. fsspec's unreleased `master` (as fetched on 2026-12-25) was
read, not run. No server was started.

## 1. Goal, users, and the reason to do it

Classes for `simplecache`, `filecache` and `blockcache`/`cached`, written in
Python as **subclasses of fsspec's**, that work over every fsfast backend and
over foreign filesystems, keep what users rely on, and do not serve bytes
that are not the file's.

Users: Dask and multiprocessing workers sharing one cache directory on a
node; jobs reading the same objects repeatedly; readers of many small files;
libraries that need a local path; jobs that keep working offline on data
already fetched.

**Is fsspec's Python the bottleneck? No.** A warm hit costs tens of
microseconds and a large hit reads at plain-`read()` speed. What is slow is
one JSON index per directory, rewritten whole, and sequential metadata
requests. Both can be fixed in Python (2.5). So this plan builds no native
store. It changes `docs/PLAN.md` 4.6, which says the caches are implemented
natively and block files are keyed by (URL, version).

The case for the phase, in order:

1. **Wrong or lost data** that is still there in unreleased `master`
   (section 3): stale blocks after a remote change, failed uploads served as
   data, `rm` not invalidating, two filesystems sharing a directory, entries
   lost between processes.
2. **Scaling**: cost per file grows with the number of cached files.
3. **Fixes users get now**: several upstream fixes are not released.

Speeding up warm hits is not a goal.

## 2. What was measured

Machine: 4 cores (Xeon 2.1 GHz), 15 GB, Linux 6.18, ext4 mounted
`nobarrier` (fsync is probably cheaper than on a normal mount). **Other work
was running: load average 3 to 7.** Timings are medians of 3 to 5 loops; the
same row differs between runs by up to a factor of 3, so no figure here is
precise and none is gated. Targets: an in-process foreign filesystem (client
cost only) and `file://` for 256 MiB (page cache warm).

### 2.1 Warm hit, 4 KiB

| what | µs per operation |
|---|---|
| plain `open().read()` | 3.6 |
| Python: hash the name, open, read | 4.2 |
| Python: plus reading a per-file JSON record and a size check | 12.9 |
| `simplecache` / `blockcache` (complete) / `filecache` | 38 / 41 / 63 |

A hit makes no call to the target (observed, `check_files=False`). With 1, 4
and 8 threads `simplecache` gave 30.9, 4.1 and 9.1 thousand reads/s and
`filecache` 21.1, 10.7 and 13.4: too noisy on this load to gate on.

### 2.2 Large file, 256 MiB

Plain `read()` 0.092 s; `simplecache`/`filecache` hit 0.091 to 0.094 s; miss
(copy and read) 0.180 s; `blockcache` hit 8 GB/s. fsync of 256 MiB: 86 ms.
Hits on large files need no work.

### 2.3 Many small files (1 KiB) and the index

| files | `simplecache` | `filecache` | `blockcache` |
|---|---|---|---|
| 100 | 0.08 ms/file | 3.2 | 5.3 |
| 1,000 | 0.08 | 3.7 | 9.4 |
| 5,000 | 0.07 | 19.5 | 44 |

`save_cache` reads, merges and rewrites the whole index
(`cache_metadata.py:179-213`): after every `filecache` miss (`cached.py:724`)
and at every open and close of an incomplete `blockcache` file (`411`,
`428-433`). Opening a partly cached file with 100,000 entries (30 MB of
index) takes 4.4 s; with 10,000, 0.3 s. `filecache` also reloads it on the
first hit after `cache_check=10` s (`229-238`): 0.4 s at 100,000 entries.
`cat(list)` over 5,000 files takes 0.21 s because it saves once (`689-691`).

### 2.4 First open with 10 ms per request

`simplecache` 20 ms (`info`, `get_file`); `filecache` 31 ms (`info`, `info`,
`get_file`); `blockcache` 32 ms. All sequential. `cat` of 100 new paths
through `filecache` sends 100 `info` calls one after another; `blockcache`
`cat_ranges` over 100 files sends 200 `info` and 100 range calls in turn.

### 2.5 A Python subclass with one record per entry (throwaway)

`self._metadata` (`cached.py:179`) replaced by about 30 lines writing one
JSON file per entry with a temporary file and rename. No locks.

| | stock | one record per entry |
|---|---|---|
| `filecache` cold, 100 / 1,000 / 5,000 files, ms/file | 2.1 / 3.4 / 19.5 (2.3) | 0.13 / 0.13 / 0.13 |
| `blockcache` cold, the same | 1.6 / 8.4 / 44 (2.3) | 0.25 / 0.26 / 0.26 |
| `blockcache` partial open, 100,000 records | 4,400 ms | 0.25 ms |
| warm `filecache` hit | 46–50 µs | 43–46 µs |
| 100 files, 10 ms per request, ms/file (without / with fsync) | 32.0 | 30.8 / 31.9 |

This removes the whole scaling problem. A native store has nothing left to
win on these rows.

Not measured: real networks, cloud targets, macOS, Windows, our classes.

## 3. Defects, and what upstream already fixes

| # | behaviour in 2026.9.0 (all observed) | where | unreleased `master` (read) |
|---|---|---|---|
| B1 | `blockcache` marks blocks present before fetching; a failed fetch leaves zeros, served ever after | `caching.py:208`, `215-224` | fixed |
| B2 | A changed or expired partial `blockcache` entry: the new block set is **united with the old**, old blocks served as current; a grown file raises `ValueError` | `cache_metadata.py:186-201` | open |
| B3 | `simplecache` downloads into the final name; after a kill or failure the short file is a hit forever | `cached.py:849-855`, `991` | fixed (temp, rename) |
| B4 | `filecache` records the entry before downloading; the instance then serves the short file | `cached.py:643-653`, `702-724` | fixed |
| B5 | A `simplecache` write goes into the cache name; after a failed upload the data is served although the target never had it | `cached.py:1027-1073` | open |
| B6 | `rm`/`mv` through the wrapper leave the entry, which is served | `cached.py:510-526` | open |
| B7 | The name hashes the path only: two filesystems sharing a directory serve each other's data | `cache_mapper.py:61-65` | open |
| B8 | `same_names=True`: `/one/data` and `/two/data` are one file | `cache_mapper.py:28-52` | open (by design) |
| B9 | The index is read-modify-write without a lock: 4 processes, 800 files, kept 786 to 800 | `cache_metadata.py:179-213` | open |
| B10 | A refresh truncates the file earlier readers hold open (got 4,086 of 199,990 bytes) | `cached.py:723` | fixed for whole files |
| B11 | `_cat_file`: `filecache` never records the entry, raises `TypeError` on an existing one, fails on negative bounds; `blockcache` caches nothing | `cached.py:767-781` | partly: negative bounds and `blockcache` open |
| B12 | `cat_file(p, start=-3)` raises `AttributeError` on whole-file caches | `spec.py:863` | fixed |
| B13 | An empty or damaged index makes every operation raise `JSONDecodeError` | `cache_metadata.py:49-52` | open |
| B14 | `clear_cache` removes the whole directory, including files fsspec never wrote | `cached.py:252` | open |

Upstream has no release date for the fixes. The open rows (B2, B5 to B9, B11
in part, B13, B14) are the headline.

## 4. Scope

In: the three caches and the alias `cached`; fsfast and foreign targets;
sync, async, `open_many`, `cat`, `cat_ranges`, writes, transactions; chained
URLs; pickling; size limit and eviction (new).

| out | reason |
|---|---|
| A native store (`fsfast-cache`) | 2.5: nothing measured needs it. A later proposal is a new plan and must beat the recorded figures of this subclass |
| The shared in-memory block cache (`docs/PLAN.md` 4.6) | a different effect; its own measurement |
| A listing cache of its own | `ls`/`info` go to the target's `dircache` |
| `zip`, `tar`, `reference` | separate plans |
| A cache directory on NFS or SMB | lock and rename semantics; unsupported, documented |
| Sharing between hosts, encryption at rest | not asked for |
| `compression=` with `blockcache` | left to fsspec's code unchanged |

## 5. Surface

**Protocols** `simplecache`, `filecache`, `blockcache`, `cached`
(`cached.py:64`, `576`, `836`), in `fsfast.install()` only after the exit
criteria. Subclassing keeps `isinstance`, chaining
(`url_to_fs("simplecache::s3://b/k", ...)`, `core.py:375-436`), instance
caching ignoring `fo` (`cached.py:65`), pickling, and delegation of other
attributes to the target.

**Options** (`cached.py:67-80`):

| option | default | here |
|---|---|---|
| `target_protocol`/`fs`, `target_options` | one of the first two required | same errors (`131-138`) |
| `cache_storage` | `"TMP"`, removed with the instance (`139-142`); path or list, last writable | same |
| `cache_storage_mode` | `None` | new directories 0700; file mode = directory mode & 0666 |
| `expiry_time` | 604800; falsy = never | same; **an expired entry is fetched again**, as fsspec does |
| `check_files` | `False` | same |
| `cache_check` | 10 | accepted, no effect |
| `same_names`, `cache_mapper` | hash mapper | user-chosen names as before; both given is `ValueError` |
| `compression` | `None` | whole-file: decompress on download as today |
| `max_size` (new) | no limit | 7.6 |
| `cache_namespace` (new) | `""` | names whose cache this is (7.3) |
| `durable` (new) | `True` | flush data to disk before an entry is recorded |
| `trust_existing` (new) | `False` | serve files of an fsspec directory on the user's word |

**Kept:** `fs`, `storage`, `local_file`, `cache_size`, `clear_cache`,
`clear_expired_cache` (`simplecache` requires the argument), `pop_from_cache`,
`hash_name`, `load_cache`/`save_cache`, `open_many`, `commit_many`, and that
`simplecache.ls`/`info` show the files of an open transaction.

**What users rely on:**

- A whole-file read returns a builtin file object; `f.name` is a local path
  (`open_local`, `core.py:549`), `f.original` the remote path.
- A `blockcache` open returns **the target's own file object** with its cache
  swapped (`cached.py:364-408`): `size`, `details`, `info()`, `readline` and
  the class's methods. The target's files must be `AbstractBufferedFile`.
- With `check_files=False`, a hit on an entry we made needs no network.
- With `same_names=True` the data file is `<storage>/<basename>`.
- `cat(path)` returns bytes, a list or glob a dict.
- Writes: `open("wb")` gives a local file, uploaded on close or commit;
  `f.name` can be written by another library.

**Deliberate differences:** B1 to B7 and B9 to B14 fixed. B8 stays: names the
user chose can collide (the loser is refetched, never served the other's
bytes, but a path already handed out by `open_local` changes). Files left by
fsspec are not used unless `trust_existing`. Our mutations drop entries. A
different block size uses the entry's own instead of
`BlocksizeMismatchError`. `clear_cache` removes only our files.

**Errors:** the target's, unchanged in type and arguments; a note is added
where useful (Python 3.11+, a log line on 3.10).

**Async:** `_cat_file`, `_cat_ranges`, `_info`, `_ls` with the sync
semantics, and **every mutating coroutine** (7.5). Disk work and synchronous
targets run on a thread.

## 6. Tests, written before the design

Each names the wrong implementation it catches. Tags: `# spec: none`, with
the fsspec line or "observed".

| # | test | catches |
|---|---|---|
| T1 | Differential: generated open/seek/cat/cat_ranges/write/commit/rm/mv/expire on each cache; results equal the uncached target's | surface divergence; stale after own writes |
| T2 | `SIGKILL` at each hook (temp written, data renamed, record written, block stored, block file flushed); a new process reads correct bytes | data in the final name; record before data |
| T3 | Fetch raises halfway; next read is correct and fetches again | B1, B4 |
| T4 | Target whose `get_file` preallocates the full size and is killed midway | trusting a size check |
| T5 | Remote change (same size different content, shorter, longer) with `check_files` or expiry, on a partial entry | B2 |
| T6 | Partial entry, remote changed, `check_files=False`, a missing block is read: the result is all old or an error, never mixed. Pinned, non-pinning and coarse-mtime targets | filling an old entry with new bytes |
| T7 | A reader holds a file; entry replaced, evicted, cleared; it reads its version to the end | in-place truncation |
| T8 | 8 processes, `spawn` and `fork`, same 500 files and blocks, lock timeout high: all correct, one fetch per file | no lock; lost records |
| T9 | A filler hangs: a waiter returns correct data after `lock_timeout` (set to 1 s) and publishes nothing; `fork` during a fill: the child is not blocked longer than the timeout | waiting forever; inherited state |
| T10 | Two targets of one protocol differing by endpoint, by environment variable, by access key id, and two `dirfs` roots; a token-only target without `cache_namespace` | B7; sharing what cannot be identified |
| T11 | Damaged, truncated, oversized and random records; names that are absolute, `..`, or multi-component, in records and from mappers; links at our names: nothing outside the store is read, written or removed | a lax parser; traversal |
| T12 | `same_names` collisions, paths differing only in case, both in one `cat_ranges` call | serving the other file |
| T13 | Upload fails: nothing is served from the cache; the data is where the note says, also with `TMP` storage after the instance is gone | B5 |
| T14 | Every mutating method, sync **and** awaited, and through `get_mapper`: `rm` (also recursive, glob, list), `mv`, `cp`, `copy`, `pipe`, `put`, `touch`, writes. A check lists the public methods of the base classes and fails on one not classified | B6; a missed delegate |
| T15 | Drop during a fill: the fill does not publish | a fill resurrecting a deleted file |
| T16 | Request counts per operation (section 8) | extra or sequential requests |
| T17 | Miss and partial open with 1 and 10,000 entries read and write the same number of files | any shared index |
| T18 | `max_size`, 4 processes, block fills included: within the bound; recent entries stay; foreign files survive | counting only publishes |
| T19 | A directory made by fsspec 2026.9.0, including a zero-filled full-size file and a same-size stale one: without `trust_existing` nothing of it is served | adoption by size |
| T20 | `await` reads with negative and `None` bounds, both cache kinds | B11 |
| T21 | `append`, `r+`, `w+`, `open_many` for writing: the published entry is never modified in place | writing into the entry |
| T22 | Read-only layer built by us, copied (new inodes), owned by another user (needs two uids; skipped otherwise), and group-shared directories | refusing the main use of layers |
| T23 | Disk full during fill, record, flush | publishing a part; failing later reads |
| T24 | Target with a constant `ukey`: expiry fetches again; `check_files` after our `invalidate_cache` sends a real request on a target with a listing cache | immortal entries; validating from a cache |
| T25 | Chained URLs, pickling to a `spawn` child, `open_local`, transaction rollback and failed commit, block file methods | surface breakage |

## 7. Design

### 7.1 Shape

`python/fsfast/_cached.py`: three subclasses, and `_cache_store.py`: records,
names, locks, publish, drop. Standard library only (`json`, `hashlib`,
`fcntl`/`msvcrt`). **No Rust change and no new dependency.**

- The whole-file read, fill and write paths are **our own code**, so they do
  not depend on which fsspec version's download code is installed.
  Downloads use the target's `get_file`/`get`, which fsfast backends run
  concurrently.
- `blockcache` opens the target's file as fsspec does and installs a subclass
  of `MMapCache` with B1's fix (upstream's `_fetch`, BSD-3, attributed).
  Missing blocks are fetched **through that open handle**, which fsfast and
  s3fs pin to the version seen at open, not through `fs.cat_ranges`.
- fsspec's class resolves only a fixed list of names on itself
  (`cached.py:442-529`); a subclass's `rm_file` is silently the target's
  (observed). The subclass overrides `__getattribute__` with the longer list,
  and T14 guards it.
- The subclass depends on private names (`_mapper`, `_check_file`,
  `LocalTempFile`, the delegation rule). The supported fsspec range is stated
  and CI also runs against `master`.

Alternatives: a native store in Rust (no measured gain, a second file object,
loses `isinstance` and upstream fixes); only patching upstream (no release,
and a per-entry format is a large change to ask for); replacing only
`_metadata` (fixes scaling, not B2, B5, B6, B7). **Recommended: the
subclass, plus patches upstream** for B2, B5, B6, B11, B13, B14.

### 7.2 Layout and records

```
<storage>/<data name>                       whole files, complete only
<storage>/.fsfast/entries/<data name>       one JSON record
<storage>/.fsfast/blocks/<data name>.<gen>  sparse block file
<storage>/.fsfast/locks/  tmp/  failed/  epoch  usage
```

Data name: SHA-256 of (target identity, path) by default, so two targets
never share a file; the mapper's name for `same_names` or `cache_mapper`. A
record holds: format number, identity, path (the mode limits who reads it, as
fsspec's index does with `original`), size, token, creation time, kind, block
size, generation, present blocks, and the data file's inode, size and
modification time. Records are parsed strictly (size cap, types, ranges);
anything else is a miss. **Names are never paths outside the store:** each is
one plain component, checked before use, and no link is followed.

**Files left by fsspec are not adopted.** No rule over its files is sound:
size passes a full-size file of zeros (`fsfast-s3` and `-gcs` `get_file`
preallocate the destination, `read.rs:830` and `894`) and a same-size stale
one, and a matching `uid` says nothing about whether the bytes arrived. So
they are refetched. With `trust_existing=True` the user asserts they are
good: complete entries of fsspec's index, or a file at its name, are served
with no token (so `check_files` and expiry refetch). That is what an offline
job with an fsspec directory must set, and the offline error names it.
We never write fsspec's index. This holds for a directory that had files
before the store was made in it. There, what is dropped or published leaves an
empty file (`.fsfast/dropped`, `used`), so that an old fsspec file is not
served after a change; a directory of our own needs and keeps none, and adopts
nothing (decided while building step 2).

**Read-only layers** are ours (verified by record and size; inode and time
change when an image is copied) or, under `trust_existing`, fsspec's. They
are never written, and any owner is accepted: the user listed them.

### 7.3 Target identity

SHA-256 of protocol, `cache_namespace`, the non-secret storage options, and
for known protocols the environment variables that select an account or
endpoint (`AWS_PROFILE`, `AWS_ENDPOINT_URL*`, `AWS_ACCESS_KEY_ID`,
`AZURE_STORAGE_ACCOUNT_NAME`, `GOOGLE_APPLICATION_CREDENTIALS`). **Secrets
are never written, not even hashed** (a hash of a password can be guessed).
Principals (access key id, account, user name) are included.

**Fail closed:** if the only credential is opaque (token, SAS, headers,
cookies, a credential or session object), or an option has no stable form,
and no `cache_namespace` is given, the identity is private to the instance:
nothing is shared or reused, and a warning names `cache_namespace`. Nested
filesystems (`dirfs`) are identified recursively.

Limits, documented: settings read from profile files, and two principals
under one ambient role, are not seen. A cache directory is a trust domain:
a hit does not ask the target whether this caller may read.

### 7.4 Consistency rules

- R1. A published whole file is never modified. Replacement is temp, rename.
- R2. Fill: temp file; check the length where the size is known; flush if
  `durable`; rename the data; rename the record.
- R3. A hit: read the record, open the file, `fstat` the open file against
  the record. A mismatch or a vanished file is a miss.
- R4. Blocks are recorded only after they are stored, and flushed first if
  `durable`. With `durable=False` a power loss can leave zeros, in blocks and
  whole files; this is documented.
- R5. One generation of a block file holds one version. Block sets are united
  only within a generation.
- R6. Before fetching missing blocks of an existing entry, drop the target's
  listing cache and compare the token; after, compare again if the handle is
  not pinned. A change drops the entry; a handle that already served old
  blocks raises.
  On a target that is not pinned, a file whose modification time is in full
  seconds and less than 2 s old is not recorded: it can change again under the
  same time (added while building). Limits: a server clock that is behind ours,
  and a same-size change under a token that never changes. HTTP without an
  `ETag` uses `Last-Modified`.
- R7. One lock file per entry. Waiting is bounded (`lock_timeout`, 60 s); a
  waiter that gives up downloads privately and publishes nothing. A batch
  takes the free entries in name order without waiting, fetches and releases
  them, then waits for the others one at a time, so it cannot deadlock.
- R8. Drop: under the exclusive `epoch` lock, raise the counter and remove
  records and data; with `durable`, flush the directory of the records, or a
  power loss could bring the old entry back (added while building). A fill reads the counter at its start and publishes under
  the shared lock only if unchanged.
- R9. No version label is guessed. What we wrote ourselves is recorded
  without a token.
- R10. Changes by others are seen through `check_files` or expiry only.

### 7.5 Invalidation, freshness, writes

Every mutating method, sync and async, drops before **and** after calling the
target. One file: its record is found by name. Directories: all records are
scanned and matched on the stored path (cost grows with entries; only `rm`,
`mv`, `copy` of trees pay it). A glob or list drops everything under its
literal prefix, which may drop more than needed.

| setting | a hit costs |
|---|---|
| default | no request |
| `check_files=True` | `invalidate_cache(path)` then one metadata request |
| expired | a full fetch |
| `simplecache` | never validates (`cached.py:840-844`) |

The token is `fs.ukey(path)`, as fsspec's (`spec.py:1453-1455`), or the named
`info` key where we know one that follows content (`ETag`, `generation`). For
targets whose `ukey` never changes (fsspec's HTTP, `http.py:427-429`),
`check_files` detects nothing, as today; expiry still refetches.

Writes go to a private temp file. `a` and `r+` first copy the target's current
content into it, never the entry's, which may be stale (`w+` truncates, so it
copies nothing). After a successful upload `simplecache` publishes the temp
file with no token; `filecache` only drops the entry (fsspec's refetches too).
After a failure the file is moved to `failed/` (with `TMP` storage, to a new
temporary directory that is not removed) and the error's note names it.
`blockcache` writes go to the target and drop the entry. A transaction
commits with one `put` (one for each set of keywords); a failure drops the
entries and keeps every file, since which ones were uploaded is not known.
Limit: older fsspec releases (2024.12.0; not 2026.9.0) do not stop the other
uploads of a batch when one fails. One that ends after our last drop
can leave a stale `simplecache` entry if a reader filled it in between.

`cat`, `cat_ranges`, `open_many`: look all paths up, fetch metadata for the
misses **concurrently** (`info_many` on fsfast, gathered `_info` on async
targets), download in one `get`, read locally. Block granularity stays.

### 7.6 Size limit, eviction, permissions

`usage` is updated at each publish **and at each block record write**. Over
`max_size`, one process removes least recently used entries to 90 % and
recomputes `usage`. "Used" is the record file's modification time, set at
most once a minute; "created" is a field inside it. Entries used in the last
minute stay, so the bound is `max_size` plus recent and in-progress entries.
A path from `open_local` can be removed later when `max_size` is set.

The writable directory must be owned by the user, or group-shared with a
`cache_storage_mode` that says so; world-writable without the sticky bit is
refused. Fork: descriptors close-on-exec, in-process state reset in the
child. Windows: `msvcrt` locks are exclusive only; a rename over an open file
can fail, then the private copy is served (sparse files: to verify).
`compression=` output counts against `max_size`.

Decided while building step 5: entries stay for 120 s after use, since "used"
is written at most once a minute. Temporary files go after a day, a writer's
only once its process is gone; block files without a record go under their
entry's lock; lock files, marks and `failed/` stay. Limits:

- A change made by an instance without layers, in a directory never used with
  them, leaves no mark: a layer added later serves its own copy.
- Marks are kept for good, so `rm` of a glob without a directory hides every
  layer from then on.
- Layers come before the writable directory, as in fsspec. Without
  `check_files`, a layer's copy is served even if the other is newer.
- After `clear_cache`, `trust_existing` still serves fsspec's own files.
- With `same_names` or a mapper, a data file whose record was lost to a kill
  is not known to be ours and stays.

## 8. Ledger rows

Requests are counted **on the wire**: on a target where each call is one
request, and against an in-process HTTP server for one fsfast HTTP-based
backend, so that requests hidden inside `get_file` count. Python tests cannot
call `ledger::gate`; step 1 adds a helper that reads the same TSV.

| key | value |
|---|---|
| `cache.whole.hit.requests` | 0 |
| `cache.whole.miss.requests` | 2 (metadata, data); fsspec `filecache`: 3 |
| `cache.whole.check_files_hit.requests` | 1 |
| `cache.block.hit.requests` | 0 |
| `cache.block.miss.requests` | 2 |
| `cache.block.miss_unpinned.requests` | 3 (the re-check of R6) |
| `cache.whole.cat_100.metadata_round_trips` | 1 (today 100) |
| `cache.block.random_4k.bytes_fetched` | one block |
| `cache.whole.miss.records_read_with_10000_entries` | 1 |
| `cache.whole.miss.files_written_with_10000_entries` | 2 (3 with `max_size`) |
| `cache.whole.miss.fsyncs` | 1 (0 with `durable=False`) |
| `cache.block.close_after_fill.fsyncs` | 1 |

## 9. Benchmarks

Each against fsspec 2026.9.0, fsspec `master`, plain `open()` where it
applies, and `diskcache` (to verify), on the same machine and input: warm hit
(1 and 8 threads, 8 processes); 256 MiB hit and miss; 5,000 small files cold,
loop and batch; partial open with 100,000 entries; Parquet reads through
`blockcache` with 32 MiB blocks over S3 and a `bench/netem` profile. Before
any claim of being fastest, also check OpenDAL's cache layers, mountpoint-s3,
rclone, JuiceFS and DuckDB's file cache (to verify which compare). Cloud
claims need the real service.

## 10. Steps

Each at most a week, passing `scripts/gate.sh` and the Python tests.

| step | content | exit |
|---|---|---|
| 0 | Harness and baseline script | T1, T3, T5, T10, T14, T20 fail on fsspec 2026.9.0 for the named reason |
| 1 | `_cache_store.py`: records, names, identity, locks, publish, drop; ledger helper | T8, T9, T11, T15, T23 |
| 2 | Whole-file caches: reads, fills, `cat`/`cat_ranges`, invalidation sync and async | T2 to T4, T12, T14, T16, T17, T19, T20, T24 (whole-file); **go/no-go** |
| 3 | Writes, transactions, append modes, `open_many` | T1, T13, T21, T25 |
| 4 | `blockcache` | T2, T5, T6, T7 (blocks), block ledger rows |
| 5 | `max_size`, eviction, `clear_*`, read-only layers | T7, T18, T22 |
| 6 | macOS and Windows, benchmarks, `install()`, docs, PLAN.md 4.6, upstream patches | phase exit |

**Go/no-go, the only one, end of step 2.** On a quiet machine, medians of at
least 5 runs, subclass against fsspec 2026.9.0 in the same run (and `master`
if released by then):

1. `filecache` cold cost per file at 5,000 files is at most 1.5 times that at
   100, and at most a fifth of fsspec's at 5,000. (A shared index fails.)
2. Warm 4 KiB open+read is at most 1.5 times fsspec's, at 1 and 8 threads.
   (Estimated 1.25 from 2.1. A lock or scan per hit fails.)
3. `cat` of 100 new paths on an async target with 10 ms per request takes at
   most 0.3 of fsspec's time. (Sequential metadata fails.)

If any fails, stop and return to the owner. There is no native step in this
plan.

Result, 2026-12-26: all three pass for `simplecache` and `filecache`.
`blockcache`, built after it, misses figure 2 for an entry that is complete:
54 us against fsspec's 24 at 1 thread, 468 against 287 at 8. fsspec looks the
entry up in its index in memory; we read a record per open, so that other
processes' changes are seen. A partial entry reads at fsspec's speed and opens
in 0.16 ms instead of 1.6 s with 100,000 entries. The owner accepted the miss
on 2026-12-26 (final figures: 56 us against 29, `docs/BENCHMARKS.md`).

**Phase exit:**

1. Section 6 passes on Linux and macOS; on Windows except tests gated with a
   stated reason.
2. The three go/no-go figures still hold.
3. 1,000 new 1 KiB files, 10 ms per request, **default options**: at most
   1.1 times fsspec's time (fsync cost included). The zero-latency figure is
   reported.
4. Partial `blockcache` open with 100,000 entries and 32 MiB blocks: under
   2 ms.
5. 256 MiB miss with `durable=False`: at most 1.1 times fsspec's; the
   `durable` cost is reported.
6. Ledger rows match.

## 11. Risks

| risk | answer |
|---|---|
| Upstream changes private names | own whole-file paths; CI on `master`; a stated version range |
| Upstream releases its fixes and its own per-entry index | then retire what it covers; rows of section 3 are the checklist |
| Users have fsspec cache directories | one refetch; `trust_existing` for offline; release notes |
| Token-only users lose sharing | a warning that names `cache_namespace` |
| `fsync` expensive on slow disks | criterion 3 measured on a normal mount; `durable=False` |
| Step 2 too large | split at sync/async before starting |

## 12. Decisions for the owner

| # | decision | recommended answer |
|---|---|---|
| D1 | Python subclass instead of a native store (changes PLAN.md 4.6) | Yes |
| D2 | Own records and identity-based names; files left by fsspec refetched | Yes |
| D3 | Fix every defect of section 3 except B8 (user-chosen names), no compatibility switch | Yes |
| D4 | Our own mutations drop entries | Yes |
| D5 | New directories 0700, file mode from the directory mode | Yes |
| D6 | `max_size` default | No limit |
| D7 | `durable` default | On; revisit if exit criterion 3 fails |
| D8 | `trust_existing` default | Off |
| D9 | Unidentifiable targets get a private cache | Yes |
| D10 | `clear_cache` removes only our files | Yes |
| D11 | Cache directories on network file systems | Unsupported |
| D12 | Send patches for B2, B5, B6, B11, B13, B14 to fsspec | Yes, by the owner or with leave |
| D13 | In `install()` and `FSFAST_OVERRIDE=all` | After the phase exit |

## 13. To verify

- That upstream's changes behave as read; none was run.
- How many users share directories between targets or read fsspec's index.
- The oldest fsspec the subclass supports.
- Which targets' handles are really pinned (s3fs, gcsfs, adlfs, ours).
- `fcntl`/`msvcrt` across `fork` and on Windows; sparse files; NFS.
- Defects on macOS and Windows; only Linux was run.
- Competitor facts in section 10.
- Whether flushing a mapped block file is durable on every system.

## 14. Review findings

One review by a fresh agent. Cited places were opened before answering.

| # | finding | answer |
|---|---|---|
| 1 | Unreleased `master` fixes much of the case | **Accepted, one part rejected.** Section 3 has the column. B1, B3, B4, B10, B12 fixed. B11 only partly: the `_cat_file` slicing is unchanged, so negative bounds still fail, and `blockcache` has no async path |
| 2 | A Python subclass with per-entry records is enough | **Accepted.** Measured again, also `blockcache` (2.5). The design is the subclass. One addition: a plain subclass method is ignored (`cached.py:442-529`) |
| 3 | Recursive invalidation impossible with path hashes | Accepted: records hold the path (7.2, 7.5) |
| 4 | Async writes keep B6 | Accepted: every mutating coroutine, T14 |
| 5 | Adoption certifies bad data; preallocating `get_file` | Accepted; preallocation confirmed at `read.rs:830`, `894`. No adoption at all; `trust_existing` is the user's assertion. A `uid` match was rejected as a rule too: it says nothing about the bytes |
| 6 | Renewal makes entries immortal | Accepted: renewal dropped, expiry refetches, T24 |
| 7 | Validation answered from a listing cache | Accepted: `invalidate_cache` first, T24 |
| 8 | Identity does not separate targets; B8 not fixed | Accepted: fail closed, environment variables, identity in the default name; B8 stated as staying (7.3, 5). Hashing secrets was not taken: a stored hash can be guessed |
| 9 | Version label after our write can be wrong | Accepted: no token, no extra request (R9) |
| 10 | Append and update modes missing | Accepted (7.5, T21) |
| 11 | Block file object missing from the surface | Accepted (5, T25) |
| 12 | Ownership rules break layers and groups | Accepted (7.2, 7.6, T22) |
| 13 | Offline use contradicts adoption | Accepted: the need for `trust_existing` is stated; offline is promised for our own entries |
| 14 | No checksum or directory sync; `usage` misses blocks; eviction races; one time field; `TMP` | Accepted: R3, R4, 7.6, 7.5. No directory sync: a lost rename is only a miss. No checksum: `durable` flushes data before the record, and `False` is documented as able to leave zeros |
| 15 | `durable=True` cost unseen by criteria | Accepted: exit criterion 3 uses default options |
| 16 | Block CRC cost | No longer applies: there is no block CRC (R4). Criterion 4 uses 32 MiB blocks |
| 17 | Go/no-go cannot fail; composition untested; noisy threads | Accepted: three figures that named wrong designs fail; quiet machine required |
| 18 | T8 against the timeout; locks under-specified | Accepted: T8 and T9 split; one lock per entry, timeout, batch order (R7) |
| 19 | Tests that pass on wrong code | Accepted: T4, T5, T6, T10, T19, T2 |
| 20 | Ledger counts calls, not requests | Accepted (section 8) |
| 21 | Bindings missing; PLAN.md divergence; step too large | Bindings no longer apply (no Rust). Divergence named (1, D1). Steps split into 0 to 6 |
| 22 | Two citations past the end of a file | Accepted: `cache_mapper.py:61-65`, `28-52` |
