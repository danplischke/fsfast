"""F-a0-011: Python S3 ``open()`` does not read with 50 MiB requests.

docs/PLAN.md §4.9 used to claim that s3fs's ``default_block_size``
(50 MiB), which ``S3FileSystem._open`` forwards to ``FsfastFile``, became
the ranged-GET size of every Python S3 read, with a readahead maximum of
clamp(8 x 50 MiB). It does not: ``block_size`` is only the block size of
the ``blockcache``/``background`` cache modes (fetched in ``request_size``
parts), and the request size comes from ``cache_options["request_size"]``
or the backend's ``IoHints.request_size`` (8 MiB for S3). The readahead
maximum is 8 x request size.

These tests pin the real behaviour on the wire and guard the plan text
against the false premise (the A0c step and decision 12 rest on it).

A0c (docs/autotune/a0c.md) later changed the class default to 32 MiB
(upload parts and block-cache blocks only); the request size is unchanged,
which the wire test below now also checks for the new default.
"""

from __future__ import annotations

import os
import re
import uuid

import pytest

from wirecapture import RecordingProxy

MiB = 2**20
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PLAN = os.path.join(ROOT, "docs", "PLAN.md")


def _range_len(r: str) -> int:
    m = re.fullmatch(r"bytes=(\d+)-(\d+)", r)
    assert m, r
    return int(m.group(2)) - int(m.group(1)) + 1


def test_plan_does_not_claim_python_s3_reads_use_50mib_requests():
    with open(PLAN, encoding="utf-8") as fh:
        text = " ".join(fh.read().split())
    for false_claim in (
        "reads with 50 MiB requests",
        "clamp(8 × 50 MiB)",
        "turns the block size into `hints.request_size`",
        "**50 MiB for Python S3 `open()`**",
    ):
        assert false_claim not in text, false_claim


def test_python_s3_open_ranged_get_size_comes_from_request_size_not_block_size():
    endpoint = os.environ.get("FSFAST_TEST_S3_ENDPOINT")
    if not endpoint:
        pytest.skip("FSFAST_TEST_S3_ENDPOINT not set")
    import fsfast

    size = 56 * MiB
    data = bytes(range(256)) * (size // 256)
    with RecordingProxy(endpoint) as proxy:
        fs = fsfast.S3FileSystem(
            key=os.environ["FSFAST_TEST_S3_KEY"],
            secret=os.environ["FSFAST_TEST_S3_SECRET"],
            endpoint_url=proxy.url,
            skip_instance_cache=True,
        )
        bucket = "fsfast-f-a0-011-" + uuid.uuid4().hex[:12]
        fs.mkdir(bucket)
        path = f"{bucket}/obj.bin"
        try:
            fs.pipe_file(path, data)

            def ranges(**kw) -> list[int]:
                proxy.take()
                with fs.open(path, "rb", **kw) as f:
                    assert f.read() == data
                return [_range_len(r.range) for r in proxy.take() if r.method == "GET" and r.range]

            # The class default (32 MiB since A0c, 50 MiB before) and explicit
            # 50 or 32 MiB block sizes do not change the request size: the S3
            # handle's 8 MiB hint wins.
            assert fs.default_block_size == 32 * MiB
            for kw in ({}, {"block_size": 50 * MiB}, {"block_size": 32 * MiB}):
                got = ranges(**kw)
                assert got, kw
                assert max(got) <= 8 * MiB, (kw, got)
            # Only cache_options["request_size"] sets the ranged-GET size.
            got = ranges(cache_options={"request_size": 50 * MiB})
            assert max(got) == 50 * MiB, got
        finally:
            fs.rm(bucket, recursive=True)
