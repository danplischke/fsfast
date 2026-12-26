"""The whole-file caches of ``fsfast._cached``: T2, T4, T12, T14, T16, T17,
T19, T20 and T24 of the cache plan (docs/phases/cache-plan.md, section 6).

T1's read half and T3, T10, T14 and T20 through the public surface are in
``test_cache_contract.py``.
"""

from __future__ import annotations

import asyncio
import builtins
import gc
import gzip
import importlib
import inspect
import io
import multiprocessing
import os
import pickle
import signal
import subprocess
import sys
import threading
import time
import types
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import fsspec
import ftpserver
import ledger
import pytest
from cache_harness import (
    ACCOUNTS,
    AsyncTargetFS,
    Clock,
    TargetFS,
    reset_accounts,
    target,
)
from fsfast import _cache_store as store_mod
from fsfast import _cached
from fsfast._cached import SimpleCacheFileSystem, WholeFileCacheFileSystem
from fsspec.implementations import cached as fsspec_cached

CLASSES = (SimpleCacheFileSystem, WholeFileCacheFileSystem)
FSSPEC = {
    SimpleCacheFileSystem: fsspec_cached.SimpleCacheFileSystem,
    WholeFileCacheFileSystem: fsspec_cached.WholeFileCacheFileSystem,
}
both = pytest.mark.parametrize("cls", CLASSES, ids=["simplecache", "filecache"])
posix_only = pytest.mark.skipif(os.name != "posix", reason="needs fork")

OLD = b"o" * 100
NEW = b"n" * 100


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


def make(cls, fs, storage, **kwargs):
    return cls(fs=fs, cache_storage=str(storage), skip_instance_cache=True, **kwargs)


def filled(files, cls=TargetFS, **kwargs):
    fs = target(cls, **kwargs)
    fs.store.files.update(files)
    return fs


def temps(storage) -> list[str]:
    return os.listdir(os.path.join(storage, ".fsfast", "tmp"))


def die() -> None:
    if hasattr(signal, "SIGKILL"):
        os.kill(os.getpid(), signal.SIGKILL)
    os._exit(9)


def run_to_death(function, *args) -> None:
    process = multiprocessing.get_context("spawn").Process(target=function, args=args)
    process.start()
    process.join(120)
    assert process.exitcode in (-9, 9), f"not killed where intended: {process.exitcode}"


# ---------------------------------------------------------------------------
# T2: a process killed inside a fill leaves nothing wrong behind.


def fill_and_die(cls, root, stage, replace):
    fs = filled({"d/a": NEW if replace else OLD})

    def crash(here):
        if here == stage:
            die()

    cache = make(cls, fs, root, expiry_time=500)
    if replace:
        # The entry is there with other content, and no longer acceptable.
        fs.store.files["d/a"] = OLD
        cache.cat_file("d/a")
        fs.store.files["d/a"] = NEW
        cache._drop(_cached._Drop(["d/a"], [], []))
    store_mod._crash_point = crash
    cache.cat_file("d/a")


@pytest.mark.parametrize("replace", [False, True])
@pytest.mark.parametrize(
    "stage",
    ["temp-written", "flushed", "record-removed", "data-renamed", "record-written"],
)
@both
# spec: none
# docs/phases/cache-plan.md, T2 and R2: data in the final name, record before
# data.
def test_t2_killed_during_a_fill(cls, stage, replace, tmp_path):
    run_to_death(fill_and_die, cls, str(tmp_path / "c"), stage, replace)
    want = NEW if replace else OLD
    fs = filled({"d/a": want})
    cache = make(cls, fs, tmp_path / "c")
    for _ in range(2):
        assert cache.cat_file("d/a") == want
        with cache.open("d/a", "rb") as f:
            assert f.read() == want


class Preallocates(TargetFS):
    """As downloads that write ranges concurrently: the destination has its
    full size before it has its bytes."""

    def get_file(self, rpath, lpath, **kwargs):
        data = self.store.files[self._strip_protocol(rpath)]
        with open(lpath, "wb") as f:
            f.truncate(len(data))
            f.write(data[: len(data) // 2])
            f.flush()
            if os.environ.get("FSFAST_TEST_DIE"):
                die()
            f.write(data[len(data) // 2 :])


def download_and_die(cls, root, batch):
    os.environ["FSFAST_TEST_DIE"] = "1"
    fs = filled({"d/a": NEW}, Preallocates)
    cache = make(cls, fs, root)
    cache.cat(["d/a"]) if batch else cache.cat_file("d/a")


@pytest.mark.parametrize("batch", [False, True])
@both
# spec: none
# docs/phases/cache-plan.md, T4: a size check must not be what is trusted.
def test_t4_killed_in_a_preallocating_download(cls, batch, tmp_path):
    run_to_death(download_and_die, cls, str(tmp_path / "c"), batch)
    cache = make(cls, filled({"d/a": NEW}, Preallocates), tmp_path / "c")
    assert cache.cat_file("d/a") == NEW


@pytest.mark.parametrize("read", ["cat", "cat_ranges", "open_many"])
@both
# spec: none
# docs/phases/cache-plan.md, T3 on the batch paths.
def test_t3_a_failed_batch_is_fetched_again(cls, read, tmp_path):
    fs = filled({"d/a": OLD, "d/b": NEW})
    cache = make(cls, fs, tmp_path / "c")

    def get():
        if read == "cat":
            return cache.cat(["d/a", "d/b"])
        if read == "cat_ranges":
            values = cache.cat_ranges(["d/a", "d/b"], 0, None, on_error="raise")
        else:
            files = fsspec.core.OpenFiles(
                [fsspec.core.OpenFile(cache, p) for p in ("d/a", "d/b")], fs=cache
            )
            with files as opened:
                values = [f.read() for f in opened]
        return dict(zip(["d/a", "d/b"], values))

    fs.store.fail_once("get_file")
    with pytest.raises(OSError, match="halfway"):
        get()
    before = fs.store.data_requests()
    assert get() == {"d/a": OLD, "d/b": NEW}
    assert fs.store.data_requests() == before + 1, "only the failed one is repeated"
    assert temps(tmp_path / "c") == []


@pytest.mark.parametrize("batch", [False, True])
@both
# spec: none
# docs/phases/cache-plan.md, R2: the length is checked where it is known.
def test_t4_a_short_download_is_not_published(cls, batch, tmp_path):
    class Short(TargetFS):
        protocol = "short"

        def get_file(self, rpath, lpath, **kwargs):
            Path(lpath).write_bytes(NEW[:10])

    cache = make(cls, filled({"d/a": NEW}, Short), tmp_path / "c")
    for _ in range(2):
        with pytest.raises(OSError, match="10 bytes"):
            cache.cat(["d/a"]) if batch else cache.cat_file("d/a")
    assert not cache._check_file("d/a")
    assert temps(tmp_path / "c") == []


# ---------------------------------------------------------------------------
# T12: names that collide never serve each other's bytes.


@pytest.mark.parametrize(
    "paths", [("one/data", "two/data"), ("d/Data", "d/data")], ids=["name", "case"]
)
@both
# spec: none
# docs/phases/cache-plan.md, T12.
def test_t12_colliding_names(cls, paths, tmp_path):
    files = dict(zip(paths, (b"from the first", b"from the second")))
    fs = filled(files)
    cache = make(cls, fs, tmp_path / "c", same_names=True)
    for path in (*paths, *paths):
        assert cache.cat_file(path) == files[path]
    for order in (list(paths), list(paths)[::-1]):
        got = cache.cat_ranges(order, 0, None, on_error="raise")
        assert got == [files[p] for p in order]
        assert cache.cat(order) == files
    # Both missing at once.
    empty = make(cls, fs, tmp_path / "e", same_names=True)
    assert empty.cat_ranges(list(paths), 5, 9) == [files[p][5:9] for p in paths]


@both
# spec: none
# docs/phases/cache-plan.md, 5 and T12: with same_names the data file is
# <storage>/<basename>.
def test_t12_same_names_keeps_the_basename(cls, tmp_path):
    cache = make(cls, filled({"d/a.bin": OLD}), tmp_path / "c", same_names=True)
    with cache.open("d/a.bin", "rb") as f:
        assert f.name == str(tmp_path / "c" / "a.bin")
        assert f.original == "d/a.bin"
    assert cache.hash_name("d/a.bin") == "a.bin"


@pytest.mark.parametrize("name", ["cache", ".fsfast", ".FSFAST-x", "n" * 240])
@both
# spec: none
# docs/phases/cache-plan.md, section 10, step 2: a name the store refuses is
# served as a private copy.
def test_t12_a_name_the_store_refuses_is_served(cls, name, tmp_path):
    path = f"d/{name}"
    fs = filled({path: OLD, "d/ok": NEW})
    cache = make(cls, fs, tmp_path / "c", same_names=True)
    with cache.open(path, "rb") as f:
        assert f.read() == OLD
        assert os.path.exists(f.name)
    assert not os.path.exists(f.name)
    assert cache.cat_file(path, 1, 3) == OLD[1:3]
    assert cache.cat([path, "d/ok"]) == {path: OLD, "d/ok": NEW}
    assert cache.cat_ranges([path, "d/ok"], 0, 4) == [OLD[:4], NEW[:4]]
    assert temps(tmp_path / "c") == []
    cache.rm(path)
    assert path not in fs.store.files


# ---------------------------------------------------------------------------
# Private copies: what another fill holds is read from a copy of one's own.


def held_entry(cache, path):
    lock = cache._store.lock(cache._entry(path).name)
    assert lock.acquire(5)
    return lock


@pytest.mark.parametrize("how", ["close", "with", "collected"])
@both
# spec: none
# docs/phases/cache-plan.md, R7: a private copy goes with its reader.
def test_a_private_copy_is_removed_with_its_reader(cls, how, tmp_path):
    cache = make(cls, filled({"d/a": OLD}), tmp_path / "c")
    cache._store.lock_timeout = 0.05
    lock = held_entry(cache, "d/a")
    try:
        f = cache.open("d/a", "rb")
        name = f.name
        assert f.read() == OLD and os.path.exists(name)
        assert len(temps(tmp_path / "c")) == 1
        if how == "close":
            f.close()
        elif how == "with":
            with f:
                pass
        else:
            del f
            gc.collect()
        assert not os.path.exists(name)
        assert cache.cat_file("d/a") == OLD
        assert cache.cat(["d/a"]) == {"d/a": OLD}
        assert temps(tmp_path / "c") == []
    finally:
        lock.release()


@posix_only
# spec: none
# docs/phases/cache-plan.md, 7.6: a forked child does not remove its parent's
# private copy.
def test_a_forked_child_leaves_the_parents_private_copy(tmp_path):
    cache = make(SimpleCacheFileSystem, filled({"d/a": OLD}), tmp_path / "c")
    cache._store.lock_timeout = 0.05
    lock = held_entry(cache, "d/a")
    f = cache.open("d/a", "rb")
    pid = os.fork()
    if pid == 0:
        f.close()
        os._exit(0)
    assert os.waitpid(pid, 0)[1] == 0
    assert os.path.exists(f.name)
    f.close()
    lock.release()


# ---------------------------------------------------------------------------
# Never waiting on an event loop.


def release_later(lock, seconds):
    thread = threading.Timer(seconds, lock.release)
    thread.start()
    return thread


@pytest.mark.parametrize("call", ["cat_file", "cat", "cat_ranges"])
@both
# spec: none
# docs/phases/cache-plan.md, 5: disk work and waiting run on a thread.
def test_an_awaited_read_does_not_block_the_loop(cls, call, tmp_path):
    fs = filled({"d/a": OLD}, AsyncTargetFS)
    cache = make(cls, fs, tmp_path / "c")
    lock = held_entry(cache, "d/a")

    async def main():
        ticks = 0
        if call == "cat_file":
            read = cache._cat_file("d/a")
        elif call == "cat":
            read = cache._cat(["d/a"])
        else:
            read = cache._cat_ranges(["d/a"], 0, None)
        task = asyncio.ensure_future(read)
        timer = release_later(lock, 0.3)
        while not task.done():
            ticks += 1
            await asyncio.sleep(0.01)
        timer.join()
        return ticks, await task

    ticks, got = asyncio.run(main())
    assert ticks >= 10, "the loop stood still while the fill waited"
    assert got in (OLD, [OLD], {"d/a": OLD})


@both
# spec: none
# docs/phases/cache-plan.md, R7 and 5: a sync call on a loop thread does not
# wait, since the holder of the lock may need that loop.
def test_a_sync_read_on_a_loop_thread_does_not_wait(cls, tmp_path):
    cache = make(cls, filled({"d/a": OLD}), tmp_path / "c")
    lock = held_entry(cache, "d/a")

    async def main():
        began = time.monotonic()
        got = [cache.cat_file("d/a"), cache.cat(["d/a"])["d/a"]]
        return got, time.monotonic() - began

    try:
        got, took = asyncio.run(main())
    finally:
        lock.release()
    assert got == [OLD, OLD]
    assert took < 5


@both
# spec: none
# docs/phases/cache-plan.md, 5: a target made with asynchronous=True has its
# coroutines run on the awaiting loop.
def test_an_asynchronous_target(cls, tmp_path):
    fs = filled({"d/a": OLD, "d/b": NEW}, AsyncTargetFS, asynchronous=True)
    cache = make(cls, fs, tmp_path / "c", check_files=cls is WholeFileCacheFileSystem)

    async def main():
        assert await cache._cat_file("d/a") == OLD
        assert await cache._cat(["d/a", "d/b"]) == {"d/a": OLD, "d/b": NEW}
        assert await cache._cat_ranges(["d/b"], 0, 3) == [NEW[:3]]
        await cache._pipe_file("d/a", NEW)
        assert await cache._cat_file("d/a") == NEW
        await cache._rm("d/b")
        with pytest.raises(FileNotFoundError):
            await cache._cat_file("d/b")

    asyncio.run(main())


# ---------------------------------------------------------------------------
# T14: the overrides are the ones that run, and every mutation drops.


@both
# spec: none
# docs/phases/cache-plan.md, 7.1: fsspec's class resolves only listed names on
# itself; a plain subclass method is the target's.
def test_t14_each_override_is_the_one_that_runs(cls, tmp_path):
    cache = make(cls, filled({"d/a": OLD}, AsyncTargetFS), tmp_path / "c")
    ours = [c for c in cls.__mro__ if c.__module__ == _cached.__name__]
    seen = set()
    for base in ours:
        for name, value in vars(base).items():
            # "_latest" is set on the class by fsspec's metaclass, once an
            # instance is made through the registry.
            if name.startswith("__") or name in seen or name == "_latest":
                continue
            seen.add(name)
            got = getattr(cache, name)
            if inspect.isfunction(value):
                assert got.__func__ is value, f"{name} is not ours"
            else:
                assert got == getattr(cls, name), f"{name} is not ours"
    assert {"_open", "cat", "cat_file", "_cat_file", "_cat_ranges"} <= seen
    for name in ("open", "get_mapper", "head", "tail", "read_block", "__reduce__"):
        assert getattr(cache, name) is not None


class EverythingFS(TargetFS):
    """A target with mutating methods that fsspec's base classes lack."""

    protocol = "everything"

    def mv_file(self, path1, path2):
        self._copy_one(path1, path2)
        self._remove(path1)

    def bulk_delete(self, pathlist):
        for path in pathlist:
            self._remove(path)

    def merge(self, path, filelist):
        self.pipe_file(path, b"".join(self.store.files[f] for f in filelist))

    def symlink(self, path1, path2):
        self._copy_one(path1, path2)

    link = symlink

    async def _touch(self, path, **kwargs):
        self.pipe_file(path, b"")


OTHER_MUTATIONS = {
    "mv_file": lambda c: c.mv_file("d/a", "d/b"),
    "bulk_delete": lambda c: c.bulk_delete(["d/a", "d/b"]),
    "merge": lambda c: c.merge("d/a", ["d/b", "d/b"]),
    "symlink": lambda c: c.symlink("d/b", "d/a"),
    "link": lambda c: c.link("d/b", "d/a"),
    "_touch": lambda c: asyncio.run(c._touch("d/a")),
    "cp-into-a-directory": lambda c: c.cp("e/a", "d/"),
    "cp-list": lambda c: c.cp(["e/a"], ["d/a"]),
    "rm-by-keyword": lambda c: c.rm(path="d", recursive=True),
    "mv-recursive": lambda c: c.mv("d", "f", recursive=True),
    "pop_from_cache": None,
}


@pytest.mark.parametrize("name", OTHER_MUTATIONS)
@both
# spec: none
# docs/phases/cache-plan.md, 7.5: every mutating method drops what it changes.
def test_t14_other_mutations_drop_entries(cls, name, tmp_path):
    files = {"d/a": OLD, "d/b": NEW, "e/a": b"eee"}
    fs = filled(files, EverythingFS)
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat(list(files)) == files
    if name == "pop_from_cache":
        fs.store.files["d/a"] = b"changed by another"
        assert cache.cat_file("d/a") == OLD
        cache.pop_from_cache("d/a")
    else:
        OTHER_MUTATIONS[name](cache)
        assert fs.store.files != files
    for path in files:
        if path in fs.store.files:
            assert cache.cat_file(path) == fs.store.files[path], path
        else:
            with pytest.raises(FileNotFoundError):
                cache.cat_file(path)


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: a method the target lacks is not on the cache.
def test_a_method_the_target_lacks_is_not_added(cls, tmp_path):
    cache = make(cls, target(), tmp_path / "c")
    for name in ("bulk_delete", "merge", "_touch", "mv_file"):
        assert not hasattr(cache, name)


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: a change drops before the call to the target,
# so that one that fails halfway leaves no entry.
def test_a_failed_change_leaves_no_entry(cls, tmp_path):
    class HalfFS(TargetFS):
        protocol = "half"

        def pipe_file(self, path, value, **kwargs):
            self.store.files[self._strip_protocol(path)] = value
            raise OSError("broke after writing")

    fs = filled({"d/a": OLD}, HalfFS)
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    with pytest.raises(OSError, match="broke"):
        cache.pipe_file("d/a", NEW)
    assert cache.cat_file("d/a") == NEW


@both
# spec: none
# docs/phases/cache-plan.md, 7.5: dropped before the call, and again after it,
# for what was fetched while it ran.
def test_a_change_drops_before_and_after(cls, tmp_path):
    seen = []

    class Watching(TargetFS):
        protocol = "watching"

        def pipe_file(self, path, value, **kwargs):
            seen.append(bool(cache._check_file("d/a")))
            # A reader that comes while the change is under way.
            assert cache.cat_file("d/a") == OLD
            super().pipe_file(path, value)

    cache = make(cls, filled({"d/a": OLD}, Watching), tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    cache.pipe_file("d/a", NEW)
    assert seen == [False], "the entry was still there during the change"
    assert cache.cat_file("d/a") == NEW


@pytest.mark.parametrize("commit", [True, False])
@both
# spec: none
# docs/phases/cache-plan.md, 7.5: a transaction uploads on commit only.
def test_a_transaction(cls, commit, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == OLD
    try:
        with cache.transaction:
            with cache.open("d/a", "wb") as f:
                f.write(NEW)
            cache.pipe_file("d/b", NEW)
            cache.touch("d/c")
            assert fs.store.files == {"d/a": OLD}
            if cls is SimpleCacheFileSystem:
                # As fsspec's: the open transaction's files are listed.
                assert cache.info("d/b")["size"] == len(NEW)
                assert "d/c" in cache.ls("d", detail=False)
            if not commit:
                raise KeyError("abandon")
    except KeyError:
        pass
    want = {"d/a": NEW, "d/b": NEW, "d/c": b""} if commit else {"d/a": OLD}
    assert fs.store.files == want
    assert cache.cat_file("d/a") == want["d/a"]
    assert temps(tmp_path / "c") == []


@both
# spec: none
# docs/phases/cache-plan.md, 5 and 7.5: written to a private file; a failed
# upload publishes nothing and moves it to failed/.
def test_a_write_goes_to_a_private_file(cls, tmp_path):
    class ReadOnly(TargetFS):
        protocol = "readonly"

        def put_file(self, lpath, rpath, **kwargs):
            raise PermissionError("read only")

    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c")
    with cache.open("d/a", "wb") as f:
        local = f.name
        assert Path(local).parent == tmp_path / "c" / ".fsfast" / "tmp"
        f.write(NEW)
    assert fs.store.files["d/a"] == NEW
    assert not os.path.exists(local)

    cache = make(cls, filled({"d/a": OLD}, ReadOnly), tmp_path / "r")
    with pytest.raises(PermissionError), cache.open("d/a", "wb") as f:
        local = f.name
        f.write(NEW)
    (kept,) = (tmp_path / "r" / ".fsfast" / "failed").iterdir()
    assert not os.path.exists(local) and kept.read_bytes() == NEW
    assert cache.cat_file("d/a") == OLD


# ---------------------------------------------------------------------------
# What is refused.


@both
# spec: none
# cached.py:131-138, 162-168: the errors of fsspec's constructor.
def test_options_that_are_refused(cls, tmp_path):
    with pytest.raises(ValueError):
        make(cls, target(), tmp_path / "c", same_names=True, cache_mapper=len)
    with pytest.raises(ValueError):
        cls(cache_storage=str(tmp_path / "c"))


# ---------------------------------------------------------------------------
# The surface: registration, open_local, compression, pickling, instances.


# spec: none
# docs/phases/cache-plan.md, D13: importing fsfast registers none of the caches.
def test_nothing_is_registered():
    import fsfast

    for name in ("simplecache", "filecache"):
        assert name not in fsfast.installed()
        assert fsspec.get_filesystem_class(name).__module__.startswith("fsspec.")


@both
# spec: none
# docs/phases/cache-plan.md, 5: subclasses of fsspec's classes.
def test_the_classes_are_fsspecs(cls, tmp_path):
    cache = make(cls, target(), tmp_path / "c")
    assert isinstance(cache, FSSPEC[cls])
    # Older releases of fsspec answer with the target's protocol.
    theirs = FSSPEC[cls](
        fs=target(), cache_storage=str(tmp_path / "s"), skip_instance_cache=True
    )
    assert cache.protocol == theirs.protocol
    assert cache.local_file


@both
# spec: none
# docs/phases/cache-plan.md, 5, "Kept".
def test_the_kept_methods(cls, tmp_path):
    cache = make(cls, filled({"d/a": OLD}), tmp_path / "c")
    assert not cache._check_file("d/a")
    empty = cache.cache_size()
    with cache.open("d/a", "rb") as f:
        local = f.name
    assert cache.cache_size() > empty
    found = cache._check_file("d/a")
    if cls is WholeFileCacheFileSystem:
        detail, found = found
        assert detail["original"] == "d/a" and detail["blocks"] is True
    assert found == local
    assert os.path.basename(local) == cache.hash_name("d/a")
    cache.save_cache()
    cache.load_cache()
    cache.pop_from_cache("d/a")
    assert not cache._check_file("d/a")
    assert not os.path.exists(local)


@posix_only
@both
# spec: none
# docs/phases/cache-plan.md, 7.2 and T11: no link is followed in the marks that
# keep a dropped file from being served.
def test_t19_linked_marks_are_refused(cls, tmp_path):
    fs = made_by_fsspec(cls, tmp_path)
    cache = make(cls, fs, tmp_path / "c", trust_existing=True)
    (tmp_path / "elsewhere").mkdir()
    (tmp_path / "c" / ".fsfast" / "dropped").rmdir()
    (tmp_path / "c" / ".fsfast" / "dropped").symlink_to(tmp_path / "elsewhere")
    with pytest.raises(store_mod.UnsafeStore):
        cache.cat_file("d/a")


# spec: none
# docs/phases/cache-plan.md, 5: open_local gives a path that stays.
def test_open_local_through_a_chained_url(tmp_path, monkeypatch):
    # For this test only; nothing is registered by fsfast.
    registry = importlib.import_module("fsspec.registry")
    monkeypatch.setitem(registry._registry, "simplecache", SimpleCacheFileSystem)
    monkeypatch.setitem(registry._registry, "cachetest", TargetFS)
    # The instance that the URL resolves to.
    fs = TargetFS()
    fs.store.files.update({"d/a": OLD, "d/b": NEW})
    options = {"cache_storage": str(tmp_path / "c"), "skip_instance_cache": True}
    path = fsspec.open_local(
        "simplecache::cachetest://d/a", simplecache=options, cachetest={}
    )
    assert Path(path).read_bytes() == OLD
    paths = fsspec.open_local(
        ["simplecache::cachetest://d/a", "simplecache::cachetest://d/b"],
        simplecache=options,
    )
    assert [Path(p).read_bytes() for p in paths] == [OLD, NEW]
    assert fs.store.data_requests() == 2


@pytest.mark.parametrize("compression", ["gzip", "infer"])
@both
# spec: none
# docs/phases/cache-plan.md, 5: whole files are decompressed on download.
def test_compression(cls, compression, tmp_path):
    fs = filled({"d/a.gz": gzip.compress(OLD), "d/b.gz": gzip.compress(NEW)})
    cache = make(cls, fs, tmp_path / "c", compression=compression)
    assert cache.cat_file("d/a.gz") == OLD
    assert cache.cat(["d/a.gz", "d/b.gz"]) == {"d/a.gz": OLD, "d/b.gz": NEW}


@both
# spec: none
# docs/phases/cache-plan.md, 5 and finding: keywords that may select other
# content are not answered from the entry, and publish nothing.
def test_other_keywords_bypass_the_entry(cls, tmp_path):
    class Versions(TargetFS):
        protocol = "versions"

        def get_file(self, rpath, lpath, version=None, **kwargs):
            if version is None:
                return super().get_file(rpath, lpath)
            Path(lpath).write_bytes(version.encode())

    fs = filled({"d/a": OLD}, Versions)
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a", version="v1") == b"v1"
    assert cache.cat_file("d/a") == OLD
    assert cache.cat_file("d/a", version="v2") == b"v2"
    assert cache.cat(["d/a"]) == {"d/a": OLD}


def read_in_child(blob, queue):
    cache = pickle.loads(blob)
    cache.fs.store.files["d/a"] = b"from the child's target"
    queue.put((type(cache).__name__, cache.cat_file("d/a")))


@both
# spec: none
# docs/phases/cache-plan.md, T25's pickling, and 7.3: equal options give one
# identity in another process, so the entry is shared.
def test_pickling_to_a_spawned_child(cls, tmp_path):
    cache = make(cls, filled({"d/a": OLD}), tmp_path / "c", durable=False)
    assert cache.cat_file("d/a") == OLD
    context = multiprocessing.get_context("spawn")
    queue = context.Queue()
    process = context.Process(target=read_in_child, args=(pickle.dumps(cache), queue))
    process.start()
    name, got = queue.get(timeout=120)
    process.join(60)
    assert (name, got) == (cls.__name__, OLD)


@posix_only
@both
# spec: none
# docs/phases/cache-plan.md, 7.6: a forked child uses the cache it inherits,
# and leaves the parent's temporary storage when it ends.
def test_a_forked_child(cls, tmp_path):
    fs = filled({"d/a": OLD, "d/b": NEW})
    cache = make(cls, fs, tmp_path / "c")
    temporary = cls(fs=fs, skip_instance_cache=True)
    assert cache.cat_file("d/a") == OLD
    with temporary.open("d/a", "rb") as f:
        assert f.read() == OLD
        held = f.name

    async def read():
        return await cache._cat_file("d/a")

    # The parent has used its threads; the child needs its own.
    assert asyncio.run(read()) == OLD
    read_end, write_end = os.pipe()
    pid = os.fork()
    if pid == 0:
        try:
            ok = cache.cat_file("d/a") == OLD and cache.cat_file("d/b") == NEW
            ok = ok and asyncio.run(read()) == OLD
            os.write(write_end, b"y" if ok else b"n")
            temporary = None
            gc.collect()
        finally:
            os._exit(0)
    os.close(write_end)
    assert os.read(read_end, 1) == b"y"
    os.close(read_end)
    os.waitpid(pid, 0)
    assert os.path.exists(held), "the child removed the parent's directory"


# spec: none
# docs/phases/cache-plan.md, 5: TMP storage is removed with the instance.
def test_temporary_storage_is_removed():
    cache = SimpleCacheFileSystem(fs=target(), skip_instance_cache=True)
    storage = cache.storage[-1]
    assert os.path.isdir(storage)
    del cache
    gc.collect()
    assert not os.path.exists(storage)


@pytest.mark.filterwarnings("ignore:.*cache_namespace")
@both
# spec: none
# docs/phases/cache-plan.md, 7.3 and 5: instance caching keeps two targets
# apart, and what cannot be identified is not shared.
def test_instances_with_different_secrets(cls, tmp_path):
    one = filled({"d/a": OLD}, token="t-one")
    two = filled({"d/a": NEW}, token="t-two")
    kwargs = {"cache_storage": str(tmp_path / "c")}
    first, second = cls(fs=one, **kwargs), cls(fs=two, **kwargs)
    assert first is not second
    assert cls(fs=one, **kwargs) is first
    assert first._identity != second._identity
    assert (first.cat_file("d/a"), second.cat_file("d/a")) == (OLD, NEW)
    assert first.cat_file("d/a") == OLD
    named = [make(cls, t, tmp_path / "n", cache_namespace="mine") for t in (one, two)]
    assert named[0]._identity == named[1]._identity


# ---------------------------------------------------------------------------
# T24: what a constant ukey and a listing cache would hide.


class ConstantUkey(TargetFS):
    protocol = "constant"

    def ukey(self, path):
        return "always"


@pytest.mark.parametrize("read", ["cat_file", "cat"])
# spec: none
# docs/phases/cache-plan.md, T24: expiry fetches again, with no renewal.
def test_t24_expiry_fetches_again(read, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    fs = filled({"d/a": OLD}, ConstantUkey)
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c", expiry_time=500)

    def get():
        return (
            cache.cat_file("d/a") if read == "cat_file" else cache.cat(["d/a"])["d/a"]
        )

    assert get() == OLD
    fs.store.files["d/a"] = NEW
    clock.advance(400)
    assert get() == OLD
    clock.advance(200)
    assert get() == NEW


class ListingCache(TargetFS):
    """A target that answers ``info`` from what it saw before until told not
    to."""

    protocol = "listing"

    def info(self, path, **kwargs):
        path = self._strip_protocol(path)
        if path not in self.dircache:
            self.dircache[path] = self._describe(path)
        return self.dircache[path]

    def invalidate_cache(self, path=None):
        if path is None:
            self.dircache.clear()
        else:
            self.dircache.pop(self._strip_protocol(path), None)


@pytest.mark.parametrize("read", ["cat_file", "cat", "cat_ranges"])
# spec: none
# docs/phases/cache-plan.md, T24: check_files asks the target, not a listing
# cache.
def test_t24_check_files_sends_a_request(read, tmp_path):
    fs = filled({"d/a": OLD, "d/b": OLD}, ListingCache)
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c", check_files=True)

    def get():
        if read == "cat_file":
            return [cache.cat_file("d/a"), cache.cat_file("d/b")]
        if read == "cat":
            return list(cache.cat(["d/a", "d/b"]).values())
        return cache.cat_ranges(["d/a", "d/b"], 0, None)

    assert get() == [OLD, OLD]
    fs.store.log.clear()
    assert get() == [OLD, OLD]
    assert [op for op, _ in fs.store.log] == ["info", "info"]
    fs.store.files["d/b"] = NEW
    assert get() == [OLD, NEW]


@pytest.mark.parametrize(
    "protocol, key", [("s3", "ETag"), ("gs", "generation"), ("abfs", "etag")]
)
# spec: none
# docs/phases/cache-plan.md, 7.5: the info key that follows content.
def test_the_token_is_the_key_that_follows_content(protocol, key, tmp_path):
    class Keyed(TargetFS):
        stamp = 0

        def info(self, path, **kwargs):
            Keyed.stamp += 1
            return {**self._describe(path), key: "v1", "accessed": Keyed.stamp}

    Keyed.protocol = protocol
    fs = filled({"d/a": OLD}, Keyed)
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c", check_files=True)
    assert cache.cat_file("d/a") == OLD
    before = fs.store.data_requests()
    assert cache.cat_file("d/a") == OLD
    assert fs.store.data_requests() == before


# ---------------------------------------------------------------------------
# T19: a directory made by fsspec.

STALE = b"s" * 100


def made_by_fsspec(cls, tmp_path, paths=("d/a", "d/b", "d/sub/c"), **options):
    """A cache directory of fsspec's own class, holding OLD for every path;
    the target now holds NEW. One file is zero-filled at full size."""
    fs = filled({p: OLD for p in paths})
    cache = FSSPEC[cls](
        fs=fs,
        cache_storage=str(tmp_path / "c"),
        skip_instance_cache=True,
        **options,
    )
    for path in paths:
        assert cache.cat_file(path) == OLD
    mapper = cache._mapper
    (tmp_path / "c" / mapper(paths[1])).write_bytes(bytes(len(OLD)))
    fs.store.files.update({p: NEW for p in paths})
    return fs


@pytest.mark.parametrize("same_names", [None, True])
@both
# spec: none
# docs/phases/cache-plan.md, T19: nothing of it is served by default.
def test_t19_nothing_of_an_fsspec_directory_is_served(cls, same_names, tmp_path):
    fs = made_by_fsspec(cls, tmp_path, same_names=same_names)
    cache = make(cls, fs, tmp_path / "c", same_names=same_names)
    paths = ["d/a", "d/b", "d/sub/c"]
    assert cache.cat(paths) == dict.fromkeys(paths, NEW)


@both
# spec: none
# docs/phases/cache-plan.md, T19 and 7.2: trust_existing serves them on the
# user's word, also offline, and the offline error names it.
def test_t19_trust_existing_serves_them(cls, tmp_path):
    fs = made_by_fsspec(cls, tmp_path)
    fs.store.files.clear()
    cache = make(cls, fs, tmp_path / "c", trust_existing=True)
    with cache.open("d/a", "rb") as f:
        assert f.read() == OLD
    assert cache.cat_file("d/sub/c") == OLD
    assert cache.cat(["d/a", "d/sub/c"]) == {"d/a": OLD, "d/sub/c": OLD}
    assert cache.cat_ranges(["d/a"], 0, 3) == [OLD[:3]]
    index = tmp_path / "c" / "cache"
    before = index.read_bytes() if index.exists() else None

    class Offline(TargetFS):
        def info(self, path, **kwargs):
            raise ConnectionError("offline")

    plain = make(cls, target(Offline), tmp_path / "c")
    with pytest.raises(ConnectionError) as error:
        plain.cat_file("d/a")
    if sys.version_info >= (3, 11):
        assert "trust_existing=True" in error.value.__notes__[0]
    assert (index.read_bytes() if index.exists() else None) == before


@pytest.mark.parametrize("option", ["check_files", "expiry"])
# spec: none
# docs/phases/cache-plan.md, 7.2: an adopted file has no token, so check_files
# and expiry fetch again.
def test_t19_trusted_files_are_fetched_again(option, tmp_path, monkeypatch):
    fs = made_by_fsspec(WholeFileCacheFileSystem, tmp_path)
    clock = Clock(monkeypatch)
    cache = make(
        WholeFileCacheFileSystem,
        fs,
        tmp_path / "c",
        trust_existing=True,
        check_files=option == "check_files",
        expiry_time=500,
    )
    if option == "expiry":
        assert cache.cat_file("d/a") == OLD
        clock.advance(1000)
    assert cache.cat_file("d/a") == NEW
    assert cache.cat(["d/sub/c"]) == {"d/sub/c": NEW}


DROPS = {
    "rm_file": lambda c: c.rm_file("d/sub/c"),
    "rm-recursive": lambda c: c.rm("d/sub", recursive=True),
    "rm-glob": lambda c: c.rm("d/sub/*"),
    "mv": lambda c: c.mv("d/sub/c", "d/elsewhere"),
    "pipe_file": lambda c: c.pipe_file("d/sub/c", NEW),
    "write": lambda c: c.write_bytes("d/sub/c", NEW),
    "cp-over": lambda c: c.cp("d/a", "d/sub/c"),
    "pop_from_cache": lambda c: c.pop_from_cache("d/sub/c"),
}


def read_trusting(cls, root, queue):
    cache = make(cls, filled({"d/sub/c": NEW}), root, trust_existing=True)
    queue.put((cache.cat_file("d/sub/c"), cache.cat(["d/sub/c"])["d/sub/c"]))


@pytest.mark.parametrize("same_names", [None, True])
@pytest.mark.parametrize("name", DROPS)
@both
# spec: none
# docs/phases/cache-plan.md, section 10, step 2: with trust_existing, an entry
# dropped through the cache is not served again from an fsspec-made file, also
# not by another process.
def test_t19_a_dropped_file_is_not_adopted(cls, name, same_names, tmp_path):
    fs = made_by_fsspec(cls, tmp_path, same_names=same_names)
    DROPS[name](make(cls, fs, tmp_path / "c", same_names=same_names))
    fs.store.files["d/sub/c"] = NEW
    trusting = make(cls, fs, tmp_path / "c", same_names=same_names, trust_existing=True)
    assert trusting.cat_file("d/sub/c") == NEW
    # Also when our own entry is gone again, by another cache of the directory.
    trusting.pop_from_cache("d/sub/c")
    assert trusting.cat_file("d/sub/c") == NEW


@both
# spec: none
# docs/phases/cache-plan.md, section 10, step 2: nor after a restart.
def test_t19_a_drop_holds_after_a_restart(cls, tmp_path):
    fs = made_by_fsspec(cls, tmp_path)
    make(cls, fs, tmp_path / "c").rm("d/sub", recursive=True)
    context = multiprocessing.get_context("spawn")
    queue = context.Queue()
    args = (cls, str(tmp_path / "c"), queue)
    process = context.Process(target=read_trusting, args=args)
    process.start()
    got = queue.get(timeout=120)
    process.join(60)
    assert got == (NEW, NEW)


@both
# spec: none
# docs/phases/cache-plan.md, 7.2: where this store has a record, the file of
# fsspec is not what is served, also when the record's own file is gone.
def test_t19_our_entry_comes_before_the_fsspec_file(cls, tmp_path):
    fs = made_by_fsspec(cls, tmp_path)
    cache = make(cls, fs, tmp_path / "c")
    assert cache.cat_file("d/a") == NEW
    os.unlink(cache._store.data_path(cache.hash_name("d/a")))
    trusting = make(cls, fs, tmp_path / "c", trust_existing=True)
    assert trusting.cat_file("d/a") == NEW


def fill_one_and_die(cls, root, stage):
    def crash(here):
        if here == stage:
            die()

    store_mod._crash_point = crash
    fs = filled({"one/data": b"the first's"})
    make(cls, fs, root, same_names=True).cat_file("one/data")


@both
# spec: none
# docs/phases/cache-plan.md, 7.2: only a directory that had files before this
# store was made in it can hold fsspec's. In any other, no file is adopted and
# dropping leaves nothing behind.
def test_t19_a_directory_of_our_own_keeps_no_marks(cls, tmp_path):
    fs = filled({"d/a": OLD})
    cache = make(cls, fs, tmp_path / "c", same_names=True)
    assert cache.cat_file("d/a") == OLD
    for i in range(3):
        cache.pipe_file(f"d/{i}", NEW)
    cache.rm("d", recursive=True)
    for sub in ("dropped", "used"):
        assert os.listdir(tmp_path / "c" / ".fsfast" / sub) == []
    (tmp_path / "c" / "a").write_bytes(b"put there later")
    fs.store.files["d/a"] = NEW
    trusting = make(cls, fs, tmp_path / "c", same_names=True, trust_existing=True)
    assert trusting.cat_file("d/a") == NEW


@both
# spec: none
# docs/phases/cache-plan.md, T14: mv takes a directory along on file systems
# that have them, also without recursive=True.
@pytest.mark.parametrize("name", ["mv", "move", "rename"])
def test_t14_moving_a_directory_drops_what_is_in_it(cls, name, tmp_path):
    root = tmp_path / "t"
    for part in ("one", "two"):
        (root / part).mkdir(parents=True)
        (root / part / "f").write_text(part)
    cache = make(cls, fsspec.filesystem("file"), tmp_path / "c")
    one, two, new = (str(root / n) for n in ("one", "two", "new"))
    assert cache.cat([f"{one}/f", f"{two}/f"])
    getattr(cache, name)(one, new)
    with pytest.raises(FileNotFoundError):
        cache.cat_file(f"{one}/f")
    getattr(cache, name)(two, one)
    assert cache.cat_file(f"{one}/f") == b"two"
    assert cache.cat_file(f"{new}/f") == b"one"


# spec: none
# A loop that ends while a thread waits for a coroutine on it does not leave
# that thread, and the exit of the process, waiting.
def test_a_closed_loop_does_not_keep_a_thread(monkeypatch):
    loop = asyncio.new_event_loop()
    monkeypatch.setattr(_cached, "_LOOP_CHECK", 0.01)
    fs = types.SimpleNamespace(asynchronous=True, loop=loop)
    errors = []

    def wait():
        async def never():
            pass

        try:
            _cached._Target(fs, loop)._run(never)
        except RuntimeError as e:
            errors.append(e)

    thread = threading.Thread(target=wait, daemon=True)
    thread.start()
    time.sleep(0.1)
    loop.close()
    thread.join(5)
    assert not thread.is_alive() and errors


@pytest.mark.parametrize("stage", ["data-renamed", "record-written", None])
@both
# spec: none
# docs/phases/cache-plan.md, T12 with trust_existing: a file that this store
# published under a user-chosen name is not another path's fsspec file.
def test_t19_our_own_file_is_not_adopted(cls, stage, tmp_path):
    root = tmp_path / "c"
    root.mkdir()
    (root / "other").write_bytes(b"from fsspec")
    if stage:
        run_to_death(fill_one_and_die, cls, str(root), stage)
    else:
        first = make(cls, filled({"one/data": b"the first's"}), root, same_names=True)
        assert first.cat_file("one/data") == b"the first's"
    fs = filled({"two/data": b"the second's"})
    cache = make(cls, fs, root, same_names=True, trust_existing=True)
    assert cache.cat_file("two/data") == b"the second's"


@both
# spec: none
# docs/phases/cache-plan.md, T19: a file that fsspec's index lists as partial is
# not a whole file, nor is one that two paths share.
def test_t19_partial_and_shared_files_are_not_adopted(cls, tmp_path):
    fs = filled({"d/a": OLD})
    blocks = fsspec_cached.CachingFileSystem(
        fs=fs, cache_storage=str(tmp_path / "c"), skip_instance_cache=True
    )
    with blocks.open("d/a", "rb", block_size=16) as f:
        f.read(8)
    fs.store.files["d/a"] = NEW
    cache = make(cls, fs, tmp_path / "c", trust_existing=True)
    assert cache.cat_file("d/a") == NEW

    shared = filled({"one/data": b"first", "two/data": b"other"}, world="shared")
    old = fsspec_cached.WholeFileCacheFileSystem(
        fs=shared,
        cache_storage=str(tmp_path / "s"),
        same_names=True,
        skip_instance_cache=True,
    )
    old.cat_file("one/data")
    old.cat_file("two/data")
    cache = make(cls, shared, tmp_path / "s", same_names=True, trust_existing=True)
    assert cache.cat_file("one/data") == b"first"


@pytest.mark.parametrize("index", [b"", b"[]", b"{", b'{"d/a": 1}', b"\x80\x04."])
@both
# spec: none
# docs/phases/cache-plan.md, T11 for the index of fsspec: one that cannot be
# read vouches for nothing.
def test_t19_an_index_that_cannot_be_read(cls, index, tmp_path):
    fs = made_by_fsspec(cls, tmp_path)
    (tmp_path / "c" / "cache").write_bytes(index)
    cache = make(cls, fs, tmp_path / "c", trust_existing=True)
    assert cache.cat_file("d/a") == NEW


# ---------------------------------------------------------------------------
# T16 and T17: what an operation costs (section 8).


class OneRequest(AsyncTargetFS):
    """Each call is one request: ``get_file`` asks nothing first. ``waves``
    counts the times a metadata request starts with none in flight."""

    protocol = "onerequest"

    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.in_flight = self.waves = 0

    async def _info(self, path, **kwargs):
        self.waves += self.in_flight == 0
        self.in_flight += 1
        try:
            return await super()._info(path, **kwargs)
        finally:
            self.in_flight -= 1

    async def _get_file(self, rpath, lpath, **kwargs):
        await self._wait()
        data = self.read_data("get_file", rpath, None, None)
        Path(lpath).write_bytes(data)


def requests(fs, call) -> int:
    fs.store.log.clear()
    call()
    return len(fs.store.log)


# spec: none
# docs/phases/cache-plan.md, 8 and T16: extra or sequential requests.
def test_t16_requests(tmp_path):
    fs = filled({"d/a": OLD, "d/b": OLD}, OneRequest)
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c")
    ledger.gate(
        "cache.whole.miss.requests", requests(fs, lambda: cache.cat_file("d/a"))
    )
    ledger.gate("cache.whole.hit.requests", requests(fs, lambda: cache.cat_file("d/a")))
    checking = make(WholeFileCacheFileSystem, fs, tmp_path / "v", check_files=True)
    checking.cat_file("d/b")
    ledger.gate(
        "cache.whole.check_files_hit.requests",
        requests(fs, lambda: checking.cat_file("d/b")),
    )


# spec: none
# docs/phases/cache-plan.md, 8: sequential metadata requests.
def test_t16_a_batch_asks_for_metadata_together(tmp_path):
    files = {f"d/{i}.bin": OLD for i in range(100)}
    fs = filled(files, OneRequest, latency=0.01)
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c")
    assert cache.cat(list(files)) == files
    ledger.gate("cache.whole.cat_100.metadata_round_trips", fs.waves)
    assert len(fs.store.log) == 200


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    log: list[str]

    def log_message(self, *args):
        pass

    def do_HEAD(self):
        self.log.append(self.command)
        self.send_response(200)
        self.send_header("Content-Length", str(len(OLD)))
        self.send_header("ETag", '"1"')
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()

    def do_GET(self):
        self.do_HEAD()
        self.wfile.write(OLD)


# spec: none
# docs/phases/cache-plan.md, 8: on the wire, so that what get_file asks counts.
def test_t16_requests_on_the_wire(tmp_path, monkeypatch):
    import fsfast

    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    Handler.log = []
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        url = f"http://127.0.0.1:{server.server_port}/a.bin"
        fs = fsfast.HTTPFileSystem(skip_instance_cache=True)

        def count(cache) -> int:
            Handler.log.clear()
            assert cache.cat_file(url) == OLD
            return len(Handler.log)

        cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c")
        ledger.gate("cache.whole.miss.requests", count(cache))
        ledger.gate("cache.whole.hit.requests", count(cache))
        checking = make(WholeFileCacheFileSystem, fs, tmp_path / "v", check_files=True)
        count(checking)
        ledger.gate("cache.whole.check_files_hit.requests", count(checking))
    finally:
        server.shutdown()
        server.server_close()


def cost_of_a_miss(cache, path, monkeypatch) -> tuple[int, int, int]:
    """Records opened, files renamed into the store, and flushes."""
    records, renamed, flushed, listed = set(), [], [], []
    real_open, real_replace = store_mod._open_file, os.replace
    real_fsync, real_listdir = os.fsync, os.listdir
    entries = os.path.join(cache._store.root, ".fsfast", "entries")

    def opening(at, flags, *args):
        if os.path.dirname(at) == entries:
            records.add(at)
        return real_open(at, flags, *args)

    with monkeypatch.context() as patch:
        patch.setattr(store_mod, "_open_file", opening)
        patch.setattr(
            os, "replace", lambda a, b: (renamed.append(b), real_replace(a, b))
        )
        patch.setattr(os, "fsync", lambda fd: (flushed.append(fd), real_fsync(fd)))
        patch.setattr(
            os, "listdir", lambda p=".": (listed.append(p), real_listdir(p))[1]
        )
        patch.setattr(os, "scandir", None)
        patch.setattr(builtins, "open", _counting_open(entries, records))
        assert cache.cat_file(path) == OLD
    assert listed == [], "a miss lists no directory"
    return len(records), len(renamed), len(flushed)


def _counting_open(entries, records, real=io.open):
    def opening(file, *args, **kwargs):
        if isinstance(file, str) and os.path.dirname(file) == entries:
            records.add(file)
        return real(file, *args, **kwargs)

    return opening


@pytest.mark.parametrize("present", [1, 10_000])
# spec: none
# docs/phases/cache-plan.md, 8 and T17: any shared index.
def test_t17_a_miss_costs_the_same_with_many_entries(present, tmp_path, monkeypatch):
    files = {f"d/{i}": OLD for i in range(present)}
    fs = filled({**files, "d/new": OLD, "d/other": OLD})
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c", durable=False)
    assert len(cache.cat(list(files))) == present
    cache._store.durable = True
    records, written, flushes = cost_of_a_miss(cache, "d/new", monkeypatch)
    ledger.gate("cache.whole.miss.records_read_with_10000_entries", records)
    ledger.gate("cache.whole.miss.files_written_with_10000_entries", written)
    ledger.gate("cache.whole.miss.fsyncs", flushes)
    cache._store.durable = False
    assert cost_of_a_miss(cache, "d/other", monkeypatch) == (records, written, 0)


# spec: none
# docs/phases/cache-plan.md, 5: durable=False reaches the store.
def test_durable_false_flushes_nothing(tmp_path, monkeypatch):
    calls = []
    monkeypatch.setattr(os, "fsync", calls.append)
    fs = filled({"d/a": OLD})
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c", durable=False)
    assert cache.cat_file("d/a") == OLD
    cache.rm("d/a")
    assert calls == []


# ---------------------------------------------------------------------------
# Real targets of fsfast.


@pytest.mark.parametrize("backend", ["local", "memory"])
@both
# spec: none
# docs/phases/cache-plan.md, 1: over every fsfast backend.
def test_over_fsfast_backends(cls, backend, tmp_path):
    import fsfast

    if backend == "local":
        fs = fsfast.LocalFileSystem(skip_instance_cache=True)
        root = str(tmp_path / "t").replace(os.sep, "/")
        fs.makedirs(root, exist_ok=True)
    else:
        fs = fsfast.MemoryFileSystem(skip_instance_cache=True)
        root = f"/cache-test-{os.getpid()}-{cls.__name__}"
        fs.makedirs(root, exist_ok=True)
    a, b = f"{root}/a", f"{root}/b"
    fs.pipe_file(a, OLD)
    fs.pipe_file(b, NEW)
    cache = make(cls, fs, tmp_path / "c", check_files=True)
    assert cache.cat_file(a) == OLD
    assert cache.cat([a, b]) == {fs._strip_protocol(a): OLD, fs._strip_protocol(b): NEW}
    assert cache.cat_ranges([a, b], 1, -1) == [OLD[1:-1], NEW[1:-1]]

    async def awaited():
        return await cache._cat_file(a), await cache._cat([a, b])

    assert asyncio.run(awaited())[0] == OLD
    with cache.open(a, "wb") as f:
        f.write(NEW)
    assert cache.cat_file(a) == NEW == fs.cat_file(a)
    cache.rm(root, recursive=True)
    with pytest.raises(FileNotFoundError):
        cache.cat_file(a)


@ftpserver.needs_service
@pytest.mark.parametrize("server", ["list", "mlsd"])
@pytest.mark.parametrize("ours", [True, False], ids=["fsfast", "fsspec"])
@pytest.mark.parametrize(
    "cls",
    [SimpleCacheFileSystem, WholeFileCacheFileSystem, _cached.CachingFileSystem],
)
# spec: none
# docs/phases/cache-plan.md, 1: over FTP servers with and without MLSD.
def test_over_ftp(cls, ours, server, tmp_path):
    import fsfast
    from fsspec.implementations.ftp import FTPFileSystem

    kind = fsfast.FTPFileSystem if ours else FTPFileSystem
    fs = kind(**ftpserver.options(server), skip_instance_cache=True)
    root = ftpserver.scratch(fs)
    try:
        fs.pipe_file(f"{root}/a", OLD)
        fs.pipe_file(f"{root}/b", NEW)
        cache = make(cls, fs, tmp_path / "c", check_files=True)
        for _ in range(2):
            assert cache.cat_file(f"{root}/a") == OLD
            with cache.open(f"{root}/b", "rb") as f:
                assert f.read() == NEW
        with cache.open(f"{root}/a", "wb") as f:
            f.write(NEW)
        assert cache.cat_file(f"{root}/a") == NEW
        # Another client's change of another size.
        other = kind(**ftpserver.options(server), skip_instance_cache=True)
        other.pipe_file(f"{root}/b", OLD + b"+")
        fs.invalidate_cache()
        want = NEW if cls is SimpleCacheFileSystem else OLD + b"+"
        assert cache.cat_file(f"{root}/b") == want
    finally:
        ftpserver.remove(fs, root)


# spec: none
# The harness: every test leaves the accounts empty for the next.
def test_accounts_start_empty():
    assert ACCOUNTS == {}


# spec: none
# docs/phases/cache-plan.md, 5: the classes are subclasses of fsspec's; they are
# exported by fsfast under fsspec's class names.
def test_the_classes_are_exported_by_name(tmp_path):
    import fsfast

    assert fsfast.SimpleCacheFileSystem is SimpleCacheFileSystem
    assert fsfast.WholeFileCacheFileSystem is WholeFileCacheFileSystem
    assert fsfast.CachingFileSystem is _cached.CachingFileSystem
    for name in ("CachingFileSystem", "WholeFileCacheFileSystem"):
        assert name in fsfast.__all__
        assert issubclass(getattr(fsfast, name), getattr(fsspec_cached, name))
    cache = fsfast.SimpleCacheFileSystem(
        fs=filled({"d/a": OLD}), cache_storage=str(tmp_path), skip_instance_cache=True
    )
    assert cache.cat_file("d/a") == OLD


# spec: none
# docs/phases/cache-plan.md, 5 and D13: install() registers the caches, also
# for chained URLs, and uninstall() gives fsspec's back.
def test_install_registers_the_caches(tmp_path, monkeypatch):
    import fsfast
    from fsspec.registry import _registry

    monkeypatch.setitem(_registry, "cachetest", TargetFS)
    names = ["simplecache", "filecache", "blockcache", "cached"]
    fsfast.uninstall()
    TargetFS().store.files["d/a"] = OLD
    try:
        assert fsfast.install(names) == names
        assert set(names) <= set(fsfast.installed())
        assert fsspec.get_filesystem_class("cached") is _cached.CachingFileSystem
        for name in names:
            options = {"cache_storage": str(tmp_path / name)}
            url = f"{name}::cachetest://d/a"
            kwargs = {"cachetest": {}, name: options}
            with fsspec.open(url, "rb", **kwargs) as f:
                assert f.read() == OLD
            fs, _ = fsspec.core.url_to_fs(url, **kwargs)
            assert type(fs).__module__ == "fsfast._cached"
    finally:
        fsfast.uninstall()
    for name in names:
        got = fsspec.get_filesystem_class(name)
        assert got.__module__ == "fsspec.implementations.cached"
    assert set(names) <= set(fsfast.install())
    fsfast.uninstall()


@pytest.mark.parametrize(
    ("value", "ours"), [("all", True), ("simplecache", True), ("s3", False)]
)
# spec: none
# docs/phases/cache-plan.md, D13: FSFAST_OVERRIDE=all includes the caches.
def test_fsfast_override_and_the_caches(value, ours):
    code = "import fsspec, fsfast; print(fsspec.get_filesystem_class('simplecache').__module__)"
    env = dict(os.environ, FSFAST_OVERRIDE=value)
    out = subprocess.run(
        [sys.executable, "-c", code],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    want = "fsfast._cached" if ours else "fsspec.implementations.cached"
    assert out.stdout.strip() == want
