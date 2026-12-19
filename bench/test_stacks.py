"""Tests of the runner of ``stacks.py`` (no program or service needed).

.venv/bin/python -m pytest bench/test_stacks.py -q
"""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import stacks


class Fake:
    """Counts like fsfast and has nothing to reset."""

    def __init__(self) -> None:
        self.resets = 0

    def reset(self) -> None:
        self.resets += 1

    def counters(self) -> dict[str, int]:
        return {"requests": 7, "bytes_read": 2_000_000}


def test_measure_checks_the_result_and_leaves_out_the_warm_up() -> None:
    fake, calls = Fake(), []

    def program(a: Fake) -> float:
        calls.append(a.resets)
        return 10.0

    got = stacks.measure(fake, program, 10.0, repeat=2)
    assert len(got["times_s"]) == 2 and got["requests"] == 7
    assert calls == [1, 2, 3]  # the caches are emptied before every run
    assert got["peak_rss_mib"] > 1
    with pytest.raises(AssertionError, match="wrong result"):
        stacks.measure(fake, program, 10.1, repeat=1)


def test_merge_keeps_every_time_the_peak_and_errors() -> None:
    a = {"times_s": [1.0], "peak_rss_mib": 50}
    both = stacks.merge(a, {"times_s": [2.0], "peak_rss_mib": 40})
    assert both["times_s"] == [1.0, 2.0] and both["peak_rss_mib"] == 50
    assert stacks.merge(None, a) is a
    for x, y in ((a, {"error": "boom"}), ({"error": "boom"}, a)):
        assert stacks.merge(x, y)["error"] == "boom"


def test_report() -> None:
    mine = {"times_s": [2.0], "requests": 9, "bytes_read": 5_000_000}
    results = {
        "p": {
            "fsfast": mine,
            "fsfast-1s": {"times_s": [0.8], "requests": 2},
            "reference": {"times_s": [4.0]},
            "native": {"times_s": [1.0]},
            "local": {"times_s": [0.5]},
        },
        "q": {"fsfast": mine, "reference": {"times_s": [1.0], "error": "boom"}},
    }
    text = stacks.report(results, stacks.IMPLS)
    # The local disk is the floor, not a competitor, and neither is fsfast.
    assert "| p | 2.000 | 0.800 | 4.000 | 1.000 | 0.500 | native | 0.50x (slower) |" in text
    assert "| p | 1.500 | 9, 2 | 5.0 |" in text
    # An implementation that failed is reported, not beaten.
    assert "| q | 2.000 | n/a | error | n/a | n/a |  |  |" in text
    assert "q, reference: boom" in text


def test_a_process_that_dies_is_an_error() -> None:
    run = stacks.run_child
    assert run([sys.executable, "-c", "print('noise'); print('{\"x\": 1}')"], 30) == {
        "x": 1
    }
    assert "status 3" in run([sys.executable, "-c", "raise SystemExit(3)"], 30)["error"]
    slow = [sys.executable, "-c", "import time; time.sleep(30)"]
    assert "no result" in run(slow, 0.5)["error"]


def test_peak_memory_is_not_the_parents() -> None:
    big = bytearray(300 << 20)
    big[:: 1 << 12] = b"x" * len(big[:: 1 << 12])  # touch every page
    code = "import sys; sys.path.insert(0, sys.argv[1]); import benchcfg; "
    code += "print('{\"x\": %s}' % benchcfg.peak_rss_mib())"
    here = str(Path(__file__).resolve().parent)
    got = stacks.run_child([sys.executable, "-c", code, here], 30)
    assert 1 < got["x"] < 200, got
    assert len(big) > 0


def test_main_writes_the_results_before_the_cleanup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The whole run with a made-up program, and a cleanup that fails."""

    class Fs:
        def mkdir(self, _: str) -> None: ...
        def put(self, *_: str, recursive: bool) -> None: ...
        def invalidate_cache(self) -> None: ...

        def rm(self, *_: str, recursive: bool) -> None:
            raise OSError("not empty")

    import pyworker

    monkeypatch.setattr(pyworker, "make_fs", lambda *_: Fs())
    monkeypatch.setattr(stacks, "make_data", lambda *_: {"k": 1.0})
    monkeypatch.setattr(stacks, "PROGRAMS", {"p": (lambda _: 1.0, "k", {"native"})})
    order = []

    def child(cmd: list[str], _timeout: float) -> dict:
        order.append(cmd[cmd.index("--impl") + 1])
        return {"times_s": [1.0], "peak_rss_mib": 10}

    monkeypatch.setattr(stacks, "run_child", child)
    args = ["--rounds", "2", "--out", str(tmp_path)]
    assert stacks.main(args) == 0
    there = ["fsfast", "fsfast-1s", "reference", "local"]
    assert order == there + there[::-1]
    [md] = tmp_path.glob("*.md")
    assert "| p | 1.000 | 1.000 | 1.000 | n/a | 1.000 | reference | 1.00x |" in md.read_text()
    monkeypatch.setattr(stacks, "run_child", lambda *_: {"error": "boom"})
    assert stacks.main(args) == 1
