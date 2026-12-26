"""fsfast's ``simplecache``, ``filecache`` and ``blockcache``: subclasses of
fsspec's caches over :mod:`fsfast._cache_store` (docs/phases/cache-plan.md).

Reads, fills, ``cat``/``cat_ranges``, writes and invalidation are this
module's. A file opened for writing is a private temporary file, holding the
target's current content where the mode keeps it, which is uploaded on close or
commit. ``simplecache`` then publishes it as the entry; ``filecache`` only drops
the entry. A file whose upload fails is kept in ``.fsfast/failed``.

``blockcache`` opens the target's own file and swaps its read cache (see
:mod:`fsfast._cached_blocks`); a complete entry is opened as a local file. Its
writes go to the target and drop the entry.

``max_size`` bounds the writable directory, and of a list of cache directories
all but the last are read-only layers that are asked first.

:func:`fsfast.install` registers the classes with fsspec.
"""

from __future__ import annotations

import asyncio
import contextlib
import contextvars
import errno
import hashlib
import inspect
import json
import logging
import os
import re
import shutil
import tempfile
import time
import weakref
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor, wait
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from glob import has_magic
from typing import Any, ClassVar, NamedTuple

from fsspec.asyn import _run_coros_in_chunks, sync
from fsspec.callbacks import DEFAULT_CALLBACK
from fsspec.compression import compr
from fsspec.implementations import cached as _fsspec
from fsspec.spec import AbstractFileSystem
from fsspec.transaction import Transaction
from fsspec.utils import infer_compression

from . import _file
from ._base import FsfastFileSystem
from ._cache_store import (
    Entry,
    Fetched,
    Hit,
    Record,
    Store,
    UnsafeName,
    _discard,
    _open_data,
    identity,
    release_writer,
)
from ._cached_blocks import BlockCache, block_set, is_complete
from ._core import PreconditionFailed

__all__ = [
    "CachingFileSystem",
    "SimpleCacheFileSystem",
    "WholeFileCacheFileSystem",
]

logger = logging.getLogger("fsfast.cached")

#: ``info`` keys that follow a file's content, by the target's protocol.
_TOKEN_KEYS = {
    "s3": "ETag",
    "s3a": "ETag",
    "gs": "generation",
    "gcs": "generation",
    "abfs": "etag",
    "abfss": "etag",
    "az": "etag",
    "adl": "etag",
}
#: And those that only ``blockcache`` needs, which compares a token before it
#: adds blocks: ``ukey`` there is constant (http), or changes with a read,
#: since ``info`` holds the access time (smb, sftp).
_BLOCK_TOKEN_KEYS = {"http": "ETag", "smb": "mtime", "sftp": "mtime"}
#: What starts the token of an HTTP file that has no ETag.
_BY_DATE = "Last-Modified: "
#: ``info`` keys of the modification time.
_MTIME_KEYS = ("mtime", "Last-Modified", "LastModified", "last_modified", "modified")
#: Seconds within which a file can change twice under one time in full seconds.
_TICK = 2
_MONTHS = [
    *("jan", "feb", "mar", "apr", "may", "jun"),
    *("jul", "aug", "sep", "oct", "nov", "dec"),
]
#: The keys by which fsfast's open files are pinned to a version.
_PIN_KEYS = {**_TOKEN_KEYS, "http": "ETag"}
#: ``ukey`` implementations that hash ``info``, which is already at hand.
_UKEY_OF_INFO = (AbstractFileSystem.ukey, FsfastFileSystem.ukey)
#: Keywords of a read that change no byte of what is read.
_BUFFERING = {
    "autocommit",
    "batch_size",
    "block_size",
    "cache_options",
    "cache_type",
    "callback",
    "fill_cache",
    "maxdepth",
    "size",
}
# Seconds between two looks at whether a loop that is waited for still exists.
_LOOP_CHECK = 1.0
# The largest fsspec index that is read.
_MAX_INDEX = 256 * 2**20


# ---------------------------------------------------------------------------
# Threads: waiting for a lock and disk work never happen on an event loop.

_executor: ThreadPoolExecutor | None = None


def _pool() -> ThreadPoolExecutor:
    # Not the loop's default executor: a target's coroutine may need that one
    # while these threads wait for it.
    global _executor
    if _executor is None:
        _executor = ThreadPoolExecutor(32, thread_name_prefix="fsfast-cache")
    return _executor


def _forget_pool() -> None:
    global _executor
    _executor = None


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_forget_pool)


async def _in_thread(call: Callable[..., Any], *args: Any) -> Any:
    context = contextvars.copy_context()
    return await asyncio.get_running_loop().run_in_executor(
        _pool(), context.run, call, *args
    )


def _lock_wait() -> float | None:
    """How long to wait for another fill: not at all on a thread that runs an
    event loop, which may be what the other fill needs."""
    return None if asyncio._get_running_loop() is None else 0


# ---------------------------------------------------------------------------
# The target, as called from a plain thread.


class _Target:
    """``fs`` for one operation. ``loop`` is the awaiting loop, which is where
    the coroutines of an ``asynchronous=True`` target have to run."""

    def __init__(self, fs: AbstractFileSystem, loop: Any = None) -> None:
        self.fs = fs
        self.loop = loop if getattr(fs, "asynchronous", False) else None

    def _run(self, make: Callable[[], Any]) -> Any:
        if self.loop is not None:
            coroutine = make()
            try:
                future = asyncio.run_coroutine_threadsafe(coroutine, self.loop)
            except RuntimeError:
                coroutine.close()
                raise
            # A loop that is closed never runs what it was handed last.
            while not wait([future], _LOOP_CHECK).done:
                if self.loop.is_closed():
                    coroutine.close()
                    raise RuntimeError("the event loop was closed")
            return future.result()
        return sync(self.fs.loop, make)

    def _concurrent(self) -> bool:
        if not self.fs.async_impl:
            return False
        if self.loop is not None:
            return True
        return not getattr(self.fs, "asynchronous", False) and (
            asyncio._get_running_loop() is None
        )

    def info(self, path: str) -> dict[str, Any]:
        """A fresh ``info``, not one from the target's listing cache."""
        self.fs.invalidate_cache(path)
        if self.loop is not None:
            return self._run(lambda: self.fs._info(path))
        return self.fs.info(path)

    def download(self, path: str, local: str, **kwargs: Any) -> None:
        if self.loop is not None:
            self._run(lambda: self.fs._get_file(path, local, **kwargs))
        else:
            self.fs.get_file(path, local, **kwargs)

    def _each(
        self, calls: list[tuple], one: Callable, many: str, nofiles: bool
    ) -> list:
        """The result or the exception of each call; concurrent on an async
        target."""
        if len(calls) > 1 and self._concurrent():

            async def gather() -> list:
                method = getattr(self.fs, many)
                return await _run_coros_in_chunks(
                    [method(*args) for args in calls],
                    batch_size=self.fs.batch_size,
                    return_exceptions=True,
                    nofiles=nofiles,
                )

            return self._run(gather)
        results = []
        for args in calls:
            try:
                results.append(one(*args))
            except Exception as e:  # noqa: BLE001 - handed to the caller
                results.append(e)
        return results

    def infos(self, paths: list[str]) -> list[Any]:
        if len(paths) > 1 and self._concurrent():
            for path in paths:
                self.fs.invalidate_cache(path)
        return self._each([(p,) for p in paths], self.info, "_info", True)

    def downloads(self, pairs: list[tuple[str, str]]) -> list[Any]:
        return self._each(pairs, self.download, "_get_file", False)


# ---------------------------------------------------------------------------
# What a change through the cache drops.


class _Drop(NamedTuple):
    files: list[str]
    trees: list[str]
    prefixes: list[str]


class _Changes:
    """Collects the paths that one mutating call changes."""

    def __init__(self, strip: Callable[[str], str]) -> None:
        self.strip = strip
        self.drop = _Drop([], [], [])

    def file(self, path: Any) -> None:
        self.drop.files.append(self.strip(path))

    def removed(self, paths: Any, recursive: bool = False) -> None:
        for path in paths if isinstance(paths, list) else [paths]:
            path = self.strip(path)
            self.drop.files.append(path)
            if has_magic(path):
                at = min(path.find(c) for c in "*?[" if c in path)
                self.drop.prefixes.append(path[:at])
            elif recursive:
                self.drop.trees.append(path)

    def written(self, source: Any, dest: Any, recursive: bool = False) -> None:
        """The destination of a copy. ``dest`` may be a directory, which only
        the target knows."""
        if isinstance(dest, list):
            for path in dest:
                self.file(path)
                if recursive:
                    self.drop.trees.append(self.strip(path))
            return
        dest = self.strip(dest)
        self.drop.files.append(dest)
        single = not isinstance(source, list)
        source = os.fsdecode(source).replace(os.sep, "/") if single else ""
        if single and not recursive and not has_magic(source):
            name = source.rstrip("/").rpartition("/")[2]
            self.drop.files.append(f"{dest.rstrip('/')}/{name}" if dest else name)
        else:
            self.drop.trees.append(dest)


def _arg(args: tuple, kwargs: dict, at: int, name: str, default: Any = None) -> Any:
    if len(args) > at:
        return args[at]
    return kwargs.get(name, default)


def _removes(name: str, recursive_at: int | None = 1) -> Callable:
    def plan(changes: _Changes, args: tuple, kwargs: dict) -> None:
        recursive = recursive_at is not None and _arg(
            args, kwargs, recursive_at, "recursive", False
        )
        changes.removed(_arg(args, kwargs, 0, name), bool(recursive))

    return plan


def _moves(changes: _Changes, args: tuple, kwargs: dict) -> None:
    # A file system with directories moves one also without "recursive", and
    # only it knows which paths are directories.
    source = _arg(args, kwargs, 0, "path1")
    changes.removed(source, True)
    changes.written(source, _arg(args, kwargs, 1, "path2"), True)


def _copies(source: str, dest: str) -> Callable:
    def plan(changes: _Changes, args: tuple, kwargs: dict) -> None:
        changes.written(
            _arg(args, kwargs, 0, source),
            _arg(args, kwargs, 1, dest),
            bool(_arg(args, kwargs, 2, "recursive", False)),
        )

    return plan


def _second(name: str) -> Callable:
    def plan(changes: _Changes, args: tuple, kwargs: dict) -> None:
        changes.file(_arg(args, kwargs, 1, name))

    return plan


def _first(changes: _Changes, args: tuple, kwargs: dict) -> None:
    changes.file(_arg(args, kwargs, 0, "path"))


def _pipes(changes: _Changes, args: tuple, kwargs: dict) -> None:
    path = _arg(args, kwargs, 0, "path")
    for one in path if isinstance(path, dict) else [path]:
        changes.file(one)


#: Every method of a target that changes files, and what it changes. A name is
#: there on the cache only if the target has it.
_PLANS: dict[str, Callable] = {
    "rm": _removes("path"),
    "_rm": _removes("path"),
    "delete": _removes("path"),
    "rm_file": _removes("path", None),
    "_rm_file": _removes("path", None),
    "bulk_delete": _removes("pathlist", None),
    "_bulk_delete": _removes("pathlist", None),
    "mv": _moves,
    "_mv": _moves,
    "move": _moves,
    "rename": _moves,
    "mv_file": _moves,
    "_mv_file": _moves,
    "cp": _copies("path1", "path2"),
    "copy": _copies("path1", "path2"),
    "_copy": _copies("path1", "path2"),
    "cp_file": _second("path2"),
    "_cp_file": _second("path2"),
    "symlink": _second("path2"),
    "link": _second("path2"),
    "put": _copies("lpath", "rpath"),
    "_put": _copies("lpath", "rpath"),
    "upload": _copies("lpath", "rpath"),
    "put_file": _second("rpath"),
    "_put_file": _second("rpath"),
    "pipe": _pipes,
    "_pipe": _pipes,
    "pipe_file": _first,
    "_pipe_file": _first,
    "write_bytes": _first,
    "_write_bytes": _first,
    "write_text": _first,
    "touch": _first,
    "_touch": _first,
    "merge": _first,
    "_merge": _first,
}
#: Writes that a transaction defers: they go through this cache's ``open``.
_DEFERRED = {"pipe", "pipe_file", "write_bytes", "write_text", "touch"}


# ---------------------------------------------------------------------------
# Writing.


class _Upload(_fsspec.LocalTempFile):
    """fsspec's local file that is uploaded on close or commit, in the store's
    private temporary directory: removed once uploaded, moved to where it is
    kept if that fails."""

    #: Set once the data has been uploaded, kept or discarded.
    done = False
    #: Set by pickling, on the original and on the copy.
    pickled = False
    #: Unpickled: the local file is the original's.
    copied = False
    #: The files that fsspec closes one by one after this one, or not at all if
    #: this one fails.
    batch: tuple[_Upload, ...] = ()

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self._owner = os.getpid()

    @property
    def borrowed(self) -> bool:
        """The local file is another object's, or another process's, which
        removes or moves it."""
        return self.copied or os.getpid() != self._owner

    @property
    def shared(self) -> bool:
        """Someone else may still be writing the file, so it is not
        published."""
        return self.pickled or self.borrowed

    def close(self) -> None:
        if self.closed:
            return
        try:
            # Its user may have closed the handle that "with" gave.
            self.fh.close()
            self.size = os.path.getsize(self.fn)
        except BaseException as e:
            # What did not reach the file is lost: it is never uploaded.
            self.fs._keep_all([self], e)
            raise
        self.closed = True
        if self.autocommit:
            self.commit()

    def tell(self) -> int:
        # simplecache's ls and info ask a closed file of a transaction, too.
        return self.size if self.closed else self.fh.tell()

    def commit(self) -> None:
        self.fs._commit([self])

    def discard(self) -> None:
        self.closed = True
        with contextlib.suppress(OSError):
            self.fh.close()
        if not self.done:
            self.done = True
            if not self.borrowed:
                _discard(self.fn)

    def __reduce__(self) -> tuple:
        # As fsspec's, the copy goes on where this one is.
        position = self.tell()
        if not self.closed:
            self.fh.flush()
        self.pickled = True
        mode = "r+b" if "b" in self.mode else "r+"
        state = (self.fs, self.path, self.fn, mode, self.autocommit, position)
        return _reopen, (*state, self.kwargs)


def _reopen(
    fs: Any,
    path: str,
    fn: str,
    mode: str,
    autocommit: bool,
    position: int,
    kwargs: dict,
) -> _Upload:
    file = _Upload(fs, path, fn, mode, autocommit, position, **kwargs)
    file.pickled = file.copied = True
    return file


class _Transaction(Transaction):
    """Commits its files with one ``put``."""

    def complete(self, commit: bool = True) -> None:
        files = list(self.files)
        try:
            if commit:
                self.fs._commit(files)
            else:
                for file in files:
                    file.discard()
        finally:
            self.files.clear()
            self.fs._intrans = False
            self.fs._transaction = None
            self.fs = None


# ---------------------------------------------------------------------------
# Small helpers.


def _remove_tempdir(path: str, owner: int) -> None:
    # A forked child that exits leaves its parent's directory.
    if os.getpid() == owner:
        release_writer(path)
        shutil.rmtree(path, ignore_errors=True)


def _read_slice(file: Any, start: int | None, end: int | None) -> bytes:
    """``file``'s bytes ``[start:end]``."""
    if start is None and end is None:
        return file.read()
    # A target's file says its size; a local one is asked.
    size = getattr(file, "size", None)
    if size is None:
        size = os.fstat(file.fileno()).st_size
    start, stop, _ = slice(start, end).indices(size)
    file.seek(start)
    return file.read(max(0, stop - start))


def _closing(file: Any, start: int | None, end: int | None) -> bytes:
    with file:
        return _read_slice(file, start, end)


def _is_fsspec_index(value: Any) -> bool:
    return type(value) is dict and all(type(v) is dict for v in value.values())


class _WholeFileCache:
    """What ``simplecache`` and ``filecache`` share. It stands before fsspec's
    class in the order of bases, so that these methods are the ones that run.
    """

    local_file = True
    #: Whether a layer's block entries, if complete, are served.
    _blocks_of_layers = False
    mirror_sync_methods = False
    transaction_type = _Transaction
    _own: ClassVar[frozenset[str]] = frozenset()

    def __init__(
        self,
        target_protocol: str | None = None,
        cache_storage: Any = "TMP",
        cache_check: Any = 10,
        check_files: bool = False,
        expiry_time: Any = 604800,
        target_options: dict | None = None,
        fs: AbstractFileSystem | None = None,
        same_names: bool | None = None,
        compression: str | None = None,
        cache_mapper: Any = None,
        cache_storage_mode: int | None = None,
        *,
        max_size: int | None = None,
        cache_namespace: str = "",
        durable: bool = True,
        trust_existing: bool = False,
        **kwargs: Any,
    ) -> None:
        layers: list[str] = []
        if isinstance(cache_storage, (list, tuple)):
            if not cache_storage:
                raise ValueError("cache_storage needs at least one directory")
            *layers, cache_storage = map(os.fspath, cache_storage)
        self._remove_temporary = None
        if cache_storage == "TMP":
            cache_storage = tempfile.mkdtemp(prefix="fsfast-cache-")
            self._remove_temporary = weakref.finalize(
                self, _remove_tempdir, cache_storage, os.getpid()
            )
        cache_storage = os.fspath(cache_storage)
        # First, so that it is the store that creates the directory.
        self._store = Store(
            cache_storage,
            mode=cache_storage_mode,
            durable=durable,
            max_size=max_size,
            layers=layers,
        )
        self._mapped = bool(same_names) or cache_mapper is not None
        self._trust = trust_existing
        self._index: dict[str, tuple[tuple, dict | None]] = {}
        super().__init__(
            target_protocol=target_protocol,
            cache_storage=cache_storage,
            cache_check=cache_check,
            check_files=check_files,
            expiry_time=expiry_time,
            target_options=target_options,
            fs=fs,
            same_names=same_names,
            compression=compression,
            cache_mapper=cache_mapper,
            cache_storage_mode=cache_storage_mode,
            **kwargs,
        )
        # Set afterwards: fsspec's simplecache creates every directory it gets.
        self.storage = [layer.root for layer in self._store.layers] + self.storage
        self._identity = identity(self.fs, cache_namespace).digest

    def __getattribute__(self, item: str) -> Any:
        # fsspec's class takes only a fixed list of names from itself and asks
        # the target for all others. Instance attributes come first, as there,
        # and are what a hit asks for most.
        attributes = object.__getattribute__(self, "__dict__")
        if item in attributes:
            return attributes[item]
        if item in type(self)._own:
            return object.__getattribute__(self, item)
        if item in _PLANS and "fs" in attributes:
            return object.__getattribute__(self, "_mutator")(item)
        return _fsspec.CachingFileSystem.__getattribute__(self, item)

    # -- entries -------------------------------------------------------------

    def _entry(self, path: str) -> Entry:
        """Raises UnsafeName if a mapper's name cannot be an entry."""
        name = self._mapper(path) if self._mapped else None
        return self._store.entry(self._identity, path, name)

    def _protocol(self) -> str:
        protocol = self.fs.protocol
        return protocol if isinstance(protocol, str) else protocol[0]

    def _token(self, path: str, info: dict[str, Any]) -> str:
        key = _TOKEN_KEYS.get(self._protocol())
        if key is not None and info.get(key) is not None:
            return str(info[key])
        if type(self.fs).ukey in _UKEY_OF_INFO:
            return hashlib.sha256(str(info).encode()).hexdigest()
        return str(self.fs.ukey(path))

    def _acceptance(self, tokens: dict[str, str], target: _Target) -> Callable:
        """Whether a record may still be served; ``tokens`` holds the target's
        current ones, asked for once."""

        def accept(record: Record) -> bool:
            if self.expiry and time.time() - record.created > self.expiry:
                return False
            if not self.check_files:
                return True
            if record.token is None:
                return False
            if record.path not in tokens:
                info = target.info(record.path)
                tokens[record.path] = self._token(record.path, info)
            return record.token == tokens[record.path]

        return accept

    def _codec(self, path: str) -> str | None:
        if self.compression == "infer":
            return infer_compression(path)
        return self.compression

    def _fetched(self, path: str, info: dict[str, Any]) -> Fetched:
        """What a download of ``path`` must give, from its ``info``."""
        if info.get("type") == "directory":
            raise IsADirectoryError(f"is a directory: {path!r}")
        size = info.get("size")
        if type(size) is not int or size < 0 or self._codec(path):
            size = None
        return Fetched(size=size, token=self._token(path, info))

    def _download(self, path: str, temp: str, target: _Target, **kwargs: Any) -> None:
        codec = self._codec(path)
        if codec is None:
            target.download(path, temp, **kwargs)
            return
        with self.fs.open(path, "rb", **kwargs) as raw, open(temp, "wb") as out:
            shutil.copyfileobj(compr[codec](raw, mode="rb"), out, 2**20)

    def _private(self, path: str, target: _Target, kwargs: dict) -> Hit:
        """A copy for one reader: for keywords that may select other content,
        and for names that no entry can have."""

        def fetch(temp: str) -> Fetched:
            self._download(path, temp, target, **kwargs)
            return Fetched()

        return self._store.fetch_private(fetch)

    # -- files fsspec left ---------------------------------------------------

    def _fsspec_index(self, root: str) -> dict | None:
        """fsspec's index of the directory ``root``; empty if there is none,
        None if it cannot be read."""
        path = os.path.join(root, "cache")
        try:
            st = os.lstat(path)
        except FileNotFoundError:
            return {}
        except OSError:
            return None
        key = (st.st_ino, st.st_size, st.st_mtime_ns)
        if root not in self._index or self._index[root][0] != key:
            value = None
            try:
                with _open_data(path) as f:
                    raw = f.read(_MAX_INDEX + 1)
                if len(raw) <= _MAX_INDEX:
                    value = json.loads(raw.decode("utf-8"))
            except (OSError, ValueError, RecursionError):
                pass
            self._index[root] = key, value if _is_fsspec_index(value) else None
        return self._index[root][1]

    def _fsspec_name(self, path: str, root: str) -> tuple[str, float | None] | None:
        """The file fsspec would hold ``path`` in, and when it says it was
        made; None if its index says the file is not complete."""
        index = self._fsspec_index(root)
        if index is None:
            return None
        detail = index.get(path)
        if detail is None:
            return self._mapper(path), None
        name, made = detail.get("fn"), detail.get("time")
        if detail.get("blocks") is not True or type(name) is not str:
            return None
        # A name that two paths share holds only one of them.
        if sum(d.get("fn") == name for d in index.values()) > 1:
            return None
        return name, made if type(made) in (int, float) else None

    def _trusted(self, entry: Entry) -> Hit | None:
        """fsspec's file for ``entry``, in a layer or the writable directory,
        served as it is with ``trust_existing``. It has no token, so
        ``check_files`` never accepts it."""
        if not self._trust or self.check_files:
            return None
        for layer in (*self._store.layers, None):
            if layer is None and not self._store.foreign:
                continue
            root = self._store.root if layer is None else layer.root
            found = self._fsspec_name(entry.path, root)
            if found is None:
                continue
            name, made = found
            file = self._store.open_foreign(name, entry, layer)
            if file is None:
                continue
            if made is None:
                made = os.fstat(file.fileno()).st_mtime
            if self.expiry and time.time() - made > self.expiry:
                file.close()
                continue
            return Hit(file, None)
        return None

    def _explain(self, error: BaseException, path: str) -> None:
        """Name ``trust_existing`` where it would have served the file."""
        if self._trust or isinstance(error, FileNotFoundError):
            return
        if not self._store.foreign:
            return
        found = self._fsspec_name(path, self._store.root)
        if found is None:
            return
        if not os.path.lexists(os.path.join(self._store.root, found[0])):
            return
        note = (
            f"the cache directory has a file that fsspec left for {path!r}; "
            "it is served only with trust_existing=True"
        )
        if hasattr(error, "add_note"):
            error.add_note(note)
        else:
            logger.warning(note)

    # -- reading one file ----------------------------------------------------

    def _file(self, path: str, target: _Target) -> Any:
        """The open local file for ``path``, fetched if it has to be."""
        try:
            entry = self._entry(path)
        except UnsafeName:
            return self._private(path, target, {}).file
        accept = hit = None
        if self._store.layers:
            accept = self._acceptance({}, target)
            hit = self._store.from_layers(entry, accept)
            if hit is not None:
                return hit.file
        hit = self._store.lookup(entry)
        if hit is not None:
            if not self.check_files:
                expiry = self.expiry
                if not expiry or time.time() - hit.record.created <= expiry:
                    return hit.file
            accept = accept or self._acceptance({}, target)
            if accept(hit.record):
                return hit.file
            hit.file.close()
        accept = accept or self._acceptance({}, target)
        hit = self._trusted(entry)
        if hit is not None:
            return hit.file

        def fetch(temp: str) -> Fetched:
            fetched = self._fetched(path, target.info(path))
            self._download(path, temp, target)
            return fetched

        try:
            return self._store.fill(entry, fetch, accept, _lock_wait()).file
        except Exception as e:
            self._explain(e, path)
            raise

    def _read_file(self, path: str, target: _Target, kwargs: dict) -> Any:
        extra = {k: v for k, v in kwargs.items() if k not in _BUFFERING}
        if extra:
            return self._private(path, target, extra).file
        return self._file(path, target)

    def _open(self, path: Any, mode: str = "rb", **kwargs: Any) -> Any:
        path = self._strip_protocol(path)
        if mode == "rb":
            file = self._read_file(path, _Target(self.fs), kwargs)
            # As fsspec's filecache, for those who infer from the remote name.
            file.original = path
            return file
        autocommit = kwargs.pop("autocommit", not self._intrans)
        for key in ("block_size", "cache_options"):
            kwargs.pop(key, None)
        file = self._writer(path, mode, autocommit, kwargs)
        self._supersede(path)
        # open() adds to a transaction only modes without "r".
        if self._intrans and "r" in mode:
            self.transaction.files.append(file)
        return file

    # -- writing -------------------------------------------------------------

    def _pending(self, path: str) -> list[_Upload]:
        """The files of the open transaction that will upload ``path``."""
        if not self._intrans:
            return []
        return [f for f in self.transaction.files if f.path == path and not f.done]

    def _writer(self, path: str, mode: str, autocommit: bool, kwargs: dict) -> _Upload:
        # "w+" keeps nothing: opening it truncates.
        keeps = "a" in mode or "r" in mode
        if keeps and self._codec(path):
            raise NotImplementedError(
                f"mode {mode!r} with compression= is not supported: the upload "
                "would not be compressed"
            )
        pending = self._pending(path)
        if "x" in mode and (pending or self._target_info(path) is not None):
            raise FileExistsError(errno.EEXIST, "the file exists", path)
        temp = self._store.new_temp()
        try:
            if keeps:
                self._current(path, temp, pending, "a" in mode)
            # The temporary file is there already, so "x" opens it as "w".
            file = _Upload(
                self,
                path,
                fn=temp,
                mode=mode.replace("x", "w"),
                autocommit=autocommit,
                **kwargs,
            )
        except BaseException:
            _discard(temp)
            raise
        return file

    def _supersede(self, path: str) -> None:
        """Discard what a new file of the transaction replaces. A file that is
        still open stays until the commit, where the last one of a path wins."""
        for old in self._pending(path):
            if old.closed:
                self.transaction.files.remove(old)
                old.discard()

    def _target_info(self, path: str) -> dict[str, Any] | None:
        try:
            return _Target(self.fs).info(path)
        except FileNotFoundError:
            return None

    def _current(
        self, path: str, temp: str, pending: list[_Upload], may_be_missing: bool
    ) -> None:
        """Put into ``temp`` what an append or update starts from: what the
        transaction will upload, else the target's file, never the entry."""
        if pending:
            last = pending[-1]
            if not last.closed:
                last.flush()
            shutil.copyfile(last.fn, temp)
            return
        info = self._target_info(path)
        if info is None:
            if may_be_missing:
                return
            raise FileNotFoundError(errno.ENOENT, "no such file", path)
        size = self._fetched(path, info).size
        _Target(self.fs).download(path, temp)
        # Uploading a part of the file would lose the rest.
        if size is not None and os.path.getsize(temp) != size:
            raise OSError(
                errno.EIO,
                f"downloaded {os.path.getsize(temp)} bytes of a file of {size} bytes",
            )

    def _commit(self, files: list[_Upload]) -> None:
        """Upload ``files`` with one ``put`` (one for each set of keywords),
        dropping their entries before and after. If anything fails, every file
        is kept."""
        files = [f for f in files if not f.done]
        if not files:
            return
        try:
            for file in files:
                if not file.closed:
                    file.autocommit = False
                    file.close()
            latest = list({f.path: f for f in files}.values())
            drop = _Drop([f.path for f in latest], [], [])
            _, before = self._drop(drop)
            try:
                groups: list[tuple[dict, list[_Upload]]] = []
                for file in latest:
                    for kwargs, group in groups:
                        if kwargs == file.kwargs:
                            group.append(file)
                            break
                    else:
                        groups.append((file.kwargs, [file]))
                for kwargs, group in groups:
                    self.fs.put(
                        [f.fn for f in group], [f.path for f in group], **kwargs
                    )
            finally:
                found, left = self._drop(drop)
        except BaseException as e:
            self._keep_all(files + [f for one in files for f in one.batch], e)
            raise
        # Only if nobody else dropped since the first drop, so that no other
        # writer's upload can have followed ours.
        if found == before:
            for file in latest:
                self._publish_written(file, left)
        for file in files:
            file.discard()

    def _publish_written(self, file: _Upload, epoch: int) -> None:
        """Nothing: ``filecache`` fetches what it wrote."""

    def _keep_all(self, files: list[_Upload], error: BaseException) -> None:
        """Move the data of ``files`` to where it stays, and say where."""
        lines = []
        for file in files:
            if file.done:
                continue
            file.done = file.closed = True
            with contextlib.suppress(OSError):
                file.fh.close()
            if self._intrans and file in self.transaction.files:
                self.transaction.files.remove(file)
            file.fn = self._keep(file.fn, file.borrowed)
            lines.append(f"the data written to {file.path!r} is kept in {file.fn}")
        if not lines:
            return
        if len(lines) > 1:
            lines.insert(0, "some of these files may have been uploaded")
        note = "\n".join(lines)
        if hasattr(error, "add_note"):
            error.add_note(note)
        else:
            logger.warning("%s", note)

    def _keep(self, temp: str, copy: bool) -> str:
        """Where the data of ``temp`` now is: in ``failed/``, or in a directory
        of its own if the cache's is temporary."""
        try:
            if self._remove_temporary is None:
                folder = self._store.failed_dir()
            else:
                folder = tempfile.mkdtemp(prefix="fsfast-failed-")
            kept = os.path.join(folder, os.path.basename(temp))
            (shutil.copyfile if copy else shutil.move)(temp, kept)
        except OSError:
            # It stays where it is, so the temporary directory must stay too,
            # and the file takes a name that eviction leaves alone.
            if self._remove_temporary is not None:
                self._remove_temporary.detach()
            if not copy:
                folder, name = os.path.split(temp)
                with contextlib.suppress(OSError):
                    os.rename(temp, os.path.join(folder, f"kept.{name}"))
                    temp = os.path.join(folder, f"kept.{name}")
            return temp
        return kept

    def _cat_one(
        self,
        target: _Target,
        path: Any,
        start: int | None,
        end: int | None,
        kwargs: dict,
    ) -> bytes:
        file = self._read_file(self._strip_protocol(path), target, kwargs)
        return _closing(file, start, end)

    def cat_file(
        self, path: Any, start: int | None = None, end: int | None = None, **kwargs: Any
    ) -> bytes:
        return self._cat_one(_Target(self.fs), path, start, end, kwargs)

    async def _cat_file(
        self, path: Any, start: int | None = None, end: int | None = None, **kwargs: Any
    ) -> bytes:
        target = _Target(self.fs, asyncio.get_running_loop())
        return await _in_thread(self._cat_one, target, path, start, end, kwargs)

    # -- reading many --------------------------------------------------------

    def _many(
        self,
        paths: list[str],
        use: Callable[[str, Any], Any],
        target: _Target,
        kwargs: dict,
    ) -> dict[str, Any]:
        """``use(path, open file)`` or the exception, for each of the distinct
        ``paths``. Metadata and downloads of the misses run together."""
        results: dict[str, Any] = {}

        def one(path: str) -> None:
            try:
                results[path] = use(path, self._read_file(path, target, kwargs))
            except Exception as e:  # noqa: BLE001 - handed to the caller
                results[path] = e

        entries = []
        alone = any(k not in _BUFFERING for k in kwargs)
        for path in paths:
            try:
                if not alone:
                    entries.append(self._entry(path))
                    continue
            except UnsafeName:
                pass
            one(path)
        tokens: dict[str, str] = {}
        if self.check_files:
            held = []
            for entry in entries:
                hit = self._store.find(entry)
                if hit is not None:
                    hit.file.close()
                    held.append(entry.path)
            for path, info in zip(held, target.infos(held)):
                if not isinstance(info, BaseException):
                    tokens[path] = self._token(path, info)
        accept = self._acceptance(tokens, target)
        if self._trust and not self.check_files:
            rest = []
            for entry in entries:
                hit = self._store.find(entry)
                if hit is not None:
                    hit.file.close()
                trusted = None if hit is not None else self._trusted(entry)
                if trusted is None:
                    rest.append(entry)
                else:
                    results[entry.path] = use(entry.path, trusted.file)
            entries = rest

        def fetch_many(wanted: list[tuple[int, str]]) -> list[Any]:
            infos = target.infos([entries[i].path for i, _ in wanted])
            out: list[Any] = []
            for (i, _), info in zip(wanted, infos):
                if not isinstance(info, BaseException):
                    try:
                        info = self._fetched(entries[i].path, info)
                    except Exception as e:  # noqa: BLE001 - this entry's
                        info = e
                out.append(info)
            good = [n for n, g in enumerate(out) if isinstance(g, Fetched)]
            plain = [n for n in good if not self._codec(entries[wanted[n][0]].path)]
            pairs = [(entries[wanted[n][0]].path, wanted[n][1]) for n in plain]
            done = dict(zip(plain, target.downloads(pairs)))
            for n in good:
                if n not in done:
                    try:
                        self._download(entries[wanted[n][0]].path, wanted[n][1], target)
                    except Exception as e:  # noqa: BLE001 - this entry's
                        done[n] = e
                if isinstance(done.get(n), BaseException):
                    out[n] = done[n]
            return out

        def take(i: int, hit: Hit | BaseException) -> Any:
            path = entries[i].path
            if isinstance(hit, BaseException):
                self._explain(hit, path)
                return hit
            return use(path, hit.file)

        got = self._store.fill_many(entries, fetch_many, take, accept, _lock_wait())
        results.update(zip((e.path for e in entries), got))
        return results

    def _cat_paths(
        self,
        target: _Target,
        path: Any,
        paths: list[str],
        on_error: str,
        callback: Any,
        kwargs: dict,
    ) -> Any:
        unique = list(dict.fromkeys(paths))
        got = self._many(unique, lambda _, f: _closing(f, None, None), target, kwargs)
        callback.set_size(len(unique))
        out = {}
        for p in unique:
            value = got[p]
            if isinstance(value, BaseException):
                if on_error == "raise":
                    raise value
                if on_error != "return":
                    continue
            out[p] = value
            callback.relative_update(1)
        if (
            len(paths) > 1
            or isinstance(path, list)
            or paths[0] != self._strip_protocol(path)
        ):
            return out
        value = got[paths[0]]
        if isinstance(value, BaseException) and on_error != "return":
            raise value
        return value

    def cat(
        self,
        path: Any,
        recursive: bool = False,
        on_error: str = "raise",
        callback: Any = DEFAULT_CALLBACK,
        **kwargs: Any,
    ) -> Any:
        paths = self.fs.expand_path(
            path, recursive=recursive, maxdepth=kwargs.get("maxdepth")
        )
        target = _Target(self.fs)
        return self._cat_paths(target, path, paths, on_error, callback, kwargs)

    async def _cat(
        self,
        path: Any,
        recursive: bool = False,
        on_error: str = "raise",
        callback: Any = DEFAULT_CALLBACK,
        **kwargs: Any,
    ) -> Any:
        depth = kwargs.get("maxdepth")
        if getattr(self.fs, "asynchronous", False):
            paths = await self.fs._expand_path(
                path, recursive=recursive, maxdepth=depth
            )
        else:
            paths = await _in_thread(self.fs.expand_path, path, recursive, depth)
        target = _Target(self.fs, asyncio.get_running_loop())
        return await _in_thread(
            self._cat_paths, target, path, paths, on_error, callback, kwargs
        )

    def _ranges(
        self,
        target: _Target,
        paths: list[Any],
        starts: Any,
        ends: Any,
        max_gap: int | None,
        on_error: str,
        kwargs: dict,
    ) -> list[Any]:
        if max_gap is not None:
            raise NotImplementedError
        if not isinstance(paths, list):
            raise TypeError
        if not isinstance(starts, (list, tuple)):
            starts = [starts] * len(paths)
        if not isinstance(ends, (list, tuple)):
            ends = [ends] * len(paths)
        if len(starts) != len(paths) or len(ends) != len(paths):
            raise ValueError
        paths = [self._strip_protocol(p) for p in paths]
        wanted: dict[str, list[int]] = {}
        for i, path in enumerate(paths):
            wanted.setdefault(path, []).append(i)
        out: list[Any] = [None] * len(paths)

        def use(path: str, file: Any) -> None:
            with file:
                for i in wanted[path]:
                    try:
                        file.seek(0)
                        out[i] = _read_slice(file, starts[i], ends[i])
                    except Exception as e:  # noqa: BLE001 - this range's
                        out[i] = e

        for path, error in self._many(list(wanted), use, target, kwargs).items():
            if isinstance(error, BaseException):
                for i in wanted[path]:
                    out[i] = error
        if on_error != "return":
            for value in out:
                if isinstance(value, BaseException):
                    raise value
        return out

    def cat_ranges(
        self,
        paths: list[Any],
        starts: Any,
        ends: Any,
        max_gap: int | None = None,
        on_error: str = "return",
        **kwargs: Any,
    ) -> list[Any]:
        return self._ranges(
            _Target(self.fs), paths, starts, ends, max_gap, on_error, kwargs
        )

    async def _cat_ranges(
        self,
        paths: list[Any],
        starts: Any,
        ends: Any,
        max_gap: int | None = None,
        on_error: str = "return",
        **kwargs: Any,
    ) -> list[Any]:
        target = _Target(self.fs, asyncio.get_running_loop())
        return await _in_thread(
            self._ranges, target, paths, starts, ends, max_gap, on_error, kwargs
        )

    def open_many(self, open_files: Any, **kwargs: Any) -> list[Any]:
        mode = open_files.mode
        if "r" not in mode or "+" in mode:
            paths = [self._strip_protocol(of.path) for of in open_files]
            writers = self._open_writers(paths, mode, kwargs)
            if "r" in mode:
                # Such files are closed, not committed, when the block ends,
                # and by older releases of fsspec only through their OpenFile.
                for of, file in zip(open_files, writers):
                    of.fobjects.append(file)
            return writers
        if self.compression:
            raise NotImplementedError
        paths = [self._strip_protocol(of.path) for of in open_files]
        target = _Target(self.fs)
        got = self._many(
            list(dict.fromkeys(paths)), lambda _, file: file, target, kwargs
        )
        for error in got.values():
            if isinstance(error, BaseException):
                for file in got.values():
                    if not isinstance(file, BaseException):
                        file.close()
                raise error
        # A path given twice is opened twice.
        return [got.pop(path, None) or self._file(path, target) for path in paths]

    def _open_writers(self, paths: list[str], mode: str, kwargs: dict) -> list[_Upload]:
        # A path given twice is one file, as it is for fsspec.
        files: dict[str, _Upload] = {}
        try:
            for path in paths:
                if path not in files:
                    autocommit = not self._intrans
                    files[path] = self._writer(path, mode, autocommit, dict(kwargs))
        except BaseException:
            for file in files.values():
                file.discard()
            raise
        if self._intrans:
            for path in files:
                self._supersede(path)
            self.transaction.files.extend(files.values())
        elif "r" in mode:
            for file in files.values():
                file.batch = tuple(files.values())
        return [files[path] for path in paths]

    def commit_many(self, open_files: Any) -> None:
        """Upload with one ``put`` what was not closed, and so uploaded,
        before; the files of a transaction are left to it."""
        deferred = list(self.transaction.files) if self._intrans else []
        files = []
        for file in dict.fromkeys(open_files):
            if file in deferred:
                file.close()
            elif not file.closed:
                files.append(file)
        self._commit(files)

    async def open_async(self, path: Any, mode: str = "rb", **kwargs: Any) -> Any:
        """The target's own stream; reading does not go through the cache, and
        writing drops the entry when the stream is opened and when it is
        closed."""
        if mode == "rb":
            return await self.fs.open_async(path, mode, **kwargs)
        drop = _Drop([self._strip_protocol(path)], [], [])
        await _in_thread(self._drop, drop)
        try:
            file = await self.fs.open_async(path, mode, **kwargs)
        except BaseException:
            await _in_thread(self._drop, drop)
            raise
        close = file.close

        async def closing() -> None:
            await _in_thread(self._drop, drop)
            try:
                await close()
            finally:
                await _in_thread(self._drop, drop)

        file.close = closing
        return file

    # -- changes -------------------------------------------------------------

    def _drop(self, drop: _Drop) -> tuple[int | None, int] | None:
        """As :meth:`Store.drop`; None if there is nothing to drop."""
        if not any(drop):
            return None
        names = []
        for path in drop.files:
            try:
                names.append(self._entry(path).name)
            except UnsafeName:
                pass
        parents = [prefix.rpartition("/")[0] for prefix in drop.prefixes]
        return self._store.drop(
            names,
            drop.trees,
            drop.prefixes,
            dropped_files=drop.files,
            dropped_trees=drop.trees + parents,
        )

    def _mutator(self, name: str) -> Callable:
        """The target's method ``name``, dropping what it changes before and
        after the call."""
        if name in _DEFERRED and self._intrans:
            return getattr(AbstractFileSystem, name).__get__(self)
        method = getattr(self.fs, name)

        def changed(args: tuple, kwargs: dict) -> _Drop:
            changes = _Changes(self._strip_protocol)
            _PLANS[name](changes, args, kwargs)
            return changes.drop

        if inspect.iscoroutinefunction(method):

            async def call(*args: Any, **kwargs: Any) -> Any:
                drop = changed(args, kwargs)
                await _in_thread(self._drop, drop)
                try:
                    return await method(*args, **kwargs)
                finally:
                    await _in_thread(self._drop, drop)

        else:

            def call(*args: Any, **kwargs: Any) -> Any:
                drop = changed(args, kwargs)
                self._drop(drop)
                try:
                    return method(*args, **kwargs)
                finally:
                    self._drop(drop)

        return call

    # -- the rest of fsspec's surface ----------------------------------------

    def _cached_path(self, path: Any) -> tuple[str, Record | None] | None:
        """The local file that a read of ``path`` would use now, if there is
        one."""
        try:
            entry = self._entry(self._strip_protocol(path))
        except UnsafeName:
            return None
        accept = self._acceptance({}, _Target(self.fs))
        hit = self._store.find(entry, accept, self._blocks_of_layers)
        if hit is not None:
            hit.file.close()
            return hit.file.name, hit.record
        # One that is here and was not accepted is not fsspec's to replace.
        hit = self._trusted(entry)
        if hit is None:
            return None
        hit.file.close()
        return hit.file.name, None

    def hash_name(self, path: str, *args: Any) -> str:
        return self._mapper(path) if self._mapped else self._entry(path).name

    def load_cache(self) -> None:
        """Nothing: each entry's record is read when the entry is."""

    def save_cache(self) -> None:
        """Nothing: each record is written with its entry."""

    def pop_from_cache(self, path: str) -> None:
        self._drop(_Drop([self._strip_protocol(path)], [], []))

    def cache_size(self) -> int:
        self._cache_size = None
        return super().cache_size()

    def clear_cache(self) -> None:
        """Remove the writable directory's entries: only files of the store's
        own."""
        self._store.clear()

    def clear_expired_cache(self, expiry_time: Any = None) -> None:
        """Remove the writable directory's entries that are older than
        ``expiry_time``, by default ``self.expiry``; falsy is never."""
        self._store.expire(expiry_time or self.expiry or None)


class WholeFileCacheFileSystem(_WholeFileCache, _fsspec.WholeFileCacheFileSystem):
    """fsspec's ``filecache`` over fsfast's cache store."""

    def _check_file(self, path: str) -> Any:
        found = self._cached_path(path)
        if found is None:
            return False
        name, record = found
        detail = {
            "original": self._strip_protocol(path),
            "fn": os.path.basename(name),
            "blocks": True,
            "time": record.created if record else os.stat(name).st_mtime,
            "uid": record.token if record else None,
        }
        return detail, name


class SimpleCacheFileSystem(_WholeFileCache, _fsspec.SimpleCacheFileSystem):
    """fsspec's ``simplecache`` over fsfast's cache store. It never asks the
    target whether an entry is current, and entries do not expire."""

    def _check_file(self, path: str) -> str | None:
        found = self._cached_path(path)
        return None if found is None else found[0]

    def clear_expired_cache(self, expiry_time: Any = None) -> None:
        """Remove the writable directory's entries older than ``expiry_time``,
        which entries of this cache otherwise never are."""
        if expiry_time is None:
            raise ValueError("expiry_time must be provided for simplecache")
        if expiry_time < 0:
            raise ValueError("expiry_time must be non-negative")
        self._store.expire(expiry_time)

    def _publish_written(self, file: _Upload, epoch: int | None) -> None:
        """Make the uploaded file the entry, with no token (R9). Nothing here
        may fail a write that the target has."""
        # An entry holds a compressed file decompressed, which this one is not.
        if file.shared or self._codec(file.path):
            return
        try:
            entry = self._entry(file.path)
            lock = self._store.lock(entry.name)
            # Whoever holds it is fetching; that is not waited for.
            if not lock.acquire(0):
                return
            try:
                fetched = Fetched(size=os.path.getsize(file.fn))
                hit = self._store.publish(lock, entry, file.fn, epoch, fetched)
                if hit is not None:
                    hit.file.close()
            finally:
                lock.release()
        except (UnsafeName, OSError):
            logger.debug("not published: %s", file.path, exc_info=True)


class CachingFileSystem(_WholeFileCache, _fsspec.CachingFileSystem):
    """fsspec's ``blockcache`` over fsfast's cache store.

    A read opens the target's own file and swaps its read cache for a
    :class:`~fsfast._cached_blocks.BlockCache`; a complete entry, whole or of
    blocks, is opened as a local file.
    """

    transaction_type = Transaction
    _blocks_of_layers = True

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        if self.compression:
            raise NotImplementedError("compression= with blockcache is not supported")

    @property
    def local_file(self) -> bool:
        return getattr(self.fs, "local_file", False)

    def _token(self, path: str, info: dict[str, Any]) -> str:
        key = _BLOCK_TOKEN_KEYS.get(self._protocol())
        if key is not None and info.get(key) is not None:
            return str(info[key])
        if key == "ETag" and info.get("Last-Modified") is not None:
            return f"{_BY_DATE}{info['Last-Modified']}"
        return super()._token(path, info)

    # -- reading -------------------------------------------------------------

    def _open(self, path: Any, mode: str = "rb", **kwargs: Any) -> Any:
        path = self._strip_protocol(path)
        if mode == "rb":
            return self._read_file(path, _Target(self.fs), kwargs)
        kwargs = {k: v for k, v in kwargs.items() if v is not None}
        return self._write_file(path, mode, kwargs)

    def _file(self, path: str, target: _Target) -> Any:
        return self._read_file(path, target, {})

    def _read_file(
        self,
        path: str,
        target: _Target,
        kwargs: dict,
        info: dict[str, Any] | BaseException | None = None,
        epoch: int | None = None,
    ) -> Any:
        """The open file for ``path``: a local one for a complete entry, else
        the target's with a block cache. ``info`` is the target's, if it has
        just been asked for, and ``epoch`` the drop counter from before."""
        options = {
            k: kwargs[k]
            for k in ("block_size", "cache_options")
            if kwargs.get(k) is not None
        }
        extra = {k: v for k, v in kwargs.items() if k not in _BUFFERING}
        # Such keywords may select other content, and some names can be no entry.
        if not extra:
            with contextlib.suppress(UnsafeName):
                entry = self._entry(path)
                return self._cached_file(entry, target, options, info, epoch)
        return self.fs._open(path, mode="rb", **options, **extra)

    def _cached_file(
        self,
        entry: Entry,
        target: _Target,
        options: dict,
        info: Any,
        epoch: int | None,
    ) -> Any:
        if isinstance(info, BaseException):
            raise info
        store, path = self._store, entry.path
        tokens = {} if info is None else {path: self._token(path, info)}
        accept = self._acceptance(tokens, target)
        if store.layers:
            hit = store.from_layers(entry, accept, blocks=True)
            if hit is not None:
                hit.file.original = path
                return hit.file
        record = store.record(entry)
        if record is not None and not accept(record):
            record = None
        hit = store.open_whole(entry, record)
        if hit is not None:
            hit.file.original = path
            return hit.file
        if record is not None and record.kind == "block" and is_complete(record):
            file = store.open_blocks(entry, record, writable=False)
            if file is not None:
                file.original = path
                return file
        # Before anything is asked: a drop after this is noticed.
        if epoch is None:
            epoch = store.epoch()
        blocks = store.open_blocks(entry, record)
        if blocks is None:
            record = None
            hit = self._trusted(entry)
            if hit is not None:
                hit.file.original = path
                return hit.file
            info = target.info(path) if info is None else info
            fetched = self._fetched(path, info)
        else:
            fetched = Fetched(record.size, record.token)
        if fetched.size is None:
            return self.fs._open(path, mode="rb", **options)
        return self._block_file(entry, fetched, record, blocks, info, epoch, options)

    def _block_file(
        self,
        entry: Entry,
        fetched: Fetched,
        record: Record | None,
        blocks: Any,
        info: dict[str, Any] | None,
        epoch: int | None,
        options: dict,
    ) -> Any:
        """The target's file for ``entry``, reading through its blocks."""
        path, size, token = entry.path, fetched.size, fetched.token
        # A token that is a hash of ``info`` is not a version the backend knows.
        key = _PIN_KEYS.get(self._protocol())
        if (
            not isinstance(self.fs, FsfastFileSystem)
            or _is_hash(token)
            or token.startswith(_BY_DATE)
        ):
            key = None
        # fsfast opens without a request for a version it is told.
        told = (self.fs, path, info, size, token) if key else None
        reset = _file.KNOWN.set(told)
        try:
            file = self.fs._open(
                path, mode="rb", cache_type="none", size=size, **options
            )
        except FileNotFoundError:
            self._drop(_Drop([path], [], []))
            raise
        finally:
            _file.KNOWN.reset(reset)
        seen = file._reader.info().get(key) if key else None
        if file.size != size or (seen is not None and str(seen) != token):
            # It changed: what is open is the target's own file, uncached.
            if blocks is not None:
                blocks.close()
            self._drop(_Drop([path], [], []))
            return file
        if not hasattr(file, "_fetch_range") or not getattr(file, "blocksize", 0):
            raise TypeError(
                "blockcache needs a target whose files are AbstractBufferedFile"
            )

        def read(runs: list[tuple[int, int]]) -> list[bytes]:
            try:
                if isinstance(file, _file.FsfastFile):
                    return file._reader.read_ranges(runs)
                return [file._fetch_range(start, end) for start, end in runs]
            except PreconditionFailed:
                self.fs.invalidate_cache(path)
                cache.forget()
                raise

        def current() -> Fetched:
            return self._fetched(path, _Target(self.fs).info(path))

        # A weak ETag matches no If-Match.
        pinned = seen is not None and not token.startswith("W/")
        cache = BlockCache(
            file.blocksize if record is None else record.block_size,
            store=self._store,
            entry=entry,
            fetched=fetched,
            expiry=self.expiry,
            epoch=epoch,
            pinned=pinned,
            record=pinned or record is not None or not _just_changed(info),
            read=read,
            current=current,
            wait=_lock_wait,
        )
        if record is not None:
            cache.bind(record, blocks)
        elif size == 0:
            cache.keep_empty()
        file.cache = cache
        if not isinstance(file, _file.FsfastFile):
            # Older releases of fsspec do not close a file's cache.
            close = file.close

            def closing() -> None:
                try:
                    close()
                finally:
                    cache.close()

            file.close = closing
        return file

    def _many(
        self,
        paths: list[str],
        use: Callable[[str, Any], Any],
        target: _Target,
        kwargs: dict,
    ) -> dict[str, Any]:
        """As the whole-file caches': metadata is asked for all together. The
        blocks are then fetched file by file, each through its own handle."""
        ask = [p for p in paths if self.check_files or self._cached_path(p) is None]
        epoch = self._store.epoch() if ask else None
        infos = dict(zip(ask, target.infos(ask)))
        results: dict[str, Any] = {}
        for path in paths:
            try:
                file = self._read_file(path, target, kwargs, infos.get(path), epoch)
                results[path] = use(path, file)
            except Exception as e:  # noqa: BLE001 - handed to the caller
                results[path] = e
        return results

    # -- writing -------------------------------------------------------------

    def _write_file(self, path: str, mode: str, kwargs: dict) -> Any:
        """The target's file, dropping the entry when it is opened, closed and
        committed."""
        drop = _Drop([path], [], [])
        self._drop(drop)
        try:
            file = self.fs._open(path, mode=mode, **kwargs)
        except BaseException:
            self._drop(drop)
            raise

        def dropping(method: Callable) -> Callable:
            def call(*args: Any, **kwds: Any) -> Any:
                self._drop(drop)
                try:
                    return method(*args, **kwds)
                finally:
                    self._drop(drop)

            return call

        close = dropping(file.close)
        # Once: a second close changes nothing, and each drop costs the fills
        # that are running.
        file.close = lambda: None if file.closed else close()
        if hasattr(file, "commit"):
            file.commit = dropping(file.commit)
        return file

    def _open_writers(self, paths: list[str], mode: str, kwargs: dict) -> list[Any]:
        return [self.open(path, mode, **kwargs) for path in paths]

    def commit_many(self, open_files: Any) -> None:
        for file in open_files:
            if not file.closed:
                file.close()

    # -- the rest ------------------------------------------------------------

    def _cached_path(self, path: Any) -> tuple[str, Record | None] | None:
        """The local file a read of ``path`` would use now, complete or not."""
        found = super()._cached_path(path)
        if found is not None:
            return found
        try:
            entry = self._entry(self._strip_protocol(path))
        except UnsafeName:
            return None
        record = self._store.record(entry)
        file = self._store.open_blocks(entry, record, writable=False)
        if file is None:
            return None
        file.close()
        if not self._acceptance({}, _Target(self.fs))(record):
            return None
        return self._store.block_path(entry.name, record.generation), record

    def _check_file(self, path: str) -> Any:
        found = self._cached_path(path)
        if found is None:
            return False
        name, record = found
        blocks: Any = True
        if record is not None and record.kind == "block" and not is_complete(record):
            blocks = block_set(record)
        detail = {
            "original": self._strip_protocol(path),
            "fn": os.path.basename(name),
            "blocks": blocks,
            "time": record.created if record else os.stat(name).st_mtime,
            "uid": record.token if record else None,
        }
        return detail, name


def _ftp_just_changed(modify: str, now: float) -> bool:
    """:func:`_just_changed` for FTP's ``modify``: the time of ``MLSD`` (RFC
    3659, 2.3: UTC, ``YYYYMMDDHHMMSS`` and perhaps a fraction), or what
    ``LIST`` printed, ``Dec 26 12:00`` for a recent file."""
    exact = re.fullmatch(r"(\d{14})(?:\.(\d+))?", modify, re.ASCII)
    listed = re.fullmatch(r"([A-Za-z]{3}) +(\d\d?) +(\d\d?):(\d\d)", modify, re.ASCII)
    try:
        if exact:
            if (exact[2] or "").strip("0"):
                return False
            at = datetime.strptime(f"{exact[1]}+0000", "%Y%m%d%H%M%S%z")
            return at.timestamp() > now - _TICK
        if listed:
            month = _MONTHS.index(listed[1].lower()) + 1
            year = datetime.fromtimestamp(now, timezone.utc).year
            for y in (year - 1, year, year + 1):
                at = datetime(
                    y, month, *map(int, listed.groups()[1:]), tzinfo=timezone.utc
                )
                age = now - at.timestamp()
                # In full minutes, in a time zone that is not told: offsets
                # are multiples of a quarter of an hour, at most 14 hours.
                if abs(age) < 15 * 3600 and age % 900 < 60 + _TICK:
                    return True
    except ValueError:
        pass
    return False


def _just_changed(info: dict[str, Any]) -> bool:
    """Whether the file may change again without a new modification time: it
    changed just now, by this machine's clock, and the time is in full
    seconds (in full minutes for ``LIST`` of FTP)."""
    if isinstance(info.get("modify"), str):
        return _ftp_just_changed(info["modify"], time.time())
    value = next((info[k] for k in _MTIME_KEYS if info.get(k) is not None), None)
    if isinstance(value, str):
        try:
            value = parsedate_to_datetime(value)
        except ValueError:
            return False
    if isinstance(value, datetime):
        value = value.timestamp()
    if type(value) not in (int, float) or value % 1:
        return False
    return value > time.time() - _TICK


def _is_hash(token: str) -> bool:
    return len(token) == 64 and not token.strip("0123456789abcdef")


def _own(cls: type) -> frozenset[str]:
    """The names that ``cls`` takes from this module's classes."""
    return frozenset(
        name
        for base in cls.__mro__
        if base.__module__ == __name__
        for name in vars(base)
        if not name.startswith("__")
    )


for _cls in (CachingFileSystem, WholeFileCacheFileSystem, SimpleCacheFileSystem):
    _cls._own = _own(_cls)
del _cls
