#!/usr/bin/env python3
"""Benchmark fsfast against the reference fsspec implementations.

For every target (a local test service, see ``scripts/test-services.sh``)
the same workloads (W1-W8, ``bench/benchcfg.py``) run through

* ``fsfast``    - fsfast's Python classes (``import fsfast``),
* ``reference`` - the fsspec implementation fsfast replaces (fsspec's
  local/memory/http/smb/sftp, s3fs, gcsfs, adlfs),
* ``sshfs``     - a second SFTP reference (asyncssh), sftp only,
* ``fsf``       - the ``fsf bench`` CLI: the Rust engine without Python,
* ``native``    - native tools where they exist (coreutils, smbclient,
  OpenSSH sftp, curl).

Every Python implementation runs in its own fresh interpreter
(``bench/pyworker.py``). Each workload does ``warmup`` untimed and
``repeat`` timed iterations; the document records every iteration time, the
best and the median, MB/s or ops/s, client CPU seconds, fsfast's request
counters, the machine, the load average around every run and the service
versions. Examples::

    eval "$(scripts/test-services.sh env)"
    cargo build --release -p fsfast-cli
    maturin develop --release -m crates/fsfast-py/Cargo.toml
    python bench/run.py --targets all --profile default --out bench/results --label baseline
    python bench/run.py --targets s3 smb --impls fsfast,reference -w W1,W3
    python bench/run.py --report bench/results/bench-...json    # tables only

The combined document has the shape ``{"meta": {...}, "params": {...},
"runs": [{"target", "impl", "results": [...]}, ...]}``; ``--out`` (default
``bench/results/raw``, git-ignored) receives it plus a Markdown summary.
``bench/compare.py`` compares documents (keyed by target, implementation and
workload). Anything containing ``://`` or ``/`` in ``--targets`` is a URL
run with ``fsf`` only (arguments after ``--`` go to ``fsf bench``).
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import platform
import shlex
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Mapping
from dataclasses import replace
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
from benchcfg import (
    CLIENT_CELLS,
    HTTP_CLIENT_ENV,
    PROFILES,
    PUBLIC,
    PUBLIC_SMALL,
    PUBLIC_WORKLOADS,
    PY_IMPLS,
    TARGET_ENV,
    ftp_variable,
    FTP_TARGETS,
    TARGETS,
    TLS_TARGETS,
    Params,
    base,
    http_client,
    mount_var,
    pick_large,
    profile,
    real_options,
    storage_options,
    real_root,
    smb_share,
    tls_env,
)
from ftp_competitors import FtplibFS

#: Command-line FTP clients, each an implementation of its own.
FTP_TOOLS = ["curl", "lftp", "aria2c"]

IMPLS = [
    "fsfast",
    "reference",
    "sshfs",
    "obstore",
    "opendal",
    "mount",
    "fsf",
    "native",
    "s5cmd",
    "awscrt",
    "ftplib",
    "pycurl",
    "aioftp",
    *FTP_TOOLS,
]
#: Command-line tools for S3 and the program each one needs.
S3_TOOLS = {"s5cmd": "s5cmd", "awscrt": "aws"}

#: Python package each Python implementation needs, per target.
NEEDS: dict[str, dict[str, str]] = {
    "local": {"reference": "fsspec"},
    "memory": {"reference": "fsspec"},
    "http": {"reference": "aiohttp", "obstore": "obstore"},
    "s3": {"reference": "s3fs", "obstore": "obstore", "opendal": "opendal"},
    "gcs": {"reference": "gcsfs", "obstore": "obstore", "opendal": "opendal"},
    "azure": {"reference": "adlfs", "obstore": "obstore", "opendal": "opendal"},
    "s3-public": {"reference": "s3fs", "obstore": "obstore"},
    "gcs-public": {"reference": "gcsfs", "obstore": "obstore"},
    "smb": {"reference": "smbprotocol"},
    "smb-enc": {"reference": "smbprotocol"},
    "sftp": {"reference": "paramiko", "sshfs": "sshfs"},
    **{
        t: {
            "reference": "fsspec",
            "ftplib": "fsspec",  # the standard library: any package will do
            "pycurl": "pycurl",
            "aioftp": "aioftp",
            "opendal": "opendal",
        }
        for t in FTP_TARGETS
    },
}
for _t in TLS_TARGETS:
    NEEDS[_t] = NEEDS[base(_t)]
ALL_WORKLOADS = ["W1", "W2", "W3", "W4", "W5", "W6", "W7", "W8"]
CELLS = [w for w, _, _ in CLIENT_CELLS]
#: The backends that have an HTTP client to isolate.
HTTP_BACKENDS = ("http", "s3", "gcs", "azure")


def parse_workloads(text: str) -> list[str]:
    """``-w``: W1..W8, C1..C4, ``all`` (the W ones) or ``cells`` (the C ones)."""
    out: list[str] = []
    for w in (x.strip().upper() for x in text.split(",") if x.strip()):
        out += {"ALL": ALL_WORKLOADS, "CELLS": CELLS}.get(w, [w])
    if bad := [w for w in out if w not in ALL_WORKLOADS + CELLS]:
        sys.exit(f"unknown workload(s) {', '.join(bad)}")
    return list(dict.fromkeys(out))


def workloads_for(target: str, impl: str, wanted: list[str]) -> list[str]:
    """The wanted workloads that make sense for the pair."""
    if base(target) not in HTTP_BACKENDS or impl in ("awscrt", "fsf"):
        wanted = [w for w in wanted if w not in CELLS]
    target = base(target)
    if target in PUBLIC:
        can = ["W1"] if impl in S3_TOOLS else PUBLIC_WORKLOADS
        return [w for w in wanted if w in can]
    if (target, impl) == ("http", "obstore"):
        # Its listing speaks WebDAV, and it has no upload from a file.
        return [w for w in wanted if w in ("W1", "W3", "W6", "C1", "C2", "C3")]
    return wanted


def missing_for(target: str, impl: str, pkgs: dict[str, str | None]) -> str | None:
    """None if the implementation can run against the target, "" if the pair
    does not exist, else what is missing."""
    if impl in S3_TOOLS:
        if target not in ("s3", "s3-public"):
            return ""
        tool = S3_TOOLS[impl]
        return None if shutil.which(tool) else f"{tool} is not installed"
    if impl in FTP_TOOLS:
        if target not in FTP_TARGETS or (impl == "aria2c" and target.endswith("-tls")):
            return ""  # aria2c has no FTP over TLS
        return None if shutil.which(impl) else f"{impl} is not installed"
    if impl == "aioftp" and target.endswith("-tls"):
        # It cannot reuse the TLS session on data connections, which both
        # servers require: every handshake waits out its 60 s.
        return ""
    if target in FTP_TARGETS and impl in ("fsf", "native"):
        return ""  # fsf has no FTP; the tools are in FTP_TOOLS
    if impl == "fsf" and target in TLS_TARGETS:
        return "fsf takes neither http2=false nor the test CA"
    if impl in ("fsf", "native"):
        return "" if target in PUBLIC else None
    if impl not in PY_IMPLS[target]:
        return ""
    if impl == "mount":
        var = mount_var(target)
        return (
            None if os.environ.get(var) else f"{var} is not set (see bench/README.md)"
        )
    pkg = "fsfast" if impl == "fsfast" else NEEDS[target][impl]
    return None if pkgs.get(pkg) else f"{pkg} is not installed"


def transfer_bytes(p: Params, workloads: list[str], rounds: int) -> tuple[int, int]:
    """(uploaded, downloaded) bytes of one implementation, setup included:
    an upper estimate, to see before a paid service is used."""
    n = (p.repeat + p.warmup) * rounds
    up = down = 0
    if {"W1", "W6"} & set(workloads):
        up += p.size * rounds
    if "W1" in workloads:  # two ways to read; obstore tries two in warm-up
        down += 2 * p.size * n + p.size * rounds
    if "W2" in workloads:
        up += p.size * n
    if "W3" in workloads:
        up += p.small_count * p.small_size * rounds
        down += p.small_count * p.small_size * n
    if "W4" in workloads:
        up += p.small_count * p.small_size * n
    if "W6" in workloads:
        # Ranges are merged over gaps, so at most the whole object.
        down += min(p.size, p.ranges * (p.range_size + (1 << 20))) * n
    if "W7" in workloads:
        up += p.copy_count * p.copy_size * rounds
    if "W8" in workloads:
        up += p.delete_count * p.small_size * n
    for w, count, size in (
        ("C1", p.cold_count, p.many_size),
        ("C2", p.many_count, p.many_size),
        ("C3", 1, p.stream_size),
    ):
        if w in workloads:
            up += count * size * rounds
            down += count * size * n
    if "C4" in workloads:
        up += p.stream_size * n
    return up, down


def log(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# environment


def find_fsf(explicit: str | None) -> str | None:
    """The fsf binary: --fsf, $FSF, target/release/fsf, target/debug/fsf, $PATH."""
    exe = ".exe" if os.name == "nt" else ""
    for c in [
        explicit,
        os.environ.get("FSF"),
        *(str(ROOT / "target" / p / f"fsf{exe}") for p in ("release", "debug")),
    ]:
        if c and Path(c).is_file():
            return c
    return shutil.which("fsf")


def find_nginx(explicit: str | None) -> str | None:
    for c in [
        explicit,
        os.environ.get("FSFAST_BENCH_NGINX"),
        shutil.which("nginx"),
        "/usr/sbin/nginx",
    ]:
        if c and Path(c).is_file():
            return c
    return None


def out_of(cmd: list[str], timeout: float = 15) -> str | None:
    try:
        p = subprocess.run(
            cmd, capture_output=True, text=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    text = (p.stdout or p.stderr).strip()
    return text.splitlines()[0] if text else None


def git_info() -> dict[str, Any]:
    sha = out_of(["git", "-C", str(ROOT), "rev-parse", "HEAD"])
    dirty = out_of(
        ["git", "-C", str(ROOT), "status", "--porcelain", "--untracked-files=no"]
    )
    return {"sha": os.environ.get("GITHUB_SHA") or sha, "dirty": bool(dirty)}


def cpu_model() -> str | None:
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or None


def mem_total_gib() -> float | None:
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                return round(int(line.split()[1]) / 1024 / 1024, 1)
    except OSError:
        pass
    return None


def py_versions(python: str) -> dict[str, str | None]:
    code = (
        "import importlib.metadata as m, json\n"
        "out = {}\n"
        "for p in ['fsfast', 'fsspec', 's3fs', 'gcsfs', 'adlfs', 'smbprotocol', 'paramiko', 'sshfs',\n"
        "          'obstore', 'opendal', 'pandas', 'pyarrow', 'duckdb', 'dask', 'xarray', 'zarr', 'asyncssh', 'aiohttp', 'aiobotocore', 'botocore', 'azure-storage-blob', 'cryptography',\n"
        "          'pycurl', 'aioftp']:\n"
        "    try: out[p] = m.version(p)\n"
        "    except Exception: out[p] = None\n"
        "print(json.dumps(out))\n"
    )
    try:
        p = subprocess.run(
            [python, "-c", code],
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        return json.loads(p.stdout)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return {}


def docker_image(
    container: str, version_cmd: list[str] | None
) -> dict[str, Any] | None:
    fmt = "{{.Config.Image}}|{{.Image}}|{{.Created}}"
    line = out_of(["docker", "inspect", "--format", fmt, container])
    if not line or "|" not in line:
        return None
    image, image_id, created = line.split("|", 2)
    info: dict[str, Any] = {
        "container": container,
        "image": image,
        "image_id": image_id[:19],
        "created": created,
    }
    labels = out_of(
        ["docker", "image", "inspect", "--format", "{{json .Config.Labels}}", image_id]
    )
    if labels and labels != "null":
        try:
            info["labels"] = {
                k: v for k, v in json.loads(labels).items() if "version" in k.lower()
            }
        except ValueError:
            pass
    if version_cmd:
        info["version"] = out_of(["docker", "exec", container, *version_cmd])
    return info


def service_versions(nginx: str | None) -> dict[str, Any]:
    return {
        "s3 (RustFS)": docker_image("fsfast-s3", ["rustfs", "--version"]),
        "gcs (fake-gcs-server)": docker_image("fsfast-gcs", None),
        "azure (Azurite)": docker_image("fsfast-azure", ["azurite", "--version"]),
        "web bench (nginx)": docker_image("fsfast-web-bench", ["nginx", "-v"]),
        "web front (nginx)": docker_image("fsfast-web-front", ["nginx", "-v"]),
        "smb (Samba smbd)": out_of(["smbd", "--version"]),
        "sftp (OpenSSH sshd)": out_of(["/usr/sbin/sshd", "-V"])
        or out_of(["ssh", "-V"]),
        "http (nginx)": out_of([nginx, "-v"]) if nginx else None,
        "smbclient": out_of(["smbclient", "--version"]),
        "ssh client": out_of(["ssh", "-V"]),
        "curl": out_of(["curl", "--version"]),
    }


def machine() -> dict[str, Any]:
    return {
        "host": platform.node(),
        "platform": platform.platform(),
        "cpu": cpu_model(),
        "cpus": os.cpu_count(),
        "mem_gib": mem_total_gib(),
        "python": sys.version.split()[0],
        "loadavg_start": list(os.getloadavg()),
    }


# ---------------------------------------------------------------------------
# HTTP server (nginx with WebDAV PUT/DELETE and autoindex listings)


class HttpServer:
    """A server that somebody else started: ``start web bench``. ``docroot``
    is its document directory on this machine."""

    def __init__(self, base_url: str, docroot: Path) -> None:
        self.base, self.docroot = base_url, docroot

    def stop(self) -> None:
        """It goes on for others."""


class Nginx:
    """A private nginx serving ``docroot`` on a free loopback port; it is
    a plain process of ours (never a system service)."""

    def __init__(self, binary: str, docroot: Path) -> None:
        self.dir = Path(tempfile.mkdtemp(prefix="fsbench-nginx-"))
        self.docroot = docroot
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        user = "user root;" if os.geteuid() == 0 else ""
        conf = f"""
{user}
worker_processes 2;
pid {self.dir}/nginx.pid;
error_log {self.dir}/error.log warn;
events {{ worker_connections 4096; }}
http {{
  access_log off;
  default_type application/octet-stream;
  sendfile on; tcp_nopush on; tcp_nodelay on;
  keepalive_requests 1000000; keepalive_timeout 120s;
  client_max_body_size 0; client_body_buffer_size 1m;
  client_body_temp_path {self.dir}/body; proxy_temp_path {self.dir}/proxy;
  fastcgi_temp_path {self.dir}/fcgi; uwsgi_temp_path {self.dir}/uwsgi; scgi_temp_path {self.dir}/scgi;
  server {{
    listen 127.0.0.1:{self.port};
    root {docroot};
    location / {{
      autoindex on;
      dav_methods PUT DELETE MKCOL;
      create_full_put_path on;
      dav_access user:rw group:r all:r;
    }}
  }}
}}
"""
        (self.dir / "nginx.conf").write_text(conf)
        self.proc = subprocess.Popen(
            [
                binary,
                "-p",
                str(self.dir),
                "-c",
                str(self.dir / "nginx.conf"),
                "-g",
                "daemon off;",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        for _ in range(100):
            try:
                with socket.create_connection(("127.0.0.1", self.port), timeout=0.2):
                    return
            except OSError:
                if self.proc.poll() is not None:
                    raise RuntimeError(
                        f"nginx failed: {self.proc.stderr.read().decode() if self.proc.stderr else ''}"
                    )
                time.sleep(0.05)
        raise RuntimeError("nginx did not start")

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def stop(self) -> None:
        self.proc.terminate()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        shutil.rmtree(self.dir, ignore_errors=True)


def http_server(
    name: str, nginx: str | None, local_dir: Path, shaped: bool
) -> HttpServer | Nginx | str:
    """The server of an http target, or why there is none. That of ``start
    web bench`` if it is up, else a private nginx (no TLS). A private one
    under a network profile would run inside the namespace, where the client
    reaches it without the delay: refused."""
    e = os.environ
    var = f"FSFAST_TEST_WEB_BENCH_{'HTTP' if name == 'http' else 'HTTPS'}"
    if e.get(var) and e.get("FSFAST_TEST_WEB_BENCH_ROOT"):
        return HttpServer(e[var], Path(e["FSFAST_TEST_WEB_BENCH_ROOT"]))
    if shaped or name != "http":
        return f"{var} is not set (scripts/test-services.sh start web bench)"
    if not nginx:
        return "nginx not found (apt-get download nginx && dpkg -x nginx_*.deb DIR; --nginx DIR/usr/sbin/nginx)"
    return Nginx(nginx, Path(tempfile.mkdtemp(prefix="fsbench-www-", dir=local_dir)))


# ---------------------------------------------------------------------------
# targets


class Target:
    """Where each implementation works for one named target."""

    def __init__(
        self,
        name: str,
        unique: str,
        local_dir: Path,
        nginx: HttpServer | Nginx | None,
    ) -> None:
        self.name, self.unique, self.local_dir, self.nginx = (
            name,
            unique,
            local_dir,
            nginx,
        )

    def py_root(self, impl: str) -> tuple[str, str | None]:
        """(root path for the Python implementation, http disk root)."""
        u = f"{self.unique}-{impl}"
        n = base(self.name)
        if n in PUBLIC:
            return PUBLIC[n][0], None
        if root := real_root(n):
            return f"{root}/{u}", None
        if impl == "mount":
            return f"/{u}", None
        if n == "local":
            return str(self.local_dir / u), None
        if n == "memory":
            return f"/{u}", None
        if n in ("s3", "gcs", "azure"):
            return u, None
        if n in ("smb", "smb-enc"):
            return f"/{smb_share(n)}/{u}", None
        if n == "sftp":
            return f"/tmp/{u}", None
        if n in FTP_TARGETS:
            return f"/home/{os.environ['FSFAST_TEST_FTP_USER']}/{u}", None
        if n == "http":
            assert self.nginx is not None
            return f"{self.nginx.base}/{u}", str(self.nginx.docroot / u)
        raise ValueError(n)

    def fsf_url(self, group: str) -> tuple[str, list[str]]:
        """(URL, extra fsf arguments) of one fsf group run."""
        u = f"{self.unique}-fsf-{group}"
        n, e = self.name, os.environ
        if n == "local":
            return str(self.local_dir / u), ["--create"]
        if n == "memory":
            return f"memory://{u}", ["--create"]
        if n == "http":
            assert self.nginx is not None
            (self.nginx.docroot / u).mkdir(parents=True, exist_ok=True)
            return f"{self.nginx.base}/{u}", []
        scheme = {"s3": "s3://", "gcs": "gs://", "azure": "abfs://"}
        if n in scheme:
            if root := real_root(n):
                return f"{scheme[n]}{root}/{u}", ["--create"]
            return f"{scheme[n]}{u}", ["--test-services", "--create"]
        if n in ("smb", "smb-enc"):
            return f"smb://{e['FSFAST_TEST_SMB_HOST']}/{smb_share(n)}/{u}", [
                "--test-services",
                "--create",
            ]
        if n == "sftp":
            return f"sftp://{e['FSFAST_TEST_SFTP_HOST']}/tmp/{u}", [
                "--test-services",
                "--create",
            ]
        raise ValueError(n)


def available(name: str) -> str | None:
    """None if the target can run, else why not."""
    if name in PUBLIC or real_root(name):
        return None
    missing = [v for v in TARGET_ENV[name] if not os.environ.get(v)]
    if missing and name in TLS_TARGETS:
        what = "bench" if base(name) == "http" else "front"
        return (
            f"{', '.join(missing)} not set (scripts/test-services.sh start web {what}, "
            'then eval "$(scripts/test-services.sh env web)")'
        )
    if missing:
        return f'{", ".join(missing)} not set (eval "$(scripts/test-services.sh env)")'
    return None


# ---------------------------------------------------------------------------
# result helpers


def summarize(
    times: list[float], nbytes: int, ops: int, items: int | None = None
) -> dict[str, Any]:
    best, med = min(times), statistics.median(times)
    out: dict[str, Any] = {
        "iterations": len(times),
        "times_s": [round(t, 6) for t in times],
        "best_s": round(best, 6),
        "median_s": round(med, 6),
        "bytes_per_iter": nbytes,
        "ops_per_iter": ops,
        "mb_per_s": {"best": nbytes / best / 1e6, "median": nbytes / med / 1e6}
        if nbytes
        else None,
        "ops_per_s": {"best": ops / best, "median": ops / med},
    }
    if items is not None:
        out["items_per_iter"] = items
        out["items_per_s"] = {"best": items / best, "median": items / med}
    return out


def run_json(
    cmd: list[str],
    timeout: float,
    env: dict[str, str] | None = None,
    stream: bool = False,
) -> tuple[dict[str, Any], str]:
    """Run a command that prints one JSON document; (document, stderr).
    With ``stream`` its stderr goes straight to ours (progress of long
    runs) and the returned stderr is empty."""
    log("$ " + " ".join(shlex.quote(c) for c in cmd))
    try:
        p = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=None if stream else subprocess.PIPE,
            text=True,
            timeout=timeout,
            env=env,
            check=False,
        )
    except subprocess.TimeoutExpired as e:
        err = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
        return {"error": f"timed out after {timeout:.0f} s"}, err
    try:
        doc = json.loads(p.stdout)
    except json.JSONDecodeError:
        doc = {
            "error": f"exit {p.returncode} without a JSON document: {p.stdout[-500:]}"
        }
    doc["exit_code"] = p.returncode
    return doc, p.stderr or ""


# ---------------------------------------------------------------------------
# Python implementations


#: Smaller objects for implementations too slow for the profile's sizes to
#: finish in reasonable time: paramiko (fsspec's sftp) writes at about
#: 1 MB/s (no pipelining), so a 256 MiB W2 would take four minutes per
#: iteration. MB/s stays comparable; the override is recorded in the run.
SLOW_OVERRIDES: dict[tuple[str, str], dict[str, int]] = {
    ("sftp", "reference"): {"size": 32 << 20, "copy_size": 1 << 20},
}


def run_python(
    python: str,
    target: Target,
    impl: str,
    p: Params,
    workloads: list[str],
    timeout: float,
    full: bool = False,
    isolate: bool = False,
    http_client: str | None = None,
) -> dict[str, Any]:
    """The workloads in one fresh interpreter; every C cell in one of its
    own, and with ``isolate`` every workload, so that peak memory belongs to
    it."""
    # fsspec's FTP connection is unusable after a timed-out read: a process
    # per workload, or one failure takes the rest with it.
    isolate = isolate or target.name in FTP_TARGETS
    alone = [w for w in workloads if isolate or w in CELLS]
    together = [w for w in workloads if w not in alone]
    doc: dict[str, Any] = {}
    for group in [*([together] if together else []), *([w] for w in alone)]:
        part = run_worker(python, target, impl, p, group, timeout, full, http_client)
        if not doc:
            doc = part
            continue
        doc.setdefault("results", []).extend(part.get("results", []))
        doc["wall_s"] = round(doc["wall_s"] + part["wall_s"], 3)
        for k in ("error", "traceback"):
            if part.get(k):
                doc.setdefault(k, part[k])
    return doc


def run_worker(
    python: str,
    target: Target,
    impl: str,
    p: Params,
    workloads: list[str],
    timeout: float,
    full: bool,
    http_client: str | None,
) -> dict[str, Any]:
    over = (
        {}
        if full
        else {
            k: v
            for k, v in SLOW_OVERRIDES.get((target.name, impl), {}).items()
            if v < getattr(p, k)
        }
    )
    if over:
        p = Params.from_json(
            {**p.to_json(), **over, "chunk": min(p.chunk, over.get("size", p.chunk))}
        )
        log(
            f"{target.name}/{impl}: smaller sizes {over} (too slow for the profile; --full-size disables this)"
        )
    root, disk = target.py_root(impl)
    cmd = [
        python,
        str(HERE / "pyworker.py"),
        "--target",
        target.name,
        "--impl",
        impl,
        "--root",
        root,
        "--params",
        json.dumps(p.to_json()),
        "--workloads",
        ",".join(workloads),
    ]
    if disk:
        cmd += ["--disk-root", disk]
    env = dict(os.environ)
    env.setdefault("GCSFS_EXPERIMENTAL_ZB_HNS_SUPPORT", "false")
    env.update(tls_env(target.name))
    if http_client is not None:
        env[HTTP_CLIENT_ENV] = http_client
    t0 = time.monotonic()
    doc, _ = run_json(cmd, timeout, env, stream=True)
    doc["wall_s"] = round(time.monotonic() - t0, 3)
    if over:
        doc["params_override"] = over
    if disk:
        shutil.rmtree(disk, ignore_errors=True)
    return doc


# ---------------------------------------------------------------------------
# fsf (Rust only)


def fsf_groups(
    p: Params, workloads: list[str]
) -> list[tuple[str, list[str], set[str]]]:
    """fsf bench invocations: (group id, arguments, result names kept).

    One invocation cannot use different file sizes and counts per
    workload, so the workloads are split into groups with the same
    parameters as the Python implementations. W5 runs twice: ``info`` on
    ``info_count`` files one call at a time (like the Python loop), and
    ``ls``/``find`` of one ``ls_entries``-entry directory."""
    c = str(p.concurrency)
    common = ["-n", str(p.repeat), "--warmup", str(p.warmup), "--seed", str(p.seed)]
    g: list[tuple[str, list[str], set[str]]] = []
    big = [w for w in ("W1", "W2", "W6") if w in workloads]
    if big:
        g.append(
            (
                "big",
                [
                    "-w",
                    ",".join(big),
                    "--size",
                    str(p.size),
                    "--range-size",
                    str(p.range_size),
                    "--ranges",
                    str(p.ranges),
                    "-c",
                    c,
                    *common,
                ],
                {"seq-read", "seq-write", "random-read"},
            )
        )
    small = [w for w in ("W3", "W4") if w in workloads]
    if small:
        g.append(
            (
                "small",
                [
                    "-w",
                    ",".join(small),
                    "--count",
                    str(p.small_count),
                    "--file-size",
                    str(p.small_size),
                    "-c",
                    c,
                    *common,
                ],
                {"small-read", "small-write"},
            )
        )
    if "W5" in workloads:
        g.append(
            (
                "info",
                [
                    "-w",
                    "W5",
                    "--count",
                    str(p.info_count),
                    "--dirs",
                    "1",
                    "--file-size",
                    "100",
                    "-c",
                    "1",
                    *common,
                ],
                {"metadata-info"},
            )
        )
        g.append(
            (
                "ls",
                [
                    "-w",
                    "W5",
                    "--count",
                    str(p.ls_entries),
                    "--dirs",
                    "1",
                    "--file-size",
                    "100",
                    # Only ls/find are kept from this group: an info on
                    # each of the ls_entries files would be thrown away
                    # (and is two requests per file on GCS).
                    "--info-count",
                    "0",
                    "-c",
                    c,
                    *common,
                ],
                {"metadata-ls", "metadata-find"},
            )
        )
    if "W7" in workloads:
        g.append(
            (
                "copy",
                [
                    "-w",
                    "W7",
                    "--count",
                    str(p.copy_count),
                    "--file-size",
                    str(p.copy_size),
                    "-c",
                    c,
                    *common,
                ],
                {"copy"},
            )
        )
    if "W8" in workloads:
        g.append(
            (
                "delete",
                [
                    "-w",
                    "W8",
                    "--count",
                    str(p.delete_count),
                    "--file-size",
                    str(p.small_size),
                    "-c",
                    c,
                    *common,
                ],
                {"delete"},
            )
        )
    return g


def run_fsf(
    fsf: str,
    target: Target,
    p: Params,
    workloads: list[str],
    extra: list[str],
    timeout: float,
) -> dict[str, Any]:
    doc: dict[str, Any] = {
        "impl": "fsf",
        "target": target.name,
        "results": [],
        "groups": [],
    }
    t0 = time.monotonic()
    for gid, args, keep in fsf_groups(p, workloads):
        url, targs = target.fsf_url(gid)
        rep, err = run_json(
            [fsf, "bench", url, "--json", "-q", *args, *targs, *extra], timeout
        )
        if err.strip():
            sys.stderr.write(err[-3000:])
        doc["groups"].append(
            {
                "group": gid,
                "url": url,
                "config": rep.get("config"),
                "cleanup": rep.get("cleanup"),
                "error": rep.get("error"),
                "exit_code": rep.get("exit_code"),
            }
        )
        doc.setdefault("version", rep.get("version"))
        for r in rep.get("results", []):
            if r.get("name") in keep:
                r["impl"] = "fsf"
                r["fsf_group"] = gid
                doc["results"].append(r)
        if rep.get("error"):
            doc.setdefault("errors", []).append(f"{gid}: {rep['error']}")
        if target.name == "http":
            shutil.rmtree(
                target.nginx.docroot / f"{target.unique}-fsf-{gid}", ignore_errors=True
            )  # type: ignore[union-attr]
    doc["wall_s"] = round(time.monotonic() - t0, 3)
    return doc


# ---------------------------------------------------------------------------
# native tools


def timed(
    cmd: str | list[str],
    *,
    shell: bool = False,
    env: dict[str, str] | None = None,
    stdin: str | None = None,
    timeout: float = 3600,
) -> float:
    t0 = time.perf_counter()
    p = subprocess.run(
        cmd,
        shell=shell,
        capture_output=True,
        text=True,
        env=env,
        input=stdin,
        timeout=timeout,
        check=False,
    )
    t = time.perf_counter() - t0
    if p.returncode != 0:
        raise RuntimeError(
            f"{cmd if isinstance(cmd, str) else ' '.join(cmd)}: exit {p.returncode}: {(p.stderr or p.stdout)[-500:]}"
        )
    if (
        "NT_STATUS" in (p.stdout + p.stderr)
        and "NT_STATUS_OK" not in p.stdout + p.stderr
    ):
        raise RuntimeError(f"smbclient: {(p.stdout + p.stderr)[-500:]}")
    return t


class Usage(float):
    """Seconds, with the CPU seconds and the peak memory (MiB) of the
    process that took them. Where the memory could not be measured, ``rss``
    is None and ``at_most`` is a bound."""

    cpu: float
    rss: float | None
    at_most: float | None

    def __new__(
        cls, wall: float, cpu: float, rss: float | None, at_most: float | None = None
    ) -> Usage:
        self = super().__new__(cls, wall)
        self.cpu, self.rss, self.at_most = cpu, rss, at_most
        return self


#: Starts a command and writes what it took to the file named first. Linux
#: keeps the peak memory of whoever starts a command across its exec, so the
#: harness, which may be large, does not start it itself: this small
#: interpreter does, and says how large it was (its VmHWM).
LAUNCHER = """
import json, os, signal, sys, time
report, cmd = sys.argv[1], sys.argv[2:]
t0 = time.perf_counter()
pid = os.posix_spawnp(cmd[0], cmd, os.environ, setsigdef=[signal.SIGPIPE])
_, status, used = os.wait4(pid, 0)
wall = time.perf_counter() - t0
floor = None
if os.path.exists("/proc/self/status"):
    with open("/proc/self/status") as f:
        floor = int(next(x for x in f if x.startswith("VmHWM:")).split()[1])
with open(report, "w") as f:
    json.dump({"wall": wall, "code": os.waitstatus_to_exitcode(status),
               "cpu": used.ru_utime + used.ru_stime, "maxrss": used.ru_maxrss,
               "floor_kib": floor}, f)
"""


def child_peak(
    maxrss: float, floor: float | None
) -> tuple[float | None, float | None]:
    """(peak, upper bound) in MiB of a command whose launcher had ``floor``
    MiB (None: nothing is inherited). A figure that is not clearly above the
    floor may be the launcher's: then there is only the bound."""
    if floor is None or maxrss > floor * 1.1:
        return round(maxrss, 1), None
    return None, round(max(maxrss, floor), 1)


def timed_usage(cmd: list[str], env: dict[str, str] | None = None) -> Usage:
    """Run a command whose output is thrown away."""
    with tempfile.TemporaryFile() as err, tempfile.NamedTemporaryFile("r") as report:
        launcher = [sys.executable, "-I", "-S", "-c", LAUNCHER, report.name]
        code = subprocess.run(
            [*launcher, *cmd],
            stdout=subprocess.DEVNULL,
            stderr=err,
            env=env,
            check=False,
        ).returncode
        got = json.loads(report.read() or "{}")
        if code := got.get("code", code or 1):
            err.seek(0)
            text = err.read().decode(errors="replace")[-500:]
            raise RuntimeError(f"{' '.join(cmd)}: exit {code}: {text}")
    # macOS reports bytes, Linux KiB.
    maxrss = got["maxrss"] / (1 << 20 if sys.platform == "darwin" else 1 << 10)
    floor = got["floor_kib"]
    rss, at_most = child_peak(maxrss, None if floor is None else floor / 1024)
    return Usage(got["wall"], got["cpu"], rss, at_most)


class Native:
    """Native-tool runs: ``(workload, name, tool, setup, body, teardown,
    bytes, ops, items)`` per workload, all timed like the Python ones."""

    impl = "native"

    def __init__(
        self, target: Target, p: Params, scratch: Path, fsf: str | None
    ) -> None:
        self.t, self.p, self.scratch, self.fsf = target, p, scratch, fsf
        self.results: list[dict[str, Any]] = []
        #: What C4 uploads: a file that is one hole.
        self.hole = scratch / "native-hole.bin"
        with open(self.hole, "wb") as f:
            f.truncate(p.stream_size)
        self.src = scratch / "native-src.bin"
        self.dst = scratch / "native-dst.bin"
        if not self.src.exists():
            with open(self.src, "wb") as f:
                chunk = os.urandom(p.chunk)
                f.writelines(chunk for _ in range(p.size // p.chunk))
                f.write(chunk[: p.size % p.chunk])

    def measure(
        self,
        wid: str,
        name: str,
        tool: str,
        body: Callable[[int], float | None],
        nbytes: int,
        ops: int,
        items: int | None = None,
        prepare: Callable[[int], None] = lambda it: None,
        teardown: Callable[[int], None] = lambda it: None,
        note: str | None = None,
        method: str | None = None,
    ) -> None:
        res: dict[str, Any] = {
            "workload": wid,
            "name": name,
            "impl": self.impl,
            "tool": tool,
            "warmup": self.p.warmup,
        }
        if note:
            res["note"] = note
        if method:
            res["method"] = method
        times: list[float] = []
        try:
            for it in range(self.p.warmup + self.p.repeat):
                prepare(it)
                t = body(it)
                teardown(it)
                if it >= self.p.warmup and t is not None:
                    times.append(t)
            res.update(summarize(times, nbytes, ops, items))
            if used := [t for t in times if isinstance(t, Usage)]:
                cpu = [u.cpu for u in used]
                res["cpu_s"] = {"best": min(cpu), "median": statistics.median(cpu)}
                if all(u.rss is not None for u in used):
                    res["max_rss_mib"] = max(u.rss for u in used)
                else:
                    res["max_rss_at_most_mib"] = max(
                        u.at_most if u.rss is None else u.rss for u in used
                    )
            log(f"{self.impl} {wid} {name} ({tool}): best {min(times):.4f}s")
        except Exception as e:  # noqa: BLE001
            res["error"] = f"{type(e).__name__}: {e}"[:2000]
            log(f"{self.impl} {wid} {name}: ERROR {res['error']}")
        self.results.append(res)

    # -- per target ----------------------------------------------------------

    def run(self, workloads: list[str]) -> dict[str, Any]:
        n = base(self.t.name)
        fn = {
            "local": self.local,
            "smb": self.smb,
            "smb-enc": self.smb,
            "sftp": self.sftp,
            "http": self.http,
        }.get(n)
        doc: dict[str, Any] = {
            "impl": "native",
            "target": self.t.name,
            "results": self.results,
        }
        if fn is None:
            doc["unsupported"] = (
                "no native tool installed for this service (aws-cli/gcloud/azcopy are not used)"
            )
            return doc
        t0 = time.monotonic()
        try:
            fn(workloads)
        except Exception as e:  # noqa: BLE001
            doc["error"] = f"{type(e).__name__}: {e}"
            log(f"native {n}: ERROR {doc['error']}")
        doc["wall_s"] = round(time.monotonic() - t0, 3)
        return doc

    def local(self, workloads: list[str]) -> None:
        root = self.t.local_dir / f"{self.t.unique}-native"
        root.mkdir(parents=True)
        p = self.p
        big = root / "large.bin"
        try:
            if "W2" in workloads or "W1" in workloads or "W6" in workloads:
                self.measure(
                    "W2",
                    "seq-write",
                    "cp",
                    lambda it: timed(["cp", str(self.src), str(big)]),
                    p.size,
                    1,
                    teardown=lambda it: None,
                    note="cp from a tmpfs file",
                )
            if "W1" in workloads:
                self.measure(
                    "W1",
                    "seq-read",
                    "cat",
                    lambda it: timed(
                        f"cat {shlex.quote(str(big))} > /dev/null", shell=True
                    ),
                    p.size,
                    1,
                )
            if "W3" in workloads:
                sd = root / "small"
                sd.mkdir()
                data = os.urandom(p.small_size)
                for i in range(p.small_count):
                    (sd / f"f{i:06d}").write_bytes(data)
                self.measure(
                    "W3",
                    "small-read",
                    "cat",
                    lambda it: timed(
                        f"cat {shlex.quote(str(sd))}/* > /dev/null", shell=True
                    ),
                    p.small_count * p.small_size,
                    p.small_count,
                )
            if "W5" in workloads:
                md = root / "meta"
                md.mkdir()
                for i in range(p.ls_entries):
                    (md / f"f{i:06d}").write_bytes(b"x" * 100)
                self.measure(
                    "W5",
                    "metadata-ls",
                    "ls -l",
                    lambda it: timed(["ls", "-l", "--", str(md)]),
                    0,
                    1,
                    p.ls_entries,
                )
                self.measure(
                    "W5",
                    "metadata-find",
                    "find",
                    lambda it: timed(["find", str(md)]),
                    0,
                    1,
                    p.ls_entries,
                )
            if "W7" in workloads:
                cs = root / "copysrc"
                cs.mkdir()
                with open(self.src, "rb") as f:
                    blob = f.read(p.copy_size)
                for i in range(p.copy_count):
                    (cs / f"f{i:04d}").write_bytes(blob)

                def cp(it: int) -> float:
                    d = root / f"copy{it}"
                    d.mkdir()
                    return timed(
                        f"cp {shlex.quote(str(cs))}/* {shlex.quote(str(d))}/",
                        shell=True,
                    )

                self.measure(
                    "W7",
                    "copy",
                    "cp",
                    cp,
                    p.copy_count * p.copy_size,
                    p.copy_count,
                    teardown=lambda it: shutil.rmtree(root / f"copy{it}"),
                )
            if "W8" in workloads:

                def prep(it: int) -> None:
                    d = root / f"del{it}"
                    d.mkdir()
                    data = b"x" * p.small_size
                    for i in range(p.delete_count):
                        (d / f"f{i:06d}").write_bytes(data)

                self.measure(
                    "W8",
                    "delete",
                    "rm",
                    lambda it: timed(
                        f"rm -f {shlex.quote(str(root / f'del{it}'))}/*", shell=True
                    ),
                    0,
                    p.delete_count,
                    prepare=prep,
                    teardown=lambda it: (root / f"del{it}").rmdir(),
                )
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def smb(self, workloads: list[str]) -> None:
        e = os.environ
        share = smb_share(self.t.name)
        d = f"{self.t.unique}-native"
        base = [
            "smbclient",
            f"//{e['FSFAST_TEST_SMB_HOST']}/{share}",
            "-p",
            e.get("FSFAST_TEST_SMB_PORT", "445"),
            "-U",
            f"{e['FSFAST_TEST_SMB_USER']}%{e['FSFAST_TEST_SMB_PASSWORD']}",
            "-m",
            "SMB3",
        ]
        if self.t.name == "smb-enc":
            base.append("--client-protection=encrypt")
        tool = "smbclient" + (" (encrypted)" if self.t.name == "smb-enc" else "")

        def smbc(cmds: str) -> float:
            return timed([*base, "-c", cmds])

        smbc(f"mkdir {d}")
        try:
            connect = statistics.median(smbc("exit") for _ in range(3))
            note = f"includes process start, connect and session setup (~{connect * 1000:.0f} ms alone)"
            p = self.p
            if {"W1", "W2"} & set(workloads):
                self.measure(
                    "W2",
                    "seq-write",
                    tool,
                    lambda it: smbc(f"put {self.src} {d}\\large.bin"),
                    p.size,
                    1,
                    note=note,
                )
            if "W1" in workloads:
                self.measure(
                    "W1",
                    "seq-read",
                    tool,
                    lambda it: smbc(f"get {d}\\large.bin /dev/null"),
                    p.size,
                    1,
                    note=note,
                )
            if "W5" in workloads and self.fsf:
                self.upload_tree(
                    d, f"smb://{e['FSFAST_TEST_SMB_HOST']}/{share}/{d}/meta"
                )
                self.measure(
                    "W5",
                    "metadata-ls",
                    tool,
                    lambda it: smbc(f"ls {d}\\meta\\*"),
                    0,
                    1,
                    p.ls_entries,
                    note=note,
                )
        finally:
            if self.fsf:
                subprocess.run(
                    [
                        self.fsf,
                        "--test-services",
                        "rm",
                        "-r",
                        f"smb://{e['FSFAST_TEST_SMB_HOST']}/{share}/{d}",
                    ],
                    capture_output=True,
                    timeout=600,
                    check=False,
                )

    def upload_tree(self, rel: str, url: str) -> None:
        """Create the ls_entries-entry directory with fsf (untimed setup)."""
        assert self.fsf
        local = self.scratch / "native-meta"
        if not local.exists():
            local.mkdir()
            for i in range(self.p.ls_entries):
                (local / f"f{i:06d}").write_bytes(b"x" * 100)
        subprocess.run(
            [self.fsf, "--test-services", "cp", "-r", "-j", "32", str(local), url],
            check=True,
            capture_output=True,
            timeout=1800,
        )

    def sftp(self, workloads: list[str]) -> None:
        e = os.environ
        d = f"/tmp/{self.t.unique}-native"
        env = dict(e, SSHPASS=e["FSFAST_TEST_SFTP_PASSWORD"])
        base = [
            "sshpass",
            "-e",
            "sftp",
            "-q",
            "-P",
            e.get("FSFAST_TEST_SFTP_PORT", "22"),
            "-o",
            "BatchMode=no",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "PubkeyAuthentication=no",
            "-b",
            "-",
            f"{e['FSFAST_TEST_SFTP_USER']}@{e['FSFAST_TEST_SFTP_HOST']}",
        ]

        def sftp(cmds: str) -> float:
            return timed(base, env=env, stdin=cmds + "\n")

        sftp(f"mkdir {d}")
        try:
            connect = statistics.median(sftp("pwd") for _ in range(3))
            note = f"OpenSSH sftp defaults (-R 64 -B 32768); includes connect and auth (~{connect * 1000:.0f} ms alone)"
            p = self.p
            if {"W1", "W2"} & set(workloads):
                self.measure(
                    "W2",
                    "seq-write",
                    "sftp",
                    lambda it: sftp(f"put {self.src} {d}/large.bin"),
                    p.size,
                    1,
                    note=note,
                )
            if "W1" in workloads:
                self.measure(
                    "W1",
                    "seq-read",
                    "sftp",
                    lambda it: sftp(f"get {d}/large.bin /dev/null"),
                    p.size,
                    1,
                    note=note,
                )
            if "W5" in workloads and self.fsf:
                self.upload_tree(d, f"sftp://{e['FSFAST_TEST_SFTP_HOST']}{d}/meta")
                self.measure(
                    "W5",
                    "metadata-ls",
                    "sftp",
                    lambda it: sftp(f"ls -l {d}/meta"),
                    0,
                    1,
                    p.ls_entries,
                    note=note,
                )
        finally:
            if self.fsf:
                subprocess.run(
                    [
                        self.fsf,
                        "--test-services",
                        "rm",
                        "-r",
                        f"sftp://{e['FSFAST_TEST_SFTP_HOST']}{d}",
                    ],
                    capture_output=True,
                    timeout=600,
                    check=False,
                )

    def http(self, workloads: list[str]) -> None:
        assert self.t.nginx is not None
        u = f"{self.t.unique}-native"
        disk = self.t.nginx.docroot / u
        disk.mkdir(parents=True)
        url = f"{self.t.nginx.base}/{u}/large.bin"
        p = self.p
        curl = ["curl", "-sSf"]
        if self.t.name in TLS_TARGETS:
            curl += ["--cacert", os.environ["FSFAST_TEST_WEB_CA"]]
            curl += ["--http2" if self.t.name.endswith("-h2") else "--http1.1"]
        try:
            if {"W1", "W2"} & set(workloads):
                self.measure(
                    "W2",
                    "seq-write",
                    "curl -T (PUT)",
                    lambda it: timed([*curl, "-T", str(self.src), url]),
                    p.size,
                    1,
                )
            if "W1" in workloads:
                self.measure(
                    "W1",
                    "seq-read",
                    "curl",
                    lambda it: timed([*curl, "-o", "/dev/null", url]),
                    p.size,
                    1,
                )
            self.http_cells(workloads, curl, disk, f"{self.t.nginx.base}/{u}")
        finally:
            shutil.rmtree(disk, ignore_errors=True)

    def http_cells(
        self, workloads: list[str], curl: list[str], disk: Path, url: str
    ) -> None:
        p = self.p
        for wid, name, n, limit in (
            ("C1", "cold-start", p.cold_count, p.cold_count),
            ("C2", "many-small", p.many_count, p.many_concurrency),
        ):
            if wid not in workloads:
                continue
            d = disk / name
            d.mkdir()
            names = [f"f{i:06d}" for i in range(n)]
            for f in names:
                (d / f).write_bytes(b"x" * p.many_size)
            cfg = self.scratch / f"curl-{name}.cfg"
            cfg.write_text(
                "".join(
                    f'url = "{url}/{name}/{f}"\noutput = "/dev/null"\n' for f in names
                )
            )
            many = ["--parallel", "--parallel-max", str(limit), "-K", str(cfg)]
            self.measure(
                wid,
                name,
                "curl --parallel",
                lambda it, many=many: timed_usage([*curl, *many]),
                n * p.many_size,
                n,
                note="one process per iteration: its connections are always new",
                method=f"one curl process, --parallel-max {limit}",
            )
        if "C3" in workloads:
            data = os.urandom(p.chunk)
            with open(disk / "stream.bin", "wb") as f:
                f.writelines(data for _ in range(p.stream_size // p.chunk))
                f.write(data[: p.stream_size % p.chunk])
            self.measure(
                "C3",
                "stream-read",
                "curl",
                lambda it: timed_usage([*curl, "-o", "/dev/null", f"{url}/stream.bin"]),
                p.stream_size,
                1,
                method="one GET to /dev/null",
            )
            (disk / "stream.bin").unlink()
        if "C4" in workloads:
            self.measure(
                "C4",
                "stream-write",
                "curl -T (PUT)",
                lambda it: timed_usage([*curl, "-T", str(self.hole), f"{url}/up.bin"]),
                p.stream_size,
                1,
                method="one PUT of a sparse file",
            )


class S3Tool(Native):
    """s5cmd, or the AWS CLI with its CRT client (Amazon's fastest one).

    Both include the process start, as every command-line tool does; the
    note says how long that takes. Reads end in the scratch directory, which
    is in memory where the system has ``/dev/shm``."""

    def __init__(self, impl: str, target: Target, p: Params, scratch: Path) -> None:
        super().__init__(target, p, scratch, None)
        self.impl = impl
        self.env = dict(os.environ)
        self.flags: list[str] = []
        self.real = target.name in PUBLIC or bool(real_root("s3"))
        if target.name in PUBLIC:
            self.flags = ["--no-sign-request"]
            self.env["AWS_REGION"] = "us-east-1"
        elif self.real:
            region = (real_options("s3").get("client_kwargs") or {}).get("region_name")
            if region:
                self.env["AWS_REGION"] = region
        else:
            e = os.environ
            self.flags = ["--endpoint-url", e["FSFAST_TEST_S3_ENDPOINT"]]
            self.env.update(
                AWS_ACCESS_KEY_ID=e["FSFAST_TEST_S3_KEY"],
                AWS_SECRET_ACCESS_KEY=e["FSFAST_TEST_S3_SECRET"],
                AWS_REGION="us-east-1",
            )
        if impl == "awscrt":
            # A private configuration that only selects the CRT client; with
            # a real service the user's own profile has to stay in reach.
            self.flags = ["--no-cli-pager", *self.flags]
            cfg = scratch / "aws-config"
            own = Path(os.environ.get("AWS_CONFIG_FILE") or Path.home() / ".aws/config")
            text = own.read_text() if self.real and own.is_file() else "[default]\n"
            cfg.write_text(with_crt(text, os.environ.get("AWS_PROFILE") or "default"))
            cfg.chmod(0o600)
            self.env["AWS_CONFIG_FILE"] = str(cfg)

    def cmd(self, *args: str) -> list[str]:
        if self.impl == "s5cmd":
            return ["s5cmd", *self.flags, *args]
        return ["aws", *self.flags, "s3", *args]

    def call(self, *args: str) -> float:
        return timed(self.cmd(*args), env=self.env)

    def run(self, workloads: list[str]) -> dict[str, Any]:
        doc: dict[str, Any] = {
            "impl": self.impl,
            "target": self.t.name,
            "results": self.results,
        }
        t0 = time.monotonic()
        try:
            if self.t.name in PUBLIC:
                self.public(workloads)
            else:
                self.private(workloads)
        except Exception as e:  # noqa: BLE001
            doc["error"] = f"{type(e).__name__}: {e}"
            log(f"{self.impl} {self.t.name}: ERROR {doc['error']}")
        doc["wall_s"] = round(time.monotonic() - t0, 3)
        return doc

    def start_note(self) -> str:
        arg = ["version"] if self.impl == "s5cmd" else ["--version"]
        tool = S3_TOOLS[self.impl]
        t = statistics.median(timed([tool, *arg], env=self.env) for _ in range(3))
        return f"includes the process start (~{t * 1000:.0f} ms alone)"

    def read(self, url: str, size: int, note: str) -> None:
        def body(_it: int) -> float:
            t = self.call("cp", url, str(self.dst))
            if self.dst.stat().st_size != size:
                raise RuntimeError(f"read {self.dst.stat().st_size} of {size} bytes")
            self.dst.unlink()
            return t

        self.measure("W1", "seq-read", self.impl, body, size, 1, note=note)

    def public(self, workloads: list[str]) -> None:
        if "W1" not in workloads:
            return
        bucket, large, _, _ = PUBLIC[self.t.name]
        p = subprocess.run(
            self.cmd("ls", f"s3://{bucket}/{large}/"),
            env=self.env,
            capture_output=True,
            text=True,
            timeout=300,
            check=True,
        )
        # "<date> <time> [<class>] <size> <name>", the name last in both.
        rows = [line.split() for line in p.stdout.splitlines()]
        sizes = {r[-1]: int(r[-2]) for r in rows if len(r) >= 4 and r[-2].isdigit()}
        key = pick_large(sizes, self.p.size)
        self.read(f"s3://{bucket}/{large}/{key}", sizes[key], self.start_note())

    def private(self, workloads: list[str]) -> None:
        p, note = self.p, self.start_note()
        root = real_root("s3")
        base = f"s3://{root}/" if root else "s3://"
        base += f"{self.t.unique}-{self.impl}"
        if not root:
            self.call("mb", base)
        try:
            if "W1" in workloads and "W2" not in workloads:
                self.call("cp", str(self.src), f"{base}/large.bin")
            if "W2" in workloads:
                self.measure(
                    "W2",
                    "seq-write",
                    self.impl,
                    lambda it: self.call("cp", str(self.src), f"{base}/large.bin"),
                    p.size,
                    1,
                    note=note,
                )
            if "W1" in workloads:
                self.read(f"{base}/large.bin", p.size, note)
            if self.impl == "s5cmd":  # the AWS CLI is far slower on many files
                self.many(base, workloads, note)
                self.cells(base, workloads, note)
        finally:
            s5 = self.impl == "s5cmd"
            rm = ["rm", f"{base}/*"] if s5 else ["rm", "--recursive", base]
            subprocess.run(
                self.cmd(*rm),
                env=self.env,
                capture_output=True,
                timeout=1800,
                check=False,
            )
            if not root:
                subprocess.run(
                    self.cmd("rb", base),
                    env=self.env,
                    capture_output=True,
                    timeout=60,
                    check=False,
                )

    def files(self, name: str, n: int, size: int) -> str:
        """A local directory of ``n`` files (setup), with a slash at the end."""
        d = self.scratch / f"s3-{name}"
        if not d.exists():
            d.mkdir()
            data = os.urandom(size)
            for i in range(n):
                (d / f"f{i:06d}").write_bytes(data)
        return f"{d}/"

    def cells(self, base: str, workloads: list[str], note: str) -> None:
        p = self.p
        out = self.scratch / "s3-cells"
        for wid, name, n, limit in (
            ("C1", "cold-start", p.cold_count, p.cold_count),
            ("C2", "many-small", p.many_count, p.many_concurrency),
        ):
            if wid not in workloads:
                continue
            d = name.split("-")[0]
            self.call("cp", self.files(d, n, p.many_size), f"{base}/{d}/")

            def read(_it: int, d: str = d, n: int = n, limit: int = limit) -> Usage:
                cmd = ["s5cmd", *self.flags, "--numworkers", str(limit)]
                t = timed_usage([*cmd, "cp", f"{base}/{d}/*", f"{out}/"], env=self.env)
                self.arrived(out, n)
                return t

            size = n * p.many_size
            how = f"cp prefix/*: lists, then {limit} workers write each object to disk"
            self.measure(wid, name, self.impl, read, size, n, note=note, method=how)
        one = ["--concurrency", "1"]
        if "C3" in workloads:
            obj = f"{base}/stream.bin"
            self.call("cp", str(self.hole), obj)
            self.measure(
                "C3",
                "stream-read",
                self.impl,
                lambda it: timed_usage(self.cmd("cat", *one, obj), env=self.env),
                p.stream_size,
                1,
                note=note,
                method="cat --concurrency 1, thrown away",
            )
        if "C4" in workloads:
            up = self.cmd("cp", *one, str(self.hole), f"{base}/up.bin")
            self.measure(
                "C4",
                "stream-write",
                self.impl,
                lambda it: timed_usage(up, env=self.env),
                p.stream_size,
                1,
                note=note,
                method="cp --concurrency 1 of a sparse file",
            )

    def arrived(self, d: Path, n: int) -> None:
        """All files are there; remove them."""
        if len(list(d.iterdir())) != n:
            raise RuntimeError("files are missing")
        shutil.rmtree(d)

    def many(self, base: str, workloads: list[str], note: str) -> None:
        p = self.p
        if not {"W3", "W4", "W5", "W8"} & set(workloads):
            return
        small = self.files("small", p.small_count, p.small_size)
        nbytes = p.small_count * p.small_size
        if "W3" in workloads:
            self.call("cp", small, f"{base}/small/")
            out = self.scratch / "s3-out"

            def read(_it: int) -> float:
                t = self.call("cp", f"{base}/small/*", f"{out}/")
                if len(list(out.iterdir())) != p.small_count:
                    raise RuntimeError("files are missing")
                shutil.rmtree(out)
                return t

            self.measure(
                "W3", "small-read", self.impl, read, nbytes, p.small_count, note=note
            )
        if "W4" in workloads:
            self.measure(
                "W4",
                "small-write",
                self.impl,
                lambda it: self.call("cp", small, f"{base}/w4/{it}/"),
                nbytes,
                p.small_count,
                note=note,
            )
        if "W5" in workloads:
            self.call("cp", self.files("meta", p.ls_entries, 100), f"{base}/meta/")
            for name, what in (("metadata-ls", "meta/"), ("metadata-find", "meta/*")):
                self.measure(
                    "W5",
                    name,
                    self.impl,
                    lambda it, what=what: self.call("ls", f"{base}/{what}"),
                    0,
                    1,
                    p.ls_entries,
                    note=note,
                )
        if "W8" in workloads:
            many = self.files("delete", p.delete_count, p.small_size)
            self.measure(
                "W8",
                "delete",
                self.impl,
                lambda it: self.call("rm", f"{base}/w8/{it}/*"),
                0,
                p.delete_count,
                prepare=lambda it: self.call("cp", many, f"{base}/w8/{it}/"),
                note=note,
            )


class FtpTool(Native):
    """curl, lftp or aria2c, with the connections the Python clients get.

    A figure includes the process start and the login, as a command-line
    tool's does. ftplib sets a workload up and removes it, untimed. The tools
    read their settings from standard input: the password in them is neither
    in a file nor in the process list."""

    def __init__(self, impl: str, target: Target, p: Params, scratch: Path) -> None:
        super().__init__(target, p, scratch, None)
        self.impl = impl
        o = storage_options(target.name)
        self.mlsd = not target.name.startswith("ftp-list")
        ca = os.environ[ftp_variable(target.name, "TLS_CA")] if o.get("tls") else None
        self.user, self.password = o["username"], o["password"]
        self.url = f"ftp://{o['host']}:{o['port']}/"
        self.address = f"{o['host']}:{o['port']}"
        self.ca = ca
        self.setup = FtplibFS({**o, "ca": ca}, self.mlsd)
        # A tool that retries for ever must not hold up the whole run: at most
        # a minute, 1 s per MiB and per small file.
        self.limit = 60 + p.size / 2**20 + p.small_count
        self.root = f"/home/{self.user}/{target.unique}-{impl}"

    def curl(self, *lines: str) -> float:
        head = [f'user = "{self.user}:{self.password}"', "silent", "show-error", "fail"]
        head += ["ftp-method = nocwd"]
        # A 425 when the server has no free passive port is transient.
        head += ["retry = 5", "retry-all-errors", "retry-delay = 1"]
        if self.ca:
            head += ["ssl-reqd", f'cacert = "{self.ca}"', "tls-max = 1.2"]
        script = "\n".join([*head, *lines]) + "\n"
        return timed(["curl", "-K", "-"], stdin=script, timeout=self.limit)

    def lftp(self, *commands: str) -> float:
        settings = [
            "set cmd:fail-exit true",
            "set net:max-retries 2",
            "set net:reconnect-interval-base 1",
            "set xfer:clobber true",
            f"set ftp:ssl-allow {'true' if self.ca else 'false'}",
        ]
        if self.ca:
            settings += [
                "set ftp:ssl-force true",
                "set ftp:ssl-protect-data true",
                "set ftp:ssl-protect-list true",
                f"set ssl:ca-file {self.ca}",
            ]
        login = f"open -u {self.user},{self.password} {self.address}"
        script = "\n".join([*settings, login, *commands]) + "\n"
        return timed(["lftp", "-f", "/dev/stdin"], stdin=script, timeout=self.limit)

    def aria2c(self, *args: str, entries: str) -> float:
        """``entries`` as in aria2c's input file: addresses, and below each
        its options, indented. The login is one of them."""
        login = f"  ftp-user={self.user}\n  ftp-passwd={self.password}\n"
        listed = "".join(
            line + ("\n" if line[0].isspace() else f"\n{login}")
            for line in entries.splitlines()
        )
        cmd = ["aria2c", "--no-conf=true", "-i", "-", "--quiet=true"]
        cmd += ["--allow-overwrite=true", "--auto-file-renaming=false"]
        cmd += ["--max-tries=5", "--retry-wait=1"]
        return timed([*cmd, *args], stdin=listed, timeout=self.limit)

    def run(self, workloads: list[str]) -> dict[str, Any]:
        doc: dict[str, Any] = {
            "impl": self.impl,
            "target": self.t.name,
            "results": self.results,
        }
        t0 = time.monotonic()
        try:
            self.setup.makedirs(self.root)
            self.run_workloads(workloads)
        except Exception as e:  # noqa: BLE001
            doc["error"] = f"{type(e).__name__}: {e}"
            log(f"{self.impl}: ERROR {doc['error']}")
        finally:
            try:
                self.setup.rm(self.root, recursive=True)
            except Exception as e:  # noqa: BLE001
                log(f"cleanup of {self.root} failed: {type(e).__name__}: {e}")
        doc["wall_s"] = round(time.monotonic() - t0, 3)
        return doc

    def run_workloads(self, workloads: list[str]) -> None:
        p, root, url = self.p, self.root.lstrip("/"), self.url
        note = "4 connections; includes process start and login"
        local = self.scratch / f"{self.impl}-files"
        large = f"{self.root}/large.bin"

        def measure(wid: str, name: str, body: Any, nbytes: int, ops: int, **kw: Any):
            self.measure(wid, name, self.impl, body, nbytes, ops, note=note, **kw)

        def fresh(_it: int = 0) -> None:
            shutil.rmtree(local, ignore_errors=True)
            local.mkdir()

        def downloaded(t: float, size: int) -> float:
            got = self.dst.stat().st_size
            if got != size:
                raise RuntimeError(f"read {got} of {size} bytes")
            self.dst.unlink()
            return t

        if {"W1", "W2"} & set(workloads):
            with open(self.src, "rb") as f:
                self.setup.on_connection(lambda c: self.setup.stor(c, large, f))
        if "W1" in workloads:
            bodies = {
                "curl": lambda: self.curl(f'url = "{url}/{root}/large.bin"', f'output = "{self.dst}"'),
                "lftp": lambda: self.lftp(f"pget -n 4 {large} -o {self.dst}"),
                "aria2c": lambda: self.aria2c(
                    "-x4", "-s4", "-k1M", "-d", str(self.dst.parent),
                    entries=f"{url}%2F{root}/large.bin\n  out={self.dst.name}",
                ),
            }
            measure("W1", "seq-get", lambda _: downloaded(bodies[self.impl](), p.size), p.size, 1)
        if "W2" in workloads and self.impl != "aria2c":
            up = {
                "curl": lambda: self.curl(f'upload-file = "{self.src}"', f'url = "{url}/{root}/up.bin"'),
                "lftp": lambda: self.lftp(f"put {self.src} -o {self.root}/up.bin"),
            }
            measure("W2", "seq-write", lambda _: up[self.impl](), p.size, 1)

        names = [f"f{i:06d}" for i in range(p.small_count)]
        small = f"{self.root}/small"
        if {"W3", "W4"} & set(workloads):
            self.setup.makedirs(small)
            self.setup.pipe({f"{small}/{n}": b"x" * p.small_size for n in names})
        # Not over TLS: curl's connections share their TLS sessions, and a server
        # that wants a data connection to resume its own control connection's
        # session (vsftpd) then refuses transfers until curl gives up or hangs.
        parallel = [] if self.ca else ["parallel", "parallel-max = 4"]
        if "W3" in workloads:
            def get_many(_it: int) -> float:
                if self.impl == "curl":
                    pairs = [f'url = "{url}/{root}/small/{n}"\noutput = "{local}/{n}"' for n in names]
                    t = self.curl(*parallel, *pairs)
                elif self.impl == "lftp":
                    t = self.lftp(f"mirror --parallel=4 {small} {local}")
                else:
                    entries = "".join(f"{url}%2F{root}/small/{n}\n" for n in names)
                    t = self.aria2c("-j4", "-x1", "-d", str(local), entries=entries)
                got = sum(f.stat().st_size for f in local.iterdir())
                if got != p.small_count * p.small_size:
                    raise RuntimeError(f"read {got} bytes")
                return t

            measure("W3", "small-read", get_many, p.small_count * p.small_size, p.small_count, prepare=fresh)
        if "W4" in workloads and self.impl != "aria2c":
            fresh()
            for n in names:
                (local / n).write_bytes(b"x" * p.small_size)
            put = f"{self.root}/put"

            def put_many(_it: int) -> float:
                if self.impl == "curl":
                    pairs = [f'upload-file = "{local}/{n}"\nurl = "{url}/{root}/put/{n}"' for n in names]
                    return self.curl(*parallel, *pairs)
                return self.lftp(f"mirror -R --parallel=4 {local} {put}")

            measure("W4", "small-write", put_many, p.small_count * p.small_size, p.small_count,
                    prepare=lambda _: self.setup.makedirs(put),
                    teardown=lambda _: self.setup.rm(put, recursive=True))

        if "W5" in workloads and self.impl != "aria2c":
            meta = f"{self.root}/meta"
            self.setup.makedirs(meta)
            self.setup.pipe({f"{meta}/f{i:06d}": b"x" * 100 for i in range(p.ls_entries)})
            listing = self.scratch / "listing.txt"
            command = ['request = "MLSD"'] if self.mlsd else []
            ls = {
                "curl": lambda: self.curl(*command, f'url = "{url}/{root}/meta/"', f'output = "{listing}"'),
                "lftp": lambda: self.lftp(f"cls -l {meta}/ > {listing}"),
            }
            measure("W5", "metadata-ls", lambda _: ls[self.impl](), 0, 1, items=p.ls_entries)

        if "W8" in workloads and self.impl != "aria2c":
            gone = f"{self.root}/gone"
            doomed = [f"d{i:06d}" for i in range(p.delete_count)]

            def fill(_it: int) -> None:
                self.setup.makedirs(gone)
                self.setup.pipe({f"{gone}/{n}": b"x" for n in doomed})

            def delete(_it: int) -> float:
                if self.impl == "curl":
                    quotes = [f'quote = "DELE {gone}/{n}"' for n in doomed]
                    return self.curl(*quotes, f'url = "{url}/"', "head")
                return self.lftp(f"rm {' '.join(f'{gone}/{n}' for n in doomed)}")

            measure("W8", "delete", delete, 0, p.delete_count, prepare=fill)


def with_crt(config: str, profile_name: str) -> str:
    """An AWS configuration with the CRT client switched on for a profile."""
    head = "[default]" if profile_name == "default" else f"[profile {profile_name}]"
    crt = "s3 =\n  preferred_transfer_client = crt\n"
    lines = config.splitlines()
    if head not in lines:
        return f"{config.rstrip()}\n\n{head}\n{crt}"
    i = lines.index(head)
    end = next(
        (j for j in range(i + 1, len(lines)) if lines[j].startswith("[")), len(lines)
    )
    # The profile's own s3 section goes: a key may occur only once.
    body, skip = [], False
    for line in lines[i + 1 : end]:
        if not line[:1].isspace():
            skip = line.partition("=")[0].strip() == "s3"
        if not skip:
            body.append(line)
    return "\n".join([*lines[: i + 1], crt.rstrip(), *body, *lines[end:]]) + "\n"


# ---------------------------------------------------------------------------
# service health

#: Containers behind the docker-based targets (scripts/test-services.sh).
CONTAINERS = {"s3": "fsfast-s3", "gcs": "fsfast-gcs", "azure": "fsfast-azure"}


def service_addr(name: str) -> tuple[str, int] | None:
    """(host, port) of a target's service, None for local/memory/http."""
    if real_root(name):
        return None
    e: Mapping[str, str] = os.environ
    if name in TLS_TARGETS:
        web = f"FSFAST_TEST_WEB_{base(name).upper()}_ENDPOINT"
        e = {f"FSFAST_TEST_{base(name).upper()}_ENDPOINT": e.get(web, "")}
        name = base(name)
    url = {
        "s3": e.get("FSFAST_TEST_S3_ENDPOINT"),
        "gcs": e.get("FSFAST_TEST_GCS_ENDPOINT"),
        "azure": e.get("FSFAST_TEST_AZURE_ENDPOINT"),
    }.get(name)
    if url:
        u = urlsplit(url)
        return u.hostname or "127.0.0.1", u.port or (443 if u.scheme == "https" else 80)
    if name in ("smb", "smb-enc") and e.get("FSFAST_TEST_SMB_HOST"):
        return e["FSFAST_TEST_SMB_HOST"], int(e.get("FSFAST_TEST_SMB_PORT") or 445)
    if name in FTP_TARGETS and e.get("FSFAST_TEST_FTP_HOST"):
        return e["FSFAST_TEST_FTP_HOST"], int(e[ftp_variable(name, "PORT")])
    if name == "sftp" and e.get("FSFAST_TEST_SFTP_HOST"):
        return e["FSFAST_TEST_SFTP_HOST"], int(e.get("FSFAST_TEST_SFTP_PORT") or 22)
    return None


def service_problem(name: str, timeout: float = 5.0) -> str | None:
    """None if the target's service accepts TCP connections, else what is
    wrong, with the container's state (exited, exit code, OOM-killed) for
    the docker-based services, so a dead service is reported as such
    instead of as a client "connection failed"."""
    addr = service_addr(name)
    if addr is None:
        return None
    try:
        with socket.create_connection(addr, timeout=timeout):
            return None
    except OSError as e:
        why = f"{name} service at {addr[0]}:{addr[1]} is not answering ({e})"
    container = CONTAINERS.get(base(name))
    if container:
        state = out_of(
            [
                "docker",
                "inspect",
                "-f",
                (
                    "status={{.State.Status}} exit_code={{.State.ExitCode}} "
                    "oom_killed={{.State.OOMKilled}} error={{.State.Error}} "
                    "finished_at={{.State.FinishedAt}}"
                ),
                container,
            ]
        )
        why += f"; container {container}: {state or 'unknown (docker inspect failed)'}"
    return why


# ---------------------------------------------------------------------------
# leftovers


def sweep(fsf: str | None, target: Target, impls: list[str]) -> list[str]:
    """Remove scratch roots a crashed worker left behind (fsf rm -r)."""
    left = []
    if not fsf or base(target.name) in ("memory", "http", *PUBLIC, *FTP_TARGETS):
        return left
    for impl in impls:
        if impl not in ("fsfast", "reference", "sshfs", "obstore", "opendal"):
            continue
        root, _ = target.py_root(impl)
        url = {
            "local": root,
            "s3": f"s3://{root}",
            "gcs": f"gs://{root}",
            "azure": f"abfs://{root}",
            "smb": f"smb://{os.environ.get('FSFAST_TEST_SMB_HOST')}{root}",
            "smb-enc": f"smb://{os.environ.get('FSFAST_TEST_SMB_HOST')}{root}",
            "sftp": f"sftp://{os.environ.get('FSFAST_TEST_SFTP_HOST')}{root}",
        }[base(target.name)]
        plain = target.name == "local" or real_root(target.name)
        args = [fsf] + ([] if plain else ["--test-services"])
        info = subprocess.run(
            [*args, "info", url], capture_output=True, timeout=120, check=False
        )
        if info.returncode == 0:
            log(f"sweeping leftover {url}")
            subprocess.run(
                [*args, "rm", "-r", url], capture_output=True, timeout=1800, check=False
            )
            left.append(url)
    return left


# ---------------------------------------------------------------------------
# report


def metric(r: dict[str, Any]) -> tuple[str, dict[str, float]] | None:
    """(unit, {best, median}) shown for one result."""
    if r.get("workload") in ("W1", "W2", "W6", "W7", "C3", "C4") and r.get("mb_per_s"):
        return "MB/s", r["mb_per_s"]
    if r.get("items_per_s"):
        return "entries/s", r["items_per_s"]
    if r.get("ops_per_s"):
        return "ops/s", r["ops_per_s"]
    return None


def fmt_num(v: float) -> str:
    if v >= 100:
        return f"{v:,.0f}"
    if v >= 10:
        return f"{v:.1f}"
    return f"{v:.2f}"


ROWS = [
    ("W1", "seq-read"),
    ("W1", "seq-read-open"),
    ("W1", "seq-get"),
    ("W2", "seq-write"),
    ("W3", "small-read"),
    ("W4", "small-write"),
    ("W5", "metadata-info"),
    ("W5", "metadata-ls"),
    ("W5", "metadata-find"),
    ("W6", "random-read"),
    ("W7", "copy"),
    ("W8", "delete"),
    *((w, n) for w, n, _ in CLIENT_CELLS),
]


def cpu_cost(r: dict[str, Any]) -> tuple[str, float] | None:
    """(unit, value): CPU seconds per GiB where a workload moves data, per
    1,000 operations elsewhere."""
    m, cpu = metric(r), (r.get("cpu_s") or {}).get("median")
    if m is None or cpu is None:
        return None
    if m[0] == "MB/s":
        return "s/GiB", cpu / (r["bytes_per_iter"] / (1 << 30))
    n = r.get("items_per_iter") or r["ops_per_iter"]
    return f"s/1000 {m[0].split('/')[0]}", cpu / (n / 1000)


def client_cells(doc: dict[str, Any]) -> str:
    """The cells of the HTTP client: the three measures of
    docs/phases/http-client-plan.md, 9.1, what the server counted, and what
    was called. Below it, the cells that did not measure what they name."""
    lines = [
        "| target | cell | implementation | median | CPU | peak memory, MiB "
        "| requests | connections | protocol | method |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    flags: list[str] = []

    def count(v: Any) -> str:
        return "" if v is None else f"{v:,}"

    def memory(r: dict[str, Any]) -> str:
        if r.get("max_rss_mib"):
            return f"{r['max_rss_mib']:,.0f}"
        if bound := r.get("max_rss_at_most_mib"):
            return f"not measurable, at most {bound:,.0f}"
        return ""

    def protocols(r: dict[str, Any]) -> dict[str, int]:
        return r.get("server_protocols") or {}

    for run in doc.get("runs", []):
        for r in run.get("results", []):
            m, cpu = metric(r), cpu_cost(r)
            if r["workload"] not in CELLS or m is None or r.get("error"):
                continue
            cells = [
                run.get("target", "?"),
                f"{r['workload']} {r['name']}",
                run.get("impl", ""),
                f"{fmt_num(m[1]['median'])} {m[0]}",
                f"{cpu[1]:.3f} {cpu[0]}" if cpu else "",
                memory(r),
                count(r.get("server_requests", r.get("requests"))),
                count(r.get("server_connections")),
                ", ".join(f"{k}: {v:,}" for k, v in sorted(protocols(r).items())),
                r.get("method", ""),
            ]
            lines.append("| " + " | ".join(cells) + " |")
            who = f"- {run.get('target')} {r['workload']} {run.get('impl')}"
            if r["workload"] == "C1" and r.get("server_connections") == 0:
                flags.append(f"{who}: no new connection, so not a cold start")
            h2 = sum(v for k, v in protocols(r).items() if k.startswith("HTTP/2"))
            if str(run.get("target")).endswith("-h1") and h2:
                total = sum(protocols(r).values())
                flags.append(
                    f"{who}: HTTP/2 on an -h1 target ({h2:,} of {total:,} requests)"
                )
    if len(lines) == 2:
        return ""
    return "\n".join(lines + ([""] + flags if flags else [])) + "\n"


def speedups(doc: dict[str, Any], other: str = "reference") -> str:
    """Markdown table: fsfast's median speedup over ``other`` per workload
    (rows) and target (columns)."""
    med: dict[tuple[str, str], dict[tuple[str, str], Any]] = {}
    targets: list[str] = []
    for run in doc.get("runs", []):
        t = run.get("target", "?")
        if t not in targets and run.get("results"):
            targets.append(t)
        for r in run.get("results", []):
            if r.get("unsupported"):
                v: Any = "n/a"
            elif r.get("error"):
                v = "error"
            else:
                m = metric(r)
                v = m[1]["median"] if m else None
            med.setdefault((t, run.get("impl", "fsf")), {})[
                (r["workload"], r["name"])
            ] = v
    cols = [t for t in targets if (t, "fsfast") in med and (t, other) in med]
    if not cols:
        return ""
    lines = ["| workload | " + " | ".join(cols) + " |", "|---|" + "---|" * len(cols)]
    for key in ROWS:
        cells = []
        for t in cols:
            a, b = med[(t, "fsfast")].get(key), med[(t, other)].get(key)
            if isinstance(a, float) and isinstance(b, float) and b > 0:
                cells.append(f"{a / b:.2f}x")
            elif "n/a" in (a, b):
                cells.append("n/a")
            elif "error" in (a, b):
                cells.append("error")
            else:
                cells.append("")
        if any(cells):
            lines.append(f"| {key[0]} {key[1]} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def fastest(doc: dict[str, Any]) -> str:
    """Markdown table: fsfast's median against the fastest of everything
    else that ran the workload, with its name. ``fsf`` is left out (it is
    fsfast without Python). A competitor that failed is named: a win against
    it proves nothing."""
    med: dict[str, dict[tuple[str, str], dict[str, float]]] = {}
    failed: dict[str, set[str]] = {}
    for run in doc.get("runs", []):
        t, impl = run.get("target", "?"), run.get("impl", "fsf")
        if impl == "fsf":
            continue
        if run.get("error"):
            failed.setdefault(t, set()).add(impl)
        for r in run.get("results", []):
            if r.get("error"):
                failed.setdefault(t, set()).add(impl)
            elif m := metric(r):
                key = (r["workload"], r["name"])
                med.setdefault(t, {}).setdefault(key, {})[impl] = m[1]["median"]
    lines = [
        "| target | workload | fastest competitor | fsfast / competitor |",
        "|---|---|---|---|",
    ]
    for t, cells in med.items():
        for key in ROWS:
            got = dict(cells.get(key, {}))
            mine = got.pop("fsfast", None)
            if not mine or not got:
                continue
            best = max(got, key=lambda i: got[i])
            ratio = mine / got[best]
            mark = "" if ratio >= 1 else " (slower)"
            lines.append(f"| {t} | {key[0]} {key[1]} | {best} | {ratio:.2f}x{mark} |")
    if len(lines) == 2:
        return ""
    for t, names in failed.items():
        lines.append(f"\nNote: on {t}, {', '.join(sorted(names))} had errors.")
    return "\n".join(lines) + "\n"


def merge_rounds(runs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """One run per (target, impl) from the runs of several rounds: the times
    are pooled, so the median is over all rounds."""
    out: dict[tuple[str, str], dict[str, Any]] = {}
    for run in runs:
        key = (run.get("target", "?"), run.get("impl", ""))
        first = out.setdefault(key, run)
        if first is run:
            continue
        first["wall_s"] = round(first.get("wall_s", 0) + run.get("wall_s", 0), 3)
        for k in ("error", "errors"):
            if run.get(k):
                first.setdefault(k, run[k])
        if peak := max(r.get("max_rss_mib", 0) for r in (first, run)):
            first["max_rss_mib"] = peak
        have = {(r["workload"], r["name"]): r for r in first.get("results", [])}
        for r in run.get("results", []):
            mine = have.get((r["workload"], r["name"]))
            if mine is None:
                first.setdefault("results", []).append(r)
            elif r.get("error"):
                mine.setdefault("error", r["error"])
            elif mine.get("times_s") and r.get("times_s"):
                cpu = [x["cpu_s"] for x in (mine, r) if x.get("cpu_s")]
                mine.update(
                    summarize(
                        mine["times_s"] + r["times_s"],
                        mine["bytes_per_iter"] or 0,
                        mine["ops_per_iter"],
                        mine.get("items_per_iter"),
                    )
                )
                if len(cpu) == 2:
                    mine["cpu_s"] = {
                        "best": min(c["best"] for c in cpu),
                        "median": round(statistics.mean(c["median"] for c in cpu), 6),
                    }
                for key in ("max_rss_mib", "max_rss_at_most_mib"):
                    if r.get(key):
                        mine[key] = max(r[key], mine.get(key, 0))
                if r.get("method") and r["method"] not in mine.get("method", ""):
                    mine["method"] = f"{mine.get('method', '')}; {r['method']}"
    return list(out.values())


def report(doc: dict[str, Any]) -> str:
    """Markdown tables: one per target, cells "median (best)", speedups on
    medians."""
    by: dict[str, dict[str, dict[tuple[str, str], dict[str, Any]]]] = {}
    notes: dict[str, list[str]] = {}
    rss: dict[tuple[str, str], float] = {}
    for run in doc.get("runs", []):
        if run.get("max_rss_mib"):
            rss[run.get("target", "?"), run.get("impl", "fsf")] = run["max_rss_mib"]
        t = by.setdefault(run.get("target", "?"), {})
        res = t.setdefault(run.get("impl", "fsf"), {})
        for r in run.get("results", []):
            res[(r["workload"], r["name"])] = r
        if run.get("params_override"):
            notes.setdefault(run.get("target", "?"), []).append(
                f"{run.get('impl')}: run with {run['params_override']} (too slow for the profile's sizes)"
            )
    lines: list[str] = []
    if client := doc.get("meta", {}).get("http_client"):
        asked = client["requested"] or "nothing asked for"
        lines.append(f"fsfast's HTTP client: {client['used']} ({asked}).\n")
    if real := doc.get("meta", {}).get("real_services"):
        where = doc["meta"].get("location") or "an unnamed place"
        lines.append(f"Real services ({', '.join(real)}), measured from {where}\n")
    net = doc.get("meta", {}).get("net_profile")
    if net:
        np_ = net["profile"]
        rate = f"{np_['rate_mbit']:g} Mbit/s" if np_.get("rate_mbit") else "no rate cap"
        lines.append(
            f"Network profile `{np_['name']}`: RTT {np_['rtt_ms']:g} ms, {rate} "
            f"(delay backend {net.get('backend')}, bench/netem)\n"
        )
    for target, impls in by.items():
        cols = [i for i in IMPLS if i in impls]
        lines.append(f"### {target}\n")
        head = ["workload", "unit", *cols]
        if "fsfast" in cols and "reference" in cols:
            head.append("fsfast / ref")
        if "fsfast" in cols and "sshfs" in cols:
            head.append("fsfast / sshfs")
        if "fsfast" in cols and "fsf" in cols:
            head.append("fsfast / fsf")
        lines.append("| " + " | ".join(head) + " |")
        lines.append("|" + "---|" * len(head))
        for key in ROWS:
            cells: dict[str, str] = {}
            med: dict[str, float] = {}
            unit = ""
            for c in cols:
                r = impls[c].get(key)
                if r is None:
                    cells[c] = ""
                    continue
                if r.get("unsupported"):
                    cells[c] = "n/a"
                    continue
                if r.get("error"):
                    cells[c] = "error"
                    continue
                m = metric(r)
                if m is None:
                    cells[c] = ""
                    continue
                unit = unit or m[0]
                if m[0] != unit:
                    cells[c] = f"{fmt_num(m[1]['median'])} {m[0]}"
                else:
                    cells[c] = f"{fmt_num(m[1]['median'])} ({fmt_num(m[1]['best'])})"
                med[c] = m[1]["median"]
            if not any(cells.values()):
                continue
            row = [f"{key[0]} {key[1]}", unit, *(cells[c] for c in cols)]
            for other in ("reference", "sshfs", "fsf"):
                if "fsfast" in cols and other in cols:
                    a, b = med.get("fsfast"), med.get(other)
                    row.append(f"{a / b:.2f}x" if a and b else "")
            lines.append("| " + " | ".join(row) + " |")
        lines.append("")
        if peaks := {i: rss[target, i] for i in cols if (target, i) in rss}:
            text = ", ".join(f"{i} {v:,.0f}" for i, v in peaks.items())
            lines.append(f"Peak memory of the process in MiB: {text}.\n")
        for n in notes.get(target, []):
            lines.append(f"Note: {n}.\n")
    if table := client_cells(doc):
        lines.append("### The cells of the HTTP client\n")
        lines.append(table)
    if table := fastest(doc):
        lines.append("### Against the fastest competitor (medians)\n")
        lines.append(table)
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# main


def redact(text: str) -> str:
    """Without the names of the user's own buckets: documents are committed."""
    for t in ("s3", "gcs", "azure"):
        if root := real_root(t):
            text = text.replace(root, f"<{t}-root>").replace(
                root.split("/", 1)[0], f"<{t}-bucket>"
            )
    return text


def merge_docs(docs: list[dict[str, Any]]) -> dict[str, Any]:
    """One document from several: runs keyed by (target, impl), later
    documents win; ``meta`` and ``params`` of the first one."""
    runs: dict[tuple[str, str], dict[str, Any]] = {}
    for d in docs:
        for r in d.get("runs", []):
            if r.get("results") or (r.get("target"), r.get("impl")) not in runs:
                runs[(r.get("target", "?"), r.get("impl", "fsf"))] = r
    return {
        "meta": docs[0].get("meta", {}),
        "params": docs[0].get("params", {}),
        "runs": list(runs.values()),
    }


def parse_set(items: list[str]) -> dict[str, int]:
    out: dict[str, int] = {}
    for s in items:
        k, _, v = s.partition("=")
        if k not in Params.__dataclass_fields__:
            sys.exit(
                f"--set: unknown parameter {k!r} (known: {', '.join(Params.__dataclass_fields__)})"
            )
        mult = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30}.get(v[-1:].upper(), 1)
        out[k] = int(v[:-1] if mult > 1 else v) * mult
    return out


#: Targets a network emulation profile applies to (bench/netem): the ones
#: that reach a shared test service over TCP. local, memory and URL targets
#: are not shaped; the http ones need the server of ``start web bench``.
NET_TARGETS = ["s3", "gcs", "azure", "smb", "smb-enc", "sftp", "http", *TLS_TARGETS]
NET_TARGETS += FTP_TARGETS


def default_targets(shaped: bool) -> list[str]:
    """``--targets all``: what ``scripts/test-services.sh start`` serves."""
    return [t for t in TARGETS if t in NET_TARGETS[:6]] if shaped else TARGETS


def net_profile_wrap(a: argparse.Namespace, argv: list[str]) -> int | None:
    """``--net-profile``: apply the profile, re-run this command inside its
    network namespace and remove the profile afterwards (unless
    ``--net-keep``). Returns the inner run's exit status, or ``None`` in the
    inner run itself (which then proceeds normally)."""
    sys.path.insert(0, str(HERE / "netem"))
    import netem

    inner = netem.current_profile()
    if inner is not None:
        if inner["profile"]["name"] != a.net_profile:
            sys.exit(
                f"--net-profile {a.net_profile} inside profile {inner['profile']['name']}"
            )
        return None
    bad = [t for t in a.targets if t != "all" and t not in NET_TARGETS]
    if bad:
        sys.exit(
            f"--net-profile shapes only {', '.join(NET_TARGETS)} (not {', '.join(bad)})"
        )
    cfg = netem.load_config()
    applied = netem.apply(cfg, a.net_profile, a.net_slot)
    log(
        f"net profile {a.net_profile}: {applied.netns}, delay backend {applied.backend}"
    )
    try:
        return subprocess.call(
            [*netem.exec_prefix(applied.netns), sys.executable, __file__, *argv],
            env=netem.inner_env(applied),
        )
    finally:
        if not a.net_keep:
            netem.remove(cfg, a.net_slot)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument(
        "--targets",
        nargs="+",
        default=["memory", "local"],
        help=f"named targets ({' '.join(TARGETS)} | all) or fsf URLs",
    )
    ap.add_argument(
        "--impls",
        default="all",
        help=f"comma-separated subset of {','.join(IMPLS)} (default all)",
    )
    ap.add_argument("--profile", choices=sorted(PROFILES), default="tiny")
    ap.add_argument(
        "-w",
        "--workloads",
        default="all",
        help="comma-separated W1..W8 (all of them: all, the default) and C1..C4 "
        "(all of them: cells), the cells that isolate the HTTP client",
    )
    ap.add_argument(
        "--http-client",
        metavar="NAME",
        default=os.environ.get(HTTP_CLIENT_ENV),
        help=f"fsfast's HTTP client, passed on as {HTTP_CLIENT_ENV} and recorded: "
        "reqwest (native is refused until it is built)",
    )
    ap.add_argument(
        "--set",
        action="append",
        default=[],
        metavar="PARAM=N",
        help="override a profile parameter, e.g. --set size=1G --set repeat=5",
    )
    ap.add_argument("--fsf", help="path to the fsf binary (default target/release/fsf)")
    ap.add_argument(
        "--python",
        default=sys.executable,
        help="interpreter for the Python implementations",
    )
    ap.add_argument("--nginx", help="nginx binary for the http target")
    ap.add_argument(
        "--rounds",
        type=int,
        default=1,
        help="run every implementation this many times in turn, every other round in "
        "reverse order, and pool the times: a machine or network that changes "
        "during the run then affects all of them alike",
    )
    ap.add_argument(
        "--location",
        default=os.environ.get("FSFAST_BENCH_LOCATION", ""),
        help="where this machine is, for results against real services "
        '("eu-central-1, c7gn.4xlarge")',
    )
    ap.add_argument(
        "--max-gb",
        type=float,
        default=20,
        help="refuse to move more than this many GB to and from a real service",
    )
    ap.add_argument(
        "--local-dir",
        default=os.environ.get("FSFAST_BENCH_LOCAL_DIR") or tempfile.gettempdir(),
        help="directory for the local target (default: the temp directory)",
    )
    ap.add_argument(
        "--out",
        default=str(HERE / "results" / "raw"),
        help="directory for the JSON and Markdown output",
    )
    ap.add_argument(
        "--label",
        default="",
        help="free-form label stored in the document and the file name",
    )
    ap.add_argument(
        "--timeout",
        type=float,
        default=3600,
        help="seconds per (target, implementation)",
    )
    ap.add_argument(
        "--full-size",
        action="store_true",
        help="no smaller sizes for slow implementations (paramiko)",
    )
    ap.add_argument(
        "--report",
        type=Path,
        nargs="+",
        help="only print the tables of existing documents (later runs of the same target and "
        "implementation replace earlier ones)",
    )
    ap.add_argument(
        "--net-profile",
        metavar="NAME",
        help="run under a network emulation profile of bench/netem/profiles.toml "
        "(root; network targets only; see docs/BENCHMARKS.md). Default: none, "
        "plain loopback",
    )
    ap.add_argument(
        "--net-slot", type=int, default=0, help="emulation slot for --net-profile"
    )
    ap.add_argument(
        "--net-keep",
        action="store_true",
        help="leave the --net-profile applied after the run",
    )
    ap.add_argument(
        "extra", nargs=argparse.REMAINDER, help="arguments after -- go to fsf bench"
    )
    if argv is None:
        argv = sys.argv[1:]
    a = ap.parse_args(argv)

    if a.report:
        merged = merge_docs([json.loads(f.read_text()) for f in a.report])
        table = speedups(merged)
        if table:
            print("### fsfast / reference (medians)\n\n" + table)
        print(report(merged))
        return 0

    try:
        client = http_client(a.http_client)
    except ValueError as e:
        sys.exit(str(e))
    net: dict[str, Any] | None = None
    if a.net_profile:
        rc = net_profile_wrap(a, argv)
        if rc is not None:
            return rc
        sys.path.insert(0, str(HERE / "netem"))
        import netem

        net = netem.current_profile()

    extra = a.extra[1:] if a.extra[:1] == ["--"] else a.extra
    impls = (
        IMPLS
        if a.impls == "all"
        else [i.strip() for i in a.impls.split(",") if i.strip()]
    )
    bad = [i for i in impls if i not in IMPLS]
    if bad:
        sys.exit(f"unknown implementation(s) {bad} (known: {IMPLS})")
    workloads = parse_workloads(a.workloads)
    p = profile(a.profile, parse_set(a.set))
    fsf = find_fsf(a.fsf)
    if "fsf" in impls and not fsf:
        log("fsf not found (cargo build --release -p fsfast-cli): skipping fsf runs")
    if a.targets == ["all"]:
        targets = default_targets(shaped=bool(net))
    else:
        targets = a.targets
    pkgs = py_versions(a.python)
    real_targets = [t for t in targets if t in PUBLIC or real_root(t)]
    if real_targets:
        up = down = 0
        for t in real_targets:
            for i in impls:
                if missing_for(t, i, pkgs) is None:
                    # The small public objects are larger than the profile's.
                    q = replace(p, small_size=PUBLIC_SMALL) if t in PUBLIC else p
                    u, d = transfer_bytes(q, workloads_for(t, i, workloads), a.rounds)
                    up += 0 if t in PUBLIC else u
                    down += d
        gb = (up + down) / 1e9
        log(
            f"real services {', '.join(real_targets)}: up to {up / 1e9:.1f} GB up "
            f"and {down / 1e9:.1f} GB down"
        )
        if gb > a.max_gb:
            sys.exit(f"{gb:.1f} GB is more than --max-gb {a.max_gb:g}")
    stamp = _dt.datetime.now(_dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    unique = f"fsbench-{stamp.lower()}-{os.getpid()}"
    local_dir = Path(a.local_dir)
    scratch = Path(
        tempfile.mkdtemp(
            prefix="fsbench-", dir="/dev/shm" if os.path.isdir("/dev/shm") else None
        )
    )

    nginx_bin = find_nginx(a.nginx)
    nginx: Nginx | None = None
    doc: dict[str, Any] = {
        "meta": {
            "created_at": stamp,
            "label": a.label,
            "profile": a.profile,
            "impls": impls,
            "workloads": workloads,
            "fsf": out_of([fsf, "--version"]) if fsf else None,
            "fsf_path": fsf,
            "git": git_info(),
            "machine": machine(),
            "python_packages": pkgs,
            "services": service_versions(nginx_bin),
            "fsf_extra_args": extra,
            "local_dir": str(local_dir),
            "rounds": a.rounds,
            "http_client": client,
            **(
                {"real_services": real_targets, "location": a.location}
                if real_targets
                else {}
            ),
            **({"net_profile": net} if net else {}),
        },
        "params": p.to_json(),
        "runs": [],
    }
    failed = False
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    stem = f"bench-{stamp}{'-' + a.label if a.label else ''}"
    if net:
        stem += f"-net-{net['profile']['name']}"
    path = out / f"{stem}.json"
    partial = path.with_suffix(".partial.json")
    try:
        for name in targets:
            if "://" in name or "/" in name:
                if not fsf:
                    continue
                rep, _ = run_json(
                    [
                        fsf,
                        "bench",
                        name,
                        "--json",
                        "-q",
                        "-w",
                        ",".join(workloads),
                        *extra,
                    ],
                    a.timeout,
                )
                rep.update(target=name, impl="fsf")
                doc["runs"].append(rep)
                failed |= bool(rep.get("error"))
                continue
            if name not in [*TARGETS, *TLS_TARGETS, *PUBLIC]:
                sys.exit(
                    f"unknown target {name!r} (known: {', '.join([*TARGETS, *TLS_TARGETS, *PUBLIC])}, or a URL)"
                )
            why = available(name)
            server: HttpServer | Nginx | None = None
            if base(name) == "http" and why is None:
                got = (
                    nginx
                    if name == "http" and nginx is not None
                    else http_server(name, nginx_bin, local_dir, bool(net))
                )
                if isinstance(got, str):
                    why = got
                else:
                    server = got
                    nginx = got if isinstance(got, Nginx) else nginx
            if why:
                log(f"skipping {name}: {why}")
                doc["runs"].append({"target": name, "skipped": why})
                continue
            target = Target(name, unique, local_dir, server)
            problem = service_problem(name)
            if problem:
                # Not a skip: the services are supposed to be up.
                log(f"{name}: ERROR {problem}")
                doc["runs"].append({"target": name, "error": problem})
                failed = True
                continue
            runnable = []
            for impl in impls:
                why = missing_for(name, impl, pkgs)
                if impl == "mount" and net:
                    # A mount keeps using the network it was mounted from.
                    why = "the mount would bypass the network profile"
                if why:
                    log(f"skipping {name}/{impl}: {why}")
                elif not workloads_for(name, impl, workloads):
                    log(f"skipping {name}/{impl}: it has none of the workloads")
                elif why is None and (impl != "fsf" or fsf):
                    runnable.append(impl)
            order = [
                impl
                for r in range(a.rounds)
                for impl in (runnable if r % 2 == 0 else runnable[::-1])
            ]
            runs: list[dict[str, Any]] = []
            for n_run, impl in enumerate(order):
                round_no = n_run // len(runnable)
                log(f"== {name} / {impl} (round {round_no + 1} of {a.rounds})")
                # Names are unique per round: a round that left something
                # behind cannot disturb the next one.
                target.unique = f"{unique}-r{round_no}"
                load0 = list(os.getloadavg())
                wanted = workloads_for(name, impl, workloads)
                if impl in PY_IMPLS[name]:
                    run = run_python(
                        a.python,
                        target,
                        impl,
                        p,
                        wanted,
                        a.timeout,
                        a.full_size,
                        http_client=a.http_client,
                    )
                    failed |= impl == "fsfast" and bool(
                        run.get("error")
                        or any(r.get("error") for r in run.get("results", []))
                    )
                elif impl == "fsf":
                    assert fsf is not None
                    if name == "http":
                        # fsf bench needs a directory it can write to and
                        # remove; fsspec's http has neither (info() of a
                        # URL is always a file, no rm).
                        run = {
                            "results": [],
                            "unsupported": "fsf bench needs a writable directory target (http has no directories or rm)",
                        }
                    else:
                        run = run_fsf(fsf, target, p, wanted, extra, a.timeout)
                        failed |= bool(run.get("errors"))
                elif impl in S3_TOOLS:
                    run = S3Tool(impl, target, p, scratch).run(wanted)
                elif impl in FTP_TOOLS:
                    run = FtpTool(impl, target, p, scratch).run(wanted)
                else:
                    run = Native(target, p, scratch, fsf).run(wanted)
                if (
                    run.get("error")
                    or run.get("errors")
                    or any(r.get("error") for r in run.get("results", []))
                ):
                    # Tell a dead service from a client bug right away.
                    problem = service_problem(name)
                    if problem:
                        log(f"{name}: ERROR {problem}")
                        run["service_problem"] = problem
                        failed = True
                run.update(
                    target=name,
                    impl=impl,
                    loadavg_before=load0,
                    loadavg_after=list(os.getloadavg()),
                )
                if impl in PY_IMPLS[name]:
                    run.setdefault("description", PY_IMPLS[name][impl])
                runs.append(run)
                left = [] if run.get("service_problem") else sweep(fsf, target, [impl])
                if left:
                    run["swept"] = left
                # Long runs: keep what is done so far on disk.
                partial.write_text(
                    redact(json.dumps({**doc, "runs": doc["runs"] + runs}, indent=1))
                    + "\n"
                )
                if run.get("service_problem"):
                    # The remaining implementations of this target would
                    # only time out against the dead service.
                    break
            doc["runs"] += merge_rounds(runs)
    finally:
        if isinstance(nginx, Nginx):
            nginx.stop()
            shutil.rmtree(nginx.docroot, ignore_errors=True)
        shutil.rmtree(scratch, ignore_errors=True)
        doc["meta"]["loadavg_end"] = list(os.getloadavg())
        path.write_text(redact(json.dumps(doc, indent=1)) + "\n")
        table = redact(report(doc))
        path.with_suffix(".md").write_text(table + "\n")
        partial.unlink(missing_ok=True)
        print(table)
        log(f"wrote {path} and {path.with_suffix('.md')}")
    if all("skipped" in r for r in doc["runs"]):
        log("nothing was measured: every target was skipped")
        failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
