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
# whitespace collapsed, and the rows of all three documents pass with it
# (poppler 24.02). The rows added on 2026-12-25 have not been checked with
# PDFKit's text. Each document is the current one: compare the version in
# documents.tsv when a quote is no longer found.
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
    # The check takes a line "number title" at the first column for a
    # heading. poppler puts the title of a deep section on a line of its own:
    # join them. A line of prose or of the change history can begin with a
    # section number: indent it (a heading follows an empty line or a page
    # break).
    awk '
      sub(/^\f/, "") { blank = 1 }
      held != "" && $0 == "" { next }
      held != "" { print held ($0 ~ /^[A-Z]/ ? " " : "\n") $0; held = ""; next }
      blank && !history && /^[0-9]+(\.[0-9]+){3,}$/ { held = $0; next }
      blank && /^([0-9]+ )?Change Tracking$/ { history = 1 }
      (!blank || history) && /^[0-9]+(\.[0-9]+)*\.? / { $0 = " " $0 }
      { print; blank = ($0 == "") }' "$raw" > "$raw.joined"
    mv "$raw.joined" "$raw"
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

for doc in MS-SMB2 MS-NLMP MS-FSCC; do
  fetch "$doc" "https://winprotocoldoc.z19.web.core.windows.net/$doc/%5b$doc%5d.pdf"
done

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

# The specifications behind docs/phases/dependencies-plan.md (our own codecs
# and HTTP client). RFC 9112 and RFC 9113 have no page breaks, like RFC 9110.
rfc 4648                      # base64, base64url, hex
rfc 3986                      # URIs and percent-encoding
rfc 1951 --indented-headings  # DEFLATE
rfc 1952 --indented-headings  # gzip
rfc 7143                      # CRC32C only: 13.1 (the polynomial) and A.4 (examples)
rfc 8259                      # JSON
rfc 3629                      # UTF-8 (the texts of JSON)
rfc 3339                      # times in log lines
rfc 3492                      # Punycode
rfc 7617                      # Basic authentication (proxies)
rfc 8305                      # Happy Eyeballs v2 (address fallback)
rfc 9112                      # HTTP/1.1
rfc 9113                      # HTTP/2
rfc 7541                      # HPACK

# The SSH transport (docs/phases/dependencies-plan.md, step 4.2).
rfc 4250                      # assigned numbers: message numbers, reason codes
rfc 4251                      # architecture: data types, algorithm naming
rfc 4252                      # user authentication
rfc 4253                      # transport: packets, key exchange, rekeying
rfc 4254                      # connection: channels, flow control, subsystems
rfc 4256                      # keyboard-interactive
rfc 4344                      # CTR modes, rekeying limits
rfc 5647                      # AES-GCM
rfc 5656                      # ECDH and ECDSA
rfc 6668                      # HMAC-SHA-2
rfc 8308                      # extension negotiation (server-sig-algs)
rfc 8332                      # RSA with SHA-2
rfc 8709                      # Ed25519
rfc 8731                      # curve25519-sha256
rfc 9142                      # which key exchange methods to offer
rfc 1950 --indented-headings  # zlib (the "zlib" compression method)
rfc 3526                      # MODP groups 14 to 18: the primes (crates/fsfast-ssh, kex/dh.rs)
rfc 4419                      # Diffie-Hellman group exchange
rfc 8268                      # diffie-hellman-group14-sha256 and group15 to group18 with SHA-512

# Private key files (crates/fsfast-ssh, keys/). The large ones are registered
# for the named parts only.
rfc 7468                      # PEM framing ("textual encodings")
rfc 5915                      # EC PRIVATE KEY (SEC1)
rfc 5958                      # PKCS#8 (asymmetric key packages)
rfc 5208                      # PKCS#8 version 1: PrivateKeyInfo, EncryptedPrivateKeyInfo (sections 5 and 6)
rfc 8410                      # Ed25519 in PKCS#8
rfc 8017                      # PKCS#1: RSAPrivateKey (appendix A.1.2) and EMSA-PKCS1-v1_5 (section 9.2)
rfc 8018                      # PKCS#5: PBKDF2 (5.2), PBES2 (6.2), their parameters (A.2, A.4, B.2.5)
rfc 1421                      # legacy PEM: the encapsulated header fields (4.6.1.1, 4.6.1.3)
rfc 1423                      # legacy PEM: DEK-Info parameters (1.1) and the padding

# Plain texts that are not RFCs: what OpenSSH does beyond them, pinned to a
# release, and the agent protocol's Internet-Draft, pinned to a revision.
# A wrapped line that starts with a number of three or more digits and a
# full stop ("... RFC\n4253. These variants ...") would be taken for a
# heading; it is joined to the line before it. No word changes.
doc() { # name url [--paginated]
  local out="specs/text/$1.txt" raw
  [ -s "$out" ] && return 0
  raw=$(mktemp)
  curl -fsSL --max-time 120 -o "$raw" "$2"
  if [ "${3:-}" = --paginated ]; then
    python3 scripts/normalise-rfc.py "$raw" "$out"
  else
    python3 -c '
import re, sys
out = []
for line in open(sys.argv[1], encoding="utf-8").read().split("\n"):
    if out and re.match(r"\d{3,}\. ", line):
        out[-1] = out[-1].rstrip() + " " + line
    else:
        out.append(line)
open(sys.argv[2], "w", encoding="utf-8").write("\n".join(out).rstrip("\n") + "\n")
' "$raw" "$out"
  fi
  rm -f "$raw"
  echo "$out: $(wc -l < "$out") lines"
}
openssh=https://raw.githubusercontent.com/openssh/openssh-portable/V_10_0_P2
doc OPENSSH-PROTOCOL "$openssh/PROTOCOL"
doc OPENSSH-KEY "$openssh/PROTOCOL.key"
# chacha20-poly1305@openssh.com: the packet cipher of fsfast-ssh, transport/.
doc OPENSSH-CHACHA "$openssh/PROTOCOL.chacha20poly1305"
# Its headings are underlined, not numbered, and a row cites a section by
# number: number them in order ("1. Background" ... "6. References"). A
# heading that already starts with a digit is left alone, so this can run
# again. A wrapped line of the body that starts with a number ("256 bit
# secret key.") would be read as a heading: it is joined to the line before.
python3 -c '
import re, sys
lines = open(sys.argv[1], encoding="utf-8").read().split("\n")
out, n = [], 0
for i, line in enumerate(lines):
    heading = line.strip() and i + 1 < len(lines) and re.fullmatch(r"-{3,}", lines[i + 1])
    if heading:
        n += 1
        if not line[0].isdigit():
            line = f"{n}. {line}"
    elif out and re.match(r"\d", line):
        out[-1] = out[-1].rstrip() + " " + line
        continue
    out.append(line)
open(sys.argv[1], "w", encoding="utf-8").write("\n".join(out))
' specs/text/OPENSSH-CHACHA.txt
doc SSH-AGENT https://www.ietf.org/archive/id/draft-ietf-sshm-ssh-agent-05.txt --paginated
# The ML-KEM and ECDH hybrid key exchange (mlkem768x25519-sha256), an
# Internet-Draft pinned to a revision; fsfast-ssh, kex/hybrid_mlkem.rs.
doc SSH-MLKEM https://www.ietf.org/archive/id/draft-ietf-sshm-mlkem-hybrid-kex-10.txt --paginated

# The kerchunk "References specification" (python/fsfast/_reference.py), pinned
# to a commit, with the project's licence (MIT), which asks that its notice
# travels with copies, appended. The text is reStructuredText with underlined
# headings: the three below the title are numbered, as above.
kerchunk=https://raw.githubusercontent.com/fsspec/kerchunk/37e8f9016509d0d2b93fb3fff5549312641311e5
if [ ! -s specs/text/KERCHUNK.txt ]; then
  curl -fsSL --max-time 120 -o specs/text/KERCHUNK.txt "$kerchunk/docs/source/spec.rst"
  licence=$(curl -fsSL --max-time 120 "$kerchunk/LICENSE")
  python3 -c '
import sys
lines = open(sys.argv[1], encoding="utf-8").read().rstrip("\n").split("\n")
n = 0
for i, line in enumerate(lines[:-1]):
    if line.strip() and lines[i + 1] and not lines[i + 1].strip("-"):
        n += 1
        lines[i] = f"{n}. {line}"
lines += ["", "4. Licence of this text", "-" * 23, "", sys.argv[2], ""]
open(sys.argv[1], "w", encoding="utf-8").write("\n".join(lines))
' specs/text/KERCHUNK.txt "$licence"
  echo "specs/text/KERCHUNK.txt: $(wc -l < specs/text/KERCHUNK.txt) lines"
fi
