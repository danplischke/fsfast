"""What reads through ``fsfast.ReferenceFileSystem`` cost (the rows
``reference.*`` of docs/resource-ledger.tsv).

The counts for a target of this module's own are the ranges and calls it is
asked for. Those for S3 and SFTP are requests on the wire, and need the
services (``eval "$(scripts/test-services.sh env)"``).

The zarr row needs zarr 3.
"""

from __future__ import annotations

import asyncio
import importlib.util
import json
import os
import uuid
import zlib

import fsspec
import ledger
import pytest
from fsspec.implementations.local import LocalFileSystem

import fsfast

SIZE = 1024
COUNT = 1000


class _Counting(fsspec.asyn.AsyncFileSystem):
    """An async target that counts what it is asked for."""

    protocol = "counting"
    cachable = False

    def __init__(self, files=None, **kwargs):
        super().__init__(**kwargs)
        self.files = files or {"counting://d": bytes(COUNT * 200_000)}
        self.requests = 0

    async def _info(self, path, **kwargs):
        self.requests += 1
        return {"name": path, "type": "file", "size": len(self.files[path])}

    async def _cat_file(self, path, start=None, end=None, **kwargs):
        self.requests += 1
        return self.files[path][start:end]

    async def _cat_ranges(self, paths, starts, ends, **kwargs):
        self.requests += len(paths)
        return [self.files[p][s:e] for p, s, e in zip(paths, starts, ends)]


def _refs(url: str, step: int = SIZE) -> dict:
    return {str(i): [url, i * step, SIZE] for i in range(COUNT)}


def _counted(refs: dict, read) -> int:
    fs = _Counting()
    read(fsfast.ReferenceFileSystem(refs, fs=fs))
    return fs.requests


# spec: none
# The resource ledger (CLAUDE.md, "Resource accounting").
def test_one_range_is_one_request_and_an_inline_value_none():
    ranged = _counted(_refs("counting://d"), lambda ref: ref.cat_file("7"))
    ledger.gate("reference.cat_file.ranged.requests", ranged)
    inline = _counted({"k": "text"}, lambda ref: ref.cat_file("k"))
    ledger.gate("reference.cat_file.inline.requests", inline)


@pytest.mark.parametrize(
    "name, step", [("adjacent", SIZE), ("spaced", 100_000)], ids=["adjacent", "spaced"]
)
# spec: none
# The resource ledger: ``cat`` merges as ``max_gap`` says.
def test_cat(name, step):
    keys = [str(i) for i in range(COUNT)]

    def read(ref):
        assert all(len(v) == SIZE for v in ref.cat(keys).values())

    requests = _counted(_refs("counting://d", step), read)
    ledger.gate(f"reference.cat.{COUNT}_{name}.requests", requests)


def _options(protocol: str) -> dict:
    names = (
        {"endpoint_url": "ENDPOINT", "key": "KEY", "secret": "SECRET"}
        if protocol == "s3"
        else {
            "host": "HOST",
            "port": "PORT",
            "username": "USER",
            "password": "PASSWORD",
        }
    )
    out = {}
    for option, suffix in names.items():
        value = os.environ.get(f"FSFAST_TEST_{protocol.upper()}_{suffix}")
        if not value:
            pytest.skip(f"the {protocol} service is not set up")
        out[option] = int(value) if option == "port" else value
    return out


@pytest.mark.parametrize("protocol", ["s3", "sftp"])
# spec: none
# The resource ledger: the ranges of one call to one target go to it at once.
def test_cat_ranges_on_the_wire(protocol):
    options = _options(protocol)
    fs = fsfast.CLASSES[protocol](**options, skip_instance_cache=True)
    name = f"fsfast-ref-{uuid.uuid4().hex[:12]}"
    root = name if protocol == "s3" else f"{fs.realpath('.').rstrip('/')}/{name}"
    fs.mkdir(root)
    try:
        data = os.urandom(COUNT * SIZE)
        fs.pipe_file(f"{root}/d", data)
        host = f"{options['host']}" if protocol == "sftp" else ""
        ref = fsfast.ReferenceFileSystem(_refs(f"{protocol}://{host}{root}/d"), fs=fs)
        keys = [str(i) for i in range(COUNT)]
        fs.reset_stats()
        got = ref.cat_ranges(keys, None, None)
        requests = fs.stats()["requests"]
        assert b"".join(got) == data
        assert fs.stats()["source"] == "wire"
        suffix = "1000_adjacent" if protocol == "s3" else "sftp"
        ledger.gate(f"reference.cat_ranges.{suffix}.requests", requests)
    finally:
        fs.rm(root, recursive=True)


# spec: none
# The resource ledger: zarr asks for a chunk at a time.
def test_zarr_loading_compressed_chunks():
    zarr = pytest.importorskip("zarr", minversion="3")
    raw = [bytes([i]) * 4000 for i in range(100)]
    blobs = [zlib.compress(chunk) for chunk in raw]
    meta = {
        "zarr_format": 2,
        "shape": [400_000],
        "chunks": [4000],
        "dtype": "|u1",
        "compressor": {"id": "zlib", "level": 6},
        "filters": None,
        "fill_value": 0,
        "order": "C",
    }
    refs = {".zgroup": json.dumps({"zarr_format": 2}), "a/.zarray": json.dumps(meta)}
    offset = 0
    for i, blob in enumerate(blobs):
        refs[f"a/{i}"] = ["counting://d", offset, len(blob)]
        offset += len(blob)
    fs = _Counting({"counting://d": b"".join(blobs)}, asynchronous=True)
    ref = fsfast.ReferenceFileSystem(refs, fs=fs, asynchronous=True)
    store = zarr.storage.FsspecStore(ref, read_only=True, path="")
    values = zarr.open_group(store, mode="r", zarr_format=2)["a"][:]
    assert bytes(values) == b"".join(raw)
    ledger.gate("reference.zarr.load_100_compressed_chunks.requests", fs.requests)


# spec: none
# The resource ledger: a partition is read once for all the lookups in it.
def test_lookups_in_one_parquet_partition(tmp_path):
    pytest.importorskip("pandas")
    if not any(map(importlib.util.find_spec, ("fastparquet", "pyarrow"))):
        pytest.skip("fastparquet or pyarrow")
    import pandas as pd

    count = 10_000
    zarray = {"shape": [count], "chunks": [1]}
    metadata = {"metadata": {"a/.zarray": zarray}, "record_size": count}
    (tmp_path / ".zmetadata").write_text(json.dumps(metadata))
    (tmp_path / "a").mkdir()
    pd.DataFrame(
        {"path": ["counting://d"] * count, "offset": range(count), "size": [1] * count}
    ).to_parquet(tmp_path / "a" / "refs.0.parq")

    class Store(LocalFileSystem):
        cachable = False
        reads = 0

        def cat_file(self, path, start=None, end=None, **kwargs):
            self.reads += 1
            return super().cat_file(path, start, end, **kwargs)

    keys = [f"a/{i}" for i in range(count)]

    def lookups(read):
        ref = fsfast.ReferenceFileSystem(
            str(tmp_path) + "/", fs=_Counting(), skip_instance_cache=True
        )
        ref.references["a/.zarray"]  # the set is open
        store = ref.references.fs = Store()
        read(ref)
        return store.reads

    async def together(ref):
        await asyncio.gather(*map(ref._cat_file, keys))

    for read in (
        lambda ref: [ref.cat_file(key) for key in keys],
        lambda ref: ref.cat_ranges(keys, None, None),
        lambda ref: asyncio.run(together(ref)),
    ):
        requests = lookups(read)
        ledger.gate("reference.parquet.lookup_10k_same_partition.requests", requests)
