#!/usr/bin/env python3
"""Before/after table for the A0b benchmark evidence (docs/BENCHMARKS.md,
"A0b before/after").

    python bench/a0b_compare.py bench/results/a0b > table.md

Reads every ``bench/run.py`` document under DIR whose ``meta.label`` starts
with ``a0b-before`` or ``a0b-after`` (several rounds of each, interleaved),
pools the timed iterations of each (net profile, target, implementation,
workload, name) cell per side, and prints one Markdown row per cell:

* median MB/s (or ops/s) before and after, from the pooled iteration times;
* the spread of each side: min-max of the per-iteration throughput and the
  coefficient of variation of the iteration times;
* the change of the medians and a verdict. A cell is **within noise** when
  the change of the medians is no larger than the larger of the two sides'
  interquartile ranges (relative to the median) and the two min-max ranges
  overlap; otherwise it is flagged ``faster``/``slower``.
"""

from __future__ import annotations

import argparse
import json
import statistics
from collections import defaultdict
from pathlib import Path

Cell = tuple[str, str, str, str, str]


def _quantiles(xs: list[float]) -> tuple[float, float]:
    if len(xs) < 2:
        return xs[0], xs[0]
    q = statistics.quantiles(xs, n=4, method="inclusive")
    return q[0], q[2]


def load(root: Path) -> dict[Cell, dict[str, list[float]]]:
    """cell -> side -> per-iteration throughput (units per second)."""
    out: dict[Cell, dict[str, list[float]]] = defaultdict(lambda: defaultdict(list))
    for p in sorted(root.rglob("*.json")):
        if p.name.endswith(".partial.json"):
            continue
        try:
            doc = json.loads(p.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        label = (doc.get("meta") or {}).get("label") or ""
        side = (
            "before"
            if label.startswith("a0b-before")
            else "after"
            if label.startswith("a0b-after")
            else None
        )
        if side is None:
            continue
        np = (doc.get("meta") or {}).get("net_profile") or {}
        net = (np.get("profile") or {}).get("name") or np.get("name") or "loopback"
        for run in doc.get("runs", []):
            for r in run.get("results", []):
                times = r.get("times_s") or []
                # The unit run.py's report shows (`metric()`): MB/s for the
                # large-transfer workloads, ops/s for the small-file ones.
                if r.get("workload") in ("W1", "W2", "W6", "W7") and r.get(
                    "bytes_per_iter"
                ):
                    unit, work, scale = "MB/s", r["bytes_per_iter"], 1e6
                else:
                    unit, work, scale = "ops/s", r.get("ops_per_iter"), 1.0
                if not times or not work:
                    continue
                key = (
                    net,
                    run["target"],
                    run["impl"],
                    f"{r['workload']} {r['name']}",
                    unit,
                )
                out[key][side].extend(work / t / scale for t in times if t > 0)
    return out


def verdict(b: list[float], a: list[float]) -> tuple[float, str]:
    mb, ma = statistics.median(b), statistics.median(a)
    change = (ma - mb) / mb
    qb, qa = _quantiles(b), _quantiles(a)
    iqr = max((qb[1] - qb[0]) / mb, (qa[1] - qa[0]) / ma)
    overlap = min(b) <= max(a) and min(a) <= max(b)
    if abs(change) <= iqr and overlap:
        return change, "within noise"
    return change, "faster" if change > 0 else "slower"


def table(cells: dict[Cell, dict[str, list[float]]]) -> str:
    rows = [
        "| net | target | impl | workload | unit | n before/after | median before | median after | change | spread before (min-max, CV) | spread after (min-max, CV) | verdict |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for key in sorted(cells):
        sides = cells[key]
        b, a = sides.get("before", []), sides.get("after", [])
        if not b or not a:
            continue
        change, v = verdict(b, a)

        def spread(xs: list[float]) -> str:
            cv = statistics.pstdev(xs) / statistics.mean(xs) if len(xs) > 1 else 0.0
            return f"{min(xs):.4g}-{max(xs):.4g}, {cv * 100:.1f}%"

        net, target, impl, work, unit = key
        rows.append(
            f"| {net} | {target} | {impl} | {work} | {unit} | {len(b)}/{len(a)} | "
            f"{statistics.median(b):.4g} | {statistics.median(a):.4g} | {change * 100:+.1f}% | "
            f"{spread(b)} | {spread(a)} | {v} |"
        )
    return "\n".join(rows) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("dir", type=Path)
    args = ap.parse_args()
    print(table(load(args.dir)), end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
