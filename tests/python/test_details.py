"""Requests for file details: which ones opening and asking again save.

Runs against the S3, GCS and Azure test servers through a recording proxy
(``eval "$(scripts/test-services.sh env)"``); without them it is skipped.
"""

from __future__ import annotations

import os
import re
import time
import uuid
from types import SimpleNamespace
from typing import Any

import pytest
from wirecapture import RecordingProxy

import fsfast

DATA = b"0123456789" * 1000


def _s3(endpoint: str, **kwargs: Any) -> Any:
    return fsfast.S3FileSystem(
        key=os.environ["FSFAST_TEST_S3_KEY"],
        secret=os.environ["FSFAST_TEST_S3_SECRET"],
        endpoint_url=endpoint,
        client_kwargs={"region_name": "us-east-1"},
        skip_instance_cache=True,
        **kwargs,
    )


def _gcs(endpoint: str, **kwargs: Any) -> Any:
    return fsfast.GCSFileSystem(
        token="anon", endpoint_url=endpoint, skip_instance_cache=True, **kwargs
    )


def _azure(endpoint: str, **kwargs: Any) -> Any:
    connection = os.environ["FSFAST_TEST_AZURE_CONNECTION_STRING"]
    return fsfast.AzureBlobFileSystem(
        connection_string=connection.replace(_azure_origin() or "", endpoint),
        skip_instance_cache=True,
        **kwargs,
    )


def _azure_origin() -> str | None:
    """``http://host:port`` of the test server's connection string."""
    found = re.search(
        r"BlobEndpoint=(https?://[^/;]+)", os.environ.get("FSFAST_TEST_AZURE_CONNECTION_STRING", "")
    )
    return found and found[1]


#: ``{store: (its address, how to connect to an address)}``
STORES = {
    "s3": (os.environ.get("FSFAST_TEST_S3_ENDPOINT"), _s3),
    "gcs": (os.environ.get("FSFAST_TEST_GCS_ENDPOINT"), _gcs),
    "azure": (_azure_origin(), _azure),
}


@pytest.fixture(params=sorted(STORES))
def store(request: Any) -> Any:
    """``fs(**options)`` makes an instance behind the proxy, ``other`` is
    somebody else's, ``requests()`` counts the requests since the last call."""
    origin, make = STORES[request.param]
    if not origin:
        pytest.skip(f"no test server for {request.param}")
    other = make(origin)
    root = f"fsfast-details-{uuid.uuid4().hex[:12]}"
    other.mkdir(root)
    with RecordingProxy(origin) as proxy:
        yield SimpleNamespace(
            fs=lambda **kwargs: make(proxy.url, **kwargs),
            other=other,
            root=root,
            requests=lambda: len(proxy.take()),
            # GCS: the file, and at the same time whether a directory of
            # that name exists.
            info_requests=2 if request.param == "gcs" else 1,
        )
    other.invalidate_cache()
    other.rm(root, recursive=True)


# spec: none
# s3fs and gcsfs take a file's details from the cached listing when they open
# it (``AbstractBufferedFile.details`` asks ``fs.info``).
def test_a_listed_file_opens_without_a_request(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs()
    listed = {o["name"]: o for o in fs.ls(store.root, detail=True)}[path]
    store.requests()
    with fs.open(path) as f:
        assert store.requests() == 0
        assert f.size == len(DATA)
        assert f.info() == listed
        assert store.requests() == 0
        assert f.read() == DATA
    assert store.requests() == 1


# spec: none
# As in s3fs, whose reads carry ``IfMatch`` and raise ``FileExpired``.
def test_a_listed_file_that_was_replaced_is_not_mixed_up(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs()
    fs.ls(store.root)
    store.other.pipe(path, b"new content")
    with fs.open(path) as f, pytest.raises(fsfast.PreconditionFailed):
        f.read()
    # The next open asks again.
    with fs.open(path) as f:
        assert f.read() == b"new content"


# spec: none
# A file that is missing in the cached listing may be newer than the listing.
def test_a_file_newer_than_the_listing_opens(store: Any) -> None:
    store.other.pipe(f"{store.root}/a", DATA)
    fs = store.fs()
    fs.ls(store.root)
    store.other.pipe(f"{store.root}/b", DATA)
    with fs.open(f"{store.root}/b") as f:
        assert f.read() == DATA


# spec: none
# What the references do without a listing: every question is a request.
def test_with_no_time_every_answer_is_fresh(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs(info_expiry_time=0)
    assert fs.size(path) == len(DATA)
    store.other.pipe(path, b"new")
    assert fs.size(path) == 3
    with fs.open(path) as f:
        assert f.read() == b"new"


def _like_duckdb(fs: Any, path: str) -> None:
    """The questions DuckDB 1.x asks for ``SELECT`` from one Parquet file."""
    assert fs.exists(path)
    for _ in range(3):
        with fs.open(path) as f:
            assert fs.size(path) == f.size == len(DATA)
            assert fs.info(path)["size"] == len(DATA)


# spec: none
# ``info_expiry_time`` is fsfast's own option.
def test_answers_are_reused_for_the_time_given(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    assert store.fs().info_expiry_time == 1
    assert store.fs(use_listings_cache=False).info_expiry_time == 0
    fs = store.fs(info_expiry_time=0)
    store.requests()
    _like_duckdb(fs, path)
    asked = store.requests()
    fs = store.fs(info_expiry_time=30)
    store.requests()
    _like_duckdb(fs, path)
    # Seven questions and three reads without reuse, one question with it.
    # A question is up to ``n`` requests: GCS sends its second one at the
    # same time and drops it when the first answers before it left.
    n = store.info_requests
    assert 7 + 3 <= asked <= 7 * n + 3
    assert 1 <= store.requests() <= n
    # What the open learned counts too.
    fs.invalidate_cache()
    with fs.open(path) as f:
        assert fs.info(path) == f.info()
    # One question, the open's: up to ``n`` requests, as above.
    assert 1 <= store.requests() <= n
    # A caller that changes its answer changes nobody else's.
    fs.info(path)["size"] = 0
    assert fs.size(path) == len(DATA)
    # Asking for a fresh answer gets one.
    store.other.pipe(path, b"new")
    assert fs.info(path, refresh=True)["size"] == 3


# spec: none
# An answer is used for at most the time given.
def test_answers_expire(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs(info_expiry_time=0.2)
    assert fs.size(path) == len(DATA)
    store.other.pipe(path, b"new")
    time.sleep(0.25)
    assert fs.size(path) == 3


# spec: none
# A file replaced within that time raises like one replaced since a listing,
# but only once: the next open asks.
@pytest.mark.parametrize("read", ["read", "readinto", "readline"])
def test_a_remembered_file_that_was_replaced_opens_again(store: Any, read: str) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs(info_expiry_time=30)
    assert fs.size(path) == len(DATA)
    store.other.pipe(path, b"new")
    args = [bytearray(3)] if read == "readinto" else []
    with fs.open(path) as f, pytest.raises(fsfast.PreconditionFailed):
        getattr(f, read)(*args)
    with fs.open(path) as f:
        assert f.read() == b"new"


# spec: none
# Own changes are seen at once, and a missing file is asked for every time.
def test_own_writes_are_seen_at_once(store: Any) -> None:
    path, copy = f"{store.root}/a", f"{store.root}/b"
    fs = store.fs(info_expiry_time=30)
    assert not fs.exists(path)
    store.other.pipe(path, DATA)
    assert fs.size(path) == len(DATA)
    fs.pipe(path, b"one")
    assert fs.size(path) == 3
    with fs.open(path, "wb") as f:
        f.write(b"two!")
    assert fs.size(path) == 4
    fs.copy(path, copy)
    assert fs.size(copy) == 4
    fs.pipe(path, b"three")
    fs.copy(path, copy)
    assert fs.size(copy) == 5
    fs.rm(path)
    assert not fs.exists(path)


# spec: none
# A question that was on its way during a write must not outlive the write.
def test_an_answer_from_before_a_write_is_not_kept(store: Any) -> None:
    path = f"{store.root}/a"
    store.other.pipe(path, DATA)
    fs = store.fs(info_expiry_time=30)
    asked = fs._asking()
    old = fs.info(path)
    fs.pipe(path, b"new")
    fs._remember(asked, path, old)
    assert fs.size(path) == 3


# spec: none
def test_a_negative_time_is_refused() -> None:
    with pytest.raises(ValueError, match="info_expiry_time"):
        fsfast.S3FileSystem(info_expiry_time=-1, skip_instance_cache=True)
