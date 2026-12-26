"""Parity of fsfast.FTPFileSystem with fsspec's FTPFileSystem (ftplib)
against vsftpd (``LIST`` only) and ProFTPD (``MLSD``).

Needs the variables named in ``ftpserver``; otherwise only the offline tests
run.
"""


from __future__ import annotations

import asyncio
import os
import pickle
import threading

import fsspec
import pytest
from fsspec.implementations.ftp import FTPFileSystem as RefFTP

import fsfast
import netparity as np_
from ftpserver import SERVERS, ca_bundle, needs_service, options, remove, scratch

NAMES = [name for name, _, _ in SERVERS]


def make_fast(server: str, **more) -> fsfast.FTPFileSystem:
    return fsfast.FTPFileSystem(**options(server), **more)


def _restore(fs, root: str) -> None:
    fs.pipe_file(f"{root}/w/written.bin", b"abc" * 1000 + b"tail+more")


def _copy(fs, src: str, dst: str) -> None:
    """Copy a file or tree with the reference's working primitives."""
    if fs.isfile(src):
        fs.pipe_file(dst, fs.cat_file(src))
        return
    fs.makedirs(dst, exist_ok=True)
    for info in fs.ls(src, detail=True):
        _copy(fs, info["name"], dst + "/" + info["name"].rsplit("/", 1)[1])


def backend(server: str) -> np_.Backend:
    return np_.Backend(
        name="ftp",
        make_ref=lambda: RefFTP(**options(server)),
        make_fast=lambda: make_fast(server),
        new_root=scratch,
        cleanup=remove,
        hierarchical=True,
        # An MLSD entry's facts reach Python sorted, not in the server's order.
        check_order=server == "list",
        known={
            # docs/phases/ftp-plan.md, section 3.
            "ls names": "full paths, not entry names (item 9): test_listed_names",
            "ls trailing slash": "full paths, not entry names (item 9)",
            "ls file": "the reference's LIST fallback joins the file's path to itself (item 15)",
            "find file": "as 'ls file'",
            "cat recursive": "a directory is IsADirectoryError, not FileNotFoundError (item 7)",
            "cat_file suffix": "a negative start reads the suffix (item 16)",
            "mkdir exists": "FileExistsError, not ftplib.error_perm (item 7)",
            "open ab": "appends; the reference restarts the file at 0 (item 8)",
            "ls missing": "FileNotFoundError; the reference answers and caches [] (item 5)",
            "open dir": "IsADirectoryError; the reference reads b'' (item 7)",
            "cat dir": "IsADirectoryError, not FileNotFoundError (item 7)",
            "open xb existing": "refused (item 8); the reference overwrites or fails late",
            "cp_file": "the reference has none (NotImplementedError); fsfast copies (item 17)",
            "copy recursive": "as 'cp_file'",
            "copy missing": "as 'cp_file'",
            "mv missing": "FileNotFoundError, not ftplib.error_perm (item 7)",
            "rm missing": "as 'mv missing'",
            "ls after writes": "full paths, not entry names (item 9)",
        },
        # The two steps above leave the reference's file different.
        resync={
            "open ab": _restore,
            "open xb existing": _restore,
            "cp_file": lambda fs, root: _copy(fs, f"{root}/src/one.txt", f"{root}/copy/one.txt"),
            "copy recursive": lambda fs, root: _copy(fs, f"{root}/src", f"{root}/tree"),
        },
        volatile=frozenset({"modify", "unique"}),
    )


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
def test_registry_and_options():
    assert "ftp" in fsfast.available_protocols()
    assert fsfast.FTPFileSystem.protocol == "ftp"
    for path in ["ftp://u:p@h:2121/a/b/", "ftp://h/a b/*.txt", "/a//b", "a", "", "ftp://h"]:
        assert fsfast.FTPFileSystem._strip_protocol(path) == RefFTP._strip_protocol(path), path
    for url in ["ftp://u:p@h:2121/a", "ftp://h/a", "ftp://u@h/a"]:
        assert fsfast.FTPFileSystem._get_kwargs_from_urls(url) == RefFTP._get_kwargs_from_urls(url)


REFUSED = [
    ({"no_such_option": 1}, ValueError),
    ({"ssl_context": object()}, (TypeError, ValueError)),
    ({"tls": "tlsv1_2"}, NotImplementedError),
    ({"tls_max_version": "1.1", "tls": True}, ValueError),
]


# spec: none
# docs/phases/ftp-plan.md, section 3, items 3 and 11: fsfast's own strictness.
@pytest.mark.parametrize("more, error", REFUSED)
def test_refused_options(more, error):
    with pytest.raises(error):
        fsfast.FTPFileSystem("127.0.0.1", 1, **more)


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
def test_no_server_is_a_connection_error():
    with pytest.raises(OSError):
        fsfast.FTPFileSystem("127.0.0.1", 1, timeout=5)


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
@pytest.mark.parametrize("server", NAMES)
def test_parity(server):
    b = backend(server)
    ref, fast = b.make_ref(), b.make_fast()
    roots = []
    try:
        root = b.new_root(ref)
        roots.append(root)
        np_.build_tree(ref, root, hierarchical=True)
        problems = np_.check_reads(b, ref, fast, root)
        ref_root, fast_root = b.new_root(ref), b.new_root(ref)
        roots += [ref_root, fast_root]
        problems += np_.check_writes(b, ref, fast, ref_root, fast_root)
        assert not problems, "\n".join(problems)
    finally:
        for r in roots:
            remove(fast, r)


@pytest.fixture(params=NAMES)
def env(request):
    server = request.param
    fs = make_fast(server)
    root = scratch(fs)
    yield server, fs, root
    remove(fs, root)


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_listed_names(env):
    """Entry for entry and in the same order as the reference's names."""
    server, fs, root = env
    fs.mkdir(f"{root}/d")
    fs.pipe({f"{root}/{n}": b"x" for n in ["b", "a", "Z c", "d/e"]})
    ref = RefFTP(**options(server))
    names = fs.ls(root, detail=False)
    assert names == [f"{root}/{n}" for n in ref.ls(root, detail=False)]
    assert asyncio.run(make_fast(server, asynchronous=True)._ls(root, detail=False)) == names


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_errors(env):
    server, fs, root = env
    fs.mkdir(f"{root}/d")
    for op in [
        lambda p: fs.info(p),
        lambda p: fs.ls(p),
        lambda p: fs.cat_file(p),
        lambda p: fs.open(p, "rb"),
        lambda p: fs.size(p),
        lambda p: fs.rm_file(p),
    ]:
        with pytest.raises(FileNotFoundError):
            op(f"{root}/nope")
    assert fs.find(f"{root}/nope") == []
    with pytest.raises(IsADirectoryError):
        fs.cat_file(f"{root}/d")
    with pytest.raises(PermissionError):
        fsfast.FTPFileSystem(**{**options(server), "password": "wrong"})
    for created_or_modified in (fs.modified, fs.created):
        with pytest.raises(NotImplementedError):
            created_or_modified(f"{root}/d")


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_fsspec_integration(env):
    server, fs, root = env
    fs.pipe_file(f"{root}/x.bin", b"via fsspec")
    o = options(server)
    url = f"ftp://{o['username']}:{o['password']}@{o['host']}:{o['port']}{root}/x.bin"
    np_.check_fsspec_integration("ftp", o, url, b"via fsspec", fsfast.FTPFileSystem)
    with fsspec.open(url, "rb") as f:
        assert f.read() == b"via fsspec"


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_async_pickle_and_instances(env):
    server, fs, root = env
    fs.mkdir(f"{root}/async")
    np_.check_async(lambda: make_fast(server, asynchronous=True), root)
    fs.pipe_file(f"{root}/p.bin", b"pickled")
    np_.check_pickle(fs, f"{root}/p.bin", b"pickled")
    # As the reference: ``cachable = False``.
    assert make_fast(server) is not make_fast(server)


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_several_event_loops(env):
    """One instance used from two loops in turn and from two threads."""
    server, fs, root = env
    path = f"{root}/loops.bin"
    fs.pipe_file(path, b"0123456789")
    shared = make_fast(server, asynchronous=True)

    async def read():
        return await asyncio.gather(*(shared._cat_file(path, start=i, end=10) for i in range(8)))

    expected = [b"0123456789"[i:] for i in range(8)]
    assert asyncio.run(read()) == expected
    assert asyncio.run(read()) == expected
    out: list = []
    threads = [threading.Thread(target=lambda: out.append(asyncio.run(read()))) for _ in range(2)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(60)
    assert out == [expected, expected]
    assert fs.cat_file(path) == b"0123456789"


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
@pytest.mark.skipif(not hasattr(os, "fork"), reason="no fork")
def test_fork_rebuilds_connections(env):
    server, fs, root = env
    path = f"{root}/f.bin"
    fs.pipe_file(path, b"before fork")
    pid = os.fork()
    if pid == 0:  # child: the parent's control connections are not used
        code = 0
        try:
            if fs.cat_file(path) != b"before fork":
                code = 1
        except BaseException:
            code = 2
        os._exit(code)
    _, status = os.waitpid(pid, 0)
    assert os.waitstatus_to_exitcode(status) == 0
    assert fs.cat_file(path) == b"before fork"


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_tls(env):
    server, plain, root = env
    data = bytes(range(256)) * 4096
    fs = make_fast(server, tls=True, ca_bundle=ca_bundle(server))
    fs.pipe_file(f"{root}/t.bin", data)
    assert fs.cat_file(f"{root}/t.bin") == data
    assert plain.cat_file(f"{root}/t.bin") == data
    clone = pickle.loads(pickle.dumps(fs))
    assert clone.storage_options["tls"] is True
    assert clone.cat_file(f"{root}/t.bin") == data
    # A certificate no root vouches for is refused, unless verification is off.
    with pytest.raises(ConnectionError):
        make_fast(server, tls=True)
    assert make_fast(server, tls=True, tls_verify=False).size(f"{root}/t.bin") == len(data)


# spec: none
# parity with fsspec 2026.9.0's implementations/ftp.py.
@needs_service
def test_transaction_uses_tempdir(env):
    server, _, root = env
    fs = make_fast(server, tempdir=f"{root}/staging")
    ref = RefFTP(**options(server))
    fs.mkdir(f"{root}/staging")
    with fs.transaction:
        with fs.open(f"{root}/tx", "wb") as f:
            f.write(b"later")
        assert not ref.exists(f"{root}/tx")
        assert len(ref.ls(f"{root}/staging")) == 1
    ref.invalidate_cache()
    assert ref.cat(f"{root}/tx") == b"later"
    assert ref.ls(f"{root}/staging") == []


# spec: none
# fsfast's own option (plan, 6.5): on a server with only LIST, info() answers
# from the parent's listing for a moment, except about new files. A server with
# MLST is always asked.
@needs_service
def test_info_expiry_time(env):
    server, _, root = env
    ref = RefFTP(**options(server))
    path = f"{root}/f"
    for opts, kept in [
        ({"info_expiry_time": 3600}, True),
        ({"info_expiry_time": 0}, False),
        ({"use_listings_cache": False}, False),
        ({"use_listings_cache": False, "info_expiry_time": 3600}, True),
    ]:
        kept = kept and server == "list"
        ref.pipe_file(path, b"123")
        ref.pipe_file(f"{root}/g", b"")
        fs = make_fast(server, **opts)
        assert fs.size(path) == 3
        ref.pipe_file(path, b"12345")
        assert fs.size(path) == (3 if kept else 5), opts
        assert fs.cat(path) == b"12345"
        with fs.open(path) as f:
            assert f.size == 5
        ref.pipe_file(f"{root}/new", b"1")
        assert fs.exists(f"{root}/new")
        fs.rm_file(f"{root}/new")
        assert not fs.exists(f"{root}/new")
        ref.pipe_file(path, b"1")
        fs.invalidate_cache()
        assert fs.size(path) == 1
