"""The reads of ``fsfast.ReferenceFileSystem`` (docs/BENCHMARKS.md,
"Reference sets").

    python bench/reference_bench.py cat                     # linear time
    python bench/reference_bench.py local --base OLD.py     # against an older class
    python bench/reference_bench.py cat_ranges              # needs the S3 test service
    python bench/reference_bench.py parquet --runs 9        # pandas, both engines
    python bench/reference_bench.py zarr [--where s3]       # a whole array

Sides: ``fsfast`` (this tree's class over fsfast's filesystem), ``fsspec``
(fsspec's class over fsspec's own filesystem), ``fsspec-over-fsfast``
(fsspec's class over fsfast's filesystem), ``base`` (the class of the module
given with ``--base``, over fsfast's filesystem) and, for ``cat_ranges``,
``obstore`` (``get_ranges``, the reader under VirtualiZarr). The sides take
turns, and who goes first changes with every run. For ``zarr`` the sides also
are ``virtualizarr`` (its ``ManifestStore`` over obstore), ``icechunk``
(virtual chunks) and ``zarr-memory`` (zarr over its ``MemoryStore``). S3 requests are counted by a
forwarding proxy between the client and the service.
"""

from __future__ import annotations

import argparse
import asyncio
import http.client
import importlib.util
import json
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
from fsfast import _reference_parquet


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


def parquet_set(root: str, variables: int, count: int) -> str:
    """A Parquet set of ``variables`` arrays of ``count`` references each, in
    partitions of 100 000."""
    import pandas as pd

    path, record = os.path.join(root, f"set-{variables}-{count}.parq"), 100_000
    metadata = {}
    for v in range(variables):
        metadata[f"var{v}/.zarray"] = {
            "shape": [count],
            "chunks": [1],
            "dtype": "|u1",
            "compressor": None,
            "filters": None,
            "fill_value": 0,
            "order": "C",
            "zarr_format": 2,
        }
        metadata[f"var{v}/.zattrs"] = {"_ARRAY_DIMENSIONS": [f"x{v}"]}
        os.makedirs(os.path.join(path, f"var{v}"))
        for r in range(-(-count // record)):
            pd.DataFrame(
                {
                    "path": pd.Categorical([f"file:///data/{v}.nc"] * record),
                    "offset": range(r * record, (r + 1) * record),
                    "size": [4096] * record,
                    "raw": [None] * record,
                }
            ).to_parquet(
                os.path.join(path, f"var{v}", f"refs.{r}.parq"),
                engine="fastparquet",
                compression="zstd",
                index=False,
            )
    with open(os.path.join(path, ".zmetadata"), "w") as f:
        json.dump({"metadata": metadata, "record_size": record}, f)
    return path


def virtualizarr_open(path: str) -> float:
    """VirtualiZarr's reader of the format, which reads every partition when it
    opens a set."""
    from obspec_utils.registry import ObjectStoreRegistry
    from obstore.store import LocalStore
    from virtualizarr.parsers import KerchunkParquetParser

    registry = ObjectStoreRegistry({"file://": LocalStore()})
    return timed(lambda: KerchunkParquetParser()(f"file://{path}", registry))


def parquet_case(args, path: str, variables: int, count: int) -> None:
    # "fsfast" reads with pyarrow, its choice; the second side with fastparquet.
    sides = {
        "fsfast": (fsfast.ReferenceFileSystem, fsfast.LocalFileSystem),
        "fsfast-fastparquet": (fsfast.ReferenceFileSystem, fsfast.LocalFileSystem),
        "fsspec": (FsspecReference, FsspecLocal),
        "fsspec-over-fsfast": (FsspecReference, fsfast.LocalFileSystem),
    }

    def opened(side, **kwargs):
        cls, fs = sides[side]
        engines = _reference_parquet._ENGINES
        if side == "fsfast-fastparquet":
            _reference_parquet._ENGINES = ("fastparquet",)
        try:
            return cls(
                path,
                fs=fs(asynchronous=kwargs.get("asynchronous", False)),
                target_protocol="file",
                skip_instance_cache=True,
                **kwargs,
            )
        finally:
            _reference_parquet._ENGINES = engines

    for side in sides:
        opened(side).cat_ranges(["var0/0"], None, None)  # warm up
    times = {
        what: {side: [] for side in sides}
        for what in ("open", "first ls", "first partition", "first, async")
    }
    for run in range(args.runs):
        names = list(sides)
        for side in names[run % len(names) :] + names[: run % len(names)]:
            made = []
            times["open"][side].append(
                timed(lambda side=side, made=made: made.append(opened(side)))
            )
            ref = made[0]
            times["first ls"][side].append(timed(lambda ref=ref: ref.ls("")))
            times["first partition"][side].append(
                timed(lambda ref=ref: ref._cat_common("var0/1"))
            )
            if side == "fsspec":
                continue  # its sync filesystem would add a thread hop
            other = opened(side, asynchronous=True)
            other.ls("")

            async def read(other=other):
                start = time.perf_counter()
                try:
                    await other._cat_file("var0/1")
                except Exception:  # noqa: BLE001, S110, the target is not there
                    pass
                return time.perf_counter() - start

            times["first, async"][side].append(asyncio.run(read()))
    # Only for the small set: the other takes it over a minute a run.
    if variables == 1 and importlib.util.find_spec("virtualizarr"):
        times["open, every partition"] = {
            "virtualizarr": [virtualizarr_open(path) for _ in range(args.runs)]
        }
    label = f"{variables} x {count}"
    for what, results in times.items():
        report(f"{label} {what}", {k: v for k, v in results.items() if v})

    keys = [f"var0/{i}" for i in range(10_000)]
    warm = {side: opened(side) for side in sides}
    for ref in warm.values():
        ref._cat_common(keys[0])
    calls = {
        side: (lambda ref=ref: [ref._cat_common(k) for k in keys])
        for side, ref in warm.items()
    }
    report(f"{label} 10000 lookups", alternate(calls, args.runs), per=len(keys))


def parquet_cell(args, root: str) -> None:
    """Opening a set and its first lookup, which loads one partition. Imports
    are done before."""
    for variables, count in ((1, 100_000), (20, 150_000)):
        parquet_case(args, parquet_set(root, variables, count), variables, count)


# ---------------------------------------------------------------------------
# A whole array through zarr, as xarray reads it.

#: label -> (bytes of a chunk before compression, compressed, chunks locally,
#: chunks on S3)
ZARR_SETS = {
    "4k": (4096, False, 4000, 500),
    "64k": (64 * 1024, True, 1000, 500),
    "1m": (1024 * 1024, True, 100, 100),
}


def zarr_data(size: int, compressed: bool, count: int):
    """The values, and the bytes of each chunk as they are stored."""
    import numcodecs
    import numpy as np

    values = np.random.default_rng(0).integers(0, 1000, count * size // 4, "<i4")
    chunks = []
    for part in values.reshape(count, -1):
        raw = part.tobytes()
        if compressed:
            raw = numcodecs.Zlib(1).encode(numcodecs.Shuffle(4).encode(raw))
        chunks.append(bytes(raw))
    return values, chunks


def zarray(values, count: int, compressed: bool) -> dict:
    return {
        "shape": [len(values)],
        "chunks": [len(values) // count],
        "dtype": "<i4",
        "compressor": {"id": "zlib", "level": 1} if compressed else None,
        "filters": [{"id": "shuffle", "elementsize": 4}] if compressed else None,
        "fill_value": 0,
        "order": "C",
        "zarr_format": 2,
    }


async def zarr_sides(args, label: str, root: str, bucket: str | None) -> tuple:
    """``(side -> an open zarr array, the values)`` for one set."""
    import icechunk
    import numpy as np
    import obstore
    import zarr
    from obspec_utils.registry import ObjectStoreRegistry
    from virtualizarr.parsers import KerchunkJSONParser
    from zarr.api import asynchronous as za
    from zarr.core.buffer import default_buffer_prototype

    size, compressed, local_count, s3_count = ZARR_SETS[label]
    count = local_count if bucket is None else s3_count
    values, chunks = zarr_data(size, compressed, count)
    offsets = np.concatenate([[0], np.cumsum([len(c) for c in chunks])]).tolist()
    lengths = [len(c) for c in chunks]
    meta = zarray(values, count, compressed)
    attrs = {"_ARRAY_DIMENSIONS": ["x"]}

    if bucket is None:
        path = os.path.join(root, f"{label}.bin")
        with open(path, "wb") as f:
            f.write(b"".join(chunks))
        url, prefix = f"file://{path}", f"file://{root}/"
        obstores = {"file://": obstore.store.LocalStore()}
        fsspec_fs = FsspecLocal
        fsfast_fs, options = fsfast.LocalFileSystem, {}
    else:
        endpoint = os.environ["FSFAST_TEST_S3_ENDPOINT"]
        key = os.environ["FSFAST_TEST_S3_KEY"]
        secret = os.environ["FSFAST_TEST_S3_SECRET"]
        options = {"endpoint_url": endpoint, "key": key, "secret": secret}
        url, prefix = f"s3://{bucket}/{label}", f"s3://{bucket}/"
        fsfast.S3FileSystem(**options).pipe_file(url, b"".join(chunks))
        obstores = {
            f"s3://{bucket}": obstore.store.S3Store(
                bucket,
                endpoint=endpoint,
                access_key_id=key,
                secret_access_key=secret,
                region="us-east-1",
                client_options={"allow_http": True},
            )
        }
        import s3fs

        fsspec_fs, fsfast_fs = s3fs.S3FileSystem, fsfast.S3FileSystem

    refs = {
        ".zgroup": json.dumps({"zarr_format": 2}),
        "v/.zarray": json.dumps(meta),
        "v/.zattrs": json.dumps(attrs),
    }
    for i in range(count):
        refs[f"v/{i}"] = [url, offsets[i], lengths[i]]

    def reference(cls, fs):
        store = zarr.storage.FsspecStore(
            cls(
                dict(refs),
                fs=fs,
                asynchronous=True,
                skip_instance_cache=True,
            ),
            read_only=True,
            path="",
        )
        return za.open_array(store=store, path="v", mode="r", zarr_format=2)

    def fsfast_target():
        return fsfast_fs(asynchronous=True, skip_instance_cache=True, **options)

    # The reference filesystem wraps a synchronous target itself.
    plain = (
        fsspec_fs()
        if bucket is None
        else fsspec_fs(asynchronous=True, skip_instance_cache=True, **options)
    )
    sides = {
        "fsspec": await reference(FsspecReference, plain),
        "fsspec-over-fsfast": await reference(FsspecReference, fsfast_target()),
        "fsfast": await reference(fsfast.ReferenceFileSystem, fsfast_target()),
    }

    # VirtualiZarr's ManifestStore, which reads through obstore.
    index = os.path.join(root, f"{label}.json")
    with open(index, "w") as f:
        json.dump({"version": 1, "refs": refs}, f)
    obstores.setdefault("file://", obstore.store.LocalStore())
    manifests = KerchunkJSONParser()(f"file://{index}", ObjectStoreRegistry(obstores))
    sides["virtualizarr"] = await za.open_array(store=manifests, path="v", mode="r")

    # icechunk, with virtual chunks.
    config = icechunk.RepositoryConfig.default()
    if bucket is None:
        container = icechunk.local_filesystem_store(root)
        access = icechunk.Credentials.LocalFileSystemAccess()
    else:
        container = icechunk.s3_store(
            region="us-east-1",
            endpoint_url=options["endpoint_url"],
            allow_http=True,
            s3_compatible=True,
            force_path_style=True,
        )
        access = icechunk.s3_static_credentials(
            access_key_id=options["key"], secret_access_key=options["secret"]
        )
    config.set_virtual_chunk_container(
        icechunk.VirtualChunkContainer(prefix, container)
    )
    repo = icechunk.Repository.create(
        icechunk.in_memory_storage(),
        config,
        authorize_virtual_chunk_access=icechunk.containers_credentials(
            {prefix: access}
        ),
    )
    session = repo.writable_session("main")
    if compressed:
        from zarr.codecs.numcodecs import Shuffle, Zlib

        codecs = {"compressors": [Shuffle(elementsize=4), Zlib(level=1)]}
    else:
        codecs = {"compressors": None}
    await za.create_array(
        session.store,
        name="v",
        shape=(len(values),),
        chunks=(len(values) // count,),
        dtype="<i4",
        fill_value=0,
        **codecs,
    )
    session.store.set_virtual_refs(
        "v",
        [
            icechunk.VirtualChunkSpec(
                index=[i], location=url, offset=offsets[i], length=lengths[i]
            )
            for i in range(count)
        ],
    )
    session.commit("refs")
    sides["icechunk"] = await za.open_array(
        store=repo.readonly_session("main").store, path="v", mode="r"
    )

    # zarr over its own memory store: what zarr itself costs.
    memory = zarr.storage.MemoryStore()
    buffers = default_buffer_prototype().buffer
    await memory.set("v/.zarray", buffers.from_bytes(json.dumps(meta).encode()))
    for i, chunk in enumerate(chunks):
        await memory.set(f"v/{i}", buffers.from_bytes(chunk))
    sides["zarr-memory"] = await za.open_array(
        store=memory, path="v", mode="r", zarr_format=2
    )
    return sides, values


async def zarr_case(args, label: str, root: str, bucket: str | None) -> None:
    import gc

    import numpy as np
    import zarr

    sides, values = await zarr_sides(args, label, root, bucket)
    for side, array in sides.items():
        got = await array.getitem(slice(None))  # checks the data, and warms up
        np.testing.assert_array_equal(got, values, err_msg=side)
    where = "local" if bucket is None else "s3"
    for concurrency in args.concurrency:
        times: dict[str, list[float]] = {side: [] for side in sides}
        with zarr.config.set({"async.concurrency": concurrency}):
            for run in range(args.runs):
                names = list(sides)
                turn = run % len(names)
                for side in names[turn:] + names[:turn]:
                    gc.collect()
                    start = time.perf_counter()
                    await sides[side].getitem(slice(None))
                    times[side].append(time.perf_counter() - start)
        report(f"{where} {label} c={concurrency}", times)
        middle = {side: statistics.median(v) for side, v in times.items()}
        print(
            f"{where} {label} c={concurrency}: fsfast / fsspec-over-fsfast = "
            f"{middle['fsfast'] / middle['fsspec-over-fsfast']:.2f}",
            flush=True,
        )


def zarr_cell(args, root: str) -> None:
    """Needs zarr, numcodecs, virtualizarr, obstore and icechunk; for
    ``--where s3`` the S3 test service and s3fs."""
    bucket = None
    if args.where == "s3":
        bucket = f"fsfast-bench-{uuid.uuid4().hex[:12]}"
        direct = fsfast.S3FileSystem(
            endpoint_url=os.environ["FSFAST_TEST_S3_ENDPOINT"],
            key=os.environ["FSFAST_TEST_S3_KEY"],
            secret=os.environ["FSFAST_TEST_S3_SECRET"],
        )
        direct.mkdir(bucket)
    try:
        for label in args.sets:
            asyncio.run(zarr_case(args, label, root, bucket))
    finally:
        if bucket:
            direct.rm(bucket, recursive=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "cell", choices=["cat", "local", "cat_ranges", "parquet", "zarr"]
    )
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--base", help="a _reference.py to compare with (local)")
    parser.add_argument("--where", choices=["local", "s3"], default="local")
    parser.add_argument("--sets", nargs="+", default=list(ZARR_SETS), help="zarr")
    parser.add_argument(
        "--concurrency", nargs="+", type=int, default=[10, 128], help="zarr"
    )
    args = parser.parse_args()
    print(
        f"# {platform.machine()}, {os.cpu_count()} CPUs, Python {platform.python_version()}, "
        f"fsspec {fsspec.__version__}, {args.runs} runs, median (min to max)"
    )
    with tempfile.TemporaryDirectory() as root:
        cells = {
            "cat": cat_cell,
            "local": local_cell,
            "cat_ranges": cat_ranges_cell,
            "parquet": parquet_cell,
            "zarr": zarr_cell,
        }
        cells[args.cell](args, root)


if __name__ == "__main__":
    main()
