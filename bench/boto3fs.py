"""A boto3 benchmark adapter: the fsspec calls ``pyworker.py`` makes,
implemented the way a boto3 user would write them.

boto3 is not an fsspec filesystem, so this module maps each call the
workloads use to boto3's own API, with boto3's defaults and nothing tuned:

* whole-object reads (``cat_file``) use ``download_fileobj``: S3Transfer's
  parallel ranged GETs (``TransferConfig()``: 8 MiB parts, 10 threads);
* ``open('wb')`` streams the ``write()`` calls into ``upload_fileobj``
  (S3Transfer's multipart upload of a non-seekable stream, same config);
* ``open('rb')`` reads the ``get_object`` body stream;
* calls on many objects (``cat``, ``pipe``, ``cat_ranges``, ``copy``) run
  one request per object on a thread pool as wide as botocore's connection
  pool (``max_pool_connections``, 10);
* ``ls``/``find`` page through ``list_objects_v2``, ``info`` is
  ``head_object``, ``rm`` of many keys is ``delete_objects`` (1000 a call),
  ``copy`` is the server-side ``copy_object``.

Paths are ``bucket/key`` as in s3fs, and ``info``/``ls``/``find`` return
s3fs-shaped entries (``name``, ``size``, ``type``) so the worker's checks
apply unchanged. Only what the workloads need is implemented.
"""

from __future__ import annotations

import io
import queue
import threading
from collections.abc import Iterator, Sequence
from concurrent.futures import ThreadPoolExecutor
from typing import Any, Self

import boto3
from boto3.s3.transfer import TransferConfig
from botocore.endpoint import MAX_POOL_CONNECTIONS
from botocore.exceptions import ClientError

#: botocore's default connection pool size; the thread pool matches it so
#: neither waits on the other.
POOL = MAX_POOL_CONNECTIONS
#: ``delete_objects`` takes at most this many keys per request.
DELETE_BATCH = 1000


def _missing(e: ClientError) -> bool:
    code = e.response.get("Error", {}).get("Code", "")
    return code in ("404", "NoSuchKey", "NotFound", "NoSuchBucket")


class _StreamReader(io.RawIOBase):
    """A non-seekable stream fed by ``write()`` calls from another thread
    (``upload_fileobj``'s reader thread pulls, the caller pushes)."""

    def __init__(self) -> None:
        super().__init__()
        self._q: queue.Queue[bytes | None] = queue.Queue(maxsize=4)
        self._buf = memoryview(b"")
        self._eof = False

    def readable(self) -> bool:
        return True

    def read(self, size: int = -1) -> bytes:
        out = bytearray()
        while (size < 0 or len(out) < size) and not (self._eof and not self._buf):
            if not self._buf:
                item = self._q.get()
                if item is None:
                    self._eof = True
                    continue
                self._buf = memoryview(item)
            take = len(self._buf) if size < 0 else min(size - len(out), len(self._buf))
            out += self._buf[:take]
            self._buf = self._buf[take:]
        return bytes(out)


class _Writer:
    """``open(path, 'wb')``: ``write()`` feeds ``upload_fileobj`` running on
    a background thread; ``close()`` ends the stream and waits for it."""

    def __init__(self, fs: Boto3FileSystem, bucket: str, key: str) -> None:
        self._stream = _StreamReader()
        self._error: BaseException | None = None

        def upload() -> None:
            try:
                fs.client.upload_fileobj(self._stream, bucket, key, Config=fs.transfer)
            except BaseException as e:  # noqa: BLE001 - re-raised in write()/close()
                self._error = e

        self._thread = threading.Thread(target=upload, daemon=True)
        self._thread.start()

    def _push(self, data: bytes | None) -> None:
        # Never block for good on a full queue once the upload has died.
        while True:
            if self._error is not None:
                raise self._error
            try:
                self._stream._q.put(data, timeout=0.1)
                return
            except queue.Full:
                continue

    def write(self, data: bytes) -> int:
        self._push(bytes(data))
        return len(data)

    def close(self) -> None:
        if self._thread.is_alive():
            self._push(None)
        self._thread.join()
        if self._error is not None:
            raise self._error

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()


class _Reader:
    """``open(path, 'rb')``: the ``get_object`` body stream."""

    def __init__(self, body: Any) -> None:
        self._body = body

    def read(self, size: int = -1) -> bytes:
        return self._body.read(None if size < 0 else size)

    def close(self) -> None:
        self._body.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()


class Boto3FileSystem:
    """The subset of the fsspec API the benchmark workloads call, on boto3.

    Takes s3fs's option names (``key``, ``secret``, ``endpoint_url``)."""

    protocol = "s3"

    def __init__(
        self,
        key: str | None = None,
        secret: str | None = None,
        endpoint_url: str | None = None,
        region: str = "us-east-1",
        **_ignored: Any,
    ) -> None:
        self.client = boto3.session.Session().client(
            "s3",
            aws_access_key_id=key,
            aws_secret_access_key=secret,
            endpoint_url=endpoint_url,
            region_name=region,
        )
        self.transfer = TransferConfig()
        self._pool = ThreadPoolExecutor(POOL, thread_name_prefix="boto3fs")

    # -- paths --------------------------------------------------------------

    @staticmethod
    def _split(path: str) -> tuple[str, str]:
        path = path.removeprefix("s3://").strip("/")
        bucket, _, key = path.partition("/")
        return bucket, key

    def _map(self, fn: Any, *args: Sequence[Any]) -> list[Any]:
        return list(self._pool.map(fn, *args))

    # -- no-ops (S3 has no directories, nothing is cached) ------------------

    def makedirs(self, path: str, exist_ok: bool = False) -> None:
        pass

    def invalidate_cache(self, path: str | None = None) -> None:
        pass

    # -- buckets ------------------------------------------------------------

    def mkdir(self, path: str, **_kw: Any) -> None:
        bucket, key = self._split(path)
        if not key:
            self.client.create_bucket(Bucket=bucket)

    # -- reads --------------------------------------------------------------

    def cat_file(
        self, path: str, start: int | None = None, end: int | None = None
    ) -> bytes:
        bucket, key = self._split(path)
        if start is None and end is None:
            buf = io.BytesIO()
            self.client.download_fileobj(bucket, key, buf, Config=self.transfer)
            return buf.getvalue()
        rng = f"bytes={start or 0}-{'' if end is None else end - 1}"
        return self.client.get_object(Bucket=bucket, Key=key, Range=rng)["Body"].read()

    def _get(self, path: str) -> bytes:
        bucket, key = self._split(path)
        return self.client.get_object(Bucket=bucket, Key=key)["Body"].read()

    def cat(self, paths: list[str]) -> dict[str, bytes]:
        return dict(zip(paths, self._map(self._get, paths)))

    def cat_ranges(
        self, paths: list[str], starts: list[int], ends: list[int]
    ) -> list[bytes]:
        return self._map(self.cat_file, paths, starts, ends)

    def open(self, path: str, mode: str = "rb", **_kw: Any) -> _Reader | _Writer:
        bucket, key = self._split(path)
        if mode == "rb":
            return _Reader(self.client.get_object(Bucket=bucket, Key=key)["Body"])
        if mode == "wb":
            return _Writer(self, bucket, key)
        raise NotImplementedError(f"mode {mode!r}")

    # -- writes -------------------------------------------------------------

    def pipe_file(self, path: str, data: bytes) -> None:
        bucket, key = self._split(path)
        self.client.put_object(Bucket=bucket, Key=key, Body=data)

    def pipe(self, items: dict[str, bytes]) -> None:
        self._map(self.pipe_file, list(items), list(items.values()))

    def _copy_one(self, src: str, dst: str) -> None:
        sb, sk = self._split(src)
        db, dk = self._split(dst)
        self.client.copy_object(Bucket=db, Key=dk, CopySource={"Bucket": sb, "Key": sk})

    def copy(self, src: str | list[str], dst: str | list[str]) -> None:
        if isinstance(src, str):
            assert isinstance(dst, str)
            self._copy_one(src, dst)
        else:
            self._map(self._copy_one, list(src), list(dst))

    # -- metadata -----------------------------------------------------------

    def info(self, path: str) -> dict[str, Any]:
        bucket, key = self._split(path)
        if not key:
            self.client.head_bucket(Bucket=bucket)
            return {"name": bucket, "size": 0, "type": "directory"}
        try:
            h = self.client.head_object(Bucket=bucket, Key=key)
            return {
                "name": f"{bucket}/{key}",
                "size": h["ContentLength"],
                "type": "file",
                "ETag": h.get("ETag"),
                "LastModified": h.get("LastModified"),
            }
        except ClientError as e:
            if not _missing(e):
                raise
        r = self.client.list_objects_v2(Bucket=bucket, Prefix=key + "/", MaxKeys=1)
        if r.get("KeyCount", 0):
            return {"name": f"{bucket}/{key}", "size": 0, "type": "directory"}
        raise FileNotFoundError(path)

    def exists(self, path: str) -> bool:
        try:
            self.info(path)
            return True
        except FileNotFoundError:
            return False
        except ClientError as e:
            if _missing(e):
                return False
            raise

    def _pages(
        self, bucket: str, prefix: str, delimiter: str | None
    ) -> Iterator[dict[str, Any]]:
        kw: dict[str, Any] = {"Bucket": bucket, "Prefix": prefix}
        if delimiter:
            kw["Delimiter"] = delimiter
        yield from self.client.get_paginator("list_objects_v2").paginate(**kw)

    def ls(self, path: str, detail: bool = True) -> list[Any]:
        bucket, key = self._split(path)
        prefix = f"{key}/" if key else ""
        out: list[dict[str, Any]] = []
        for page in self._pages(bucket, prefix, "/"):
            for p in page.get("CommonPrefixes", []):
                out.append(
                    {
                        "name": f"{bucket}/{p['Prefix'].rstrip('/')}",
                        "size": 0,
                        "type": "directory",
                    }
                )
            for o in page.get("Contents", []):
                out.append(
                    {"name": f"{bucket}/{o['Key']}", "size": o["Size"], "type": "file"}
                )
        return out if detail else [e["name"] for e in out]

    def find(self, path: str, detail: bool = False) -> Any:
        bucket, key = self._split(path)
        prefix = f"{key}/" if key else ""
        found = {
            f"{bucket}/{o['Key']}": {
                "name": f"{bucket}/{o['Key']}",
                "size": o["Size"],
                "type": "file",
            }
            for page in self._pages(bucket, prefix, None)
            for o in page.get("Contents", [])
        }
        return found if detail else sorted(found)

    # -- deletes ------------------------------------------------------------

    def rm_file(self, path: str) -> None:
        bucket, key = self._split(path)
        self.client.delete_object(Bucket=bucket, Key=key)

    def _delete_keys(self, bucket: str, keys: list[str]) -> None:
        batches = [
            keys[i : i + DELETE_BATCH] for i in range(0, len(keys), DELETE_BATCH)
        ]

        def one(batch: list[str]) -> None:
            r = self.client.delete_objects(
                Bucket=bucket,
                Delete={"Objects": [{"Key": k} for k in batch], "Quiet": True},
            )
            if r.get("Errors"):
                raise OSError(f"delete_objects failed: {r['Errors'][:3]}")

        self._map(one, batches)

    def rm(self, path: str | list[str], recursive: bool = False) -> None:
        if isinstance(path, str):
            bucket, key = self._split(path)
            if not recursive:
                self.rm_file(path)
                return
            keys = [self._split(p)[1] for p in self.find(path)]
            if key and not keys:
                keys = [key]
            self._delete_keys(bucket, keys)
            if not key:
                self.client.delete_bucket(Bucket=bucket)
            return
        by_bucket: dict[str, list[str]] = {}
        for p in path:
            b, k = self._split(p)
            by_bucket.setdefault(b, []).append(k)
        for b, keys in by_bucket.items():
            self._delete_keys(b, keys)
