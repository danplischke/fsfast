#!/usr/bin/env python3
"""Shared-state site list for the concurrency checkers (docs/DST_PLAN.md
section 4.6, docs/dst/contract.md).

The deterministic simulation runs a world on one thread, so code between two
`await`s is atomic there but not in production. Every type that holds a
synchronous lock, an atomic or an `UnsafeCell` (or a process-global static
of that kind) is a place where two threads can interleave. This script lists
those sites mechanically from fsfast's production sources, and compares the
list with the checked-in docs/dst/shared-state-sites.txt, where each site
carries a status:

    todo                 not yet looked at
    planned: <where>     a model is planned (plan section, issue)
    model: <path>        covered by a shuttle/loom model at <path>
    waiver: <reason>     needs no model, and why

A site is "shared" when its type appears inside an `Arc<...>` anywhere in
production code (`arc`), or it is a static (`static`); `-` means the script
saw neither (it may still be shared through a containing type).

Usage:
    sites.py            compare; warn about new and vanished sites (exit 0)
    sites.py --strict   compare; exit 1 if a site is new or has no status
    sites.py --write    regenerate the file, keeping existing statuses

Warn-only in Phase 0: CI runs it without --strict.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lint  # noqa: E402  (shared file walker and test-code stripping)

ROOT = lint.ROOT
LIST = os.path.join(ROOT, "docs", "dst", "shared-state-sites.txt")

PRIMS = re.compile(
    r"\b(?:(?:std::sync|parking_lot|tokio::sync)::)?"
    r"(Mutex|RwLock|Condvar|ReentrantMutex|Atomic(?:Bool|U8|U16|U32|U64|Usize|I8|I16|I32|I64|Isize|Ptr)"
    r"|UnsafeCell|OnceLock|OnceCell|LazyLock|Notify|Semaphore)\b"
)
STRUCT = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(struct|enum|union)\s+(\w+)")
STATIC = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?static\s+(?:mut\s+)?([A-Z_0-9]+)\s*:\s*(.*)")
ARC = re.compile(r"\bArc\s*<\s*(?:[\w:]+::)?(\w+)")
USE = re.compile(r"^\s*use\s+(parking_lot|tokio::sync|std::sync)\b(.*)")


def source(path: str) -> list[str]:
    """Lines of `path` with `#[cfg(test)]` items blanked (as lint does)."""
    with open(os.path.join(ROOT, path), encoding="utf-8") as fh:
        lines = fh.read().split("\n")
    i = 0
    while i < len(lines):
        if lint.TEST_MOD.match(lines[i]):
            depth, opened, j = 0, False, i
            while j < len(lines):
                code = lint.strip_strings(lines[j])
                depth += code.count("{") - code.count("}")
                opened = opened or "{" in code
                if (opened and depth <= 0) or (not opened and code.rstrip().endswith(";")):
                    break
                j += 1
            for k in range(i, min(j + 1, len(lines))):
                lines[k] = ""
            i = j
        i += 1
    return [lint.strip_strings(l) for l in lines]


def origin_map(lines: list[str]) -> dict[str, str]:
    """`Mutex` -> `parking_lot` etc., from the file's `use` lines."""
    out: dict[str, str] = {}
    for l in lines:
        m = USE.match(l)
        if not m:
            continue
        for name in re.findall(r"\b([A-Z]\w+)\b", m.group(2)):
            out.setdefault(name, m.group(1))
    return out


def qualify(raw: str, prim: str, origins: dict[str, str]) -> str:
    if "::" in raw:
        return raw
    if prim.startswith("Atomic"):
        return "atomic::" + prim
    return f"{origins.get(prim, '?')}::{prim}"


def item_body(lines: list[str], start: int) -> tuple[str, int]:
    """Text of the item starting at `start` (to its closing brace or `;`)."""
    depth, opened, j, parts = 0, False, start, []
    while j < len(lines):
        code = lines[j]
        parts.append(code)
        depth += code.count("{") + code.count("(") - code.count("}") - code.count(")")
        opened = opened or "{" in code or "(" in code
        if (opened and depth <= 0) or (not opened and code.rstrip().endswith(";")):
            break
        j += 1
    return "\n".join(parts), j


def scan() -> dict[str, tuple[str, str]]:
    files = lint.production_files()
    arc_names: set[str] = set()
    sources = {}
    for f in files:
        sources[f] = source(f)
        for l in sources[f]:
            arc_names.update(ARC.findall(l))
    sites: dict[str, tuple[str, str]] = {}
    for f, lines in sources.items():
        if f.startswith("crates/fsfast-sim/"):
            continue
        origins = origin_map(lines)
        i = 0
        while i < len(lines):
            l = lines[i]
            m = STATIC.match(l)
            if m:
                body, _ = item_body(lines, i)
                prims = sorted({qualify(x.group(0), x.group(1), origins) for x in PRIMS.finditer(body)})
                if prims:
                    sites[f"{f}::{m.group(1)}"] = ("static", ",".join(prims))
            m = STRUCT.match(l)
            if m:
                body, end = item_body(lines, i)
                prims = sorted({qualify(x.group(0), x.group(1), origins) for x in PRIMS.finditer(body)})
                if prims:
                    shared = "arc" if m.group(2) in arc_names else "-"
                    sites[f"{f}::{m.group(2)}"] = (shared, ",".join(prims))
                i = end
            i += 1
    return sites


def load() -> dict[str, str]:
    out = {}
    if os.path.exists(LIST):
        for l in open(LIST, encoding="utf-8"):
            if l.startswith("#") or not l.strip():
                continue
            cols = [c.strip() for c in l.split("|")]
            out[cols[0]] = cols[3] if len(cols) > 3 else "todo"
    return out


HEADER = """\
# Shared-state sites (docs/DST_PLAN.md section 4.6; docs/dst/contract.md).
# Generated by scripts/dst/sites.py --write; edit only the status column.
# site | shared (arc/static/-) | primitives | status (todo, planned: ..., model: ..., waiver: ...)
"""


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--write", action="store_true")
    ap.add_argument("--strict", action="store_true")
    ap.add_argument("--github", action="store_true", help="emit GitHub ::warning annotations")
    args = ap.parse_args()

    sites = scan()
    known = load()
    if args.write:
        os.makedirs(os.path.dirname(LIST), exist_ok=True)
        with open(LIST, "w", encoding="utf-8") as fh:
            fh.write(HEADER)
            for sid in sorted(sites):
                shared, prims = sites[sid]
                fh.write(f"{sid} | {shared} | {prims} | {known.get(sid, 'todo')}\n")
        print(f"dst-sites: wrote {len(sites)} sites to {os.path.relpath(LIST, ROOT)}")
        return 0

    new = sorted(set(sites) - set(known))
    gone = sorted(set(known) - set(sites))
    todo = sorted(s for s in sites if known.get(s, "todo") == "todo")
    for sid in new:
        msg = f"new shared-state site {sid} ({sites[sid][1]}): add it with a model or a waiver (sites.py --write)"
        print(f"::warning title=dst-sites::{msg}" if args.github else f"warning: {msg}")
    for sid in gone:
        print(f"note: site {sid} no longer found; remove it with sites.py --write")
    print(f"\ndst-sites: {len(sites)} sites, {len(new)} new, {len(gone)} vanished, "
          f"{len(todo)} without a model or waiver")
    if args.strict and (new or todo):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
