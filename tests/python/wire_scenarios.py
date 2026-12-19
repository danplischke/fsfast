"""Wire-level scenarios for autotuner phase A0a ("identical requests on the
wire").

Each scenario opens a file through an fsfast filesystem whose endpoint is a
:class:`wirecapture.RecordingProxy` in front of a local test service, reads
or writes it in a fixed pattern, and returns the requests it caused,
normalized (random names and ids replaced) and sorted, so two runs - or two
code versions - can be compared exactly: same count, methods, paths, query
keys, ``Range`` headers and body sizes.

Run as a script to record a baseline (used to record
``data/a0a_wire_baseline.json`` from the commit before A0a, with that
commit's ``fsfast`` first on ``PYTHONPATH``)::

    eval "$(scripts/test-services.sh env)"
    python tests/python/wire_scenarios.py OUT.json [backend ...]

Backends: ``http`` (local server started here, no service needed), ``s3``
(``FSFAST_TEST_S3_*``), ``gcs`` (``FSFAST_TEST_GCS_ENDPOINT``), ``azure``
(``FSFAST_TEST_AZURE_CONNECTION_STRING``). Only the public fsspec API is
used, so the module runs against any fsfast version.
"""

from __future__ import annotations

import contextlib
import dataclasses
import json
import os
import re
import sys
import threading
import urllib.parse
import uuid
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

HERE = os.path.dirname(os.path.abspath(__file__))
#: The baseline is from before a file's details were remembered for a second
#: (``info_expiry_time``), so the scenarios turn that off: what they compare is
#: the requests of the reads and writes. (Leave it out to record with a
#: version that does not know the option.)
ASK_EVERY_TIME = {"info_expiry_time": 0}
if HERE not in sys.path:
    sys.path.insert(0, HERE)

from wirecapture import RecordingProxy, Request  # noqa: E402

MiB = 2**20

#: Query parameters whose values are random per run (upload/session ids,
#: block ids, signatures); their values are replaced by ``<v>``.
_VOLATILE_QUERY = frozenset(
    {
        "uploadid",
        "upload_id",
        "blockid",
        "generation",
        "versionid",
        "x-amz-signature",
        "x-amz-date",
        "x-amz-credential",
        "sig",
        "se",
        "st",
    }
)


# ---------------------------------------------------------------------------
# a local HTTP file server (GET/HEAD with ranges, PUT)


class _FileHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    files: dict[str, bytes] = {}
    lock = threading.Lock()

    def log_message(self, *args: Any) -> None:
        pass

    def _key(self) -> str:
        return urllib.parse.unquote(urllib.parse.urlsplit(self.path).path)

    def _send(self, code: int, body: bytes = b"", headers: dict[str, str] | None = None, head: bool = False) -> None:
        self.send_response(code)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if not head and body:
            self.wfile.write(body)

    def _get(self, head: bool) -> None:
        with self.lock:
            data = self.files.get(self._key())
        if data is None:
            self._send(404, b"not found", head=head)
            return
        headers = {"Content-Type": "application/octet-stream", "Accept-Ranges": "bytes", "ETag": '"e"'}
        rng = self.headers.get("Range")
        if rng and rng.startswith("bytes="):
            a, _, b = rng[6:].partition("-")
            size = len(data)
            if a == "":
                start, end = max(size - int(b), 0), size - 1
            else:
                start, end = int(a), (min(int(b), size - 1) if b else size - 1)
            if start >= size:
                self._send(416, b"", {"Content-Range": f"bytes */{size}"}, head)
                return
            headers["Content-Range"] = f"bytes {start}-{end}/{size}"
            self._send(206, data[start : end + 1], headers, head)
            return
        self._send(200, data, headers, head)

    def do_GET(self) -> None:  # noqa: N802
        self._get(False)

    def do_HEAD(self) -> None:  # noqa: N802
        self._get(True)

    def do_PUT(self) -> None:  # noqa: N802
        n = int(self.headers.get("Content-Length") or 0)
        data = self.rfile.read(n) if n else b""
        with self.lock:
            self.files[self._key()] = data
        self._send(201)

    do_POST = do_PUT  # noqa: N815

    def do_DELETE(self) -> None:  # noqa: N802
        with self.lock:
            self.files.pop(self._key(), None)
        self._send(204)


@contextlib.contextmanager
def http_file_server() -> Iterator[str]:
    srv = ThreadingHTTPServer(("127.0.0.1", 0), _FileHandler)
    srv.daemon_threads = True
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        host, port = srv.server_address[:2]
        yield f"http://{host}:{port}"
    finally:
        srv.shutdown()
        srv.server_close()


# ---------------------------------------------------------------------------
# backends


@dataclass
class Backend:
    """How to reach one backend through the proxy."""

    name: str
    #: The class default block size forwarded today when the caller gives
    #: none (``None``: nothing is forwarded, the Rust backend's own default
    #: applies).
    class_default: int | None
    read_size: int
    write_size: int
    upstream: Callable[[], contextlib.AbstractContextManager[str]]
    make_fs: Callable[[str], Any]
    root: Callable[[Any], str]
    put: Callable[[Any, str, bytes], None]
    cleanup: Callable[[Any, str], None]
    writes: bool = True
    extra_variants: dict[str, dict[str, Any]] = field(default_factory=dict)
    #: The class default before a deliberate change of it (autotuner phase
    #: A0c moved S3 from s3fs's 50 MiB to 32 MiB); when set, the variant
    #: ``explicit_previous`` opens with it, so the tests can show that an
    #: explicit old value still gives the old requests.
    previous_default: int | None = None


@contextlib.contextmanager
def _fixed(url: str) -> Iterator[str]:
    yield url


def _bucket_root(fs: Any) -> str:
    b = "fsfast-a0a-" + uuid.uuid4().hex[:12]
    fs.mkdir(b)
    return b


def _rm_root(fs: Any, root: str) -> None:
    try:
        fs.rm(root, recursive=True)
    except FileNotFoundError:
        pass


def backends() -> dict[str, Backend]:
    import fsfast

    out: dict[str, Backend] = {}

    def http_put(fs: Any, path: str, data: bytes) -> None:
        # Seed the server directly (no fsfast write involved).
        _FileHandler.files[urllib.parse.urlsplit(path).path] = data

    out["http"] = Backend(
        name="http",
        class_default=5 * MiB,  # fsspec.implementations.http.DEFAULT_BLOCK_SIZE
        read_size=12 * MiB,
        write_size=3 * MiB,
        upstream=http_file_server,
        make_fs=lambda url: fsfast.HTTPFileSystem(skip_instance_cache=True),
        root=lambda fs: "",
        put=http_put,
        cleanup=lambda fs, root: None,
    )
    # Filesystem-level options (forwarded as the Rust side's ``defaults``
    # since A0a): runs without services, and catches a Rust side that
    # ignores ``defaults`` (the 5 MiB class default happens to equal the
    # backend's own block-cache default, so plain ``http`` cannot).
    out["http+opts"] = dataclasses.replace(
        out["http"],
        name="http+opts",
        class_default=MiB,
        make_fs=lambda url: fsfast.HTTPFileSystem(
            block_size=MiB, cache_options={"request_size": 3 * MiB}, skip_instance_cache=True
        ),
    )
    s3 = os.environ.get("FSFAST_TEST_S3_ENDPOINT")
    if s3:
        out["s3"] = Backend(
            name="s3",
            class_default=32 * MiB,  # fsfast S3FileSystem.default_block_size (A0c)
            previous_default=50 * MiB,  # s3fs's, fsfast's before A0c
            read_size=56 * MiB,
            write_size=56 * MiB,
            upstream=lambda: _fixed(s3),
            make_fs=lambda url: fsfast.S3FileSystem(
                key=os.environ["FSFAST_TEST_S3_KEY"],
                secret=os.environ["FSFAST_TEST_S3_SECRET"],
                endpoint_url=url,
                skip_instance_cache=True,
                **ASK_EVERY_TIME,
            ),
            root=_bucket_root,
            put=lambda fs, p, d: fs.pipe_file(p, d),
            cleanup=_rm_root,
        )
    gcs = os.environ.get("FSFAST_TEST_GCS_ENDPOINT")
    if gcs:
        out["gcs"] = Backend(
            name="gcs",
            class_default=16 * MiB,  # gcsfs GCSFileSystem.default_block_size
            read_size=20 * MiB,
            write_size=20 * MiB,
            upstream=lambda: _fixed(gcs),
            make_fs=lambda url: fsfast.GCSFileSystem(
                endpoint_url=url, token="anon", project="test", skip_instance_cache=True, **ASK_EVERY_TIME
            ),
            root=_bucket_root,
            put=lambda fs, p, d: fs.pipe_file(p, d),
            cleanup=_rm_root,
        )
    conn = os.environ.get("FSFAST_TEST_AZURE_CONNECTION_STRING")
    if conn:
        endpoint = os.environ.get("FSFAST_TEST_AZURE_ENDPOINT", "http://127.0.0.1:10000/devstoreaccount1")
        up = urllib.parse.urlsplit(endpoint)

        def az_fs(url: str) -> Any:
            blob = url + up.path
            cs = re.sub(r"BlobEndpoint=[^;]*;?", "", conn).rstrip(";") + f";BlobEndpoint={blob};"
            return fsfast.AzureBlobFileSystem(connection_string=cs, skip_instance_cache=True, **ASK_EVERY_TIME)

        out["azure"] = Backend(
            name="azure",
            # adlfs's blocksize (50 MiB) is reported as ``f.blocksize`` but
            # not forwarded: the Rust backend's 8 MiB defaults apply.
            class_default=None,
            read_size=20 * MiB,
            write_size=20 * MiB,
            upstream=lambda: _fixed(f"{up.scheme}://{up.netloc}"),
            make_fs=az_fs,
            root=_bucket_root,
            put=lambda fs, p, d: fs.pipe_file(p, d),
            cleanup=_rm_root,
        )
    return out


# ---------------------------------------------------------------------------
# scenarios


def variants(b: Backend) -> dict[str, dict[str, Any]]:
    """Open keyword sets compared by the tests: the defaulted spellings
    (nothing, ``block_size=None``, ``cache_type=None`` where the reference
    accepts it), the class default given explicitly, and a different
    explicit size (proves the scenarios are sensitive to the block size)."""
    v: dict[str, dict[str, Any]] = {"default": {}, "none": {"block_size": None}}
    if b.class_default is not None:
        v["explicit_default"] = {"block_size": b.class_default}
    if b.previous_default is not None:
        v["explicit_previous"] = {"block_size": b.previous_default}
    v["explicit_small"] = {"block_size": 6 * MiB}
    v.update(b.extra_variants)
    return v


def _data(n: int) -> bytes:
    return bytes(range(256)) * (n // 256) + bytes(n % 256)


def _read_seq(f: Any) -> None:
    while f.read(MiB):
        pass


def _read_random(f: Any) -> None:
    size = f.size
    for off in (size // 2, MiB, size - 200_000, 3 * MiB + 5):
        f.seek(off)
        f.read(100_000)


def _read_block(f: Any) -> None:
    size = f.size
    for off in (0, size - 1000, size // 2, 10):
        f.seek(off)
        f.read(1000)


READS: dict[str, tuple[dict[str, Any], Callable[[Any], None]]] = {
    "seq": ({}, _read_seq),
    "random": ({}, _read_random),
    "blockcache": ({"cache_type": "blockcache"}, _read_block),
}


def normalize(reqs: list[Request], root: str, names: dict[str, str]) -> list[list[Any]]:
    """Requests as sorted, JSON-friendly rows with run-specific names
    (bucket, object names) and volatile query values replaced."""

    def sub(s: str) -> str:
        if root:
            s = s.replace(root, "<root>")
        for k, v in names.items():
            s = s.replace(k, v)
        return s

    rows = []
    for r in reqs:
        query = sorted([k, "<v>" if k.lower() in _VOLATILE_QUERY else sub(v)] for k, v in r.query)
        # Response sizes count only for data downloads; metadata responses
        # (JSON/XML with server timestamps) vary in length between runs.
        data = r.method == "GET" and (r.range is not None or ("alt", "media") in r.query)
        rows.append([r.method, sub(r.path), query, r.range or "", r.body, r.status, r.response_body if data else "-"])
    rows.sort(key=lambda x: json.dumps(x))
    return rows


def run_backend(b: Backend, only: set[str] | None = None) -> dict[str, list[list[Any]]]:
    """Run every scenario of ``b``; returns ``{scenario: rows}``."""
    results: dict[str, list[list[Any]]] = {}
    with b.upstream() as upstream, RecordingProxy(upstream) as proxy:
        fs = b.make_fs(proxy.url)
        root = b.root(fs)
        prefix = proxy.url if b.name.startswith("http") else root
        src = f"{prefix}/src.bin"
        try:
            b.put(fs, src, _data(b.read_size))
            for vname, vkw in variants(b).items():
                for rname, (rkw, fn) in READS.items():
                    key = f"read/{rname}/{vname}"
                    if only and key not in only:
                        continue
                    proxy.take()
                    with fs.open(src, "rb", **vkw, **rkw) as f:
                        fn(f)
                    results[key] = normalize(proxy.take(), root, {proxy.netloc: "<host>"})
                if b.writes:
                    key = f"write/{vname}"
                    if only and key not in only:
                        continue
                    # One name for every variant: request bodies that carry
                    # the name (GCS upload metadata) keep the same size.
                    dst = f"{prefix}/dst.bin"
                    chunk = _data(MiB)
                    proxy.take()
                    with fs.open(dst, "wb", **vkw) as f:
                        for _ in range(b.write_size // MiB):
                            f.write(chunk)
                    results[key] = normalize(proxy.take(), root, {proxy.netloc: "<host>"})
        finally:
            b.cleanup(fs, root)
    return results


def main(argv: list[str]) -> int:
    out = argv[0]
    names = argv[1:]
    bs = backends()
    record: dict[str, Any] = {}
    for name in names or list(bs):
        if name not in bs:
            print(f"skip {name}: service not configured", file=sys.stderr)
            continue
        record[name] = run_backend(bs[name])
        print(f"{name}: {sum(len(v) for v in record[name].values())} requests", file=sys.stderr)
    with open(out, "w") as fh:
        json.dump(record, fh, indent=1, sort_keys=True)
        fh.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
