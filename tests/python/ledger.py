"""The resource ledger for Python tests (CLAUDE.md, "Resource accounting").

Reads ``docs/resource-ledger.tsv`` with the rules of
``fsfast_testkit::ledger``: a counter must equal its row, and a counter that
got better fails too.
"""

from __future__ import annotations

from pathlib import Path

LEDGER = Path(__file__).resolve().parents[2] / "docs" / "resource-ledger.tsv"


def check(text: str, key: str, value: int) -> str | None:
    """What is wrong with ``value`` for the row ``key`` of ``text``, or None."""
    found = None
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        fields = [field.strip() for field in line.split("\t")]
        if len(fields) != 4:
            return (
                f"resource ledger line {number}: expected key, value, unit, description"
            )
        row, recorded, _unit, what = fields
        if not what:
            return f"resource ledger line {number}: no description"
        if row == key:
            if found is not None:
                return f"resource ledger: {key} has two rows"
            if not recorded.isascii() or not recorded.isdigit():
                return f"resource ledger line {number}: {recorded} is not a number"
            found = int(recorded)
    if found is None:
        return (
            f"resource ledger: no row for {key} (measured {value}); "
            "add one to docs/resource-ledger.tsv"
        )
    if value > found:
        return (
            f"resource ledger: {key} grew from {found} to {value}. If the growth is "
            "intended, change the row in the same commit and say in the commit what "
            "it buys"
        )
    if value < found:
        return (
            f"resource ledger: {key} improved from {found} to {value}; "
            f"lower the row to {value}"
        )
    return None


def gate(key: str, value: int) -> None:
    """Fail the calling test unless ``value`` equals the ledger row ``key``."""
    problem = check(LEDGER.read_text(encoding="utf-8"), key, value)
    if problem:
        raise AssertionError(problem)
