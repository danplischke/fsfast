#!/usr/bin/env python3
"""Completeness audit for specification rows (CLAUDE.md, "Specification
coverage").

`scripts/forgecheck.sh spec check` proves that every row's quote is in the
text. It cannot prove the opposite direction: that every requirement of the
text has a row. This script lists the sentences with a requirement keyword
(MUST, SHOULD, MAY, ...) that no row quotes.

    spec-audit.py sections  DOC
    spec-audit.py check     DOC [ROWS.tsv]
    spec-audit.py uncovered DOC [ROWS.tsv] [--sections 3,4.1] [--lower]

DOC is a name of spec-coverage/documents.tsv. ROWS.tsv defaults to
spec-coverage/DOC.tsv; another path checks rows that are not merged yet.

`check` applies the rules of the real check to one rows file (shape of the
ID, status, note, quote length, quote exactly once in the cited section).
It is a convenience for writing rows; the gate is forgecheck.

`uncovered` splits each section's own text (without its subsections) into
sentences and prints every sentence that has a keyword and that no row of
that section, or of a section above it, quotes any part of. `--sections`
limits the audit to those sections and what is below them. `--lower` also
counts lower-case must/shall/should/may/required/recommended/optional, for
documents written before the keywords were capitalised.

What it cannot see: a requirement stated without a keyword (a grammar
rule, a field of a message, a stated limit). Those are the extractor's
duty and are checked by reading.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPPER = re.compile(
    r"\b(MUST NOT|MUST|SHALL NOT|SHALL|SHOULD NOT|SHOULD|NOT RECOMMENDED|"
    r"RECOMMENDED|REQUIRED|MAY|OPTIONAL)\b"
)
LOWER = re.compile(
    r"\b(must not|must|shall not|shall|should not|should|not recommended|"
    r"recommended|required|may not|may|optional)\b",
    re.IGNORECASE,
)
STATUSES = {"tested", "planned", "not-applicable", "deviation"}


def normalise(text: str) -> str:
    return " ".join(text.split())


def section_number(token: str):
    t = token[:-1] if token.endswith(".") else token
    if not t:
        return None
    for i, part in enumerate(t.split(".")):
        number = part != "" and part.isascii() and part.isdigit()
        letter = i == 0 and len(part) == 1 and part.isascii() and part.isupper()
        if not (number or letter):
            return None
    return t if any(c.isdigit() for c in t) else None


def heading(line: str):
    if not line or line[0].isspace() or "...." in line or ". . ." in line:
        return None
    parts = line.split(None, 1)
    if len(parts) < 2 or not parts[1].strip():
        return None
    return section_number(parts[0])


def key(number: str):
    out = []
    for part in number.split("."):
        out.append(int(part) if part.isdigit() else 2**32 - 27 + ord(part[0]) - 65)
    return out


def section_lines(lines, section: str, own: bool):
    """Line range of `section`: with its subsections, or (`own`) up to the
    first heading of any kind."""
    start = None
    for i, line in enumerate(lines):
        if heading(line) == section:
            start = i
    if start is None:
        return None
    inside = section + "."
    k = key(section)
    end = len(lines)
    for i in range(start + 1, len(lines)):
        h = heading(lines[i])
        if h is None:
            continue
        if own and key(h) > k:
            end = i
            break
        if not h.startswith(inside) and key(h) > k:
            end = i
            break
    return start, end


def occurrences(haystack: str, quote: str):
    spans = []
    at = haystack.find(quote)
    while at != -1:
        before = haystack[at - 1] if at > 0 else ""
        after = haystack[at + len(quote) : at + len(quote) + 1]
        if not (before.isalnum() or after.isalnum()):
            spans.append((at, at + len(quote)))
        at = haystack.find(quote, at + len(quote))
    return spans


def documents():
    docs = {}
    for line in (ROOT / "spec-coverage/documents.tsv").read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            fields = [f.strip() for f in line.split("\t")]
            docs[fields[0]] = ROOT / fields[1]
    return docs


def rows_of(path: Path):
    out = []
    for n, line in enumerate(path.read_text().splitlines(), 1):
        if line.strip() and not line.startswith("#"):
            out.append((n, [f.strip() for f in line.split("\t")]))
    return out


def headings_of(lines):
    """Sections in text order, last heading of a number wins (as the check)."""
    last = {}
    for i, line in enumerate(lines):
        h = heading(line)
        if h:
            last[h] = i
    return sorted(last, key=lambda h: last[h])


def cmd_sections(doc, lines):
    for h in headings_of(lines):
        start, end = section_lines(lines, h, own=True)
        text = normalise("\n".join(lines[start:end]))
        print(f"{h}\tlines {start + 1}-{end}\tkeywords {len(UPPER.findall(text))}\t{lines[start].strip()[:70]}")


def cmd_check(doc, lines, rows_path):
    text = "\n".join(lines)
    bad = 0
    seen = set()
    counts = {}

    def report(n, message):
        nonlocal bad
        bad += 1
        print(f"{rows_path}:{n}: {message}")

    for n, fields in rows_of(rows_path):
        if len(fields) != 4:
            report(n, f"expected id, quote, status, note; got {len(fields)} fields")
            continue
        rid, quote, status, note = fields
        parts = rid.split(":")
        if len(parts) != 3 or parts[0] != doc or section_number(parts[1]) != parts[1] or not parts[2].isdigit():
            report(n, f"ID {rid} is not {doc}:<section>:<n>")
            continue
        if status not in STATUSES:
            report(n, f"unknown status {status}")
            continue
        if status != "tested" and not note:
            report(n, "a row that is not tested says why in its note")
        if rid in seen:
            report(n, f"ID {rid} twice")
            continue
        seen.add(rid)
        counts[status] = counts.get(status, 0) + 1
        q = normalise(quote)
        words = q.split(" ")
        if not (len(words) >= 3 or any(len(w) >= 12 for w in words)):
            report(n, "a quote has three words or a token of 12 characters")
            continue
        span = section_lines(lines, parts[1], own=False)
        if span is None:
            report(n, f"section {parts[1]} not found")
            continue
        body = normalise("\n".join(lines[span[0] : span[1]]))
        found = len(occurrences(body, q))
        if found == 0:
            report(n, f"quote not found in section {parts[1]}: {q[:60]}")
        elif found > 1:
            report(n, f"quote occurs {found} times in section {parts[1]}: {q[:60]}")
    print(f"{doc}: {len(seen)} rows {counts}, {bad} problems")
    return bad


def cmd_uncovered(doc, lines, rows_path, only, lower):
    pattern = LOWER if lower else UPPER
    by_section = {}
    if rows_path.exists():
        for _, fields in rows_of(rows_path):
            if len(fields) == 4 and fields[0].count(":") == 2:
                by_section.setdefault(fields[0].split(":")[1], []).append(normalise(fields[1]))
    missing = 0
    total = 0
    for h in headings_of(lines):
        if only and not any(h == o or h.startswith(o + ".") for o in only):
            continue
        start, end = section_lines(lines, h, own=True)
        text = normalise("\n".join(lines[start:end]))
        quotes = []
        parts = h.split(".")
        for depth in range(1, len(parts) + 1):
            quotes += by_section.get(".".join(parts[:depth]), [])
        covered = []
        for q in quotes:
            covered += occurrences(text, q)
        # Sentence ends: a full stop, question mark or colon followed by a
        # capital, a quote or a bracket. Rough on purpose: a sentence cut in
        # two only asks for one more row.
        cuts = [0] + [m.end() for m in re.finditer(r"(?<=[.?!])\s+(?=[A-Z\"'(\[*o])", text)] + [len(text)]
        for a, b in zip(cuts, cuts[1:]):
            sentence = text[a:b]
            if not pattern.search(sentence) or 'The key words "MUST"' in sentence or "The key words \"MUST\"" in sentence:
                continue
            total += 1
            if not any(s < b and e > a for s, e in covered):
                missing += 1
                print(f"{doc}:{h}\t{sentence.strip()[:400]}")
    print(f"{doc}: {total} keyword sentences, {missing} without a row")
    return missing


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    flags = sys.argv[1:]
    if len(args) < 2 or args[0] not in ("sections", "check", "uncovered"):
        sys.exit(__doc__)
    command, doc = args[0], args[1]
    docs = documents()
    if doc not in docs:
        sys.exit(f"{doc} is not in spec-coverage/documents.tsv")
    if not docs[doc].exists():
        sys.exit(f"{docs[doc]} is not present (scripts/fetch-specs.sh)")
    lines = docs[doc].read_text(encoding="utf-8").split("\n")
    rows_path = Path(args[2]) if len(args) > 2 else ROOT / f"spec-coverage/{doc}.tsv"
    if command == "sections":
        cmd_sections(doc, lines)
    elif command == "check":
        sys.exit(1 if cmd_check(doc, lines, rows_path) else 0)
    else:
        only = []
        if "--sections" in flags:
            only = flags[flags.index("--sections") + 1].split(",")
            args = [a for a in args if a != flags[flags.index("--sections") + 1]]
            rows_path = Path(args[2]) if len(args) > 2 else ROOT / f"spec-coverage/{doc}.tsv"
        sys.exit(1 if cmd_uncovered(doc, lines, rows_path, only, "--lower" in flags) else 0)


if __name__ == "__main__":
    main()
