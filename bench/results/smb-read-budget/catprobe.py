"""One SMB cat_file of /<share>/fsfast-fanout/big-<mb> through fsfast; prints
MB/s, peak RSS and the peak credits outstanding seen by a sampler thread."""
import json, os, resource, sys, threading, time
import fsfast
mb = int(sys.argv[1]); extra = json.loads(sys.argv[2]) if len(sys.argv) > 2 else {}
e = os.environ
fs = fsfast.SMBFileSystem(host=e["FSFAST_TEST_SMB_HOST"], port=int(e.get("FSFAST_TEST_SMB_PORT", 445)),
                          username=e.get("FSFAST_TEST_SMB_USER", "fsfast"),
                          password=e.get("FSFAST_TEST_SMB_PASSWORD", "fsfastpw"), **extra)
path = f"/{e.get('FSFAST_TEST_SMB_SHARE', 'data')}/fsfast-fanout/big-{mb}"
fs.info(path)
peak = [0]; stop = threading.Event()
def sample():
    while not stop.is_set():
        try:
            peak[0] = max(peak[0], fs.rust.stats()["smb"]["credits_outstanding"])
        except Exception:
            pass
        time.sleep(0.002)
th = threading.Thread(target=sample); th.start()
t = time.perf_counter(); b = fs.cat_file(path); dt = time.perf_counter() - t
stop.set(); th.join()
assert len(b) == mb << 20 and b[12345] == 12345 % 251
print(json.dumps({"build": fsfast.__file__.split("/")[-3], "mb_s": round(len(b) / dt / 1e6, 1),
                  "maxrss_mb": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // 1024,
                  "peak_credits": peak[0], "opts": extra}))
