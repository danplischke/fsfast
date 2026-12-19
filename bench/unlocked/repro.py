"""pyarrow reads a Python file object one piece at a time."""
import io
import threading
import time

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

buf = io.BytesIO()
table = pa.table({f"c{i}": np.random.default_rng(i).random(200_000) for i in range(20)})
pq.write_table(table, buf, row_group_size=20_000)
DATA = buf.getvalue()


class SlowFile(io.RawIOBase):
    """Every read takes 20 ms, as on a remote store."""

    def __init__(self):
        self.pos = self.reads = self.active = self.most = 0
        self.lock = threading.Lock()

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, pos, whence=0):
        self.pos = pos + (0, self.pos, len(DATA))[whence]
        return self.pos

    def read(self, n=-1):
        start = self.pos
        with self.lock:
            self.reads += 1
            self.active += 1
            self.most = max(self.most, self.active)
        time.sleep(0.02)
        with self.lock:
            self.active -= 1
        out = DATA[start:] if n < 0 else DATA[start : start + n]
        self.pos = start + len(out)
        return out


print("pyarrow", pa.__version__, "io threads", pa.io_thread_count(), "cpu threads", pa.cpu_count())
for pre_buffer in (True, False):
    f = SlowFile()
    t = time.perf_counter()
    got = pq.read_table(pa.PythonFile(f, mode="r"), columns=["c3", "c17"], pre_buffer=pre_buffer)
    took = time.perf_counter() - t
    assert got.equals(table.select(["c3", "c17"]))
    print(f"pre_buffer={pre_buffer}: {f.reads} reads, at most {f.most} at once, {took:.3f} s")
