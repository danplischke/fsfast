"""DST Phase 1, Python cheap tier: ``SimFileSystem`` and test helpers.

``SimFileSystem`` is a Python-visible fsspec filesystem over the Rust
simulated backend (``fsfast_sim::hostfs::HostFs``, protocol ``sim``) that a
``sim`` build of the extension registers (``scripts/dst/py-sim.sh build``).
It runs the real fsfast bridge (sync and async calls, file objects, batch
methods) and the real Python layer against a store with injected faults,
named failpoints and a ground-truth log of every mutation.

Two shells:

* :class:`SimFileSystem` - memory-like (``/a/b`` names, explicit
  directories), on :class:`fsfast.FsfastFileSystem` like ``MemoryFileSystem``.
* :class:`SimObjectStoreFileSystem` - ``bucket/key`` names on
  :class:`fsfast._objstore.ObjectStoreFileSystem`, so the object-store
  classes' listings cache (``dircache``) and its invalidation wrappers run
  unchanged over the simulated store (C4, the listings-cache machine).

Instances built with the same ``world=`` share one store, fault stream and
log: two instances are two clients of one service.

Nothing here is part of the ``fsfast`` package; normal builds and wheels
are unaffected. Tests importing this module skip when the extension was
built without the ``sim`` feature.
"""

from __future__ import annotations

import contextlib
import faulthandler
import itertools
import os
import sys
import tempfile
from typing import Any, Iterator

import pytest

import fsfast
from fsfast import _core
from fsfast._base import FsfastFileSystem
from fsfast._objstore import ObjectStoreFileSystem

SIM = bool(getattr(_core, "_sim_enabled", False))

#: Skip marker for tests that need a ``sim`` build.
needs_sim = pytest.mark.skipif(
    not SIM,
    reason="needs the extension built with the `sim` feature (scripts/dst/py-sim.sh build)",
)

#: ``FSFAST_DST_STRICT=1``: known findings fail instead of being expected
#: failures (the strict twin of the base run, as in the Rust worlds).
STRICT = os.environ.get("FSFAST_DST_STRICT", "") not in ("", "0")

_names = itertools.count(1)


def world_name(tag: str = "w") -> str:
    """A world name unique in this process."""
    return f"py-{os.getpid()}-{tag}-{next(_names)}"


def known_finding(fid: str, reason: str) -> Any:
    """Mark a test that reproduces open finding ``fid``: an expected failure
    that must fail (``strict``: when the bug is fixed the test XPASSes and
    fails, so the marker is removed with the fix), or a plain failure under
    ``FSFAST_DST_STRICT=1``."""
    if STRICT:
        return lambda f: f
    return pytest.mark.xfail(strict=True, reason=f"{fid}: {reason}")


class _SimMixin:
    _rust_protocol = "sim"

    def __init__(self, *args: Any, world: str | None = None, **kwargs: Any) -> None:
        if self._cached:
            return
        kwargs.setdefault("skip_instance_cache", True)
        if world is not None:
            kwargs["world"] = world
        kwargs["layout"] = self._layout
        super().__init__(*args, **kwargs)

    # Rust-side extras ------------------------------------------------------

    def sim_log(self) -> list[dict[str, Any]]:
        """Ground-truth log: one dict per mutating primitive the store was
        asked to perform (``op``, ``paths``, ``applied``, ``reported``,
        ``injected``)."""
        return self._rfs.call("log")

    def sim_clear_log(self) -> None:
        self._rfs.call("clear_log")

    def sim_faults(self, before: float = 0.0, after: float = 0.0, latency_ms: int | None = None) -> None:
        self._rfs.call("set_faults", before=before, after=after, latency_ms=latency_ms)

    @property
    def sim_world(self) -> str:
        return self._rfs.call("world")


class SimFileSystem(_SimMixin, FsfastFileSystem):
    """Memory-like simulated filesystem (``sim://``, names ``/a/b``)."""

    protocol = "sim"
    root_marker = "/"
    _layout = "posix"
    _cheap_info = True
    _spool_transactions = True

    @classmethod
    def _strip_protocol(cls, path: Any) -> str:
        if isinstance(path, list):
            return [cls._strip_protocol(p) for p in path]  # type: ignore[return-value]
        path = str(path)
        for prefix in ("sim://", "sim:"):
            if path.startswith(prefix):
                path = path[len(prefix) :]
                break
        path = path.strip("/")
        return "/" + path if path else ""

    @classmethod
    def _parent(cls, path: Any) -> str:
        p = cls._strip_protocol(path)
        head = p.rsplit("/", 1)[0] if "/" in p else ""
        return head or "/"


class SimObjectStoreFileSystem(_SimMixin, ObjectStoreFileSystem):
    """Object-store-shaped simulated filesystem (``bucket/key`` names) with
    the object-store classes' listings cache."""

    protocol = "simobj"
    _layout = "objstore"

    @classmethod
    def _strip_protocol(cls, path: Any) -> str:
        if isinstance(path, list):
            return [cls._strip_protocol(p) for p in path]  # type: ignore[return-value]
        path = str(path)
        for prefix in ("simobj://", "sim://", "sim:"):
            if path.startswith(prefix):
                path = path[len(prefix) :]
                break
        return path.strip("/")


# ---------------------------------------------------------------------------
# failpoints, lock checker, watchdog


def fp(name: str, spec: str) -> None:
    """Configure failpoint ``name`` (``pause``, ``1*error(io)``, ...)."""
    _core._sim_failpoint(name, spec)


def fp_wait(name: str, n: int = 1, timeout: float = 10.0) -> bool:
    return _core._sim_failpoint_wait(name, n, timeout)


def fp_release(name: str) -> None:
    _core._sim_failpoint_release(name)


def fp_stats(name: str) -> tuple[int, int, int]:
    """``(hits, fired, parked)``."""
    return _core._sim_failpoint_stats(name)


@contextlib.contextmanager
def failpoints() -> Iterator[None]:
    """Reset every failpoint before and after the block."""
    _core._sim_failpoints_reset()
    try:
        yield
    finally:
        _core._sim_failpoints_reset()


@contextlib.contextmanager
def watchdog(timeout: float = 20.0) -> Iterator[str]:
    """Arm the Rust watchdog (case files for stuck sync calls) and
    ``faulthandler.dump_traceback_later`` (all Python stacks) with the same
    timeout; yields the case directory."""
    case_dir = tempfile.mkdtemp(prefix="fsfast-watchdog-")
    _core._sim_watchdog_start(timeout, case_dir)
    faulthandler.dump_traceback_later(timeout, repeat=False, file=sys.stderr)
    try:
        yield case_dir
    finally:
        faulthandler.cancel_dump_traceback_later()
        _core._sim_watchdog_stop()


__all__ = [
    "SIM",
    "STRICT",
    "SimFileSystem",
    "SimObjectStoreFileSystem",
    "failpoints",
    "fp",
    "fp_release",
    "fp_stats",
    "fp_wait",
    "known_finding",
    "needs_sim",
    "watchdog",
    "world_name",
    "fsfast",
]
