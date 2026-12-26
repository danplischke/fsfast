"""Writing through the whole-file caches of ``fsfast._cached``: T13, T21 and
the write half of T25 of the cache plan (docs/phases/cache-plan.md, section 6).

T1 with generated writes, appends and updates is in
``test_cache_contract.py``.
"""

from __future__ import annotations

import asyncio
import errno
import gc
import gzip
import importlib
import multiprocessing
import os
import pickle
import shutil
import time
from pathlib import Path

import fsspec
import ledger
import pytest
from cache_harness import AsyncTargetFS, TargetFS, reset_accounts, target
from fsfast import _cache_store as store_mod
from fsfast._cached import SimpleCacheFileSystem, WholeFileCacheFileSystem
from fsspec.core import OpenFile, OpenFiles

CLASSES = (SimpleCacheFileSystem, WholeFileCacheFileSystem)
both = pytest.mark.parametrize("cls", CLASSES, ids=["simplecache", "filecache"])

OLD = b"o" * 100
NEW = b"n" * 100


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


class Recording(TargetFS):
    """Logs uploads; ``hook(rpath)`` runs before each, and may raise."""

    protocol = "recording"
    hook = None

    def put_file(self, lpath, rpath, **kwargs):
        path = self._strip_protocol(rpath)
        self.store.log.append(("put_file", path))
        if self.hook is not None:
            self.hook(path)
        super().put_file(lpath, rpath)


def filled(files=None, cls=Recording, **kwargs):
    fs = target(cls, **kwargs)
    fs.store.files.update(files or {})
    return fs


def make(cls, fs, storage, **kwargs):
    return cls(fs=fs, cache_storage=str(storage), skip_instance_cache=True, **kwargs)


def listed(storage, sub) -> list[str]:
    path = os.path.join(storage, ".fsfast", sub)
    return os.listdir(path) if os.path.isdir(path) else []


def refuse(*paths, error=PermissionError):
    def hook(path):
        if path in paths:
            raise error(f"refused {path}")

    return hook


def kept(caught, caplog) -> list[Path]:
    """The files that the error's note names."""
    notes = getattr(caught.value, "__notes__", None)
    text = "\n".join(notes) if notes else caplog.text
    names = [line.partition(" is kept in ")[2] for line in text.splitlines()]
    return [Path(name) for name in names if name]


def write(fs, path, data, mode="wb"):
    with fs.open(path, mode) as f:
        f.write(data)


def uploads(fs) -> list[str]:
    return [path for op, path in fs.store.log if op == "put_file"]


# ---------------------------------------------------------------------------
# T13: a failed upload.


@pytest.mark.parametrize("error", [PermissionError, KeyboardInterrupt])
@both
# spec: none
# docs/phases/cache-plan.md, T13 (B5) and 7.5: moved to failed/.
def test_t13_a_failed_upload_keeps_the_data(cls, error, tmp_path, caplog):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    fs.hook = refuse("d/a", error=error)
    with pytest.raises(error) as caught:
        write(cache, "d/a", NEW)
    (path,) = kept(caught, caplog)
    assert path.parent == tmp_path / "c" / ".fsfast" / "failed"
    assert path.read_bytes() == NEW
    assert listed(tmp_path / "c", "tmp") == []
    assert not cache._check_file("d/a")
    assert cache.cat_file("d/a") == OLD


@both
# spec: none
# fsspec's cache_storage="TMP" (cached.py): removed with the instance, also
# after a write. Windows cannot remove a directory whose lock is still held.
def test_temporary_storage_goes_after_a_write(cls):
    fs = filled()
    cache = cls(fs=fs, skip_instance_cache=True)
    storage = cache.storage[-1]
    write(cache, "d/a", NEW)
    assert (os.getpid(), storage) in store_mod._writers
    del cache
    gc.collect()
    assert not os.path.exists(storage)
    assert (os.getpid(), storage) not in store_mod._writers


@both
# spec: none
# docs/phases/cache-plan.md, T13: also with TMP storage after the instance is
# gone.
def test_t13_the_data_outlives_temporary_storage(cls, caplog):
    fs = filled()
    cache = cls(fs=fs, skip_instance_cache=True)
    storage = cache.storage[-1]
    fs.hook = refuse("d/a")
    with pytest.raises(PermissionError) as caught:
        write(cache, "d/a", NEW)
    (path,) = kept(caught, caplog)
    del cache, caught
    gc.collect()
    try:
        assert not os.path.exists(storage)
        assert path.read_bytes() == NEW
    finally:
        shutil.rmtree(path.parent, ignore_errors=True)


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: the data is never lost, also when it cannot
# be moved to failed/.
def test_t13_data_that_cannot_be_moved_stays(cls, caplog, monkeypatch):
    fs = filled()
    cache = cls(fs=fs, skip_instance_cache=True)
    fs.hook = refuse("d/a")

    def full(*args, **kwargs):
        raise OSError(errno.ENOSPC, "no space")

    monkeypatch.setattr(shutil, "move", full)
    with pytest.raises(PermissionError) as caught:
        write(cache, "d/a", NEW)
    (path,) = kept(caught, caplog)
    storage = cache.storage[-1]
    del cache, caught
    gc.collect()
    try:
        assert path.read_bytes() == NEW
    finally:
        shutil.rmtree(storage, ignore_errors=True)


@both
# spec: none
# docs/phases/cache-plan.md, T13: a file whose own flush failed is not
# complete, so it is kept and never uploaded.
def test_t13_a_failed_flush_is_not_uploaded(cls, tmp_path, caplog):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")

    class Full:
        def __init__(self, file):
            self.file = file

        def __getattr__(self, name):
            return getattr(self.file, name)

        def close(self):
            self.file.close()
            raise OSError(errno.ENOSPC, "no space")

    with cache.transaction:
        f = cache.open("d/a", "wb")
        f.write(NEW)
        f.fh = Full(f.fh)
        with pytest.raises(OSError) as caught:
            f.close()
        f.close()
        # What was not uploaded is no longer a file of the transaction.
        if cls is SimpleCacheFileSystem:
            assert cache.ls("d") == [fs.info("d/a")]
    assert uploads(fs) == []
    assert fs.store.files == {"d/a": OLD}
    (path,) = kept(caught, caplog)
    assert path.read_bytes() == NEW


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: dropped before and after the upload, also
# when it fails with the target already changed.
def test_t13_an_upload_that_fails_halfway_leaves_no_entry(cls, tmp_path):
    seen = []
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")

    def halfway(path):
        seen.append(bool(cache._check_file(path)))
        # A reader that comes while the upload is under way.
        assert cache.cat_file(path) == OLD
        fs.store.files[path] = b"half"
        raise OSError("broke")

    assert cache.cat_file("d/a") == OLD
    fs.hook = halfway
    with pytest.raises(OSError, match="broke"):
        write(cache, "d/a", NEW)
    assert seen == [False]
    assert cache.cat_file("d/a") == b"half"


# ---------------------------------------------------------------------------
# What a successful write publishes.


# spec: none
# docs/phases/cache-plan.md, 7.5: simplecache publishes the written file.
def test_simplecache_publishes_what_it_wrote(tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    write(cache, "d/a", NEW)
    fs.store.log.clear()
    assert cache.cat_file("d/a") == NEW
    assert fs.store.log == []
    assert listed(tmp_path / "c", "tmp") == []


# spec: none
# docs/phases/cache-plan.md, 7.5 and R9: filecache only drops the entry.
def test_filecache_fetches_what_it_wrote(tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    write(cache, "d/a", NEW)
    assert not cache._check_file("d/a")
    assert cache.cat_file("d/a") == NEW
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("inner", ["before", "after"])
# spec: none
# docs/phases/cache-plan.md, R8: with two writers of one path, neither
# publishes a file that may not be the target's.
def test_two_writers_of_one_path(inner, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c")
    other = make(SimpleCacheFileSystem, fs, tmp_path / "c")

    class Racing(Recording):
        protocol = "recording"

        def put_file(self, lpath, rpath, **kwargs):
            if inner == "after":
                super().put_file(lpath, rpath)
            self.__class__ = Recording
            write(other, "d/a", b"second writer")
            if inner == "before":
                super(Recording, self).put_file(lpath, rpath)

    fs.__class__ = Racing
    write(cache, "d/a", NEW)
    want = NEW if inner == "before" else b"second writer"
    assert fs.store.files["d/a"] == want
    assert cache.cat_file("d/a") == want
    assert other.cat_file("d/a") == want


# spec: none
# docs/phases/cache-plan.md, R7: publishing does not wait for a fill.
def test_publishing_does_not_wait_for_a_held_entry(tmp_path):
    fs = filled()
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c")
    lock = cache._store.lock(cache.hash_name("d/a"))
    assert lock.acquire(0)
    start = time.monotonic()
    try:
        write(cache, "d/a", NEW)
    finally:
        lock.release()
    assert time.monotonic() - start < 3
    assert not cache._check_file("d/a")
    assert listed(tmp_path / "c", "tmp") == []


# spec: none
# docs/phases/cache-plan.md, 7.5: a publish that fails does not fail a write
# that reached the target.
def test_a_failed_publish_does_not_fail_the_write(tmp_path, monkeypatch):
    fs = filled()
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c")

    def full(*args):
        raise OSError(errno.ENOSPC, "no space")

    # The flush of the file that is published.
    monkeypatch.setattr(os, "fsync", full)
    monkeypatch.setattr(cache._store, "_flush_dir", lambda sub: None)
    write(cache, "d/a", NEW)
    assert fs.store.files["d/a"] == NEW
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("compression", ["gzip", "infer"])
# spec: none
# docs/phases/cache-plan.md, 5: an entry holds the decompressed file, which a
# write does not have.
def test_a_compressed_write_is_not_published(compression, tmp_path):
    path = "d/a.gz"
    fs = filled({path: gzip.compress(OLD)})
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c", compression=compression)
    write(cache, path, gzip.compress(NEW))
    assert not cache._check_file(path)
    assert cache.cat_file(path) == NEW


@both
# spec: none
# fsspec's OpenFile (core.py) compresses around the file it opens.
def test_writing_with_open_files_compression(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with OpenFile(cache, "d/a.gz", mode="wt", compression="gzip") as f:
        f.write("text")
    assert gzip.decompress(fs.store.files["d/a.gz"]) == b"text"
    with OpenFile(cache, "d/a.gz", mode="ab", compression="gzip") as f:
        f.write(b" more")
    assert gzip.decompress(fs.store.files["d/a.gz"]) == b"text more"


# ---------------------------------------------------------------------------
# T21: append, update and truncate modes.

MODES = {
    "ab": (b"+new", OLD + b"+new"),
    "a+b": (b"+new", OLD + b"+new"),
    "r+b": (b"new", b"new" + OLD[3:]),
    "w+b": (b"new", b"new"),
}


@pytest.mark.parametrize("mode", MODES)
@both
# spec: none
# docs/phases/cache-plan.md, T21: the published entry is never modified in
# place.
def test_t21_the_published_entry_is_not_modified(cls, mode, tmp_path):
    data, want = MODES[mode]
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with cache.open("d/a", "rb") as reader:
        entry = reader.name
        with cache.open("d/a", mode) as f:
            assert f.name != entry
            f.write(data)
            f.flush()
            assert Path(entry).read_bytes() == OLD
            assert cache.cat_file("d/a") == OLD
        assert reader.read() == OLD
    assert fs.store.files["d/a"] == want
    assert cache.cat_file("d/a") == want
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("mode", ["ab", "r+b"])
@both
# spec: none
# docs/phases/cache-plan.md, 7.5: "the current content" is the target's, also
# when the entry is stale.
def test_t21_the_current_content_is_the_targets(cls, mode, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    fs.store.files.update({"d/a": b"changed by another", "d/only": b"there"})
    for path in ("d/a", "d/only"):
        before = fs.store.files[path]
        with cache.open(path, mode) as f:
            f.seek(0, os.SEEK_END)
            f.write(b"!")
        assert fs.store.files[path] == before + b"!"


@both
# spec: none
# fsspec's _open (cached.py): append needs no file, update does.
def test_t21_a_missing_file(cls, tmp_path):
    fs = filled({"d/sub/c": OLD})
    cache = make(cls, fs, tmp_path / "c")
    write(cache, "d/new", NEW, "ab")
    write(cache, "d/new2", NEW, "a+b")
    assert fs.store.files["d/new"] == fs.store.files["d/new2"] == NEW
    with pytest.raises(FileNotFoundError):
        cache.open("d/none", "r+b")
    for mode in ("ab", "r+b"):
        with pytest.raises(IsADirectoryError):
            cache.open("d/sub", mode)
    assert uploads(fs) == ["d/new", "d/new2"]
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("fault", ["info", "halfway", "short"])
@both
# spec: none
# docs/phases/cache-plan.md, T3 and T13: an append must not upload a file that
# lacks what the target had.
def test_t21_a_failed_download_uploads_nothing(cls, fault, tmp_path):
    class Faulty(Recording):
        protocol = "faulty"

        def info(self, path, **kwargs):
            if fault == "info":
                raise PermissionError("no metadata")
            return super().info(path)

        def get_file(self, rpath, lpath, **kwargs):
            if fault == "short":
                Path(lpath).write_bytes(OLD[:10])
            else:
                super().get_file(rpath, lpath)

    fs = filled({"d/a": OLD}, Faulty)
    if fault == "halfway":
        fs.store.fail_once("get_file")
    cache = make(cls, fs, tmp_path / "c")
    with pytest.raises(OSError):
        cache.open("d/a", "ab")
    assert fs.store.files == {"d/a": OLD}
    assert uploads(fs) == []
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# fsspec's spec.py: "x" is exclusive writing.
def test_exclusive_writing(cls, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with pytest.raises(FileExistsError):
        cache.open("d/a", "xb")
    write(cache, "d/b", NEW, "xb")
    assert fs.store.files == {"d/a": OLD, "d/b": NEW}
    with cache.transaction:
        write(cache, "d/c", NEW, "xb")
        with pytest.raises(FileExistsError):
            cache.open("d/c", "xb")
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("mode", ["ab", "r+b"])
@both
# spec: none
# docs/phases/cache-plan.md, 5: with compression= the local file would be
# decompressed, and uploading it would change the file's format.
def test_appending_to_a_compressed_file_is_refused(cls, mode, tmp_path):
    fs = filled({"d/a.gz": gzip.compress(OLD)})
    cache = make(cls, fs, tmp_path / "c", compression="infer")
    with pytest.raises(NotImplementedError):
        cache.open("d/a.gz", mode)
    assert uploads(fs) == []


# ---------------------------------------------------------------------------
# Transactions.


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: a transaction commits with one put.
def test_a_transaction_commits_with_one_put(cls, tmp_path, monkeypatch):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    calls = []
    real = fs.put
    monkeypatch.setattr(fs, "put", lambda *a, **k: (calls.append(a[1]), real(*a, **k)))
    with cache.transaction:
        write(cache, "d/a", NEW)
        write(cache, "d/b", OLD)
        assert uploads(fs) == []
    assert calls == [["d/a", "d/b"]]
    assert fs.store.files == {"d/a": NEW, "d/b": OLD}
    fs.store.log.clear()
    assert [cache.cat_file("d/a"), cache.cat_file("d/b")] == [NEW, OLD]
    assert bool(fs.store.log) == (cls is WholeFileCacheFileSystem)
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("plain_start", [False, True])
@both
# spec: none
# docs/phases/cache-plan.md, T25: a failed commit; 7.5: drops and discards,
# and keeps what was written.
def test_t25_a_failed_commit(cls, plain_start, tmp_path, caplog):
    files = {"d/a": OLD, "d/b": OLD, "d/c": OLD}
    fs = filled(files)
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat(list(files)) == files
    fs.hook = refuse("d/b")

    def run():
        for path, data in (("d/a", b"A"), ("d/b", b"B"), ("d/c", b"C")):
            write(cache, path, data)

    with pytest.raises(PermissionError) as caught:
        if plain_start:
            cache.start_transaction()
            run()
            cache.end_transaction()
        else:
            with cache.transaction:
                run()
    # What the put did before it failed.
    assert fs.store.files == {"d/a": b"A", "d/b": OLD, "d/c": OLD}
    assert sorted(p.read_bytes() for p in kept(caught, caplog)) == [b"A", b"B", b"C"]
    assert listed(tmp_path / "c", "tmp") == []
    for path in files:
        assert cache.cat_file(path) == fs.store.files[path]
    # The transaction is over: the next write is uploaded at once.
    write(cache, "d/c", NEW)
    assert fs.store.files["d/c"] == NEW


@pytest.mark.parametrize("how", ["exception", "discard"])
@both
# spec: none
# docs/phases/cache-plan.md, T25: rollback.
def test_t25_rollback(cls, how, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    if how == "exception":
        with pytest.raises(KeyError), cache.transaction:
            write(cache, "d/a", NEW)
            write(cache, "d/b", NEW, "ab")
            f = cache.open("d/c", "wb")
            f.write(NEW)
            raise KeyError("abandon")
    else:
        cache.start_transaction()
        write(cache, "d/a", NEW)
        cache.transaction.complete(commit=False)
    assert fs.store.files == {"d/a": OLD}
    assert uploads(fs) == []
    assert listed(tmp_path / "c", "tmp") == []
    assert cache.cat_file("d/a") == OLD
    write(cache, "d/a", NEW)
    assert fs.store.files["d/a"] == NEW


@both
# spec: none
# A file that the user never closed is complete on commit, not cut off at what
# happened to be flushed.
def test_a_commit_closes_what_is_open(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with cache.transaction:
        f = cache.open("d/a", "wb")
        f.write(NEW)
    assert fs.store.files == {"d/a": NEW}
    assert f.closed


@pytest.mark.parametrize("second", ["wb", "ab", "r+b"])
@both
# spec: none
# fsspec's simplecache (cached.py): the writes of one path in a transaction are
# one local file.
def test_one_path_twice_in_a_transaction(cls, second, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    want = {"wb": b"2", "ab": b"first2", "r+b": b"2irst"}[second]
    with cache.transaction:
        write(cache, "d/a", b"first")
        write(cache, "d/a", b"2", second)
        if cls is SimpleCacheFileSystem:
            assert cache.info("d/a")["size"] == len(want)
            assert cache.ls("d", detail=False).count("d/a") == 2  # target and new
    assert fs.store.files == {"d/a": want}
    assert uploads(fs) == ["d/a"]
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: two files of one path still open; the one
# opened last wins.
def test_two_open_files_of_one_path_in_a_transaction(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with cache.transaction:
        first = cache.open("d/a", "wb")
        first.write(b"first")
        second = cache.open("d/a", "ab")
        second.write(b"+second")
    assert fs.store.files == {"d/a": b"first+second"}
    assert uploads(fs) == ["d/a"]
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# docs/phases/cache-plan.md, T21: an update inside a transaction is committed.
def test_t21_update_in_a_transaction(cls, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with cache.transaction:
        write(cache, "d/a", b"new", "r+b")
        assert fs.store.files == {"d/a": OLD}
    assert fs.store.files == {"d/a": b"new" + OLD[3:]}


# ---------------------------------------------------------------------------
# open_many and commit_many.


def many(cache, paths, mode):
    return OpenFiles([OpenFile(cache, p, mode) for p in paths], mode=mode, fs=cache)


@pytest.mark.parametrize("mode", ["wb", "w", "ab", "r+b"])
@both
# spec: none
# docs/phases/cache-plan.md, T21: open_many for writing.
def test_t21_open_many(cls, mode, tmp_path):
    fs = filled({"d/a": OLD, "d/b": OLD})
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat(["d/a", "d/b"]) == {"d/a": OLD, "d/b": OLD}
    entry = cache._check_file("d/a")
    entry = Path(entry[1] if isinstance(entry, tuple) else entry)
    data = "new" if mode == "w" else b"new"
    with entry.open("rb") as reader, many(cache, ["d/a", "d/b"], mode) as files:
        for f in files:
            f.write(data)
            f.flush()
        assert reader.read() == OLD
        assert uploads(fs) == []
    want = {"ab": OLD + b"new", "r+b": b"new" + OLD[3:]}.get(mode, b"new")
    assert fs.store.files == {"d/a": want, "d/b": want}
    assert cache.cat(["d/a", "d/b"]) == fs.store.files
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# fsspec's open_many (cached.py) gives one local file for one path.
def test_open_many_with_a_path_twice(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with many(cache, ["d/a", "d/a"], "wb") as (first, second):
        first.write(b"1")
        second.write(b"2")
    assert fs.store.files == {"d/a": b"12"}
    assert uploads(fs) == ["d/a"]
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# docs/phases/cache-plan.md, T13 through commit_many.
def test_t13_a_failed_commit_many(cls, tmp_path, caplog):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    fs.hook = refuse("d/b")
    batch = many(cache, ["d/a", "d/b", "d/c"], "wb")
    with pytest.raises(PermissionError) as caught, batch as files:
        for f in files:
            f.write(NEW)
    assert [p.read_bytes() for p in kept(caught, caplog)] == [NEW] * 3
    assert listed(tmp_path / "c", "tmp") == []
    assert not cache._check_file("d/a")


@both
# spec: none
# fsspec's OpenFiles.__exit__ (core.py) commits also when the body raised.
def test_open_many_with_an_exception_in_the_body(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with pytest.raises(KeyError), many(cache, ["d/a"], "wb") as files:
        files[0].write(b"partial")
        raise KeyError("abandon")
    assert fs.store.files == {"d/a": b"partial"}


@both
# spec: none
# fsspec's LocalTempFile (cached.py) uploads when it is closed.
def test_open_many_file_closed_early(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with many(cache, ["d/a", "d/b"], "wb") as (a, b):
        a.write(b"a")
        a.close()
        assert uploads(fs) == ["d/a"]
        b.write(b"b")
    assert uploads(fs) == ["d/a", "d/b"]


@pytest.mark.parametrize("commit", [True, False])
@both
# spec: none
# fsspec's Transaction (transaction.py): files opened inside are deferred, as
# they are on the uncached target.
def test_open_many_in_a_transaction(cls, commit, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    try:
        with cache.transaction:
            with many(cache, ["d/a", "d/b"], "wb") as files:
                for f in files:
                    f.write(NEW)
            assert uploads(fs) == []
            if not commit:
                raise KeyError("abandon")
    except KeyError:
        pass
    assert uploads(fs) == (["d/a", "d/b"] if commit else [])
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# docs/phases/cache-plan.md, T13: a file that cannot be opened leaves nothing.
def test_open_many_that_fails_to_open(cls, tmp_path):
    fs = filled({"d/a": OLD, "d/b": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with pytest.raises(FileNotFoundError), many(cache, ["d/a", "d/none"], "r+b"):
        pass
    assert uploads(fs) == []
    assert listed(tmp_path / "c", "tmp") == []


# ---------------------------------------------------------------------------
# Async targets and open_async.


class Writer:
    def __init__(self, fs, path, fail):
        self.fs, self.path, self.fail, self.data = fs, path, fail, b""

    async def write(self, data):
        self.data += data
        self.fs.store.files[self.path] = self.data

    async def close(self):
        if self.fail:
            raise OSError("broke on close")

    async def __aenter__(self):
        return self

    async def __aexit__(self, *args):
        await self.close()


class Streaming(AsyncTargetFS):
    protocol = "streaming"
    fail = False

    async def open_async(self, path, mode="rb", **kwargs):
        return Writer(self, self._strip_protocol(path), self.fail)


@pytest.mark.parametrize("fail", [False, True])
@both
# spec: none
# docs/phases/cache-plan.md, 7.5: every mutation drops before and after.
def test_writing_with_open_async(cls, fail, tmp_path):
    fs = filled({"d/a": OLD}, Streaming)
    fs.fail = fail
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD

    async def run():
        async with await cache.open_async("d/a", "wb") as f:
            assert not cache._check_file("d/a")
            # A reader that comes before the write ends.
            assert cache.cat_file("d/a") == OLD
            await f.write(NEW)

    if fail:
        with pytest.raises(OSError, match="broke"):
            asyncio.run(run())
    else:
        asyncio.run(run())
    assert cache.cat_file("d/a") == NEW


@both
# spec: none
# docs/phases/cache-plan.md, 1: over async targets.
def test_writing_to_an_async_target(cls, tmp_path):
    fs = filled({"d/a": OLD}, AsyncTargetFS)
    cache = make(cls, fs, tmp_path / "c")
    write(cache, "d/a", b"+", "ab")
    with cache.transaction:
        write(cache, "d/b", NEW)
    assert fs.store.files == {"d/a": OLD + b"+", "d/b": NEW}
    assert cache.cat(["d/a", "d/b"]) == fs.store.files

    async def on_a_loop():
        write(cache, "d/c", NEW)

    fs2 = filled(world="other")
    cache = make(cls, fs2, tmp_path / "s")
    asyncio.run(on_a_loop())
    assert fs2.store.files == {"d/c": NEW}


# ---------------------------------------------------------------------------
# T25: the surface.


# spec: none
# docs/phases/cache-plan.md, T25: chained URLs.
def test_t25_writing_through_a_chained_url(tmp_path, monkeypatch):
    registry = importlib.import_module("fsspec.registry")
    monkeypatch.setitem(registry._registry, "simplecache", SimpleCacheFileSystem)
    monkeypatch.setitem(registry._registry, "cachetest", TargetFS)
    # The instance that the URLs resolve to.
    target_options = {"world": "written-through-a-url"}
    fs = TargetFS(**target_options)
    options = {"cache_storage": str(tmp_path / "c"), "skip_instance_cache": True}
    url = "simplecache::cachetest://d/a"
    with fsspec.open(url, "wb", simplecache=options, cachetest=target_options) as f:
        f.write(NEW)
    with fsspec.open(url, "ab", simplecache=options, cachetest=target_options) as f:
        f.write(b"+")
    with fsspec.open_files(
        ["simplecache::cachetest://d/b"],
        "wb",
        simplecache=options,
        cachetest=target_options,
    ) as files:
        files[0].write(b"b")
    assert fs.store.files == {"d/a": NEW + b"+", "d/b": b"b"}
    local = fsspec.open_local(url, simplecache=options, cachetest=target_options)
    assert Path(local).read_bytes() == NEW + b"+"


def write_in_child(blob, queue):
    f = pickle.loads(blob)
    f.write(b" and the child")
    f.close()
    queue.put(f.fs.fs.store.files)


@both
# spec: none
# docs/phases/cache-plan.md, T25: pickling to a spawn child. fsspec's
# LocalTempFile.__reduce__ (cached.py) continues where the writer was.
def test_t25_a_pickled_file_in_a_spawned_child(cls, tmp_path):
    fs = filled(cls=TargetFS)
    cache = make(cls, fs, tmp_path / "c")
    f = cache.open("d/a", "wb")
    f.write(b"the parent")
    context = multiprocessing.get_context("spawn")
    queue = context.Queue()
    child = context.Process(target=write_in_child, args=(pickle.dumps(f), queue))
    child.start()
    files = queue.get(timeout=120)
    child.join(120)
    assert files == {"d/a": b"the parent and the child"}
    f.close()
    assert fs.store.files == files
    assert cache.cat_file("d/a") == files["d/a"]
    assert listed(tmp_path / "c", "tmp") == []


@both
# spec: none
# docs/phases/cache-plan.md, T13 for a pickled file: a failure keeps a copy and
# leaves the original usable.
def test_a_pickled_file_that_fails(cls, tmp_path, caplog):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    f = cache.open("d/a", "wb")
    f.write(NEW)
    copy = pickle.loads(pickle.dumps(f))
    copy.fs.fs.hook = refuse("d/a")
    with pytest.raises(PermissionError) as caught:
        copy.close()
    (path,) = kept(caught, caplog)
    assert path.read_bytes() == NEW
    f.close()
    assert fs.store.files == {"d/a": NEW}


def die() -> None:
    os._exit(9)


def write_and_die(cls, root, stage):
    fs = filled({"d/a": OLD, "d/b": OLD})
    cache = make(cls, fs, root)
    cache.cat(["d/a", "d/b"])

    def crash(here):
        if here == stage:
            die()

    if stage == "second-upload":
        fs.hook = lambda path: path == "d/b" and die()
    else:
        store_mod._crash_point = crash
    with cache.transaction:
        write(cache, "d/a", NEW)
        write(cache, "d/b", NEW)


@pytest.mark.parametrize(
    "stage", ["second-upload", "temp-written", "data-renamed", "record-written"]
)
@both
# spec: none
# docs/phases/cache-plan.md, T2 for a commit: nothing wrong is served and what
# was not uploaded is still there.
def test_killed_during_a_commit(cls, stage, tmp_path):
    if cls is WholeFileCacheFileSystem and stage != "second-upload":
        pytest.skip("filecache publishes nothing that it wrote")
    context = multiprocessing.get_context("spawn")
    child = context.Process(target=write_and_die, args=(cls, str(tmp_path), stage))
    child.start()
    child.join(120)
    assert child.exitcode == 9
    uploaded = {"d/a": NEW, "d/b": OLD if stage == "second-upload" else NEW}
    cache = make(cls, filled(uploaded), tmp_path)
    assert cache.cat(["d/a", "d/b"]) == uploaded
    if stage == "second-upload":
        temps = listed(tmp_path, "tmp")
        assert [(tmp_path / ".fsfast" / "tmp" / n).read_bytes() for n in temps] == [
            NEW,
            NEW,
        ]


# ---------------------------------------------------------------------------
# What writing costs.


# spec: none
# docs/phases/cache-plan.md, 7.5 and CLAUDE.md "Resource accounting".
def test_write_requests(tmp_path):
    def requests(cache, call) -> int:
        cache.fs.store.log.clear()
        call()
        return len(cache.fs.store.log)

    class OneRequest(Recording):
        """``get_file`` asks nothing first."""

        protocol = "onerequestwrite"

        def get_file(self, rpath, lpath, **kwargs):
            path = self._strip_protocol(rpath)
            Path(lpath).write_bytes(self.read_data("get_file", path, None, None))

    fs = filled(cls=OneRequest)
    simple = make(SimpleCacheFileSystem, fs, tmp_path / "s")
    ledger.gate(
        "cache.simple.write.requests",
        requests(simple, lambda: write(simple, "d/a", NEW)),
    )
    ledger.gate(
        "cache.simple.read_after_write.requests",
        requests(simple, lambda: simple.cat_file("d/a")),
    )
    whole = make(WholeFileCacheFileSystem, fs, tmp_path / "w")
    write(whole, "d/b", NEW)
    ledger.gate(
        "cache.whole.read_after_write.requests",
        requests(whole, lambda: whole.cat_file("d/b")),
    )
    ledger.gate(
        "cache.whole.append.requests",
        requests(whole, lambda: write(whole, "d/b", b"+", "ab")),
    )


@pytest.mark.parametrize("mode", ["wb", "w"])
@both
# spec: none
# fsspec's LocalTempFile.close (cached.py): a handle that the writer closed
# itself is uploaded all the same.
def test_the_handle_closed_by_its_user(cls, mode, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    with cache.open("d/a", mode) as f:
        f.write("x" if mode == "w" else b"x")
        f.close()
    assert fs.store.files == {"d/a": b"x"}


@both
# spec: none
# docs/phases/cache-plan.md, T13: an open_many that fails leaves the writes of
# the transaction as they were.
def test_a_failed_open_many_keeps_the_pending_writes(cls, tmp_path):
    fs = filled({"d/b": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with cache.transaction:
        write(cache, "d/a", b"pending")
        fs.store.fail_once("get_file")
        batch = many(cache, ["d/a", "d/b"], "ab")
        with pytest.raises(OSError, match="halfway"), batch:
            pass
    assert fs.store.files == {"d/a": b"pending", "d/b": OLD}


@both
# spec: none
# docs/phases/cache-plan.md, T13: fsspec's OpenFiles.__exit__ (core.py) closes
# the files of an "r+" batch one by one and stops at the first failure; the
# others are kept too.
def test_t13_a_failed_update_of_many(cls, tmp_path, caplog):
    fs = filled({"d/a": OLD, "d/b": OLD, "d/c": OLD})
    cache = make(cls, fs, tmp_path / "c")
    fs.hook = refuse("d/a")
    batch = many(cache, ["d/a", "d/b", "d/c"], "r+b")
    with pytest.raises(PermissionError) as caught, batch as files:
        for f in files:
            f.write(b"new")
    want = b"new" + OLD[3:]
    assert [p.read_bytes() for p in kept(caught, caplog)] == [want] * 3
    assert listed(tmp_path / "c", "tmp") == []
    assert uploads(fs) == ["d/a"]


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: dropped also when the stream cannot be opened.
def test_open_async_that_fails_to_open(cls, tmp_path):
    class Broken(AsyncTargetFS):
        protocol = "brokenstream"

        async def open_async(self, path, mode="rb", **kwargs):
            assert cache.cat_file("d/a") == OLD
            self.store.files["d/a"] = b""
            raise OSError("broke on open")

    cache = make(cls, filled({"d/a": OLD}, Broken), tmp_path / "c")
    with pytest.raises(OSError, match="broke"):
        asyncio.run(cache.open_async("d/a", "wb"))
    assert cache.cat_file("d/a") == b""


@pytest.mark.skipif(os.name != "posix", reason="needs fork")
@both
# spec: none
# docs/phases/cache-plan.md, 7.6 and R1: a forked child neither removes nor
# publishes the file that its parent holds open.
def test_a_forked_child_that_closes_the_parents_file(cls, tmp_path):
    fs = filled()
    cache = make(cls, fs, tmp_path / "c")
    f = cache.open("d/a", "wb")
    f.write(NEW)
    f.flush()
    local = f.name
    pid = os.fork()
    if pid == 0:
        status = 1
        try:
            f.close()
            if os.path.exists(local) and not cache._check_file("d/a"):
                status = 0
        finally:
            os._exit(status)
    assert os.waitpid(pid, 0)[1] == 0
    f.write(b"+parent")
    f.close()
    assert fs.store.files == {"d/a": NEW + b"+parent"}
    assert listed(tmp_path / "c", "tmp") == []


@pytest.mark.parametrize("backend", ["local", "memory"])
@both
# spec: none
# docs/phases/cache-plan.md, 1: over every fsfast backend.
def test_writing_over_fsfast_backends(cls, backend, tmp_path):
    import fsfast

    if backend == "local":
        fs = fsfast.LocalFileSystem(skip_instance_cache=True)
        root = str(tmp_path / "t").replace(os.sep, "/")
    else:
        fs = fsfast.MemoryFileSystem(skip_instance_cache=True)
        root = f"/cache-write-{os.getpid()}-{cls.__name__}"
    fs.makedirs(root, exist_ok=True)
    cache = make(cls, fs, tmp_path / "c")
    a, b = f"{root}/a", f"{root}/b"
    write(cache, a, b"a", "ab")
    write(cache, a, b"b", "ab")
    with cache.transaction:
        write(cache, a, b"A", "r+b")
        write(cache, b, b"B")
    with many(cache, [a, b], "ab") as files:
        for f in files:
            f.write(b"!")
    assert [fs.cat_file(a), fs.cat_file(b)] == [b"Ab!", b"B!"]
    assert [cache.cat_file(a), cache.cat_file(b)] == [b"Ab!", b"B!"]
    with pytest.raises(FileExistsError):
        cache.open(a, "xb")
    assert listed(tmp_path / "c", "tmp") == []
    fs.rm(root, recursive=True)
