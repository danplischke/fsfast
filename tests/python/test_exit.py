"""The exit handler that lets pyarrow's threads finish (fsfast._exit).

pyarrow itself is not among the test packages: a module of that name stands
in for it, and a thread that works without the interpreter lock for its own.
"""

from __future__ import annotations

import hashlib
import subprocess
import sys
import threading
import time
import types

import pytest

from fsfast import _exit


def _busy(seconds: float) -> threading.Thread:
    data = bytes(1 << 20)

    def work() -> None:
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            hashlib.sha256(data).digest()  # releases the interpreter lock

    t = threading.Thread(target=work, daemon=True)
    t.start()
    return t


# spec: none
# No pyarrow, nothing to wait for.
def test_costs_nothing_without_pyarrow(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delitem(sys.modules, "pyarrow", raising=False)
    monkeypatch.setattr(_exit.time, "sleep", lambda s: pytest.fail("waited"))
    _exit.wait_for_arrow()


# spec: none
# pyarrow's threads need the interpreter for a moment after the last result.
def test_waits_until_the_threads_are_quiet(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setitem(sys.modules, "pyarrow", types.ModuleType("pyarrow"))
    monkeypatch.setattr(_exit, "LIMIT", 30.0)
    monkeypatch.setattr(_exit, "QUIET", 0.1)  # for busy test machines
    t = _busy(0.3)
    _exit.wait_for_arrow()
    assert not t.is_alive()


# spec: none
# A program's own busy thread must not keep the process from ending.
def test_gives_up_after_the_limit(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setitem(sys.modules, "pyarrow", types.ModuleType("pyarrow"))
    t = _busy(3.0)
    _exit.wait_for_arrow()
    assert t.is_alive()


# spec: none
# The handler runs while other threads can still use the interpreter.
def test_runs_when_the_process_exits() -> None:
    code = """
import sys, threading, time, types
import fsfast
sys.modules["pyarrow"] = types.ModuleType("pyarrow")
fsfast._exit.QUIET = 0.5
fsfast._exit.LIMIT = 5.0
def late():
    threading.main_thread().join()
    print("late", flush=True)
threading.Thread(target=late, daemon=True).start()
"""
    p = subprocess.run(
        [sys.executable, "-c", code], capture_output=True, text=True, timeout=60
    )
    assert (p.returncode, p.stdout.strip()) == (0, "late"), p.stderr
