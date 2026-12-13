#!/usr/bin/env python3
"""Table of the A/B small-file sweeps in this directory (summary.md/.json).

    python bench/results/small-file/summarize_ab.py
"""

import glob
import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
ORDER = ["s3", "gcs", "azure", "smb", "sftp"]


def rows():
    out = []
    for f in sorted(glob.glob(f"{HERE}/sweep-*-ab-*.json")):
        d = json.load(open(f))
        t = d["meta"]["target"]
        for c in d["cells"]:
            a = c["analysis"]["configs"]
            dflt, aa, af = a["default"], a["default-aa"], a["build=after"]
            vs, vsa = af.get("vs_default") or {}, aa.get("vs_default") or {}
            rd = c.get("rounds_decision") or {}
            nc = c["analysis"].get("net_check") or {}
            req = lambda e: {k: e.get(k) for k in ("get", "put", "list", "free")}  # noqa: E731
            out.append({
                "doc": os.path.basename(f)[:-5],
                "target": t,
                "profile": c["profile"],
                "workload": c["workload"],
                "rtt_s": c["rtt_s"],
                "rounds": c["analysis"].get("rounds_complete"),
                "capped": bool(rd.get("capped") or rd.get("target_missed")),
                "before_files_s": dflt.get("throughput_median"),
                "after_files_s": af.get("throughput_median"),
                "ratio": vs.get("ratio"),
                "lower90": vs.get("lower"),
                "aa_ratio": vsa.get("ratio"),
                "aa_lower90": vsa.get("lower"),
                "requests_per_iter_before": dflt.get("requests"),
                "requests_per_iter_after": af.get("requests"),
                "errors_after": af.get("errors"),
                "net_check_ok": nc.get("ok"),
                "net_check_min_ttfb_us": nc.get("min_ttfb_us"),
                "rounds_contended": c["analysis"].get("rounds_contended"),
                "builds": c.get("builds"),
            })
    out.sort(key=lambda r: (ORDER.index(r["target"]), r["profile"], r["workload"]))
    return out


def fmt_req(rq, files):
    if not rq:
        return "-"
    parts = [f"{v / files:g} {k.upper()}" for k, v in rq.items() if v and k in ("get", "put", "list", "free")]
    return " + ".join(parts) or "0"


def main():
    rs = rows()
    json.dump(rs, open(f"{HERE}/summary.json", "w"), indent=1)
    L = ["| backend | profile | cell | before files/s | after files/s | ratio | lower 90% | A/A ratio (lower) | requests per file (both) | files per RTT before → after | rounds | notes |",
         "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in rs:
        n = 200
        notes = ["repeat"] if "repeat" in r["doc"] else []
        if r["capped"]:
            notes.append("capped")
        if r["net_check_ok"] is False:
            notes.append("no TTFB (net check n/a)" if r["net_check_min_ttfb_us"] is None else "NET CHECK FAILED")
        if r["errors_after"]:
            notes.append(f"{r['errors_after']} errors")
        same = r["requests_per_iter_before"] == r["requests_per_iter_after"]
        L.append(
            f"| {r['target']} | {r['profile']} | {r['workload']} | {r['before_files_s']:,.0f} | {r['after_files_s']:,.0f} | "
            f"{r['ratio']:.3f} | **{r['lower90']:.3f}** | {r['aa_ratio']:.3f} ({r['aa_lower90']:.3f}) | "
            f"{fmt_req(r['requests_per_iter_after'], n)}{'' if same else ' (differs: ' + fmt_req(r['requests_per_iter_before'], n) + ' before)'} | "
            f"{r['before_files_s'] * r['rtt_s']:.0f} → {r['after_files_s'] * r['rtt_s']:.0f} | {r['rounds']} | {', '.join(notes)} |")
    md = "\n".join(L) + "\n"
    open(f"{HERE}/summary-table.md", "w").write(md)
    print(md)


if __name__ == "__main__":
    main()
