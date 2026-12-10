"""F-a0-012: ``HTTPFileSystem(cache_type=...)`` sets the cache of files
opened without a ``cache_type`` of their own, as fsspec's http does
(``cache_type=cache_type or self.cache_type``, fsspec
implementations/http.py). Only a value the user gave counts: the class
default stays fsfast's ``readahead`` (docs/autotune/findings.md).
"""

from __future__ import annotations

import fsfast
import pytest
import wire_scenarios

DATA = bytes(range(256)) * 64


@pytest.fixture(scope="module")
def url():
    with wire_scenarios.http_file_server() as base:
        u = f"{base}/f.bin"
        fsfast.HTTPFileSystem(skip_instance_cache=True).pipe(u, DATA)
        yield u


@pytest.mark.parametrize(
    "cache_type", ["none", "bytes", "mmap", "blockcache", "all", "readahead"]
)
def test_f_a0_012_instance_cache_type_is_used_by_open(url, cache_type):
    fs = fsfast.HTTPFileSystem(cache_type=cache_type, skip_instance_cache=True)
    assert fs.cache_type == cache_type
    with fs.open(url) as f:
        assert f.cache_type == cache_type
        assert f._option_sources["cache_type"] == "instance"
        assert f.read() == DATA


def test_f_a0_012_open_cache_type_overrides_instance(url):
    fs = fsfast.HTTPFileSystem(cache_type="all", skip_instance_cache=True)
    with fs.open(url, cache_type="none") as f:
        assert f.cache_type == "none"
        assert f._option_sources["cache_type"] == "explicit"
        assert f.read() == DATA


def test_f_a0_012_class_default_unchanged(url):
    fs = fsfast.HTTPFileSystem(skip_instance_cache=True)
    assert fs.cache_type == "bytes"  # the reference's attribute value
    with fs.open(url) as f:
        assert f.cache_type == "readahead"
        assert f._option_sources["cache_type"] == "default"
        assert f.read() == DATA
