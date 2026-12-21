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
import competitors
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


def worker(target: str, impl: str, root: str) -> dict:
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


def test_fastest_names_the_best_competitor() -> None:
    doc = {
        "runs": [
            {"target": "s3", "impl": i, "results": [result("W1", "seq-read", i, v, v)]}
            for i, v in {
                "fsfast": 300.0,
                "reference": 100.0,
                "obstore": 400.0,
                "fsf": 900.0,  # fsfast itself, without Python
            }.items()
        ]
    }
    assert "| s3 | W1 seq-read | obstore | 0.75x (slower) |" in run.fastest(doc)
    assert "### Against the fastest competitor" in run.report(doc)
    # A competitor that failed is named, not silently beaten.
    doc["runs"].append({"target": "s3", "impl": "s5cmd", "error": "x", "results": []})
    assert "Note: on s3, s5cmd had errors." in run.fastest(doc)
    assert run.fastest({"runs": doc["runs"][:1]}) == ""


def test_merge_rounds_pools_the_times() -> None:
    def one(times: list[float]) -> dict:
        r = {"workload": "W1", "name": "seq-read", "cpu_s": {"best": 1, "median": 1}}
        r.update(run.summarize(times, nbytes=1_000_000, ops=1))
        return {"target": "s3", "impl": "fsfast", "results": [r], "wall_s": 1}

    [m] = run.merge_rounds([one([1.0, 5.0]), one([2.0])])
    assert m["wall_s"] == 2 and m["results"][0]["times_s"] == [1.0, 5.0, 2.0]
    assert m["results"][0]["median_s"] == 2.0
    bad = {
        "target": "s3",
        "impl": "fsfast",
        "results": [{"workload": "W1", "name": "seq-read", "error": "boom"}],
    }
    [m] = run.merge_rounds([one([1.0]), bad])
    assert m["results"][0]["error"] == "boom"


def test_which_competitors_run(monkeypatch: pytest.MonkeyPatch) -> None:
    pkgs = {"fsfast": "1", "s3fs": "1", "obstore": None}
    assert run.missing_for("s3", "fsfast", pkgs) is None
    assert run.missing_for("s3", "obstore", pkgs) == "obstore is not installed"
    assert run.missing_for("smb", "obstore", pkgs) == ""  # there is no such pair
    assert run.missing_for("gcs", "s5cmd", pkgs) == ""
    monkeypatch.delenv("FSFAST_BENCH_SMB_ENC_MOUNT", raising=False)
    why = run.missing_for("smb-enc", "mount", pkgs)
    assert why and "FSFAST_BENCH_SMB_ENC_MOUNT" in why
    assert run.workloads_for("s3-public", "s5cmd", run.ALL_WORKLOADS) == ["W1"]
    # Public data sets are only read.
    assert run.missing_for("s3-public", "fsf", pkgs) == ""
    assert run.workloads_for("s3-public", "fsfast", run.ALL_WORKLOADS) == [
        "W1",
        "W3",
        "W5",
        "W6",
    ]


def test_real_service_settings(monkeypatch: pytest.MonkeyPatch) -> None:
    # Public data is read by the same programs, except OpenDAL, which is
    # only set up for the emulators.
    private = {k: v for k, v in run.PY_IMPLS["s3"].items() if k != "opendal"}
    assert run.PY_IMPLS["s3-public"] == private
    monkeypatch.setenv("FSFAST_BENCH_S3_ROOT", "my-bucket/bench/")
    monkeypatch.setenv("FSFAST_BENCH_S3_OPTIONS", '{"client_kwargs": {}}')
    # The emulator's address is not used, and nothing but the prefix is ours.
    monkeypatch.setenv("FSFAST_TEST_S3_ENDPOINT", "http://127.0.0.1:1")
    assert benchcfg.storage_options("s3") == {"client_kwargs": {}}
    assert run.available("s3") is None and run.service_addr("s3") is None
    t = run.Target("s3", "u", Path("/x"), None)
    assert t.py_root("obstore") == ("my-bucket/bench/u-obstore", None)
    assert t.fsf_url("big") == ("s3://my-bucket/bench/u-fsf-big", ["--create"])
    assert run.redact('"my-bucket/bench/u" my-bucket') == '"<s3-root>/u" <s3-bucket>'
    monkeypatch.setenv("FSFAST_BENCH_S3_OPTIONS", '{"secret": "x"}')
    with pytest.raises(SystemExit, match="leave credentials"):
        benchcfg.storage_options("s3")


def test_transfer_estimate_and_choice_of_object() -> None:
    p = replace(TINY, size=100, repeat=1, warmup=1)
    assert run.transfer_bytes(p, ["W1"], 1) == (100, 500)
    assert run.transfer_bytes(p, ["W2"], 2) == (0 + 100 * 4, 0)
    sizes = {"a": 5, "c": 9, "b": 9, "d": 20}
    assert benchcfg.pick_large(sizes, 10) == "b"
    assert benchcfg.pick_large(sizes, 1) == "a"
    assert competitors.split_ranges(10, 4) == [(0, 4), (4, 8), (8, 10)]


def test_aws_configuration_selects_the_crt_client() -> None:
    import configparser

    text = "[default]\nregion = x\ns3 =\n  max_concurrent_requests = 2\noutput = json\n"
    text += "[profile p]\nregion = y\n"
    for name, head in (("default", "default"), ("p", "profile p"), ("q", "profile q")):
        c = configparser.ConfigParser()
        c.read_string(run.with_crt(text, name))
        assert "preferred_transfer_client = crt" in c[head]["s3"]
        assert c["default"]["region"] == "x" and c["default"]["output"] == "json"


def test_worker_mount(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Every workload of the kernel mount, on a plain directory."""
    monkeypatch.setenv("FSFAST_BENCH_SMB_MOUNT", str(tmp_path))
    monkeypatch.setenv("FSFAST_BENCH_DROP_CACHES", "true")
    doc = worker("smb", "mount", "/root")
    assert not doc.get("error"), doc
    assert {(r["workload"], r["name"]) for r in doc["results"]} == NAMES
    assert all(not r.get("error") for r in doc["results"]), doc["results"]
    assert list(tmp_path.iterdir()) == []


def test_a_mount_needs_an_empty_page_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("FSFAST_BENCH_SMB_MOUNT", str(tmp_path))
    monkeypatch.setenv("FSFAST_BENCH_DROP_CACHES", "false")
    doc = worker("smb", "mount", "/root")
    assert doc.get("error") or all(r.get("error") for r in doc["results"]), doc


def test_a_run_that_measures_nothing_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for name in list(os.environ):
        if name.startswith("FSFAST_"):
            monkeypatch.delenv(name)
    assert run.main(["--targets", "s3", "--impls", "reference", "--out", str(tmp_path)])


def test_opendal_is_set_up_for_the_emulators_and_left_out_of_public_data() -> None:
    scheme, cfg = competitors.opendal_config(
        "s3", "b", {"endpoint_url": "http://h:1", "key": "k", "secret": "s"}, False
    )
    assert scheme == "s3" and cfg["endpoint"] == "http://h:1"
    assert all(isinstance(v, str) for v in cfg.values())
    conn = "AccountName=a;AccountKey=k==;BlobEndpoint=http://h:2/a;"
    scheme, cfg = competitors.opendal_config(
        "azure", "c", {"connection_string": conn}, False
    )
    assert (scheme, cfg["account_key"], cfg["endpoint"]) == (
        "azblob",
        "k==",
        "http://h:2/a",
    )
    # A real bucket: no login in the settings, OpenDAL finds it itself.
    assert competitors.opendal_config("gcs", "b", {}, True) == ("gcs", {"bucket": "b"})
    pkgs = {"fsfast": "1", "opendal": None}
    assert run.missing_for("s3", "opendal", pkgs) == "opendal is not installed"
    assert run.missing_for("s3-public", "opendal", pkgs) == ""
    assert run.missing_for("sftp", "opendal", pkgs) == ""


# Against the GCS emulator, which has no multipart
# upload, a competitor sends the object in one request on close.
def test_a_whole_upload_is_one_request_with_every_byte() -> None:
    sent: list[bytes] = []
    with competitors._Whole(sent.append) as f:
        f.write(b"ab")
        f.write(b"cd")
    assert sent == [b"abcd"]

