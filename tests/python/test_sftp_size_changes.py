"""SFTP files whose size is not what STAT said at open.

fsspec's ``SFTPFileSystem.open`` returns a paramiko ``SFTPFile``, which reads
until the server reports EOF: files that report size 0 (``/proc``), grew or
shrank since open read correctly. These are differential tests of
``fsfast.SFTPFileSystem`` against that reference, in every cache type, plus
direct checks of ``readinto``.

Needs ``FSFAST_TEST_SFTP_HOST``/``_PORT``/``_USER``/``_PASSWORD`` (the test
sshd runs on this machine, so its ``/proc`` is ours).
"""

from __future__ import annotations

import os
import uuid

import pytest

import fsfast

pytest.importorskip("paramiko")
from fsspec.implementations.sftp import SFTPFileSystem as RefSFTP  # noqa: E402

HOST = os.environ.get("FSFAST_TEST_SFTP_HOST")
pytestmark = pytest.mark.skipif(not HOST, reason="FSFAST_TEST_SFTP_HOST not set")

CACHE_TYPES = ["readahead", "none", "all", "blockcache", "bytes", "first", "mmap"]


def _opts() -> dict:
    return {
        "host": HOST,
        "port": int(os.environ.get("FSFAST_TEST_SFTP_PORT", "22")),
        "username": os.environ["FSFAST_TEST_SFTP_USER"],
        "password": os.environ["FSFAST_TEST_SFTP_PASSWORD"],
    }


def _data(seed: int, n: int) -> bytes:
    out = bytearray()
    x = seed
    while len(out) < n:
        x = (x * 6364136223846793005 + 1442695040888963407) % (1 << 64)
        out += x.to_bytes(8, "little")
    return bytes(out[:n])


@pytest.fixture(scope="module")
def fss():
    ref = RefSFTP(skip_instance_cache=True, **_opts())
    fast = fsfast.SFTPFileSystem(skip_instance_cache=True, **_opts())
    root = f"{ref.ftp.normalize('.')}/{'fsfast-size-' + uuid.uuid4().hex[:8]}"
    ref.mkdir(root)
    yield ref, fast, root
    ref.rm(root, recursive=True)


def _scenario(fss, name, initial, steps, cache_type=None):
    """Run ``steps`` on a file object of each implementation.

    ``initial`` is the file's content at open; each step is ``("mutate",
    bytes)`` (replace the file's content through the reference) or a method
    call ``(name, *args)`` on the file object whose result is recorded.
    """
    ref, fast, root = fss
    outs = []
    for fs in (ref, fast):
        path = f"{root}/{name}"
        ref.pipe_file(path, initial)
        kw = {} if cache_type is None or fs is ref else {"cache_type": cache_type}
        res = []
        with fs.open(path, "rb", **kw) as f:
            for step in steps:
                if step[0] == "mutate":
                    ref.pipe_file(path, step[1])
                    res.append(None)
                elif step[0] == "seek":
                    # paramiko's seek returns None, io's the position.
                    f.seek(*step[1:])
                    res.append(None)
                elif step[0] == "iter":
                    res.append(list(f))
                else:
                    try:
                        res.append(getattr(f, step[0])(*step[1:]))
                    except Exception as e:  # noqa: BLE001
                        res.append(("error", type(e).__name__))
        outs.append(res)
    assert outs[1] == outs[0], f"{name} [{cache_type}]: fsfast {outs[1]!r} != reference {outs[0]!r}"
    return outs[0]


@pytest.mark.parametrize("cache_type", CACHE_TYPES)
def test_shrunk_before_first_read(fss, cache_type):
    """The reported failure: size 1000 at open, 10 bytes when read."""
    big, small = _data(1, 1000), _data(2, 10)
    res = _scenario(
        fss, "shrink1", big, [("mutate", small), ("read", 1000), ("read",), ("tell",)], cache_type
    )
    assert res == [None, small, b"", 10]
    res = _scenario(fss, "shrink2", big, [("mutate", small), ("read",), ("read", 5)], cache_type)
    assert res == [None, small, b""]
    res = _scenario(
        fss, "shrink3", big, [("mutate", small), ("readline",), ("readline",)], cache_type
    )
    assert res == [None, small, b""]
    res = _scenario(fss, "shrink4", big, [("mutate", b""), ("read", 100), ("read",)], cache_type)
    assert res == [None, b"", b""]


@pytest.mark.parametrize("cache_type", CACHE_TYPES)
def test_grown_before_first_read(fss, cache_type):
    small, big = _data(3, 10), _data(4, 300_000)
    res = _scenario(fss, "grow1", small, [("mutate", big), ("read", 100), ("read",)], cache_type)
    assert res == [None, big[:100], big[100:]]
    res = _scenario(fss, "grow2", small, [("mutate", big), ("read",), ("read",)], cache_type)
    assert res == [None, big, b""]
    lines = b"one\ntwo\nthree\n" * 2000
    res = _scenario(
        fss, "grow3", b"x\n", [("mutate", lines), ("readline",), ("iter",)], cache_type
    )
    assert res[1] == b"one\n"
    assert b"".join(res[2]) == lines[4:]


@pytest.mark.parametrize("cache_type", CACHE_TYPES)
def test_changes_after_reading_to_eof(fss, cache_type):
    first, grown, shrunk = _data(5, 2000), _data(6, 6000), _data(7, 500)
    res = _scenario(
        fss,
        "eof1",
        first,
        [
            ("read",),
            ("mutate", grown),
            ("read",),
            ("read",),
            ("seek", 0),
            ("read",),
            ("mutate", shrunk),
            ("read",),
            ("seek", 0),
            ("read", 10_000),
            ("seek", -100, 2),
            ("read",),
        ],
        cache_type,
    )
    assert res == [first, None, grown[2000:], b"", None, grown, None, b"", None, shrunk, None, shrunk[400:]]


def test_proc_files_read_to_eof(fss):
    """``/proc/version`` stats as size 0 and holds ~100 bytes."""
    ref, fast, _ = fss
    expected = ref.cat_file("/proc/version")
    assert expected
    for cache_type in CACHE_TYPES:
        for step_list in (
            [("read",), ("read",)],
            [("read", 10), ("read", 5), ("read",)],
            [("read", 100_000), ("read", 5)],
            [("readline",), ("readline",)],
            [("iter",)],
            [("read", 3), ("seek", 0), ("read",)],
        ):
            outs = []
            for fs in (ref, fast):
                kw = {} if fs is ref else {"cache_type": cache_type}
                with fs.open("/proc/version", "rb", **kw) as f:
                    r = []
                    for step in step_list:
                        if step[0] == "seek":
                            f.seek(*step[1:])
                            r.append(None)
                        else:
                            r.append(
                                list(f) if step[0] == "iter" else getattr(f, step[0])(*step[1:])
                            )
                outs.append(r)
            assert outs[1] == outs[0], f"{step_list} [{cache_type}]: {outs[1]!r} != {outs[0]!r}"
    with fast.open("/proc/version", "rb") as f:
        assert f.read() == expected
    with fast.open("/proc/version", "rb") as f:
        assert fast.cat_file("/proc/version") == expected
        assert f.read() == expected


def test_readinto_follows_size_changes(fss):
    ref, fast, root = fss
    path = f"{root}/readinto"
    first, small, big = _data(8, 1000), _data(9, 10), _data(10, 5000)
    ref.pipe_file(path, first)
    with fast.open(path, "rb") as f:
        ref.pipe_file(path, small)
        buf = bytearray(1000)
        assert f.readinto(buf) == 10
        assert bytes(buf[:10]) == small
        assert f.readinto(buf) == 0
        ref.pipe_file(path, big)
        n = f.readinto(buf)
        assert n == 1000 and bytes(buf) == big[10:1010]
        f.seek(0)
        buf = bytearray(10_000)
        assert f.readinto(buf) == 5000
        assert bytes(buf[:5000]) == big
    with fast.open("/proc/version", "rb") as f:
        buf = bytearray(100_000)
        n = f.readinto(buf)
        assert bytes(buf[:n]) == ref.cat_file("/proc/version")


def test_read_ranges_on_a_changed_file(fss):
    ref, fast, root = fss
    path = f"{root}/ranges"
    first, big, small = _data(11, 1000), _data(12, 400_000), _data(13, 100)
    ref.pipe_file(path, first)
    with fast.open(path, "rb") as f:
        ref.pipe_file(path, big)
        out = f._reader.read_ranges([(0, 10), (300_000, 500_000)])
        assert out == [big[:10], big[300_000:]]
        ref.pipe_file(path, small)
        out = f._reader.read_ranges([(0, 10), (50, 500_000)])
        assert out == [small[:10], small[50:]]
