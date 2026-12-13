"""Run ITER fresh-instance cat() of N files; print JSON lines."""
import json, sys, time, hashlib
import fsfast, fsfast._core as core
from fsfast import _http
port, n, iters = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
urls = [f"http://127.0.0.1:{port}/f/{i}" for i in range(n)]
from fsfast._http import HTTPFileSystem
print(json.dumps({"core": core.__file__, "sha1": hashlib.sha1(open(core.__file__, "rb").read()).hexdigest()}), file=sys.stderr, flush=True)
for _ in range(iters):
    fs = HTTPFileSystem(skip_instance_cache=True)
    fs.info(urls[0])  # warm-up: one request, as the sweep's exists()
    t = time.perf_counter()
    out = fs.cat(urls)
    dt = time.perf_counter() - t
    assert len(out) == n and all(len(v) == 16 << 10 for v in out.values())
    lim = None
    try:
        lim = [e.get("limit") for e in fs.stats().get("endpoints", [])]
    except Exception as e:
        lim = repr(e)
    print(json.dumps({"s": dt, "fps": n / dt, "limit": lim}), flush=True)
