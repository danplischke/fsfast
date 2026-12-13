#!/usr/bin/env python3
"""Paired before/after sweep of two builds for HTTPFileSystem (``http``).

``bench/results/small-file/ab_sweep.py`` (two sweep workers, one per build,
``default``/``default-aa`` on the before build, ``build=after`` on the
after build) plus what ``bench/sweep.py`` lacks for the ``http`` target:

* a server: ``http_server.py`` (static files, single-range GETs) on
  127.0.0.1:18090 of the host, serving ``FSFAST_HTTP_DOCROOT``
  (default ``/dev/shm/fsfast-slowstart-http``);
* the server as one more toxiproxy service of the netem slot
  (``http = [18090, 48090]``, as ``small-file/slow-start/driver.py``), so
  the profile's delay and rate cap apply to it;
* scratch roots ``http://127.0.0.1:18090/<name>`` backed by
  ``DOCROOT/<name>``, written and removed on disk (``http_worker.py``).

Everything else (planner, blocks, pad, A/A, paired one-sided test, network
check, CPU pressure, budget) is the unchanged sweep.

    python bench/results/slow-start/http_ab.py --before-path DIR \\
        --target http --profiles rtt20-1g,rtt80-100m -w W4r,W2,W1r \\
        --scale-set w4_files=200 --net-slot 4 --budget 25 --out ... --label ...
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
BENCH = HERE.parents[1]
sys.path.insert(0, str(BENCH / "results" / "small-file"))
sys.path.insert(0, str(BENCH))
sys.path.insert(0, str(BENCH / "netem"))

import ab_sweep  # noqa: E402
import netem  # noqa: E402
import run  # noqa: E402
import sweep  # noqa: E402

PORT = 18090
DOCROOT = os.environ.setdefault("FSFAST_HTTP_DOCROOT", "/dev/shm/fsfast-slowstart-http")
BASE = f"http://127.0.0.1:{PORT}"

# netem: the server as one more proxied service of the slot
_toml = netem.DEFAULT_CONFIG.read_text()
assert "azure = [10000, 40000]" in _toml
_tmp = tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False)
_tmp.write(_toml.replace("azure = [10000, 40000]", f"azure = [10000, 40000]\nhttp = [{PORT}, {PORT + 30000}]"))
_tmp.close()
_load = netem.load_config


def _load_config(path: Path | None = None):  # type: ignore[no-untyped-def]
    return _load(Path(_tmp.name) if path is None else path)


netem.load_config = _load_config

# sweep: http is shaped; roots live in DOCROOT
sweep.NET_TARGETS = set(sweep.NET_TARGETS) | {"http"}
_py_root = run.Target.py_root


def _py_root_http(self, impl):  # type: ignore[no-untyped-def]
    if self.name == "http":
        u = f"{self.unique}-{impl}"
        return f"{BASE}/{u}", str(Path(DOCROOT) / u)
    return _py_root(self, impl)


run.Target.py_root = _py_root_http
_remove = sweep.remove_root


def _remove_root(target: str, root: str) -> None:
    if target == "http":
        shutil.rmtree(Path(DOCROOT) / root.rsplit("/", 1)[1], ignore_errors=True)
        return
    _remove(target, root)


sweep.remove_root = _remove_root
_stale = sweep.sweep_stale
sweep.sweep_stale = lambda target, *a, **k: [] if target == "http" else _stale(target, *a, **k)
# the workers run http_worker.py (supplies the document directory)
sweep.__file__ = str(HERE / "http_worker.py")


def main() -> int:
    Path(DOCROOT).mkdir(parents=True, exist_ok=True)
    srv = subprocess.Popen([sys.executable, str(HERE / "http_server.py"), str(PORT), DOCROOT])
    time.sleep(0.5)
    if srv.poll() is not None:
        sys.exit("http_server.py did not start")
    try:
        return ab_sweep.main()
    finally:
        srv.kill()
        srv.wait()


if __name__ == "__main__":
    sys.exit(main())
