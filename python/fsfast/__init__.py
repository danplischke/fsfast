"""fsfast: Rust implementations of fsspec filesystems.

The classes are drop-in replacements for fsspec's: same protocols, the same
``storage_options``, ``info()`` keys, error types and path semantics, with
the whole data path (sync and async methods, file objects, caching, batching)
in Rust.

Use them directly::

    import fsfast
    fs = fsfast.LocalFileSystem()

or swap them into fsspec's registry so existing code picks them up::

    fsfast.install()                 # every protocol fsfast implements
    fsfast.install(["memory"])       # selected protocols

Setting ``FSFAST_OVERRIDE=file,memory,s3`` (or ``all``) in the environment
installs them when ``fsfast`` is imported.

Installing any of them also registers :class:`ReferenceFileSystem` for
``reference``, so fsspec's reference filesystem accepts fsfast targets in both
its sync and async modes.

:func:`install` also registers the caches :class:`SimpleCacheFileSystem`
(``simplecache``), :class:`WholeFileCacheFileSystem` (``filecache``) and
:class:`CachingFileSystem` (``blockcache``/``cached``); see docs/CACHING.md.

Protocols: ``file``/``local``, ``memory``, ``http``/``https``
(fsspec's HTTPFileSystem), ``s3``/``s3a`` (s3fs), ``smb`` and
``sftp``/``ssh`` and ``ftp`` (fsspec's), ``gs``/``gcs`` (gcsfs) and
``abfs``/``az``/``abfss`` (adlfs).
"""

from __future__ import annotations

import atexit
import os
import warnings
from typing import Any

import fsspec

from . import _core
from ._base import FsfastFileSystem
from ._cached import (
    CachingFileSystem,
    SimpleCacheFileSystem,
    WholeFileCacheFileSystem,
)
from ._core import PreconditionFailed, available_protocols, runtime_info
from ._exit import wait_for_arrow
from ._file import FsfastFile
from ._local import LocalFileSystem
from ._azure import AzureBlobFileSystem
from ._ftp import FTPFileSystem
from ._gcs import GCSFileSystem
from ._http import HTTPFileSystem
from ._memory import MemoryFileSystem
from ._reference import ReferenceFileSystem
from ._reference_parquet import ParquetMapper as LazyReferenceMapper
from ._s3 import S3FileSystem
from ._sftp import SFTPFileSystem
from ._smb import SMBFileSystem

__version__: str = _core.__version__

atexit.register(wait_for_arrow)

__all__ = [
    "AzureBlobFileSystem",
    "CachingFileSystem",
    "FTPFileSystem",
    "FsfastFile",
    "FsfastFileSystem",
    "GCSFileSystem",
    "HTTPFileSystem",
    "LazyReferenceMapper",
    "LocalFileSystem",
    "MemoryFileSystem",
    "S3FileSystem",
    "SFTPFileSystem",
    "SimpleCacheFileSystem",
    "SMBFileSystem",
    "WholeFileCacheFileSystem",
    "PreconditionFailed",
    "ReferenceFileSystem",
    "__version__",
    "available_protocols",
    "install",
    "installed",
    "reset_stats",
    "runtime_info",
    "stats",
    "tuning",
    "uninstall",
]

#: fsspec protocol name -> fsfast class.
CLASSES: dict[str, type[FsfastFileSystem]] = {
    "file": LocalFileSystem,
    "local": LocalFileSystem,
    "memory": MemoryFileSystem,
    "http": HTTPFileSystem,
    "https": HTTPFileSystem,
    "s3": S3FileSystem,
    "s3a": S3FileSystem,
    "ftp": FTPFileSystem,
    "smb": SMBFileSystem,
    "sftp": SFTPFileSystem,
    "ssh": SFTPFileSystem,
    "gs": GCSFileSystem,
    "gcs": GCSFileSystem,
    "abfs": AzureBlobFileSystem,
    "az": AzureBlobFileSystem,
    "abfss": AzureBlobFileSystem,
}

# Classes of protocols whose backend is not compiled into this build of the
# extension are left out, so install() never registers a broken class.
CLASSES = {k: v for k, v in CLASSES.items() if v._rust_protocol in _core.available_protocols()}

#: fsspec protocol name -> fsfast's cache class. Not in ``CLASSES``: a cache
#: has no Rust backend.
_CACHES: dict[str, type] = {
    "simplecache": SimpleCacheFileSystem,
    "filecache": WholeFileCacheFileSystem,
    "blockcache": CachingFileSystem,
    "cached": CachingFileSystem,
}

#: Not a protocol of ours (it has no Rust backend, so it is not in
#: ``CLASSES``): fsspec's reference filesystem, registered beside them.
_REFERENCE = "reference"

_previous: dict[str, Any] = {}


def _class_of(name: str) -> type:
    if name == _REFERENCE:
        return ReferenceFileSystem
    return _CACHES[name] if name in _CACHES else CLASSES[name]


def _resolve(protocols: str | list[str] | tuple[str, ...] | None) -> list[str]:
    if protocols is None:
        return [*CLASSES, *_CACHES]
    if isinstance(protocols, str):
        protocols = [protocols]
    out = []
    for p in protocols:
        p = p.strip().lower()
        if not p:
            continue
        if p not in CLASSES and p not in _CACHES and p != _REFERENCE:
            raise ValueError(
                f"fsfast does not implement protocol {p!r} (available: {', '.join([*CLASSES, *_CACHES])})"
            )
        out.append(p)
    return out


def install(protocols: str | list[str] | tuple[str, ...] | None = None) -> list[str]:
    """Register fsfast's classes in fsspec's registry (``clobber=True``), so
    ``fsspec.filesystem(...)``, ``fsspec.open(...)``, pandas, xarray, dask,
    ... use them. ``None`` installs every protocol fsfast implements, the
    caches included.

    Installing anything also registers :class:`ReferenceFileSystem` for
    ``reference``.

    Returns the protocols installed (``reference`` only if it was named).
    """
    names = _resolve(protocols)
    for name in names:
        _register(name)
    if names and _REFERENCE not in names:
        _register(_REFERENCE)
    return names


def _register(name: str) -> None:
    from fsspec.registry import _registry

    if name not in _previous:
        _previous[name] = _registry.get(name)
    fsspec.register_implementation(name, _class_of(name), clobber=True)


def _restore(name: str) -> None:
    from fsspec.registry import _registry

    prev = _previous.pop(name)
    if prev is None:
        _registry.pop(name, None)
    else:
        fsspec.register_implementation(name, prev, clobber=True)


def uninstall(protocols: str | list[str] | tuple[str, ...] | None = None) -> list[str]:
    """Undo :func:`install`: restore whatever fsspec had registered before
    (normally its own implementation). Restoring the last fsfast protocol
    also restores ``reference``. Returns the protocols restored."""
    names = [n for n in _resolve(protocols) if n in _previous]
    for name in names:
        _restore(name)
    last_one_gone = bool(names) and list(_previous) == [_REFERENCE]
    if _REFERENCE in _previous and (protocols is None or last_one_gone):
        _restore(_REFERENCE)
    return names


def installed() -> list[str]:
    """Protocols whose fsspec registry entry is currently an fsfast class."""
    from fsspec.registry import _registry

    names = (*CLASSES, *_CACHES, _REFERENCE)
    return [n for n in names if _registry.get(n) is _class_of(n)]


def stats(fs: FsfastFileSystem) -> dict[str, Any]:
    """Request counters and latency quantiles of an fsfast filesystem."""
    return fs.stats()


def reset_stats(fs: FsfastFileSystem) -> None:
    """Zero the counters of an fsfast filesystem."""
    fs.reset_stats()


def _install_from_env() -> None:
    value = os.environ.get("FSFAST_OVERRIDE", "").strip()
    if not value or value.lower() in {"0", "false", "no", "off"}:
        return
    if value.lower() in {"1", "true", "yes", "on", "all", "*"}:
        install()
        return
    wanted = [p for p in value.replace(";", ",").split(",") if p.strip()]
    known = {*CLASSES, *_CACHES, _REFERENCE}
    unknown = [p for p in wanted if p.strip().lower() not in known]
    if unknown:
        warnings.warn(
            f"FSFAST_OVERRIDE: ignoring protocols fsfast does not implement: {', '.join(unknown)}",
            RuntimeWarning,
            stacklevel=2,
        )
    install([p for p in wanted if p.strip().lower() in known])


_install_from_env()

from . import tuning  # imports _core only

tuning._record_from_env()
