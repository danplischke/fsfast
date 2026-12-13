#!/usr/bin/env python3
"""Tables of the slow-start A/B and network-check sweeps in this directory.

usage: summarize.py [DIR]   -> writes DIR/summary-table.md and DIR/summary.json
"""

import json
import sys
from pathlib import Path

D = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent)


def fmt(x, nd=3):
    return "" if x is None else f"{x:.{nd}f}"


def thr(x, unit, what="files"):
    if x is None:
        return ""
    if unit == "ops/s":
        return f"{x:,.0f} files/s" if what == "files" else f"{x:,.2f} ops/s"
    return f"{x:,.1f} {unit}"


def ab_rows(doc, label):
    rows = []
    for c in doc["cells"]:
        a = c["analysis"]
        cf = a["configs"]
        d, aa, af = cf["default"], cf.get("default-aa", {}), cf.get("build=after", {})
        v, va = af.get("vs_default") or {}, aa.get("vs_default") or {}
        nc = a.get("net_check") or {}
        rows.append(
            {
                "run": label,
                "profile": c["profile"],
                "cell": c["workload"],
                "unit": d.get("unit"),
                "before": d.get("throughput_median"),
                "after": af.get("throughput_median"),
                "ratio": v.get("ratio"),
                "lower": v.get("lower"),
                "aa_ratio": va.get("ratio"),
                "aa_lower": va.get("lower"),
                "limit_before": d.get("endpoint_limit_after_median"),
                "limit_after": af.get("endpoint_limit_after_median"),
                "requests_before": (d.get("requests") or {}).get("requests"),
                "requests_after": (af.get("requests") or {}).get("requests"),
                "errors": (d.get("errors") or 0) + (af.get("errors") or 0) + (aa.get("errors") or 0),
                "rounds": a["rounds_complete"],
                "contended": a["rounds_contended"],
                "capped": c["rounds_decision"].get("capped"),
                "link_bound": a.get("link_bound"),
                "link": d.get("link_utilisation"),
                "net_ok": nc.get("ok"),
                "net_min_ttfb_ms": None if nc.get("min_ttfb_us") is None else nc["min_ttfb_us"] / 1000,
                "load": a.get("loadavg_1m"),
                "builds": c.get("builds"),
            }
        )
    return rows


def net_rows(doc, label):
    rows = []
    for c in doc["cells"]:
        a = c["analysis"]
        nc = a.get("net_check") or {}
        cf = a["configs"]
        d, aa = cf["default"], cf.get("default-aa", {})
        rows.append(
            {
                "run": label,
                "target": doc["meta"]["target"],
                "profile": c["profile"],
                "cell": c["workload"],
                "rtt_ms": nc.get("rtt_us", 0) / 1000 if nc.get("rtt_us") else None,
                "floor_ms": nc.get("floor_us", 0) / 1000 if nc.get("floor_us") else None,
                "min_ttfb_ms": None if nc.get("min_ttfb_us") is None else nc["min_ttfb_us"] / 1000,
                "below": nc.get("iterations_below"),
                "ok": nc.get("ok"),
                "default": d.get("throughput_median"),
                "unit": d.get("unit"),
                "aa_ratio": (aa.get("vs_default") or {}).get("ratio"),
                "aa_lower": (aa.get("vs_default") or {}).get("lower"),
                "errors": (d.get("errors") or 0) + (aa.get("errors") or 0),
                "rounds": a["rounds_complete"],
                "contended": a["rounds_contended"],
            }
        )
    return rows


ab, net = [], []
for p in sorted(D.glob("sweep-*.json")):
    doc = json.loads(p.read_text())
    label = doc["meta"].get("label") or p.stem
    if any("builds" in c for c in doc["cells"]):
        ab += [dict(r, file=p.name) for r in ab_rows(doc, label)]
    else:
        net += [dict(r, file=p.name) for r in net_rows(doc, label)]

md = ["## A/B: current build ÷ ceb2b8c (one-sided 90% lower bounds)", ""]
md.append(
    "| run | profile | cell | before | after | ratio | lower 90% | A/A ratio (lower) "
    "| AIMD limit at end, before → after | requests (both) | rounds (contended) | notes |"
)
md.append("|---|---|---|---|---|---|---|---|---|---|---|---|")
for r in ab:
    notes = []
    if r["capped"]:
        notes.append("capped")
    if r["link_bound"]:
        notes.append(f"link-bound ({r['link']:.0%})")
    if r["errors"]:
        notes.append(f"{r['errors']} errors")
    if r["net_ok"] is False:
        notes.append("NET CHECK FAILED")
    req = (
        f"{r['requests_before']:.0f}"
        if r["requests_before"] == r["requests_after"]
        else f"{r['requests_before']:.0f} / {r['requests_after']:.0f}"
    )
    lb, la = r["limit_before"], r["limit_after"]
    md.append(
        f"| {r['run']} | {r['profile']} | {r['cell']} | {thr(r['before'], r['unit'])} | "
        f"{thr(r['after'], r['unit'])} | {fmt(r['ratio'])} | **{fmt(r['lower'])}** | "
        f"{fmt(r['aa_ratio'])} ({fmt(r['aa_lower'])}) | "
        f"{'' if lb is None else f'{lb:.0f}'} → {'' if la is None else f'{la:.0f}'} | {req} | "
        f"{r['rounds']} ({r['contended']}) | {', '.join(notes)} |"
    )
md += ["", "## Network check (current build; min per-op median TTFB vs 0.8 × RTT)", ""]
md.append("| target | profile | cell | floor | min TTFB | iterations below | check | default | A/A ratio (lower) | rounds (contended) | errors |")
md.append("|---|---|---|---|---|---|---|---|---|---|---|")
for r in net:
    md.append(
        f"| {r['target']} | {r['profile']} | {r['cell']} | {fmt(r['floor_ms'], 0)} ms | "
        f"{fmt(r['min_ttfb_ms'], 1)} ms | {r['below']} | {'pass' if r['ok'] else 'FAIL'} | "
        f"{thr(r['default'], r['unit'], 'ops')} | {fmt(r['aa_ratio'])} ({fmt(r['aa_lower'])}) | "
        f"{r['rounds']} ({r['contended']}) | {r['errors']} |"
    )
(D / "summary-table.md").write_text("\n".join(md) + "\n")
(D / "summary.json").write_text(json.dumps({"ab": ab, "net": net}, indent=1) + "\n")
print("\n".join(md))
