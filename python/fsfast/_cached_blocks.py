"""The read cache of one ``blockcache`` file: fsspec's ``MMapCache`` over a
block entry of :mod:`fsfast._cache_store` (docs/phases/cache-plan.md).

Blocks that are present are read from the mapped block file without a lock and
without a request. Missing ones are fetched under the entry's lock, through the
target's own open file, checked against the target's version, written, flushed
and then recorded. A block is marked present only after it is written.
"""

from __future__ import annotations

import contextlib
import errno
import mmap
import os
import time
from collections.abc import Callable, Iterable
from typing import Any, BinaryIO, NamedTuple

from fsspec.caching import BaseCache, MMapCache

from ._cache_store import DataStat, Entry, Fetched, Record, Store, _discard


class StaleEntry(OSError):
    """The file changed on the target while it was open through the cache."""


def block_runs(blocks: Iterable[int]) -> list[tuple[int, int]]:
    """Half-open runs of consecutive block numbers."""
    out: list[tuple[int, int]] = []
    for i in sorted(blocks):
        if out and out[-1][1] == i:
            out[-1] = out[-1][0], i + 1
        else:
            out.append((i, i + 1))
    return out


def block_set(record: Record) -> set[int]:
    return {i for first, stop in record.blocks for i in range(first, stop)}


def is_complete(record: Record) -> bool:
    count = -(-record.size // record.block_size)
    return sum(stop - first for first, stop in record.blocks) == count


class _Held(NamedTuple):
    """The blocks this handle can read locally. Replaced as a whole, so that a
    reader without a lock never pairs one file's set with another's mapping."""

    blocks: set[int]
    view: Any
    blocksize: int


class BlockCache(MMapCache):
    """Belongs to one open file, which holds one version of the target's file:
    that of ``fetched``, its size and token.

    ``read(runs)`` gets byte ranges through that open file, ``current()`` asks
    the target what it holds now, and ``wait()`` is how long to wait for the
    entry's lock. ``pinned`` says that the open file cannot return another
    version's bytes. ``record`` is false if the version cannot be told from the
    next one, so that no later open may use its blocks. ``epoch`` is the store's
    drop counter from before the version was asked for.
    """

    def __init__(
        self,
        blocksize: int,
        *,
        store: Store,
        entry: Entry,
        fetched: Fetched,
        expiry: Any,
        epoch: int | None,
        pinned: bool,
        record: bool,
        read: Callable[[list[tuple[int, int]]], list[bytes]],
        current: Callable[[], Fetched],
        wait: Callable[[], float | None],
    ) -> None:
        # Not MMapCache's: that makes the file at once.
        BaseCache.__init__(self, blocksize, None, fetched.size)
        self._store = store
        self._entry = entry
        self._token = fetched.token
        self._expiry = expiry
        self._epoch = epoch
        self._pinned = pinned
        self._record = record
        self._read = read
        self._current = current
        self._wait = wait
        self._held = _Held(set(), None, blocksize)
        self._file: BinaryIO | None = None
        self._generation: int | None = None
        self._created = time.time()
        self._verified = False
        #: The block file made here, until a record names it.
        self._unrecorded: str | None = None

    @property
    def blocks(self) -> set[int]:
        return self._held.blocks

    def close(self) -> None:
        view, file = self._held.view, self._file
        if view is not None and self.size:
            view.close()
        if file is not None:
            file.close()
        if self._unrecorded is not None:
            _discard(self._unrecorded)

    def bind(self, record: Record, file: BinaryIO) -> None:
        """Use the block file of ``record`` from now on."""
        self._bind(record.generation, file, record.block_size, block_set(record))
        self._created = record.created

    def _bind(
        self, generation: int, file: BinaryIO, blocksize: int, blocks: set[int]
    ) -> None:
        view = b""
        if self.size:
            view = mmap.mmap(file.fileno(), self.size, access=mmap.ACCESS_READ)
        self._file, self._generation = file, generation
        self.blocksize = blocksize
        self._held = _Held(blocks, view, blocksize)

    def _fetch(self, start: int | None, end: int | None) -> bytes:
        start = 0 if start is None else start
        end = self.size if end is None else min(end, self.size)
        if start >= end:
            return b""
        blocks, view, blocksize = self._held
        first, last = start // blocksize, (end - 1) // blocksize
        # Most reads lie in one block, which needs no range.
        if first in blocks and (
            first == last or all(map(blocks.__contains__, range(first + 1, last + 1)))
        ):
            self.hit_count += last - first + 1
            return view[start:end]
        return self._fill(start, end)

    def _matches(self, record: Record) -> bool:
        """Whether ``record`` is of this handle's version and not expired."""
        if (record.token, record.size) != (self._token, self.size):
            return False
        return not self._expiry or time.time() - record.created <= self._expiry

    def _fill(self, start: int, end: int) -> bytes:
        lock = self._store.lock(self._entry.name)
        got = self._store._try_lock(lock, self._timeout())
        try:
            epoch = self._store.epoch()
            record = self._look() if got else None
            blocks, view, blocksize = self._held
            need = range(start // blocksize, (end - 1) // blocksize + 1)
            missing = [i for i in need if i not in blocks]
            self.hit_count += len(need) - len(missing)
            if not missing:
                return view[start:end]
            runs = [
                (a * blocksize, min(b * blocksize, self.size))
                for a, b in block_runs(missing)
            ]
            # R6. The open has just asked, unless anything happened since.
            if self._verified or record is not None or epoch != self._epoch:
                self._check(record)
            data = self._read(runs)
            for (a, b), part in zip(runs, data, strict=True):
                if len(part) != b - a:
                    raise OSError(errno.EIO, f"fetched {len(part)} of {b - a} bytes")
            if not self._pinned:
                self._check(record)
            self._verified = True
            self.miss_count += len(missing)
            self.total_requested_bytes += sum(b - a for a, b in runs)
            out, at = [], start
            for (a, b), part in zip(runs, data):
                if at < a:
                    out.append(view[at:a])
                out.append(part[max(at - a, 0) : end - a])
                at = b
            if at < end:
                out.append(view[at:end])
            if got:
                self._keep(lock, epoch, missing, runs, data)
            return b"".join(out)
        finally:
            lock.release()

    def _timeout(self) -> float:
        timeout = self._wait()
        return self._store.lock_timeout if timeout is None else timeout

    def _look(self) -> Record | None:
        """The entry's record now, and what it has for this handle."""
        record = self._store.record(self._entry)
        recorded = self._generation is not None and self._unrecorded is None
        if recorded and (record is None or record.generation != self._generation):
            # It was replaced or dropped, and must not come back. Its file is
            # gone, except on Windows, which removes no open file: there it goes
            # when this handle is closed.
            self._unrecorded = self._store.block_path(
                self._entry.name, self._generation
            )
            self._record = False
        file = self._store.open_blocks(self._entry, record)
        if file is None:
            return None
        if record.generation == self._generation:
            self._held.blocks.update(block_set(record))
        elif self._generation is None and self._matches(record):
            self.bind(record, file)
            return record
        file.close()
        return record

    def keep_empty(self) -> None:
        """Record an empty file, which never needs a fetch."""
        if not self._record:
            return
        lock = self._store.lock(self._entry.name)
        try:
            if self._store._try_lock(lock, self._timeout()):
                epoch = self._store.epoch()
                if self._look() is None:
                    self._keep(lock, epoch, [], [], [])
        finally:
            lock.release()

    def _keep(
        self,
        lock: Any,
        epoch: int | None,
        missing: list[int],
        runs: list[tuple[int, int]],
        data: list[bytes],
    ) -> None:
        """Store what was fetched and record it. Nothing here fails a read, and
        a generation whose file another one has replaced records nothing."""
        store, name = self._store, self._entry.name
        try:
            if self._generation is None:
                generation, file = store.create_blocks(name, self.size)
                self._unrecorded = store.block_path(name, generation)
                self._bind(generation, file, self.blocksize, set())
            offsets = zip((a for a, _ in runs), data)
            store.store_blocks(self._file, offsets, store.durable)
            blocks = self._held.blocks
            blocks.update(missing)
            if not self._record:
                return
            st = os.fstat(self._file.fileno())
            new = Record(
                identity=self._entry.identity,
                path=self._entry.path,
                kind="block",
                size=self.size,
                token=self._token,
                created=self._created,
                data=DataStat(st.st_ino, st.st_size, st.st_mtime_ns),
                block_size=self.blocksize,
                generation=self._generation,
                blocks=tuple(block_runs(blocks)),
            )
            if store.publish_blocks(lock, new, name, epoch):
                self._unrecorded = None
        except OSError:
            # Disk full or similar: what was fetched is still returned.
            pass

    def _check(self, record: Record | None) -> None:
        """Raise unless the target still holds this handle's version."""
        try:
            now = self._current()
        except FileNotFoundError:
            self.forget(record)
            raise
        if (now.token, now.size) != (self._token, self.size):
            self.forget(record)
            raise StaleEntry(
                getattr(errno, "ESTALE", errno.EIO),
                "the file changed on the target while it was open; open it again",
                self._entry.path,
            )

    def forget(self, record: Record | None = None) -> None:
        """Drop the entry, unless its record is already of another version."""
        if record is None or record.token == self._token:
            with contextlib.suppress(OSError):
                self._store.drop([self._entry.name])
