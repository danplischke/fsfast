#!/usr/bin/env python3
"""One Python implementation against one target: the W1-W8 workloads and
the C1-C4 cells of the HTTP client.

``bench/run.py`` starts this script in a fresh interpreter for every
(target, implementation) pair so caches, event loops, connection pools and
memory never leak from one implementation into the next::

    python bench/pyworker.py --target s3 --impl reference --root BUCKET \\
        --params '{"size": ...}'

It prints one JSON document (``{"impl", "target", "results": [...], ...}``)
on stdout; progress goes to stderr. Every workload uses the plain fsspec API
a user would call (``cat_file``, ``open``, ``cat``, ``pipe``, ``info``,
``ls``, ``find``, ``cat_ranges``, ``copy``, ``rm``), so fsfast's classes and
the reference implementations run exactly the same code. Results are
verified (byte and entry counts) so a broken implementation cannot report a
fast but wrong number.
"""

from __future__ import annotations

import argparse
import collections
import gc
import hashlib
import json
import os
import random
import resource
import shlex
import shutil
import ssl
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent))
from benchcfg import (
    CLIENT_CELLS,
    FTP_TARGETS,
    HTTP_CLIENT_ENV,
    PUBLIC,
    PUBLIC_SMALL,
    STATUS_PATH,
    STREAM_SEGMENT,
    TLS_TARGETS,
    WORKLOADS,
    Params,
    base,
    fsfast_options,
    ftp_variable,
    http_client,
    mount_var,
    one_connection,
    peak_rss_mib,
    pick_large,
    real_root,
    smb_share,
    storage_options,
)

#: Targets with real directories (parents must exist before writing).
HIERARCHICAL = {"local", "memory", "smb", "smb-enc", "sftp", *FTP_TARGETS}
#: Targets whose root is a bucket/container.
BUCKETS = {"s3", "gcs", "azure"}

DESCRIPTIONS = {(w, n): d for w, n, d in WORKLOADS + CLIENT_CELLS}


@dataclass
class FromChild:
    """An iteration that a child process ran and timed."""

    seconds: float
    cpu: float
    value: Any


class Unsupported(Exception):
    """The implementation does not offer the operation."""


def log(msg: str) -> None:
    print(f"[pyworker] {msg}", file=sys.stderr, flush=True)


def make_competitor(target: str, impl: str, root: str, like: Any = None) -> Any:
    """The fast competitors (``competitors.py``), which are made for one
    root: obstore and OpenDAL for a bucket, a mount for its directory.
    ``like`` is an earlier one, whose bucket functions are taken over.

    Neither makes buckets, the reference does, in a process of its own: its
    imports and objects would be found in the peak memory of this one."""
    from competitors import MountFS, ObstoreFS, OpendalFS

    if target in FTP_TARGETS:
        import ftp_competitors

        opts = storage_options(target)
        if opts.pop("tls", False):
            opts["ca"] = os.environ[ftp_variable(target, "TLS_CA")]
        return ftp_competitors.make(impl, opts, not target.startswith("ftp-list"))
    if impl == "mount":
        drop = os.environ.get(
            "FSFAST_BENCH_DROP_CACHES",
            "sudo -n sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'",
        )
        return MountFS(os.environ[mount_var(target)], shlex.split(drop))
    kind = base(target).removesuffix("-public")
    buckets: dict[str, Any] = {}
    if like is not None:
        buckets = {"make_bucket": like.make_bucket, "remove_bucket": like.remove_bucket}
    elif kind in BUCKETS and target not in PUBLIC and not real_root(target):
        buckets = {
            "make_bucket": lambda b: bucket_in_child(target, "make", b),
            "remove_bucket": lambda b: bucket_in_child(target, "remove", b),
        }
    cls = OpendalFS if impl == "opendal" else ObstoreFS
    return cls(
        kind,
        root,
        storage_options(target),
        target in PUBLIC or bool(real_root(target)),
        **buckets,
    )


def bucket_in_child(target: str, what: str, bucket: str) -> None:
    """``--bucket make`` or ``remove``, by the reference implementation."""
    cmd = [sys.executable, __file__, "--target", target, "--impl", "reference"]
    cmd += ["--root", bucket, "--bucket", what]
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)


def make_fs(target: str, impl: str, extra: dict[str, Any] | None = None) -> Any:
    """The filesystem instance for ``impl`` (fsfast / reference / sshfs).

    ``extra`` storage options are added to the target's (``bench/sweep.py``
    sweeps knobs this way)."""
    opts = {**storage_options(target), **(extra or {})}
    if impl == "fsfast":
        opts = {**fsfast_options(target), **opts}
    target = base(target).removesuffix("-public")
    if impl == "fsfast":
        import fsfast

        cls = {
            "local": fsfast.LocalFileSystem,
            "memory": fsfast.MemoryFileSystem,
            "http": fsfast.HTTPFileSystem,
            "s3": fsfast.S3FileSystem,
            "gcs": fsfast.GCSFileSystem,
            "azure": fsfast.AzureBlobFileSystem,
            "smb": fsfast.SMBFileSystem,
            "smb-enc": fsfast.SMBFileSystem,
            "sftp": fsfast.SFTPFileSystem,
            **{t: fsfast.FTPFileSystem for t in FTP_TARGETS},
        }[target]
        if target in ("s3", "gcs", "azure"):
            # What is measured are requests, not remembered answers.
            opts.setdefault("info_expiry_time", 0)
        return cls(skip_instance_cache=True, **opts)
    if impl == "sshfs":
        import sshfs

        host = opts.pop("host")
        return sshfs.SSHFileSystem(
            host, known_hosts=None, skip_instance_cache=True, **opts
        )
    if impl != "reference":
        raise SystemExit(f"unknown impl {impl!r}")
    if target == "local":
        from fsspec.implementations.local import LocalFileSystem

        return LocalFileSystem(skip_instance_cache=True)
    if target == "memory":
        from fsspec.implementations.memory import MemoryFileSystem

        return MemoryFileSystem(skip_instance_cache=True)
    if target == "http":
        from fsspec.implementations.http import HTTPFileSystem

        return HTTPFileSystem(skip_instance_cache=True)
    if target == "s3":
        import s3fs

        return s3fs.S3FileSystem(skip_instance_cache=True, **opts)
    if target == "gcs":
        os.environ.setdefault("GCSFS_EXPERIMENTAL_ZB_HNS_SUPPORT", "false")
        import gcsfs

        return gcsfs.GCSFileSystem(skip_instance_cache=True, **opts)
    if target == "azure":
        import adlfs

        return adlfs.AzureBlobFileSystem(skip_instance_cache=True, **opts)
    if target in ("smb", "smb-enc"):
        from fsspec.implementations.smb import SMBFileSystem

        return SMBFileSystem(skip_instance_cache=True, **opts)
    if target in FTP_TARGETS:
        from fsspec.implementations.ftp import FTPFileSystem

        return FTPFileSystem(skip_instance_cache=True, **opts)
    if target == "sftp":
        from fsspec.implementations.sftp import SFTPFileSystem

        host = opts.pop("host")
        return SFTPFileSystem(host, skip_instance_cache=True, **opts)
    raise SystemExit(f"unknown target {target!r}")


def summarize(
    times: list[float], cpus: list[float], nbytes: int, ops: int, items: int | None
) -> dict[str, Any]:
    """The result fields shared with ``fsf bench --json``."""
    best, med = min(times), statistics.median(times)
    out: dict[str, Any] = {
        "iterations": len(times),
        "times_s": [round(t, 6) for t in times],
        "best_s": round(best, 6),
        "median_s": round(med, 6),
        "bytes_per_iter": nbytes,
        "ops_per_iter": ops,
        "mb_per_s": (
            {"best": nbytes / best / 1e6, "median": nbytes / med / 1e6}
            if nbytes
            else None
        ),
        "ops_per_s": {"best": ops / best, "median": ops / med},
        "cpu_s": {
            "best": round(min(cpus), 6),
            "median": round(statistics.median(cpus), 6),
        },
    }
    if items is not None:
        out["items_per_iter"] = items
        out["items_per_s"] = {"best": items / best, "median": items / med}
    return out


def cpu_now() -> float:
    """User + system CPU seconds of this process (every thread: Rust
    runtime workers, fsspec's IO thread, the main thread)."""
    r = resource.getrusage(resource.RUSAGE_SELF)
    return r.ru_utime + r.ru_stime


def parse_status(text: str) -> tuple[int, int]:
    """(connections accepted, requests) of nginx's ``stub_status``."""
    accepted, _handled, requests = map(int, text.splitlines()[2].split())
    return accepted, requests


class ServerCounter:
    """Requests and connections as the web server in front of a target counts
    them, for every implementation alike, and the protocol of each request as
    it logs it. ``None`` where no such server is."""

    def __init__(self, target: str, root: str) -> None:
        self.url: str | None = None
        which = "BENCH" if base(target) == "http" else "FRONT"
        log_file = os.environ.get(f"FSFAST_TEST_WEB_{which}_LOG")
        self.log = Path(log_file) if log_file else None
        origin = root if base(target) == "http" else None
        if target in TLS_TARGETS and not real_root(target) and origin is None:
            origin = os.environ[f"FSFAST_TEST_WEB_{base(target).upper()}_ENDPOINT"]
        if not origin:
            return
        u = urlsplit(origin)
        self.url = f"{u.scheme}://{u.netloc}{STATUS_PATH}"
        handlers: list[Any] = [urllib.request.ProxyHandler({})]
        if u.scheme == "https":
            ctx = ssl.create_default_context(cafile=os.environ["FSFAST_TEST_WEB_CA"])
            handlers.append(urllib.request.HTTPSHandler(context=ctx))
        self.open = urllib.request.build_opener(*handlers).open
        if self.read() is None:
            self.url = None

    def read(self) -> tuple[int, int, int] | None:
        """(connections, requests, length of the log) so far."""
        if self.url is None:
            return None
        try:
            end = self.log.stat().st_size if self.log else 0
            with self.open(self.url, timeout=10) as r:
                return (*parse_status(r.read().decode()), end)
        except (OSError, ValueError, IndexError):
            return None

    def protocols(self, start: int) -> dict[str, int]:
        """Requests per protocol logged from ``start`` on. The server writes
        a line when it is done with a request, so the last may be missing."""
        if self.log is None:
            return {}
        with open(self.log, "rb") as f:
            f.seek(start)
            lines = f.read().decode(errors="replace").splitlines()
        return dict(collections.Counter(x.split()[0] for x in lines if x.strip()))

    def since(self, before: tuple[int, int, int] | None) -> dict[str, Any]:
        """The counts of what happened after ``before``. This reading is
        itself one request on one connection."""
        now = self.read()
        if before is None or now is None:
            return {}
        counts: dict[str, Any] = {
            "server_connections": now[0] - before[0] - 1,
            "server_requests": now[1] - before[1] - 1,
        }
        if protocols := self.protocols(before[2]):
            counts["server_protocols"] = protocols
        return counts


class Worker:
    def __init__(
        self, target: str, impl: str, root: str, p: Params, disk_root: str | None
    ) -> None:
        #: The target with its protocol; ``target`` below is the service.
        self.full_target = target
        self.server = ServerCounter(target, root)
        target = base(target)
        self.target, self.impl, self.root, self.p = target, impl, root, p
        #: http: the server's document directory for ``root`` (setup writes
        #: go straight to disk, the server has no fast bulk upload).
        self.disk_root = Path(disk_root) if disk_root else None
        #: Removed by cleanup() only if it was not there before.
        self.owns_disk_root = bool(self.disk_root) and not self.disk_root.exists()
        self.fs: Any = None
        self.fs = self.new_fs()
        self.results: list[dict[str, Any]] = []
        self.chunk = random.Random(p.seed).randbytes(p.chunk)
        self.small = (
            self.chunk[: p.small_size]
            if p.small_size <= p.chunk
            else os.urandom(p.small_size)
        )
        self._large: str | None = None
        self._small: list[str] | None = None
        self.tmpdir = Path(
            tempfile.mkdtemp(
                prefix="fsbench-", dir="/dev/shm" if os.path.isdir("/dev/shm") else None
            )
        )

    def new_fs(self, extra: dict[str, Any] | None = None) -> Any:
        competitors = ("obstore", "opendal", "mount", "ftplib", "pycurl", "aioftp")
        if self.impl in competitors:
            return make_competitor(self.full_target, self.impl, self.root, self.fs)
        return make_fs(self.full_target, self.impl, extra)

    # -- paths and setup --------------------------------------------------

    def path(self, rel: str) -> str:
        return f"{self.root}/{rel}"

    def makedirs(self, rel: str) -> None:
        if self.target in HIERARCHICAL:
            self.fs.makedirs(self.path(rel), exist_ok=True)
        elif self.disk_root is not None:
            (self.disk_root / rel).mkdir(parents=True, exist_ok=True)

    def create_root(self) -> None:
        if self.target in BUCKETS:
            if not real_root(self.target):
                self.fs.mkdir(self.root)
        elif self.target in HIERARCHICAL:
            self.fs.makedirs(self.root, exist_ok=True)
        elif self.disk_root is not None:
            self.disk_root.mkdir(parents=True, exist_ok=True)

    def cleanup(self) -> None:
        try:
            if self.disk_root is None:
                self.fs.rm(self.root, recursive=True)
            elif self.owns_disk_root and self.disk_root.exists():
                shutil.rmtree(self.disk_root)
        except Exception as e:  # noqa: BLE001 - run.py sweeps leftovers with fsf
            log(f"cleanup of {self.root} failed: {type(e).__name__}: {e}")
        for f in self.tmpdir.iterdir():
            f.unlink()
        self.tmpdir.rmdir()

    def drop(self, rel: str, files: list[str]) -> None:
        """Remove a workload's data once it is done (untimed), so later
        workloads run against a bucket/directory of the same size as
        ``fsf bench``'s (emulators slow down as a bucket grows)."""
        try:
            if self.disk_root is not None:
                path = self.disk_root / rel
                if path.is_dir():
                    shutil.rmtree(path)
                else:
                    path.unlink(missing_ok=True)
            elif self.target in HIERARCHICAL:
                self.fs.rm(self.path(rel), recursive=True)
            elif files:
                self.fs.rm(files)
        except Exception as e:  # noqa: BLE001 - cleanup() removes the rest
            log(f"removing {rel} failed: {type(e).__name__}: {e}")
        self.invalidate()

    def write_large(self, rel: str, size: int) -> None:
        """Write ``size`` bytes (``chunk`` repeated) through ``open('wb')``."""
        n, rest = divmod(size, len(self.chunk))
        if self.disk_root is not None:
            with open(self.disk_root / rel, "wb") as f:
                f.writelines(self.chunk for _ in range(n))
                f.write(self.chunk[:rest])
            return
        with self.fs.open(self.path(rel), "wb") as f:
            for _ in range(n):
                f.write(self.chunk)
            if rest:
                f.write(self.chunk[:rest])

    def write_many(self, rels: list[str], data: bytes) -> None:
        if self.disk_root is not None:
            for r in rels:
                (self.disk_root / r).write_bytes(data)
            return
        self.fs.pipe({self.path(r): data for r in rels})

    def large(self) -> str:
        if self._large is None:
            log(f"setup: {self.p.size} B object")
            self.makedirs("large")
            self.write_large("large/data.bin", self.p.size)
            self._large = self.path("large/data.bin")
        return self._large

    def small_files(self) -> list[str]:
        if self._small is None:
            log(f"setup: {self.p.small_count} small files")
            self.makedirs("small")
            rels = [f"small/f{i:06d}" for i in range(self.p.small_count)]
            self.write_many(rels, self.small)
            self._small = [self.path(r) for r in rels]
        return self._small

    # -- the timing loop --------------------------------------------------

    def invalidate(self) -> None:
        try:
            self.fs.invalidate_cache()
        except Exception as e:
            if self.impl == "mount":
                raise  # with a warm page cache its reads would measure memory
            log(f"invalidate_cache: {type(e).__name__}: {e}")

    def measure(
        self,
        wid: str,
        name: str,
        body: Callable[[Any], Any],
        *,
        nbytes: int,
        ops: int,
        items: int | None = None,
        prepare: Callable[[int], Any] = lambda it: None,
        verify: Callable[[Any, Any], None] = lambda ctx, out: None,
        teardown: Callable[[Any], None] = lambda ctx: None,
        params: dict[str, Any] | None = None,
        method: str | None = None,
    ) -> None:
        """Run ``warmup`` untimed and ``repeat`` timed iterations of ``body``.

        ``prepare(it)`` (untimed) returns the iteration's context, ``body``
        is timed, ``verify`` checks the result (untimed) and ``teardown``
        removes what the iteration created (untimed)."""
        res: dict[str, Any] = {
            "workload": wid,
            "name": name,
            "description": DESCRIPTIONS.get((wid, name), ""),
            "impl": self.impl,
            "params": params or {},
            "warmup": self.p.warmup,
        }
        if method:
            res["method"] = method
        times: list[float] = []
        cpus: list[float] = []
        stats = None
        try:
            for it in range(self.p.warmup + self.p.repeat):
                ctx = prepare(it)
                self.invalidate()
                gc.collect()
                before = self.server.read()
                if hasattr(self.fs, "reset_stats"):
                    self.fs.reset_stats()
                c0, t0 = cpu_now(), time.perf_counter()
                out = body(ctx)
                t, c = time.perf_counter() - t0, cpu_now() - c0
                if isinstance(out, FromChild):
                    t, c, out = out.seconds, out.cpu, out.value
                # C1's body has put a new object here.
                if hasattr(self.fs, "reset_stats"):
                    stats = self.fs.stats()
                counts = self.server.since(before)
                verify(ctx, out)
                del out
                teardown(ctx)
                if it >= self.p.warmup:
                    times.append(t)
                    cpus.append(c)
            res.update(summarize(times, cpus, nbytes, ops, items))
            if stats is not None:
                res["stats_last_iter"] = compact_stats(stats)
                if isinstance(stats, dict) and stats.get("source") == "wire":
                    res["requests"] = stats["requests"]
            res.update(counts)
            log(
                f"{wid} {name}: best {min(times):.4f}s median {statistics.median(times):.4f}s"
            )
        except Unsupported as e:
            res["unsupported"] = str(e)
            log(f"{wid} {name}: unsupported: {e}")
        except NotImplementedError as e:
            res["unsupported"] = f"NotImplementedError: {e}".rstrip(": ")
            log(f"{wid} {name}: unsupported: {res['unsupported']}")
        except Exception as e:  # noqa: BLE001 - recorded, the next workload still runs
            res["error"] = f"{type(e).__name__}: {e}"[:2000]
            res["traceback"] = traceback.format_exc(limit=8)[-4000:]
            log(f"{wid} {name}: ERROR {res['error']}")
        self.results.append(res)

    # -- workloads --------------------------------------------------------

    def w1(self) -> None:
        p = self.large()
        size = self.p.size

        def check(_ctx: Any, n: int) -> None:
            expect(n, size, "bytes")

        self.measure(
            "W1",
            "seq-read",
            lambda _: len(self.fs.cat_file(p)),
            nbytes=size,
            ops=1,
            verify=check,
            params={"size": size},
        )
        if method := getattr(self.fs, "large_read_method", None):
            self.results[-1]["method"] = method

        if self.target in FTP_TARGETS:
            local = str(self.tmpdir / "w1-get.bin")

            def get(_: Any) -> int:
                self.fs.get_file(p, local)
                return os.path.getsize(local)

            self.measure(
                "W1",
                "seq-get",
                get,
                nbytes=size,
                ops=1,
                verify=check,
                params={"size": size},
            )
            Path(local).unlink(missing_ok=True)

        def via_open(_: Any) -> int:
            total = 0
            with self.fs.open(p, "rb") as f:
                while True:
                    b = f.read(self.p.chunk)
                    if not b:
                        return total
                    total += len(b)

        self.measure(
            "W1",
            "seq-read-open",
            via_open,
            nbytes=size,
            ops=1,
            verify=check,
            params={"size": size, "read_size": self.p.chunk},
        )

    def w2(self) -> None:
        size = self.p.size
        self.makedirs("w2")
        rel = lambda it: f"w2/it{it:04d}.bin"

        if self.target == "http":
            # fsspec's HTTPFileSystem cannot open files for writing; both
            # implementations upload from a local file with PUT.
            src = self.tmpdir / "w2-src.bin"
            with open(src, "wb") as f:
                f.writelines(self.chunk for _ in range(size // len(self.chunk)))
                f.write(self.chunk[: size % len(self.chunk)])

            def body(it: int) -> None:
                self.fs.put_file(str(src), self.path(rel(it)), method="put")

            method = "put_file (PUT) from a local file"
        else:

            def body(it: int) -> None:
                self.write_large_timed(self.path(rel(it)), size)

            method = getattr(self.fs, "large_write_method", None)

        def verify(it: int, _out: Any) -> None:
            if it == 0:
                expect(self.fs.info(self.path(rel(it)))["size"], size, "bytes")

        def teardown(it: int) -> None:
            if self.disk_root is not None:
                (self.disk_root / rel(it)).unlink(missing_ok=True)
            else:
                self.fs.rm_file(self.path(rel(it)))

        self.measure(
            "W2",
            "seq-write",
            body,
            nbytes=size,
            ops=1,
            prepare=lambda it: it,
            verify=verify,
            teardown=teardown,
            params={"size": size, "write_size": self.p.chunk},
            method=method,
        )

    def write_large_timed(self, path: str, size: int) -> None:
        n, rest = divmod(size, len(self.chunk))
        with self.fs.open(path, "wb") as f:
            for _ in range(n):
                f.write(self.chunk)
            if rest:
                f.write(self.chunk[:rest])

    def w3(self) -> None:
        paths = self.small_files()
        n, sz = self.p.small_count, self.p.small_size

        def verify(_ctx: Any, out: dict[str, bytes]) -> None:
            expect(len(out), n, "files")
            expect(sum(len(v) for v in out.values()), n * sz, "bytes")

        self.measure(
            "W3",
            "small-read",
            lambda _: self.fs.cat(paths),
            nbytes=n * sz,
            ops=n,
            verify=verify,
            params={"count": n, "file_size": sz},
        )
        self.drop("small", paths)
        self._small = None

    def w4(self) -> None:
        n, sz = self.p.small_count, self.p.small_size
        self.makedirs("w4")

        def prepare(it: int) -> tuple[str, dict[str, bytes]]:
            d = f"w4/it{it:04d}"
            self.makedirs(d)
            return d, {self.path(f"{d}/f{i:06d}"): self.small for i in range(n)}

        def verify(ctx: tuple[str, dict[str, bytes]], _out: Any) -> None:
            if ctx[0].endswith("0000"):
                self.invalidate()
                expect(len(self.fs.find(self.path(ctx[0]))), n, "files")

        def teardown(ctx: tuple[str, dict[str, bytes]]) -> None:
            if (
                self.disk_root is not None
            ):  # http has no rm: remove on the server's disk
                shutil.rmtree(self.disk_root / ctx[0])
            else:
                self.fs.rm(list(ctx[1]))

        self.measure(
            "W4",
            "small-write",
            lambda ctx: self.fs.pipe(ctx[1]),
            nbytes=n * sz,
            ops=n,
            prepare=prepare,
            verify=verify,
            teardown=teardown,
            params={"count": n, "file_size": sz},
        )

    def w5(self) -> None:
        n, ni = self.p.ls_entries, self.p.info_count
        # info() runs on its own info_count-file directory (as fsf's W5
        # info group does): emulators answer info() slower in a bigger
        # bucket, so both see the same bucket size.
        log(f"setup: {ni} files for info()")
        self.makedirs("info")
        irels = [f"info/f{i:06d}" for i in range(ni)]
        self.write_many(irels, self.small[:100])
        infos = [self.path(r) for r in irels]

        def info_loop(_: Any) -> int:
            info = self.fs.info
            k = 0
            for q in infos:
                if info(q)["type"] != "file":
                    raise AssertionError(f"{q}: not a file")
                k += 1
            return k

        self.measure(
            "W5",
            "metadata-info",
            info_loop,
            nbytes=0,
            ops=ni,
            verify=lambda _c, k: expect(k, ni, "info calls"),
            params={"count": ni},
        )
        self.drop("info", infos)

        log(f"setup: {n}-entry directory")
        self.makedirs("meta")
        rels = [f"meta/f{i:06d}" for i in range(n)]
        self.write_many(rels, self.small[:100])
        d = self.path("meta")
        self.measure(
            "W5",
            "metadata-ls",
            lambda _: self.fs.ls(d, detail=True),
            nbytes=0,
            ops=1,
            items=n,
            verify=lambda _c, out: expect(len(out), n, "entries"),
            params={"entries": n},
        )
        self.measure(
            "W5",
            "metadata-find",
            lambda _: self.fs.find(d),
            nbytes=0,
            ops=1,
            items=n,
            verify=lambda _c, out: expect(len(out), n, "entries"),
            params={"entries": n},
        )
        self.drop("meta", [self.path(r) for r in rels])

    def w6(self) -> None:
        if self.impl == "sshfs":
            # sshfs's _cat_file ignores start/end: every "range" would be the
            # whole object, and cat_ranges gathers them all at once (500 x
            # 256 MiB in memory). Not run.
            self.results.append(
                {
                    "workload": "W6",
                    "name": "random-read",
                    "impl": self.impl,
                    "unsupported": "sshfs's _cat_file ignores start/end (returns the whole object)",
                }
            )
            return
        p = self.large()
        size, ln, k = self.p.size, self.p.range_size, self.p.ranges

        def prepare(it: int) -> tuple[list[int], list[int]]:
            rng = random.Random(self.p.seed + it)
            starts = [rng.randrange(0, size - ln + 1) for _ in range(k)]
            return starts, [s + ln for s in starts]

        def verify(_ctx: Any, out: list[Any]) -> None:
            for o in out:
                if isinstance(o, BaseException):
                    raise o
            expect(sum(len(o) for o in out), k * ln, "bytes")

        self.measure(
            "W6",
            "random-read",
            lambda ctx: self.fs.cat_ranges([p] * k, ctx[0], ctx[1]),
            nbytes=k * ln,
            ops=k,
            prepare=prepare,
            verify=verify,
            params={"size": size, "range_size": ln, "ranges": k, "seed": self.p.seed},
        )
        self.drop("large", [p])
        self._large = None

    def w7(self) -> None:
        n, sz = self.p.copy_count, self.p.copy_size
        log(f"setup: {n} x {sz} B copy sources")
        self.makedirs("copy/src")
        data = (self.chunk * (sz // len(self.chunk) + 1))[:sz]
        srcs_rel = [f"copy/src/f{i:04d}" for i in range(n)]
        self.write_many(srcs_rel, data)
        srcs = [self.path(r) for r in srcs_rel]
        del data
        if self.target == "http":
            raise_unsupported = (
                "fsspec's HTTPFileSystem has no cp_file (and no rm to clean up)"
            )
        else:
            raise_unsupported = None
        method = ["copy(list, list)"]

        def prepare(it: int) -> tuple[str, list[str]]:
            d = f"copy/it{it:04d}"
            self.makedirs(d)
            return d, [self.path(f"{d}/f{i:04d}") for i in range(n)]

        def body(ctx: tuple[str, list[str]]) -> None:
            if raise_unsupported:
                raise Unsupported(raise_unsupported)
            # The first (warm-up) iteration finds what the implementation
            # offers, falling back as a user would: fsspec's smb copy()
            # takes one pair only (server-side smbclient.copyfile); fsspec's
            # sftp has no cp_file at all, so the files go through the client.
            if method[0] == "copy(list, list)":
                try:
                    self.fs.copy(srcs, ctx[1])
                    return
                except (NotImplementedError, TypeError, AttributeError) as e:
                    log(
                        f"copy(list, list) failed ({type(e).__name__}: {e}); trying copy() per file"
                    )
                    done = [t for t in ctx[1] if self.fs.exists(t)]
                    if done:
                        self.fs.rm(done)
                    method[0] = "copy() per file"
            if method[0] == "copy() per file":
                try:
                    for s, t in zip(srcs, ctx[1]):
                        self.fs.copy(s, t)
                    return
                except (NotImplementedError, TypeError, AttributeError) as e:
                    log(
                        f"copy() failed ({type(e).__name__}: {e}); client-side copy instead"
                    )
                    method[0] = "client-side cat_file + pipe_file (no cp_file)"
            for s, t in zip(srcs, ctx[1]):
                self.fs.pipe_file(t, self.fs.cat_file(s))

        def verify(ctx: tuple[str, list[str]], _out: Any) -> None:
            if ctx[0].endswith("0000") or ctx[0].endswith(f"{self.p.warmup:04d}"):
                self.invalidate()
                found = self.fs.find(self.path(ctx[0]), detail=True)
                expect(len(found), n, "files")
                expect(sum(v["size"] for v in found.values()), n * sz, "bytes")

        def teardown(ctx: tuple[str, list[str]]) -> None:
            self.fs.rm(ctx[1])

        self.measure(
            "W7",
            "copy",
            body,
            nbytes=n * sz,
            ops=n,
            prepare=prepare,
            verify=verify,
            teardown=teardown,
            params={"count": n, "file_size": sz},
        )
        if self.results[-1].get("times_s"):
            self.results[-1]["method"] = method[0]
        self.drop("copy", srcs)

    def w8(self) -> None:
        n = self.p.delete_count
        if self.target == "http":
            self.results.append(
                {
                    "workload": "W8",
                    "name": "delete",
                    "impl": self.impl,
                    "unsupported": "fsspec's HTTPFileSystem has no rm_file",
                }
            )
            return

        def prepare(it: int) -> list[str]:
            d = f"w8/it{it:04d}"
            self.makedirs(d)
            rels = [f"{d}/f{i:06d}" for i in range(n)]
            self.write_many(rels, self.small)
            return [self.path(r) for r in rels]

        def verify(ctx: list[str], _out: Any) -> None:
            self.invalidate()
            parent = ctx[0].rsplit("/", 1)[0]
            left = self.fs.find(parent) if self.fs.exists(parent) else []
            expect(len(left), 0, "files left")

        self.measure(
            "W8",
            "delete",
            lambda paths: self.fs.rm(paths),
            nbytes=0,
            ops=n,
            prepare=prepare,
            verify=verify,
            params={"count": n, "file_size": self.p.small_size},
        )


    # -- the cells of the HTTP client --------------------------------------

    def objects(self, d: str, n: int, size: int) -> list[str]:
        """``n`` objects of ``size`` bytes. A child process writes them to a
        service, so that neither its connections nor its memory are found in
        this one."""
        rels = [f"{d}/f{i:06d}" for i in range(n)]
        if not self.setup_in_child(d):
            log(f"setup: {n} objects of {size} B")
            self.makedirs(d)
            self.write_many(rels, self.chunk[:size])
        return [self.path(r) for r in rels]

    def setup_in_child(self, what: str) -> bool:
        if self.target not in BUCKETS or self.setup_only:
            return False
        cmd = [sys.executable, __file__, "--target", self.full_target]
        cmd += ["--impl", self.impl, "--root", self.root, "--setup-only", what]
        cmd += ["--params", json.dumps(self.p.to_json())]
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)
        return True

    #: This process is the child.
    setup_only = False

    def setup(self, what: str) -> None:
        """What ``setup_in_child`` asks for."""
        self.setup_only = True
        if what == "stream":
            self.stream_object()
        else:
            n = self.p.cold_count if what == "cold" else self.p.many_count
            self.objects(what, n, self.p.many_size)

    def cell(self, wid: str, name: str, body: Callable[[Any], Any], **kw: Any) -> None:
        self.measure(wid, name, body, **kw)
        self.results[-1]["max_rss_mib"] = peak_rss_mib()

    def object_name(self) -> str:
        return {"obstore": "store", "opendal": "operator"}.get(
            self.impl, "filesystem object"
        )

    def many_read(self, limit: int) -> str:
        how = getattr(self.fs, "many_read_method", "cat(paths, batch_size)")
        return f"{how}, {limit} at a time"

    def cold_in_child(self) -> FromChild:
        """One C1 iteration of ``opendal`` in a process of its own."""
        cmd = [sys.executable, __file__, "--target", self.full_target]
        cmd += ["--impl", self.impl, "--root", self.root, "--cold-once"]
        cmd += ["--params", json.dumps(self.p.to_json())]
        r = subprocess.run(cmd, check=True, stdout=subprocess.PIPE, text=True)
        return FromChild(**json.loads(r.stdout.splitlines()[-1]))

    def cold_once(self) -> dict[str, Any]:
        """What ``cold_in_child`` asks for; the parent wrote the objects."""
        n = self.p.cold_count
        paths = [self.path(f"cold/f{i:06d}") for i in range(n)]
        c0, t0 = cpu_now(), time.perf_counter()
        self.fs = self.new_fs()
        out = self.fs.cat(paths, batch_size=n)
        t, c = time.perf_counter() - t0, cpu_now() - c0
        value = {p: len(v) for p, v in out.items()}
        return {"seconds": t, "cpu": c, "value": value}

    def c1(self) -> None:
        n, sz = self.p.cold_count, self.p.many_size
        paths = self.objects("cold", n, sz)
        # OpenDAL keeps one connection pool per process: from the second
        # operator on, nothing would be cold.
        in_child = self.impl == "opendal"

        def close(old: Any) -> None:
            if hasattr(old, "close"):
                old.close()

        def body(_: Any) -> Any:
            if in_child:
                return self.cold_in_child()
            self.fs = self.new_fs()
            return self.fs.cat(paths, batch_size=n)

        def verify(_ctx: Any, out: dict[str, Any]) -> None:
            expect(len(out), n, "objects")
            got = sum(v if in_child else len(v) for v in out.values())
            expect(got, n * sz, "bytes")

        self.cell(
            "C1",
            "cold-start",
            body,
            method=("a new process, " if in_child else "")
            + f"a new {self.object_name()}, then {self.many_read(n)}",
            nbytes=n * sz,
            ops=n,
            # The context keeps the old object, so that it is not torn down
            # inside the timed call.
            prepare=lambda _it: self.fs,
            verify=verify,
            teardown=close,
            params={"count": n, "file_size": sz, "concurrency": n},
        )
        self.drop("cold", paths)

    def c2(self) -> None:
        n, sz, c = self.p.many_count, self.p.many_size, self.p.many_concurrency
        paths = self.objects("many", n, sz)

        def verify(_ctx: Any, out: dict[str, Any]) -> None:
            expect(len(out), n, "objects")
            expect(sum(len(v) for v in out.values()), n * sz, "bytes")

        self.cell(
            "C2",
            "many-small",
            lambda _: self.fs.cat(paths, batch_size=c),
            method=self.many_read(c),
            nbytes=n * sz,
            ops=n,
            verify=verify,
            params={"count": n, "file_size": sz, "concurrency": c},
        )
        self.drop("many", paths)

    def stream_object(self) -> str:
        rel = "stream.bin"
        if not self.setup_in_child("stream"):
            log(f"setup: {self.p.stream_size} B object")
            if self.disk_root is not None:
                self.disk_root.mkdir(parents=True, exist_ok=True)
            self.write_large(rel, self.p.stream_size)
        return self.path(rel)

    def c3(self) -> None:
        """One download that keeps nothing: every implementation throws the
        bytes away as they come."""
        size = self.p.stream_size
        path = self.stream_object()
        self.fs = self.new_fs(one_connection(self.full_target, self.impl))
        if self.impl in ("obstore", "opendal"):
            method = self.fs.stream_read_method

            def body(_: Any) -> int:
                return self.fs.download(path, self.p.chunk)

        elif self.impl == "fsfast" and self.target in BUCKETS:
            seg = STREAM_SEGMENT
            method = (
                f"cat_file: ranged GETs of {seg >> 20} MiB, one after another, "
                "each held in memory"
            )

            def body(_: Any) -> int:
                return sum(
                    len(self.fs.cat_file(path, start=at, end=min(at + seg, size)))
                    for at in range(0, size, seg)
                )

        else:
            method = "get_file to /dev/null"
            if self.impl == "fsfast":
                method += (
                    f": ranged GETs of {STREAM_SEGMENT >> 20} MiB, one after "
                    "another, each held in memory"
                )
            kw = {"concurrency": 1} if self.target == "gcs" else {}

            def body(_: Any) -> int:
                from fsspec.callbacks import Callback

                got = Callback()
                self.fs.get_file(path, os.devnull, callback=got, **kw)
                if self.impl == "fsfast" and self.fs.stats()["source"] == "wire":
                    return self.fs.stats()["bytes_read"]
                # adlfs reports the size only.
                return got.value or got.size or 0

        self.cell(
            "C3",
            "stream-read",
            body,
            nbytes=size,
            ops=1,
            verify=lambda _c, n: expect(n, size, "bytes"),
            params={"size": size},
            method=method,
        )
        self.drop("stream.bin", [path])

    def c4(self) -> None:
        size = self.p.stream_size
        # A file with a hole: reading it costs neither disk nor memory.
        src = self.tmpdir / "stream-src.bin"
        with open(src, "wb") as f:
            f.truncate(size)
        self.makedirs("up")
        self.fs = self.new_fs(one_connection(self.full_target, self.impl))
        rel = "up/it{:04d}.bin".format

        if self.impl in ("obstore", "opendal"):
            method = self.fs.stream_write_method
        elif self.target == "http":
            method = "put_file (PUT) from a file"
        else:
            method = "put_file from a file"

        def body(it: int) -> None:
            path = self.path(rel(it))
            if self.impl in ("obstore", "opendal"):
                self.fs.upload(str(src), path)
            elif self.target == "http":
                self.fs.put_file(str(src), path, method="put")
            else:
                self.fs.put_file(str(src), path)

        def verify(it: int, _out: Any) -> None:
            if self.disk_root is not None:
                expect((self.disk_root / rel(it)).stat().st_size, size, "bytes")
            else:
                expect(self.fs.info(self.path(rel(it)))["size"], size, "bytes")

        def teardown(it: int) -> None:
            if self.disk_root is not None:
                (self.disk_root / rel(it)).unlink()
            else:
                self.fs.rm_file(self.path(rel(it)))

        self.cell(
            "C4",
            "stream-write",
            body,
            nbytes=size,
            ops=1,
            prepare=lambda it: it,
            verify=verify,
            teardown=teardown,
            params={"size": size},
            method=method,
        )


class PublicWorker(Worker):
    """The read workloads on a public data set of a real service."""

    def __init__(self, target: str, impl: str, p: Params) -> None:
        bucket, large, small, _ = PUBLIC[target]
        super().__init__(target, impl, bucket, p, None)
        self.small_dir = f"{bucket}/{small}"
        # Setup, untimed: every implementation picks the same objects.
        self.large_sizes = self.sizes(f"{bucket}/{large}")
        self.small_sizes = {
            k: v for k, v in self.sizes(self.small_dir).items() if v <= PUBLIC_SMALL
        }
        self._large = pick_large(self.large_sizes, p.size)
        self.p = replace(p, size=self.large_sizes[self._large])
        self._small = sorted(self.small_sizes)[: p.small_count]

    def sizes(self, d: str) -> dict[str, int]:
        found = self.fs.find(d, detail=True)
        return {k: v["size"] for k, v in sorted(found.items()) if v["type"] == "file"}

    def create_root(self) -> None:
        """Nothing is written."""

    def cleanup(self) -> None:
        self.tmpdir.rmdir()

    def drop(self, rel: str, files: list[str]) -> None:
        self.invalidate()

    def w3(self) -> None:
        assert self._small is not None
        paths = self._small
        total = sum(self.small_sizes[k] for k in paths)

        def verify(_ctx: Any, out: dict[str, bytes]) -> None:
            expect(len(out), len(paths), "files")
            expect(sum(len(v) for v in out.values()), total, "bytes")

        self.measure(
            "W3",
            "small-read",
            lambda _: self.fs.cat(paths),
            nbytes=total,
            ops=len(paths),
            verify=verify,
            params={"count": len(paths), "bytes": total},
        )

    def w5(self) -> None:
        assert self._small is not None
        paths = self._small[: self.p.info_count]
        self.measure(
            "W5",
            "metadata-info",
            lambda _: [self.fs.info(q)["size"] for q in paths],
            nbytes=0,
            ops=len(paths),
            verify=lambda _c, out: expect(
                sum(out), sum(self.small_sizes[q] for q in paths), "bytes"
            ),
            params={"count": len(paths)},
        )
        n = len(self.fs.find(self.small_dir))
        self.measure(
            "W5",
            "metadata-find",
            lambda _: self.fs.find(self.small_dir),
            nbytes=0,
            ops=1,
            items=n,
            verify=lambda _c, out: expect(len(out), n, "entries"),
            params={"entries": n},
        )


def expect(got: int, want: int, what: str) -> None:
    if got != want:
        raise AssertionError(f"expected {want} {what}, got {got}")


def compact_stats(s: Any) -> Any:
    """fsfast's stats() without the latency quantiles. For network backends
    its top-level counters are wire requests (``source: "wire"``) and
    ``calls`` holds the per-call counters; in-process backends report calls."""
    if not isinstance(s, dict):
        return s
    return {k: v for k, v in s.items() if not k.startswith("latency")}


ORDER = ["W1", "W2", "W3", "W4", "W5", "W6", "W7", "W8"]
CELLS = [w for w, _, _ in CLIENT_CELLS]


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--target", required=True)
    ap.add_argument(
        "--impl",
        required=True,
        choices=[
            "fsfast", "reference", "sshfs", "obstore", "opendal", "mount",
            "ftplib", "pycurl", "aioftp",
        ],
    )
    ap.add_argument("--root", required=True, help="scratch root (created and removed)")
    ap.add_argument("--disk-root", help="http: server directory that serves --root")
    ap.add_argument("--params", help="JSON Params (not with --bucket)")
    ap.add_argument("--workloads", default=",".join(ORDER))
    ap.add_argument(
        "--setup-only",
        choices=["cold", "many", "stream"],
        help="write the objects of a cell below --root and leave them there",
    )
    ap.add_argument(
        "--cold-once",
        action="store_true",
        help="one timed C1 iteration over the objects below --root",
    )
    ap.add_argument(
        "--bucket", choices=["make", "remove"], help="only do that with --root"
    )
    a = ap.parse_args(argv)
    if a.bucket:
        fs = make_fs(a.target, a.impl)
        if a.bucket == "make":
            fs.mkdir(a.root)
        else:
            fs.rm(a.root, recursive=True)
        return 0
    if not a.params:
        ap.error("--params is needed")
    try:
        client = http_client(os.environ.get(HTTP_CLIENT_ENV))
    except ValueError as e:
        sys.exit(str(e))

    p = Params.from_json(json.loads(a.params))
    wanted = [w.strip().upper() for w in a.workloads.split(",") if w.strip()]
    t0 = time.monotonic()
    doc: dict[str, Any] = {
        "impl": a.impl,
        "target": a.target,
        "root": a.root,
        "results": [],
    }
    if a.impl == "fsfast":
        doc["http_client"] = client
    if a.setup_only:
        child = Worker(a.target, a.impl, a.root, p, a.disk_root)
        try:
            child.setup(a.setup_only)
        finally:
            child.tmpdir.rmdir()
        return 0
    if a.cold_once:
        child = Worker(a.target, a.impl, a.root, p, a.disk_root)
        try:
            print(json.dumps(child.cold_once()))
        finally:
            child.tmpdir.rmdir()
        return 0
    if a.target in ("smb", "smb-enc"):
        doc["share"] = smb_share(a.target)
    try:
        w = (
            PublicWorker(a.target, a.impl, p)
            if a.target in PUBLIC
            else Worker(a.target, a.impl, a.root, p, a.disk_root)
        )
    except Exception as e:  # noqa: BLE001
        doc["error"] = f"cannot create the filesystem: {type(e).__name__}: {e}"
        print(json.dumps(doc))
        return 1
    doc["class"] = f"{type(w.fs).__module__}.{type(w.fs).__qualname__}"
    try:
        w.create_root()
        for wid in ORDER + CELLS:
            if wid in wanted:
                getattr(w, wid.lower())()
    except Exception as e:  # noqa: BLE001 - setup failure: report what ran
        doc["error"] = f"{type(e).__name__}: {e}"
        doc["traceback"] = traceback.format_exc(limit=8)
        log(f"ERROR {doc['error']}")
    finally:
        w.cleanup()
    doc["results"] = w.results
    doc["wall_s"] = round(time.monotonic() - t0, 3)
    doc["max_rss_mib"] = peak_rss_mib()
    # The build that was really imported (bench/oldnew.py compares it).
    if core := sys.modules.get("fsfast._core"):
        with open(core.__file__, "rb") as f:
            doc["binary"] = hashlib.file_digest(f, "sha256").hexdigest()
    print(json.dumps(doc))
    return 0


if __name__ == "__main__":
    sys.exit(main())
