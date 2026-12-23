#!/usr/bin/env python3
"""Count the packages that ship: exit criterion X2 of
docs/phases/http-client-plan.md.

    python3 scripts/package-count.py            # the two counts
    python3 scripts/package-count.py --list     # and the packages

The count is the closure over normal and build edges (dev edges are not
followed) from fsfast-py and fsfast-cli, in the resolve graph of
`cargo metadata --locked --offline`. Workspace members are not counted. A
package that is in the graph in two versions counts twice.

"All platforms" follows every edge whatever its `cfg(...)`; "Linux x86-64"
is cargo's own answer with --filter-platform. Both use the features the
workspace resolves to as a whole, dev-dependencies included, so a feature
that only a test turns on can add a package here that a release build of
fsfast-py alone would not have.

Standard library only; reads nothing from the network.
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOTS = ("fsfast-py", "fsfast-cli")
REPO = Path(__file__).resolve().parent.parent
GRAPHS = (
    ("all platforms", None),
    ("Linux x86-64", "x86_64-unknown-linux-gnu"),
)


def metadata(platform):
    cmd = [
        os.environ.get("CARGO", "cargo"),
        "metadata",
        "--locked",
        "--offline",
        "--format-version",
        "1",
    ]
    if platform:
        cmd += ["--filter-platform", platform]
    run = subprocess.run(cmd, cwd=REPO, stdout=subprocess.PIPE, text=True, check=False)
    if run.returncode != 0:
        sys.exit(f"package-count: {' '.join(cmd)} failed")
    return json.loads(run.stdout)


def closure(meta):
    """The ids of the packages outside the workspace that ROOTS reach."""
    names = {p["id"]: p["name"] for p in meta["packages"]}
    members = set(meta["workspace_members"])
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i in members if names[i] in ROOTS]
    if len(todo) != len(ROOTS):
        sys.exit(f"package-count: expected the workspace members {', '.join(ROOTS)}")
    seen = set(todo)
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            # `kind` is null for a normal dependency.
            shipped = any(k["kind"] in (None, "build") for k in dep["dep_kinds"])
            if shipped and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    return seen - members


def main():
    parser = argparse.ArgumentParser(description="Count the packages that ship.")
    parser.add_argument("--list", action="store_true", help="print the packages too")
    args = parser.parse_args()
    for label, platform in GRAPHS:
        meta = metadata(platform)
        found = closure(meta)
        print(f"{label}: {len(found)}")
        if args.list:
            packages = {p["id"]: p for p in meta["packages"]}
            for name, version in sorted(
                (packages[i]["name"], packages[i]["version"]) for i in found
            ):
                print(f"  {name} {version}")


if __name__ == "__main__":
    main()
