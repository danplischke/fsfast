"""A/B of two fsfast builds: HTTP small-file cat through a netem profile.

usage (root, services env loaded): driver.py PROFILE BEFORE_DIR AFTER_DIR BLOCKS N [SLOT]
BEFORE_DIR/AFTER_DIR each hold an ``fsfast`` package (python/fsfast plus a
release ``_core.abi3.so``); each client process imports one of them.
Each block runs before,after,after,before (one fresh-instance iteration
each, after one untimed pad iteration per process). Prints per-iteration
JSON and a summary (median files/s, paired ratios).
"""
import hashlib, json, os, statistics, subprocess, sys, time
from pathlib import Path
HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(ROOT / "bench" / "netem"))
import netem
import tempfile

prof, blocks, n = sys.argv[1], int(sys.argv[4]), int(sys.argv[5])
before, after = str(Path(sys.argv[2]).resolve()), str(Path(sys.argv[3]).resolve())
slot = int(sys.argv[6]) if len(sys.argv) > 6 else 3
PORT = 18090
# bench/netem/profiles.toml plus this server as one more proxied service
# (127.0.0.1:18090 inside the namespace -> toxiproxy -> host 127.0.0.1:18090).
_toml = (ROOT / "bench/netem/profiles.toml").read_text().replace(
    "azure = [10000, 40000]", "azure = [10000, 40000]\nhttp = [18090, 48090]"
)
with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as _f:
    _f.write(_toml)
cfg = netem.load_config(Path(_f.name))
srv = subprocess.Popen([sys.executable, str(HERE / "server.py"), str(PORT)])
time.sleep(0.5)
applied = netem.apply(cfg, prof, slot)
print(f"applied {prof} slot {slot} backend {applied.backend}", flush=True)
env0 = netem.inner_env(applied, dict(os.environ))
py = str(ROOT / ".venv/bin/python")

def run(build, iters):
    env = dict(env0)
    env["PYTHONPATH"] = {"before": before, "after": after}[build]
    out = subprocess.run([*netem.exec_prefix(applied.netns), py, str(HERE / "client.py"), str(PORT), str(n), str(iters)],
                         env=env, capture_output=True, text=True, cwd="/")
    if out.returncode:
        print(out.stderr, flush=True); raise SystemExit(1)
    CORES[build] = out.stderr.strip().splitlines()[0]
    return [json.loads(l) for l in out.stdout.splitlines()]

CORES = {}
res = {"before": [], "after": []}
pairs = []
try:
    for b in range(blocks):
        blk = {}
        for build in ("before", "after", "after", "before"):
            r = run(build, 2)[-1]   # first iteration of a process is the pad
            res[build].append(r)
            blk.setdefault(build, []).append(r["fps"])
            print(json.dumps({"block": b, "build": build, **r}), flush=True)
        pairs.append(statistics.mean(blk["after"]) / statistics.mean(blk["before"]))
finally:
    netem.remove(cfg, slot)
    srv.kill()
summ = {
    "profile": prof, "n": n, "blocks": blocks,
    "before_median_fps": statistics.median(r["fps"] for r in res["before"]),
    "after_median_fps": statistics.median(r["fps"] for r in res["after"]),
    "ratio_median": statistics.median(pairs), "ratio_min": min(pairs), "ratio_max": max(pairs),
    "pairs": pairs, "cores": CORES,
    "before_limits": [r["limit"] for r in res["before"]][:3],
    "after_limits": [r["limit"] for r in res["after"]][:3],
}
print("SUMMARY " + json.dumps(summ), flush=True)
