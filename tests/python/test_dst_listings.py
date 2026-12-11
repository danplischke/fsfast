"""DST Phase 1, Python cheap tier: the object-store listings cache
(``dircache``, python/fsfast/_objstore.py) as a state machine on
``SimObjectStoreFileSystem`` (docs/DST_PLAN.md section 8.7).

A cached instance and an uncached checker share one simulated world; after
every mutation, through every call shape (positional, keyword, list, dict,
file object, sync and async), what the cached instance reports must match
what the store holds. Sequential only: the concurrent case (an ``ls`` in
flight across a mutation) is candidate C4 in test_dst_candidates.py.

Needs a ``sim`` build: ``scripts/dst/py-sim.sh build && scripts/dst/py-sim.sh test``.
"""

from __future__ import annotations

import asyncio
import os
import tempfile
from typing import Any, Callable

import pytest
from hypothesis import HealthCheck, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, invariant, rule

from dst_sim import SimObjectStoreFileSystem, needs_sim, world_name

pytestmark = [needs_sim, pytest.mark.timeout(300)]

# "" is the root (bucket) listing: makedirs/rmdir of a bucket must
# invalidate it.
DIRS = ["", "bkt", "bkt/d", "bkt/d/e", "bkt/t", "bkt/t/d"]


def _pair(tag: str) -> tuple[SimObjectStoreFileSystem, SimObjectStoreFileSystem]:
    w = world_name(tag)
    fs = SimObjectStoreFileSystem(world=w)
    # An explicit bucket, as on a real object store: in the simulated
    # store a bucket created only by its keys is a pseudo-directory that
    # vanishes with its last key, which no real bucket does.
    fs.makedirs("bkt", exist_ok=True)
    return fs, SimObjectStoreFileSystem(world=w, use_listings_cache=False)


def _outcome(f: Callable[[], Any]) -> Any:
    try:
        return ("ok", f())
    except OSError as e:
        return ("err", type(e).__name__)


def _view(fs: SimObjectStoreFileSystem, extra: list[str] = ()) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for d in DIRS:
        out[f"ls {d}"] = _outcome(lambda d=d: sorted(fs.ls(d)))
    for p in extra:
        out[f"exists {p}"] = fs.exists(p)
        out[f"info {p}"] = _outcome(lambda p=p: (lambda i: (i["type"], i.get("size")))(fs.info(p)))
    out["find"] = _outcome(lambda: sorted(fs.find("bkt")))
    return out


def _local(data: bytes) -> str:
    fd, name = tempfile.mkstemp(prefix="fsfast-dst-")
    with os.fdopen(fd, "wb") as f:
        f.write(data)
    return name


def _put_kw(fs: SimObjectStoreFileSystem) -> None:
    name = _local(b"put")
    try:
        fs.put_file(lpath=name, rpath="bkt/d/n")
    finally:
        os.unlink(name)


def _open_write(fs: SimObjectStoreFileSystem) -> None:
    with fs.open("bkt/d/n", "wb") as f:
        f.write(b"opened")


SHAPES: dict[str, Callable[[SimObjectStoreFileSystem], Any]] = {
    "pipe_file positional": lambda fs: fs.pipe_file("bkt/d/n", b"x"),
    "pipe_file keyword": lambda fs: fs.pipe_file(path="bkt/d/n", value=b"x"),
    "pipe dict": lambda fs: fs.pipe({"bkt/d/n": b"x"}),
    "touch keyword": lambda fs: fs.touch(path="bkt/d/n"),
    "rm_file keyword": lambda fs: fs.rm_file(path="bkt/d/a"),
    "rm str": lambda fs: fs.rm("bkt/d/a"),
    "rm list": lambda fs: fs.rm(["bkt/d/a"]),
    "rm recursive": lambda fs: fs.rm("bkt/d", recursive=True),
    "cp_file positional": lambda fs: fs.cp_file("bkt/d/a", "bkt/d/n"),
    "cp_file keyword": lambda fs: fs.cp_file(path1="bkt/d/a", path2="bkt/d/n"),
    "copy": lambda fs: fs.copy("bkt/d/a", "bkt/d/e/n"),
    "mv": lambda fs: fs.mv("bkt/d/a", "bkt/d/e/n"),
    "put_file keyword": _put_kw,
    "makedirs bucket": lambda fs: fs.makedirs("bkt2", exist_ok=True),
    "mkdir bucket keyword": lambda fs: fs.mkdir(path="bkt2"),
    "copy recursive into tree": lambda fs: fs.copy("bkt/d/e", "bkt/d", recursive=True),
    "copy recursive trailing slash": lambda fs: fs.copy("bkt/d/e/", "bkt/d/", recursive=True),
    "open wb": _open_write,
    "async _pipe_file keyword": lambda fs: asyncio.run(fs._pipe_file(path="bkt/d/n", value=b"x")),
    "async _cp_file keyword": lambda fs: asyncio.run(fs._cp_file(path1="bkt/d/a", path2="bkt/d/n")),
    "async _mv_file keyword": lambda fs: asyncio.run(fs._mv_file(path1="bkt/d/a", path2="bkt/d/e/n")),
    "async _rm_file keyword": lambda fs: asyncio.run(fs._rm_file(path="bkt/d/a")),
    "async _touch keyword": lambda fs: asyncio.run(fs._touch(path="bkt/d/n")),
}


@pytest.mark.parametrize("shape", list(SHAPES))
def test_call_shapes_invalidate(shape):
    fs, chk = _pair("shape")
    fs.pipe_file("bkt/d/a", b"1")
    fs.pipe_file("bkt/d/e/z", b"2")
    probe = ["bkt/d/a", "bkt/d/n", "bkt/d/e/n"]
    _view(fs, probe)  # prime every listing
    SHAPES[shape](fs)
    assert _view(fs, probe) == _view(chk, probe)


def test_recursive_copy_into_a_cached_tree():
    """A recursive copy into an existing directory must drop the cached
    listings *below* the destination, not only its own and its ancestors'.
    A fixed case for what the state machine below finds only by chance
    (about one run in three without its example database): the stored
    mutant ``py-invalidate-below-noop`` (crates/fsfast-sim/mutants)."""
    fs, chk = _pair("below")
    fs.pipe_file("bkt/d/e/a", b"1")
    fs.pipe_file("bkt/t/d/x", b"2")
    probe = ["bkt/t/d/e/a", "bkt/t/d/x"]
    _view(fs, probe)  # prime every listing, bkt/t/d included
    fs.copy("bkt/d", "bkt/t", recursive=True)  # into bkt/t: bkt/t/d/e/a
    assert _view(fs, probe) == _view(chk, probe)


PATHS = st.sampled_from(["bkt/a", "bkt/d/a", "bkt/d/b", "bkt/d/e/a", "bkt/d/e/b", "bkt/t/d/a"])
DATA = st.binary(min_size=0, max_size=8)


class ListingsCache(RuleBasedStateMachine):
    """Random sequences of mutations and observations; after each step the
    cached instance agrees with the uncached checker."""

    def __init__(self) -> None:
        super().__init__()
        self.fs, self.chk = _pair("machine")
        self.fs.pipe_file("bkt/keep", b"k")

    # observations (also prime the cache) --------------------------------

    @rule(d=st.sampled_from(DIRS))
    def ls(self, d: str) -> None:
        assert _outcome(lambda: sorted(self.fs.ls(d))) == _outcome(lambda: sorted(self.chk.ls(d)))

    @rule(p=PATHS)
    def info(self, p: str) -> None:
        def f(fs: SimObjectStoreFileSystem) -> Any:
            i = fs.info(p)
            return i["type"], i.get("size")

        assert _outcome(lambda: f(self.fs)) == _outcome(lambda: f(self.chk))

    @rule(p=PATHS)
    def exists(self, p: str) -> None:
        assert self.fs.exists(p) == self.chk.exists(p)

    @rule()
    def find(self) -> None:
        assert sorted(self.fs.find("bkt")) == sorted(self.chk.find("bkt"))

    # mutations ------------------------------------------------------------

    @rule(p=PATHS, data=DATA, kw=st.booleans())
    def pipe_file(self, p: str, data: bytes, kw: bool) -> None:
        if kw:
            self.fs.pipe_file(path=p, value=data)
        else:
            self.fs.pipe_file(p, data)

    @rule(p=PATHS)
    def touch(self, p: str) -> None:
        self.fs.touch(p)

    @rule(p=PATHS)
    def rm_file(self, p: str) -> None:
        _outcome(lambda: self.fs.rm_file(p))

    @rule(p=st.sampled_from(["bkt/d", "bkt/d/e"]))
    def rm_tree(self, p: str) -> None:
        _outcome(lambda: self.fs.rm(p, recursive=True))

    @rule(src=PATHS, dst=PATHS, kw=st.booleans())
    def cp_file(self, src: str, dst: str, kw: bool) -> None:
        if src == dst:
            return
        if kw:
            _outcome(lambda: self.fs.cp_file(path1=src, path2=dst))
        else:
            _outcome(lambda: self.fs.cp_file(src, dst))

    @rule(src=PATHS, dst=PATHS)
    def mv(self, src: str, dst: str) -> None:
        if src != dst:
            _outcome(lambda: self.fs.mv(src, dst))

    @rule(p=PATHS, data=DATA)
    def open_write(self, p: str, data: bytes) -> None:
        with self.fs.open(p, "wb") as f:
            f.write(data)

    @rule(p=PATHS, data=DATA)
    def put_file(self, p: str, data: bytes) -> None:
        name = _local(data)
        try:
            self.fs.put_file(name, p)
        finally:
            os.unlink(name)

    @rule(name=st.sampled_from(["bkt2", "bkt3"]))
    def make_bucket(self, name: str) -> None:
        _outcome(lambda: self.fs.makedirs(name, exist_ok=True))

    @rule(name=st.sampled_from(["bkt2", "bkt3"]))
    def remove_bucket(self, name: str) -> None:
        _outcome(lambda: self.fs.rmdir(name))

    @rule(
        src=st.sampled_from(["bkt/d", "bkt/d/e", "bkt/d/"]),
        # bkt/t/d may exist with its listing cached: copying bkt/d into an
        # existing bkt/t writes into it (the tree invalidation).
        dst=st.sampled_from(["bkt/t", "bkt/t/", "bkt/d/e", "bkt/d", "bkt/d/e/"]),
        mv=st.booleans(),
    )
    def tree_copy(self, src: str, dst: str, mv: bool) -> None:
        """Recursive copy/mv of a prefix into another whose sub-listings may
        be cached (the ``tree=True`` invalidation)."""
        if src.rstrip("/") == dst.rstrip("/"):
            return
        if mv:
            _outcome(lambda: self.fs.mv(src, dst, recursive=True))
        else:
            _outcome(lambda: self.fs.copy(src, dst, recursive=True))

    @rule(p=PATHS, data=DATA)
    def async_pipe_file(self, p: str, data: bytes) -> None:
        asyncio.run(self.fs._pipe_file(p, data))

    @invariant()
    def listings_agree(self) -> None:
        for d in DIRS:
            cached = _outcome(lambda d=d: sorted(self.fs.ls(d)))
            truth = _outcome(lambda d=d: sorted(self.chk.ls(d)))
            assert cached == truth, f"ls {d}: cached {cached} store {truth}"


ListingsCache.TestCase.settings = settings(
    max_examples=int(os.environ.get("FSFAST_DST_EXAMPLES", "60")),
    stateful_step_count=25,
    deadline=None,
    suppress_health_check=[HealthCheck.too_slow],
)


def test_listings_cache_machine():
    ListingsCache.TestCase("runTest").runTest()
