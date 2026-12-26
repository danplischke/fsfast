"""The three figures of the cache plan's go/no-go (docs/phases/cache-plan.md,
section 10), for one implementation of the caches.

    python bench/cache_baseline.py --impl both

``--impl fsspec`` measures the installed fsspec, ``--impl fsfast`` the classes
of ``fsfast._cached``, and ``--impl both`` the two in one run, alternating for
each figure, which is what the go/no-go takes. Caches that fsfast does not
have yet are left out of its side. The targets are the in-process ones of
``tests/python/cache_harness.py``, so the figures are the client's own cost.
Plain ``open()`` stands beside the warm hit. The go/no-go takes medians of at
least 5 runs of both implementations on a quiet machine.
"""

from __future__ import annotations

import argparse
import os
import statistics
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests" / "python"))


def cold_ms_per_file(harness, root: str, count: int) -> float:
    """``filecache``, ``count`` new 1 KiB files, one at a time."""
    fs = harness.target()
    paths = [f"d/{i}.bin" for i in range(count)]
    fs.store.files.update({p: b"x" * 1024 for p in paths})
    cache = harness.make_cache("filecache", fs, root)
    began = time.perf_counter()
    for path in paths:
        with cache.open(path, "rb") as f:
            f.read()
    return (time.perf_counter() - began) / count * 1000


def warm_us(harness, root: str, kind: str | None, threads: int) -> float:
    """Open and read a cached 4 KiB file; wall time per read. ``kind`` None is
    plain ``open()`` of a local file."""
    reads = 4000
    fs = harness.target()
    fs.store.files["d/a.bin"] = b"x" * 4096
    if kind is None:
        local = os.path.join(root, "plain")
        Path(local).write_bytes(fs.store.files["d/a.bin"])

        def one(_):
            with open(local, "rb") as f:
                f.read()

    else:
        cache = harness.make_cache(kind, fs, root)

        def one(_):
            with cache.open("d/a.bin", "rb") as f:
                f.read()

    one(0)

    def many(count):
        for i in range(count):
            one(i)

    with ThreadPoolExecutor(threads) as pool:
        began = time.perf_counter()
        list(pool.map(many, [reads // threads] * threads))
        return (time.perf_counter() - began) / reads * 1e6


def cat_seconds(harness, root: str) -> float:
    """``cat`` of 100 new paths, ``filecache``, an async target, 10 ms a request."""
    fs = harness.target(harness.AsyncTargetFS, latency=0.01)
    paths = [f"d/{i}.bin" for i in range(100)]
    fs.store.files.update({p: b"x" * 1024 for p in paths})
    cache = harness.make_cache("filecache", fs, root)
    began = time.perf_counter()
    assert len(cache.cat(paths)) == len(paths)
    return time.perf_counter() - began


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument(
        "--impl", choices=("fsspec", "fsfast", "both"), default="fsspec"
    )
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--files", type=int, nargs="+", default=[100, 5000])
    args = parser.parse_args()
    sides = ("fsspec", "fsfast") if args.impl == "both" else (args.impl,)
    os.environ["FSFAST_CACHE_IMPL"] = sides[-1]
    import cache_harness as harness
    import fsspec

    figures = {}
    for count in args.files:
        figures[f"cold filecache, {count} files, ms/file"] = lambda root, count=count: (
            cold_ms_per_file(harness, root, count)
        )
    for threads in (1, 8):
        for kind in (None, "simplecache", "filecache", "blockcache"):
            figures[f"warm 4 KiB, {kind or 'plain open'}, {threads} thr, us"] = (
                lambda root, k=kind, t=threads: warm_us(harness, root, k, t)
            )
    figures["cat 100 new paths, 10 ms/request, s"] = lambda root: cat_seconds(
        harness, root
    )

    print(
        f"impl={args.impl} fsspec={fsspec.__version__} runs={args.runs} "
        f"cpus={os.cpu_count()} load={os.getloadavg() if hasattr(os, 'getloadavg') else '?'}"
    )
    if "fsfast" in sides:
        import fsfast._cached

        if not hasattr(fsfast._cached, "CachingFileSystem"):
            figures = {n: m for n, m in figures.items() if "blockcache" not in n}
    results: dict[tuple[str, str], list[float]] = {}
    for run in range(args.runs):
        for name, measure in figures.items():
            # Who goes first changes with every run.
            for side in sides[:: 1 if run % 2 == 0 else -1]:
                harness.IMPL = side
                harness.reset_accounts()
                with tempfile.TemporaryDirectory() as root:
                    results.setdefault((name, side), []).append(measure(root))
    for name in figures:
        for side in sides:
            values = results[name, side]
            print(
                f"{name:48} {side:6} median {statistics.median(values):9.3f}  "
                f"min {min(values):9.3f}  max {max(values):9.3f}"
            )


if __name__ == "__main__":
    main()
