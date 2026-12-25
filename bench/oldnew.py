#!/usr/bin/env python3
"""Is a new fsfast, or a new HTTP client in it, slower than the old one?

The rule is that of docs/phases/http-client-plan.md, 9.1. Three arms take
turns in one session: ``old``, ``old2`` (a second build of the old code) and
``new``. A run is one fresh process per workload. For every cell and each of
the three measures (throughput, CPU, peak memory):

* the spread is how far the medians of ``old`` and ``old2`` are apart;
* the tolerance is 3 %, or the spread if that is larger;
* ``new`` is *slower* or *faster* if its median is further than that from the
  median of ``old``, else *not slower*;
* fewer than ten good runs of an arm, or a spread above 10 %, is
  *inconclusive*, whatever the medians say.

A cell passes if no measure is slower and the requests are equal.

Without a ``--new-...`` option only the two old arms run: that records a
baseline and shows how steady the machine is. Examples::

    eval "$(scripts/test-services.sh env web)"
    python bench/oldnew.py --targets http-h1 http-h2 -w cells        # baseline
    python bench/oldnew.py --targets s3 -w cells,W1 \\
        --old2-python OLD2/bin/python --new-python NEW/bin/python    # two builds
    python bench/oldnew.py --targets s3 -w cells --new-client native # from 3.3d
    sudo -E python bench/netem/netem.py exec rtt80-1g -- \\
        python bench/oldnew.py --targets gcs-h2 -w C3
    python bench/oldnew.py --report bench/results/raw/oldnew-...json

The competitors are not part of this: ``bench/run.py`` puts them next to
fsfast on the same cells.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import statistics
import subprocess
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "netem"))
import netem
import run
from benchcfg import HTTP_CLIENT_ENV, PROFILES, http_client, profile, real_root

#: docs/phases/http-client-plan.md: 9.1 and O15.
MIN_RUNS = 10
TOLERANCE = 0.03
MAX_SPREAD = 0.10


def schedule(arms: list[str], rounds: int) -> list[tuple[int, str]]:
    """(round, arm): every round has every arm, and the arm that goes first
    moves on, so that a machine that warms up or slows down hits all alike."""
    return [
        (r, arm)
        for r in range(rounds)
        for arm in arms[r % len(arms) :] + arms[: r % len(arms)]
    ]


def judge(
    old: list[float], old2: list[float], new: list[float] | None, higher: bool
) -> dict[str, Any]:
    """The rule for one measure of one cell. ``higher``: more is better.
    ``change`` is positive where new is better."""
    arms = {"old": old, "old2": old2} | ({} if new is None else {"new": new})
    med = {k: statistics.median(v) if v else None for k, v in arms.items()}
    out: dict[str, Any] = {
        "medians": med,
        "range": {
            k: (max(v) - min(v)) / med[k] if v and med[k] else None
            for k, v in arms.items()
        },
        "spread": None,
        "tolerance": None,
        "change": None,
        "verdict": "inconclusive",
    }
    if not all(med.values()):
        return out | {"why": "an arm measured nothing"}
    a, b = med["old"], med["old2"]
    out["spread"] = spread = max(a, b) / min(a, b) - 1
    out["tolerance"] = tolerance = max(TOLERANCE, spread)
    if new is not None:
        out["change"] = (med["new"] / a - 1) * (1 if higher else -1)
    if (n := min(map(len, arms.values()))) < MIN_RUNS:
        return out | {"why": f"{n} runs, {MIN_RUNS} are needed"}
    if spread > MAX_SPREAD:
        return out | {"why": f"two old builds are {spread:.0%} apart"}
    if new is None:
        return out | {"verdict": "baseline"}
    # A hair above the limit is rounding, not a regression.
    if out["change"] < -tolerance - 1e-9:
        return out | {"verdict": "slower"}
    if out["change"] > tolerance + 1e-9:
        return out | {"verdict": "faster"}
    return out | {"verdict": "not slower"}


def measures(r: dict[str, Any]) -> dict[str, tuple[str, float, bool]]:
    """{measure: (unit, value, more is better)} of one result."""
    out = {}
    if m := run.metric(r):
        out["throughput"] = (m[0], m[1]["median"], True)
    if cpu := run.cpu_cost(r):
        out["CPU"] = (*cpu, False)
    if r.get("max_rss_mib"):
        out["peak memory"] = ("MiB", r["max_rss_mib"], False)
    return out


def requests_differ(counted: dict[str, list[int]]) -> bool:
    """Whether new sent other requests than the old arms, {arm: one count per
    run}: a count that no old run has, or on average more or fewer than
    either old arm, so that retries in a few runs show too."""
    old = [counted[a] for a in ("old", "old2") if counted.get(a)]
    new = counted.get("new")
    if not old or not new:
        return False
    means = [statistics.mean(v) for v in old]
    unknown = set(new) - {n for v in old for n in v}
    mean = statistics.mean(new)
    return bool(unknown) or not min(means) - 1e-9 <= mean <= max(means) + 1e-9


def inconclusive(table: list[dict[str, Any]]) -> bool:
    """Not one cell says anything."""
    return all(c["verdict"] == "inconclusive" for c in table)


def cells(runs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """One entry per (target, workload result) with its verdict."""
    arms = [a for a in ("old", "old2", "new") if any(r["arm"] == a for r in runs)]
    got: dict[tuple[str, str], dict[str, Any]] = {}
    broken: dict[str, dict[str, int]] = {}
    for one in runs:
        if one.get("error"):
            t = broken.setdefault(one["target"], {})
            t[one["arm"]] = t.get(one["arm"], 0) + 1
        for r in one.get("results", []):
            if r.get("unsupported"):
                continue
            key = (one["target"], f"{r['workload']} {r['name']}")
            c = got.setdefault(key, {"m": {}, "requests": {}, "failed": {}})
            if r.get("error"):
                c["failed"][one["arm"]] = c["failed"].get(one["arm"], 0) + 1
                continue
            for name, (unit, value, higher) in measures(r).items():
                m = c["m"].setdefault(name, {"unit": unit, "higher": higher})
                m.setdefault(one["arm"], []).append(value)
            for counted in ("requests", "server_requests"):
                if (n := r.get(counted)) is not None:
                    by_arm = c["requests"].setdefault(counted, {})
                    by_arm.setdefault(one["arm"], []).append(n)
    out = []
    for (target, workload), c in got.items():
        judged = {
            name: {"unit": m["unit"]}
            | judge(
                m.get("old", []),
                m.get("old2", []),
                m.get("new", []) if "new" in arms else None,
                m["higher"],
            )
            for name, m in c["m"].items()
        }
        counted = c["requests"]
        shown = counted.get("requests") or counted.get("server_requests") or {}
        requests = {a: (min(v), max(v)) for a, v in shown.items()}
        verdicts = {m["verdict"] for m in judged.values()}
        if "slower" in verdicts:
            verdict = "slower"
        # A count, not a time: a noisy machine does not excuse it.
        elif any(map(requests_differ, counted.values())):
            verdict = "requests differ"
        elif "inconclusive" in verdicts or not verdicts:
            verdict = "inconclusive"
        elif "new" not in arms:
            verdict = "baseline"
        else:
            verdict = "not slower"
        out.append(
            {
                "target": target,
                "workload": workload,
                "verdict": verdict,
                "measures": judged,
                "requests": requests,
                "failed": c["failed"],
            }
        )
    for target, n in broken.items():
        out.append(
            {
                "target": target,
                "workload": "(whole runs)",
                "verdict": "inconclusive",
                "measures": {},
                "requests": {},
                "failed": n,
            }
        )
    return out


def report(doc: dict[str, Any]) -> str:
    meta, table = doc["meta"], cells(doc["runs"])
    arms = [a for a in ("old", "old2", "new") if any(r["arm"] == a for r in doc["runs"])]
    lines = ["# Old against new" if "new" in arms else "# Baseline: old against old", ""]
    if inconclusive(table):
        lines += ["## INCONCLUSIVE: no cell of this run proves anything", ""]
    if meta.get("complete") is False:
        lines.append(
            f"- Partial: the run had not finished, {len(doc['runs'])} of "
            f"{meta['planned']} processes are in this table"
        )
    if meta.get("self_check"):
        lines.append("- self-check: new is meant to be the same build as old")
    for name, arm in meta.get("arms", {}).items():
        client = arm["http_client"]
        lines.append(
            f"- {name}: fsfast {arm['build']['version']}, binary "
            f"{arm['build']['sha256'][:12]}, HTTP client {client['used']}"
        )
    builds = {
        n: arm["build"]["sha256"] for n, arm in meta.get("arms", {}).items()
    }
    if builds and builds.get("old") == builds.get("old2"):
        lines.append(
            "- old and old2 are the same binary: the spread is that of the "
            "machine, not that of two builds"
        )
    if net := meta.get("net_profile"):
        lines.append(f"- network profile {net['profile']['name']} ({net['backend']})")
    else:
        lines.append("- no network profile: loopback, or the real service's network")
    lines.append(f"- {meta.get('runs')} runs of each arm, one process per workload")
    cpus = (meta.get("machine") or {}).get("cpus") or 0
    loads = [r["loadavg_before"][0] for r in doc["runs"] if r.get("loadavg_before")]
    if loads and cpus and statistics.median(loads) > cpus / 2:
        lines.append(
            f"- the machine was busy with something else: load "
            f"{statistics.median(loads):.0f} on {cpus} CPUs"
        )
    head = ["target", "cell", "measure", "unit", *arms, "old / old2 spread"]
    head += ["change", "verdict"] if "new" in arms else ["verdict"]
    lines += ["", "Medians, and in brackets (highest - lowest) / median.", ""]
    lines += ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]

    def num(v: float | None) -> str:
        return "" if v is None else f"{v:,.4g}" if v < 1000 else f"{v:,.0f}"

    for c in table:
        for name, m in c["measures"].items():
            row = [c["target"], c["workload"], name, m["unit"]]
            for a in arms:
                wide = m["range"].get(a)
                row.append(
                    num(m["medians"].get(a))
                    + (f" ({wide:.0%})" if wide is not None else "")
                )
            row.append("" if m["spread"] is None else f"{m['spread']:.1%}")
            if "new" in arms:
                row.append("" if m["change"] is None else f"{m['change']:+.1%}")
            why = f": {m['why']}" if m.get("why") else ""
            row.append(m["verdict"] + why)
            lines.append("| " + " | ".join(row) + " |")
    lines += ["", "| target | cell | requests per iteration | result |", "|---|---|---|---|"]
    for c in table:
        n = ", ".join(
            f"{a} {num(lo)}" + (f" to {num(hi)}" if hi != lo else "")
            for a, (lo, hi) in c["requests"].items()
        )
        bad = ", ".join(f"{k} failed in {a}" for a, k in c["failed"].items())
        verdict = c["verdict"] + (f" ({bad})" if bad else "")
        lines.append(f"| {c['target']} | {c['workload']} | {n} | {verdict} |")
    return "\n".join(lines) + "\n"


def build_of(python: str) -> dict[str, str]:
    """Version and hash of the extension module an interpreter imports."""
    code = (
        # As in a worker, the current directory is not searched.
        "import sys\n"
        "sys.path[:] = [p for p in sys.path if p]\n"
        "import hashlib, importlib.metadata as m, json, fsfast._core as c\n"
        "h = hashlib.sha256(open(c.__file__, 'rb').read()).hexdigest()\n"
        "print(json.dumps({'version': m.version('fsfast'), 'sha256': h}))\n"
    )
    p = subprocess.run([python, "-c", code], capture_output=True, text=True, check=False)
    if p.returncode != 0:
        sys.exit(f"{python} has no fsfast: {p.stderr.strip()[-300:]}")
    return json.loads(p.stdout)


def arguments(argv: list[str] | None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--targets", nargs="+", default=[])
    ap.add_argument(
        "-w", "--workloads", default="cells", help="as for run.py (default: cells)"
    )
    ap.add_argument("--runs", type=int, default=MIN_RUNS, help="of each arm")
    ap.add_argument("--profile", choices=sorted(PROFILES), default="default")
    ap.add_argument(
        "--set",
        action="append",
        default=[],
        metavar="PARAM=N",
        help="as for run.py; a run does one untimed and one timed iteration",
    )
    ap.add_argument("--old-python", default=sys.executable)
    ap.add_argument("--old2-python", help="the second build (default: the first)")
    ap.add_argument("--new-python")
    ap.add_argument(
        "--old-client",
        default=os.environ.get(HTTP_CLIENT_ENV),
        help=f"{HTTP_CLIENT_ENV} of both old arms",
    )
    ap.add_argument("--new-client", help=f"{HTTP_CLIENT_ENV} of new")
    ap.add_argument(
        "--self-check",
        action="store_true",
        help="allow new to be the same build as old, to see what the rule says then",
    )
    ap.add_argument("--nginx", help="nginx binary for the http target")
    ap.add_argument("--timeout", type=float, default=3600, help="seconds per process")
    ap.add_argument("--max-gb", type=float, default=20, help="as for run.py")
    ap.add_argument("--local-dir", default=run.tempfile.gettempdir())
    ap.add_argument("--out", default=str(HERE / "results" / "raw"))
    ap.add_argument("--label", default="")
    ap.add_argument("--report", type=Path, help="print the tables of a document")
    a = ap.parse_args(argv)
    if not a.report and not a.targets:
        ap.error("--targets is needed")
    if a.runs < 1:
        ap.error("--runs must be positive")
    return a


def main(argv: list[str] | None = None) -> int:
    a = arguments(argv)
    if a.report:
        print(report(json.loads(a.report.read_text())))
        return 0
    old2 = a.old2_python or a.old_python
    wanted = {"old": (a.old_python, a.old_client), "old2": (old2, a.old_client)}
    if a.new_python or a.new_client:
        new = (a.new_python or a.old_python, a.new_client or a.old_client)
        wanted["new"] = new
    try:
        clients = {arm: http_client(c) for arm, (_, c) in wanted.items()}
    except ValueError as e:
        sys.exit(str(e))
    if (
        "new" in wanted
        and not a.self_check
        and (wanted["new"][0], clients["new"]["used"])
        == (a.old_python, clients["old"]["used"])
    ):
        sys.exit("new is the same as the old: leave --new-... out for a baseline")
    workloads = run.parse_workloads(a.workloads)
    # A run is a process: ten runs, not ten iterations in one of them.
    p = profile(a.profile, {"repeat": 1, "warmup": 1, **run.parse_set(a.set)})
    net = netem.current_profile()
    todo = []
    gb = 0.0
    for name in a.targets:
        if name not in run.PY_IMPLS or name in run.PUBLIC:
            sys.exit(f"unknown target {name!r}")
        if net and name not in run.NET_TARGETS:
            sys.exit(f"{name} is not shaped by a network profile")
        if why := run.available(name) or run.service_problem(name):
            sys.exit(f"{name}: {why}")
        ws = run.workloads_for(name, "fsfast", workloads)
        if not ws:
            sys.exit(f"{name} has none of the workloads")
        if real_root(name):
            gb += sum(run.transfer_bytes(p, ws, a.runs * len(wanted))) / 1e9
        todo.append((name, ws))
    if gb > a.max_gb:
        sys.exit(f"up to {gb:.1f} GB to and from a real service: more than --max-gb")
    builds = {arm: build_of(python) for arm, (python, _) in wanted.items()}
    if "new" in wanted and not a.self_check:
        # Two paths can lead to one build.
        for arm in ("old", "old2"):
            if (builds["new"]["sha256"], clients["new"]["used"]) == (
                builds[arm]["sha256"],
                clients[arm]["used"],
            ):
                sys.exit(
                    f"new is the same build as {arm}, with the same client: "
                    "nothing would be compared (--self-check if that is meant)"
                )
    doc: dict[str, Any] = {
        "meta": {
            "complete": False,
            "planned": len(todo) * a.runs * len(wanted),
            "self_check": a.self_check,
            "created_at": _dt.datetime.now(_dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ"),
            "label": a.label,
            "runs": a.runs,
            "profile": a.profile,
            "workloads": workloads,
            "machine": run.machine(),
            "git": run.git_info(),
            "arms": {
                arm: {"build": builds[arm], "http_client": clients[arm]}
                for arm in wanted
            },
            **({"net_profile": net} if net else {}),
        },
        "params": p.to_json(),
        "runs": [],
    }
    stamp = doc["meta"]["created_at"]
    out = Path(a.out)
    path = out / f"oldnew-{stamp}{'-' + a.label if a.label else ''}.json"
    failed = False
    server: Any = None

    def write(file: Path, text: str) -> None:
        # Whole or not at all: the job may be killed at any time.
        out.mkdir(parents=True, exist_ok=True)
        tmp = file.with_name(file.name + ".tmp")
        tmp.write_text(run.redact(text) + "\n")
        tmp.replace(file)

    def save() -> None:
        write(path, json.dumps(doc, indent=1))

    try:
        for name, ws in todo:
            if run.base(name) == "http":
                nginx = run.find_nginx(a.nginx)
                server = run.http_server(name, nginx, Path(a.local_dir), bool(net))
                if isinstance(server, str):
                    sys.exit(f"{name}: {server}")
            for i, (r, arm) in enumerate(schedule(list(wanted), a.runs)):
                run.log(f"== {name} / {arm} (run {r + 1} of {a.runs})")
                python, client = wanted[arm]
                unique = f"fsbench-{stamp.lower()}-{os.getpid()}-{i}"
                target = run.Target(name, unique, Path(a.local_dir), server)
                load = list(os.getloadavg())
                one = run.run_python(
                    python,
                    target,
                    "fsfast",
                    p,
                    ws,
                    a.timeout,
                    isolate=True,
                    http_client=client,
                )
                one.update(arm=arm, round=r, target=name, loadavg_before=load)
                if one.get("binary") not in (None, builds[arm]["sha256"]):
                    one["error"] = (
                        f"the run imported another fsfast than the {arm} build: "
                        f"{one['binary'][:12]}"
                    )
                    one["results"] = []
                bad = [x["error"] for x in one.get("results", []) if x.get("error")]
                failed |= bool(one.get("error") or bad)
                doc["runs"].append(one)
                # Hours of runs: what is done stays.
                save()
                if (i + 1) % len(wanted) == 0:
                    write(path.with_suffix(".md"), report(doc))
            if isinstance(server, run.Nginx):
                server.stop()
                run.shutil.rmtree(server.docroot, ignore_errors=True)
                server = None
    finally:
        if isinstance(server, run.Nginx):
            server.stop()
            run.shutil.rmtree(server.docroot, ignore_errors=True)
    doc["meta"]["complete"] = True
    save()
    text = run.redact(report(doc))
    write(path.with_suffix(".md"), text)
    print(text)
    if inconclusive(cells(doc["runs"])):
        # GitHub shows this on the run's page; the exit status does not.
        print(
            f"::warning title=Old against new::no cell is conclusive for "
            f"{' '.join(a.targets)}: this run proves nothing"
        )
    run.log(f"wrote {path} and {path.with_suffix('.md')}")
    bad_cell = any(c["verdict"] in ("slower", "requests differ") for c in cells(doc["runs"]))
    return 1 if failed or bad_cell else 0


if __name__ == "__main__":
    sys.exit(main())
