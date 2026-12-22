"""Tests of what ``docs/phases/http-client-plan.md`` step 3.1 added to the
harness: the client choice, the targets over TLS, the cells that isolate the
HTTP client, and the comparison of an old with a new build.

    .venv/bin/python -m pytest bench/test_http_cells.py -q

They need no services: the HTTP cells run against a server in this process.
The test of the TLS front needs docker and runs when
``FSFAST_WEB_GCS_UPSTREAM`` and ``FSFAST_WEB_AZURE_UPSTREAM`` name two free
ports and the front was started with them (bench/README.md).
"""

from __future__ import annotations

import http.server
import json
import os
import re
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "netem"))

import benchcfg
import netem
import oldnew
import pyworker
import run

SCRIPT = HERE.parent / "scripts" / "test-services.sh"
TINY = replace(
    benchcfg.PROFILES["tiny"],
    chunk=64 << 10,
    cold_count=8,
    many_count=40,
    many_concurrency=8,
    stream_size=8 << 20,
    repeat=2,
    warmup=1,
)
CELLS = {
    "C1": "cold-start",
    "C2": "many-small",
    "C3": "stream-read",
    "C4": "stream-write",
}


# -- the choice of the client -------------------------------------------------


def test_the_client_is_recorded_as_what_really_runs() -> None:
    for asked in (None, "reqwest"):
        got = benchcfg.http_client(asked)
        assert got == {"requested": asked, "used": "reqwest", "read_by_client": False}


def test_native_is_refused_until_the_client_has_it() -> None:
    with pytest.raises(ValueError, match="native.*not built"):
        benchcfg.http_client("native")
    for bad in ("", "hyper", "Native"):
        with pytest.raises(ValueError, match="reqwest or native"):
            benchcfg.http_client(bad)


@pytest.mark.parametrize("how", ["option", "environment"])
def test_the_harness_refuses_native_before_it_measures(
    how: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    args = ["--targets", "memory", "--out", str(tmp_path)]
    if how == "option":
        args += ["--http-client", "native"]
    else:
        monkeypatch.setenv("FSFAST_HTTP_CLIENT", "native")
    with pytest.raises(SystemExit, match="not built"):
        run.main(args)
    assert list(tmp_path.iterdir()) == []


def test_the_worker_gets_the_client_and_refuses_native_too(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[dict[str, str]] = []

    def fake(cmd: list[str], timeout: float, env: Any = None, stream: bool = False):
        seen.append(env)
        return {"results": []}, ""

    monkeypatch.setattr(run, "run_json", fake)
    target = run.Target("memory", "u", Path("/x"), None)
    run.run_python("py", target, "fsfast", TINY, ["W1"], 1, http_client="reqwest")
    assert seen[-1]["FSFAST_HTTP_CLIENT"] == "reqwest"
    # Nothing asked for: the variable stays unset, as for a user.
    monkeypatch.delenv("FSFAST_HTTP_CLIENT", raising=False)
    run.run_python("py", target, "fsfast", TINY, ["W1"], 1)
    assert "FSFAST_HTTP_CLIENT" not in seen[-1]
    out = subprocess.run(
        [sys.executable, str(HERE / "pyworker.py"), "--target", "memory"]
        + ["--impl", "fsfast", "--root", "/x", "--params", "{}"],
        env={**os.environ, "FSFAST_HTTP_CLIENT": "native"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert out.returncode != 0 and "not built" in out.stderr


# -- targets over TLS ---------------------------------------------------------


def web_env(monkeypatch: pytest.MonkeyPatch, root: Path) -> None:
    for t in ("GCS", "AZURE", "S3"):
        monkeypatch.delenv(f"FSFAST_BENCH_{t}_ROOT", raising=False)
    for k, v in {
        "FSFAST_TEST_WEB_CA": "/ca.pem",
        "FSFAST_TEST_WEB_BENCH_HTTP": "http://127.0.0.1:18448",
        "FSFAST_TEST_WEB_BENCH_HTTPS": "https://127.0.0.1:18449",
        "FSFAST_TEST_WEB_BENCH_ROOT": str(root),
        "FSFAST_TEST_WEB_GCS_ENDPOINT": "https://127.0.0.1:18446",
        "FSFAST_TEST_WEB_AZURE_ENDPOINT": "https://127.0.0.1:18447/devstoreaccount1",
        "FSFAST_TEST_WEB_AZURE_CONNECTION_STRING": "AccountName=devstoreaccount1;"
        "AccountKey=k==;BlobEndpoint=https://127.0.0.1:18447/devstoreaccount1;",
    }.items():
        monkeypatch.setenv(k, v)


def test_tls_targets_differ_only_in_what_fsfast_offers(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    web_env(monkeypatch, tmp_path)
    for kind in ("http", "gcs", "azure"):
        h1, h2 = f"{kind}-h1", f"{kind}-h2"
        assert {h1, h2} <= set(benchcfg.TLS_TARGETS)
        assert benchcfg.base(h1) == benchcfg.base(h2) == kind
        assert benchcfg.storage_options(h1) == benchcfg.storage_options(h2)
        assert benchcfg.fsfast_options(h1) == {"http2": False, "ca_bundle": "/ca.pem"}
        assert benchcfg.fsfast_options(h2) == {"http2": True, "ca_bundle": "/ca.pem"}
        assert run.PY_IMPLS[h2] == run.PY_IMPLS[kind]
        assert run.available(h2) is None
    assert benchcfg.storage_options("gcs-h2")["endpoint_url"].startswith("https://")
    assert "https://" in benchcfg.storage_options("azure-h1")["connection_string"]
    assert run.service_addr("gcs-h2") == ("127.0.0.1", 18446)
    assert run.service_addr("azure-h2") == ("127.0.0.1", 18447)
    # The plain targets and "all" stay what they were.
    assert benchcfg.fsfast_options("gcs") == {}
    assert not set(benchcfg.TLS_TARGETS) & set(benchcfg.TARGETS)
    monkeypatch.delenv("FSFAST_TEST_WEB_GCS_ENDPOINT")
    assert "start web front" in (run.available("gcs-h2") or "")


def test_a_real_bucket_needs_no_front(monkeypatch: pytest.MonkeyPatch) -> None:
    for name in list(os.environ):
        if name.startswith("FSFAST_TEST_WEB"):
            monkeypatch.delenv(name)
    monkeypatch.setenv("FSFAST_BENCH_GCS_ROOT", "bucket")
    assert run.available("gcs-h1") is None and run.service_addr("gcs-h1") is None
    assert benchcfg.storage_options("gcs-h1") == {}
    assert benchcfg.fsfast_options("gcs-h1") == {"http2": False}


def test_cells_count_towards_the_transfer_cap() -> None:
    p = replace(TINY, stream_size=1000, many_count=10, many_size=10, cold_count=5)
    assert run.transfer_bytes(p, ["C3"], 2) == (2000, 6000)
    assert run.transfer_bytes(p, ["C4"], 1) == (3000, 0)
    assert run.transfer_bytes(p, ["C2"], 1) == (100, 300)
    assert run.transfer_bytes(p, ["C1"], 1) == (50, 150)


def test_which_cells_run_where() -> None:
    cells = list(CELLS)
    assert run.workloads_for("s3", "fsfast", cells) == cells
    assert run.workloads_for("gcs-h2", "opendal", cells) == cells
    assert run.workloads_for("smb", "fsfast", ["W1", *cells]) == ["W1"]
    assert run.workloads_for("s3", "awscrt", ["W1", *cells]) == ["W1"]
    # obstore has no upload from a file over plain HTTP.
    assert run.workloads_for("http-h2", "obstore", cells) == ["C1", "C2", "C3"]
    assert run.ALL_WORKLOADS == [f"W{i}" for i in range(1, 9)]
    assert run.parse_workloads("cells") == cells
    assert run.parse_workloads("w1, cells") == ["W1", *cells]
    with pytest.raises(SystemExit, match="C9"):
        run.parse_workloads("C9")
    # The plan's sizes.
    p = benchcfg.PROFILES["default"]
    assert (p.cold_count, p.many_count, p.many_size, p.many_concurrency) == (
        64,
        10_000,
        1024,
        64,
    )
    assert p.stream_size == 4 << 30


# -- the cells ----------------------------------------------------------------


class Files(http.server.BaseHTTPRequestHandler):
    """A document root with PUT, and nginx's stub_status counters."""

    protocol_version = "HTTP/1.1"
    root: Path
    accepted = 0
    requests = 0
    lock = threading.Lock()

    def setup(self) -> None:
        super().setup()
        with self.lock:
            type(self).accepted += 1

    def log_message(self, *a: Any) -> None:
        pass

    def answer(self, status: int, body: bytes = b"") -> None:
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_GET(self) -> None:
        with self.lock:
            type(self).requests += 1
        if self.path == benchcfg.STATUS_PATH:
            n, r = self.accepted, self.requests
            text = f"Active connections: 1 \nserver accepts handled requests\n {n} {n} {r} \n"
            self.answer(200, text.encode())
            return
        f = self.root / self.path.lstrip("/")
        want = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
        if f.is_file() and want:
            data, start = f.read_bytes(), int(want[1])
            part = data[start : int(want[2]) + 1]
            self.send_response(206)
            end = start + len(part) - 1
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
            self.send_header("Content-Length", str(len(part)))
            self.end_headers()
            self.wfile.write(part)
        elif f.is_file():
            self.answer(200, f.read_bytes())
        else:
            self.answer(404)

    do_HEAD = do_GET

    def do_PUT(self) -> None:
        with self.lock:
            type(self).requests += 1
        f = self.root / self.path.lstrip("/")
        if "Content-Length" in self.headers:
            data = self.rfile.read(int(self.headers["Content-Length"]))
        else:
            data = b""
            while size := int(self.rfile.readline(), 16):
                data += self.rfile.read(size)
                self.rfile.readline()
            self.rfile.readline()
        f.write_bytes(data)
        self.answer(201)


@pytest.fixture
def files(tmp_path: Path) -> Iterator[tuple[str, Path]]:
    handler = type("H", (Files,), {"root": tmp_path, "lock": threading.Lock()})
    # The default queue of 5 refuses some of a cold start's connections.
    server = type(
        "S", (http.server.ThreadingHTTPServer,), {"request_queue_size": 128}
    )
    srv = server(("127.0.0.1", 0), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_address[1]}", tmp_path
    srv.shutdown()
    srv.server_close()


def worker(
    target: str,
    impl: str,
    root: str,
    cell: str,
    *more: str,
    env: dict[str, str] | None = None,
) -> dict:
    out = subprocess.run(
        [sys.executable, str(HERE / "pyworker.py"), "--target", target]
        + ["--impl", impl, "--root", root, "--workloads", cell]
        + ["--params", json.dumps(TINY.to_json()), *more],
        capture_output=True,
        text=True,
        timeout=300,
        check=True,
        env=os.environ
        | {"NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"}
        | (env or {}),
    )
    doc = json.loads(out.stdout)
    assert not doc.get("error"), doc
    return doc


@pytest.mark.parametrize("cell", list(CELLS))
@pytest.mark.parametrize("impl", ["fsfast", "reference"])
def test_the_cells_over_http(impl: str, cell: str, files: tuple[str, Path]) -> None:
    pytest.importorskip("fsfast")
    base, disk = files
    doc = worker("http", impl, f"{base}/r", cell, "--disk-root", str(disk / "r"))
    [r] = doc["results"]
    assert (r["workload"], r["name"]) == (cell, CELLS[cell])
    assert not r.get("error"), r
    assert len(r["times_s"]) == 2 and r["cpu_s"]["median"] > 0
    assert r["max_rss_mib"] > 0
    ops = {"C1": TINY.cold_count, "C2": TINY.many_count}.get(cell, 1)
    assert r["ops_per_iter"] == ops
    # Counted by the server, so that every implementation has the figure.
    assert r["server_requests"] >= ops
    if impl == "fsfast":
        assert r["requests"] == r["server_requests"]
        assert doc["http_client"]["used"] == "reqwest"
    else:
        assert "http_client" not in doc
    if cell == "C1":
        # A new filesystem object has no connection to take over.
        assert r["server_connections"] >= 1
    if cell in ("C3", "C4"):
        assert r["server_connections"] <= 1
        assert r["bytes_per_iter"] == TINY.stream_size
        # 8 MiB is one request, not one per 5 MiB block: many small ones in
        # turn would measure the round trip and never fill a window.
        assert r["server_requests"] == 1


def test_warm_connections_are_used_again(files: tuple[str, Path]) -> None:
    pytest.importorskip("fsfast")
    base, disk = files
    doc = worker("http", "fsfast", f"{base}/r", "C2", "--disk-root", str(disk / "r"))
    assert doc["results"][0]["server_connections"] < TINY.many_concurrency


def test_every_cell_has_its_own_process(monkeypatch: pytest.MonkeyPatch) -> None:
    """Peak memory is a figure of a process."""
    ran: list[str] = []

    def fake(cmd: list[str], *a: Any, **k: Any):
        w = cmd[cmd.index("--workloads") + 1]
        ran.append(w)
        doc: dict[str, Any] = {"results": [{"workload": x} for x in w.split(",")]}
        if w == "C3":
            doc["error"] = "boom"
        return doc | {"max_rss_mib": len(ran)}, ""

    monkeypatch.setattr(run, "run_json", fake)
    t = run.Target("memory", "u", Path("/x"), None)
    doc = run.run_python("py", t, "fsfast", TINY, ["W1", "W3", "C1", "C3"], 1)
    assert ran == ["W1,W3", "C1", "C3"]
    assert [r["workload"] for r in doc["results"]] == ["W1", "W3", "C1", "C3"]
    assert doc["error"] == "boom" and doc["max_rss_mib"] == 1
    run.run_python("py", t, "fsfast", TINY, ["W1", "W3"], 1, isolate=True)
    assert ran[3:] == ["W1", "W3"]


def test_curl_runs_the_cells(files: tuple[str, Path], tmp_path: Path) -> None:
    base, disk = files
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    t = run.Target("http", "u", tmp_path, run.HttpServer(base, disk))
    doc = run.Native(t, TINY, scratch, None).run(list(CELLS))
    assert not doc.get("error"), doc
    got = {r["workload"]: r for r in doc["results"]}
    assert set(got) == set(CELLS)
    for r in got.values():
        assert not r.get("error"), r
        assert r["cpu_s"]["median"] > 0 and r["max_rss_mib"] > 0
    assert not (disk / "u-native").exists()


def test_s5cmd_commands_for_the_cells(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for k in ("ENDPOINT", "KEY", "SECRET"):
        monkeypatch.setenv(f"FSFAST_TEST_S3_{k}", "x")
    monkeypatch.delenv("FSFAST_BENCH_S3_ROOT", raising=False)
    calls: list[str] = []

    def fake(cmd: list[str], **k: Any) -> run.Usage:
        calls.append(" ".join(cmd))
        return run.Usage(1.0, 0.5, 10.0)

    monkeypatch.setattr(run, "timed_usage", fake)
    monkeypatch.setattr(run, "timed", lambda cmd, **k: 0.1)
    monkeypatch.setattr(run.subprocess, "run", lambda *a, **k: None)
    monkeypatch.setattr(run.S3Tool, "arrived", lambda self, d, n: None)
    t = run.Target("s3", "u", tmp_path, None)
    doc = run.S3Tool("s5cmd", t, TINY, tmp_path).run(["C1", "C2", "C3", "C4"])
    assert not doc.get("error"), doc
    assert [r["workload"] for r in doc["results"]] == ["C1", "C2", "C3", "C4"]
    assert "--numworkers 8 cp s3://u-s5cmd/many/*" in calls[3]
    assert any("cat --concurrency 1 s3://u-s5cmd/stream.bin" in c for c in calls)
    assert any("cp --concurrency 1 " in c for c in calls)


def test_the_report_shows_the_three_measures_and_the_requests() -> None:
    def res(impl: str, cpu: float) -> dict[str, Any]:
        r = {"workload": "C2", "name": "many-small", "impl": impl}
        r |= run.summarize([2.0], nbytes=1024 * 1000, ops=1000)
        r |= {"cpu_s": {"best": cpu, "median": cpu}, "max_rss_mib": 50.0}
        return r | {"server_requests": 1000, "server_connections": 64}

    doc = {
        "runs": [
            {"target": "s3", "impl": i, "results": [res(i, c)]}
            for i, c in (("fsfast", 0.5), ("obstore", 1.0))
        ]
    }
    text = run.report(doc)
    assert "| s3 | C2 many-small | fsfast | 500 ops/s | 0.500 s/1000 ops | 50 |" in text
    assert "| 1,000 | 64 |" in text
    big = {"workload": "C3", "name": "stream-read", "impl": "fsfast"}
    big |= run.summarize([1.0], nbytes=1 << 30, ops=1) | {"cpu_s": {"median": 2.0}}
    assert run.cpu_cost(big) == ("s/GiB", 2.0)


# -- netem --------------------------------------------------------------------


def test_http_is_shaped(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    cfg = netem.load_config()
    ports = {s.name: s.upstream_port for s in cfg.services}
    assert ports["http"] == 18448 and ports["http-tls"] == 18449
    assert ports["gcs-tls"] == 18446 and ports["azure-tls"] == 18447
    listens = [s.listen_port for s in cfg.services]
    assert len(set(listens) | set(ports.values())) == 2 * len(cfg.services)
    assert {"http", *benchcfg.TLS_TARGETS} <= set(run.NET_TARGETS)

    # The harness' own nginx would run inside the namespace, unshaped.
    for name in list(os.environ):
        if name.startswith("FSFAST_TEST_WEB"):
            monkeypatch.delenv(name)
    applied = netem.Applied(0, "ns", "netem", {"name": "rtt20-1g"}, "a", "b")
    monkeypatch.setenv(netem.INNER_ENV, json.dumps(applied.to_json()))
    monkeypatch.setattr(run, "find_nginx", lambda _: "/usr/sbin/nginx")
    why = run.http_server("http", "/usr/sbin/nginx", tmp_path, shaped=True)
    assert isinstance(why, str) and "start web bench" in why
    web_env(monkeypatch, tmp_path)
    got = run.http_server("http", None, tmp_path, shaped=True)
    assert isinstance(got, run.HttpServer) and got.base == "http://127.0.0.1:18448"
    got = run.http_server("http-h2", None, tmp_path, shaped=False)
    assert isinstance(got, run.HttpServer) and got.base == "https://127.0.0.1:18449"
    assert run.default_targets(shaped=True) == [
        "s3",
        "gcs",
        "azure",
        "smb",
        "smb-enc",
        "sftp",
    ]


# -- old against new ----------------------------------------------------------


def test_the_arms_take_turns() -> None:
    order = oldnew.schedule(["old", "old2", "new"], 6)
    assert len(order) == 18
    for r in range(6):
        assert {a for _, a in order[3 * r : 3 * r + 3]} == {"old", "old2", "new"}
    for arm in ("old", "old2", "new"):
        # Every arm runs in every position equally often.
        assert sorted(i % 3 for i, (_, a) in enumerate(order) if a == arm) == [
            0,
            0,
            1,
            1,
            2,
            2,
        ]


@pytest.mark.parametrize(
    ("old", "old2", "new", "higher", "verdict"),
    [
        # Within 3 %.
        (100, 100, 97.5, True, "not slower"),
        (100, 100, 96.5, True, "slower"),
        (100, 100, 104, True, "faster"),
        # Less CPU or memory is better.
        (100, 100, 102.5, False, "not slower"),
        (100, 100, 104, False, "slower"),
        (100, 100, 96, False, "faster"),
        # Two old builds are 6 % apart: that is the tolerance, in either order.
        (100, 106, 95, True, "not slower"),
        (106, 100, 100.5, True, "not slower"),
        (100, 106, 93, True, "slower"),
        # More than 10 % apart: nothing can be said, whatever new did.
        (100, 111, 50, True, "inconclusive"),
        (100, 111, 200, True, "inconclusive"),
        (0, 0, 1, False, "inconclusive"),
    ],
)
def test_the_rule_of_the_plan(
    old: float, old2: float, new: float, higher: bool, verdict: str
) -> None:
    got = oldnew.judge([old] * 10, [old2] * 10, [new] * 10, higher)
    assert got["verdict"] == verdict, got


def test_too_few_runs_prove_nothing() -> None:
    got = oldnew.judge([100.0] * 10, [100.0] * 10, [100.0] * 9, True)
    assert got["verdict"] == "inconclusive" and "9 runs" in got["why"]
    base = oldnew.judge([100.0] * 10, [101.0] * 10, None, True)
    assert base["verdict"] == "baseline" and base["change"] is None
    assert oldnew.judge([100.0] * 3, [101.0] * 3, None, True)["verdict"] == (
        "inconclusive"
    )
    # The median, so that one slow run does not decide.
    assert oldnew.judge([100.0] * 10, [100.0] * 10, [100.0] * 9 + [1.0], True)[
        "verdict"
    ] == ("not slower")


def cell_run(mbs: float, cpu: float, rss: float, requests: int) -> dict[str, Any]:
    r = {"workload": "C3", "name": "stream-read"}
    r |= run.summarize([1.0], nbytes=int(mbs * 1e6), ops=1)
    r |= {"cpu_s": {"median": cpu}, "max_rss_mib": rss, "requests": requests}
    return {"target": "s3", "results": [r]}


def test_a_cell_needs_all_three_measures_and_equal_requests() -> None:
    def table(new: dict[str, Any]) -> str:
        runs = []
        for i in range(10):
            for arm, x in (
                ("old", cell_run(100, 1, 50, 7)),
                ("old2", cell_run(100, 1, 50, 7)),
                ("new", new),
            ):
                runs.append({"arm": arm, "round": i, **x})
        [cell] = oldnew.cells(runs)
        return cell["verdict"]

    assert table(cell_run(100, 1, 50, 7)) == "not slower"
    assert table(cell_run(150, 0.5, 40, 7)) == "not slower"
    assert table(cell_run(150, 1, 60, 7)) == "slower"
    assert table(cell_run(100, 1, 50, 8)) == "requests differ"


def test_a_failed_run_is_not_a_fast_one() -> None:
    runs = [
        {"arm": arm, "round": i, **cell_run(100, 1, 50, 7)}
        for i in range(10)
        for arm in ("old", "old2", "new")
    ]
    bad = next(r for r in runs if r["arm"] == "new")
    bad["results"] = [{"workload": "C3", "name": "stream-read", "error": "boom"}]
    [cell] = oldnew.cells(runs)
    assert cell["verdict"] == "inconclusive" and cell["failed"] == {"new": 1}
    text = oldnew.report({"meta": {"runs": 10}, "runs": runs})
    assert "inconclusive" in text and "1 failed" in text


def test_oldnew_refuses_what_it_cannot_compare(tmp_path: Path) -> None:
    out = ["--targets", "memory", "-w", "W1", "--out", str(tmp_path)]
    with pytest.raises(SystemExit, match="not built"):
        oldnew.main([*out, "--new-client", "native"])
    with pytest.raises(SystemExit, match="same as the old"):
        oldnew.main([*out, "--new-client", "reqwest"])
    assert list(tmp_path.iterdir()) == []


def test_oldnew_records_a_baseline(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    args = ["--targets", "memory", "-w", "W3", "--profile", "tiny", "--runs", "2"]
    assert oldnew.main([*args, "--out", str(tmp_path)]) == 0
    doc = json.loads(next(tmp_path.glob("oldnew-*.json")).read_text())
    assert [r["arm"] for r in doc["runs"]] == ["old", "old2", "old2", "old"]
    assert doc["meta"]["arms"]["old"]["http_client"]["used"] == "reqwest"
    text = next(tmp_path.glob("oldnew-*.md")).read_text()
    # Two runs are no baseline, and the same build twice is said to be that.
    assert "inconclusive" in text and "same binary" in text


# -- scripts/test-services.sh -------------------------------------------------


def script(*args: str, **env: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(SCRIPT), *args],
        capture_output=True,
        text=True,
        env={**os.environ, **env},
        timeout=60,
        check=False,
    )


def test_the_script_knows_the_new_services(tmp_path: Path) -> None:
    out = script("status", FSFAST_TEST_STATE=str(tmp_path)).stdout
    assert "web-front " in out and "web-bench " in out
    assert script("start", "web", "nope").returncode == 2


def front_ports() -> tuple[int, int] | None:
    a, b = (os.environ.get(f"FSFAST_WEB_{n}_UPSTREAM") for n in ("GCS", "AZURE"))
    return (int(a), int(b)) if a and b else None


class Echo(http.server.BaseHTTPRequestHandler):
    """Answers with the request as it arrived."""

    protocol_version = "HTTP/1.1"
    first_chunk = 0.0

    def log_message(self, *a: Any) -> None:
        pass

    def do_PUT(self) -> None:
        got = 0
        if n := int(self.headers.get("Content-Length") or 0):
            got = len(self.rfile.read(1))
            type(self).first_chunk = time.monotonic()
            got += len(self.rfile.read(n - 1))
        body = json.dumps(
            {"path": self.path, "headers": self.headers.items(), "body": got}
        ).encode()
        self.send_response(200)
        # fake-gcs-server builds upload addresses from the request's host, an
        # older one from its own.
        own = f"127.0.0.1:{self.server.server_address[1]}"
        host = own if self.command == "GET" else self.headers["Host"]
        self.send_header("Location", f"http://{host}/a")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_PUT


@pytest.mark.skipif(front_ports() is None, reason="no front with a test upstream")
@pytest.mark.parametrize("proto", ["--http1.1", "--http2"])
def test_the_front_passes_requests_through_unchanged(proto: str) -> None:
    ports = front_ports()
    assert ports
    host = "127.0.0.1" if sys.platform == "darwin" else "0.0.0.0"
    srvs = [http.server.ThreadingHTTPServer((host, p), Echo) for p in ports]
    for s in srvs:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    ca = os.environ["FSFAST_TEST_WEB_CA"]
    curl = ["curl", "-sS", "--noproxy", "*", "--cacert", ca, proto, "--path-as-is"]
    try:
        for front, upstream in ((18446, ports[0]), (18447, ports[1])):
            at = f"https://127.0.0.1:{front}"
            path = "/storage/v1/b/x/o/a%2Fb%20c%2B+//..%2F./d~?q=%2F&e=&f=a+b"
            p = subprocess.run(
                [*curl, "-D", "-", "-X", "PUT", "-d", "12345", at + path]
                + ["-H", "x-ms-meta-under_score: 1", "-H", "Range: bytes=0-4"]
                + ["-H", "Authorization: SharedKey a:b=="],
                capture_output=True,
                text=True,
                check=True,
            )
            head, _, body = p.stdout.replace("\r", "").partition("\n\n")
            assert head.startswith("HTTP/2 " if proto == "--http2" else "HTTP/1.1 ")
            got = json.loads(body)
            h = {k.lower(): v for k, v in got["headers"]}
            assert got["path"] == path and got["body"] == 5
            assert h["host"] == f"127.0.0.1:{front}"
            assert h["x-ms-meta-under_score"] == "1" and h["range"] == "bytes=0-4"
            assert h["authorization"] == "SharedKey a:b==" and h["content-length"] == "5"
            assert "connection" not in h and "x-forwarded-for" not in h
            # An upload address must lead back through the front.
            tls = "https" if front == 18446 else "http"
            assert f"ocation: {tls}://127.0.0.1:{front}/a\n" in head + "\n"
            if front == 18446:
                old = subprocess.run(
                    [*curl, "-I", "-X", "GET", f"{at}/storage/x"],
                    capture_output=True,
                    text=True,
                    check=True,
                )
                assert f"ocation: {at}/a" in old.stdout

            # The emulator tells its bucket paths by its own host name.
            xml = subprocess.run(
                [*curl, f"{at}/bucket/key"], capture_output=True, text=True, check=True
            )
            seen = dict(json.loads(xml.stdout)["headers"])["Host"]
            own = "127.0.0.1:4443" if front == 18446 else f"127.0.0.1:{front}"
            assert seen == own

            # The body goes on while it arrives; it is not stored first.
            Echo.first_chunk = 0.0
            slow = subprocess.Popen(
                [*curl, "-T", "-", "-H", "Content-Length: 200000", f"{at}/storage/s"]
                if proto == "--http2"
                else [*curl, "-T", "-", "-H", "Transfer-Encoding:"]
                + ["-H", "Content-Length: 200000", f"{at}/storage/s"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
            assert slow.stdin
            slow.stdin.write(b"x" * 100_000)
            slow.stdin.flush()
            time.sleep(1)
            half = Echo.first_chunk
            slow.communicate(b"x" * 100_000, timeout=20)
            assert half, "nothing had arrived when half of the body was sent"
    finally:
        for s in srvs:
            s.shutdown()
            s.server_close()


def test_the_ports_are_loopback_only_and_nothing_restarts_an_emulator() -> None:
    text = SCRIPT.read_text()
    body = text[text.index("start_web_front()") : text.index("start_web_caddy()")]
    published = [w for w in body.split() if w.count(":") == 2 and w[0].isdigit()]
    assert len(published) == 4
    assert all(w.startswith("127.0.0.1:") for w in published)
    assert "$NGINX_IMAGE" in body
    for name in ("fsfast-gcs", "fsfast-azure", "fsfast-s3"):
        assert name not in body
    ports = [w.split(":")[1] for w in published]
    assert ports == ["18446", "18447", "18448", "18449"]


def test_pyworker_knows_the_status_format() -> None:
    text = "Active connections: 2 \nserver accepts handled requests\n 7 7 31 \nReading: 0"
    assert pyworker.parse_status(text) == (7, 31)


# spec: none; every implementation passes its arguments its own way.
@pytest.mark.parametrize("impl", ["fsfast", "reference"])
def test_the_cells_over_s3(impl: str, tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    pytest.importorskip("s3fs")
    server = pytest.importorskip("moto.server")
    s3 = server.ThreadedMotoServer(ip_address="127.0.0.1", port=0, verbose=False)
    s3.start()
    try:
        host, port = s3.get_host_and_port()
        env = {
            "FSFAST_TEST_S3_ENDPOINT": f"http://{host}:{port}",
            "FSFAST_TEST_S3_KEY": "a",
            "FSFAST_TEST_S3_SECRET": "b",
        }
        for cell, name in CELLS.items():
            doc = worker("s3", impl, f"cells-{impl}", cell, env=env)
            [r] = doc["results"]
            assert r["name"] == name and not r.get("error"), r
            assert len(r["times_s"]) == 2 and r["cpu_s"]["median"] > 0
            if impl == "fsfast":
                n = {"C1": TINY.cold_count, "C2": TINY.many_count, "C3": 1}
                assert r["requests"] == n.get(cell, r["requests"])
    finally:
        s3.stop()


# spec: none; decision O15 and the rules for this repository's workflows.
def test_the_workflow_is_started_by_hand_and_trusts_no_input() -> None:
    yaml = pytest.importorskip("yaml")
    f = HERE.parent / ".github" / "workflows" / "bench-http-client.yml"
    doc = yaml.safe_load(f.read_text())
    on = doc[True]  # YAML 1.1 reads the key `on` as a boolean
    assert list(on) == ["workflow_dispatch"]
    assert all(i["type"] == "choice" for i in on["workflow_dispatch"]["inputs"].values())
    assert doc["permissions"] == {"contents": "read"}
    for job in doc["jobs"].values():
        assert "permissions" not in job
        for step in job["steps"]:
            assert "${{" not in step.get("run", ""), step
    assert set(doc["jobs"]["bench"]["strategy"]["matrix"]["target"]) == {
        "s3",
        *benchcfg.TLS_TARGETS,
    }
