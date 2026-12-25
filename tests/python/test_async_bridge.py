"""How async calls reach the event loop, on every kind of loop.

A pending call completes through a descriptor the loop watches, or, where a
loop cannot do that (Windows' proactor loop), through
``call_soon_threadsafe``. ``FSFAST_ASYNC_COMPLETION=pyo3`` selects the second
way on any loop. It is read once per process, so each case is a process.
The bridge itself is tested in ``crates/fsfast-py/src/runtime.rs``.
"""

from __future__ import annotations

import os
import subprocess
import sys

import pytest

PRELUDE = """
import asyncio, http.server, threading, time
import fsfast

class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_GET(self):
        if "slow" in self.path:
            time.sleep(30)
        time.sleep(1 if "late" in self.path else 0.01)
        body = b"" if "missing" in self.path else self.path.encode()
        self.send_response(404 if "missing" in self.path else 200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass

class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 256
    def handle_error(self, *args):
        pass

server = Server(("127.0.0.1", 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
URL = f"http://127.0.0.1:{server.server_port}"
fs = fsfast.HTTPFileSystem(asynchronous=True)
"""

LOOPS = {
    "asyncio": "new_loop = asyncio.new_event_loop\n",
    "uvloop": "import uvloop; new_loop = uvloop.new_event_loop\n",
}


def _run(code: str, loop: str, bridge: str) -> str:
    """stderr of ``code``, which must succeed."""
    if loop == "uvloop":
        pytest.importorskip("uvloop")
    env = {**os.environ, "NO_PROXY": "127.0.0.1", "PYTHONDEVMODE": "0"}
    env.pop("FSFAST_ASYNC_COMPLETION", None)
    if bridge == "threadsafe":
        env["FSFAST_ASYNC_COMPLETION"] = "pyo3"
    p = subprocess.run(
        [sys.executable, "-c", PRELUDE + LOOPS[loop] + code],
        capture_output=True,
        text=True,
        timeout=100,
        env=env,
    )
    assert p.returncode == 0, p.stderr
    return p.stderr


every_way = pytest.mark.parametrize(
    ("loop", "bridge"),
    [(loop, bridge) for loop in LOOPS for bridge in ("descriptor", "threadsafe")],
)


# spec: none
# Python's documentation, asyncio-future and asyncio-task ("Awaitables", "Task
# Cancellation"): results and exceptions arrive in the awaiting task, whatever loop
# and thread it runs in, and cancelling leaves the others alone.
@every_way
def test_results_errors_and_cancellation_on_loops_in_threads(loop, bridge):
    code = """
errors = []
async def main(k):
    asyncio.get_running_loop().set_exception_handler(lambda _, ctx: errors.append(ctx))
    cancelled = [asyncio.ensure_future(fs._cat_file(f"{URL}/slow{i}")) for i in range(3)]
    await asyncio.sleep(0.02)
    got = await asyncio.gather(
        *(fs._cat_file(f"{URL}/{k}-{i}") for i in range(20)),
        fs._cat_file(f"{URL}/missing"),
        return_exceptions=True,
    )
    assert got[:20] == [f"/{k}-{i}".encode() for i in range(20)], got
    assert type(got[20]) is FileNotFoundError, got[20]
    for t in cancelled:
        t.cancel()
    ended = await asyncio.gather(*cancelled, return_exceptions=True)
    assert all(isinstance(e, asyncio.CancelledError) for e in ended), ended

def worker(k):
    try:
        for _ in range(2):  # a thread's second loop
            loop = new_loop()
            loop.run_until_complete(main(k))
            loop.close()
    except BaseException as e:
        errors.append(e)

ts = [threading.Thread(target=worker, args=(k,)) for k in range(3)]
[t.start() for t in ts]
[t.join() for t in ts]
assert not errors, errors
"""
    assert _run(code, loop, bridge) == ""


# spec: none
# fsfast's own promise: a process ends normally, whatever is still running.
@every_way
def test_the_process_ends_with_calls_in_flight(loop, bridge):
    code = """
loop = new_loop()
async def main():
    return [asyncio.ensure_future(fs._cat_file(f"{URL}/{i}")) for i in range(50)]
tasks = loop.run_until_complete(main())
loop.run_until_complete(asyncio.sleep(0))
import os, logging
logging.disable()  # "Task was destroyed but it is pending!" is asyncio's
"""
    err = _run(code, loop, bridge)
    assert "panicked" not in err, err


# spec: none
# Python's documentation, asyncio-eventloop: call_soon_threadsafe "raises
# RuntimeError if called on a loop that's been closed". Closing a loop under
# running calls loses their results and nothing else.
@every_way
def test_a_loop_closed_under_running_calls(loop, bridge):
    code = """
import logging
logging.disable()
loop = new_loop()
async def main():
    return [asyncio.ensure_future(fs._cat_file(f"{URL}/late{i}")) for i in range(20)]
tasks = loop.run_until_complete(main())
loop.run_until_complete(asyncio.sleep(0))
loop.close()
time.sleep(1.5)
assert not any(t.done() for t in tasks)
# Not through `fs`: calls that a loop abandoned keep their share of its
# concurrency limit, and here they have all of it.
other = fsfast.HTTPFileSystem(asynchronous=True, skip_instance_cache=True)
loop = new_loop()
assert loop.run_until_complete(other._cat_file(f"{URL}/after")) == b"/after"
loop.close()
"""
    err = _run(code, loop, bridge)
    assert "panicked" not in err, err
