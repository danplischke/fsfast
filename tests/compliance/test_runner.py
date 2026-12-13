"""Tests of the compliance runner itself (``tests/compliance/run.sh``).

Run with ``pytest tests/compliance/test_runner.py``; ``run.sh`` only
collects ``tests/compliance/abstract``, so this module never runs as part
of a compliance suite.
"""

from __future__ import annotations

import os
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
RUN = HERE / "run.sh"

CLEAN_XML = """<?xml version="1.0" encoding="utf-8"?>
<testsuites><testsuite name="pytest" errors="0" failures="0" skipped="0" tests="5">
<testcase classname="stale.TestOld" name="t1"/><testcase classname="stale.TestOld" name="t2"/>
<testcase classname="stale.TestOld" name="t3"/><testcase classname="stale.TestOld" name="t4"/>
<testcase classname="stale.TestOld" name="t5"/>
</testsuite></testsuites>
"""


def run(reports: pathlib.Path, **env: str) -> subprocess.CompletedProcess[str]:
    e = dict(os.environ)
    e.update(env)
    e["FSFAST_COMPLIANCE_REPORTS"] = str(reports)
    e.setdefault("PYTHON", sys.executable)
    return subprocess.run(
        ["bash", str(RUN), "abstract"],
        env=e,
        capture_output=True,
        text=True,
        timeout=600,
    )


def test_pytest_usage_error_is_not_judged_from_a_stale_report(tmp_path: pathlib.Path) -> None:
    # A clean report from an earlier run, then a run whose pytest exits on a
    # usage error before writing any report.
    (tmp_path / "abstract.xml").write_text(CLEAN_XML)
    r = run(tmp_path, FSFAST_COMPLIANCE_TIMEOUT="notanumber")
    out = r.stdout + r.stderr
    assert "--timeout" in out, out
    assert r.returncode != 0, out
    assert "wrote no report" in out, out
    # The stale report was removed, and the summary does not show it.
    assert not (tmp_path / "abstract.xml").exists()
    assert "| 5 |" not in out, out



def _triage():
    sys.path.insert(0, str(HERE / "upstream"))
    try:
        import triage
    finally:
        sys.path.pop(0)
    return triage


def test_triage_entries_of_files_a_run_did_not_collect_are_not_stale() -> None:
    # The fsspec and fsspec-net runs share the "fsspec" table; the plain
    # fsspec run never collects test_sftp.py, so its sftp entries are not
    # stale there (the fsspec-net run uses all of them).
    triage = _triage()
    keys = [
        "test_sftp.py::test_host_key_policy_default",
        "test_http.py::test_gone",
        "test_http.py::test_used",
        "::test_anywhere",
    ]
    used = {"test_http.py::test_used"}
    collected = {"fsspec/implementations/tests/test_http.py", "fsspec/implementations/tests/test_local.py"}
    assert triage.stale(keys, used, collected) == ["::test_anywhere", "test_http.py::test_gone"]
    # Once test_sftp.py is collected, its unused entries are stale too.
    assert triage.stale(keys, used, collected | {"gen/test_sftp.py"}) == [
        "::test_anywhere",
        "test_http.py::test_gone",
        "test_sftp.py::test_host_key_policy_default",
    ]


def test_every_fsspec_sftp_triage_entry_names_an_upstream_test() -> None:
    # Each test_sftp.py entry must match a test defined in the fetched
    # upstream module (by name; parametrized ids are checked by the run).
    import re

    triage = _triage()
    src = sorted((HERE / ".upstream").glob("fsspec-git-*/fsspec/implementations/tests/test_sftp.py"))
    if not src:
        print("skip: upstream fsspec not fetched (tests/compliance/upstream/fetch.sh)")
        return
    defined = set(re.findall(r"^def (test_\w+)\(", src[-1].read_text(), re.MULTILINE))
    keys = [k for k in triage.TABLE["fsspec"] if k.startswith("test_sftp.py::")]
    assert keys
    for k in keys:
        name = re.split(r"[\[*]", k.split("::", 1)[1])[0]
        assert name in defined, k
