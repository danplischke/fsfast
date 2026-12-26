"""The cells of the cache plan's benchmarks (docs/phases/cache-plan.md,
sections 9 and 10) that ``cache_baseline.py`` does not have.

    python bench/cache_bench.py warm large small partial files batch
    python bench/cache_bench.py parquet        # needs the S3 test service

Sides: ``fsfast`` (this tree's caches), ``fsspec`` (the installed one),
``master`` (fsspec's development branch, with ``--master-python`` naming an
interpreter that has it), ``diskcache`` (where a key/value cache can do the
same job; it needs the package) and ``plain`` (no cache). Every measurement is
a fresh process, and who goes first changes with every run. The targets are
the in-process ones of ``tests/python/cache_harness.py`` or local files, so
all figures but ``parquet``'s are the client's own cost; ``parquet`` reads
from the S3 test service on loopback, or under a ``bench/netem`` profile.
"""

from __future__ import annotations

import argparse
import json
import multiprocessing
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests" / "python"))

KINDS = ("simplecache", "filecache", "blockcache")
BIG = 256 * 2**20
BLOCK = 32 * 2**20


def harness(side: str):
    os.environ["FSFAST_CACHE_IMPL"] = (
        "fsfast" if side.startswith("fsfast") else "fsspec"
    )
    import cache_harness

    cache_harness.IMPL = os.environ["FSFAST_CACHE_IMPL"]
    return cache_harness


def files(count: int, size: int = 1024) -> dict[str, bytes]:
    return {f"d/{i}.bin": b"x" * size for i in range(count)}


# -- warm hit -----------------------------------------------------------------


def reader(side: str, kind: str, root: str):
    """A function that opens and reads one cached 4 KiB file."""
    data = b"x" * 4096
    if side == "plain":
        path = os.path.join(root, "plain")
        if not os.path.exists(path):
            Path(path).write_bytes(data)

        def one():
            with open(path, "rb") as f:
                f.read()

    elif side == "diskcache":
        import diskcache

        cache = diskcache.Cache(os.path.join(root, "dc"))
        if "d/a" not in cache:
            cache.set("d/a", data)

        def one():
            cache.get("d/a")

    else:
        h = harness(side)
        fs = h.target()
        fs.store.files["d/a"] = data
        cache = h.make_cache(kind, fs, root)

        def one():
            with cache.open("d/a", "rb") as f:
                f.read()

    one()
    return one


def warm_process(side, kind, root, reads, barrier, out):
    one = reader(side, kind, root)
    barrier.wait()
    began = time.monotonic()
    for _ in range(reads):
        one()
    out.put((began, time.monotonic()))


def cell_warm(side, root, kind, mode, reads=8000):
    one = reader(side, kind, root)
    if mode == "8proc":
        context = multiprocessing.get_context("spawn")
        barrier, out = context.Barrier(8), context.Queue()
        args = (side, kind, root, reads // 4, barrier, out)
        workers = [context.Process(target=warm_process, args=args) for _ in range(8)]
        for worker in workers:
            worker.start()
        times = [out.get(timeout=120) for _ in workers]
        for worker in workers:
            worker.join()
        wall = max(e for _, e in times) - min(b for b, _ in times)
        return {"us/read (wall)": wall / (8 * (reads // 4)) * 1e6}
    threads = int(mode.removesuffix("thr"))

    def many(_):
        for _ in range(reads // threads):
            one()

    with ThreadPoolExecutor(threads) as pool:
        began = time.perf_counter()
        list(pool.map(many, range(threads)))
        return {"us/read (wall)": (time.perf_counter() - began) / reads * 1e6}


# -- 256 MiB ------------------------------------------------------------------


def timed(call) -> float:
    began = time.perf_counter()
    size = call()
    spent = time.perf_counter() - began
    assert size == BIG, size
    return spent


def cell_large(side, root, kind, source):
    with open(source, "rb") as f:  # the source is in the page cache for all
        while f.read(2**22):
            pass
    if hasattr(os, "sync"):
        os.sync()
    if side == "plain":
        copy = os.path.join(root, "copy")

        def miss():
            shutil.copyfile(source, copy)
            with open(copy, "rb") as f:
                return len(f.read())

        def hit():
            with open(copy, "rb") as f:
                return len(f.read())

    elif side == "diskcache":
        import diskcache

        cache = diskcache.Cache(os.path.join(root, "dc"), size_limit=4 * BIG)

        def hit():
            with cache.get("big", read=True) as f:
                return len(f.read())

        def miss():
            with open(source, "rb") as f:
                cache.set("big", f, read=True)
            return hit()

    else:
        import fsspec

        h = harness(side)
        h.cache_class(kind)  # its import is not part of a miss
        fs = fsspec.filesystem("file", skip_instance_cache=True)
        options = {"durable": False} if side.endswith("-nodurable") else {}
        if not side.startswith("fsfast"):
            options = {}

        def read():
            cache = h.make_cache(kind, fs, os.path.join(root, "c"), **options)
            with cache.open(source, "rb") as f:
                return len(f.read())

        miss = hit = read
    return {"miss s": timed(miss), "hit s": timed(hit)}


# -- small files --------------------------------------------------------------


def cell_small(side, root, kind, count, latency, batch=False):
    content = files(count)
    paths = list(content)
    if side == "diskcache":
        import diskcache

        h = harness("fsspec")
        cache = diskcache.Cache(os.path.join(root, "dc"))
        if latency:
            fs = h.target(h.AsyncTargetFS, latency=latency)
        else:
            fs = h.target()
        fs.store.files.update(content)
        began = time.perf_counter()
        for path in paths:
            value = cache.get(path)
            if value is None:
                cache.set(path, fs.cat_file(path))
                value = cache.get(path)
            assert len(value) == 1024
    else:
        h = harness(side)
        if latency:
            fs = h.target(h.AsyncTargetFS, latency=latency)
        else:
            fs = h.target()
        fs.store.files.update(content)
        options = {"durable": False} if side.endswith("-nodurable") else {}
        cache = h.make_cache(kind, fs, root, **options)
        began = time.perf_counter()
        if batch:
            got = cache.cat(paths)
            assert len(got) == count and all(len(v) == 1024 for v in got.values())
        else:
            for path in paths:
                with cache.open(path, "rb") as f:
                    assert len(f.read()) == 1024
    return {"ms/file": (time.perf_counter() - began) / count * 1000}


# -- partial blockcache open --------------------------------------------------


def fill_index(side, cache, root, count):
    """``count`` further entries beside the real one, as fsspec or the store
    would have written them."""
    if side.startswith("fsfast"):
        from fsfast import _cache_store as store

        folder = os.path.join(root, ".fsfast", "entries")
        real = store._read_record(cache._store._record_path(cache.hash_name("d/big")))
        for i in range(count):
            path = f"d/other-{i}"
            record = replace(real, path=path)
            with open(
                os.path.join(folder, store.data_name(real.identity, path)), "wb"
            ) as f:
                f.write(store.encode_record(record))
    else:
        index = os.path.join(root, "cache")
        with open(index, "rb") as f:
            value = json.load(f)
        real = value["d/big"]
        for i in range(count):
            path = f"d/other-{i}"
            value[path] = {**real, "original": path, "fn": f"{i:064x}"}
        with open(index, "w") as f:
            json.dump(value, f)


def cell_partial(side, root, count):
    h = harness(side)
    fs = h.target()
    fs.store.files["d/big"] = bytes(3 * BLOCK)

    def make():
        return h.make_cache("blockcache", fs, root)

    def open_and_read(cache):
        with cache.open("d/big", "rb", block_size=BLOCK) as f:
            assert f.read(1) == b"\0"

    cache = make()
    open_and_read(cache)
    fill_index(side, cache, root, count)
    fs.store.log.clear()
    began = time.perf_counter()
    cache = make()
    open_and_read(cache)
    first = time.perf_counter() - began
    began = time.perf_counter()
    open_and_read(cache)
    second = time.perf_counter() - began
    assert not fs.store.data_requests(), "the block was fetched again"
    return {"new instance + open ms": first * 1000, "next open ms": second * 1000}


# -- parquet over S3 ----------------------------------------------------------


def s3_options() -> dict:
    return {
        "key": os.environ["FSFAST_TEST_S3_KEY"],
        "secret": os.environ["FSFAST_TEST_S3_SECRET"],
        "endpoint_url": os.environ["FSFAST_TEST_S3_ENDPOINT"],
        "skip_instance_cache": True,
    }


def s3_filesystem(which: str):
    if which == "fsfast":
        import fsfast

        return fsfast.S3FileSystem(**s3_options())
    import s3fs

    return s3fs.S3FileSystem(**s3_options())


def write_parquet(url: str) -> None:
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq

    random = np.random.default_rng(0)
    table = pa.table({f"c{i}": random.random(4_000_000) for i in range(8)})
    with s3_filesystem("s3fs").open(url, "wb") as f:
        pq.write_table(table, f, row_group_size=500_000, compression="none")


def cell_parquet(side, root, url):
    """``side`` is ``<cache>/<filesystem>``; ``none`` reads without a cache."""
    import pyarrow.parquet as pq

    which, backend = side.split("/")
    fs = s3_filesystem(backend)
    if which != "none":
        harness(which).cache_class("blockcache")  # imported before the clock

    def open_file():
        if which == "none":
            return fs.open(url, "rb")
        h = harness(which)
        options = {"durable": False} if which.endswith("-nodurable") else {}
        cache = h.make_cache("blockcache", fs, root, **options)
        return cache.open(url, "rb", block_size=BLOCK)

    def read(groups) -> float:
        began = time.perf_counter()
        with open_file() as f:
            table = pq.ParquetFile(f).read_row_groups(groups, columns=["c1", "c5"])
        spent = time.perf_counter() - began
        assert table.num_rows == 500_000 * len(groups)
        return spent

    fs.info(url)  # a connection
    out = {}
    out["cold, 1 row group s"] = read([3])
    out["warm, 1 row group s"] = read([3])
    out["then all 8 groups s"] = read(list(range(8)))
    out["warm, all 8 groups s"] = read(list(range(8)))
    return out


# -- driver -------------------------------------------------------------------


def worker(spec: str) -> None:
    side, cell, args = json.loads(spec)
    with tempfile.TemporaryDirectory(dir=args.pop("dir")) as root:
        out = globals()[f"cell_{cell}"](side, root, **args)
    print("RESULT " + json.dumps(out))


def measure(options, name: str, cell: str, sides: list[str], **args) -> None:
    sides = [s for s in sides if options.master_python or not s.startswith("master")]
    results: dict[tuple[str, str], list[float]] = {}
    failed: dict[str, str] = {}
    for run in range(options.runs):
        for side in sides[:: 1 if run % 2 == 0 else -1]:
            if side in failed:
                continue
            python = sys.executable
            if side.startswith("master"):
                python = options.master_python
            spec = json.dumps([side, cell, {**args, "dir": options.dir}])
            try:
                done = subprocess.run(
                    [python, str(Path(__file__).resolve()), "--worker", spec],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=options.timeout,
                )
            except subprocess.TimeoutExpired:
                failed[side] = f"over {options.timeout} s"
                continue
            lines = [x for x in done.stdout.splitlines() if x.startswith("RESULT ")]
            if done.returncode or not lines:
                failed[side] = (done.stderr.strip().splitlines() or ["?"])[-1][:200]
                continue
            for key, value in json.loads(lines[0][7:]).items():
                results.setdefault((key, side), []).append(value)
    for key in dict.fromkeys(k for k, _ in results):
        for side in sides:
            values = results.get((key, side))
            if values:
                print(
                    f"{name:34} {key:24} {side:16} median "
                    f"{statistics.median(values):10.3f}  min {min(values):10.3f}  "
                    f"max {max(values):10.3f}  n={len(values)}",
                    flush=True,
                )
    for side, why in failed.items():
        print(f"{name:34} {side:16} failed: {why}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    cells = (
        "warm",
        "large",
        "small",
        "files",
        "batch",
        "durable",
        "partial",
        "parquet",
    )
    parser.add_argument("cells", nargs="*", choices=[[], *cells])
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--kinds", nargs="+", choices=KINDS, default=list(KINDS))
    parser.add_argument("--master-python")
    parser.add_argument("--dir", default=tempfile.gettempdir())
    parser.add_argument("--timeout", type=float, default=900)
    parser.add_argument("--worker", help=argparse.SUPPRESS)
    options = parser.parse_args()
    if options.worker:
        worker(options.worker)
        return
    import fsspec

    load = os.getloadavg() if hasattr(os, "getloadavg") else "?"
    print(
        f"fsspec={fsspec.__version__} python={platform.python_version()} "
        f"cpus={os.cpu_count()} load={load} runs={options.runs}"
    )
    peers = ["fsfast", "fsspec", "master"]
    for cell in options.cells:
        if cell == "warm":
            for mode in ("1thr", "8thr", "8proc"):
                measure(
                    options, f"warm plain {mode}", cell, ["plain"], kind="", mode=mode
                )
                for kind in options.kinds:
                    sides = peers + (["diskcache"] if kind == "simplecache" else [])
                    name = f"warm {kind} {mode}"
                    measure(options, name, cell, sides, kind=kind, mode=mode)
        elif cell == "large":
            source = os.path.join(options.dir, f"source-{uuid.uuid4().hex}")
            with open(source, "wb") as f:
                f.writelines(os.urandom(2**22) for _ in range(BIG // 2**22))
            try:
                for kind in [k for k in options.kinds if k != "blockcache"]:
                    sides = ["fsfast", "fsfast-nodurable", "fsspec", "master"]
                    if kind == "simplecache":
                        sides += ["diskcache", "plain"]
                    name = f"256 MiB {kind}"
                    measure(options, name, cell, sides, kind=kind, source=source)
            finally:
                os.unlink(source)
        elif cell == "small":
            for latency in (0.01, 0.0):
                for kind in options.kinds:
                    sides = peers + (["diskcache"] if kind == "simplecache" else [])
                    name = f"1000 new {kind} {latency * 1000:.0f}ms"
                    args = {"kind": kind, "count": 1000, "latency": latency}
                    measure(options, name, cell, sides, **args)
        elif cell in ("files", "batch"):
            batch = cell == "batch"
            for kind in options.kinds:
                sides = peers + (
                    ["diskcache"] if kind == "simplecache" and not batch else []
                )
                name = f"5000 cold {kind} {'batch' if batch else 'loop'}"
                args = {"kind": kind, "count": 5000, "latency": 0.0}
                measure(options, name, "small", sides, batch=batch, **args)
        elif cell == "durable":
            sides = ["fsfast", "fsfast-nodurable"]
            for kind in options.kinds:
                for count, latency, batch in (
                    (1000, 0.01, False),
                    (1000, 0.0, False),
                    (5000, 0.0, True),
                ):
                    how = "batch" if batch else f"{latency * 1000:.0f}ms"
                    args = {"kind": kind, "count": count, "latency": latency}
                    name = f"{count} new {kind} {how}"
                    measure(options, name, "small", sides, batch=batch, **args)
        elif cell == "partial":
            name = "partial open, 100k entries"
            measure(options, name, cell, peers, count=100_000)
        elif cell == "parquet":
            bucket = f"cachebench-{uuid.uuid4().hex[:12]}"
            url = f"{bucket}/t.parquet"
            fs = s3_filesystem("s3fs")
            fs.mkdir(bucket)
            try:
                write_parquet(url)
                sides = [
                    "fsfast/fsfast",
                    "fsfast/s3fs",
                    "fsfast-nodurable/s3fs",
                    "fsspec/s3fs",
                    "master/s3fs",
                    "none/fsfast",
                    "none/s3fs",
                ]
                measure(options, "parquet 256 MB, 32 MiB blocks", cell, sides, url=url)
            finally:
                fs.rm(bucket, recursive=True)


if __name__ == "__main__":
    main()
