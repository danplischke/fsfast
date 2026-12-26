#!/usr/bin/env python3
"""Apply and remove network emulation profiles for the benchmarks.

A profile (``bench/netem/profiles.toml``) adds a round-trip time and an
optional bandwidth cap between a benchmark client and the shared test
services, **without** touching the services or the host's ``lo``: other
engineers' traffic to the same services is unaffected.

Topology of slot N (default 0)::

    netns fsfast-netN                          host netns
    client -> 127.0.0.1:9000                   toxiproxy (docker, host net)
       | DNAT to 10.213.77.1:39000             listener 10.213.77.1:39000
       v                                          | latency toxics (delay)
    fsfnNn (10.213.77.2) ==== veth ==== fsfnNh (10.213.77.1)
       egress qdisc: upload rate        egress qdisc: download rate
                                                  v
                                       service on 127.0.0.1:9000

* The client runs inside the namespace (``netem.py exec``, or ``bench/run.py
  --net-profile``) and keeps using the addresses ``scripts/test-services.sh
  env`` prints: an iptables DNAT rule in the namespace sends
  ``127.0.0.1:<service port>`` over the veth to a toxiproxy forwarder, so
  URLs a server hands back (fake-gcs-server's resumable upload ``Location``)
  and SFTP host names keep working.
* **Rate**: a TBF qdisc on each veth end (download on the host end, upload
  on the namespace end). One qdisc per direction, so the cap is shared by
  every connection like a real bottleneck link.
* **Delay**: ``netem`` on both veth ends when the kernel has
  ``sch_netem`` (it also emulates TCP's handshake and window/BDP effects);
  otherwise toxiproxy ``latency`` toxics (rtt/2 per direction) on the
  forwarder. With toxiproxy the delay applies to every application-level
  round trip but not to the TCP handshake, and TCP itself sees a near-zero
  RTT (toxiproxy terminates it): see docs/BENCHMARKS.md for what that means.

Commands (root, ``ip``, ``tc``, ``iptables`` and toxiproxy needed; the
toxiproxy container is started with ``scripts/test-services.sh start proxy``
when its API is not up)::

    netem.py list
    netem.py apply rtt20-1g          # idempotent; switches profiles in place
    netem.py status
    netem.py exec rtt80-100m -- python bench/run.py --targets s3 ...
    netem.py remove                  # idempotent
    netem.py netns                   # prints the namespace name

Everything a slot creates is named ``fsfast-netN``/``fsfnN*`` (toxiproxy
proxies ``fsfast-netN-<service>``) and ``remove`` deletes all of it; deleting
the namespace also deletes both veth ends and their qdiscs.
"""

from __future__ import annotations

import argparse
import ipaddress
import json
import math
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

try:  # Python >= 3.11
    import tomllib
except ImportError:  # pragma: no cover - Python 3.10
    import tomli as tomllib  # type: ignore[no-redef]

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
DEFAULT_CONFIG = HERE / "profiles.toml"
TOXIPROXY_URL = os.environ.get("FSFAST_TOXIPROXY_URL", "http://127.0.0.1:8474")
STATE_DIR = Path(os.environ.get("FSFAST_TEST_STATE", "/tmp/fsfast-test")) / "netem"

#: Environment marker set for a process running inside a profile's namespace.
INNER_ENV = "FSFAST_NET_PROFILE"


def log(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# configuration


@dataclass(frozen=True)
class Profile:
    """One network emulation profile (see profiles.toml for the fields)."""

    name: str
    rtt_ms: float
    rate_mbit: float | None = None
    rate_up_mbit: float | None = None
    jitter_ms: float = 0.0
    queue_ms: float = 25.0
    description: str = ""

    @property
    def up_mbit(self) -> float | None:
        return self.rate_up_mbit if self.rate_up_mbit is not None else self.rate_mbit

    def to_json(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(frozen=True)
class Service:
    name: str
    upstream_port: int
    listen_port: int


@dataclass(frozen=True)
class Config:
    profiles: dict[str, Profile]
    services: list[Service]
    subnet_base: ipaddress.IPv4Address
    validate_port: int


PROFILE_KEYS = {
    "rtt_ms",
    "rate_mbit",
    "rate_up_mbit",
    "jitter_ms",
    "queue_ms",
    "description",
}


def load_config(path: Path = DEFAULT_CONFIG) -> Config:
    """Parse and check profiles.toml (unknown keys are errors)."""
    raw = tomllib.loads(path.read_text())
    profiles: dict[str, Profile] = {}
    for name, d in raw.get("profile", {}).items():
        unknown = set(d) - PROFILE_KEYS
        if unknown:
            raise ValueError(f"profile {name}: unknown keys {sorted(unknown)}")
        if "rtt_ms" not in d:
            raise ValueError(f"profile {name}: rtt_ms is required")
        p = Profile(name=name, **d)
        for k in ("rtt_ms", "jitter_ms", "queue_ms"):
            if getattr(p, k) < 0:
                raise ValueError(f"profile {name}: {k} must be >= 0")
        for k in ("rate_mbit", "rate_up_mbit"):
            v = getattr(p, k)
            if v is not None and v <= 0:
                raise ValueError(f"profile {name}: {k} must be > 0")
        profiles[name] = p
    # [upstream, listener], or [upstream, listener, count] for a range of
    # ports (FTP's passive ones), each a service of its own.
    services = []
    for name, ports in raw.get("services", {}).items():
        upstream, listen = int(ports[0]), int(ports[1])
        if len(ports) == 2:
            services.append(Service(name, upstream, listen))
            continue
        services += [
            Service(f"{name}-{i}", upstream + i, listen + i)
            for i in range(int(ports[2]))
        ]
    path_cfg = raw.get("path", {})
    return Config(
        profiles=profiles,
        services=services,
        subnet_base=ipaddress.IPv4Address(path_cfg.get("subnet_base", "10.213.77.0")),
        validate_port=int(path_cfg.get("validate_port", 39090)),
    )


@dataclass(frozen=True)
class Slot:
    """Names and addresses of one emulation slot (several can coexist)."""

    index: int
    base: ipaddress.IPv4Address

    @property
    def netns(self) -> str:
        return f"fsfast-net{self.index}"

    @property
    def host_if(self) -> str:
        return f"fsfn{self.index}h"

    @property
    def ns_if(self) -> str:
        return f"fsfn{self.index}n"

    @property
    def host_ip(self) -> str:
        return str(self.base + 4 * self.index + 1)

    @property
    def ns_ip(self) -> str:
        return str(self.base + 4 * self.index + 2)

    @property
    def proxy_prefix(self) -> str:
        return f"fsfast-net{self.index}-"

    @property
    def state_file(self) -> Path:
        return STATE_DIR / f"slot{self.index}.json"


def slot(cfg: Config, index: int = 0) -> Slot:
    if not 0 <= index < 64:
        raise ValueError("slot must be in 0..63")
    return Slot(index, cfg.subnet_base)


# ---------------------------------------------------------------------------
# command plans (pure; unit tested in test_netem.py)


def setup_cmds(s: Slot) -> list[list[str]]:
    """Create the namespace and the veth pair (on a clean slate)."""
    ns = ["ip", "-n", s.netns]
    return [
        ["ip", "netns", "add", s.netns],
        ["ip", "link", "add", s.host_if, "type", "veth", "peer", "name", s.ns_if],
        ["ip", "link", "set", s.ns_if, "netns", s.netns],
        ["ip", "addr", "add", f"{s.host_ip}/30", "dev", s.host_if],
        ["ip", "link", "set", s.host_if, "up"],
        [*ns, "addr", "add", f"{s.ns_ip}/30", "dev", s.ns_if],
        [*ns, "link", "set", s.ns_if, "up"],
        [*ns, "link", "set", "lo", "up"],
    ]


def nat_cmds(s: Slot, services: list[Service]) -> list[list[str]]:
    """Inside the namespace: 127.0.0.1:<service> -> host veth listener.

    ``route_localnet`` lets a packet addressed to 127.0.0.1 be re-routed
    after DNAT; SNAT gives it a source address the host side accepts.
    Flushing first makes the plan idempotent.
    """
    ipt = ["ip", "netns", "exec", s.netns, "iptables", "-w", "-t", "nat"]
    cmds = [
        [
            "ip",
            "netns",
            "exec",
            s.netns,
            "sysctl",
            "-q",
            "-w",
            "net.ipv4.conf.all.route_localnet=1",
        ],
        [*ipt, "-F", "OUTPUT"],
        [*ipt, "-F", "POSTROUTING"],
    ]
    for svc in services:
        cmds.append(
            [
                *ipt,
                "-A",
                "OUTPUT",
                "-d",
                "127.0.0.1/32",
                "-p",
                "tcp",
                "--dport",
                str(svc.upstream_port),
                "-j",
                "DNAT",
                "--to-destination",
                f"{s.host_ip}:{svc.listen_port}",
            ]
        )
    cmds.append(
        [
            *ipt,
            "-A",
            "POSTROUTING",
            "-s",
            "127.0.0.1/32",
            "-o",
            s.ns_if,
            "-j",
            "SNAT",
            "--to-source",
            s.ns_ip,
        ]
    )
    return cmds


def _bits(mbit: float) -> str:
    return f"{round(mbit * 1_000_000)}bit"


def tbf_burst(mbit: float) -> int:
    """TBF bucket size: at least two 64 KiB GSO packets and one 4 ms tick
    of tokens (the kernel needs burst >= rate / HZ; HZ may be 250)."""
    return max(128 * 1024, int(mbit * 1_000_000 / 8 / 250))


def netem_limit(p: Profile, mbit: float | None) -> int:
    """netem queue length in packets: room for the delayed bytes in flight
    plus the bottleneck queue, counted in MTU-sized packets (generous for
    GSO packets)."""
    if mbit is None:
        return 100_000
    bytes_s = mbit * 1_000_000 / 8
    return max(1000, math.ceil(bytes_s * (p.rtt_ms / 2 + p.queue_ms) / 1000 / 1500) * 2)


def qdisc_cmds(s: Slot, p: Profile, backend: str) -> list[list[str]]:
    """Root qdiscs for both veth ends. Every command is ``replace`` or a
    ``del`` whose failure is ignored, so re-applying is idempotent."""
    cmds: list[list[str]] = []
    for dev, mbit, prefix in (
        (s.host_if, p.rate_mbit, []),  # host egress = download
        (s.ns_if, p.up_mbit, ["ip", "netns", "exec", s.netns]),  # upload
    ):
        tc = [*prefix, "tc", "qdisc"]
        if backend == "netem" and (p.rtt_ms > 0 or mbit is not None):
            cmd = [*tc, "replace", "dev", dev, "root", "netem"]
            cmd += ["delay", f"{p.rtt_ms / 2:g}ms"]
            if p.jitter_ms:
                cmd += [f"{p.jitter_ms:g}ms"]
            if mbit is not None:
                cmd += ["rate", _bits(mbit)]
            cmd += ["limit", str(netem_limit(p, mbit))]
            cmds.append(cmd)
        elif mbit is not None:
            cmds.append(
                [
                    *tc,
                    "replace",
                    "dev",
                    dev,
                    "root",
                    "tbf",
                    "rate",
                    _bits(mbit),
                    "burst",
                    str(tbf_burst(mbit)),
                    "latency",
                    f"{p.queue_ms:g}ms",
                ]
            )
        else:
            cmds.append([*tc, "del", "dev", dev, "root"])
    return cmds


def toxics(p: Profile, backend: str) -> list[dict[str, Any]]:
    """toxiproxy toxics of a profile's forwarders (none under netem)."""
    if backend != "toxiproxy" or p.rtt_ms == 0:
        return []
    half = p.rtt_ms / 2
    if half != int(half) or (p.jitter_ms and p.jitter_ms != int(p.jitter_ms)):
        raise ValueError(
            f"profile {p.name}: the toxiproxy backend needs an even integer rtt_ms "
            "and an integer jitter_ms (its latency toxic takes whole milliseconds)"
        )
    return [
        {
            "name": f"netem-latency-{stream}",
            "type": "latency",
            "stream": stream,
            "toxicity": 1.0,
            "attributes": {"latency": int(half), "jitter": int(p.jitter_ms)},
        }
        for stream in ("upstream", "downstream")
    ]


# ---------------------------------------------------------------------------
# system access


def run(cmd: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    p = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if check and p.returncode != 0:
        raise RuntimeError(
            f"command failed ({p.returncode}): {' '.join(cmd)}\n{p.stderr.strip()}"
        )
    return p


def preflight() -> None:
    """Fail early with an actionable message."""
    if os.geteuid() != 0:
        raise SystemExit("netem: needs root (network namespaces, tc, iptables)")
    missing = [t for t in ("ip", "tc", "iptables") if not shutil.which(t)]
    if missing:
        raise SystemExit(
            f"netem: missing {', '.join(missing)} (apt-get install -y iproute2 iptables)"
        )


def netns_exists(s: Slot) -> bool:
    return s.netns in run(["ip", "netns", "list"], check=False).stdout.split()


def link_exists(dev: str) -> bool:
    return run(["ip", "link", "show", dev], check=False).returncode == 0


def probe_cmds(s: Slot) -> tuple[list[list[str]], list[str], list[str]]:
    """(setup, probe, cleanup) commands of the sch_netem probe.

    The probe runs on a throwaway veth pair inside the slot's namespace, never
    on the slot's own veth: once a profile is applied, that veth's root qdisc
    is occupied and ``tc qdisc add ... root`` fails with "NLM_F_REPLACE needed
    to override" whether or not the kernel has sch_netem, so re-applying (a
    profile switch in place, validate.py's sweep, its restore step) would
    misreport netem as missing and silently fall back to toxiproxy.
    """
    a, b = f"fsfn{s.index}pa", f"fsfn{s.index}pb"
    ns = ["ip", "-n", s.netns]
    cleanup = [*ns, "link", "del", a]
    setup = [cleanup, [*ns, "link", "add", a, "type", "veth", "peer", "name", b]]
    probe = [*exec_prefix(s.netns), "tc", "qdisc", "add", "dev", a, "root", "netem"]
    return setup, probe, cleanup


def netem_supported(s: Slot) -> bool:
    """Probe for sch_netem (see ``probe_cmds``); the slot is left unchanged."""
    setup, probe, cleanup = probe_cmds(s)
    run(setup[0], check=False)  # leftover of an interrupted probe
    if run(setup[1], check=False).returncode != 0:
        return False
    try:
        return run(probe, check=False).returncode == 0
    finally:
        run(cleanup, check=False)


class Toxiproxy:
    """Minimal toxiproxy REST client (stdlib only, never via HTTP(S)_PROXY)."""

    def __init__(self, url: str = TOXIPROXY_URL) -> None:
        self.url = url.rstrip("/")
        self._open = urllib.request.build_opener(urllib.request.ProxyHandler({})).open

    def call(self, method: str, path: str, body: Any = None) -> Any:
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method)
        req.add_header("Content-Type", "application/json")
        try:
            with self._open(req, timeout=10) as r:
                text = r.read().decode()
        except urllib.error.HTTPError as e:
            if e.code == 404 and method in ("GET", "DELETE"):
                return None
            raise RuntimeError(
                f"toxiproxy {method} {path}: {e.code} {e.read().decode().strip()}"
            ) from e
        return json.loads(text) if text.strip() else None

    def up(self) -> bool:
        try:
            self.call("GET", "/version")
            return True
        except (OSError, RuntimeError):
            return False

    def ensure_up(self) -> None:
        if self.up():
            return
        if self.url != "http://127.0.0.1:8474":
            raise SystemExit(f"netem: toxiproxy API {self.url} is not reachable")
        log("netem: starting toxiproxy (scripts/test-services.sh start proxy)")
        run([str(ROOT / "scripts" / "test-services.sh"), "start", "proxy"])
        for _ in range(30):
            if self.up():
                return
            time.sleep(1)
        raise SystemExit("netem: toxiproxy did not come up")

    def proxies(self) -> dict[str, Any]:
        return self.call("GET", "/proxies") or {}

    def ensure_proxy(
        self, name: str, listen: str, upstream: str, wanted: list[dict[str, Any]]
    ) -> None:
        """Create or fix proxy ``name`` and set exactly the ``wanted`` toxics."""
        cur = self.call("GET", f"/proxies/{name}")
        if cur and (cur.get("listen") != listen or cur.get("upstream") != upstream):
            self.call("DELETE", f"/proxies/{name}")
            cur = None
        if cur is None:
            cur = self.call(
                "POST",
                "/proxies",
                {"name": name, "listen": listen, "upstream": upstream, "enabled": True},
            )
        elif not cur.get("enabled", True):
            self.call("POST", f"/proxies/{name}", {"enabled": True})
        want = {t["name"]: t for t in wanted}
        kept: dict[str, Any] = {}
        for t in list(cur.get("toxics") or []):
            w = want.get(t["name"])
            if (
                w is None
                or t.get("type") != w["type"]
                or t.get("stream") != w["stream"]
            ):
                self.call("DELETE", f"/proxies/{name}/toxics/{t['name']}")
            else:
                kept[t["name"]] = t
        for tname, w in want.items():
            t = kept.get(tname)
            if t is None:
                self.call("POST", f"/proxies/{name}/toxics", w)
            elif t.get("attributes") != w["attributes"] or t.get("toxicity") != w.get(
                "toxicity", 1.0
            ):
                self.call("POST", f"/proxies/{name}/toxics/{tname}", w)

    def delete_prefix(self, prefix: str) -> list[str]:
        gone = [n for n in self.proxies() if n.startswith(prefix)]
        for n in gone:
            self.call("DELETE", f"/proxies/{n}")
        return gone


# ---------------------------------------------------------------------------
# apply / remove / status


@dataclass
class Applied:
    """What ``apply`` set up (also the slot's state file)."""

    slot: int
    netns: str
    backend: str
    profile: dict[str, Any]
    host_ip: str
    ns_ip: str
    services: dict[str, list[int]] = field(default_factory=dict)
    applied_at: str = ""

    def to_json(self) -> dict[str, Any]:
        return asdict(self)


def read_state(s: Slot) -> dict[str, Any] | None:
    try:
        return json.loads(s.state_file.read_text())
    except (OSError, ValueError):
        return None


def apply(
    cfg: Config,
    name: str,
    index: int = 0,
    backend: str = "auto",
    tp: Toxiproxy | None = None,
) -> Applied:
    """Apply profile ``name`` to slot ``index`` (idempotent).

    Re-applying the same or another profile reconfigures the existing
    namespace in place (qdiscs replaced, toxics updated), so a sweep can
    switch profiles without tearing the path down.
    """
    if name not in cfg.profiles:
        raise SystemExit(
            f"netem: unknown profile {name!r} (known: {', '.join(cfg.profiles)})"
        )
    if backend not in ("auto", "netem", "toxiproxy"):
        raise SystemExit("netem: --backend must be auto, netem or toxiproxy")
    preflight()
    p = cfg.profiles[name]
    s = slot(cfg, index)
    tp = tp or Toxiproxy()
    tp.ensure_up()
    if not (netns_exists(s) and link_exists(s.host_if)):
        # Half-built leftovers (a crash mid-apply): start from scratch.
        run(["ip", "netns", "del", s.netns], check=False)
        run(["ip", "link", "del", s.host_if], check=False)
        for cmd in setup_cmds(s):
            run(cmd)
    for cmd in nat_cmds(s, cfg.services):
        run(cmd)
    if backend == "auto":
        backend = "netem" if netem_supported(s) else "toxiproxy"
    elif backend == "netem" and not netem_supported(s):
        raise SystemExit(
            "netem: this kernel has no sch_netem (use --backend toxiproxy)"
        )
    wanted = toxics(p, backend)
    for svc in cfg.services:
        tp.ensure_proxy(
            s.proxy_prefix + svc.name,
            f"{s.host_ip}:{svc.listen_port}",
            f"127.0.0.1:{svc.upstream_port}",
            wanted,
        )
    for cmd in qdisc_cmds(s, p, backend):
        run(cmd, check="del" not in cmd)
    applied = Applied(
        slot=index,
        netns=s.netns,
        backend=backend,
        profile=p.to_json(),
        host_ip=s.host_ip,
        ns_ip=s.ns_ip,
        services={v.name: [v.upstream_port, v.listen_port] for v in cfg.services},
        applied_at=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    )
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    s.state_file.write_text(json.dumps(applied.to_json(), indent=1) + "\n")
    return applied


def remove(cfg: Config, index: int = 0, tp: Toxiproxy | None = None) -> None:
    """Remove everything slot ``index`` created (idempotent)."""
    preflight()
    s = slot(cfg, index)
    tp = tp or Toxiproxy()
    if tp.up():
        # Before the namespace: a listener must not outlive its address.
        tp.delete_prefix(s.proxy_prefix)
    run(["ip", "netns", "del", s.netns], check=False)
    run(["ip", "link", "del", s.host_if], check=False)
    s.state_file.unlink(missing_ok=True)


def status(cfg: Config, index: int = 0) -> dict[str, Any]:
    s = slot(cfg, index)
    out: dict[str, Any] = {"slot": index, "netns": s.netns, "state": read_state(s)}
    out["netns_present"] = netns_exists(s)
    if out["netns_present"]:
        out["qdisc_download"] = run(
            ["tc", "qdisc", "show", "dev", s.host_if], check=False
        ).stdout.strip()
        out["qdisc_upload"] = run(
            ["ip", "netns", "exec", s.netns, "tc", "qdisc", "show", "dev", s.ns_if],
            check=False,
        ).stdout.strip()
    tp = Toxiproxy()
    if tp.up():
        out["proxies"] = {
            n: {
                "listen": v.get("listen"),
                "upstream": v.get("upstream"),
                "toxics": [
                    f"{t['type']}/{t['stream']} {t.get('attributes')}"
                    for t in v.get("toxics") or []
                ],
            }
            for n, v in tp.proxies().items()
            if n.startswith(s.proxy_prefix)
        }
    else:
        out["proxies"] = "toxiproxy not reachable"
    return out


def exec_prefix(netns: str) -> list[str]:
    return ["ip", "netns", "exec", netns]


def inner_env(applied: Applied, env: dict[str, str] | None = None) -> dict[str, str]:
    """Environment for a process in the namespace: marks it with the
    profile and keeps local addresses off any HTTP(S) proxy."""
    e = dict(os.environ if env is None else env)
    e[INNER_ENV] = json.dumps(applied.to_json(), separators=(",", ":"))
    for k in ("NO_PROXY", "no_proxy"):
        parts = [x for x in e.get(k, "").split(",") if x]
        for host in ("127.0.0.1", "localhost"):
            if host not in parts:
                parts.append(host)
        e[k] = ",".join(parts)
    return e


def current_profile() -> dict[str, Any] | None:
    """The profile this process runs under (set by ``exec``/run.py), if any."""
    raw = os.environ.get(INNER_ENV)
    return json.loads(raw) if raw else None


# ---------------------------------------------------------------------------
# CLI


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    ap.add_argument("--slot", type=int, default=0, help="emulation slot (default 0)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list", help="list the profiles")
    pa = sub.add_parser("apply", help="apply a profile (idempotent)")
    pa.add_argument("profile")
    pa.add_argument("--backend", default="auto", choices=["auto", "netem", "toxiproxy"])
    sub.add_parser("remove", help="remove the slot's emulation (idempotent)")
    sub.add_parser("status", help="show what the slot has applied")
    sub.add_parser("netns", help="print the slot's namespace name")
    pe = sub.add_parser(
        "exec", help="apply a profile, run a command in its namespace, remove it"
    )
    pe.add_argument("profile")
    pe.add_argument("--backend", default="auto", choices=["auto", "netem", "toxiproxy"])
    pe.add_argument(
        "--keep", action="store_true", help="leave the profile applied afterwards"
    )
    pe.add_argument("command", nargs=argparse.REMAINDER)
    a = ap.parse_args(argv)
    cfg = load_config(a.config)

    if a.cmd == "list":
        for p in cfg.profiles.values():
            rate = f"{p.rate_mbit:g} Mbit/s" if p.rate_mbit else "no cap"
            up = (
                f" (up {p.rate_up_mbit:g} Mbit/s)"
                if p.rate_up_mbit is not None and p.rate_up_mbit != p.rate_mbit
                else ""
            )
            print(f"{p.name:14} rtt {p.rtt_ms:g} ms, {rate}{up}  {p.description}")
        return 0
    if a.cmd == "netns":
        print(slot(cfg, a.slot).netns)
        return 0
    if a.cmd == "status":
        print(json.dumps(status(cfg, a.slot), indent=1))
        return 0
    if a.cmd == "remove":
        remove(cfg, a.slot)
        log(f"netem: slot {a.slot} removed")
        return 0
    if a.cmd == "apply":
        ap_ = apply(cfg, a.profile, a.slot, a.backend)
        log(
            f"netem: {a.profile} applied to {ap_.netns} (delay backend {ap_.backend}); "
            f"run clients with: ip netns exec {ap_.netns} <cmd>"
        )
        return 0
    # exec
    cmd = a.command[1:] if a.command[:1] == ["--"] else a.command
    if not cmd:
        ap.error("exec needs a command after --")
    applied = apply(cfg, a.profile, a.slot, a.backend)
    try:
        return subprocess.call(
            [*exec_prefix(applied.netns), *cmd], env=inner_env(applied)
        )
    finally:
        if not a.keep:
            remove(cfg, a.slot)


if __name__ == "__main__":
    sys.exit(main())
