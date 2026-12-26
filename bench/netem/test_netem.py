"""Tests of the network emulation tooling that need no root, services or
toxiproxy (``.venv/bin/python -m pytest bench/netem/test_netem.py``).

The live checks are ``bench/netem/validate.py`` (root, services).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import netem
import validate


def cfg() -> netem.Config:
    return netem.load_config()


def test_profiles_file_has_the_required_grid() -> None:
    c = cfg()
    grid = {(p.rtt_ms, p.rate_mbit) for p in c.profiles.values()}
    for rtt in (20, 80):
        for rate in (None, 100, 1000):
            assert (rtt, rate) in grid
    assert {s.name for s in c.services} == {
        "s3",
        "smb",
        "sftp",
        "gcs",
        "azure",
        "http",
        "http-tls",
        "gcs-tls",
        "azure-tls",
        "ftp",
        "ftp-list",
        *(f"ftp-passive-{i}" for i in range(20)),
        *(f"ftp-list-passive-{i}" for i in range(20)),
    }
    # Every listener differs from every upstream port: docker publishes
    # the upstream ports on 0.0.0.0, so the same port would collide.
    listens = [s.listen_port for s in c.services]
    assert len(set(listens)) == len(listens)
    assert not set(listens) & {s.upstream_port for s in c.services}
    assert c.validate_port not in listens


def test_a_service_of_several_ports(tmp_path: Path) -> None:
    """FTP's passive ports: ``[upstream, listener, count]``."""
    f = tmp_path / "p.toml"
    f.write_text("[services]\nx = [21100, 31100, 3]\n")
    assert [
        (s.name, s.upstream_port, s.listen_port) for s in netem.load_config(f).services
    ] == [("x-0", 21100, 31100), ("x-1", 21101, 31101), ("x-2", 21102, 31102)]


def test_load_config_rejects_bad_profiles(tmp_path: Path) -> None:
    f = tmp_path / "p.toml"
    f.write_text("[profile.x]\nrtt_ms = 20\nrate = 5\n")
    with pytest.raises(ValueError, match="unknown keys"):
        netem.load_config(f)
    f.write_text("[profile.x]\nrate_mbit = 5\n")
    with pytest.raises(ValueError, match="rtt_ms is required"):
        netem.load_config(f)
    f.write_text("[profile.x]\nrtt_ms = 20\nrate_mbit = 0\n")
    with pytest.raises(ValueError, match="must be > 0"):
        netem.load_config(f)


def test_slot_names_and_addresses() -> None:
    c = cfg()
    s0, s3 = netem.slot(c, 0), netem.slot(c, 3)
    assert (s0.netns, s0.host_if, s0.ns_if) == ("fsfast-net0", "fsfn0h", "fsfn0n")
    assert (s0.host_ip, s0.ns_ip) == ("10.213.77.1", "10.213.77.2")
    assert (s3.host_ip, s3.ns_ip) == ("10.213.77.13", "10.213.77.14")
    assert len(s3.host_if) <= 15  # IFNAMSIZ
    with pytest.raises(ValueError):
        netem.slot(c, 64)


def test_nat_plan_maps_every_service_and_is_idempotent() -> None:
    c = cfg()
    s = netem.slot(c, 0)
    cmds = netem.nat_cmds(s, c.services)
    flat = [" ".join(x) for x in cmds]
    # Flushes come before any rule, so re-applying does not duplicate.
    first_rule = next(i for i, x in enumerate(flat) if " -A " in x)
    assert all(" -F " not in x for x in flat[first_rule:])
    assert sum(" -F " in x for x in flat) == 2
    for svc in c.services:
        assert any(
            f"--dport {svc.upstream_port} " in x
            and x.endswith(f"{s.host_ip}:{svc.listen_port}")
            for x in flat
        )
    assert flat[-1].endswith(f"SNAT --to-source {s.ns_ip}")
    assert all(x.startswith(f"ip netns exec {s.netns} ") for x in flat)


def test_qdisc_plan_toxiproxy_backend() -> None:
    c = cfg()
    s = netem.slot(c, 0)
    p = c.profiles["rtt20-100m"]
    down, up = netem.qdisc_cmds(s, p, "toxiproxy")
    assert down == [
        "tc",
        "qdisc",
        "replace",
        "dev",
        "fsfn0h",
        "root",
        "tbf",
        "rate",
        "100000000bit",
        "burst",
        str(128 * 1024),
        "latency",
        "25ms",
    ]
    assert up[:4] == ["ip", "netns", "exec", "fsfast-net0"]
    assert "fsfn0n" in up and "100000000bit" in up
    # No cap: the qdisc is deleted (failure ignored by apply).
    down, up = netem.qdisc_cmds(s, c.profiles["rtt80"], "toxiproxy")
    assert down == ["tc", "qdisc", "del", "dev", "fsfn0h", "root"]
    assert up[-4:] == ["del", "dev", "fsfn0n", "root"]


def test_qdisc_plan_asymmetric_and_netem_backend() -> None:
    c = cfg()
    s = netem.slot(c, 0)
    p = netem.Profile("a", rtt_ms=30, rate_mbit=1000, rate_up_mbit=50, jitter_ms=2)
    down, up = netem.qdisc_cmds(s, p, "netem")
    assert down[:7] == ["tc", "qdisc", "replace", "dev", "fsfn0h", "root", "netem"]
    assert down[7:12] == ["delay", "15ms", "2ms", "rate", "1000000000bit"]
    assert "50000000bit" in up
    # 1 Gbit/s TBF burst covers one 4 ms tick.
    assert netem.tbf_burst(1000) == 500_000
    assert netem.netem_limit(p, None) == 100_000
    assert netem.netem_limit(p, 1000) > 1000


def test_toxics() -> None:
    c = cfg()
    t = netem.toxics(c.profiles["rtt80-1g"], "toxiproxy")
    assert [(x["stream"], x["attributes"]["latency"]) for x in t] == [
        ("upstream", 40),
        ("downstream", 40),
    ]
    assert netem.toxics(c.profiles["rtt80-1g"], "netem") == []
    with pytest.raises(ValueError, match="even integer"):
        netem.toxics(netem.Profile("odd", rtt_ms=5), "toxiproxy")


class FakeToxiproxy(netem.Toxiproxy):
    """In-memory toxiproxy API (just what ensure_proxy/delete_prefix use)."""

    def __init__(self) -> None:
        self.state: dict[str, dict[str, Any]] = {}
        self.log: list[tuple[str, str]] = []

    def call(self, method: str, path: str, body: Any = None) -> Any:
        self.log.append((method, path))
        parts = path.strip("/").split("/")
        if parts == ["proxies"]:
            if method == "GET":
                return self.state
            self.state[body["name"]] = dict(body, toxics=[])
            return self.state[body["name"]]
        name = parts[1]
        if len(parts) == 2:
            if method == "GET":
                return self.state.get(name)
            if method == "DELETE":
                return self.state.pop(name, None)
            self.state[name].update(body)
            return self.state[name]
        toxics = self.state[name]["toxics"]
        if len(parts) == 3:  # POST /proxies/x/toxics
            toxics.append(dict(body))
            return body
        tname = parts[3]
        if method == "DELETE":
            toxics[:] = [t for t in toxics if t["name"] != tname]
            return None
        for t in toxics:
            if t["name"] == tname:
                t.update(body)
        return body


def test_ensure_proxy_converges_and_is_idempotent() -> None:
    c = cfg()
    tp = FakeToxiproxy()
    lat20 = netem.toxics(c.profiles["rtt20"], "toxiproxy")
    tp.ensure_proxy("fsfast-net0-s3", "10.213.77.1:39000", "127.0.0.1:9000", lat20)
    assert [
        t["attributes"]["latency"] for t in tp.state["fsfast-net0-s3"]["toxics"]
    ] == [10, 10]
    # Same again: reads only.
    tp.log.clear()
    tp.ensure_proxy("fsfast-net0-s3", "10.213.77.1:39000", "127.0.0.1:9000", lat20)
    assert all(m == "GET" for m, _ in tp.log)
    # Another profile: toxics updated in place.
    lat80 = netem.toxics(c.profiles["rtt80"], "toxiproxy")
    tp.ensure_proxy("fsfast-net0-s3", "10.213.77.1:39000", "127.0.0.1:9000", lat80)
    assert [
        t["attributes"]["latency"] for t in tp.state["fsfast-net0-s3"]["toxics"]
    ] == [40, 40]
    # netem backend: no toxics left; foreign toxics are removed too.
    tp.state["fsfast-net0-s3"]["toxics"].append(
        {"name": "x", "type": "slicer", "stream": "downstream", "attributes": {}}
    )
    tp.ensure_proxy("fsfast-net0-s3", "10.213.77.1:39000", "127.0.0.1:9000", [])
    assert tp.state["fsfast-net0-s3"]["toxics"] == []
    # A changed listener recreates the proxy.
    tp.ensure_proxy("fsfast-net0-s3", "10.213.77.1:39001", "127.0.0.1:9000", lat20)
    assert tp.state["fsfast-net0-s3"]["listen"] == "10.213.77.1:39001"
    # delete_prefix leaves other proxies (the chaos tier's) alone.
    tp.state["fsfast-s3"] = {"name": "fsfast-s3", "toxics": []}
    assert tp.delete_prefix("fsfast-net0-") == ["fsfast-net0-s3"]
    assert list(tp.state) == ["fsfast-s3"]


def test_inner_env_marks_profile_and_keeps_loopback_off_proxies() -> None:
    c = cfg()
    a = netem.Applied(
        0, "fsfast-net0", "toxiproxy", c.profiles["rtt20"].to_json(), "a", "b"
    )
    e = netem.inner_env(a, {"NO_PROXY": "example.com", "HTTPS_PROXY": "http://p:1"})
    assert e["NO_PROXY"] == "example.com,127.0.0.1,localhost"
    assert e["no_proxy"] == "127.0.0.1,localhost"
    assert netem.INNER_ENV in e


def test_path_server_and_probe() -> None:
    srv = validate.PathServer()
    try:
        r = validate.probe_tcp("127.0.0.1", srv.port, 10, 4 << 20, 4 << 20)
    finally:
        srv.shutdown()
    assert r["rtt_ms"] < 50
    assert r["down_bytes"] == r["up_bytes"] == 4 << 20
    assert r["down_mbit"] > 0 and r["up_mbit"] > 0


def test_check_and_markdown() -> None:
    ok = validate.check("x", 21.0, 20, 0.15)
    bad = validate.check("y", 24.0, 20, 0.15)
    info = validate.check("z", 5.0, None, 0.15, note="no cap")
    assert ok["ok"] is True and ok["error_pct"] == 5.0
    assert bad["ok"] is False
    assert info["asserted"] is False and info["ok"] is None
    doc = {
        "created_at": "T",
        "backend": "toxiproxy",
        "tolerance": 0.15,
        "profiles": [{"profile": {"name": "p"}, "checks": [ok, bad, info]}],
    }
    md = validate.markdown(doc)
    assert "| p | x | 20 | 21.0 | +5.0% | ok |" in md
    assert "**FAIL**" in md and "reported (no cap)" in md


def test_size_choices() -> None:
    c = cfg()
    assert validate.size_for(c.profiles["rtt20-100m"]) == 35 * (1 << 20)
    assert validate.size_for(c.profiles["rtt20"]) == 64 * (1 << 20)
    assert validate.obj_size_for(c.profiles["rtt20-100m"]) == 48 * (1 << 20)
    assert validate.obj_size_for(c.profiles["rtt20-1g"]) == 384 * (1 << 20)


def test_run_py_rejects_unshaped_targets(monkeypatch: pytest.MonkeyPatch) -> None:
    import run

    monkeypatch.delenv(netem.INNER_ENV, raising=False)
    with pytest.raises(SystemExit, match="shapes only"):
        run.main(["--targets", "local", "--net-profile", "rtt20"])


def test_netem_probe_never_touches_the_slot_veth(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A kernel with sch_netem whose slot veth already carries a profile's
    root qdisc (re-apply / profile switch): the probe must still say yes.
    The fake kernel refuses ``tc qdisc add ... root`` on an occupied root,
    like the real one ("NLM_F_REPLACE needed to override")."""
    s = netem.slot(cfg(), 0)
    occupied = {s.host_if, s.ns_if}
    links: set[str] = set()
    calls: list[list[str]] = []

    class P:
        def __init__(self, rc: int) -> None:
            self.returncode, self.stdout, self.stderr = rc, "", ""

    def fake_run(cmd: list[str], check: bool = True) -> P:
        calls.append(cmd)
        if "qdisc" in cmd and "add" in cmd:
            dev = cmd[cmd.index("dev") + 1]
            return P(2 if dev in occupied or dev not in links else 0)
        if cmd[-3:-1] == ["type", "veth"] or "veth" in cmd:
            links.add(cmd[cmd.index("add") + 1])
            return P(0)
        if "del" in cmd and "link" in cmd:
            dev = cmd[-1]
            rc = 0 if dev in links else 1
            links.discard(dev)
            return P(rc)
        return P(0)

    monkeypatch.setattr(netem, "run", fake_run)
    assert netem.netem_supported(s) is True
    assert not links, "probe link left behind"
    assert all(s.host_if not in c and s.ns_if not in c for c in calls)


def _bench_doc(path: Path, mbs: float, net: str | None) -> Path:
    meta: dict[str, Any] = {}
    if net:
        meta["net_profile"] = {"profile": {"name": net}, "backend": "toxiproxy"}
    run = {
        "target": "s3",
        "impl": "fsfast",
        "results": [{"workload": "W1", "name": "read", "mb_per_s": {"best": mbs}}],
    }
    path.write_text(json.dumps({"meta": meta, "runs": [run]}))
    return path


def test_compare_never_mixes_network_profiles(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """compare.py's trailing median must only use documents measured under
    the same network profile (or all on loopback)."""
    import compare

    hist = tmp_path / "hist"
    hist.mkdir()
    # Loopback history is 10x faster than a shaped run: mixing them would
    # flag a bogus regression.
    _bench_doc(hist / "a.json", 1000.0, None)
    _bench_doc(hist / "b.json", 100.0, "rtt20-100m")
    cur = _bench_doc(tmp_path / "cur.json", 99.0, "rtt20-100m")
    assert compare.main([str(cur), "--history", str(hist)]) == 0
    assert "ignoring" in capsys.readouterr().err
    # A loopback document is compared only with loopback history.
    cur2 = _bench_doc(tmp_path / "cur2.json", 990.0, None)
    assert compare.main([str(cur2), "--history", str(hist)]) == 0
    # An explicit baseline from another profile is an error, not a pass.
    assert compare.main([str(cur), "--baseline", str(hist / "a.json")]) == 2
    # Same profile still detects a real regression.
    assert compare.main([str(cur), "--baseline", str(hist / "b.json")]) == 0
    slow = _bench_doc(tmp_path / "slow.json", 50.0, "rtt20-100m")
    assert compare.main([str(slow), "--baseline", str(hist / "b.json")]) == 1
