"""Autotuner phase A0a: explicit-flag plumbing for ``block_size``,
``cache_type`` and ``cache_options`` (docs/PLAN.md §4.9, §9.1).

The Python classes pass ``None`` for values the caller of ``open()`` did not
supply and the class default separately; these tests prove that nothing
changed on the wire or in the effective values, and that the source of each
value is visible (``f._option_sources``, ``f._knobs``).

The baselines in ``data/`` were recorded from the commit before A0a
(d45cbfe) with ``knob_probe.py`` and ``wire_scenarios.py``. A deliberate
behaviour change (phase A0c) must re-record them and say so.

Phase A0c (docs/autotune/a0c.md) changed one value on purpose: the Python
S3 class default ``default_block_size`` went from s3fs's 50 MiB to 32 MiB.
The baselines are kept as recorded before A0a and the change is applied to
them here, narrowly (:data:`A0C_S3_BLOCK_SIZE`, :func:`_a0c_effective`,
``test_wire_identical``): every other value and request must still match,
and an explicit 50 MiB must still give exactly the old requests.
"""

from __future__ import annotations

import json
import os

import pytest

import fsfast
import knob_probe
import wire_scenarios

MiB = 2**20
DATA = os.path.join(os.path.dirname(__file__), "data")


def _load(name: str) -> dict:
    with open(os.path.join(DATA, name)) as fh:
        return json.load(fh)


#: A0c: (old, new) class default of ``fsfast.S3FileSystem.default_block_size``.
A0C_S3_BLOCK_SIZE = (50 * MiB, 32 * MiB)
#: A0c: the S3 wire scenarios the block size acts on (upload parts and
#: block-cache blocks); sequential and random readahead reads use the
#: backend's 8 MiB request size and must not change (F-a0-011).
A0C_S3_WIRE_CHANGED = ("read/blockcache/", "write/")


def _a0c_effective(baseline: dict) -> dict:
    """The pre-A0a effective values with the one A0c change applied: S3
    values that came from the class default (50 MiB) are now 32 MiB."""
    old, new = A0C_S3_BLOCK_SIZE
    out = json.loads(json.dumps(baseline))
    changed = []
    for key, v in out.items():
        if key.startswith("s3/") and v.get("block_size") == old:
            v["block_size"] = new
            changed.append(key)
    # Every s3 open without an explicit size took the class default; none
    # of the probe's cases passes 50 MiB explicitly.
    assert sorted(changed) == sorted(k for k in out if k.startswith("s3/") and "7MiB" not in k), changed
    return out


# ---------------------------------------------------------------------------
# effective values (every backend class, no services except SMB/SFTP)


def test_effective_values_identical_to_before():
    baseline = _a0c_effective(_load("a0a_effective_baseline.json"))
    now = knob_probe.probe()
    # SMB/SFTP are only probed when their services are configured.
    expected = {k: v for k, v in baseline.items() if k.split("/")[0] in {n.split("/")[0] for n in now}}
    assert now == expected


def test_probe_covers_every_backend_class():
    # Every fsspec-compatible class that opens files through FsfastFile.
    probed = {k.split("/")[0].split("+")[0] for k in _load("a0a_effective_baseline.json")}
    assert probed == {"local", "memory", "http", "s3", "gcs", "azure", "smb", "sftp"}


def test_explicit_and_defaulted_spellings_agree():
    now = knob_probe.probe(["s3", "gcs", "http", "azure", "local", "memory"])
    for name in ("s3", "gcs", "http", "azure", "local", "memory"):
        for mode in ("rb", "wb"):
            assert now[f"{name}/{mode}/default"] == now[f"{name}/{mode}/block_size=None"], (name, mode)
        if name != "http":  # fsspec http: block_size=0 means "no block reads"
            assert now[f"{name}/rb/default"] == now[f"{name}/rb/block_size=0"], name
        assert now[f"{name}/rb/default"] == now[f"{name}/rb/cache_options={{}}"], name


# ---------------------------------------------------------------------------
# sources


def _s3(**kw):
    return fsfast.S3FileSystem(key="k", secret="s", endpoint_url="http://127.0.0.1:9", skip_instance_cache=True, **kw)


def _calls(fs, path, mode="rb", **kw):
    spy = knob_probe.Spy(fs._rfs)
    fs._rfs = spy
    try:
        with pytest.raises(knob_probe._Stop):
            fs.open(path, mode, **kw)
    finally:
        fs._rfs = spy._real
    return spy.calls[-1]


def test_s3_class_default_travels_separately():
    kind, _args, kw = _calls(_s3(), "b/k")
    assert kind == "read"
    assert kw["block_size"] is None
    assert kw["cache_type"] is None
    # A0c: the class default is 32 MiB (s3fs: 50 MiB).
    assert kw["defaults"]["block_size"] == 32 * MiB
    assert kw["defaults"]["cache_type"] == "readahead"
    kind, _args, kw = _calls(_s3(), "b/k", block_size=50 * MiB)
    assert kw["block_size"] == 50 * MiB
    assert kw["defaults"]["block_size"] is None
    kind, _args, kw = _calls(_s3(), "b/k", "wb")
    assert kind == "write"
    assert kw["block_size"] is None
    assert kw["defaults"] == {"block_size": 32 * MiB}


def test_gcs_class_default_travels_separately():
    fs = fsfast.GCSFileSystem(endpoint_url="http://127.0.0.1:9", token="anon", project="p", skip_instance_cache=True)
    _kind, _args, kw = _calls(fs, "b/k")
    assert kw["block_size"] is None
    assert kw["defaults"]["block_size"] == 16 * MiB


def test_local_file_sources(tmp_path):
    p = tmp_path / "f"
    p.write_bytes(b"abc" * 100)
    fs = fsfast.LocalFileSystem()
    with fs.open(str(p)) as f:
        assert set(f._option_sources.values()) == {"default"}
        assert f._knobs["cache_type"] == {"value": "readahead", "source": "default"}
        assert f._knobs["block_size"] == {"value": None, "source": "default"}
        assert f.blocksize == fsfast.FsfastFile.DEFAULT_BLOCK_SIZE
    with fs.open(str(p), block_size=MiB, cache_type="blockcache", cache_options={"maxblocks": 2}) as f:
        assert f._option_sources == {
            "block_size": "explicit",
            "cache_type": "explicit",
            "max_blocks": "explicit",
            "request_size": "default",
            "concurrency": "default",
        }
        assert f._knobs["block_size"] == {"value": MiB, "source": "explicit"}
        assert f._knobs["max_blocks"] == {"value": 2, "source": "explicit"}
        assert f.read() == b"abc" * 100
    with fs.open(str(tmp_path / "w"), "wb") as f:
        assert f._option_sources == {"block_size": "default", "buffer_size": "default"}
        assert f._knobs == {
            "block_size": {"value": None, "source": "default"},
            "buffer_size": {"value": None, "source": "default"},
        }
        f.write(b"x")


def test_cache_type_none_means_default(tmp_path, isolated_memory_fs):
    """fsspec: ``cache_type=None`` is "not supplied" (s3fs:
    ``default_cache_type``); fsfast raised ``TypeError`` before A0a for the
    classes that take ``cache_type`` through ``**kwargs`` (F-a0-001)."""
    p = tmp_path / "f"
    p.write_bytes(b"abc")
    with fsfast.LocalFileSystem().open(str(p), cache_type=None) as f:
        assert f.read() == b"abc"
        assert f.cache_type == "readahead"
        assert f._option_sources["cache_type"] == "default"
    isolated_memory_fs.pipe("/a", b"xyz")
    with isolated_memory_fs.open("/a", cache_type=None) as f:
        assert f.read() == b"xyz"


def test_instance_options_reported_as_instance():
    fs = _s3(default_block_size=8 * MiB)
    _kind, _args, kw = _calls(fs, "b/k")
    assert kw["block_size"] is None
    assert kw["defaults"]["block_size"] == 8 * MiB


def test_rust_reader_old_call_shape_reports_explicit(tmp_path):
    """The pre-A0a call shape (class default forwarded as ``block_size``,
    no ``defaults``) keeps working; its values count as explicit."""
    p = tmp_path / "f"
    p.write_bytes(b"0123456789")
    rfs = fsfast.LocalFileSystem()._rfs
    r = rfs.open_read(str(p), "readahead", 4 * MiB)
    try:
        assert r.knobs["cache_type"] == {"value": "readahead", "source": "explicit"}
        assert r.knobs["block_size"] == {"value": 4 * MiB, "source": "explicit"}
        assert r.read() == b"0123456789"
    finally:
        r.close()
    r = rfs.open_read(str(p))
    try:
        assert r.knobs["cache_type"] == {"value": "readahead", "source": "default"}
        assert r.cache_mode == "readahead"
    finally:
        r.close()
    r = rfs.open_read(str(p), defaults={"cache_type": "blockcache", "block_size": MiB, "max_blocks": 3})
    try:
        assert r.cache_mode == "blockcache"
        assert r.knobs["block_size"] == {"value": MiB, "source": "default"}
        assert r.knobs["max_blocks"] == {"value": 3, "source": "default"}
        assert r.read() == b"0123456789"
    finally:
        r.close()
    r = rfs.open_read(str(p), cache_type="none", defaults={"cache_type": "blockcache"})
    try:
        assert r.cache_mode == "none"
        assert r.knobs["cache_type"]["source"] == "explicit"
    finally:
        r.close()
    w = rfs.open_write(str(tmp_path / "w"), "wb", 2 * MiB, defaults={"block_size": MiB, "buffer_size": 4096})
    try:
        assert w.knobs == {
            "block_size": {"value": 2 * MiB, "source": "explicit"},
            "buffer_size": {"value": 4096, "source": "default"},
        }
        w.write(b"x")
    finally:
        w.close()


def test_rust_defaults_are_validated(tmp_path):
    p = tmp_path / "f"
    p.write_bytes(b"x")
    rfs = fsfast.LocalFileSystem()._rfs
    with pytest.raises(ValueError, match="unknown default"):
        rfs.open_read(str(p), defaults={"blocksize": 1})
    with pytest.raises(ValueError, match="unknown default"):
        rfs.open_write(str(tmp_path / "w"), defaults={"cache_type": "none"})
    # Bad values raise pyo3's own extract error, like the explicit
    # argument (F-a0-013).
    with pytest.raises(TypeError):
        rfs.open_read(str(p), defaults={"block_size": "big"})


_BAD_HTTP_CACHE_OPTIONS = [
    {"maxblocks": "x"},
    {"maxblocks": -1},
    {"request_size": 1.5},
    {"concurrency": -2},
]


def _open_error(fs, url, **kw):
    try:
        with fs.open(url, "rb", **kw) as f:
            f.read(1)
    except Exception as e:  # noqa: BLE001 - the type is what is compared
        return e
    raise AssertionError(f"no error for {kw or fs.cache_options!r}")


@pytest.mark.parametrize("opts", _BAD_HTTP_CACHE_OPTIONS, ids=repr)
def test_f_a0_013_invalid_default_cache_options_raise_as_before(opts):
    # F-a0-013: before A0a an invalid filesystem-level ``cache_options``
    # value reached the pyo3 ``Option<usize>`` parameter and raised pyo3's
    # own TypeError/OverflowError, exactly as the same value given to
    # ``open()`` still does. The ``defaults`` path must raise the same.
    with wire_scenarios.http_file_server() as base:
        url = f"{base}/f.bin"
        fsfast.HTTPFileSystem(skip_instance_cache=True).pipe(url, b"0123456789")
        per_open = _open_error(fsfast.HTTPFileSystem(skip_instance_cache=True), url, cache_options=opts)
        fs_level = _open_error(fsfast.HTTPFileSystem(skip_instance_cache=True, cache_options=opts), url)
    assert isinstance(per_open, (TypeError, OverflowError)), per_open
    assert type(fs_level) is type(per_open), (fs_level, per_open)
    assert "default" not in str(fs_level), fs_level


def test_f_a0_013_invalid_default_block_size_raises_as_before(tmp_path):
    p = tmp_path / "f"
    p.write_bytes(b"x")
    rfs = fsfast.LocalFileSystem()._rfs
    for bad, exc in (("big", TypeError), (-1, OverflowError), (1.5, TypeError)):
        with pytest.raises(exc):
            rfs.open_read(str(p), block_size=bad)
        with pytest.raises(exc):
            rfs.open_read(str(p), defaults={"block_size": bad})
    with pytest.raises(TypeError):
        rfs.open_read(str(p), defaults={"cache_type": 3})


# ---------------------------------------------------------------------------
# requests on the wire (recording proxy in front of each service)


def _wire(name: str):
    backends = wire_scenarios.backends()
    if name not in backends:
        pytest.skip(f"{name} service not configured")
    return backends[name], wire_scenarios.run_backend(backends[name])


@pytest.mark.parametrize("name", ["http", "http+opts", "s3", "gcs", "azure"])
def test_wire_identical(name):
    b, now = _wire(name)
    baseline = _load("a0a_wire_baseline.json")[name]
    if b.previous_default is not None:
        # A0c (S3 50 -> 32 MiB): an explicit old value gives exactly the old
        # default's requests; the block-size scenarios of the defaulted
        # spellings changed on purpose and are checked below, against the
        # explicit new value; everything else is compared as before.
        prev = {k: v for k, v in now.items() if k.endswith("/explicit_previous")}
        assert prev, sorted(now)
        for key, rows in prev.items():
            assert rows == baseline[key.rsplit("/", 1)[0] + "/default"], key
        now = {k: v for k, v in now.items() if k not in prev}
        changed = [k for k in baseline if k.startswith(A0C_S3_WIRE_CHANGED) and not k.endswith("/explicit_small")]
        for key in changed:
            if key.endswith("/explicit_default"):
                continue  # recorded with 50 MiB; now the class default is 32 MiB
            assert now[key] != baseline[key], key
        baseline = {k: v for k, v in baseline.items() if k not in changed}
        now_cmp = {k: v for k, v in now.items() if k not in changed}
        assert sorted(now_cmp) == sorted(baseline)
        for key in baseline:
            assert now_cmp[key] == baseline[key], key
        # The new default uploads 32 MiB parts (56 MiB object: 32 + 24).
        parts = sorted(r[4] for r in now["write/default"] if r[0] == "PUT" and r[4])
        assert parts == [24 * MiB, 32 * MiB], parts
    # 1. Same requests as before A0a, scenario by scenario.
    else:
        assert sorted(now) == sorted(baseline)
        for key in baseline:
            assert now[key] == baseline[key], key
    # 2. Defaulted spellings and the explicit class default agree.
    for scenario in [k.rsplit("/", 1)[0] for k in now if k.endswith("/default")]:
        assert now[f"{scenario}/none"] == now[f"{scenario}/default"], scenario
        if b.class_default is not None:
            assert now[f"{scenario}/explicit_default"] == now[f"{scenario}/default"], scenario
    # 3. The scenarios do see the block size (a different explicit value
    #    changes the block-cache reads or the upload parts).
    assert now["read/blockcache/explicit_small"] != now["read/blockcache/default"]
    if not name.startswith("http"):  # HTTP uploads are one PUT whatever the block size
        assert now["write/explicit_small"] != now["write/default"]
