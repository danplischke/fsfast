"""DST Phase 1, Python cheap tier: candidates C1, C3, C4 and C6
(docs/dst/phase1-candidates.md) on ``SimFileSystem``, plus the bridge's
watchdog, signal re-entry and error mapping.

Every test drives the real bridge and Python layer; failpoints
(``py.*`` in the bridge, ``sim.<op>.before|after`` in the simulated store)
pin the interleaving, so each reproduction is deterministic. A test that
reproduces an open finding is marked with :func:`known_finding` (expected
failure; it fails under ``FSFAST_DST_STRICT=1`` and XPASSes - failing the
run - once the bug is fixed, so the marker goes with the fix).

Needs a ``sim`` build: ``scripts/dst/py-sim.sh build && scripts/dst/py-sim.sh test``.
"""

from __future__ import annotations

import asyncio
import errno
import os
import signal
import sys
import threading
import time
import warnings

import pytest

from dst_sim import (
    SimFileSystem,
    SimObjectStoreFileSystem,
    failpoints,
    fp,
    fp_release,
    fp_stats,
    fp_wait,
    known_finding,
    needs_sim,
    watchdog,
    world_name,
)

pytestmark = [needs_sim, pytest.mark.timeout(120)]

if sys.platform == "win32":  # pragma: no cover
    pytest.skip("fork/signal tests are POSIX-only", allow_module_level=True)


def _core():
    from fsfast import _core

    return _core


def _wait_child(pid: int, timeout: float) -> int | None:
    """Exit status of child ``pid``, or ``None`` (child killed) if it did
    not exit within ``timeout`` seconds."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            return os.waitstatus_to_exitcode(status)
        time.sleep(0.02)
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    return None


def _fork():
    with warnings.catch_warnings():
        # "This process is multi-threaded, use of fork() may lead to
        # deadlocks in the child": exactly what is being tested.
        warnings.simplefilter("ignore", DeprecationWarning)
        return os.fork()


# ---------------------------------------------------------------------------
# C1: a child forked while another parent thread is inside a file-object
# operation inherits that file object's state lock held by a thread that
# does not exist in the child: the child's first use of the file deadlocks
# (file.rs RustReader::run; the fork gate only drains *polls*, the state
# lock is held across awaits).


def _c1_setup(fs: SimFileSystem):
    fs.pipe_file("/c1", b"x" * 4096)
    f = fs.open("/c1", "rb", block_size=1024, cache_type="none")
    # The read's first store call parks *after* the state lock is taken.
    fp("sim.read_at.before", "1*pause")
    t = threading.Thread(target=f.read, daemon=True)
    t.start()
    assert fp_wait("sim.read_at.before"), "reader never reached the store"
    return f, t


def test_c1_fork_child_uses_busy_file_object():
    """F-p1-015 (fixed): the child takes the inherited state lock over
    (owned.rs) and reads from a fresh reader at the requested position."""
    fs = SimFileSystem(world=world_name("c1"))
    with failpoints():
        f, t = _c1_setup(fs)
        try:
            pid = _fork()
            if pid == 0:  # child: the file object as the parent left it
                try:
                    f.seek(0)
                    assert f.read(10) == b"x" * 10
                    assert f.tell() == 10
                    os._exit(0)
                except BaseException:
                    os._exit(3)
            status = _wait_child(pid, 10.0)
        finally:
            fp_release("sim.read_at.before")
            t.join(10)
    assert status is not None, "child hung on the inherited file-state lock (killed after 10 s)"
    assert status == 0


def test_c1_fork_child_uses_busy_writer():
    """F-p1-015, writer side: a parent thread is parked inside ``flush()``
    (state lock held) at the fork. In the child, writing must raise the
    forked-writer error (the writer belongs to the parent) instead of
    waiting for the inherited lock, and ``close()`` must return."""
    fs = SimFileSystem(world=world_name("c1w"))
    with failpoints():
        f = fs.open("/c1w", "wb")
        f.write(b"a" * 10)
        fp("sim.write.before", "1*pause")
        t = threading.Thread(target=f.flush, daemon=True)
        t.start()
        try:
            assert fp_wait("sim.write.before"), "flush never reached the store"
            pid = _fork()
            if pid == 0:
                try:
                    try:
                        f.write(b"z")
                        os._exit(5)  # must not be writable in the child
                    except OSError as e:
                        if "fork" not in str(e):
                            os._exit(6)
                    f.close()
                    os._exit(0)
                except BaseException:
                    os._exit(3)
            status = _wait_child(pid, 10.0)
        finally:
            fp_release("sim.write.before")
            t.join(10)
        f.close()
    assert status is not None, "child hung on the inherited writer-state lock (killed after 10 s)"
    assert status == 0
    assert fs.cat_file("/c1w") == b"a" * 10


def test_c1_lockcheck_sees_no_inherited_wait(tmp_path):
    """With the lock checker on, the child's use of the busy file object
    takes the inherited state lock over (F-p1-015, fixed) instead of
    waiting for it: no ``inherited-across-fork`` report, clean exit.
    (Before the fix the checker reported exactly that, naming
    ``py.file.state``, and the child exited 4.)"""
    report = tmp_path / "lockcheck.txt"
    core = _core()
    fs = SimFileSystem(world=world_name("c1lc"))
    old = os.environ.get("FSFAST_LOCKCHECK_FILE")
    os.environ["FSFAST_LOCKCHECK_FILE"] = str(report)
    core._sim_lockcheck("report")
    core._sim_lockcheck_clear()
    try:
        with failpoints():
            f, t = _c1_setup(fs)
            try:
                pid = _fork()
                if pid == 0:
                    try:
                        f.seek(0)
                        f.read(10)
                        os._exit(0)
                    except BaseException:  # the checker's panic
                        os._exit(4)
                status = _wait_child(pid, 20.0)
            finally:
                fp_release("sim.read_at.before")
                t.join(10)
    finally:
        core._sim_lockcheck("off")
        if old is None:
            os.environ.pop("FSFAST_LOCKCHECK_FILE", None)
        else:
            os.environ["FSFAST_LOCKCHECK_FILE"] = old
    assert status is not None, "child hung although the lock checker was on"
    text = report.read_text() if report.exists() else ""
    assert "inherited-across-fork" not in text, text
    assert status == 0, text


# ---------------------------------------------------------------------------
# C3: an async open_write cancelled after its tokio task finished but before
# the event loop resolved it: the result (an open writer) is dropped on the
# loop thread, and the writer's Drop commits in the background - an empty
# object replaces the existing one although the caller was told
# "cancelled" (runtime.rs Task::resolve, file.rs RustWriter Drop).


def _c3_run(fs: SimFileSystem) -> None:
    async def main():
        fp("sim.open_write.before", "1*pause")
        fp("py.async.done", "1*pause")
        fut = fs._rfs.open_write_async("/c3")
        # Let the loop take the second poll and move the op to tokio.
        for _ in range(20):
            await asyncio.sleep(0.01)
        fp_release("sim.open_write.before")
        assert await asyncio.to_thread(fp_wait, "py.async.done"), "open_write never finished"
        fut.cancel()
        await asyncio.sleep(0)  # CancelOnDone runs: the task is already done
        fp_release("py.async.done")
        for _ in range(300):
            await asyncio.sleep(0.01)
            if fp_stats("py.async.resolve.discarded")[0]:
                break
        # The dropped writer's background close, if any.
        for _ in range(200):
            if any(e["op"] in ("close", "write-dropped") for e in fs.sim_log()):
                break
            await asyncio.sleep(0.01)
        assert fut.cancelled()

    asyncio.run(main())


def test_c3_cancelled_result_is_discarded():
    """The interleaving is reached: the finished result is discarded."""
    fs = SimFileSystem(world=world_name("c3a"))
    fs.pipe_file("/c3", b"old")
    fs.sim_clear_log()
    with failpoints():
        _c3_run(fs)
        assert fp_stats("py.async.resolve.discarded")[0] >= 1


@known_finding("F-p1-016", "cancelled async open_write commits an empty object over existing data")
def test_c3_cancelled_open_write_keeps_existing_data():
    fs = SimFileSystem(world=world_name("c3b"))
    fs.pipe_file("/c3", b"old")
    fs.sim_clear_log()
    with failpoints():
        _c3_run(fs)
    log = [e for e in fs.sim_log() if e["op"] == "close" and e["applied"]]
    assert fs.cat_file("/c3") == b"old", f"replaced after cancel; log={log}"


# ---------------------------------------------------------------------------
# C4: an ls in flight across a concurrent mutation stores its pre-mutation
# listing after the mutation invalidated the cache (_objstore.py
# _ls_entries/_store_listing). s3fs has the same race (open decision 6:
# reference parity vs correctness); recorded either way.


@known_finding("F-p1-017", "ls in flight across a mutation caches the pre-mutation listing")
def test_c4_sync_ls_across_mutation():
    w = world_name("c4")
    fs = SimObjectStoreFileSystem(world=w)
    fs.pipe_file("bkt/d/a", b"1")
    with failpoints():
        fp("sim.ls.after", "1*pause")
        t = threading.Thread(target=fs.ls, args=("bkt/d",), daemon=True)
        t.start()
        assert fp_wait("sim.ls.after")
        fs.pipe_file("bkt/d/b", b"2")  # invalidates bkt/d
        fp_release("sim.ls.after")
        t.join(10)
    fresh = SimObjectStoreFileSystem(world=w, use_listings_cache=False)
    assert fresh.ls("bkt/d") == ["bkt/d/a", "bkt/d/b"]
    assert fs.ls("bkt/d") == fresh.ls("bkt/d"), "stale listing cached"


@known_finding("F-p1-017", "async ls in flight across a mutation caches the pre-mutation listing")
def test_c4_async_ls_across_mutation():
    w = world_name("c4a")
    fs = SimObjectStoreFileSystem(world=w)
    fs.pipe_file("bkt/d/a", b"1")

    async def main():
        fp("sim.ls.after", "1*pause")
        task = asyncio.ensure_future(fs._ls("bkt/d"))
        assert await asyncio.to_thread(fp_wait, "sim.ls.after")
        await fs._pipe_file("bkt/d/b", b"2")
        fp_release("sim.ls.after")
        await task

    with failpoints():
        asyncio.run(main())
    assert fs.ls("bkt/d") == fs.ls("bkt/d", refresh=True), "stale listing cached"


# ---------------------------------------------------------------------------
# C6: a spooled (autocommit=False) write whose commit fails must keep its
# data, so a retried commit() uploads it (F-p1-018, fixed: the spool used to
# be dropped before the upload and the retry returned silently).


def test_c6_failed_commit_then_retry():
    fs = SimFileSystem(world=world_name("c6"))
    fs.pipe_file("/c6", b"old")
    f = fs.open("/c6", "wb", autocommit=False)
    f.write(b"new data")
    f.close()
    with failpoints():
        fp("sim.open_write.before", "1*error(io)")
        with pytest.raises(OSError):
            f.commit()
    # The caller retries the commit: it must either upload or raise.
    try:
        f.commit()
    except OSError:
        return  # raising is an acceptable outcome
    assert fs.cat_file("/c6") == b"new data", "commit() returned but the data is gone"


def test_c6_failed_commit_keeps_spool_until_retry_succeeds():
    """F-p1-018 regression: the failed commit leaves the data spooled, the
    retry uploads it (s3fs keeps its buffer the same way), and the spool is
    removed once the upload succeeded."""
    fs = SimFileSystem(world=world_name("c6r"))
    fs.pipe_file("/c6", b"old")
    f = fs.open("/c6", "wb", autocommit=False)
    f.write(b"new data")
    f.close()
    spool_name = f._spool.name
    with failpoints():
        fp("sim.open_write.before", "1*error(io)")
        with pytest.raises(OSError):
            f.commit()
    assert os.path.exists(spool_name), "failed commit deleted the spooled data"
    assert fs.cat_file("/c6") == b"old"
    f.commit()
    assert fs.cat_file("/c6") == b"new data"
    assert not os.path.exists(spool_name), "spool leaked after a successful commit"
    f.commit()  # already committed: a no-op
    assert fs.cat_file("/c6") == b"new data"


def test_c6_failed_commit_then_discard_removes_spool():
    fs = SimFileSystem(world=world_name("c6x"))
    fs.pipe_file("/c6", b"old")
    f = fs.open("/c6", "wb", autocommit=False)
    f.write(b"new data")
    f.close()
    spool_name = f._spool.name
    with failpoints():
        fp("sim.open_write.before", "1*error(io)")
        with pytest.raises(OSError):
            f.commit()
    f.discard()
    assert not os.path.exists(spool_name)
    with pytest.raises(ValueError):
        f.commit()
    assert fs.cat_file("/c6") == b"old"


def test_c6_discard_then_commit_raises():
    """The neighbour that works: commit after discard raises (s3fs parity)."""
    fs = SimFileSystem(world=world_name("c6d"))
    fs.pipe_file("/c6", b"old")
    f = fs.open("/c6", "wb", autocommit=False)
    f.write(b"new")
    f.close()
    f.discard()
    with pytest.raises(ValueError):
        f.commit()
    assert fs.cat_file("/c6") == b"old"


# ---------------------------------------------------------------------------
# watchdog, signal re-entry, error mapping


def test_watchdog_writes_a_case_for_a_stuck_sync_call():
    core = _core()
    fs = SimFileSystem(world=world_name("wd"))
    fs.pipe_file("/wd", b"x")
    with failpoints(), watchdog(timeout=0.3) as case_dir:
        fp("sim.info.before", "1*pause")
        t = threading.Thread(target=fs.info, args=("/wd",), daemon=True)
        t.start()
        assert fp_wait("sim.info.before")
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline and not core._sim_watchdog_cases():
            time.sleep(0.05)
        cases = core._sim_watchdog_cases()
        fp_release("sim.info.before")
        t.join(10)
    assert cases, "no watchdog case for a sync call stuck past the timeout"
    files = os.listdir(case_dir)
    assert files
    text = open(os.path.join(case_dir, files[0])).read()
    assert "sim.info.before" in text, text


def test_signal_handler_reentering_a_busy_file_does_not_hang():
    """A signal handler that touches a file object whose read is in
    progress on the same thread either works or raises; it never waits for
    the lock its own thread holds."""
    fs = SimFileSystem(world=world_name("sig"))
    fs.pipe_file("/sig", b"y" * 4096)
    f = fs.open("/sig", "rb", block_size=1024, cache_type="none")
    seen: list[object] = []

    def handler(signum, frame):
        try:
            seen.append(f.tell())
        except RuntimeError as e:
            seen.append(e)

    old = signal.signal(signal.SIGALRM, handler)
    try:
        with failpoints(), watchdog(timeout=30):
            fp("sim.read_at.before", "1*pause")
            releaser = threading.Thread(
                target=lambda: (fp_wait("sim.read_at.before"), time.sleep(0.3), fp_release("sim.read_at.before")),
                daemon=True,
            )
            releaser.start()
            signal.setitimer(signal.ITIMER_REAL, 0.1)
            try:
                data = f.read()
            except RuntimeError as e:  # the handler's error propagated
                data = e
            releaser.join(10)
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, old)
    assert seen, "the handler never ran"
    assert data == b"y" * 4096 or isinstance(data, RuntimeError)
    for s in seen:
        assert isinstance(s, (int, RuntimeError))


_KINDS = [
    ("not_found", FileNotFoundError, errno.ENOENT),
    ("permission_denied", PermissionError, errno.EACCES),
    ("already_exists", FileExistsError, errno.EEXIST),
    ("is_a_directory", IsADirectoryError, errno.EISDIR),
    ("not_a_directory", NotADirectoryError, errno.ENOTDIR),
    ("timeout", TimeoutError, errno.ETIMEDOUT),
    ("connection_failed", ConnectionError, errno.ECONNRESET),
    ("invalid_input", ValueError, None),
    ("unsupported", NotImplementedError, None),
    ("io", OSError, errno.EIO),
]


@pytest.mark.parametrize("kind,exc,code", _KINDS, ids=[k for k, _, _ in _KINDS])
def test_injected_errors_map_to_python_exceptions(kind, exc, code):
    fs = SimFileSystem(world=world_name("err"))
    fs.pipe_file("/e", b"x")
    with failpoints():
        fp("sim.cat_file.before", f"1*error({kind})")
        with pytest.raises(exc) as ei:
            fs.cat_file("/e")
        if code is not None:
            assert ei.value.errno == code
        assert fp_stats("sim.cat_file.before")[1] == 1
    # The failpoint fired once; the store is unharmed.
    assert fs.cat_file("/e") == b"x"


def test_injected_fault_after_apply_is_logged_as_applied():
    """``sim.<op>.after`` reports an error for a call the store applied:
    the caller sees a failure, the ground-truth log says it happened."""
    fs = SimFileSystem(world=world_name("aft"))
    fs.sim_clear_log()
    with failpoints():
        fp("sim.pipe_file.after", "1*error(timeout)")
        with pytest.raises(TimeoutError):
            fs.pipe_file("/aft", b"z")
    assert fs.cat_file("/aft") == b"z"
    entries = [e for e in fs.sim_log() if e["op"] == "pipe_file"]
    assert entries, fs.sim_log()
    assert entries[0]["applied"] and entries[0]["injected"], entries

