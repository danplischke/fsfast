"""Threads that read one file at the same time: each says where it reads
(``seek``, then ``read``), so none of them has to wait for another.
"""

from __future__ import annotations

import contextlib
import random
import re
import threading
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

import fsfast

SIZE = 4 << 20
DATA = random.Random(3).randbytes(SIZE)


@contextlib.contextmanager
def opened(before_answer, **kwargs):
    """A file on a server that calls ``before_answer(start)`` before it
    answers a read; a returned status replaces the data."""

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_HEAD(self):
            self.answer(b"", 200, SIZE)

        def do_GET(self):
            first, last = re.match(r"bytes=(\d+)-(\d*)", self.headers["Range"]).groups()
            start, end = int(first), min(int(last or SIZE) + 1, SIZE)
            if status := before_answer(start):
                self.answer(b"", status, 0)
            else:
                self.answer(DATA[start:end], 206, end - start, f"bytes {start}-{end - 1}/{SIZE}")

        def answer(self, body, status, length, content_range=None):
            self.send_response(status)
            self.send_header("Content-Length", str(length))
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("ETag", '"1"')
            if content_range:
                self.send_header("Content-Range", content_range)
            self.end_headers()
            with contextlib.suppress(OSError):
                self.wfile.write(body)

        def log_message(self, *args):
            pass

    ThreadingHTTPServer.request_queue_size = 32  # the default of 5 refuses some of 8 at once
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
    try:
        fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
        with fs.open(f"http://127.0.0.1:{server.server_port}/data", **kwargs) as f:
            yield f
    finally:
        server.shutdown()
        server.server_close()


# spec: none
# DuckDB reads the columns of a Parquet file this way, from all its threads.
@pytest.mark.parametrize("cache_type", ["readahead", "none"])
@pytest.mark.parametrize("length", [1000, 300_000])
@pytest.mark.parametrize("how", ["read", "readinto"])
def test_threads_do_not_wait_for_each_other(how, length, cache_type):
    # No read is answered before all of them have been asked.
    together = threading.Barrier(8)

    def read(f, at):
        f.seek(at)
        if how == "read":
            return f.read(length)
        buffer = bytearray(length)
        assert f.readinto(buffer) == length
        return bytes(buffer)

    places = [17 + i * 400_000 for i in range(8)]
    with opened(lambda start: together.wait(20) and None, cache_type=cache_type) as f, ThreadPoolExecutor(8) as pool:
        for at, got in zip(places, pool.map(lambda at: read(f, at), places), strict=True):
            assert got == DATA[at : at + length]


# spec: none
# What an fsspec file does: the position is where the last read ended, and a
# failed read does not move it.
def test_the_position_follows_a_read_beside_another():
    busy, go_on = threading.Event(), threading.Event()

    def before_answer(start):
        if start == 100:
            busy.set()
            go_on.wait(20)
        return 404 if start == 3_000_000 else None

    with opened(before_answer) as f, ThreadPoolExecutor(1) as pool:
        f.seek(100)
        slow = pool.submit(f.read, 50)
        assert busy.wait(20)
        f.seek(2_000_000)
        assert f.read(10) == DATA[2_000_000:2_000_010]
        assert f.tell() == 2_000_010
        assert f.read(10) == DATA[2_000_010:2_000_020]
        f.seek(3_000_000)
        with pytest.raises(FileNotFoundError):
            f.read(10)
        assert f.tell() == 3_000_000
        f.seek(1_000_000)
        assert f.read(10) == DATA[1_000_000:1_000_010]
        go_on.set()
        assert slow.result(20) == DATA[100:150]
        assert f.read(10) == DATA[1_000_010:1_000_020]
