"""Autotuner A0b close-out (docs/autotune/a0-status.md "Open gaps"):

* Python Azure: an explicit ``blocksize`` equal to adlfs's default (50 MiB)
  is a user pin like any other explicit value (F-a0-016).
* ``fsfast.tuning.record``: workload traces recorded from Python (ADR-0004
  §8, step 8), round-tripped through ``read_trace``.
"""

from __future__ import annotations

import gzip
import os
import subprocess
import sys

import fsfast
import fsfast.tuning
import pytest
from knob_probe import Spy, _Stop

MiB = 2**20
ADLFS_DEFAULT = 50 * MiB
AZ = {"account_name": "devstoreaccount1", "anon": True}


# ---------------------------------------------------------------------------
# Azure blocksize provenance


def _az(**kw):
    return fsfast.AzureBlobFileSystem(skip_instance_cache=True, **AZ, **kw)


def _open_call(fs, mode):
    """The ``open_read``/``open_write`` arguments ``fs.open`` passes."""
    spy = Spy(fs._rfs)
    fs._rfs = spy
    try:
        with pytest.raises(_Stop):
            fs.open("c/f.bin", mode)
    finally:
        fs._rfs = spy._real
    return spy.calls[-1]


@pytest.mark.parametrize("blocksize", [ADLFS_DEFAULT, 49 * MiB])
def test_azure_explicit_blocksize_is_user_pinned(blocksize):
    """An explicit ``blocksize`` is forwarded and reported ``user-pinned``,
    also when it equals adlfs's default (it used to be dropped as if
    omitted, so 50 MiB gave 8 MiB upload blocks while 49 MiB gave 49)."""
    fs = _az(blocksize=blocksize)
    assert fs.blocksize == blocksize
    k = fs.rust.stats()["tuner"]["knobs"]["upload_chunk_size"]
    assert k["source"] == "user-pinned", k
    assert k["value"] == blocksize, k
    # The filesystem's explicit size reaches the file handles too.
    for mode in ("rb", "wb"):
        _, _, kwargs = _open_call(fs, mode)
        assert kwargs["block_size"] is None, (mode, kwargs)
        assert kwargs["defaults"]["block_size"] == blocksize, (mode, kwargs)


@pytest.mark.parametrize("kw", [{}])
def test_azure_omitted_blocksize_keeps_backend_defaults(kw):
    """Omitted: adlfs's 50 MiB is only ``f.blocksize``; the
    backend's 8 MiB defaults apply and are reported ``default``."""
    fs = _az(**kw)
    assert fs.blocksize == ADLFS_DEFAULT
    k = fs.rust.stats()["tuner"]["knobs"]["upload_chunk_size"]
    assert k["source"] == "default", k
    assert k["value"] == 8 * MiB, k
    for mode in ("rb", "wb"):
        _, _, kwargs = _open_call(fs, mode)
        assert (kwargs.get("defaults") or {}).get("block_size") is None, (mode, kwargs)


def test_azure_blocksize_attribute_assigned_later_still_applies():
    """Unchanged behaviour: a ``blocksize`` assigned after construction
    sizes the handles as before."""
    fs = _az()
    fs.blocksize = 4 * MiB
    _, _, kwargs = _open_call(fs, "wb")
    assert kwargs["defaults"]["block_size"] == 4 * MiB


def test_azure_blocksize_attribute_is_a_plain_int():
    fs = _az()
    assert type(fs.blocksize) is int and fs.blocksize == ADLFS_DEFAULT


# ---------------------------------------------------------------------------
# fsfast.tuning.record (Python ``--record`` hook)


def _mem():
    return fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)


def _workload(fs):
    """A small workload; returns what it read (must be unchanged by
    recording)."""
    fs.pipe_file("/a/f", bytes(range(256)) * 40)
    out = [fs.cat_file("/a/f"), fs.cat_file("/a/f", start=10, end=20)]
    out.append(fs.info("/a/f")["size"])
    out.append(sorted(fs.ls("/a", detail=False)))
    with fs.open("/a/f", "rb") as f:
        out.append(f.read(100))
    return out


def _check_trace(lines, protocol, keep_paths):
    head, end = lines[0], lines[-1]
    assert head["t"] == "header", head
    assert head["schema"] == fsfast.tuning.TRACE_SCHEMA == 1
    assert head["protocol"] == protocol
    assert head["keep_paths"] is keep_paths
    assert head["fsfast"] == fsfast.__version__
    assert end["t"] == "end", end
    evs = [x for x in lines if x["t"] == "ev"]
    assert end["events"] == len(evs) > 0
    assert sum(x["t"] == "end" for x in lines) == 1
    for e in evs:
        assert {"ts_us", "task", "call", "op", "path", "dur_us"} <= set(e), e
    return evs


def test_record_round_trips_a_trace(tmp_path):
    want = _workload(_mem())
    path = tmp_path / "t.jsonl"
    with fsfast.tuning.record(path, keep_paths=True) as rec:
        assert fsfast.tuning.recording()
        got = _workload(_mem())
    assert not fsfast.tuning.recording()
    assert got == want, "recording changes no result"
    lines = fsfast.tuning.read_trace(path)
    evs = _check_trace(lines, "memory", True)
    assert rec.files == [(str(path), len(evs))]
    ops = [e["op"] for e in evs]
    for op in ("cat_file", "info", "ls", "open_read", "read_at", "close_read"):
        assert op in ops, (op, ops)
    names = {x["path"]: x["name"] for x in lines if x["t"] == "path"}
    assert "/a/f" in names.values(), names
    # Path ids are first-appearance ordinals 0, 1, ...
    assert sorted(names) == list(range(len(names)))
    # The cat_file range is recorded with its offset and length, no payload.
    ranged = [e for e in evs if e["op"] == "cat_file" and e.get("off") == 10]
    assert ranged and ranged[0]["len"] == 10 and ranged[0]["ret"] == 10, evs
    sizes = [x for x in lines if x["t"] == "size"]
    assert {
        "path": next(k for k, v in names.items() if v == "/a/f"),
        "size": 10240,
        "t": "size",
    } in sizes


def test_record_gzip_numbered_files_and_ordinal_paths(tmp_path):
    path = tmp_path / "t.jsonl.gz"
    with fsfast.tuning.record(path) as rec:
        _workload(_mem())
        _workload(_mem())
    files = [f for f, _ in rec.files]
    assert files == [str(path), str(path) + ".2"]
    for f, n in rec.files:
        # A complete gzip stream (gzip raises on a truncated one).
        with gzip.open(f, "rb") as fh:
            raw = fh.read()
        assert raw.endswith(b"\n")
        lines = fsfast.tuning.read_trace(f)
        evs = _check_trace(lines, "memory", False)
        assert n == len(evs)
        assert not [x for x in lines if x["t"] == "path"], "no names without keep_paths"


def test_record_covers_only_filesystems_built_while_active(tmp_path):
    before = _mem()
    path = tmp_path / "t.jsonl"
    with fsfast.tuning.record(path) as rec:
        _workload(before)
        during = _mem()
        during.pipe_file("/x", b"1")
        with during.open("/x", "rb") as f:
            f.read()
    n = rec.files[0][1]
    # Calls after the recording stopped are not appended after `end`.
    during.cat_file("/x")
    lines = fsfast.tuning.read_trace(path)
    assert lines[-1] == {"t": "end", "events": n}
    assert len(rec.files) == 1


def test_record_refuses_a_second_recording(tmp_path):
    with (
        fsfast.tuning.record(tmp_path / "a.jsonl"),
        pytest.raises(ValueError, match="already active"),
    ):
        fsfast.tuning.start_recording(tmp_path / "b.jsonl")
    assert fsfast.tuning.stop_recording() == []


def test_record_env_hook(tmp_path):
    """``FSFAST_RECORD=PATH`` records an unmodified program."""
    path = tmp_path / "env.jsonl"
    code = (
        "import fsfast\n"
        "fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)\n"
        "fs.pipe_file('/f', b'abc'); assert fs.cat_file('/f') == b'abc'\n"
    )
    env = dict(os.environ, FSFAST_RECORD=str(path))
    subprocess.run([sys.executable, "-c", code], check=True, env=env, timeout=120)
    lines = fsfast.tuning.read_trace(path)
    evs = _check_trace(lines, "memory", False)
    assert "cat_file" in [e["op"] for e in evs]
