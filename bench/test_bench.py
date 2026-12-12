"""Tests of the benchmark harness (no services needed).

    .venv/bin/python -m pytest bench/test_bench.py -q

They run the Python workloads on the memory and local targets with tiny
parameters, check the document shape and the report, and check that
nothing is left behind.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import benchcfg
import run

TINY = replace(
    benchcfg.PROFILES["tiny"],
    size=256 << 10,
    chunk=64 << 10,
    small_count=5,
    info_count=4,
    ls_entries=6,
    ranges=4,
    range_size=4 << 10,
    copy_count=2,
    copy_size=8 << 10,
    delete_count=5,
    repeat=2,
    warmup=1,
)
NAMES = {(w, n) for w, n, _ in benchcfg.WORKLOADS}


def worker(target: str, impl: str, root: str, env: dict | None = None) -> dict:
    out = subprocess.run(
        [
            sys.executable,
            str(HERE / "pyworker.py"),
            "--target",
            target,
            "--impl",
            impl,
            "--root",
            root,
            "--params",
            json.dumps(TINY.to_json()),
        ],
        capture_output=True,
        text=True,
        timeout=300,
        check=True,
        env=env,
    )
    return json.loads(out.stdout)


@pytest.mark.parametrize("impl", ["fsfast", "reference"])
def test_worker_memory(impl: str) -> None:
    pytest.importorskip("fsfast")
    root = f"/fsbench-test-{os.getpid()}-{impl}"
    doc = worker("memory", impl, root)
    assert not doc.get("error"), doc
    got = {(r["workload"], r["name"]) for r in doc["results"]}
    assert got == NAMES
    for r in doc["results"]:
        assert not r.get("error"), r
        assert r["iterations"] == TINY.repeat and len(r["times_s"]) == TINY.repeat
        assert r["best_s"] <= r["median_s"]
        assert r["ops_per_s"]["best"] >= r["ops_per_s"]["median"] > 0
        assert r["cpu_s"]["best"] >= 0
    w1 = next(r for r in doc["results"] if r["name"] == "seq-read")
    assert w1["bytes_per_iter"] == TINY.size and w1["mb_per_s"]["best"] > 0
    ls = next(r for r in doc["results"] if r["name"] == "metadata-ls")
    assert ls["items_per_iter"] == TINY.ls_entries


def test_worker_local_cleans_up(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    root = tmp_path / "root"
    doc = worker("local", "fsfast", str(root))
    assert not doc.get("error"), doc
    assert all(not r.get("error") for r in doc["results"]), doc["results"]
    assert not root.exists()


@pytest.fixture(scope="module")
def moto_s3() -> dict:
    """An in-process moto S3 server and the FSFAST_TEST_S3_* variables a
    worker reads for it (credentials are moto's dummies)."""
    server_mod = pytest.importorskip("moto.server")
    srv = server_mod.ThreadedMotoServer(ip_address="127.0.0.1", port=0)
    srv.start()
    host, port = srv.get_host_and_port()
    env = dict(os.environ)
    env.update(
        FSFAST_TEST_S3_ENDPOINT=f"http://{host}:{port}",
        FSFAST_TEST_S3_KEY="testing",
        FSFAST_TEST_S3_SECRET="testing",
        NO_PROXY="127.0.0.1,localhost",
        no_proxy="127.0.0.1,localhost",
    )
    yield env
    srv.stop()


def buckets(env: dict) -> set[str]:
    import boto3

    c = boto3.client(
        "s3",
        endpoint_url=env["FSFAST_TEST_S3_ENDPOINT"],
        aws_access_key_id="testing",
        aws_secret_access_key="testing",
        region_name="us-east-1",
    )
    return {b["Name"] for b in c.list_buckets()["Buckets"]}


@pytest.mark.parametrize(
    "impl,module", [("boto3", "boto3"), ("obstore", "obstore"), ("reference", "s3fs")]
)
def test_worker_s3_baselines(moto_s3: dict, impl: str, module: str) -> None:
    """Every workload runs and verifies through the S3 baselines, and the
    scratch bucket is gone afterwards."""
    pytest.importorskip(module)
    if impl == "obstore":
        pytest.importorskip("fsfast")  # creates and removes its bucket
    root = f"fsbench-test-{os.getpid()}-{impl}"
    doc = worker("s3", impl, root, env=moto_s3)
    assert not doc.get("error"), doc
    assert {(r["workload"], r["name"]) for r in doc["results"]} == NAMES
    for r in doc["results"]:
        assert not r.get("error"), r
        assert not r.get("unsupported"), r
        assert r["iterations"] == TINY.repeat
    w7 = next(r for r in doc["results"] if r["name"] == "copy")
    assert w7["method"] == "copy(list, list)"
    assert root not in buckets(moto_s3)


def test_boto3_writer_reports_a_failed_upload(moto_s3: dict) -> None:
    """open('wb') to a missing bucket: the upload thread's error surfaces
    in write()/close() instead of blocking the writer for good."""
    pytest.importorskip("boto3")
    from boto3fs import Boto3FileSystem

    fs = Boto3FileSystem(
        key="testing",
        secret="testing",
        endpoint_url=moto_s3["FSFAST_TEST_S3_ENDPOINT"],
    )
    chunk = b"x" * (4 << 20)
    # botocore's error types vary: any exception, as long as it surfaces.
    with (
        pytest.raises(Exception) as e,
        fs.open(f"no-such-bucket-{os.getpid()}/k", "wb") as f,
    ):
        for _ in range(16):  # 64 MiB: more than the queue holds
            f.write(chunk)
    assert "NoSuchBucket" in str(e.value) or "does not exist" in str(e.value), e.value
    # Round trip through the stream reader and the ranged/whole reads.
    bucket = f"boto3fs-{os.getpid()}"
    fs.mkdir(bucket)
    data = os.urandom(9 << 20)  # above the 8 MiB multipart threshold
    with fs.open(f"{bucket}/obj", "wb") as f:
        for i in range(0, len(data), 3 << 20):
            f.write(data[i : i + (3 << 20)])
    assert fs.cat_file(f"{bucket}/obj") == data
    assert fs.cat_file(f"{bucket}/obj", 5, 105) == data[5:105]
    with fs.open(f"{bucket}/obj", "rb") as f:
        assert f.read(10) == data[:10]
    assert fs.info(f"{bucket}/obj")["size"] == len(data)
    assert fs.info(bucket)["type"] == "directory"
    fs.rm(bucket, recursive=True)
    assert bucket not in buckets(moto_s3)


def test_report_columns_for_s3_baselines() -> None:
    doc = {
        "runs": [
            {
                "target": "s3",
                "impl": impl,
                "results": [result("W1", "seq-read", impl, med, med)],
            }
            for impl, med in [
                ("fsfast", 300.0),
                ("reference", 100.0),
                ("obstore", 200.0),
                ("boto3", 150.0),
            ]
        ]
    }
    text = run.report(doc)
    assert (
        "| workload | unit | fsfast | reference | obstore | boto3 "
        "| fsfast / ref | fsfast / obstore | fsfast / boto3 |" in text
    ), text
    assert "| 3.00x | 1.50x | 2.00x |" in text
    assert run.speedups(doc, "obstore").splitlines()[2] == "| W1 seq-read | 1.50x |"


def test_fsf_groups_cover_the_workloads() -> None:
    groups = run.fsf_groups(TINY, run.ALL_WORKLOADS)
    kept = set().union(*(names for _, _, names in groups))
    assert kept == {n for _, n in NAMES} - {"seq-read-open"}
    info = next(args for gid, args, _ in groups if gid == "info")
    assert info[info.index("-c") + 1] == "1"  # sequential like the Python loop
    assert info[info.index("--count") + 1] == str(TINY.info_count)
    # The ls group keeps only ls/find, so it skips the per-file info.
    ls = next(args for gid, args, _ in groups if gid == "ls")
    assert ls[ls.index("--info-count") + 1] == "0"
    only = run.fsf_groups(TINY, ["W3"])
    assert [g[0] for g in only] == ["small"] and only[0][1][:2] == ["-w", "W3"]


def test_service_problem(monkeypatch: pytest.MonkeyPatch) -> None:
    import socket

    with socket.socket() as srv:
        srv.bind(("127.0.0.1", 0))
        srv.listen()
        port = srv.getsockname()[1]
        monkeypatch.setenv("FSFAST_TEST_SFTP_HOST", "127.0.0.1")
        monkeypatch.setenv("FSFAST_TEST_SFTP_PORT", str(port))
        assert run.service_addr("sftp") == ("127.0.0.1", port)
        assert run.service_problem("sftp") is None
    # Closed: reported as the service, not as a client failure. The docker
    # state is appended for the container-backed services.
    why = run.service_problem("sftp", timeout=1)
    assert why and f"127.0.0.1:{port} is not answering" in why, why
    monkeypatch.setenv("FSFAST_TEST_GCS_ENDPOINT", f"http://127.0.0.1:{port}")
    assert run.service_addr("gcs") == ("127.0.0.1", port)
    why = run.service_problem("gcs", timeout=1)
    assert why and "container fsfast-gcs" in why, why
    assert run.service_addr("local") is None and run.service_problem("memory") is None


def result(
    wid: str, name: str, impl: str, med: float, best: float, unit: str = "mb_per_s"
) -> dict:
    return {
        "workload": wid,
        "name": name,
        "impl": impl,
        unit: {"median": med, "best": best},
        "ops_per_s": {"median": 1.0, "best": 1.0},
    }


def test_report_and_merge() -> None:
    a = {
        "meta": {},
        "params": {},
        "runs": [
            {
                "target": "s3",
                "impl": "fsfast",
                "results": [result("W1", "seq-read", "fsfast", 200.0, 250.0)],
            },
            {
                "target": "s3",
                "impl": "reference",
                "results": [result("W1", "seq-read", "reference", 100.0, 110.0)],
                "params_override": {"size": 1},
            },
        ],
    }
    b = {
        "runs": [
            {
                "target": "s3",
                "impl": "fsf",
                "results": [result("W1", "seq-read", "fsf", 400.0, 410.0)],
            }
        ]
    }
    text = run.report(run.merge_docs([a, b]))
    assert (
        "| W1 seq-read | MB/s | 200 (250) | 100 (110) | 400 (410) | 2.00x | 0.50x |"
        in text
    )
    assert "Note: reference: run with {'size': 1}" in text
    # a later document replaces the same (target, impl)
    c = {
        "runs": [
            {
                "target": "s3",
                "impl": "fsfast",
                "results": [result("W1", "seq-read", "fsfast", 300.0, 300.0)],
            }
        ]
    }
    assert "| 300 (300) |" in run.report(run.merge_docs([a, c]))
    unsupported = {
        "runs": [
            {
                "target": "http",
                "impl": "reference",
                "results": [
                    {
                        "workload": "W8",
                        "name": "delete",
                        "impl": "reference",
                        "unsupported": "no rm",
                    }
                ],
            }
        ]
    }
    assert "| W8 delete |  | n/a |" in run.report(unsupported)


def test_summarize_and_set() -> None:
    s = run.summarize([2.0, 1.0, 4.0], nbytes=4_000_000, ops=2, items=10)
    assert s["best_s"] == 1.0 and s["median_s"] == 2.0
    assert s["mb_per_s"] == {"best": 4.0, "median": 2.0}
    assert s["items_per_s"] == {"best": 10.0, "median": 5.0}
    assert run.summarize([1.0], nbytes=0, ops=1)["mb_per_s"] is None
    assert run.parse_set(["size=1G", "repeat=5", "range_size=64K"]) == {
        "size": 1 << 30,
        "repeat": 5,
        "range_size": 64 << 10,
    }
    with pytest.raises(SystemExit):
        run.parse_set(["nope=1"])


def test_speedups_table() -> None:
    doc = {
        "runs": [
            {
                "target": "s3",
                "impl": "fsfast",
                "results": [result("W1", "seq-read", "fsfast", 300.0, 300.0)],
            },
            {
                "target": "s3",
                "impl": "reference",
                "results": [result("W1", "seq-read", "reference", 100.0, 100.0)],
            },
            {
                "target": "http",
                "impl": "fsfast",
                "results": [
                    {
                        "workload": "W1",
                        "name": "seq-read",
                        "impl": "fsfast",
                        "mb_per_s": {"median": 5.0, "best": 5.0},
                    }
                ],
            },
            {
                "target": "http",
                "impl": "reference",
                "results": [
                    {
                        "workload": "W1",
                        "name": "seq-read",
                        "impl": "reference",
                        "unsupported": "x",
                    }
                ],
            },
        ]
    }
    assert run.speedups(doc).splitlines() == [
        "| workload | s3 | http |",
        "|---|---|---|",
        "| W1 seq-read | 3.00x | n/a |",
    ]


def test_a0b_compare_units_and_verdicts(tmp_path: Path) -> None:
    import a0b_compare

    def doc(label: str, w1: list[float], w4: list[float]) -> dict:
        return {
            "meta": {"label": label},
            "runs": [
                {
                    "target": "memory",
                    "impl": "fsfast",
                    "results": [
                        {
                            "workload": "W1",
                            "name": "seq-read",
                            "bytes_per_iter": 100_000_000,
                            "ops_per_iter": 1,
                            "times_s": w1,
                        },
                        {
                            "workload": "W4",
                            "name": "small-write",
                            "bytes_per_iter": 4_096_000,
                            "ops_per_iter": 1000,
                            "times_s": w4,
                        },
                    ],
                }
            ],
        }

    docs = {
        "b.json": doc("a0b-before-r1", [1.0, 1.1, 0.9, 1.0], [0.1, 0.1, 0.1, 0.1]),
        "a.json": doc("a0b-after-r1", [1.0, 1.05, 0.95, 1.0], [0.2, 0.2, 0.2, 0.2]),
        "x.json": doc("baseline", [9.0], [9.0]),  # not an A0b document
    }
    for name, d in docs.items():
        (tmp_path / name).write_text(json.dumps(d))
    cells = a0b_compare.load(tmp_path)
    w1 = cells[("loopback", "memory", "fsfast", "W1 seq-read", "MB/s")]
    w4 = cells[("loopback", "memory", "fsfast", "W4 small-write", "ops/s")]
    assert len(w1["before"]) == 4 and len(w1["after"]) == 4
    assert w4["before"] == [10_000.0] * 4 and w4["after"] == [5_000.0] * 4
    out = a0b_compare.table(cells)
    assert "| W1 seq-read | MB/s | 4/4 | 100 | 100 | +0.0% |" in out
    assert "within noise" in out.splitlines()[2]
    # Half the ops/s with no spread on either side is a regression.
    assert "| W4 small-write | ops/s | 4/4 | 1e+04 | 5000 | -50.0% |" in out
    assert out.splitlines()[3].endswith("| slower |")
