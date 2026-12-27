"""Parquet reference sets: fsspec's ``LazyReferenceMapper``, with these rules.

* A partition file that does not exist means "no references there". Every
  other failure to fetch or decode one is a ``ReferenceNotReachable``, on
  reads and on writes, so a partition is never written over unless the old one
  was read or does not exist.
* A row with neither ``raw`` nor ``path`` is a missing key, whatever pandas
  puts there. So is a key outside its array's grid.
* ``pyarrow`` if it is installed, else ``fastparquet``; ``engine=`` chooses.
  A set written with either reads the same with either.
* Partitions are written to the mapper's own filesystem, and writing needs no
  kerchunk.
* A partition is loaded once however many callers wait for it, and async
  callers wait without blocking their event loop (:meth:`ParquetMapper.preload`).

Neither pandas nor a Parquet library is imported before a partition is read.
With pyarrow, reading does not import pandas.
"""

from __future__ import annotations

import asyncio
import base64
import io
import json
import math
import operator
import os
import threading
from collections import OrderedDict
from collections.abc import ItemsView, Iterable, Iterator, ValuesView
from concurrent.futures import Future, ThreadPoolExecutor
from contextlib import contextmanager
from contextvars import ContextVar
from importlib.util import find_spec
from typing import Any

from fsspec.core import url_to_fs
from fsspec.implementations import reference as _fsspec
from fsspec.implementations.cached import CachingFileSystem
from fsspec.implementations.reference import (
    LazyReferenceMapper,
    ReferenceNotReachable,
)

#: Most chunks an array of a Parquet set may have for its keys to be listed.
MAX_GRID_SIZE = 100_000_000

_ENGINES = ("pyarrow", "fastparquet")

# Loads that async callers started. The threads are this module's own: a load
# never waits for a thread that a caller waiting for it occupies.
_POOL: ThreadPoolExecutor | None = None
_LOCK = threading.Lock()  # guards every cache and set of loads in flight
_EPOCH = 0  # counts forks: a child does not wait for its parent's loads

# What one call has already loaded, (partitions, field, record) -> the columns,
# None for no file, or the error. So the call asks once per partition, and sees
# one state of it, also when the cache drops it or another thread changes it.
_MEMO: ContextVar[dict | None] = ContextVar("fsfast_partitions", default=None)


def _after_fork() -> None:
    global _POOL, _LOCK, _EPOCH
    _POOL, _LOCK, _EPOCH = None, threading.Lock(), _EPOCH + 1


if hasattr(os, "register_at_fork"):  # not on Windows, which does not fork
    os.register_at_fork(after_in_child=_after_fork)


def _pool() -> ThreadPoolExecutor:
    global _POOL
    with _LOCK:
        if _POOL is None:
            _POOL = ThreadPoolExecutor(16, thread_name_prefix="fsfast-parquet")
        return _POOL


@contextmanager
def remembering(memo: dict | None = None) -> Iterator[None]:
    """Lookups inside use ``memo`` first and add what they load to it."""
    token = _MEMO.set({} if memo is None else memo)
    try:
        yield
    finally:
        _MEMO.reset(token)


class BadPartition(ReferenceNotReachable):
    """A partition of a Parquet set that exists, or may exist, and could not be
    read. Not a ``KeyError`` or an ``OSError``: readers take those for a
    missing chunk."""

    def __init__(self, partition: str, url: str, cause: BaseException) -> None:
        super().__init__(partition, url)
        self.__cause__ = cause

    def __str__(self) -> str:
        return f"{super().__str__()}: {type(self.__cause__).__name__}: {self.__cause__}"


def _is_whole_parquet_file(data: bytes) -> bool:
    """Whether ``data`` starts and ends as a Parquet file does, with a footer
    that fits: a file cut short or overwritten does not."""
    return (
        len(data) >= 12
        and data[:4] == data[-4:] == b"PAR1"
        and int.from_bytes(data[-8:-4], "little") <= len(data) - 12
    )


def _raw_bytes(value: Any) -> bytes:
    """Inline data as a partition holds it: bytes, decoded if ``base64:``."""
    if hasattr(value, "to_bytes"):
        value = value.to_bytes()
    elif not isinstance(value, bytes):
        value = value.encode()
    return base64.b64decode(value[7:]) if value.startswith(b"base64:") else value


class _Kept(io.BytesIO):
    """A buffer that fastparquet can close without losing what it wrote."""

    def close(self) -> None:
        pass


def _encode(frame: Any, engine: str) -> bytes:
    """``frame`` as the bytes of a partition file, with the column types that
    either engine reads."""
    buffer = _Kept()
    if engine == "pyarrow":
        import pyarrow as pa

        # Named, or a column without a value is written with no type at all.
        schema = pa.schema(
            [("path", pa.string()), ("offset", pa.int64()), ("size", pa.int64())]
            + [("raw", pa.binary())]
        )
        frame.to_parquet(
            buffer,
            engine=engine,
            schema=schema,
            compression="zstd",
            index=False,
            write_statistics=False,
        )
    elif engine == "fastparquet":
        import fastparquet

        fastparquet.write(
            "partition",
            frame,
            open_with=lambda *_: buffer,
            compression="zstd",
            write_index=False,
            stats=False,
            object_encoding={"raw": "bytes", "path": "utf8"},
            has_nulls=["path", "raw"],
        )
    else:
        raise NotImplementedError(f"{engine} not supported")
    return buffer.getvalue()


def _columns(data: bytes, engine: str) -> tuple[dict, int]:
    """A partition file as ``{column: numpy array}``, and its number of rows."""
    if engine == "pyarrow":
        return _columns_pyarrow(data)
    import pandas as pd

    # fastparquet fails on a categorical column with nulls that pyarrow wrote,
    # unless it reads it as a plain one.
    plain = {"categories": []} if engine == "fastparquet" else {}
    frame = pd.read_parquet(io.BytesIO(data), engine=engine, **plain)
    return {c: frame[c].to_numpy(copy=True) for c in frame.columns}, len(frame)


def _columns_pyarrow(data: bytes) -> tuple[dict, int]:
    # Without pandas, which takes several times as long to make its strings
    # into Python's. ``path`` is read as its dictionary, so that a URL that
    # many rows name is one object. In this thread: a forked child has none of
    # its parent's, and a partition is four columns.
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq

    file = pq.ParquetFile(pa.BufferReader(data), read_dictionary=["path"])
    table = file.read(use_threads=False)
    columns = {}
    for name in table.column_names:
        column = table.column(name)
        if pa.types.is_dictionary(column.type):
            array = column.unify_dictionaries().combine_chunks()
            known = array.dictionary.to_numpy(zero_copy_only=False)
            there = array.indices.is_valid().to_numpy(zero_copy_only=False)
            values = np.full(len(array), None, dtype=object)
            values[there] = known[array.indices.drop_null().to_numpy()]
        else:
            values = np.array(column.to_numpy(zero_copy_only=False))
        columns[name] = values
    return columns, table.num_rows


def _present(refs: dict, column: str, row: int) -> Any:
    """The value of a cell, or None if it is null in any of pandas' ways."""
    if column not in refs:
        return None
    value = refs[column][row]
    if value is None or type(value).__name__ == "NAType":
        return None
    if isinstance(value, float) and math.isnan(value):
        return None
    return value


def _chunk_names(sizes: list[int]) -> Iterator[str]:
    """``i.j.k`` of every chunk of a grid, in C order. ``itertools.product``
    would make each dimension's numbers first."""
    if len(sizes) == 1:
        return map(str, range(sizes[0]))
    heads = _chunk_names(sizes[:-1])
    return (f"{head}.{last}" for head in heads for last in range(sizes[-1]))


def _row(refs: dict, row: int) -> Any:
    """A row as a reference: the data, ``[url]``, ``[url, offset, size]``, or
    None for no reference."""
    raw = _present(refs, "raw", row)
    if raw is not None:
        if not isinstance(raw, (bytes, str)):
            raise TypeError(f"'raw' holds a {type(raw).__name__}")
        return raw
    path = _present(refs, "path", row)
    if path is None:
        return None
    if not isinstance(path, str):
        raise TypeError(f"'path' holds a {type(path).__name__}")
    offset, size = int(refs["offset"][row]), int(refs["size"][row])
    if offset == 0 and size == 0:
        return [str(path)]
    return [str(path), offset, size]


class _Partitions:
    """The loaded partitions of one mapper: its ``open_refs``."""

    def __init__(self, mapper: ParquetMapper) -> None:
        self.mapper = mapper
        self.cache: OrderedDict[tuple, dict] = OrderedDict()
        self.loading: dict[tuple, Future] = {}
        self.generation = 0  # a load begun before a write is not kept

    def _claim(self, field: str, record: int) -> tuple:
        """``(cached, key, future, whether the caller has to load)``."""
        with _LOCK:
            refs = self.cache.get((field, record))
            if refs is not None:
                self.cache.move_to_end((field, record))
                return refs, None, None, False
            key = (_EPOCH, self.generation, field, record)
            future = self.loading.get(key)
            if future is not None:
                return None, key, future, False
            future = self.loading[key] = Future()
            future.set_running_or_notify_cancel()  # no waiter can cancel it
            return None, key, future, True

    def _load(self, key: tuple, future: Future) -> None:
        _, generation, field, record = key
        try:
            refs = self.mapper._read(field, record, self.mapper.fs)
        except BaseException as error:  # noqa: BLE001, every waiter's result
            with _LOCK:
                self.loading.pop(key, None)
            future.set_exception(error)
            return
        with _LOCK:
            self.loading.pop(key, None)
            # A missing file is not kept: it may be written later.
            if refs is not None and generation == self.generation:
                self.cache[field, record] = refs
                limit = self.mapper.cache_size
                while limit is not None and len(self.cache) > max(limit, 0):
                    self.cache.popitem(last=False)
        future.set_result(refs)

    def __call__(self, field: str, record: int) -> dict | None:
        memo = _MEMO.get()
        if memo is not None and (self, field, record) in memo:
            found = memo[self, field, record]
            if isinstance(found, BaseException):
                raise found
            return found
        refs, key, future, owner = self._claim(field, record)
        if refs is None:
            if owner:
                self._load(key, future)
                refs = future.result()
            elif asyncio._get_running_loop() is None:
                refs = future.result()
            else:
                # The load may need this loop: waiting here could never end.
                refs = self.mapper._read(field, record, self.mapper.fs)
        if memo is not None:
            memo[self, field, record] = refs
        return refs

    async def load(self, field: str, record: int) -> dict | None:
        """As a call, off the event loop."""
        refs, key, future, owner = self._claim(field, record)
        if refs is not None:
            return refs
        if owner:
            _pool().submit(self._load, key, future)
        return await asyncio.wrap_future(future)

    def discard(self, field: str, record: int) -> None:
        with _LOCK:
            self.generation += 1
            self.cache.pop((field, record), None)

    def cache_clear(self) -> None:
        with _LOCK:
            self.generation += 1
            self.cache.clear()


class _Items(ItemsView):
    def __iter__(self) -> Iterator[tuple[str, Any]]:
        return self._mapping._pairs()


class _Values(ValuesView):
    def __iter__(self) -> Iterator[Any]:
        return (value for _, value in self._mapping._pairs())


class ParquetMapper(LazyReferenceMapper):
    """fsspec's ``LazyReferenceMapper`` with the rules of this module."""

    def __init__(
        self,
        root: str,
        fs: Any = None,
        out_root: str | None = None,
        cache_size: int | None = 128,
        categorical_threshold: int = 10,
        engine: str | None = None,
    ) -> None:
        if engine is None:
            engine = next((name for name in _ENGINES if find_spec(name)), None)
            if engine is None:
                raise ImportError(
                    "a Parquet reference set needs pyarrow or fastparquet"
                )
        super().__init__(
            root,
            fs=fs,
            out_root=out_root,
            cache_size=cache_size,
            categorical_threshold=categorical_threshold,
            engine=engine,
        )
        # Older releases leave the protocol off and then write to local files.
        self.out_root = self.fs.unstrip_protocol(out_root or self.root)

    @classmethod
    def create(
        cls,
        root: str,
        storage_options: dict | None = None,
        fs: Any = None,
        record_size: int = 10000,
        **kwargs: Any,
    ) -> ParquetMapper:
        """An empty Parquet set at ``root``, as fsspec's ``create``, returning
        this class. It can be kerchunk's ``out=``.

        **Everything that is at** ``root`` **is deleted first**, the directory
        and all under it. ``kwargs`` go to the constructor.
        """
        record_size = operator.index(record_size)
        if record_size <= 0:
            raise ValueError(f"record_size {record_size} is not a positive integer")
        if fs is None:
            fs, root = url_to_fs(root, **(storage_options or {}))
        # Made first: what it refuses is refused before anything is deleted.
        mapper = cls(root, fs, **kwargs)
        if fs.exists(root):
            fs.rm(root, recursive=True)
        fs.makedirs(root, exist_ok=True)
        met = {"metadata": {}, "record_size": record_size}
        fs.pipe_file(f"{root}/.zmetadata", json.dumps(met).encode())
        return mapper

    # -- loading -------------------------------------------------------------

    def setup(self) -> None:
        data = self.fs.cat_file(f"{self.root}/.zmetadata")
        met = _fsspec.json.loads(data)
        record_size = met["record_size"]
        if type(record_size) is not int or record_size <= 0:
            raise ValueError(f"record_size {record_size!r} is not a positive integer")
        # Threads may run this at once. What another has added stays, and
        # ``zmetadata``, which says that all is ready, comes last.
        self.__dict__.setdefault("_items", {}).setdefault(".zmetadata", data)
        self.__dict__.setdefault("open_refs", _Partitions(self))
        self.record_size = record_size
        self.zmetadata = met["metadata"]

    def _read(self, field: str, record: int, fs: Any) -> dict | None:
        """The columns of a partition as ``fs`` has it, None for no file."""
        path = self.url.format(field=field, record=record)
        name = f"{field}/refs.{record}.parq"
        try:
            try:
                data = fs.cat_file(path)
            except FileNotFoundError:
                # Is it this file that is not there?
                try:
                    fs.info(path)
                except FileNotFoundError:
                    return None
                raise
            # fastparquet does not look, and can crash on what is no footer.
            if not _is_whole_parquet_file(data):
                raise ValueError("not a whole Parquet file")
            refs, rows = _columns(data, self.engine)
            for column in ("path", "raw"):
                if column in refs and refs[column].dtype != object:
                    refs[column] = refs[column].astype(object)  # an all-null column
            if "raw" not in refs and not {"path", "offset", "size"} <= refs.keys():
                raise ValueError(f"columns {list(refs)} hold no references")
            # Files are padded to record_size; rows of the grid must be there.
            total = math.prod(self._get_chunk_sizes(field))
            need = min(self.record_size, total - record * self.record_size)
            if not need <= rows <= self.record_size:
                raise ValueError(f"{rows} rows where record_size is {self.record_size}")
        except Exception as error:
            raise BadPartition(name, path, error) from error
        return refs

    def partition_of(self, key: str) -> tuple[str, int] | None:
        """The partition a lookup of ``key`` has to read, if any."""
        if (
            key in self._items
            or key in self.zmetadata
            or "/" not in key
            or self._is_meta(key)
        ):
            return None
        try:
            record, row, _ = self._key_to_record(key)
        except (KeyError, ValueError):
            return None  # the lookup says what is wrong
        field = key.rsplit("/", 1)[0]
        if row in self._items.get((field, record), ()):
            return None
        return field, record

    async def preload(self, keys: Iterable[str]) -> dict:
        """Load what lookups of ``keys`` will read, without blocking the event
        loop. The result is for :func:`remembering`."""
        if "zmetadata" not in self.__dict__:
            await asyncio.get_running_loop().run_in_executor(_pool(), self.setup)
        wanted = {self.partition_of(key) for key in keys} - {None}
        if not wanted:
            return {}
        partitions = self.open_refs
        loaded = await asyncio.gather(
            *(partitions.load(*one) for one in wanted), return_exceptions=True
        )
        return {(partitions, *one): got for one, got in zip(wanted, loaded)}

    # -- keys ----------------------------------------------------------------

    def _get_chunk_sizes(self, field: str) -> list[int]:
        if field not in self.chunk_sizes:
            if ".." in field.replace("\\", "/").split("/"):
                raise ValueError(f"a variable name cannot hold '..': {field!r}")
            zarray = self.zmetadata[f"{field}/.zarray"]
            shape, chunks = zarray["shape"], zarray["chunks"]
            if (
                len(shape) != len(chunks)
                or any(type(n) is not int or n < 0 for n in shape)
                or any(type(n) is not int or n <= 0 for n in chunks)
            ):
                raise ValueError(
                    f"{field!r}: shape {shape} and chunks {chunks} make no grid"
                )
            self.chunk_sizes[field] = [-(-s // c) for s, c in zip(shape, chunks)] or [1]
        return self.chunk_sizes[field]

    def _grid_to_list(self, field: str) -> list[int]:
        sizes = self._get_chunk_sizes(field)
        if math.prod(sizes) > MAX_GRID_SIZE:
            raise ValueError(
                f"{field!r} has more than {MAX_GRID_SIZE} chunks (MAX_GRID_SIZE)"
            )
        return sizes

    def _key_to_record(self, key: str) -> tuple[int, int, int]:
        """``(record, row, dimensions)``; a ``KeyError`` for a key that is not
        in its array's grid."""
        field, chunk = key.rsplit("/", 1)
        sizes = self._get_chunk_sizes(field)
        index = chunk.split(".")
        if len(index) != len(sizes):
            raise KeyError(key)
        number = 0
        for text, size in zip(index, sizes):
            if not (text.isascii() and text.isdigit()) or int(text) >= size:
                raise KeyError(key)
            number = number * size + int(text)
        record, row = divmod(number, self.record_size)
        return record, row, len(sizes)

    def _keys_in_field(self, field: str) -> Iterator[str]:
        sizes = self._grid_to_list(field)
        return (f"{field}/{name}" for name in _chunk_names(sizes))

    def __len__(self) -> int:
        # fsspec's count of expected keys, which fails for a group. ``list``
        # makes room for it first, so the limit applies here too.
        chunks = sum(math.prod(self._grid_to_list(f)) for f in self._fields())
        others = sum(1 for key in self._items if not isinstance(key, tuple))
        return chunks + len(self.zmetadata) + others

    # -- lookups -------------------------------------------------------------

    def _from_partition(
        self, refs: dict | None, field: str, record: int, row: int
    ) -> Any:
        if refs is None:
            return None
        try:
            return _row(refs, row)
        except (KeyError, IndexError, TypeError, ValueError, OverflowError) as error:
            name = f"{field}/refs.{record}.parq"
            url = self.url.format(field=field, record=record)
            raise BadPartition(name, url, error) from error

    def _load_one_key(self, key: str) -> Any:
        if key in self._items:
            return self._items[key]
        if key in self.zmetadata:
            return _fsspec.json.dumps(self.zmetadata[key]).encode()
        if "/" not in key or self._is_meta(key):
            raise KeyError(key)
        field = key.rsplit("/", 1)[0]
        record, row, _ = self._key_to_record(key)
        # A change not yet written; None is a deletion.
        value = self._items.get((field, record), {}).get(row, False)
        if value is False:
            refs = self.open_refs(field, record)
            value = self._from_partition(refs, field, record, row)
        if value is None:
            raise KeyError(key)
        return value

    # -- everything ----------------------------------------------------------

    def _rows(self, field: str) -> Iterator[tuple[str, Any]]:
        """``(key, reference or None)`` for the whole grid of ``field``."""
        total = math.prod(self._grid_to_list(field))
        keys = self._keys_in_field(field)
        for record in range(-(-total // self.record_size)):
            refs = self.open_refs(field, record)
            pending = self._items.get((field, record), {})
            count = min(self.record_size, total - record * self.record_size)
            for row, key in zip(range(count), keys):
                value = pending.get(row, False)
                if value is False:
                    value = self._from_partition(refs, field, record, row)
                yield key, value

    def _fields(self) -> Iterator[str]:
        """The directories that are arrays (the others are groups)."""
        return (f for f in self.listdir() if f"{f}/.zarray" in self.zmetadata)

    def _pairs(self) -> Iterator[tuple[str, Any]]:
        """Every key that exists, with its reference."""
        for key in {*self.zmetadata, *self._items}:
            if isinstance(key, str):
                yield key, self._load_one_key(key)
        for field in self._fields():
            for key, value in self._rows(field):
                if value is not None:
                    yield key, value

    def __iter__(self) -> Iterator[str]:
        return (key for key, _ in self._pairs())

    def items(self) -> ItemsView:
        return _Items(self)

    def values(self) -> ValuesView:
        return _Values(self)

    def _generate_all_records(self, field: str) -> Iterator[tuple]:
        # For ``ls``, which takes a record's first item as "exists" and its
        # last as the size.
        for _, value in self._rows(field):
            if value is None:
                yield (None,)
            elif isinstance(value, list):
                yield (True, value[2] if len(value) == 3 else 0)
            else:
                yield (True, len(value))

    # -- writing -------------------------------------------------------------

    def _metadata_changed(self, key: str) -> None:
        if "/" not in key or self._is_meta(key):
            self.chunk_sizes.clear()
            clear = getattr(self._key_to_record, "cache_clear", None)
            if clear is not None:
                clear()

    def __setitem__(self, key: str, value: Any) -> None:
        super().__setitem__(key, value)
        self._metadata_changed(key)

    def __delitem__(self, key: str) -> None:
        super().__delitem__(key)
        self._metadata_changed(key)

    def write(
        self,
        field: str,
        record: int,
        base_url: str | None = None,
        storage_options: dict | None = None,
    ) -> None:
        """Write the pending changes of a partition, on the mapper's own
        filesystem (``storage_options`` makes another one)."""
        import numpy as np

        pd = self.pd
        partition = self._items[field, record]
        old = None
        if len(partition) < self.record_size:
            # Read what is there now, not what was cached; a cache of the
            # filesystem may be behind too.
            fs = self.fs.fs if isinstance(self.fs, CachingFileSystem) else self.fs
            old = self._read(field, record, fs)
        # As fsspec writes them: record_size rows.
        columns = {
            "path": np.full(self.record_size, None, dtype=object),
            "offset": np.zeros(self.record_size, dtype="int64"),
            "size": np.zeros(self.record_size, dtype="int64"),
            "raw": np.full(self.record_size, None, dtype=object),
        }
        for name, values in (old or {}).items():
            if name in columns:
                columns[name][: len(values)] = values
        paths, offsets = columns["path"], columns["offset"]
        sizes, raws = columns["size"], columns["raw"]
        for row, value in partition.items():
            if isinstance(value, list):
                # The row's old data would win over its new URL, and a
                # whole-file URL would keep the old range.
                raws[row] = None
                paths[row] = value[0]
                offsets[row], sizes[row] = value[1:] if len(value) > 1 else (0, 0)
            elif value is None:
                paths[row] = raws[row] = None
                offsets[row] = sizes[row] = 0
            else:
                raws[row] = _raw_bytes(value)
        frame = pd.DataFrame(columns, copy=False)
        # Not with pyarrow: fsspec's reader with fastparquet gets NaN for every
        # row of a categorical column that pyarrow wrote. Repeated URLs are
        # still stored once, by the file's dictionary encoding.
        if self.engine == "fastparquet" and (
            frame.path.count() / (frame.path.nunique() or 1) > self.cat_thresh
        ):
            frame["path"] = frame["path"].astype("category")
        data = _encode(frame, self.engine)

        directory = f"{base_url or self.out_root}/{field}"
        fs = self.fs
        name = f"{directory}/refs.{record}.parq"
        if storage_options:
            fs, name = url_to_fs(name, **storage_options)
            directory = name.rpartition("/")[0]
        fs.mkdirs(directory, exist_ok=True)
        try:
            fs.pipe_file(name, data)
        finally:
            self.open_refs.discard(field, record)

        partition.clear()
        self._items.pop((field, record))
