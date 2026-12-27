"""kerchunk's reading and writing after ``fsfast.install()``.

Needs kerchunk, zarr and numpy; the Parquet cases pandas, pyarrow or
fastparquet; the last one xarray. The inputs are Zarr version 2 reference sets
made here, one per file of raw little-endian integers, so no HDF5 or NetCDF
library is needed.

Not from a specification: the expectations are the arrays that went in, read
through reference sets as kerchunk's documentation describes its functions.
"""

from __future__ import annotations

import importlib.util
import json

import fsspec
import pytest
from fsspec.implementations.reference import LazyReferenceMapper
from fsspec.registry import _registry

import fsfast

np = pytest.importorskip("numpy")
zarr = pytest.importorskip("zarr")
pytest.importorskip("kerchunk")

from kerchunk.combine import MultiZarrToZarr  # noqa: E402
from kerchunk.utils import do_inline, rename_target, subchunk  # noqa: E402

ENGINES = [e for e in ("pyarrow", "fastparquet") if importlib.util.find_spec(e)]
PANDAS = pytest.mark.skipif(
    not (ENGINES and importlib.util.find_spec("pandas")),
    reason="needs pandas and pyarrow or fastparquet",
)
# kerchunk's ``refs_to_dataframe`` and fsspec's ``create`` take no engine.
FASTPARQUET = pytest.mark.skipif(
    "fastparquet" not in ENGINES, reason="fsspec's mapper writes with fastparquet"
)


@pytest.fixture(autouse=True)
def installed():
    """``install()`` for the test, and the registry as it was afterwards."""
    before = dict(_registry)
    previous = dict(fsfast._previous)
    fsfast.install()
    yield
    _registry.clear()
    _registry.update(before)
    fsfast._previous.clear()
    fsfast._previous.update(previous)


def data_of(i: int):
    """Two time steps of eight values, those of file ``i``."""
    return np.arange(16, dtype="<i4").reshape(2, 8) + 100 * i


def array_meta(shape, chunks, dims):
    zarray = {
        "shape": shape,
        "chunks": chunks,
        "dtype": "<i4",
        "compressor": None,
        "filters": None,
        "fill_value": None,
        "order": "C",
        "zarr_format": 2,
    }
    return json.dumps(zarray), json.dumps({"_ARRAY_DIMENSIONS": dims})


def inputs(tmp_path, count=3):
    """One reference set per file: ``v(time, x)``, a chunk per time step, and
    the coordinate ``time``."""
    sets = []
    for i in range(count):
        path = tmp_path / f"in{i}.bin"
        times = np.array([2 * i, 2 * i + 1], dtype="<i4")
        path.write_bytes(data_of(i).tobytes() + times.tobytes())
        url = path.as_uri()
        refs = {".zgroup": json.dumps({"zarr_format": 2})}
        refs["v/.zarray"], refs["v/.zattrs"] = array_meta([2, 8], [1, 8], ["time", "x"])
        refs["time/.zarray"], refs["time/.zattrs"] = array_meta([2], [2], ["time"])
        refs["v/0.0"], refs["v/1.0"] = [url, 0, 32], [url, 32, 32]
        refs["time/0"] = [url, 64, 8]
        sets.append({"version": 1, "refs": refs})
    return sets


def expected(count=3):
    return np.concatenate([data_of(i) for i in range(count)])


def combiner(sets, **kwargs):
    # Nothing is inlined, so that reading goes to the files.
    return MultiZarrToZarr(
        sets,
        concat_dims=["time"],
        remote_protocol="file",
        inline_threshold=0,
        **kwargs,
    )


def reference(fo, **kwargs):
    fs = fsspec.filesystem(
        "reference",
        fo=fo,
        remote_protocol="file",
        skip_instance_cache=True,
        **kwargs,
    )
    assert type(fs) is fsfast.ReferenceFileSystem
    return fs


def group_of(fo):
    """The set as a Zarr group, by the async path of the installed zarr."""
    if int(zarr.__version__.split(".")[0]) < 3:
        return zarr.open_group(reference(fo).get_mapper(), mode="r")
    store = zarr.storage.FsspecStore(
        reference(fo, asynchronous=True), read_only=True, path=""
    )
    return zarr.open_group(store, mode="r", zarr_format=2, use_consolidated=False)


def check(fo, count=3):
    group = group_of(fo)
    np.testing.assert_array_equal(group["v"][:], expected(count))
    np.testing.assert_array_equal(group["time"][:], np.arange(2 * count))


# spec: none
# kerchunk's MultiZarrToZarr, into a dict and saved as JSON.
def test_combine_into_json(tmp_path):
    out = combiner(inputs(tmp_path)).translate()
    check(out)
    saved = tmp_path / "combined.json"
    saved.write_text(json.dumps(out))
    check(str(saved))
    # From the locations of the inputs too.
    paths = []
    for i, one in enumerate(inputs(tmp_path)):
        paths.append(str(tmp_path / f"in{i}.json"))
        (tmp_path / f"in{i}.json").write_text(json.dumps(one))
    check(combiner(paths).translate())


@PANDAS
@pytest.mark.parametrize("record_size", [4, 10_000])
# spec: none
# kerchunk's ``out=``: our mapper is filled and flushed.
def test_combine_into_our_mapper(tmp_path, record_size):
    root = str(tmp_path / "out.parq")
    out = fsfast.LazyReferenceMapper.create(root, record_size=record_size)
    got = combiner(inputs(tmp_path), out=out).translate()
    assert got is out
    check(root)
    check(fsfast.LazyReferenceMapper(root))
    assert isinstance(reference(root).references, fsfast.LazyReferenceMapper)


@PANDAS
@FASTPARQUET
# spec: none
# fsspec's mapper, which kerchunk's documentation uses, is still read.
def test_combine_into_fsspecs_mapper(tmp_path):
    root = str(tmp_path / "out.parq")
    out = LazyReferenceMapper.create(root, record_size=4)
    combiner(inputs(tmp_path), out=out).translate()
    check(root)
    ref = reference(out)
    assert ref.references is out


# spec: none
# kerchunk's ``append`` to a combined dict.
def test_append_to_json(tmp_path):
    pytest.importorskip("xarray")  # ``append`` reads the original with it
    sets = inputs(tmp_path)
    first = combiner(sets[:2]).translate()
    out = MultiZarrToZarr.append(
        sets[2:],
        original_refs=first,
        concat_dims=["time"],
        remote_protocol="file",
        inline_threshold=0,
    ).translate()
    check(out)


@PANDAS
@pytest.mark.parametrize("record_size", [3, 10_000])
# spec: none
# kerchunk's ``append`` to a Parquet set, the original being our mapper.
def test_append_to_our_mapper(tmp_path, record_size):
    pytest.importorskip("xarray")
    sets = inputs(tmp_path)
    root = str(tmp_path / "out.parq")
    out = fsfast.LazyReferenceMapper.create(root, record_size=record_size)
    combiner(sets[:2], out=out).translate()
    check(root, count=2)
    MultiZarrToZarr.append(
        sets[2:],
        original_refs=fsfast.LazyReferenceMapper(root),
        concat_dims=["time"],
        remote_protocol="file",
        inline_threshold=0,
    ).translate()
    check(root)


# spec: none
# kerchunk's ``do_inline``: small chunks become their values.
def test_do_inline(tmp_path):
    out = combiner(inputs(tmp_path)).translate()
    assert isinstance(out["refs"]["v/0.0"], list)
    inlined = do_inline(out, threshold=40, remote_protocol="file")
    refs = inlined.get("refs", inlined)
    assert not isinstance(refs["v/0.0"], list)
    for i in range(3):
        (tmp_path / f"in{i}.bin").unlink()
    check(inlined)


# spec: none
# kerchunk's ``subchunk``: an uncompressed chunk in two ranges.
def test_subchunk(tmp_path):
    out = combiner(inputs(tmp_path)).translate()
    split = subchunk(out, "v", 2)
    group = group_of(split)
    assert group["v"].chunks == (1, 4)
    check(split)


# spec: none
# kerchunk's ``rename_target``: the targets have moved.
def test_rename_target(tmp_path):
    out = combiner(inputs(tmp_path)).translate()
    renames = {}
    (tmp_path / "moved").mkdir()
    for i in range(3):
        old = tmp_path / f"in{i}.bin"
        new = tmp_path / "moved" / old.name
        renames[old.as_uri()] = new.as_uri()
        old.rename(new)
    check(rename_target(out, renames))


@PANDAS
@FASTPARQUET
@pytest.mark.parametrize("record_size", [4, 100_000])
# spec: none
# kerchunk's ``refs_to_dataframe``. It makes fsspec's own mapper.
def test_refs_to_dataframe(tmp_path, record_size):
    from kerchunk.df import refs_to_dataframe

    saved = tmp_path / "combined.json"
    saved.write_text(json.dumps(combiner(inputs(tmp_path)).translate()))
    root = str(tmp_path / "out.parq")
    refs_to_dataframe(str(saved), root, record_size=record_size)
    check(root)


@PANDAS
@pytest.mark.parametrize("engine", ENGINES)
# spec: none
# The same conversion with our mapper, which needs one engine only.
def test_a_json_set_into_our_mapper(tmp_path, engine):
    refs = combiner(inputs(tmp_path)).translate()["refs"]
    root = str(tmp_path / "out.parq")
    out = fsfast.LazyReferenceMapper.create(root, record_size=4, engine=engine)
    for key in sorted(refs):
        out[key] = refs[key]
    out.flush()
    check(root)


@PANDAS
# spec: none
# xarray opens what kerchunk made, by its own ``reference`` engine path.
def test_xarray(tmp_path):
    xr = pytest.importorskip("xarray")
    if int(zarr.__version__.split(".")[0]) < 3:
        pytest.skip("this xarray call needs zarr 3")
    sets = inputs(tmp_path)
    root = str(tmp_path / "out.parq")
    combiner(sets, out=fsfast.LazyReferenceMapper.create(root)).translate()
    for fo in (combiner(sets).translate(), root):
        ds = xr.open_dataset(
            "reference://",
            engine="zarr",
            backend_kwargs={"consolidated": False, "zarr_format": 2},
            storage_options={"fo": fo, "remote_protocol": "file"},
            decode_cf=False,
            chunks=None,
        )
        np.testing.assert_array_equal(ds["v"].values, expected())
        np.testing.assert_array_equal(ds["time"].values, np.arange(6))
