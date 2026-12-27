"""Shared fixtures for fsfast's Python tests.

Run with ``pytest tests/python`` from the repository's virtualenv after
``maturin develop --release``.
"""

from __future__ import annotations

import os
import sys

import fsspec
import fsspec.asyn
import pytest

import fsfast

HERE = os.path.dirname(__file__)
if HERE not in sys.path:
    sys.path.insert(0, HERE)


# ---------------------------------------------------------------------------
# Guard: no fsfast call may go through fsspec's ``sync()`` event-loop bridge
# (a sync method wrapped by ``mirror_sync_methods``, or fsspec code calling
# ``sync`` on our behalf). The patched ``sync`` raises *and* records the call,
# because callers such as ``exists()`` swallow exceptions; every test fails
# if a call was recorded while it ran.

_SYNC_CALLS: list[str] = []
_original_sync = fsspec.asyn.sync


def _guarded_sync(loop, func, *args, timeout=None, **kwargs):
    owner = getattr(func, "__self__", None)
    if isinstance(owner, fsfast.FsfastFileSystem):
        name = f"{type(owner).__name__}.{getattr(func, '__name__', func)}"
        _SYNC_CALLS.append(name)
        raise AssertionError(f"fsspec.asyn.sync() bridge used for {name}")
    return _original_sync(loop, func, *args, timeout=timeout, **kwargs)


fsspec.asyn.sync = _guarded_sync


# ---------------------------------------------------------------------------
# The oldest fsspec that pyproject.toml allows. These tests compare fsfast with
# the installed fsspec; fsfast does what the newest release does on every one.
# Listed here, not skipped in the tests, so that one place says what differs.
# ``strict``: a test that starts to pass fails the run.

_OLDEST = "2024.12.0"
_HTTP_PATHS = "its HTTPFileSystem.unstrip_protocol prefixes 'abstract://'"
_HTTP_WRITES = "its HTTPFileSystem cannot write (NotImplementedError)"
_DIFFERS_ON_OLDEST = {
    **{
        f"test_net_http.py::test_paths[{url}]": _HTTP_PATHS
        for url in (
            "http://host/a/b",
            "https://host/a/b/",
            "http://host",
            "http://host/x?y=1#z",
            "http://host/",
        )
    },
    "test_net_http.py::test_reads": _HTTP_WRITES,
    "test_net_http.py::test_writes": _HTTP_WRITES,
    "test_parity.py::test_local_mutations_identical[rm-18]": (
        "its local rm accepts a link to a directory"
    ),
    "test_parity.py::test_memory_mutations_identical[rm-15]": (
        "its memory rm of a missing path does not raise"
    ),
    "test_parity.py::TestMemoryParityStateful::runTest": (
        "its memory rm of a missing path does not raise"
    ),
}


def pytest_collection_modifyitems(items):
    if fsspec.__version__ != _OLDEST:
        return
    for item in items:
        key = f"{item.path.name}::{item.nodeid.partition('::')[2]}"
        reason = _DIFFERS_ON_OLDEST.get(key)
        if reason:
            # The state machine fails in more than one way, so it is not run.
            item.add_marker(
                pytest.mark.xfail(
                    reason=f"fsspec {_OLDEST}: {reason}",
                    strict=True,
                    run="Stateful" not in key,
                )
            )


@pytest.fixture(autouse=True)
def _no_fsspec_sync_bridge():
    start = len(_SYNC_CALLS)
    yield
    used = _SYNC_CALLS[start:]
    assert not used, f"fsspec.asyn.sync() bridge used for {sorted(set(used))}"


def clear_memory(fs: fsfast.MemoryFileSystem) -> None:
    """Empty a memory filesystem's store."""
    fs.rm("", recursive=True)


@pytest.fixture
def local_fs() -> fsfast.LocalFileSystem:
    return fsfast.LocalFileSystem()


@pytest.fixture
def memory_fs():
    """The shared (global-store) memory filesystem, emptied around the test."""
    fs = fsfast.MemoryFileSystem()
    clear_memory(fs)
    yield fs
    clear_memory(fs)


@pytest.fixture
def isolated_memory_fs() -> fsfast.MemoryFileSystem:
    return fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)


@pytest.fixture
def tmp(tmp_path) -> str:
    return str(tmp_path)
