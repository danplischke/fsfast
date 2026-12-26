"""The reads of ``fsfast.ReferenceFileSystem`` (docs/BENCHMARKS.md,
"Reference sets").

    python bench/reference_bench.py cat                     # linear time
    python bench/reference_bench.py local --base OLD.py     # against an older class
    python bench/reference_bench.py cat_ranges              # needs the S3 test service

Sides: ``fsfast`` (this tree's class over fsfast's filesystem), ``fsspec``
(fsspec's class over fsspec's own filesystem), ``fsspec-over-fsfast``
(fsspec's class over fsfast's filesystem), ``base`` (the class of the module
given with ``--base``, over fsfast's filesystem) and, for ``cat_ranges``,
``obstore`` (``get_ranges``, the reader under VirtualiZarr). The sides take
turns, and who goes first changes with every run. S3 requests are counted by a
forwarding proxy between the client and the service.
"""

from __future__ import annotations

import argparse
import asyncio
import http.client
import importlib.util
import os
import platform
import statistics
import sys
import tempfile
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

import fsspec
from fsspec.implementations.local import LocalFileSystem as FsspecLocal
from fsspec.implementations.reference import ReferenceFileSystem as FsspecReference

import fsfast


def base_class(path: str):
    spec = importlib.util.spec_from_file_location("fsfast._reference_base", path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module.ReferenceFileSystem


def make(side: str, refs: dict, base: str | None = None, **options):
    options["skip_instance_cache"] = True
    if side == "fsspec":
        return FsspecReference(refs, fs=FsspecLocal(), **options)
    if side == "fsspec-over-fsfast":
        return FsspecReference(refs, fs=fsfast.LocalFileSystem(), **options)
    cls = base_class(base) if side == "base" else fsfast.ReferenceFileSystem
    return cls(refs, fs=fsfast.LocalFileSystem(), **options)


def timed(call) -> float:
    start = time.perf_counter()
    call()
    return time.perf_counter() - start


def alternate(sides: dict, runs: int) -> dict[str, list[float]]:
    out: dict[str, list[float]] = {name: [] for name in sides}
    for run in range(runs):
        names = list(sides)
        for name in names[run % len(names) :] + names[: run % len(names)]:
            out[name].append(timed(sides[name]))
    return out


def report(title: str, results: dict[str, list[float]], per: int = 1) -> None:
    for name, values in results.items():
        each = [v / per for v in values]
        unit, scale = ("us/key", 1e6) if per > 1 else ("ms", 1e3)
        print(
            f"{title:28} {name:20} {statistics.median(each) * scale:9.2f} {unit}"
            f"  ({min(each) * scale:.2f} to {max(each) * scale:.2f})"
        )


def chunk_file(root: str, size: int) -> str:
    path = os.path.join(root, "chunks.bin")
    with open(path, "wb") as f:
        f.write(os.urandom(size))
    return "file://" + path.replace(os.sep, "/")


def cat_cell(args, root: str) -> None:
    """``cat`` of keys 16 KiB apart, ``max_gap=0``: each its own range."""
    url = chunk_file(root, 8000 * 16384)
    per_key = {}
    for count in (1000, 8000):
        refs = {str(i): [url, i * 16384, 4096] for i in range(count)}
        keys = list(refs)
        sides = {}
        for side in ("fsfast", "fsspec", "fsspec-over-fsfast"):
            ref = make(side, dict(refs), max_gap=0)
            sides[side] = lambda ref=ref, keys=keys: ref.cat(keys)
        results = alternate(sides, args.runs)
        report(f"cat {count} spaced keys", results, per=count)
        per_key[count] = {k: statistics.median(v) / count for k, v in results.items()}
    for side in per_key[1000]:
        ratio = per_key[8000][side] / per_key[1000][side]
        print(f"time per key, 8000 against 1000: {side:20} {ratio:.2f} times")


def local_cell(args, root: str) -> None:
    """The calls a reader of a local reference set makes."""
    for label, count, size in (("4 KiB", 10_000, 4096), ("64 KiB", 2_000, 39_000)):
        url = chunk_file(root, count * size)
        refs = {str(i): [url, i * size, size] for i in range(count)}
        keys = list(refs)
        names = ["fsfast", "base", "fsspec"] if args.base else ["fsfast", "fsspec"]

        def gathered(ref, keys=keys):
            async def main():
                limit = asyncio.Semaphore(10)

                async def one(key):
                    async with limit:
                        await ref._cat_file(key)

                await asyncio.gather(*map(one, keys))

            asyncio.run(main())

        cells = {
            "_cat_file, 10 at a time": (gathered, True),
            "cat_file, one by one": (
                lambda ref, ks=keys: [ref.cat_file(k) for k in ks],
                False,
            ),
            "cat": (lambda ref, ks=keys: ref.cat(ks), False),
            "cat_ranges": (lambda ref, ks=keys: ref.cat_ranges(ks, None, None), False),
        }
        for title, (read, asynchronous) in cells.items():
            sides = {}
            for side in names:
                ref = make(side, dict(refs), args.base, asynchronous=asynchronous)
                if side == "fsspec" and asynchronous:
                    ref = FsspecReference(
                        dict(refs),
                        fs=fsspec.implementations.asyn_wrapper.AsyncFileSystemWrapper(
                            FsspecLocal(), asynchronous=True
                        ),
                        asynchronous=True,
                        skip_instance_cache=True,
                    )
                sides[side] = lambda ref=ref, read=read: read(ref)
            report(f"{label} {title}", alternate(sides, args.runs))


class _Counting(BaseHTTPRequestHandler):
    """Forwards to the S3 service and counts the requests."""

    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _forward(self):
        self.server.seen.append(self.command)
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        upstream = http.client.HTTPConnection(*self.server.upstream, timeout=60)
        upstream.request(self.command, self.path, body, dict(self.headers))
        answer = upstream.getresponse()
        payload = answer.read()
        self.send_response_only(answer.status)
        for name, value in answer.getheaders():
            if name.lower() not in (
                "transfer-encoding",
                "content-length",
                "connection",
            ):
                self.send_header(name, value)
        length = (
            answer.getheader("content-length")
            if self.command == "HEAD"
            else len(payload)
        )
        self.send_header("Content-Length", str(length))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(payload)
        upstream.close()

    do_GET = do_HEAD = do_PUT = do_POST = do_DELETE = _forward


def cat_ranges_cell(args, root: str) -> None:
    """10 000 adjacent 1 KiB references into one S3 object. The requests are
    counted through the proxy; the times are taken without it."""
    import obstore
    import s3fs

    endpoint = os.environ["FSFAST_TEST_S3_ENDPOINT"]
    key, secret = os.environ["FSFAST_TEST_S3_KEY"], os.environ["FSFAST_TEST_S3_SECRET"]
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Counting)
    server.upstream = (urlsplit(endpoint).hostname, urlsplit(endpoint).port)
    server.seen = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    proxy = f"http://127.0.0.1:{server.server_address[1]}"

    direct = fsfast.S3FileSystem(endpoint_url=endpoint, key=key, secret=secret)
    bucket = f"fsfast-bench-{uuid.uuid4().hex[:12]}"
    direct.mkdir(bucket)
    count, size = 10_000, 1024
    direct.pipe_file(f"{bucket}/d", os.urandom(count * size))
    url = f"s3://{bucket}/d"
    refs = {str(i): [url, i * size, size] for i in range(count)}
    keys = list(refs)
    starts = [i * size for i in range(count)]
    ends = [s + size for s in starts]

    def sides(at: str) -> dict:
        options = {
            "endpoint_url": at,
            "key": key,
            "secret": secret,
            "skip_instance_cache": True,
        }

        def reference(cls, fs):
            return lambda: cls(
                dict(refs), fs=fs(**options), skip_instance_cache=True
            ).cat_ranges(keys, None, None)

        def reader():
            store = obstore.store.S3Store(
                bucket,
                endpoint=at,
                access_key_id=key,
                secret_access_key=secret,
                region="us-east-1",
                client_options={"allow_http": True},
            )
            obstore.get_ranges(store, "d", starts=starts, ends=ends)

        return {
            "fsfast": reference(fsfast.ReferenceFileSystem, fsfast.S3FileSystem),
            "fsspec": reference(FsspecReference, s3fs.S3FileSystem),
            "fsspec-over-fsfast": reference(FsspecReference, fsfast.S3FileSystem),
            "obstore": reader,
        }

    try:
        for name, call in sides(proxy).items():
            server.seen.clear()
            call()
            methods = {m: server.seen.count(m) for m in sorted(set(server.seen))}
            print(f"requests {name:20} {len(server.seen):6}  {methods}")
        report("cat_ranges of 10000 on S3", alternate(sides(endpoint), args.runs))
    finally:
        direct.rm(bucket, recursive=True)
        server.shutdown()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cell", choices=["cat", "local", "cat_ranges"])
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--base", help="a _reference.py to compare with (local)")
    args = parser.parse_args()
    print(
        f"# {platform.machine()}, {os.cpu_count()} CPUs, Python {platform.python_version()}, "
        f"fsspec {fsspec.__version__}, {args.runs} runs, median (min to max)"
    )
    with tempfile.TemporaryDirectory() as root:
        {"cat": cat_cell, "local": local_cell, "cat_ranges": cat_ranges_cell}[
            args.cell
        ](args, root)


if __name__ == "__main__":
    main()
