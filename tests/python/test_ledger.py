"""The Python reader of the resource ledger (cache plan, section 8)."""

from __future__ import annotations

import pytest
from ledger import LEDGER, check, gate

ROWS = "# comment\n\nx.requests\t2\trequests\twhat is counted\n"


@pytest.mark.parametrize(
    "text, value, problem",
    [
        (ROWS, 2, None),
        (ROWS, 3, "grew from 2 to 3"),
        (ROWS, 1, "improved from 2 to 1"),
        ("", 2, "no row"),
        (ROWS + ROWS, 2, "two rows"),
        ("x.requests\t2\trequests\n", 2, "expected key"),
        ("x.requests\t2\trequests\t \n", 2, "no description"),
        ("x.requests\ttwo\trequests\twhat\n", 2, "not a number"),
    ],
)
# spec: none
# The rules are those of fsfast_testkit::ledger (crates/fsfast-testkit).
def test_check(text, value, problem):
    got = check(text, "x.requests", value)
    assert got is None if problem is None else problem in got


# spec: none
# The ledger the Rust tests gate on is the one read here.
def test_gate_reads_the_repository_ledger():
    assert LEDGER.is_file()
    gate("s3.read_range.small.requests", 1)
    with pytest.raises(AssertionError, match="grew"):
        gate("s3.read_range.small.requests", 2)
