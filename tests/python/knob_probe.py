"""The per-open values every fsfast filesystem class hands to the Rust
reader/writer, resolved to their *effective* values (autotuner phase A0a).

:func:`probe` opens files through each backend class with a spy in place of
the Rust filesystem: the spy records the ``open_read``/``open_write``
arguments and aborts the open, so no service is contacted (SMB and SFTP
connect when the filesystem is created, so they need their services).
:func:`effective` folds the explicit arguments and the ``defaults`` dict
(absent in the call shape before A0a) into the values the backend uses.
The result must be identical before and after A0a; run as a script to
record it (``data/a0a_effective_baseline.json`` was recorded from the
commit before A0a, with that commit's ``fsfast`` first on ``PYTHONPATH``)::

    python tests/python/knob_probe.py OUT.json
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from collections.abc import Callable
from typing import Any

MiB = 2**20


class _Stop(Exception):
    """Raised by the spy to abort an open once its arguments are recorded."""


class Spy:
    """Stands in for ``fs._rfs``: records ``open_read``/``open_write``
    calls and raises :class:`_Stop`; everything else is delegated."""

    def __init__(self, real: Any) -> None:
        self._real = real
        self.calls: list[tuple[str, tuple[Any, ...], dict[str, Any]]] = []

    def __getattr__(self, name: str) -> Any:
        return getattr(self._real, name)

    def open_read(self, *args: Any, **kwargs: Any) -> Any:
        self.calls.append(("read", args, kwargs))
        raise _Stop

    def open_write(self, *args: Any, **kwargs: Any) -> Any:
        self.calls.append(("write", args, kwargs))
        raise _Stop


_READ_ARGS = ("path", "cache_type", "block_size", "max_blocks", "request_size", "concurrency", "version", "extra")
_WRITE_ARGS = ("path", "mode", "block_size", "buffer_size", "extra")


def effective(kind: str, args: tuple[Any, ...], kwargs: dict[str, Any]) -> dict[str, Any]:
    """The values the Rust side uses for one recorded call."""
    names = _READ_ARGS if kind == "read" else _WRITE_ARGS
    given = dict(zip(names, args, strict=False))
    given.update(kwargs)
    defaults = given.get("defaults") or {}

    def pick(k: str) -> Any:
        v = given.get(k)
        return v if v is not None else defaults.get(k)

    if kind == "read":
        return {
            "cache_type": pick("cache_type") or "readahead",
            "block_size": pick("block_size"),
            "max_blocks": pick("max_blocks"),
            "request_size": pick("request_size"),
            "concurrency": pick("concurrency"),
        }
    return {"block_size": pick("block_size"), "buffer_size": pick("buffer_size")}


def _factories() -> dict[str, tuple[Callable[[], Any], str]]:
    """``name -> (make filesystem, a file path in it)``."""
    import fsfast

    tmp = tempfile.mkdtemp(prefix="fsfast-a0a-")
    local_file = os.path.join(tmp, "f.bin")
    with open(local_file, "wb") as fh:
        fh.write(b"x")
    s3 = {"key": "k", "secret": "s", "endpoint_url": "http://127.0.0.1:9"}
    gcs = {"endpoint_url": "http://127.0.0.1:9", "token": "anon", "project": "p"}
    az = {"account_name": "devstoreaccount1", "anon": True}
    out: dict[str, tuple[Callable[[], Any], str]] = {
        "local": (lambda: fsfast.LocalFileSystem(skip_instance_cache=True), local_file),
        "memory": (lambda: fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True), "/f.bin"),
        "http": (lambda: fsfast.HTTPFileSystem(skip_instance_cache=True), "http://127.0.0.1:9/f.bin"),
        "http+opts": (
            lambda: fsfast.HTTPFileSystem(
                block_size=MiB, cache_options={"request_size": 3 * MiB}, skip_instance_cache=True
            ),
            "http://127.0.0.1:9/f.bin",
        ),
        "s3": (lambda: fsfast.S3FileSystem(skip_instance_cache=True, **s3), "b/f.bin"),
        "s3+opts": (
            lambda: fsfast.S3FileSystem(
                default_block_size=8 * MiB, default_cache_type="none", skip_instance_cache=True, **s3
            ),
            "b/f.bin",
        ),
        "gcs": (lambda: fsfast.GCSFileSystem(skip_instance_cache=True, **gcs), "b/f.bin"),
        "gcs+opts": (lambda: fsfast.GCSFileSystem(block_size=2 * MiB, skip_instance_cache=True, **gcs), "b/f.bin"),
        "azure": (lambda: fsfast.AzureBlobFileSystem(skip_instance_cache=True, **az), "c/f.bin"),
        "azure+opts": (
            lambda: fsfast.AzureBlobFileSystem(blocksize=4 * MiB, skip_instance_cache=True, **az),
            "c/f.bin",
        ),
    }
    if os.environ.get("FSFAST_TEST_SMB_HOST"):
        smb = {
            "host": os.environ["FSFAST_TEST_SMB_HOST"],
            "port": int(os.environ.get("FSFAST_TEST_SMB_PORT", "445")),
            "username": os.environ["FSFAST_TEST_SMB_USER"],
            "password": os.environ["FSFAST_TEST_SMB_PASSWORD"],
        }
        share = os.environ.get("FSFAST_TEST_SMB_SHARE", "data")
        out["smb"] = (lambda: fsfast.SMBFileSystem(skip_instance_cache=True, **smb), f"/{share}/f.bin")
    if os.environ.get("FSFAST_TEST_SFTP_HOST"):
        sftp = {
            "host": os.environ["FSFAST_TEST_SFTP_HOST"],
            "port": int(os.environ.get("FSFAST_TEST_SFTP_PORT", "22")),
            "username": os.environ["FSFAST_TEST_SFTP_USER"],
            "password": os.environ["FSFAST_TEST_SFTP_PASSWORD"],
        }
        out["sftp"] = (lambda: fsfast.SFTPFileSystem(skip_instance_cache=True, **sftp), "/tmp/fsfast-a0a-f.bin")
    return out


#: open() keyword sets per mode.
READ_CASES: dict[str, dict[str, Any]] = {
    "default": {},
    "block_size=None": {"block_size": None},
    "block_size=7MiB": {"block_size": 7 * MiB},
    "block_size=0": {"block_size": 0},
    "cache_type=blockcache": {"cache_type": "blockcache"},
    "cache_options": {"cache_options": {"request_size": 2 * MiB, "maxblocks": 3, "concurrency": 4}},
    "cache_options={}": {"cache_options": {}},
}
WRITE_CASES: dict[str, dict[str, Any]] = {
    "default": {},
    "block_size=None": {"block_size": None},
    "block_size=7MiB": {"block_size": 7 * MiB},
}


def probe(names: list[str] | None = None) -> dict[str, Any]:
    """``{"<backend>/<mode>/<case>": effective values | "error: ..."}``."""
    out: dict[str, Any] = {}
    for name, (make, path) in _factories().items():
        if names and name not in names:
            continue
        fs = make()
        spy = Spy(fs._rfs)
        fs._rfs = spy
        try:
            for mode, cases in (("rb", READ_CASES), ("wb", WRITE_CASES)):
                for case, kw in cases.items():
                    key = f"{name}/{mode}/{case}"
                    spy.calls.clear()
                    try:
                        fs.open(path, mode, **kw)
                    except _Stop:
                        kind, args, kwargs = spy.calls[-1]
                        out[key] = effective(kind, args, kwargs)
                    except Exception as e:  # noqa: BLE001 - recorded, compared
                        out[key] = f"error: {type(e).__name__}"
                    else:
                        out[key] = "error: no call"
        finally:
            fs._rfs = spy._real
    return out


def main(argv: list[str]) -> int:
    res = probe(argv[1:] or None)
    with open(argv[0], "w") as fh:
        json.dump(res, fh, indent=1, sort_keys=True)
        fh.write("\n")
    print(f"{len(res)} cases", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
