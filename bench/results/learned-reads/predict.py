"""Do the reads of one file predict those of the next?

    python predict.py LAYOUTS.json…

For every file and the one before it: the pieces a program reads that wants
some columns, and what each way of guessing would fetch, given the pieces of
the earlier file, the sizes of both and what was read of this one so far. Prints
how many of the bytes wanted were guessed and how many bytes were fetched in
vain, per byte wanted. The plan asks for at least 80 % and at most 20 %.
Standard library only.
"""

from __future__ import annotations

import json
import random
import statistics
import sys
from collections.abc import Iterator
from typing import Any

Piece = tuple[int, int]
#: Pieces that are fetched at the same time.
AHEAD = 4


def pieces(file: dict[str, Any], wanted: set[str]) -> list[Piece]:
    """(start, end) of what is read after the footer, as pyarrow joins it:
    gaps up to 8 KiB are read along."""
    out: list[Piece] = []
    for group in file["groups"]:
        for name, start, length in sorted(group, key=lambda c: c[1]):
            if name.split(".")[0] not in wanted:
                continue
            if out and start - out[-1][1] <= 8192:
                out[-1] = (out[-1][0], start + length)
            else:
                out.append((start, start + length))
    return out


def widened(start: float, end: float, size: int, margin: float) -> Piece:
    more = max(4096.0, (end - start) * margin)
    return max(0, int(start - more)), min(size, int(end + more))


# Each guesses piece ``n`` of the new file when ``n - AHEAD`` and the ones
# before it were read (at least the first).


def same_place(old: list[Piece], k: float, new: list[Piece], n: int) -> Piece:
    return old[n]


def scaled(old: list[Piece], k: float, new: list[Piece], n: int) -> Piece:
    return int(old[n][0] * k), int(old[n][1] * k)


def steps(old: list[Piece], k: float, new: list[Piece], n: int) -> Piece:
    """The distance the old file had, from the last piece read here."""
    last = max(0, n - AHEAD)
    shift = new[last][0] - old[last][0]
    return old[n][0] + shift, old[n][1] + shift


GUESSES = {
    "same place": same_place,
    "scaled by size": scaled,
    "same distances from the last read": steps,
}


def joined(parts: list[Piece]) -> list[Piece]:
    out: list[Piece] = []
    for a, b in sorted(p for p in parts if p[0] < p[1]):
        if out and a <= out[-1][1]:
            out[-1] = (out[-1][0], max(b, out[-1][1]))
        else:
            out.append((a, b))
    return out


def score(wanted: list[Piece], guessed: list[Piece]) -> tuple[float, float]:
    """Parts of the bytes wanted: guessed, and fetched in vain. A piece counts
    as guessed only when all of it is there: else the program waits anyway."""
    total = sum(b - a for a, b in wanted)
    guessed = joined(guessed)
    useful = sum(max(0, min(b, d) - max(a, c)) for a, b in wanted for c, d in guessed)
    whole = sum(b - a for a, b in wanted if any(c <= a and b <= d for c, d in guessed))
    return whole / total, (sum(d - c for c, d in guessed) - useful) / total


def queries(columns: list[str]) -> Iterator[set[str]]:
    rng = random.Random(1)
    for count in (1, 2, 3):
        for _ in range(8):
            yield set(rng.sample(columns, min(count, len(columns))))


def main(paths: list[str]) -> None:
    families: dict[str, list[dict[str, Any]]] = {}
    for path in paths:
        with open(path) as f:
            families.update(json.load(f))
    print("| files | guess | margin | bytes guessed | fetched in vain |")
    print("|---|---|---|---|---|")
    for family, files in families.items():
        columns = sorted({c[0].split(".")[0] for c in files[0]["groups"][0]})
        for name, guess in GUESSES.items():
            for margin in (0.02, 0.08, 0.25):
                hits, waste = [], []
                for before, now in zip(files, files[1:]):
                    k = now["size"] / before["size"]
                    for wanted in queries(columns):
                        old, new = pieces(before, wanted), pieces(now, wanted)
                        if len(new) < 2:
                            continue
                        got = [
                            widened(*guess(old, k, new, n), now["size"], margin)
                            for n in range(1, min(len(old), len(new)))
                        ]
                        hit, vain = score(new[1:], got)
                        hits.append(hit)
                        waste.append(vain)
                if hits:
                    print(
                        f"| {family} | {name} | {margin:.0%} "
                        f"| {statistics.mean(hits):.0%} | {statistics.mean(waste):.0%} |"
                    )


if __name__ == "__main__":
    main(sys.argv[1:])
