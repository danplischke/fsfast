#!/usr/bin/env python3
"""Per-crate coverage table and the coverage floor check.

Reads the JSON summary that `cargo llvm-cov report --json --summary-only`
writes (LLVM's `llvm-cov export -summary-only` format) and:

* prints a Markdown table of line and region coverage per crate (and the
  total) to stdout, for $GITHUB_STEP_SUMMARY;
* with --lowest N, also lists the N files with the lowest line coverage;
* with --baseline FILE, fails (exit 1) when the total line coverage is more
  than --tolerance points (default 2.0) below the baseline's `line` value.

The baseline file is `key = value` lines (`#` comments allowed); see
.github/coverage-baseline.txt and docs/verification/coverage.md.

Usage:
  cargo llvm-cov report --json --summary-only --output-path cov.json
  .github/scripts/coverage-report.py cov.json --baseline .github/coverage-baseline.txt
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

CRATE_RE = re.compile(r"(?:^|/)(crates/[^/]+|fuzz/targets)/")


def crate_of(filename: str) -> str:
    m = CRATE_RE.search(filename)
    if not m:
        return "(other)"
    return m.group(1).removeprefix("crates/")


def pct(covered: int, count: int) -> float:
    return 100.0 * covered / count if count else 100.0


def read_baseline(path: Path) -> dict[str, float]:
    out: dict[str, float] = {}
    for raw in path.read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        key, _, value = line.partition("=")
        out[key.strip()] = float(value.strip())
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("json", type=Path, help="cargo llvm-cov --json --summary-only output")
    ap.add_argument("--baseline", type=Path, help="baseline file with `line = <percent>`")
    ap.add_argument("--tolerance", type=float, default=2.0, help="allowed drop in points")
    ap.add_argument("--lowest", type=int, default=0, help="also list the N lowest-covered files")
    args = ap.parse_args()

    data = json.loads(args.json.read_text())["data"][0]
    per_crate: dict[str, dict[str, int]] = defaultdict(lambda: defaultdict(int))
    files = []
    for f in data["files"]:
        s = f["summary"]
        c = per_crate[crate_of(f["filename"])]
        c["lines"] += s["lines"]["count"]
        c["lines_cov"] += s["lines"]["covered"]
        c["regions"] += s["regions"]["count"]
        c["regions_cov"] += s["regions"]["covered"]
        files.append((f["filename"], s["lines"]["count"], s["lines"]["covered"]))

    t = data["totals"]
    total_line = t["lines"]["percent"]
    total_region = t["regions"]["percent"]

    print("| crate | lines | line cover | regions | region cover |")
    print("|---|---:|---:|---:|---:|")
    for name in sorted(per_crate):
        c = per_crate[name]
        print(
            f"| {name} | {c['lines']} | {pct(c['lines_cov'], c['lines']):.2f}% "
            f"| {c['regions']} | {pct(c['regions_cov'], c['regions']):.2f}% |"
        )
    print(
        f"| **total** | {t['lines']['count']} | **{total_line:.2f}%** "
        f"| {t['regions']['count']} | **{total_region:.2f}%** |"
    )

    if args.lowest:
        print()
        print(f"Lowest line coverage (files with at least 20 lines):")
        print()
        print("| file | lines | line cover |")
        print("|---|---:|---:|")
        ranked = sorted(
            (x for x in files if x[1] >= 20), key=lambda x: (pct(x[2], x[1]), -x[1])
        )
        for name, count, cov in ranked[: args.lowest]:
            short = name[name.find("crates/") :] if "crates/" in name else name
            print(f"| {short} | {count} | {pct(cov, count):.2f}% |")

    if args.baseline:
        base = read_baseline(args.baseline)
        floor = base["line"] - args.tolerance
        print()
        print(
            f"Line coverage {total_line:.2f}% (baseline {base['line']:.2f}%, "
            f"floor {floor:.2f}%)."
        )
        if total_line < floor:
            print(
                f"::error::total line coverage {total_line:.2f}% is more than "
                f"{args.tolerance} points below the baseline {base['line']:.2f}% "
                f"({args.baseline})",
                file=sys.stderr,
            )
            return 1
        if total_line > base["line"] + args.tolerance:
            print(
                f"::notice::line coverage rose to {total_line:.2f}%; consider "
                f"raising the baseline in {args.baseline}",
                file=sys.stderr,
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
