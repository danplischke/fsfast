#!/usr/bin/env python3
"""Real programs on top of a filesystem: pandas, pyarrow, DuckDB, dask, xarray.

``run.py`` times single operations. This times what users run, because a
program decides itself how it reads: many small reads one after another hide
a fast engine. Each program runs on

* ``fsfast`` and ``reference`` (the fsspec implementation it replaces), both
  with their defaults (fsfast reuses a file's details for one second),
* ``native``: the program's own reader for S3 (pyarrow's C++ filesystem,
  DuckDB's httpfs, zarr's obstore store),
* ``local``: the same files on the local disk. That is the part of the time
  no filesystem can save; what a run takes on top of it is storage.

Every (implementation, program) pair gets its own process, so the peak memory
belongs to it. The implementations take turns (``--rounds``). Each program
returns a sum that is compared with the one computed when the data was made.

    python bench/stacks.py --target s3 --scale default --rounds 3 --out DIR

``--record DIR`` writes down what each program reads (``record_reads.py``)
instead of timing it.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
from collections.abc import Callable
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from benchcfg import peak_rss_mib, real_root, storage_options

IMPLS = ["fsfast", "reference", "native", "local"]
URL_SCHEME = {"s3": "s3", "gcs": "gs", "azure": "abfs"}

#: rows and row-group size of the wide file, rows per file of the partitioned
#: data set, edge and depth of the cube, rows per day of the mixed file.
SCALES: dict[str, dict[str, int]] = {
    "tiny": {"rows": 20_000, "group": 5_000, "part_rows": 500, "edge": 128, "depth": 8, "day": 1_000},
    # About 170 MB wide, 48 files of 2.5 MB, a cube of 1024 chunks of 128 KiB,
    # about 100 MB mixed.
    "default": {
        "rows": 1_000_000,
        "group": 100_000,
        "part_rows": 15_000,
        "edge": 1024,
        "depth": 32,
        "day": 50_000,
    },
}
COLUMNS = [f"c{i:02d}" for i in range(20)]
YEARS, MONTHS = (2021, 2022, 2023, 2024), range(1, 13)
CHUNK = (64, 64, 8)
#: The mixed file has one row group per day; the query wants some of them.
DAYS, WANTED = 24, [0, 1, 4, 5, 9, 10, 11, 15, 18, 22]


# ---------------------------------------------------------------------------
# data


def make_data(root: Path, scale: dict[str, int]) -> dict[str, float]:
    """Write the data sets below ``root``; returns the expected sums."""
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq
    import xarray as xr

    rng = np.random.default_rng(0x5EED)

    def table(rows: int) -> Any:
        cols = {c: rng.random(rows) for c in COLUMNS}
        return pa.table({"id": np.arange(rows), **cols})

    expected: dict[str, float] = {}
    wide = table(scale["rows"])
    pq.write_table(wide, root / "wide.parquet", row_group_size=scale["group"])
    expected["two_columns"] = float(
        wide["c00"].to_numpy().sum() + wide["c07"].to_numpy().sum()
    )
    expected["all_columns"] = float(sum(wide[c].to_numpy().sum() for c in COLUMNS))
    march = total = 0.0
    for year in YEARS:
        for month in MONTHS:
            d = root / "parts" / f"year={year}" / f"month={month}"
            d.mkdir(parents=True)
            part = table(scale["part_rows"])
            pq.write_table(part, d / "part-0.parquet")
            s = float(part["c00"].to_numpy().sum())
            total += s
            march += s if month == 3 else 0.0
    expected["march"], expected["parts"] = march, total
    expected["mixed"] = make_mixed(root / "mixed.parquet", scale["day"])
    cube = rng.random((scale["edge"], scale["edge"], scale["depth"]), dtype="float32")
    xr.Dataset({"v": (("y", "x", "t"), cube)}).to_zarr(
        root / "cube.zarr",
        zarr_format=3,
        consolidated=True,
        encoding={"v": {"chunks": CHUNK}},
    )
    expected["cube"] = float(cube.sum(dtype="float64"))
    return expected


def make_mixed(path: Path, rows: int) -> float:
    """A table like those people have, where nothing repeats at the same
    distance: days with few and many rows, and columns of numbers, categories,
    text and gaps. Returns the sum :func:`pandas_mixed` expects."""
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq

    rng = np.random.default_rng(0xDA7A)
    total, writer = 0.0, None
    for day in range(DAYS):
        n = int(rows * rng.uniform(0.4, 1.8))
        letters = rng.integers(97, 123, size=(n, 60), dtype="uint8")
        text = letters.tobytes().decode()
        ends = rng.integers(0, 60, size=n)
        amount, score = rng.gamma(2.0, 50.0, n).round(2), rng.random(n)
        table = pa.table(
            {
                "day": np.full(n, day, dtype="int32"),
                "kind": rng.choice(["view", "click", "order"], n, p=[0.9, 0.09, 0.01]),
                "note": [text[60 * i : 60 * i + e] for i, e in enumerate(ends)],
                "amount": amount,
                "gaps": pa.array(rng.random(n), mask=rng.random(n) < 0.95),
                "user": rng.integers(0, 50_000, n),
                "extra": rng.random(n),
                "score": score,
            }
        )
        writer = writer or pq.ParquetWriter(path, table.schema)
        writer.write_table(table, row_group_size=n)
        if day in WANTED:
            total += float(amount.sum() + score.sum())
    assert writer is not None
    writer.close()
    return total


# ---------------------------------------------------------------------------
# implementations


class Access:
    """How one implementation reaches the data. ``base`` is ``bucket/prefix``
    on a service and a directory for ``local``."""

    def __init__(self, impl: str, target: str, base: str) -> None:
        self.impl, self.target, self.base = impl, target, base
        self.opts = {} if impl == "local" else storage_options(target)
        self.fs: Any = None
        # Opened by the untimed first run and kept, like ``fs``: what is
        # timed is the program, not the setup of its client.
        self.con: Any = None
        self.store: Any = None
        if impl == "fsfast":
            import fsfast

            fsfast.install()
            if os.environ.get("FSFAST_UNLOCKED"):
                import fsfast_arrow

                fsfast_arrow.install()
        if impl in ("fsfast", "reference"):
            self.fs = self.make_fs()
        elif impl == "native" and target != "s3":
            raise SystemExit("native readers are set up for s3 only")

    def make_fs(self, **more: Any) -> Any:
        from pyworker import make_fs

        if self.impl == "fsfast":
            # The default, which make_fs turns off.
            more = {"info_expiry_time": 1, **more}
        return make_fs(self.target, self.impl, more)

    def arrow_fs(self) -> Any:
        """The filesystem for pandas and pyarrow."""
        if self.impl == "native" and self.fs is None:
            self.fs = self.arrow_s3()
        return self.fs

    def arrow_s3(self) -> Any:
        from pyarrow.fs import S3FileSystem

        if real_root("s3"):
            return S3FileSystem(region=self.region())
        return S3FileSystem(
            access_key=self.opts["key"],
            secret_key=self.opts["secret"],
            endpoint_override=self.opts["endpoint_url"],
            region="us-east-1",
        )

    def region(self) -> str | None:
        return (self.opts.get("client_kwargs") or {}).get("region_name")

    def path(self, rel: str) -> str:
        return f"{self.base}/{rel}"

    def url(self, rel: str) -> str:
        if self.impl == "local":
            return self.path(rel)
        return f"{URL_SCHEME[self.target]}://{self.path(rel)}"

    def duckdb(self) -> Any:
        import duckdb

        if self.con is not None:
            return self.con
        con = self.con = duckdb.connect()
        # Otherwise every run after the first reads from memory.
        con.execute("SET enable_external_file_cache = false")
        if self.impl in ("fsfast", "reference"):
            con.register_filesystem(self.fs)
        elif self.impl == "native":
            con.execute("INSTALL httpfs; LOAD httpfs")
            if real_root("s3"):
                con.execute("INSTALL aws; LOAD aws")
                region = f", REGION '{self.region()}'" if self.region() else ""
                con.execute(
                    f"CREATE SECRET (TYPE s3, PROVIDER credential_chain{region})"
                )
            else:
                host = self.opts["endpoint_url"].split("://", 1)[1]
                con.execute(
                    f"CREATE SECRET (TYPE s3, KEY_ID '{self.opts['key']}', "
                    f"SECRET '{self.opts['secret']}', ENDPOINT '{host}', "
                    "URL_STYLE 'path', USE_SSL false, REGION 'us-east-1')"
                )
        return con

    def zarr_store(self, rel: str) -> Any:
        if self.store is None:
            self.store = self.open_zarr_store(rel)
        return self.store

    def open_zarr_store(self, rel: str) -> Any:
        from zarr import storage

        if self.impl == "local":
            return storage.LocalStore(self.path(rel), read_only=True)
        if self.impl == "native":
            from competitors import obstore_store

            bucket, _, prefix = self.path(rel).partition("/")
            real = bool(real_root("s3"))
            store = obstore_store("s3", bucket, self.opts, real, prefix=prefix)
            return storage.ObjectStore(store, read_only=True)
        # zarr drives the filesystem from its own event loop.
        self.fs = self.make_fs(asynchronous=True)
        return storage.FsspecStore(self.fs, read_only=True, path=self.path(rel))

    def reset(self) -> None:
        if hasattr(self.fs, "invalidate_cache"):
            self.fs.invalidate_cache()
        if hasattr(self.fs, "reset_stats"):
            self.fs.reset_stats()

    def counters(self) -> dict[str, Any]:
        """fsfast's requests on the wire and bytes received."""
        if not hasattr(self.fs, "stats"):
            return {}
        s = self.fs.stats()
        return {k: s[k] for k in ("requests", "bytes_read") if k in s}


# ---------------------------------------------------------------------------
# programs


def pandas_two_columns(a: Access) -> float:
    import pandas as pd

    df = pd.read_parquet(
        a.path("wide.parquet"), columns=["c00", "c07"], filesystem=a.arrow_fs()
    )
    return float(df["c00"].sum() + df["c07"].sum())


def pandas_all_columns(a: Access) -> float:
    import pandas as pd

    df = pd.read_parquet(a.path("wide.parquet"), filesystem=a.arrow_fs())
    return float(df[COLUMNS].sum().sum())


def pandas_mixed(a: Access) -> float:
    import pandas as pd

    df = pd.read_parquet(
        a.path("mixed.parquet"),
        columns=["kind", "amount", "score"],
        filters=[("day", "in", WANTED)],
        filesystem=a.arrow_fs(),
    )
    return float(df["amount"].sum() + df["score"].sum())


def arrow_dataset(a: Access) -> float:
    import pyarrow.compute as pc
    import pyarrow.dataset as ds

    data = ds.dataset(
        a.path("parts"), filesystem=a.arrow_fs(), format="parquet", partitioning="hive"
    )
    table = data.to_table(columns=["c00"], filter=ds.field("month") == 3)
    return float(pc.sum(table["c00"]).as_py())


def duckdb_query(a: Access) -> float:
    sql = f"SELECT sum(c00) + sum(c07) FROM read_parquet('{a.url('wide.parquet')}')"
    return float(a.duckdb().execute(sql).fetchone()[0])


def dask_pipeline(a: Access) -> float:
    """Reads all parts, adds a column and writes the result."""
    import dask
    import dask.dataframe as dd
    import fsspec

    opts = {} if a.impl == "local" else {"storage_options": a.opts}
    if a.fs is not None:
        # dask finds the filesystem by its URL: count on that instance.
        a.fs = fsspec.filesystem(URL_SCHEME[a.target], **a.opts)
    out = a.url(f"out-{os.getpid()}-{time.monotonic_ns()}")
    with dask.config.set(scheduler="threads"):
        df = dd.read_parquet(a.url("parts"), **opts)
        df = df.assign(double=df["c00"] * 2)
        df.to_parquet(out, write_index=False, **opts)
        # The check reads what was written; it is part of the pipeline.
        return (
            float(
                dd.read_parquet(out, columns=["double"], **opts)["double"]
                .sum()
                .compute()
            )
            / 2
        )


def xarray_zarr(a: Access) -> float:
    import xarray as xr

    data = xr.open_zarr(a.zarr_store("cube.zarr"), consolidated=True, chunks=None)
    return float(data["v"].values.sum(dtype="float64"))


#: name -> (function, key of the expected sum, implementations without it)
PROGRAMS: dict[str, tuple[Callable[[Access], float], str, set[str]]] = {
    "pandas, 2 of 20 columns": (pandas_two_columns, "two_columns", set()),
    "pandas, all columns": (pandas_all_columns, "all_columns", set()),
    "pandas, some days of a mixed table": (pandas_mixed, "mixed", set()),
    "pyarrow dataset, filtered": (arrow_dataset, "march", set()),
    "DuckDB query": (duckdb_query, "two_columns", set()),
    # dask writes through fsspec only.
    "dask read and write": (dask_pipeline, "parts", {"native"}),
    "xarray + zarr, 1 cube": (xarray_zarr, "cube", set()),
}


def measure(a: Any, fn: Callable[[Any], float], expected: float, repeat: int) -> dict:
    """One untimed and ``repeat`` timed runs, each with empty caches."""
    times, counters = [], {}
    for it in range(1 + repeat):
        a.reset()
        t0 = time.perf_counter()
        got = fn(a)
        t = time.perf_counter() - t0
        if abs(got - expected) > 1e-6 * abs(expected):
            raise AssertionError(f"wrong result: {got} instead of {expected}")
        counters = a.counters()
        if it:
            times.append(round(t, 6))
    peak = peak_rss_mib()
    return {"times_s": times, "peak_rss_mib": peak, **counters}


# ---------------------------------------------------------------------------
# running and reporting


def child(a: argparse.Namespace) -> int:
    name, spec = a.program, json.loads(a.child)
    fn, key, _ = PROGRAMS[name]
    try:
        access = Access(a.impl, a.target, spec["base"])
        if a.record:
            return record(access, fn, spec["expected"][key], a)
        doc = measure(access, fn, spec["expected"][key], a.repeat)
    except Exception as e:  # noqa: BLE001 - recorded, the others still run
        doc = {"error": f"{type(e).__name__}: {e}"[:1000]}
        traceback.print_exc()
    print(json.dumps(doc))
    return 0


def record(access: Access, fn: Any, expected: float, a: argparse.Namespace) -> int:
    """Run the program as :func:`measure` does and save what it read."""
    from fsfast._file import FsfastFile
    from record_reads import Recorder

    recorder = Recorder()
    recorder.install(FsfastFile)
    reset = access.reset

    def next_run() -> None:
        recorder.run += 1
        reset()

    access.reset = next_run  # type: ignore[method-assign]
    doc = measure(access, fn, expected, a.repeat)
    name = "".join(c if c.isalnum() else "-" for c in a.program)
    recorder.save(a.record / f"reads-{a.target}-{name}.jsonl")
    print(json.dumps(doc))
    return 0


def run_child(cmd: list[str], timeout: float) -> dict[str, Any]:
    try:
        p = subprocess.run(
            cmd, stdout=subprocess.PIPE, text=True, timeout=timeout, check=False
        )
        return json.loads(p.stdout.strip().splitlines()[-1])
    except subprocess.TimeoutExpired:
        return {"error": f"no result after {timeout:g} s"}
    except (IndexError, ValueError):
        return {"error": f"the process ended with status {p.returncode}"}


def merge(old: dict[str, Any] | None, new: dict[str, Any]) -> dict[str, Any]:
    """Two rounds of one pair: pooled times, the highest peak, any error."""
    if old is None:
        return new
    out = {**old, **new, "times_s": old.get("times_s", []) + new.get("times_s", [])}
    out["peak_rss_mib"] = max(d.get("peak_rss_mib", 0) for d in (old, new))
    return out


def report(results: dict[str, dict[str, dict[str, Any]]], impls: list[str]) -> str:
    """Markdown: median seconds, then what fsfast's time is made of."""

    def med(program: str, impl: str) -> float | None:
        r = results[program].get(impl, {})
        times = r.get("times_s")
        return statistics.median(times) if times and not r.get("error") else None

    def cell(program: str, impl: str) -> str:
        if impl not in results[program]:
            return "n/a"
        m = med(program, impl)
        return "error" if m is None else f"{m:.3f}"

    lines = [
        "Median seconds (lower is better). `local` reads the same files from disk.\n",
        "| program | " + " | ".join(impls) + " | fastest other | fsfast is |",
        "|---|" + "---|" * (len(impls) + 2),
    ]
    for p in results:
        others = {
            i: m
            for i in impls
            if i not in ("fsfast", "local") and (m := med(p, i)) is not None
        }
        mine, best, verdict = med(p, "fsfast"), "", ""
        if others:
            best = min(others, key=lambda i: others[i])
            if mine:
                ratio = others[best] / mine
                verdict = f"{ratio:.2f}x" + (" (slower)" if ratio < 1 else "")
        cells = " | ".join(cell(p, i) for i in impls)
        lines.append(f"| {p} | {cells} | {best} | {verdict} |")
    lines += [
        (
            "\nStorage is fsfast's time on top of `local`. Requests and bytes are those "
            "of one run; peak memory includes the program itself.\n"
        ),
        "| program | storage s | requests | MB received | peak MiB: "
        + ", ".join(impls)
        + " |",
        "|---|---|---|---|---|",
    ]
    for p in results:
        r = results[p].get("fsfast", {})
        mine, floor = med(p, "fsfast"), med(p, "local")
        extra = f"{mine - floor:.3f}" if mine and floor else ""
        mb = f"{r['bytes_read'] / 1e6:.1f}" if "bytes_read" in r else ""
        peaks = ", ".join(
            f"{results[p].get(i, {}).get('peak_rss_mib', 0):.0f}" for i in impls
        )
        lines.append(f"| {p} | {extra} | {r.get('requests', '')} | {mb} | {peaks} |")
    for p, by in results.items():
        for i, r in by.items():
            if r.get("error"):
                lines.append(f"\n{p}, {i}: {r['error']}")
    return "\n".join(lines) + "\n"


def write_results(
    a: argparse.Namespace,
    stamp: str,
    impls: list[str],
    results: dict[str, dict[str, dict[str, Any]]],
) -> None:
    sys.path.insert(0, str(HERE / "netem"))
    import netem
    from run import machine, py_versions, redact

    net = netem.current_profile()
    meta = {
        "created_at": stamp,
        "target": a.target,
        "scale": {a.scale: SCALES[a.scale]},
        "rounds": a.rounds,
        "repeat": a.repeat,
        "net_profile": net,
        "machine": machine(),
        "versions": py_versions(sys.executable),
        "real_service": bool(real_root(a.target)),
    }
    title = f"### Programs on {a.target}"
    if net:
        title += f", {net['profile']['name']} (delay by {net.get('backend')})"
    text = redact(f"{title}\n\n{report(results, impls)}")
    a.out.mkdir(parents=True, exist_ok=True)
    stem = a.out / f"programs-{stamp}-{a.target}"
    doc = json.dumps({"meta": meta, "results": results}, indent=1)
    stem.with_suffix(".json").write_text(redact(doc) + "\n")
    stem.with_suffix(".md").write_text(text)
    print(text)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--target", choices=sorted(URL_SCHEME), default="s3")
    ap.add_argument("--scale", choices=sorted(SCALES), default="tiny")
    ap.add_argument("--impls", default=",".join(IMPLS))
    ap.add_argument("--rounds", type=int, default=3)
    ap.add_argument("--repeat", type=int, default=2, help="timed runs per round")
    ap.add_argument("--timeout", type=float, default=600, help="seconds per process")
    ap.add_argument("--out", type=Path, default=HERE / "results" / "raw")
    ap.add_argument(
        "--programs", default="", help="only those whose name contains this"
    )
    ap.add_argument("--record", type=Path, help="record fsfast's reads in this folder")
    ap.add_argument("--child", help=argparse.SUPPRESS)
    ap.add_argument("--impl", choices=IMPLS, help=argparse.SUPPRESS)
    ap.add_argument("--program", help=argparse.SUPPRESS)
    a = ap.parse_args(argv)
    if a.child:
        return child(a)

    from run import redact

    impls = [i for i in a.impls.split(",") if i != "native" or a.target == "s3"]
    if a.record:
        impls, a.rounds = ["fsfast"], 1
    programs = {p: v for p, v in PROGRAMS.items() if a.programs in p}
    if not programs:
        ap.error(f"no program has {a.programs!r} in its name")
    if bad := sorted(set(impls) - set(IMPLS)):
        ap.error(f"unknown implementation(s) {bad}")
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    name = f"fsbench-{stamp.lower()}-{os.getpid()}-programs"
    root = real_root(a.target)
    base = f"{root}/{name}" if root else name
    work = Path(tempfile.mkdtemp(prefix="fsbench-programs-"))
    results: dict[str, dict[str, dict[str, Any]]] = {}
    from pyworker import make_fs

    fs = make_fs(a.target, "reference")
    created = False
    try:
        data = work / "data"
        data.mkdir()
        expected = make_data(data, SCALES[a.scale])
        if not root:
            fs.mkdir(base)
        created = True
        fs.put(f"{data}/", f"{base}/", recursive=True)
        for r in range(a.rounds):
            for program, (_, _, without) in programs.items():
                todo = [i for i in impls if i not in without]
                for impl in todo if r % 2 == 0 else todo[::-1]:
                    where = str(data) if impl == "local" else base
                    spec = json.dumps({"base": where, "expected": expected})
                    cmd = [sys.executable, __file__, "--target", a.target]
                    cmd += ["--impl", impl, "--program", program, "--child", spec]
                    if a.record:
                        cmd += ["--record", str(a.record.resolve())]
                    got = run_child([*cmd, "--repeat", str(a.repeat)], a.timeout)
                    print(
                        f"round {r + 1}, {program}, {impl}: "
                        f"{got.get('error') or got['times_s']}",
                        file=sys.stderr,
                        flush=True,
                    )
                    by = results.setdefault(program, {})
                    by[impl] = merge(by.get(impl), got)
        # Written before the cleanup, which may fail.
        if not a.record:
            write_results(a, stamp, impls, results)
    finally:
        if created:
            try:
                fs.invalidate_cache()
                fs.rm(base, recursive=True)
            except Exception as e:  # noqa: BLE001 - the results are safe
                print(f"removing {redact(base)} failed: {e}", file=sys.stderr)
        shutil.rmtree(work, ignore_errors=True)
    # Any error: a competitor that does not run is a comparison that is missing.
    return int(any(r.get("error") for by in results.values() for r in by.values()))


if __name__ == "__main__":
    sys.exit(main())
