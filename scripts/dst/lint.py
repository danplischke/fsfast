#!/usr/bin/env python3
"""Grep lint for the determinism contract (docs/dst/contract.md).

Reports uses of APIs that the deterministic simulation cannot control
(real clocks, unseeded randomness, direct spawns, direct file and network
access, process identity, environment reads, process-global state, unbiased
`select!`, iteration over default-hashed maps, fork-unsafe parking in the
Python bridge) in fsfast's production code.

It complements clippy's `disallowed-methods`/`disallowed-types`
(scripts/dst/clippy.toml): it needs no build, sees through macros and `use`
renames only partially, and covers rules clippy cannot express.

Warn-only by default: findings are printed and the exit status is 0. A
crate listed in scripts/dst/deny-crates.txt is deny-level: any finding in it
makes the exit status 1. `--deny-all` makes every finding fatal (for local
use).

Suppressing a finding:
* line waiver: a comment `dst-allow(<rule>): <reason>` on the same line or
  the line above;
* file allowance: a `<path> <rule|*>` line in scripts/dst/lint-allow.txt
  (the seam modules themselves).

Test code is not checked: `tests/`, `benches/`, `examples/` directories,
files named `tests.rs`, and items under a `#[cfg(test)]` attribute.
"""

from __future__ import annotations

import argparse
import fnmatch
import os
import re
import sys
from collections import Counter
from dataclasses import dataclass

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HERE = os.path.join(ROOT, "scripts", "dst")


@dataclass(frozen=True)
class Rule:
    name: str
    pattern: re.Pattern[str]
    message: str
    # Only check files whose repo-relative path matches one of these globs.
    only: tuple[str, ...] = ()


def r(name: str, pattern: str, message: str, only: tuple[str, ...] = ()) -> Rule:
    return Rule(name, re.compile(pattern), message, only)


RULES: list[Rule] = [
    r("monotonic-time", r"\bstd::time::Instant\b|(?<![:\w])Instant::now\(\)",
      "std::time::Instant does not follow virtual time; use tokio::time::Instant "
      "(fsfast_core::clock::monotonic_now)"),
    r("wall-time", r"\bSystemTime::now\s*\(",
      "use fsfast_core::clock::wall_now()"),
    r("randomness",
      r"\bfastrand::(?!Rng::with_seed)\w+|\bgetrandom::|\baws_lc_rs::rand\b|\brand::(rng|thread_rng|random)\b"
      r"|\bRandomState::new\b|\bOsRng\b",
      "use fsfast_core::entropy::{u64, u64_in, fill, fill_secure}"),
    r("process-identity", r"\bstd::process::id\b|\bgetuid\b|/etc/passwd",
      "inject user/home through the options struct; use the entropy seam for unique names"),
    r("environment", r"\b(std::)?env::(var|var_os|vars|vars_os)\s*\(",
      "read the environment through the backend's environment seam"),
    r("network-connect", r"\bTcpStream::connect\b|\blookup_host\b|\bUdpSocket::bind\b",
      "connect through the backend's connector seam"),
    r("local-files", r"\b(std|tokio)::fs::",
      "use fsfast_core::localio (or fsfast-local's Sys trait)"),
    r("threads",
      r"\bstd::thread::(spawn|Builder)\b|\btokio::task::spawn_blocking\b|(?<!blocking)::spawn_blocking\s*\("
      r"|\btask::spawn_blocking\s*\(|\.spawn_blocking\s*\(",
      "use fsfast_core::blocking::{blocking, spawn_blocking, spawn_thread}"),
    r("task-spawn", r"\btokio::(task::)?spawn\s*\(|\.spawn\s*\(\s*(async\b|\w+\s*\()",
      "use fsfast_core::task::{spawn, spawn_on, spawn_into}"),
    r("global-state",
      r"^\s*(pub(\([^)]*\))?\s+)?static\s+(mut\s+)?[A-Z_0-9]+\s*:\s*[^=]*\b(Atomic\w+|Mutex|RwLock|OnceLock|OnceCell|LazyLock|Lazy)\b",
      "process-global state; make it per-instance (or justify with a waiver)"),
    r("thread-local", r"\bthread_local!\s*\{",
      "per-thread state survives between worlds on a reused thread; justify with a waiver"),
    r("fork-safety", r"\bthread::park\b|\.recv\(\)|\bmpsc::",
      "not fork-safe on Apple platforms; use the bridge's crate::sync waker",
      only=("crates/fsfast-py/src/*",)),
]

SELECT = re.compile(r"\btokio::select!\s*\{|(?<![:\w])select!\s*\{")
BIASED = re.compile(r"^\s*biased\s*;")
HASH_DECL = re.compile(r"\b(\w+)\s*:\s*(?:std::collections::)?Hash(?:Map|Set)\s*<(?![^>]*,\s*\w*Build)")
HASH_LET = re.compile(r"\blet\s+(?:mut\s+)?(\w+)\s*(?::\s*Hash(?:Map|Set)\b[^=]*)?=\s*(?:std::collections::)?Hash(?:Map|Set)::")
WAIVER = re.compile(r"dst-allow\(([\w,* -]+)\)")
STD_INSTANT_USE = re.compile(r"\buse\s+std::time::(Instant\b|\{[^}]*\bInstant\b)")
TEST_MOD = re.compile(r"^\s*#\[cfg\(test\)\]")
COMMENT = re.compile(r"^\s*//")


def load_allow() -> list[tuple[str, str]]:
    out = []
    path = os.path.join(HERE, "lint-allow.txt")
    if os.path.exists(path):
        for line in open(path, encoding="utf-8"):
            line = line.split("#", 1)[0].strip()
            if line:
                glob, rule = line.split()
                out.append((glob, rule))
    return out


def load_deny() -> set[str]:
    path = os.path.join(HERE, "deny-crates.txt")
    if not os.path.exists(path):
        return set()
    return {
        l.split("#", 1)[0].strip()
        for l in open(path, encoding="utf-8")
        if l.split("#", 1)[0].strip()
    }


def production_files() -> list[str]:
    files = []
    crates = os.path.join(ROOT, "crates")
    for dirpath, dirnames, filenames in os.walk(crates):
        rel = os.path.relpath(dirpath, ROOT)
        parts = rel.split(os.sep)
        dirnames[:] = sorted(
            d for d in dirnames
            if d not in ("tests", "benches", "examples", "target", "fuzz", "corpus")
        )
        if len(parts) >= 3 and parts[2] != "src":
            continue
        for f in sorted(filenames):
            if f.endswith(".rs") and f != "tests.rs":
                files.append(os.path.join(rel, f))
    return files


def strip_strings(line: str) -> str:
    """Drop the trailing `//` comment (crudely: not inside a string)."""
    out, in_str, i = [], False, 0
    while i < len(line):
        c = line[i]
        if c == '"' and (i == 0 or line[i - 1] != "\\"):
            in_str = not in_str
        if not in_str and line.startswith("//", i):
            break
        out.append(c)
        i += 1
    return "".join(out)


@dataclass
class Finding:
    path: str
    line: int
    rule: str
    message: str
    text: str

    @property
    def crate(self) -> str:
        return self.path.split("/")[1]


def allowed(path: str, rule: str, allow: list[tuple[str, str]]) -> bool:
    return any(fnmatch.fnmatch(path, g) and (rl in ("*", rule)) for g, rl in allow)


def waived(lines: list[str], idx: int, rule: str) -> bool:
    for j in (idx, idx - 1):
        if 0 <= j < len(lines):
            m = WAIVER.search(lines[j])
            if m and any(x.strip() in ("*", rule) for x in m.group(1).split(",")):
                return True
    return False


def check_file(path: str, allow: list[tuple[str, str]]) -> list[Finding]:
    with open(os.path.join(ROOT, path), encoding="utf-8") as fh:
        lines = fh.read().split("\n")
    # Blank out `#[cfg(test)]` items (test modules and test-only helpers),
    # by brace matching from the attribute.
    i = 0
    while i < len(lines):
        if TEST_MOD.match(lines[i]):
            depth, opened, j = 0, False, i
            while j < len(lines):
                code = strip_strings(lines[j])
                depth += code.count("{") - code.count("}")
                opened = opened or "{" in code
                if (opened and depth <= 0) or (not opened and code.rstrip().endswith(";")):
                    break
                j += 1
            for k in range(i, min(j + 1, len(lines))):
                lines[k] = ""
            i = j
        i += 1
    findings: list[Finding] = []

    def add(i: int, rule: str, msg: str) -> None:
        if allowed(path, rule, allow) or waived(lines, i, rule):
            return
        findings.append(Finding(path, i + 1, rule, msg, lines[i].strip()))

    hashed: set[str] = set()
    for l in lines:
        code = strip_strings(l)
        for m in HASH_DECL.finditer(code):
            hashed.add(m.group(1))
        for m in HASH_LET.finditer(code):
            hashed.add(m.group(1))
    iter_re = None
    if hashed:
        names = "|".join(sorted(map(re.escape, hashed)))
        iter_re = re.compile(
            rf"\b(?:self\.)?({names})\s*\.\s*(iter|iter_mut|keys|values|values_mut|drain|into_iter|retain)\s*\("
            rf"|\bfor\s+.+\s+in\s+&?(?:mut\s+)?(?:self\.)?({names})\b"
        )

    # A bare `Instant::now()` is only std's when `Instant` comes from std.
    std_instant = any(STD_INSTANT_USE.search(l) for l in lines)

    for i, l in enumerate(lines):
        if COMMENT.match(l):
            continue
        code = strip_strings(l)
        for rule in RULES:
            if rule.only and not any(fnmatch.fnmatch(path, g) for g in rule.only):
                continue
            m = rule.pattern.search(code)
            if not m:
                continue
            if rule.name == "monotonic-time" and m.group(0).startswith("Instant") and not std_instant:
                continue
            add(i, rule.name, rule.message)
        if SELECT.search(code):
            body = "\n".join(lines[i + 1:i + 4])
            if not any(BIASED.match(x) for x in lines[i + 1:i + 4]) and "dst: order-independent" not in body:
                add(i, "select-unbiased",
                    "unbiased select!: add `biased;` or a `// dst: order-independent` comment saying why")
        if iter_re and iter_re.search(code) and not any(".sort" in x for x in lines[i:i + 3]):
            add(i, "hash-iteration",
                "iteration over a default-hashed map/set; use BTreeMap or sort before acting")
    return findings


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--deny-all", action="store_true", help="fail on any finding")
    ap.add_argument("--summary", action="store_true", help="print only the per-crate summary")
    ap.add_argument("--github", action="store_true", help="emit GitHub ::warning annotations")
    ap.add_argument("paths", nargs="*", help="limit to these repo-relative path prefixes")
    args = ap.parse_args()

    allow = load_allow()
    deny = load_deny()
    files = production_files()
    if args.paths:
        files = [f for f in files if any(f.startswith(p.rstrip("/")) for p in args.paths)]
    findings = [f for path in files for f in check_file(path, allow)]

    fatal = 0
    for f in findings:
        is_fatal = args.deny_all or f.crate in deny
        fatal += is_fatal
        if not args.summary:
            level = "error" if is_fatal else "warning"
            if args.github:
                print(f"::{level} file={f.path},line={f.line},title=dst-lint {f.rule}::{f.message}")
            else:
                print(f"{f.path}:{f.line}: {level}[{f.rule}] {f.message}\n    {f.text}")

    by_crate = Counter((f.crate, f.rule) for f in findings)
    print(f"\ndst-lint: {len(findings)} finding(s) in {len(files)} files "
          f"({fatal} at deny level; deny-level crates: {', '.join(sorted(deny)) or 'none'})")
    crates = sorted({c for c, _ in by_crate})
    for c in crates:
        parts = ", ".join(f"{rule} {n}" for (cc, rule), n in sorted(by_crate.items()) if cc == c)
        print(f"  {c}: {parts}")
    return 1 if fatal else 0


if __name__ == "__main__":
    sys.exit(main())
