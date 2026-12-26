"""``max_size`` with eviction, ``clear_cache`` and ``clear_expired_cache``: T7
(evicted and cleared) and T18 of the cache plan, and section 7.6
(docs/phases/cache-plan.md).
"""

from __future__ import annotations

import asyncio
import multiprocessing
import os
import random
import sys
import threading
import time
from pathlib import Path

import ledger
import pytest
from cache_harness import (
    AsyncTargetFS,
    Clock,
    TargetFS,
    reset_accounts,
    target,
)
from fsfast import _cache_store as store_mod
from fsfast._cached import (
    CachingFileSystem,
    SimpleCacheFileSystem,
    WholeFileCacheFileSystem,
)
from fsspec.implementations import cached as fsspec_cached

CLASSES = (SimpleCacheFileSystem, WholeFileCacheFileSystem, CachingFileSystem)
every = pytest.mark.parametrize(
    "cls", CLASSES, ids=["simplecache", "filecache", "blockcache"]
)
posix_only = pytest.mark.skipif(os.name != "posix", reason="needs links or signals")

SIZE = 1000


def body(path: str, size: int = SIZE) -> bytes:
    return (path.encode() * size)[:size]


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


def filled(names, size=SIZE, cls=TargetFS, **kwargs):
    fs = target(cls, **kwargs)
    fs.store.files.update({n: body(n, size) for n in names})
    return fs


def make(cls, fs, storage, **kwargs):
    return cls(fs=fs, cache_storage=str(storage), skip_instance_cache=True, **kwargs)


def record_path(cache, path) -> str:
    return os.path.join(
        cache._store.root, ".fsfast", "entries", cache._entry(path).name
    )


def age(cache, path, seconds) -> None:
    """Make the entry's last use ``seconds`` ago."""
    then = time.time() - seconds
    os.utime(record_path(cache, path), (then, then))


def has(cache, path) -> bool:
    return os.path.exists(record_path(cache, path))


def listed(root, sub) -> list[str]:
    try:
        return sorted(os.listdir(os.path.join(root, ".fsfast", sub)))
    except FileNotFoundError:
        return []


def used_bytes(root) -> int:
    """What the cache's data takes: published files and block files."""
    total = 0
    for entry in os.scandir(root):
        if entry.is_file(follow_symlinks=False):
            total += entry.stat().st_size
    for name in listed(root, "blocks"):
        st = os.stat(os.path.join(root, ".fsfast", "blocks", name))
        # Windows has no st_blocks, and no sparse block file.
        total += st.st_blocks * 512 if hasattr(st, "st_blocks") else st.st_size
    return total


def names(count: int, prefix: str = "d/") -> list[str]:
    return [f"{prefix}{i:03}" for i in range(count)]


def read_old(cache, paths, start=3600) -> None:
    """Read each path, and make each used before the next."""
    for i, path in enumerate(paths):
        assert cache.cat_file(path) == body(path)
        age(cache, path, start - i)


# ---------------------------------------------------------------------------
# T18: the bound.


@every
# spec: none
# docs/phases/cache-plan.md, T18 and 7.6: over max_size the least recently used
# go, down to 90 percent.
def test_t18_the_least_recently_used_go(cls, tmp_path):
    paths = names(30)
    fs = filled(paths)
    cache = make(cls, fs, tmp_path / "c", max_size=10 * SIZE)
    read_old(cache, paths)
    kept = [p for p in paths if has(cache, p)]
    assert 9 <= len(kept) <= 10 and kept == paths[-len(kept) :]
    assert len(listed(tmp_path / "c", "entries")) == len(kept)
    if cls is not CachingFileSystem:
        assert used_bytes(tmp_path / "c") <= 10 * SIZE
    # What was evicted is fetched again.
    assert cache.cat_file(paths[0]) == body(paths[0])


# spec: none
# docs/phases/cache-plan.md, 7.6: eviction goes down to 90 percent, so it does
# not run at every publish.
def test_t18_eviction_goes_below_the_bound(tmp_path):
    paths = names(21)
    cache = make(
        SimpleCacheFileSystem, filled(paths), tmp_path / "c", max_size=20 * SIZE
    )
    read_old(cache, paths[:20])
    assert all(has(cache, p) for p in paths[:20])
    cache.cat_file(paths[20])
    assert sum(has(cache, p) for p in paths) == 18


@every
# spec: none
# docs/phases/cache-plan.md, 7.6: entries used in the last minute stay, so the
# bound is max_size plus what is recent.
def test_t18_recent_entries_stay(cls, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    paths = names(12)
    cache = make(cls, filled(paths), tmp_path / "c", max_size=4 * SIZE)
    for path in paths[:-1]:
        cache.cat_file(path)
    assert all(has(cache, p) for p in paths[:-1])
    clock.advance(store_mod._KEEP + 1)
    cache.cat_file(paths[-1])
    kept = [p for p in paths if has(cache, p)]
    assert paths[-1] in kept and len(kept) <= 4


@pytest.mark.parametrize("batch", [False, True])
@every
# spec: none
# docs/phases/cache-plan.md, 7.6: "used" is the record's modification time; a
# hit of a cache with max_size counts as a use.
def test_a_hit_counts_as_use(cls, batch, tmp_path):
    paths = names(5)
    cache = make(cls, filled(paths), tmp_path / "c", max_size=4 * SIZE)
    read_old(cache, paths[:4])
    if batch:
        assert cache.cat(paths[0]) == body(paths[0])
    else:
        assert cache.cat_file(paths[0]) == body(paths[0])
    cache.cat_file(paths[4])
    assert has(cache, paths[0]) and not has(cache, paths[1])


# spec: none
# docs/phases/cache-plan.md, 7.6: set at most once a minute; and without
# max_size a hit writes nothing and scans nothing.
def test_what_a_hit_writes(tmp_path, monkeypatch):
    fs = filled(["d/a"])
    unbounded = make(WholeFileCacheFileSystem, fs, tmp_path / "u")
    bounded = make(WholeFileCacheFileSystem, fs, tmp_path / "b", max_size=10**6)
    for cache in (unbounded, bounded):
        cache.cat_file("d/a")
        age(cache, "d/a", 3600)
    calls = []
    real = os.utime
    for name in ("utime", "replace", "listdir", "scandir"):
        monkeypatch.setattr(os, name, lambda *a, _n=name, **k: calls.append(_n))
    assert unbounded.cat_file("d/a") == body("d/a")
    assert calls == []
    monkeypatch.setattr(os, "utime", lambda *a, **k: (calls.append("utime"), real(*a)))
    assert bounded.cat_file("d/a") == body("d/a")
    assert bounded.cat_file("d/a") == body("d/a")
    assert calls == ["utime"]
    assert not (tmp_path / "u" / ".fsfast" / "usage").exists()


# spec: none
# docs/phases/cache-plan.md, 8: with max_size a miss writes one more file, and
# scans nothing while it is within the bound.
def test_files_written_by_a_miss_with_max_size(tmp_path, monkeypatch):
    paths = names(100)
    cache = make(
        WholeFileCacheFileSystem, filled(paths), tmp_path / "c", max_size=10**9
    )
    cache.cat(paths[:-1])
    before = written(tmp_path / "c")
    scans = []
    real = os.listdir
    monkeypatch.setattr(os, "listdir", lambda p=".": (scans.append(p), real(p))[1])
    cache.cat_file(paths[-1])
    assert scans == []
    monkeypatch.undo()
    changed = [p for p, v in written(tmp_path / "c").items() if before.get(p) != v]
    ledger.gate("cache.whole.miss.files_written_with_max_size", len(changed))


def written(root) -> dict:
    """Every file of the cache but the lock files, which stay empty."""
    return {
        p: (p.stat().st_ino, p.stat().st_mtime_ns, p.read_bytes())
        for p in Path(root).rglob("*")
        if p.is_file() and p.parent.name != "locks" and p.suffix != ".lock"
    }


@pytest.mark.parametrize(
    "usage", [None, b"", b"garbage", b"1 2", b"-5 0 0", b"0 0 0", b"999999999 0 0"]
)
# spec: none
# docs/phases/cache-plan.md, 7.6: usage is recomputed; section 10, step 5:
# never trusted to be right.
def test_usage_is_recomputed(usage, tmp_path):
    paths = names(8)
    cache = make(SimpleCacheFileSystem, filled(paths), tmp_path / "c", max_size=10**9)
    read_old(cache, paths[:6])
    file = tmp_path / "c" / ".fsfast" / "usage"
    if usage is None:
        file.unlink()
    else:
        file.write_bytes(usage)
    cache._store.max_size = 3 * SIZE
    cache.cat_file(paths[6])
    assert sum(has(cache, p) for p in paths) <= 3
    assert int(file.read_text().split()[0]) == used_bytes(tmp_path / "c")


# spec: none
# docs/phases/cache-plan.md, 7.6: what another process published without
# max_size, or died before counting, is found again.
def test_usage_that_is_too_low_is_found_out(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    paths = names(12)
    fs = filled(paths)
    bounded = make(SimpleCacheFileSystem, fs, tmp_path / "c", max_size=3 * SIZE)
    read_old(bounded, paths[:1])
    unbounded = make(SimpleCacheFileSystem, fs, tmp_path / "c")
    read_old(unbounded, paths[1:10])
    clock.advance(store_mod._RESCAN + 1)
    bounded.cat_file(paths[10])
    assert sum(has(bounded, p) for p in paths) <= 3


# spec: none
# docs/phases/cache-plan.md, 7.6: entries that may not go are not scanned for
# again at every publish.
def test_a_bound_that_cannot_be_met_is_not_scanned_for_again(tmp_path, monkeypatch):
    paths = names(20)
    cache = make(SimpleCacheFileSystem, filled(paths), tmp_path / "c", max_size=SIZE)
    cache.cat(paths[:5])
    scans = []
    real = os.listdir
    monkeypatch.setattr(os, "listdir", lambda p=".": (scans.append(p), real(p))[1])
    for path in paths[5:]:
        cache.cat_file(path)
    assert scans == []


@every
# spec: none
# docs/phases/cache-plan.md, section 10, step 5: an entry that is being filled
# stays.
def test_t18_an_entry_whose_lock_is_held_stays(cls, tmp_path):
    paths = names(4)
    cache = make(cls, filled(paths), tmp_path / "c", max_size=2 * SIZE)
    read_old(cache, paths[:2])
    lock = cache._store.lock(cache._entry(paths[0]).name)
    assert lock.acquire(0)
    try:
        cache.cat_file(paths[2])
    finally:
        lock.release()
    assert has(cache, paths[0]) and not has(cache, paths[1])


# spec: none
# docs/phases/cache-plan.md, T18: block fills count, also those that only add
# blocks to an entry.
def test_t18_block_fills_are_counted(tmp_path):
    size = 2**20
    paths = ["d/a", "d/b"]
    fs = filled(paths, size)
    cache = make(CachingFileSystem, fs, tmp_path / "c", max_size=size)
    with cache.open("d/a", "rb", block_size=2**16) as f:
        f.read(2**16)
    age(cache, "d/a", 3600)
    with cache.open("d/b", "rb", block_size=2**16) as f:
        f.read(2**16)
        # Windows has no sparse block file: each takes its full size at once.
        assert has(cache, "d/a") is (sys.platform != "win32")
        f.read(size)
    assert not has(cache, "d/a") and has(cache, "d/b")
    assert listed(tmp_path / "c", "blocks") != []
    assert len(listed(tmp_path / "c", "blocks")) == 1


def worker(root: str, seed: int, out: str) -> None:
    """Reads at random through one of the caches."""
    store_mod._KEEP = 0.05
    paths = names(60)
    fs = filled(paths, 4096)
    cls = CLASSES[seed % 3]
    cache = make(cls, fs, root, max_size=20 * 4096)
    rng = random.Random(seed)
    for _ in range(150):
        path = rng.choice(paths)
        if cls is CachingFileSystem:
            at = rng.randrange(4000)
            with cache.open(path, "rb", block_size=1024) as f:
                f.seek(at)
                got = f.read(96)
            assert got == body(path, 4096)[at : at + 96]
        else:
            assert cache.cat_file(path) == body(path, 4096)
    Path(out).touch()


# spec: none
# docs/phases/cache-plan.md, T18: max_size, 4 processes, block fills included:
# within the bound; foreign files survive.
def test_t18_four_processes_stay_within_the_bound(tmp_path, monkeypatch):
    monkeypatch.setattr(store_mod, "_KEEP", 0.05)
    root = tmp_path / "c"
    root.mkdir()
    (root / "mine.txt").write_bytes(b"the user's")
    context = multiprocessing.get_context("spawn")
    done = [str(tmp_path / f"done{i}") for i in range(4)]
    workers = [
        context.Process(target=worker, args=(str(root), i, done[i])) for i in range(4)
    ]
    for one in workers:
        one.start()
    for one in workers:
        one.join(120)
    assert [one.exitcode for one in workers] == [0] * 4
    assert all(map(os.path.exists, done))
    assert (root / "mine.txt").read_bytes() == b"the user's"
    # One more publish, when nothing is recent or in progress.
    paths = names(60)
    cache = make(SimpleCacheFileSystem, filled(paths, 4096), root, max_size=20 * 4096)
    time.sleep(0.1)
    cache._store._account(0, force=True)
    assert used_bytes(root) - len(b"the user's") <= 20 * 4096


# ---------------------------------------------------------------------------
# T7: a reader keeps its version.


def evict(cache, path) -> None:
    age(cache, path, 3600)
    cache._store._account(0, force=True)
    assert not has(cache, path)


@pytest.mark.parametrize("how", ["evicted", "cleared", "expired"])
@every
@pytest.mark.skipif(
    sys.platform == "win32",
    reason="Windows cannot remove an open file: an entry that is read stays",
)
# spec: none
# docs/phases/cache-plan.md, T7: a reader holds a file; evicted or cleared, it
# reads its version to the end.
def test_t7_a_reader_keeps_its_version(cls, how, tmp_path):
    size = 2**16
    fs = filled(["d/a"], size)
    cache = make(cls, fs, tmp_path / "c", max_size=10**9)
    options = {"block_size": 4096} if cls is CachingFileSystem else {}
    first = cache.open("d/a", "rb", **options)
    assert first.read(100) == body("d/a", size)[:100]
    again = cache.open("d/a", "rb", **options)
    if how == "evicted":
        cache._store.max_size = 0
        evict(cache, "d/a")
    elif how == "cleared":
        cache.clear_cache()
    else:
        cache.clear_expired_cache(1e-9)
    assert not has(cache, "d/a")
    assert listed(tmp_path / "c", "blocks") == []
    assert first.read() == body("d/a", size)[100:]
    assert again.read() == body("d/a", size)
    first.close()
    again.close()
    assert cache.cat_file("d/a") == body("d/a", size)


# spec: none
# docs/phases/cache-plan.md, section 10, step 5: Windows cannot remove an open
# file; an entry whose data cannot go stays an entry.
def test_eviction_keeps_an_entry_whose_data_cannot_be_removed(tmp_path, monkeypatch):
    cache = make(SimpleCacheFileSystem, filled(["d/a"]), tmp_path / "c", max_size=10**9)
    cache.cat_file("d/a")
    data = cache._store.data_path(cache._entry("d/a").name)
    real = os.unlink

    def unlink(path, *args, **kwargs):
        if path == data:
            raise PermissionError("in use")
        real(path, *args, **kwargs)

    monkeypatch.setattr(os, "unlink", unlink)
    cache._store.max_size = 0
    age(cache, "d/a", 3600)
    cache._store._account(0, force=True)
    assert has(cache, "d/a") and os.path.exists(data)
    cache.clear_expired_cache(1e-9)
    assert has(cache, "d/a")


# ---------------------------------------------------------------------------
# clear_cache and clear_expired_cache.


def users_files(root: Path, outside: Path) -> dict:
    """Files in a cache directory that are not the cache's."""
    root.mkdir(parents=True, exist_ok=True)
    outside.mkdir()
    (outside / "keep").write_bytes(b"outside")
    (root / "notes.txt").write_bytes(b"the user's")
    (root / ("a" * 64)).write_bytes(b"looks like an entry")
    (root / "sub").mkdir()
    (root / "sub" / "deep").write_bytes(b"deep")
    return snapshot(root, outside)


def snapshot(root: Path, outside: Path) -> dict:
    out = {}
    for top in (root, outside):
        for path in top.rglob("*"):
            if ".fsfast" not in path.relative_to(top).parts and path.is_file():
                out[str(path)] = path.read_bytes()
    return out


@every
# spec: none
# docs/phases/cache-plan.md, D10: clear_cache removes only our files.
def test_clear_cache_removes_only_ours(cls, tmp_path):
    root, outside = tmp_path / "c", tmp_path / "o"
    before = users_files(root, outside)
    paths = names(5)
    cache = make(cls, filled(paths), root)
    for path in paths:
        cache.cat_file(path)
    failed = Path(cache._store.failed_dir()) / "data"
    failed.write_bytes(b"the only copy")
    locks = listed(root, "locks")
    cache.clear_cache()
    assert snapshot(root, outside) == before
    assert failed.read_bytes() == b"the only copy"
    assert listed(root, "entries") == listed(root, "blocks") == []
    # A lock file that another process has open must stay the lock.
    assert set(listed(root, "locks")) >= set(locks)
    assert cache.cat_file(paths[0]) == body(paths[0])
    assert has(cache, paths[0])


# spec: none
# docs/phases/cache-plan.md, D10 and T19: an fsspec directory's files and index
# survive both clear_cache and eviction.
def test_clearing_leaves_fsspecs_files(tmp_path):
    fs = filled(["d/a", "d/b"])
    old = fsspec_cached.WholeFileCacheFileSystem(
        fs=fs, cache_storage=str(tmp_path / "c"), skip_instance_cache=True
    )
    old.cat_file("d/a")
    before = snapshot(tmp_path / "c", tmp_path / "c")
    cache = make(WholeFileCacheFileSystem, fs, tmp_path / "c", max_size=0)
    cache.cat_file("d/b")
    evict(cache, "d/b")
    cache.clear_cache()
    cache.clear_expired_cache()
    assert snapshot(tmp_path / "c", tmp_path / "c") == before


@pytest.mark.parametrize("how", ["clear", "expired", "evicted"])
# spec: none
# docs/phases/cache-plan.md, 7.2: what was published is not replaced, once it
# is removed, by the older file that fsspec left.
def test_a_removed_entry_does_not_revive_fsspecs_file(how, tmp_path):
    fs = filled(["d/a"])
    old = fsspec_cached.WholeFileCacheFileSystem(
        fs=fs, cache_storage=str(tmp_path / "c"), skip_instance_cache=True
    )
    old.cat_file("d/a")
    fs.store.files["d/a"] = b"new"
    fresh = make(
        WholeFileCacheFileSystem, fs, tmp_path / "c", check_files=True, max_size=10**9
    )
    assert fresh.cat_file("d/a") == b"new"
    if how == "clear":
        fresh.clear_cache()
    elif how == "expired":
        fresh.clear_expired_cache(1e-9)
    else:
        fresh._store.max_size = 0
        evict(fresh, "d/a")
    trusting = make(WholeFileCacheFileSystem, fs, tmp_path / "c", trust_existing=True)
    assert trusting.cat_file("d/a") == b"new"


@every
# spec: none
# docs/phases/cache-plan.md, R8: a fill that started before clear_cache
# publishes nothing.
def test_clear_cache_stops_a_running_publish(cls, tmp_path):
    fs = filled(["d/a"])
    cache = make(cls, fs, tmp_path / "c")
    real = fs.read_data if cls is CachingFileSystem else fs._download

    def clearing(*args):
        value = real(*args)
        cache.clear_cache()
        return value

    name = "read_data" if cls is CachingFileSystem else "_download"
    setattr(fs, name, clearing)
    assert cache.cat_file("d/a") == body("d/a")
    assert listed(tmp_path / "c", "entries") == []


@every
# spec: none
# cached.py:256-284, clear_expired_cache: what is older than the expiry time
# goes, by default the instance's.
def test_clear_expired_cache(cls, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    paths = ["d/old", "d/new"]
    expiry = {} if cls is SimpleCacheFileSystem else {"expiry_time": 100}
    cache = make(cls, filled(paths), tmp_path / "c", **expiry)
    cache.cat_file("d/old")
    clock.advance(200)
    cache.cat_file("d/new")
    args = (100,) if cls is SimpleCacheFileSystem else ()
    cache.clear_expired_cache(*args)
    assert not has(cache, "d/old") and has(cache, "d/new")
    assert (
        len(listed(tmp_path / "c", "blocks"))
        + len([n for n in os.listdir(tmp_path / "c") if n != ".fsfast"])
        == 1
    )
    clock.advance(20)
    cache.clear_expired_cache(10)
    assert not has(cache, "d/new")


# spec: none
# docs/phases/cache-plan.md, 5: expiry_time falsy means never, so there is
# nothing expired to clear.
def test_nothing_expires_without_an_expiry_time(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    cache = make(
        WholeFileCacheFileSystem, filled(["d/a"]), tmp_path / "c", expiry_time=False
    )
    cache.cat_file("d/a")
    clock.advance(10**8)
    cache.clear_expired_cache()
    assert has(cache, "d/a")


@pytest.mark.parametrize("args", [(), (None,), (-1,)])
# spec: none
# cached.py:875-878: simplecache needs an expiry time that is not negative.
def test_simplecache_needs_an_expiry_time(args, tmp_path):
    cache = make(SimpleCacheFileSystem, target(), tmp_path / "c")
    with pytest.raises(ValueError):
        cache.clear_expired_cache(*args)


@pytest.mark.parametrize("size", [-1, 1.5, "10", True])
# spec: none
# docs/phases/cache-plan.md, 5: max_size is a number of bytes.
def test_max_size_must_be_a_number_of_bytes(size, tmp_path):
    with pytest.raises(ValueError):
        make(SimpleCacheFileSystem, target(), tmp_path / "c", max_size=size)


# spec: none
# docs/phases/cache-plan.md, 5: disk work happens on a thread, not on the loop.
def test_eviction_is_not_on_the_event_loop(tmp_path, monkeypatch):
    paths = names(4)
    fs = filled(paths, cls=AsyncTargetFS)
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c", max_size=0)
    threads = []
    real = store_mod.Store._evict

    def evicting(self, *args):
        threads.append(threading.current_thread())
        return real(self, *args)

    monkeypatch.setattr(store_mod.Store, "_evict", evicting)

    async def read():
        for path in paths:
            await cache._cat_file(path)
        await cache._cat(paths)

    asyncio.run(read())
    assert threads and threading.main_thread() not in threads


# ---------------------------------------------------------------------------
# Records are not trusted.


def forge(cache, name: str, path: str = "d/forged", data=None) -> None:
    """A well-formed record under ``name``, which describes ``data``."""
    stat = data or store_mod.DataStat(1, 1, 1)
    record = store_mod.Record("0" * 64, path, "whole", 1, None, 0.0, stat)
    at = os.path.join(cache._store.root, ".fsfast", "entries", name)
    with open(at, "wb") as f:
        f.write(store_mod.encode_record(record))
    os.utime(at, (0, 0))


@posix_only
# spec: none
# docs/phases/cache-plan.md, T11 and D10: a crafted record makes nothing
# remove a file that is not the store's, or follow a link.
def test_t11_a_crafted_record_removes_nothing_foreign(tmp_path):
    root, outside = tmp_path / "c", tmp_path / "o"
    users_files(root, outside)
    cache = make(SimpleCacheFileSystem, filled(["d/a"]), root, max_size=0)
    os.symlink(outside / "keep", root / "link")
    for name in ("notes.txt", "sub", "link"):
        forge(cache, name)
    hashed = store_mod.data_name("0" * 64, "d/linked")
    os.symlink(outside / "keep", root / hashed)
    forge(cache, hashed, "d/linked")
    st = os.stat(outside / "keep")
    forge(cache, "link", data=store_mod.DataStat(st.st_ino, st.st_size, st.st_mtime_ns))
    blocks = root / ".fsfast" / "blocks"
    os.symlink(outside / "keep", blocks / "x.1")
    os.symlink(outside / "keep", root / ".fsfast" / "tmp" / ("0" * 32))
    os.symlink(outside, root / ".fsfast" / "entries" / "linked")
    before = snapshot(root, outside)
    cache.cat_file("d/a")
    evict(cache, "d/a")
    for name in ("notes.txt", "sub", "link"):
        forge(cache, name)
    forge(cache, hashed, "d/linked")
    cache.clear_cache()
    cache.clear_expired_cache(1)
    assert snapshot(root, outside) == before
    assert os.path.islink(root / "link") and os.path.islink(root / hashed)


# ---------------------------------------------------------------------------
# Leftovers.


def temp_file(root, name: str, data: bytes = b"left") -> Path:
    at = Path(root) / ".fsfast" / "tmp" / name
    at.write_bytes(data)
    return at


@pytest.mark.parametrize("how", ["clear", "evict"])
# spec: none
# docs/phases/cache-plan.md, section 10, step 5: a temporary file goes once it
# is old enough that nobody writes it.
def test_old_temporary_files_go(how, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    cache = make(SimpleCacheFileSystem, target(), tmp_path / "c", max_size=10**9)
    left = temp_file(tmp_path / "c", "0" * 32)
    kept = temp_file(tmp_path / "c", "kept." + "0" * 32)
    other = temp_file(tmp_path / "c", "not ours")

    def clean():
        if how == "clear":
            cache.clear_cache()
        else:
            cache._store._account(0, force=True)

    clean()
    assert left.exists()
    clock.advance(store_mod._LEFTOVER_AGE + 1)
    clean()
    assert not left.exists() and kept.exists() and other.exists()


def write_and_die(root: str) -> None:
    fs = filled(["d/a"])
    cache = make(SimpleCacheFileSystem, fs, root)
    f = cache.open("d/a", "wb")
    f.write(b"unfinished")
    f.flush()
    os._exit(9)


def run_to_death(function, *args) -> None:
    process = multiprocessing.get_context("spawn").Process(target=function, args=args)
    process.start()
    process.join(120)
    assert process.exitcode == 9


# spec: none
# docs/phases/cache-plan.md, section 10, step 5: never while a process may
# still write them: a writer holds a lock, however long it is idle.
def test_a_file_being_written_is_never_removed(tmp_path, monkeypatch):
    run_to_death(write_and_die, str(tmp_path / "c"))
    (dead,) = listed(tmp_path / "c", "tmp")
    clock = Clock(monkeypatch)
    fs = filled(["d/a", "d/b"])
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "c")
    idle = cache.open("d/b", "wb")
    idle.write(b"mine")
    with cache.transaction:
        with cache.open("d/c", "wb") as f:
            f.write(b"closed, not committed")
        clock.advance(10 * store_mod._LEFTOVER_AGE)
        other = make(SimpleCacheFileSystem, fs, tmp_path / "c")
        other.clear_cache()
        left = listed(tmp_path / "c", "tmp")
        assert dead not in left and len(left) == 2
    idle.close()
    assert fs.store.files["d/b"] == b"mine"
    assert fs.store.files["d/c"] == b"closed, not committed"
    cache.clear_cache()
    assert listed(tmp_path / "c", "tmp") == []


# spec: none
# docs/phases/cache-plan.md, D10: an upload's data that could not be moved to
# failed/ may be the only copy, and is never removed.
def test_data_that_could_not_be_moved_is_kept(tmp_path, monkeypatch):
    class ReadOnly(TargetFS):
        protocol = "readonly"

        def put_file(self, lpath, rpath, **kwargs):
            raise PermissionError("read only")

    cache = make(SimpleCacheFileSystem, filled([], cls=ReadOnly), tmp_path / "c")

    def no_folder():
        raise OSError("disk full")

    monkeypatch.setattr(cache._store, "failed_dir", no_folder)
    with pytest.raises(PermissionError), cache.open("d/a", "wb") as f:
        f.write(b"the only copy")
    # As after the process has exited: no lock protects it any more.
    for _, lock in store_mod._writers.values():
        lock.release()
    clock = Clock(monkeypatch)
    clock.advance(10 * store_mod._LEFTOVER_AGE)
    cache.clear_cache()
    (kept,) = listed(tmp_path / "c", "tmp")
    assert (tmp_path / "c" / ".fsfast" / "tmp" / kept).read_bytes() == b"the only copy"


@pytest.mark.parametrize("how", ["clear", "evict", "expired"])
# spec: none
# docs/phases/cache-plan.md, section 10, step 5: a block file that no record
# names goes, unless someone holds its entry's lock and may be writing it.
def test_a_block_file_that_no_record_names(how, tmp_path):
    cache = make(CachingFileSystem, filled(["d/a"]), tmp_path / "c", max_size=10**9)
    with cache.open("d/a", "rb") as f:
        f.read()
    name = cache._entry("d/a").name
    blocks = tmp_path / "c" / ".fsfast" / "blocks"
    stale, unused = blocks / f"{name}.1", blocks / ("f" * 64 + ".2")
    for file in (stale, unused):
        file.write_bytes(b"left")

    def clean():
        if how == "clear":
            cache.clear_cache()
        elif how == "expired":
            cache.clear_expired_cache(10**6)
        else:
            cache._store._account(0, force=True)

    lock = cache._store.lock(name)
    assert lock.acquire(0)
    if how != "clear":
        clean()
        assert stale.exists() and not unused.exists()
    lock.release()
    clean()
    assert not stale.exists() and not unused.exists()
    assert len(listed(tmp_path / "c", "blocks")) == (0 if how == "clear" else 1)


def publish_and_die(root: str, stage: str, mapped: bool) -> None:
    fs = filled(["d/a"])
    cache = make(SimpleCacheFileSystem, fs, root, same_names=mapped)

    def crash(here):
        if here == stage:
            os._exit(9)

    store_mod._crash_point = crash
    cache.cat_file("d/a")


def replace_and_die(root: str) -> None:
    fs = filled(["d/a"])
    cache = make(WholeFileCacheFileSystem, fs, root, check_files=True)
    cache.cat_file("d/a")
    fs.store.files["d/a"] = b"new"

    def crash(here):
        if here == "record-removed":
            os._exit(9)

    store_mod._crash_point = crash
    cache.cat_file("d/a")


@pytest.mark.parametrize("mapped", [False, True])
# spec: none
# docs/phases/cache-plan.md, R2: a kill between the data's and the record's
# rename leaves data that no record names; the record's temporary file says
# that it is ours.
def test_data_without_a_record_goes(mapped, tmp_path, monkeypatch):
    root = tmp_path / "c"
    root.mkdir()
    run_to_death(publish_and_die, str(root), "data-renamed", mapped)
    (name,) = [n for n in os.listdir(root) if n != ".fsfast"]
    (root / "notes.txt").write_bytes(b"the user's")
    Clock(monkeypatch).advance(store_mod._LEFTOVER_AGE + 1)
    make(SimpleCacheFileSystem, target(), root).clear_cache()
    assert sorted(os.listdir(root)) == [".fsfast", "notes.txt"]
    assert listed(root, "tmp") == []
    assert name != "notes.txt"


# spec: none
# docs/phases/cache-plan.md, R2: the same for the old data, left by a kill
# after its record was removed; its name is one that only the store derives.
def test_old_data_without_a_record_goes(tmp_path, monkeypatch):
    root = tmp_path / "c"
    run_to_death(replace_and_die, str(root))
    assert len(os.listdir(root)) == 2
    (root / "notes.txt").write_bytes(b"the user's")
    Clock(monkeypatch).advance(store_mod._LEFTOVER_AGE + 1)
    make(SimpleCacheFileSystem, target(), root).clear_cache()
    assert sorted(os.listdir(root)) == [".fsfast", "notes.txt"]


# spec: none
# docs/phases/cache-plan.md, D10: a left-over record costs an entry that has
# its own record nothing.
def test_a_left_over_record_does_not_remove_an_entry(tmp_path, monkeypatch):
    cache = make(SimpleCacheFileSystem, filled(["d/a"]), tmp_path / "c")
    cache.cat_file("d/a")
    record = Path(record_path(cache, "d/a")).read_bytes()
    temp_file(tmp_path / "c", "0" * 32, record)
    Clock(monkeypatch).advance(store_mod._LEFTOVER_AGE + 1)
    cache.clear_expired_cache(10 * store_mod._LEFTOVER_AGE)
    assert listed(tmp_path / "c", "tmp") == []
    assert os.path.exists(cache._store.data_path(cache._entry("d/a").name))


# spec: none
# docs/phases/cache-plan.md, section 10, step 5: what a process left that died
# while it made the store.
def test_a_half_made_store_directory_goes(tmp_path, monkeypatch):
    root = tmp_path / "c"
    cache = make(SimpleCacheFileSystem, target(), root)
    half = root / (".fsfast-" + "0" * 16)
    half.mkdir()
    (half / "foreign").touch()
    full = root / (".fsfast-" + "1" * 16)
    full.mkdir()
    (full / "data").write_bytes(b"not ours")
    cache.clear_cache()
    assert half.exists()
    Clock(monkeypatch).advance(store_mod._LEFTOVER_AGE + 1)
    cache.clear_cache()
    assert not half.exists() and (full / "data").exists()
