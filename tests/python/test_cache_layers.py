"""Read-only cache directories: T22 of the cache plan and section 7.2
(docs/phases/cache-plan.md). ``cache_storage`` is a list; the last directory is
written, the others never.
"""

from __future__ import annotations

import os
import pickle
import shutil
import stat
import tempfile
import traceback
from pathlib import Path

import pytest
from cache_harness import Clock, TargetFS, reset_accounts, target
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
posix_only = pytest.mark.skipif(os.name != "posix", reason="needs links")

OLD = b"o" * 100
NEW = b"n" * 100
FILES = {"d/a": OLD, "d/sub/b": OLD, "d/c.tmp": OLD}


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


def filled(files=FILES, **kwargs):
    fs = target(TargetFS, **kwargs)
    fs.store.files.update(files)
    return fs


def make(cls, fs, *storage, **kwargs):
    return cls(
        fs=fs,
        cache_storage=[str(s) for s in storage],
        skip_instance_cache=True,
        **kwargs,
    )


def build(cls, fs, root, **kwargs):
    """A directory to be used as a layer, holding every file of ``fs``."""
    cache = make(cls, fs, root, **kwargs)
    for path in fs.store.files:
        with cache.open(path, "rb") as f:
            f.read()
    fs.store.log.clear()
    return root


def read(cache, path="d/a") -> bytes:
    return cache.cat_file(path)


def snapshot(root) -> dict:
    """Everything about a tree that a write, lock file or chmod would change."""
    out = {}
    for path in [Path(root), *Path(root).rglob("*")]:
        st = os.lstat(path)
        content = path.read_bytes() if stat.S_ISREG(st.st_mode) else None
        out[str(path)] = (st.st_mode, st.st_mtime_ns, st.st_ctime_ns, content)
    return out


@every
# spec: none
# docs/phases/cache-plan.md, 5 and 7.2: a layer's entry is served without a
# request, and the layer is never written.
def test_t22_a_layer_serves_and_is_not_written(cls, tmp_path):
    fs = filled()
    layer = build(cls, fs, tmp_path / "layer")
    before = snapshot(layer)
    cache = make(cls, fs, layer, tmp_path / "c")
    assert cache.storage == [str(layer), str(tmp_path / "c")]
    assert read(cache) == OLD
    with cache.open("d/a", "rb") as f:
        assert f.read() == OLD and Path(f.name).is_relative_to(layer)
    assert cache.cat(["d/a", "d/sub/b"]) == {"d/a": OLD, "d/sub/b": OLD}
    assert cache.cat_ranges(["d/a"], [1], [5]) == [OLD[1:5]]
    assert cache._check_file("d/a")
    assert fs.store.log == []
    cache.pop_from_cache("d/a")
    cache.clear_cache()
    cache.clear_expired_cache(1)
    assert snapshot(layer) == before


@every
# spec: none
# docs/phases/cache-plan.md, T22 and 7.2: copied, so with new inodes and times,
# and unreadable for writing.
def test_t22_a_copied_layer(cls, tmp_path):
    fs = filled()
    built = build(cls, fs, tmp_path / "built")
    layer = tmp_path / "layer"
    shutil.copytree(built, layer, copy_function=shutil.copyfile)
    shutil.rmtree(built)
    for path in layer.rglob("*"):
        path.chmod(0o555 if path.is_dir() else 0o444)
    before = snapshot(layer)
    cache = make(cls, fs, layer, tmp_path / "c")
    for path in FILES:
        assert read(cache, path) == OLD
    assert fs.store.log == []
    assert snapshot(layer) == before
    for path in layer.rglob("*"):
        if path.is_dir():
            path.chmod(0o755)


def data_of(layer) -> list[Path]:
    blocks = list((layer / ".fsfast" / "blocks").glob("*"))
    return blocks or [p for p in layer.iterdir() if p.is_file()]


@every
# spec: none
# docs/phases/cache-plan.md, 7.2: verified by record and size; a file that is
# copied only in part is shorter.
def test_t22_a_half_copied_layer_is_not_served(cls, tmp_path):
    fs = filled({"d/a": OLD})
    layer = build(cls, fs, tmp_path / "layer")
    (data,) = data_of(layer)
    os.truncate(data, 50)
    cache = make(cls, fs, layer, tmp_path / "c")
    assert read(cache) == OLD
    assert fs.store.log != []


# spec: none
# docs/phases/cache-plan.md, 7.2: a layer's partial block entry cannot be
# completed there, so it is not used.
def test_t22_a_partial_block_entry_of_a_layer_is_not_used(tmp_path):
    fs = filled({"d/a": OLD})
    layer = tmp_path / "layer"
    builder = make(CachingFileSystem, fs, layer)
    with builder.open("d/a", "rb", block_size=16) as f:
        f.read(16)
    fs.store.log.clear()
    before = snapshot(layer)
    cache = make(CachingFileSystem, fs, layer, tmp_path / "c")
    assert read(cache) == OLD
    assert fs.store.log != [] and snapshot(layer) == before


@pytest.mark.parametrize("cls", [WholeFileCacheFileSystem, CachingFileSystem])
@pytest.mark.parametrize("why", ["expired", "changed"])
# spec: none
# docs/phases/cache-plan.md, 5: an expired or, with check_files, changed entry
# of a layer is fetched again, into the writable directory.
def test_t22_a_stale_layer_entry_is_fetched_again(cls, why, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    fs = filled({"d/a": OLD})
    layer = build(cls, fs, tmp_path / "layer")
    before = snapshot(layer)
    fs.store.files["d/a"] = NEW
    options = {"expiry_time": 100} if why == "expired" else {"check_files": True}
    cache = make(cls, fs, layer, tmp_path / "c", **options)
    clock.advance(200)
    assert read(cache) == NEW
    fs.store.log.clear()
    assert read(cache) == NEW
    assert fs.store.data_requests() == 0
    assert snapshot(layer) == before


def pop(cache, fs):
    cache.pop_from_cache("d/a")


def rm(cache, fs):
    cache.rm("d/a")


def rm_file(cache, fs):
    cache.rm_file("d/a")


def rm_tree(cache, fs):
    cache.rm("d", recursive=True)


def rm_glob(cache, fs):
    cache.rm("d/*")


def rm_list(cache, fs):
    cache.rm(["d/a"])


def mv(cache, fs):
    cache.mv("d/a", "d/moved")


def pipe(cache, fs):
    cache.pipe_file("d/a", NEW)


def write(cache, fs):
    with cache.open("d/a", "wb") as f:
        f.write(NEW)


CHANGES = [pop, rm, rm_file, rm_tree, rm_glob, rm_list, mv, pipe, write]


@pytest.mark.parametrize("layered", [True, False], ids=["with-layer", "without"])
@pytest.mark.parametrize("change", CHANGES)
@every
# spec: none
# docs/phases/cache-plan.md, section 10, step 5: what was dropped through the
# cache is never served from a layer again, also not by another instance, and
# also when the change was made by one that does not have the layer.
def test_t22_a_drop_hides_the_layers_copy(cls, change, layered, tmp_path):
    fs = filled()
    layer = build(cls, fs, tmp_path / "layer")
    before = snapshot(layer)
    first = make(cls, fs, layer, tmp_path / "c")
    assert read(first) == OLD
    if layered:
        change(first, fs)
    else:
        change(make(cls, fs, tmp_path / "c"), fs)
    want = fs.store.files.get("d/a")
    if change is pop:
        # The target changes too, so that the copies can be told apart.
        fs.store.files["d/a"] = want = NEW
    for cache in (first, make(cls, fs, layer, tmp_path / "c")):
        if want is None:
            with pytest.raises(FileNotFoundError):
                read(cache)
            with pytest.raises(FileNotFoundError):
                cache.cat(["d/a"])
        else:
            assert read(cache) == want
            assert cache.cat(["d/a"]) == {"d/a": want}
    assert snapshot(layer) == before


# spec: none
# docs/phases/cache-plan.md, 7.5: a drop of one path leaves the layer's others.
def test_t22_a_drop_leaves_the_other_entries(tmp_path):
    fs = filled()
    layer = build(WholeFileCacheFileSystem, fs, tmp_path / "layer")
    cache = make(WholeFileCacheFileSystem, fs, layer, tmp_path / "c")
    cache.pop_from_cache("d/a")
    assert read(cache, "d/sub/b") == OLD and fs.store.log == []
    cache.clear_cache()
    fs.store.files["d/a"] = NEW
    assert read(cache) == NEW


# spec: none
# cached.py:160-170: only the last directory is written; the others are not
# created.
def test_t22_a_missing_layer_is_not_created(tmp_path):
    fs = filled()
    cache = make(SimpleCacheFileSystem, fs, tmp_path / "none", tmp_path / "c")
    assert read(cache) == OLD
    assert not (tmp_path / "none").exists()
    with pytest.raises(ValueError):
        make(SimpleCacheFileSystem, fs)


@every
# spec: none
# cache_metadata.py:118-130: the directories are tried in the order given.
def test_t22_the_layers_in_the_order_given(cls, tmp_path):
    fs = filled({"d/a": OLD})
    one = build(cls, fs, tmp_path / "one")
    fs.store.files["d/a"] = NEW
    two = build(cls, fs, tmp_path / "two")
    assert read(make(cls, fs, one, two, tmp_path / "c")) == OLD
    assert read(make(cls, fs, two, one, tmp_path / "d")) == NEW
    assert fs.store.log == []


@pytest.mark.parametrize("how", ["batch", "one"])
@every
# spec: none
# docs/phases/cache-plan.md, 7.2: a layer's fsspec files are served only with
# trust_existing, and not after a drop.
def test_t22_an_fsspec_layer(cls, how, tmp_path):
    fs = filled({"d/a": OLD})
    old = fsspec_cached.WholeFileCacheFileSystem(
        fs=fs, cache_storage=str(tmp_path / "layer"), skip_instance_cache=True
    )
    old.cat_file("d/a")
    before = snapshot(tmp_path / "layer")
    fs.store.files["d/a"] = NEW
    fs.store.log.clear()

    def get(cache):
        return read(cache) if how == "one" else cache.cat(["d/a"])["d/a"]

    plain = make(cls, fs, tmp_path / "layer", tmp_path / "p")
    assert get(plain) == NEW
    cache = make(cls, fs, tmp_path / "layer", tmp_path / "c", trust_existing=True)
    fs.store.log.clear()
    assert get(cache) == OLD and fs.store.log == []
    cache.pop_from_cache("d/a")
    assert get(cache) == NEW
    cache.clear_cache()
    again = make(cls, fs, tmp_path / "layer", tmp_path / "c", trust_existing=True)
    assert get(again) == NEW
    assert snapshot(tmp_path / "layer") == before


@every
# spec: none
# docs/phases/cache-plan.md, 7.2: a layer that cannot be read holds nothing.
def test_t22_a_layer_that_is_not_a_directory(cls, tmp_path):
    (tmp_path / "file").write_bytes(b"")
    cache = make(cls, filled(), tmp_path / "file", tmp_path / "c", trust_existing=True)
    assert read(cache) == OLD


@every
# spec: none
# docs/phases/cache-plan.md, 4: pickling keeps the list of directories.
def test_t22_a_pickled_cache_has_its_layers(cls, tmp_path):
    fs = filled()
    layer = build(cls, fs, tmp_path / "layer")
    cache = make(cls, fs, layer, tmp_path / "c")
    copy = pickle.loads(pickle.dumps(cache))
    assert copy.storage == cache.storage
    assert copy.cat_file("d/a") == OLD
    assert os.listdir(tmp_path / "c" / ".fsfast" / "entries") == []


@pytest.mark.parametrize("how", ["dropped", "removed", "dropped-tree"])
@every
# spec: none
# docs/phases/cache-plan.md, 7.2: what was dropped or removed in a directory
# before it became a layer is not served from fsspec's file there.
def test_t22_an_fsspec_layer_with_its_own_marks(cls, how, tmp_path):
    fs = filled({"d/a": OLD})
    old = fsspec_cached.WholeFileCacheFileSystem(
        fs=fs, cache_storage=str(tmp_path / "layer"), skip_instance_cache=True
    )
    old.cat_file("d/a")
    used = make(WholeFileCacheFileSystem, fs, tmp_path / "layer", check_files=True)
    if how == "dropped":
        used.pop_from_cache("d/a")
    elif how == "dropped-tree":
        used.rm("d/*")
        fs.store.files["d/a"] = OLD
    else:
        fs.store.files["d/a"] = NEW
        used.cat_file("d/a")
        used.clear_cache()
    fs.store.files["d/a"] = NEW
    cache = make(cls, fs, tmp_path / "layer", tmp_path / "c", trust_existing=True)
    assert read(cache) == NEW


@posix_only
@pytest.mark.parametrize("where", ["data", "record", "entries", "index"])
# spec: none
# docs/phases/cache-plan.md, T11 and 7.2: no link is followed in a layer.
def test_t11_a_link_in_a_layer_is_not_followed(where, tmp_path):
    fs = filled({"d/a": OLD})
    layer = build(WholeFileCacheFileSystem, fs, tmp_path / "layer")
    fs.store.files["d/a"] = NEW
    name = make(WholeFileCacheFileSystem, fs, tmp_path / "x")._entry("d/a").name
    at = {
        "data": layer / name,
        "record": layer / ".fsfast" / "entries" / name,
        "entries": layer / ".fsfast" / "entries",
        "index": layer / ".fsfast",
    }[where]
    moved = tmp_path / "moved"
    os.rename(at, moved)
    os.symlink(moved, at)
    cache = make(WholeFileCacheFileSystem, fs, layer, tmp_path / "c")
    assert read(cache) == NEW


# ---------------------------------------------------------------------------
# T22: two users.

OTHER = 65534
needs_root = pytest.mark.skipif(
    os.name != "posix" or os.geteuid() != 0, reason="needs a second user id"
)


@pytest.fixture
def shared_tmp():
    """A directory that another user can reach, unlike pytest's."""
    root = Path(tempfile.mkdtemp())
    root.chmod(0o755)
    if any(not os.stat(p).st_mode & stat.S_IXOTH for p in root.parents):
        shutil.rmtree(root)
        pytest.skip("the temporary directory is closed to other users; set TMPDIR")
    yield root
    shutil.rmtree(root, ignore_errors=True)


def as_user(uid: int, call) -> None:
    """Run ``call`` in a child process under ``uid``."""
    pid = os.fork()
    if pid == 0:
        status = 1
        try:
            os.setgroups([])
            os.setgid(uid)
            os.setuid(uid)
            os.umask(0o077)
            call()
            status = 0
        except BaseException:  # noqa: BLE001 - reported by the status
            traceback.print_exc()
        finally:
            os._exit(status)
    assert os.waitpid(pid, 0)[1] == 0


@needs_root
@every
# spec: none
# docs/phases/cache-plan.md, T22: a layer owned by another user, which the
# reader cannot write.
def test_t22_a_layer_of_another_user(cls, shared_tmp):
    fs = filled({"d/a": OLD})
    layer = build(cls, fs, shared_tmp / "layer", cache_storage_mode=0o755)
    before = snapshot(layer)
    mine = shared_tmp / "mine"
    mine.mkdir()
    os.chown(mine, OTHER, OTHER)
    # Imported before the child loses the rights to read the source tree.
    make(cls, fs, shared_tmp / "warm").cat_file("d/a")
    fs.store.log.clear()

    def reader():
        cache = make(cls, fs, layer, mine / "c")
        assert read(cache) == OLD and fs.store.log == []
        cache.pop_from_cache("d/a")
        assert read(cache) == OLD and fs.store.log != []

    as_user(OTHER, reader)
    assert snapshot(layer) == before


@needs_root
@every
# spec: none
# docs/phases/cache-plan.md, 7.2: any owner of a layer is accepted.
def test_t22_a_layer_owned_by_someone_else(cls, tmp_path):
    fs = filled({"d/a": OLD})
    layer = build(cls, fs, tmp_path / "layer")
    for path in [layer, *layer.rglob("*")]:
        os.chown(path, OTHER, OTHER)
    before = snapshot(layer)
    cache = make(cls, fs, layer, tmp_path / "c")
    assert read(cache) == OLD and fs.store.log == []
    assert snapshot(layer) == before


@needs_root
@every
# spec: none
# docs/phases/cache-plan.md, T22 and 7.6: a group-shared writable directory,
# filled by one user, read and evicted by another.
def test_t22_a_group_shared_directory(cls, shared_tmp):
    fs = filled({"d/a": OLD, "d/b": OLD, "d/c": OLD})
    root = shared_tmp / "c"
    root.mkdir()
    os.chown(root, 0, OTHER)
    root.chmod(0o2770)
    options = {"cache_storage_mode": 0o770, "max_size": 250}
    cache = make(cls, fs, root, **options)
    records = {}
    for path in ("d/a", "d/b"):
        read(cache, path)
        records[path] = root / ".fsfast" / "entries" / cache._entry(path).name
        os.utime(records[path], (1, 1))
    fs.store.log.clear()

    def other():
        theirs = make(cls, fs, root, **options)
        assert read(theirs) == OLD and fs.store.log == []
        # The hit counted as a use, so the other one goes.
        assert read(theirs, "d/c") == OLD
        assert records["d/a"].exists() and not records["d/b"].exists()

    as_user(OTHER, other)
