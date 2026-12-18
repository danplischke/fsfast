#!/usr/bin/env bash
# Fetch the specification texts that cannot be kept in this (public)
# repository and convert them to the plain text `spec-coverage` checks
# quotes against (CLAUDE.md, "Specification coverage").
#
# RFC texts are committed in specs/text/ (`rfc` below shows how each was
# made, and makes it again when the file is missing). Microsoft's Open
# Specifications may be copied to develop an implementation but not
# redistributed whole, so specs/text/MS-*.txt and specs/pdf/ are
# git-ignored and made here.
#
# The rows were written against the text PDFKit extracts (macOS, `swift`).
# On other systems `pdftotext` (poppler) is used; quotes are compared with
# whitespace collapsed, but its output has not been checked against the rows.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p specs/pdf specs/text

fetch() { # name url
  local pdf="specs/pdf/$1.pdf" raw
  [ -s "$pdf" ] || curl -fsSL --max-time 300 -o "$pdf" "$2"
  raw=$(mktemp)
  if command -v swift >/dev/null && [ "$(uname)" = Darwin ]; then
    swift scripts/pdf2text.swift "$pdf" "$raw" >/dev/null
  else
    pdftotext "$pdf" "$raw"
  fi
  # Drop the running page header and form feeds: a quote or a section must
  # not be cut by a page break.
  sed -E -e 's/\x0c//g' \
    -e '/^[0-9]+ \/ [0-9]+$/d' \
    -e "/^\[$1\] - v[0-9]+\$/d" \
    -e '/^Copyright © [0-9]+ Microsoft Corporation$/d' \
    -e '/^Release: [A-Z][a-z]+ [0-9]+, [0-9]+$/d' \
    "$raw" > "specs/text/$1.txt"
  rm -f "$raw"
  echo "specs/text/$1.txt: $(wc -l < "specs/text/$1.txt") lines"
}

fetch MS-SMB2 'https://winprotocoldoc.z19.web.core.windows.net/MS-SMB2/%5bMS-SMB2%5d.pdf'

# Paginated RFCs: scripts/normalise-rfc.py removes the page headers and
# footers (a quote may cross a page break) and, for the RFCs whose
# subsection headings are indented, moves those headings to the first
# column, where spec-coverage looks for them. No word is added or changed.
# RFC9110.txt has no page breaks and is the file as published.
rfc() { # number [--indented-headings]
  local out="specs/text/RFC$1.txt" raw
  [ -s "$out" ] && return 0
  raw=$(mktemp)
  curl -fsSL --max-time 120 -o "$raw" "https://www.rfc-editor.org/rfc/rfc$1.txt"
  python3 scripts/normalise-rfc.py ${2:-} "$raw" "$out"
  rm -f "$raw"
  echo "$out: $(wc -l < "$out") lines"
}

rfc 959 --indented-headings
rfc 1123 --indented-headings
rfc 2228 --indented-headings
rfc 2389
rfc 2428
rfc 3659
rfc 4217
