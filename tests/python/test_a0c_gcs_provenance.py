"""GCS block-size provenance (found while verifying autotuner phase A0c).

An explicit ``GCSFileSystem(block_size=...)`` is the user's value even when
it equals gcsfs's class default (16 MiB): the backend reports it
``user-pinned``, so per-open provenance must report it ``instance`` too
(the F-a0-016 pattern, fixed for Azure in A0b and for S3 in A0c).
"""

from __future__ import annotations

import fsfast
import knob_probe
import pytest

MiB = 2**20


def _gcs(**kw):
    return fsfast.GCSFileSystem(
        endpoint_url="http://127.0.0.1:9",
        token="anon",
        project="p",
        skip_instance_cache=True,
        **kw,
    )


@pytest.mark.parametrize("size", [None, 16 * MiB, 32 * MiB])
def test_explicit_block_size_reported_instance(size):
    import fsfast._file as file_mod
    from fsfast._file import FsfastFile

    seen = {}

    class Probe(FsfastFile):
        def __init__(self, *a, **kw):
            seen.update(kw)
            raise knob_probe._Stop

    fs = _gcs() if size is None else _gcs(block_size=size)
    real = file_mod.FsfastFile
    file_mod.FsfastFile = Probe
    try:
        with pytest.raises(knob_probe._Stop):
            fs.open("b/k", "wb")
    finally:
        file_mod.FsfastFile = real
    expect = frozenset() if size is None else frozenset({"block_size"})
    assert seen["instance_defaults"] == expect, (size, seen)
    assert seen["default_block_size"] == (size or 16 * MiB)
    knob = fs.rust.stats()["tuner"]["knobs"]["upload_chunk_size"]
    assert knob["source"] == ("default" if size is None else "user-pinned"), knob
