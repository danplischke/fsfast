#!/usr/bin/env python3
"""Validate the network emulation profiles: measure what each one delivers.

For every profile (default: all of ``profiles.toml``) this applies the
profile (``netem.py``), measures from inside its namespace and asserts the
result is within the tolerance (default 15%) of the definition:

* **path** (asserted): a private echo/bulk server on the host's loopback is
  put behind a forwarder with exactly the profile's toxics, over the same
  veth and qdiscs as the services:
  - ``rtt``: median of 50 32-byte ping-pongs on one connection;
  - ``down``/``up``: one bulk transfer of about 3 s at the cap (64 MiB
    without a cap), timed from the first byte (down) or until the server's
    acknowledgement minus one RTT (up).
* **services** (s3, gcs, azure, smb, sftp; RTT asserted): the profile's
  added RTT seen by a real protocol exchange through each service's
  forwarder, i.e. median(shaped) - median(direct) for
  - HTTP/1.1 requests on one keep-alive connection (curl), and h2c (HTTP/2
    with prior knowledge) where the endpoint speaks it;
  - SMB2 ECHO (smbprotocol), SFTP ``stat`` (paramiko);
  and the download rate of one object through the native client (curl,
  smbclient, OpenSSH sftp) from the time difference between a large and a
  64 KiB object. The rate is asserted for the HTTP services when the
  direct (unshaped) rate is at least 1.15x the cap; SMB and SFTP clients
  are window-limited per round trip, so their rates are reported only.

Run as root with the virtualenv's Python (smbprotocol and paramiko)::

    eval "$(scripts/test-services.sh env)"
    .venv/bin/python bench/netem/validate.py                 # every profile
    .venv/bin/python bench/netem/validate.py rtt20-1g --services none
    .venv/bin/python bench/netem/validate.py --out bench/results/netem

Exit status 1 when an asserted check fails. The slot's previous state (a
profile, or nothing) is restored afterwards. Test objects are created under
unique names and removed.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import platform
import socket
import socketserver
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import netem

MiB = 1 << 20
TINY = 64 * 1024
HTTP_SERVICES = ("s3", "gcs", "azure")
ALL_SERVICES = ("s3", "gcs", "azure", "smb", "sftp")


def log(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# path server (host side) and probes (namespace side)


class _PathHandler(socketserver.BaseRequestHandler):
    """Line protocol: ``ECHO`` (then echo 32-byte messages), ``GET n``
    (send n bytes), ``PUT n`` (read n bytes, answer ``K``)."""

    def handle(self) -> None:
        sock: socket.socket = self.request
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        f = sock.makefile("rb")
        cmd = f.readline().split()
        if not cmd:
            return
        if cmd[0] == b"ECHO":
            while True:
                msg = f.read(32)
                if len(msg) < 32:
                    return
                sock.sendall(msg)
        elif cmd[0] == b"GET":
            n = int(cmd[1])
            buf = b"\0" * MiB
            view = memoryview(buf)
            while n > 0:
                k = min(n, len(buf))
                sock.sendall(view[:k])
                n -= k
        elif cmd[0] == b"PUT":
            n = int(cmd[1])
            while n > 0:
                b = f.read1(min(n, MiB))
                if not b:
                    return
                n -= len(b)
            sock.sendall(b"K")


class PathServer(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _PathHandler)
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)
        self.thread.start()

    @property
    def port(self) -> int:
        return self.server_address[1]


def probe_tcp(host: str, port: int, n: int, down: int, up: int) -> dict[str, Any]:
    """RTT (ping-pong), download and upload rate against a PathServer."""
    out: dict[str, Any] = {}
    t0 = time.perf_counter()
    s = socket.create_connection((host, port), timeout=60)
    out["connect_ms"] = (time.perf_counter() - t0) * 1000
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    s.sendall(b"ECHO\n")
    msg = b"p" * 32
    samples = []
    for i in range(n + 5):
        t = time.perf_counter()
        s.sendall(msg)
        got = 0
        while got < 32:
            b = s.recv(32 - got)
            if not b:
                raise RuntimeError("echo connection closed")
            got += len(b)
        if i >= 5:  # warm-up
            samples.append((time.perf_counter() - t) * 1000)
    s.close()
    out["rtt_ms"] = statistics.median(samples)
    out["rtt_p10_ms"] = statistics.quantiles(samples, n=10)[0]
    out["rtt_p90_ms"] = statistics.quantiles(samples, n=10)[-1]

    if down:
        s = socket.create_connection((host, port), timeout=120)
        s.sendall(b"GET %d\n" % down)
        got, first = 0, None
        while got < down:
            b = s.recv(4 * MiB)
            if not b:
                break
            if first is None:
                first = time.perf_counter()
            got += len(b)
        end = time.perf_counter()
        s.close()
        if got != down or first is None:
            raise RuntimeError(f"download short: {got} of {down} bytes")
        out["down_bytes"] = down
        out["down_mbit"] = down * 8 / (end - first) / 1e6

    if up:
        s = socket.create_connection((host, port), timeout=120)
        buf = memoryview(b"\0" * MiB)
        t = time.perf_counter()
        s.sendall(b"PUT %d\n" % up)
        left = up
        while left > 0:
            k = min(left, len(buf))
            s.sendall(buf[:k])
            left -= k
        if s.recv(1) != b"K":
            raise RuntimeError("upload not acknowledged")
        dt = time.perf_counter() - t - out["rtt_ms"] / 1000
        s.close()
        out["up_bytes"] = up
        out["up_mbit"] = up * 8 / dt / 1e6
    return out


def probe_smb(host: str, port: int, n: int) -> dict[str, Any]:
    """SMB2 ECHO round trips after NEGOTIATE (no session needed)."""
    from smbprotocol.connection import Connection

    c = Connection(uuid.uuid4(), host, port)
    c.connect(timeout=30)
    samples = []
    try:
        for i in range(n + 3):
            t = time.perf_counter()
            c.echo()
            if i >= 3:
                samples.append((time.perf_counter() - t) * 1000)
    finally:
        c.disconnect()
    return {"rtt_ms": statistics.median(samples)}


def probe_sftp(
    host: str, port: int, user: str, password: str, n: int
) -> dict[str, Any]:
    """SFTP ``stat('.')`` round trips on one session (paramiko)."""
    import paramiko

    t = paramiko.Transport((host, port))
    try:
        t.connect(username=user, password=password)
        sftp = paramiko.SFTPClient.from_transport(t)
        assert sftp is not None
        samples = []
        for i in range(n + 3):
            t0 = time.perf_counter()
            sftp.stat(".")
            if i >= 3:
                samples.append((time.perf_counter() - t0) * 1000)
        sftp.close()
    finally:
        t.close()
    return {"rtt_ms": statistics.median(samples)}


def probe_http(url: str, version: str, n: int) -> dict[str, Any]:
    """``n`` requests on one connection with curl; median of all but the
    first (which also pays for the connection)."""
    flag = {"1.1": "--http1.1", "h2c": "--http2-prior-knowledge"}[version]
    cmd = [
        "curl",
        "-s",
        flag,
        "--noproxy",
        "*",
        "-w",
        "%{time_total} %{http_version}\\n",
    ]
    for _ in range(n + 1):
        cmd += ["-o", "/dev/null", url]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=120, check=False)
    rows = [line.split() for line in p.stdout.splitlines() if line.strip()]
    if len(rows) != n + 1:
        raise RuntimeError(f"curl {version} {url}: {p.returncode} {p.stderr.strip()}")
    versions = {r[1] for r in rows}
    want = "1.1" if version == "1.1" else "2"
    if versions != {want}:
        raise RuntimeError(f"curl {version} {url}: negotiated {versions}")
    samples = [float(r[0]) * 1000 for r in rows[1:]]
    return {"rtt_ms": statistics.median(samples)}


def run_probe(spec: dict[str, Any]) -> dict[str, Any]:
    kind = spec.pop("kind")
    fn = {"tcp": probe_tcp, "smb": probe_smb, "sftp": probe_sftp, "http": probe_http}[
        kind
    ]
    return fn(**spec)


def probe(spec: dict[str, Any], netns: str | None) -> dict[str, Any]:
    """Run a probe in a fresh interpreter, inside ``netns`` if given."""
    cmd = [sys.executable, str(Path(__file__).resolve()), "_probe", json.dumps(spec)]
    if netns:
        cmd = [*netem.exec_prefix(netns), *cmd]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=600, check=False)
    if p.returncode != 0:
        raise RuntimeError(
            f"probe {spec.get('kind')} failed: {p.stderr.strip().splitlines()[-1:] or p.returncode}"
        )
    return json.loads(p.stdout)


# ---------------------------------------------------------------------------
# services: objects and native clients


class Services:
    """Test objects and download commands for the shared services."""

    def __init__(self, names: list[str], sizes: list[int]) -> None:
        e = os.environ
        self.e = e
        self.names = names
        self.unique = f"fsfast-netem-{os.getpid()}-{int(time.time())}"
        self.sizes = sorted({TINY, *sizes})
        self.tmp = Path(tempfile.mkdtemp(prefix="fsfast-netem-"))
        self.files = {}
        for size in self.sizes:
            f = self.tmp / f"obj{size}"
            with open(f, "wb") as fh:
                # Incompressible, and cheap: one random MiB repeated.
                block = os.urandom(min(size, MiB))
                fh.write(block * (size // len(block)))
            self.files[size] = f
        self.created: list[str] = []
        self._sas: str | None = None

    # -- per-service helpers

    def need(self, name: str) -> str | None:
        req = {
            "s3": [
                "FSFAST_TEST_S3_ENDPOINT",
                "FSFAST_TEST_S3_KEY",
                "FSFAST_TEST_S3_SECRET",
            ],
            "gcs": ["FSFAST_TEST_GCS_ENDPOINT"],
            "azure": ["FSFAST_TEST_AZURE_ENDPOINT", "FSFAST_TEST_AZURE_KEY"],
            "smb": [
                "FSFAST_TEST_SMB_HOST",
                "FSFAST_TEST_SMB_USER",
                "FSFAST_TEST_SMB_PASSWORD",
            ],
            "sftp": [
                "FSFAST_TEST_SFTP_HOST",
                "FSFAST_TEST_SFTP_USER",
                "FSFAST_TEST_SFTP_PASSWORD",
            ],
        }[name]
        missing = [v for v in req if not self.e.get(v)]
        return (
            f'unset: {", ".join(missing)} (eval "$(scripts/test-services.sh env)")'
            if missing
            else None
        )

    def _s3(self) -> list[str]:
        return [
            "--aws-sigv4",
            "aws:amz:us-east-1:s3",
            "--user",
            f"{self.e['FSFAST_TEST_S3_KEY']}:{self.e['FSFAST_TEST_S3_SECRET']}",
        ]

    def sas(self) -> str:
        if self._sas is None:
            from azure.storage.blob import (
                AccountSasPermissions,
                ResourceTypes,
                generate_account_sas,
            )

            self._sas = generate_account_sas(
                account_name=self.e.get(
                    "FSFAST_TEST_AZURE_ACCOUNT", "devstoreaccount1"
                ),
                account_key=self.e["FSFAST_TEST_AZURE_KEY"],
                resource_types=ResourceTypes(service=True, container=True, object=True),
                permission=AccountSasPermissions(
                    read=True, write=True, delete=True, list=True, create=True
                ),
                expiry=_dt.datetime.now(_dt.timezone.utc) + _dt.timedelta(hours=6),
            )
        return self._sas

    def obj_url(self, name: str, size: int) -> str:
        key = f"obj{size}"
        e = self.e
        if name == "s3":
            return f"{e['FSFAST_TEST_S3_ENDPOINT']}/{self.unique}/{key}"
        if name == "gcs":
            return (
                f"{e['FSFAST_TEST_GCS_ENDPOINT']}/download/storage/v1/b/{self.unique}/o/"
                f"{key}?alt=media"
            )
        if name == "azure":
            return f"{e['FSFAST_TEST_AZURE_ENDPOINT']}/{self.unique}/{key}?{self.sas()}"
        raise ValueError(name)

    def rtt_url(self, name: str) -> str:
        e = self.e
        return {
            "s3": f"{e.get('FSFAST_TEST_S3_ENDPOINT')}/",
            "gcs": f"{e.get('FSFAST_TEST_GCS_ENDPOINT')}/storage/v1/b/{self.unique}",
            "azure": f"{e.get('FSFAST_TEST_AZURE_ENDPOINT')}?comp=list",
        }[name]

    def _smb(self) -> list[str]:
        e = self.e
        return [
            "smbclient",
            f"//{e['FSFAST_TEST_SMB_HOST']}/{e.get('FSFAST_TEST_SMB_SHARE', 'data')}",
            "-p",
            e.get("FSFAST_TEST_SMB_PORT", "445"),
            "-U",
            f"{e['FSFAST_TEST_SMB_USER']}%{e['FSFAST_TEST_SMB_PASSWORD']}",
            "-m",
            "SMB3",
        ]

    def _sftp(self) -> tuple[list[str], dict[str, str]]:
        e = self.e
        return [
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
        ], dict(e, SSHPASS=e["FSFAST_TEST_SFTP_PASSWORD"])

    def _curl(self, *args: str) -> None:
        p = subprocess.run(
            ["curl", "-sS", "-f", "--noproxy", "*", "-o", "/dev/null", *args],
            capture_output=True,
            text=True,
            timeout=600,
            check=False,
        )
        if p.returncode != 0:
            raise RuntimeError(f"curl {' '.join(args[-2:])}: {p.stderr.strip()}")

    def setup(self, name: str) -> None:
        """Create the bucket/container/directory and the objects (direct)."""
        u = self.unique
        if name == "s3":
            self._curl(
                *self._s3(), "-X", "PUT", f"{self.e['FSFAST_TEST_S3_ENDPOINT']}/{u}"
            )
            for size, f in self.files.items():
                self._curl(
                    *self._s3(), "-T", str(f), self.obj_url("s3", size).split("?")[0]
                )
        elif name == "gcs":
            ep = self.e["FSFAST_TEST_GCS_ENDPOINT"]
            self._curl(
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
                "--data",
                json.dumps({"name": u}),
                f"{ep}/storage/v1/b?project=test",
            )
            for size, f in self.files.items():
                self._curl(
                    "-X",
                    "POST",
                    "-H",
                    "Content-Type: application/octet-stream",
                    "--data-binary",
                    f"@{f}",
                    f"{ep}/upload/storage/v1/b/{u}/o?uploadType=media&name=obj{size}",
                )
        elif name == "azure":
            ep = self.e["FSFAST_TEST_AZURE_ENDPOINT"]
            self._curl("-X", "PUT", f"{ep}/{u}?restype=container&{self.sas()}")
            for size, f in self.files.items():
                self._curl(
                    "-X",
                    "PUT",
                    "-H",
                    "x-ms-blob-type: BlockBlob",
                    "-T",
                    str(f),
                    self.obj_url("azure", size),
                )
        elif name == "smb":
            cmds = [f"mkdir {u}"] + [
                f"put {f} {u}/obj{size}" for size, f in self.files.items()
            ]
            subprocess.run(
                [*self._smb(), "-c", "; ".join(cmds)],
                check=True,
                capture_output=True,
                timeout=600,
            )
        elif name == "sftp":
            base, env = self._sftp()
            cmds = [f"mkdir /tmp/{u}"] + [
                f"put {f} /tmp/{u}/obj{size}" for size, f in self.files.items()
            ]
            subprocess.run(
                base,
                input="\n".join(cmds) + "\n",
                env=env,
                check=True,
                capture_output=True,
                text=True,
                timeout=600,
            )
        self.created.append(name)

    def teardown(self) -> None:
        u = self.unique
        for name in self.created:
            try:
                if name == "s3":
                    for size in self.files:
                        self._curl(
                            *self._s3(), "-X", "DELETE", self.obj_url("s3", size)
                        )
                    self._curl(
                        *self._s3(),
                        "-X",
                        "DELETE",
                        f"{self.e['FSFAST_TEST_S3_ENDPOINT']}/{u}",
                    )
                elif name == "gcs":
                    ep = self.e["FSFAST_TEST_GCS_ENDPOINT"]
                    for size in self.files:
                        self._curl("-X", "DELETE", f"{ep}/storage/v1/b/{u}/o/obj{size}")
                    self._curl("-X", "DELETE", f"{ep}/storage/v1/b/{u}")
                elif name == "azure":
                    ep = self.e["FSFAST_TEST_AZURE_ENDPOINT"]
                    self._curl(
                        "-X", "DELETE", f"{ep}/{u}?restype=container&{self.sas()}"
                    )
                elif name == "smb":
                    cmds = [f"del {u}/obj{size}" for size in self.files] + [
                        f"rmdir {u}"
                    ]
                    subprocess.run(
                        [*self._smb(), "-c", "; ".join(cmds)],
                        capture_output=True,
                        timeout=120,
                        check=False,
                    )
                elif name == "sftp":
                    base, env = self._sftp()
                    cmds = [f"rm /tmp/{u}/obj{size}" for size in self.files] + [
                        f"rmdir /tmp/{u}"
                    ]
                    subprocess.run(
                        base,
                        input="\n".join(cmds) + "\n",
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=120,
                        check=False,
                    )
            except (RuntimeError, OSError, subprocess.SubprocessError) as ex:
                log(f"cleanup {name}: {ex}")
        for f in self.files.values():
            f.unlink(missing_ok=True)
        self.tmp.rmdir()

    def download_cmd(
        self, name: str, size: int
    ) -> tuple[list[str], dict[str, str] | None, str | None]:
        u = self.unique
        if name == "s3":
            return (
                [
                    "curl",
                    "-sS",
                    "-f",
                    "--noproxy",
                    "*",
                    "-o",
                    "/dev/null",
                    *self._s3(),
                    self.obj_url(name, size),
                ],
                None,
                None,
            )
        if name in ("gcs", "azure"):
            return (
                [
                    "curl",
                    "-sS",
                    "-f",
                    "--noproxy",
                    "*",
                    "-o",
                    "/dev/null",
                    self.obj_url(name, size),
                ],
                None,
                None,
            )
        if name == "smb":
            return [*self._smb(), "-c", f"get {u}/obj{size} /dev/null"], None, None
        base, env = self._sftp()
        return base, env, f"get /tmp/{u}/obj{size} /dev/null\n"

    def download_time(self, name: str, size: int, netns: str | None) -> float:
        cmd, env, stdin = self.download_cmd(name, size)
        if netns:
            cmd = [*netem.exec_prefix(netns), *cmd]
        t = time.perf_counter()
        p = subprocess.run(
            cmd,
            input=stdin,
            env=env,
            capture_output=True,
            text=True,
            timeout=900,
            check=False,
        )
        dt = time.perf_counter() - t
        if p.returncode != 0:
            raise RuntimeError(
                f"{name} download of {size} B failed: {p.stderr.strip()[-300:]}"
            )
        return dt

    def rate_mbit(self, name: str, size: int, netns: str | None) -> float:
        """Download rate without session setup: the extra time a large
        object takes over a 64 KiB one (best of two runs each)."""
        big = min(self.download_time(name, size, netns) for _ in range(2))
        tiny = min(self.download_time(name, TINY, netns) for _ in range(2))
        return (size - TINY) * 8 / max(big - tiny, 1e-6) / 1e6

    def rtt_specs(self, name: str) -> list[tuple[str, dict[str, Any]]]:
        e = self.e
        if name in HTTP_SERVICES:
            return [
                (
                    "http/1.1",
                    {
                        "kind": "http",
                        "url": self.rtt_url(name),
                        "version": "1.1",
                        "n": 30,
                    },
                ),
                (
                    "h2c",
                    {
                        "kind": "http",
                        "url": self.rtt_url(name),
                        "version": "h2c",
                        "n": 30,
                    },
                ),
            ]
        if name == "smb":
            return [
                (
                    "smb2-echo",
                    {
                        "kind": "smb",
                        "host": e["FSFAST_TEST_SMB_HOST"],
                        "port": int(e.get("FSFAST_TEST_SMB_PORT", "445")),
                        "n": 30,
                    },
                )
            ]
        return [
            (
                "sftp-stat",
                {
                    "kind": "sftp",
                    "host": e["FSFAST_TEST_SFTP_HOST"],
                    "port": int(e.get("FSFAST_TEST_SFTP_PORT", "22")),
                    "user": e["FSFAST_TEST_SFTP_USER"],
                    "password": e["FSFAST_TEST_SFTP_PASSWORD"],
                    "n": 30,
                },
            )
        ]


# ---------------------------------------------------------------------------
# checks


def check(
    kind: str,
    measured: float,
    expected: float | None,
    tol: float,
    assert_: bool = True,
    note: str = "",
) -> dict[str, Any]:
    """One result row; ``expected=None`` (no target) is never asserted."""
    if expected is None:
        assert_ = False
    err = (measured - expected) / expected if expected else None
    return {
        "check": kind,
        "measured": round(measured, 3),
        "expected": expected,
        "error_pct": None if err is None else round(err * 100, 1),
        "asserted": assert_,
        "ok": (err is not None and abs(err) <= tol) if assert_ else None,
        "note": note,
    }


def size_for(p: netem.Profile) -> int:
    """Bulk transfer size: about 3 s at the cap, 64 MiB without one."""
    if p.rate_mbit is None:
        return 64 * MiB
    return max(8 * MiB, int(p.rate_mbit * 1e6 / 8 * 3) // MiB * MiB)


def obj_size_for(p: netem.Profile) -> int:
    return 48 * MiB if (p.rate_mbit or 1e9) <= 200 else 384 * MiB


def validate_profile(
    cfg: netem.Config,
    p: netem.Profile,
    index: int,
    backend: str,
    server: PathServer,
    svcs: Services | None,
    direct: dict[str, Any],
    tol: float,
    tp: netem.Toxiproxy,
) -> dict[str, Any]:
    applied = netem.apply(cfg, p.name, index, backend, tp)
    s = netem.slot(cfg, index)
    tp.ensure_proxy(
        f"{s.proxy_prefix}validate",
        f"{s.host_ip}:{cfg.validate_port}",
        f"127.0.0.1:{server.port}",
        netem.toxics(p, applied.backend),
    )
    res: dict[str, Any] = {
        "profile": p.to_json(),
        "backend": applied.backend,
        "checks": [],
    }
    checks = res["checks"]
    down = size_for(p)
    up = size_for(netem.Profile("u", 0, p.up_mbit)) if p.up_mbit else 64 * MiB
    path = probe(
        {
            "kind": "tcp",
            "host": s.host_ip,
            "port": cfg.validate_port,
            "n": 50,
            "down": down,
            "up": up,
        },
        s.netns,
    )
    res["path"] = path
    log(
        f"  path: rtt {path['rtt_ms']:.2f} ms, down {path['down_mbit']:.0f} Mbit/s, up {path['up_mbit']:.0f} Mbit/s, connect {path['connect_ms']:.2f} ms"
    )
    if p.rtt_ms:
        checks.append(check("path.rtt_ms", path["rtt_ms"], p.rtt_ms, tol))
    for d, cap in (("down", p.rate_mbit), ("up", p.up_mbit)):
        if cap:
            checks.append(check(f"path.{d}_mbit", path[f"{d}_mbit"], cap, tol))
        else:
            checks.append(
                check(f"path.{d}_mbit", path[f"{d}_mbit"], None, tol, note="no cap")
            )

    res["services"] = {}
    for name in svcs.names if svcs else []:
        out: dict[str, Any] = {}
        res["services"][name] = out
        for label, spec in svcs.rtt_specs(name):
            base = direct.get(name, {}).get(label)
            if base is None:
                continue
            try:
                m = probe(dict(spec), s.netns)["rtt_ms"]
            except RuntimeError as ex:
                out[label] = {"error": str(ex)}
                checks.append(
                    {
                        "check": f"{name}.{label}.rtt_ms",
                        "asserted": True,
                        "ok": False,
                        "note": str(ex),
                    }
                )
                continue
            added = m - base
            out[label] = {
                "rtt_ms": round(m, 3),
                "direct_ms": round(base, 3),
                "added_ms": round(added, 3),
            }
            log(f"  {name} {label}: {m:.2f} ms (direct {base:.2f}, added {added:.2f})")
            if p.rtt_ms:
                checks.append(
                    check(f"{name}.{label}.added_rtt_ms", added, p.rtt_ms, tol)
                )
        size = obj_size_for(p)
        try:
            rate = svcs.rate_mbit(name, size, s.netns)
        except RuntimeError as ex:
            out["download"] = {"error": str(ex)}
            checks.append(
                {
                    "check": f"{name}.download_mbit",
                    "asserted": True,
                    "ok": False,
                    "note": str(ex),
                }
            )
            continue
        drate = direct.get(name, {}).get("download_mbit")
        out["download"] = {"mbit": round(rate, 1), "bytes": size, "direct_mbit": drate}
        log(
            f"  {name} download {size // MiB} MiB: {rate:.0f} Mbit/s (direct {drate:.0f})"
            if drate
            else f"  {name} download: {rate:.0f} Mbit/s"
        )
        if not p.rate_mbit:
            checks.append(
                check(f"{name}.download_mbit", rate, None, tol, note="no cap")
            )
        elif name not in HTTP_SERVICES:
            checks.append(
                check(
                    f"{name}.download_mbit",
                    rate,
                    p.rate_mbit,
                    tol,
                    False,
                    "reported only: the client's per-round-trip window limits it",
                )
            )
        elif drate is None or drate < p.rate_mbit * 1.15:
            checks.append(
                check(
                    f"{name}.download_mbit",
                    rate,
                    p.rate_mbit,
                    tol,
                    False,
                    f"service-limited: direct rate {drate:.0f} Mbit/s < 1.15 x cap"
                    if drate
                    else "no direct rate",
                )
            )
        else:
            checks.append(check(f"{name}.download_mbit", rate, p.rate_mbit, tol))
    tp.call("DELETE", f"/proxies/{s.proxy_prefix}validate")
    res["ok"] = all(c["ok"] is not False for c in checks if c["asserted"])
    return res


def _cell(v: Any, fmt: str = "g") -> str:
    return "-" if v is None else format(v, fmt)


def markdown(doc: dict[str, Any]) -> str:
    title = (
        f"Network profile validation {doc['created_at']} "
        f"(delay backend {doc['backend']}, tolerance ±{doc['tolerance'] * 100:.0f}%)"
    )
    lines = [
        title,
        "",
        "| profile | check | expected | measured | error | result |",
        "|---|---|---:|---:|---:|---|",
    ]
    for r in doc["profiles"]:
        for c in r["checks"]:
            if not c["asserted"]:
                res = "reported"
            else:
                res = "ok" if c["ok"] else "**FAIL**"
            if c.get("note"):
                res += f" ({c['note']})"
            err = f"{c['error_pct']:+.1f}%" if c.get("error_pct") is not None else ""
            lines.append(
                f"| {r['profile']['name']} | {c['check']} | {_cell(c.get('expected'))} "
                f"| {_cell(c.get('measured'), '.1f')} | {err} | {res} |"
            )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    if argv is None:
        argv = sys.argv[1:]
    if argv[:1] == ["_probe"]:
        print(json.dumps(run_probe(json.loads(argv[1]))))
        return 0
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("profiles", nargs="*", help="profiles to validate (default all)")
    ap.add_argument("--config", type=Path, default=netem.DEFAULT_CONFIG)
    ap.add_argument("--slot", type=int, default=0)
    ap.add_argument("--backend", default="auto", choices=["auto", "netem", "toxiproxy"])
    ap.add_argument(
        "--services",
        default=",".join(ALL_SERVICES),
        help="comma-separated services to check, or 'none'",
    )
    ap.add_argument("--tolerance", type=float, default=0.15)
    ap.add_argument(
        "--out", type=Path, help="directory for the JSON and Markdown results"
    )
    a = ap.parse_args(argv)

    cfg = netem.load_config(a.config)
    names = a.profiles or list(cfg.profiles)
    unknown = [n for n in names if n not in cfg.profiles]
    if unknown:
        ap.error(f"unknown profiles {unknown} (known: {', '.join(cfg.profiles)})")
    netem.preflight()
    tp = netem.Toxiproxy()
    tp.ensure_up()
    s = netem.slot(cfg, a.slot)
    previous = netem.read_state(s)
    services = (
        []
        if a.services == "none"
        else [x.strip() for x in a.services.split(",") if x.strip()]
    )
    bad = [x for x in services if x not in ALL_SERVICES]
    if bad:
        ap.error(f"unknown services {bad}")

    server = PathServer()
    svcs: Services | None = None
    doc: dict[str, Any] = {
        "created_at": _dt.datetime.now(_dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ"),
        "tolerance": a.tolerance,
        "machine": {
            "node": platform.node(),
            "kernel": platform.release(),
            "cpus": os.cpu_count(),
        },
        "direct": {},
        "profiles": [],
    }
    failed = False
    try:
        if services:
            sizes = sorted({obj_size_for(cfg.profiles[n]) for n in names})
            svcs = Services(services, sizes)
            for name in list(svcs.names):
                why = svcs.need(name)
                if why:
                    log(f"{name}: skipped ({why})")
                    svcs.names.remove(name)
                    continue
                log(f"{name}: creating test objects")
                svcs.setup(name)
            # Unshaped baselines from the host namespace.
            for name in svcs.names:
                d: dict[str, Any] = {}
                for label, spec in svcs.rtt_specs(name):
                    try:
                        d[label] = probe(dict(spec), None)["rtt_ms"]
                    except RuntimeError as ex:
                        # e.g. h2c on an HTTP/1.1-only emulator.
                        d[f"{label}_unavailable"] = str(ex)
                        log(f"{name} {label}: not available ({ex})")
                d["download_mbit"] = round(svcs.rate_mbit(name, max(sizes), None), 1)
                doc["direct"][name] = d
                log(f"{name} direct: {d}")
        for n in names:
            log(f"== {n}")
            r = validate_profile(
                cfg,
                cfg.profiles[n],
                a.slot,
                a.backend,
                server,
                svcs,
                doc["direct"],
                a.tolerance,
                tp,
            )
            doc["profiles"].append(r)
            doc["backend"] = r["backend"]
            failed |= not r["ok"]
    finally:
        if svcs is not None:
            svcs.teardown()
        server.shutdown()
        if previous and previous.get("profile", {}).get("name") in cfg.profiles:
            netem.apply(
                cfg,
                previous["profile"]["name"],
                a.slot,
                previous.get("backend", "auto"),
                tp,
            )
            log(f"restored profile {previous['profile']['name']}")
        else:
            netem.remove(cfg, a.slot, tp)
    doc.setdefault("backend", "n/a")
    md = markdown(doc)
    print(md)
    if a.out:
        a.out.mkdir(parents=True, exist_ok=True)
        stem = a.out / f"netem-validate-{doc['created_at']}"
        stem.with_suffix(".json").write_text(json.dumps(doc, indent=1) + "\n")
        stem.with_suffix(".md").write_text(md + "\n")
        log(f"wrote {stem}.json and {stem}.md")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
