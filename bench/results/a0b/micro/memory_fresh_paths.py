import time, statistics, sys
from fsfast import _memory
fs = _memory.MemoryFileSystem(skip_instance_cache=True)
blob = b"x" * 4096
cat_t = []; pipe_t = []
for it in range(80):
    data = {f"/m{it}/f{i:05d}": blob for i in range(1000)}
    s = time.perf_counter(); fs.pipe(data); pipe_t.append(time.perf_counter() - s)
    paths = list(data)
    s = time.perf_counter(); fs.cat(paths); cat_t.append(time.perf_counter() - s)
    fs.rm(f"/m{it}", recursive=True)
print(f"{sys.argv[1]} cat_us_per_file={statistics.median(cat_t)*1e3:.3f} pipe_us_per_file={statistics.median(pipe_t)*1e3:.3f}")
