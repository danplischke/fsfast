#!/usr/bin/env python3
"""Normalise an RFC's plain text for `spec-coverage` (CLAUDE.md,
"Specification coverage").

    normalise-rfc.py [--indented-headings] IN OUT

The tool compares quotes with whitespace collapsed and finds a section by a
heading that starts in the first column. Paginated RFC texts get in the way
of both, so this script

1. removes the page breaks: the form feed, the footer line before it
   (`... [Page N]`), the running header after it (one line, or two as in
   RFC 959) and the blank lines around them. A sentence or a paragraph that
   was cut by a page break becomes contiguous lines again, so a quote may
   cross it;
2. with `--indented-headings` (RFC 959, RFC 1123, RFC 2228, whose
   subsection headings are indented), moves a heading to the first column.
   A line is a heading when it is `<indent><number><spaces><title>`, the
   number has at least two parts, and it *continues the numbering*: it is
   the first child of the current section, its next sibling, or the next
   sibling of one of its ancestors. That keeps numbered list items
   (`1. The server ...`, `332.  On the other hand`) and a repeated number
   (RFC 959 has `3.1.1.5.2` twice; the second stays where it is) from
   becoming headings. Lines of the table of contents (dot leaders) are left
   alone.

Nothing else changes: no word is added, removed or re-ordered.
"""

import re
import sys

FOOTER = re.compile(r"\[Page \d+\]\s*$")
HEADING = re.compile(r"^(\s*)(\d+(?:\.\d+)*)\.?\s+\S")


def depaginate(text: str) -> list[str]:
    pages = text.split("\f")
    out: list[str] = []
    for n, page in enumerate(pages):
        lines = page.split("\n")
        if n > 0:
            # Blank lines, then the running header: up to two lines.
            while lines and not lines[0].strip():
                lines.pop(0)
            for _ in range(2):
                if lines and lines[0].strip():
                    lines.pop(0)
                else:
                    break
            while lines and not lines[0].strip():
                lines.pop(0)
        if n < len(pages) - 1:
            while lines and not lines[-1].strip():
                lines.pop()
            if lines and FOOTER.search(lines[-1]):
                lines.pop()
            while lines and not lines[-1].strip():
                lines.pop()
        out.extend(lines)
    return out


def continues(cur: list[int], new: list[int]) -> bool:
    return new == cur + [1] or any(
        new == cur[:k] + [n + 1] for k, n in enumerate(cur)
    )


def unindent_headings(lines: list[str]) -> list[str]:
    cur: list[int] = []
    out = []
    for line in lines:
        m = HEADING.match(line)
        if not m or "...." in line:
            out.append(line)
            continue
        indent, number = m.groups()
        new = [int(p) for p in number.split(".")]
        if not indent:
            # Already a heading for the tool; it sets where we are. A
            # one-part number in the first column that does not continue
            # the chapters is a list item written flush left: ignore it.
            if len(new) > 1 or not cur or new == [cur[0] + 1] or new == [1]:
                cur = new
            out.append(line)
        elif len(new) > 1 and continues(cur, new):
            cur = new
            out.append(line[len(indent) :])
        else:
            out.append(line)
    return out


def main() -> None:
    args = sys.argv[1:]
    indented = "--indented-headings" in args
    args = [a for a in args if not a.startswith("--")]
    if len(args) != 2:
        sys.exit(__doc__)
    with open(args[0], encoding="utf-8") as f:
        lines = depaginate(f.read())
    if indented:
        lines = unindent_headings(lines)
    with open(args[1], "w", encoding="utf-8") as f:
        f.write("\n".join(lines).rstrip("\n") + "\n")


if __name__ == "__main__":
    main()
