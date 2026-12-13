"""Threaded HTTP/1.1 keep-alive server: GET/HEAD /f/<i> -> 16 KiB body."""
import sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BODY = bytes((i * 7) & 0xFF for i in range(16 << 10))

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def _head(self):
        self.send_response(200)
        self.send_header("Content-Length", str(len(BODY)))
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
    def do_HEAD(self): self._head()
    def do_GET(self):
        self._head(); self.wfile.write(BODY)

class S(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 1024

S(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
