"""fsspec's abstract test suite (``fsspec.tests.abstract``: copy, get, put,
open, pipe) against fsfast's FTP class, on vsftpd and on ProFTPD.

Needs the variables named in ``ftpserver``. No test is excluded. Two of the
suite's scenarios write into a directory they have not made, which FTP (and
the reference, on the same server) refuses, so the fixtures make it first.
"""


from __future__ import annotations

import pytest
from fsspec.tests import abstract
from fsspec.tests.abstract import AbstractFixtures

import fsfast
from ftpserver import SERVERS, needs_service, options, remove, scratch

pytestmark = needs_service


class FtpFixtures(AbstractFixtures):
    @pytest.fixture(scope="class", params=[name for name, _, _ in SERVERS])
    @classmethod
    def fs(cls, request):
        return fsfast.FTPFileSystem(**options(request.param))

    @pytest.fixture
    def fs_join(self):
        return lambda *args: "/".join(args)

    @pytest.fixture
    def fs_path(self, fs):
        root = scratch(fs)
        yield root
        remove(fs, root)


    def _glob_edge_cases_files(self, some_fs, some_join, some_path):
        self._make_source(some_fs, some_join, some_path)
        return super()._glob_edge_cases_files(some_fs, some_join, some_path)

    def _10_files_with_hashed_names(self, some_fs, some_join, some_path):
        self._make_source(some_fs, some_join, some_path)
        return super()._10_files_with_hashed_names(some_fs, some_join, some_path)

    @staticmethod
    def _make_source(some_fs, some_join, some_path):
        some_fs.makedirs(some_join(some_path, "source"), exist_ok=True)


class TestFtpCopy(abstract.AbstractCopyTests, FtpFixtures):
    pass


class TestFtpGet(abstract.AbstractGetTests, FtpFixtures):
    pass


class TestFtpPut(abstract.AbstractPutTests, FtpFixtures):
    pass


class TestFtpOpen(abstract.AbstractOpenTests, FtpFixtures):
    pass


class TestFtpPipe(abstract.AbstractPipeTests, FtpFixtures):
    pass
