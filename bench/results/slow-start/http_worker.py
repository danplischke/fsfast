"""Sweep worker for the ``http`` target (started by ``http_ab.py``).

``bench/sweep.py --worker`` builds ``pyworker.Worker(target, ..., None)``,
i.e. without the server's document directory that the ``http`` target
needs for its setup writes (fsspec's HTTPFileSystem cannot write). This
wrapper supplies it from ``FSFAST_HTTP_DOCROOT`` (the directory
``http_server.py`` serves) and then runs the unchanged sweep worker.

``FSFAST_AB_EXTRA_OPTS`` (a JSON object), when set, is added to the
target's storage options of **every** filesystem the worker builds, both
builds and every config alike (the explicit-ceiling cells, e.g.
``{"limit_per_host": 32}``).
"""

import json
import os
import shutil
import sys
from pathlib import Path

BENCH = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(BENCH))

import pyworker  # noqa: E402
import sweep  # noqa: E402

_init = pyworker.Worker.__init__


def _init_http(self, target, impl, root, p, disk_root):  # type: ignore[no-untyped-def]
    if target == "http" and disk_root is None:
        disk_root = os.path.join(os.environ["FSFAST_HTTP_DOCROOT"], root.rsplit("/", 1)[1])
    _init(self, target, impl, root, p, disk_root)


pyworker.Worker.__init__ = _init_http
_cleanup = pyworker.Worker.cleanup


def _cleanup_http(self):  # type: ignore[no-untyped-def]
    # pyworker removes nothing on disk for an http root (run.py does)
    _cleanup(self)
    if self.target == "http" and self.disk_root is not None:
        shutil.rmtree(self.disk_root, ignore_errors=True)


pyworker.Worker.cleanup = _cleanup_http

_EXTRA = json.loads(os.environ.get("FSFAST_AB_EXTRA_OPTS") or "{}")
if _EXTRA:
    _so = pyworker.storage_options
    pyworker.storage_options = lambda target: {**_so(target), **_EXTRA}
    print(f"http_worker: extra storage options {_EXTRA}", file=sys.stderr, flush=True)

if __name__ == "__main__":
    sys.exit(sweep.main(sys.argv[1:]))
