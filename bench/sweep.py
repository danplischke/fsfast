#!/usr/bin/env python3
"""Static knob sweeps for the autotuner baseline (docs/PLAN.md §9.1,
"Benchmark sweep infrastructure"; design and statistics in
docs/autotune/sweep.md).

A sweep is a grid of at most 3 knobs per cell on a coarse sqrt(2) ladder,
run for each (network profile, workload) cell. A knob is only swept in the
cells of the workloads it can act on (``KNOB_ACTS``; ``--all-knobs`` turns
that off). Every cell also runs the **default** configuration (no knob
set) and, unless ``--no-aa``, an A/A control (the default again, as a
separate config) that measures the null noise used to calibrate the tuner's
deadband and sample counts.

Rounds are interleaved and come in **blocks** of two: the first round of a
block runs the configs in a seeded random order, the second in the mirror
order, and every timed round starts with one untimed pad iteration. The
analysis unit is the block (its two log ratios averaged), so a linear drift
cancels and slot effects are randomised. A pilot of ``--pilot`` rounds
measures the per-block variance; the cell then gets enough blocks for
``--power`` against the ``--margin`` at ``--plan-ratio`` (planned from an
upper confidence limit of the pilot sd) and for the ``--target-pct`` CI
half-width, capped by ``--max-rounds`` and the time budget. Caps and missed
targets are reported, never silent. CPU pressure is recorded per round.

Per config the document has the one-sided paired test of throughput
config / default (``bench/sweepstats.py``) with and without the Bonferroni
adjustment for the grid, request counts by price class (get / put / list /
free), bytes fetched vs the distinct bytes asked for (amplification, bytes
wasted), link utilisation, CPU per unit of work and the TTFB that shows the
network profile was in effect. ``--candidate CONFIG`` adds the
pre-specified cross-cell verdict (A0c: lower bound >= margin in every cell).

Examples::

    eval "$(scripts/test-services.sh env)"; export NO_PROXY=127.0.0.1,localhost
    # what would run, and how long it would take (nothing is started):
    python bench/sweep.py --target s3 -w W1r,W3 --knob request_size=4M:16M --plan
    # S3 at 20 and 80 ms RTT (toxiproxy; root), 60 min budget:
    python bench/sweep.py --target s3 -w W1r,W2 --profiles rtt20-1g,rtt80-100m \\
        --knob request_size=4M:32M
    # confirm one candidate chosen from an earlier, exploratory sweep:
    python bench/sweep.py --target s3 -w W1r,W3 --profiles rtt20-1g,rtt80-100m \\
        --knob cache.request_size=16M --candidate cache.request_size=16M
    # a smoke run without services:
    python bench/sweep.py --target memory --scale smoke -w W1r,W3 \\
        --knob cache.request_size=64K,256K --pilot 4 --max-rounds 4

Knobs (``--knob NAME=SPEC``): ``NAME`` is a storage option (``fs.NAME`` or a
bare name), an ``open()`` keyword (``open.NAME``, e.g. ``open.block_size``)
or a ``cache_options`` entry (``cache.NAME``, e.g. ``cache.request_size``).
``SPEC`` is ``LO:HI`` (sqrt(2) ladder from LO to HI), ``CENTER~K`` (K
sqrt(2) steps either side of CENTER) or a comma list; sizes take K/M/G.

Exit status: 0 done; 1 an iteration failed, the network check failed or the
network profile changed under the sweep; 2 refused by the budget; 3 cells
skipped because they no longer fitted the budget.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime as _dt
import gc
import itertools
import json
import math
import os
import random
import re
import selectors
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
from collections.abc import Callable
from dataclasses import asdict, dataclass, field, replace
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "netem"))

import sweepstats as st
from benchcfg import KiB, MiB, Params

# run.py and pyworker.py are imported lazily (run.py pulls in a lot, the
# worker does not need it; pyworker imports fsfast only when used).


def log(msg: str) -> None:
    print(f"[sweep] {msg}", file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# scale


@dataclass(frozen=True)
class Scale:
    """Workload sizes, scaled to a 4-core box with emulated services (PLAN
    §8 lists 1-50 GiB objects and 100k-1M keys for dedicated hardware)."""

    #: W1/W2/W3: size of the large object; W1r/W1w read()/write() chunk.
    size: int
    chunk: int
    #: W2: w2_ranges non-overlapping ranges of w2_range bytes at random
    #: offsets; w2_concurrency 0 issues them as one cat_ranges() call, N > 0
    #: as cat_file() calls from N threads (PLAN W2's concurrency levels).
    w2_ranges: int
    w2_range: int
    #: W3/W3c: random small reads, sizes uniform in [w3_min, w3_max].
    w3_reads: int
    w3_min: int
    w3_max: int
    #: W4: small files (cat / pipe).
    w4_files: int
    w4_size: int
    #: W5: entries of the listed directory (ls + find); W5d spreads the
    #: same number over a tree of w5d_fanout ** w5d_depth leaf directories.
    w5_entries: int
    #: W6: info / exists / isdir calls, one after another.
    w6_ops: int
    w2_concurrency: int = 0
    #: W3c: the W3 reads issued as cat_ranges() batches of this many.
    w3c_batch: int = 32
    w5d_fanout: int = 8
    w5d_depth: int = 2
    seed: int = 0x5EED

    def to_json(self) -> dict[str, Any]:
        return asdict(self)


SCALES: dict[str, Scale] = {
    # seconds-long, for tests and plumbing checks
    "smoke": Scale(
        size=2 * MiB,
        chunk=256 * KiB,
        w2_ranges=4,
        w2_range=128 * KiB,
        w3_reads=16,
        w3_min=4 * KiB,
        w3_max=32 * KiB,
        w4_files=10,
        w4_size=4 * KiB,
        w5_entries=20,
        w6_ops=30,
        w3c_batch=4,
        w5d_fanout=2,
    ),
    # the baseline sweep on this machine (docs/autotune/sweep.md, "Scale")
    "default": Scale(
        size=256 * MiB,
        chunk=8 * MiB,
        w2_ranges=32,
        w2_range=4 * MiB,
        w3_reads=200,
        w3_min=16 * KiB,
        w3_max=256 * KiB,
        w4_files=500,
        w4_size=16 * KiB,
        w5_entries=2000,
        w6_ops=1000,
    ),
    # dedicated hardware
    "large": Scale(
        size=1024 * MiB,
        chunk=16 * MiB,
        w2_ranges=64,
        w2_range=4 * MiB,
        w3_reads=500,
        w3_min=16 * KiB,
        w3_max=256 * KiB,
        w4_files=2000,
        w4_size=16 * KiB,
        w5_entries=10_000,
        w6_ops=3000,
        w5d_depth=3,
    ),
}


def parse_size(v: str) -> int:
    v = v.strip()
    mult = {"K": KiB, "M": MiB, "G": 1 << 30}.get(v[-1:].upper(), 1)
    num = v[:-1] if mult > 1 else v
    return int(float(num) * mult)


# ---------------------------------------------------------------------------
# workloads (PLAN §8.1 ids; W1 and W4 split into read and write)


@dataclass(frozen=True)
class WorkloadDef:
    id: str
    plan_id: str
    description: str
    #: "MB/s" (distinct bytes per second) or "ops/s" for the throughput.
    unit: str
    #: data the workload needs: "large", "small", "listing", "tree" or None.
    needs: str | None
    #: the workload writes (amplification counts bytes sent, not fetched)
    writes: bool = False

    @property
    def data_read(self) -> bool:
        """Reads object data: "wasted" bytes are meaningful."""
        return self.unit == "MB/s" and not self.writes


WORKLOADS: dict[str, WorkloadDef] = {
    w.id: w
    for w in [
        WorkloadDef(
            "W1r",
            "W1",
            "open('rb') + read(chunk) to EOF of the large object",
            "MB/s",
            "large",
        ),
        WorkloadDef(
            "W1w",
            "W1",
            "open('wb') + write(chunk) of a size-byte object",
            "MB/s",
            None,
            writes=True,
        ),
        WorkloadDef(
            "W2",
            "W2",
            "w2_ranges non-overlapping w2_range-byte ranges: one cat_ranges(), "
            "or cat_file() from w2_concurrency threads",
            "MB/s",
            "large",
        ),
        WorkloadDef(
            "W3",
            "W3",
            "one open('rb'), w3_reads random seek+read of 16-256 KiB, serially",
            "MB/s",
            "large",
        ),
        WorkloadDef(
            "W3c",
            "W3",
            "the W3 reads as cat_ranges() batches of w3c_batch (Zarr/kerchunk)",
            "MB/s",
            "large",
        ),
        WorkloadDef("W4r", "W4", "cat() of w4_files small files", "ops/s", "small"),
        WorkloadDef(
            "W4w", "W4", "pipe() of w4_files small files", "ops/s", None, writes=True
        ),
        WorkloadDef(
            "W5",
            "W5",
            "ls(detail=True) + find() of a flat w5_entries directory",
            "ops/s",
            "listing",
        ),
        WorkloadDef(
            "W5d",
            "W5",
            "find() + walk() + glob() + du() of a w5_entries tree",
            "ops/s",
            "tree",
        ),
        WorkloadDef(
            "W6",
            "W6",
            "w6_ops info/exists/isdir calls (1 in 4 on a missing key)",
            "ops/s",
            "listing",
        ),
    ]
}


def w2_ranges(
    rng: random.Random, size: int, n: int, width: int
) -> list[tuple[int, int]]:
    """``n`` non-overlapping ``width``-byte ranges at random offsets in a
    ``size``-byte object (random gaps, as Parquet column chunks of a few row
    groups), in random request order."""
    free = size - n * width
    if free < 0:
        raise ValueError(f"{n} ranges of {width} B do not fit in {size} B")
    cuts = sorted(rng.randint(0, free) for _ in range(n))
    out = [(c + i * width, c + (i + 1) * width) for i, c in enumerate(cuts)]
    rng.shuffle(out)
    return out


def union_len(spans: list[tuple[int, int]]) -> int:
    """Bytes covered by the union of half-open ranges."""
    total, end = 0, -1
    for s, e in sorted(spans):
        s = max(s, end)
        if e > s:
            total += e - s
        end = max(end, e)
    return total


# ---------------------------------------------------------------------------
# knobs and configs


#: Where a bare knob name goes, per target (default: a storage option).
BARE_KNOBS: dict[str, str] = {
    "block_size": "open",
    "cache_type": "open",
}

#: Workloads each knob can act on, from the S3 read/write paths
#: (F-a0-011, tests/python/test_plan_s3_read_size.py; docs/autotune/sweep.md
#: "Which knob acts where"). A knob is swept only in these cells; in the
#: others its configs would be the default under another name (noise, and
#: a winner's-curse "best static"). Unknown storage options are assumed to
#: act everywhere.
KNOB_ACTS: dict[str, frozenset[str]] = {
    # the backend's ranged-GET size: cat_file/cat_ranges and open() reads
    # without cache_options
    "request_size": frozenset({"W1r", "W2", "W3", "W3c"}),
    # a ceiling on requests in flight (owner decision 8): parallel reads,
    # uploads, batches and listing fan-out; not the serial W3/W5/W6
    "max_concurrency": frozenset({"W1r", "W1w", "W2", "W3c", "W4r", "W4w", "W5d"}),
    # part size of open('wb'); block size of the blockcache/background read
    # modes only (added to the read cells when open.cache_type is swept)
    "open.block_size": frozenset({"W1w"}),
    "default_block_size": frozenset({"W1w"}),
    # the backend's upload part size: the Rust/CLI path only; Python
    # open('wb') passes its own block size
    "part_size": frozenset(),
}
#: cache_options entries act on open() reads; other open() keywords on
#: every open().
CACHE_ACTS = frozenset({"W1r", "W3"})
OPEN_ACTS = frozenset({"W1r", "W1w", "W3"})


#: Rounding quantum of ladder values: sizes to 256 KiB, counts to 1.
def _quantum(lo: float) -> int:
    return 256 * KiB if lo >= MiB else (4 * KiB if lo >= 64 * KiB else 1)


@dataclass(frozen=True)
class Knob:
    name: str
    where: str  # "fs" | "open" | "cache"
    values: tuple[Any, ...]

    @property
    def label(self) -> str:
        return self.name if self.where == "fs" else f"{self.where}.{self.name}"


def knob_acts(k: Knob, knobs: list[Knob]) -> frozenset[str] | None:
    """Workloads ``k`` can act on (None: unknown, assumed all)."""
    if k.label in KNOB_ACTS:
        acts = KNOB_ACTS[k.label]
        if k.label in ("open.block_size", "default_block_size") and any(
            x.label == "open.cache_type" for x in knobs
        ):
            acts = acts | {"W1r", "W3"}
        return acts
    if k.where == "cache":
        return CACHE_ACTS
    if k.where == "open":
        return OPEN_ACTS
    return None


def check_applicability(knobs: list[Knob], workloads: list[str]) -> None:
    """Refuse a knob that acts on none of the selected workloads."""
    for k in knobs:
        acts = knob_acts(k, knobs)
        if acts is not None and not acts & set(workloads):
            raise ValueError(
                f"--knob {k.label} acts on none of {','.join(workloads)} "
                f"(it acts on: {','.join(sorted(acts)) or 'nothing on the Python path'}); "
                "use --all-knobs to sweep it anyway"
            )


def cell_configs(
    knobs: list[Knob], workload: str, aa: bool = True, all_knobs: bool = False
) -> list[Config]:
    """The grid of one cell: only the knobs that act on ``workload``."""
    if all_knobs:
        return grid(knobs, aa)
    use = []
    for k in knobs:
        acts = knob_acts(k, knobs)
        if acts is None or workload in acts:
            use.append(k)
    return grid(use, aa)


def _num(v: str) -> Any:
    try:
        return parse_size(v)
    except ValueError:
        return v  # e.g. cache_type=readahead,blockcache


def parse_knob(spec: str) -> Knob:
    name, sep, vals = spec.partition("=")
    if not sep or not vals:
        raise ValueError(f"--knob {spec!r}: expected NAME=SPEC")
    where, dot, bare = name.partition(".")
    if dot and where in ("fs", "open", "cache"):
        name = bare
    else:
        where = BARE_KNOBS.get(name, "fs")
    if ":" in vals:
        lo, hi = (parse_size(x) for x in vals.split(":", 1))
        values: list[Any] = st.ladder(lo, hi, quantum=_quantum(lo))
    elif "~" in vals:
        c, k = vals.split("~", 1)
        center = parse_size(c)
        values = st.ladder_around(center, int(k), int(k), quantum=_quantum(center))
    else:
        values = [_num(x) for x in vals.split(",") if x.strip()]
    if not values:
        raise ValueError(f"--knob {spec!r}: no values")
    return Knob(name, where, tuple(values))


@dataclass(frozen=True)
class Config:
    """One point of the grid. ``id`` is stable and human readable."""

    id: str
    fs: dict[str, Any] = field(default_factory=dict)
    open: dict[str, Any] = field(default_factory=dict)
    cache: dict[str, Any] = field(default_factory=dict)
    control: bool = False  # the A/A copy of the default

    @property
    def is_default(self) -> bool:
        return not (self.fs or self.open or self.cache)

    def knobs(self) -> dict[str, Any]:
        out = {k: v for k, v in self.fs.items()}
        out.update({f"open.{k}": v for k, v in self.open.items()})
        out.update({f"cache.{k}": v for k, v in self.cache.items()})
        return out

    def to_json(self) -> dict[str, Any]:
        return {"id": self.id, "knobs": self.knobs(), "control": self.control}

    @classmethod
    def from_json(cls, d: dict[str, Any]) -> Config:
        fs, op, ca = {}, {}, {}
        for k, v in d.get("knobs", {}).items():
            if k.startswith("open."):
                op[k[5:]] = v
            elif k.startswith("cache."):
                ca[k[6:]] = v
            else:
                fs[k] = v
        return cls(d["id"], fs, op, ca, d.get("control", False))


def fmt_value(v: Any) -> str:
    if isinstance(v, int) and v >= KiB and v % KiB == 0:
        if v % MiB == 0:
            return f"{v // MiB}M"
        if v >= MiB:
            return f"{v / MiB:.2f}M"
        return f"{v // KiB}K"
    return str(v)


MAX_KNOBS = 3


def grid(knobs: list[Knob], aa: bool = True) -> list[Config]:
    """default, the A/A control (``aa``), then the full product of the
    knob values (at most ``MAX_KNOBS`` knobs per cell)."""
    if len(knobs) > MAX_KNOBS:
        raise ValueError(f"at most {MAX_KNOBS} knobs per cell (got {len(knobs)})")
    labels = [k.label for k in knobs]
    if len(set(labels)) != len(labels):
        raise ValueError(f"duplicate knob: {labels}")
    out = [Config("default")]
    if aa:
        out.append(Config("default-aa", control=True))
    for combo in itertools.product(*(k.values for k in knobs)):
        if not knobs:
            break
        parts: dict[str, dict[str, Any]] = {"fs": {}, "open": {}, "cache": {}}
        for k, v in zip(knobs, combo):
            parts[k.where][k.name] = v
        cid = ",".join(f"{k.label}={fmt_value(v)}" for k, v in zip(knobs, combo))
        out.append(Config(cid, parts["fs"], parts["open"], parts["cache"]))
    return out


# ---------------------------------------------------------------------------
# runtime estimate

#: Model of one config-iteration, seconds: base + serial round trips x RTT
#: + bytes / effective rate. Loopback base costs come from the smoke and
#: baseline runs on this machine (docs/autotune/sweep.md, "Planning");
#: use ``--estimates DOC`` to plan from a previous sweep's measurements.
LOOPBACK_RATE = 1e9  # read bytes/s through RustFS on loopback (4 cores, shared)
LOOPBACK_WRITE_RATE = 150e6  # write bytes/s through RustFS on loopback


def iter_model(w: str, sc: Scale, rtt_s: float, rate_bps: float | None) -> float:
    """Estimated seconds of one config-iteration (fitted to the timing
    sweep of 2026-12-12 at the default configuration, docs/autotune/sweep.md;
    untimed prep and teardown included for the write cells)."""
    rate = min(LOOPBACK_RATE, rate_bps) if rate_bps else LOOPBACK_RATE
    wrate = min(LOOPBACK_WRITE_RATE, rate_bps) if rate_bps else LOOPBACK_WRITE_RATE
    if w == "W1r":
        return 0.05 + (sc.size // (64 * MiB) + 2) * rtt_s + sc.size / rate
    if w == "W1w":
        return 0.1 + (sc.size // (200 * MiB) + 3) * rtt_s + sc.size / wrate
    if w == "W2":
        b = sc.w2_ranges * sc.w2_range
        return 0.05 + (sc.w2_ranges // 10 + 1) * rtt_s + b / rate
    if w == "W3":
        per_read = rtt_s + 0.0025
        return 0.02 + sc.w3_reads * per_read + sc.w3_reads * sc.w3_max / 2 / rate
    if w == "W3c":
        batches = -(-sc.w3_reads // max(1, sc.w3c_batch))
        return 0.02 + batches * (rtt_s + 0.005) + sc.w3_reads * sc.w3_max / 2 / rate
    # small files go through pipe()/cat() with many requests in flight;
    # the factors cover the untimed mkdir/rm (measured 1.5-3.7x the timed part)
    if w == "W4r":
        return 1.6 * (0.02 + sc.w4_files * (0.0001 + rtt_s / 50))
    if w == "W4w":
        return 3.5 * (0.05 + sc.w4_files * (0.0003 + rtt_s / 50))
    if w == "W5":
        return 2.0 * (0.05 + (2 * (sc.w5_entries // 1000 + 1)) * (rtt_s + 0.02))
    if w == "W5d":
        dirs = sum(sc.w5d_fanout**i for i in range(sc.w5d_depth + 1))
        pages = 2 * (sc.w5_entries // 1000 + 1)
        return 2.0 * (0.05 + (pages + 2 * dirs) * (rtt_s + 0.005))
    if w == "W6":
        return sc.w6_ops * 1.25 * (rtt_s + 0.0008)
    raise KeyError(w)


def setup_model(w: str, sc: Scale, rtt_s: float, rate_bps: float | None) -> float:
    """One-off setup of a cell's data (large object written once per
    profile, small files and listing directory likewise)."""
    need = WORKLOADS[w].needs
    if need == "large":
        return iter_model("W1w", sc, rtt_s, rate_bps)
    if need == "small":
        return iter_model("W4w", sc, rtt_s, rate_bps)
    if need in ("listing", "tree"):
        return 0.05 + sc.w5_entries * (0.002 + rtt_s / 10)
    return 0.0


def load_estimates(paths: list[Path]) -> dict[tuple[str, str], float]:
    """(profile, workload) -> median wall seconds per config-iteration
    measured by earlier sweeps (``iter_wall_s_median``: prep, teardown, pad
    and flush included; older documents only have the timed
    ``iter_s_median``, which underestimates)."""
    out: dict[tuple[str, str], list[float]] = {}
    for p in paths:
        doc = json.loads(p.read_text())
        for c in doc.get("cells", []):
            t = c.get("iter_wall_s_median") or c.get("iter_s_median")
            if t:
                out.setdefault((c["profile"], c["workload"]), []).append(t)
    return {k: statistics.median(v) for k, v in out.items()}


# ---------------------------------------------------------------------------
# the worker: one process per network profile, runs config-iterations on
# request (JSON lines on stdin/stdout)


def stats_summary(s: Any) -> dict[str, Any]:
    """Requests by price class (LIST split out of ``put``) and bytes from
    fsfast's ``stats()`` (wire counters for network backends)."""
    if not isinstance(s, dict):
        return {}
    by = dict(s.get("requests_by_class") or {})
    lst = ((s.get("ops") or {}).get("list") or {}).get("count", 0) or 0
    ra = s.get("readahead") or {}
    co = s.get("coalescing") or {}
    return {
        "source": s.get("source"),
        "requests": s.get("requests", 0),
        "get": by.get("get", 0),
        # LIST is billed in S3's PUT class; reported separately here and
        # left out of "put" so the four columns add up to "requests".
        "put": max(0, by.get("put", 0) - lst),
        "list": lst,
        "free": by.get("free", 0),
        "errors": s.get("errors", 0),
        "retries": s.get("retries", 0),
        "throttles": s.get("throttles", 0),
        "bytes_fetched": s.get("bytes_read", 0),
        "bytes_written": s.get("bytes_written", 0),
        "readahead_prefetched": ra.get("bytes_prefetched", 0),
        "readahead_wasted": ra.get("bytes_wasted", 0),
        "coalescing_amplification": co.get("amplification"),
    }


def ttfb_min_p50_us(s: Any) -> float | None:
    """The smallest per-op median TTFB of a ``stats()`` dict: under a
    network profile every request pays at least the RTT."""
    if not isinstance(s, dict):
        return None
    vals = [
        v.get("ttfb_p50_us")
        for v in (s.get("ops") or {}).values()
        if isinstance(v, dict) and v.get("count") and v.get("ttfb_p50_us") is not None
    ]
    return min(vals) if vals else None


def endpoint_limit(s: Any) -> int | None:
    """The largest host limiter of a ``stats()`` dict (AIMD concurrency)."""
    if not isinstance(s, dict):
        return None
    lims = [e.get("limit") for e in s.get("endpoints") or [] if e.get("limit")]
    return max(lims) if lims else None


class SweepWorker:
    """Holds the cell data and builds the filesystem instances.

    ``instances="fresh"`` (default): a new instance per iteration, warmed by
    one untimed request, so every config starts from the same client state
    (the HTTP host limiters are adaptive: an instance's history changes its
    speed by tens of percent). ``"warm"``: one instance per config id (the
    A/A control has its own), dropped at every cell start (``reset``), as a
    long-lived application has.

    ``teardown="immediate"`` (default) deletes written data right after the
    timing; ``"deferred"`` waits for ``flush()`` at the end of the round.
    Deferring did not lower the A/A noise of loopback writes (RustFS moves
    deleted objects to a trash it purges on its own timer, so the server's
    delete work lands wherever the purge does; docs/autotune/sweep.md) and it
    keeps a round's output on the server longer, so it is an option only."""

    def __init__(
        self,
        target: str,
        root: str,
        sc: Scale,
        instances: str = "fresh",
        teardown: str = "immediate",
    ) -> None:
        import pyworker

        if instances not in ("fresh", "warm"):
            raise ValueError(f"instances: {instances!r}")
        if teardown not in ("deferred", "immediate"):
            raise ValueError(f"teardown: {teardown!r}")
        self.pw = pyworker
        self.target, self.root, self.sc = target, root, sc
        self.instances, self.teardown_mode = instances, teardown
        p = Params(
            size=sc.size,
            chunk=sc.chunk,
            small_count=sc.w4_files,
            small_size=sc.w4_size,
            info_count=0,
            ls_entries=sc.w5_entries,
            ranges=sc.w2_ranges,
            range_size=sc.w2_range,
            copy_count=0,
            copy_size=0,
            delete_count=0,
            repeat=1,
            warmup=0,
            seed=sc.seed,
        )
        # pyworker.Worker does setup and cleanup (paths, buckets, writing
        # the large object and the small files) with the default config.
        self.base = pyworker.Worker(target, "fsfast", root, p, None)
        self.base.create_root()
        self.fss: dict[str, Any] = {}
        self._listing: list[str] | None = None
        self._tree: list[str] | None = None
        self.pending: list[Callable[[], None]] = []
        self.seq = 0

    def fs_for(self, cfg: Config) -> Any:
        if self.instances == "fresh":
            return self.pw.make_fs(self.target, "fsfast", cfg.fs)
        if cfg.id not in self.fss:
            self.fss[cfg.id] = self.pw.make_fs(self.target, "fsfast", cfg.fs)
        return self.fss[cfg.id]

    def reset(self) -> dict[str, Any]:
        """Drop the warm instances (a new cell starts from scratch)."""
        self.fss.clear()
        gc.collect()
        return {"reset": True}

    def flush(self) -> dict[str, Any]:
        """Run the deferred deletes (outside every timed region)."""
        t0 = time.perf_counter()
        n = len(self.pending)
        errs = []
        while self.pending:
            try:
                self.pending.pop(0)()
            except Exception as e:  # noqa: BLE001 - reported, cleanup continues
                errs.append(f"{type(e).__name__}: {e}"[:300])
        out: dict[str, Any] = {"flush_s": time.perf_counter() - t0, "deferred": n}
        if errs:
            out["flush_errors"] = errs
        return out

    def listing(self) -> list[str]:
        if self._listing is None:
            n = self.sc.w5_entries
            log(f"setup: {n}-entry directory")
            self.base.makedirs("listing")
            rels = [f"listing/f{i:06d}" for i in range(n)]
            self.base.write_many(rels, self.base.small[:100])
            self._listing = [self.base.path(r) for r in rels]
        return self._listing

    def tree(self) -> list[str]:
        if self._tree is None:
            sc = self.sc
            leaves = [""]
            for _ in range(sc.w5d_depth):
                leaves = [f"{p}d{i}/" for p in leaves for i in range(sc.w5d_fanout)]
            log(f"setup: {sc.w5_entries}-entry tree over {len(leaves)} directories")
            for leaf in leaves:
                self.base.makedirs(f"tree/{leaf}".rstrip("/"))
            rels = [
                f"tree/{leaves[i % len(leaves)]}f{i:06d}" for i in range(sc.w5_entries)
            ]
            self.base.write_many(rels, self.base.small[:100])
            self._tree = [self.base.path(r) for r in rels]
        return self._tree

    def open_kwargs(self, cfg: Config) -> dict[str, Any]:
        kw = dict(cfg.open)
        if cfg.cache:
            kw["cache_options"] = dict(cfg.cache)
        return kw

    def run(self, w: str, cfg: Config, seed: int) -> dict[str, Any]:
        t_wall = time.perf_counter()
        fs = self.fs_for(cfg)
        sc = self.sc
        kw = self.open_kwargs(cfg)
        rng = random.Random(seed)
        prep: Callable[[], Any] = lambda: None
        teardown: Callable[[Any], None] = lambda ctx: None
        after: Callable[[Any], None] = lambda ctx: None  # local, immediate
        if WORKLOADS[w].needs == "large":
            path = self.base.large()
        elif WORKLOADS[w].needs == "small":
            paths = self.base.small_files()
        elif WORKLOADS[w].needs == "listing":
            entries = self.listing()
        elif WORKLOADS[w].needs == "tree":
            entries = self.tree()
        self.seq += 1
        seq = self.seq
        distinct: int | None = None

        if w == "W1r":

            def body(_: Any) -> tuple[int, int]:
                total = 0
                with fs.open(path, "rb", **kw) as f:
                    while b := f.read(sc.chunk):
                        total += len(b)
                return total, 1

            want = sc.size
        elif w == "W1w":
            self.base.makedirs("w1w")  # hierarchical targets; untimed
            out = self.base.path(f"w1w/{seq:06d}.bin")
            chunk = self.base.chunk[: sc.chunk]

            def body(_: Any) -> tuple[int, int]:
                n, rest = divmod(sc.size, len(chunk))
                with fs.open(out, "wb", **kw) as f:
                    for _i in range(n):
                        f.write(chunk)
                    if rest:
                        f.write(chunk[:rest])
                return sc.size, 1

            teardown = lambda ctx: fs.rm_file(out)
            want = sc.size
        elif w == "W2":
            spans = w2_ranges(rng, sc.size, sc.w2_ranges, sc.w2_range)
            starts = [s for s, _ in spans]
            ends = [e for _, e in spans]
            distinct = union_len(spans)

            if sc.w2_concurrency <= 0:

                def body(_: Any) -> tuple[int, int]:
                    res = fs.cat_ranges([path] * len(starts), starts, ends)
                    for r in res:
                        if isinstance(r, BaseException):
                            raise r
                    return sum(len(r) for r in res), len(res)

            else:

                def prep() -> Any:  # untimed: the threads exist before t0
                    return concurrent.futures.ThreadPoolExecutor(sc.w2_concurrency)

                def body(ex: Any) -> tuple[int, int]:
                    res = list(
                        ex.map(lambda se: fs.cat_file(path, se[0], se[1]), spans)
                    )
                    return sum(len(r) for r in res), len(res)

                after = lambda ex: ex.shutdown()

            want = sc.w2_ranges * sc.w2_range
        elif w in ("W3", "W3c"):
            reads = []
            for _ in range(sc.w3_reads):
                ln = rng.randint(sc.w3_min, sc.w3_max)
                reads.append((rng.randrange(0, sc.size - ln + 1), ln))
            distinct = union_len([(o, o + n) for o, n in reads])

            if w == "W3":

                def body(_: Any) -> tuple[int, int]:
                    total = 0
                    with fs.open(path, "rb", **kw) as f:
                        for off, ln in reads:
                            f.seek(off)
                            total += len(f.read(ln))
                    return total, len(reads)

            else:
                b = max(1, sc.w3c_batch)
                batches = [reads[i : i + b] for i in range(0, len(reads), b)]

                def body(_: Any) -> tuple[int, int]:
                    total = 0
                    for bt in batches:
                        res = fs.cat_ranges(
                            [path] * len(bt), [o for o, _ in bt], [o + n for o, n in bt]
                        )
                        for r in res:
                            if isinstance(r, BaseException):
                                raise r
                            total += len(r)
                    return total, len(reads)

            want = sum(ln for _, ln in reads)
        elif w == "W4r":

            def body(_: Any) -> tuple[int, int]:
                res = fs.cat(paths)
                return sum(len(v) for v in res.values()), len(res)

            want = sc.w4_files * sc.w4_size
        elif w == "W4w":
            d = f"w4w/{seq:06d}"
            data = self.base.small

            def prep() -> dict[str, bytes]:  # untimed
                self.base.makedirs(d)
                return {
                    self.base.path(f"{d}/f{i:06d}"): data for i in range(sc.w4_files)
                }

            def body(files: dict[str, bytes]) -> tuple[int, int]:
                fs.pipe(files)
                return sum(len(v) for v in files.values()), len(files)

            teardown = lambda files: fs.rm(list(files))
            want = sc.w4_files * sc.w4_size
        elif w == "W5":
            d = self.base.path("listing")

            def body(_: Any) -> tuple[int, int]:
                a = fs.ls(d, detail=True)
                b = fs.find(d)
                self.pw.expect(len(a), len(entries), "ls entries")
                self.pw.expect(len(b), len(entries), "find entries")
                return 0, 2

            want = 0
        elif w == "W5d":
            d = self.base.path("tree")
            pattern = d + "/" + "/".join(["*"] * sc.w5d_depth) + "/f0000*"

            def body(_: Any) -> tuple[int, int]:
                found = fs.find(d)
                self.pw.expect(len(found), len(entries), "find entries")
                walked = sum(len(files) for _, _, files in fs.walk(d))
                self.pw.expect(walked, len(entries), "walk entries")
                fs.glob(pattern)
                fs.du(d)
                return 0, 4

            want = 0
        elif w == "W6":
            ops = []
            for i in range(sc.w6_ops):
                p = rng.choice(entries)
                if i % 4 == 3:
                    p = p + "-missing"
                ops.append((("info", "exists", "isdir")[i % 3], p))

            def body(_: Any) -> tuple[int, int]:
                k = 0
                for op, p in ops:
                    if op == "info":
                        try:
                            fs.info(p)
                        except FileNotFoundError:
                            pass
                    elif op == "exists":
                        fs.exists(p)
                    else:
                        fs.isdir(p)
                    k += 1
                return 0, k

            want = 0
        else:
            raise ValueError(f"unknown workload {w}")

        ctx = prep()
        if self.instances == "fresh":
            # the same untimed prelude for every config: one request opens
            # a connection, so no arm pays the first connect in its timing
            fs.exists(self.root)
        fs.invalidate_cache()  # every fsfast class has it
        gc.collect()
        fs.reset_stats()
        lim0 = endpoint_limit(fs.stats())
        c0, t0 = self.pw.cpu_now(), time.perf_counter()
        try:
            useful, ops_done = body(ctx)
        finally:
            t, c = time.perf_counter() - t0, self.pw.cpu_now() - c0
            after(ctx)
        raw = fs.stats()
        stats = stats_summary(raw)
        if self.teardown_mode == "deferred":
            self.pending.append(lambda: teardown(ctx))
        else:
            teardown(ctx)
        if want:
            self.pw.expect(useful, want, "bytes")
        return {
            "time_s": t,
            "wall_s": time.perf_counter() - t_wall,
            "cpu_s": c,
            "useful_bytes": useful,
            "distinct_bytes": distinct if distinct is not None else useful,
            "ops": ops_done,
            "stats": stats,
            "instance": self.instances,
            "ttfb_min_p50_us": ttfb_min_p50_us(raw),
            "endpoint_limit_before": lim0,
            "endpoint_limit_after": endpoint_limit(raw),
        }

    def drop(self) -> None:
        self.flush()
        self.base.cleanup()
        self.fss.clear()


def worker_main(a: argparse.Namespace) -> int:
    # stdout carries the protocol only; anything else printing to stdout
    # (a library, a stray print) goes to stderr instead.
    proto = os.fdopen(os.dup(1), "w", buffering=1)
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    sc = Scale(**json.loads(a.scale_json))
    try:
        w = SweepWorker(a.target, a.root, sc, a.instances, a.teardown)
    except Exception as e:  # noqa: BLE001
        proto.write(json.dumps({"error": f"{type(e).__name__}: {e}"}) + "\n")
        return 1
    proto.write(json.dumps({"ready": True}) + "\n")
    try:
        for line in sys.stdin:
            cmd = json.loads(line)
            if cmd["cmd"] == "quit":
                break
            try:
                if cmd["cmd"] == "flush":
                    r = w.flush()
                elif cmd["cmd"] == "reset":
                    r = w.reset()
                else:
                    r = w.run(
                        cmd["workload"], Config.from_json(cmd["config"]), cmd["seed"]
                    )
            except Exception as e:  # noqa: BLE001 - reported to the orchestrator
                r = {
                    "error": f"{type(e).__name__}: {e}"[:2000],
                    "traceback": traceback.format_exc(limit=6)[-3000:],
                }
            proto.write(json.dumps(r) + "\n")
    finally:
        w.drop()
        proto.write(json.dumps({"bye": True}) + "\n")
    return 0


class WorkerProc:
    """The orchestrator's handle on one worker process."""

    def __init__(
        self, cmd: list[str], env: dict[str, str] | None, timeout: float
    ) -> None:
        log("$ " + " ".join(cmd[:6]) + " ...")
        self.p = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            env=env,
            bufsize=1,
        )
        self.timeout = timeout
        self.clean_exit = False
        self.sel = selectors.DefaultSelector()
        assert self.p.stdout is not None
        self.sel.register(self.p.stdout, selectors.EVENT_READ)
        hello = self._read(600)
        if not hello.get("ready"):
            raise RuntimeError(f"worker did not start: {hello}")

    def _read(self, timeout: float) -> dict[str, Any]:
        assert self.p.stdout is not None
        if not self.sel.select(timeout):
            self.p.kill()
            raise TimeoutError(f"worker gave no answer within {timeout:.0f} s")
        line = self.p.stdout.readline()
        if not line:
            raise RuntimeError(f"worker exited (status {self.p.wait()})")
        return json.loads(line)

    def _cmd(self, d: dict[str, Any], timeout: float) -> dict[str, Any]:
        assert self.p.stdin is not None
        self.p.stdin.write(json.dumps(d) + "\n")
        self.p.stdin.flush()
        return self._read(timeout)

    def run(self, workload: str, cfg: Config, seed: int) -> dict[str, Any]:
        return self._cmd(
            {"cmd": "run", "workload": workload, "config": cfg.to_json(), "seed": seed},
            self.timeout,
        )

    def flush(self) -> dict[str, Any]:
        return self._cmd({"cmd": "flush"}, self.timeout)

    def reset(self) -> dict[str, Any]:
        return self._cmd({"cmd": "reset"}, 600)

    def pid(self) -> int | None:
        return self.p.pid if self.p.poll() is None else None

    def close(self) -> None:
        try:
            if self.p.poll() is None and self.p.stdin is not None:
                self.p.stdin.write(json.dumps({"cmd": "quit"}) + "\n")
                self.p.stdin.flush()
                self.clean_exit = bool(self._read(1800).get("bye"))
        except (OSError, RuntimeError, TimeoutError, ValueError) as e:
            log(f"worker shutdown: {e}")
        finally:
            if self.p.poll() is None:
                self.p.kill()
            self.p.wait()


# ---------------------------------------------------------------------------
# CPU contention per round (F9)

#: A round is "contended" when some runnable task waited for a CPU during
#: at least this share of its wall time (/proc/pressure/cpu "some").
CONTENTION_PSI = 0.10


def _proc_cpu_s(pid: int | None) -> float | None:
    if not pid:
        return None
    try:
        f = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")
    except (OSError, IndexError, ValueError):
        return None


def sample_cpu(worker_pid: int | None = None) -> dict[str, Any]:
    """CPU pressure and busy time now (for ``contention``)."""
    out: dict[str, Any] = {"t": time.monotonic()}
    for res in ("cpu", "io"):
        try:
            for line in Path(f"/proc/pressure/{res}").read_text().splitlines():
                if line.startswith("some "):
                    out[f"psi_{res}_some_us"] = int(line.rsplit("total=", 1)[1])
        except (OSError, ValueError, IndexError):
            pass
    try:
        f = Path("/proc/stat").read_text().splitlines()[0].split()[1:]
        v = [int(x) for x in f]
        # user nice system idle iowait irq softirq steal
        out["cpu_busy_s"] = (v[0] + v[1] + v[2] + v[5] + v[6] + v[7]) / os.sysconf(
            "SC_CLK_TCK"
        )
    except (OSError, ValueError, IndexError):
        pass
    r = os.times()
    out["self_cpu_s"] = r.user + r.system
    w = _proc_cpu_s(worker_pid)
    if w is not None:
        out["worker_cpu_s"] = w
    return out


def contention(before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    """What a round's CPU looked like: the PSI "some" share of the wall time
    and the cores kept busy, by everything and by processes other than the
    sweep (the server and the delay proxy count as "other": they are part of
    the benchmark, but a jump there is interference too)."""
    wall = max(1e-9, after["t"] - before["t"])
    out: dict[str, Any] = {"wall_s": wall}
    if "psi_cpu_some_us" in before and "psi_cpu_some_us" in after:
        out["psi_some_share"] = (
            (after["psi_cpu_some_us"] - before["psi_cpu_some_us"]) / 1e6 / wall
        )
    if "psi_io_some_us" in before and "psi_io_some_us" in after:
        # I/O stalls: e.g. the S3 server purging its trash of deleted objects
        out["psi_io_some_share"] = (
            (after["psi_io_some_us"] - before["psi_io_some_us"]) / 1e6 / wall
        )
    if "cpu_busy_s" in before and "cpu_busy_s" in after:
        busy = after["cpu_busy_s"] - before["cpu_busy_s"]
        out["cores_busy"] = busy / wall
        mine = 0.0
        for k in ("self_cpu_s", "worker_cpu_s"):
            if k in before and k in after:
                mine += after[k] - before[k]
        out["other_cores_busy"] = max(0.0, busy - mine) / wall
    return out


# ---------------------------------------------------------------------------
# analysis

#: A cell is link-bound when the default moves at least this share of the
#: profile's rate: no knob can make it faster.
LINK_BOUND = 0.85
#: The bootstrap cross-check needs a few units: with 2-4 blocks its
#: resampled means take only a handful of values and its bound is about the
#: smallest block, so it would "disagree" with the t bound by construction.
BOOTSTRAP_MIN_UNITS = 5
#: Under a profile every request's TTFB must be at least this share of the
#: RTT, or the shaping was not in effect.
TTFB_RTT_SHARE = 0.8


def throughput(w: str, r: dict[str, Any]) -> float:
    if WORKLOADS[w].unit == "MB/s":
        b = r.get("distinct_bytes", r["useful_bytes"])
        if b:
            return b / r["time_s"] / 1e6
    return r["ops"] / r["time_s"]


def methods_disagree(e: dict[str, Any], margin: float) -> bool:
    """The t bound and the bootstrap bound on opposite sides of the margin."""
    t = (e.get("vs_default") or {}).get("lower")
    b = (e.get("vs_default_bootstrap") or {}).get("lower")
    if t is None or b is None:
        return False
    return (t >= margin) != (b >= margin)


def _med(xs: list[float]) -> float | None:
    xs = [x for x in xs if x is not None]
    return statistics.median(xs) if xs else None


def analyse_cell(
    cell: dict[str, Any],
    target: float,
    conf: float,
    margin: float = 0.95,
    exclude_contended: bool = False,
    contention_psi: float = CONTENTION_PSI,
) -> dict[str, Any]:
    """Per-config statistics of a finished cell (pure on the cell dict).

    The unit is the block (rounds 2k and 2k+1); an incomplete trailing block
    is not used. A config passes when its one-sided lower bound is at least
    ``margin`` and none of its iterations failed."""
    w = cell["workload"]
    wd = WORKLOADS[w]
    rounds = [r for r in cell["rounds"] if not r.get("warmup")]
    cfgs = [c["id"] for c in cell["configs"]]
    controls = {c["id"] for c in cell["configs"] if c.get("control")}
    k_grid = sum(1 for c in cfgs if c != "default" and c not in controls)

    def ok(r: dict[str, Any], c: str) -> bool:
        return "error" not in r["results"].get(c, {"error": "missing"})

    def contended(r: dict[str, Any]) -> bool:
        return (r.get("contention") or {}).get("psi_some_share", 0.0) >= contention_psi

    complete = [r for r in rounds if all(ok(r, c) for c in cfgs)]
    by_block: dict[int, dict[int, dict[str, Any]]] = {}
    for r in rounds:
        by_block.setdefault(r["round"] // 2, {})[r["round"] % 2] = r
    blocks = [b for k, b in sorted(by_block.items()) if 0 in b and 1 in b]
    excluded = 0
    if exclude_contended:
        keep = [b for b in blocks if not (contended(b[0]) or contended(b[1]))]
        excluded = len(blocks) - len(keep)
        blocks = keep
    used = [r for b in blocks for r in (b[0], b[1])]
    out: dict[str, Any] = {
        "rounds_complete": len(complete),
        "rounds_with_errors": len(rounds) - len(complete),
        "blocks": len(blocks),
        "rounds_contended": sum(1 for r in rounds if contended(r)),
        "margin": margin,
        "conf": conf,
        "conf_adjusted": st.adjusted_conf(conf, k_grid),
        "k_grid": k_grid,
    }
    if exclude_contended:
        out["blocks_excluded_contended"] = excluded
    rate = cell.get("rate_bps")
    rate_up = cell.get("rate_up_bps") or rate
    per: dict[str, Any] = {}
    for c in cfgs:
        errors = sum(1 for r in rounds if not ok(r, c))
        res = [r["results"][c] for r in used if ok(r, c)]
        if not res:
            per[c] = {"n": 0, "errors": errors}
            continue
        times = [x["time_s"] for x in res]
        thr = [throughput(w, x) for x in res]
        entry: dict[str, Any] = {
            "n": 0,
            "rounds_used": len(res),
            "median_s": statistics.median(times),
            "min_s": min(times),
            "max_s": max(times),
            "cv": statistics.stdev(times) / statistics.fmean(times)
            if len(times) > 1
            else None,
            "throughput_median": statistics.median(thr),
            "unit": wd.unit,
            "cpu_s_median": statistics.median(x["cpu_s"] for x in res),
            "wall_s_median": _med([x.get("wall_s") for x in res]),
            "ttfb_min_p50_us_median": _med([x.get("ttfb_min_p50_us") for x in res]),
            "endpoint_limit_after_median": _med(
                [x.get("endpoint_limit_after") for x in res]
            ),
            "errors": errors,
        }
        # CPU per unit of work (PLAN §8.3): per GiB for data, per 1k ops else
        if wd.unit == "MB/s":
            gib = statistics.median(
                x.get("distinct_bytes", x["useful_bytes"]) for x in res
            ) / (1 << 30)
            entry["cpu_per_gib"] = entry["cpu_s_median"] / gib if gib else None
        else:
            kops = statistics.median(x["ops"] for x in res) / 1000
            entry["cpu_per_kop"] = entry["cpu_s_median"] / kops if kops else None
        sts = [x.get("stats") or {} for x in res]
        if sts and sts[0]:
            useful = statistics.median(x["useful_bytes"] for x in res)
            distinct = statistics.median(
                x.get("distinct_bytes", x["useful_bytes"]) for x in res
            )
            entry["requests"] = {
                k: statistics.median(s.get(k, 0) for s in sts)
                for k in ("get", "put", "list", "free", "requests", "retries", "errors")
            }
            fetched = statistics.median(s.get("bytes_fetched", 0) for s in sts)
            written = statistics.median(s.get("bytes_written", 0) for s in sts)
            moved = written if wd.writes else fetched
            entry["bytes"] = {
                "useful": useful,
                "distinct": distinct,
                "fetched": fetched,
                "written": written,
                # writes: bytes sent / bytes written by the caller; reads:
                # bytes fetched / distinct bytes asked for
                "amplification": moved / distinct if distinct and moved else None,
                # fetched bytes nobody asked for (data reads only)
                "wasted": max(0, fetched - distinct) if wd.data_read else None,
                # response bodies of metadata workloads (LIST XML, 404s)
                "response": fetched if wd.unit != "MB/s" else None,
                "readahead_wasted": statistics.median(
                    s.get("readahead_wasted", 0) for s in sts
                ),
            }
            if rate:
                util = [
                    max(
                        (x.get("stats") or {}).get("bytes_fetched", 0)
                        / (rate * x["time_s"]),
                        (x.get("stats") or {}).get("bytes_written", 0)
                        / (rate_up * x["time_s"]),
                    )
                    for x in res
                ]
                entry["link_utilisation"] = statistics.median(util)
        if c != "default":
            d: list[float] = []
            dc: list[float] = []
            for b in blocks:
                if not all(ok(b[i], c) and ok(b[i], "default") for i in (0, 1)):
                    continue
                pair = [
                    (b[i]["results"][c], b[i]["results"]["default"]) for i in (0, 1)
                ]
                # log of the block's summed times: an additive linear drift
                # adds the same total to both sums and cancels exactly
                d.append(
                    math.log(
                        sum(o["time_s"] for _, o in pair)
                        / sum(n["time_s"] for n, _ in pair)
                    )
                )
                if all(n["cpu_s"] > 0 and o["cpu_s"] > 0 for n, o in pair):
                    dc.append(
                        math.log(
                            sum(n["cpu_s"] for n, _ in pair)
                            / sum(o["cpu_s"] for _, o in pair)
                        )
                    )
            entry["n"] = len(d)
            if d:
                est = st.ratio_from_logs(d, conf)
                entry["vs_default"] = est.to_json()
                if len(d) >= BOOTSTRAP_MIN_UNITS:
                    entry["vs_default_bootstrap"] = st.bootstrap_from_logs(
                        d, conf
                    ).to_json()
                adj = st.ratio_from_logs(d, out["conf_adjusted"])
                entry["lower_adjusted"] = adj.lower
                entry["passes"] = errors == 0 and est.passes(margin)
                entry["passes_adjusted"] = errors == 0 and adj.passes(margin)
                entry["methods_disagree"] = methods_disagree(entry, margin)
                entry["half_width_ok"] = target <= 0 or (
                    est.half_width is not None
                    and est.half_width <= st.target_log_half_width(target)
                )
            else:
                entry["passes"] = False
            if dc:
                entry["cpu_ratio"] = math.exp(statistics.fmean(dc))
        else:
            entry["n"] = len(blocks)
        per[c] = entry
    # same requests and bytes as the default: the knob changed nothing on
    # the wire (it may still change timing, e.g. a concurrency ceiling)
    dflt = per.get("default", {})
    for c, e in per.items():
        if c == "default" or not e.get("requests") or not dflt.get("requests"):
            continue

        def close(a: float, b: float) -> bool:
            return abs(a - b) <= 0.005 * max(abs(a), abs(b), 1.0)

        e["same_wire_as_default"] = all(
            close(e["requests"][k], dflt["requests"][k])
            for k in ("get", "put", "list", "free")
        ) and all(
            close(e["bytes"][k], dflt["bytes"][k]) for k in ("fetched", "written")
        )
    out["configs"] = per
    # The best static config is exploratory: picked from the same rounds it
    # is judged on (a winner's curse), never the A/A control, never a
    # config with failed iterations. A verdict on it needs either the
    # adjusted bound or a confirmatory sweep with --candidate.
    meds = {
        c: v["throughput_median"]
        for c, v in per.items()
        if v.get("n") and not v.get("errors") and c not in controls
    }
    if meds:
        best = max(meds, key=meds.get)  # type: ignore[arg-type]
        out["best_static"] = best
        out["best_static_exploratory"] = True
        if best != "default":
            out["best_static_lower"] = (per[best].get("vs_default") or {}).get("lower")
            out["best_static_lower_adjusted"] = per[best].get("lower_adjusted")
        if "default" in meds:
            out["default_vs_best"] = meds["default"] / meds[best]
    if rate and dflt.get("link_utilisation") is not None:
        out["link_utilisation_default"] = dflt["link_utilisation"]
        out["link_bound"] = dflt["link_utilisation"] >= LINK_BOUND
    rtt = cell.get("rtt_s") or 0.0
    if rtt > 0:
        vals = [
            x.get("ttfb_min_p50_us")
            for r in rounds
            for x in r["results"].values()
            if "error" not in x
        ]
        have = [v for v in vals if v is not None]
        floor = TTFB_RTT_SHARE * rtt * 1e6
        low = [v for v in have if v < floor]
        out["net_check"] = {
            "rtt_us": rtt * 1e6,
            "floor_us": floor,
            "min_ttfb_us": min(have) if have else None,
            "iterations_below": len(low),
            "ok": bool(have) and not low,
        }
    aa = next((per[c] for c in cfgs if c in controls), None)
    vs = (aa or {}).get("vs_default")
    if vs and vs.get("sd_log") is not None and vs["n"] >= 2:
        df = vs["n"] - 1
        # per-pair equivalent of the block sd (a block averages two pairs)
        sd = vs["sd_log"] * math.sqrt(2)
        out["noise"] = {
            "aa_sd_log": sd,
            "aa_sd_block": vs["sd_log"],
            "aa_df": df,
            "aa_sd_upper": st.sd_upper(sd, df, 0.80),
            "aa_ratio": vs["ratio"],
            "aa_lower": vs["lower"],
            "deadband_n1": st.deadband_from_noise(sd, 1, df=df),
            "deadband_n8": st.deadband_from_noise(sd, 8, df=df),
            "deadband_n32": st.deadband_from_noise(sd, 32, df=df),
            "pairs_to_detect_5pct": st.samples_to_detect(sd, 0.05, df=df),
            "rounds_for_target": 2
            * st.rounds_needed(vs["sd_log"], target, conf, n_max=10_000)
            if target > 0
            else None,
        }
    loads = [r["loadavg_before"][0] for r in rounds] + [
        r["loadavg_after"][0] for r in rounds
    ]
    if loads:
        out["loadavg_1m"] = {"min": min(loads), "max": max(loads)}
    return out


def _parse_cid(cid: str) -> list[tuple[str, str]]:
    return [tuple(p.split("=", 1)) for p in cid.split(",") if "=" in p]  # type: ignore[misc]


def candidate_verdict(
    cells: list[dict[str, Any]], candidate: str, margin: float
) -> dict[str, Any]:
    """The pre-specified candidate's verdict over all cells: an
    intersection-union test (it must pass in every cell, each at the
    unadjusted level), so no correction across cells is needed. In a cell
    where some of its knobs do not act, it is the config with the knobs
    that do; where none acts it is the default ("n/a")."""
    want = _parse_cid(candidate)
    out: dict[str, Any] = {"candidate": candidate, "margin": margin, "cells": {}}
    verdicts = []
    for c in cells:
        name = f"{c['profile']}/{c['workload']}"
        labels = {k for x in c.get("configs", []) for k in x.get("knobs", {})}
        proj = ",".join(f"{k}={v}" for k, v in want if k in labels)
        a = c.get("analysis") or {}
        if not proj:
            out["cells"][name] = {"config": None, "passes": None, "why": "no knob acts"}
            continue
        e = (a.get("configs") or {}).get(proj)
        if e is None:
            out["cells"][name] = {"config": proj, "passes": False, "why": "not run"}
            verdicts.append(False)
            continue
        net_ok = (a.get("net_check") or {}).get("ok", True)
        ok = bool(e.get("passes")) and net_ok
        why = (
            "errors"
            if e.get("errors")
            else ("network check failed" if not net_ok else "")
        )
        out["cells"][name] = {
            "config": proj,
            "lower": (e.get("vs_default") or {}).get("lower"),
            "ratio": (e.get("vs_default") or {}).get("ratio"),
            "errors": e.get("errors", 0),
            "passes": ok,
            "why": why,
        }
        verdicts.append(ok)
    lows = [v.get("lower") for v in out["cells"].values() if v.get("lower") is not None]
    out["min_lower"] = min(lows) if lows else None
    out["passes_all"] = bool(verdicts) and all(verdicts)
    return out


# ---------------------------------------------------------------------------
# report


def fmt_rate(v: float, unit: str) -> str:
    return f"{v:,.1f}" if v < 1000 else f"{v:,.0f}"


def _pct(x: float) -> str:
    return f"{x * 100:.0f}" if abs(x * 100 - round(x * 100)) < 1e-9 else f"{x * 100:g}"


def report(doc: dict[str, Any]) -> str:
    m = doc["meta"]
    conf = m.get("conf", 0.90)
    margin = m.get("margin", 0.95)
    cp = _pct(conf)
    lines = [
        f"# Sweep {m['created_at']} ({m.get('label') or 'unlabelled'})",
        "",
        (
            f"target `{m['target']}`, scale `{m['scale_name']}`, knobs {', '.join(m['knobs']) or '(none)'}; "
            f"pilot {m['pilot']}, CI target ±{m['target_pct']:.1f}%, power {m.get('power', 0.8):.0%} "
            f"at ratio {m.get('plan_ratio', 1.0):.2f}, max rounds {m['max_rounds']}, "
            f"budget {m['budget_min']:.0f} min; wall {doc.get('wall_s', 0):.0f} s."
        ),
        "",
        (
            "Ratio = throughput config / default (geometric mean over blocks of two "
            f"mirrored rounds); lower = one-sided {cp}% lower bound (t on block log ratios); "
            f"✓ when lower ≥ {margin:.2f} and no iteration failed, FAIL (errors) when one did. "
            f"adj = the bound at {cp}% Bonferroni-adjusted for the cell's grid (the level for a "
            "config picked from this grid). (best) is exploratory: confirm it in a new sweep with "
            "`--candidate`. Requests per iteration (medians) by price class; ampl = bytes moved / "
            "distinct bytes asked for; wasted = fetched bytes not asked for (data reads); "
            "resp = response bytes of metadata calls; link = share of the profile's rate."
        ),
        "",
    ]
    cv = doc.get("candidate_verdict")
    if cv:
        ml = cv.get("min_lower")
        lines.append(
            f"**Candidate `{cv['candidate']}`: "
            f"{'passes in every cell' if cv['passes_all'] else 'FAILS (not every cell passes)'}** "
            f"(min lower {'n/a' if ml is None else f'{ml:.3f}'}, "
            f"margin {cv['margin']:.2f}):"
        )
        for name, v in cv["cells"].items():
            if v.get("passes") is None:
                lines.append(f"* {name}: n/a ({v['why']})")
            else:
                lo = v.get("lower")
                lines.append(
                    f"* {name}: `{v['config']}` lower {'n/a' if lo is None else f'{lo:.3f}'} "
                    f"{'✓' if v['passes'] else 'FAIL'}{' (' + v['why'] + ')' if v.get('why') else ''}"
                )
        lines.append("")
    for c in doc["cells"]:
        a = c.get("analysis") or {}
        dec = c.get("rounds_decision") or {}
        lines.append(
            f"## {c['profile']} / {c['workload']} ({WORKLOADS[c['workload']].description})"
        )
        lines.append("")
        extra = []
        if dec:
            eff = dec.get("expected_false_fail")
            extra.append(
                f"rounds {a.get('rounds_complete')} = {a.get('blocks')} blocks "
                f"({dec.get('reason')}; needed {2 * dec.get('needed', 0)}"
                + (f"; expected false-fail {eff:.0%}" if eff is not None else "")
                + ")"
            )
        if dec.get("target_missed"):
            extra.append("**TARGET MISSED (sd grew after the pilot)**")
        elif dec.get("capped"):
            extra.append("**CAPPED: target not reached**")
        if a.get("rounds_with_errors"):
            extra.append(
                f"**{a['rounds_with_errors']} round(s) with errors** (a failed iteration is excluded "
                "from its config's pairs and fails the config; see the document for the messages)"
            )
        if a.get("link_bound"):
            extra.append(
                f"**LINK-BOUND** (default at {a['link_utilisation_default']:.0%} of the link: "
                "no knob can beat it here)"
            )
        nc = a.get("net_check")
        if nc and not nc.get("ok"):
            extra.append(
                f"**NETWORK CHECK FAILED** ({nc['iterations_below']} iteration(s) with TTFB below "
                f"{nc['floor_us'] / 1000:.1f} ms, min {nc['min_ttfb_us']})"
            )
        if a.get("rounds_contended"):
            extra.append(
                f"{a['rounds_contended']} contended round(s)"
                + (
                    f", {a['blocks_excluded_contended']} block(s) excluded"
                    if a.get("blocks_excluded_contended")
                    else ""
                )
            )
        if a.get("loadavg_1m"):
            extra.append(
                f"load {a['loadavg_1m']['min']:.1f}-{a['loadavg_1m']['max']:.1f}"
            )
        if c.get("iter_wall_s_median"):
            extra.append(f"{c['iter_wall_s_median']:.2f} s wall per config-iteration")
        lines.append("; ".join(extra))
        lines.append("")
        cpu_col = (
            "CPU s/GiB" if WORKLOADS[c["workload"]].unit == "MB/s" else "CPU s/1k ops"
        )
        lines.append(
            f"| config | median s | thr | ratio | lower {cp}% | adj | ±CI | n | GET | PUT | LIST | free "
            f"| ampl | wasted MiB | resp KiB | link | {cpu_col} | CPU ratio |"
        )
        lines.append(
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
        )
        for cid, e in (a.get("configs") or {}).items():
            if "median_s" not in e:
                lines.append(
                    f"| {cid} | no data ({e.get('errors', 0)} failed iterations) "
                    + "|" * 17
                )
                continue
            vs = e.get("vs_default") or {}
            lower = vs.get("lower")
            hw = vs.get("half_width")
            rq = e.get("requests") or {}
            by = e.get("bytes") or {}
            amp = by.get("amplification")
            wasted = "" if by.get("wasted") is None else f"{by['wasted'] / MiB:.1f}"
            resp = "" if by.get("response") is None else f"{by['response'] / KiB:.1f}"
            if cid == "default":
                verdict = ""
            elif e.get("errors"):
                verdict = "FAIL (errors)"
            elif lower is None:
                verdict = "n<2"
            else:
                verdict = f"{lower:.3f}" + (" ✓" if lower >= margin else "")
                if e.get("methods_disagree"):
                    verdict += " (t/bootstrap disagree)"
            la = e.get("lower_adjusted")
            tags = []
            if a.get("best_static") == cid:
                tags.append("best, exploratory")
            if e.get("same_wire_as_default"):
                tags.append("same wire")
            name = f"{cid}{' (' + '; '.join(tags) + ')' if tags else ''}"
            cpu = e.get("cpu_per_gib", e.get("cpu_per_kop"))
            cr = e.get("cpu_ratio")
            link = e.get("link_utilisation")
            lines.append(
                f"| {name} | {e['median_s']:.4g} | "
                f"{fmt_rate(e['throughput_median'], e['unit'])} {e['unit']} | "
                f"{vs.get('ratio', 1.0):.3f} | {verdict} | "
                f"{'' if la is None else f'{la:.3f}'} | "
                f"{'' if hw is None else f'{math.expm1(hw) * 100:.1f}%'} | {e['n']} | "
                f"{rq.get('get', '')} | {rq.get('put', '')} | {rq.get('list', '')} | {rq.get('free', '')} | "
                f"{'' if amp is None else f'{amp:.2f}'} | {wasted} | {resp} | "
                f"{'' if link is None else f'{link:.0%}'} | "
                f"{'' if cpu is None else f'{cpu:.3g}'} | "
                f"{'' if cr is None else f'{cr:.2f}'} |"
            )
        nz = a.get("noise")
        if nz:
            lines.append("")
            rft = nz.get("rounds_for_target")
            lines.append(
                f"A/A noise: sd(log ratio) {nz['aa_sd_log']:.4f} per pair (df {nz['aa_df']}, "
                f"80% upper limit {nz['aa_sd_upper']:.4f}), A/A ratio {nz['aa_ratio']:.3f} "
                f"(lower {nz['aa_lower']:.3f}); deadband for 5% false changes (t, df {nz['aa_df']}): "
                f"{nz['deadband_n1'] * 100:.1f}% (1 pair), {nz['deadband_n8'] * 100:.1f}% (8), "
                f"{nz['deadband_n32'] * 100:.1f}% (32); pairs to detect a 5% gain (80% power): "
                f"{nz['pairs_to_detect_5pct']}"
                + (f"; rounds for ±{m['target_pct']:.0f}%: {rft}" if rft else "")
                + "."
            )
        lines.append("")
    if doc.get("caps"):
        lines.append(
            "**Cells capped or missing their target:** " + ", ".join(doc["caps"])
        )
        lines.append("")
    if doc.get("skipped"):
        lines.append(
            "**Cells skipped (no longer fitted the budget):** "
            + ", ".join(f"{s['cell']} ({s['reason']})" for s in doc["skipped"])
        )
        lines.append("")
    if doc.get("error"):
        lines.append(f"**Sweep aborted:** {doc['error']}")
        lines.append("")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# orchestration


class NetChanged(RuntimeError):
    """The network profile of the sweep's slot changed under it."""


class DiskLow(RuntimeError):
    """The disk holding the services stayed below the free-space floor."""


def disk_guard(
    min_free_gb: float,
    wait_s: float,
    path: str = "/var/lib/docker" if os.path.isdir("/var/lib/docker") else "/",
    poll_s: float = 10.0,
) -> Callable[[], None]:
    """A check run before every round (outside the timings): wait while
    free space is below ``min_free_gb`` (RustFS frees deleted objects only
    when it purges its trash, on its own timer; a write-heavy loopback cell
    can outrun it by gigabytes), and abort when it does not recover."""

    def guard() -> None:
        deadline = time.monotonic() + wait_s
        while True:
            free = shutil.disk_usage(path).free / 1e9
            if free >= min_free_gb:
                return
            if time.monotonic() >= deadline:
                raise DiskLow(
                    f"{free:.1f} GB free on {path} (< {min_free_gb:.1f} GB) after "
                    f"waiting {wait_s:.0f} s"
                )
            log(f"{free:.1f} GB free on {path}; waiting for the server to free space")
            time.sleep(poll_s)

    return guard


def profile_info(name: str) -> tuple[float, float | None, float | None]:
    """(RTT seconds, download and upload rates bytes/s or None) of a profile."""
    if name == "none":
        return 0.0, None, None
    import netem

    p = netem.load_config().profiles[name]
    down = p.rate_mbit * 1e6 / 8 if p.rate_mbit else None
    up = p.up_mbit * 1e6 / 8 if p.up_mbit else down
    return p.rtt_ms / 1000, down, up


def net_guard(cfg: Any, slot_index: int, applied: Any) -> Callable[[], None]:
    """A check run before every round: the slot's state file and its
    toxiproxy toxics must be what ``netem.apply`` set up (another engineer's
    ``netem.py apply`` on the same slot would switch the profile in place)."""
    import netem

    s = netem.slot(cfg, slot_index)

    def toxics() -> Any:
        if applied.backend != "toxiproxy":
            return None
        tp = netem.Toxiproxy()
        return {
            n: sorted(
                json.dumps(
                    [t.get("type"), t.get("stream"), t.get("attributes")],
                    sort_keys=True,
                )
                for t in v.get("toxics") or []
            )
            for n, v in tp.proxies().items()
            if n.startswith(s.proxy_prefix)
        }

    snap = toxics()

    def guard() -> None:
        state = netem.read_state(s)
        if (
            state is None
            or state.get("applied_at") != applied.applied_at
            or state.get("profile") != applied.profile
        ):
            raise NetChanged(
                f"net slot {slot_index} changed under the sweep: "
                f"{(state or {}).get('profile', {}).get('name')} applied at "
                f"{(state or {}).get('applied_at')}"
            )
        now = toxics()
        if now != snap:
            raise NetChanged(f"toxiproxy toxics of slot {slot_index} changed: {now}")

    return guard


def build_plan(
    profiles: list[str],
    workloads: list[str],
    n_configs: int | dict[str, int],
    rounds: int,
    sc: Scale,
    measured: dict[tuple[str, str], float],
    n_knob: dict[str, int] | None = None,
    knob_factor: float = 1.0,
    pad: bool = False,
) -> list[st.CellPlan]:
    plan = []
    for prof in profiles:
        rtt, rate, _ = profile_info(prof)
        seen_needs: set[str] = set()
        for w in workloads:
            need = WORKLOADS[w].needs
            setup = 0.0
            if need and need not in seen_needs:
                setup = setup_model(w, sc, rtt, rate)
                seen_needs.add(need)
            it = measured.get((prof, w)) or iter_model(w, sc, rtt, rate)
            nc = n_configs[w] if isinstance(n_configs, dict) else n_configs
            nk = (n_knob or {}).get(w, 0)
            plan.append(
                st.CellPlan(prof, w, nc, rounds, it, setup, nk, knob_factor, pad)
            )
    return plan


def print_plan(
    plan: list[st.CellPlan],
    configs: dict[str, list[Config]],
    budget_s: float,
    pilot: int,
) -> None:
    log(f"plan: {len(plan)} cells")
    log(
        f"{'profile':<12} {'workload':<8} {'configs':>7} {'rounds':>6} {'s/iter':>8} {'setup s':>8} {'cell s':>9}  configs"
    )
    for c in plan:
        ids = [x.id for x in configs[c.workload]]
        log(
            f"{c.profile:<12} {c.workload:<8} {c.configs:>7} {c.rounds:>6} {c.iter_s:>8.2f} {c.setup_s:>8.1f} {c.seconds:>9.0f}  "
            f"{', '.join(ids[:4])}{' ...' if len(ids) > 4 else ''}"
        )
    total = st.plan_seconds(plan)
    pilot_total = st.plan_seconds([replace(c, rounds=pilot) for c in plan])
    log(
        f"estimate: {total / 60:.1f} min at max rounds, {pilot_total / 60:.1f} min for the pilots only; budget {budget_s / 60:.0f} min"
    )


def finish_decision(
    analysis: dict[str, Any], dec: dict[str, Any], a: argparse.Namespace, blocks: int
) -> list[float]:
    """The final block sds of the comparisons that miss the precision or
    the power target (empty when every comparison meets them)."""
    miss = []
    for cid, e in (analysis.get("configs") or {}).items():
        vs = e.get("vs_default")
        if cid == "default" or not vs or vs.get("sd_log") is None:
            continue
        s = vs["sd_log"]
        need_p = st.units_for_power(
            s, a.margin, a.plan_ratio, a.conf, a.power, n_min=2, n_max=10_000
        )
        if not e.get("half_width_ok", True) or need_p > blocks:
            miss.append(s)
    return miss


def run_cell(
    wp: Any,
    prof: str,
    w: str,
    configs: list[Config],
    a: argparse.Namespace,
    cell_budget_s: float,
    guard: Callable[[], None] | None = None,
    rtt_s: float = 0.0,
    rate_bps: float | None = None,
    rate_up_bps: float | None = None,
) -> dict[str, Any]:
    cell: dict[str, Any] = {
        "profile": prof,
        "workload": w,
        "configs": [c.to_json() for c in configs],
        "rtt_s": rtt_s,
        "rate_bps": rate_bps,
        "rate_up_bps": rate_up_bps,
        "rounds": [],
    }
    t_cell = time.monotonic()
    wp.reset()
    default = configs[0]
    # the pad runs the default's settings under its own id, so with warm
    # instances it never adds history to a measured config's instance
    pad_cfg = Config("pad", dict(default.fs), dict(default.open), dict(default.cache))

    def analyse() -> dict[str, Any]:
        return analyse_cell(
            cell, a.ci_target, a.conf, a.margin, a.exclude_contended, a.contention_psi
        )

    def one_round(rnd: int, warmup: bool) -> None:
        if guard is not None:
            guard()
        order = st.round_order(len(configs), max(rnd, 0), seed=a.seed)
        seed = a.seed + 1000 * rnd
        pid = wp.pid() if hasattr(wp, "pid") else None
        c0 = sample_cpu(pid)
        rec: dict[str, Any] = {
            "round": rnd,
            "warmup": warmup,
            "order": [configs[i].id for i in order],
            "loadavg_before": list(os.getloadavg()),
            "started_at": time.time(),
            "results": {},
        }
        if a.pad and not warmup:
            # untimed: absorbs whatever the round boundary does to the
            # first iteration (a pause, the previous round's deletes)
            pad = wp.run(w, pad_cfg, seed)
            rec["pad"] = {
                "config": pad_cfg.id,
                "time_s": pad.get("time_s"),
                "error": pad.get("error"),
            }
        for i in order:
            r = wp.run(w, configs[i], seed)
            if "error" in r:
                log(f"{prof}/{w}/{configs[i].id} round {rnd}: ERROR {r['error']}")
            rec["results"][configs[i].id] = r
        rec["flush"] = wp.flush()
        rec["loadavg_after"] = list(os.getloadavg())
        rec["contention"] = contention(c0, sample_cpu(pid))
        rec["wall_s"] = time.time() - rec["started_at"]
        cell["rounds"].append(rec)
        if not warmup:
            ts = [x["time_s"] for x in rec["results"].values() if "time_s" in x]
            log(
                f"{prof}/{w} round {rnd}: {rec['wall_s']:.1f} s, load {rec['loadavg_before'][0]:.1f}, "
                f"psi {rec['contention'].get('psi_some_share', float('nan')):.2f}, "
                f"default {rec['results'].get(default.id, {}).get('time_s', float('nan')):.3f} s, "
                f"min {min(ts) if ts else float('nan'):.3f} s"
            )

    def per_round_s() -> float:
        timed = [r for r in cell["rounds"] if not r.get("warmup")]
        return statistics.median(r["wall_s"] for r in timed) if timed else 1.0

    def allowed_blocks(done: int) -> int:
        remaining = cell_budget_s - (time.monotonic() - t_cell)
        return done + max(0, int(remaining // max(2 * per_round_s(), 1e-6)))

    one_round(-1, warmup=True)  # one untimed iteration per config
    for rnd in range(a.pilot):
        one_round(rnd, warmup=False)
    pilot_blocks = a.pilot // 2
    # run-count selection from the pilot's block-level variance
    pre = analyse()
    sds = [
        (e.get("vs_default") or {}).get("sd_log")
        for cid, e in pre["configs"].items()
        if cid != "default"
    ]
    max_blocks = a.max_rounds // 2
    dec = st.choose_blocks(
        sds,
        pilot_blocks,
        a.ci_target,
        max_blocks,
        allowed_blocks(pilot_blocks),
        a.conf,
        a.margin,
        a.plan_ratio,
        a.power,
        a.sd_conf,
    ).to_json()
    if dec["capped"]:
        log(f"{prof}/{w}: {dec['reason']}")
    done = pilot_blocks
    for rnd in range(2 * done, 2 * dec["planned"]):
        one_round(rnd, warmup=False)
    done = max(done, dec["planned"])
    # Re-check with the final sd: a pilot that looked quiet can under-plan.
    # Extend once within the caps, then report a miss instead of hiding it.
    # A cell capped from the start already says so; its miss is the cap's.
    miss = [] if dec["capped"] else finish_decision(analyse(), dec, a, done)
    if miss:
        need = max(
            max(
                st.units_for_power(
                    s, a.margin, a.plan_ratio, a.conf, a.power, n_min=done, n_max=10_000
                ),
                st.rounds_needed(s, a.ci_target, a.conf, n_min=done, n_max=10_000)
                if a.ci_target > 0
                else done,
            )
            for s in miss
        )
        more = min(need, max_blocks, allowed_blocks(done))
        if more > done:
            log(f"{prof}/{w}: sd grew after the pilot, extending to {2 * more} rounds")
            for rnd in range(2 * done, 2 * more):
                one_round(rnd, warmup=False)
            dec["extended_to"] = more
            done = more
        if finish_decision(analyse(), dec, a, done):
            dec["target_missed"] = True
            dec["reason"] = (
                f"TARGET MISSED (sd grew after the pilot: {2 * done} rounds run, "
                f"about {2 * need} needed"
                + ("; max_rounds" if done >= max_blocks else "")
                + ")"
            )
            log(f"{prof}/{w}: {dec['reason']}")
    dec["planned"] = done
    dec["rounds"] = 2 * done
    cell["rounds_decision"] = dec
    timed = [r for r in cell["rounds"] if not r.get("warmup")]
    times = [x["time_s"] for r in timed for x in r["results"].values() if "time_s" in x]
    cell["iter_s_median"] = statistics.median(times) if times else None
    iters = len(configs) + (1 if a.pad else 0)
    cell["iter_wall_s_median"] = per_round_s() / iters if timed else None
    cell["round_s_median"] = per_round_s() if timed else None
    cell["wall_s"] = time.monotonic() - t_cell
    cell["analysis"] = analyse()
    return cell


def start_worker(
    a: argparse.Namespace, prof: str, root: str, sc: Scale
) -> tuple[WorkerProc, Any]:
    """Start the worker, inside the profile's namespace for a net profile.
    Returns (worker, netem state or None)."""
    cmd = [
        a.python,
        str(Path(__file__).resolve()),
        "--worker",
        "--target",
        a.target,
        "--root",
        root,
        "--scale-json",
        json.dumps(sc.to_json()),
        "--instances",
        a.instances,
        "--teardown",
        a.teardown,
    ]
    env = dict(os.environ)
    applied = None
    if prof != "none":
        import netem

        cfg = netem.load_config()
        applied = netem.apply(cfg, prof, a.net_slot, backend=a.net_backend)
        log(f"net profile {prof}: {applied.netns}, delay backend {applied.backend}")
        cmd = [*netem.exec_prefix(applied.netns), *cmd]
        env = netem.inner_env(applied, env)
    return WorkerProc(cmd, env, a.iter_timeout), applied


NET_TARGETS = {"s3", "gcs", "azure", "smb", "smb-enc", "sftp"}

ROOT_RE = re.compile(r"^fsbench-sweep-(\d{8}t\d{6}z)-\d+")


def utc_stamp() -> str:
    return _dt.datetime.now(_dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def root_name(stamp: str) -> str:
    """The scratch name of one sweep (its roots add ``-fsfast``)."""
    return f"fsbench-sweep-{stamp.lower()}-{os.getpid()}"


def _parent_of(target: str, local_dir: str) -> str:
    import run

    root, _ = run.Target(target, "x", Path(local_dir), None).py_root("fsfast")
    return root.rsplit("/", 1)[0] if "/" in root else ""


def remove_root(target: str, root: str) -> None:
    """Remove one scratch root with the Python filesystem (no fsf needed)."""
    if target == "memory":
        return
    if target == "local":
        shutil.rmtree(root, ignore_errors=True)
        return
    import pyworker

    fs = pyworker.make_fs(target, "fsfast")
    try:
        if fs.exists(root):
            fs.rm(root, recursive=True)
            if fs.exists(root):  # an empty bucket stays after a recursive rm
                fs.rmdir(root)
    except FileNotFoundError:
        pass


def sweep_stale(target: str, local_dir: str, max_age_h: float = 12.0) -> list[str]:
    """Remove scratch roots of earlier sweeps (``fsbench-sweep-<stamp>-*``)
    older than ``max_age_h`` hours: a killed orchestrator cannot clean up."""
    if target == "memory":
        return []
    parent = _parent_of(target, local_dir)
    now = _dt.datetime.now(_dt.timezone.utc)
    if target == "local":
        names = [str(Path(parent) / n) for n in os.listdir(parent or "/")]
    else:
        import pyworker

        fs = pyworker.make_fs(target, "fsfast")
        try:
            names = [str(n).rstrip("/") for n in fs.ls(parent, detail=False)]
        except FileNotFoundError:
            return []
    gone = []
    for p in names:
        m = ROOT_RE.match(p.rsplit("/", 1)[-1])
        if not m:
            continue
        born = _dt.datetime.strptime(m.group(1).upper(), "%Y%m%dT%H%M%SZ").replace(
            tzinfo=_dt.timezone.utc
        )
        if (now - born).total_seconds() > max_age_h * 3600:
            log(f"removing stale scratch root {p}")
            try:
                remove_root(target, p)
                gone.append(p)
            except Exception as e:  # noqa: BLE001 - best effort
                log(f"could not remove {p}: {type(e).__name__}: {e}")
    return gone


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--root", help=argparse.SUPPRESS)
    ap.add_argument("--scale-json", help=argparse.SUPPRESS)
    ap.add_argument(
        "--target",
        default="memory",
        help="s3 (the baseline), memory or local (smoke); other bench targets untested",
    )
    ap.add_argument(
        "-w",
        "--workloads",
        default="W1r,W1w,W2,W3,W3c,W4r,W4w,W5,W5d,W6",
        help=f"comma list of {','.join(WORKLOADS)}",
    )
    ap.add_argument(
        "--knob",
        action="append",
        default=[],
        metavar="NAME=SPEC",
        help="a swept knob (at most 3); see the module doc",
    )
    ap.add_argument(
        "--all-knobs",
        action="store_true",
        help="sweep every knob in every cell, even where it cannot act (KNOB_ACTS)",
    )
    ap.add_argument(
        "--candidate",
        metavar="CONFIG",
        help="a pre-specified config id (e.g. cache.request_size=16M): adds its "
        "verdict over all cells (lower bound >= margin in each, no errors)",
    )
    ap.add_argument(
        "--no-aa", action="store_true", help="no A/A control config (no noise estimate)"
    )
    ap.add_argument(
        "--profiles",
        default="none",
        help="comma list of bench/netem/profiles.toml names, or none (loopback). The baseline uses rtt20-1g,rtt80-100m",
    )
    ap.add_argument("--net-slot", type=int, default=0)
    ap.add_argument(
        "--net-backend",
        default="toxiproxy",
        choices=["auto", "netem", "toxiproxy"],
        help="delay backend (toxiproxy is the validated one)",
    )
    ap.add_argument(
        "--net-keep", action="store_true", help="leave the last profile applied"
    )
    ap.add_argument("--scale", default="default", choices=sorted(SCALES))
    ap.add_argument(
        "--scale-set",
        action="append",
        default=[],
        metavar="FIELD=N",
        help="override a Scale field, e.g. w6_ops=500",
    )
    ap.add_argument(
        "--instances",
        default="fresh",
        choices=["fresh", "warm"],
        help="fresh: a new filesystem instance per iteration (equal client state); "
        "warm: one per config, reset per cell",
    )
    ap.add_argument(
        "--teardown",
        default="immediate",
        choices=["deferred", "immediate"],
        help="delete written data right after the timing (default) or at the end of the round",
    )
    ap.add_argument(
        "--min-free-gb",
        type=float,
        default=6.0,
        help="before each round, wait (up to --disk-wait s) while the disk holding "
        "the services has less free space than this, then abort",
    )
    ap.add_argument("--disk-wait", type=float, default=600.0)
    ap.add_argument(
        "--no-pad",
        dest="pad",
        action="store_false",
        help="no untimed pad iteration at the start of each round",
    )
    ap.add_argument(
        "--pilot",
        type=int,
        default=6,
        help="pilot rounds per cell (even, >= 4: two rounds make a block)",
    )
    ap.add_argument(
        "--target-pct",
        type=float,
        default=3.0,
        help="wanted CI half-width of each ratio, percent (0: no precision target)",
    )
    ap.add_argument("--conf", type=float, default=0.90)
    ap.add_argument(
        "--margin",
        type=float,
        default=0.95,
        help="a config passes when its lower bound of config / default is at least this",
    )
    ap.add_argument(
        "--plan-ratio",
        type=float,
        default=1.0,
        help="true ratio at which a config should pass with --power (run-count planning)",
    )
    ap.add_argument("--power", type=float, default=0.80)
    ap.add_argument(
        "--sd-conf",
        type=float,
        default=0.80,
        help="plan from this upper confidence limit of the pilot's sd",
    )
    ap.add_argument("--max-rounds", type=int, default=12)
    ap.add_argument(
        "--exclude-contended",
        action="store_true",
        help="leave blocks with a CPU-contended round out of the analysis",
    )
    ap.add_argument(
        "--contention-psi",
        type=float,
        default=CONTENTION_PSI,
        help="PSI cpu 'some' share of a round's wall time that marks it contended",
    )
    ap.add_argument(
        "--budget",
        type=float,
        default=60.0,
        help="minutes; refuse to start beyond it (see --force); also caps rounds at run time",
    )
    ap.add_argument(
        "--knob-cost-factor",
        type=float,
        default=1.5,
        help="estimate knob configs at this multiple of the default's iteration time",
    )
    ap.add_argument(
        "--force",
        action="store_true",
        help="start even if the estimate exceeds --budget",
    )
    ap.add_argument(
        "--plan", action="store_true", help="print the plan and estimate, run nothing"
    )
    ap.add_argument(
        "--estimates",
        type=Path,
        nargs="*",
        default=[],
        help="plan from earlier sweep documents' measured seconds",
    )
    ap.add_argument(
        "--stale-hours",
        type=float,
        default=12.0,
        help="remove fsbench-sweep-* scratch roots older than this at start-up",
    )
    ap.add_argument("--seed", type=int, default=0x5EED)
    ap.add_argument("--python", default=sys.executable)
    ap.add_argument(
        "--iter-timeout", type=float, default=1800, help="seconds per config-iteration"
    )
    ap.add_argument(
        "--local-dir",
        default=os.environ.get("FSFAST_BENCH_LOCAL_DIR") or tempfile.gettempdir(),
    )
    ap.add_argument("--out", default=str(HERE / "results" / "raw"))
    ap.add_argument("--label", default="")
    ap.add_argument(
        "--report", type=Path, help="only re-render the Markdown of a sweep document"
    )
    return ap


def args_for(argv: list[str]) -> argparse.Namespace:
    """Parsed and checked arguments (also used by the tests)."""
    a = build_parser().parse_args(argv)
    a.ci_target = a.target_pct / 100  # the CI half-width target, a fraction
    if not a.worker and not a.report:
        if a.pilot < 4 or a.pilot % 2:
            sys.exit("--pilot must be even and >= 4 (two blocks of two rounds)")
        if a.max_rounds < a.pilot or a.max_rounds % 2:
            sys.exit("--max-rounds must be even and >= --pilot")
        if not 0.5 < a.conf < 1 or not 0 < a.margin <= 1:
            sys.exit("--conf must be in (0.5, 1) and --margin in (0, 1]")
    return a


def main(argv: list[str] | None = None) -> int:
    a = args_for(sys.argv[1:] if argv is None else argv)

    if a.worker:
        return worker_main(a)
    if a.report:
        print(report(json.loads(a.report.read_text())))
        return 0

    target_name = a.target.strip()
    workloads = [w.strip() for w in a.workloads.split(",") if w.strip()]
    bad = [w for w in workloads if w not in WORKLOADS]
    if bad:
        sys.exit(f"unknown workload(s) {bad} (known: {', '.join(WORKLOADS)})")
    try:
        knobs = [parse_knob(k) for k in a.knob]
        grid(knobs, aa=not a.no_aa)  # validates count and duplicates
        if not a.all_knobs:
            check_applicability(knobs, workloads)
        configs = {
            w: cell_configs(knobs, w, aa=not a.no_aa, all_knobs=a.all_knobs)
            for w in workloads
        }
    except ValueError as e:
        sys.exit(str(e))
    if a.candidate and a.candidate not in {c.id for c in grid(knobs)}:
        sys.exit(f"--candidate {a.candidate!r} is not a config of the grid")
    sc = SCALES[a.scale]
    if a.scale_set:
        over = {}
        for s in a.scale_set:
            k, _, v = s.partition("=")
            if k not in Scale.__dataclass_fields__:
                sys.exit(f"--scale-set: unknown field {k!r}")
            over[k] = parse_size(v)
        sc = replace(sc, **over)
    profiles = [p.strip() for p in a.profiles.split(",") if p.strip()]
    if any(p != "none" for p in profiles) and target_name not in NET_TARGETS:
        sys.exit(f"network profiles shape only {', '.join(sorted(NET_TARGETS))}")
    if any(p != "none" for p in profiles):
        import netem

        known = netem.load_config().profiles
        badp = [p for p in profiles if p != "none" and p not in known]
        if badp:
            sys.exit(f"unknown profile(s) {badp} (known: none, {', '.join(known)})")

    measured = load_estimates(a.estimates) if a.estimates else {}
    n_aa = 0 if a.no_aa else 1
    plan = build_plan(
        profiles,
        workloads,
        {w: len(c) for w, c in configs.items()},
        a.max_rounds,
        sc,
        measured,
        n_knob={w: len(c) - 1 - n_aa for w, c in configs.items()},
        knob_factor=a.knob_cost_factor,
        pad=a.pad,
    )
    budget_s = a.budget * 60
    print_plan(plan, configs, budget_s, a.pilot)
    est = st.plan_seconds(plan)
    if a.plan:
        return 0
    if est > budget_s and not a.force:
        log(
            f"REFUSED: estimate {est / 60:.1f} min exceeds the budget of {a.budget:.0f} min "
            "(fewer configs/workloads/rounds, a larger --budget, or --force)"
        )
        return 2

    import run

    if target_name != "memory" and target_name != "local":
        why = run.available(target_name) or run.service_problem(target_name)
        if why:
            sys.exit(f"{target_name}: {why}")
    if any(p != "none" for p in profiles):
        import netem

        state = netem.read_state(netem.slot(netem.load_config(), a.net_slot))
        if state is not None:
            sys.exit(
                f"net slot {a.net_slot} is in use ({state.get('profile', {}).get('name')}, "
                f"applied {state.get('applied_at')}); pick another --net-slot or remove it"
            )

    stale = sweep_stale(target_name, a.local_dir, a.stale_hours)
    stamp = utc_stamp()
    unique = root_name(stamp)
    tgt = run.Target(target_name, unique, Path(a.local_dir), None)
    root, _ = tgt.py_root("fsfast")
    doc: dict[str, Any] = {
        "meta": {
            "kind": "sweep",
            "version": 2,
            "created_at": stamp,
            "label": a.label,
            "target": target_name,
            "scale_name": a.scale,
            "scale": sc.to_json(),
            "knobs": [
                f"{k.label}={','.join(fmt_value(v) for v in k.values)}" for k in knobs
            ],
            "configs": {w: [c.to_json() for c in cs] for w, cs in configs.items()},
            "candidate": a.candidate,
            "profiles": profiles,
            "pilot": a.pilot,
            "target_pct": a.target_pct,
            "conf": a.conf,
            "margin": a.margin,
            "plan_ratio": a.plan_ratio,
            "power": a.power,
            "sd_conf": a.sd_conf,
            "max_rounds": a.max_rounds,
            "budget_min": a.budget,
            "instances": a.instances,
            "teardown": a.teardown,
            "pad": a.pad,
            "exclude_contended": a.exclude_contended,
            "estimate_s": est,
            "plan": [c.to_json() for c in plan],
            "stale_removed": stale,
            "git": run.git_info(),
            "machine": run.machine(),
            "argv": sys.argv[1:] if argv is None else argv,
        },
        "cells": [],
        "caps": [],
        "skipped": [],
    }
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    stem = f"sweep-{stamp}{'-' + a.label if a.label else ''}"
    path = out / f"{stem}.json"
    t0 = time.monotonic()
    failed = False
    interrupted: BaseException | None = None
    workers_clean = True
    setup_done: dict[str, set[str]] = {}
    try:
        for prof in profiles:
            rtt, rate, rate_up = profile_info(prof)
            wp, applied = start_worker(a, prof, root, sc)
            guards = [disk_guard(a.min_free_gb, a.disk_wait)]
            if applied is not None:
                import netem

                doc["meta"].setdefault("net", {})[prof] = applied.to_json()
                guards.append(net_guard(netem.load_config(), a.net_slot, applied))

            def guard(gs: list[Callable[[], None]] = guards) -> None:
                for g in gs:
                    g()

            try:
                for w in workloads:
                    done = {(x["profile"], x["workload"]) for x in doc["cells"]} | {
                        tuple(s["cell"].split("/", 1)) for s in doc["skipped"]
                    }
                    rest = [c for c in plan if (c.profile, c.workload) not in done]
                    mine = next(
                        c for c in rest if c.profile == prof and c.workload == w
                    )
                    left = budget_s - (time.monotonic() - t0)
                    # the least this cell costs: its data, the warm-up and the pilot
                    need = WORKLOADS[w].needs
                    setup = (
                        mine.setup_s
                        if need and need not in setup_done.get(prof, set())
                        else 0.0
                    )
                    minimum = setup + st.plan_seconds(
                        [replace(mine, rounds=a.pilot, setup_s=0.0)]
                    )
                    if minimum > left:
                        why = (
                            f"pilot needs ~{minimum:.0f} s, {max(0.0, left):.0f} s left"
                        )
                        log(f"== {prof} / {w}: SKIPPED ({why})")
                        doc["skipped"].append({"cell": f"{prof}/{w}", "reason": why})
                        continue
                    fits = [c for c in rest if c.seconds > 0]
                    share = left * mine.seconds / max(1e-9, st.plan_seconds(fits))
                    share = max(share, minimum)
                    log(
                        f"== {prof} / {w}: {len(configs[w])} configs, cell budget {share:.0f} s"
                    )
                    cell = run_cell(
                        wp, prof, w, configs[w], a, share, guard, rtt, rate, rate_up
                    )
                    if need:
                        setup_done.setdefault(prof, set()).add(need)
                    doc["cells"].append(cell)
                    dec = cell.get("rounds_decision") or {}
                    if dec.get("capped") or dec.get("target_missed"):
                        doc["caps"].append(f"{prof}/{w}")
                    an = cell["analysis"]
                    if an.get("rounds_with_errors") or not (
                        an.get("net_check") or {}
                    ).get("ok", True):
                        failed = True
                    path.with_suffix(".partial.json").write_text(json.dumps(doc) + "\n")
            finally:
                wp.close()
                workers_clean = workers_clean and wp.clean_exit
                if applied is not None and not (a.net_keep and prof == profiles[-1]):
                    import netem

                    netem.remove(netem.load_config(), a.net_slot)
    except Exception as e:  # noqa: BLE001 - recorded in the document
        log(f"ERROR {type(e).__name__}: {e}")
        doc["error"] = f"{type(e).__name__}: {e}"
        failed = True
        workers_clean = False
    except BaseException as e:  # noqa: BLE001 - KeyboardInterrupt etc.: clean up, re-raise
        log(f"INTERRUPTED {type(e).__name__}")
        doc["error"] = f"{type(e).__name__}: {e}"
        interrupted = e
        workers_clean = False
    finally:
        if not workers_clean:
            # the worker normally removes its data on quit; when it could
            # not (killed, crashed, interrupted), remove the root from here
            try:
                remove_root(target_name, root)
            except Exception as e:  # noqa: BLE001
                log(f"cleanup of {root}: {type(e).__name__}: {e}")
            fsf = run.find_fsf(None)
            if fsf and target_name not in ("memory",):
                doc["swept"] = run.sweep(fsf, tgt, ["fsfast"])
        if a.candidate:
            doc["candidate_verdict"] = candidate_verdict(
                doc["cells"], a.candidate, a.margin
            )
        doc["wall_s"] = time.monotonic() - t0
        doc["meta"]["loadavg_end"] = list(os.getloadavg())
        path.write_text(json.dumps(doc, indent=1) + "\n")
        path.with_suffix(".partial.json").unlink(missing_ok=True)
        md = report(doc)
        path.with_suffix(".md").write_text(md + "\n")
        print(md)
        log(f"wrote {path} and {path.with_suffix('.md')}")
    if interrupted is not None:
        raise interrupted
    if failed:
        return 1
    return 3 if doc["skipped"] else 0


if __name__ == "__main__":
    sys.exit(main())
