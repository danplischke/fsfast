#!/usr/bin/env python3
"""Paired before/after sweep of two builds of the extension (W4r/W4w study).

Runs ``bench/sweep.py`` unchanged (same planner, block interleaving, pad,
A/A control, one-sided paired test, network check, CPU pressure, cleanup),
with one difference: every network profile starts **two** sweep workers in
the profile's namespace, one importing the *before* package and one the
*after* package, and the configs are routed between them:

* ``default`` and ``default-aa`` (the A/A control) run on the before build,
* ``build=after`` runs on the after build with no knob set (the knob is only
  a label; it is stripped before the worker sees it).

So every ``build=after`` ratio in the document is after ÷ before, paired by
round and block exactly like a knob config, and the A/A control measures
the harness noise of the before side. Each worker has its own scratch root
(``<root>`` for the after build, ``<root>-before`` for the before build) with
the same data.

    python bench/results/small-file/ab_sweep.py --before-path DIR \\
        --target gcs --profiles rtt80-100m -w W4r,W4w --knob build=after \\
        --scale-set w4_files=200 --out bench/results/small-file --label ...

``--before-path DIR`` is prepended to PYTHONPATH of the before worker only;
DIR holds an ``fsfast`` package (python/fsfast of the before commit plus its
``_core.abi3.so``). The after worker imports the repository's package. Each
worker logs the ``_core`` file it loaded; the paths are recorded in the
document in every cell (``builds``).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from dataclasses import replace
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent.parent
sys.path.insert(0, str(BENCH))
sys.path.insert(0, str(BENCH / "netem"))

import sweep  # noqa: E402

AFTER_ID = "build=after"


def _pop_before_path(argv: list[str]) -> tuple[str, list[str]]:
    out, before = [], None
    it = iter(argv)
    for x in it:
        if x == "--before-path":
            before = next(it)
        elif x.startswith("--before-path="):
            before = x.split("=", 1)[1]
        else:
            out.append(x)
    if not before:
        sys.exit("--before-path DIR is required")
    return str(Path(before).resolve()), out


def _core_of(python: str, env: dict[str, str]) -> dict[str, str]:
    code = "import fsfast._core as c, hashlib; p=c.__file__; print(p); print(hashlib.sha1(open(p,'rb').read()).hexdigest())"
    out = subprocess.run(
        [python, "-c", code],
        env=env,
        capture_output=True,
        text=True,
        check=True,
        cwd="/",
    ).stdout.split()
    return {"core": out[0], "sha1": out[1]}


class Router:
    """Looks like one ``sweep.WorkerProc``; routes configs to two workers."""

    def __init__(self, before: Any, after: Any) -> None:
        self.before, self.after = before, after
        self.clean_exit = False

    def run(self, workload: str, cfg: Any, seed: int) -> dict[str, Any]:
        if cfg.id == AFTER_ID:
            return self.after.run(workload, replace(cfg, fs={}), seed)
        return self.before.run(workload, cfg, seed)

    def flush(self) -> dict[str, Any]:
        b, a = self.before.flush(), self.after.flush()
        return {"before": b, "after": a, "flush_s": b.get("flush_s", 0) + a.get("flush_s", 0)}

    def reset(self) -> dict[str, Any]:
        self.before.reset()
        return self.after.reset()

    def pid(self) -> int | None:
        return self.after.pid()

    def close(self) -> None:
        try:
            self.before.close()
        finally:
            self.after.close()
        self.clean_exit = self.before.clean_exit and self.after.clean_exit


BUILDS: dict[str, Any] = {}


def main() -> int:
    before_path, argv = _pop_before_path(sys.argv[1:])
    if not any(x.startswith("--knob") for x in argv):
        argv += ["--knob", AFTER_ID]

    def start_worker(a: Any, prof: str, root: str, sc: Any) -> tuple[Any, Any]:
        cmd = [
            a.python,
            str(Path(sweep.__file__).resolve()),
            "--worker",
            "--target",
            a.target,
            "--root",
            None,
            "--scale-json",
            json.dumps(sc.to_json()),
            "--instances",
            a.instances,
            "--teardown",
            a.teardown,
        ]
        env = dict(os.environ)
        applied = None
        prefix: list[str] = []
        if prof != "none":
            import netem

            cfg = netem.load_config()
            applied = netem.apply(cfg, prof, a.net_slot, backend=a.net_backend)
            sweep.log(f"net profile {prof}: {applied.netns}, delay backend {applied.backend}")
            prefix = list(netem.exec_prefix(applied.netns))
            env = netem.inner_env(applied, env)
        env_b = dict(env)
        env_b["PYTHONPATH"] = before_path + (
            os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else ""
        )
        env_a = dict(env)
        BUILDS["before"] = {"pythonpath": before_path, **_core_of(a.python, env_b)}
        BUILDS["after"] = _core_of(a.python, env_a)
        sweep.log(f"builds: {BUILDS}")
        if BUILDS["before"]["sha1"] == BUILDS["after"]["sha1"]:
            raise RuntimeError("before and after load the same _core")
        i = cmd.index(None)
        cb = list(cmd)
        cb[i] = root + "-before"
        ca = list(cmd)
        ca[i] = root
        try:
            wb = sweep.WorkerProc([*prefix, *cb], env_b, a.iter_timeout)
            wa = sweep.WorkerProc([*prefix, *ca], env_a, a.iter_timeout)
        except BaseException:
            if applied is not None:
                import netem

                netem.remove(netem.load_config(), a.net_slot)
            raise
        return Router(wb, wa), applied

    sweep.start_worker = start_worker
    orig_remove = sweep.remove_root

    def remove_root(target: str, root: str) -> None:
        orig_remove(target, root)
        orig_remove(target, root + "-before")

    sweep.remove_root = remove_root

    # record the builds in every cell of the document (sweep.main writes the
    # JSON before it renders the report)
    orig_cell = sweep.run_cell

    def run_cell(*args: Any, **kw: Any) -> dict[str, Any]:
        cell = orig_cell(*args, **kw)
        cell["builds"] = dict(BUILDS)
        cell["harness"] = "bench/results/small-file/ab_sweep.py"
        return cell

    sweep.run_cell = run_cell
    orig_report = sweep.report

    def report(doc: dict[str, Any]) -> str:
        md = orig_report(doc)
        return md + (
            "\n\n## Builds (A/B harness)\n\n"
            f"* `default`, `default-aa`: before — `{BUILDS.get('before')}`\n"
            f"* `{AFTER_ID}`: after — `{BUILDS.get('after')}`\n"
        )

    sweep.report = report
    return sweep.main(argv)


if __name__ == "__main__":
    sys.exit(main())
