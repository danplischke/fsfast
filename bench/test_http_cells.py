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

import asyncio
import http.server
import io
import json
import os
import re
import subprocess
import sys
import threading
import time
import types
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
    for asked, used in ((None, "reqwest"), ("reqwest", "reqwest"), ("native", "native")):
        got = benchcfg.http_client(asked)
        assert got == {"requested": asked, "used": used, "read_by_client": True}


@pytest.mark.parametrize("bad", ["", "hyper", "Native"])
def test_an_unknown_client_is_refused(bad: str) -> None:
    with pytest.raises(ValueError, match="reqwest or native"):
        benchcfg.http_client(bad)


@pytest.mark.parametrize("how", ["option", "environment"])
def test_the_harness_refuses_an_unknown_client_before_it_measures(
    how: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    args = ["--targets", "memory", "--out", str(tmp_path)]
    if how == "option":
        args += ["--http-client", "hyper"]
    else:
        monkeypatch.setenv("FSFAST_HTTP_CLIENT", "hyper")
    with pytest.raises(SystemExit):
        run.main(args)
    assert list(tmp_path.iterdir()) == []


def test_the_worker_gets_the_client_and_refuses_an_unknown_one(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[dict[str, str]] = []

    def fake(cmd: list[str], timeout: float, env: Any = None, stream: bool = False):
        seen.append(env)
        return {"results": []}, ""

    monkeypatch.setattr(run, "run_json", fake)
    target = run.Target("memory", "u", Path("/x"), None)
    for name in ("reqwest", "native"):
        run.run_python("py", target, "fsfast", TINY, ["W1"], 1, http_client=name)
        assert seen[-1]["FSFAST_HTTP_CLIENT"] == name
    # Nothing asked for: the variable stays unset, as for a user.
    monkeypatch.delenv("FSFAST_HTTP_CLIENT", raising=False)
    run.run_python("py", target, "fsfast", TINY, ["W1"], 1)
    assert "FSFAST_HTTP_CLIENT" not in seen[-1]
    out = subprocess.run(
        [sys.executable, str(HERE / "pyworker.py"), "--target", "memory"]
        + ["--impl", "fsfast", "--root", "/x", "--params", "{}"],
        env={**os.environ, "FSFAST_HTTP_CLIENT": "hyper"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert out.returncode != 0 and "reqwest or native" in out.stderr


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
    assert r["max_rss_mib"] > 0 and r["method"]
    # Only what the harness made is removed, and all of it (C3's object is a
    # file, not a directory).
    assert list(disk.iterdir()) == []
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
    # The warm-up opened them. A few may still be new: a request can start
    # just before the previous one has handed its connection back (0 to 2 of
    # 40 requests seen on a loaded machine; without reuse it would be 40).
    assert doc["results"][0]["server_connections"] < TINY.many_concurrency // 2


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
        assert r["cpu_s"]["median"] > 0 and r["method"]
        # Measured, or said to be below what can be measured.
        assert r.get("max_rss_mib", 0) > 0 or r["max_rss_at_most_mib"] > 0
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
    methods = {r["workload"]: r["method"] for r in doc["results"]}
    assert "lists" in methods["C2"] and "to disk" in methods["C2"]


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
    assert "| protocol | method |" in text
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
    #: (upstream port, client port) of every request.
    peers: list[tuple[int, int]] = []

    def log_message(self, *a: Any) -> None:
        pass

    def do_PUT(self) -> None:
        got = 0
        if n := int(self.headers.get("Content-Length") or 0):
            got = len(self.rfile.read(1))
            type(self).first_chunk = time.monotonic()
            got += len(self.rfile.read(n - 1))
        type(self).peers.append(
            (self.server.server_address[1], self.client_address[1])
        )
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

            # Connections to the upstream are used again. Each of the two
            # workers of nginx has its own, so a few are new.
            Echo.peers.clear()
            for i in range(12):
                subprocess.run(
                    [*curl, "-o", os.devnull, f"{at}/storage/r{i}"], check=True
                )
            assert len(Echo.peers) == 12 and len(set(Echo.peers)) <= 4, Echo.peers

            # The front counts for every target behind it, and logs the
            # protocol of each request it did not answer itself.
            log = Path(os.environ["FSFAST_TEST_WEB_FRONT_LOG"])
            start = log.stat().st_size
            status = subprocess.run(
                [*curl, at + benchcfg.STATUS_PATH],
                capture_output=True,
                text=True,
                check=True,
            )
            assert pyworker.parse_status(status.stdout)[1] > 0
            subprocess.run([*curl, "-o", os.devnull, f"{at}/storage/l"], check=True)
            time.sleep(0.5)
            logged = log.read_bytes()[start:].decode().split()
            assert logged[::2] == ["HTTP/2.0" if proto == "--http2" else "HTTP/1.1"]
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


# -- the review's findings ----------------------------------------------------

WORKFLOW = HERE.parent / ".github" / "workflows" / "bench-http-client.yml"


def stub(path: Path, body: str) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)
    return str(path)


# spec: none; section 9 of the plan fixes the sizes of the cells.
@pytest.mark.skipif(sys.platform == "win32", reason="runs the step with bash")
def test_the_workflow_gives_both_tables_the_same_profile(tmp_path: Path) -> None:
    yaml = pytest.importorskip("yaml")
    doc = yaml.safe_load(WORKFLOW.read_text())
    steps = doc["jobs"]["bench"]["steps"]
    [step] = [x for x in steps if x.get("name") == "Run the benchmarks"]
    log = tmp_path / "argv"
    for arm in ("old", "old2"):
        stub(tmp_path / arm / "bin" / "python", f'echo "$*" >> "{log}"')
    subprocess.run(
        ["bash", "-e", "-c", step["run"]],
        check=True,
        cwd=HERE.parent,
        env=os.environ
        | {"RUNNER_TEMP": str(tmp_path), "TARGET": "s3", "NET": "loopback"}
        | {"WORKLOADS": "cells", "STREAM_SIZE": "256M", "RUNS": "10"},
    )
    arms, table = (line.split() for line in log.read_text().splitlines())
    assert arms[0] == "bench/oldnew.py" and table[0] == "bench/run.py"
    for argv in (arms, table):
        assert argv[argv.index("--profile") + 1] == "default"
        sizes = [argv[i + 1] for i, w in enumerate(argv) if w == "--set"]
        assert [x for x in sizes if not x.startswith("repeat=")] == ["stream_size=256M"]


# spec: none; the server's directory is shared and outlives a run.
def test_drop_removes_a_single_file(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    w = pyworker.Worker(
        "http", "fsfast", "http://127.0.0.1:1/r", TINY, str(tmp_path / "r")
    )
    try:
        w.create_root()
        (tmp_path / "r" / "stream.bin").write_bytes(b"x")
        w.drop("stream.bin", [])
        assert not (tmp_path / "r" / "stream.bin").exists()
    finally:
        w.cleanup()
    assert list(tmp_path.iterdir()) == []


# -- the competitors, with stub libraries -------------------------------------


class Flight:
    """How many calls were in flight at once."""

    now = peak = 0

    async def call(self, value: Any) -> Any:
        self.now += 1
        self.peak = max(self.peak, self.now)
        await asyncio.sleep(0.01)
        self.now -= 1
        return value


class Sink:
    def __init__(self, calls: list, data: bytes = b"") -> None:
        self.calls, self.data = calls, io.BytesIO(data)

    def read(self, n: int = -1) -> bytes:
        return self.data.read(n)

    def write(self, b: bytes) -> None:
        self.calls.append(("write", len(b)))

    def close(self) -> None:
        self.calls.append(("close",))


@pytest.fixture
def libs(monkeypatch: pytest.MonkeyPatch) -> tuple[list, Flight]:
    """``obstore`` and ``opendal`` as far as the harness calls them."""
    calls: list = []
    flight = Flight()

    obstore = types.ModuleType("obstore")
    store = types.ModuleType("obstore.store")
    for name in ("S3Store", "GCSStore", "AzureStore", "HTTPStore"):
        setattr(store, name, lambda *a, **k: object())
    obstore.store = store

    class Got:
        def stream(self, min_chunk_size: int) -> list[bytes]:
            calls.append(("stream", min_chunk_size))
            return [b"ab", b"cde"]

        async def bytes_async(self) -> bytes:
            return await flight.call(b"v")

    async def get_async(s: Any, key: str) -> Got:
        return Got()

    obstore.get = lambda s, key: calls.append(("get", key)) or Got()
    obstore.get_async = get_async
    obstore.put = lambda s, key, src, **kw: calls.append(("put", key, src, kw))

    opendal = types.ModuleType("opendal")

    class Operator:
        def __init__(self, scheme: str, **config: str) -> None:
            pass

        def open(self, key: str, mode: str, **kw: Any) -> Sink:
            calls.append(("open", key, mode, kw))
            return Sink(calls, b"abcde" if mode == "rb" else b"")

        def write(self, key: str, data: bytes) -> None:
            calls.append(("put", key, len(data)))

    class AsyncOperator(Operator):
        async def read(self, key: str) -> bytes:
            return await flight.call(b"v")

    opendal.Operator, opendal.AsyncOperator = Operator, AsyncOperator
    mods = {"obstore": obstore, "obstore.store": store, "opendal": opendal}
    for name, mod in mods.items():
        monkeypatch.setitem(sys.modules, name, mod)
    for k in ("ENDPOINT", "KEY", "SECRET"):
        monkeypatch.setenv(f"FSFAST_TEST_S3_{k}", "x")
    monkeypatch.setenv("FSFAST_TEST_GCS_ENDPOINT", "http://127.0.0.1:1")
    for t in ("S3", "GCS"):
        monkeypatch.delenv(f"FSFAST_BENCH_{t}_ROOT", raising=False)
    return calls, flight


def competitor(impl: str, target: str = "s3") -> Any:
    return pyworker.make_competitor(target, impl, "b")


# spec: none; each client is handed the same task in its own words.
@pytest.mark.parametrize("impl", ["obstore", "opendal"])
def test_competitor_download(impl: str, libs: tuple[list, Flight]) -> None:
    calls, _ = libs
    fs = competitor(impl)
    assert fs.download("b/k", 1 << 20) == 5
    assert calls[0][:2] == (("get", "k") if impl == "obstore" else ("open", "k"))
    assert fs.stream_read_method


# spec: none; section 9: C4 goes over one connection.
@pytest.mark.parametrize("target", ["s3", "gcs"])
@pytest.mark.parametrize("impl", ["obstore", "opendal"])
def test_competitor_upload(
    impl: str, target: str, libs: tuple[list, Flight], tmp_path: Path
) -> None:
    calls, _ = libs
    src = tmp_path / "src"
    src.write_bytes(b"x" * ((8 << 20) + 1))
    fs = competitor(impl, target)
    fs.upload(str(src), "b/k")
    whole = target == "gcs"  # the emulator takes no parts
    if impl == "obstore":
        [(_, key, given, kw)] = calls
        assert (key, given) == ("k", src)
        assert kw == (
            {"use_multipart": False}
            if whole
            else {"chunk_size": 8 << 20, "max_concurrency": 1}
        )
    elif whole:
        assert calls == [("put", "k", (8 << 20) + 1)]
        assert "memory" in fs.stream_write_method
    else:
        assert calls[0] == ("open", "k", "wb", {"chunk": 8 << 20, "concurrent": 1})
        assert [c for c in calls[1:]] == [("write", 8 << 20), ("write", 1), ("close",)]
        assert "memory" not in fs.stream_write_method


# spec: none; C1 and C2 fix the requests in flight.
@pytest.mark.parametrize("impl", ["obstore", "opendal"])
def test_competitor_batch_size(impl: str, libs: tuple[list, Flight]) -> None:
    _, flight = libs
    paths = [f"b/{i}" for i in range(20)]
    assert competitor(impl).cat(paths, batch_size=7) == dict.fromkeys(paths, b"v")
    assert flight.peak == 7


# spec: none; OpenDAL keeps its connections for the whole process, so only a
# new process starts cold.
def test_every_cold_start_of_opendal_has_its_own_process(
    libs: tuple[list, Flight], monkeypatch: pytest.MonkeyPatch
) -> None:
    _, flight = libs
    ran: list[list[str]] = []

    def child(cmd: list[str], **k: Any) -> Any:
        ran.append(cmd)
        if "--cold-once" not in cmd:
            return types.SimpleNamespace(stdout="")
        value = {str(i): TINY.many_size for i in range(TINY.cold_count)}
        doc = {"seconds": 0.25, "cpu": 0.125, "value": value}
        return types.SimpleNamespace(stdout=f"noise\n{json.dumps(doc)}\n")

    monkeypatch.setattr(pyworker.subprocess, "run", child)
    w = pyworker.Worker("s3", "opendal", "b/r", TINY, None)
    w.c1()
    [r] = w.results
    assert not r.get("error"), r
    # The child's own time, without the start of its interpreter.
    assert r["times_s"] == [0.25] * TINY.repeat
    assert r["cpu_s"]["median"] == 0.125
    cold = [c for c in ran if "--cold-once" in c]
    assert len(cold) == TINY.warmup + TINY.repeat
    assert r["method"].startswith("a new process, a new operator")
    assert flight.peak == 0, "nothing may be read in this process"


# spec: none; peak memory must be that of the client being measured.
@pytest.mark.parametrize("impl", ["obstore", "opendal"])
def test_competitor_leaves_the_reference_to_another_process(
    impl: str, libs: tuple[list, Flight], monkeypatch: pytest.MonkeyPatch
) -> None:
    def never(*a: Any, **k: Any) -> Any:
        raise AssertionError("the reference was built in the measured process")

    ran: list[list[str]] = []
    monkeypatch.setattr(pyworker, "make_fs", never)
    monkeypatch.setattr(
        pyworker.subprocess, "run", lambda cmd, **k: ran.append(cmd)
    )
    first = competitor(impl)
    second = pyworker.make_competitor("s3", impl, "b", like=first)
    assert second.make_bucket is first.make_bucket
    second.mkdir("b")
    second.remove_bucket("b")
    assert [c[c.index("--bucket") + 1] for c in ran] == ["make", "remove"]
    assert all(c[c.index("--impl") + 1] == "reference" for c in ran)


# spec: none; the process that makes and removes buckets.
def test_the_bucket_process(tmp_path: Path) -> None:
    pytest.importorskip("s3fs")
    server = pytest.importorskip("moto.server")
    s3fs = pytest.importorskip("s3fs")
    s3 = server.ThreadedMotoServer(ip_address="127.0.0.1", port=0, verbose=False)
    s3.start()
    try:
        host, port = s3.get_host_and_port()
        url = f"http://{host}:{port}"
        env = os.environ | {
            "FSFAST_TEST_S3_ENDPOINT": url,
            "FSFAST_TEST_S3_KEY": "a",
            "FSFAST_TEST_S3_SECRET": "b",
        }
        see = s3fs.S3FileSystem(
            key="a", secret="b", endpoint_url=url, use_listings_cache=False
        )
        for op, there in (("make", True), ("remove", False)):
            subprocess.run(
                [sys.executable, str(HERE / "pyworker.py"), "--target", "s3"]
                + ["--impl", "reference", "--root", "bkt", "--bucket", op],
                check=True,
                env=env,
                timeout=120,
            )
            see.invalidate_cache()
            assert see.exists("bkt") is there
    finally:
        s3.stop()


# -- peak memory of a command -------------------------------------------------


# spec: none; Linux keeps the peak of the process that started a command
# across its exec, so the harness must not start it itself.
@pytest.mark.skipif(sys.platform == "win32", reason="os.wait4")
def test_a_command_does_not_report_the_harness_memory(tmp_path: Path) -> None:
    ballast = bytearray(os.urandom(1 << 20)) * 300
    out = tmp_path / "ppid"
    code = "import os, sys; open(sys.argv[1], 'w').write(str(os.getppid()))"
    u = run.timed_usage([sys.executable, "-I", "-S", "-c", code, str(out)])
    assert int(out.read_text()) != os.getpid()
    peak = u.rss if u.rss is not None else u.at_most
    assert 0 < peak < 150, (peak, len(ballast))
    big = run.timed_usage(
        [sys.executable, "-I", "-S", "-c", "b = bytearray(b'x') * (200 << 20)"]
    )
    assert big.rss is not None and big.rss >= 200
    assert big.cpu > 0 and float(big) > 0
    with pytest.raises(RuntimeError, match="exit 3.*broken"):
        run.timed_usage(["sh", "-c", "echo broken >&2; exit 3"])


# spec: none; below the launcher's own peak the figure is the launcher's.
def test_a_peak_below_the_launcher_is_no_figure() -> None:
    assert run.child_peak(10.0, 10.0) == (None, 10.0)
    assert run.child_peak(9.0, 10.0) == (None, 10.0)
    assert run.child_peak(40.0, 10.0) == (40.0, None)
    # Where nothing is inherited there is no floor.
    assert run.child_peak(9.0, None) == (9.0, None)


# -- old against new: which build ran, requests, what a killed job leaves ----


def arm_python(tmp_path: Path, arm: str) -> str:
    log = tmp_path / "arms.log"
    return stub(
        tmp_path / arm / "python",
        f'echo "{arm} $*" >> "{log}"\nexec "{sys.executable}" "$@"',
    )


BASE = ["--targets", "memory", "-w", "W3", "--profile", "tiny", "--runs", "2"]


# spec: none; 9.1 compares builds, so each arm has to run its own.
@pytest.mark.skipif(sys.platform == "win32", reason="shell wrappers")
def test_oldnew_runs_each_arm_with_its_own_python(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    pythons = {a: arm_python(tmp_path, a) for a in ("old", "old2", "new")}
    args = [*BASE, "--out", str(tmp_path / "out")]
    args += [x for a, p in pythons.items() for x in (f"--{a}-python", p)]
    # Three paths, one binary: nothing would be compared.
    with pytest.raises(SystemExit, match="new is the same build as old"):
        oldnew.main(args)
    assert not (tmp_path / "out").exists()
    (tmp_path / "arms.log").unlink()
    assert oldnew.main([*args, "--self-check"]) == 0
    ran = [
        line.split()[0]
        for line in (tmp_path / "arms.log").read_text().splitlines()
        if "pyworker.py" in line
    ]
    assert ran == [a for _, a in oldnew.schedule(["old", "old2", "new"], 2)]
    [md] = (tmp_path / "out").glob("*.md")
    assert "self-check" in md.read_text()


# spec: none; the build that is named has to be the one that was imported.
def test_oldnew_fails_a_run_that_imported_another_build(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    pytest.importorskip("fsfast")
    monkeypatch.setattr(
        oldnew, "build_of", lambda _: {"version": "0", "sha256": "0" * 64}
    )
    assert oldnew.main([*BASE, "--out", str(tmp_path)]) == 1
    doc = json.loads(next(tmp_path.glob("oldnew-*.json")).read_text())
    assert all("another fsfast" in r["error"] for r in doc["runs"])


# spec: none; 9.1: the requests must be equal.
@pytest.mark.parametrize(
    ("old", "new", "verdict"),
    [
        ([7] * 10, [7] * 10, "not slower"),
        # Retries in a minority of the runs leave the median alone.
        ([7] * 10, [7] * 6 + [8] * 4, "requests differ"),
        ([7] * 10, [7] * 9 + [8], "requests differ"),
        ([7] * 10, [6] + [7] * 9, "requests differ"),
        # The old code retries now and then: the same again is no change,
        # more often is one.
        ([7] * 9 + [8], [7] * 9 + [8], "not slower"),
        ([7] * 9 + [8], [7] * 5 + [8] * 5, "requests differ"),
    ],
)
@pytest.mark.parametrize("key", ["requests", "server_requests"])
def test_extra_requests_in_any_run_are_seen(
    key: str, old: list[int], new: list[int], verdict: str
) -> None:
    runs = []
    for i in range(10):
        for arm, n in (("old", old), ("old2", old), ("new", new)):
            one = cell_run(100, 1, 50, 0)
            del one["results"][0]["requests"]
            one["results"][0][key] = n[i]
            runs.append({"arm": arm, "round": i, **one})
    [cell] = oldnew.cells(runs)
    assert cell["verdict"] == verdict, cell


# spec: none; a job that is killed still has to leave its table.
def test_oldnew_writes_a_table_after_every_round(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    pytest.importorskip("fsfast")
    real = run.run_python
    ran: list[int] = []

    def killed(*a: Any, **k: Any) -> Any:
        if len(ran) == 3:
            raise KeyboardInterrupt
        ran.append(1)
        return real(*a, **k)

    monkeypatch.setattr(run, "run_python", killed)
    with pytest.raises(KeyboardInterrupt):
        oldnew.main([*BASE, "--out", str(tmp_path)])
    [md] = tmp_path.glob("*.md")
    assert "| memory | W3 small-read |" in md.read_text()
    assert "Partial" in md.read_text()


# spec: none; exit 0 stays, so the job has to say it in words.
def test_a_run_that_proves_nothing_says_so(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    pytest.importorskip("fsfast")
    assert oldnew.main([*BASE, "--out", str(tmp_path)]) == 0
    heading = "## INCONCLUSIVE: no cell of this run proves anything"
    text = next(tmp_path.glob("*.md")).read_text()
    assert heading in text and "Partial" not in text
    assert "\n::warning" in "\n" + capsys.readouterr().out
    runs = [
        {"arm": arm, "round": i, **cell_run(100, 1, 50, 7)}
        for i in range(10)
        for arm in ("old", "old2")
    ]
    assert "INCONCLUSIVE" not in oldnew.report({"meta": {}, "runs": runs})


# -- connections and protocols, per client ------------------------------------


# spec: none; whether a client pools across objects or speaks HTTP/2 is seen
# by the server only.
def test_the_server_log_gives_the_protocols(
    files: tuple[str, Path], tmp_path_factory: pytest.TempPathFactory
) -> None:
    pytest.importorskip("fsfast")
    base, disk = files
    log = tmp_path_factory.mktemp("log") / "bench.log"
    log.write_text("HTTP/2.0 9\n")  # an earlier run: not counted
    counter = {"FSFAST_TEST_WEB_BENCH_LOG": str(log)}
    with pytest.MonkeyPatch.context() as mp:
        mp.setenv(*next(iter(counter.items())))
        c = pyworker.ServerCounter("http", f"{base}/r")
        before = c.read()
        with open(log, "a") as f:
            f.write("HTTP/1.1 1\nHTTP/1.1 2\nHTTP/2.0 3\n")
        got = c.since(before)
    assert got["server_protocols"] == {"HTTP/1.1": 2, "HTTP/2.0": 1}


# spec: none; a cell that is not what it says must not look like one that is.
def test_the_report_flags_what_was_not_measured_as_meant() -> None:
    def res(workload: str, **kw: Any) -> dict[str, Any]:
        r = {"workload": workload, "name": "x", "method": "how"}
        return r | run.summarize([1.0], nbytes=1 << 20, ops=1) | kw

    def text(target: str, *results: dict) -> str:
        return run.client_cells(
            {"runs": [{"target": target, "impl": "opendal", "results": list(results)}]}
        )

    bad = text(
        "gcs-h1",
        res("C1", server_connections=0),
        res("C3", server_protocols={"HTTP/2.0": 2, "HTTP/1.1": 1}),
    )
    assert "gcs-h1 C1 opendal: no new connection, so not a cold start" in bad
    assert "gcs-h1 C3 opendal: HTTP/2 on an -h1 target (2 of 3 requests)" in bad
    assert "HTTP/1.1: 1, HTTP/2.0: 2" in bad and "| how |" in bad
    good = text(
        "gcs-h2",
        res("C1", server_connections=1, server_protocols={"HTTP/2.0": 64}),
        res("C2", server_connections=0),
    )
    assert "not a cold start" not in good and "-h1 target" not in good
    low = text("s3", res("C3", max_rss_at_most_mib=9.5))
    assert "at most 10" in low


# spec: none; the counts and the log come from the front and the web server.
def test_the_front_counts_and_every_server_logs() -> None:
    text = SCRIPT.read_text()
    front = text[text.index('cat >"$d/conf/front.conf"') : text.index("Caddyfile")]
    status = "location = /_fsfast_status { access_log off; stub_status; }"
    assert front.count(status) == 2
    # A location with its own proxy_set_header inherits none from above.
    locations = front.split("location / {")[1:]
    assert len(locations) == 2
    for block in locations:
        assert 'proxy_set_header Connection "";' in block.split("}")[0]
    assert "/var/log/fsfast/front.log" in front
    assert "/var/log/fsfast/bench.log" in text
    assert "FSFAST_TEST_WEB_FRONT_LOG=" in text and "FSFAST_TEST_WEB_BENCH_LOG=" in text
