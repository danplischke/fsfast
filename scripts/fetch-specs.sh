#!/usr/bin/env bash
# Download the specifications that docs/specs/ lists but does not commit
# (their licenses do not allow redistribution) into docs/specs/.cache/,
# which git ignores.
#   scripts/fetch-specs.sh            fetch every docs/specs/*/fetch.tsv
#   scripts/fetch-specs.sh oss cos    fetch only these filesystems
# fetch.tsv: <url> TAB <path under .cache/<fs>/> TAB <html|pdf|raw>
#   html  converted to Markdown with pandoc: <name>.md (path ending in .md
#         or .html); the HTML itself is not kept
#   pdf   saved as-is plus a pdftotext -layout copy (<name>.txt); the text
#         copy marks it fetched, so the PDF itself may be deleted
#   raw   saved as-is
#   byteplus  a BytePlus/Volcengine docs page (a JavaScript app): the
#         page's embedded Markdown (window._ROUTER_DATA -> curDoc) is
#         extracted to <name>.md; the site sometimes serves a stub, so
#         the fetch is retried until the Markdown is there
# Existing files are kept; delete one to fetch it again.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
specs="$root/docs/specs"
cache="$specs/.cache"

if [ "$#" -gt 0 ]; then
  lists=()
  for fs in "$@"; do lists+=("$specs/$fs/fetch.tsv"); done
else
  shopt -s nullglob
  lists=("$specs"/*/fetch.tsv)
fi

# Pulls the current page's Markdown out of a BytePlus docs page.
byteplus_md='
import json, re, sys
h = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r"<script[^>]*>\s*window\._ROUTER_DATA\s*=\s*(.*?)</script>", h, re.S)
if not m: sys.exit("no router data")
d = json.loads(m.group(1).strip().rstrip(";"))
cur = None
def find(o):
    global cur
    if isinstance(o, dict):
        for k, v in o.items():
            if k == "curDoc" and isinstance(v, dict): cur = v
            elif k != "docListMap": find(v)
    elif isinstance(o, list):
        for v in o: find(v)
find(d)
if not cur: sys.exit("no curDoc")
md = cur.get("MDContent") or ""
if not md.strip():
    c = cur.get("Content") or ""
    if c and not c.lstrip().startswith("{"): md = c
if not md.strip(): sys.exit("no markdown")
md = re.sub(r"<span id=\"[^\"]*\"></span>\n?", "", md)
title = cur.get("EnTitle") or cur.get("Title")
open(sys.argv[2], "w", encoding="utf-8").write(f"<!-- Source: {sys.argv[3]} -->\n\n# {title}\n\n{md}\n")
'

fail=0
for list in "${lists[@]}"; do
  [ -f "$list" ] || { echo "no fetch list: $list" >&2; fail=1; continue; }
  fs="$(basename "$(dirname "$list")")"
  while IFS=$'\t' read -r url path kind; do
    [ -n "${url:-}" ] || continue
    case "$url" in \#*) continue ;; esac
    case "$path" in /*|*..*) echo "skip $path: outside the cache" >&2; fail=1; continue ;; esac
    out="$cache/$fs/$path"
    # The file that marks the entry as fetched: the Markdown for pages.
    done_file="$out"
    case "$kind" in
      html|byteplus) done_file="${out%.html}"; done_file="${done_file%.md}.md" ;;
      pdf) done_file="${out%.pdf}.txt" ;;
    esac
    if [ -s "$done_file" ]; then echo "have  $fs/$path"; continue; fi
    mkdir -p "$(dirname "$out")"
    if [ "$kind" = byteplus ]; then
      ok=0
      for _ in 1 2 3 4 5; do
        if curl -fsSL --max-time 120 -o "$out.part" "$url" &&
           python3 -c "$byteplus_md" "$out.part" "$done_file" "$url"; then ok=1; break; fi
        sleep 2
      done
      rm -f "$out.part"
      if [ "$ok" = 1 ]; then echo "got   $fs/$path"
      else echo "FAIL  $fs/$path <- $url" >&2; fail=1; fi
      continue
    fi
    if ! curl -fsSL --retry 2 --max-time 120 -o "$out.part" "$url"; then
      echo "FAIL  $fs/$path <- $url" >&2; rm -f "$out.part"; fail=1; continue
    fi
    case "$kind" in
      html) pandoc -f html -t gfm --wrap=none "$out.part" -o "$done_file"; rm -f "$out.part" ;;
      pdf) mv "$out.part" "$out"; pdftotext -layout "$out" "${out%.pdf}.txt" ;;
      raw|"") mv "$out.part" "$out" ;;
      *) echo "unknown kind $kind for $path" >&2; fail=1 ;;
    esac
    echo "got   $fs/$path"
  done < "$list"
done
exit "$fail"
