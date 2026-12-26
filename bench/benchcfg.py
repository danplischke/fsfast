"""Shared configuration of the benchmark harness (``bench/run.py``).

Profiles fix the workload parameters used by *every* implementation (fsfast's
Python classes, the reference fsspec implementations, the ``fsf`` CLI and the
native tools), so their numbers are comparable. Targets describe how each
implementation reaches one local test service.
"""

from __future__ import annotations

import json
import os
import resource
import sys
from collections.abc import Mapping
from dataclasses import asdict, dataclass, replace
from typing import Any

KiB = 1 << 10
MiB = 1 << 20
GiB = 1 << 30


@dataclass(frozen=True)
class Params:
    """Workload parameters (see docs/BENCHMARKS.md for what each one times)."""

    #: W1/W2/W6: size of the large object.
    size: int
    #: W2: write() chunk size; W1 open-read: read() chunk size.
    chunk: int
    #: W3/W4: number and size of the small files.
    small_count: int
    small_size: int
    #: W5: info() on this many files of the 10k-entry directory.
    info_count: int
    #: W5: entries of the directory that is listed and found.
    ls_entries: int
    #: W6: random ranged reads (cat_ranges) of range_size bytes.
    ranges: int
    range_size: int
    #: W7: copy of copy_count files of copy_size bytes.
    copy_count: int
    copy_size: int
    #: W8: rm of delete_count files.
    delete_count: int
    #: measured iterations and untimed warm-up iterations per workload.
    repeat: int
    warmup: int
    #: operations in flight for fsf's multi-operation workloads (the Python
    #: implementations use their own defaults).
    concurrency: int = 32
    #: W1 seed of the W6 offsets.
    seed: int = 0x5EED
    #: C1: small objects read at once by a new filesystem object.
    cold_count: int = 64
    #: C2: number and size of the objects, and requests in flight. C1 reads
    #: objects of the same size.
    many_count: int = 10_000
    many_size: int = 1 * KiB
    many_concurrency: int = 64
    #: C3/C4: size of the object that goes over one connection.
    stream_size: int = 4 * GiB

    def to_json(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_json(cls, d: dict[str, Any]) -> Params:
        return cls(**d)


PROFILES: dict[str, Params] = {
    # CI smoke test: proves every workload runs everywhere; numbers are noise.
    "tiny": Params(
        size=2 * MiB,
        chunk=1 * MiB,
        small_count=20,
        small_size=4 * KiB,
        info_count=20,
        ls_entries=50,
        ranges=16,
        range_size=16 * KiB,
        copy_count=4,
        copy_size=64 * KiB,
        delete_count=30,
        repeat=2,
        warmup=1,
        concurrency=8,
        cold_count=16,
        many_count=200,
        many_concurrency=16,
        stream_size=8 * MiB,
    ),
    # The task's workloads (docs/BENCHMARKS.md): 256 MiB objects, 1000 small
    # files, a 10k-entry directory, 64 x 4 MiB copies, 5000 deletes.
    "default": Params(
        size=256 * MiB,
        chunk=8 * MiB,
        small_count=1000,
        small_size=4 * KiB,
        info_count=1000,
        ls_entries=10_000,
        ranges=500,
        range_size=64 * KiB,
        copy_count=64,
        copy_size=4 * MiB,
        delete_count=5000,
        repeat=3,
        warmup=1,
    ),
    # Dedicated hardware: 1 GiB objects, more repetitions.
    "large": Params(
        size=1 * GiB,
        chunk=16 * MiB,
        small_count=1000,
        small_size=4 * KiB,
        info_count=1000,
        ls_entries=10_000,
        ranges=1000,
        range_size=64 * KiB,
        copy_count=64,
        copy_size=4 * MiB,
        delete_count=5000,
        repeat=5,
        warmup=1,
    ),
}


def profile(name: str, overrides: dict[str, int] | None = None) -> Params:
    p = PROFILES[name]
    return replace(p, **overrides) if overrides else p


#: Workload ids and names, shared with ``fsf bench`` (crates/fsfast-cli).
WORKLOADS: list[tuple[str, str, str]] = [
    ("W1", "seq-read", "read one large object (cat_file)"),
    (
        "W1",
        "seq-read-open",
        "read one large object through open() in chunk-sized read() calls",
    ),
    (
        "W2",
        "seq-write",
        "write one large object through open('wb') in chunk-sized write() calls",
    ),
    ("W3", "small-read", "cat() of small_count small files"),
    ("W4", "small-write", "pipe() of small_count small files"),
    ("W5", "metadata-info", "info() on info_count files, one call after another"),
    ("W5", "metadata-ls", "ls(detail=True) of a ls_entries-entry directory"),
    ("W5", "metadata-find", "find() of the same directory"),
    (
        "W6",
        "random-read",
        "cat_ranges() of `ranges` random range_size ranges of the large object",
    ),
    ("W7", "copy", "copy() of copy_count files of copy_size within the filesystem"),
    ("W8", "delete", "rm() of delete_count files"),
]

#: The cells that isolate the HTTP client (docs/phases/http-client-plan.md,
#: 9.2). Not part of ``-w all``: ``-w cells`` selects them. Each one runs in
#: a process of its own, because peak memory is a figure of a process.
CLIENT_CELLS: list[tuple[str, str, str]] = [
    ("C1", "cold-start", "a new filesystem object reads cold_count small objects"),
    (
        "C2",
        "many-small",
        "cat() of many_count objects of many_size, many_concurrency in flight, warm",
    ),
    ("C3", "stream-read", "download stream_size bytes over one connection"),
    ("C4", "stream-write", "upload stream_size bytes over one connection"),
]

#: Every named target (``bench/run.py --targets``).
#: The two FTP servers of scripts/ftp-services/run.sh: ProFTPD (``MLSD``) and
#: vsftpd (``LIST`` only), each without and with TLS.
FTP_TARGETS = ["ftp", "ftp-list", "ftp-tls", "ftp-list-tls"]

TARGETS = ["local", "memory", "s3", "gcs", "azure", "smb", "smb-enc", "sftp", "http"]
TARGETS += FTP_TARGETS

#: The same services over TLS, through the servers of ``scripts/test-services.sh
#: start web front bench``: ``-h2`` lets fsfast negotiate HTTP/2, ``-h1`` is
#: ``http2=false``. The other implementations run with their own defaults on
#: both (aiohttp has no HTTP/2, and object_store leaves it off).
TLS_TARGETS = ["http-h1", "http-h2", "gcs-h1", "gcs-h2", "azure-h1", "azure-h2"]


def base(target: str) -> str:
    """The service of a target: ``gcs`` for ``gcs-h2``."""
    return target.rsplit("-", 1)[0] if target in TLS_TARGETS else target


#: Where the web servers of the script answer with nginx's ``stub_status``.
STATUS_PATH = "/_fsfast_status"

#: The variable that chooses fsfast's HTTP client.
HTTP_CLIENT_ENV = "FSFAST_HTTP_CLIENT"


def http_client(requested: str | None) -> dict[str, Any]:
    """What a document says about the client: what was asked for, and what
    runs. ``ValueError`` for a client that would not be the one that runs."""
    if requested not in (None, "reqwest", "native"):
        raise ValueError(
            f"{HTTP_CLIENT_ENV}={requested!r}: the client is reqwest or native"
        )
    return {
        "requested": requested,
        "used": requested or "reqwest",
        "read_by_client": True,
    }


#: Public data sets on the real services, read without an account
#: (``--targets s3-public gcs-public``): (bucket, prefix with large objects,
#: prefix with small ones, storage options). Reads only.
PUBLIC: dict[str, tuple[str, str, str, dict[str, Any]]] = {
    "s3-public": (
        "noaa-goes16",
        "ABI-L1b-RadF/2024/001/00",
        "ABI-L2-ADPM/2024/001",
        {"anon": True, "client_kwargs": {"region_name": "us-east-1"}},
    ),
    "gcs-public": (
        "gcp-public-data-landsat",
        "LC08/01/044/034",
        "LC08/01/044/034",
        {"token": "anon"},
    ),
}
#: Largest "small" object of a public data set.
PUBLIC_SMALL = 1 * MiB
#: What can be measured by reading.
PUBLIC_WORKLOADS = ["W1", "W3", "W5", "W6"]


def peak_rss_mib() -> float:
    """Highest memory use of this process so far."""
    status = "/proc/self/status"
    if os.path.exists(status):
        # getrusage would report the parent's peak when that is higher: it
        # survives the exec.
        with open(status) as f:
            hwm = next(line for line in f if line.startswith("VmHWM:"))
        return round(int(hwm.split()[1]) / 1024, 1)
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    # macOS reports bytes, Linux KiB.
    return round(peak / (1 << 20 if sys.platform == "darwin" else 1 << 10), 1)


def mount_var(target: str) -> str:
    """The variable that holds the mount point of an SMB target's share."""
    return f"FSFAST_BENCH_{target.upper().replace('-', '_')}_MOUNT"


def pick_large(sizes: dict[str, int], limit: int) -> str:
    """The large object of a public data set: the largest one up to
    ``limit`` bytes (the first by name among equals), so that every
    implementation reads the same one."""
    fit = {k: v for k, v in sizes.items() if v <= limit}
    if not fit:
        return min(sizes, key=lambda k: (sizes[k], k))
    return min(fit, key=lambda k: (-fit[k], k))


def real_root(target: str) -> str | None:
    """``bucket`` or ``bucket/prefix`` of a real service for ``s3``, ``gcs``
    or ``azure`` (``FSFAST_BENCH_S3_ROOT`` and so on), or None for the local
    test service. The bucket has to exist; the benchmark works below a
    unique prefix and removes only that."""
    target = base(target)
    if target not in ("s3", "gcs", "azure"):
        return None
    root = os.environ.get(f"FSFAST_BENCH_{target.upper()}_ROOT", "").strip("/")
    return root or None


def real_options(target: str) -> dict[str, Any]:
    """Storage options for the real service (``FSFAST_BENCH_S3_OPTIONS``, a
    JSON object: region, account name). Credentials do not belong there:
    every implementation finds them itself, from the usual environment
    variables, profiles or instance roles."""
    target = base(target)
    opts = json.loads(os.environ.get(f"FSFAST_BENCH_{target.upper()}_OPTIONS") or "{}")
    secret = {"key", "secret", "token", "account_key", "connection_string", "sas_token"}
    if bad := sorted(secret & opts.keys()):
        raise SystemExit(
            f"FSFAST_BENCH_{target.upper()}_OPTIONS holds {bad}: leave credentials to "
            "the service's own environment variables or profile"
        )
    return opts


def ftp_variable(target: str, what: str) -> str:
    """``FSFAST_TEST_FTP_*``: the ``list`` targets are the first server, the
    others the ``MLSD`` one."""
    server = "" if target.startswith("ftp-list") else "MLSD_"
    return f"FSFAST_TEST_FTP_{server}{what}"


#: Environment variables a target needs (from ``scripts/test-services.sh env``).
TARGET_ENV: dict[str, list[str]] = {
    "local": [],
    "memory": [],
    "http": [],
    "s3": ["FSFAST_TEST_S3_ENDPOINT", "FSFAST_TEST_S3_KEY", "FSFAST_TEST_S3_SECRET"],
    "gcs": ["FSFAST_TEST_GCS_ENDPOINT"],
    "azure": ["FSFAST_TEST_AZURE_CONNECTION_STRING"],
    "smb": ["FSFAST_TEST_SMB_HOST", "FSFAST_TEST_SMB_USER", "FSFAST_TEST_SMB_PASSWORD"],
    "smb-enc": [
        "FSFAST_TEST_SMB_HOST",
        "FSFAST_TEST_SMB_USER",
        "FSFAST_TEST_SMB_PASSWORD",
    ],
    "sftp": [
        "FSFAST_TEST_SFTP_HOST",
        "FSFAST_TEST_SFTP_USER",
        "FSFAST_TEST_SFTP_PASSWORD",
    ],
}

TARGET_ENV.update(
    {
        t: [
            "FSFAST_TEST_FTP_HOST",
            "FSFAST_TEST_FTP_USER",
            "FSFAST_TEST_FTP_PASSWORD",
            ftp_variable(t, "PORT"),
            *([ftp_variable(t, "TLS_CA")] if t.endswith("-tls") else []),
        ]
        for t in FTP_TARGETS
    }
)

TARGET_ENV.update(
    {
        t: [
            "FSFAST_TEST_WEB_CA",
            *{
                "http": ["FSFAST_TEST_WEB_BENCH_HTTPS", "FSFAST_TEST_WEB_BENCH_ROOT"],
                "gcs": ["FSFAST_TEST_WEB_GCS_ENDPOINT"],
                "azure": [
                    "FSFAST_TEST_WEB_AZURE_ENDPOINT",
                    "FSFAST_TEST_WEB_AZURE_CONNECTION_STRING",
                ],
            }[base(t)],
        ]
        for t in TLS_TARGETS
    }
)

#: Python implementations per target: impl name -> reference description.
#: ``fsfast`` is always available; the others are the reference
#: implementations fsfast replaces (sshfs is a second SFTP reference).
PY_IMPLS: dict[str, dict[str, str]] = {
    "local": {
        "fsfast": "fsfast.LocalFileSystem",
        "reference": "fsspec LocalFileSystem",
    },
    "memory": {
        "fsfast": "fsfast.MemoryFileSystem",
        "reference": "fsspec MemoryFileSystem",
    },
    "http": {
        "fsfast": "fsfast.HTTPFileSystem",
        "reference": "fsspec HTTPFileSystem (aiohttp)",
        "obstore": "obstore (Rust object_store)",
    },
    "s3": {
        "fsfast": "fsfast.S3FileSystem",
        "reference": "s3fs.S3FileSystem",
        "obstore": "obstore (Rust object_store)",
        "opendal": "Apache OpenDAL (Python binding)",
    },
    "gcs": {
        "fsfast": "fsfast.GCSFileSystem",
        "reference": "gcsfs.GCSFileSystem",
        "obstore": "obstore (Rust object_store)",
        "opendal": "Apache OpenDAL (Python binding)",
    },
    "azure": {
        "fsfast": "fsfast.AzureBlobFileSystem",
        "reference": "adlfs.AzureBlobFileSystem",
        "obstore": "obstore (Rust object_store)",
        "opendal": "Apache OpenDAL (Python binding)",
    },
    "smb": {
        "fsfast": "fsfast.SMBFileSystem",
        "reference": "fsspec SMBFileSystem (smbprotocol)",
        "mount": "Linux kernel CIFS mount",
    },
    "smb-enc": {
        "fsfast": "fsfast.SMBFileSystem",
        "reference": "fsspec SMBFileSystem (smbprotocol)",
        "mount": "Linux kernel CIFS mount",
    },
    "sftp": {
        "fsfast": "fsfast.SFTPFileSystem",
        "reference": "fsspec SFTPFileSystem (paramiko)",
        "sshfs": "sshfs.SSHFileSystem (asyncssh)",
    },
}
PY_IMPLS.update(
    {
        t: {
            "fsfast": "fsfast.FTPFileSystem",
            "reference": "fsspec FTPFileSystem (ftplib)",
            "ftplib": "ftplib, 4 connections",
            "pycurl": "pycurl (libcurl), 4 connections",
            "aioftp": "aioftp, 4 connections",
            "opendal": "Apache OpenDAL (Python binding)",
        }
        for t in FTP_TARGETS
    }
)

for _name in PUBLIC:
    # OpenDAL is measured on the buckets we own only.
    PY_IMPLS[_name] = {
        k: v
        for k, v in PY_IMPLS[_name.removesuffix("-public")].items()
        if k != "opendal"
    }


for _name in TLS_TARGETS:
    PY_IMPLS[_name] = dict(PY_IMPLS[base(_name)])


def smb_share(target: str) -> str:
    if target == "smb-enc":
        return os.environ.get("FSFAST_TEST_SMB_ENC_SHARE", "enc")
    return os.environ.get("FSFAST_TEST_SMB_SHARE", "data")


def storage_options(target: str) -> dict[str, Any]:
    """``storage_options`` for the target, identical for fsfast and the
    reference (option names match the reference implementations)."""
    e: Mapping[str, str] = os.environ
    if target in PUBLIC:
        return dict(PUBLIC[target][3])
    if real_root(target):
        return real_options(target)
    if target in TLS_TARGETS:
        # The same service at another address.
        front = {
            "gcs": {"FSFAST_TEST_GCS_ENDPOINT": "FSFAST_TEST_WEB_GCS_ENDPOINT"},
            "azure": {
                "FSFAST_TEST_AZURE_CONNECTION_STRING": (
                    "FSFAST_TEST_WEB_AZURE_CONNECTION_STRING"
                )
            },
        }.get(base(target), {})
        e = {**e, **{k: e[v] for k, v in front.items()}}
        target = base(target)
    if target == "s3":
        return {
            "key": e["FSFAST_TEST_S3_KEY"],
            "secret": e["FSFAST_TEST_S3_SECRET"],
            "endpoint_url": e["FSFAST_TEST_S3_ENDPOINT"],
        }
    if target == "gcs":
        return {
            "endpoint_url": e["FSFAST_TEST_GCS_ENDPOINT"],
            "token": "anon",
            "project": "test",
        }
    if target == "azure":
        return {"connection_string": e["FSFAST_TEST_AZURE_CONNECTION_STRING"]}
    if target in ("smb", "smb-enc"):
        return {
            "host": e["FSFAST_TEST_SMB_HOST"],
            "port": int(e.get("FSFAST_TEST_SMB_PORT", "445")),
            "username": e["FSFAST_TEST_SMB_USER"],
            "password": e["FSFAST_TEST_SMB_PASSWORD"],
        }
    if target in FTP_TARGETS:
        opts = {
            "host": e["FSFAST_TEST_FTP_HOST"],
            "port": int(e[ftp_variable(target, "PORT")]),
            "username": e["FSFAST_TEST_FTP_USER"],
            "password": e["FSFAST_TEST_FTP_PASSWORD"],
        }
        if target.endswith("-tls"):
            opts["tls"] = True
        return opts
    if target == "sftp":
        return {
            "host": e["FSFAST_TEST_SFTP_HOST"],
            "port": int(e.get("FSFAST_TEST_SFTP_PORT", "22")),
            "username": e["FSFAST_TEST_SFTP_USER"],
            "password": e["FSFAST_TEST_SFTP_PASSWORD"],
        }
    return {}


def fsfast_options(target: str) -> dict[str, Any]:
    """Options that only fsfast gets: the protocol a target over TLS stands
    for, and the test CA (the others find it through ``tls_env``)."""
    if target in FTP_TARGETS and target.endswith("-tls"):
        return {"ca_bundle": os.environ[ftp_variable(target, "TLS_CA")]}
    if target not in TLS_TARGETS:
        return {}
    opts: dict[str, Any] = {"http2": target.endswith("-h2")}
    if not real_root(target):
        opts["ca_bundle"] = os.environ["FSFAST_TEST_WEB_CA"]
    return opts


def tls_env(target: str) -> dict[str, str]:
    """Environment that makes OpenSSL (aiohttp), requests and rustls trust
    the test CA."""
    if target in FTP_TARGETS and target.endswith("-tls"):
        # OpenDAL takes no CA option.
        return {"SSL_CERT_FILE": os.environ[ftp_variable(target, "TLS_CA")]}
    if target not in TLS_TARGETS or real_root(target):
        return {}
    ca = os.environ["FSFAST_TEST_WEB_CA"]
    return {"SSL_CERT_FILE": ca, "REQUESTS_CA_BUNDLE": ca}


#: Requests of a large download that has to come in pieces: fsfast reads
#: with ranged requests that it holds in memory, so 4 GiB cannot be one
#: request. Large enough that a receive window still shows.
STREAM_SEGMENT = 64 * MiB


def one_connection(target: str, impl: str) -> dict[str, Any]:
    """Options that keep a transfer on one connection (C3, C4)."""
    kind = base(target)
    if impl == "fsfast" and kind == "http":
        return {"limit_per_host": 1, "block_size": STREAM_SEGMENT}
    if impl == "fsfast" and kind in ("s3", "gcs", "azure"):
        return {
            "limit_per_host": 1,
            "max_concurrency": 1,
            "request_size": STREAM_SEGMENT,
            **({"upload_concurrency": 1} if kind == "azure" else {}),
        }
    if impl == "reference" and kind in ("s3", "azure"):
        return {"max_concurrency": 1}
    return {}
