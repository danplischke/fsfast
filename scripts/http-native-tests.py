#!/usr/bin/env python3
"""Run crates' tests under fsfast's native HTTP client.

    scripts/http-native-tests.py fsfast-http-transport fsfast-http ...

Every test target of the named crates runs with FSFAST_HTTP_CLIENT=native,
without the tests listed in scripts/http-native-excluded.txt. The listed tests
are then run on their own and must all fail: a list that names a test that
passes is stale. CI's two jobs that use this say which crates they run
(docs/dev/ci.md). Removed with the variable (plan step 3.5b).
"""

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIST = ROOT / "scripts" / "http-native-excluded.txt"
ENV = dict(os.environ, FSFAST_HTTP_CLIENT="native")


def excluded():
    """{(crate, target): [test name or '*', ...]}"""
    out = {}
    for number, line in enumerate(LIST.read_text(encoding="utf-8").splitlines(), 1):
        fields = line.split()
        if not fields or fields[0].startswith("#"):
            continue
        if len(fields) not in (3, 4):
            sys.exit(f"{LIST}:{number}: expected `crate target test [program]`")
        # Without its program the test skips itself, and so passes.
        if len(fields) == 4 and not shutil.which(fields[3]):
            continue
        out.setdefault((fields[0], fields[1]), []).append(fields[2])
    for key, names in out.items():
        if "*" in names and len(names) > 1:
            sys.exit(f"{LIST}: {key}: `*` and names for one target")
    return out


def targets(crates, listed):
    """[(crate, target, cargo's arguments that select it)]"""
    meta = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version=1", "--locked"],
            cwd=ROOT,
        )
    )
    packages = {p["name"]: p for p in meta["packages"]}
    out = []
    # The crates of the list too: a misspelled one would exclude nothing.
    for crate in listed:
        if crate not in packages:
            sys.exit(f"{LIST}: no such crate: {crate}")
    for crate in crates:
        if crate not in packages:
            sys.exit(f"no such crate: {crate}")
        for target in packages[crate]["targets"]:
            if "lib" in target["kind"]:
                out.append((crate, "lib", ["--lib"]))
                if target["doctest"]:
                    out.append((crate, "doc", ["--doc"]))
            elif "test" in target["kind"]:
                out.append((crate, target["name"], ["--test", target["name"]]))
    return out


def test(crate, select, harness, capture):
    command = ["cargo", "test", "--locked", "-p", crate, *select, "--", *harness]
    print("$ FSFAST_HTTP_CLIENT=native", " ".join(command), flush=True)
    return subprocess.run(
        command,
        cwd=ROOT,
        env=ENV,
        stdout=subprocess.PIPE if capture else None,
        # cargo ends the expected failures with "error: test failed".
        stderr=subprocess.STDOUT if capture else None,
        encoding="utf-8",
        errors="replace",
    )


def main(crates):
    if not crates:
        sys.exit(__doc__)
    listed = excluded()
    found = targets(crates, {crate for crate, _ in listed})
    known = {(crate, target) for crate, target, _ in found}
    problems = [
        f"{crate} {target}: listed, but the crate has no such test target"
        for crate, target in listed
        if crate in crates and (crate, target) not in known
    ]
    for crate, target, select in found:
        names = listed.get((crate, target), [])
        if names != ["*"]:
            skips = [a for name in names for a in ("--skip", name)]
            if test(crate, select, ["--exact", *skips], False).returncode != 0:
                problems.append(f"{crate} {target}: a test that is not listed failed")
        if not names:
            continue
        only = [] if names == ["*"] else ["--exact", *names]
        run = test(crate, select, only, True)
        # The last summary is the target's own: a failed test may print the
        # summary of a child process it started.
        summaries = re.findall(
            r"^test result: \w+\. (\d+) passed; (\d+) failed", run.stdout, re.M
        )
        if not summaries:
            print(run.stdout)
            problems.append(f"{crate} {target}: the listed tests did not run")
            continue
        passed, failed = map(int, summaries[-1])
        print(f"listed: {failed} failed, {passed} passed", flush=True)
        if passed:
            print(run.stdout)
            problems.append(
                f"{crate} {target}: {passed} listed test(s) pass; take them off the list"
            )
        elif names == ["*"] and not failed:
            problems.append(f"{crate} {target}: listed, but it has no tests")
        # Some tests exist on Linux only, so a missing name is judged there.
        elif sys.platform == "linux" and names != ["*"] and failed != len(names):
            problems.append(
                f"{crate} {target}: {len(names)} tests listed, {failed} of them exist"
            )
    for problem in problems:
        print(f"error: {problem}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
