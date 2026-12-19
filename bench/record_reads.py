"""Record what a program reads through fsfast's files (``stacks.py --record``).

One JSON line per call: ``run`` (0 is the untimed one), ``t`` and ``dur`` in
milliseconds, ``thread``, ``op`` (``open``, ``read``, ``close``), ``file`` (a
number, never used twice), ``path``, ``size``, ``offset``, ``length``. Whole
objects read with ``cat`` are not files and not recorded.

Recording costs time, so a recorded run is never a timed result.
"""

from __future__ import annotations

import itertools
import json
import threading
import time
from pathlib import Path
from typing import Any


class Recorder:
    def __init__(self) -> None:
        self.run = -1
        self.events: list[dict[str, Any]] = []
        self._numbers = itertools.count()
        # Threads that share a file seek and read in turn: the place of a
        # read is the one its own thread asked for last.
        self._local = threading.local()

    def install(self, cls: type) -> None:
        """Record the calls of the file class ``cls``."""
        note, at = self._note, self._at
        init, seek, read, readinto, close = (
            cls.__init__,
            cls.seek,
            cls.read,
            cls.readinto,
            cls.close,
        )

        def new_init(f: Any, fs: Any, path: str, *args: Any, **kwargs: Any) -> None:
            t = time.perf_counter()
            init(f, fs, path, *args, **kwargs)
            f._recorded = next(self._numbers)
            note(f, "open", t)

        def new_seek(f: Any, *args: Any, **kwargs: Any) -> int:
            pos = seek(f, *args, **kwargs)
            at()[f._recorded] = pos
            return pos

        def new_read(f: Any, length: int | None = -1) -> bytes:
            start = at().pop(f._recorded, None)
            start = f.tell() if start is None else start
            t = time.perf_counter()
            data = read(f, length)
            at()[f._recorded] = start + len(data)
            note(f, "read", t, start, len(data))
            return data

        def new_readinto(f: Any, b: Any) -> int:
            start = at().pop(f._recorded, None)
            start = f.tell() if start is None else start
            t = time.perf_counter()
            n = readinto(f, b)
            at()[f._recorded] = start + n
            note(f, "read", t, start, n)
            return n

        def new_close(f: Any) -> None:
            if hasattr(f, "_recorded") and not f.closed:
                note(f, "close", time.perf_counter())
            close(f)

        cls.__init__ = new_init  # type: ignore[misc]
        cls.seek = new_seek  # type: ignore[attr-defined]
        cls.read = new_read  # type: ignore[attr-defined]
        cls.readinto = new_readinto  # type: ignore[attr-defined]
        cls.close = new_close  # type: ignore[attr-defined]

    def _at(self) -> dict[int, int]:
        if not hasattr(self._local, "at"):
            self._local.at = {}
        return self._local.at

    def _note(self, f: Any, op: str, t: float, offset: int = 0, length: int = 0) -> None:
        now = time.perf_counter()
        self.events.append(
            {
                "run": self.run,
                "t": round(t * 1000, 3),
                "dur": round((now - t) * 1000, 3),
                "thread": threading.get_ident(),
                "op": op,
                "file": f._recorded,
                "path": str(f.path),
                "size": getattr(f, "size", None),
                "offset": offset,
                "length": length,
            }
        )

    def save(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(json.dumps(e) + "\n" for e in self.events))
