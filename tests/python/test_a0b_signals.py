"""Autotuner phase A0b: signals in ``stats()`` and knob sources
(docs/PLAN.md §4.9 "Observability", docs/adr/0004-autotuner-foundations.md
steps 6-7). Nothing here changes a value: the tuner is off and every knob
keeps the value the options give.
"""

from __future__ import annotations

import os
import tempfile
import uuid

import fsfast
import pytest

MiB = 2**20

SIGNAL_KEYS = {
    "requests_by_class",
    "app_limited",
    "size_buckets",
    "endpoints",
    "budget",
    "readahead",
    "coalescing",
    "sftp",
    "smb",
    "tuner",
}


def _s3(**kw):
    kw.setdefault("anon", True)
    kw.setdefault("endpoint_url", "http://127.0.0.1:9")
    return fsfast.S3FileSystem(skip_instance_cache=True, **kw)


def test_stats_has_every_signal_section():
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    s = fs.rust.stats()
    assert SIGNAL_KEYS <= set(s), SIGNAL_KEYS - set(s)
    assert set(s["requests_by_class"]) == {"get", "put", "free"}
    assert {"capacity", "in_use", "available", "overcommitted", "peak_in_use"} <= set(s["budget"])
    assert {"hits", "misses", "window_bytes_max", "bytes_wasted"} <= set(s["readahead"])
    assert "amplification" in s["coalescing"]
    t = s["tuner"]
    assert t["mode"] == "off"
    assert t["objective"] is None
    assert t["concurrency_pins"] == "ceiling"
    assert t["decisions"] == 0 and t["probe_requests"] == 0


def test_default_open_reports_default_sources():
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    fs.pipe("/a/f", b"x" * (3 * MiB))
    with fs.open("/a/f", "rb") as f:
        f.read()
    opens = fs.rust.stats()["tuner"]["opens"]
    assert opens["request_size"] == {"default": 1}
    assert opens["cache_strategy"] == {"default": 1}
    assert opens["streams_per_read"] == {"default": 1}


def test_explicit_open_arguments_are_user_pins():
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    fs.pipe("/a/f", b"x" * MiB)
    with fs.open("/a/f", "rb", cache_type="bytes", cache_options={"request_size": MiB}) as f:
        f.read()
    opens = fs.rust.stats()["tuner"]["opens"]
    assert opens["request_size"] == {"user-pinned": 1}
    assert opens["cache_strategy"] == {"user-pinned": 1}
    fs.rust.reset_stats()
    assert fs.rust.stats()["tuner"]["opens"] == {}


def test_readahead_counters_move_on_sequential_reads():
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    fs.pipe("/r", b"y" * (8 * MiB))
    with fs.open("/r", "rb", cache_type="readahead", block_size=MiB) as f:
        while f.read(256 * 1024):
            pass
    ra = fs.rust.stats()["readahead"]
    assert ra["files"] >= 1
    assert ra["hits"] + ra["misses"] > 0


def test_coalescing_amplification_is_reported():
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    fs.pipe("/c", bytes(range(256)) * 4096)
    fs.cat_ranges(["/c", "/c"], [0, 100], [10, 110])
    co = fs.rust.stats()["coalescing"]
    assert co["calls"] == 1 and co["ranges"] == 2
    assert co["amplification"] >= 1.0


def test_s3_forwarded_default_is_not_a_pin():
    # The class forwards max_concurrency=10 although the caller set nothing.
    knobs = _s3().rust.stats()["tuner"]["knobs"]
    assert knobs["streams_per_read"]["value"] == 10
    assert knobs["streams_per_read"]["source"] == "default"
    assert knobs["request_size"]["source"] == "default"
    assert knobs["endpoint_concurrency"]["value"] == 256


def test_s3_explicit_options_are_pins_or_ceilings_with_unchanged_values():
    fs = _s3(max_concurrency=10, default_block_size=8 * MiB, config_kwargs={"max_pool_connections": 50})
    knobs = fs.rust.stats()["tuner"]["knobs"]
    assert knobs["streams_per_read"] == {
        "value": 10,
        "default": 16,
        "source": "user-ceiling",
        "lo": 1,
        "hi": 10,
        "last_change": None,
        "reason": None,
    }
    assert knobs["part_size"]["value"] == 8 * MiB
    assert knobs["part_size"]["source"] == "user-pinned"
    assert knobs["endpoint_concurrency"]["value"] == 50
    assert knobs["endpoint_concurrency"]["source"] == "user-ceiling"


def test_s3_endpoints_empty_before_first_request():
    s = _s3().rust.stats()
    assert s["endpoints"] == []
    assert s["smb"] is None and s["sftp"] is None


def test_storage_options_are_unchanged_by_source_tracking():
    fs = _s3(max_concurrency=12)
    assert "_fsfast_explicit" not in fs.storage_options
    assert fs.storage_options["max_concurrency"] == 12


# ---------------------------------------------------------------------------
# A default open reports "default" for every class (ADR-0004 step 6), and a
# network backend fills the per-request signals. Gated on the services.


def _service_fs(name):
    E = os.environ
    tag = uuid.uuid4().hex[:8]
    if name == "local":
        return fsfast.LocalFileSystem(skip_instance_cache=True), f"{tempfile.mkdtemp()}/f-{tag}", None
    if name == "s3":
        if not E.get("FSFAST_TEST_S3_ENDPOINT"):
            return None
        fs = fsfast.S3FileSystem(
            key=E["FSFAST_TEST_S3_KEY"],
            secret=E["FSFAST_TEST_S3_SECRET"],
            endpoint_url=E["FSFAST_TEST_S3_ENDPOINT"],
            skip_instance_cache=True,
        )
        bucket = f"fsfast-a0b-{tag}"
        fs.mkdir(bucket)
        return fs, f"{bucket}/f", lambda: fs.rm(bucket, recursive=True)
    if name == "smb":
        if not E.get("FSFAST_TEST_SMB_HOST"):
            return None
        fs = fsfast.SMBFileSystem(
            host=E["FSFAST_TEST_SMB_HOST"],
            port=int(E.get("FSFAST_TEST_SMB_PORT", "445")),
            username=E["FSFAST_TEST_SMB_USER"],
            password=E["FSFAST_TEST_SMB_PASSWORD"],
            skip_instance_cache=True,
        )
        return fs, f"/{E['FSFAST_TEST_SMB_SHARE']}/a0b-{tag}", None
    if name == "sftp":
        if not E.get("FSFAST_TEST_SFTP_HOST"):
            return None
        fs = fsfast.SFTPFileSystem(
            host=E["FSFAST_TEST_SFTP_HOST"],
            port=int(E.get("FSFAST_TEST_SFTP_PORT", "22")),
            username=E["FSFAST_TEST_SFTP_USER"],
            password=E["FSFAST_TEST_SFTP_PASSWORD"],
            skip_instance_cache=True,
        )
        return fs, f"/tmp/a0b-{tag}", None
    raise AssertionError(name)



@pytest.mark.parametrize("name", ["local", "s3", "smb", "sftp"])
def test_default_open_reports_default_for_every_class(name):
    got = _service_fs(name)
    if got is None:
        pytest.skip(f"{name} service not configured")
    fs, path, cleanup = got
    try:
        data = bytes(range(256)) * (12 * 1024)  # 3 MiB
        fs.pipe(path, data)
        with fs.open(path, "rb") as f:
            assert f.read() == data
        s = fs.rust.stats()
        opens = s["tuner"]["opens"]
        assert opens["request_size"] == {"default": 1}, opens
        assert opens["cache_strategy"] == {"default": 1}, opens
        if name == "s3":
            # Per-request wire signals of an HTTP backend.
            assert s["ops"]["read"]["bytes"] >= len(data)
            assert s["ops"]["read"]["ttfb_p50_us"] is not None
            assert s["requests_by_class"]["get"] >= 1 and s["requests_by_class"]["put"] >= 1
            assert s["size_buckets"]["read"]
            assert len(s["endpoints"]) == 1 and s["endpoints"][0]["owner"] == "client"
        if name == "smb":
            assert set(s["smb"]) == {"credits_available", "credits_outstanding", "credit_waits"}
        if name == "sftp":
            assert s["sftp"]["window_max"] >= 1
        fs.rm(path)
    finally:
        if cleanup is not None:
            cleanup()


@pytest.mark.parametrize("name", ["smb", "sftp"])
def test_metadata_ops_report_ttfb(name):
    """SMB metadata compounds and SFTP requests record a per-op time to first
    byte, as the HTTP backends do: the sweep's network check needs a minimum
    TTFB for the metadata workloads (W5, W5d, W6)."""
    got = _service_fs(name)
    if got is None:
        pytest.skip(f"{name} service not configured")
    fs, path, cleanup = got
    try:
        fs.pipe(path, b"x")
        fs.rust.reset_stats()
        fs.info(path)
        assert not fs.exists(path + "-missing")
        fs.ls(path.rsplit("/", 1)[0], detail=True)
        ops = fs.rust.stats()["ops"]
        for op in ("info", "list"):
            assert ops[op]["ttfb_p50_us"] is not None, (op, ops[op])
            assert ops[op]["ttfb_p50_us"] <= ops[op]["max_us"], (op, ops[op])
        fs.rm(path)
    finally:
        if cleanup is not None:
            cleanup()
