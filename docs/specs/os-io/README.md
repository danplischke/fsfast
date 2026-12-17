# Operating-system I/O interfaces: specifications

Retrieved 2026-12-17. Used by: `crates/fsfast-local` fast paths (docs/PLAN.md §5 Tier 0: "copy_file_range/clonefile/reflink, large aligned I/O, parallel directory walk"); planned `crates/fsfast-cache` disk block cache (#16, PLAN §4.5 "Disk block cache"); I/O daemon over a Unix domain socket with shared-memory data return (#20); hedged requests (#21, PLAN §4.5 "Hedged requests", §4.9 item 8).

Man pages are committed twice: the unmodified roff source (`*/src/`) and a plain-text rendering (`*.txt`, rendered here with groff 1.23 `-t -man|-mandoc -Tutf8 -P-cbou`). Each `.txt` starts with a note naming its source and the source's copyright and license header copied verbatim, as the man-pages licenses require for processed copies. Pages that are only a `.so` alias (preadv2, pwritev2, sendmsg, linkat, renameat2, F_OFD_SETLK, F_ADD_SEALS, FICLONERANGE, fclonefileat, renamex_np, pread on macOS) are covered by the page they include, listed below.

### Linux man-pages (`linux-man/`)

Source: https://www.kernel.org/pub/linux/docs/man-pages/man-pages-6.20.tar.xz (the man-pages project, git: https://git.kernel.org/pub/scm/docs/man-pages/man-pages.git). The 6.20 pages carry "Linux man-pages (unreleased)" in their `.TH` line; that is how upstream tags them. License texts are in `linux-man/LICENSES/`.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| linux-man/copy_file_range.2.txt | In-kernel copy between fds; may reflink; cross-filesystem rules, EXDEV, short copies | man-pages-6.20 `man/man2/copy_file_range.2` | Linux-man-pages-copyleft |
| linux-man/FICLONE.2const.txt | `ioctl(FICLONE)` / `FICLONERANGE`: share extents (reflink) whole file or range; alignment, EXDEV/EOPNOTSUPP | `man/man2const/FICLONE.2const` | GPL-2.0-or-later |
| linux-man/FIDEDUPERANGE.2const.txt | `ioctl(FIDEDUPERANGE)`: dedupe identical ranges | `man/man2const/FIDEDUPERANGE.2const` | GPL-2.0-or-later |
| linux-man/ioctl_fs.2.txt | Index of filesystem ioctls | `man/man2/ioctl_fs.2` | Linux-man-pages-copyleft |
| linux-man/sendfile.2.txt | In-kernel copy fd to fd (fallback of copy_file_range) | `man/man2/sendfile.2` | Linux-man-pages-1-para |
| linux-man/splice.2.txt | Move data through a pipe without user-space copies | `man/man2/splice.2` | Linux-man-pages-copyleft |
| linux-man/fallocate.2.txt | Preallocate, punch holes, zero/collapse/insert ranges (sparse block-cache files) | `man/man2/fallocate.2` | GPL-2.0-only |
| linux-man/posix_fallocate.3.txt | Portable preallocation (glibc emulation caveats) | `man/man3/posix_fallocate.3` | Linux-man-pages-copyleft |
| linux-man/posix_fadvise.2.txt | Access-pattern hints: SEQUENTIAL, RANDOM, WILLNEED, DONTNEED | `man/man2/posix_fadvise.2` | Linux-man-pages-copyleft |
| linux-man/readahead.2.txt | Populate the page cache for a range | `man/man2/readahead.2` | Linux-man-pages-copyleft |
| linux-man/open.2.txt | open/openat/creat; O_DIRECT (alignment rules), O_TMPFILE (+ linkat pattern), O_EXCL, O_NOATIME, O_CLOEXEC | `man/man2/open.2` | Linux-man-pages-copyleft |
| linux-man/openat2.2.txt | openat2 and RESOLVE_* flags (BENEATH, NO_SYMLINKS, IN_ROOT) | `man/man2/openat2.2` | Linux-man-pages-copyleft |
| linux-man/pread.2.txt | pread/pwrite: positional I/O, no shared file offset | `man/man2/pread.2` | Linux-man-pages-copyleft |
| linux-man/readv.2.txt | readv/writev/preadv/pwritev/preadv2/pwritev2 and RWF_NOWAIT, RWF_HIPRI, RWF_DSYNC, RWF_APPEND, RWF_NOAPPEND, RWF_ATOMIC | `man/man2/readv.2` | Linux-man-pages-copyleft |
| linux-man/statx.2.txt | statx: masks, btime, STATX_DIOALIGN (O_DIRECT alignment), AT_STATX_* sync modes | `man/man2/statx.2` | Linux-man-pages-copyleft |
| linux-man/statfs.2.txt | statfs/fstatfs: filesystem type and block size | `man/man2/statfs.2` | Linux-man-pages-copyleft |
| linux-man/getdents.2.txt | getdents64: raw directory reads, d_type | `man/man2/getdents.2` | Linux-man-pages-copyleft |
| linux-man/fsync.2.txt | fsync/fdatasync durability | `man/man2/fsync.2` | Linux-man-pages-copyleft |
| linux-man/sync_file_range.2.txt | Start/wait writeback of a range (not a durability guarantee) | `man/man2/sync_file_range.2` | Linux-man-pages-copyleft |
| linux-man/rename.2.txt | rename/renameat/renameat2: RENAME_NOREPLACE, RENAME_EXCHANGE, RENAME_WHITEOUT; atomicity | `man/man2/rename.2` | Linux-man-pages-copyleft |
| linux-man/link.2.txt | link/linkat incl. AT_EMPTY_PATH (publishing an O_TMPFILE file) | `man/man2/link.2` | Linux-man-pages-copyleft |
| linux-man/flock.2.txt | BSD whole-file locks | `man/man2/flock.2` | Linux-man-pages-copyleft |
| linux-man/fcntl.2.txt | fcntl overview (index of the per-command pages) | `man/man2/fcntl.2` | Linux-man-pages-copyleft |
| linux-man/fcntl_locking.2.txt | POSIX record locks and open file description (OFD) locks: F_OFD_SETLK/SETLKW/GETLK | `man/man2/fcntl_locking.2` | Linux-man-pages-copyleft |
| linux-man/F_GET_SEALS.2const.txt | F_ADD_SEALS/F_GET_SEALS: file seals (F_SEAL_SHRINK/GROW/WRITE/FUTURE_WRITE) for memfd shared buffers | `man/man2const/F_GET_SEALS.2const` | Linux-man-pages-copyleft |
| linux-man/memfd_create.2.txt | Anonymous memory-backed files, MFD_CLOEXEC, MFD_ALLOW_SEALING, hugetlb | `man/man2/memfd_create.2` | GPL-2.0-or-later |
| linux-man/mmap.2.txt | mmap/munmap: MAP_SHARED, MAP_POPULATE, SIGBUS on truncation | `man/man2/mmap.2` | Linux-man-pages-copyleft |
| linux-man/madvise.2.txt | madvise hints (MADV_SEQUENTIAL, WILLNEED, DONTNEED, POPULATE_READ) | `man/man2/madvise.2` | Linux-man-pages-copyleft |
| linux-man/shm_overview.7.txt | POSIX shared memory overview | `man/man7/shm_overview.7` | Linux-man-pages-copyleft |
| linux-man/shm_open.3.txt | shm_open/shm_unlink | `man/man3/shm_open.3` | Linux-man-pages-copyleft |
| linux-man/unix.7.txt | AF_UNIX sockets: SOCK_SEQPACKET, abstract namespace, SCM_RIGHTS, SCM_CREDENTIALS, SO_PEERCRED | `man/man7/unix.7` | Linux-man-pages-1-para |
| linux-man/socketpair.2.txt | socketpair | `man/man2/socketpair.2` | BSD-4-Clause-UC |
| linux-man/send.2.txt | send/sendto/sendmsg (msghdr, ancillary data) | `man/man2/send.2` | BSD-4-Clause-UC |
| linux-man/recv.2.txt | recv/recvfrom/recvmsg, MSG_CMSG_CLOEXEC, MSG_CTRUNC | `man/man2/recv.2` | BSD-4-Clause-UC |
| linux-man/cmsg.3.txt | CMSG_* macros for building SCM_RIGHTS messages | `man/man3/cmsg.3` | Linux-man-pages-1-para |

### io_uring (`liburing-man/`)

Source: liburing tag `liburing-2.15`, https://github.com/axboe/liburing/tree/liburing-2.15/man. The pages carry `SPDX-License-Identifier: LGPL-2.0-or-later`; `liburing-man/COPYING` is the repository's LGPL text. (The library code itself is dual LGPL/MIT.)

| File | What it specifies | Source URL | License |
|---|---|---|---|
| liburing-man/io_uring.7.txt | io_uring overview: SQ/CQ rings, SQE/CQE layout, memory ordering | https://github.com/axboe/liburing/blob/liburing-2.15/man/io_uring.7 | LGPL-2.0-or-later |
| liburing-man/io_uring_setup.2.txt | io_uring_setup: flags (SQPOLL, IOPOLL, SINGLE_ISSUER, DEFER_TASKRUN, ...), ring mmap offsets | .../man/io_uring_setup.2 | LGPL-2.0-or-later |
| liburing-man/io_uring_enter.2.txt | io_uring_enter and every opcode (READ/WRITE/READV/SPLICE/OPENAT/STATX/FSYNC/...), SQE flags, errors | .../man/io_uring_enter.2 | LGPL-2.0-or-later |
| liburing-man/io_uring_register.2.txt | Registered files/buffers, probes, restrictions | .../man/io_uring_register.2 | LGPL-2.0-or-later |
| liburing-man/io_uring_prep_read.3.txt | liburing helper for a positional read | .../man/io_uring_prep_read.3 | LGPL-2.0-or-later |
| liburing-man/io_uring_prep_splice.3.txt | liburing helper for splice | .../man/io_uring_prep_splice.3 | LGPL-2.0-or-later |
| liburing-man/io_uring_register_buffers.3.txt | Fixed buffers | .../man/io_uring_register_buffers.3 | LGPL-2.0-or-later |

### macOS (`macos-man/`, from Apple's xnu sources)

Source: https://github.com/apple-oss-distributions/xnu (branch `main`), `bsd/man/man2/`. `macos-man/APPLE_LICENSE-APSL-2.0.txt` is xnu's APPLE_LICENSE (APSL 2.0).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| macos-man/fcntl.2.txt | F_NOCACHE, F_RDAHEAD, F_RDADVISE, F_PREALLOCATE (fstore_t), F_FULLFSYNC, F_BARRIERFSYNC, F_PUNCHHOLE, F_LOG2PHYS | https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/fcntl.2 | APSL-2.0 + BSD-4-Clause-UC |
| macos-man/open.2.txt | open/openat on macOS (O_EXLOCK/O_SHLOCK, O_NOFOLLOW_ANY, O_SYMLINK) | .../man2/open.2 | APSL-2.0 + BSD-4-Clause-UC |
| macos-man/read.2.txt | read/pread/readv/preadv (pread.2 is an alias) | .../man2/read.2 | BSD-4-Clause-UC |
| macos-man/rename.2.txt | rename/renameat/renamex_np/renameatx_np with RENAME_SWAP, RENAME_EXCL | .../man2/rename.2 | BSD-4-Clause-UC |
| macos-man/fsync.2.txt | fsync and why F_FULLFSYNC is needed for durability | .../man2/fsync.2 | BSD-4-Clause-UC |

### Windows (`windows/`, from Microsoft's docs repositories)

Sources: https://github.com/MicrosoftDocs/sdk-api (branch `docs`, `sdk-api-src/content/`) and https://github.com/MicrosoftDocs/win32 (branch `docs`, `desktop-src/FileIO/`). Both repositories license their documentation CC-BY-4.0 (`windows/LICENSE-CC-BY-4.0.txt`); attribution: Microsoft Corporation, learn.microsoft.com. Files are the unmodified markdown (with YAML front matter).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| windows/nf-fileapi-createfilew.md | CreateFileW: share modes, FILE_FLAG_NO_BUFFERING, FILE_FLAG_SEQUENTIAL_SCAN, FILE_FLAG_RANDOM_ACCESS, FILE_FLAG_OVERLAPPED, FILE_FLAG_WRITE_THROUGH | sdk-api `fileapi/nf-fileapi-createfilew.md` | CC-BY-4.0 |
| windows/creating-and-opening-files.md | Creation dispositions and sharing | win32 `FileIO/creating-and-opening-files.md` | CC-BY-4.0 |
| windows/file-buffering.md | Unbuffered I/O alignment: sector-multiple sizes, offsets and buffer addresses | win32 `FileIO/file-buffering.md` | CC-BY-4.0 |
| windows/file-caching.md | Cache manager behaviour, read-ahead, write-through | win32 `FileIO/file-caching.md` | CC-BY-4.0 |
| windows/synchronous-and-asynchronous-i-o.md | Overlapped I/O | win32 `FileIO/synchronous-and-asynchronous-i-o.md` | CC-BY-4.0 |
| windows/nf-fileapi-readfile.md | ReadFile with OVERLAPPED offsets (positional read, what `seek_read` uses) | sdk-api `fileapi/nf-fileapi-readfile.md` | CC-BY-4.0 |
| windows/nf-winbase-copyfileexw.md | CopyFileExW: progress callback, COPY_FILE_* flags (incl. NO_BUFFERING) | sdk-api `winbase/nf-winbase-copyfileexw.md` | CC-BY-4.0 |
| windows/nf-winbase-copyfile2.md | CopyFile2 (COPYFILE2_EXTENDED_PARAMETERS) | sdk-api `winbase/nf-winbase-copyfile2.md` | CC-BY-4.0 |
| windows/block-cloning.md | Block cloning on ReFS: restrictions (cluster alignment, same volume, sparse) | win32 `FileIO/block-cloning.md` | CC-BY-4.0 |
| windows/ni-winioctl-fsctl_duplicate_extents_to_file.md | FSCTL_DUPLICATE_EXTENTS_TO_FILE | sdk-api `winioctl/ni-winioctl-fsctl_duplicate_extents_to_file.md` | CC-BY-4.0 |
| windows/ns-winioctl-duplicate_extents_data.md | DUPLICATE_EXTENTS_DATA input structure | sdk-api `winioctl/ns-winioctl-duplicate_extents_data.md` | CC-BY-4.0 |
| windows/nf-fileapi-setfileinformationbyhandle.md | SetFileInformationByHandle (FileRenameInfo, FileDispositionInfo, FileAllocationInfo, FileEndOfFileInfo) | sdk-api `fileapi/nf-fileapi-setfileinformationbyhandle.md` | CC-BY-4.0 |
| windows/ns-winbase-file_rename_info.md | FILE_RENAME_INFO | sdk-api `winbase/ns-winbase-file_rename_info.md` | CC-BY-4.0 |
| windows/nf-winbase-getfileinformationbyhandleex.md | GetFileInformationByHandleEx (FileIdBothDirectoryInfo for batched listing) | sdk-api `winbase/nf-winbase-getfileinformationbyhandleex.md` | CC-BY-4.0 |
| windows/nf-winbase-movefileexw.md | MoveFileExW: MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, cross-volume copy | sdk-api `winbase/nf-winbase-movefileexw.md` | CC-BY-4.0 |
| windows/nf-fileapi-flushfilebuffers.md | FlushFileBuffers (durability) | sdk-api `fileapi/nf-fileapi-flushfilebuffers.md` | CC-BY-4.0 |
| windows/nf-fileapi-findfirstfileexw.md | FindFirstFileExW: FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH | sdk-api `fileapi/nf-fileapi-findfirstfileexw.md` | CC-BY-4.0 |

Not found: `ni-winioctl-fsctl_duplicate_extents_to_file_ex.md` (404 in sdk-api; the _EX variant is documented only in the driver docs, https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-duplicate-extents-to-file-ex, link only).

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/os-io/io_uring.pdf (+ io_uring.txt, pdftotext) | Jens Axboe, "Efficient IO with io_uring" (2019): design rationale, rings, SQPOLL, fixed files/buffers, polled I/O | https://kernel.dk/io_uring.pdf | No license stated |
| .cache/os-io/macos/clonefile.2.txt (+ src/clonefile.2) | clonefile/clonefileat/fclonefileat: APFS copy-on-write clones, CLONE_NOFOLLOW, CLONE_NOOWNERCOPY, CLONE_ACL | https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/clonefile.2 | Header says APSL **1.1** (text not in the repo; APSL 1.1 §7 lets a licensee choose a later version, so committing it under APSL 2.0 is arguably fine: left for the orchestrator) |
| .cache/os-io/macos/getattrlistbulk.2.txt (+ src/) | getattrlistbulk: bulk directory enumeration with attributes (fast macOS walk) | https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/getattrlistbulk.2 | APSL 1.1 header (as above) |
| .cache/os-io/macos/copyfile.3.txt (+ src/) | copyfile/fcopyfile: COPYFILE_CLONE, COPYFILE_CLONE_FORCE, COPYFILE_DATA, state/callbacks | https://github.com/apple-oss-distributions/copyfile/blob/main/copyfile.3 | Header is "All rights reserved" with no license |
| .cache/os-io/posix/{open,pread,rename,fsync,posix_fadvise,mkdir}.md | POSIX.1-2024 (Issue 8) function pages | https://pubs.opengroup.org/onlinepubs/9799919799/functions/ | The Open Group / IEEE copyright, not redistributable |

The fetch script downloads the macOS pages as raw roff into `macos/src/`; the `.txt` renderings were made with `groff -t -mandoc -Tutf8 -P-cbou` (not part of the script).

Links only (publisher copyright):
- Jeffrey Dean, Luiz André Barroso, "The Tail at Scale", Communications of the ACM 56(2), 2013, https://doi.org/10.1145/2408776.2408794 and https://research.google/pubs/the-tail-at-scale/ (hedged and tied requests; basis of #21 and PLAN §4.9 item 8).

## Notes for implementers
- **Copy fast path** (`crates/fsfast-local/src/ops.rs` `copy_file` / `cp_file`, used by `lib.rs` `cp_file`/`put_file`/`get_file`): uses `std::io::copy` between two `File`s, which on Linux becomes `copy_file_range(2)` with a `sendfile(2)` fallback. copy_file_range may share extents on btrfs/XFS but does not promise it; an explicit `FICLONE` first (FICLONE.2const.txt: EOPNOTSUPP/EXDEV/EINVAL fall back) would guarantee a reflink. Check: on macOS and Windows `io::copy` is a user-space copy (std only specialises it on Linux); `clonefile`/`fcopyfile(COPYFILE_CLONE)` (cache) and `CopyFileExW` / `FSCTL_DUPLICATE_EXTENTS_TO_FILE` are the PLAN's intended paths there, and PLAN §5 already names `clonefile` for macOS.
- **Reads** (`crates/fsfast-local/src/handles.rs` `read_at`, `read_parallel`): positional `pread` on Unix and `seek_read` (ReadFile with OVERLAPPED offset) on Windows; large reads split into ≥64 KiB chunks over blocking tasks. "Large aligned I/O" (PLAN Tier 0) would need O_DIRECT (open.2: alignment from `statx` STATX_DIOALIGN), `FILE_FLAG_NO_BUFFERING` (file-buffering.md: sector-multiple sizes, offsets and addresses) or macOS `F_NOCACHE`; none is used yet (check). `posix_fadvise(SEQUENTIAL/DONTNEED)` / `F_RDAHEAD` are the cheap hints for streaming reads and for keeping the disk block cache (#16) from polluting the page cache. `preadv2(RWF_NOWAIT)` (readv.2) lets a cache hit be served inline without a blocking-pool hop, falling back on EAGAIN.
- **Directory walk** (`crates/fsfast-local/src/lib.rs` `find`, `stat.rs` `list_dir`): one `std::fs::read_dir` (getdents64) per directory in parallel. `d_type` from getdents avoids a stat per entry; macOS `getattrlistbulk` and Windows `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)` / `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` return attributes in bulk. `statx` (std uses it on Linux) supplies btime.
- **Rename and atomic publish** (`ops.rs` `rename_or_move`, `lib.rs` `mv_file`): plain `rename(2)` with a copy fallback on EXDEV, overwriting like `os.rename`. For the disk block cache (#16) the durable publish pattern is write to `O_TMPFILE` → `fsync`/`fdatasync` → `linkat(AT_EMPTY_PATH)` (open.2, link.2), or temp file + `renameat2(RENAME_NOREPLACE)`; on macOS `fsync` is not durable without `F_FULLFSYNC` (fsync.2); on Windows `MoveFileExW(MOVEFILE_REPLACE_EXISTING|MOVEFILE_WRITE_THROUGH)` or `SetFileInformationByHandle(FileRenameInfo)` (FILE_RENAME_INFO's `Flags` field is used with `FileRenameInfoEx`; the flag values such as `FILE_RENAME_FLAG_POSIX_SEMANTICS` are documented only in the driver docs, https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information, link only). Sparse block files and eviction: `fallocate(FALLOC_FL_PUNCH_HOLE)` / macOS `F_PUNCHHOLE`. Cross-process coordination: OFD locks (fcntl_locking.2: F_OFD_SETLK) rather than POSIX record locks, which are dropped when any fd to the file closes.
- **I/O daemon (#20)**: AF_UNIX `SOCK_SEQPACKET` keeps message boundaries; pass a `memfd_create(MFD_ALLOW_SEALING)` fd with `SCM_RIGHTS` (unix.7, cmsg.3, send.2/recv.2 — use `MSG_CMSG_CLOEXEC`, check `MSG_CTRUNC`), seal it (`F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_WRITE`, F_GET_SEALS.2const) so the client can `mmap` it read-only without SIGBUS from a concurrent truncate (mmap.2). Authenticate peers with `SO_PEERCRED`. macOS has no memfd: use `shm_open` + unlink (shm_open.3) or a file in a private directory. io_uring (liburing-man/, cache paper) is the batching option for the daemon's disk side; registered buffers and `IORING_SETUP_SINGLE_ISSUER|DEFER_TASKRUN` matter most.
- **Hedged requests (#21)** concern remote backends, not the OS: the only source is "The Tail at Scale" (links only). Its key points for PLAN §4.9 item 8: hedge after the p95 delay, cap extra load (~2-5%), and prefer cancellable "tied" requests where the backend allows cancellation.
