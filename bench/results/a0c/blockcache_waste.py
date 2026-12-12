"""A0c: bytes fetched by sparse random reads in blockcache mode, 50 vs 32 MiB blocks.

Loopback RustFS through tests/python/wirecapture.RecordingProxy; deterministic
(bytes only, no timing). Prints JSON.
"""

import json
import os
import random
import re
import sys
import uuid

sys.path.insert(0, "/home/user/fsfast/tests/python")
from wirecapture import RecordingProxy  # noqa: E402

import fsfast  # noqa: E402

MiB = 2**20
SIZE = 200 * MiB


def rlen(r):
    m = re.fullmatch(r"bytes=(\d+)-(\d+)", r)
    return int(m.group(2)) - int(m.group(1)) + 1


def main():
    ep = os.environ["FSFAST_TEST_S3_ENDPOINT"]
    out = {"object": SIZE, "cases": []}
    with RecordingProxy(ep) as proxy:
        fs0 = fsfast.S3FileSystem(key=os.environ["FSFAST_TEST_S3_KEY"], secret=os.environ["FSFAST_TEST_S3_SECRET"],
                                  endpoint_url=proxy.url, skip_instance_cache=True)
        bucket = "fsfast-a0c-bc-" + uuid.uuid4().hex[:10]
        fs0.mkdir(bucket)
        path = f"{bucket}/obj"
        try:
            fs0.pipe_file(path, os.urandom(1 * MiB) * (SIZE // MiB))
            for nreads in (4, 16, 64):
                for seed in range(5):
                    rng = random.Random(seed * 1000 + nreads)
                    offs = [(rng.randrange(0, SIZE - 256 * 1024), rng.randrange(16 * 1024, 256 * 1024)) for _ in range(nreads)]
                    asked = sum(n for _, n in offs)
                    row = {"reads": nreads, "seed": seed, "asked": asked}
                    # Both arms explicit, so the comparison does not depend on the
                    # class default (50 MiB when the data was recorded, 32 MiB since A0c).
                    for label, dbs in (("50MiB", 50 * MiB), ("32MiB", 32 * MiB)):
                        kw = {"default_block_size": dbs}
                        fs = fsfast.S3FileSystem(key=os.environ["FSFAST_TEST_S3_KEY"], secret=os.environ["FSFAST_TEST_S3_SECRET"],
                                                 endpoint_url=proxy.url, skip_instance_cache=True, **kw)
                        proxy.take()
                        with fs.open(path, "rb", cache_type="blockcache") as f:
                            for o, n in offs:
                                f.seek(o)
                                f.read(n)
                        got = [rlen(r.range) for r in proxy.take() if r.method == "GET" and r.range]
                        row[label] = {"fetched": sum(got), "gets": len(got)}
                    out["cases"].append(row)
        finally:
            fs0.rm(bucket, recursive=True)
    agg = {}
    for c in out["cases"]:
        a = agg.setdefault(c["reads"], {"asked": 0, "50MiB": 0, "32MiB": 0, "32_le_50": 0, "n": 0})
        a["asked"] += c["asked"]; a["50MiB"] += c["50MiB"]["fetched"]; a["32MiB"] += c["32MiB"]["fetched"]
        a["32_le_50"] += c["32MiB"]["fetched"] <= c["50MiB"]["fetched"]; a["n"] += 1
    out["summary"] = {k: {"asked_MiB": v["asked"] / MiB, "fetched_50_MiB": v["50MiB"] / MiB, "fetched_32_MiB": v["32MiB"] / MiB,
                          "wasted_50_MiB": (v["50MiB"] - v["asked"]) / MiB, "wasted_32_MiB": (v["32MiB"] - v["asked"]) / MiB,
                          "cases_32_le_50": f'{v["32_le_50"]}/{v["n"]}'} for k, v in agg.items()}
    print(json.dumps(out, indent=1))


main()
