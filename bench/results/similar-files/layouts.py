"""Where the columns of Parquet files lie, for ``predict.py``.

    python layouts.py made OUT.json            # families of made-up files
    python layouts.py urls OUT.json NAME URL…  # footers of files on the web

``urls`` reads only the end of each file. Needs pyarrow. The output is ``{family: [{name, size, footer, groups: [[[column,
offset, length], …], …]}, …]}``, files in the order of their dates.
"""

from __future__ import annotations

import io
import json
import sys
import urllib.request
from pathlib import Path
from typing import Any

import pyarrow.parquet as pq


def layout(name: str, meta: Any, size: int) -> dict[str, Any]:
    groups = []
    for g in range(meta.num_row_groups):
        row = meta.row_group(g)
        chunks = []
        for c in range(row.num_columns):
            col = row.column(c)
            start = col.data_page_offset
            if col.has_dictionary_page and col.dictionary_page_offset:
                start = min(start, col.dictionary_page_offset)
            chunks.append([col.path_in_schema, start, col.total_compressed_size])
        groups.append(chunks)
    return {"name": name, "size": size, "footer": meta.serialized_size, "groups": groups}


def made() -> dict[str, list[dict[str, Any]]]:
    import numpy as np
    import pyarrow as pa

    def table(rng: Any, n: int) -> Any:
        ends = rng.integers(0, 60, size=n)
        text = rng.integers(97, 123, size=(n, 60), dtype="uint8").tobytes().decode()
        return pa.table(
            {
                "time": np.sort(rng.integers(0, 86_400_000, n)),
                "kind": rng.choice(["view", "click", "order"], n, p=[0.9, 0.09, 0.01]),
                "note": [text[60 * i : 60 * i + e] for i, e in enumerate(ends)],
                "amount": rng.gamma(2.0, 50.0, n).round(2),
                "gaps": pa.array(rng.random(n), mask=rng.random(n) < 0.95),
                "user": rng.integers(0, 50_000, n),
                "extra": rng.random(n),
                "score": rng.random(n),
            }
        )

    out: dict[str, list[dict[str, Any]]] = {}
    # name -> (how much the number of rows varies, rows per group)
    families = {
        "same number of rows": (0.0, 50_000),
        "rows vary by 10 %": (0.1, 50_000),
        "rows vary by half": (0.5, 50_000),
        "rows vary by half, one group": (0.5, 10_000_000),
    }
    for number, (family, (vary, group)) in enumerate(families.items()):
        files = []
        for day in range(10):
            rng = np.random.default_rng([number, day])
            rows = int(400_000 * (1 + vary * rng.uniform(-1, 1)))
            buf = io.BytesIO()
            pq.write_table(table(rng, rows), buf, row_group_size=group)
            meta = pq.read_metadata(io.BytesIO(buf.getvalue()))
            files.append(layout(f"day {day}", meta, len(buf.getvalue())))
        out[family] = files
    return out


def urls(family: str, names: list[str]) -> dict[str, list[dict[str, Any]]]:
    files, moved = [], 0
    for url in names:
        end, size = tail(url, 8)
        if end[4:] != b"PAR1":
            raise SystemExit(f"{url} is not a Parquet file")
        footer, _ = tail(url, int.from_bytes(end[:4], "little") + 8)
        moved += len(end) + len(footer)
        # A file of only a footer is enough to read the metadata.
        meta = pq.read_metadata(io.BytesIO(b"PAR1" + footer))
        files.append(layout(url.rsplit("/", 1)[-1], meta, size))
    print(f"{moved:,} bytes read")
    return {family: files}


def tail(url: str, n: int) -> tuple[bytes, int]:
    """The last ``n`` bytes of a file on the web, and its size."""
    request = urllib.request.Request(url, headers={"Range": f"bytes=-{n}"})
    with urllib.request.urlopen(request, timeout=60) as answer:
        if answer.status != 206:
            raise SystemExit(f"{url}: no partial reads, status {answer.status}")
        return answer.read(), int(answer.headers["Content-Range"].rsplit("/", 1)[1])


if __name__ == "__main__":
    kind, target, *rest = sys.argv[1:]
    doc = made() if kind == "made" else urls(rest[0], rest[1:])
    Path(target).write_text(json.dumps(doc))
    for family, files in doc.items():
        sizes = sorted(f["size"] for f in files)
        print(f"{family}: {len(files)} files, {sizes[0]:,} to {sizes[-1]:,} bytes")
