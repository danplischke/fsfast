"""Threaded HTTP/1.1 keep-alive static file server with single-range GETs.

usage: http_server.py PORT DOCROOT

Serves DOCROOT for the HTTP A/B cells (``http_ab.py``): HEAD and GET of
files (``Content-Length``, ``Accept-Ranges: bytes``, one ``Range`` per
request answered with 206 and ``Content-Range``; bodies go out with
``socket.sendfile``), and 200 with an empty body for directories (the
sweep's warm-up ``exists(root)``). No listings: ``ls`` of a directory
returns an empty HTML page. The bench machine has no nginx (the
``bench/run.py`` http target needs one).
"""

import os
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlsplit

ROOT = os.path.realpath(sys.argv[2])
RANGE = re.compile(r"bytes=(\d*)-(\d*)$")


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):  # quiet
        pass

    def _path(self):
        p = os.path.realpath(os.path.join(ROOT, unquote(urlsplit(self.path).path).lstrip("/")))
        return p if p == ROOT or p.startswith(ROOT + os.sep) else None

    def _empty(self, code, body=b""):
        self.send_response(code)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        if self.command == "GET" and body:
            self.wfile.write(body)

    def _serve(self):
        p = self._path()
        if p is None or not os.path.exists(p):
            return self._empty(404)
        if os.path.isdir(p):
            return self._empty(200, b"<html></html>")
        size = os.path.getsize(p)
        start, end, code = 0, size, 200
        rng = self.headers.get("Range")
        if rng:
            m = RANGE.match(rng.strip())
            if not m or (m.group(1) == "" and m.group(2) == ""):
                return self._empty(416)
            if m.group(1) == "":
                start = max(0, size - int(m.group(2)))
            else:
                start = int(m.group(1))
                if m.group(2) != "":
                    end = min(size, int(m.group(2)) + 1)
            if start >= size:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{size}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            code = 206
        self.send_response(code)
        self.send_header("Content-Length", str(end - start))
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Accept-Ranges", "bytes")
        if code == 206:
            self.send_header("Content-Range", f"bytes {start}-{end - 1}/{size}")
        self.end_headers()
        if self.command == "GET" and end > start:
            with open(p, "rb") as f:
                self.connection.sendfile(f, start, end - start)

    do_GET = _serve
    do_HEAD = _serve


class S(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 1024


S(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
