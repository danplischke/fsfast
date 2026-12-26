"""fsfast's ``ftp://`` filesystem: a drop-in for
``fsspec.implementations.ftp.FTPFileSystem``."""

from __future__ import annotations

import os
import uuid
from typing import Any

from fsspec.utils import infer_storage_options

from ._base import FsfastFileSystem

__all__ = ["FTPFileSystem"]


class FTPFileSystem(FsfastFileSystem):
    """A filesystem over FTP, with explicit TLS if ``tls=True``.

    The options are those of ``fsspec.implementations.ftp.FTPFileSystem``
    (``host``, ``port``, ``username``, ``password``, ``acct``,
    ``block_size``, ``tempdir``, ``timeout``, ``encoding``, ``tls``) and
    fsfast's own: ``connections``, ``atomic_writes``, ``info_expiry_time``,
    ``keepalive_interval``, ``tls_verify``, ``tls_max_version`` and
    ``ca_bundle``. Unlike the reference, the certificate of a TLS server is
    verified, unknown options are errors, and implicit TLS (a string as
    ``tls``) and ``ssl_context`` are not supported.

    On a server without ``MLST``, ``info`` has to list the parent directory.
    It answers from that listing for ``info_expiry_time`` seconds, 1 by
    default, so a file that somebody else changes or deletes may show late by
    that much. New files and one's own changes show at once. 0 asks every
    time, which is also the default with ``use_listings_cache=False``.
    """

    protocol = "ftp"
    root_marker = "/"
    cachable = False
    blocksize = 2**16
    _rust_protocol = "ftp"
    _seek_read_ranges = True
    _put_makes_parents = True
    _touch_defers_in_transaction = True

    def __init__(
        self,
        host: str,
        port: int = 21,
        username: str | None = None,
        password: str | None = None,
        acct: str | None = None,
        block_size: int | None = None,
        tempdir: str | None = None,
        timeout: float = 30,
        encoding: str = "utf-8",
        tls: bool | str = False,
        **kwargs: Any,
    ) -> None:
        if self._cached:
            return
        self.host = host
        self.port = port
        self.tempdir = tempdir or "/tmp"
        self.timeout = timeout
        self.encoding = encoding
        self.tls = tls
        if block_size is not None:
            self.blocksize = block_size
        python_opts = {
            k: kwargs.pop(k) for k in ("asynchronous", "loop", "batch_size") if k in kwargs
        }
        opts = dict(
            host=host,
            port=port,
            username=username,
            password=password,
            acct=acct,
            timeout=timeout,
            encoding=encoding,
            tls=tls,
            **kwargs,
        )
        if not kwargs.get("use_listings_cache", True):
            # Who turns off cached listings wants fresh answers.
            opts.setdefault("info_expiry_time", 0)
        if isinstance(opts.get("ca_bundle"), os.PathLike):
            opts["ca_bundle"] = os.fspath(opts["ca_bundle"])
        opts = {k: v for k, v in opts.items() if v is not None}
        super().__init__(**opts, **python_opts)
        self._rfs.call("connect")

    @classmethod
    def _strip_protocol(cls, path: Any) -> str:
        if isinstance(path, list):
            return [cls._strip_protocol(p) for p in path]
        path = os.fspath(path) if isinstance(path, os.PathLike) else path
        return "/" + infer_storage_options(path)["path"].lstrip("/").rstrip("/")

    @staticmethod
    def _get_kwargs_from_urls(urlpath: str) -> dict[str, Any]:
        out = infer_storage_options(urlpath)
        out.pop("path", None)
        out.pop("protocol", None)
        return out

    # ------------------------------------------------------------------
    # where the reference differs from fsspec's generic behaviour

    # As the reference, names alone are sorted; unlike it, they are full
    # paths (fsspec's contract, and every other fsfast filesystem).
    def ls(self, path: Any, detail: bool = True, **kwargs: Any) -> list[Any]:
        out = super().ls(path, detail=detail, **kwargs)
        return out if detail else sorted(out)

    async def _ls(self, path: Any, detail: bool = True, **kwargs: Any) -> list[Any]:
        out = await super()._ls(path, detail=detail, **kwargs)
        return out if detail else sorted(out)

    def mv(self, path1: Any, path2: Any, **kwargs: Any) -> None:
        """Rename (``RNFR``/``RNTO``; directories move whole)."""
        self._rfs.mv_file(self._strip(path1), self._strip(path2))

    def modified(self, path: Any) -> Any:
        # The reference has none; ``info()`` has the server's ``modify``.
        raise NotImplementedError

    async def _modified(self, path: Any) -> Any:
        raise NotImplementedError

    def created(self, path: Any) -> Any:
        raise NotImplementedError

    async def _created(self, path: Any) -> Any:
        raise NotImplementedError

    def get_file(
        self, rpath: Any, lpath: Any, callback: Any = None, outfile: Any = None, **kwargs: Any
    ) -> None:
        from fsspec.callbacks import DEFAULT_CALLBACK

        try:
            super().get_file(
                rpath, lpath, callback=callback or DEFAULT_CALLBACK, outfile=outfile, **kwargs
            )
        except IsADirectoryError:
            if outfile is not None or not self.isdir(rpath):
                raise
            os.makedirs(lpath, exist_ok=True)

    def put_file(self, lpath: Any, rpath: Any, callback: Any = None, **kwargs: Any) -> None:
        from fsspec.callbacks import DEFAULT_CALLBACK

        super().put_file(lpath, rpath, callback=callback or DEFAULT_CALLBACK, **kwargs)

    def _transaction_temp_path(self, path: str) -> str:
        # fsspec writes deferred files to <tempdir>/<uuid>.
        return "/".join([self.tempdir, str(uuid.uuid4())])
