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
        if "hang" in self.path:
            time.sleep(1000)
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
# A filesystem of its own: what happens to `fs` is the next test's business.
other = fsfast.HTTPFileSystem(asynchronous=True, skip_instance_cache=True)
loop = new_loop()
assert loop.run_until_complete(other._cat_file(f"{URL}/after")) == b"/after"
loop.close()
"""
    err = _run(code, loop, bridge)
    assert "panicked" not in err, err


# What the abandoned loop tests share. `fs` allows 16 calls at a time, so with
# 40 that never complete every permit is taken and others wait for one.
ABANDON = """
import gc, logging, weakref
logging.disable()
PROACTOR = False

def make_loop():
    loop = new_loop()
    if PROACTOR:  # Windows' default loop cannot watch descriptors
        def add_reader(*args):
            raise NotImplementedError
        loop.add_reader = add_reader
    return loop

def start(loop, n=40):
    async def main():
        tasks = [asyncio.ensure_future(fs._cat_file(f"{URL}/hang{i}")) for i in range(n)]
        await asyncio.sleep(0.1)
        return tasks
    return loop.run_until_complete(main())

def works(tag):
    loop = make_loop()
    async def main():
        return await asyncio.wait_for(fs._cat_file(f"{URL}/{tag}"), 20)
    assert loop.run_until_complete(main()) == f"/{tag}".encode()
    loop.close()
    # From sync code too. It has no timeout of its own: the test's applies.
    assert fs.cat_file(f"{URL}/sync-{tag}") == f"/sync-{tag}".encode()
"""

# How a program can abandon a loop.
ABANDONED = {
    "closed": """
for k in range(3):
    loop = make_loop()
    tasks = start(loop)
    loop.close()
    works(f"after{k}")
    assert not any(t.done() for t in tasks)
""",
    "collected": """
for k in range(3):
    loop = make_loop()
    tasks = start(loop)
    dead = weakref.ref(loop)
    del loop, tasks
    gc.collect()
    assert dead() is None, gc.get_referrers(dead())
    works(f"after{k}")
""",
    "closed in other threads": """
def worker():
    loop = make_loop()
    start(loop, 10)
    loop.close()

for k in range(3):
    ts = [threading.Thread(target=worker) for _ in range(3)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    works(f"after{k}")
""",
    "closed by a thread that goes on using others": """
def worker():
    for k in range(3):
        loop = make_loop()
        start(loop)
        loop.close()
        works(f"after{k}")

errors = []
threading.excepthook = lambda args: errors.append(args.exc_value)
t = threading.Thread(target=worker)
t.start()
t.join()
assert not errors, errors
""",
}


# spec: none
# fsfast's own promise: a call nobody can ever await again is dropped, so it
# gives its share of the filesystem's concurrency limit back.
@pytest.mark.parametrize("how", ABANDONED)
@pytest.mark.parametrize("kind", ["readers", "no-readers"])
@every_way
def test_an_abandoned_loop_gives_back_its_permits(loop, bridge, kind, how):
    if kind == "no-readers" and (loop, bridge) != ("asyncio", "descriptor"):
        pytest.skip("uvloop always has add_reader; the other bridge never asks")
    if loop == "uvloop" and how == "collected":
        # Seen with uvloop 0.24: a loop that has run is referenced by its own
        # open libuv handles until it is closed, with or without fsfast.
        pytest.skip("uvloop never collects an unclosed loop")
    code = ABANDON + f"PROACTOR = {kind == 'no-readers'}\n" + ABANDONED[how]
    err = _run(code, loop, bridge)
    assert "panicked" not in err, err


# spec: none
# Python's documentation, asyncio-eventloop: an open loop that is not running
# runs again later; what is pending on it must still complete then, also after
# a collection and after other loops came and went.
@every_way
def test_a_stopped_loop_keeps_its_calls(loop, bridge):
    code = """
import gc
loop = new_loop()
async def begin():
    return asyncio.gather(*(fs._cat_file(f"{URL}/late{i}") for i in range(5)))
pending = loop.run_until_complete(begin())
del loop
gc.collect()
other = new_loop()
assert other.run_until_complete(fs._cat_file(f"{URL}/other")) == b"/other"
other.close()
gc.collect()
loop = pending.get_loop()
assert loop.run_until_complete(pending) == [f"/late{i}".encode() for i in range(5)]
loop.close()
"""
    assert _run(code, loop, bridge) == ""


# spec: none
# Python's documentation, asyncio-eventloop, loop.call_later: the handle can be
# cancelled. A program that cancels every timer of a loop it goes on using ends
# the pending calls; it must not leave their awaiters waiting for ever.
def test_cancelled_timers_do_not_strand_the_awaiter():
    code = ABANDON + """
PROACTOR = True
loop = make_loop()
tasks = start(loop, 4)
for timer in list(loop._scheduled):
    timer.cancel()
done = loop.run_until_complete(asyncio.wait(tasks, timeout=20))[0]
assert len(done) == 4 and all(t.cancelled() for t in done), done
loop.close()
works("after")
"""
    assert _run(code, "asyncio", "descriptor") == ""


# spec: none
# fsfast's own promise (fork safety): a child that closes the loop it inherited
# leaves the parent's pending calls alone.
@pytest.mark.skipif(not hasattr(os, "fork"), reason="no fork here")
def test_a_child_closing_the_inherited_loop():
    # Only asyncio with the descriptor bridge. Closing an inherited asyncio
    # loop unregisters its self-pipe from the epoll instance the parent shares,
    # so the parent's `call_soon_threadsafe`, which the other bridge uses, no
    # longer wakes it, with or without fsfast. uvloop does not support it.
    code = """
import gc, os, sys, traceback, warnings
warnings.simplefilter("ignore", DeprecationWarning)  # fork with threads
loop = new_loop()
async def begin():
    return asyncio.gather(*(fs._cat_file(f"{URL}/late{i}") for i in range(5)))
pending = loop.run_until_complete(begin())
pid = os.fork()
if pid == 0:
    ok = False
    try:
        try:
            loop.close()
        except ValueError as e:
            # macOS: a child does not inherit a kqueue, and Python closes the
            # object after the fork, so asyncio cannot close the loop there,
            # with or without fsfast.
            if "closed kqueue" not in str(e):
                raise
        gc.collect()
        ok = fs.cat_file(f"{URL}/child") == b"/child"
    except BaseException:
        traceback.print_exc()
    finally:
        sys.stderr.flush()
        os._exit(0 if ok else 1)
assert os.waitpid(pid, 0)[1] == 0
assert loop.run_until_complete(pending) == [f"/late{i}".encode() for i in range(5)]
loop.close()
"""
    _run(code, "asyncio", "descriptor")
