"""Autotuner phase A1a-5: the online loops on live traffic, seen from Python
(docs/PLAN.md §4.9 "Observability", docs/autotune/a1a-status.md).

HTTP runs against a local server; S3 needs ``FSFAST_TEST_S3_ENDPOINT``
(``eval "$(scripts/test-services.sh env)"``) and is skipped without it.
"""

from __future__ import annotations

import os
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import fsfast
import fsfast.tuning
import pytest

MiB = 2**20
LOOPS = ["throttle_governor", "endpoint_limiter", "readahead_max"]
ENDPOINT_KEYS = {"state", "seed", "estimators", "governor", "counters", "knobs"}
ESTIMATOR_KEYS = {"btlbw_bps", "min_rtt_us", "r1_bps", "error_rate", "app_limited_fraction"}
KNOB_KEYS = {"value", "default", "source", "lo", "hi", "last_change", "reason"}


class _State:
    lock = threading.Lock()
    in_flight = 0
    max_in_flight = 0


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    body = bytes(range(256)) * 4096  # 1 MiB

    def log_message(self, *args):  # quiet
        pass

    def _serve(self, head: bool) -> None:
        if self.path.startswith("/throttled"):
            self.send_response(503)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        with _State.lock:
            _State.in_flight += 1
            _State.max_in_flight = max(_State.max_in_flight, _State.in_flight)
        try:
            if self.path.startswith("/slow"):
                time.sleep(0.02)
            data = self.body * 40 if self.path.startswith("/big") else self.body
            status, out = 200, data
            headers = {"Accept-Ranges": "bytes"}
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                a, _, b = rng[6:].partition("-")
                start = int(a)
                end = min(int(b), len(data) - 1) if b else len(data) - 1
                status, out = 206, data[start : end + 1]
                headers["Content-Range"] = f"bytes {start}-{end}/{len(data)}"
            self.send_response(status)
            for k, v in headers.items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            if not head:
                self.wfile.write(out)
        finally:
            with _State.lock:
                _State.in_flight -= 1

    def do_GET(self):  # noqa: N802
        self._serve(False)

    def do_HEAD(self):  # noqa: N802
        self._serve(True)


@pytest.fixture(scope="module")
def server():
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    t = threading.Thread(target=httpd.serve_forever, daemon=True)
    t.start()
    yield f"http://127.0.0.1:{httpd.server_address[1]}"
    httpd.shutdown()
    httpd.server_close()


def _http(**kw):
    return fsfast.HTTPFileSystem(skip_instance_cache=True, **kw)


def _tuner(fs):
    return fs.rust.stats()["tuner"]


def test_online_mode_reports_endpoints_and_loops(server):
    fs = _http(autotune=True, autotune_seed=5)
    for i in range(5):
        assert len(fs.cat_file(f"{server}/data{i}")) == MiB
    t = _tuner(fs)
    assert t["mode"] == "on"
    assert t["loops"] == LOOPS
    assert t["seed"] == 5
    assert list(t["endpoints"]) == [server]
    e = t["endpoints"][server]
    assert ENDPOINT_KEYS <= set(e), ENDPOINT_KEYS - set(e)
    assert e["seed"] == 5
    assert set(e["estimators"]) == ESTIMATOR_KEYS
    assert set(e["governor"]) == {"rate_rps", "cuts"}
    assert e["counters"]["requests"] >= 5
    for name in ("endpoint_concurrency", "readahead_max", "request_rate"):
        assert KNOB_KEYS <= set(e["knobs"][name]), name
    # The kill switch and the throttle governor start untouched.
    assert e["governor"]["cuts"] == 0
    assert e["knobs"]["request_rate"]["source"] == "default"
    # The host limiter of the registry reports the tuner's slow start off.
    assert fs.rust.stats()["endpoints"][0]["slow_start_threshold"] == 0
    assert t["decisions"] == sum(
        ep["counters"]["decisions"] for ep in t["endpoints"].values()
    )


def test_default_instance_has_no_tuner_endpoints(server):
    fs = _http()
    for i in range(3):
        fs.cat_file(f"{server}/data{i}")
    t = _tuner(fs)
    assert t["mode"] == "off"
    assert t["loops"] == [] and t["endpoints"] == {} and t["seed"] is None
    assert t["decisions"] == 0
    assert fsfast.tuning.decisions(fs) == []
    assert fs.rust.stats()["endpoints"][0]["slow_start_threshold"] == 64
    killed = _http(autotune=False)
    killed.cat_file(f"{server}/data")
    assert _tuner(killed)["endpoints"] == {}


def test_decisions_helper_returns_list_of_dicts(server):
    fs = _http(autotune=True, autotune_seed=9)
    with pytest.raises(Exception):
        fs.cat_file(f"{server}/throttled")
    ds = fsfast.tuning.decisions(fs)
    assert isinstance(ds, list) and ds
    assert all(isinstance(d, dict) for d in ds)
    cut = [d for d in ds if d["knob"] == "request_rate"]
    assert cut, ds
    d = cut[0]
    assert d["reason"] == "throttle" and d["host"] == server and d["seed"] == 9
    assert d["to"] > 0 and set(d["estimators"]) == ESTIMATOR_KEYS
    assert [x["seq"] for x in ds] == sorted(x["seq"] for x in ds)
    # The same list through the Rust object, and the stats counters agree.
    assert fs.rust.tuner_decisions() == ds
    assert _tuner(fs)["decisions"] == len(ds)
    e = _tuner(fs)["endpoints"][server]
    assert e["governor"]["cuts"] >= 1
    assert e["knobs"]["request_rate"]["source"] == "online"
    assert e["knobs"]["request_rate"]["reason"] == "throttle"


def test_limit_per_host_reported_as_user_ceiling_and_never_exceeded(server):
    with _State.lock:
        _State.max_in_flight = 0
    fs = _http(autotune=True, autotune_seed=1, limit_per_host=4)
    urls = [f"{server}/slow{i}" for i in range(64)]
    with ThreadPoolExecutor(32) as pool:
        for _ in range(3):
            assert all(len(b) == MiB for b in pool.map(fs.cat_file, urls))
    assert _State.max_in_flight <= 4
    t = _tuner(fs)
    k = t["knobs"]["endpoint_concurrency"]
    assert k["source"] == "user-ceiling"
    assert k["value"] == 4 and k["hi"] == 4
    e = t["endpoints"][server]["knobs"]["endpoint_concurrency"]
    assert e["hi"] <= 4 and e["value"] <= 4
    # The endpoint entry says the same as the top-level one.
    assert e["source"] == "user-ceiling"
    assert fs.rust.stats()["endpoints"][0]["limit"] <= 4


S3 = os.environ.get("FSFAST_TEST_S3_ENDPOINT")


def _s3(**kw):
    return fsfast.S3FileSystem(
        key=os.environ["FSFAST_TEST_S3_KEY"],
        secret=os.environ["FSFAST_TEST_S3_SECRET"],
        endpoint_url=S3,
        skip_instance_cache=True,
        **kw,
    )


@pytest.mark.skipif(not S3, reason="FSFAST_TEST_S3_ENDPOINT not set")
def test_data_identical_with_autotune_on():
    plain, tuned = _s3(), _s3(autotune=True, autotune_seed=3)
    bucket = f"a1a-tune-{uuid.uuid4().hex[:10]}"
    plain.mkdir(bucket)
    try:
        data = os.urandom(24 * MiB + 12345)
        # Upload through the tuned instance, read through both.
        tuned.pipe_file(f"{bucket}/big", data)
        with tuned.open(f"{bucket}/stream", "wb", block_size=8 * MiB) as f:
            f.write(data)
        for fs in (plain, tuned):
            assert fs.cat_file(f"{bucket}/big") == data
            assert fs.cat_file(f"{bucket}/stream") == data
            assert fs.cat_file(f"{bucket}/big", start=5 * MiB + 1, end=13 * MiB) == data[
                5 * MiB + 1 : 13 * MiB
            ]
            with fs.open(f"{bucket}/big", "rb") as f:
                f.seek(7 * MiB)
                assert f.read(3 * MiB) == data[7 * MiB : 10 * MiB]
        assert tuned.rust.stats()["tuner"]["loops"] == LOOPS
        assert plain.rust.stats()["tuner"]["loops"] == []
    finally:
        plain.rm(bucket, recursive=True)


def test_user_readahead_range_bounds_the_readers(server):
    # F-a1a-6: before the fix a range below the reader default was dropped
    # once the tuner published its first value: 40 MiB windows and 5 MiB
    # GETs, exactly as without the range.
    fs = _http(autotune=True, autotune_bounds={"readahead_max": [MiB, 2 * MiB]})
    with fs.open(f"{server}/big", "rb") as f:
        while f.read(MiB):
            pass
    ra = fs.rust.stats()["readahead"]
    assert 0 < ra["window_bytes_max"] <= 2 * MiB, ra
