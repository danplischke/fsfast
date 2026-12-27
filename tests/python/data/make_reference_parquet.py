"""Writes the Parquet reference sets of ``reference_parquet/`` that
test_reference_parquet.py reads: the same references written by fsspec (with
each engine), by kerchunk and by VirtualiZarr.

    python tests/python/data/make_reference_parquet.py

Needs pandas, pyarrow, fastparquet, kerchunk, virtualizarr, arro3-io and zarr.
The references name files of an ``s3://fixtures`` bucket that does not exist:
the test serves ``contents(url)`` for them.
"""

from __future__ import annotations

import base64
import hashlib
import json
import shutil
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent / "reference_parquet"
RECORD_SIZE = 5
#: A file's paths are stored once if there are more references than this per path.
CATEGORICAL_THRESHOLD = 2

SHARED = "s3://fixtures/shared.bin"


def contents(url: str) -> bytes:
    """What the file named ``url`` holds."""
    return hashlib.sha256(url.encode()).digest() * 4


def array(shape: list[int], chunks: list[int]) -> dict:
    return {
        "chunks": chunks,
        "compressor": None,
        "dtype": "|u1",
        "fill_value": 0,
        "filters": None,
        "order": "C",
        "shape": shape,
        "zarr_format": 2,
    }


METADATA = {
    ".zgroup": {"zarr_format": 2},
    # One dimension, five partitions; the third holds nothing.
    "a/.zarray": array([22], [1]),
    "a/.zattrs": {"_ARRAY_DIMENSIONS": ["x"]},
    "g/.zgroup": {"zarr_format": 2},
    # Two dimensions, a grid of 2 by 4, and one path repeated (categorical).
    "g/b/.zarray": array([4, 8], [2, 2]),
    "g/b/.zattrs": {"_ARRAY_DIMENSIONS": ["y", "z"]},
    # Every path different (a plain column).
    "c/.zarray": array([4], [1]),
    "c/.zattrs": {"_ARRAY_DIMENSIONS": ["w"]},
}


def references(whole_files: bool) -> dict:
    """``key -> bytes or [url, offset, size] or [url]``; absent keys are missing
    chunks."""
    refs: dict = {}
    for i in (0, 1, 3, 4, 5, 7, 8, 9, 15, 17, 20, 21):
        refs[f"a/{i}"] = [SHARED, i, 1]
    refs["a/1"] = b"\x07"
    refs["a/16"] = b"\x00"
    if whole_files:
        refs["a/4"] = ["s3://fixtures/whole.bin"]
    for y in range(2):
        for z in range(4):
            if (y, z) != (1, 1):
                refs[f"g/b/{y}.{z}"] = [SHARED, 8 * y + 2 * z, 4]
    refs["g/b/0.2"] = b"abcd"
    for i in (0, 1, 3):
        refs[f"c/{i}"] = [f"s3://fixtures/part-{i}.bin", i, 1]
    return refs


def read(ref) -> bytes:
    if isinstance(ref, bytes):
        return ref
    data = contents(ref[0])
    return data[ref[1] : ref[1] + ref[2]] if len(ref) == 3 else data


def encoded(ref):
    """A reference as a JSON set writes it."""
    if isinstance(ref, bytes):
        return "base64:" + base64.b64encode(ref).decode()
    return ref


def by_fsspec(root: Path, engine: str) -> dict:
    from fsspec.implementations.reference import LazyReferenceMapper

    refs = references(whole_files=True)
    out = LazyReferenceMapper.create(
        str(root),
        record_size=RECORD_SIZE,
        categorical_threshold=CATEGORICAL_THRESHOLD,
        engine=engine,
    )
    for key, value in METADATA.items():
        out[key] = json.dumps(value).encode()
    for key, value in refs.items():
        out[key] = value
    out.flush()
    return refs


def by_kerchunk(root: Path) -> dict:
    from kerchunk.df import refs_to_dataframe

    refs = references(whole_files=True)
    everything = {k: json.dumps(v) for k, v in METADATA.items()}
    everything |= {k: encoded(v) for k, v in refs.items()}
    refs_to_dataframe(
        {"version": 1, "refs": everything},
        str(root),
        record_size=RECORD_SIZE,
        categorical_threshold=CATEGORICAL_THRESHOLD,
    )
    return refs


def by_virtualizarr(root: Path) -> dict:
    import xarray as xr
    from virtualizarr.manifests import ChunkManifest, ManifestArray
    from virtualizarr.manifests.utils import create_v3_array_metadata

    refs = references(whole_files=False)
    variables = {}
    for name in ("a", "g_b", "c"):
        key = name.replace("_", "/")
        zarray = METADATA[f"{key}/.zarray"]
        entries = {}
        for chunk, ref in refs.items():
            field, index = chunk.rsplit("/", 1)
            if field != key:
                continue
            if isinstance(ref, bytes):
                entries[index] = {
                    "path": "",
                    "offset": 0,
                    "length": len(ref),
                    "data": ref,
                }
            else:
                entries[index] = {"path": ref[0], "offset": ref[1], "length": ref[2]}
        shape, chunks = zarray["shape"], zarray["chunks"]
        grid = tuple(-(-s // c) for s, c in zip(shape, chunks))
        dims = METADATA[f"{key}/.zattrs"]["_ARRAY_DIMENSIONS"]
        metadata = create_v3_array_metadata(
            shape=tuple(shape),
            chunk_shape=tuple(chunks),
            data_type=np.dtype("uint8"),
            fill_value=0,
            dimension_names=tuple(dims),
        )
        variables[name] = (
            dims,
            ManifestArray(metadata, ChunkManifest(entries, shape=grid)),
        )
    for name, variable in variables.items():
        # One dataset each: names with "/" are groups, which a dataset has not.
        key = name.replace("_", "/")
        xr.Dataset({name: variable}).vz.to_kerchunk(
            str(root / name),
            format="parquet",
            record_size=RECORD_SIZE,
            categorical_threshold=CATEGORICAL_THRESHOLD,
        )
        (root / key).mkdir(parents=True, exist_ok=True)
        for part in (root / name / name).iterdir():
            part.rename(root / key / part.name)
        written = json.loads((root / name / ".zmetadata").read_text())["metadata"]
        if name != key:
            shutil.rmtree(root / name)
        else:
            (root / name / ".zmetadata").unlink()
            (root / name / ".zgroup").unlink(missing_ok=True)
        variables[name] = {
            k.replace(name, key, 1): v for k, v in written.items() if "/" in k
        }
    metadata = {".zgroup": METADATA[".zgroup"], "g/.zgroup": METADATA["g/.zgroup"]}
    for written in variables.values():
        metadata |= written
    (root / ".zmetadata").write_text(
        json.dumps(
            {"metadata": metadata, "record_size": RECORD_SIZE}, separators=(",", ":")
        )
    )
    return refs


def main() -> None:
    shutil.rmtree(HERE, ignore_errors=True)
    HERE.mkdir()
    writers = {
        "fsspec-fastparquet": lambda root: by_fsspec(root, "fastparquet"),
        "fsspec-pyarrow": lambda root: by_fsspec(root, "pyarrow"),
        "kerchunk": by_kerchunk,
        "virtualizarr": by_virtualizarr,
    }
    expected = {}
    for name, write in writers.items():
        refs = write(HERE / name)
        expected[name] = {
            key: base64.b64encode(read(ref)).decode() for key, ref in refs.items()
        }
    (HERE / "expected.json").write_text(json.dumps(expected, indent=1) + "\n")


if __name__ == "__main__":
    main()
