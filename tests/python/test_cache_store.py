"""The caches' store: T8, T9, T11, T15 and T23 of the cache plan, the kill
points of T2 that lie inside the store, and sections 7.2 to 7.4 and 7.6.

docs/phases/cache-plan.md. The store has no fsspec counterpart, so these tests
drive ``fsfast._cache_store`` itself.
"""

from __future__ import annotations

import errno
import json
import multiprocessing
import os
import random
import re
import stat
import sys
import threading
import time
import uuid
from pathlib import Path

import pytest
from cache_harness import ACCOUNTS, AsyncTargetFS, S3LikeFS, TargetFS, target
from fsfast import _cache_store as store_mod
from fsfast._cache_store import (
    Fetched,
    LockTimeout,
    Store,
    UnsafeName,
    UnsafeStore,
    check_name,
    identity,
)
from fsspec.implementations.dirfs import DirFileSystem
from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

POSIX = os.name == "posix"
posix_only = pytest.mark.skipif(not POSIX, reason="needs fork, modes or FIFOs")
WHO = "0" * 64


def content(path: str, version: int = 1) -> bytes:
    return f"{path} version {version};".encode() * 7


def writer(data: bytes, token: str | None = "t"):
    """A fetch that writes ``data`` to the temporary file it is given."""

    def fetch(temp: str) -> Fetched:
        with open(temp, "wb") as f:
            f.write(data)
        return Fetched(size=len(data), token=token)

    return fetch


def never(temp: str) -> Fetched:
    raise AssertionError("an entry that should be a hit was fetched")


def read(hit) -> bytes:
    with hit.file as f:
        data = f.read()
    hit.discard()
    return data


def cached(store: Store, entry):
    """What a lookup serves: the bytes, or None for a miss."""
    hit = store.lookup(entry)
    return None if hit is None else read(hit)


def temps(store: Store) -> list[str]:
    return os.listdir(os.path.join(store.root, ".fsfast", "tmp"))


# ---------------------------------------------------------------------------
# Publishing and looking up (R1 to R3).


# spec: none
# docs/phases/cache-plan.md, R2 and R3.
def test_fill_publishes_and_a_hit_fetches_nothing(tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    hit = store.fill(entry, writer(b"abc"))
    assert not hit.private
    assert hit.file.name == store.data_path(entry.name)
    assert (hit.record.size, hit.record.token, hit.record.path) == (3, "t", "d/a")
    assert read(hit) == b"abc"
    assert read(store.fill(entry, never)) == b"abc"
    assert read(Store(tmp_path / "c").fill(entry, never)) == b"abc"
    assert temps(store) == []


# spec: none
# docs/phases/cache-plan.md, 7.2: the default name separates targets and paths.
def test_the_default_name_covers_identity_and_path(tmp_path):
    store = Store(tmp_path / "c")
    names = {
        store.entry(who, path).name
        for who in (WHO, "1" * 64)
        for path in ("d/a", "d/b", "d/\udcff")
    }
    assert len(names) == 6
    for name in names:
        assert check_name(name) == name


# spec: none
# docs/phases/cache-plan.md, R3 and T12's collision: a record of another path
# or target under the same name is a miss.
def test_a_shared_name_never_serves_the_other_entry(tmp_path):
    store = Store(tmp_path / "c")
    first = store.entry(WHO, "one/data", name="data")
    second = store.entry(WHO, "two/data", name="data")
    other = store.entry("1" * 64, "one/data", name="data")
    assert read(store.fill(first, writer(b"first"))) == b"first"
    assert cached(store, second) is None
    assert cached(store, other) is None
    assert read(store.fill(second, writer(b"second"))) == b"second"
    assert cached(store, first) is None


@pytest.mark.parametrize("change", ["rewritten", "grown", "replaced", "vanished"])
# spec: none
# docs/phases/cache-plan.md, R3: a changed, replaced or vanished data file.
def test_a_data_file_that_differs_from_its_record_is_a_miss(change, tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"0123456789")))
    data = Path(store.data_path(entry.name))
    if change == "rewritten":
        data.write_bytes(b"9876543210")
        os.utime(data, ns=(1, 1))
    elif change == "grown":
        data.write_bytes(b"0123456789+")
    elif change == "replaced":
        (tmp_path / "new").write_bytes(b"9876543210")
        stamp = data.stat().st_mtime_ns
        os.utime(tmp_path / "new", ns=(stamp, stamp))
        os.replace(tmp_path / "new", data)
    else:
        data.unlink()
    assert cached(store, entry) is None
    assert read(store.fill(entry, writer(b"fresh"))) == b"fresh"


# spec: none
# docs/phases/cache-plan.md, R2: check the length where the size is known.
def test_a_short_fetch_is_not_published(tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")

    def short(temp):
        with open(temp, "wb") as f:
            f.write(b"abc")
        return Fetched(size=4, token="t")

    with pytest.raises(OSError, match="4 bytes"):
        store.fill(entry, short)
    assert cached(store, entry) is None
    assert temps(store) == []


# spec: none
# docs/phases/cache-plan.md, R1: a published file is replaced, never written.
def test_a_reader_keeps_its_version_over_a_replacement(tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    old = store.fill(entry, writer(b"old content"))
    new = store.fill(entry, writer(b"new"), accept=lambda record: False)
    if POSIX:
        assert not new.private
        assert read(new) == b"new"
    else:
        read(new)
    assert read(old) == b"old content"


@pytest.mark.parametrize("durable", [True, False])
# spec: none
# docs/phases/cache-plan.md, 8 (cache.whole.miss.fsyncs) and R2.
def test_a_publish_flushes_the_data_once_when_durable(durable, tmp_path, monkeypatch):
    store = Store(tmp_path / "c", durable=durable)
    calls = []
    real = os.fsync
    monkeypatch.setattr(os, "fsync", lambda fd: (calls.append(fd), real(fd)))
    read(store.fill(store.entry(WHO, "d/a"), writer(b"abc")))
    assert len(calls) == int(durable)


@posix_only
@pytest.mark.parametrize("durable", [True, False])
# spec: none
# docs/phases/cache-plan.md, R8: a removal that a power loss undoes would serve
# the old content again, so a drop flushes the directory it removed records
# from before it returns.
def test_a_drop_flushes_what_it_removed(durable, tmp_path, monkeypatch):
    store = Store(tmp_path / "c", durable=durable)
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    entries = os.stat(tmp_path / "c" / ".fsfast" / "entries").st_ino
    left = []
    real = os.fsync

    def fsync(fd):
        if os.fstat(fd).st_ino == entries:
            left.append(os.listdir(tmp_path / "c" / ".fsfast" / "entries"))
        real(fd)

    monkeypatch.setattr(os, "fsync", fsync)
    store.drop(names=[entry.name])
    assert left == ([[]] if durable else [])
    # Nothing removed, nothing to flush.
    store.drop(names=[entry.name])
    store.drop(trees=["d"])
    assert len(left) == int(durable)


# spec: none
# A published file that cannot be opened is that error, not a missing
# temporary file.
def test_a_published_file_that_cannot_be_opened(tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    real = store_mod._open_data

    def opened(path):
        if path == store.data_path(entry.name):
            raise OSError(errno.EMFILE, "too many open files", path)
        return real(path)

    with monkeypatch.context() as patch:
        patch.setattr(store_mod, "_open_data", opened)
        with pytest.raises(OSError, match="too many open files"):
            store.fill(entry, writer(b"abc"))
    assert read(store.fill(entry, never)) == b"abc"


# ---------------------------------------------------------------------------
# T8: many processes and threads on the same entries.

FILES = [f"d/{i:03d}" for i in range(500)]


def fill_everything(root: str, log: str, seed: int) -> None:
    """One worker of T8: every file, half singly and half as one batch."""
    store = Store(root, lock_timeout=120)
    order = list(FILES)
    random.Random(seed).shuffle(order)

    def fetch(path):
        def run(temp):
            # A file for each fetch: appending to one is not atomic on Windows.
            Path(log, f"{path[2:]}-{uuid.uuid4().hex}").touch(exist_ok=False)
            return writer(content(path))(temp)

        return run

    for path in order[:250]:
        got = read(store.fill(store.entry(WHO, path), fetch(path)))
        assert got == content(path), path
    entries = [store.entry(WHO, path) for path in order[250:]]

    def fetch_many(wanted):
        return [fetch(entries[i].path)(temp) for i, temp in wanted]

    def use(i, hit):
        return read(hit)

    got = store.fill_many(entries, fetch_many, use)
    assert got == [content(e.path) for e in entries]


def _assert_one_fetch_each(tmp_path):
    fetched = [f"d/{name.partition('-')[0]}" for name in os.listdir(tmp_path / "log")]
    assert sorted(fetched) == FILES, "every file is fetched exactly once"
    store = Store(tmp_path / "c")
    for path in FILES:
        assert cached(store, store.entry(WHO, path)) == content(path)
    assert temps(store) == []


@pytest.mark.parametrize(
    "method",
    ["spawn", pytest.param("fork", marks=posix_only)],
)
# spec: none
# docs/phases/cache-plan.md, T8 and R7.
def test_t8_eight_processes_fetch_each_file_once(method, tmp_path):
    context = multiprocessing.get_context(method)
    (tmp_path / "log").mkdir()
    args = (str(tmp_path / "c"), str(tmp_path / "log"))
    workers = [
        context.Process(target=fill_everything, args=(*args, seed)) for seed in range(8)
    ]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join(240)
    assert [w.exitcode for w in workers] == [0] * 8
    _assert_one_fetch_each(tmp_path)


def run_threads(count, call):
    errors = []

    def guarded(i):
        try:
            call(i)
        except BaseException as e:  # noqa: BLE001 - reported below
            errors.append(e)

    threads = [threading.Thread(target=guarded, args=(i,)) for i in range(count)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(240)
    assert not any(thread.is_alive() for thread in threads)
    assert not errors, errors[:3]


# spec: none
# docs/phases/cache-plan.md, T8: the same between the threads of one process.
def test_t8_eight_threads_fetch_each_file_once(tmp_path):
    (tmp_path / "log").mkdir()
    args = (str(tmp_path / "c"), str(tmp_path / "log"))
    run_threads(8, lambda seed: fill_everything(*args, seed))
    _assert_one_fetch_each(tmp_path)


# ---------------------------------------------------------------------------
# T9: waiting is bounded, and fork leaves no inherited state.


def hold_lock(root, name, held, release):
    """Another process that takes an entry's lock and keeps it."""
    lock = Store(root).lock(name)
    assert lock.acquire(30)
    held.set()
    release.wait(60)


class Holder:
    """A process holding the lock of ``name`` for the length of a block."""

    def __init__(self, root, name):
        context = multiprocessing.get_context("spawn")
        self.held = context.Event()
        self.release = context.Event()
        args = (str(root), name, self.held, self.release)
        self.process = context.Process(target=hold_lock, args=args)

    def __enter__(self):
        self.process.start()
        assert self.held.wait(60)
        return self

    def __exit__(self, *exc):
        self.release.set()
        self.process.join(30)
        if self.process.is_alive():
            self.process.kill()


# spec: none
# docs/phases/cache-plan.md, T9 and R7: a hung filler in another process.
def test_t9_a_waiter_gives_up_and_publishes_nothing(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    with Holder(tmp_path / "c", entry.name):
        began = time.monotonic()
        hit = store.fill(entry, writer(b"abc"))
        waited = time.monotonic() - began
        assert hit.private
        assert read(hit) == b"abc"
        assert 0.9 <= waited < 20, waited
        assert cached(store, entry) is None
        assert temps(store) == [], "discard removes the private copy"
    assert not store.fill(entry, writer(b"abc")).private


# spec: none
# docs/phases/cache-plan.md, T9: the same when the holder is a thread.
def test_t9_a_thread_that_hangs_delays_others_only_for_the_timeout(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    held, release = threading.Event(), threading.Event()

    def hang(temp):
        held.set()
        release.wait(60)
        return writer(b"abc")(temp)

    thread = threading.Thread(target=lambda: read(store.fill(entry, hang)))
    thread.start()
    try:
        assert held.wait(30)
        began = time.monotonic()
        hit = store.fill(entry, writer(b"abc"))
        assert hit.private and read(hit) == b"abc"
        assert time.monotonic() - began < 20
    finally:
        release.set()
        thread.join(30)
    assert cached(store, entry) == b"abc"


# spec: none
# docs/phases/cache-plan.md, R7: a batch with a held entry neither waits with
# other locks taken nor publishes the held one.
def test_t9_a_batch_fetches_free_entries_first(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=3)
    entries = [store.entry(WHO, p) for p in ("d/a", "d/b", "d/c")]
    batches = []
    began = []

    def fetch_many(wanted):
        if not batches:
            waited = time.monotonic() - began[0]
            assert waited < 2.5, "waited for a held entry before fetching the free"
        batches.append([entries[i].path for i, _ in wanted])
        for i, _ in wanted:
            if len(wanted) == 1:
                for other in entries:
                    if other is not entries[i]:
                        lock = store.lock(other.name)
                        assert lock.acquire(0), "a batch waited with locks held"
                        lock.release()
        return [writer(content(entries[i].path))(temp) for i, temp in wanted]

    with Holder(tmp_path / "c", entries[1].name):
        began.append(time.monotonic())
        got = store.fill_many(entries, fetch_many, lambda i, h: (h.private, read(h)))
    assert got == [(e.path == "d/b", content(e.path)) for e in entries]
    assert sorted(batches[0]) == ["d/a", "d/c"] and batches[1] == ["d/b"]
    assert cached(store, entries[1]) is None


# spec: none
# docs/phases/cache-plan.md, R7: batches over the same entries in any order end.
def test_t9_overlapping_batches_do_not_deadlock(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=120)
    paths = [f"d/{i}" for i in range(40)]

    def batch(seed):
        order = list(paths)
        random.Random(seed).shuffle(order)
        entries = [store.entry(WHO, p) for p in order + order[:3]]

        def fetch_many(wanted):
            return [writer(content(entries[i].path))(temp) for i, temp in wanted]

        got = store.fill_many(entries, fetch_many, lambda i, hit: read(hit))
        assert got == [content(e.path) for e in entries]

    run_threads(8, batch)


# spec: none
# docs/phases/cache-plan.md, T12: two paths under one name in one batch each
# get their own bytes.
def test_a_batch_with_colliding_names_keeps_them_apart(tmp_path):
    store = Store(tmp_path / "c")
    entries = [store.entry(WHO, p, name="data") for p in ("one/data", "two/data")]

    def fetch_many(wanted):
        return [writer(content(entries[i].path))(temp) for i, temp in wanted]

    got = store.fill_many(entries, fetch_many, lambda i, hit: read(hit))
    assert got == [content("one/data"), content("two/data")]


# spec: none
# docs/phases/cache-plan.md, R7: an error of one entry of a batch is that
# entry's; the others are published.
def test_a_batch_hands_an_entrys_error_to_the_caller(tmp_path):
    store = Store(tmp_path / "c")
    entries = [store.entry(WHO, p) for p in ("d/a", "d/b")]
    missing = FileNotFoundError("d/a")

    def fetch_many(wanted):
        return [
            missing if entries[i].path == "d/a" else writer(b"b")(temp)
            for i, temp in wanted
        ]

    got = store.fill_many(
        entries, fetch_many, lambda i, h: h if isinstance(h, Exception) else read(h)
    )
    assert got == [missing, b"b"]
    assert temps(store) == []


# spec: none
# docs/phases/cache-plan.md, R7: so is a file that came short, both when it is
# fetched with the others and when its lock had to be waited for.
@pytest.mark.parametrize("held", [False, True])
def test_a_short_file_in_a_batch_fails_alone(held, tmp_path):
    store = Store(tmp_path / "c", lock_timeout=5)
    entries = [store.entry(WHO, p) for p in ("d/a", "d/b")]
    lock = store.lock(entries[0].name)
    assert not held or lock.acquire(1)

    def fetch_many(wanted):
        lock.release()
        got = []
        for i, temp in wanted:
            fetched = writer(b"b")(temp)
            size = 2 if entries[i].path == "d/a" else 1
            got.append(Fetched(size=size, token=fetched.token))
        return got

    got = store.fill_many(
        entries, fetch_many, lambda i, h: h if isinstance(h, Exception) else read(h)
    )
    assert isinstance(got[0], OSError) and "1 bytes of a file of 2" in str(got[0])
    assert got[1] == b"b"
    assert store.lookup(entries[0]) is None
    assert temps(store) == []


@posix_only
# spec: none
# docs/phases/cache-plan.md, T9: fork during a fill.
def test_t9_fork_during_a_fill(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    lock = store.lock(entry.name)
    assert lock.acquire(1)
    pid = os.fork()
    if pid == 0:
        status = 1
        try:
            # The parent's lock object is not the child's to release.
            lock.release()
            began = time.monotonic()
            hit = store.fill(entry, writer(b"abc"))
            if hit.private and read(hit) == b"abc" and time.monotonic() - began < 20:
                status = 0
        finally:
            os._exit(status)
    try:
        assert os.waitpid(pid, 0)[1] == 0, "the child was blocked or published"
        assert not store.lock(entry.name).acquire(0), "the child released our lock"
    finally:
        lock.release()
    again = store.lock(entry.name)
    assert again.acquire(0)
    again.release()


def fork_then_die(root, name, pid_file):
    """Take a lock, leave a forked child behind that does nothing, and die."""
    lock = Store(root).lock(name)
    assert lock.acquire(10)
    pid = os.fork()
    if pid == 0:
        time.sleep(60)
        os._exit(0)
    Path(pid_file).write_text(str(pid))
    os._exit(0)


@posix_only
# spec: none
# docs/phases/cache-plan.md, 7.6: in-process state is reset in a forked child,
# so a lock dies with the process that took it.
def test_t9_a_forked_child_does_not_keep_the_lock(tmp_path):
    store = Store(tmp_path / "c")
    context = multiprocessing.get_context("spawn")
    args = (str(tmp_path / "c"), "name", str(tmp_path / "pid"))
    holder = context.Process(target=fork_then_die, args=args)
    holder.start()
    holder.join(60)
    child = int((tmp_path / "pid").read_text())
    try:
        os.kill(child, 0)  # the forked child is still there
        lock = store.lock("name")
        assert lock.acquire(5), "the forked child still holds the lock"
        lock.release()
    finally:
        os.kill(child, 9)


@pytest.mark.parametrize("timeout", [None, float("inf"), float("nan"), -1])
# spec: none
# docs/phases/cache-plan.md, R7: waiting is bounded; there is no "forever".
def test_t9_every_wait_has_a_limit(timeout, tmp_path):
    with pytest.raises((ValueError, TypeError)):
        Store(tmp_path / "c", lock_timeout=timeout)
    lock = Store(tmp_path / "c").lock("name")
    with pytest.raises((ValueError, TypeError)):
        lock.acquire(timeout)


# spec: none
# docs/phases/cache-plan.md, 7.6: lock descriptors are close-on-exec.
def test_lock_descriptors_are_not_inherited(tmp_path):
    lock = Store(tmp_path / "c").lock("name")
    assert lock.acquire(1)
    try:
        assert not os.get_inheritable(lock.fileno())
    finally:
        lock.release()


# ---------------------------------------------------------------------------
# T11: records and names that are not ours never lead outside the store.


@pytest.mark.parametrize(
    "name",
    [
        "",
        ".",
        "..",
        "/etc/passwd",
        "../x",
        "a/b",
        "a/",
        "a\\b",
        "..\\x",
        "a\0b",
        ".fsfast",
        ".FsFast",
        "cache",
        "Cache",
        "n" * 300,
        "é" * 130,
        None,
        b"name",
    ],
    ids=repr,
)
# spec: none
# docs/phases/cache-plan.md, 7.2; "cache" is fsspec's index file.
def test_t11_names_that_are_not_one_plain_component(name, tmp_path):
    for windows in (False, True):
        with pytest.raises(UnsafeName):
            check_name(name, windows=windows)


@pytest.mark.parametrize(
    "name", ["C:", "a:b", "CON", "con.txt", "Lpt1", "a.", "a ", "a*", "a?", 'a"b']
)
# spec: none
# docs/phases/cache-plan.md, 7.2, and the names Windows reserves. Elsewhere
# they are ordinary names that a user's mapper may produce.
def test_t11_names_windows_reads_differently(name):
    with pytest.raises(UnsafeName):
        check_name(name, windows=True)
    assert check_name(name, windows=False) == name


def snapshot(root: Path) -> dict:
    return {
        str(p.relative_to(root)): p.read_bytes() if p.is_file() else None
        for p in sorted(root.rglob("*"))
    }


@pytest.fixture
def outside(tmp_path):
    directory = tmp_path / "outside"
    directory.mkdir()
    (directory / "secret").write_bytes(b"not the cache's")
    before = snapshot(directory)
    yield directory
    assert snapshot(directory) == before, "something outside the store changed"


@pytest.mark.parametrize(
    "name", ["../outside/secret", "..", "sub/dir", "{outside}/secret"]
)
# spec: none
# docs/phases/cache-plan.md, T11: a mapper's names.
def test_t11_a_mapper_name_never_leaves_the_store(name, tmp_path, outside):
    store = Store(tmp_path / "c")
    name = name.format(outside=outside)
    with pytest.raises(UnsafeName):
        store.entry(WHO, "d/a", name=name)
    with pytest.raises(UnsafeName):
        store.data_path(name)
    with pytest.raises(UnsafeName):
        store.lock(name)
    with pytest.raises(UnsafeName):
        store.drop(names=[name])
    forged = store_mod.Entry(name=name, identity=WHO, path="d/a")
    for call in (store.lookup, lambda e: store.fill(e, writer(b"x"))):
        with pytest.raises(UnsafeName):
            call(forged)


def record_path(store, entry):
    return Path(store.root, ".fsfast", "entries", entry.name)


def good_record(tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abcdef")))
    return store, entry, json.loads(record_path(store, entry).read_bytes())


def assert_miss_then_refetched(store, entry):
    assert cached(store, entry) is None
    assert read(store.fill(entry, writer(b"fresh"))) == b"fresh"
    assert cached(store, entry) == b"fresh"


BAD_FIELDS = [
    ("format", 2),
    ("format", True),
    ("identity", None),
    ("path", 7),
    ("path", "d/other"),
    ("kind", "tree"),
    ("kind", "block"),
    ("size", -1),
    ("size", 1.5),
    ("size", True),
    ("token", 7),
    ("created", "now"),
    ("created", -1),
    ("block_size", 0),
    ("generation", "../../outside"),
    ("blocks", [[0, 1]]),
    ("data", None),
    ("data", {"ino": 1, "size": 6}),
    ("data", {"ino": "1", "size": 6, "mtime_ns": 0}),
]


@pytest.mark.parametrize("field, value", BAD_FIELDS, ids=repr)
# spec: none
# docs/phases/cache-plan.md, 7.2: records are parsed strictly.
def test_t11_a_field_of_the_wrong_type_or_range_is_a_miss(field, value, tmp_path):
    store, entry, record = good_record(tmp_path)
    record[field] = value
    record_path(store, entry).write_text(json.dumps(record))
    assert_miss_then_refetched(store, entry)


@pytest.mark.parametrize(
    "damage",
    [
        lambda raw: b"",
        lambda raw: raw[: len(raw) // 2],
        lambda raw: b"\0" * len(raw),
        lambda raw: raw + b"x",
        lambda raw: raw[:-1] + b',"extra":1}',
        lambda raw: raw[:-1] + b',"size":6}',
        lambda raw: re.sub(rb'"created":[0-9.]+', b'"created":NaN', raw),
        lambda raw: re.sub(rb'"created":[0-9.]+', b'"created":Infinity', raw),
        lambda raw: b"[" + raw + b"]",
        lambda raw: b"[" * 100_000,
        lambda raw: raw[:-1] + b" " * store_mod.MAX_RECORD + b"}",
        lambda raw: b'"' + b"\xff" * 10 + b'"',
        lambda raw: raw.replace(b'"size":6', b'"size":' + b"9" * 5000),
    ],
    ids=[
        "empty",
        "truncated",
        "zeros",
        "trailing",
        "extra-key",
        "duplicate-key",
        "nan",
        "infinity",
        "not-an-object",
        "deeply-nested",
        "oversized",
        "not-utf8",
        "huge-number",
    ],
)
# spec: none
# docs/phases/cache-plan.md, T11.
def test_t11_a_damaged_record_is_a_miss(damage, tmp_path):
    store, entry, _ = good_record(tmp_path)
    path = record_path(store, entry)
    damaged = damage(path.read_bytes())
    assert store_mod.parse_record(damaged) is None
    path.write_bytes(damaged)
    assert_miss_then_refetched(store, entry)


@pytest.mark.parametrize(
    "blocks", [[[1, 0]], [[0, 9]], [[0, 1], [0, 1]], [[-1, 0]], [[0]], [0, 1], None]
)
# spec: none
# docs/phases/cache-plan.md, T11: a block record's blocks fit its file.
def test_t11_block_records_are_checked(blocks, tmp_path):
    record = store_mod.Record(
        identity=WHO,
        path="d/a",
        kind="block",
        size=10,
        token="t",
        created=1.0,
        block_size=4,
        generation=1,
        blocks=((0, 2),),
        data=store_mod.DataStat(1, 10, 1),
    )
    raw = json.loads(store_mod.encode_record(record))
    assert store_mod.parse_record(json.dumps(raw).encode()) == record
    raw["blocks"] = blocks
    assert store_mod.parse_record(json.dumps(raw).encode()) is None


@settings(
    max_examples=300,
    deadline=None,
    derandomize=True,
    database=None,
    suppress_health_check=[HealthCheck.too_slow],
)
@given(
    st.one_of(
        st.binary(max_size=200),
        st.recursive(
            st.none() | st.booleans() | st.integers() | st.floats() | st.text(),
            lambda inner: st.lists(inner) | st.dictionaries(st.text(), inner),
        ).map(lambda value: json.dumps(value).encode()),
        st.fixed_dictionaries(
            {
                key: st.one_of(st.none(), st.integers(), st.text(), st.just(value))
                for key, value in (
                    ("format", 1),
                    ("identity", WHO),
                    ("path", "d/a"),
                    ("kind", "whole"),
                    ("size", 1),
                    ("token", "t"),
                    ("created", 1),
                    ("block_size", None),
                    ("generation", None),
                    ("blocks", None),
                    ("data", {"ino": 1, "size": 1, "mtime_ns": 1}),
                )
            }
        ).map(lambda value: json.dumps(value).encode()),
    )
)
# spec: none
# docs/phases/cache-plan.md, T11: random records.
def test_t11_random_bytes_parse_to_a_record_or_nothing(raw):
    record = store_mod.parse_record(raw)
    assert record is None or isinstance(record, store_mod.Record)


def link(target_path, at):
    at = Path(at)
    if at.is_dir() and not at.is_symlink():
        for child in sorted(at.rglob("*"), reverse=True):
            child.rmdir() if child.is_dir() else child.unlink()
        at.rmdir()
    elif at.exists() or at.is_symlink():
        at.unlink()
    at.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.symlink(target_path, at, target_is_directory=Path(target_path).is_dir())
    except OSError as e:
        pytest.skip(f"cannot make links here: {e}")


@pytest.mark.parametrize("where", ["data", "record", "lock", "epoch", "epoch-lock"])
# spec: none
# docs/phases/cache-plan.md, T11: a link at a file name of ours, to a file that
# would be believed if the link were followed.
def test_t11_a_link_at_a_file_name_is_not_followed(where, tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    ours = Path(store.root, ".fsfast")
    at = {
        "data": Path(store.data_path(entry.name)),
        "record": record_path(store, entry),
        "lock": ours / "locks" / entry.name,
        "epoch": ours / "epoch",
        "epoch-lock": ours / "epoch.lock",
    }[where]
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    moved = elsewhere / "moved"
    # The very file, so that inode, size, time and content all fit.
    if where == "epoch":
        moved.write_bytes(b"5")
    else:
        os.replace(at, moved)
    link(moved, at)
    before = snapshot(elsewhere)
    if where in ("data", "record"):
        assert cached(store, entry) is None, "served through a link"

    hit = store.fill(entry, writer(b"new"), accept=lambda record: False)
    # Where a lock or the counter is a link, nothing is shared.
    assert hit.private == (where in ("lock", "epoch", "epoch-lock"))
    assert read(hit) == b"new"
    assert snapshot(elsewhere) == before, "something outside the store changed"

    if where == "epoch-lock":
        with pytest.raises(OSError):
            store.drop(names=[entry.name])
    else:
        store.drop(names=[entry.name])
        assert cached(store, entry) is None
    assert snapshot(elsewhere) == before


@posix_only
# spec: none
# docs/phases/cache-plan.md, T11: a FIFO where a lock file is cannot be locked.
def test_t11_a_fifo_as_a_lock_file_is_not_used(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    os.mkfifo(Path(store.root, ".fsfast", "locks", entry.name))
    hit = store.fill(entry, writer(b"abc"))
    assert hit.private and read(hit) == b"abc"


@pytest.mark.parametrize("where", ["", "entries", "locks", "tmp"])
# spec: none
# docs/phases/cache-plan.md, T11: a link where one of our directories is.
def test_t11_a_linked_directory_is_refused(where, tmp_path, outside):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    (outside / "d").mkdir(exist_ok=True)
    link(outside / "d", Path(store.root, ".fsfast", where))
    before = snapshot(outside)

    def use():
        store.drop(names=[entry.name])
        hit = store.lookup(entry)
        assert hit is None, "served through a linked directory"
        read(store.fill(entry, writer(b"new")))

    # The link itself is refused; on Linux its mode would also fail the check
    # of who may write.
    with pytest.raises(UnsafeStore, match="not a directory"):
        use()
    with pytest.raises(UnsafeStore, match="not a directory"):
        Store(tmp_path / "c")
    assert snapshot(outside) == before
    (outside / "d").rmdir()


@pytest.mark.parametrize("kind", ["fifo", "directory"])
@pytest.mark.parametrize("where", ["data", "record"])
# spec: none
# docs/phases/cache-plan.md, T11: a FIFO or a directory at our names neither
# blocks nor serves.
def test_t11_something_that_is_not_a_file_is_a_miss(kind, where, tmp_path):
    if kind == "fifo" and not POSIX:
        pytest.skip("no FIFOs")
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    at = (
        Path(store.data_path(entry.name))
        if where == "data"
        else record_path(store, entry)
    )
    at.unlink()
    os.mkfifo(at) if kind == "fifo" else at.mkdir()
    assert cached(store, entry) is None
    hit = store.fill(entry, writer(b"new"))
    assert read(hit) == b"new"


# spec: none
# docs/phases/cache-plan.md, T11: a scan of the records removes only our files.
def test_t11_a_scan_touches_nothing_it_does_not_own(tmp_path, outside):
    store = Store(tmp_path / "c")
    Path(store.root, "users-file").write_bytes(b"not ours")
    entries = Path(store.root, ".fsfast", "entries")
    (entries / "users-file.bak").write_text("garbage")
    link(outside / "secret", entries / "linked")
    store.drop(trees=[""])
    assert Path(store.root, "users-file").read_bytes() == b"not ours"
    assert os.listdir(entries) == []
    # A name without a record is not ours, whatever a caller asks to drop.
    store.drop(names=["users-file"])
    assert Path(store.root, "users-file").read_bytes() == b"not ours"


# ---------------------------------------------------------------------------
# T15 and R8: a drop during a fill.


@pytest.mark.parametrize(
    "drop",
    [
        lambda s, e: s.drop(names=[e.name]),
        lambda s, e: s.drop(trees=["d"]),
        lambda s, e: s.drop(prefixes=["d/a"]),
        lambda s, e: s.drop(names=["some-other-name"]),
        lambda s, e: Store(s.root).drop(names=[e.name]),
    ],
    ids=["name", "tree", "prefix", "another-entry", "another-store"],
)
# spec: none
# docs/phases/cache-plan.md, T15 and R8.
def test_t15_a_drop_during_a_fill_stops_the_publish(drop, tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")

    def fetch(temp):
        result = writer(b"abc")(temp)
        drop(store, entry)
        return result

    hit = store.fill(entry, fetch)
    assert hit.private and read(hit) == b"abc"
    assert cached(store, entry) is None
    assert not os.path.exists(store.data_path(entry.name))
    assert temps(store) == []
    assert not store.fill(entry, writer(b"abc")).private


# spec: none
# docs/phases/cache-plan.md, T15: the same for every entry of a batch.
def test_t15_a_drop_during_a_batch_stops_its_publishes(tmp_path):
    store = Store(tmp_path / "c")
    entries = [store.entry(WHO, p) for p in ("d/a", "d/b")]

    def fetch_many(wanted):
        got = [writer(b"abc")(temp) for _, temp in wanted]
        store.drop(names=[entries[0].name])
        return got

    got = store.fill_many(entries, fetch_many, lambda i, h: (h.private, read(h)))
    assert got == [(True, b"abc")] * 2
    assert [cached(store, e) for e in entries] == [None, None]


# spec: none
# docs/phases/cache-plan.md, 7.5: by name, by directory, by literal prefix.
def test_drop_removes_what_it_names(tmp_path):
    paths = ["d/a", "d/ab", "d/sub/c", "dd/e", "f"]

    def left(**drop):
        store = Store(tmp_path / str(len(os.listdir(tmp_path))))
        entries = [store.entry(WHO, p) for p in paths]
        for e in entries:
            read(store.fill(e, writer(b"x")))
        if "names" in drop:
            drop["names"] = [store.entry(WHO, p).name for p in drop["names"]]
        store.drop(**drop)
        kept = [e.path for e in entries if cached(store, e)]
        for e in entries:
            assert os.path.exists(store.data_path(e.name)) == (e.path in kept)
        return kept

    assert left(names=["d/a"]) == ["d/ab", "d/sub/c", "dd/e", "f"]
    assert left(trees=["d"]) == ["dd/e", "f"]
    assert left(trees=["d/a"]) == ["d/ab", "d/sub/c", "dd/e", "f"]
    assert left(prefixes=["d/a"]) == ["d/sub/c", "dd/e", "f"]
    assert left(trees=[""]) == []


# spec: none
# docs/phases/cache-plan.md, R8 and R7: drop waits for the lock, not forever.
def test_t15_a_drop_that_cannot_lock_raises(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=1)
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    held = store._epoch_lock()
    assert held.acquire(1, shared=True)
    try:
        with pytest.raises(LockTimeout):
            store.drop(names=[entry.name])
    finally:
        held.release()
    # And a fill that cannot lock for publishing publishes nothing.
    assert held.acquire(1)
    try:
        other = store.entry(WHO, "d/b")
        hit = store.fill(other, writer(b"b"))
        assert hit.private and read(hit) == b"b"
        assert cached(store, other) is None
    finally:
        held.release()


# spec: none
# docs/phases/cache-plan.md, R8: a waiting drop lets no new publisher in.
def test_t15_publishers_queue_behind_a_waiting_drop(tmp_path):
    store = Store(tmp_path / "c", lock_timeout=30)
    publishing = store._epoch_lock()
    assert publishing.acquire(1, shared=True)
    drop = threading.Thread(target=lambda: store.drop(names=["x"]))
    drop.start()
    try:
        turn = store._epoch_lock("turn.lock")
        deadline = time.monotonic() + 20
        while turn.acquire(0):
            turn.release()
            assert time.monotonic() < deadline, "the drop never queued"
            time.sleep(0.01)
        newcomer = Store(tmp_path / "c", lock_timeout=0.5)
        with pytest.raises(LockTimeout), newcomer._epoch_locked(shared=True):
            pass
    finally:
        publishing.release()
        drop.join(30)
    assert not drop.is_alive()


def publish_forever(root, stop):
    store = Store(root)
    i = 0
    while not stop.is_set():
        read(store.fill(store.entry(WHO, f"p/{i % 50}"), writer(b"x"), lambda r: False))
        i += 1


# spec: none
# docs/phases/cache-plan.md, R8: publishers do not starve a drop.
def test_t15_a_drop_gets_its_turn_among_publishers(tmp_path):
    context = multiprocessing.get_context("spawn")
    stop = context.Event()
    workers = [
        context.Process(target=publish_forever, args=(str(tmp_path / "c"), stop))
        for _ in range(4)
    ]
    for worker in workers:
        worker.start()
    try:
        store = Store(tmp_path / "c", lock_timeout=20)
        time.sleep(1)
        for _ in range(50):
            store.drop(trees=["p"])
    finally:
        stop.set()
        for worker in workers:
            worker.join(30)
    assert [w.exitcode for w in workers] == [0] * 4


# ---------------------------------------------------------------------------
# A process that dies inside the store (T2's kill points that lie in it).


def die_at(root, stage, action):
    """Run ``action`` on an entry holding version 1, and die at ``stage``."""

    def crash(here):
        if here == stage:
            os._exit(17)

    store_mod._crash_point = crash
    store = Store(root)
    entry = store.entry(WHO, "d/a")
    if action == "replace":
        store.fill(entry, writer(content("d/a", 2)), accept=lambda record: False)
    else:
        store.drop(names=[entry.name])


@pytest.mark.parametrize(
    "action, stage",
    [
        ("replace", "temp-written"),
        ("replace", "flushed"),
        ("replace", "record-removed"),
        ("replace", "data-renamed"),
        ("replace", "record-written"),
        ("drop", "epoch-raised"),
        ("drop", "record-dropped"),
        ("drop", "data-dropped"),
    ],
)
# spec: none
# docs/phases/cache-plan.md, R2, R8 and T2: the old state or a miss.
def test_a_killed_process_leaves_the_old_state_or_a_miss(action, stage, tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(content("d/a", 1))))
    context = multiprocessing.get_context("spawn")
    args = (str(tmp_path / "c"), stage, action)
    process = context.Process(target=die_at, args=args)
    process.start()
    process.join(60)
    assert process.exitcode == 17, f"the {stage} point was not reached"

    got = cached(store, entry)
    allowed = [None, content("d/a", 1)]
    if stage == "record-written":
        allowed = [content("d/a", 2)]
    assert got in allowed, got
    if stage == "data-renamed":
        # No old record is left beside the new data: the inode that R3 compares
        # could be given out again.
        assert not record_path(store, entry).exists()
    # The dead process's locks are gone and the entry works again.
    hit = store.fill(entry, writer(content("d/a", 3)), accept=lambda record: False)
    assert not hit.private
    assert read(hit) == content("d/a", 3)


# ---------------------------------------------------------------------------
# T23: the disk fills up.


def full(*args, **kwargs):
    raise OSError(errno.ENOSPC, "No space left on device")


def assert_works_again(store, entry):
    hit = store.fill(entry, writer(b"whole"), accept=lambda record: False)
    assert not hit.private and read(hit) == b"whole"
    assert cached(store, entry) == b"whole"
    assert temps(store) == []


# spec: none
# docs/phases/cache-plan.md, T23: during the fill.
def test_t23_disk_full_while_fetching(tmp_path):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")

    def fetch(temp):
        with open(temp, "wb") as f:
            f.write(b"wh")
        full()

    with pytest.raises(OSError) as raised:
        store.fill(entry, fetch)
    assert raised.value.errno == errno.ENOSPC
    assert cached(store, entry) is None
    assert temps(store) == []
    assert_works_again(store, entry)


# spec: none
# docs/phases/cache-plan.md, T23: the flush fails; the bytes may be lost, so
# the fill fails.
def test_t23_disk_full_at_the_flush(tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    with monkeypatch.context() as patch:
        patch.setattr(os, "fsync", full)
        with pytest.raises(OSError) as raised:
            store.fill(entry, writer(b"whole"))
    assert raised.value.errno == errno.ENOSPC
    assert cached(store, entry) is None
    assert temps(store) == []
    assert_works_again(store, entry)


@pytest.mark.parametrize("broken", ["record", "rename"])
# spec: none
# docs/phases/cache-plan.md, T23: writing the record, or renaming, fails after
# the whole file has been fetched: it is served and not published.
def test_t23_disk_full_at_publish(broken, tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    with monkeypatch.context() as patch:
        if broken == "record":
            patch.setattr(store_mod, "encode_record", full)
        else:
            patch.setattr(os, "replace", full)
        hit = store.fill(entry, writer(b"whole"))
        assert hit.private and read(hit) == b"whole"
    assert cached(store, entry) is None
    assert temps(store) == []
    assert_works_again(store, entry)


# spec: none
# docs/phases/cache-plan.md, T23: a record half written is not a record.
def test_t23_a_record_cut_short_is_a_miss(tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    real = os.write
    with monkeypatch.context() as patch:

        def half(fd, data):
            if bytes(data[:2]) == b'{"':
                real(fd, data[: len(data) // 2])
                full()
            return real(fd, data)

        patch.setattr(os, "write", half)
        hit = store.fill(entry, writer(b"whole"))
        assert hit.private and read(hit) == b"whole"
    assert cached(store, entry) is None
    assert temps(store) == []
    assert_works_again(store, entry)


# spec: none
# docs/phases/cache-plan.md, T23 and R8: a full disk does not keep an entry
# that was to be dropped.
def test_t23_disk_full_during_a_drop(tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    entry = store.entry(WHO, "d/a")
    read(store.fill(entry, writer(b"abc")))
    with monkeypatch.context() as patch:
        patch.setattr(os, "replace", full)
        with pytest.raises(OSError):
            store.drop(names=[entry.name])
    assert cached(store, entry) is None


# spec: none
# docs/phases/cache-plan.md, T23: a hit needs no space, and a miss that cannot
# even lock is still answered.
def test_t23_a_full_disk_does_not_stop_reads(tmp_path, monkeypatch):
    store = Store(tmp_path / "c")
    held = store.entry(WHO, "d/a")
    read(store.fill(held, writer(b"abc")))
    real = os.open

    def no_new_files(path, flags, *args, **kwargs):
        if flags & os.O_CREAT and os.sep + "locks" + os.sep in os.fspath(path):
            full()
        return real(path, flags, *args, **kwargs)

    monkeypatch.setattr(os, "open", no_new_files)
    assert cached(store, held) == b"abc"
    other = store.entry(WHO, "d/b")
    hit = store.fill(other, writer(b"b"))
    assert hit.private and read(hit) == b"b"


# ---------------------------------------------------------------------------
# Permissions (7.6 and D5).


def mode(path) -> int:
    return stat.S_IMODE(os.stat(path).st_mode)


@posix_only
@pytest.mark.parametrize(
    "given_mode, existing, directory, file",
    [
        (None, None, 0o700, 0o600),
        (0o750, None, 0o750, 0o640),
        (None, 0o755, 0o755, 0o644),
    ],
)
# spec: none
# docs/phases/cache-plan.md, D5 and section 5 (cache_storage_mode).
def test_directory_and_file_modes(given_mode, existing, directory, file, tmp_path):
    root = tmp_path / "c"
    if existing:
        root.mkdir()
        root.chmod(existing)
    old = os.umask(0o077)
    try:
        store = Store(root, mode=given_mode)
        entry = store.entry(WHO, "d/a")
        read(store.fill(entry, writer(b"abc")))
        store.drop(names=["other"])
    finally:
        os.umask(old)
    ours = root / ".fsfast"
    for path in (root, ours, ours / "entries", ours / "locks", ours / "tmp"):
        assert mode(path) == directory, path
    for path in (
        Path(store.data_path(entry.name)),
        record_path(store, entry),
        ours / "locks" / entry.name,
        ours / "epoch",
        ours / "epoch.lock",
    ):
        assert mode(path) == file, path


@posix_only
@pytest.mark.parametrize("sticky", [False, True])
# spec: none
# docs/phases/cache-plan.md, 7.6.
def test_a_world_writable_directory_needs_the_sticky_bit(sticky, tmp_path):
    root = tmp_path / "c"
    root.mkdir()
    root.chmod(0o1777 if sticky else 0o777)
    if sticky:
        store = Store(root)
        entry = store.entry(WHO, "d/a")
        read(store.fill(entry, writer(b"abc")))
        ours = root / ".fsfast"
        # Only the user's directory is writable by everyone, nothing of ours.
        for path in (ours, ours / "entries", Path(store.data_path(entry.name))):
            assert not mode(path) & 0o002, path
    else:
        with pytest.raises(UnsafeStore):
            Store(root)


needs_root = pytest.mark.skipif(
    not POSIX or os.geteuid() != 0, reason="giving a directory away needs root"
)


@needs_root
@pytest.mark.parametrize(
    "directory_mode, given_mode, ours, allowed",
    [
        (0o700, None, False, False),
        (0o755, 0o770, False, False),
        (0o770, None, True, False),
        (0o770, 0o750, True, False),
        (0o770, 0o770, True, True),
        (0o770, 0o770, False, False),
    ],
    ids=["private", "not-group-writable", "no-mode", "mode-without-group", "shared",
         "not-our-group"],
)  # fmt: skip
# spec: none
# docs/phases/cache-plan.md, 7.6: owned by the user, or group-shared with a
# cache_storage_mode that says so.
def test_another_users_directory(directory_mode, given_mode, ours, allowed, tmp_path):
    root = tmp_path / "c"
    root.mkdir()
    root.chmod(directory_mode)
    os.chown(root, 12345, os.getegid() if ours else 54321)
    if allowed:
        store = Store(root, mode=given_mode)
        assert read(store.fill(store.entry(WHO, "d/a"), writer(b"x"))) == b"x"
    else:
        with pytest.raises(UnsafeStore):
            Store(root, mode=given_mode)


@needs_root
# spec: none
# docs/phases/cache-plan.md, 7.6.
def test_our_subdirectory_owned_by_another_user_is_refused(tmp_path):
    Store(tmp_path / "c")
    os.chown(tmp_path / "c" / ".fsfast" / "entries", 12345, 54321)
    with pytest.raises(UnsafeStore):
        Store(tmp_path / "c")


# ---------------------------------------------------------------------------
# Target identity (7.3).


@pytest.fixture(autouse=True)
def _clean_environment(monkeypatch):
    for name in list(os.environ):
        if name.startswith(("AWS_", "AZURE_", "GOOGLE_")):
            monkeypatch.delenv(name)
    yield
    ACCOUNTS.clear()


def digest(cls=TargetFS, namespace="", **options):
    result = identity(target(cls, **options), namespace)
    assert not result.private
    return result.digest


@pytest.mark.parametrize(
    "one, two",
    [
        ({"endpoint_url": "http://one"}, {"endpoint_url": "http://two"}),
        (
            {"client_kwargs": {"endpoint_url": "http://one"}},
            {"client_kwargs": {"endpoint_url": "http://two"}},
        ),
        ({"key": "a", "secret": "s"}, {"key": "b", "secret": "s"}),
        ({"account_name": "a"}, {"account_name": "b"}),
        ({"username": "a", "password": "p"}, {"username": "b", "password": "p"}),
        ({"endpoint_url": "http://a@host"}, {"endpoint_url": "http://b@host"}),
        ({"version": 1}, {"version": "1"}),
    ],
    ids=repr,
)
# spec: none
# docs/phases/cache-plan.md, 7.3: principals and endpoints are included.
def test_identity_separates(one, two):
    assert digest(**one) != digest(**two)
    assert digest(**one) == digest(**one)


@pytest.mark.parametrize(
    "one, two",
    [
        ({"key": "a", "secret": "one"}, {"key": "a", "secret": "two"}),
        ({"username": "u", "password": "one"}, {"username": "u", "password": "two"}),
        ({"username": "u", "acct": "one"}, {"username": "u", "acct": "two"}),
        (
            {"key": "a", "secret": "s", "token": "one"},
            {"key": "a", "secret": "s", "token": "two"},
        ),
        (
            {"username": "a", "client_kwargs": {"aws_session_token": "one"}},
            {"username": "a", "client_kwargs": {"aws_session_token": "two"}},
        ),
        (
            {"endpoint_url": "http://u:one@host"},
            {"endpoint_url": "http://u:two@host"},
        ),
        (
            {"username": "a", "headers": {"X": "1"}},
            {"username": "a", "headers": {"X": "2"}},
        ),
        ({"username": "a", "auth": ("a", "1")}, {"username": "a", "auth": ("a", "2")}),
    ],
    ids=repr,
)
# spec: none
# docs/phases/cache-plan.md, 7.3: secrets are not written, not even hashed, so
# they cannot change the identity.
def test_identity_does_not_depend_on_secrets(one, two):
    assert digest(**one) == digest(**two)


class Positional(TargetFS):
    """As fsspec's FTP: the user and the password may be positional."""

    protocol = "positional"

    def __init__(self, host, username=None, password=None, **kwargs):
        super().__init__(**kwargs)
        self.host = host


# spec: none
# docs/phases/cache-plan.md, 7.3.
def test_identity_names_positional_arguments():
    make = lambda *args: identity(Positional(*args, skip_instance_cache=True))
    assert make("h", "u", "one") == make("h", "u", "two")
    assert make("h", "u", "one") != make("h", "v", "one")
    assert make("h", "u", "one") != make("g", "u", "one")


@pytest.mark.parametrize(
    "options",
    [
        {"token": "t"},
        {"sas_token": "t"},
        {"headers": {"Authorization": "x"}},
        {"client_kwargs": {"headers": {"Cookie": "x"}}},
        {"cookies": {"a": "b"}},
        {"password": "p"},
        {"key": "only-a-key"},
        {"auth": ("user", "password")},
        {"credential": object()},
        {"session": object()},
        {"key_object": object()},
        {"connection_string": "AccountName=a;AccountKey=k", "account_name": "a"},
        {"endpoint_url": "https://host/c?sv=1&sig=abc"},
        {"endpoint_url": "https://host/c?X-Amz-Signature=abc"},
        {"ratio": float("nan")},
        {"pwd": "s"},
        {"client_kwargs": {"bearer": "s"}},
        {"jwt_assertion": "s"},
    ],
    ids=repr,
)
# spec: none
# docs/phases/cache-plan.md, 7.3: "fail closed".
def test_identity_is_private_when_it_cannot_be_known(options):
    with pytest.warns(UserWarning, match="cache_namespace"):
        one = identity(target(**options))
    with pytest.warns(UserWarning, match="cache_namespace"):
        two = identity(target(**options))
    assert one.private and two.private
    assert one.digest != two.digest
    # With a namespace the user says whose cache it is.
    named = identity(target(**options), "mine")
    assert not named.private
    assert named == identity(target(**options), "mine")
    assert named.digest != identity(target(**options), "theirs").digest


# spec: none
# docs/phases/cache-plan.md, 7.3: the access key id is the principal.
def test_an_access_key_id_needs_no_secret_under_s3():
    assert digest(S3LikeFS, key="a") != digest(S3LikeFS, key="b")


@pytest.mark.parametrize(
    "variable",
    [
        "AWS_PROFILE",
        "AWS_ENDPOINT_URL",
        "AWS_ENDPOINT_URL_S3",
        "AWS_ACCESS_KEY_ID",
    ],
)
# spec: none
# docs/phases/cache-plan.md, 7.3: the environment selects accounts and
# endpoints of known protocols.
def test_identity_covers_the_environment(variable, monkeypatch):
    plain = digest(S3LikeFS)
    other = digest()
    monkeypatch.setenv(variable, "one")
    one = digest(S3LikeFS)
    monkeypatch.setenv(variable, "two")
    assert len({plain, one, digest(S3LikeFS)}) == 3
    assert digest() == other, "a protocol that does not read it is unaffected"


class AzureLikeFS(TargetFS):
    protocol = "abfs"


class GoogleLikeFS(TargetFS):
    protocol = ("gs", "gcs")


@pytest.mark.parametrize(
    "cls, variable",
    [
        (AzureLikeFS, "AZURE_STORAGE_ACCOUNT_NAME"),
        (GoogleLikeFS, "GOOGLE_APPLICATION_CREDENTIALS"),
    ],
)
# spec: none
# docs/phases/cache-plan.md, 7.3.
def test_identity_covers_other_clouds_environment(cls, variable, monkeypatch):
    monkeypatch.setenv(variable, "one")
    one = digest(cls)
    monkeypatch.setenv(variable, "two")
    assert digest(cls) != one


@pytest.mark.parametrize(
    "variable",
    ["AZURE_STORAGE_CONNECTION_STRING", "AZURE_STORAGE_SAS_TOKEN"],
)
# spec: none
# docs/phases/cache-plan.md, 7.3: "fail closed", for credentials that the
# environment hands to the target.
def test_identity_is_private_with_only_an_opaque_environment(variable, monkeypatch):
    monkeypatch.setenv(variable, "x")
    with pytest.warns(UserWarning, match="cache_namespace"):
        assert identity(target(AzureLikeFS)).private
    assert not identity(target(AzureLikeFS, account_name="a")).private or (
        variable == "AZURE_STORAGE_CONNECTION_STRING"
    )


# spec: none
# docs/phases/cache-plan.md, 7.3: nested filesystems, and protocols.
def test_identity_of_nested_filesystems():
    def root(path, **options):
        fs = DirFileSystem(path, fs=target(**options), skip_instance_cache=True)
        return identity(fs)

    assert root("one") == root("one")
    assert root("one") != root("two")
    assert root("one") != root("one", endpoint_url="http://other")
    with pytest.warns(UserWarning, match="cache_namespace"):
        assert root("one", token="t").private
    assert identity(target()) != identity(target(AsyncTargetFS))


# spec: none
# docs/phases/cache-plan.md, 7.3: these options change no file's content.
def test_identity_ignores_how_the_target_is_driven():
    assert digest(use_listings_cache=False, listings_expiry_time=1) == digest()
    assert digest(AsyncTargetFS, batch_size=3) == digest(AsyncTargetFS)


# spec: none
# docs/phases/cache-plan.md, 7.3: fsfast's isolated memory filesystems
# have equal options and unequal files.
def test_identity_of_a_memory_store_of_one_instance_is_private():
    import fsfast

    assert not identity(fsfast.MemoryFileSystem(skip_instance_cache=True)).private
    alone = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    with pytest.warns(UserWarning, match="cache_namespace"):
        result = identity(alone)
    assert result.private


@pytest.mark.skipif(sys.version_info < (3, 10), reason="unreachable")
# spec: none
# docs/phases/cache-plan.md, section 10: the classes come in step 2.
def test_nothing_is_registered():
    import fsspec

    assert not hasattr(store_mod, "SimpleCacheFileSystem")
    cls = fsspec.get_filesystem_class("simplecache")
    assert cls.__module__.startswith("fsspec.")


# spec: none
# docs/phases/cache-plan.md, 7.5 and R8: a writer publishes only if nobody
# dropped between its own two drops.
def test_drop_returns_the_counter_as_found_and_left(tmp_path):
    store = Store(tmp_path / "c")
    _, first = store.drop(names=["a"])
    assert store.epoch() == first
    found, second = store.drop(names=["a"])
    assert (found, store.epoch()) == (first, second)
    _, other = store.drop(names=["b"])
    assert store.drop(names=["a"])[0] == other != second
    assert os.path.isdir(store.failed_dir())
