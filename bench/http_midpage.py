#!/usr/bin/env python
"""Microbenchmark: HTTP ranged reads that start mid-page, against nginx.

nginx (sendfile + tcp_nopush) answers a range that starts mid-page and is a
little longer than one TCP segment with a ~44 ms stall on kept-alive
connections (Nagle on the tail segment, delayed ACK on the client; see
``fsfast_http::handle::wire_start``). This prints, for fsfast and for a
plain ``http.client`` keep-alive connection, the median/p90/max latency of
64 KiB reads at aligned and unaligned offsets::

    python bench/http_midpage.py [--nginx PATH/TO/nginx] [--n 30]
"""

from __future__ import annotations

import argparse
import http.client
import os
import statistics
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from run import Nginx, find_nginx  # noqa: E402


def timed(fn, starts, n, size):
    ts = []
    for _ in range(n):
        for s in starts:
            t = time.perf_counter()
            b = fn(s, s + size)
            ts.append((time.perf_counter() - t) * 1e3)
            assert len(b) == size
    ts.sort()
    return statistics.median(ts), ts[int(len(ts) * 0.9)], ts[-1]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--nginx")
    ap.add_argument("--n", type=int, default=30)
    ap.add_argument("--size", type=int, default=65536)
    a = ap.parse_args()
    binary = find_nginx(a.nginx)
    if not binary:
        sys.exit("no nginx binary (use --nginx)")
    import fsfast

    root = Path(tempfile.mkdtemp(prefix="fsbench-midpage-"))
    (root / "big").write_bytes(os.urandom(8 << 20))
    ng = Nginx(binary, root)
    try:
        url = f"{ng.base}/big"
        fs = fsfast.HTTPFileSystem()
        conn = http.client.HTTPConnection("127.0.0.1", ng.port)

        def raw(s, e):
            conn.request("GET", "/big", headers={"Range": f"bytes={s}-{e - 1}"})
            return conn.getresponse().read()

        fs.cat_file(url, 0, 10)
        print(f"{'case':36s} {'median':>9s} {'p90':>9s} {'max':>9s}  (ms, {a.size} B reads)")
        for name, starts in (
            ("aligned", [0, 4096, 40960]),
            ("unaligned", [1234, 5000, 70001]),
        ):
            for label, fn in (
                ("fsfast cat_file", lambda s, e: fs.cat_file(url, s, e)),
                ("http.client keep-alive", raw),
            ):
                m, p90, mx = timed(fn, starts, a.n, a.size)
                print(f"{label + ' ' + name:36s} {m:9.2f} {p90:9.2f} {mx:9.2f}")
    finally:
        ng.stop()


if __name__ == "__main__":
    main()
