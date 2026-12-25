"""The strongest competitors, behind the calls ``pyworker.py`` times.

The reference implementations are what fsfast replaces; the classes here are
what fsfast has to beat. Each one is used the way somebody who knows it well
would use it, not through a slow compatibility layer:

* ``ObstoreFS``: obstore (the Rust ``object_store`` crate in Python) through
  its asynchronous API, with bounded concurrency. A large object is read
  both as one streamed GET and as parallel ranged GETs; the faster one is
  used for the timed iterations and named in the result's ``method``.
* ``OpendalFS``: Apache OpenDAL's Python binding, its asynchronous operator
  for everything that runs many requests at once and its blocking one for
  file handles and listings. A large object is read both in one piece and
  with OpenDAL's own concurrent chunks, and the faster one is kept.
* ``MountFS``: a mount of the kernel's own client (CIFS for SMB), read and
  written with plain system calls from a thread pool.

Only what the workloads call is implemented.
"""

from __future__ import annotations

import asyncio
import os
import shutil
import subprocess
import time
from collections.abc import Awaitable, Callable, Iterable
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from pathlib import Path
from typing import Any, Self

#: Operations in flight, the same as fsf's (``Params.concurrency``).
CONCURRENCY = 32
#: Part size and parts in flight of a parallel read.
PART = 8 << 20
PARTS_IN_FLIGHT = 16


def split_ranges(size: int, part: int = PART) -> list[tuple[int, int]]:
    """``[(start, end))`` pieces that cover ``size`` bytes."""
    return [(s, min(s + part, size)) for s in range(0, size, part)]


def obstore_store(
    target: str, bucket: str, opts: dict[str, Any], real: bool, **more: Any
) -> Any:
    """The obstore store of one bucket. ``opts`` are the target's fsspec
    ``storage_options`` (an emulator's address and test login); for a real
    service obstore finds the credentials itself, from the environment.
    ``more`` goes to ``S3Store``."""
    from obstore import store

    if target == "http":
        return store.HTTPStore.from_url(bucket, client_options={"allow_http": True})
    if target == "s3":
        if real:
            kw: dict[str, Any] = {}
            if opts.get("anon"):
                kw["skip_signature"] = True
            region = (opts.get("client_kwargs") or {}).get("region_name")
            if region:
                kw["region"] = region
            return store.S3Store(bucket, **kw, **more)
        return store.S3Store(
            bucket,
            endpoint=opts["endpoint_url"],
            access_key_id=opts["key"],
            secret_access_key=opts["secret"],
            region="us-east-1",
            virtual_hosted_style_request=False,
            client_options={"allow_http": True},
            **more,
        )
    if target == "gcs":
        if real:
            return store.GCSStore(
                bucket,
                **({"skip_signature": True} if opts.get("token") == "anon" else {}),
            )
        # object_store takes another endpoint for GCS only through the
        # service account document; this one needs no signature.
        import json

        key = json.dumps(
            {
                "gcs_base_url": opts["endpoint_url"],
                "disable_oauth": True,
                "client_email": "",
                "private_key": "",
                "private_key_id": "",
            }
        )
        return store.GCSStore(
            bucket, service_account_key=key, client_options={"allow_http": True}
        )
    if target == "azure":
        if real:
            return store.AzureStore(bucket, account_name=opts["account_name"])
        parts = dict(
            p.split("=", 1) for p in opts["connection_string"].split(";") if "=" in p
        )
        return store.AzureStore(
            bucket,
            account_name=parts["AccountName"],
            account_key=parts["AccountKey"],
            endpoint=parts["BlobEndpoint"],
            client_options={"allow_http": True},
        )
    raise ValueError(target)


class ObstoreFS:
    """obstore for one bucket; paths are ``bucket/key`` (or a URL for http)."""

    #: How the cells of the HTTP client call it, for the report.
    many_read_method = "get_async per object"
    stream_read_method = "one GET, read as a stream"

    def __init__(
        self,
        target: str,
        root: str,
        opts: dict[str, Any],
        real: bool,
        make_bucket: Callable[[str], None] | None = None,
        remove_bucket: Callable[[str], None] | None = None,
    ) -> None:
        import obstore

        self.obs = obstore
        self.make_bucket, self.remove_bucket = make_bucket, remove_bucket
        # http: the store is the benchmark directory; otherwise the bucket.
        self.bucket = root if target == "http" else root.split("/", 1)[0]
        self.store = obstore_store(target, self.bucket, opts, real)
        self._parallel: bool | None = None
        self.large_read_method: str | None = None
        self.large_write_method = WHOLE if target == "gcs" and not real else None
        self.stream_write_method = "put() from the file, " + (
            WHOLE if self.large_write_method else f"{PART >> 20} MiB parts in turn"
        )

    def key(self, path: str) -> str:
        assert path == self.bucket or path.startswith(self.bucket + "/"), path
        return path[len(self.bucket) + 1 :]

    def gather(self, jobs: Iterable[Callable[[], Awaitable[Any]]], limit: int) -> list:
        """Run the jobs with at most ``limit`` in flight, in order."""

        async def main() -> list:
            sem = asyncio.Semaphore(limit)

            async def one(job: Callable[[], Awaitable[Any]]) -> Any:
                async with sem:
                    return await job()

            return await asyncio.gather(*(one(j) for j in jobs))

        return asyncio.run(main())

    # -- buckets ------------------------------------------------------------

    def mkdir(self, root: str) -> None:
        # obstore cannot create buckets: the harness does it with the
        # reference implementation (setup, untimed).
        if self.make_bucket:
            self.make_bucket(root)

    def invalidate_cache(self) -> None:
        """obstore caches nothing."""

    # -- large objects ------------------------------------------------------

    def read_streamed(self, key: str) -> bytes:
        return self.obs.get(self.store, key).bytes()

    def read_parallel(self, key: str) -> bytearray:
        size = self.obs.head(self.store, key)["size"]
        out = bytearray(size)

        def part(start: int, end: int) -> Callable[[], Awaitable[None]]:
            async def job() -> None:
                out[start:end] = memoryview(
                    await self.obs.get_range_async(
                        self.store, key, start=start, end=end
                    )
                )

            return job

        self.gather([part(s, e) for s, e in split_ranges(size)], PARTS_IN_FLIGHT)
        return out

    def cat_file(self, path: str) -> Any:
        """The first call tries both ways and keeps the faster one; it falls
        into the untimed warm-up."""
        key = self.key(path)
        if self._parallel is None:
            self.read_streamed(key)  # connections and server caches are warm
            t0 = time.perf_counter()
            self.read_streamed(key)
            t1 = time.perf_counter()
            data = self.read_parallel(key)
            self._parallel = time.perf_counter() - t1 < t1 - t0
            self.large_read_method = (
                f"parallel ranged GETs ({PART >> 20} MiB x {PARTS_IN_FLIGHT})"
                if self._parallel
                else "one streamed GET"
            )
            return data
        return self.read_parallel(key) if self._parallel else self.read_streamed(key)

    def open(self, path: str, mode: str) -> Any:
        key = self.key(path)
        if mode == "wb":
            if self.large_write_method:
                return _Whole(
                    partial(self.obs.put, self.store, key, use_multipart=False)
                )
            return self.obs.open_writer(
                self.store, key, buffer_size=PART, max_concurrency=PARTS_IN_FLIGHT
            )
        return _Reader(self.obs.open_reader(self.store, key, buffer_size=PART))

    def download(self, path: str, chunk: int) -> int:
        """One GET whose bytes are thrown away as they arrive."""
        got = self.obs.get(self.store, self.key(path))
        return sum(len(b) for b in got.stream(min_chunk_size=chunk))

    def upload(self, local: str, path: str) -> None:
        """One part after another, over one connection."""
        if self.large_write_method:  # the emulator takes no parts
            self.obs.put(self.store, self.key(path), Path(local), use_multipart=False)
            return
        self.obs.put(
            self.store, self.key(path), Path(local), chunk_size=PART, max_concurrency=1
        )

    # -- many objects -------------------------------------------------------

    def cat(self, paths: list[str], batch_size: int = CONCURRENCY) -> dict[str, Any]:
        async def read(key: str) -> Any:
            return await (await self.obs.get_async(self.store, key)).bytes_async()

        got = self.gather([partial(read, self.key(p)) for p in paths], batch_size)
        return dict(zip(paths, got))

    def pipe(self, data: dict[str, bytes]) -> None:
        put = partial(self.obs.put_async, self.store)
        self.gather(
            [partial(put, self.key(p), v) for p, v in data.items()], CONCURRENCY
        )

    def cat_ranges(self, paths: list[str], starts: list[int], ends: list[int]) -> Any:
        assert len(set(paths)) == 1
        # get_ranges merges neighbouring ranges (1 MiB gap by default).
        return self.obs.get_ranges(
            self.store, self.key(paths[0]), starts=starts, ends=ends
        )

    def copy(self, srcs: list[str], dsts: list[str]) -> None:
        copy = partial(self.obs.copy_async, self.store)
        self.gather(
            [partial(copy, self.key(s), self.key(d)) for s, d in zip(srcs, dsts)],
            CONCURRENCY,
        )

    # -- metadata -----------------------------------------------------------

    def info(self, path: str) -> dict[str, Any]:
        meta = self.obs.head(self.store, self.key(path))
        return {"name": path, "size": meta["size"], "type": "file"}

    def exists(self, path: str) -> bool:
        return bool(self.find(path))

    def ls(self, path: str, detail: bool = True) -> list[dict[str, Any]]:
        res = self.obs.list_with_delimiter(self.store, self.key(path))
        dirs = [
            {"name": f"{self.bucket}/{d}", "size": 0, "type": "directory"}
            for d in res["common_prefixes"]
        ]
        return dirs + [self._entry(m) for m in res["objects"]]

    def find(self, path: str, detail: bool = False) -> Any:
        metas = self.obs.list(self.store, self.key(path), chunk_size=1000).collect()
        if detail:
            return {e["name"]: e for e in map(self._entry, metas)}
        return [f"{self.bucket}/{m['path']}" for m in metas]

    def _entry(self, m: Any) -> dict[str, Any]:
        return {"name": f"{self.bucket}/{m['path']}", "size": m["size"], "type": "file"}

    # -- removal ------------------------------------------------------------

    def rm_file(self, path: str) -> None:
        self.obs.delete(self.store, self.key(path))

    def rm(self, path: str | list[str], recursive: bool = False) -> None:
        if isinstance(path, list):
            self.obs.delete(self.store, [self.key(p) for p in path])
            return
        keys = [self.key(p) for p in self.find(path)]
        if keys:
            self.obs.delete(self.store, keys)
        if path == self.bucket and self.remove_bucket:
            self.remove_bucket(path)


def opendal_config(
    target: str, bucket: str, opts: dict[str, Any], real: bool
) -> tuple[str, dict[str, str]]:
    """OpenDAL's scheme and settings for one bucket (all values are strings).
    ``opts`` as for ``obstore_store``; for a real service OpenDAL finds the
    credentials itself."""
    if target == "s3":
        if real:
            region = (opts.get("client_kwargs") or {}).get("region_name")
            return "s3", {"bucket": bucket, **({"region": region} if region else {})}
        return "s3", {
            "bucket": bucket,
            "endpoint": opts["endpoint_url"],
            "access_key_id": opts["key"],
            "secret_access_key": opts["secret"],
            "region": "us-east-1",
            # Not the machine's own AWS settings: path-style is the default.
            "disable_config_load": "true",
        }
    if target == "gcs":
        if real:
            return "gcs", {"bucket": bucket}
        return "gcs", {
            "bucket": bucket,
            "endpoint": opts["endpoint_url"],
            # The emulator takes no login. `allow_anonymous` is the older
            # name of `skip_signature`; a release knows at least one.
            "skip_signature": "true",
            "allow_anonymous": "true",
            "disable_vm_metadata": "true",
            "disable_config_load": "true",
        }
    if target == "azure":
        if real:
            name = opts["account_name"]
            return "azblob", {
                "container": bucket,
                "account_name": name,
                "endpoint": f"https://{name}.blob.core.windows.net",
            }
        parts = dict(
            p.split("=", 1) for p in opts["connection_string"].split(";") if "=" in p
        )
        return "azblob", {
            "container": bucket,
            "account_name": parts["AccountName"],
            "account_key": parts["AccountKey"],
            "endpoint": parts["BlobEndpoint"],
        }
    raise ValueError(target)


class OpendalFS:
    """Apache OpenDAL for one bucket; paths are ``bucket/key``.

    Requests that run many at once go through ``AsyncOperator`` with the
    same limit as the others; file handles, listings and single requests go
    through the blocking ``Operator`` (it releases the GIL while it waits).
    """

    gather = ObstoreFS.gather
    many_read_method = "AsyncOperator.read per object"
    stream_read_method = (
        "one reader, a chunk per read() (one GET or several: see requests)"
    )

    def __init__(
        self,
        target: str,
        root: str,
        opts: dict[str, Any],
        real: bool,
        make_bucket: Callable[[str], None] | None = None,
        remove_bucket: Callable[[str], None] | None = None,
    ) -> None:
        import opendal

        self.make_bucket, self.remove_bucket = make_bucket, remove_bucket
        self.bucket = root.split("/", 1)[0]
        scheme, config = opendal_config(target, self.bucket, opts, real)
        self.aop = opendal.AsyncOperator(scheme, **config)
        self.op = opendal.Operator(scheme, **config)
        #: Set once the service has refused a batch delete.
        self._one_by_one = False
        self._parallel: bool | None = None
        self.large_read_method: str | None = None
        self.large_write_method = WHOLE if target == "gcs" and not real else None
        self.stream_write_method = (
            f"the whole file read into memory, then one write(): {WHOLE}"
            if self.large_write_method
            else f"writer, {PART >> 20} MiB parts in turn"
        )

    def key(self, path: str) -> str:
        assert path == self.bucket or path.startswith(self.bucket + "/"), path
        return path[len(self.bucket) + 1 :]

    def mkdir(self, root: str) -> None:
        # OpenDAL does not create buckets: the harness does (setup, untimed).
        if self.make_bucket:
            self.make_bucket(root)

    def invalidate_cache(self) -> None:
        """OpenDAL caches nothing."""

    # -- large objects ------------------------------------------------------

    def cat_file(self, path: str) -> Any:
        """The first call tries both ways and keeps the faster one; it falls
        into the untimed warm-up."""
        key = self.key(path)
        chunks = {"chunk": PART, "concurrent": PARTS_IN_FLIGHT}
        if self._parallel is None:
            self.op.read(key)  # connections and server caches are warm
            t0 = time.perf_counter()
            self.op.read(key)
            t1 = time.perf_counter()
            data = self.op.read(key, **chunks)
            self._parallel = time.perf_counter() - t1 < t1 - t0
            self.large_read_method = (
                f"concurrent chunks ({PART >> 20} MiB x {PARTS_IN_FLIGHT})"
                if self._parallel
                else "one read"
            )
            return data
        return self.op.read(key, **chunks) if self._parallel else self.op.read(key)

    def open(self, path: str, mode: str) -> Any:
        key = self.key(path)
        if mode == "wb":
            if self.large_write_method:
                return _Whole(partial(self.op.write, key))
            return _Handle(
                self.op.open(key, "wb", chunk=PART, concurrent=PARTS_IN_FLIGHT)
            )
        return _Handle(self.op.open(key, "rb", chunk=PART))

    def download(self, path: str, chunk: int) -> int:
        """One GET whose bytes are thrown away as they arrive."""
        total = 0
        with _Handle(self.op.open(self.key(path), "rb")) as f:
            while b := f.read(chunk):
                total += len(b)
        return total

    def upload(self, local: str, path: str) -> None:
        """One part after another, over one connection."""
        key = self.key(path)
        if self.large_write_method:  # the emulator takes no parts
            self.op.write(key, Path(local).read_bytes())
            return
        with (
            open(local, "rb") as src,
            _Handle(self.op.open(key, "wb", chunk=PART, concurrent=1)) as dst,
        ):
            while b := src.read(PART):
                dst.write(b)

    # -- many objects -------------------------------------------------------

    def cat(self, paths: list[str], batch_size: int = CONCURRENCY) -> dict[str, Any]:
        got = self.gather(
            [partial(self.aop.read, self.key(p)) for p in paths], batch_size
        )
        return dict(zip(paths, got))

    def pipe(self, data: dict[str, bytes]) -> None:
        self.gather(
            [partial(self.aop.write, self.key(p), v) for p, v in data.items()],
            CONCURRENCY,
        )

    def cat_ranges(self, paths: list[str], starts: list[int], ends: list[int]) -> Any:
        assert len(set(paths)) == 1
        key = self.key(paths[0])
        # OpenDAL's Python binding reads one range per call and does not
        # merge neighbours.
        return self.gather(
            [
                partial(self.aop.read, key, offset=s, size=e - s)
                for s, e in zip(starts, ends)
            ],
            CONCURRENCY,
        )

    def copy(self, srcs: list[str], dsts: list[str]) -> None:
        self.gather(
            [
                partial(self.aop.copy, self.key(s), self.key(d))
                for s, d in zip(srcs, dsts)
            ],
            CONCURRENCY,
        )

    # -- metadata -----------------------------------------------------------

    def info(self, path: str) -> dict[str, Any]:
        meta = self.op.stat(self.key(path))
        return {"name": path, "size": meta.content_length, "type": "file"}

    def exists(self, path: str) -> bool:
        return bool(self.find(path))

    def _entries(self, path: str, recursive: bool) -> list[dict[str, Any]]:
        prefix = self.key(path).rstrip("/") + "/"
        out = []
        for e in self.op.list(prefix, recursive=recursive):
            if e.path == prefix:
                continue  # the directory itself
            is_dir = e.path.endswith("/")
            out.append(
                {
                    "name": f"{self.bucket}/{e.path.rstrip('/')}",
                    "size": 0 if is_dir else e.metadata.content_length,
                    "type": "directory" if is_dir else "file",
                }
            )
        return out

    def ls(self, path: str, detail: bool = True) -> list[dict[str, Any]]:
        return self._entries(path, recursive=False)

    def find(self, path: str, detail: bool = False) -> Any:
        files = [e for e in self._entries(path, True) if e["type"] == "file"]
        if detail:
            return {e["name"]: e for e in files}
        return [e["name"] for e in files]

    # -- removal ------------------------------------------------------------

    def rm_file(self, path: str) -> None:
        self.op.delete(self.key(path))

    def _delete(self, keys: list[str]) -> None:
        if not self._one_by_one:
            try:
                # delete_many sends the service's batch request where it has one.
                self.op.delete_many(keys)
                return
            except Exception:  # noqa: BLE001 - whatever the service answers
                # fake-gcs-server has no batch endpoint: single requests,
                # as many at once as the others send.
                self._one_by_one = True
        self.gather([partial(self.aop.delete, k) for k in keys], CONCURRENCY)

    def rm(self, path: str | list[str], recursive: bool = False) -> None:
        if isinstance(path, list):
            self._delete([self.key(p) for p in path])
            return
        keys = [self.key(p) for p in self.find(path)]
        if keys:
            self._delete(keys)
        if path == self.bucket and self.remove_bucket:
            self.remove_bucket(path)


#: fake-gcs-server has no multipart upload in the XML API ("invalid
#: uploadType"), which is how obstore and OpenDAL upload in parts. Against
#: the emulator they send an object in one request, and the result says so.
WHOLE = "one request for the whole object (the emulator has no multipart upload)"


class _Whole:
    """A file for writing that sends everything in one request on close."""

    def __init__(self, put: Callable[[bytes], Any]) -> None:
        self.put, self.parts = put, []
        self.write = self.parts.append

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc: object) -> None:
        self.put(b"".join(self.parts))


class _Handle:
    """``with`` on top of OpenDAL's blocking file."""

    def __init__(self, f: Any) -> None:
        self.f = f
        self.read, self.write = f.read, f.write

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc: object) -> None:
        self.f.close()


class _Reader:
    """``with`` and ``bytes`` on top of obstore's readable file."""

    def __init__(self, f: Any) -> None:
        self.f = f

    def read(self, n: int) -> Any:
        return self.f.read(n)

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc: object) -> None:
        self.f.close()


class MountFS:
    """A kernel mount. ``drop`` is the command that empties the page cache:
    without it every read after the first is served from memory, which
    measures nothing."""

    def __init__(self, mount: str, drop: list[str]) -> None:
        self.mount, self.drop = Path(mount), drop
        self.pool = ThreadPoolExecutor(CONCURRENCY)

    def p(self, path: str) -> str:
        return str(self.mount / path.lstrip("/"))

    def invalidate_cache(self) -> None:
        subprocess.run(self.drop, check=True, capture_output=True, timeout=60)

    def makedirs(self, path: str, exist_ok: bool = False) -> None:
        os.makedirs(self.p(path), exist_ok=exist_ok)

    def open(self, path: str, mode: str) -> Any:
        return open(self.p(path), mode, buffering=0)

    def cat_file(self, path: str) -> bytes:
        return Path(self.p(path)).read_bytes()

    def cat(self, paths: list[str]) -> dict[str, bytes]:
        return dict(zip(paths, self.pool.map(self.cat_file, paths)))

    def pipe_file(self, path: str, data: bytes) -> None:
        Path(self.p(path)).write_bytes(data)

    def pipe(self, data: dict[str, bytes]) -> None:
        list(self.pool.map(lambda kv: self.pipe_file(*kv), data.items()))

    def cat_ranges(self, paths: list[str], starts: list[int], ends: list[int]) -> Any:
        fd = os.open(self.p(paths[0]), os.O_RDONLY)
        try:
            return list(
                self.pool.map(lambda s, e: os.pread(fd, e - s, s), starts, ends)
            )
        finally:
            os.close(fd)

    def copy_one(self, src: str, dst: str) -> None:
        """``copy_file_range`` lets CIFS copy on the server."""
        if not hasattr(os, "copy_file_range"):
            shutil.copyfile(self.p(src), self.p(dst))
            return
        with open(self.p(src), "rb") as s, open(self.p(dst), "wb") as d:
            while os.copy_file_range(s.fileno(), d.fileno(), 1 << 30):
                pass

    def copy(self, srcs: list[str], dsts: list[str]) -> None:
        list(self.pool.map(self.copy_one, srcs, dsts))

    def info(self, path: str) -> dict[str, Any]:
        st = os.stat(self.p(path))
        kind = "directory" if os.path.isdir(self.p(path)) else "file"
        return {"name": path, "size": st.st_size, "type": kind}

    def exists(self, path: str) -> bool:
        return os.path.exists(self.p(path))

    def ls(self, path: str, detail: bool = True) -> list[dict[str, Any]]:
        with os.scandir(self.p(path)) as it:
            return [
                {
                    "name": f"{path}/{e.name}",
                    "size": e.stat().st_size,
                    "type": "directory" if e.is_dir() else "file",
                }
                for e in it
            ]

    def find(self, path: str, detail: bool = False) -> Any:
        out: dict[str, dict[str, Any]] = {}
        for e in self.ls(path):
            if e["type"] == "directory":
                out.update(self.find(e["name"], detail=True))
            else:
                out[e["name"]] = e
        return out if detail else list(out)

    def rm_file(self, path: str) -> None:
        os.unlink(self.p(path))

    def rm(self, path: str | list[str], recursive: bool = False) -> None:
        if isinstance(path, list):
            list(self.pool.map(self.rm_file, path))
        else:
            shutil.rmtree(self.p(path))
