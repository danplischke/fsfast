"""fsspec's ``implementations/tests/test_ftp.py`` (release 2026.9.0, BSD-3)
against fsfast's FTP class.

The file is not part of the installed wheel and needs pyftpdlib, so its tests
are repeated here against vsftpd and ProFTPD: below a scratch directory
instead of the server's root, and as a named user. Needs the variables named
in ``ftpserver``.

Not repeated, with the reason:

* ``test_tls``: asserts that ``fs.ftp`` is an ftplib class; there is none.
  TLS itself is in ``test_basic``.
* ``test_tls_v12``: implicit TLS (``tls`` a string) is out of scope
  (docs/phases/ftp-plan.md, section 3, item 3).
* ``test_basic`` with an empty user name: the servers allow no anonymous
  login.
* ``test_ls_root_dircache``: sets ``fs.ftp = None``; the listing cache is
  checked here through the server's state instead.
* ``cache_type`` as a filesystem option (``test_complex``, ``test_write_big``):
  the reference ignores it there, fsfast refuses unknown options (section 3,
  item 11). It is given to ``open`` instead.
* ``test_write_big``'s assertion that the file does not exist after the first
  500 bytes: the reference sends nothing before its first block is full;
  fsfast's ``STOR`` is under way from ``open`` (section 3, item 18).
* the four ``test_mlsd2_*``: they test a private function of the reference.
  ``LIST`` parsing is tested in ``crates/fsfast-ftp``.
"""


from __future__ import annotations

import os

import fsspec
import pytest
from fsspec import open_files
from fsspec.core import BytesCache

import fsfast
from ftpserver import SERVERS, ca_bundle, needs_service, options, remove, scratch

pytestmark = needs_service


@pytest.fixture(params=[name for name, _, _ in SERVERS])
def server(request):
    return request.param


@pytest.fixture
def writable(server):
    """``(options, root)``, with ``root/out`` as in fsspec's ``ftp_writable``."""
    fs = fsfast.FTPFileSystem(**options(server))
    root = scratch(fs)
    fs.pipe_file(f"{root}/out", b"hello" * 10000)
    yield options(server), root
    remove(fs, root)


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
@pytest.mark.parametrize("tls", [False, True])
def test_basic(writable, server, tls):
    o, root = writable
    more = {"tls": True, "ca_bundle": ca_bundle(server)} if tls else {}
    fs = fsfast.FTPFileSystem(**o, **more)
    assert fs.ls(root, detail=False) == [f"{root}/out"]
    assert fs.cat(f"{root}/out") == b"hello" * 10000


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_not_cached(server):
    assert fsfast.FTPFileSystem(**options(server)) is not fsfast.FTPFileSystem(**options(server))


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
@pytest.mark.parametrize("cache_type", ["bytes", "mmap"])
def test_complex(writable, cache_type):
    o, root = writable
    fsfast.install(["ftp"])
    try:
        files = open_files(f"ftp://{root}/ou*", **o)
        assert len(files) == 1
        fs = files[0].fs
        assert isinstance(fs, fsfast.FTPFileSystem)
        with fs.open(files[0].path, block_size=10000, cache_type=cache_type) as fo:
            assert fo.read(10) == b"hellohello"
            if isinstance(getattr(fo, "cache", None), BytesCache):
                assert len(fo.cache.cache) == 10010
            assert fo.read(2) == b"he"
            assert fo.tell() == 12
    finally:
        fsfast.uninstall(["ftp"])


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_write_small(writable):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o)
    with fs.open(f"{root}/out2", "wb") as f:
        f.write(b"oi")
    assert fs.cat(f"{root}/out2") == b"oi"


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_with_url(writable):
    o, root = writable
    url = f"ftp://{o['username']}:{o['password']}@{o['host']}:{o['port']}{root}/out"
    fsfast.install(["ftp"])
    try:
        with fsspec.open(url, "wb") as f:
            assert isinstance(f.fs, fsfast.FTPFileSystem)
            f.write(b"hello")
        with fsspec.open(url, "rb") as f:
            assert f.read() == b"hello"
    finally:
        fsfast.uninstall(["ftp"])


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
@pytest.mark.parametrize("cache_type", ["bytes", "mmap"])
def test_write_big(writable, cache_type):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o, block_size=1000)
    fn = f"{root}/bigger"
    with fs.open(fn, "wb", cache_type=cache_type) as f:
        f.write(b"o" * 500)
        f.write(b"o" * 1000)
        f.write(b"o" * 200)
        f.flush()
    fs.invalidate_cache()
    assert fs.info(fn)["size"] == 1700
    assert fs.cat(fn) == b"o" * 1700


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_transaction(writable):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o, tempdir=f"{root}/tmp")
    fs.mkdir(f"{root}/tmp")
    fn = f"{root}/tr"
    with fs.transaction:
        with fs.open(fn, "wb") as f:
            f.write(b"not")
        assert not fs.exists(fn)
    assert fs.exists(fn)
    assert fs.cat(fn) == b"not"
    fs.rm(fn)
    assert not fs.exists(fn)


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_transaction_with_cache(writable):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o)
    fs.mkdir(f"{root}/tmp")
    fs.mkdir(f"{root}/tmp/dir")
    assert f"{root}/tmp/dir" in fs.ls(f"{root}/tmp", detail=False)
    with fs.transaction:
        fs.rmdir(f"{root}/tmp/dir")
    assert fs.ls(f"{root}/tmp", detail=False) == []
    assert not fs.exists(f"{root}/tmp/dir")


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_cat_get(writable, tmp_path):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o, block_size=500)
    data = b"hello" * 500
    fs.pipe(f"{root}/myfile", data)
    assert fs.cat_file(f"{root}/myfile") == data
    fn = os.path.join(tmp_path, "lfile")
    fs.get_file(f"{root}/myfile", fn)
    with open(fn, "rb") as f:
        assert f.read() == data


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_mkdir(writable):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o)
    # The reference raises ftplib.error_perm here (section 3, item 7).
    with pytest.raises(FileNotFoundError):
        fs.mkdir(f"{root}/not/exist", create_parents=False)
    fs.mkdir(f"{root}/not/exist")
    assert fs.exists(f"{root}/not/exist")
    fs.makedirs(f"{root}/not/exist", exist_ok=True)
    with pytest.raises(FileExistsError):
        fs.makedirs(f"{root}/not/exist", exist_ok=False)
    fs.makedirs(f"{root}/not/exist/inner/inner")
    assert fs.isdir(f"{root}/not/exist/inner/inner")


# spec: none
# fsspec 2026.9.0's implementations/tests/test_ftp.py.
def test_rm_get_recursive(writable, tmp_path):
    o, root = writable
    fs = fsfast.FTPFileSystem(**o)
    top = f"{root}/topdir"
    fs.mkdir(top)
    fs.mkdir(f"{top}/underdir")
    fs.touch(f"{top}/afile")
    fs.touch(f"{top}/underdir/afile")
    fs.get(top, str(tmp_path), recursive=True)
    # The reference raises ftplib.error_perm here (section 3, item 7).
    with pytest.raises(OSError):
        fs.rmdir(top)
    fs.rm(top, recursive=True)
    assert not fs.exists(top)
