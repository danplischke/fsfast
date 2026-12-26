"""The store under fsfast's caches: records, names, identity, locks, publish
drop, eviction, clearing and read-only layers (docs/phases/cache-plan.md,
sections 7.1 to 7.4 and 7.6).

Layout of a cache directory::

    <storage>/<data name>                   whole files, complete only
    <storage>/.fsfast/entries/<data name>   one JSON record
    <storage>/.fsfast/blocks/<data name>.<generation>   sparse block file
    <storage>/.fsfast/locks/<data name>     one lock file per entry
    <storage>/.fsfast/tmp/                  files being written
    <storage>/.fsfast/failed/               data whose upload failed
    <storage>/.fsfast/foreign               the directory had files before us
    <storage>/.fsfast/dropped/              then: paths dropped through the cache
    <storage>/.fsfast/used/                 then: mapper names ever published to
    <storage>/.fsfast/epoch                 the drop counter
    <storage>/.fsfast/epoch.lock, turn.lock
    <storage>/.fsfast/layered               used over read-only directories
    <storage>/.fsfast/usage                 with max_size: bytes used, and its lock

What holds here:

- A published file is never written again; it is replaced by a rename (R1).
- A block file holds one version. Only blocks that no record names are written,
  under the entry's lock, and a record names them after they are there (R4, R5).
- The record names the data file by inode, size and modification time, and is
  renamed into place after the data. The old record is removed before the new
  data is renamed, so a process that dies in between leaves a miss (R2, R3).
- A drop raises a counter under an exclusive lock; a fill that started before
  it publishes nothing (R8).
- Every wait for a lock has a limit; whoever gives up fetches a private copy
  and publishes nothing (R7).
- Only what a record, or a name of the store's own, shows to be the store's is
  removed. A lock file is never removed, since another process may have it
  open; only a dead writer's own is.
- A read-only layer is only read. After a drop, its copy is not served again.
- Every name is one plain component, no link is followed inside the store, and
  a record that does not parse exactly is a miss (7.2).

Standard library only. The fsspec import serves target identity alone.
"""

from __future__ import annotations

import asyncio
import contextlib
import errno
import hashlib
import inspect
import io
import json
import logging
import math
import os
import random
import re
import secrets
import stat
import sys
import time
import warnings
from collections.abc import Callable, Iterable, Iterator, Sequence
from dataclasses import dataclass
from typing import Any, BinaryIO, TypeVar
from urllib.parse import parse_qsl, urlsplit

from fsspec.spec import AbstractFileSystem

if sys.platform == "win32":
    import msvcrt
else:
    import fcntl

logger = logging.getLogger("fsfast.cached")

T = TypeVar("T")

INDEX = ".fsfast"
FORMAT = 1
MAX_RECORD = 8 * 2**20
# Room for a generation suffix within the usual 255 bytes.
MAX_NAME_BYTES = 230
# fsspec's index file, which is never written here.
_RESERVED_NAMES = {"cache"}
# Entry locks a batch holds at once; each is an open file descriptor.
BATCH_LOCKS = 128
# Seconds: a hit of a cache with max_size marks its entry at most this often.
_TOUCH = 60
# Eviction keeps what was marked in this time, and so whatever was used in the
# last minute.
_KEEP = _TOUCH + 60
# Seconds after which usage is counted again from the records.
_RESCAN = 600
# Seconds after its last change at which a file that holds no lock is left over.
_LEFTOVER_AGE = 86400
# A temporary file: a fill's or a record's, or a writer's with its lock's token.
_TEMP = re.compile(r"(?:w([0-9a-f]{32})\.)?[0-9a-f]{32}")
_WRITER_LOCK = ".fsfast-writer."
_HALF_MADE = re.compile(re.escape(INDEX) + r"-[0-9a-f]{16}")

_NOFOLLOW = getattr(os, "O_NOFOLLOW", 0)
_NONBLOCK = getattr(os, "O_NONBLOCK", 0)
_BINARY = getattr(os, "O_BINARY", 0)
# Windows: a junction or a symbolic link.
_REPARSE_POINT = 0x400


class UnsafeName(ValueError):
    """A data name that is not one plain file name of the store's own."""


class UnsafeStore(PermissionError):
    """A cache directory that is linked, or owned or writable by the wrong
    users."""


class LockTimeout(TimeoutError):
    """A lock was not free within its limit."""


def _crash_point(stage: str) -> None:
    """Nothing; tests replace it to end the process at ``stage``."""


# ---------------------------------------------------------------------------
# Names.

_WINDOWS_DEVICES = {"con", "prn", "aux", "nul", "conin$", "conout$"}
_WINDOWS_DEVICES |= {f"{d}{n}" for d in ("com", "lpt") for n in "0123456789¹²³"}


def check_name(name: str, windows: bool = os.name == "nt") -> str:
    """``name`` if it can name a data file, else :class:`UnsafeName`."""
    if not isinstance(name, str):
        raise UnsafeName(f"a cache file name must be a str, not {type(name).__name__}")
    folded = name.casefold()
    bad = (
        name in ("", ".", "..")
        or "/" in name
        or "\\" in name
        or "\0" in name
        or folded.startswith(INDEX)
        or folded in _RESERVED_NAMES
    )
    if not bad:
        try:
            bad = len(os.fsencode(name)) > MAX_NAME_BYTES
        except UnicodeError:
            bad = True
    if not bad and windows:
        bad = (
            any(c in '<>:"|?*' or c < " " for c in name)
            or name[-1] in ". "
            or folded.split(".")[0].rstrip(" ") in _WINDOWS_DEVICES
        )
    if bad:
        raise UnsafeName(f"not usable as a cache file name: {name!r}")
    return name


def data_name(identity: str, path: str) -> str:
    """The default data name: it covers the target and the path."""
    return hashlib.sha256(
        f"{identity}\0{path}".encode("utf-8", "surrogatepass")
    ).hexdigest()


def _mark_name(kind: str, path: str) -> str:
    digest = hashlib.sha256(path.encode("utf-8", "surrogatepass")).hexdigest()
    return f"{kind}-{digest}"


# ---------------------------------------------------------------------------
# Records.


@dataclass(frozen=True)
class DataStat:
    """What identifies the data file a record was written for."""

    ino: int
    size: int
    mtime_ns: int


@dataclass(frozen=True)
class Record:
    """One entry's record.

    ``size`` and ``token`` describe the target's file, ``data`` the local one.
    A ``block`` record also has a block size, a generation and the half-open
    runs of blocks that are present.
    """

    identity: str
    path: str
    kind: str
    size: int | None
    token: str | None
    created: float
    data: DataStat
    block_size: int | None = None
    generation: int | None = None
    blocks: tuple[tuple[int, int], ...] | None = None


_KEYS = frozenset({"format", *Record.__dataclass_fields__})
_DATA_KEYS = frozenset(DataStat.__dataclass_fields__)


def encode_record(record: Record) -> bytes:
    """The record as it is stored."""
    value = {"format": FORMAT, **record.__dict__, "data": record.data.__dict__}
    return json.dumps(value, separators=(",", ":"), allow_nan=False).encode("ascii")


def _int(value: Any, low: int = 0, high: int = 2**63) -> bool:
    return type(value) is int and low <= value < high


def _unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("a key twice")
    return value


# Made once: json.loads with a hook makes a decoder on every call.
_DECODER = json.JSONDecoder(object_pairs_hook=_unique)


def _valid_blocks(blocks: Any, count: int) -> bool:
    if type(blocks) is not list:
        return False
    end = 0
    for run in blocks:
        if type(run) is not list or len(run) != 2:
            return False
        first, stop = run
        if not (_int(first, end) and _int(stop, first + 1, count + 1)):
            return False
        end = stop
    return True


def parse_record(raw: bytes) -> Record | None:
    """The record in ``raw``, or None for anything but an exact one."""
    if len(raw) > MAX_RECORD:
        return None
    try:
        value = _DECODER.decode(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    if type(value) is not dict or value.keys() != _KEYS:
        return None
    data = value.pop("data")
    if type(data) is not dict or data.keys() != _DATA_KEYS:
        return None
    created = value["created"]
    size, identity = value["size"], value["identity"]
    block = (value["block_size"], value["generation"], value["blocks"])
    version = value.pop("format")
    valid = (
        type(version) is int
        and version == FORMAT
        and type(identity) is str
        and len(identity) == 64
        and not identity.strip("0123456789abcdef")
        and type(value["path"]) is str
        and value["kind"] in ("whole", "block")
        and (size is None or _int(size))
        and (value["token"] is None or type(value["token"]) is str)
        and type(created) in (int, float)
        and 0 <= created < 2**63
        and _int(data["ino"], 0, 2**128)
        and _int(data["size"])
        and _int(data["mtime_ns"], -(2**63))
    )
    if not valid:
        return None
    if value["kind"] == "whole":
        if block != (None, None, None):
            return None
    else:
        block_size, generation, blocks = block
        if not (_int(block_size, 1) and _int(generation) and size is not None):
            return None
        if not _valid_blocks(blocks, -(-size // block_size)):
            return None
        value["blocks"] = tuple((a, b) for a, b in blocks)
    return Record(data=DataStat(**data), **value)


# ---------------------------------------------------------------------------
# Files, without following links.


def _is_link(st: os.stat_result) -> bool:
    return stat.S_ISLNK(st.st_mode) or bool(
        getattr(st, "st_file_attributes", 0) & _REPARSE_POINT
    )


def _open_file(path: str, flags: int, mode: int = 0o600) -> int:
    """Open the regular file at ``path``; a link or anything else is an error.

    A file that is created must be asked for with ``O_EXCL``, which never
    follows a link.
    """
    creating = flags & os.O_EXCL
    before = None
    if not _NOFOLLOW and not creating:
        before = os.lstat(path)
        if _is_link(before):
            raise OSError(errno.ELOOP, "a link in the cache directory", path)
    # O_NONBLOCK: opening a FIFO would otherwise wait for its other end.
    fd = os.open(path, flags | _NOFOLLOW | _NONBLOCK | _BINARY, mode)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise OSError(errno.EINVAL, "not a regular file", path)
        if before is not None and (before.st_dev, before.st_ino) != (
            st.st_dev,
            st.st_ino,
        ):
            raise OSError(errno.ELOOP, "replaced while being opened", path)
    except BaseException:
        os.close(fd)
        raise
    return fd


def _open_data(path: str) -> BinaryIO:
    """A builtin file object whose ``name`` is ``path``."""
    return open(path, "rb", opener=lambda p, _: _open_file(p, os.O_RDONLY))


def _open_writable(path: str) -> BinaryIO:
    """A block file, writable where that is allowed."""
    try:
        return os.fdopen(_open_file(path, os.O_RDWR), "r+b", buffering=0)
    except PermissionError:
        return os.fdopen(_open_file(path, os.O_RDONLY), "rb", buffering=0)


def _write_at(file: BinaryIO, offset: int, data: bytes) -> None:
    # Not through a mapping: on a full disk that is a signal, not an error.
    file.seek(offset)
    view = memoryview(data)
    while view:
        view = view[file.write(view) :]


def _set_mode(fd: int, mode: int) -> None:
    # Windows has no modes to speak of.
    if sys.platform != "win32":
        os.fchmod(fd, mode)


def _unlink(path: str) -> None:
    with contextlib.suppress(FileNotFoundError):
        os.unlink(path)


def _discard(path: str) -> None:
    """Remove a file that nothing refers to; leaving it costs only space."""
    with contextlib.suppress(OSError):
        os.unlink(path)


# ---------------------------------------------------------------------------
# Locks.

# Locks held by this process, so that a forked child can let go of them.
_held: set[FileLock] = set()


def _after_fork_in_child() -> None:
    # The child shares the parent's open lock files: close its descriptors
    # without unlocking, which would unlock the parent's.
    for lock in list(_held):
        lock._close()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_after_fork_in_child)


def _on_loop() -> bool:
    """Whether this thread runs an event loop, so that nothing may wait."""
    return asyncio._get_running_loop() is not None


def _check_timeout(timeout: float) -> float:
    if type(timeout) not in (int, float) or not 0 <= timeout < math.inf:
        raise ValueError(
            f"a lock timeout must be a finite number >= 0, not {timeout!r}"
        )
    return timeout


class FileLock:
    """A lock on a file, between processes and between threads.

    ``flock`` on POSIX. On Windows ``msvcrt.locking``, which is exclusive
    only, so a shared request takes the lock exclusively there. The object is
    held by at most one acquisition at a time; each opens the file anew.
    """

    def __init__(self, opener: Callable[[], int]) -> None:
        self._opener = opener
        self._fd: int | None = None

    @property
    def held(self) -> bool:
        """Whether this object holds the lock, in this process."""
        return self._fd is not None

    def fileno(self) -> int:
        """The descriptor of the held lock."""
        if self._fd is None:
            raise ValueError("the lock is not held")
        return self._fd

    def acquire(self, timeout: float, shared: bool = False) -> bool:
        """Take the lock within ``timeout`` seconds; False if it was not free."""
        deadline = time.monotonic() + _check_timeout(timeout)
        if self._fd is not None:
            raise RuntimeError("the lock is already held")
        self._fd = self._opener()
        _held.add(self)
        delay = 0.0002
        try:
            while not self._try(shared):
                left = deadline - time.monotonic()
                if left <= 0:
                    self._close()
                    return False
                time.sleep(min(left, delay * (0.5 + random.random())))
                delay = min(delay * 2, 0.02)
        except BaseException:
            self._close()
            raise
        return True

    def _try(self, shared: bool) -> bool:
        fd = self.fileno()
        if sys.platform == "win32":
            os.lseek(fd, 0, os.SEEK_SET)
            try:
                msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
            except OSError:
                return False
        else:
            kind = fcntl.LOCK_SH if shared else fcntl.LOCK_EX
            try:
                fcntl.flock(fd, kind | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
        return True

    def release(self) -> None:
        """Unlock. Nothing to do if not held, as in a forked child."""
        if self._fd is None:
            return
        try:
            if sys.platform == "win32":
                os.lseek(self._fd, 0, os.SEEK_SET)
                msvcrt.locking(self._fd, msvcrt.LK_UNLCK, 1)
            else:
                # Explicitly: a child that has not run its fork handler yet
                # must not keep the lock alive.
                fcntl.flock(self._fd, fcntl.LOCK_UN)
        finally:
            self._close()

    def _close(self) -> None:
        fd, self._fd = self._fd, None
        _held.discard(self)
        if fd is not None:
            os.close(fd)


# ---------------------------------------------------------------------------
# Private copies.


class _PrivateCopy(io.BufferedReader):
    """A file that was not published: it is removed when it is closed, or
    collected, by the process that made it."""

    def __init__(self, raw: io.RawIOBase) -> None:
        super().__init__(raw)
        self._owner = os.getpid()

    def close(self) -> None:
        if self.closed:
            return
        path = self.name
        try:
            super().close()
        finally:
            # A forked child closes its own descriptor, not the parent's file.
            if os.getpid() == self._owner:
                _discard(path)


# ---------------------------------------------------------------------------
# The store.


@dataclass(frozen=True)
class Entry:
    """What is asked for: a data name, and whose file it must hold."""

    name: str
    identity: str
    path: str


@dataclass(frozen=True)
class Fetched:
    """What a fetch learnt: the size the file must have, if known, and the
    target's token for its version, if any."""

    size: int | None = None
    token: str | None = None


@dataclass
class Hit:
    """An open file.

    A private one is a copy that was not published: its ``record`` is None and
    :meth:`discard` removes it.
    """

    file: BinaryIO
    record: Record | None
    private: bool = False

    def discard(self) -> None:
        """Close and remove a private copy; nothing for a published file."""
        if self.private:
            self.file.close()
            _discard(self.file.name)


def _data_stat(st: os.stat_result) -> DataStat:
    return DataStat(st.st_ino, st.st_size, st.st_mtime_ns)


def _read_record(path: str) -> Record | None:
    # Without a file object, which costs more than reading a record does.
    fd = _open_file(path, os.O_RDONLY)
    try:
        raw = chunk = os.read(fd, 4096)
        while chunk and len(raw) <= MAX_RECORD:
            chunk = os.read(fd, 2**16)
            raw += chunk
    finally:
        os.close(fd)
    return parse_record(raw)


def _peek(record_path: str) -> Record | None:
    """The record that is there, if it can be read."""
    try:
        return _read_record(record_path)
    except OSError:
        return None


def _size(record: Record) -> int:
    """The bytes that an entry takes."""
    if record.kind == "whole":
        return record.data.size
    # Windows' ftruncate writes the file out in full: no block file is sparse.
    if sys.platform == "win32":
        return record.size
    return min(record.size, record.block_size * sum(b - a for a, b in record.blocks))


def _parse_usage(raw: bytes) -> tuple[int, int, int] | None:
    """Bytes used, when they were counted, and before when another count is of
    no use; None if ``raw`` does not say."""
    fields = raw.split()
    if len(fields) != 3 or not all(f.isdigit() for f in fields):
        return None
    total, counted, again = map(int, fields)
    return total, counted, again


def _names(path: str) -> list[str]:
    try:
        return os.listdir(path)
    except OSError:
        return []


def _last_change(path: str) -> os.stat_result | None:
    """The status of the regular file at ``path``, if it has not changed for
    ``_LEFTOVER_AGE``. The change time cannot be set back by whoever writes."""
    try:
        st = os.lstat(path)
    except OSError:
        return None
    if not stat.S_ISREG(st.st_mode):
        return None
    if time.time() - max(st.st_mtime, st.st_ctime) < _LEFTOVER_AGE:
        return None
    return st


# The writer lock of this process in each directory, by (process, directory).
_writers: dict[tuple[int, str], tuple[str, FileLock]] = {}


def release_writer(root: str) -> None:
    """Let go of this process's writer lock in ``root``, whose directory is
    about to be removed: Windows removes no open file."""
    held = _writers.pop((os.getpid(), os.path.abspath(root)), None)
    if held is not None:
        held[1].release()


class Layer:
    """A read-only cache directory: nothing in it is written, locked or
    removed, and any owner of it is accepted.

    An entry is served if its record names it and its data file has the size
    the record says. Inode and modification time are not compared, since a
    copy has others; a file that was copied only in part is shorter. A copier
    that gives a file its full size first is not noticed.
    """

    def __init__(self, root: str | os.PathLike[str]) -> None:
        self.root = os.path.abspath(os.fspath(root))

    def _dir(self, sub: str = "") -> str | None:
        """``.fsfast`` or a directory in it, if it is there and no link."""
        path = self.root
        for part in (INDEX, sub) if sub else (INDEX,):
            path = os.path.join(path, part)
            try:
                st = os.lstat(path)
            except OSError:
                return None
            if _is_link(st) or not stat.S_ISDIR(st.st_mode):
                return None
        return path

    def open(self, entry: Entry, blocks: bool) -> Hit | None:
        """The complete file of ``entry``; of a block record only with
        ``blocks``."""
        entries = self._dir("entries")
        if entries is None:
            return None
        record = _peek(os.path.join(entries, check_name(entry.name)))
        if record is None or (record.identity, record.path) != (
            entry.identity,
            entry.path,
        ):
            return None
        if record.kind == "whole":
            path, size = os.path.join(self.root, entry.name), record.data.size
        else:
            complete = sum(b - a for a, b in record.blocks) == -(
                -record.size // record.block_size
            )
            sub = self._dir("blocks")
            if not (blocks and complete and sub):
                return None
            path = os.path.join(sub, f"{entry.name}.{record.generation:d}")
            size = record.size
        try:
            file = _open_data(path)
        except OSError:
            return None
        if os.fstat(file.fileno()).st_size != size:
            file.close()
            return None
        return Hit(file, record)

    @property
    def foreign(self) -> bool:
        """Whether files of another cache may be here."""
        index = os.path.join(self.root, INDEX)
        return not os.path.lexists(index) or os.path.lexists(
            os.path.join(index, "foreign")
        )

    def has_mark(self, sub: str, name: str) -> bool:
        return os.path.lexists(os.path.join(self.root, INDEX, sub, name))


class _FetchFailed(Exception):
    def __init__(self, error: BaseException) -> None:
        super().__init__(error)
        self.error = error


Fetch = Callable[[str], Fetched]
FetchMany = Callable[[list[tuple[int, str]]], Sequence["Fetched | BaseException"]]
Accept = Callable[[Record], bool]


class Store:
    """One writable cache directory.

    ``mode`` is ``cache_storage_mode``: the mode of directories that are
    created (0700 without it), and what allows a group-shared directory. Files
    get the directory's mode without the execute bits and without write access
    for everyone. ``durable`` flushes a
    file's data before its record is written. ``lock_timeout`` bounds every
    wait. Above ``max_size`` bytes the least recently used entries are removed.
    ``layers`` are read-only directories that are asked first, in their order.
    """

    def __init__(
        self,
        root: str | os.PathLike[str],
        *,
        mode: int | None = None,
        durable: bool = True,
        lock_timeout: float = 60.0,
        max_size: int | None = None,
        layers: Sequence[str | os.PathLike[str]] = (),
    ) -> None:
        if max_size is not None and (type(max_size) is not int or max_size < 0):
            raise ValueError(
                f"max_size must be a number of bytes >= 0, not {max_size!r}"
            )
        self.max_size = max_size
        self.layers = tuple(Layer(layer) for layer in layers)
        self.root = os.path.abspath(os.fspath(root))
        # A hit asks for these paths; they are joined once.
        self._chains: dict[str, tuple[str, ...]] = {}
        self.mode = mode
        self.durable = durable
        self.lock_timeout = _check_timeout(lock_timeout)
        self._make_root()
        # The user's own path may be a link; nothing below it may be.
        st = os.stat(self.root)
        self._check_owner(self.root, st)
        # Nothing of the store's own is writable by everyone, also in a sticky
        # world-writable directory.
        self._dir_mode = stat.S_IMODE(st.st_mode) & ~stat.S_IWOTH
        self._file_mode = self._dir_mode & 0o666
        self._note_foreign_files()
        for sub in ("entries", "blocks", "locks", "tmp", "dropped", "used"):
            self._dir(sub)
        #: Whether files of another cache may be here, which only a directory
        #: that had files before this store was made in it can have.
        self.foreign = self._exists("", "foreign")
        # From now on every drop here leaves its mark, also one by an instance
        # that has no layers.
        if self.layers:
            self._mark("", "layered")

    # -- directories ---------------------------------------------------------

    def _note_foreign_files(self) -> None:
        """Make ``.fsfast`` with the file ``foreign`` in it, in one step, in a
        directory that has files and is not ours yet."""
        index = os.path.join(self.root, INDEX)
        if os.path.lexists(index) or all(
            name.casefold().startswith(INDEX) for name in os.listdir(self.root)
        ):
            return
        made = f"{index}-{secrets.token_hex(8)}"
        self._make_dir(made, self._dir_mode)
        flag = os.path.join(made, "foreign")
        fd = _open_file(flag, os.O_WRONLY | os.O_CREAT | os.O_EXCL)
        try:
            _set_mode(fd, self._file_mode)
        finally:
            os.close(fd)
        try:
            os.rename(made, index)
        except OSError:
            # Another process was first.
            _discard(flag)
            with contextlib.suppress(OSError):
                os.rmdir(made)

    def _make_root(self) -> None:
        if os.path.isdir(self.root):
            return
        os.makedirs(os.path.dirname(self.root), exist_ok=True)
        self._make_dir(self.root, 0o700 if self.mode is None else self.mode)

    @staticmethod
    def _make_dir(path: str, mode: int) -> None:
        try:
            os.mkdir(path, mode)
        except FileExistsError:
            return
        # Not left to the umask.
        os.chmod(path, mode)

    def _check_owner(self, path: str, st: os.stat_result) -> None:
        if sys.platform == "win32":
            return
        if st.st_mode & stat.S_IWOTH and not st.st_mode & stat.S_ISVTX:
            raise UnsafeStore(f"cache directory writable by everyone: {path}")
        if st.st_uid == os.geteuid():
            return
        shared = self.mode is not None and self.mode & st.st_mode & stat.S_IWGRP
        if shared and st.st_gid in (os.getegid(), *os.getgroups()):
            return
        raise UnsafeStore(
            f"cache directory owned by another user: {path} (a group-shared one "
            "needs a cache_storage_mode with group write)"
        )

    def _dir(self, sub: str = "") -> str:
        """``.fsfast`` or a directory in it, checked and made if missing."""
        chain = self._chains.get(sub)
        if chain is None:
            index = os.path.join(self.root, INDEX)
            chain = (index, os.path.join(index, sub)) if sub else (index,)
            self._chains[sub] = chain
        for path in chain:
            try:
                st = os.lstat(path)
            except FileNotFoundError:
                self._make_root()
                self._make_dir(path, self._dir_mode)
                st = os.lstat(path)
            if _is_link(st) or not stat.S_ISDIR(st.st_mode):
                raise UnsafeStore(f"not a directory of the cache's own: {path}")
            self._check_owner(path, st)
        return path

    # -- paths and files -----------------------------------------------------

    def data_path(self, name: str) -> str:
        """Where the whole file called ``name`` is published."""
        return os.path.join(self.root, check_name(name))

    def entry(self, identity: str, path: str, name: str | None = None) -> Entry:
        """The entry for ``path`` of the target ``identity``; ``name`` is a
        mapper's choice."""
        name = data_name(identity, path) if name is None else check_name(name)
        return Entry(name, identity, path)

    def _record_path(self, name: str) -> str:
        return self._dir("entries") + os.sep + check_name(name)

    def block_path(self, name: str, generation: int) -> str:
        """The block file of one generation of the entry ``name``."""
        return f"{self._dir('blocks')}{os.sep}{check_name(name)}.{generation:d}"

    def _new_temp(self, prefix: str = "") -> str:
        return os.path.join(self._dir("tmp"), prefix + secrets.token_hex(16))

    def _write_new(self, data: bytes, prefix: str = "") -> str:
        """A new temporary file holding ``data``."""
        temp = self._new_temp(prefix)
        fd = _open_file(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL)
        try:
            try:
                _set_mode(fd, self._file_mode)
                view = memoryview(data)
                while view:
                    view = view[os.write(fd, view) :]
            finally:
                os.close(fd)
        except BaseException:
            _discard(temp)
            raise
        return temp

    def _open_lock(self, path: str) -> int:
        for _ in range(100):
            try:
                return _open_file(path, os.O_RDWR)
            except FileNotFoundError:
                pass
            try:
                fd = _open_file(path, os.O_RDWR | os.O_CREAT | os.O_EXCL)
            except FileExistsError:
                continue
            _set_mode(fd, self._file_mode)
            return fd
        raise OSError(errno.EAGAIN, "a lock file keeps disappearing", path)

    def _retry_busy(self, call: Callable[[], None]) -> None:
        """Windows refuses to remove or replace a file that is open; wait for
        a reader of it, within the lock timeout."""
        deadline = time.monotonic() + self.lock_timeout
        while True:
            try:
                return call()
            except PermissionError:
                if sys.platform != "win32" or time.monotonic() > deadline:
                    raise
                time.sleep(0.005)

    # -- lookup --------------------------------------------------------------

    def record(self, entry: Entry) -> Record | None:
        """The record of ``entry``, or None."""
        try:
            record = _read_record(self._record_path(entry.name))
        except OSError:
            return None
        if record is None or (record.identity, record.path) != (
            entry.identity,
            entry.path,
        ):
            return None
        return record

    def lookup(self, entry: Entry) -> Hit | None:
        """The published file of ``entry``, opened and checked, or None (R3).

        No lock is taken and nothing is written.
        """
        return self.open_whole(entry, self.record(entry))

    def open_whole(self, entry: Entry, record: Record | None) -> Hit | None:
        """:meth:`lookup` for a record that has been read."""
        if record is None or record.kind != "whole":
            return None
        try:
            file = _open_data(self.data_path(entry.name))
        except OSError:
            return None
        if _data_stat(os.fstat(file.fileno())) != record.data:
            file.close()
            return None
        if self.max_size is not None:
            self._used(entry.name)
        return Hit(file, record)

    def _used(self, name: str) -> None:
        """Mark the entry as used: its record's modification time."""
        path = self._record_path(name)
        with contextlib.suppress(OSError):
            if time.time() - os.lstat(path).st_mtime >= _TOUCH:
                os.utime(path)

    def from_layers(
        self, entry: Entry, accept: Accept | None = None, blocks: bool = False
    ) -> Hit | None:
        """The first layer's file of ``entry`` that ``accept`` takes, unless
        the path was dropped."""
        for layer in self.layers:
            hit = layer.open(entry, blocks)
            if hit is None:
                continue
            if not self.was_dropped(entry.path) and (
                accept is None or accept(hit.record)
            ):
                return hit
            hit.file.close()
        return None

    def find(
        self, entry: Entry, accept: Accept | None = None, blocks: bool = False
    ) -> Hit | None:
        """A layer's file of ``entry``, else this directory's."""
        if self.layers:
            hit = self.from_layers(entry, accept, blocks)
            if hit is not None:
                return hit
        hit = self.lookup(entry)
        if hit is not None and accept is not None and not accept(hit.record):
            hit.file.close()
            return None
        return hit

    def open_blocks(
        self, entry: Entry, record: Record | None, writable: bool = True
    ) -> BinaryIO | None:
        """The block file of the block record of ``entry``, checked, or None.

        With ``writable`` it is opened for writing too, where the file system
        allows that; without it, it is a builtin file object whose ``name`` is
        its path. Its modification time is not checked: filling a block changes
        it.
        """
        if record is None or record.kind != "block":
            return None
        try:
            path = self.block_path(entry.name, record.generation)
            file = _open_writable(path) if writable else _open_data(path)
        except OSError:
            return None
        st = os.fstat(file.fileno())
        if (st.st_ino, st.st_size) != (record.data.ino, record.size):
            file.close()
            return None
        if self.max_size is not None:
            self._used(entry.name)
        return file

    def create_blocks(self, name: str, size: int) -> tuple[int, BinaryIO]:
        """A new generation for ``name``: its number and its empty, sparse
        block file of ``size`` bytes. No record names it yet."""
        generation = secrets.randbits(62)
        path = self.block_path(name, generation)
        fd = _open_file(path, os.O_RDWR | os.O_CREAT | os.O_EXCL)
        _crash_point("block-file-made")
        try:
            _set_mode(fd, self._file_mode)
            os.ftruncate(fd, size)
        except BaseException:
            os.close(fd)
            _discard(path)
            raise
        return generation, os.fdopen(fd, "r+b", buffering=0)

    def store_blocks(
        self, file: BinaryIO, runs: Iterable[tuple[int, bytes]], durable: bool
    ) -> None:
        """Write ``(offset, data)`` into a block file, flushed if asked."""
        for offset, data in runs:
            _write_at(file, offset, data)
        _crash_point("block-stored")
        # A failed flush may lose bytes later, so what was written is not used.
        if durable:
            os.fsync(file.fileno())
        _crash_point("block-flushed")

    def publish_blocks(
        self, lock: FileLock, record: Record, name: str, epoch: int | None
    ) -> bool:
        """Make ``record`` the record of the entry ``name`` (R4, R8); False if
        it was not, because something was dropped since ``epoch`` was read, the
        block file is no longer there, or the store could not be written.

        The caller holds the entry's lock and has stored the blocks.
        """
        if not lock.held:
            raise RuntimeError("publishing needs the entry's lock")
        if epoch is None:
            return False
        record_path = self._record_path(name)
        temp = None
        try:
            with self._epoch_locked(shared=True):
                if self.epoch() != epoch:
                    return False
                path = self.block_path(name, record.generation)
                if os.lstat(path).st_ino != record.data.ino:
                    return False
                raw = encode_record(record)
                # One that could not be read back would lose every block.
                if len(raw) > MAX_RECORD:
                    return False
                if self.foreign and name != data_name(record.identity, record.path):
                    self._mark("used", name)
                temp = self._write_new(raw)
                old = _peek(record_path)
                self._retry_busy(lambda: os.replace(temp, record_path))
                _crash_point("blocks-recorded")
                # Without a record, a file at the name is not known to be ours.
                if old is not None:
                    self._discard_data(name, old, keep=record.generation)
        except UnsafeStore:
            raise
        except OSError:
            return False
        finally:
            if temp is not None:
                _discard(temp)
        self._account(_size(record) - (_size(old) if old else 0))
        return True

    def _data_file(self, name: str, record: Record) -> str | None:
        """The path of the data that ``record`` describes, if the file there is
        the store's: the very file of the record, or one under a name that only
        this store derives from the record's target and path."""
        if record.kind == "block":
            return self.block_path(name, record.generation)
        path = self.data_path(name)
        try:
            st = os.lstat(path)
        except OSError:
            return None
        ours = stat.S_ISREG(st.st_mode) and (
            name == data_name(record.identity, record.path)
            or _data_stat(st) == record.data
        )
        return path if ours else None

    def _discard_data(
        self, name: str, record: Record | None, keep: int | None = None
    ) -> None:
        """Remove the data of the entry that ``record`` described, unless it is
        of the generation ``keep``. Without a record nothing is known to be
        ours."""
        if record is None or (record.kind == "block" and record.generation == keep):
            return
        path = self._data_file(name, record)
        if path is not None:
            _discard(path)

    # -- locks and the drop counter ------------------------------------------

    def lock(self, name: str) -> FileLock:
        """The lock of the entry called ``name``."""
        check_name(name)
        return FileLock(lambda: self._open_lock(os.path.join(self._dir("locks"), name)))

    def _epoch_lock(self, file: str = "epoch.lock") -> FileLock:
        return FileLock(lambda: self._open_lock(os.path.join(self._dir(), file)))

    @contextlib.contextmanager
    def _epoch_locked(self, shared: bool) -> Iterator[None]:
        # Everyone passes "turn" first and a drop keeps it while it waits, so
        # that a stream of publishers cannot keep a drop out.
        turn, epoch = self._epoch_lock("turn.lock"), self._epoch_lock()
        deadline = time.monotonic() + self.lock_timeout
        if not turn.acquire(self.lock_timeout):
            raise LockTimeout("the cache directory stayed locked")
        try:
            if not epoch.acquire(max(0.0, deadline - time.monotonic()), shared):
                raise LockTimeout("the cache directory stayed locked")
            if shared:
                turn.release()
            try:
                yield
            finally:
                epoch.release()
        finally:
            turn.release()

    def epoch(self) -> int | None:
        """The drop counter, which a fill reads at its start; None if it
        cannot be read, and then nothing is published."""
        path = os.path.join(self._dir(), "epoch")
        try:
            with _open_data(path) as f:
                value = f.read(64)
        except FileNotFoundError:
            return 0
        except OSError:
            return None
        return int(value) if value.isdigit() else None

    def _raise_epoch(self) -> int:
        # At least the clock, so that a counter that was lost does not repeat.
        value = max((self.epoch() or 0) + 1, time.time_ns())
        temp = self._write_new(str(value).encode("ascii"))
        path = os.path.join(self._dir(), "epoch")
        try:
            self._retry_busy(lambda: os.replace(temp, path))
        finally:
            _discard(temp)
        return value

    # -- publish -------------------------------------------------------------

    def _settle(self, temp: str, fetched: Fetched) -> os.stat_result:
        """Check, protect and flush a fetched temporary file."""
        fd = _open_file(temp, os.O_RDWR)
        try:
            st = os.fstat(fd)
            if fetched.size is not None and st.st_size != fetched.size:
                raise OSError(
                    errno.EIO,
                    f"fetched {st.st_size} bytes of a file of {fetched.size} bytes",
                )
            _set_mode(fd, self._file_mode)
            _crash_point("temp-written")
            # A failed flush may lose bytes later, so it fails the fill.
            if self.durable:
                os.fsync(fd)
            _crash_point("flushed")
            return os.fstat(fd)
        finally:
            os.close(fd)

    def publish(
        self,
        lock: FileLock,
        entry: Entry,
        temp: str,
        epoch: int | None,
        fetched: Fetched,
    ) -> Hit | None:
        """Make ``temp`` the file of ``entry`` (R2, R8).

        The caller holds the entry's ``lock`` and read ``epoch`` before it
        asked the target anything. None means nothing was published and
        ``temp`` is still there: something was dropped since, or the store
        could not be written.
        """
        if not lock.held:
            raise RuntimeError("publishing needs the entry's lock")
        data = self.data_path(entry.name)
        record_path = self._record_path(entry.name)
        st = self._settle(temp, fetched)
        if epoch is None:
            return None
        record = Record(
            identity=entry.identity,
            path=entry.path,
            kind="whole",
            size=fetched.size,
            token=fetched.token,
            created=time.time(),
            data=_data_stat(st),
        )
        record_temp = None
        published = False
        try:
            with self._epoch_locked(shared=True):
                if self.epoch() != epoch:
                    return None
                if self.foreign and entry.name != data_name(entry.identity, entry.path):
                    self._mark("used", entry.name)
                record_temp = self._write_new(encode_record(record))
                old = _peek(record_path)
                # Before the data changes: an old record must never be left
                # beside new data.
                self._retry_busy(lambda: _unlink(record_path))
                _crash_point("record-removed")
                os.replace(temp, data)
                _crash_point("data-renamed")
                try:
                    self._retry_busy(lambda: os.replace(record_temp, record_path))
                except OSError:
                    with contextlib.suppress(OSError):
                        os.replace(data, temp)
                    raise
                published = True
                _crash_point("record-written")
                if old is not None and old.kind == "block":
                    self._discard_data(entry.name, old)
                # Opened while no drop can run.
                file = _open_data(data)
        except UnsafeStore:
            raise
        except OSError:
            # Once published, ``temp`` is gone and there is no copy to fall
            # back to.
            if published:
                raise
            return None
        finally:
            if record_temp is not None:
                _discard(record_temp)
        self._account(_size(record) - (_size(old) if old else 0))
        return Hit(file, record)

    # -- fill ----------------------------------------------------------------

    def _try_lock(self, lock: FileLock, timeout: float) -> bool:
        try:
            return lock.acquire(timeout)
        except UnsafeStore:
            raise
        except OSError:
            # No lock file can be made or used: go on without sharing.
            return False

    def _private(self, temp: str) -> Hit:
        return Hit(_PrivateCopy(_open_data(temp).detach()), None, private=True)

    def fetch_private(self, fetch: Fetch) -> Hit:
        """A private copy, for what has no entry to be published as."""
        return self._fill_locked(None, None, fetch)

    def _fill_locked(
        self, lock: FileLock | None, entry: Entry | None, fetch: Fetch
    ) -> Hit:
        epoch = self.epoch()
        temp = self._new_temp()
        try:
            fetched = fetch(temp)
            if lock is None:
                self._settle(temp, fetched)
            else:
                hit = self.publish(lock, entry, temp, epoch, fetched)
                if hit is not None:
                    return hit
            return self._private(temp)
        except BaseException:
            _discard(temp)
            raise

    def fill(
        self,
        entry: Entry,
        fetch: Fetch,
        accept: Accept | None = None,
        timeout: float | None = None,
    ) -> Hit:
        """The file of ``entry``, fetched by one caller at a time (R7).

        ``fetch(temp)`` writes the file to ``temp``; ask the target for the
        token there too. ``accept(record)`` refuses a published file that is
        stale. A caller that does not get the lock within ``timeout`` (the
        store's ``lock_timeout`` without it) gets a private copy.
        """
        hit = self.find(entry, accept)
        if hit is not None:
            return hit
        lock = self.lock(entry.name)
        if not self._try_lock(lock, self.lock_timeout if timeout is None else timeout):
            return self._fill_locked(None, entry, fetch)
        try:
            hit = self.find(entry, accept)
            return hit if hit is not None else self._fill_locked(lock, entry, fetch)
        finally:
            lock.release()

    def fill_many(
        self,
        entries: Sequence[Entry],
        fetch_many: FetchMany,
        use: Callable[[int, Hit | BaseException], T],
        accept: Accept | None = None,
        timeout: float | None = None,
    ) -> list[T]:
        """:meth:`fill` for a batch; returns what ``use(index, hit)`` gave.

        ``fetch_many([(index, temp), ...])`` returns for each a
        :class:`Fetched` or the exception that entry failed with. That, or the
        error of storing it, goes to ``use`` in the hit's place. The entries whose locks are free are taken
        in name order without waiting, fetched together and released; then the
        others are waited for one at a time, so batches cannot deadlock (R7).
        Each file is handed to ``use`` as soon as it is ready, so a large
        batch does not hold every file open.
        """
        results: list[Any] = [None] * len(entries)
        missing = []
        for i, entry in enumerate(entries):
            hit = self.find(entry, accept)
            if hit is None:
                missing.append(i)
            else:
                results[i] = use(i, hit)
        missing.sort(key=lambda i: entries[i].name)
        later: list[int] = []
        for at in range(0, len(missing), BATCH_LOCKS):
            chunk = missing[at : at + BATCH_LOCKS]
            self._fill_free(entries, chunk, fetch_many, use, accept, results, later)
        for i in later:

            def fetch(temp: str, i: int = i) -> Fetched:
                (got,) = fetch_many([(i, temp)])
                if isinstance(got, BaseException):
                    raise _FetchFailed(got)
                return got

            try:
                hit: Hit | BaseException = self.fill(entries[i], fetch, accept, timeout)
            except _FetchFailed as e:
                hit = e.error
            except OSError as e:
                hit = e
            results[i] = use(i, hit)
        return results

    def _fill_free(
        self,
        entries: Sequence[Entry],
        chunk: list[int],
        fetch_many: FetchMany,
        use: Callable[[int, Hit | BaseException], T],
        accept: Accept | None,
        results: list[Any],
        later: list[int],
    ) -> None:
        """Fetch together those of ``chunk`` whose locks are free; the indexes
        of the others are added to ``later``."""
        # A name twice in one chunk fails its second, non-blocking, attempt and
        # so waits its turn.
        locks: dict[str, FileLock] = {}
        wanted: list[tuple[int, str]] = []
        try:
            for i in chunk:
                name = entries[i].name
                lock = self.lock(name)
                if not self._try_lock(lock, 0):
                    later.append(i)
                    continue
                locks[name] = lock
                hit = self.find(entries[i], accept)
                if hit is None:
                    wanted.append((i, self._new_temp()))
                else:
                    lock.release()
                    results[i] = use(i, hit)
            if not wanted:
                return
            epoch = self.epoch()
            got = fetch_many(list(wanted))
            for (i, temp), fetched in zip(wanted, got, strict=True):
                entry = entries[i]
                lock = locks[entry.name]
                hit: Hit | BaseException | None
                if isinstance(fetched, BaseException):
                    _discard(temp)
                    hit = fetched
                else:
                    try:
                        hit = self.publish(lock, entry, temp, epoch, fetched)
                        if hit is None:
                            hit = self._private(temp)
                    except OSError as e:
                        _discard(temp)
                        hit = e
                lock.release()
                results[i] = use(i, hit)
        except BaseException:
            # Published files have left their temporary names already.
            for _, temp in wanted:
                _discard(temp)
            raise
        finally:
            for lock in locks.values():
                lock.release()

    # -- drop ----------------------------------------------------------------

    def drop(
        self,
        names: Iterable[str] = (),
        trees: Iterable[str] = (),
        prefixes: Iterable[str] = (),
        dropped_files: Iterable[str] = (),
        dropped_trees: Iterable[str] = (),
    ) -> tuple[int | None, int]:
        """Remove entries (R8): by data name, by directory path (the path and
        all below it) and by literal path prefix.

        ``dropped_files`` and ``dropped_trees`` are paths that are recorded as
        dropped, so that :meth:`open_foreign` never serves them again.

        Fills that are running publish nothing afterwards. Raises if the
        directory cannot be locked or an entry cannot be removed, so that a
        caller does not go on to change the target. With ``durable`` what was
        removed also stays removed after a power loss.

        Returns the drop counter as it was found and as it was left: a caller
        that drops twice knows from them whether anyone else dropped between.
        """
        names = [check_name(name) for name in names]
        trees = [tree.rstrip("/") for tree in trees]
        prefixes = tuple(prefixes)
        with self._epoch_locked(shared=False):
            marking = self.foreign or self._exists("", "layered")
            found = self.epoch()
            try:
                left = self._raise_epoch()
                raised = True
            except UnsafeStore:
                raise
            except OSError:
                # A full disk: removing makes room, then try again.
                raised = False
            _crash_point("epoch-raised")
            removed = [self._remove(name) for name in names]
            if trees or prefixes:
                removed += self._scan(trees, prefixes)
            if self.durable and any(removed):
                self._flush_dir("entries")
                if self.foreign:
                    self._flush_dir("dropped")
            # After the removals, which make room on a full disk.
            marks = []
            if marking:
                marks += [_mark_name("f", path) for path in dropped_files]
                marks += [_mark_name("t", t.rstrip("/")) for t in dropped_trees]
            new = [self._mark("dropped", mark, flush=False) for mark in marks]
            if self.durable and any(new):
                self._flush_dir("dropped")
            if not raised:
                left = self._raise_epoch()
        return found, left

    # -- eviction and clearing -------------------------------------------------

    def _mark_removed(self, record: Record | None) -> None:
        """In a directory with another cache's files: what was here is not
        replaced by the older file that the other one left."""
        if self.foreign and record is not None:
            self._mark("dropped", _mark_name("r", record.path), flush=False)

    def _take(self, name: str, wanted: Callable[[os.stat_result, Any], bool]) -> bool:
        """Remove an entry that is not wanted any more, under its lock: False if
        it is being filled, ``wanted`` says no, or its data cannot be removed."""
        lock = self.lock(name)
        if not self._try_lock(lock, 0):
            return False
        try:
            # No drop can come between, so that a record may be put back.
            with self._epoch_locked(shared=True):
                record_path = self._record_path(name)
                st = os.lstat(record_path)
                if not stat.S_ISREG(st.st_mode):
                    return False
                record = _peek(record_path)
                if not wanted(st, record):
                    return False
                self._mark_removed(record)
                self._retry_busy(lambda: _unlink(record_path))
                data = None if record is None else self._data_file(name, record)
                if data is not None:
                    try:
                        _unlink(data)
                    except OSError:
                        # Windows, while it is open: it stays an entry.
                        temp = self._write_new(encode_record(record))
                        os.replace(temp, record_path)
                        return False
        except UnsafeStore:
            raise
        except OSError:
            return False
        finally:
            lock.release()
        return True

    def _records(self) -> Iterator[tuple[str, os.stat_result, Record | None]]:
        entries = self._dir("entries")
        # The directory was checked once; not again for each of its files.
        for name in _names(entries):
            try:
                path = os.path.join(entries, check_name(name))
                st = os.lstat(path)
                if stat.S_ISREG(st.st_mode):
                    yield name, st, _peek(path)
            except (UnsafeName, OSError):
                continue

    def _flush_removals(self) -> None:
        if self.durable:
            self._flush_dir("entries")
            if self.foreign:
                self._flush_dir("dropped")

    def clear(self) -> None:
        """Remove every entry, and what was left over. Fills that are running
        publish nothing. Files that are not the store's stay, as do the marks,
        the lock files and ``failed/``."""
        self.drop(trees=[""])
        self._sweep()

    def expire(self, age: float | None) -> None:
        """Remove the entries made more than ``age`` seconds ago (none for
        None), and what was left over."""
        removed = False
        if age is not None:

            def expired(st: os.stat_result, record: Record | None) -> bool:
                return record is not None and time.time() - record.created > age

            for name, st, record in self._records():
                if expired(st, record):
                    removed |= self._take(name, expired)
        if removed:
            self._flush_removals()
        self._sweep()

    def _account(self, added: int, force: bool = False) -> None:
        """Add to the bytes used, and evict if that makes too many. The figure
        in ``usage`` is only a hint: it is counted again from the records when
        it is over the limit, missing, damaged or old, or with ``force``.
        Nothing here fails a fill."""
        if self.max_size is None:
            return
        try:
            # The file is its own lock, and rewritten in place: a rename over
            # it would make ext4 write it out each time.
            lock = self._epoch_lock("usage")
            if not lock.acquire(0 if _on_loop() else self.lock_timeout):
                return
            try:
                fd = lock.fileno()
                os.lseek(fd, 0, os.SEEK_SET)
                state = None if force else _parse_usage(os.read(fd, 128))
                if state is not None:
                    total, counted, again = state
                    total = max(0, total + added)
                    now = time.time()
                    current = now - _RESCAN < counted <= now
                    if current and (total <= self.max_size or now < again):
                        state = total, counted, again
                    else:
                        state = None
                total, counted, again = self._evict() if state is None else state
                # Not rounded up past now, nor "again" down to before it.
                line = f"{total} {int(counted)} {math.ceil(again)}".encode("ascii")
                os.lseek(fd, 0, os.SEEK_SET)
                os.ftruncate(fd, os.write(fd, line))
            finally:
                lock.release()
        except OSError:
            logger.warning("the cache could not be kept within max_size", exc_info=True)

    def _evict(self) -> tuple[int, float, float]:
        """Count what is used; over ``max_size``, remove the least recently used
        entries down to 90 percent. Entries in use or being filled stay."""
        now = time.time()
        entries = [
            (st.st_mtime, name, 0 if record is None else _size(record), st.st_ino)
            for name, st, record in self._records()
        ]
        total = sum(entry[2] for entry in entries)
        again = 0.0
        if total > self.max_size:
            removed = False
            for used, name, size, ino in sorted(entries):
                if total <= self.max_size * 9 // 10:
                    break
                if now - used < _KEEP:
                    # All that follow are later still.
                    again = used + _KEEP if not again else min(again, used + _KEEP)
                    break

                def untouched(
                    st: os.stat_result, _: Any, seen: tuple = (used, ino)
                ) -> bool:
                    return (st.st_mtime, st.st_ino) == seen

                if self._take(name, untouched):
                    total -= size
                    removed = True
                else:
                    again = now + 1
            if removed:
                self._flush_removals()
        self._sweep()
        return total, now, again

    def _sweep(self) -> None:
        """Remove what a process that died left behind, once nobody can be
        writing it."""
        self._sweep_temps()
        self._sweep_blocks()
        for name in _names(self.root):
            if not _HALF_MADE.fullmatch(name):
                continue
            path = os.path.join(self.root, name)
            try:
                st = os.lstat(path)
                if not stat.S_ISDIR(st.st_mode) or _is_link(st):
                    continue
                if time.time() - st.st_mtime < _LEFTOVER_AGE:
                    continue
                if os.listdir(path) == ["foreign"]:
                    os.unlink(os.path.join(path, "foreign"))
                os.rmdir(path)
            except OSError:
                continue

    def _sweep_temps(self) -> None:
        """Old temporary files. A writer's may stay unchanged for any time, so
        it goes only if the writer's lock is free."""
        folder = self._dir("tmp")
        temps = [(n, _TEMP.fullmatch(n)) for n in _names(folder)]
        temps = [(n, m.group(1)) for n, m in temps if m]
        free: dict[str, bool] = {}
        kept: set[str] = set()
        for name, token in temps:
            path = os.path.join(folder, name)
            if _last_change(path) is None:
                kept.add(token)
                continue
            if token is None:
                self._discard_orphan(path)
            elif not free.setdefault(token, self._writer_gone(token)):
                continue
            _discard(path)
        # A dead writer's own lock file: nobody else ever takes it.
        locks = self._dir("locks")
        for name in _names(locks):
            token = name.removeprefix(_WRITER_LOCK)
            if token == name or token in kept:
                continue
            path = os.path.join(locks, name)
            if _last_change(path) is not None and self._writer_gone(token):
                _discard(path)

    def _writer_gone(self, token: str) -> bool:
        path = os.path.join(self._dir("locks"), _WRITER_LOCK + token)
        lock = FileLock(lambda: _open_file(path, os.O_RDWR))
        if not self._try_lock(lock, 0):
            return False
        lock.release()
        return True

    def _discard_orphan(self, temp: str) -> None:
        """If ``temp`` is the record of a publish that was killed, remove the
        data file that no record names and that it shows to be the store's: the
        new data, or the old under a name of the store's own."""
        record = _peek(temp)
        if record is None or record.kind != "whole":
            return
        for name in _names(self.root):
            try:
                path = self._data_file(name, record)
                if path is None:
                    continue
                lock = self.lock(name)
                if not self._try_lock(lock, 0):
                    continue
                try:
                    if not os.path.lexists(self._record_path(name)):
                        _discard(path)
                finally:
                    lock.release()
            except (UnsafeName, OSError):
                continue

    def _sweep_blocks(self) -> None:
        """Block files that no record names. One is made, and recorded, under
        its entry's lock, so it goes only while that lock is held here."""
        folder = self._dir("blocks")
        for file in _names(folder):
            name, _, generation = file.rpartition(".")
            if not (generation.isascii() and generation.isdigit()):
                continue
            try:
                record_path = self._record_path(name)
                record = _peek(record_path)
                if record is not None and str(record.generation) == generation:
                    continue
                path = os.path.join(folder, file)
                if not stat.S_ISREG(os.lstat(path).st_mode):
                    continue
                lock = self.lock(name)
                if not self._try_lock(lock, 0):
                    continue
                try:
                    record = _peek(record_path)
                    if record is None or str(record.generation) != generation:
                        _discard(path)
                finally:
                    lock.release()
            except (UnsafeName, OSError):
                continue

    # -- what may be served of another cache's files --------------------------

    def _mark(self, sub: str, name: str, flush: bool = True) -> bool:
        """Make the empty file ``sub/name``; False if it was there."""
        path = os.path.join(self._dir(sub), name)
        try:
            fd = _open_file(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL)
        except FileExistsError:
            return False
        try:
            _set_mode(fd, self._file_mode)
        finally:
            os.close(fd)
        if flush and self.durable:
            self._flush_dir(sub)
        return True

    def _exists(self, sub: str, name: str) -> bool:
        """Whether something is at ``.fsfast/sub/name``; true if that cannot be
        told, so that doubt refuses."""
        try:
            os.lstat(os.path.join(self._dir(sub), name))
        except FileNotFoundError:
            return False
        except UnsafeStore:
            raise
        except OSError:
            return True
        return True

    def was_dropped(self, path: str) -> bool:
        """Whether ``path``, or a directory above it, was dropped."""
        if self._exists("dropped", _mark_name("f", path)):
            return True
        tree = path.rstrip("/")
        while True:
            if self._exists("dropped", _mark_name("t", tree)):
                return True
            if not tree:
                return False
            tree = tree.rpartition("/")[0]

    def open_foreign(
        self, name: str, entry: Entry, layer: Layer | None = None
    ) -> BinaryIO | None:
        """The file ``name`` that no store wrote, here or in ``layer``, to serve
        for ``entry`` on the user's word; None if it may not be.

        Refused: everything unless the directory is ``foreign``, a path dropped
        or removed through the cache, an entry that has a record here, and a
        name under which a store has ever published.
        """
        if not (self.foreign if layer is None else layer.foreign):
            return None
        try:
            check_name(name)
        except UnsafeName:
            return None
        path = os.path.join(self.root if layer is None else layer.root, name)
        if layer is not None:
            marks = [("entries", entry.name), ("entries", name), ("used", name)]
            marks += [("dropped", _mark_name(k, entry.path)) for k in "fr"]
            tree = entry.path.rstrip("/")
            while tree:
                marks.append(("dropped", _mark_name("t", tree)))
                tree = tree.rpartition("/")[0]
            if any(layer.has_mark(*mark) for mark in marks):
                return None
        if (
            self._exists("entries", entry.name)
            or self._exists("entries", name)
            or self._exists("used", name)
            or self.was_dropped(entry.path)
            or self._exists("dropped", _mark_name("r", entry.path))
        ):
            return None
        try:
            return _open_data(path)
        except OSError:
            return None

    def failed_dir(self) -> str:
        """The directory for data that could not be uploaded."""
        return self._dir("failed")

    def new_temp(self) -> str:
        """A new empty file of the store's own, for data on its way out. It is
        never removed while this process lives."""
        key = os.getpid(), self.root
        held = _writers.get(key)
        if held is None or not held[1].held:
            token = secrets.token_hex(16)
            path = os.path.join(self._dir("locks"), _WRITER_LOCK + token)
            lock = FileLock(lambda: self._open_lock(path))
            lock.acquire(self.lock_timeout)
            held = _writers[key] = token, lock
        return self._write_new(b"", f"w{held[0]}.")

    def _flush_dir(self, sub: str) -> None:
        # Windows has no way to flush a directory.
        if sys.platform == "win32":
            return
        fd = os.open(self._dir(sub), os.O_RDONLY | os.O_DIRECTORY | _NOFOLLOW)
        try:
            os.fsync(fd)
        except OSError as e:
            # Some file systems cannot either.
            if e.errno not in (errno.EINVAL, errno.ENOTSUP):
                raise
        finally:
            os.close(fd)

    def _scan(self, trees: list[str], prefixes: tuple[str, ...]) -> list[bool]:
        def matches(path: str) -> bool:
            return path.startswith(prefixes) or any(
                not tree or path == tree or path.startswith(tree + "/")
                for tree in trees
            )

        removed = []
        for name in os.listdir(self._dir("entries")):
            try:
                check_name(name)
            except UnsafeName:
                continue
            try:
                record = _read_record(self._record_path(name))
            except FileNotFoundError:
                continue
            except OSError:
                record = None
            # What cannot be read might match.
            if record is None or matches(record.path):
                removed.append(self._remove(name))
        return removed

    def _remove(self, name: str) -> bool:
        """Remove an entry; False if there was none."""
        record_path = self._record_path(name)
        try:
            st = os.lstat(record_path)
        except FileNotFoundError:
            # Without a record the data file is not known to be ours.
            return False
        if stat.S_ISDIR(st.st_mode):
            return False
        record = _peek(record_path)
        with contextlib.suppress(OSError):
            self._mark_removed(record)
        self._retry_busy(lambda: _unlink(record_path))
        _crash_point("record-dropped")
        # Without its record it is not served, so failing here only costs space.
        self._discard_data(name, record)
        _crash_point("data-dropped")
        return True


# ---------------------------------------------------------------------------
# Target identity (7.3).


@dataclass(frozen=True)
class Identity:
    """Whose files an entry holds. A private identity is this instance's own:
    nothing under it is shared or reused."""

    digest: str
    private: bool = False


# Options that change no file's content.
_RUNTIME_OPTIONS = {
    "asynchronous",
    "batch_size",
    "listings_expiry_time",
    "loop",
    "max_paths",
    "skip_instance_cache",
    "use_listings_cache",
}
_PRINCIPALS = {
    "access_key",
    "access_key_id",
    "account",
    "account_name",
    "aws_access_key_id",
    "client_id",
    "user",
    "username",
}
_SECRET_NAMES = {
    "acct",
    "auth",
    "client_keys",
    "pass",
    "pkey",
    "proxy_auth",
    "pw",
    "pwd",
    "sas",
    "session",
}
_SECRET_PARTS = (
    "account_key",
    "api_key",
    "apikey",
    "authorization",
    "bearer",
    "cookie",
    "credential",
    "headers",
    "jwt",
    "passphrase",
    "passwd",
    "password",
    "private_key",
    "secret",
    "signature",
    "token",
)
_SIGNED_QUERY = {
    "access_token",
    "sig",
    "signature",
    "token",
    "x-amz-security-token",
    "x-amz-signature",
    "x-goog-signature",
}
_S3 = {"s3", "s3a"}
_AZURE = {"abfs", "abfss", "adl", "az"}
_GOOGLE = {"gcs", "gs"}


class _Unknown(Exception):
    """Why a target cannot be identified; names options, never values."""


class _Description:
    """One filesystem's options, without what must not be written."""

    def __init__(self, fs: AbstractFileSystem, named: bool) -> None:
        # With a cache_namespace the user says whose cache it is: what cannot
        # be identified is then left out instead of making it private.
        self.named = named
        cls = type(fs)
        protocols = (cls.protocol,) if isinstance(cls.protocol, str) else cls.protocol
        self.protocols = set(protocols)
        self.protocol = protocols[0]
        self.principal = False
        self.secret: str | None = None
        options = dict(_positional(cls, fs.storage_args))
        options.update(fs.storage_options)
        self.has_secret_option = any("secret" in key.lower() for key in options)
        self.value: dict[str, Any] = {
            "protocol": self.protocol,
            "options": self._mapping(options),
        }
        if self.protocol == "abstract":
            self.value["class"] = f"{cls.__module__}.{cls.__qualname__}"
        self.value["environment"] = self._environment()
        if options.get("global_store") is False and "memory" in self.protocols:
            self._unknown("global_store=False keeps files in one instance")
        if self.secret and not self.principal:
            self._unknown(f"{self.secret} is the only credential")

    def _unknown(self, why: str) -> None:
        if not self.named:
            raise _Unknown(why)

    def _environment(self) -> dict[str, str]:
        env = os.environ
        read: list[str] = []
        if self.protocols & _S3:
            read = ["AWS_PROFILE", "AWS_ACCESS_KEY_ID"]
            read += [k for k in env if k.startswith("AWS_ENDPOINT_URL")]
            self.principal |= "AWS_ACCESS_KEY_ID" in env
        elif self.protocols & _AZURE:
            read = ["AZURE_STORAGE_ACCOUNT_NAME"]
            self.principal |= "AZURE_STORAGE_ACCOUNT_NAME" in env
            for name in (
                "AZURE_STORAGE_CONNECTION_STRING",
                "AZURE_STORAGE_SAS_TOKEN",
            ):
                if name in env:
                    self.secret = self.secret or name
        elif self.protocols & _GOOGLE:
            read = ["GOOGLE_APPLICATION_CREDENTIALS"]
        return {k: env[k] for k in read if k in env}

    def _mapping(self, mapping: dict[Any, Any]) -> dict[str, Any]:
        result = {}
        for key, value in mapping.items():
            if not isinstance(key, str):
                self._unknown("an option has a key that is not a str")
                continue
            if key in _RUNTIME_OPTIONS or value is None:
                continue
            name = key.lower().replace("-", "_")
            if name == "connection_string":
                self._unknown("connection_string")
            elif name == "key":
                # An access key id where it goes with a secret key; an unknown
                # target's lone "key" may itself be the secret.
                if self.protocols & _S3 or self.has_secret_option:
                    self.principal = True
                    result[key] = self._value(key, value)
                else:
                    self.secret = key
            elif name == "token" and value == "anon":
                result[key] = value
            elif name in _SECRET_NAMES or any(p in name for p in _SECRET_PARTS):
                self.secret = key
            else:
                self.principal |= name in _PRINCIPALS
                result[key] = self._value(key, value)
        return result

    def _value(self, key: str, value: Any) -> Any:
        """``value`` in a form that is the same in every process."""
        kind = type(value)
        if value is None or kind in (bool, int):
            return value
        if kind is str:
            return self._string(key, value)
        if kind is float and math.isfinite(value):
            return value
        if kind is bytes:
            return ["bytes", value.hex()]
        if kind in (list, tuple):
            return [self._value(key, v) for v in value]
        if kind in (set, frozenset):
            return sorted((self._value(key, v) for v in value), key=json.dumps)
        if kind is dict:
            return self._mapping(value)
        if isinstance(value, AbstractFileSystem):
            return _Description(value, self.named).value
        if isinstance(value, os.PathLike):
            return self._string(key, os.fsdecode(value))
        self._unknown(f"{key} has no stable form")
        return None

    def _string(self, key: str, value: str) -> str:
        """A URL without its password; a signed one identifies nothing."""
        if "://" not in value:
            return value
        try:
            url = urlsplit(value)
            signed = any(k.lower() in _SIGNED_QUERY for k, _ in parse_qsl(url.query))
        except ValueError:
            self._unknown(f"{key} is not a URL that can be read")
            return ""
        if signed:
            self._unknown(f"{key} is a signed URL")
            return url._replace(netloc=url.netloc.rpartition("@")[2], query="").geturl()
        userinfo, at, host = url.netloc.rpartition("@")
        if not at:
            return value
        user, colon, _ = userinfo.partition(":")
        if colon:
            self.secret = self.secret or key
        self.principal |= bool(user)
        return url._replace(netloc=f"{user}@{host}").geturl()


def _positional(cls: type, args: tuple[Any, ...]) -> dict[str, Any]:
    """The parameter names of the positional arguments, so that a password is
    recognised however it was passed."""
    if not args:
        return {}
    try:
        signature = inspect.signature(cls.__init__)
        bound = signature.bind_partial(None, *args).arguments
        parameters = signature.parameters
        first = next(iter(parameters))
        if any(parameters[n].kind == inspect.Parameter.VAR_POSITIONAL for n in bound):
            raise TypeError
    except (TypeError, ValueError):
        return {"positional_arguments": object()}
    return {name: value for name, value in bound.items() if name != first}


def identity(fs: AbstractFileSystem, namespace: str = "") -> Identity:
    """The identity of the target ``fs``: a hash of its protocol,
    ``cache_namespace``, non-secret options and account-selecting environment.

    Secrets are not part of it. A target that cannot be identified, and has no
    namespace, gets a private identity and a warning. Not seen: settings read
    from profile files, and two principals under one ambient role.
    """
    try:
        described = _Description(fs, bool(namespace)).value
    except (_Unknown, RecursionError) as why:
        reason = str(why) if isinstance(why, _Unknown) else "options nest too deeply"
        warnings.warn(
            f"the cache of this {type(fs).__name__} is private to this instance "
            f"({reason}); pass cache_namespace to say whose files it holds",
            UserWarning,
            stacklevel=2,
        )
        return Identity(secrets.token_hex(32), private=True)
    material = json.dumps([described, namespace], sort_keys=True)
    return Identity(hashlib.sha256(material.encode("ascii")).hexdigest())
