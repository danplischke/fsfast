"""The caches' behaviour: T1, T3, T5, T10, T14 and T20 of the cache plan.

docs/phases/cache-plan.md, section 6. ``FSFAST_CACHE_IMPL=fsspec`` runs these
against fsspec's own caches, the baseline (see ``cache_harness``).
"""

from __future__ import annotations

import asyncio
import inspect
import shutil
import tempfile

import pytest
from cache_harness import (
    KINDS,
    AsyncTargetFS,
    Clock,
    S3LikeFS,
    make_cache,
    outcome,
    require_implementation,
    reset_accounts,
    target,
)
from fsspec.asyn import AsyncFileSystem
from fsspec.core import OpenFile, OpenFiles
from fsspec.implementations.dirfs import DirFileSystem
from fsspec.spec import AbstractFileSystem
from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

require_implementation()

FILES = {
    "d/a.bin": b"alpha-" * 20,
    "d/b.bin": b"bravo-" * 30,
    "d/sub/c.bin": b"charlie-" * 10,
}


@pytest.fixture(autouse=True)
def _fresh_accounts():
    reset_accounts()
    yield
    reset_accounts()


def filled(cls=None, **kwargs):
    fs = target(**kwargs) if cls is None else target(cls, **kwargs)
    fs.store.files.update(FILES)
    return fs


# ---------------------------------------------------------------------------
# T1: generated operations on a cache give what the uncached target gives.

PATHS = st.sampled_from(sorted(FILES))
DATA = st.binary(min_size=1, max_size=200)
BOUND = st.one_of(st.none(), st.integers(-60, 250))

MUTATIONS = st.one_of(
    st.tuples(st.just("read"), PATHS),
    st.tuples(st.just("write"), PATHS, DATA),
    st.tuples(st.just("pipe"), PATHS, DATA),
    st.tuples(st.just("commit"), PATHS, DATA),
    st.tuples(st.just("append"), PATHS, DATA),
    st.tuples(st.just("update"), PATHS, DATA),
    st.tuples(st.just("many"), st.lists(PATHS, min_size=1, max_size=3), DATA),
    st.tuples(st.just("rm"), PATHS),
    st.tuples(st.just("mv"), PATHS, PATHS),
    st.tuples(st.just("expire")),
)
READS = st.one_of(
    st.tuples(st.just("read"), PATHS),
    st.tuples(st.just("range"), PATHS, BOUND, BOUND),
    st.tuples(st.just("seek"), PATHS, st.integers(0, 250), st.integers(0, 250)),
    st.tuples(
        st.just("ranges"),
        st.lists(st.tuples(PATHS, BOUND, BOUND), min_size=1, max_size=4),
    ),
)


def _write(fs, path, data):
    with fs.open(path, "wb") as f:
        f.write(data)


def _commit(fs, path, data):
    with fs.transaction:
        _write(fs, path, data)


def _modify(fs, path, mode, data):
    with fs.open(path, mode) as f:
        f.write(data)


def _append(fs, path, data):
    _modify(fs, path, "ab", data)


def _many(fs, paths, data):
    files = OpenFiles([OpenFile(fs, p, "wb") for p in paths], mode="wb", fs=fs)
    with files as opened:
        for f in opened:
            f.write(data)


def _emulated(plain, name, path, data):
    """What an append or update gives: the harness's own files have neither."""
    if name == "append" and not plain.exists(path):
        old = b""
    else:
        old = plain.cat_file(path)
    new = old + data if name == "append" else data + old[len(data) :]
    plain.pipe_file(path, new)


def _seek_read(fs, path, offset, length):
    with fs.open(path, "rb") as f:
        f.seek(offset)
        return f.read(length)


def apply(fs, op, clock):
    name, *args = op
    if name == "read":
        return outcome(fs.cat_file, args[0])
    if name == "range":
        path, start, end = args
        return outcome(fs.cat_file, path, start=start, end=end)
    if name == "seek":
        return outcome(_seek_read, fs, *args)
    if name == "ranges":
        paths, starts, ends = (list(x) for x in zip(*args[0]))
        status, value = outcome(fs.cat_ranges, paths, starts, ends)
        if status == "ok":
            value = [type(v).__name__ if isinstance(v, Exception) else v for v in value]
        return status, value
    if name == "write":
        return outcome(_write, fs, *args)
    if name in ("append", "update"):
        # blockcache writes are the target's, whose files have neither.
        if not getattr(fs, "local_file", False):
            return outcome(_emulated, fs, name, *args)
        if name == "append":
            return outcome(_append, fs, *args)
        return outcome(_modify, fs, args[0], "r+b", args[1])
    if name == "many":
        paths, data = args
        # The cache gives one file for a path given twice.
        return outcome(_many, fs, list(dict.fromkeys(paths)), data)
    if name == "pipe":
        return outcome(fs.pipe_file, *args)
    if name == "commit":
        return outcome(_commit, fs, *args)
    if name == "rm":
        return outcome(fs.rm, args[0])
    if name == "mv":
        if args[0] == args[1]:
            return "ok", None
        return outcome(fs.mv, *args)
    assert name == "expire"
    clock.advance(1000)
    return "ok", None


def differential(kind, operations):
    """Run one generated test of ``operations`` against a cache of ``kind``."""

    @settings(
        max_examples=200,
        derandomize=True,
        database=None,
        deadline=None,
        suppress_health_check=[HealthCheck.too_slow],
    )
    @given(st.lists(operations, min_size=1, max_size=8))
    def run(ops):
        storage = tempfile.mkdtemp()
        try:
            reset_accounts()
            cached_target = filled()
            plain = filled(world="plain")
            cache = make_cache(kind, cached_target, storage, expiry_time=500)
            with pytest.MonkeyPatch.context() as patch:
                clock = Clock(patch)
                # Every example starts with every file cached.
                primed = [("read", path) for path in sorted(FILES)]
                for i, op in enumerate(primed + ops):
                    got = apply(cache, op, clock)
                    want = apply(plain, op, clock)
                    # What a mutation returns is not part of the comparison.
                    if op[0] not in ("read", "range", "seek", "ranges", "expire"):
                        got, want = got[0], want[0]
                    assert got == want, (
                        f"operation {i - len(primed)} of {ops}: {op[:2]} through the "
                        f"cache gave {got!r}, the uncached target {want!r}"
                    )
                    assert cached_target.store.files == plain.store.files, (
                        f"after {op[:2]} of {ops} the two targets differ"
                    )
        finally:
            shutil.rmtree(storage, ignore_errors=True)

    run()


@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T1: stale after own writes, rm and mv (B6).
def test_t1_own_mutations_match_the_uncached_target(kind):
    differential(kind, MUTATIONS)


@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T1: the read surface; bounds follow
# fsspec's AbstractFileSystem.cat_file (spec.py).
def test_t1_reads_match_the_uncached_target(kind):
    differential(kind, READS)


# ---------------------------------------------------------------------------
# T3: a fetch that raises halfway leaves nothing that is served.


@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T3 (B1, B4).
def test_t3_failed_fetch_is_fetched_again(kind, tmp_path):
    fs = filled()
    data = bytes(range(1, 251))
    fs.store.files["d/x.bin"] = data
    cache = make_cache(kind, fs, tmp_path / "c")

    def read():
        with cache.open("d/x.bin", "rb", block_size=64) as f:
            return f.read()

    fs.store.fail_once("cat_file" if kind == "blockcache" else "get_file")
    if kind == "blockcache":
        fs.store.fail_once("fetch")
    with pytest.raises(Exception):  # noqa: B017 - the type is not T3's subject
        read()
    fs.store.faults.clear()

    before = fs.store.data_requests()
    got = read()
    assert got == data, (
        f"after a fetch that failed halfway the read gave {len(got)} bytes "
        f"({got.count(0)} of them zero) instead of the file's {len(data)}"
    )
    assert fs.store.data_requests() > before, "the failed fetch was not repeated"


# ---------------------------------------------------------------------------
# T5: a remote change is seen on an entry that holds only some blocks.


@pytest.mark.parametrize("trigger", ["check_files", "expiry"])
@pytest.mark.parametrize(
    "new",
    [b"N" * 256, b"N" * 130, b"N" * 400],
    ids=["same-size", "shorter", "longer"],
)
# spec: none
# docs/phases/cache-plan.md, T5 (B2).
def test_t5_partial_entry_after_a_remote_change(trigger, new, tmp_path, monkeypatch):
    clock = Clock(monkeypatch)
    fs = filled()
    fs.store.files["d/x.bin"] = b"o" * 256
    cache = make_cache(
        "blockcache",
        fs,
        tmp_path / "c",
        check_files=trigger == "check_files",
        expiry_time=500,
    )
    with cache.open("d/x.bin", "rb", block_size=64) as f:
        assert f.read(10) == b"o" * 10

    fs.store.files["d/x.bin"] = new
    if trigger == "expiry":
        clock.advance(1000)
    with cache.open("d/x.bin", "rb", block_size=64) as f:
        got = f.read()
    assert got == new, (
        f"the file is {len(new)} new bytes; the read gave {len(got)} bytes, "
        f"{got.count(b'o')} of them from the old content"
    )


# ---------------------------------------------------------------------------
# T10: targets that differ do not share entries; what cannot be identified is
# not shared at all.


def _two(cls_a_kwargs, cls_b_kwargs, cls=None):
    """Two targets whose account differs, holding different bytes at d/a.bin."""
    a = filled(cls, **cls_a_kwargs)
    b = filled(cls, **cls_b_kwargs)
    assert a.store is not b.store
    a.store.files["d/a.bin"] = b"from the first"
    b.store.files["d/a.bin"] = b"from the second"
    return a, b


def _assert_separate(kind, first, second, path, tmp_path):
    storage = tmp_path / "shared"
    assert make_cache(kind, first, storage).cat_file(path) == b"from the first"
    got = make_cache(kind, second, storage).cat_file(path)
    assert got == b"from the second", (
        f"the second target's {path} was answered with {got!r}: "
        "both use one entry in the shared cache directory"
    )


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize(
    "options",
    [
        ({"endpoint_url": "http://one"}, {"endpoint_url": "http://two"}),
        (
            {"client_kwargs": {"endpoint_url": "http://one"}},
            {"client_kwargs": {"endpoint_url": "http://two"}},
        ),
        ({"key": "AKIAONE", "secret": "s1"}, {"key": "AKIATWO", "secret": "s2"}),
    ],
    ids=["endpoint", "nested-endpoint", "access-key-id"],
)
# spec: none
# docs/phases/cache-plan.md, T10 (B7).
def test_t10_accounts_do_not_share(kind, options, tmp_path):
    first, second = _two(*options)
    _assert_separate(kind, first, second, "d/a.bin", tmp_path)


@pytest.mark.parametrize("variable", ["AWS_ENDPOINT_URL", "AWS_ACCESS_KEY_ID"])
@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T10 and 7.3: the environment selects the account.
def test_t10_environment_selects_the_entry(kind, variable, tmp_path, monkeypatch):
    for name in ("AWS_ENDPOINT_URL", "AWS_ACCESS_KEY_ID", "AWS_PROFILE"):
        monkeypatch.delenv(name, raising=False)
    storage = tmp_path / "shared"
    for value, content in (("one", b"from the first"), ("two", b"from the second")):
        monkeypatch.setenv(variable, value)
        fs = filled(S3LikeFS)
        fs.store.files["d/a.bin"] = content
        got = make_cache(kind, fs, storage).cat_file("d/a.bin")
        assert got == content, f"with {variable}={value} the cache gave {got!r}"


@pytest.mark.parametrize("kind", ["simplecache", "filecache"])
# spec: none
# docs/phases/cache-plan.md, T10: two roots of one dirfs. No blockcache case:
# it opens through the target's _open, which fsspec's dirfs does not have.
def test_t10_two_dirfs_roots_do_not_share(kind, tmp_path):
    fs = filled()
    fs.store.files["one/a.bin"] = b"from the first"
    fs.store.files["two/a.bin"] = b"from the second"
    first = DirFileSystem("one", fs=fs, skip_instance_cache=True)
    second = DirFileSystem("two", fs=fs, skip_instance_cache=True)
    _assert_separate(kind, first, second, "a.bin", tmp_path)


@pytest.mark.filterwarnings("ignore:.*cache_namespace")
@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T10 and 7.3: a token names no principal.
def test_t10_token_only_target_shares_nothing(kind, tmp_path):
    first, second = _two({"token": "t-one"}, {"token": "t-two"})
    _assert_separate(kind, first, second, "d/a.bin", tmp_path)
    again = filled(token="t-one")
    before = again.store.data_requests()
    make_cache(kind, again, tmp_path / "shared").cat_file("d/a.bin")
    assert again.store.data_requests() > before, (
        "a second instance with only a token reused an entry; without "
        "cache_namespace its identity is private to the instance"
    )


# ---------------------------------------------------------------------------
# T14: every mutating method drops what it changes.


def _upload_source(tmp_path):
    path = tmp_path / "upload.bin"
    path.write_bytes(b"uploaded")
    return str(path)


def _open_write(fs, tmp):
    with fs.open("d/a.bin", "wb") as f:
        f.write(b"written")


# name -> the change made through the cache filesystem. The name is the
# method that is called, then "-variant".
SYNC_MUTATIONS = {
    "rm": lambda fs, tmp: fs.rm("d/a.bin"),
    "rm-recursive": lambda fs, tmp: fs.rm("d/sub", recursive=True),
    "rm-glob": lambda fs, tmp: fs.rm("d/*.bin"),
    "rm-list": lambda fs, tmp: fs.rm(["d/a.bin", "d/b.bin"]),
    "rm_file": lambda fs, tmp: fs.rm_file("d/a.bin"),
    "delete": lambda fs, tmp: fs.delete("d/a.bin"),
    "mv": lambda fs, tmp: fs.mv("d/a.bin", "d/b.bin"),
    "move": lambda fs, tmp: fs.move("d/a.bin", "d/b.bin"),
    "rename": lambda fs, tmp: fs.rename("d/a.bin", "d/b.bin"),
    "cp": lambda fs, tmp: fs.cp("d/a.bin", "d/b.bin"),
    "copy": lambda fs, tmp: fs.copy("d/a.bin", "d/b.bin"),
    "cp_file": lambda fs, tmp: fs.cp_file("d/a.bin", "d/b.bin"),
    "pipe": lambda fs, tmp: fs.pipe("d/a.bin", b"piped"),
    "pipe-dict": lambda fs, tmp: fs.pipe({"d/a.bin": b"piped"}),
    "pipe_file": lambda fs, tmp: fs.pipe_file("d/a.bin", b"piped"),
    "put": lambda fs, tmp: fs.put(_upload_source(tmp), "d/a.bin"),
    "put_file": lambda fs, tmp: fs.put_file(_upload_source(tmp), "d/a.bin"),
    "upload": lambda fs, tmp: fs.upload(_upload_source(tmp), "d/a.bin"),
    "touch": lambda fs, tmp: fs.touch("d/a.bin"),
    "write_bytes": lambda fs, tmp: fs.write_bytes("d/a.bin", b"written"),
    "write_text": lambda fs, tmp: fs.write_text("d/a.bin", "written"),
    "open-write": _open_write,
    "get_mapper-set": lambda fs, tmp: fs.get_mapper("d").__setitem__("a.bin", b"m"),
    "get_mapper-del": lambda fs, tmp: fs.get_mapper("d").__delitem__("a.bin"),
    "get_mapper-pop": lambda fs, tmp: fs.get_mapper("d").pop("a.bin"),
    "get_mapper-setitems": lambda fs, tmp: fs.get_mapper("d").setitems({"a.bin": b"m"}),
    "get_mapper-delitems": lambda fs, tmp: fs.get_mapper("d").delitems(["a.bin"]),
    "get_mapper-clear": lambda fs, tmp: fs.get_mapper("d/sub").clear(),
}
ASYNC_MUTATIONS = {
    "_rm": lambda fs, tmp: fs._rm("d/a.bin"),
    "_rm-recursive": lambda fs, tmp: fs._rm("d/sub", recursive=True),
    "_rm_file": lambda fs, tmp: fs._rm_file("d/a.bin"),
    "_mv_file": lambda fs, tmp: fs._mv_file("d/a.bin", "d/b.bin"),
    "_copy": lambda fs, tmp: fs._copy("d/a.bin", "d/b.bin"),
    "_cp_file": lambda fs, tmp: fs._cp_file("d/a.bin", "d/b.bin"),
    "_pipe": lambda fs, tmp: fs._pipe("d/a.bin", b"piped"),
    "_pipe_file": lambda fs, tmp: fs._pipe_file("d/a.bin", b"piped"),
    "_put": lambda fs, tmp: fs._put(_upload_source(tmp), "d/a.bin"),
    "_put_file": lambda fs, tmp: fs._put_file(_upload_source(tmp), "d/a.bin"),
}

# Public methods (and coroutines) of fsspec's base classes. A name that is in
# none of these sets fails the classification test below.
MUTATING = {
    "cp", "cp_file", "copy", "delete", "move", "mv", "open", "pipe", "pipe_file",
    "put", "put_file", "rename", "rm", "rm_file", "touch", "upload", "write_bytes",
    "write_text", "get_mapper",
    "_copy", "_cp_file", "_mv_file", "_pipe", "_pipe_file", "_put", "_put_file",
    "_rm", "_rm_file",
}  # fmt: skip
# Change directories only, which the caches do not store.
DIRECTORIES_ONLY = {"makedir", "makedirs", "mkdir", "mkdirs", "rmdir"}
DIRECTORIES_ONLY |= {"_makedirs", "_mkdir"}
READING = {
    "cat", "cat_file", "cat_ranges", "checksum", "created", "disk_usage", "download",
    "du", "exists", "expand_path", "find", "get", "get_file", "glob", "head", "info",
    "isdir", "isfile", "lexists", "listdir", "ls", "modified", "open_async",
    "read_block", "read_bytes", "read_text", "size", "sizes", "stat", "tail", "tree",
    "ukey", "walk",
    "_cat", "_cat_file", "_cat_ranges", "_du", "_exists", "_expand_path", "_find",
    "_get", "_get_file", "_glob", "_info", "_isdir", "_isfile", "_ls", "_size",
    "_sizes",
}  # fmt: skip
# Attributes, instance management and transactions: no file changes by itself.
OTHER = {
    "async_impl", "blocksize", "cachable", "clear_instance_cache", "current",
    "disable_throttling", "end_transaction", "from_dict", "from_json", "fsid",
    "invalidate_cache", "loop", "mirror_sync_methods", "protocol", "root_marker",
    "sep", "sign", "start_transaction", "to_dict", "to_json", "transaction",
    "transaction_type", "unstrip_protocol", "_process_limits",
}  # fmt: skip


# spec: none
# docs/phases/cache-plan.md, T14: a method added by fsspec is noticed.
def test_t14_every_base_method_is_classified():
    public = {
        name
        for base in (AbstractFileSystem, AsyncFileSystem)
        for name in dir(base)
        if not name.startswith("_")
    }
    coroutines = {
        name
        for name, value in vars(AsyncFileSystem).items()
        if inspect.iscoroutinefunction(value)
    }
    known = MUTATING | DIRECTORIES_ONLY | READING | OTHER
    assert not (public | coroutines) - known, "classify these methods in T14"
    called = {name.split("-")[0] for name in (*SYNC_MUTATIONS, *ASYNC_MUTATIONS)}
    assert MUTATING - called == set(), "mutating methods without a T14 case"


def _read_all(fs):
    return {path: outcome(fs.cat_file, path) for path in sorted(FILES)}


def _assert_drops(kind, fs, change, tmp_path):
    cache = make_cache(kind, fs, tmp_path / "c")
    assert _read_all(cache) == {p: ("ok", data) for p, data in FILES.items()}
    before = dict(fs.store.files)
    change(cache, tmp_path)
    assert fs.store.files != before, "the case did not change the target"
    got, want = _read_all(cache), _read_all(fs)
    stale = sorted(p for p in want if got[p] != want[p])
    assert not stale, (
        f"after the change through the cache it still serves old content for {stale}"
    )


@pytest.mark.parametrize("name", SYNC_MUTATIONS)
@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T14 (B6).
def test_t14_sync_mutations_drop_entries(kind, name, tmp_path):
    _assert_drops(kind, filled(), SYNC_MUTATIONS[name], tmp_path)


@pytest.mark.parametrize("name", ASYNC_MUTATIONS)
@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T14 and 7.5: every mutating coroutine.
def test_t14_awaited_mutations_drop_entries(kind, name, tmp_path):
    def change(cache, tmp):
        asyncio.run(ASYNC_MUTATIONS[name](cache, tmp))

    _assert_drops(kind, filled(AsyncTargetFS), change, tmp_path)


# ---------------------------------------------------------------------------
# T20: awaited reads with bounds, and that what they fetch is kept.

BOUNDS = [
    (None, None),
    (3, None),
    (None, 7),
    (-3, None),
    (None, -3),
    (-8, -2),
    (5, 999),
]


@pytest.mark.parametrize("bounds", BOUNDS, ids=str)
@pytest.mark.parametrize("kind", KINDS)
# spec: none
# docs/phases/cache-plan.md, T20 (B11); slicing as in AbstractFileSystem.cat_file.
def test_t20_awaited_reads_with_bounds(kind, bounds, tmp_path):
    fs = filled(AsyncTargetFS)
    cache = make_cache(kind, fs, tmp_path / "c")
    start, end = bounds
    want = FILES["d/a.bin"][start:end]

    async def read():
        return await cache._cat_file("d/a.bin", start=start, end=end)

    for attempt in ("first", "second"):
        fs.store.log.clear()
        status, got = outcome(asyncio.run, read())
        assert (status, got) == ("ok", want), f"the {attempt} read of {bounds}"
    assert fs.store.data_requests() == 0, (
        f"the second awaited read of {bounds} fetched from the target again"
    )
