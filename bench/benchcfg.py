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

#: Every named target (``bench/run.py --targets``).
TARGETS = ["local", "memory", "s3", "gcs", "azure", "smb", "smb-enc", "sftp", "http"]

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
    if target not in ("s3", "gcs", "azure"):
        return None
    root = os.environ.get(f"FSFAST_BENCH_{target.upper()}_ROOT", "").strip("/")
    return root or None


def real_options(target: str) -> dict[str, Any]:
    """Storage options for the real service (``FSFAST_BENCH_S3_OPTIONS``, a
    JSON object: region, account name). Credentials do not belong there:
    every implementation finds them itself, from the usual environment
    variables, profiles or instance roles."""
    opts = json.loads(os.environ.get(f"FSFAST_BENCH_{target.upper()}_OPTIONS") or "{}")
    secret = {"key", "secret", "token", "account_key", "connection_string", "sas_token"}
    if bad := sorted(secret & opts.keys()):
        raise SystemExit(
            f"FSFAST_BENCH_{target.upper()}_OPTIONS holds {bad}: leave credentials to "
            "the service's own environment variables or profile"
        )
    return opts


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
for _name in PUBLIC:
    # OpenDAL is measured on the buckets we own only.
    PY_IMPLS[_name] = {
        k: v
        for k, v in PY_IMPLS[_name.removesuffix("-public")].items()
        if k != "opendal"
    }


def smb_share(target: str) -> str:
    if target == "smb-enc":
        return os.environ.get("FSFAST_TEST_SMB_ENC_SHARE", "enc")
    return os.environ.get("FSFAST_TEST_SMB_SHARE", "data")


def storage_options(target: str) -> dict[str, Any]:
    """``storage_options`` for the target, identical for fsfast and the
    reference (option names match the reference implementations)."""
    e = os.environ
    if target in PUBLIC:
        return dict(PUBLIC[target][3])
    if real_root(target):
        return real_options(target)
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
    if target == "sftp":
        return {
            "host": e["FSFAST_TEST_SFTP_HOST"],
            "port": int(e.get("FSFAST_TEST_SFTP_PORT", "22")),
            "username": e["FSFAST_TEST_SFTP_USER"],
            "password": e["FSFAST_TEST_SFTP_PASSWORD"],
        }
    return {}
