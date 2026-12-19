"""``cat_file`` of a large HTTP file, which two threads copy into the result:
the bytes are right, an error of either thread ends the call, and so does
Ctrl-C while the server sends nothing.
"""

from __future__ import annotations

import contextlib
import os
import random
import re
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

import fsfast

MIB = 1 << 20
SIZE = 64 * MIB + 4321
DATA = random.Random(7).randbytes(SIZE)
#: The first part of a large file is read before the threads start.
HEAD = 16 * MIB


@contextlib.contextmanager
def served(later=None):
    """Serve ``DATA`` with ranges. ``later(handler, start)`` handles the
    requests beyond ``HEAD`` if it returns true."""

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_HEAD(self):
            self.answer(b"", 200, SIZE)

        def do_GET(self):
            first, last = re.match(r"bytes=(\d+)-(\d*)", self.headers.get("Range", "bytes=0-")).groups()
            start, end = int(first), min(int(last or SIZE) + 1, SIZE)
            if later and start >= HEAD and later(self, start):
                return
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

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/big"
    finally:
        server.shutdown()
        server.server_close()


def test_every_byte_is_in_its_place():
    with served() as url:
        fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
        assert fs.cat_file(url) == DATA
        assert fs.cat_file(url, 5 * MIB + 3, SIZE - 77) == DATA[5 * MIB + 3 : SIZE - 77]


@pytest.mark.parametrize("missing", range(8))
def test_an_error_of_either_thread_ends_the_call(missing):
    """One of the eight parts read at once is missing, and the others never
    come. Which thread reads it is chance, so each of them is tried."""
    arrived = []
    release = threading.Event()

    def later(handler, start):
        arrived.append(start)
        if len(arrived) == missing + 1:
            time.sleep(0.1)
            handler.answer(b"", 404, 0)
        else:
            release.wait(60)
        return True

    with served(later) as url:
        fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
        began = time.monotonic()
        try:
            with pytest.raises(FileNotFoundError):
                fs.cat_file(url)
        finally:
            release.set()
        assert time.monotonic() - began < 20


@pytest.mark.skipif(sys.platform == "win32", reason="needs SIGINT")
def test_ctrl_c_ends_both_threads():
    waiting = threading.Event()
    release = threading.Event()

    def later(handler, start):
        waiting.set()
        release.wait(60)
        return True

    def interrupt():
        waiting.wait(60)
        time.sleep(0.2)
        os.kill(os.getpid(), signal.SIGINT)

    with served(later) as url:
        fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
        threading.Thread(target=interrupt, daemon=True).start()
        began = time.monotonic()
        try:
            with pytest.raises(KeyboardInterrupt):
                fs.cat_file(url)
        finally:
            release.set()
        assert time.monotonic() - began < 20
