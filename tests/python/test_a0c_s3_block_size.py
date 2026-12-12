"""Autotuner phase A0c: the Python S3 class default ``default_block_size``
is 32 MiB (s3fs and fsfast before A0c: 50 MiB); docs/autotune/a0c.md.

Owner decision 12 (docs/PLAN.md §13): a default size may change, but
explicit user values never do. These tests pin both halves: what a user who
sets nothing now gets, and that every explicit spelling (filesystem option,
``open()`` argument, ``cache_options``) still wins and is reported as the
user's.
"""

from __future__ import annotations

import os
import uuid

import fsfast
import knob_probe
import pytest
from wirecapture import RecordingProxy

MiB = 2**20


def _s3(**kw):
    return fsfast.S3FileSystem(
        key="k",
        secret="s",
        endpoint_url="http://127.0.0.1:9",
        skip_instance_cache=True,
        **kw,
    )


def _call(fs, mode="rb", **kw):
    spy = knob_probe.Spy(fs._rfs)
    fs._rfs = spy
    try:
        with pytest.raises(knob_probe._Stop):
            fs.open("b/k", mode, **kw)
    finally:
        fs._rfs = spy._real
    return spy.calls[-1][2]


def test_class_default_is_32mib():
    assert fsfast.S3FileSystem.default_block_size == 32 * MiB
    fs = _s3()
    assert fs.default_block_size == 32 * MiB
    for mode in ("rb", "wb"):
        kw = _call(fs, mode)
        assert kw["block_size"] is None, kw
        assert kw["defaults"]["block_size"] == 32 * MiB, kw
    # Not supplied by the user: the backend reports its knobs as defaults.
    # ``part_size`` is the backend's own part size (16 MiB), used by
    # ``put``/``put_file``/``pipe_file``; ``open('wb')`` parts are the Python
    # class default above, forwarded per open, so the two differ on purpose;
    # the tuner reports that one as ``open_part_size`` (tests below).
    knobs = fs.rust.stats()["tuner"]["knobs"]
    assert knobs["part_size"]["source"] == "default", knobs["part_size"]
    assert knobs["part_size"]["value"] == 16 * MiB, knobs["part_size"]


@pytest.mark.parametrize("size", [50 * MiB, 32 * MiB, 8 * MiB])
def test_explicit_filesystem_default_block_size_wins_and_is_user_pinned(size):
    """``S3FileSystem(default_block_size=...)`` is the user's value, also when
    it equals the new class default (32 MiB) or the old one (50 MiB)."""
    fs = _s3(default_block_size=size)
    assert fs.default_block_size == size
    for mode in ("rb", "wb"):
        kw = _call(fs, mode)
        assert kw["block_size"] is None, kw
        assert kw["defaults"]["block_size"] == size, kw
    knobs = fs.rust.stats()["tuner"]["knobs"]
    assert knobs["part_size"] == {
        **knobs["part_size"],
        "value": size,
        "source": "user-pinned",
    }


def test_explicit_filesystem_default_block_size_is_reported_instance_on_open(tmp_path):
    """Per-open provenance (``f._option_sources``): a filesystem-level size
    the user gave is ``instance`` even when equal to the class default."""
    from fsfast._file import FsfastFile

    seen = {}

    class Probe(FsfastFile):
        def __init__(self, *a, **kw):
            seen.update(kw)
            raise knob_probe._Stop

    import fsfast._file as file_mod

    real = file_mod.FsfastFile
    file_mod.FsfastFile = Probe
    try:
        for size, expect in (
            (None, frozenset()),
            (32 * MiB, frozenset({"block_size"})),
            (50 * MiB, frozenset({"block_size"})),
        ):
            fs = _s3() if size is None else _s3(default_block_size=size)
            seen.clear()
            with pytest.raises(knob_probe._Stop):
                fs.open("b/k", "wb")
            assert seen["instance_defaults"] == expect, (size, seen)
            assert seen["default_block_size"] == (size or 32 * MiB)
    finally:
        file_mod.FsfastFile = real


def test_zero_default_block_size_means_not_given():
    """``default_block_size=0`` is "not given" in s3fs (``x or class
    default``); Python and the backend must agree that it is no user pin."""
    fs = _s3(default_block_size=0)
    assert fs.default_block_size == 32 * MiB
    knobs = fs.rust.stats()["tuner"]["knobs"]
    assert knobs["part_size"]["source"] == "default", knobs["part_size"]
    assert knobs["part_size"]["value"] == 16 * MiB, knobs["part_size"]
    kw = _call(fs, "wb")
    assert kw["block_size"] is None and kw["defaults"]["block_size"] == 32 * MiB


def test_explicit_open_block_size_wins():
    fs = _s3()
    for mode in ("rb", "wb"):
        kw = _call(fs, mode, block_size=50 * MiB)
        assert kw["block_size"] == 50 * MiB, kw
        assert kw["defaults"]["block_size"] is None, kw


def test_explicit_cache_options_win_unchanged():
    fs = _s3()
    kw = _call(
        fs,
        "rb",
        cache_type="blockcache",
        cache_options={"request_size": 16 * MiB, "maxblocks": 3},
    )
    assert kw["cache_type"] == "blockcache"
    assert kw["request_size"] == 16 * MiB, kw
    assert kw["max_blocks"] == 3, kw
    assert (
        kw["defaults"]["request_size"] is None and kw["defaults"]["max_blocks"] is None
    ), kw
    # The blocks themselves are the new class default (32 MiB), as a
    # default, not a pin.
    assert kw["block_size"] is None and kw["defaults"]["block_size"] == 32 * MiB, kw


def test_class_attribute_assignment_still_applies():
    """s3fs's documented way to change the default for later instances."""
    old = fsfast.S3FileSystem.default_block_size
    try:
        fsfast.S3FileSystem.default_block_size = 64 * MiB
        fs = _s3()
        assert fs.default_block_size == 64 * MiB
        assert _call(fs, "wb")["defaults"]["block_size"] == 64 * MiB
    finally:
        fsfast.S3FileSystem.default_block_size = old


def test_class_attribute_change_only_affects_later_instances():
    """The rest of s3fs's ``test_change_defaults_only_subsequent`` (xfail in
    the compliance run only because it asserts the literal 50 MiB):
    existing instances, defaulted or explicit, keep their size when the
    class attribute changes; new instances take the new class value."""
    old = fsfast.S3FileSystem.default_block_size
    try:
        defaulted = _s3()
        explicit = _s3(default_block_size=64 * MiB)
        assert defaulted.default_block_size == 32 * MiB
        assert explicit.default_block_size == 64 * MiB
        fsfast.S3FileSystem.default_block_size = 1024 * MiB
        assert defaulted.default_block_size == 32 * MiB
        assert explicit.default_block_size == 64 * MiB
        assert _call(defaulted, "wb")["defaults"]["block_size"] == 32 * MiB
        assert _call(explicit, "wb")["defaults"]["block_size"] == 64 * MiB
        fresh = _s3()
        assert fresh.default_block_size == 1024 * MiB
        assert _call(fresh, "wb")["defaults"]["block_size"] == 1024 * MiB
    finally:
        fsfast.S3FileSystem.default_block_size = old


def _live_fs(endpoint, **kw):
    return fsfast.S3FileSystem(
        key=os.environ["FSFAST_TEST_S3_KEY"],
        secret=os.environ["FSFAST_TEST_S3_SECRET"],
        endpoint_url=endpoint,
        skip_instance_cache=True,
        **kw,
    )


def test_upload_parts_on_the_wire():
    """A default ``open('wb')`` uploads 32 MiB parts; an explicit 50 MiB
    (filesystem option or ``open()`` argument) still uploads 50 MiB parts."""
    endpoint = os.environ.get("FSFAST_TEST_S3_ENDPOINT")
    if not endpoint:
        pytest.skip("FSFAST_TEST_S3_ENDPOINT not set")
    size = 72 * MiB
    chunk = bytes(range(256)) * (MiB // 256)
    with RecordingProxy(endpoint) as proxy:
        fs = _live_fs(proxy.url)
        bucket = "fsfast-a0c-" + uuid.uuid4().hex[:12]
        fs.mkdir(bucket)
        try:
            cases = (
                (fs, {}, [8 * MiB, 32 * MiB, 32 * MiB]),
                (
                    _live_fs(proxy.url, default_block_size=50 * MiB),
                    {},
                    [22 * MiB, 50 * MiB],
                ),
                (fs, {"block_size": 50 * MiB}, [22 * MiB, 50 * MiB]),
            )
            for i, (f_s, kw, want) in enumerate(cases):
                proxy.take()
                with f_s.open(f"{bucket}/o{i}", "wb", **kw) as f:
                    for _ in range(size // MiB):
                        f.write(chunk)
                parts = sorted(
                    r.body for r in proxy.take() if r.method == "PUT" and r.body
                )
                assert parts == want, (kw, parts)
                assert f_s.size(f"{bucket}/o{i}") == size
        finally:
            fs.rm(bucket, recursive=True)


def test_put_and_pipe_parts_per_restore_option():
    """What each "restore 50 MiB" spelling in CHANGELOG.md does to batch
    uploads. ``put_file``/``pipe_file`` use the backend's own part size
    (16 MiB), which A0c did not change. The constructor option
    ``default_block_size`` is also forwarded to the backend, where it sizes
    those parts too and pins ``part_size``; the class attribute is not."""
    endpoint = os.environ.get("FSFAST_TEST_S3_ENDPOINT")
    if not endpoint:
        pytest.skip("FSFAST_TEST_S3_ENDPOINT not set")
    size = 60 * MiB
    data = bytes(range(256)) * (size // 256)
    old = fsfast.S3FileSystem.default_block_size
    with RecordingProxy(endpoint) as proxy:
        fs = _live_fs(proxy.url)
        bucket = "fsfast-a0c-pp-" + uuid.uuid4().hex[:10]
        fs.mkdir(bucket)
        try:
            explicit = _live_fs(proxy.url, default_block_size=50 * MiB)
            fsfast.S3FileSystem.default_block_size = 50 * MiB
            try:
                class_attr = _live_fs(proxy.url)
            finally:
                fsfast.S3FileSystem.default_block_size = old
            cases = (
                ("default", fs, [12 * MiB, 16 * MiB, 16 * MiB, 16 * MiB]),
                ("constructor", explicit, [10 * MiB, 50 * MiB]),
                (
                    "class attribute",
                    class_attr,
                    [12 * MiB, 16 * MiB, 16 * MiB, 16 * MiB],
                ),
            )
            src = os.path.join(
                os.environ.get("TMPDIR", "/tmp"), "fsfast-a0c-" + uuid.uuid4().hex[:8]
            )
            with open(src, "wb") as fh:
                fh.write(data)
            try:
                for label, f_s, want in cases:
                    for op in ("put_file", "pipe_file"):
                        proxy.take()
                        target = f"{bucket}/{label.replace(' ', '_')}-{op}"
                        if op == "put_file":
                            f_s.put_file(src, target)
                        else:
                            f_s.pipe_file(target, data)
                        parts = sorted(
                            r.body for r in proxy.take() if r.method == "PUT" and r.body
                        )
                        assert parts == want, (label, op, parts)
                        assert f_s.size(target) == size
                knobs = explicit.rust.stats()["tuner"]["knobs"]
                assert knobs["part_size"]["source"] == "user-pinned"
                knobs = class_attr.rust.stats()["tuner"]["knobs"]
                assert knobs["part_size"]["source"] == "default"
            finally:
                os.unlink(src)
        finally:
            fs.rm(bucket, recursive=True)


# ---------------------------------------------------------------------------
# The tuner report names the ``open('wb')`` part size (open item of A0c,
# docs/autotune/a0-status.md): ``knobs["part_size"]`` is the backend's
# put/pipe part size; ``knobs["open_part_size"]`` is the part size a
# default ``open('wb')`` uploads (the Python class default forwarded per
# open). Report only: no effective value changes.


def _open_part_size(fs):
    return fs.rust.stats()["tuner"]["knobs"].get("open_part_size")


def _fixed(value, default, source):
    return {
        "value": value,
        "default": default,
        "source": source,
        "lo": value,
        "hi": value,
        "last_change": None,
        "reason": None,
    }


def test_default_open_part_size_is_reported():
    fs = _s3()
    assert _open_part_size(fs) == _fixed(32 * MiB, 32 * MiB, "default")
    # What open('wb') actually forwards, as a default (not a pin).
    kw = _call(fs, "wb")
    assert kw["block_size"] is None and kw["defaults"]["block_size"] == 32 * MiB
    # The put/pipe part size is a separate knob and keeps its meaning.
    knobs = fs.rust.stats()["tuner"]["knobs"]
    assert knobs["part_size"]["value"] == 16 * MiB
    assert knobs["part_size"]["source"] == "default"
    # Through the fsspec-level method as well.
    assert fs.stats()["tuner"]["knobs"]["open_part_size"]["value"] == 32 * MiB


@pytest.mark.parametrize("size", [50 * MiB, 32 * MiB, 8 * MiB])
def test_constructor_default_block_size_pins_open_part_size(size):
    fs = _s3(default_block_size=size)
    assert _open_part_size(fs) == _fixed(size, 32 * MiB, "user-pinned")
    assert _call(fs, "wb")["defaults"]["block_size"] == size


def test_zero_default_block_size_reports_default_open_part_size():
    assert _open_part_size(_s3(default_block_size=0)) == _fixed(32 * MiB, 32 * MiB, "default")


def test_class_attribute_sets_the_open_part_size_default():
    old = fsfast.S3FileSystem.default_block_size
    try:
        fsfast.S3FileSystem.default_block_size = 64 * MiB
        fs = _s3()
    finally:
        fsfast.S3FileSystem.default_block_size = old
    assert _open_part_size(fs) == _fixed(64 * MiB, 64 * MiB, "default")
    # A later change of the class attribute leaves existing instances (and
    # their report) alone, as s3fs's ``test_change_defaults_only_subsequent``.
    fs2 = _s3()
    fsfast.S3FileSystem.default_block_size = 1024 * MiB
    try:
        assert _open_part_size(fs2) == _fixed(32 * MiB, 32 * MiB, "default")
        assert fs2.stats()["tuner"]["knobs"]["open_part_size"]["source"] == "default"
    finally:
        fsfast.S3FileSystem.default_block_size = old


def test_instance_attribute_assignment_is_reported():
    fs = _s3()
    fs.default_block_size = 8 * MiB
    # ``fs.stats()`` and every ``open()`` bring the report up to date.
    assert fs.stats()["tuner"]["knobs"]["open_part_size"] == _fixed(8 * MiB, 32 * MiB, "user-pinned")
    fs.default_block_size = 32 * MiB
    assert _call(fs, "wb")["defaults"]["block_size"] == 32 * MiB
    assert _open_part_size(fs) == _fixed(32 * MiB, 32 * MiB, "default")


def test_open_write_sources_are_counted():
    """Per-open provenance of the write part size (``tuner.opens``), next to
    the read knobs that A0b counts."""
    fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
    with fs.open("/w/a", "wb") as f:
        f.write(b"x")
    assert fs.rust.stats()["tuner"]["opens"]["open_part_size"] == {"default": 1}
    with fs.open("/w/b", "wb", block_size=8 * MiB) as f:
        f.write(b"x")
    assert fs.rust.stats()["tuner"]["opens"]["open_part_size"] == {
        "default": 1,
        "user-pinned": 1,
    }
    # Backends without a forwarded per-open default report no fs-level knob.
    assert "open_part_size" not in fs.rust.stats()["tuner"]["knobs"]


def test_gcs_and_azure_open_part_size_is_their_upload_knob():
    """The check for the analogous classes: GCS forwards its class default
    (16 MiB) per open and the backend's ``upload_chunk_size`` is the same
    value from the same constructor option; Azure forwards nothing unless
    ``blocksize`` is given, and then the backend reports that value. Neither
    has the S3 mismatch, so neither reports ``open_part_size``."""
    gcs = fsfast.GCSFileSystem(
        endpoint_url="http://127.0.0.1:9", token="anon", project="p", skip_instance_cache=True
    )
    knobs = gcs.rust.stats()["tuner"]["knobs"]
    assert "open_part_size" not in knobs
    assert knobs["upload_chunk_size"]["value"] == gcs.default_block_size == 16 * MiB
    key = "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw=="
    for kw, want in (({}, 8 * MiB), ({"blocksize": 4 * MiB}, 4 * MiB)):
        az = fsfast.AzureBlobFileSystem(
            account_name="devstoreaccount1", account_key=key, skip_instance_cache=True, **kw
        )
        knobs = az.rust.stats()["tuner"]["knobs"]
        assert "open_part_size" not in knobs
        assert knobs["upload_chunk_size"]["value"] == want
