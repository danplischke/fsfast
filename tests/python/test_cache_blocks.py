"""``blockcache``: T2, T5, T6, T7, T8, T9, T15, T16, T23 and T25 of the cache
plan, block parts (docs/phases/cache-plan.md, section 6).

T1, T3, T5, T10, T14 and T20 through the public surface are in
``test_cache_contract.py``.
"""

from __future__ import annotations

import asyncio
import errno
import functools
import hashlib
import importlib
import inspect
import io
import multiprocessing
import os
import pickle
import signal
import threading
import time
from datetime import datetime, timezone
from http.server import (
    BaseHTTPRequestHandler,
    SimpleHTTPRequestHandler,
    ThreadingHTTPServer,
)
from pathlib import Path

import fsfast
import fsspec
import ledger
import pytest
from cache_harness import AsyncTargetFS, Clock, TargetFS, reset_accounts, target
from fsfast import _cache_store as store_mod
from fsfast import _cached
from fsfast._cached import CachingFileSystem, WholeFileCacheFileSystem
from fsspec.implementations import cached as fsspec_cached

posix_only = pytest.mark.skipif(os.name != "posix", reason="needs fork")

BS = 64
#: Ten blocks, each with its own byte, and the last one short.
OLD = b"".join(bytes([65 + i]) * BS for i in range(10))[:-10]
NEW = OLD.lower()


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


def make(fs, storage, **kwargs):
    return CachingFileSystem(
        fs=fs, cache_storage=str(storage), skip_instance_cache=True, **kwargs
    )


def filled(files=None, cls=TargetFS, **kwargs):
    fs = target(cls, **kwargs)
    fs.store.files.update({"d/a": OLD} if files is None else files)
    return fs


def fetched(fs) -> int:
    return sum(op == "fetch" for op, _ in fs.store.log)


def read(cache, start=0, length=-1, path="d/a", **kwargs):
    with cache.open(path, "rb", block_size=BS, **kwargs) as f:
        f.seek(start)
        return f.read(length)


def entries(storage) -> list[str]:
    return os.listdir(os.path.join(storage, ".fsfast", "entries"))


def block_files(storage) -> list[str]:
    return os.listdir(os.path.join(storage, ".fsfast", "blocks"))


def record(cache, path="d/a"):
    name = cache._entry(path).name
    return store_mod._read_record(cache._store._record_path(name))


# ---------------------------------------------------------------------------
# What is kept.


# spec: none
# docs/phases/cache-plan.md, 7.2 and 7.4 R4: a record names the blocks there.
def test_blocks_are_kept_and_not_fetched_again(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    assert read(cache, 70, 10) == OLD[70:80]
    assert record(cache).blocks == ((1, 2),)
    fs.store.log.clear()
    assert read(cache, 64, 64) == OLD[64:128]
    assert fs.store.log == []
    # Only the two missing runs, not the present block between them.
    assert read(cache) == OLD
    assert [op for op, _ in fs.store.log].count("fetch") == 2
    assert record(cache).blocks == ((0, 10),)


# spec: none
# fsspec's CachingFileSystem._open (cached.py): a complete entry is a plain
# local file.
def test_a_complete_entry_is_a_local_file(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    assert read(cache) == OLD
    fs.store.log.clear()
    with cache.open("d/a", "rb", block_size=999) as f:
        assert isinstance(f, io.BufferedReader)
        assert os.path.isfile(f.name) and f.original == "d/a"
        assert f.read() == OLD
    assert fs.store.log == []


# spec: none
# docs/phases/cache-plan.md, 5: the entry's block size is used instead of
# fsspec's BlocksizeMismatchError.
def test_another_block_size_uses_the_entrys_own(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    assert read(cache, 0, 1) == OLD[:1]
    with cache.open("d/a", "rb", block_size=200) as f:
        assert f.cache.blocksize == BS
        f.seek(100)
        assert f.read(10) == OLD[100:110]
    assert record(cache).block_size == BS
    assert record(cache).blocks == ((0, 2),)


@pytest.mark.parametrize("size", [0, 1, BS, BS + 1])
# spec: none
# fsspec's MMapCache (caching.py): sizes around a block.
def test_small_files(size, tmp_path):
    fs = filled({"d/a": OLD[:size]})
    cache = make(fs, tmp_path / "c")
    for _ in range(2):
        assert read(cache) == OLD[:size]
        assert read(cache, 0, 5) == OLD[: min(5, size)]
        assert cache.cat_file("d/a") == OLD[:size]


# ---------------------------------------------------------------------------
# T2: a process killed inside a block fill leaves nothing wrong behind.


def die() -> None:
    if hasattr(signal, "SIGKILL"):
        os.kill(os.getpid(), signal.SIGKILL)
    os._exit(9)


def run_to_death(function, *args) -> None:
    process = multiprocessing.get_context("spawn").Process(target=function, args=args)
    process.start()
    process.join(120)
    assert process.exitcode in (-9, 9), f"not killed where intended: {process.exitcode}"


def fill_and_die(root, stage, extend):
    fs = filled()
    cache = make(fs, root)
    if extend:
        read(cache, 0, 1)

    def crash(here):
        if here == stage:
            die()

    store_mod._crash_point = crash
    read(cache, 200, 100)


@pytest.mark.parametrize("extend", [False, True])
@pytest.mark.parametrize(
    "stage",
    ["block-file-made", "block-stored", "block-flushed", "blocks-recorded"],
)
# spec: none
# docs/phases/cache-plan.md, T2 and R4: a record before its blocks.
def test_t2_killed_during_a_block_fill(stage, extend, tmp_path):
    if extend and stage == "block-file-made":
        pytest.skip("the block file is there already")
    run_to_death(fill_and_die, str(tmp_path / "c"), stage, extend)
    fs = filled()
    cache = make(fs, tmp_path / "c")
    assert read(cache, 200, 100) == OLD[200:300]
    # What the dead process recorded is all that was not fetched again.
    assert (fetched(fs) == 0) == (stage == "blocks-recorded")
    assert read(cache) == OLD
    assert read(cache) == OLD


@pytest.mark.parametrize("durable", [True, False])
# spec: none
# docs/phases/cache-plan.md, R4: blocks are flushed before a record names them.
def test_t2_blocks_are_flushed_before_the_record(durable, tmp_path, monkeypatch):
    done = []
    real_fsync, real_replace = os.fsync, os.replace

    def fsync(fd):
        done.append(("fsync", os.fstat(fd).st_size))
        real_fsync(fd)

    def replace(a, b):
        done.append(("replace", os.path.basename(os.path.dirname(b))))
        real_replace(a, b)

    cache = make(filled(), tmp_path / "c", durable=durable)
    monkeypatch.setattr(os, "fsync", fsync)
    monkeypatch.setattr(os, "replace", replace)
    with cache.open("d/a", "rb", block_size=BS) as f:
        f.read(1)
    want = [("replace", "entries")]
    if durable:
        want.insert(0, ("fsync", len(OLD)))
    assert done == want
    if durable:
        ledger.gate(
            "cache.block.close_after_fill.fsyncs",
            sum(op == "fsync" for op, _ in done),
        )


# ---------------------------------------------------------------------------
# T3 and T23: a fetch or a store that fails records nothing.


class Faulty(TargetFS):
    """``fault`` changes what one fetch returns."""

    protocol = "faulty"
    fault = None

    def read_data(self, op, path, start, end):
        data = super().read_data(op, path, start, end)
        fault, self.fault = self.fault, None
        return data if fault is None else fault(data)


@pytest.mark.parametrize("cut", [0, 10, BS - 1])
# spec: none
# docs/phases/cache-plan.md, T3 (B1): a fetch shorter than asked is an error.
def test_t3_a_short_fetch_is_not_recorded(cut, tmp_path):
    fs = filled(cls=Faulty)
    cache = make(fs, tmp_path / "c")
    fs.fault = lambda data: data[:cut]
    with pytest.raises(OSError):
        read(cache, 0, BS)
    assert read(cache, 0, BS) == OLD[:BS]
    assert read(cache) == OLD


@pytest.mark.parametrize("broken", ["write", "fsync", "record", "create"])
# spec: none
# docs/phases/cache-plan.md, T23: a full disk serves what was fetched and
# records nothing.
def test_t23_a_full_disk(broken, tmp_path, monkeypatch):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    if broken != "create":
        read(cache, 0, 1)
    full = OSError(errno.ENOSPC, "no space")

    def fail(*args, **kwargs):
        raise full

    with monkeypatch.context() as patch:
        if broken == "write":
            patch.setattr(store_mod, "_write_at", fail)
        elif broken == "fsync":
            patch.setattr(os, "fsync", fail)
        elif broken == "record":
            patch.setattr(cache._store, "_write_new", fail)
        else:
            patch.setattr(cache._store, "create_blocks", fail)
        assert read(cache, 200, 100) == OLD[200:300]
        with cache.open("d/a", "rb", block_size=BS) as f:
            for _ in range(2):
                f.seek(200)
                assert f.read(100) == OLD[200:300]
    assert not entries(tmp_path / "c") or record(cache).blocks == ((0, 1),)
    fs.store.log.clear()
    assert read(cache, 200, 100) == OLD[200:300]
    assert fetched(fs) == 1
    assert read(cache) == OLD


# ---------------------------------------------------------------------------
# T5: a remote change that check_files or expiry sees starts a new generation.


@pytest.mark.parametrize("trigger", ["check_files", "expiry"])
# spec: none
# docs/phases/cache-plan.md, T5 and R5: one generation holds one version.
def test_t5_a_new_generation(trigger, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    fs = filled()
    cache = make(
        fs, tmp_path / "c", check_files=trigger == "check_files", expiry_time=500
    )
    read(cache, 0, 1)
    first = record(cache)
    fs.store.files["d/a"] = NEW
    clock.advance(1000 if trigger == "expiry" else 0)
    assert read(cache, 300, 10) == NEW[300:310]
    second = record(cache)
    assert second.generation != first.generation and second.blocks == ((4, 5),)
    assert block_files(tmp_path / "c") == [
        f"{cache._entry('d/a').name}.{second.generation}"
    ]
    assert read(cache) == NEW


# spec: none
# docs/phases/cache-plan.md, 7.5: check_files costs one metadata request.
def test_check_files_hit(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c", check_files=True)
    read(cache, 0, 1)
    fs.store.log.clear()
    assert read(cache, 0, 1) == OLD[:1]
    assert [op for op, _ in fs.store.log] == ["info"]


# ---------------------------------------------------------------------------
# T6: a partial entry, a changed target, check_files off, a missing block read:
# old bytes or an error, never both.


def mixed_or_error(f, served, start, length, new):
    """Read more of ``f`` after ``served``: an error, or bytes that are one
    version with what was served."""
    try:
        f.seek(start)
        more = f.read(length)
    except OSError as e:
        return e
    assert served == OLD[: len(served)] and more == OLD[start : start + length], (
        f"served {served[:4]!r}... and then {more[:4]!r}... (the new file)"
    )
    return None


class CoarseMtime(TargetFS):
    """No etag: the token is a hash of an mtime in whole seconds and the
    size."""

    protocol = "coarse"
    mtime = 1000.25

    def _describe(self, path):
        info = super()._describe(path)
        info.pop("etag", None)
        info["mtime"] = int(self.mtime)
        return info


class SizeOnly(TargetFS):
    """A token that never changes, as fsspec's HTTP."""

    protocol = "constant"

    def ukey(self, path):
        return "always"


@pytest.mark.parametrize("reopen", [False, True])
@pytest.mark.parametrize(
    "new", [NEW, NEW + b"+", NEW[:-70]], ids=["same-size", "longer", "shorter"]
)
# spec: none
# docs/phases/cache-plan.md, T6 and R6.
def test_t6_no_mixing(new, reopen, tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    f = cache.open("d/a", "rb", block_size=BS)
    served = f.read(10)
    if reopen:
        f.close()
        f = cache.open("d/a", "rb", block_size=BS)
    fs.store.files["d/a"] = new
    assert mixed_or_error(f, served, 300, 100, new) is not None
    f.close()
    # The entry is gone: the next open is the new file.
    assert read(cache) == new


@pytest.mark.parametrize(
    "cls, change",
    [(CoarseMtime, "mtime"), (CoarseMtime, "size"), (SizeOnly, "size")],
    ids=["coarse-mtime-later", "coarse-mtime-size", "constant-token-size"],
)
# spec: none
# docs/phases/cache-plan.md, T6: weak tokens, where the change shows in them.
# A change of the same size within one tick of the mtime, or of the same size
# under a constant token, cannot be seen by any request for metadata.
def test_t6_weak_tokens(cls, change, tmp_path):
    fs = filled(cls=cls)
    cache = make(fs, tmp_path / "c")
    new = NEW + b"+" if change == "size" else NEW
    with cache.open("d/a", "rb", block_size=BS) as f:
        served = f.read(10)
        fs.store.files["d/a"] = new
        if change == "mtime":
            fs.mtime += 1
        assert mixed_or_error(f, served, 300, 100, new) is not None


# spec: none
# docs/phases/cache-plan.md, T6: a file that changed just now can change again
# under the same mtime in full seconds, so later opens do not use its blocks.
def test_t6_a_file_that_changed_just_now_is_not_recorded(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)

    class Seconds(TargetFS):
        protocol = "seconds"

        def info(self, path, **kwargs):
            return {**super().info(path), "mtime": self.mtime}

        def ukey(self, path):
            return str(self.mtime)

    fs = filled(cls=Seconds)
    fs.mtime = int(time.time())
    cache = make(fs, tmp_path / "c")
    with cache.open("d/a", "rb", block_size=BS) as f:
        assert f.read(10) == OLD[:10]
        fs.store.log.clear()
        # The open file itself does keep them.
        assert f.read(10) == OLD[10:20]
        assert fs.store.log == []
    assert not entries(tmp_path / "c") and not block_files(tmp_path / "c")
    fs.store.files["d/a"] = NEW
    assert read(cache, 300, 10) == NEW[300:310]
    assert read(cache, 0, 10) == NEW[:10]
    clock.advance(10)
    read(cache, 0, 10)
    assert record(cache).blocks == ((0, 1),)
    # A time with a fraction names one version.
    fs.store.files["d/b"] = OLD
    fs.mtime = time.time() + 0.5
    if fs.mtime % 1 == 0:
        fs.mtime += 0.25
    read(cache, 0, 10, path="d/b")
    assert record(cache, "d/b") is not None


@pytest.mark.parametrize(
    "modify, age, recorded",
    [
        ("20261226120000", 1, False),
        ("20261226120000", 10, True),
        ("20261226120000.000", 1, False),
        ("20261226120000.250", 1, True),
        ("Dec 26 12:00", 61, False),
        ("Dec 26 12:00", 70, True),
        # The server's clock is 5:45 and 14 hours ahead, 9:30 behind.
        ("Dec 26 17:45", 30, False),
        ("Dec 27 02:00", 30, False),
        ("Dec 26 02:30", 30, False),
        ("Dec 26 2025", 0, True),
        ("Feb 29 12:00", 0, True),
        ("yesterday", 0, True),
    ],
)
# spec: none
# docs/phases/cache-plan.md, T6: the times that FTP servers tell (MLSD in full
# seconds and UTC, LIST in full minutes and an unknown time zone).
def test_t6_ftp_times_of_a_file_that_changed_just_now(
    modify, age, recorded, tmp_path, monkeypatch
):
    noon = datetime(2026, 12, 26, 12, tzinfo=timezone.utc).timestamp()
    monkeypatch.setattr(time, "time", lambda: noon + age)

    class Ftp(TargetFS):
        protocol = "seconds"

        def info(self, path, **kwargs):
            got = super().info(path)
            return {k: got[k] for k in ("name", "size", "type")} | {"modify": modify}

        def ukey(self, path):
            return modify

    cache = make(filled(cls=Ftp), tmp_path / "c")
    assert read(cache, 0, 10) == OLD[:10]
    assert bool(entries(tmp_path / "c")) is recorded


@pytest.mark.parametrize(
    "now, modify",
    [
        ((2027, 1, 1, 0, 0, 30), "Dec 31 23:00"),
        ((2026, 12, 31, 23, 0, 30), "Jan 1 00:00"),
    ],
)
# spec: none
# A listing of 31 December read on 1 January, and the other way round.
def test_t6_ftp_times_over_new_year(now, modify):
    at = datetime(*now, tzinfo=timezone.utc).timestamp()
    assert _cached._ftp_just_changed(modify, at)
    assert not _cached._ftp_just_changed(modify, at + 60)


# spec: none
# docs/phases/cache-plan.md, 7.2: a block file that no record names is not left.
def test_a_drop_during_the_first_fill_leaves_no_file(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    with cache.open("d/a", "rb", block_size=BS) as f:
        fetch = f.cache._read

        def dropping(runs):
            cache.pop_from_cache("d/a")
            return fetch(runs)

        f.cache._read = dropping
        assert f.read(10) == OLD[:10]
        assert len(block_files(tmp_path / "c")) == 1
    assert not entries(tmp_path / "c") and not block_files(tmp_path / "c")


class ChangesUnder(TargetFS):
    """The target changes between the check before a fetch and the fetch."""

    protocol = "changesunder"
    then = None

    def read_data(self, op, path, start, end):
        then, self.then = self.then, None
        if then is not None:
            self.store.files["d/a"] = then
        return super().read_data(op, path, start, end)


@pytest.mark.parametrize("first", [True, False])
# spec: none
# docs/phases/cache-plan.md, T6 and R6: "after, compare again if the handle is
# not pinned".
def test_t6_a_change_during_the_fetch(first, tmp_path):
    fs = filled(cls=ChangesUnder)
    cache = make(fs, tmp_path / "c")
    if not first:
        read(cache, 0, 1)
    fs.then = NEW
    with pytest.raises(OSError):
        read(cache, 300, 10)
    assert not entries(tmp_path / "c")
    assert read(cache) == NEW


@pytest.mark.parametrize("new", [NEW, NEW + b"+"], ids=["same-size", "longer"])
# spec: none
# docs/phases/cache-plan.md, T6: a change between the metadata and the open.
def test_t6_a_change_while_opening(new, tmp_path):
    class Racing(TargetFS):
        protocol = "racing"

        def _open(self, path, mode="rb", **kwargs):
            self.store.files["d/a"] = new
            return super()._open(path, mode=mode, **kwargs)

    fs = filled(cls=Racing)
    cache = make(fs, tmp_path / "c")
    # fsspec's file takes the size it is given, so only the check can tell.
    with pytest.raises(OSError):
        read(cache, 300, 10)
    assert read(cache) == new


# spec: none
# docs/phases/cache-plan.md, T6 and R5: another open replaced the entry.
def test_t6_a_handle_keeps_off_a_newer_generation(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c", check_files=True)
    old = cache.open("d/a", "rb", block_size=BS)
    served = old.read(10)
    fs.store.files["d/a"] = NEW
    assert read(cache, 0, 10) == NEW[:10]
    new_record = record(cache)
    assert mixed_or_error(old, served, 300, 100, NEW) is not None
    # What it already has is still its own.
    old.seek(0)
    assert old.read(BS) == OLD[:BS]
    old.close()
    # The newer entry is not spoilt.
    assert record(cache) == new_record
    assert read(cache) == NEW


@pytest.mark.parametrize("removable", [True, False])
@pytest.mark.parametrize("dropped", [False, True])
# spec: none
# docs/phases/cache-plan.md, R5: a newer generation of the same version is not
# replaced by an earlier handle of it.
def test_an_expired_handle_leaves_the_new_generation(
    dropped, removable, tmp_path, monkeypatch
):
    clock = Clock(monkeypatch)
    if not removable:
        # Windows removes no file that is open, everywhere.
        discard, handles = store_mod._discard, []

        def refused(path):
            if not (handles and "blocks" in Path(path).parts):
                discard(path)

        monkeypatch.setattr(store_mod, "_discard", refused)
    cache = make(filled(), tmp_path / "c", expiry_time=500)
    with cache.open("d/a", "rb", block_size=BS) as old:
        old.read(1)
        if not removable:
            handles.append(old)
        clock.advance(1000)
        if dropped:
            cache.pop_from_cache("d/a")
        else:
            read(cache, 100, 1)
        newer = cache._store.record(cache._entry("d/a"))
        old.seek(300)
        assert old.read(1) == OLD[300:301]
    assert cache._store.record(cache._entry("d/a")) == newer
    left = [] if dropped else [f"{cache._entry('d/a').name}.{newer.generation}"]
    assert block_files(tmp_path / "c") == left


# spec: none
# docs/phases/cache-plan.md, T6: a file that stats at open and finds another
# size than was asked for is handed out without the cache.
def test_t6_an_open_that_finds_another_size(tmp_path):
    class Stats(TargetFS):
        protocol = "stats"
        then = None

        def _open(self, path, mode="rb", size=None, **kwargs):
            if self.then is not None:
                self.store.files[path], self.then = self.then, None
            return super()._open(path, mode=mode, **kwargs)

    fs = filled(cls=Stats)
    cache = make(fs, tmp_path / "c")
    read(cache, 0, 1)
    fs.then = NEW + b"+"
    assert read(cache) == NEW + b"+"
    assert not entries(tmp_path / "c")


# spec: none
# docs/phases/cache-plan.md, R6: after a write through the cache, an earlier
# handle does not record what it fetches as the new file's.
def test_t6_an_earlier_handle_after_our_write(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    old = cache.open("d/a", "rb", block_size=BS)
    served = old.read(10)
    cache.pipe_file("d/a", NEW)
    assert mixed_or_error(old, served, 300, 100, NEW) is not None
    old.close()
    assert read(cache) == NEW


# ---------------------------------------------------------------------------
# T7: a reader that holds a file reads its version to the end.


@pytest.mark.parametrize("how", ["replaced", "dropped", "popped"])
@pytest.mark.parametrize("complete", [True, False])
# spec: none
# docs/phases/cache-plan.md, T7 (B10).
def test_t7_a_held_file(how, complete, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    fs = filled()
    cache = make(fs, tmp_path / "c", expiry_time=500)
    read(cache, 0, -1 if complete else BS)
    held = cache.open("d/a", "rb", block_size=BS)
    assert held.read(5) == OLD[:5]
    if how == "replaced":
        clock.advance(1000)
        fs.store.files["d/a"] = NEW
        assert read(cache) == NEW
    elif how == "dropped":
        cache.pipe_file("d/a", NEW)
        assert read(cache) == NEW
    else:
        cache.pop_from_cache("d/a")
    if complete or how == "popped":
        assert held.read() == OLD[5:]
    else:
        assert held.read(BS - 5) == OLD[5:BS]
        with pytest.raises(OSError):
            held.read()
    held.close()


# spec: none
# docs/phases/cache-plan.md, 7.4: a dropped entry is not recorded again by a
# handle of the same version.
def test_a_popped_entry_and_an_open_handle(tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    with cache.open("d/a", "rb", block_size=BS) as f:
        f.read(1)
        cache.pop_from_cache("d/a")
        f.seek(300)
        assert f.read(1) == OLD[300:301]
        assert f.read() == OLD[301:]
        f.seek(0)
        assert f.read() == OLD
    fs.store.log.clear()
    assert read(cache) == OLD


# ---------------------------------------------------------------------------
# T8: processes and threads that share one directory.


def _many_files(n):
    return {f"d/{i}": bytes([i % 251]) * (BS * 4) for i in range(n)}


def fill_all(root, n, seed, queue):
    fs = filled(_many_files(n))
    cache = make(fs, root)
    cache._store.lock_timeout = 120
    order = sorted(
        range(n), key=lambda i: hashlib.sha256(f"{seed}{i}".encode()).digest()
    )
    wrong = []
    for i in order:
        want = bytes([i % 251]) * (BS * 4)
        with cache.open(f"d/{i}", "rb", block_size=BS) as f:
            f.seek(BS)
            got = f.read(BS)
            f.seek(0)
            got = f.read(BS * 3) + got
        if got != want[: BS * 3] + want[BS : BS * 2]:
            wrong.append(i)
    queue.put((wrong, fetched(fs)))


@pytest.mark.parametrize("method", ["spawn", pytest.param("fork", marks=posix_only)])
# spec: none
# docs/phases/cache-plan.md, T8: no lock; lost records.
def test_t8_processes(method, tmp_path):
    n, workers = 100, 4
    context = multiprocessing.get_context(method)
    queue = context.Queue()
    processes = [
        context.Process(target=fill_all, args=(str(tmp_path / "c"), n, s, queue))
        for s in range(workers)
    ]
    for p in processes:
        p.start()
    results = [queue.get(timeout=120) for _ in processes]
    for p in processes:
        p.join(120)
    assert [wrong for wrong, _ in results] == [[]] * workers
    # Block 1, then blocks 0 and 2 around it: three fetches a file, whoever
    # makes them.
    assert sum(count for _, count in results) == 3 * n


@pytest.mark.parametrize("shared", [False, True], ids=["handles", "one-handle"])
# spec: none
# docs/phases/cache-plan.md, T8: threads.
def test_t8_threads(shared, tmp_path):
    data = os.urandom(BS * 200)
    fs = filled({"d/a": data})
    cache = make(fs, tmp_path / "c")
    cache._store.lock_timeout = 120
    one = cache.open("d/a", "rb", block_size=BS)
    wrong, errors = [], []

    def work(seed):
        try:
            f = one if shared else cache.open("d/a", "rb", block_size=BS)
            for i in range(300):
                start = (i * 37 * (seed + 1)) % (len(data) - 200)
                if f.cache._fetch(start, start + 150) != data[start : start + 150]:
                    wrong.append(start)
        except BaseException as e:  # noqa: BLE001 - reported below
            errors.append(e)

    threads = [threading.Thread(target=work, args=(s,)) for s in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(120)
    assert wrong == [] and errors == []
    assert record(cache).blocks == ((0, 200),)
    ranges = sum(op == "fetch" for op, _ in fs.store.log)
    assert ranges <= 200
    assert read(cache) == data


# ---------------------------------------------------------------------------
# T9 and T15: a filler that hangs; a drop during a fill.


class Hangs(TargetFS):
    """The first fetch waits for ``release``; ``then`` runs inside it."""

    protocol = "hangs"
    hang = True

    def read_data(self, op, path, start, end):
        if self.hang:
            self.hang = False
            self.entered.set()
            assert self.release.wait(60)
        return super().read_data(op, path, start, end)


def hanging():
    fs = filled(cls=Hangs)
    fs.entered, fs.release = threading.Event(), threading.Event()
    return fs


# spec: none
# docs/phases/cache-plan.md, T9 and R7: a waiter gets the file and records
# nothing.
def test_t9_a_filler_that_hangs(tmp_path):
    fs = hanging()
    cache = make(fs, tmp_path / "c")
    cache._store.lock_timeout = 1
    got = []
    filler = threading.Thread(target=lambda: got.append(read(cache, 0, 100)))
    filler.start()
    assert fs.entered.wait(60)
    began = time.monotonic()
    assert read(cache, 200, 100) == OLD[200:300]
    assert 0.9 < time.monotonic() - began < 30
    assert not entries(tmp_path / "c")
    fs.release.set()
    filler.join(60)
    assert got == [OLD[:100]]
    assert record(cache).blocks == ((0, 2),)


# spec: none
# docs/phases/cache-plan.md, T15 and R8: a fill that a drop overtook records
# nothing.
@pytest.mark.parametrize("present", [False, True])
def test_t15_a_drop_during_a_fill(present, tmp_path):
    fs = hanging()
    cache = make(fs, tmp_path / "c")
    if present:
        fs.hang = False
        read(cache, 0, 1)
        fs.hang = True
    got = []
    filler = threading.Thread(target=lambda: got.append(read(cache, 200, 100)))
    filler.start()
    assert fs.entered.wait(60)
    cache.pop_from_cache("d/a")
    fs.release.set()
    filler.join(60)
    assert got == [OLD[200:300]]
    assert not entries(tmp_path / "c")


# spec: none
# docs/phases/cache-plan.md, 1: waiting never happens on an event loop.
def test_a_sync_read_on_a_loop_thread_does_not_wait(tmp_path):
    fs = hanging()
    cache = make(fs, tmp_path / "c")
    filler = threading.Thread(target=lambda: read(cache, 0, 1))
    filler.start()
    assert fs.entered.wait(60)

    async def main():
        began = time.monotonic()
        assert read(cache, 0, 100) == OLD[:100]
        return time.monotonic() - began

    took = asyncio.run(main())
    fs.release.set()
    filler.join(60)
    assert took < 10


@pytest.mark.parametrize("call", ["cat_file", "cat", "cat_ranges"])
# spec: none
# docs/phases/cache-plan.md, 5, "Async": disk work runs on a thread.
def test_an_awaited_read_does_not_block_the_loop(call, tmp_path):
    fs = hanging()
    fs_async = make(fs, tmp_path / "c")
    args = {"cat_file": ("d/a",), "cat": (["d/a"],)}.get(call, (["d/a"], 0, 10))

    async def main():
        task = asyncio.create_task(getattr(fs_async, f"_{call}")(*args))
        while not fs.entered.is_set():
            await asyncio.sleep(0.001)
        fs.release.set()
        return await task

    assert asyncio.run(main())


@posix_only
# spec: none
# docs/phases/cache-plan.md, T9: a fork while a block is being fetched.
def test_t9_fork_during_a_fill(tmp_path):
    fs = hanging()
    cache = make(fs, tmp_path / "c")
    cache._store.lock_timeout = 1
    filler = threading.Thread(target=lambda: read(cache, 0, 1))
    filler.start()
    assert fs.entered.wait(60)
    pid = os.fork()
    if pid == 0:
        ok = False
        try:
            fs.hang = False
            began = time.monotonic()
            ok = read(cache, 200, 9) == OLD[200:209] and time.monotonic() - began < 30
        finally:
            os._exit(0 if ok else 1)
    assert os.waitpid(pid, 0)[1] == 0
    fs.release.set()
    filler.join(60)


# ---------------------------------------------------------------------------
# T16 and the ledger.


class Server(BaseHTTPRequestHandler):
    """One file, with ranges, a strong ETag and ``If-Match``."""

    protocol_version = "HTTP/1.1"
    body = OLD
    log: list[str]

    def log_message(self, *args):
        pass

    def _answer(self, send: bool):
        cls = type(self)
        cls.log.append(self.command)
        body = cls.body
        etag = f'"{hashlib.sha256(body).hexdigest()}"'
        status, start, stop = 200, 0, len(body)
        if self.headers.get("If-Match", etag) != etag:
            status, stop = 412, 0
        elif self.headers.get("Range"):
            first, _, last = self.headers["Range"].partition("=")[2].partition("-")
            start, stop, status = int(first), min(int(last) + 1, len(body)), 206
        self.send_response(status)
        self.send_header("Content-Length", str(stop - start))
        self.send_header("ETag", etag)
        self.send_header("Accept-Ranges", "bytes")
        if status == 206:
            self.send_header("Content-Range", f"bytes {start}-{stop - 1}/{len(body)}")
        self.end_headers()
        if send:
            self.wfile.write(body[start:stop])

    def do_HEAD(self):
        self._answer(False)

    def do_GET(self):
        self._answer(True)


@pytest.fixture
def web(monkeypatch):
    """A URL, its handler class, and fsfast's filesystem for it."""
    import fsfast

    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    handler = type("Handler", (Server,), {"log": []})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
    yield f"http://127.0.0.1:{server.server_port}/a.bin", handler, fs
    server.shutdown()
    server.server_close()


# spec: none
# docs/phases/cache-plan.md, 8 and T16: requests on the wire of an fsfast
# backend whose handles are pinned.
def test_t16_requests_on_the_wire(web, tmp_path):
    url, handler, fs = web
    cache = make(fs, tmp_path / "c")

    def count(start, length) -> int:
        handler.log.clear()
        assert read(cache, start, length, url) == handler.body[start : start + length]
        return len(handler.log)

    ledger.gate("cache.block.miss.requests", count(0, 10))
    # Reopened, and partly cached: nothing is asked.
    ledger.gate("cache.block.hit.requests", count(0, 10))
    # A later miss: the check, and the range.
    ledger.gate("cache.block.miss.requests", count(200, 10))


# spec: none
# docs/phases/cache-plan.md, T6, the pinned target: the handle's own version
# is asked for, and a changed file is refused.
def test_t6_a_pinned_handle(web, tmp_path):
    url, handler, fs = web
    cache = make(fs, tmp_path / "c")
    with cache.open(url, "rb", block_size=BS) as f:
        served = f.read(10)
        handler.body = NEW
        assert mixed_or_error(f, served, 300, 100, NEW) is not None
    assert read(cache, path=url) == NEW


# spec: none
# docs/phases/cache-plan.md, R6: the same for an entry reopened from its
# record, without a request at open.
def test_t6_a_pinned_handle_reopened(web, tmp_path):
    url, handler, fs = web
    cache = make(fs, tmp_path / "c")
    served = read(cache, 0, 10, url)
    handler.body = NEW
    handler.log.clear()
    with cache.open(url, "rb", block_size=BS) as f:
        assert handler.log == []
        assert f.size == len(OLD)
        assert f.read(10) == served
        assert mixed_or_error(f, served, 300, 100, NEW) is not None


# spec: none
# docs/phases/cache-plan.md, T6: a server that sends no ETag but a date.
def test_t6_an_http_server_without_etags(tmp_path, monkeypatch):
    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    (tmp_path / "www").mkdir()
    page = tmp_path / "www" / "a"
    page.write_bytes(OLD)
    os.utime(page, (10**9, 10**9))

    class Quiet(SimpleHTTPRequestHandler):
        def log_message(self, *args):
            pass

    handler = functools.partial(Quiet, directory=str(tmp_path / "www"))
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        cache = make(fsfast.HTTPFileSystem(), tmp_path / "c")
        url = f"http://127.0.0.1:{server.server_port}/a"
        assert read(cache, 0, 10, path=url) == OLD[:10]
        assert read(cache, 70, 10, path=url) == OLD[70:80]
        page.write_bytes(NEW)
        os.utime(page, (10**9 + 60, 10**9 + 60))
        with pytest.raises(OSError):
            read(cache, 300, 10, path=url)
        assert read(cache, 300, 10, path=url) == NEW[300:310]
    finally:
        server.shutdown()
        server.server_close()


class OneRequest(TargetFS):
    """Each call is one request."""

    protocol = "oneblock"


# spec: none
# docs/phases/cache-plan.md, 8: an unpinned handle checks again after a fetch.
def test_t16_requests_unpinned(tmp_path):
    fs = filled(cls=OneRequest)
    cache = make(fs, tmp_path / "c")

    def count(start) -> int:
        fs.store.log.clear()
        assert read(cache, start, 10) == OLD[start : start + 10]
        return len(fs.store.log)

    ledger.gate("cache.block.miss_unpinned.requests", count(0))
    ledger.gate("cache.block.hit.requests", count(0))
    ledger.gate("cache.block.miss_unpinned.requests", count(200))


# spec: none
# docs/phases/cache-plan.md, 8: a small random read fetches one block.
def test_t16_bytes_of_a_random_read(web, tmp_path):
    url, handler, fs = web
    bs = 2**16
    handler.body = os.urandom(bs * 8)
    cache = make(fs, tmp_path / "c")
    asked = []
    with cache.open(url, "rb", block_size=bs) as f:
        real = f.cache._read

        def counting(runs):
            got = real(runs)
            asked.extend(map(len, got))
            return got

        f.cache._read = counting
        f.seek(bs * 5 + 100)
        assert f.read(4096) == handler.body[bs * 5 + 100 :][:4096]
    ledger.gate("cache.block.random_4k.bytes_fetched", sum(asked))


@pytest.mark.parametrize("call", ["cat", "cat_ranges"])
# spec: none
# docs/phases/cache-plan.md, 7.5: metadata of the misses together.
def test_a_batch_asks_for_metadata_together(call, tmp_path):
    class Counting(AsyncTargetFS):
        protocol = "waves"
        in_flight = most = 0

        async def _info(self, path, **kwargs):
            self.in_flight += 1
            self.most = max(self.most, self.in_flight)
            try:
                return await super()._info(path, **kwargs)
            finally:
                self.in_flight -= 1

    files = {f"d/{i}": OLD for i in range(20)}
    fs = filled(files, Counting, latency=0.01)
    cache = make(fs, tmp_path / "c")
    if call == "cat":
        assert cache.cat(list(files)) == files
    else:
        assert cache.cat_ranges(list(files), 1, 9) == [OLD[1:9]] * 20
    assert fs.most == 20
    # One each, and one more after each fetch: these files are not pinned.
    assert sum(op == "info" for op, _ in fs.store.log) == 40


# ---------------------------------------------------------------------------
# T25: the file object and the rest of the surface.


def lines_file():
    return b"".join(b"line %d\n" % i for i in range(40))


def surface(f, data):
    """What the file's methods give; ``data`` is what it holds."""
    want = io.BytesIO(data)
    assert f.readline() == want.readline()
    assert next(iter(f)) == want.readline()
    assert [f.readline(), f.readline()] == [want.readline(), want.readline()]
    assert f.tell() == want.tell()
    assert list(f) == list(want)
    assert f.seek(3) == 3
    assert f.readlines() == data[3:].splitlines(keepends=True)
    f.seek(-20, 2)
    buffer = bytearray(8)
    assert f.readinto(buffer) == 8 and buffer == data[-20:-12]
    f.seek(0)
    # A complete entry is a plain local file, without fsspec's extras.
    if hasattr(f, "readuntil"):
        assert f.readuntil(b"5") == data[: data.index(b"5") + 1]


# spec: none
# docs/phases/cache-plan.md, 5 and T25: the target's own file object.
def test_t25_block_file_methods(tmp_path):
    data = lines_file()
    fs = filled({"d/a": data})
    cache = make(fs, tmp_path / "c")
    with cache.open("d/a", "rb", block_size=BS) as f:
        assert type(f).__name__ == "_TargetFile"
        assert f.size == len(data) and f.blocksize == BS
        assert f.info()["name"] == "d/a" and f.details["size"] == len(data)
        assert f.path == "d/a" and f.mode == "rb"
        surface(f, data)
    assert f.closed
    with pytest.raises(ValueError):
        f.read()
    with cache.open("d/a", "r", block_size=BS) as text:
        assert text.readline() == "line 0\n"


# spec: none
# docs/phases/cache-plan.md, 5: fsfast's files read lines through the cache
# too, not from the backend.
def test_t25_fsfast_file_methods_read_through_the_cache(web, tmp_path):
    url, handler, fs = web
    data = handler.body = lines_file()
    cache = make(fs, tmp_path / "c")
    with cache.open(url, "rb", block_size=BS) as f:
        surface(f, data)
        assert f.read_ranges([(1, 5), (100, 110)]) == [data[1:5], data[100:110]]
    read(cache, 0, 1, url)
    handler.log.clear()
    with cache.open(url, "rb", block_size=BS) as f:
        surface(f, data)
    assert handler.log == []


# spec: none
# docs/phases/cache-plan.md, T16: lines of cached blocks cost no request, also
# through fsfast's own file, which would read them from the backend.
def test_t25_lines_of_a_partial_entry_cost_no_request(web, tmp_path):
    url, handler, fs = web
    data = handler.body = b"".join(b"line %06d\n" % i for i in range(20_000))
    cache = make(fs, tmp_path / "c")
    step = 2**17  # one block holds all that the steps of a line search read
    with cache.open(url, "rb", block_size=step) as f:
        f.read(1)
    handler.log.clear()
    want = data.splitlines(keepends=True)
    with cache.open(url, "rb", block_size=step) as f:
        assert f.readline() == want[0]
        assert next(iter(f)) == want[1]
        assert next(f) == want[2]
        assert f.readlines(1) == want[3:4]
        assert f.readuntil() == want[4]
        assert f.readline(3) == want[5][:3]
    assert handler.log == []


# spec: none
# docs/phases/cache-plan.md, 5: the handle's cache is fsspec's MMapCache.
def test_t25_the_cache_is_an_mmapcache(tmp_path):
    cache = make(filled(), tmp_path / "c")
    with cache.open("d/a", "rb", block_size=BS) as f:
        assert isinstance(f.cache, fsspec.caching.MMapCache)
        f.read(1)
        f.read(1)
        assert f.cache.miss_count == 1 and f.cache.hit_count == 1
        f.seek(0)
        f.read(1)
        assert f.cache.hit_count == 2
    assert isinstance(cache, fsspec_cached.CachingFileSystem)
    assert not isinstance(cache, WholeFileCacheFileSystem)


# spec: none
# docs/phases/cache-plan.md, T25: rollback and a failed commit.
def test_t25_transactions(tmp_path):
    class Failing(TargetFS):
        protocol = "failing"
        fail = False

        def _open(self, path, mode="rb", **kwargs):
            f = super()._open(path, mode=mode, **kwargs)
            if self.fail and mode == "wb":

                def commit():
                    self.store.files[path] = b"half"
                    raise OSError("injected")

                f.commit = commit
            return f

    fs = filled(cls=Failing)
    cache = make(fs, tmp_path / "c")
    assert read(cache) == OLD
    with cache.transaction:
        cache.pipe_file("d/a", NEW)
        assert fs.store.files["d/a"] == OLD
    assert read(cache) == NEW
    fs.fail = True
    with pytest.raises(OSError), cache.transaction, cache.open("d/a", "wb") as f:
        f.write(OLD)
    assert read(cache) == b"half"


@pytest.mark.parametrize("mode", ["ab", "wb"])
# spec: none
# docs/phases/cache-plan.md, 7.5: blockcache writes go to the target and drop
# the entry.
def test_t25_writes_go_to_the_target(mode, tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    read(cache)
    with cache.open("d/a", mode) as f:
        assert type(f).__name__ == "_TargetFile"
        f.write(NEW)
    assert not entries(tmp_path / "c") and not block_files(tmp_path / "c")
    want = OLD + NEW if mode == "ab" else NEW
    assert fs.store.files["d/a"] == want
    assert read(cache) == want


# spec: none
# docs/phases/cache-plan.md, 5, "Kept": open_many.
def test_t25_open_many(tmp_path):
    from fsspec.core import OpenFile, OpenFiles

    fs = filled({"d/a": OLD, "d/b": NEW})
    cache = make(fs, tmp_path / "c")

    def opened(mode):
        return OpenFiles(
            [OpenFile(cache, p, mode) for p in ("d/a", "d/b")], mode=mode, fs=cache
        )

    for _ in range(2):
        with opened("rb") as files:
            assert [f.read() for f in files] == [OLD, NEW]
    with opened("wb") as files:
        for f in files:
            f.write(b"w")
    assert fs.store.files == {"d/a": b"w", "d/b": b"w"}
    assert cache.cat_file("d/a") == b"w"


# spec: none
# docs/phases/cache-plan.md, 5, "Kept".
def test_t25_kept_methods(tmp_path):
    cache = make(filled(), tmp_path / "c")
    assert not cache._check_file("d/a")
    read(cache, 0, 1)
    detail, name = cache._check_file("d/a")
    assert detail["blocks"] == {0} and detail["original"] == "d/a"
    assert os.path.getsize(name) == len(OLD)
    read(cache)
    assert cache._check_file("d/a")[0]["blocks"] is True
    assert cache.cache_size() > 0
    cache.pop_from_cache("d/a")
    assert not cache._check_file("d/a") and not block_files(tmp_path / "c")


def read_in_child(payload, path, queue):
    queue.put(read(pickle.loads(payload), path=path))


# spec: none
# docs/phases/cache-plan.md, T25: pickling to a spawned child.
def test_t25_pickling_to_a_spawned_child(tmp_path):
    import fsfast

    path = (tmp_path / "t.bin").as_posix()
    Path(path).write_bytes(OLD)
    fs = fsfast.LocalFileSystem(skip_instance_cache=True)
    cache = make(fs, tmp_path / "c")
    assert read(cache, 0, 1, path) == OLD[:1]
    context = multiprocessing.get_context("spawn")
    queue = context.Queue()
    child = context.Process(
        target=read_in_child, args=(pickle.dumps(cache), path, queue)
    )
    child.start()
    assert queue.get(timeout=60) == OLD
    child.join(60)


# spec: none
# docs/phases/cache-plan.md, T25: chained URLs.
def test_t25_chained_url(tmp_path, monkeypatch):
    import fsfast

    registry = importlib.import_module("fsspec.registry")._registry
    monkeypatch.setitem(registry, "blockcache", CachingFileSystem)
    path = tmp_path / "t.bin"
    path.write_bytes(OLD)
    monkeypatch.setitem(registry, "file", fsfast.LocalFileSystem)
    with fsspec.open(
        f"blockcache::file://{path.as_posix()}",
        blockcache={"cache_storage": str(tmp_path / "c")},
    ) as f:
        assert f.read() == OLD


@pytest.mark.parametrize("backend", ["local", "memory"])
# spec: none
# docs/phases/cache-plan.md, 1: over every fsfast backend.
def test_over_fsfast_backends(backend, tmp_path):
    import fsfast

    if backend == "local":
        fs = fsfast.LocalFileSystem(skip_instance_cache=True)
        root = str(tmp_path / "t").replace(os.sep, "/")
    else:
        fs = fsfast.MemoryFileSystem(skip_instance_cache=True)
        root = f"/block-test-{os.getpid()}"
    fs.makedirs(root, exist_ok=True)
    a = f"{root}/a"
    data = lines_file()
    fs.pipe_file(a, data)
    cache = make(fs, tmp_path / "c")
    assert read(cache, 10, 100, a) == data[10:110]
    with cache.open(a, "rb", block_size=BS) as f:
        surface(f, data)
    assert cache.cat([a]) == {fs._strip_protocol(a): data}
    assert cache.cat_ranges([a, a], [0, -9], [5, None]) == [data[:5], data[-9:]]

    async def awaited():
        return await cache._cat_file(a, 1, 9)

    assert asyncio.run(awaited()) == data[1:9]
    with cache.open(a, "wb") as f:
        f.write(NEW)
    assert cache.cat_file(a) == NEW
    cache.rm(root, recursive=True)
    with pytest.raises(FileNotFoundError):
        cache.cat_file(a)


# spec: none
# docs/phases/cache-plan.md, 5: compression with blockcache stays as it is in
# fsspec, which cannot do it.
def test_compression_is_refused(tmp_path):
    with pytest.raises(NotImplementedError):
        make(target(), tmp_path / "c", compression="gzip")


# spec: none
# docs/phases/cache-plan.md, 7.2: the two kinds of entry share one directory.
def test_whole_and_block_entries_in_one_directory(tmp_path):
    fs = filled()
    blocks = make(fs, tmp_path / "c")
    whole = WholeFileCacheFileSystem(
        fs=fs, cache_storage=str(tmp_path / "c"), skip_instance_cache=True
    )
    name = blocks._entry("d/a").name
    read(blocks, 0, 1)
    assert whole.cat_file("d/a") == OLD
    assert (tmp_path / "c" / name).exists() and not block_files(tmp_path / "c")
    fs.store.log.clear()
    assert read(blocks) == OLD and fs.store.log == []
    blocks.pop_from_cache("d/a")
    whole.cat_file("d/a")
    blocks._store.drop([name])
    read(blocks, 0, 1)
    assert not (tmp_path / "c" / name).exists()


# spec: none
# docs/phases/cache-plan.md, 7.2: a block file that is not the one the record
# was written for is a miss.
@pytest.mark.parametrize("damage", ["short", "gone", "replaced"])
def test_a_damaged_block_file_is_a_miss(damage, tmp_path):
    fs = filled()
    cache = make(fs, tmp_path / "c")
    read(cache, 0, 1)
    (file,) = block_files(tmp_path / "c")
    path = tmp_path / "c" / ".fsfast" / "blocks" / file
    if damage == "short":
        os.truncate(path, 10)
    elif damage == "gone":
        path.unlink()
    else:
        other = tmp_path / "other"
        other.write_bytes(bytes(len(OLD)))
        os.replace(other, path)
    assert read(cache, 0, 10) == OLD[:10]
    assert read(cache) == OLD


@pytest.mark.parametrize("protocol", ["smb", "sftp"])
# spec: none
# docs/phases/cache-plan.md, 7.5: "the named info key where we know one that
# follows content"; smb's and sftp's info hold the access time, so their ukey
# changes when the file is read.
def test_a_read_does_not_change_the_version(protocol, tmp_path):
    class AccessTime(TargetFS):
        reads = 0

        def _describe(self, path):
            info = super()._describe(path)
            info.pop("etag", None)
            self.reads += 1
            return {**info, "mtime": 5.0, "time": float(self.reads)}

    AccessTime.protocol = protocol
    fs = filled(cls=AccessTime)
    cache = make(fs, tmp_path / "c")
    assert read(cache, 0, 10) == OLD[:10]
    assert read(cache, 200, 10) == OLD[200:210]
    assert read(cache) == OLD


# spec: none
# docs/phases/cache-plan.md, 7.1: fsspec's class resolves only listed names on
# itself; a plain subclass method is the target's.
def test_t14_each_override_is_the_one_that_runs(tmp_path):
    from fsfast import _cached

    cache = make(filled(), tmp_path / "c")
    seen = set()
    for base in CachingFileSystem.__mro__:
        if base.__module__ != _cached.__name__:
            continue
        for name, value in vars(base).items():
            if name.startswith("__") or name in seen or name == "_latest":
                continue
            seen.add(name)
            if inspect.isfunction(value):
                assert getattr(cache, name).__func__ is value, f"{name} is not ours"
    assert {"_open", "_read_file", "_many", "commit_many", "_token"} <= seen
    assert cache.local_file is False
