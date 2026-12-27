"""Parquet reference sets through ``fsfast.ReferenceFileSystem``.

The sets of ``data/reference_parquet`` were written by fsspec (with each
engine), kerchunk and VirtualiZarr (``data/make_reference_parquet.py``).
Needs pandas and fastparquet or pyarrow; writing needs kerchunk too.
"""

from __future__ import annotations

import asyncio
import base64
import importlib.util
import json
import os
import pickle
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

import fsspec
import pytest
from fsspec.implementations.local import LocalFileSystem
from fsspec.implementations.reference import (
    LazyReferenceMapper,
    ReferenceNotReachable,
)

import fsfast
from fsfast import _reference_parquet

pytest.importorskip("pandas")
ENGINES = [e for e in ("fastparquet", "pyarrow") if importlib.util.find_spec(e)]
if not ENGINES:
    pytest.skip("fastparquet or pyarrow", allow_module_level=True)

DATA = Path(__file__).parent / "data"
SETS = DATA / "reference_parquet"
EXPECTED = {
    name: {k: base64.b64decode(v) for k, v in keys.items()}
    for name, keys in json.loads((SETS / "expected.json").read_text()).items()
}
MODES = [False, True]
GRIDS = {"a": (22,), "g/b": (2, 4), "c": (4,)}
NEEDS_KERCHUNK = pytest.mark.skipif(
    not importlib.util.find_spec("kerchunk"), reason="writing needs kerchunk"
)

sys.path.insert(0, str(DATA))
from make_reference_parquet import contents

sys.path.remove(str(DATA))


class Fixtures(fsspec.asyn.AsyncFileSystem):
    """The bucket that the sets name."""

    protocol = "s3"
    cachable = False

    async def _cat_file(self, path, start=None, end=None, **kwargs):
        return contents(path)[start:end]

    async def _info(self, path, **kwargs):
        return {"name": path, "type": "file", "size": len(contents(path))}


class Store(LocalFileSystem):
    """A reference store that records, delays and fails partition reads."""

    cachable = False

    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.reads: list[str] = []
        self.errors: list[BaseException] = []  # for the next reads, in turn
        self.delay = 0.0
        self.gate: threading.Event | None = None

    def cat_file(self, path, start=None, end=None, **kwargs):
        if path.endswith(".parq"):
            self.reads.append(path.rsplit("parq_set/", 1)[-1])
            if self.gate is not None:
                assert self.gate.wait(20)
            time.sleep(self.delay)
            if self.errors:
                raise self.errors.pop(0)
        return super().cat_file(path, start, end, **kwargs)


@pytest.fixture(params=ENGINES)
def engine(request, monkeypatch):
    monkeypatch.setattr(_reference_parquet, "_ENGINES", (request.param,))
    return request.param


def open_set(path, **kwargs):
    kwargs.setdefault("fs", Fixtures(asynchronous=kwargs.get("asynchronous", False)))
    ref = fsfast.ReferenceFileSystem(str(path), skip_instance_cache=True, **kwargs)
    assert ref.references.__class__ is _reference_parquet.ParquetMapper
    return ref


@pytest.fixture
def parq(tmp_path):
    """A copy of one of the sets, to change."""
    path = tmp_path / "parq_set"
    shutil.copytree(SETS / "fsspec-fastparquet", path)
    return path


def with_store(path, **kwargs):
    ref = open_set(path, **kwargs)
    store = Store()
    ref.references.fs = store
    return ref, store


def grid_keys(field):
    keys = [field + "/"]
    for i, size in enumerate(GRIDS[field]):
        keys = [f"{k}{'.' if i else ''}{n}" for k in keys for n in range(size)]
    return keys


ALL_KEYS = [key for field in GRIDS for key in grid_keys(field)]


def check_reads(ref, expected):
    """Every read call gives the data, and "no such file" for other keys."""
    present = [k for k in ALL_KEYS if k in expected]
    missing = [k for k in ALL_KEYS if k not in expected]
    assert present and missing
    for key in present:
        assert ref.cat_file(key) == expected[key], key
        assert ref.cat_file(key, start=1) == expected[key][1:], key
        assert ref.exists(key) and ref.info(key)["type"] == "file"
    for key in missing:
        for call in (ref.cat_file, ref.cat, ref.info, ref.open):
            with pytest.raises(FileNotFoundError):
                call(key)
        assert not ref.exists(key)
    got = ref.cat(ALL_KEYS, on_error="return")
    assert {k: v for k, v in got.items() if isinstance(v, bytes)} == expected
    assert all(isinstance(got[k], FileNotFoundError) for k in missing)
    assert ref.cat(ALL_KEYS, on_error="omit") == expected
    got = ref.cat_ranges(ALL_KEYS, None, None)
    assert [v if isinstance(v, bytes) else type(v) for v in got] == [
        expected.get(k, FileNotFoundError) for k in ALL_KEYS
    ]
    with pytest.raises(FileNotFoundError):
        ref.cat([present[0], missing[0]])


def check_listings(ref, expected):
    chunks = set(expected)
    found = {k for k in ref.find("") if "/." not in k and not k.startswith(".")}
    assert found == chunks
    for field in GRIDS:
        listed = {
            entry["name"]: entry["size"]
            for entry in ref.ls(field, detail=True)
            if "/." not in entry["name"]
        }
        want = {k: len(v) for k, v in expected.items() if k.startswith(field + "/")}
        # A whole-file reference states no length.
        assert listed == {
            k: (0 if n == len(contents("")) else n) for k, n in want.items()
        }
    # ``items`` and ``values`` go with the keys, also where chunks are missing.
    mapper = ref.references
    pairs = list(mapper.items())
    assert [k for k, _ in pairs] == list(mapper)
    assert [v for _, v in pairs] == list(mapper.values())
    assert all(mapper[k] == v for k, v in pairs)


@pytest.mark.parametrize("writer", EXPECTED)
# spec: KERCHUNK:3:2
# spec: KERCHUNK:3:4
# spec: KERCHUNK:3:5
# spec: KERCHUNK:3:6
# spec: KERCHUNK:3:7
# spec: KERCHUNK:3:8
# spec: KERCHUNK:3:9
# spec: KERCHUNK:3:10
# Kerchunk specification, 3 "Parquet references": rows in C order; raw data, a
# whole file, a byte range, or no key.
def test_the_sets_of_each_writer(engine, writer):
    ref = open_set(SETS / writer)
    assert ref.references.engine == engine
    assert isinstance(ref.references, LazyReferenceMapper)
    check_reads(ref, EXPECTED[writer])
    check_listings(ref, EXPECTED[writer])


@pytest.mark.parametrize("writer", EXPECTED)
# spec: KERCHUNK:3:10
# As the last test, from async code; a missing chunk is FileNotFoundError.
def test_the_sets_from_async_code(writer):
    expected = EXPECTED[writer]

    async def main():
        ref = open_set(SETS / writer, asynchronous=True)

        async def read(key):
            try:
                return await ref._cat_file(key)
            except FileNotFoundError:
                return None

        got = await asyncio.gather(*map(read, ALL_KEYS))
        assert got == [expected.get(k) for k in ALL_KEYS]
        got = await ref._cat_ranges(ALL_KEYS, None, None)
        assert [v for v in got if isinstance(v, bytes)] == [
            expected[k] for k in ALL_KEYS if k in expected
        ]
        assert (await ref._info("a/0"))["size"] == 1
        assert (await ref._info("a"))["type"] == "directory"
        assert await ref._exists("a/0") and not await ref._exists("a/2")
        assert "a/0" in await ref._ls("a", detail=False)

    asyncio.run(main())


_ALONE = """
import sys
sys.modules[{other!r}] = None  # not installed, as far as imports go
sys.path.insert(0, {here!r})
import test_reference_parquet as t
for writer, expected in t.EXPECTED.items():
    ref = t.open_set(t.SETS / writer)
    assert ref.references.engine == {engine!r}
    t.check_reads(ref, expected)
    t.check_listings(ref, expected)
assert sys.modules.get({other!r}) is None
print("read")
"""


@pytest.mark.parametrize("engine", ENGINES)
# spec: none
# fsfast's rule: either engine reads a set, with the other not installed.
def test_each_engine_alone(engine):
    other = "pyarrow" if engine == "fastparquet" else "fastparquet"
    code = _ALONE.format(other=other, engine=engine, here=str(Path(__file__).parent))
    done = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert done.stdout.strip() == "read", done.stderr


# spec: none
# fsfast's rule: without an engine the error names both.
def test_no_engine(monkeypatch):
    monkeypatch.setattr(_reference_parquet, "_ENGINES", ())
    with pytest.raises(ImportError, match="pyarrow or fastparquet"):
        open_set(SETS / "kerchunk")


# spec: none
# CLAUDE.md: heavy libraries are imported when they are needed.
def test_nothing_heavy_is_imported_early():
    code = (
        "import sys, fsfast\n"
        "fsfast.ReferenceFileSystem({'k': 'v'}).cat_file('k')\n"
        "print([m for m in ('pandas', 'numpy', 'pyarrow', 'fastparquet')"
        " if m in sys.modules])\n"
    )
    done = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert done.stdout.strip() == "[]", done.stderr


# spec: none
# A mapper that the caller made is kept, and is not one of ours.
def test_a_mapper_of_the_caller_is_kept():
    mapper = LazyReferenceMapper(str(SETS / "kerchunk"), engine=ENGINES[0])
    ref = fsfast.ReferenceFileSystem(mapper, fs=Fixtures(), skip_instance_cache=True)
    assert ref.references is mapper
    assert ref.cat_file("a/0") == EXPECTED["kerchunk"]["a/0"]


@pytest.mark.parametrize(
    "key", ["a/22", "a/1000", "a/-1", "a/0.0", "g/b/2.0", "g/b/0.4", "g/b/1", "c/x"]
)
# spec: none
# fsfast's rule: a key outside the grid is no key. (By the row's number alone,
# g/b/0.4 would be g/b/1.0.)
def test_keys_outside_the_grid(key):
    ref = open_set(SETS / "kerchunk")
    for call in (ref.cat_file, ref.info):
        with pytest.raises(FileNotFoundError):
            call(key)
    assert not ref.exists(key)


# ---------------------------------------------------------------------------
# partitions that are not there, or cannot be read


def _damage(path: Path, how: str) -> None:
    data = path.read_bytes()
    path.unlink()
    if how == "directory":
        (path / "x").mkdir(parents=True)
    elif how == "empty":
        path.write_bytes(b"")
    elif how == "garbage":
        path.write_bytes(b"not a Parquet file " * 20)
    elif how == "truncated":
        path.write_bytes(data[: len(data) // 2])
    elif how == "footer":
        path.write_bytes(data[:-10])
    elif how in ("columns", "rows"):
        import pandas as pd

        columns = {"x": [1] * 5} if how == "columns" else {"raw": [b"x"] * 3}
        pd.DataFrame(columns).to_parquet(path, engine=ENGINES[0])
    elif how == "types":
        import pandas as pd

        columns = {"path": [7] * 5, "offset": [0] * 5, "size": [1] * 5}
        pd.DataFrame(columns).to_parquet(path, engine=ENGINES[0])


DAMAGE = [
    "directory", "empty", "garbage", "truncated", "footer", "columns", "rows", "types"
]  # fmt: skip
ERRORS = [
    TimeoutError("late"),
    PermissionError("no"),
    NotADirectoryError("not one"),
    ValueError("bad"),
    KeyError("k"),
    OSError("io"),
    ReferenceNotReachable("r", "t"),  # a reference store that is a reference set
]


def assert_unreadable(ref, bad="a/0", good="c/0"):
    """``bad``'s partition is an error everywhere, and never "no such file"."""
    good_data = EXPECTED["fsspec-fastparquet"][good]

    def raises(call):
        with pytest.raises(ReferenceNotReachable) as error:
            call()
        assert not isinstance(error.value, (KeyError, OSError))
        assert "refs." in str(error.value)

    raises(lambda: ref.cat_file(bad))
    raises(lambda: asyncio.run(ref._cat_file(bad)))
    raises(lambda: ref.open(bad))
    raises(lambda: ref.info(bad))
    raises(lambda: ref.exists(bad))
    raises(lambda: ref.cat(bad))
    raises(lambda: ref.cat([bad, good]))
    for got in (
        ref.cat([bad, good], on_error="return"),
        dict(zip([bad, good], ref.cat_ranges([bad, good], None, None))),
    ):
        assert isinstance(got[bad], ReferenceNotReachable), got
        assert got[good] == good_data
    assert ref.cat([bad, good], on_error="omit") == {good: good_data}
    raises(lambda: ref.ls("a"))
    raises(lambda: list(ref.references))


@pytest.mark.parametrize("how", DAMAGE)
# spec: none
# fsfast's rule: a damaged partition is an error, not fill values.
def test_a_damaged_partition(engine, parq, how):
    ref = open_set(parq)
    _damage(parq / "a" / "refs.0.parq", how)
    assert_unreadable(ref)
    if how in ("empty", "garbage", "truncated", "footer"):
        # Refused before the Parquet library, which can crash on these.
        with pytest.raises(ReferenceNotReachable, match="not a whole Parquet file"):
            ref.cat_file("a/0")


@pytest.mark.parametrize("target", ["fsspec", "fsfast"])
# spec: none
# fsfast's rule: "a part of the path is a file" is not "no such partition".
def test_a_partition_below_a_file(parq, target):
    ref = open_set(parq)
    if target == "fsfast":
        ref.references.fs = fsfast.LocalFileSystem(skip_instance_cache=True)
    shutil.rmtree(parq / "a")
    (parq / "a").write_bytes(b"a file where the directory was")
    try:
        got = ref.cat_file("a/0")
    except ReferenceNotReachable:
        return
    except FileNotFoundError:
        # Windows reports such a path as not found.
        assert os.name == "nt"
        return
    pytest.fail(f"read {got!r}")


@pytest.mark.parametrize("error", ERRORS, ids=lambda e: type(e).__name__)
# spec: none
# fsfast's rule: only "file not found" means that there is no partition; a
# failed load is not remembered.
def test_a_read_that_fails(parq, error):
    ref, store = with_store(parq)
    store.errors = [error]
    with pytest.raises(ReferenceNotReachable) as raised:
        ref.cat_file("a/0")
    assert raised.value.__cause__ is error
    assert ref.cat_file("a/0") == EXPECTED["fsspec-fastparquet"]["a/0"]
    store.errors = [error]
    with pytest.raises(ReferenceNotReachable):
        asyncio.run(ref._cat_file("a/5"))
    assert asyncio.run(ref._cat_file("a/5")) == EXPECTED["fsspec-fastparquet"]["a/5"]


# spec: none
# A store that says "not found" for a file that it has is not believed.
def test_not_found_for_a_file_that_is_there(parq):
    ref, store = with_store(parq)
    store.errors = [FileNotFoundError("a cache lost its copy")]
    with pytest.raises(ReferenceNotReachable):
        ref.cat_file("a/0")


# spec: none
# fsfast's rule: a partition that does not exist is missing chunks, also one
# that goes away; it is not remembered as missing.
def test_a_partition_that_does_not_exist(parq):
    ref, store = with_store(parq)
    part = parq / "a" / "refs.0.parq"
    saved = part.read_bytes()
    part.unlink()
    for key in ("a/0", "a/1"):
        with pytest.raises(FileNotFoundError):
            ref.cat_file(key)
    part.write_bytes(saved)
    assert ref.cat_file("a/0") == EXPECTED["fsspec-fastparquet"]["a/0"]
    store.reads.clear()
    # One call asks for each partition once, also a missing one (a/10 to a/14).
    ref.cat([f"a/{i}" for i in range(10, 15)], on_error="omit")
    ref.cat_ranges([f"a/{i}" for i in range(10, 15)], None, None)
    assert store.reads == ["a/refs.2.parq", "a/refs.2.parq"]


# spec: none
# zarr reads a missing chunk as the fill value, and an unreadable one not.
def test_zarr(parq):
    zarr = pytest.importorskip("zarr")
    new = int(zarr.__version__.split(".")[0]) >= 3
    ref = open_set(parq, asynchronous=new)
    if new:
        store = zarr.storage.FsspecStore(ref, read_only=True, path="")
        options = {"mode": "r", "zarr_format": 2}
    else:
        store, options = ref.get_mapper(""), {"mode": "r"}
    array = zarr.open_array(store, path="c", **options)
    assert array[:].tolist() == [
        EXPECTED["fsspec-fastparquet"].get(f"c/{i}", b"\0")[0] for i in range(4)
    ]
    _damage(parq / "g" / "b" / "refs.1.parq", "garbage")
    array = zarr.open_array(store, path="g/b", **options)
    with pytest.raises(ReferenceNotReachable):
        array[:]


def _with_metadata(parq, record_size=None, **zarray):
    met = json.loads((parq / ".zmetadata").read_text())
    if record_size is not None:
        met["record_size"] = record_size
    met["metadata"]["a/.zarray"].update(zarray)
    (parq / ".zmetadata").write_text(json.dumps(met))


@pytest.mark.parametrize("size", [0, -1, 2.5, "5", True])
# spec: KERCHUNK:3:1
# Kerchunk specification, 3: "record_size", an integer.
def test_record_size(parq, size):
    _with_metadata(parq, record_size=size)
    with pytest.raises(ValueError, match="record_size"):
        open_set(parq).cat_file("a/0")


# spec: none
# fsfast's rule: a grid is bounded before its keys are listed.
def test_a_huge_grid(parq):
    _with_metadata(parq, shape=[10**15])
    ref = open_set(parq)
    start = time.monotonic()
    for call in (
        lambda: ref.ls("a"),
        lambda: ref.ls("a", detail=False),
        lambda: ref.find(""),
        lambda: list(ref.references.items()),
    ):
        with pytest.raises(ValueError, match="MAX_GRID_SIZE"):
            call()
    assert time.monotonic() - start < 5


@pytest.mark.parametrize(
    "zarray", [{"chunks": [0]}, {"shape": [-1]}, {"shape": [1, 1]}]
)
# spec: none
# fsfast's rule: shape and chunks make a grid, or it is an error.
def test_a_grid_that_is_none(parq, zarray):
    _with_metadata(parq, **zarray)
    with pytest.raises(ValueError, match="make no grid"):
        open_set(parq).cat_file("a/0")


@pytest.mark.parametrize("name", ["..", "x/../..", "..\\y"])
# spec: none
# fsfast's rule: a variable name cannot leave the set.
def test_a_variable_name_with_dot_dot(parq, name):
    met = json.loads((parq / ".zmetadata").read_text())
    met["metadata"][f"{name}/.zarray"] = met["metadata"]["c/.zarray"]
    (parq / ".zmetadata").write_text(json.dumps(met))
    ref, store = with_store(parq)
    with pytest.raises(ValueError, match=r"\.\."):
        ref.cat_file(f"{name}/0")
    with pytest.raises(ValueError, match=r"\.\."):
        ref.references[f"{name}/0"] = b"x"
    assert store.reads == []


@pytest.mark.parametrize("offset, size", [(-1, 2), (0, -2), (2**62, 2**62)])
# spec: KERCHUNK:3:5
# spec: KERCHUNK:3:6
# fsfast's rule, as for JSON sets: offsets and sizes are ranges.
def test_an_offset_and_size_that_are_no_range(parq, offset, size):
    import pandas as pd

    columns = {
        "path": ["s3://fixtures/x"] * 5,
        "offset": [offset] * 5,
        "size": [size] * 5,
    }
    pd.DataFrame(columns).to_parquet(parq / "a" / "refs.0.parq", engine=ENGINES[0])
    with pytest.raises(ValueError, match="not a range"):
        open_set(parq).cat_file("a/0")


# ---------------------------------------------------------------------------
# writing (T9)


def files_of(path):
    return {
        str(p.relative_to(path)): p.read_bytes() for p in path.rglob("*") if p.is_file()
    }


WRITE_FAILURES = [
    TimeoutError("late"),
    PermissionError("no"),
    NotADirectoryError("not one"),
    FileNotFoundError("said of a file that is there"),
    "garbage",
    "truncated",
]


@NEEDS_KERCHUNK
@pytest.mark.parametrize(
    "failure",
    WRITE_FAILURES,
    ids=lambda f: f if isinstance(f, str) else type(f).__name__,
)
# spec: none
# fsfast's rule: a partition is not written over unless the old one was read.
def test_a_failed_read_while_writing(engine, parq, failure):
    ref, store = with_store(parq)
    mapper = ref.references
    part = parq / "a" / "refs.0.parq"
    good = part.read_bytes()
    assert mapper["a/0"]  # cached, which a write does not rely on
    mapper["a/3"] = [contents_url := "s3://fixtures/new", 0, 2]
    if isinstance(failure, str):
        _damage(part, failure)
    else:
        store.errors = [failure]
    before = files_of(parq)
    with pytest.raises(ReferenceNotReachable):
        mapper.flush()
    assert files_of(parq) == before
    part.write_bytes(good)
    mapper.flush()  # the change is still there to write
    again = open_set(parq)
    assert again.references["a/3"] == [contents_url, 0, 2]
    for key in ("a/0", "a/1", "a/4"):
        assert again.cat_file(key) == EXPECTED["fsspec-fastparquet"][key]


@NEEDS_KERCHUNK
# spec: KERCHUNK:3:3
# Kerchunk specification, 3: each file is padded to record_size. A partition
# that does not exist is written new.
def test_writing_a_new_partition_and_into_old_ones(engine, parq):
    import pandas as pd

    mapper = open_set(parq).references
    part = parq / "a" / "refs.2.parq"
    assert not part.exists()
    mapper["a/12"] = [url := "s3://fixtures/new", 3, 2]
    mapper["a/1"] = [url, 0, 2]  # over inline data
    mapper["a/3"] = [url]  # over a range
    mapper["a/0"] = b""
    del mapper["a/5"]
    assert mapper["a/0"] == b""  # before it is written
    mapper.flush()
    assert len(pd.read_parquet(part, engine=engine)) == 5
    again = open_set(parq)
    assert again.cat_file("a/12") == contents(url)[3:5]
    assert again.cat_file("a/1") == contents(url)[:2]
    assert again.cat_file("a/3") == contents(url)
    assert again.cat_file("a/0") == b""
    with pytest.raises(FileNotFoundError):
        again.cat_file("a/5")
    for key in ("a/4", "a/7", "c/1"):
        assert again.cat_file(key) == EXPECTED["fsspec-fastparquet"][key]


@NEEDS_KERCHUNK
# spec: none
# A second write of a partition keeps the first, although it had been cached.
def test_a_cached_partition_does_not_undo_a_write(parq):
    ref = open_set(parq)
    mapper = ref.references
    assert mapper["a/0"]
    for i in range(5):  # the whole partition: written without reading
        mapper[f"a/{i}"] = bytes([100 + i])
    assert not any(isinstance(k, tuple) for k in mapper._items)
    assert mapper["a/0"] == b"d"
    mapper["a/1"] = b"z"
    mapper.flush()
    again = open_set(parq)
    assert [again.cat_file(f"a/{i}") for i in range(5)] == [
        b"d",
        b"z",
        b"f",
        b"g",
        b"h",
    ]


@NEEDS_KERCHUNK
# spec: none
# The same through a reference store that keeps copies (simplecache).
def test_writing_through_a_caching_reference_store(parq, tmp_path):
    cache = fsfast.SimpleCacheFileSystem(
        fs=fsfast.LocalFileSystem(), cache_storage=str(tmp_path / "cache")
    )
    ref = open_set(parq)
    mapper = ref.references
    mapper.fs = cache
    assert mapper["a/0"]
    for key in ("a/2", "a/3"):
        mapper[key] = key.encode()
        mapper.flush()
    again = open_set(parq)
    assert [again.cat_file("a/2"), again.cat_file("a/3")] == [b"a/2", b"a/3"]


@NEEDS_KERCHUNK
# spec: none
# An array that grows along its first dimension, as kerchunk's ``append`` does;
# a key beyond the grid is not written over another one.
def test_growing_an_array(parq):
    mapper = open_set(parq).references
    with pytest.raises(KeyError):
        mapper["a/22"] = b"x"
    with pytest.raises(KeyError):
        mapper["g/b/0.4"] = b"x"
    with pytest.raises(KeyError):
        del mapper["g/b/0.4"]
    assert not any(isinstance(k, tuple) for k in mapper._items)
    zarray = json.loads(mapper["a/.zarray"])
    mapper["a/.zarray"] = json.dumps(zarray | {"shape": [30]}).encode()
    mapper["a/29"] = b"x"
    mapper.flush()
    again = open_set(parq)
    assert again.cat_file("a/29") == b"x"
    assert again.cat_file("a/21") == EXPECTED["fsspec-fastparquet"]["a/21"]


# ---------------------------------------------------------------------------
# loading off the event loop (T11) and fork (T12)


async def ticks(stop: asyncio.Event) -> int:
    count = 0
    while not stop.is_set():
        await asyncio.sleep(0.01)
        count += 1
    return count


# spec: none
# fsfast's rule: a slow reference store does not stop the event loop, and each
# partition is loaded once.
def test_concurrent_reads_load_each_partition_once(parq):
    for name in ENGINES:  # a first import is not part of what is timed
        importlib.import_module(name)
    if "pyarrow" in ENGINES:
        importlib.import_module("pyarrow.parquet")
    ref, store = with_store(parq, asynchronous=True)
    store.delay = 0.3
    keys = [k for k in EXPECTED["fsspec-fastparquet"] if k.startswith("a/")]

    async def main():
        stop = asyncio.Event()
        ticking = asyncio.create_task(ticks(stop))
        got = await asyncio.gather(
            *map(ref._cat_file, keys),
            ref._cat_ranges(keys, None, None),
            ref._info("c/0"),
        )
        stop.set()
        assert got[: len(keys)] == [EXPECTED["fsspec-fastparquet"][k] for k in keys]
        return await ticking

    start = time.monotonic()
    count = asyncio.run(main())
    assert count >= 15, count
    assert time.monotonic() - start < 1.2  # five partitions, at once
    assert sorted(store.reads) == [
        "a/refs.0.parq", "a/refs.1.parq", "a/refs.3.parq", "a/refs.4.parq",
        "c/refs.0.parq",
    ]  # fmt: skip


# spec: none
# The metadata of a set that nothing has read yet, and listings.
def test_first_use_and_listing_off_the_loop(parq):
    ref, store = with_store(parq, asynchronous=True)
    assert "zmetadata" not in ref.references.__dict__
    store.delay = 0.3

    async def main():
        stop = asyncio.Event()
        ticking = asyncio.create_task(ticks(stop))
        assert await ref._cat_file("a/0") == EXPECTED["fsspec-fastparquet"]["a/0"]
        assert len(await ref._ls("g/b", detail=True)) > 2
        assert (await ref._info("c"))["type"] == "directory"
        stop.set()
        return await ticking

    assert asyncio.run(main()) >= 40


# spec: none
# A cancelled caller does not take the load from the others, and a load that
# outlives its event loop is of use to the next one.
def test_cancelled_callers(parq):
    ref, store = with_store(parq, asynchronous=True)
    want = EXPECTED["fsspec-fastparquet"]["a/0"]
    store.gate = threading.Event()

    async def main():
        first = asyncio.create_task(ref._cat_file("a/0"))
        second = asyncio.create_task(ref._cat_file("a/1"))
        await asyncio.sleep(0.05)
        first.cancel()
        with pytest.raises(asyncio.CancelledError):
            await first
        store.gate.set()
        assert await second == EXPECTED["fsspec-fastparquet"]["a/1"]
        assert await ref._cat_file("a/0") == want

    asyncio.run(main())
    assert store.reads == ["a/refs.0.parq"]

    store.gate = threading.Event()

    async def left_behind():
        asyncio.create_task(ref._cat_file("a/5"))
        await asyncio.sleep(0.05)

    asyncio.run(left_behind())  # the loop closes with the load under way

    async def later():
        read = asyncio.create_task(ref._cat_file("a/5"))
        await asyncio.sleep(0.05)
        store.gate.set()
        return await read

    assert asyncio.run(later()) == EXPECTED["fsspec-fastparquet"]["a/5"]
    assert store.reads == ["a/refs.0.parq", "a/refs.1.parq"]


# spec: none
# Waiters share a load's failure; the next call loads again.
def test_a_shared_load_that_fails(parq):
    ref, store = with_store(parq, asynchronous=True)
    store.delay = 0.1
    store.errors = [TimeoutError("late")]

    async def main():
        got = await asyncio.gather(
            ref._cat_file("a/0"), ref._cat_file("a/1"), return_exceptions=True
        )
        assert [type(x) for x in got] == [_reference_parquet.BadPartition] * 2
        assert await ref._cat_file("a/0") == EXPECTED["fsspec-fastparquet"]["a/0"]

    asyncio.run(main())
    assert len(store.reads) == 2


# spec: none
# The cache holds ``cache_size`` partitions; a call reads each once anyway.
def test_a_small_cache(parq):
    ref, store = with_store(parq, cache_size=1)
    keys = ["a/0", "a/5", "a/1", "a/7"]
    want = [EXPECTED["fsspec-fastparquet"][k] for k in keys]
    assert ref.cat_ranges(keys, None, None) == want
    got = ref.cat(keys)
    assert [got[k] for k in keys] == want
    assert asyncio.run(ref._cat_ranges(keys, None, None)) == want
    assert len(ref.references.open_refs.cache) == 1
    assert len(store.reads) <= 6


@pytest.mark.parametrize("asynchronous", MODES)
# spec: none
# fsspec's behaviour: a reference filesystem of a set named by its location
# pickles, also once partitions are loaded. (A mapper itself does not pickle,
# neither fsspec's nor ours.)
def test_pickling_a_parquet_set(parq, asynchronous):
    ref = open_set(parq, asynchronous=asynchronous)
    want = EXPECTED["fsspec-fastparquet"]["a/0"]

    def read(one):
        if asynchronous:
            return asyncio.run(one._cat_file("a/0"))
        return one.cat_file("a/0")

    assert read(ref) == want
    again = pickle.loads(pickle.dumps(ref))
    assert type(again) is fsfast.ReferenceFileSystem
    assert type(again.references) is fsfast.LazyReferenceMapper
    assert read(again) == want


@pytest.mark.skipif(not hasattr(os, "fork"), reason="no fork")
@pytest.mark.filterwarnings("ignore::DeprecationWarning")
# spec: none
# A child does not wait for a load that its parent has under way.
def test_a_forked_child(parq):
    ref, store = with_store(parq)
    want = EXPECTED["fsspec-fastparquet"]["a/0"]
    assert ref.cat_file("c/0")  # pandas is imported before the fork
    store.gate = threading.Event()
    result = []
    parent = threading.Thread(target=lambda: result.append(ref.cat_file("a/0")))
    parent.start()
    while len(store.reads) < 2:
        time.sleep(0.01)
    pid = os.fork()
    if pid == 0:
        ok = False
        try:
            store.gate = None
            ok = ref.cat_file("a/1") == EXPECTED["fsspec-fastparquet"]["a/1"]
            ok = ok and asyncio.run(ref._cat_file("a/5")) is not None
        finally:
            os._exit(0 if ok else 1)
    deadline = time.monotonic() + 30
    while True:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            break
        if time.monotonic() > deadline:
            os.kill(pid, 9)
            pytest.fail("the child hangs")
        time.sleep(0.01)
    store.gate.set()
    parent.join(10)
    assert os.waitstatus_to_exitcode(status) == 0
    assert result == [want]


# ---------------------------------------------------------------------------
# the engine, and our mapper on its own

BOTH = pytest.mark.skipif(len(ENGINES) < 2, reason="needs fastparquet and pyarrow")


# spec: none
# fsfast's rule: pyarrow if it is installed, else fastparquet.
def test_pyarrow_is_preferred():
    if "pyarrow" not in ENGINES:
        pytest.skip("pyarrow")
    ref = open_set(SETS / "kerchunk")
    assert ref.references.engine == "pyarrow"


@pytest.mark.parametrize("engine_", ENGINES)
# spec: none
# fsfast's rule: an explicit ``engine=`` wins.
def test_an_explicit_engine(engine_):
    mapper = fsfast.LazyReferenceMapper(str(SETS / "kerchunk"), engine=engine_)
    ref = fsfast.ReferenceFileSystem(mapper, fs=Fixtures(), skip_instance_cache=True)
    assert ref.references is mapper
    assert mapper.engine == engine_
    check_reads(ref, EXPECTED["kerchunk"])


ZARRAY = {
    "shape": [8],
    "chunks": [1],
    "dtype": "|u1",
    "compressor": None,
    "filters": None,
    "fill_value": 0,
    "order": "C",
    "zarr_format": 2,
}
URL = "s3://fixtures/new"
# One partition of each kind: no row is null in "path", none in "raw", all of
# both mixed, and one URL often enough to be written as a categorical.
SHAPES = {
    "raws": {i: bytes([i]) * 2 for i in range(4)},
    "urls": {i: [URL, i, 2] for i in range(4)},
    "mixed": {0: b"ab", 1: [URL], 2: [URL, 1, 3]},
    "categories": {i: [URL, i, 1] for i in range(3)},
}


def write_set(root, engine_, rows, **kwargs):
    mapper = fsfast.LazyReferenceMapper.create(
        str(root), record_size=4, engine=engine_, **kwargs
    )
    for field in SHAPES:
        mapper[f"{field}/.zarray"] = json.dumps(ZARRAY).encode()
        for i, value in rows.get(field, {}).items():
            mapper[f"{field}/{i}"] = value
    mapper.flush()
    return mapper


def check_rows(mapper, rows):
    # fsspec's mapper reads a missing row of pandas 3 as a URL of NaN.
    import pandas as pd

    ours = isinstance(mapper, fsfast.LazyReferenceMapper)
    missing = ours or pd.__version__ < "3"
    for field in SHAPES:
        want = rows.get(field, {})
        for i in range(8):
            key = f"{field}/{i}"
            if want.get(i) is None:
                if missing:
                    got = mapper.get(key)
                    # NaN as a URL: fsspec's way with some null cells.
                    nan = not ours and isinstance(got, list) and got[0] != got[0]
                    assert got is None or nan, (key, got)
            else:
                assert mapper[key] == want[i], key


@BOTH
@pytest.mark.parametrize("threshold", [10, 1], ids=["plain", "categorical"])
@pytest.mark.parametrize("writer", ENGINES)
@pytest.mark.parametrize("reader", ENGINES)
# spec: none
# fsfast's rule: a set written with either engine reads the same with either,
# also by fsspec's mapper, after it was written and after it was changed.
def test_the_engines_read_what_each_other_writes(tmp_path, writer, reader, threshold):
    root = tmp_path / "set"
    write_set(root, writer, SHAPES, categorical_threshold=threshold)
    for cls in (fsfast.LazyReferenceMapper, LazyReferenceMapper):
        check_rows(cls(str(root), engine=reader), SHAPES)
    # Changed by the reading engine: rows added, replaced and removed.
    mapper = fsfast.LazyReferenceMapper(
        str(root), engine=reader, categorical_threshold=threshold
    )
    changed = {field: dict(rows) for field, rows in SHAPES.items()}
    changed["raws"][1] = [URL, 2, 2]
    changed["urls"][1] = b"new"
    changed["mixed"][3] = [URL, 5, 1]
    changed["categories"][0] = None
    mapper["raws/1"] = changed["raws"][1]
    mapper["urls/1"] = changed["urls"][1]
    mapper["mixed/3"] = changed["mixed"][3]
    del mapper["categories/0"]
    mapper.flush()
    for cls in (fsfast.LazyReferenceMapper, LazyReferenceMapper):
        for again in ENGINES:
            check_rows(cls(str(root), engine=again), changed)


# spec: none
# fsfast's rule: ``create`` gives our mapper.
def test_create_gives_our_mapper(tmp_path):
    mapper = write_set(tmp_path / "set", None, SHAPES)
    assert type(mapper) is _reference_parquet.ParquetMapper
    assert fsfast.LazyReferenceMapper is _reference_parquet.ParquetMapper
    check_rows(mapper, SHAPES)
    ref = fsfast.ReferenceFileSystem(
        str(tmp_path / "set"), fs=Fixtures(), skip_instance_cache=True
    )
    assert ref.cat_file("urls/1") == contents(URL)[1:3]


# spec: none
# As fsspec's: ``create`` deletes what is at its root.
def test_create_deletes_what_is_at_its_root(tmp_path):
    (tmp_path / "set" / "old").mkdir(parents=True)
    (tmp_path / "set" / "old" / "file").write_bytes(b"x")
    fsfast.LazyReferenceMapper.create(str(tmp_path / "set"))
    assert [p.name for p in (tmp_path / "set").iterdir()] == [".zmetadata"]


@pytest.mark.parametrize(
    "kwargs, error",
    [
        ({"record_size": 0}, ValueError),
        ({"record_size": -5}, ValueError),
        ({"record_size": 2.5}, TypeError),
        ({"engine": None, "no_engine": True}, ImportError),
    ],
)
# spec: none
# fsfast's rule: nothing is deleted when no set can be made.
def test_create_refuses_before_it_deletes(tmp_path, monkeypatch, kwargs, error):
    if kwargs.pop("no_engine", False):
        monkeypatch.setattr(_reference_parquet, "_ENGINES", ())
    (tmp_path / "file").write_bytes(b"x")
    with pytest.raises(error):
        fsfast.LazyReferenceMapper.create(str(tmp_path), **kwargs)
    assert (tmp_path / "file").read_bytes() == b"x"


@pytest.mark.parametrize("asynchronous", MODES)
# spec: none
# fsfast's rule: partitions are written to the filesystem of the mapper, also
# when fsspec's registry has another one for its protocol.
def test_a_set_is_written_to_its_own_filesystem(asynchronous):
    fs = fsfast.MemoryFileSystem(
        global_store=False, skip_instance_cache=True, asynchronous=asynchronous
    )
    mapper = write_set("/sets/own", ENGINES[0], SHAPES, fs=fs)
    assert "/sets/own/urls/refs.0.parq" in fs.find("/sets")
    assert not fsspec.filesystem("memory").exists("/sets/own")
    check_rows(mapper, SHAPES)
    check_rows(fsfast.LazyReferenceMapper("/sets/own", fs), SHAPES)


# spec: none
# fsfast's rule: ``flush`` to another location, on the same filesystem.
def test_flush_to_another_location(tmp_path):
    mapper = fsfast.LazyReferenceMapper.create(str(tmp_path / "a"), record_size=4)
    mapper["urls/.zarray"] = json.dumps(ZARRAY).encode()
    mapper["urls/0"] = [URL, 0, 2]
    (tmp_path / "b").mkdir()
    mapper.flush(base_url=str(tmp_path / "b"))
    assert fsfast.LazyReferenceMapper(str(tmp_path / "b"))["urls/0"] == [URL, 0, 2]


# spec: none
# fsspec's parameters: with ``storage_options`` the partitions go to another
# filesystem, and so does the directory (fsspec makes that one on its own).
def test_flush_to_another_filesystem(tmp_path, monkeypatch):
    mapper = fsfast.LazyReferenceMapper.create(str(tmp_path / "a"), record_size=4)
    mapper[".zgroup"] = b'{"zarr_format": 2}'
    mapper["v/.zarray"] = json.dumps(
        {"shape": [2], "chunks": [1], "dtype": "<i4", "zarr_format": 2}
    ).encode()
    mapper["v/0"] = ["memory://x", 1, 4]
    mapper["v/1"] = ["memory://y"]

    def no_directory_here(path, **kwargs):
        raise AssertionError(f"made {path} on the mapper's own filesystem")

    for name in ("mkdirs", "makedirs"):
        monkeypatch.setattr(mapper.fs, name, no_directory_here)
    memory = fsspec.filesystem("memory")
    root = "/flush-elsewhere"
    try:
        mapper.write("v", 0, f"memory:/{root}", {"skip_instance_cache": True})
        assert memory.find(root) == [f"{root}/v/refs.0.parq"]
    finally:
        if memory.exists(root):
            memory.rm(root, recursive=True)
