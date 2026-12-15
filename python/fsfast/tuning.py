"""Autotuner tooling: workload trace recording (ADR-0004 §8).

The experimental autotune *options* are ordinary filesystem keyword
arguments, not functions of this module (A1a; experimental, off by
default). With ``autotune=True`` or ``"online"`` three loops run per HTTP
host: the throttle governor (a request-rate limit and ``Retry-After``
holds), the per-endpoint concurrency limit and the readahead maximum. The
other backends (smb, sftp, local, memory) validate the options and run no
loop yet::

    fs = fsfast.S3FileSystem(
        autotune=True,                       # True | "online" | "profile" | False
        autotune_objective="balanced",       # or "throughput", "cost", "latency",
                                             # or {"value_of_time": 10, "slack": 0.03,
                                             #     "prices": {"get": ..., "put": ...}}
        autotune_value_of_time=10.0,         # currency per hour
        autotune_egress_billed=False,
        autotune_seed=0,
        autotune_bounds={"readahead_max": [2**20, 2**26]},  # lo == hi pins
    )
    fs.rust.stats()["tuner"]                 # mode, kill_switch, objective, bounds, ...
    fs.rust.stats()["tuner"]["endpoints"]    # per host: state, estimators, governor, knobs
    fsfast.tuning.decisions(fs)              # the tuner's decision log

``autotune=False`` or ``FSFAST_AUTOTUNE=0`` is the kill switch: every knob
keeps today's value and the per-host limiter's slow start is off. An
instance that sets nothing keeps today's behaviour, slow start included.
``autotune_profile`` and ``autotune_equal_parts`` raise
``NotImplementedError`` until A3 and A1b.

``record(path)`` is the Python counterpart of ``fsf --record PATH``: while it
is active, every fsfast filesystem *built* in this process records each call
and each file-handle operation into a JSON-lines workload trace (schema
``TRACE_SCHEMA``). The recorder is a transparent decorator: results, errors
and the requests sent are unchanged. No payload bytes are recorded, and paths
are first-appearance ordinals unless ``keep_paths=True``.

The first filesystem writes ``path``, the n-th (n > 1) ``path.n``. A path
ending in ``.gz`` is written gzip-compressed (its ``path.n`` files too).
Filesystems built before the recording started are not recorded; note that
fsspec caches instances, so create the filesystem inside the block (with
``skip_instance_cache=True`` if an equal one may exist already)::

    import fsfast.tuning

    with fsfast.tuning.record("trace.jsonl.gz") as rec:
        fs = fsfast.S3FileSystem(skip_instance_cache=True)
        fs.cat_file("bucket/key")
    print(rec.files)   # [("trace.jsonl.gz", 1)]
    lines = fsfast.tuning.read_trace("trace.jsonl.gz")

Setting ``FSFAST_RECORD=PATH`` in the environment starts a recording when
``fsfast`` is imported and stops it at interpreter exit (the ``--record``
hook for unmodified programs).
"""

from __future__ import annotations

import atexit
import gzip
import json
import os
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any

from . import _core

__all__ = [
    "TRACE_SCHEMA",
    "Recording",
    "decisions",
    "read_trace",
    "record",
    "recording",
    "start_recording",
    "stop_recording",
]

#: Trace schema version written in each trace's header line.
TRACE_SCHEMA = 1


def decisions(fs: Any) -> list[dict[str, Any]]:
    """The online tuner's recent decisions for ``fs``, oldest first.

    ``fs`` is an fsfast filesystem (or its ``.rust`` object). One dict per
    decision: ``host``, ``seq``, ``at_us`` (microseconds since the host's
    tuner started), ``knob``, ``from``, ``to``, ``reason``, ``stat``,
    ``log_ratio``, ``seed`` and the ``estimators`` at the time. The request
    rate is in milli-requests per second (0 means unlimited). The list is
    empty without a tuner (the default).
    """
    rust = getattr(fs, "rust", fs)
    return list(rust.tuner_decisions())


class Recording:
    """Handle of a ``record()`` block; ``files`` is filled when it ends."""

    def __init__(self, path: str) -> None:
        self.path = path
        #: ``[(file, events), ...]`` written by the recording, in the order the
        #: filesystems were built (set when the recording stops).
        self.files: list[tuple[str, int]] = []

    def __repr__(self) -> str:
        return f"Recording(path={self.path!r}, files={self.files!r})"


def start_recording(path: str | os.PathLike[str], *, keep_paths: bool = False) -> None:
    """Start recording every fsfast filesystem built from now on.

    Raises ``ValueError`` if a recording is already active in this process.
    """
    _core.record_start(os.fspath(path), keep_paths)


def stop_recording() -> list[tuple[str, int]]:
    """Stop the active recording (no-op if none): end and close each trace.

    Returns ``[(file, events), ...]``. Filesystems built during the recording
    stay usable; their later calls are not recorded.
    """
    return [(f, int(n)) for f, n in _core.record_stop()]


def recording() -> bool:
    """Whether a recording is active in this process."""
    return bool(_core.record_active())


@contextmanager
def record(
    path: str | os.PathLike[str], *, keep_paths: bool = False
) -> Iterator[Recording]:
    """Record the fsfast filesystems built inside the block (see module docs)."""
    rec = Recording(os.fspath(path))
    start_recording(path, keep_paths=keep_paths)
    try:
        yield rec
    finally:
        rec.files = stop_recording()


def read_trace(path: str | os.PathLike[str]) -> list[dict[str, Any]]:
    """Parse a trace file (plain or gzip) into its lines, as dicts.

    Each line has a ``"t"`` tag: ``header``, ``ev``, ``size``, ``path`` or
    ``end``.
    """
    p = os.fspath(path)
    with open(p, "rb") as f:
        compressed = f.read(2) == b"\x1f\x8b"  # gzip magic (also `x.gz.2`)
    opener: Any = gzip.open if compressed else open
    with opener(p, "rt", encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def _record_from_env() -> None:
    target = os.environ.get("FSFAST_RECORD", "").strip()
    if not target or recording():
        return
    keep = os.environ.get("FSFAST_RECORD_KEEP_PATHS", "").strip().lower() in {
        "1",
        "true",
        "yes",
        "on",
    }
    start_recording(target, keep_paths=keep)
    atexit.register(stop_recording)
