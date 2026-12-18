#!/usr/bin/env bash
# Fetch the specification texts that cannot be kept in this (public)
# repository and convert them to the plain text `spec-coverage` checks
# quotes against (CLAUDE.md, "Specification coverage").
#
# RFC texts are committed in specs/text/. Microsoft's Open Specifications may
# be copied to develop an implementation but not redistributed whole, so
# specs/text/MS-*.txt and specs/pdf/ are git-ignored and made here.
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
