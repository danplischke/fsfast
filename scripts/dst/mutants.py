#!/usr/bin/env python3
"""Run the stored DST mutant set and assert that each mutant is caught.

DST_PLAN section 4.5 ("Bug seeding") and docs/dst/phase1-status.md (G-1).
Two kinds of mutants:

* **Stored patches**, `crates/fsfast-sim/mutants/<id>.patch`: a header
  (`Mutant:`, `Tier:`, `Source:`, `What:`, `Check:`, optional `Expect:`)
  followed by a unified diff against the production sources. Each is
  applied to a private copy of the tree, its check is run there, and the
  files are restored. The check must pass (or, for a world, must not show
  the expected tag) on the unmutated copy first, so a catch is attributable
  to the mutant and not to an unrelated failure.
* **Generated concurrency mutants** of `crates/fsfast-models/build.rs`:
  `cargo test -p fsfast-models -- --nocapture` runs every model against each
  of them; this runner reads the `fsfast-models: mutant `id` caught` lines
  and reports every listed mutant that has none.

Check kinds (the `Check:` header):

    dst <world> <seeds> <needle>   dst run, fixed seed base; caught when the run
                                   fails and its output contains <needle>
    test <crate> [cargo args...]   cargo test -p <crate> ...; caught when it fails
                                   (and its output contains `Expect:`, if given)
    test-sim <crate> [args...]     the same with the simulator's flags
                                   (--cfg tokio_unstable, own target dir)
    pytest <node>                  the Python DST tier, in an overlay of the
                                   copy's python/fsfast plus the sim build of
                                   _core (scripts/dst/py-sim.sh build)

The copy (default `target/mutants/tree`, `--work DIR` or `$MUTANTS_WORK`) is
a snapshot of the working tree (tracked and untracked, not ignored files),
synchronised by content (changed files get a new mtime) so that repeated
runs rebuild only what changed; it has its own target directory. The working tree itself is never
modified, so other work in it is unaffected.

    scripts/dst/mutants.py list
    scripts/dst/mutants.py verify              # every patch applies cleanly
    scripts/dst/mutants.py run [ID|TIER ...]   # all, or a selection
    scripts/dst/mutants.py run --no-models     # stored patches only

Exit status: 0 when every selected mutant was caught, 1 otherwise.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MUTANTS = ROOT / "crates/fsfast-sim/mutants"
MODELS_BUILD = ROOT / "crates/fsfast-models/build.rs"
SEED_BASE = "mutants"
JOBS = os.environ.get("JOBS", "2")


@dataclass
class Mutant:
    id: str
    path: Path
    tier: str = ""
    source: str = ""
    what: str = ""
    check: str = ""
    expect: str = ""
    files: list[str] = field(default_factory=list)


def load() -> list[Mutant]:
    out = []
    for p in sorted(MUTANTS.glob("*.patch")):
        m = Mutant(id=p.stem, path=p)
        for line in p.read_text().splitlines():
            if line.startswith("--- "):
                break
            key, _, val = line.partition(": ")
            if key in ("Tier", "Source", "What", "Check", "Expect"):
                setattr(m, key.lower(), val.strip())
            elif key == "Mutant" and val.strip() != p.stem:
                sys.exit(f"{p.name}: header names mutant {val.strip()!r}")
        m.files = re.findall(r"^\+\+\+ b/(\S+)", p.read_text(), re.M)
        if not m.check or not m.files:
            sys.exit(f"{p.name}: no Check: header or no diff")
        out.append(m)
    return out


def sh(cmd, cwd, env=None, timeout=None) -> tuple[int, str]:
    e = dict(os.environ)
    e.update(env or {})
    try:
        r = subprocess.run(cmd, cwd=cwd, env=e, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, timeout=timeout,
                           errors="replace")
        return r.returncode, r.stdout
    except subprocess.TimeoutExpired as t:
        out = t.stdout or ""
        if isinstance(out, bytes):
            out = out.decode(errors="replace")
        return 124, out + f"\n[timeout after {timeout}s]"


# ----------------------------------------------------------------------------
# The private copy of the tree
# ----------------------------------------------------------------------------

def snapshot(work: Path) -> None:
    """Make `work` hold exactly the working tree's non-ignored files."""
    rc, out = sh(["git", "ls-files", "-z", "-co", "--exclude-standard"], ROOT)
    if rc != 0:
        sys.exit(f"git ls-files failed:\n{out}")
    files = {f for f in out.split("\0") if f}
    work.mkdir(parents=True, exist_ok=True)
    for rel in files:
        src, dst = ROOT / rel, work / rel
        if not src.is_file():
            continue  # deleted but not yet staged
        # Compared by content, and copied with a *new* mtime (never
        # `copy2`): a file restored after a mutant has a newer mtime than
        # the source, and copying the source's older mtime back would leave
        # the copy's build artifacts (compiled from the mutant) looking
        # fresh to cargo, so the next check would silently run the mutant.
        data = src.read_bytes()
        try:
            if dst.stat().st_size == len(data) and dst.read_bytes() == data:
                continue
        except FileNotFoundError:
            pass
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(data)
        shutil.copymode(src, dst)
    # Drop files that left the tree (never the copy's own build outputs).
    for dirpath, dirnames, filenames in os.walk(work):
        rel_dir = Path(dirpath).relative_to(work)
        if rel_dir.parts[:1] in (("target",), (".git",)):
            dirnames[:] = []
            continue
        dirnames[:] = [d for d in dirnames if not (rel_dir == Path(".") and d in ("target", ".git"))]
        for f in filenames:
            rel = str(rel_dir / f) if str(rel_dir) != "." else f
            if rel not in files and "__pycache__" not in rel:
                (Path(dirpath) / f).unlink()


def patch(work: Path, m: Mutant, *args: str) -> tuple[int, str]:
    return sh(["patch", "-p1", "--fuzz=0", "--no-backup-if-mismatch",
               "--reject-file=-", "-s", *args, "-i", str(m.path)], work)


# ----------------------------------------------------------------------------
# Checks
# ----------------------------------------------------------------------------

SIM_ENV = {"RUSTFLAGS": "--cfg tokio_unstable", "CARGO_INCREMENTAL": "0"}


def target_env(work: Path, sim: bool) -> dict:
    # Plain checks get no inherited simulator flags (py-sim.sh exports them).
    # No incremental caches in either profile: each mutant edits a crate
    # once, so they never pay off, and they grew the copy's target by GBs.
    env = dict(SIM_ENV) if sim else {"RUSTFLAGS": "", "CARGO_INCREMENTAL": "0"}
    # Line tables only: full debug info made the copy's two target
    # directories about 7 GB, enough to fill a shared disk mid-run (the
    # linker then dies with SIGBUS). Panic messages and oracle tags are
    # unaffected; backtraces keep file:line.
    env["CARGO_PROFILE_DEV_DEBUG"] = "line-tables-only"
    env["CARGO_TARGET_DIR"] = str(work / "target" / ("sim" if sim else "plain"))
    return env


def run_check(work: Path, check: str, expect: str) -> tuple[str, str]:
    """Returns (verdict, detail): verdict `fail` when the check detected a
    problem, `pass` when it did not, `error` when it could not run."""
    try:
        return _run_check(work, check, expect)
    except OSError as e:  # e.g. a full disk: report it, keep the copy restorable
        return "error", f"{type(e).__name__}: {e}"


def _run_check(work: Path, check: str, expect: str) -> tuple[str, str]:
    kind, *args = check.split()
    if kind == "dst":
        world, seeds, needle = args[0], args[1], " ".join(args[2:])
        env = target_env(work, sim=True)
        rc, out = sh(["cargo", "build", "-q", "-j", JOBS, "-p", "fsfast-sim", "--bin", "dst"],
                     work, env)
        if rc != 0:
            return "error", "build failed:\n" + out[-3000:]
        dst = Path(env["CARGO_TARGET_DIR"]) / "debug" / "dst"
        rc, out = sh([str(dst), "run", "--world", world, "--seeds", seeds,
                      "--seed-base", SEED_BASE, "--jobs", JOBS], work, env, timeout=3600)
        failing = re.search(r"(\d+) failing", out)
        hits = [l.strip() for l in out.splitlines() if needle in l]
        summary = (failing.group(0) if failing else f"rc {rc}")
        if rc != 0 and hits:
            return "fail", f"{summary}; {len(hits)} x {needle}: {hits[0][:160]}"
        if hits:
            return "fail", f"{summary} (rc {rc}); {len(hits)} x {needle}: {hits[0][:160]}"
        return "pass", summary
    if kind in ("test", "test-sim"):
        crate, rest = args[0], args[1:]
        env = target_env(work, sim=(kind == "test-sim"))
        env["RUST_BACKTRACE"] = "0"
        cargo_args, test_args = rest, []
        if "--" in rest:
            i = rest.index("--")
            cargo_args, test_args = rest[:i], rest[i + 1:]
        # A trailing bare word after `--test X` is a test-name filter.
        if len(cargo_args) >= 3 and cargo_args[-3] == "--test":
            test_args = [cargo_args[-1], *test_args]
            cargo_args = cargo_args[:-1]
        cmd = ["cargo", "test", "-j", JOBS, "-p", crate, *cargo_args, "--", *test_args]
        rc, out = sh(cmd, work, env, timeout=3600)
        if re.search(r"^error(\[E\d+\])?: ", out, re.M) and "test result" not in out:
            return "error", "did not compile:\n" + out[-3000:]
        if rc == 0:
            return "pass", last_result(out)
        if expect and expect not in out:
            return "error", f"failed, but not with {expect!r}: {last_result(out)}\n" + out[-2000:]
        return "fail", (expect or last_result(out))
    if kind == "pytest":
        return run_pytest(work, args)
    return "error", f"unknown check kind {kind!r}"


def last_result(out: str) -> str:
    lines = [l for l in out.splitlines() if l.startswith("test result") or "FAILED" in l]
    return lines[-1].strip() if lines else out.strip().splitlines()[-1:][0] if out.strip() else ""


def run_pytest(work: Path, args: list[str]) -> tuple[str, str]:
    """The copy's python/fsfast plus the sim `_core` in a private overlay."""
    so = ROOT / "target/sim/py/fsfast/_core.abi3.so"
    if not so.exists():
        rc, out = sh([str(ROOT / "scripts/dst/py-sim.sh"), "build"], ROOT, timeout=3600)
        if rc != 0 or not so.exists():
            return "error", "scripts/dst/py-sim.sh build failed:\n" + out[-3000:]
    overlay = work / "target/py-overlay"
    pkg = overlay / "fsfast"
    if pkg.exists():
        shutil.rmtree(pkg)
    pkg.mkdir(parents=True)
    for f in (work / "python/fsfast").iterdir():
        if f.suffix == ".py" or f.name == "py.typed":
            shutil.copy2(f, pkg / f.name)
    shutil.copy2(so, pkg / "_core.abi3.so")
    # No Hypothesis example database: a catch must not depend on an
    # example saved by an earlier (mutated) run.
    shutil.rmtree(work / ".hypothesis", ignore_errors=True)
    py = os.environ.get("PYTHON", str(ROOT / ".venv/bin/python"))
    rc, out = sh([py, "-m", "pytest", *args, "-q", "-x", "-p", "no:cacheprovider"], work,
                 {"PYTHONPATH": str(overlay), "PYTHONDONTWRITEBYTECODE": "1"}, timeout=1800)
    tail = out.strip().splitlines()[-1] if out.strip() else ""
    if rc == 0:
        return "pass", tail
    if rc in (2, 3, 4, 5):  # interrupted, internal error, usage, no tests
        return "error", f"pytest rc {rc}: {tail}\n" + out[-2000:]
    return "fail", tail


# ----------------------------------------------------------------------------
# Generated model mutants
# ----------------------------------------------------------------------------

def run_models(work: Path) -> list[tuple[str, str, str, str]]:
    ids = re.findall(r'^\s*id: "([a-z_]+)",', MODELS_BUILD.read_text(), re.M)
    env = target_env(work, sim=False)
    env["RUST_BACKTRACE"] = "0"
    t0 = time.time()
    rc, out = sh(["cargo", "test", "-j", JOBS, "-p", "fsfast-models", "--", "--nocapture"],
                 work, env, timeout=3600)
    secs = f"{time.time() - t0:.0f}s"
    caught: dict[str, str] = {}
    for mid, msg in re.findall(r"^fsfast-models: mutant `([a-z_]+)` caught: (.*)$", out, re.M):
        caught.setdefault(mid, msg)
    rows = []
    for mid in ids:
        if mid in caught:
            rows.append((f"models:{mid}", "caught", "shuttle/loom", f"{caught[mid][:150]} ({secs} for all)"))
        else:
            rows.append((f"models:{mid}", "MISSED", "shuttle/loom", "no model reported a catch"))
    if rc != 0:
        failed = [l for l in out.splitlines() if l.endswith("FAILED")]
        rows.append(("models:base", "ERROR", "shuttle/loom",
                     f"cargo test -p fsfast-models failed: {failed[:5]}"))
    return rows


# ----------------------------------------------------------------------------

def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("cmd", choices=["list", "verify", "run"])
    ap.add_argument("select", nargs="*", help="mutant ids or tiers (prefix match)")
    ap.add_argument("--work", default=os.environ.get("MUTANTS_WORK", str(ROOT / "target/mutants/tree")))
    ap.add_argument("--no-models", action="store_true", help="skip the generated model mutants")
    ap.add_argument("--no-base", action="store_true", help="skip the unmutated runs of each check")
    a = ap.parse_args()

    ms = load()
    if a.select:
        ms = [m for m in ms if any(m.id.startswith(s) or m.tier.startswith(s) for s in a.select)]
    if a.cmd == "list":
        for m in ms:
            print(f"{m.id:40} {m.tier:28} {m.check}")
        return 0

    work = Path(a.work).resolve()
    if work == ROOT or ROOT in work.parents and work.parts[len(ROOT.parts)] != "target":
        sys.exit("--work must be outside the source tree (or under target/)")
    print(f"snapshot of {ROOT} -> {work}", flush=True)
    snapshot(work)

    bad = 0
    for m in ms:
        rc, out = patch(work, m, "--dry-run")
        if rc != 0:
            print(f"STALE  {m.id}: does not apply\n{out}")
            bad += 1
    if a.cmd == "verify":
        print(f"{len(ms)} patches, {bad} stale")
        return 1 if bad else 0
    if bad:
        return 1

    rows = []
    base: dict[str, tuple[str, str]] = {}
    for m in ms:
        key = f"{m.check}|{m.expect}"
        if not a.no_base and key not in base:
            t0 = time.time()
            print(f"base   {m.check} ...", flush=True)
            base[key] = run_check(work, m.check, m.expect)
            print(f"       {base[key][0]}: {base[key][1].splitlines()[0] if base[key][1] else ''} ({time.time() - t0:.0f}s)", flush=True)
        if not a.no_base and base[key][0] != "pass":
            rows.append((m.id, "INVALID", m.tier, f"the check does not pass unmutated: {base[key][1][:300]}"))
            continue
        saved = {f: (work / f).read_bytes() for f in m.files}
        rc, out = patch(work, m)
        if rc != 0:
            rows.append((m.id, "STALE", m.tier, out[:300]))
            for f, b in saved.items():
                (work / f).write_bytes(b)
            continue
        t0 = time.time()
        print(f"mutant {m.id} ({m.check}) ...", flush=True)
        try:
            verdict, detail = run_check(work, m.check, m.expect)
        finally:
            # Content back, with a new mtime: the next build must not reuse
            # artifacts compiled from the mutant.
            for f, b in saved.items():
                (work / f).write_bytes(b)
        status = {"fail": "caught", "pass": "MISSED", "error": "ERROR"}[verdict]
        rows.append((m.id, status, m.tier, f"{detail.splitlines()[0] if detail else ''} ({time.time() - t0:.0f}s)"))
        print(f"       {status}: {rows[-1][3]}", flush=True)
        if verdict == "error":
            print(detail, flush=True)

    if a.cmd == "run" and not a.no_models and not a.select:
        print("models (crates/fsfast-models/build.rs) ...", flush=True)
        rows.extend(run_models(work))

    print("\n| Mutant | Result | Tier | Detail |\n|---|---|---|---|")
    for r in rows:
        print(f"| {r[0]} | {r[1]} | {r[2]} | {r[3].replace('|', '/')} |")
    caught = sum(r[1] == "caught" for r in rows)
    print(f"\n{caught} of {len(rows)} caught")
    return 0 if caught == len(rows) else 1


if __name__ == "__main__":
    sys.exit(main())
