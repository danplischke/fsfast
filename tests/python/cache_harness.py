"""Harness for the cache tests (docs/phases/cache-plan.md, sections 6 and 10).

The tests reach the caches only through fsspec's public interface, so one test
file runs against two implementations, chosen by ``FSFAST_CACHE_IMPL``:

``fsfast`` (default)
    the classes of ``fsfast._cached``. While that module does not exist, the
    test modules that call :func:`require_implementation` are skipped.
``fsspec``
    the installed fsspec's own caches: the baseline the plan's step 0 records.

The targets are in-process filesystems. Each "account" (endpoint, access key,
token, world) has its own store, as separate servers would, and every data
and metadata request is logged.
"""

from __future__ import annotations

import asyncio
import hashlib
import importlib
import importlib.util
import io
import os
import time
from typing import Any

import fsspec
import pytest
from fsspec.asyn import AsyncFileSystem
from fsspec.spec import AbstractBufferedFile, AbstractFileSystem

IMPL = os.environ.get("FSFAST_CACHE_IMPL", "fsfast")

KINDS = ("simplecache", "filecache", "blockcache")
_CLASS_NAMES = {
    "simplecache": "SimpleCacheFileSystem",
    "filecache": "WholeFileCacheFileSystem",
    "blockcache": "CachingFileSystem",
}
DATA_OPS = ("cat_file", "fetch", "get_file")


def require_implementation() -> None:
    """Skip the calling module while the chosen implementation does not exist."""
    if IMPL not in ("fsfast", "fsspec"):
        raise ValueError(f"FSFAST_CACHE_IMPL is {IMPL!r}; use 'fsfast' or 'fsspec'")
    if IMPL == "fsfast" and importlib.util.find_spec("fsfast._cached") is None:
        pytest.skip(
            "fsfast._cached is not built yet (cache plan, step 2); "
            "FSFAST_CACHE_IMPL=fsspec runs the baseline",
            allow_module_level=True,
        )


def cache_class(kind: str) -> type:
    if IMPL == "fsspec":
        return fsspec.get_filesystem_class(kind)
    module = importlib.import_module("fsfast._cached")
    if not hasattr(module, _CLASS_NAMES[kind]):
        pytest.skip(f"fsfast._cached has no {kind} yet (cache plan, step 4)")
    return getattr(module, _CLASS_NAMES[kind])


def make_cache(kind: str, target: AbstractFileSystem, storage: Any, **kwargs: Any):
    return cache_class(kind)(
        fs=target, cache_storage=str(storage), skip_instance_cache=True, **kwargs
    )


class Clock:
    """``time.time`` moved forward on request, so that entries expire at once."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch) -> None:
        self.offset = 0.0
        real = time.time
        monkeypatch.setattr(time, "time", lambda: real() + self.offset)

    def advance(self, seconds: float) -> None:
        self.offset += seconds


class Store:
    """The files of one account, the requests made to it, and injected faults."""

    def __init__(self) -> None:
        self.files: dict[str, bytes] = {}
        self.log: list[tuple[str, str]] = []
        self.faults: set[str] = set()

    def data_requests(self) -> int:
        return sum(op in DATA_OPS for op, _ in self.log)

    def fail_once(self, op: str) -> None:
        """Make the next data request of kind ``op`` fail halfway."""
        self.faults.add(op)

    def take_fault(self, op: str) -> bool:
        if op in self.faults:
            self.faults.remove(op)
            return True
        return False


ACCOUNTS: dict[tuple[Any, ...], Store] = {}


def reset_accounts() -> None:
    ACCOUNTS.clear()


class _TargetFile(AbstractBufferedFile):
    def _fetch_range(self, start: int, end: int) -> bytes:
        return self.fs.read_data("fetch", self.path, start, end)

    def _initiate_upload(self) -> None:
        self._parts = io.BytesIO()
        if self.mode == "ab":
            self._parts.write(self.fs.store.files.get(self.path, b""))

    def _upload_chunk(self, final: bool = False) -> bool:
        self._parts.write(self.buffer.getvalue())
        if final and self.autocommit:
            self.commit()
        return True

    def commit(self) -> None:
        self.fs.store.files[self.path] = self._parts.getvalue()

    def discard(self) -> None:
        pass


class _TargetOps:
    """What the sync and the async target share: an account's store."""

    def _connect(
        self,
        endpoint_url: str | None,
        key: str | None,
        token: str | None,
        client_kwargs: dict | None,
        world: str,
    ) -> None:
        endpoint = endpoint_url or (client_kwargs or {}).get("endpoint_url")
        if self.reads_environment:
            endpoint = endpoint or os.environ.get("AWS_ENDPOINT_URL")
            key = key or os.environ.get("AWS_ACCESS_KEY_ID")
        self.store = ACCOUNTS.setdefault((world, endpoint, key, token), Store())

    @classmethod
    def _strip_protocol(cls, path):
        if isinstance(path, list):
            return [cls._strip_protocol(p) for p in path]
        return str(path).removeprefix(f"{cls.protocol}://").strip("/")

    def read_data(
        self, op: str, path: str, start: int | None, end: int | None
    ) -> bytes:
        path = self._strip_protocol(path)
        self.store.log.append((op, path))
        if path not in self.store.files:
            raise FileNotFoundError(path)
        if self.store.take_fault(op):
            raise OSError("injected failure halfway")
        return self.store.files[path][start:end]

    def _describe(self, path: str) -> dict:
        path = self._strip_protocol(path)
        self.store.log.append(("info", path))
        files = self.store.files
        if path in files:
            data = files[path]
            etag = hashlib.sha256(data).hexdigest()
            return {"name": path, "size": len(data), "type": "file", "etag": etag}
        if not path or any(p.startswith(path + "/") for p in files):
            return {"name": path, "size": 0, "type": "directory"}
        raise FileNotFoundError(path)

    def _listing(self, path: str, detail: bool):
        path = self._strip_protocol(path)
        if path in self.store.files:
            entries = [self._describe(path)]
        else:
            prefix = path + "/" if path else ""
            names = {
                prefix + p[len(prefix) :].split("/")[0]
                for p in self.store.files
                if p.startswith(prefix)
            }
            if not names and path:
                raise FileNotFoundError(path)
            entries = [self._describe(n) for n in sorted(names)]
        return entries if detail else [e["name"] for e in entries]

    def _remove(self, path: str) -> None:
        # Test files have a suffix and directories none: a directory exists only
        # through its files, so removing one after them is not an error.
        path = self._strip_protocol(path)
        missing = self.store.files.pop(path, None) is None
        if missing and "." in path.rsplit("/", 1)[-1]:
            raise FileNotFoundError(path)

    def _copy_one(self, path1: str, path2: str) -> None:
        source = self._strip_protocol(path1)
        if source in self.store.files:
            self.store.files[self._strip_protocol(path2)] = self.store.files[source]
        elif not any(p.startswith(source + "/") for p in self.store.files):
            raise FileNotFoundError(source)

    def _download(self, rpath: str, lpath: str) -> None:
        rpath = self._strip_protocol(rpath)
        if self._describe(rpath)["type"] == "directory":
            os.makedirs(lpath, exist_ok=True)
            return
        self.store.log.append(("get_file", rpath))
        data = self.store.files[rpath]
        with open(lpath, "wb") as f:
            if self.store.take_fault("get_file"):
                f.write(data[: len(data) // 2])
                raise OSError("injected failure halfway")
            f.write(data)

    def _upload(self, lpath: str, rpath: str) -> None:
        if os.path.isfile(lpath):
            with open(lpath, "rb") as f:
                self.store.files[self._strip_protocol(rpath)] = f.read()


class TargetFS(_TargetOps, AbstractFileSystem):
    """A synchronous target; its files are ``AbstractBufferedFile``."""

    protocol = "cachetest"
    reads_environment = False

    def __init__(
        self,
        endpoint_url=None,
        key=None,
        secret=None,
        token=None,
        password=None,
        client_kwargs=None,
        world="default",
        **kwargs,
    ):
        super().__init__(**kwargs)
        self._connect(endpoint_url, key, token, client_kwargs, world)

    def info(self, path, **kwargs):
        return self._describe(path)

    def ls(self, path, detail=True, **kwargs):
        return self._listing(path, detail)

    def cat_file(self, path, start=None, end=None, **kwargs):
        return self.read_data("cat_file", path, start, end)

    def get_file(self, rpath, lpath, **kwargs):
        self._download(rpath, lpath)

    def put_file(self, lpath, rpath, **kwargs):
        self._upload(lpath, rpath)

    def pipe_file(self, path, value, **kwargs):
        self.store.files[self._strip_protocol(path)] = bytes(value)

    def cp_file(self, path1, path2, **kwargs):
        self._copy_one(path1, path2)

    def rm_file(self, path):
        self._remove(path)

    def _rm(self, path):
        self._remove(path)

    def mkdir(self, path, create_parents=True, **kwargs):
        pass

    def makedirs(self, path, exist_ok=False):
        pass

    def rmdir(self, path):
        pass

    def _open(self, path, mode="rb", **kwargs):
        return _TargetFile(self, self._strip_protocol(path), mode=mode, **kwargs)


class S3LikeFS(TargetFS):
    """A target under the ``s3`` protocol that takes its account from the
    environment when the options name none."""

    protocol = "s3"
    reads_environment = True


class AsyncTargetFS(_TargetOps, AsyncFileSystem):
    """An async target; ``latency`` seconds pass on every request."""

    protocol = "cacheasync"
    reads_environment = False

    def __init__(self, world="default", latency=0.0, **kwargs):
        super().__init__(**kwargs)
        self.latency = latency
        self._connect(None, None, None, None, world)

    async def _wait(self) -> None:
        if self.latency:
            await asyncio.sleep(self.latency)

    async def _info(self, path, **kwargs):
        await self._wait()
        return self._describe(path)

    async def _ls(self, path, detail=True, **kwargs):
        await self._wait()
        return self._listing(path, detail)

    async def _cat_file(self, path, start=None, end=None, **kwargs):
        await self._wait()
        return self.read_data("cat_file", path, start, end)

    async def _get_file(self, rpath, lpath, **kwargs):
        await self._wait()
        self._download(rpath, lpath)

    async def _put_file(self, lpath, rpath, **kwargs):
        await self._wait()
        self._upload(lpath, rpath)

    async def _pipe_file(self, path, value, **kwargs):
        await self._wait()
        self.store.files[self._strip_protocol(path)] = bytes(value)

    async def _cp_file(self, path1, path2, **kwargs):
        await self._wait()
        self._copy_one(path1, path2)

    async def _rm_file(self, path, **kwargs):
        await self._wait()
        self._remove(path)

    async def _mkdir(self, path, create_parents=True, **kwargs):
        pass

    async def _makedirs(self, path, exist_ok=False):
        pass

    def _open(self, path, mode="rb", **kwargs):
        return _TargetFile(self, self._strip_protocol(path), mode=mode, **kwargs)


def target(cls: type = TargetFS, **kwargs: Any):
    return cls(skip_instance_cache=True, **kwargs)


def outcome(call, *args: Any, **kwargs: Any) -> tuple[str, Any]:
    """What a call produced: its value, or the name of what it raised."""
    try:
        return "ok", call(*args, **kwargs)
    except Exception as e:  # noqa: BLE001 - the two sides are compared
        return "raised", type(e).__name__
