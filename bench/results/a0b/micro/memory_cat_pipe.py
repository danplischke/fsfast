import time, statistics, sys, fsfast, fsspec
fs = fsspec.filesystem("memory") if False else None
from fsfast import _memory
fs = _memory.MemoryFileSystem(skip_instance_cache=True) if hasattr(_memory, "MemoryFileSystem") else None
paths = [f"/m/f{i:05d}" for i in range(1000)]
data = {p: b"x" * 4096 for p in paths}
fs.pipe(data)
def t(f, n=60):
    xs = []
    for _ in range(n):
        s = time.perf_counter(); f(); xs.append(time.perf_counter() - s)
    return statistics.median(xs)
r = t(lambda: fs.cat(paths)); w = t(lambda: fs.pipe(data))
print(f"{sys.argv[1]} cat_us_per_file={r*1e3:.3f} pipe_us_per_file={w*1e3:.3f}")
