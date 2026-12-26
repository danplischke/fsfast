# Caching: `simplecache`, `filecache`, `blockcache`

fsfast has its own versions of fsspec's three disk caches. They are Python
subclasses of fsspec's classes and work over fsfast's filesystems and over
others. The design and the reasons are in
[phases/cache-plan.md](phases/cache-plan.md).

| fsspec name | fsfast class | what a read does |
|---|---|---|
| `simplecache` | `fsfast.SimpleCacheFileSystem` | downloads the whole file once and reads the local copy; never asks the target again |
| `filecache` | `fsfast.WholeFileCacheFileSystem` | the same, and entries expire or can be checked against the target |
| `blockcache`, `cached` | `fsfast.CachingFileSystem` | downloads the blocks that are read, into a sparse local file |

`fsfast.install()` and `FSFAST_OVERRIDE=all` register them (by name:
`FSFAST_OVERRIDE=simplecache`), so `fsspec.filesystem("simplecache", ...)` and
URLs like `simplecache::s3://...` then give these classes. They can also be used
by their class without that.

```python
import fsfast

s3 = fsfast.S3FileSystem()
cache = fsfast.WholeFileCacheFileSystem(fs=s3, cache_storage="/var/tmp/mycache")
with cache.open("my-bucket/data.bin", "rb") as f:
    f.read()
cache.cat(["my-bucket/a", "my-bucket/b"])
```

## Options

The first block is fsspec's and means what it means there.

| option | default | meaning |
|---|---|---|
| `fs`, or `target_protocol` with `target_options` | one is required | the filesystem that is cached |
| `cache_storage` | `"TMP"` | the cache directory. `"TMP"` is a temporary one that is removed with the instance. A list: all but the last are read-only layers |
| `cache_storage_mode` | `None` | mode of new directories (0700 without it); a mode with group write also allows a directory shared by a group |
| `expiry_time` | 604800 (a week) | an entry older than this is fetched again; 0 or `None` is never. `simplecache` ignores it |
| `check_files` | `False` | ask the target on every open whether the entry is current. `simplecache` ignores it |
| `same_names`, `cache_mapper` | hashed names | name the local files after the remote ones; give one of the two |
| `compression` | `None` | whole-file caches store the file decompressed; `blockcache` refuses it |
| `cache_check` | 10 | accepted, has no effect |

New options:

| option | default | meaning |
|---|---|---|
| `durable` | `True` | flush data to disk before the entry is recorded (see [below](#durable)) |
| `max_size` | `None` (no limit) | bytes; over it, the least recently used entries are removed down to 90 % |
| `cache_namespace` | `""` | says whose files the cache holds, for targets that cannot be told apart from their options |
| `trust_existing` | `False` | serve the files of a directory that fsspec filled |

`blockcache` takes `block_size` and `cache_options` on `open`, as fsspec does.
An entry keeps the block size it was made with.

## What differs from fsspec

- **Nothing of an existing fsspec cache directory is served.** Files are
  fetched again once, and fsspec's index is never written. A file of fsspec's
  can be incomplete or stale in ways that cannot be told from the file.
  `trust_existing=True` is your statement that they are good; a job that has to
  work offline from such a directory needs it. Such files have no version, so
  `check_files` and expiry fetch them again.
- Each entry has its own record. There is no shared JSON index, so the cost of
  a file does not grow with the number of files, and processes do not overwrite
  each other's entries.
- A file is published by a rename once it is complete. A download or a process
  that dies leaves no partial file that is later served.
- Writing through a cache, and `rm`, `mv`, `cp`, `put`, `pipe`, `touch` and the
  rest of the methods that change files (sync and awaited), drop the entries of
  what they change.
- A write goes to a private temporary file. If the upload fails, the data is
  kept in `<cache_storage>/.fsfast/failed/` (with `TMP` storage, in a new
  temporary directory that stays) and the error says where. `simplecache` keeps
  the uploaded file as the entry; `filecache` fetches it again.
- A transaction uploads with one `put`. If it fails, every file is kept, since
  which ones were uploaded is not known.
- The default file name covers the target as well as the path, so two targets
  can share a directory.
- `clear_cache()` removes only files the cache made.
- A `blockcache` entry that changed on the target is never mixed with the old
  one. A file object that already returned old blocks raises `OSError` when it
  needs a new one; open the file again.
- `blockcache` with another block size than the entry's uses the entry's.
- `compression=` with `blockcache` raises `NotImplementedError`.
- With `same_names=True` or a `cache_mapper`, two remote files can get one local
  name. Each read still returns its own file (the other is fetched again), but a
  local path handed out earlier then holds the other file.

## Sharing a directory between processes

Any number of processes and threads on one machine can use one directory. One
of them downloads a file while the others wait for it. A waiter gives up after
60 seconds, downloads a private copy and does not publish it. A process that
dies releases its locks. A forked child can use the cache it inherits, and an
instance can be pickled.

The directory must be yours, or group-shared with a `cache_storage_mode` that
says so. A directory that everyone can write needs the sticky bit.

A directory on NFS, SMB or another network file system is **not supported**:
the locks and renames the cache relies on do not behave the same there. Sharing
between machines is not supported either.

A cache directory is one trust domain. A cache hit does not ask the target
whether the reader may read the file.

### Which target an entry belongs to

It is worked out from the protocol, `cache_namespace`, the options that are not
secret, and for S3, Azure and GCS the environment variables that choose an
account or endpoint. Secrets are not stored, not even hashed. If the only
credential is opaque (a token, a SAS, headers, a session object), the cache is
private to the instance and a warning names `cache_namespace`; pass it to reuse
the entries. Not seen: settings read from profile files, and two identities
under one ambient role.

## `durable`

With `durable=True` the data is flushed before the entry is recorded, so a
power loss does not leave an entry with missing bytes. It costs a flush per
file: about 1 ms per small file and 0.14 s per 256 MiB on the machine of
[BENCHMARKS.md](BENCHMARKS.md#disk-caches), and more on a disk with a slow
flush. With
`durable=False` a power loss can leave zeros, in whole files and in blocks.
A killed process is safe either way.

On macOS the flush is `fsync`, which does not force the drive's own write
cache, so a power loss can still lose data there. On Windows directories cannot
be flushed, so a removal can come back after a power loss.

## Freeing space

- `max_size=` bounds the directory. Entries used in the last two minutes and
  files being written stay, so the directory can be larger than the limit for a
  while. A path from `open_local` can be removed later.
- `cache.clear_expired_cache()` removes entries older than `expiry_time`
  (`simplecache` needs the argument: `clear_expired_cache(3600)`).
- `cache.clear_cache()` removes every entry.
- `cache.pop_from_cache(path)` removes one.
- Lock files, `failed/` and the small marks of what was dropped stay. When no
  process uses the directory, you can delete it.

Temporary files of dead processes are removed after a day.

## Staleness

Without `check_files`, a change made to the target by anything other than this
cache is seen when the entry expires, and by `simplecache` never. With
`check_files`, `filecache` and `blockcache` compare the target's version
(`ETag`, `generation`, or `ukey`) on each open. Some cases cannot be seen:

- an HTTP server that gives no `ETag` and no useful `Last-Modified`, or a
  target whose `ukey` never changes (fsspec's HTTP filesystem);
- a change of the same size under a version label that did not change.

A `blockcache` file on a target whose open files are not tied to a version,
with a modification time in full seconds less than 2 seconds old, is not
recorded. An FTP server without `MLSD` tells times in full minutes and in a
time zone of its own, so there it is a file changed within the last minute, and
for a day now and then an older one.

## Speed

A hit makes no request, but can cost up to about 30 microseconds more than
fsspec's (the worst case, a complete `blockcache` entry, is about twice
fsspec's time). Without network latency, caching many small new files is
slower than with fsspec's `simplecache`. Figures and what was compared:
[BENCHMARKS.md](BENCHMARKS.md#disk-caches).

## Other limits

- Read-only layers are never written. A change made through a cache that never
  had the layer configured leaves no mark, so a layer added later serves its own
  copy. A drop by glob without a directory hides every layer from then on.
- After `clear_cache()`, `trust_existing=True` still serves fsspec's own files.
- With `same_names` or a mapper, a local file whose record was lost in a kill is
  not known to be the cache's and stays.
- With fsspec 2024.12.0 and older, a failed upload of several files does not
  stop the others, and one that ends late can leave a stale `simplecache` entry.
- Reading through `open_async` does not use the cache.
- **Windows:** an open file cannot be replaced or removed, so a reader can make
  the cache serve a private copy or keep an entry over `max_size`. Block files
  are not sparse: a `blockcache` entry takes the file's full size on disk, and
  making it writes that much. Shared locks are exclusive there, so processes
  take turns more.
- Tested on Linux with fsspec 2026.9.0 and 2024.12.0, and by CI on macOS and
  Windows with the current fsspec.
