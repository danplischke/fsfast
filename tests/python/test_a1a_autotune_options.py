"""Autotuner phase A1a-4: the ``autotune*`` options are accepted everywhere,
reported in ``stats()["tuner"]`` and the kill switch works (docs/PLAN.md
§4.9 "Python API", docs/autotune/a1a-status.md). Written for A1a-4, when no
tuner was attached; since A1a-5 ``autotune=True`` attaches the loops on the
HTTP-based backends (``test_a1a_autotune_loops.py``). ``autotune=False`` (or
``FSFAST_AUTOTUNE=0``) turns the limiter's slow start off.
"""

from __future__ import annotations

import os
import pickle
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import fsfast
import pytest
from wirecapture import RecordingProxy

MiB = 2**20

#: Keys ``stats()["tuner"]`` had before A1a-4 (they keep their types).
OLD_TUNER_KEYS = {
    "mode",
    "objective",
    "concurrency_pins",
    "registry",
    "knobs",
    "opens",
    "decisions",
    "probe_requests",
}
NEW_TUNER_KEYS = {
    "kill_switch",
    "value_of_time",
    "egress_billed",
    "slack",
    "seed",
    "bounds",
    "loops",
    "endpoints",
}

OPTIONS = {
    "autotune": True,
    "autotune_objective": "cost",
    "autotune_value_of_time": 2.0,
    "autotune_egress_billed": True,
    "autotune_seed": 7,
    "autotune_bounds": {"readahead_max": [MiB, 8 * MiB]},
}


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    body = bytes(range(256)) * 4096  # 1 MiB

    def log_message(self, *args):  # quiet
        pass

    def _serve(self, head: bool) -> None:
        data = self.body
        rng = self.headers.get("Range")
        status, out = 200, data
        headers = {"Accept-Ranges": "bytes"}
        if rng and rng.startswith("bytes="):
            a, _, b = rng[6:].partition("-")
            if a == "":
                start, end = max(0, len(data) - int(b)), len(data) - 1
            else:
                start = int(a)
                end = min(int(b), len(data) - 1) if b else len(data) - 1
            if start >= len(data):
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{len(data)}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            status, out = 206, data[start : end + 1]
            headers["Content-Range"] = f"bytes {start}-{end}/{len(data)}"
        self.send_response(status)
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        if not head:
            self.wfile.write(out)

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


def _s3(**kw):
    kw.setdefault("anon", True)
    kw.setdefault("endpoint_url", "http://127.0.0.1:9")
    return fsfast.S3FileSystem(skip_instance_cache=True, **kw)


def _memory(**kw):
    return fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True, **kw)


def _local(**kw):
    return fsfast.LocalFileSystem(skip_instance_cache=True, **kw)


def _http(**kw):
    return fsfast.HTTPFileSystem(skip_instance_cache=True, **kw)


def _tuner(fs):
    return fs.rust.stats()["tuner"]


# ---------------------------------------------------------------------------


@pytest.mark.parametrize("make", [_memory, _local, _http, _s3], ids=["memory", "local", "http", "s3"])
def test_default_instance_reports_off_and_unchanged_keys(make):
    fs = make()
    t = _tuner(fs)
    assert OLD_TUNER_KEYS <= set(t), OLD_TUNER_KEYS - set(t)
    assert NEW_TUNER_KEYS <= set(t), NEW_TUNER_KEYS - set(t)
    assert t["mode"] == "off"
    assert t["objective"] is None
    assert t["kill_switch"] is False
    assert t["decisions"] == 0 and t["probe_requests"] == 0
    assert t["concurrency_pins"] == "ceiling"
    assert t["seed"] is None
    assert t["bounds"] == {} and t["loops"] == [] and t["endpoints"] == {}
    assert t["value_of_time"] == 10.0 and t["slack"] == 0.03
    assert t["egress_billed"] is False
    # Off: the knob bounds are what they were before (fixed values), with
    # the new readahead entry at today's default.
    for name, e in t["knobs"].items():
        assert set(e) == {"value", "default", "source", "lo", "hi", "last_change", "reason"}, name
        assert e["lo"] <= e["value"] <= e["hi"], name
        if name != "streams_per_read":
            assert e["source"] in {"default", "user-pinned", "user-ceiling"}
    ra = t["knobs"]["readahead_max"]
    assert ra["source"] == "default"
    assert ra["value"] == ra["default"] == ra["lo"] == ra["hi"]
    assert MiB <= ra["value"] <= 128 * MiB
    if make is _s3:
        e = t["knobs"]["endpoint_concurrency"]
        assert (e["value"], e["lo"], e["hi"], e["source"]) == (256, 256, 256, "default")
        assert ra["value"] == 8 * t["knobs"]["request_size"]["value"]


def _smb():
    host = os.environ.get("FSFAST_TEST_SMB_HOST")
    if not host:
        pytest.skip("FSFAST_TEST_SMB_HOST not set")
    return lambda **kw: fsfast.SMBFileSystem(
        host=host,
        port=int(os.environ.get("FSFAST_TEST_SMB_PORT", "445")),
        username=os.environ["FSFAST_TEST_SMB_USER"],
        password=os.environ["FSFAST_TEST_SMB_PASSWORD"],
        skip_instance_cache=True,
        **kw,
    )


def _sftp():
    host = os.environ.get("FSFAST_TEST_SFTP_HOST")
    if not host:
        pytest.skip("FSFAST_TEST_SFTP_HOST not set")
    return lambda **kw: fsfast.SFTPFileSystem(
        host=host,
        port=int(os.environ.get("FSFAST_TEST_SFTP_PORT", "22")),
        username=os.environ["FSFAST_TEST_SFTP_USER"],
        password=os.environ["FSFAST_TEST_SFTP_PASSWORD"],
        skip_instance_cache=True,
        **kw,
    )


def _gcs():
    ep = os.environ.get("FSFAST_TEST_GCS_ENDPOINT")
    if not ep:
        pytest.skip("FSFAST_TEST_GCS_ENDPOINT not set")
    return lambda **kw: fsfast.GCSFileSystem(
        endpoint_url=ep, token="anon", project="test", skip_instance_cache=True, **kw
    )


def _azure():
    conn = os.environ.get("FSFAST_TEST_AZURE_CONNECTION_STRING")
    if not conn:
        pytest.skip("FSFAST_TEST_AZURE_CONNECTION_STRING not set")
    return lambda **kw: fsfast.AzureBlobFileSystem(connection_string=conn, skip_instance_cache=True, **kw)


CLASSES = {
    "memory": lambda: _memory,
    "local": lambda: _local,
    "http": lambda: _http,
    "s3": lambda: _s3,
    "smb": _smb,
    "sftp": _sftp,
    "gcs": _gcs,
    "azure": _azure,
}


@pytest.mark.parametrize("name", list(CLASSES))
def test_every_class_accepts_autotune_options(name):
    make = CLASSES[name]()
    fs = make(**OPTIONS)
    t = _tuner(fs)
    assert t["mode"] == "on"
    assert t["objective"] == "custom"
    assert t["value_of_time"] == 2.0
    assert t["egress_billed"] is True
    assert t["kill_switch"] is False
    assert t["bounds"] == {"readahead_max": [MiB, 8 * MiB]}
    # The option object round-trips as given.
    assert fs.storage_options["autotune_seed"] == 7
    for mode, shown in (("online", "online"), ("profile", "profile"), (False, "off")):
        assert _tuner(make(autotune=mode))["mode"] == shown
    assert _tuner(make(autotune=False))["kill_switch"] is True
    assert _tuner(make(autotune_objective="throughput"))["objective"] == "throughput"


@pytest.mark.parametrize(
    "bad",
    [
        {"autotune": "sometimes"},
        {"autotune": 7},
        {"autotune_objective": "fastest"},
        {"autotune_objective": {"nope": 1}},
        {"autotune_value_of_time": 0},
        {"autotune_value_of_time": -3},
        {"autotune_seed": -1},
        {"autotune_bounds": {"no_such_knob": [1, 2]}},
        {"autotune_bounds": {"readahead_max": [5, 4]}},
        {"autotune_bounds": {"readahead_max": 5}},
        {"autotune_bounds": [1, 2]},
        {"autotune_egress_billed": "maybe"},
        {"autotune_speed": 1},
    ],
    ids=lambda d: next(iter(d)) + "=" + repr(next(iter(d.values()))),
)
@pytest.mark.parametrize("make", [_memory, _local, _http, _s3], ids=["memory", "local", "http", "s3"])
def test_unknown_autotune_value_is_an_error(make, bad):
    with pytest.raises(ValueError):
        make(**bad)


@pytest.mark.parametrize("make", [_memory, _local, _http, _s3], ids=["memory", "local", "http", "s3"])
@pytest.mark.parametrize("key,value", [("autotune_profile", "/tmp/p.json"), ("autotune_equal_parts", True)])
def test_autotune_profile_is_unsupported(make, key, value):
    with pytest.raises(NotImplementedError) as e:
        make(**{key: value})
    assert ("A3" if key == "autotune_profile" else "A1b") in str(e.value)


def _threshold(fs, url):
    fs.cat_file(url)
    eps = fs.rust.stats()["endpoints"]
    assert len(eps) == 1
    return eps[0]


def test_kill_switch_reported_and_slow_start_zero(server):
    url = f"{server}/f.bin"
    off = _http(autotune=False)
    assert _tuner(off)["kill_switch"] is True and _tuner(off)["mode"] == "off"
    ep = _threshold(off, url)
    assert ep["slow_start_threshold"] == 0
    assert ep["in_slow_start"] is False
    # Unset keeps the slow start threshold (owner flag 1). The HTTP backend
    # starts its limit there, so it has no slow start left to do; the slow
    # start itself is tested in fsfast-engine (tune/registry.rs).
    ep = _threshold(_http(), url)
    assert ep["slow_start_threshold"] == 64
    assert ep["in_slow_start"] is False
    # With the online tuner attached (A1a-5) STARTUP owns early growth, so
    # the limiter's own slow start is off (D-7).
    for kw in ({"autotune": True}, {"autotune": "online"}):
        ep = _threshold(_http(**kw), url)
        assert ep["slow_start_threshold"] == 0, kw
        assert ep["in_slow_start"] is False, kw
    # The knob bounds under the kill switch are exact.
    k = _tuner(_http(autotune=False))["knobs"]["endpoint_concurrency"]
    assert k["lo"] == k["hi"] == k["value"]


def test_env_kill_switch_overrides_option(server):
    code = (
        "import sys, fsfast\n"
        "fs = fsfast.HTTPFileSystem(skip_instance_cache=True, autotune=True)\n"
        "fs.cat_file(sys.argv[1])\n"
        "s = fs.rust.stats()\n"
        "print(s['tuner']['mode'], s['tuner']['kill_switch'], s['endpoints'][0]['slow_start_threshold'])\n"
    )
    env = {**os.environ, "FSFAST_AUTOTUNE": "0", "NO_PROXY": "127.0.0.1,localhost"}
    out = subprocess.run(
        [sys.executable, "-c", code, f"{server}/f.bin"], env=env, capture_output=True, text=True, check=True
    )
    assert out.stdout.split() == ["off", "True", "0"], out.stderr
    # A bad value is an error naming the variable.
    env["FSFAST_AUTOTUNE"] = "maybe"
    bad = subprocess.run(
        [sys.executable, "-c", "import fsfast; fsfast.MemoryFileSystem(skip_instance_cache=True)"],
        env=env,
        capture_output=True,
        text=True,
    )
    assert bad.returncode != 0 and "FSFAST_AUTOTUNE" in bad.stderr


def test_autotune_keys_change_the_instance_token():
    fsfast.MemoryFileSystem.clear_instance_cache()
    a = fsfast.MemoryFileSystem(global_store=False)
    b = fsfast.MemoryFileSystem(global_store=False)
    assert a is b
    c = fsfast.MemoryFileSystem(global_store=False, autotune=True)
    d = fsfast.MemoryFileSystem(global_store=False, autotune=False)
    assert len({id(a), id(c), id(d)}) == 3
    assert c is fsfast.MemoryFileSystem(global_store=False, autotune=True)
    assert _tuner(a)["mode"] == "off" and _tuner(c)["mode"] == "on"
    assert _tuner(d)["kill_switch"] is True
    e = fsfast.MemoryFileSystem(global_store=False, autotune=True, autotune_seed=1)
    assert e is not c and e._fs_token != c._fs_token
    fsfast.MemoryFileSystem.clear_instance_cache()


def test_pickle_round_trip_keeps_options():
    fs = _http(**OPTIONS)
    back = pickle.loads(pickle.dumps(fs))
    assert back.storage_options["autotune_bounds"] == OPTIONS["autotune_bounds"]
    t = _tuner(back)
    assert (t["mode"], t["objective"], t["value_of_time"], t["egress_billed"]) == ("on", "custom", 2.0, True)
    assert t["bounds"] == {"readahead_max": [MiB, 8 * MiB]}
    killed = pickle.loads(pickle.dumps(_http(autotune=False)))
    assert _tuner(killed)["kill_switch"] is True


def test_bounds_pin_readahead_max_reported_user_pinned():
    fs = _s3(autotune=True, autotune_bounds={"readahead_max": [4 * MiB, 4 * MiB]})
    ra = _tuner(fs)["knobs"]["readahead_max"]
    assert ra["source"] == "user-pinned"
    assert (ra["lo"], ra["hi"]) == (4 * MiB, 4 * MiB)
    # The pin is applied, not just reported: the readers' value is the pin.
    assert ra["value"] == 4 * MiB
    # Not pinned by a range: the default is clamped into it.
    ra = _tuner(_s3(autotune=True, autotune_bounds={"readahead_max": [MiB, 4 * MiB]}))["knobs"]["readahead_max"]
    assert ra["source"] == "default" and (ra["lo"], ra["hi"]) == (MiB, 4 * MiB)
    assert ra["value"] == 4 * MiB
    ra = _tuner(_s3(autotune=True))["knobs"]["readahead_max"]
    assert ra["source"] == "default" and (ra["lo"], ra["hi"]) == (MiB, 128 * MiB)
    # Bounds are not enforced for the other knobs until a tuner exists, so
    # the report stays self-consistent.
    e = _tuner(_s3(autotune=True, autotune_bounds={"endpoint_concurrency": [8, 32]}))["knobs"]["endpoint_concurrency"]
    assert e["lo"] <= e["value"] <= e["hi"]


@pytest.mark.parametrize("kw", [
    {},
    {"autotune": False},
    {"autotune": True, "autotune_bounds": {"readahead_max": [4 * MiB, 4 * MiB]}},
    {"autotune": True, "autotune_bounds": {"readahead_max": [MiB, 4 * MiB], "endpoint_concurrency": [8, 32]}},
    {"autotune_bounds": {"readahead_max": [4 * MiB, 4 * MiB]}},
    {"autotune": False, "autotune_bounds": {"readahead_max": [4 * MiB, 4 * MiB]}},
])
def test_every_knob_value_lies_within_its_bounds(kw):
    t = _tuner(_s3(**kw))
    for name, e in t["knobs"].items():
        assert e["lo"] <= e["value"] <= e["hi"], (name, e)
    if "autotune" not in kw and "autotune_bounds" in kw:
        # Mode off: bounds are not applied, so nothing is reported pinned.
        assert t["knobs"]["readahead_max"]["source"] == "default"


def _wire(server, **kw):
    with RecordingProxy(server) as proxy:
        fs = _http(**kw)
        url = f"{proxy.url}/f.bin"
        fs.info(url)
        with fs.open(url, "rb") as f:
            got = [f.read(100_000) for _ in range(5)]
            f.seek(700_000)
            got.append(f.read(50_000))
        got.append(fs.cat_file(url, start=10, end=500_000))
        reqs = sorted(r.as_tuple() for r in proxy.take())
    knobs = {k: (v["value"], v["default"], v["source"]) for k, v in _tuner(fs)["knobs"].items()}
    return reqs, got, knobs


def test_autotune_true_moves_no_knob_yet(server):
    base = _wire(server)
    for kw in ({"autotune": True}, {"autotune": "online"}, {"autotune": "profile"}):
        reqs, got, knobs = _wire(server, **kw)
        assert reqs == base[0], kw
        assert got == base[1], kw
        assert knobs == base[2], kw


def test_default_memory_reads_unchanged_with_autotune():
    data = bytes(range(256)) * 4096
    for kw in ({}, {"autotune": True}, {"autotune": False}):
        fs = _memory(**kw)
        fs.pipe("/a", data)
        with fs.open("/a", "rb") as f:
            assert f.read(10) == data[:10]
            f.seek(500_000)
            assert f.read(3) == data[500_000:500_003]
        assert fs.cat_file("/a", start=5, end=9) == data[5:9]
