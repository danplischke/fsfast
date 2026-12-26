"""A recording HTTP/1.1 reverse proxy for wire-level tests.

``RecordingProxy(upstream)`` listens on 127.0.0.1 and forwards every request
to ``upstream`` (``http://host:port``) unchanged - same method, path, query
and headers, so SigV4 / Shared Key signatures stay valid - and records one
:class:`Request` per exchange: method, path, query, ``Range`` (or Azure's
``x-ms-range``) header, request
body size and response status/body size. Tests compare those records to
prove that two code paths put the same requests on the wire.

Only plaintext HTTP/1.1 is supported (the local test services). Bodies are
buffered whole: this is a test tool, not a fast proxy.
"""

from __future__ import annotations

import dataclasses
import http.client
import re
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

__all__ = ["RecordingProxy", "Request"]

# Hop-by-hop headers (RFC 9110 §7.6.1) plus the ones the proxy rewrites.
_HOP = frozenset(
    {
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "expect",
        "content-length",
    }
)


@dataclasses.dataclass(frozen=True)
class Request:
    """One request/response exchange seen by the proxy."""

    method: str
    path: str
    query: tuple[tuple[str, str], ...]
    range: str | None
    body: int
    status: int
    response_body: int

    def as_tuple(self) -> tuple[Any, ...]:
        return dataclasses.astuple(self)


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: _Server

    def log_message(self, *args: Any) -> None:  # quiet
        pass

    def _body(self) -> bytes:
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            chunks = []
            while True:
                line = self.rfile.readline()
                size = int(line.split(b";")[0].strip() or b"0", 16)
                if size == 0:
                    # trailers, up to the blank line
                    while self.rfile.readline() not in (b"\r\n", b"\n", b""):
                        pass
                    break
                chunks.append(self.rfile.read(size))
                self.rfile.readline()
            return b"".join(chunks)
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""

    def _forward(self) -> None:
        body = self._body()
        up = self.server.upstream
        conn = http.client.HTTPConnection(up.hostname, up.port, timeout=120)
        try:
            headers = {k: v for k, v in self.headers.items() if k.lower() not in _HOP}
            if body or self.command in ("PUT", "POST", "PATCH"):
                headers["Content-Length"] = str(len(body))
            conn.request(self.command, self.path, body=body or None, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
            status = resp.status
            # Absolute URLs pointing at the upstream (a GCS resumable
            # session's ``Location``) are rewritten to the proxy, so the
            # follow-up requests are recorded too.
            host, port = self.server.server_address[:2]
            here = f"{host}:{port}"
            # Not in a longer number: the upstream's port may be the start
            # of the proxy's own (4443 and 44431).
            there = re.compile(re.escape(up.netloc) + r"(?!\d)")
            resp_headers = [
                (k, there.sub(here, v)) for k, v in resp.getheaders() if k.lower() not in _HOP
            ]
            declared = resp.getheader("Content-Length")
        finally:
            conn.close()
        split = urllib.parse.urlsplit(self.path)
        self.server.record(
            Request(
                method=self.command,
                path=urllib.parse.unquote(split.path),
                query=tuple(urllib.parse.parse_qsl(split.query, keep_blank_values=True)),
                # Azure sends its ranges as ``x-ms-range``.
                range=self.headers.get("Range") or self.headers.get("x-ms-range"),
                body=len(body),
                status=status,
                response_body=len(data),
            )
        )
        self.send_response(status)
        for k, v in resp_headers:
            self.send_header(k, v)
        if self.command == "HEAD":
            if declared is not None:
                self.send_header("Content-Length", declared)
        else:
            self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if self.command != "HEAD" and data:
            self.wfile.write(data)

    do_GET = do_HEAD = do_PUT = do_POST = do_DELETE = do_PATCH = _forward  # noqa: N815


class _Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, upstream: str) -> None:
        super().__init__(("127.0.0.1", 0), _Handler)
        self.upstream = urllib.parse.urlsplit(upstream)
        self._lock = threading.Lock()
        self.requests: list[Request] = []
        self.recording = True

    def record(self, r: Request) -> None:
        with self._lock:
            if self.recording:
                self.requests.append(r)


class RecordingProxy:
    """Context manager: a recording proxy in front of ``upstream``.

    ``proxy.url`` is the address clients use; :meth:`take` returns (and
    clears) the requests recorded so far.
    """

    def __init__(self, upstream: str) -> None:
        self._server = _Server(upstream)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    @property
    def url(self) -> str:
        host, port = self._server.server_address[:2]
        return f"http://{host}:{port}"

    @property
    def netloc(self) -> str:
        host, port = self._server.server_address[:2]
        return f"{host}:{port}"

    def take(self) -> list[Request]:
        with self._server._lock:
            out = self._server.requests
            self._server.requests = []
        return out

    def __enter__(self) -> RecordingProxy:
        self._thread.start()
        return self

    def __exit__(self, *exc: Any) -> None:
        self._server.shutdown()
        self._server.server_close()
