import os, sys, time, statistics
from fsfast import _s3
fs = _s3.S3FileSystem(key=os.environ["FSFAST_TEST_S3_KEY"], secret=os.environ["FSFAST_TEST_S3_SECRET"],
                      endpoint_url=os.environ["FSFAST_TEST_S3_ENDPOINT"], skip_instance_cache=True)
p = os.environ["OBJ"]
if sys.argv[2] == "setup":
    try: fs.mkdir(p.split("/")[0])
    except Exception: pass
    fs.pipe_file(p, os.urandom(1 << 20) * 128); sys.exit()
cpu=[]; wall=[]
for _ in range(12):
    c=time.process_time(); w=time.perf_counter(); b=fs.cat_file(p); cpu.append(time.process_time()-c); wall.append(time.perf_counter()-w)
    assert len(b) == 128 << 20
print(f"{sys.argv[1]} cpu_ms={statistics.median(cpu)*1e3:.1f} wall_ms={statistics.median(wall)*1e3:.1f}")
