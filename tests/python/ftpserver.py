"""The FTP servers the ``ftp`` tests run against.

``scripts/ftp-services/run.sh env`` sets ``FSFAST_TEST_FTP_HOST``, ``_PORT``
(vsftpd, ``LIST`` only), ``_MLSD_PORT`` (ProFTPD, ``MLSD``), ``_USER``,
``_PASSWORD``, ``_TLS_CA`` and ``_MLSD_TLS_CA``. Without them the tests that
need a server are skipped.
"""

from __future__ import annotations

import os
import uuid
from typing import Any

import pytest

HOST = os.environ.get("FSFAST_TEST_FTP_HOST")
needs_service = pytest.mark.skipif(not HOST, reason="FSFAST_TEST_FTP_HOST not set")

#: ``(name, port variable, CA variable)``.
SERVERS = [
    ("list", "FSFAST_TEST_FTP_PORT", "FSFAST_TEST_FTP_TLS_CA"),
    ("mlsd", "FSFAST_TEST_FTP_MLSD_PORT", "FSFAST_TEST_FTP_MLSD_TLS_CA"),
]


def options(server: str) -> dict[str, Any]:
    """``storage_options`` for one server, without TLS."""
    port = next(p for n, p, _ in SERVERS if n == server)
    if port not in os.environ:
        pytest.skip(f"{port} not set")
    return {
        # ``localhost``: the name the servers' certificates are for.
        "host": "localhost",
        "port": int(os.environ[port]),
        "username": os.environ["FSFAST_TEST_FTP_USER"],
        "password": os.environ["FSFAST_TEST_FTP_PASSWORD"],
    }


def ca_bundle(server: str) -> str:
    var = next(c for n, _, c in SERVERS if n == server)
    if var not in os.environ:
        pytest.skip(f"{var} not set")
    return os.environ[var]


def scratch(fs: Any) -> str:
    """A new, empty directory below the login directory."""
    home = "/home/" + fs.storage_options["username"]
    root = f"{home}/fsfast-{uuid.uuid4().hex[:10]}"
    fs.mkdir(root)
    return root


def remove(fs: Any, root: str) -> None:
    fs.invalidate_cache()
    if fs.exists(root):
        fs.rm(root, recursive=True)
