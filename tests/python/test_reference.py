"""The reference filesystem over fsfast targets.

fsspec's ``ReferenceFileSystem`` refuses a target whose ``asynchronous`` flag
differs from its own, and wraps (and so never refuses) its own synchronous
classes. fsfast's classes are all async, so after ``install()`` references to
``file`` or ``memory`` stopped working with ``asynchronous=True``.
``fsfast.ReferenceFileSystem`` accepts them in either mode, without changing
an object the caller can hold.

``file``, ``memory`` and ``http`` (a server started here) always run; the other
targets need their services (``eval "$(scripts/test-services.sh env)"``).

Not from a specification: the expectations are fsspec's behaviour with its own
classes, and docs/phases/reference-plan.md, section 3.
"""

from __future__ import annotations

import asyncio
import json
import multiprocessing
import os
import pickle
import subprocess
import sys
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import fsspec
import pytest
from fsspec.implementations.local import LocalFileSystem as FsspecLocal
from fsspec.implementations.memory import MemoryFileSystem as FsspecMemory
from fsspec.implementations.reference import ReferenceFileSystem as FsspecReference
from fsspec.registry import _registry

import fsfast

DATA = bytes(range(256)) * 16
MODES = [False, True]
MODE_IDS = ["sync", "async"]


@pytest.fixture(autouse=True)
def _registry_restored():
    """Every test starts from, and leaves, the registry it found."""
    before = dict(_registry)
    installed = dict(fsfast._previous)
    yield
    _registry.clear()
    _registry.update(before)
    fsfast._previous.clear()
    fsfast._previous.update(installed)


class _Ranges(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _serve(self, head: bool) -> None:
        body, code, headers = DATA, 200, {}
        spec = self.headers.get("Range")
        if spec:
            first, _, last = spec.removeprefix("bytes=").partition("-")
            start = int(first)
            end = min(int(last) + 1, len(DATA)) if last else len(DATA)
            body, code = DATA[start:end], 206
            headers["Content-Range"] = f"bytes {start}-{end - 1}/{len(DATA)}"
        self.send_response(code)
        for name, value in headers.items():
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if not head:
            self.wfile.write(body)

    def do_GET(self):
        self._serve(False)

    def do_HEAD(self):
        self._serve(True)


@pytest.fixture(scope="module")
def http_url():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Ranges)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield f"http://127.0.0.1:{server.server_address[1]}/data.bin"
    server.shutdown()
    server.server_close()


def _env(name: str) -> str:
    value = os.environ.get(name)
    if not value:
        pytest.skip(f"{name} not set")
    return value


def _options(protocol: str) -> dict:
    """The ``remote_options`` of a service-backed protocol (skips without it)."""
    if protocol == "s3":
        return {
            "endpoint_url": _env("FSFAST_TEST_S3_ENDPOINT"),
            "key": _env("FSFAST_TEST_S3_KEY"),
            "secret": _env("FSFAST_TEST_S3_SECRET"),
        }
    if protocol == "gs":
        return {"endpoint_url": _env("FSFAST_TEST_GCS_ENDPOINT"), "token": "anon", "project": "test"}
    if protocol == "abfs":
        return {"connection_string": _env("FSFAST_TEST_AZURE_CONNECTION_STRING")}
    if protocol in ("smb", "sftp"):
        prefix = f"FSFAST_TEST_{protocol.upper()}_"
        return {
            "host": _env(prefix + "HOST"),
            "port": int(_env(prefix + "PORT")),
            "username": _env(prefix + "USER"),
            "password": _env(prefix + "PASSWORD"),
        }
    return {}


PROTOCOLS = ["file", "memory", "http", "s3", "gs", "abfs", "smb", "sftp"]


@pytest.fixture(params=PROTOCOLS)
def target(request, tmp_path, http_url):
    """``(protocol, url of a file holding DATA, remote_options)``."""
    protocol = request.param
    options = _options(protocol)
    if protocol == "http":
        yield protocol, http_url, options
        return
    cls = fsfast.CLASSES[protocol]
    fs = cls(**options, skip_instance_cache=True)
    name = f"fsfast-ref-{uuid.uuid4().hex[:12]}"
    if protocol == "file":
        root = tmp_path.as_posix()
    elif protocol == "memory":
        root = f"/{name}"
        fs.mkdir(root)
    elif protocol == "smb":
        root = f"/{os.environ.get('FSFAST_TEST_SMB_SHARE', 'data')}/{name}"
        fs.mkdir(root)
    elif protocol == "sftp":
        root = f"{fs.realpath('.').rstrip('/')}/{name}"
        fs.mkdir(root)
    else:
        root = name
        fs.mkdir(root)
    path = f"{root}/data.bin"
    fs.pipe_file(path, DATA)
    url = f"{protocol}://{path}" if protocol != "file" else f"file://{path}"
    if protocol in ("smb", "sftp"):
        url = f"{protocol}://{options['host']}{path}"
    yield protocol, url, options
    if protocol != "file":
        fs.rm(root, recursive=True)


def _refs(url: str) -> dict:
    return {"part": [url, 100, 50], "tail": [url, 4000, 96], "whole": [url], "inline": "hello"}


EXPECTED = {"part": DATA[100:150], "tail": DATA[4000:4096], "whole": DATA, "inline": b"hello"}


def _read_all(ref, asynchronous: bool) -> None:
    keys = list(EXPECTED)
    if asynchronous:

        async def main():
            for key in keys:
                assert await ref._cat_file(key) == EXPECTED[key], key
            assert await ref._cat_file("part", start=10, end=20) == DATA[110:120]
            got = await ref._cat_ranges(["part", "tail"], [0, 1], [5, 4])
            assert got == [DATA[100:105], DATA[4001:4004]]

        asyncio.run(main())
        return
    for key in keys:
        assert ref.cat_file(key) == EXPECTED[key], key
        with ref.open(key) as f:
            assert f.read() == EXPECTED[key], key
    assert ref.cat(keys) == EXPECTED
    assert ref.cat_ranges(["part", "tail"], [0, 1], [5, 4]) == [DATA[100:105], DATA[4001:4004]]


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
@pytest.mark.parametrize("detected", [False, True], ids=["remote_protocol", "detected"])
def test_every_target_in_both_modes(target, asynchronous, detected):
    protocol, url, options = target
    fsfast.install()
    ref = fsspec.filesystem(
        "reference",
        fo=_refs(url),
        remote_protocol=None if detected else protocol,
        remote_options=options,
        asynchronous=asynchronous,
        skip_instance_cache=True,
    )
    assert isinstance(ref, fsfast.ReferenceFileSystem)
    assert isinstance(ref, FsspecReference)
    used = ref.fss[protocol]
    assert isinstance(used, fsfast.CLASSES[protocol])
    assert used.asynchronous is asynchronous
    _read_all(ref, asynchronous)


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
def test_an_instance_made_in_the_other_mode_is_left_alone(target, asynchronous):
    protocol, url, options = target
    mine = fsfast.CLASSES[protocol](**options, asynchronous=not asynchronous)
    ref = fsfast.ReferenceFileSystem(_refs(url), fs=mine, asynchronous=asynchronous)
    _read_all(ref, asynchronous)

    assert mine.asynchronous is (not asynchronous)
    assert fsfast.CLASSES[protocol](**options, asynchronous=not asynchronous) is mine
    used = ref.fss[mine.protocol if isinstance(mine.protocol, str) else mine.protocol[0]]
    assert used is not mine and used.asynchronous is asynchronous
    # The same filesystem in every other respect: state, identity, class.
    assert used.__dict__ is mine.__dict__
    assert used == mine and mine == used and hash(used) == hash(mine)
    assert isinstance(used, type(mine))


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
def test_an_instance_made_in_the_same_mode_is_used_as_it_is(tmp_path, asynchronous):
    mine = fsfast.LocalFileSystem(asynchronous=asynchronous)
    ref = fsfast.ReferenceFileSystem({"k": "v"}, fs=mine, asynchronous=asynchronous)
    assert ref.fss["file"] is mine and ref.fss[None] is mine


# spec: none
# fsspec's behaviour with its own classes.
def test_state_is_shared_with_the_instance_given(tmp_path):
    mine = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    ref = fsfast.ReferenceFileSystem({"k": ["memory:///late"]}, fs=mine, asynchronous=True)
    used = ref.fss["memory"]
    mine.pipe_file("/late", b"written afterwards")
    mine.batch_size = 7
    assert used.batch_size == 7
    assert used == mine and hash(used) == hash(mine)

    async def main():
        assert await ref._cat_file("k") == b"written afterwards"

    asyncio.run(main())
    assert mine.asynchronous is False


# spec: none
# fsspec's behaviour with its own classes.
def test_the_cached_instance_keeps_its_mode(tmp_path):
    """``fsspec.filesystem`` hands the same object to every caller."""
    fsfast.install()
    shared = fsspec.filesystem("file")
    (tmp_path / "d").write_bytes(DATA)
    ref = fsspec.filesystem(
        "reference",
        fo=_refs(f"file://{(tmp_path / 'd').as_posix()}"),
        asynchronous=True,
        skip_instance_cache=True,
    )
    _read_all(ref, True)
    assert fsspec.filesystem("file") is shared
    assert shared.asynchronous is False
    assert ref.fss["file"] is not shared


# spec: none
# fsspec's behaviour with its own classes.
def test_a_target_from_another_reference_filesystem(tmp_path):
    mine = fsfast.LocalFileSystem()
    first = fsfast.ReferenceFileSystem({"k": "v"}, fs=mine, asynchronous=True)
    back = fsfast.ReferenceFileSystem({"k": "v"}, fs=first.fss["file"])
    assert back.fss["file"].asynchronous is False
    assert back.fss["file"].__dict__ is mine.__dict__


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
@pytest.mark.parametrize("instances", [False, True], ids=["options", "instances"])
def test_a_mapping_of_several_protocols(tmp_path, http_url, asynchronous, instances):
    fsfast.install()
    (tmp_path / "d").write_bytes(DATA)
    name = f"/fsfast-ref-{uuid.uuid4().hex[:12]}"
    fsfast.MemoryFileSystem().pipe_file(name, DATA)
    refs = {
        "f": [f"file://{(tmp_path / 'd').as_posix()}", 1, 2],
        "m": [f"memory://{name}", 3, 4],
        "h": [http_url, 5, 6],
    }
    protocols = ["file", "memory", "http"]
    if instances:
        mine = {p: fsfast.CLASSES[p](asynchronous=not asynchronous) for p in protocols}
    else:
        mine = {p: {} for p in protocols}
    ref = fsspec.filesystem(
        "reference", fo=refs, fs=dict(mine), asynchronous=asynchronous, skip_instance_cache=True
    )
    want = {"f": DATA[1:3], "m": DATA[3:7], "h": DATA[5:11]}
    if asynchronous:

        async def main():
            for key, value in want.items():
                assert await ref._cat_file(key) == value

        asyncio.run(main())
    else:
        assert ref.cat(list(want)) == want
    if instances:
        for p in protocols:
            assert mine[p].asynchronous is (not asynchronous), p
            assert ref.fss[p].asynchronous is asynchronous, p
    fsfast.MemoryFileSystem().rm(name)


# spec: none
# fsspec's behaviour with its own classes.
def test_templates_choose_the_protocol(tmp_path):
    fsfast.install()
    (tmp_path / "d").write_bytes(DATA)
    refs = {
        "version": 1,
        "templates": {"u": f"file://{(tmp_path / 'd').as_posix()}"},
        "refs": {"k": ["{{u}}", 0, 4]},
    }
    ref = fsspec.filesystem("reference", fo=refs, asynchronous=True, skip_instance_cache=True)

    async def main():
        assert await ref._cat_file("k") == DATA[:4]

    asyncio.run(main())


# ---------------------------------------------------------------------------
# zarr 3, the way xarray opens a reference set


def _zarr_refs(tmp_path, protocol: str) -> tuple[dict, list[int]]:
    values = list(range(40))
    raw = b"".join(v.to_bytes(4, "little", signed=True) for v in values)
    if protocol == "file":
        (tmp_path / "chunks.bin").write_bytes(raw)
        url = f"file://{(tmp_path / 'chunks.bin').as_posix()}"
    else:
        name = f"/fsfast-ref-{uuid.uuid4().hex[:12]}"
        fsfast.MemoryFileSystem().pipe_file(name, raw)
        url = f"memory://{name}"
    meta = {
        "zarr_format": 2,
        "shape": [40],
        "chunks": [10],
        "dtype": "<i4",
        "compressor": None,
        "filters": None,
        "fill_value": 0,
        "order": "C",
    }
    refs = {".zgroup": json.dumps({"zarr_format": 2}), "a/.zarray": json.dumps(meta)}
    refs |= {f"a/{i}": [url, 40 * i, 40] for i in range(4)}
    return refs, values


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("protocol", ["file", "memory"])
def test_zarr_reads_a_reference_set(tmp_path, protocol):
    zarr = pytest.importorskip("zarr", minversion="3")
    fsfast.install()
    refs, values = _zarr_refs(tmp_path, protocol)
    store = zarr.storage.FsspecStore.from_url(
        "reference://",
        storage_options={"fo": refs, "remote_protocol": protocol},
        read_only=True,
    )
    group = zarr.open_group(store, mode="r", zarr_format=2)
    assert group["a"][:].tolist() == values


# ---------------------------------------------------------------------------
# pickling and fork


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
def test_pickling(tmp_path, asynchronous):
    (tmp_path / "d").write_bytes(DATA)
    url = f"file://{(tmp_path / 'd').as_posix()}"
    fsfast.install(["file"])  # so that remote_protocol gives our class
    mine = fsfast.LocalFileSystem(asynchronous=not asynchronous)
    for kwargs in ({"remote_protocol": "file"}, {"fs": mine}):
        ref = fsfast.ReferenceFileSystem(_refs(url), asynchronous=asynchronous, **kwargs)
        again = pickle.loads(pickle.dumps(ref))
        assert type(again) is fsfast.ReferenceFileSystem
        assert again.fss["file"].asynchronous is asynchronous
        _read_all(again, asynchronous)
    # A target taken from the reference filesystem pickles as what it was.
    target = pickle.loads(pickle.dumps(ref.fss["file"]))
    assert type(target) is fsfast.LocalFileSystem
    assert target.asynchronous is (not asynchronous)


# spec: none
# fsspec's behaviour with its own classes.
def test_pickling_an_independent_memory_store():
    mine = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    mine.pipe_file("/d", DATA)
    ref = fsfast.ReferenceFileSystem(_refs("memory:///d"), fs=mine, asynchronous=True)
    _read_all(pickle.loads(pickle.dumps(ref)), True)
    target = pickle.loads(pickle.dumps(ref.fss["memory"]))
    assert target.cat_file("/d") == DATA


# spec: none
# fsspec's behaviour with its own classes.
def test_pickling_an_open_file(tmp_path):
    (tmp_path / "d").write_bytes(DATA)
    mine = fsfast.LocalFileSystem(asynchronous=True)
    ref = fsfast.ReferenceFileSystem(_refs(f"file://{(tmp_path / 'd').as_posix()}"), fs=mine)
    for key in ("part", "whole"):
        with ref.open(key) as f:
            with pickle.loads(pickle.dumps(f)) as g:
                assert g.read() == EXPECTED[key]


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.skipif(not hasattr(os, "fork"), reason="no fork on Windows")
def test_fork(tmp_path):
    (tmp_path / "d").write_bytes(DATA)
    url = f"file://{(tmp_path / 'd').as_posix()}"
    refs = [
        fsfast.ReferenceFileSystem(_refs(url), fs=fsfast.LocalFileSystem(), asynchronous=True),
        fsfast.ReferenceFileSystem(
            _refs(url), fs=fsfast.LocalFileSystem(asynchronous=True), asynchronous=False
        ),
    ]
    _read_all(refs[0], True)
    _read_all(refs[1], False)

    def child():
        _read_all(refs[0], True)
        # Of the sync reference filesystem only what needs no event loop: its
        # ``cat_ranges`` goes through fsspec's loop, which after a fork is
        # fsspec's business (older releases hang, newer ones refuse).
        assert refs[1].cat(list(EXPECTED)) == EXPECTED
        assert refs[1].cat_file("part") == EXPECTED["part"]
        _read_all(
            fsfast.ReferenceFileSystem(_refs(url), fs=refs[1].fss["file"], asynchronous=True),
            True,
        )

    process = multiprocessing.get_context("fork").Process(target=child)
    process.start()
    process.join(60)
    if process.is_alive():
        process.kill()
        pytest.fail("the forked child hung")
    assert process.exitcode == 0


# ---------------------------------------------------------------------------
# registration


def _reference_class():
    return fsspec.get_filesystem_class("reference")


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("protocol", ["file", "memory", "s3"])
def test_installing_any_protocol_registers_the_class(protocol):
    fsfast.uninstall()
    assert _reference_class() is FsspecReference
    assert fsfast.install([protocol]) == [protocol]
    assert _reference_class() is fsfast.ReferenceFileSystem
    assert "reference" in fsfast.installed()
    assert fsfast.uninstall([protocol]) == [protocol]
    assert _reference_class() is FsspecReference
    assert fsfast.installed() == []


# spec: none
# fsspec's behaviour with its own classes.
def test_the_class_stays_until_the_last_protocol_goes():
    fsfast.uninstall()
    fsfast.install(["file", "memory"])
    fsfast.uninstall(["file"])
    assert _reference_class() is fsfast.ReferenceFileSystem
    fsfast.uninstall(["file"])  # not installed: changes nothing
    assert _reference_class() is fsfast.ReferenceFileSystem
    fsfast.uninstall(["memory"])
    assert _reference_class() is FsspecReference


# spec: none
# fsspec's behaviour with its own classes.
def test_installed_names_can_be_passed_back():
    fsfast.uninstall()
    fsfast.install()
    names = fsfast.installed()
    assert "reference" in names
    fsfast.uninstall(names)
    assert fsfast.installed() == [] and _reference_class() is FsspecReference
    fsfast.install(names)
    assert fsfast.installed() == names
    fsfast.uninstall()
    assert _reference_class() is FsspecReference


# spec: none
# fsspec's behaviour with its own classes.
def test_nothing_is_registered_for_no_protocols():
    fsfast.uninstall()
    assert fsfast.install([]) == []
    assert _reference_class() is FsspecReference


OVERRIDES = [("file", True), ("all", True), ("memory,bogus", True), ("bogus", False), ("0", False)]


# spec: none
# fsfast's own variable (README.md, "Quick start").
@pytest.mark.parametrize(("value", "ours"), OVERRIDES)
def test_fsfast_override(value, ours):
    code = "import fsspec, fsfast; print(fsspec.get_filesystem_class('reference').__module__)"
    env = dict(os.environ, FSFAST_OVERRIDE=value)
    out = subprocess.run(
        [sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True
    )
    want = "fsfast._reference" if ours else "fsspec.implementations.reference"
    assert out.stdout.strip() == want


# spec: none
# fsspec's behaviour with its own classes.
@pytest.mark.parametrize("asynchronous", MODES, ids=MODE_IDS)
@pytest.mark.parametrize("protocol", ["file", "memory"])
def test_fsspec_targets_are_untouched(tmp_path, protocol, asynchronous):
    """Where fsfast is not installed for the target, fsspec's class is used
    and treated as fsspec treats it."""
    fsfast.uninstall()
    fsfast.install(["s3"])
    name = f"/fsfast-ref-{uuid.uuid4().hex[:12]}"
    if protocol == "file":
        (tmp_path / "d").write_bytes(DATA)
        url = f"file://{(tmp_path / 'd').as_posix()}"
    else:
        FsspecMemory().pipe_file(name, DATA)
        url = f"memory://{name}"
    ref = fsspec.filesystem(
        "reference", fo=_refs(url), asynchronous=asynchronous, skip_instance_cache=True
    )
    wrapper = ref.fss[protocol]
    assert type(wrapper).__name__ == "AsyncFileSystemWrapper"
    assert type(wrapper.sync_fs) is {"file": FsspecLocal, "memory": FsspecMemory}[protocol]
    if asynchronous:

        async def main():
            assert await ref._cat_file("part") == DATA[100:150]

        asyncio.run(main())
    else:
        assert ref.cat_file("part") == DATA[100:150]
    if protocol == "memory":
        FsspecMemory().rm(name)
