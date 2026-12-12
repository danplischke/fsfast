"""Tests of the sweep statistics, planner and harness (no services needed).

.venv/bin/python -m pytest bench/test_sweep.py -q
"""

from __future__ import annotations

import itertools
import json
import math
import random
import statistics
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import sweep
import sweepstats as st

# ---------------------------------------------------------------------------
# Student's t


@pytest.mark.parametrize(
    ("p", "df", "want"),
    [
        (0.95, 1, 6.313752),
        (0.95, 10, 1.812461),
        (0.90, 5, 1.475884),
        (0.975, 30, 2.042272),
        (0.90, 2, 1.885618),
        (0.99, 3, 4.540703),
    ],
)
def test_t_ppf_matches_tables(p: float, df: int, want: float) -> None:
    assert st.t_ppf(p, df) == pytest.approx(want, abs=2e-6)
    assert st.t_ppf(1 - p, df) == pytest.approx(-want, abs=2e-6)


def test_t_ppf_approaches_normal() -> None:
    assert st.t_ppf(0.9, 10_000) == pytest.approx(st.z_ppf(0.9), abs=1e-3)
    assert st.t_cdf(0.0, 3) == pytest.approx(0.5)


# ---------------------------------------------------------------------------
# the paired test


def test_known_ratio_without_noise() -> None:
    old = [1.0, 2.0, 1.5, 3.0]
    new = [t / 1.25 for t in old]  # 25% more throughput in every pair
    e = st.paired_ratio(new, old)
    assert e.ratio == pytest.approx(1.25)
    assert e.lower == pytest.approx(1.25)
    assert e.sd_log == pytest.approx(0.0, abs=1e-12)
    assert e.passes(0.95)


def test_identical_samples_give_a_bound_of_one() -> None:
    old = [1.0, 1.1, 0.9, 1.05, 0.97]
    e = st.paired_ratio(list(old), old)
    assert e.ratio == pytest.approx(1.0)
    assert e.lower == pytest.approx(1.0)
    assert e.passes(0.95)


def test_identical_samples_with_noise_bound_near_one() -> None:
    rng = random.Random(1)
    old = [1.0 + rng.gauss(0, 0.01) for _ in range(30)]
    new = [1.0 + rng.gauss(0, 0.01) for _ in range(30)]
    e = st.paired_ratio(new, old)
    assert 0.98 < e.lower < 1.0 < e.hi_ci
    assert e.passes(0.95)


def test_ten_percent_slower_fails_the_095_bound() -> None:
    rng = random.Random(7)
    old = [1.0 * math.exp(rng.gauss(0, 0.02)) for _ in range(12)]
    new = [t * 1.10 * math.exp(rng.gauss(0, 0.02)) for t in old]  # 10% slower
    e = st.paired_ratio(new, old)
    assert e.ratio == pytest.approx(1 / 1.10, rel=0.03)
    assert e.lower < 0.95
    assert not e.passes(0.95)
    # the bootstrap cross-check agrees
    b = st.bootstrap_ratio(new, old)
    assert not b.passes(0.95)


def test_pairing_cancels_round_to_round_drift() -> None:
    # A shared drift per round (load) of +-30% would swamp unpaired
    # comparisons; paired log ratios see only the 2% true difference.
    rng = random.Random(3)
    drift = [math.exp(rng.uniform(-0.3, 0.3)) for _ in range(8)]
    old = [1.0 * d for d in drift]
    new = [0.98 * d for d in drift]  # new is 2% faster in every round
    e = st.paired_ratio(new, old)
    assert e.ratio == pytest.approx(1 / 0.98)
    assert e.lower == pytest.approx(1 / 0.98)


def test_small_n_never_passes_silently() -> None:
    e = st.paired_ratio([0.5], [1.0])
    assert e.n == 1 and e.lower is None and not e.passes(0.95)
    assert st.bootstrap_ratio([0.5], [1.0]).lower is None
    with pytest.raises(ValueError):
        st.paired_ratio([], [])
    with pytest.raises(ValueError):
        st.paired_ratio([1.0, 2.0], [1.0])
    with pytest.raises(ValueError):
        st.paired_ratio([0.0, 1.0], [1.0, 1.0])
    # n = 2 is allowed but wide: t_{0.9,1} = 3.08
    two = st.paired_ratio([1.0, 1.0], [1.05, 0.95])
    assert two.lower is not None and two.lower < 0.95 < two.ratio


def test_bootstrap_is_deterministic_and_close_to_t() -> None:
    rng = random.Random(11)
    old = [math.exp(rng.gauss(0, 0.05)) for _ in range(40)]
    new = [t * math.exp(rng.gauss(-0.03, 0.05)) for t in old]
    a = st.bootstrap_ratio(new, old)
    b = st.bootstrap_ratio(new, old)
    t = st.paired_ratio(new, old)
    assert a == b
    assert a.lower == pytest.approx(t.lower, rel=0.01)


# ---------------------------------------------------------------------------
# run-count selection and calibration


def test_rounds_needed() -> None:
    # sd 0.05 per pair, target +-3%: about (1.7 * 0.05 / 0.0296)^2 ~ 9-10
    n = st.rounds_needed(0.05, 0.03)
    assert 8 <= n <= 11
    h = st.t_ppf(0.95, n - 1) * 0.05 / math.sqrt(n)
    assert h <= math.log1p(0.03)
    h_prev = st.t_ppf(0.95, n - 2) * 0.05 / math.sqrt(n - 1)
    assert h_prev > math.log1p(0.03)
    assert st.rounds_needed(0.0, 0.03) == 2
    assert st.rounds_needed(0.0, 0.03, n_min=4) == 4
    assert st.rounds_needed(1.0, 0.03, n_max=50) == 51  # unreachable


def test_choose_blocks_reports_caps() -> None:
    # (was test_choose_rounds_reports_caps: run counts are now blocks of
    # two rounds, planned for power against the margin from an upper
    # confidence limit of the pilot sd, and for the CI target)
    d = st.choose_blocks([0.001, 0.002], 3, 0.03, 6, 100)
    assert d.planned == 3 and not d.capped  # the pilot already suffices
    d = st.choose_blocks([0.001, 0.02], 3, 0.03, 50, 100)
    assert d.planned == d.needed and d.needed > 3 and not d.capped
    assert d.needed == max(d.needed_power, d.needed_ci)
    d = st.choose_blocks([0.2], 3, 0.03, 6, 100)
    assert d.capped and d.planned == 6 and d.needed > 6 and "max_rounds" in d.reason
    d = st.choose_blocks([0.2], 3, 0.03, 6, 4)
    assert d.capped and d.planned == 4 and "time budget" in d.reason
    d = st.choose_blocks([0.2], 3, 0.03, 6, 1)
    assert d.planned == 3  # never fewer than the pilot
    d = st.choose_blocks([None], 3, 0.03, 6, 100)
    assert d.planned == 3 and not d.capped
    assert d.to_json()["rounds"] == 6


def test_calibration_helpers() -> None:
    # deadband shrinks with sqrt(n)
    a, b = st.deadband_from_noise(0.04, 1), st.deadband_from_noise(0.04, 16)
    assert a == pytest.approx(math.expm1(1.6449 * 0.04), rel=1e-3)
    assert b == pytest.approx(math.expm1(1.6449 * 0.01), rel=1e-3)
    n = st.samples_to_detect(0.04, 0.05)
    assert n == math.ceil(((1.6449 + 0.8416) * 0.04 / math.log(1.05)) ** 2)
    assert st.samples_to_detect(0.0, 0.05) == 1


# ---------------------------------------------------------------------------
# ladder, interleaving, planner


def test_ladder() -> None:
    assert st.ladder(4, 16) == [4, 6, 8, 11, 16]
    mib = 1 << 20
    assert st.ladder(8 * mib, 32 * mib, quantum=mib) == [
        8 * mib,
        11 * mib,
        16 * mib,
        23 * mib,
        32 * mib,
    ]
    assert st.ladder_around(8, 1, 1) == [6, 8, 11]
    assert st.ladder(5, 5) == [5]
    with pytest.raises(ValueError):
        st.ladder(0, 4)
    with pytest.raises(ValueError):
        st.ladder(8, 4)


def test_round_order_interleaves() -> None:
    # (changed: the order is a seeded random permutation per block of two
    # rounds and its mirror, no longer a rotation; review finding S3)
    orders = [st.round_order(3, r, seed=1) for r in range(6)]
    for o in orders:
        assert sorted(o) == [0, 1, 2]
    for k in range(0, 6, 2):
        assert orders[k + 1] == orders[k][::-1]  # ABC CBA
    # within a block every config's positions sum to n - 1
    for k in range(0, 6, 2):
        for cfg in range(3):
            assert orders[k].index(cfg) + orders[k + 1].index(cfg) == 2
    # never two whole blocks of one config
    two = st.round_order(2, 0) + st.round_order(2, 1)
    assert two in ([0, 1, 1, 0], [1, 0, 0, 1])


def test_knob_parsing_and_grid() -> None:
    k = sweep.parse_knob("request_size=4M:16M")
    assert (k.where, k.name) == ("fs", "request_size")
    assert [v >> 20 for v in k.values] == [4, 5, 8, 11, 16] or k.values[0] == 4 << 20
    assert k.values[0] == 4 << 20 and k.values[-1] == 16 << 20 and len(k.values) == 5
    assert sweep.parse_knob("cache.request_size=64K,1M").values == (64 << 10, 1 << 20)
    assert sweep.parse_knob("block_size=8M").where == "open"
    assert sweep.parse_knob("open.cache_type=readahead,blockcache").values == (
        "readahead",
        "blockcache",
    )
    assert sweep.parse_knob("max_concurrency=10~1").values == (7, 10, 14)
    with pytest.raises(ValueError):
        sweep.parse_knob("request_size")
    knobs = [sweep.parse_knob("a=1,2"), sweep.parse_knob("cache.b=3,4,5")]
    g = sweep.grid(knobs)
    assert [c.id for c in g[:2]] == ["default", "default-aa"]
    assert g[0].is_default and g[1].control
    assert len(g) == 2 + 6
    assert g[2].fs == {"a": 1} and g[2].cache == {"b": 3}
    assert sweep.Config.from_json(g[2].to_json()) == g[2]
    assert len(sweep.grid(knobs, aa=False)) == 7
    with pytest.raises(ValueError):
        sweep.grid([sweep.parse_knob(f"k{i}=1,2") for i in range(4)])
    with pytest.raises(ValueError):
        sweep.grid([sweep.parse_knob("a=1"), sweep.parse_knob("fs.a=2")])


def test_planner_estimate() -> None:
    sc = sweep.SCALES["default"]
    plan = sweep.build_plan(["none"], ["W1r", "W2", "W6"], 4, 10, sc, {})
    assert [c.workload for c in plan] == ["W1r", "W2", "W6"]
    # the large object is set up once per profile, for its first user only
    assert plan[0].setup_s > 0 and plan[1].setup_s == 0
    c = plan[0]
    assert c.seconds == pytest.approx(c.setup_s + 4 * 11 * c.iter_s)
    assert st.plan_seconds(plan) == pytest.approx(sum(x.seconds for x in plan))
    # measured estimates win over the model
    plan2 = sweep.build_plan(["none"], ["W2"], 2, 3, sc, {("none", "W2"): 7.0})
    assert plan2[0].iter_s == 7.0
    assert plan2[0].seconds == pytest.approx(plan2[0].setup_s + 2 * 4 * 7.0)
    # RTT costs time
    lo = sweep.iter_model("W6", sc, 0.0, None)
    hi = sweep.iter_model("W6", sc, 0.08, 12.5e6)
    assert hi > 10 * lo
    assert st.budget_rounds(100.0, 4, 5.0, 3) == 8


def test_budget_refusal(tmp_path: Path) -> None:
    # 1 s of budget cannot hold this plan: refused before anything starts
    rc = sweep.main(
        [
            "--target",
            "memory",
            "--scale",
            "default",
            "-w",
            "W1r,W6",
            "--budget",
            str(1 / 60),
            "--out",
            str(tmp_path),
        ]
    )
    assert rc == 2
    assert not list(tmp_path.iterdir())
    assert (
        sweep.main(
            [
                "--target",
                "memory",
                "--scale",
                "default",
                "--plan",
                "--out",
                str(tmp_path),
            ]
        )
        == 0
    )
    assert not list(tmp_path.iterdir())


def test_analyse_cell_flags_errors_and_noise() -> None:
    # (changed: n counts blocks of two rounds; a config with a failed
    # iteration fails its verdict, review finding S1)
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    rounds = []
    for r in range(8):
        res = {}
        for c in cfgs:
            t = 1.0 + 0.01 * r
            if c.id.startswith("cache"):
                t *= 0.8
            res[c.id] = {
                "time_s": t,
                "cpu_s": 0.1,
                "useful_bytes": 10 << 20,
                "ops": 1,
                "stats": {
                    "get": 2,
                    "put": 0,
                    "list": 0,
                    "free": 0,
                    "requests": 2,
                    "bytes_fetched": 12 << 20,
                },
            }
        rounds.append(
            {
                "round": r,
                "results": res,
                "loadavg_before": [1.0],
                "loadavg_after": [2.0],
            }
        )
    rounds[7]["results"]["default-aa"] = {"error": "boom"}
    cell = {"workload": "W1r", "configs": [c.to_json() for c in cfgs], "rounds": rounds}
    a = sweep.analyse_cell(cell, 0.03, 0.90)
    assert a["rounds_complete"] == 7 and a["rounds_with_errors"] == 1
    assert a["configs"]["default-aa"]["errors"] == 1
    assert a["configs"]["default-aa"]["n"] == 3
    assert a["configs"]["default-aa"]["passes"] is False
    assert a["configs"]["cache.request_size=1M"]["n"] == 4
    e = a["configs"]["cache.request_size=1M"]
    assert e["vs_default"]["ratio"] == pytest.approx(1.25)
    assert e["passes"]
    assert e["bytes"]["amplification"] == pytest.approx(1.2)
    assert e["bytes"]["wasted"] == 2 << 20
    assert a["best_static"] == "cache.request_size=1M"
    assert a["noise"]["aa_sd_log"] == pytest.approx(0.0)
    assert a["loadavg_1m"] == {"min": 1.0, "max": 2.0}


def test_smoke_sweep_memory(tmp_path: Path) -> None:
    # (changed: even pilot/max rounds (blocks of two), the new W3c/W5d
    # workloads, and knobs only in the cells they act on: review F3)
    pytest.importorskip("fsfast")
    wl = ["W1r", "W2", "W3", "W3c", "W4r", "W4w", "W5", "W5d", "W6", "W1w"]
    cmd = [
        sys.executable,
        str(HERE / "sweep.py"),
        "--target",
        "memory",
        "--scale",
        "smoke",
        "-w",
        ",".join(wl),
        "--knob",
        "cache.request_size=64K,256K",
        "--knob",
        "open.block_size=1M",
        "--pilot",
        "4",
        "--max-rounds",
        "4",
        "--out",
        str(tmp_path),
        "--label",
        "smoke",
    ]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=300, check=False)
    assert p.returncode == 0, p.stderr[-3000:]
    [doc_path] = [x for x in tmp_path.iterdir() if x.suffix == ".json"]
    doc = json.loads(doc_path.read_text())
    assert doc["meta"]["kind"] == "sweep"
    assert [c["workload"] for c in doc["cells"]] == wl
    n_configs = {"W1r": 4, "W3": 4, "W1w": 3}
    for c in doc["cells"]:
        ids = [x["id"] for x in c["configs"]]
        assert ids[:2] == ["default", "default-aa"]
        assert len(ids) == n_configs.get(c["workload"], 2), (c["workload"], ids)
        timed = [r for r in c["rounds"] if not r["warmup"]]
        assert len(timed) == 4 == c["rounds_decision"]["rounds"]
        # interleaved: the two rounds of a block mirror each other
        assert timed[0]["order"] == timed[1]["order"][::-1]
        assert timed[2]["order"] == timed[3]["order"][::-1]
        for r in c["rounds"]:
            assert len(r["loadavg_before"]) == 3 and len(r["loadavg_after"]) == 3
            assert set(r["results"]) == set(ids)
            assert all("error" not in x for x in r["results"].values())
            assert "flush" in r and "contention" in r
            if not r["warmup"]:
                assert r["pad"]["config"] == "pad"
        a = c["analysis"]
        assert a["rounds_with_errors"] == 0
        assert "noise" in a
        for cid in ids[1:]:
            assert a["configs"][cid]["vs_default"]["n"] == len(timed) // 2
            assert "requests" in a["configs"][cid]
        # a cap or a missed target is reported, never silent
        dec = c["rounds_decision"]
        assert (dec["capped"] or dec.get("target_missed", False)) == (
            f"none/{c['workload']}" in doc["caps"]
        )
    md = doc_path.with_suffix(".md").read_text()
    assert "## none / W3" in md and "A/A noise" in md
    # the memory scratch root is gone with the worker; nothing else written
    assert sorted(x.suffix for x in tmp_path.iterdir()) == [".json", ".md"]


def test_smoke_sweep_local_cleans_up(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    data = tmp_path / "data"
    data.mkdir()
    out = tmp_path / "out"
    cmd = [
        sys.executable,
        str(HERE / "sweep.py"),
        "--target",
        "local",
        "--scale",
        "smoke",
        "-w",
        "W1r,W1w,W4w",
        "--pilot",
        "4",
        "--max-rounds",
        "4",
        "--no-aa",
        "--local-dir",
        str(data),
        "--out",
        str(out),
    ]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=300, check=False)
    assert p.returncode == 0, p.stderr[-3000:]
    assert list(data.iterdir()) == []
    doc = json.loads(next(out.glob("*.json")).read_text())
    assert [x["id"] for x in doc["cells"][0]["configs"]] == ["default"]


def test_failing_config_is_reported_not_hidden(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    # the memory backend has no max_concurrency option: every iteration of
    # that config fails, the rounds are excluded and the exit status is 1
    cmd = [
        sys.executable,
        str(HERE / "sweep.py"),
        "--target",
        "memory",
        "--scale",
        "smoke",
        "-w",
        "W2",
        "--knob",
        "max_concurrency=4",
        "--pilot",
        "4",
        "--max-rounds",
        "4",
        "--out",
        str(tmp_path),
    ]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=300, check=False)
    assert p.returncode == 1
    doc = json.loads(next(tmp_path.glob("*.json")).read_text())
    a = doc["cells"][0]["analysis"]
    assert a["rounds_complete"] == 0 and a["rounds_with_errors"] == 4
    assert a["configs"]["max_concurrency=4"] == {"n": 0, "errors": 4}
    # the other configs keep their pairs (2 blocks of 2 rounds)
    assert a["configs"]["default-aa"]["vs_default"]["n"] == 2
    assert "excluded" in doc_md(tmp_path)


def doc_md(d: Path) -> str:
    return next(d.glob("*.md")).read_text()


# ===========================================================================
# Review findings (S1-S6, F1-F13): each test reproduces one finding.


def _res(t: float, **kw: object) -> dict:
    r = {
        "time_s": t,
        "wall_s": t,
        "cpu_s": 0.1 * t,
        "useful_bytes": 10 << 20,
        "distinct_bytes": 10 << 20,
        "ops": 1,
        "stats": {
            "get": 2,
            "put": 0,
            "list": 0,
            "free": 0,
            "requests": 2,
            "bytes_fetched": 10 << 20,
        },
    }
    r.update(kw)
    return r


def _cell(configs, times_fn, rounds: int, workload: str = "W1r", **cell_kw):
    """A finished cell dict: times_fn(round, config_id, position) -> seconds
    (or a dict to use as the result)."""
    out = []
    for r in range(rounds):
        order = [configs[i] for i in st.round_order(len(configs), r, seed=1)]
        res = {}
        for pos, c in enumerate(order):
            v = times_fn(r, c.id, pos)
            res[c.id] = v if isinstance(v, dict) else _res(v)
        out.append(
            {
                "round": r,
                "order": [c.id for c in order],
                "results": res,
                "loadavg_before": [1.0, 1.0, 1.0],
                "loadavg_after": [1.0, 1.0, 1.0],
            }
        )
    cell = {
        "profile": "none",
        "workload": workload,
        "configs": [c.to_json() for c in configs],
        "rounds": out,
    }
    cell.update(cell_kw)
    return cell


def test_S1_config_with_errors_never_passes_or_wins() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    cid = "cache.request_size=1M"

    def t(r: int, c: str, pos: int):
        if c == cid and r % 2 == 1:
            return {"error": "TimeoutError: slow"}
        return 0.99 if c == cid else 1.0

    a = sweep.analyse_cell(_cell(cfgs, t, 8), 0.03, 0.90)
    e = a["configs"][cid]
    assert e["errors"] == 4
    assert e["passes"] is False
    assert a["best_static"] != cid
    doc = {
        "meta": _meta(),
        "cells": [{**_cell(cfgs, t, 8), "analysis": a}],
    }
    assert "FAIL (errors)" in sweep.report(doc)


def _meta(**kw: object) -> dict:
    m = {
        "created_at": "x",
        "label": "",
        "target": "memory",
        "scale_name": "smoke",
        "knobs": [],
        "pilot": 4,
        "target_pct": 3.0,
        "conf": 0.90,
        "margin": 0.95,
        "max_rounds": 12,
        "budget_min": 60.0,
    }
    m.update(kw)
    return m


def test_S2_selection_from_the_grid_is_adjusted() -> None:
    # 7 configs all exactly at the margin (true ratio 0.95), 8 blocks,
    # block sd 0.03: picking the best of 7 and testing it on the same data
    # passes far more often than the nominal 10%; the Bonferroni-adjusted
    # bound keeps the selected config at or below 10%.
    rng = random.Random(42)
    k, n, sd = 7, 8, 0.03
    raw = adj = 0
    reps = 600
    conf_adj = st.adjusted_conf(0.90, k)
    for _ in range(reps):
        ests = []
        for _c in range(k):
            d = [math.log(0.95) + rng.gauss(0, sd) for _ in range(n)]
            ests.append(d)
        best = max(ests, key=lambda d: sum(d))
        raw += st.ratio_from_logs(best, 0.90).passes(0.95)
        adj += st.ratio_from_logs(best, conf_adj).passes(0.95)
    assert raw / reps > 0.3
    assert adj / reps <= 0.12


def test_S2_candidate_verdict_needs_every_cell() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M,4M")])
    good = sweep.analyse_cell(
        _cell(cfgs, lambda r, c, p: 1.0 + 0.001 * (r % 3), 8), 0.03, 0.9
    )
    bad = sweep.analyse_cell(
        _cell(
            cfgs,
            lambda r, c, p: (
                (1.2 if c == "cache.request_size=4M" else 1.0) + 0.001 * (r % 3)
            ),
            8,
        ),
        0.03,
        0.9,
    )
    cells = [
        {
            "profile": "none",
            "workload": "W1r",
            "configs": [c.to_json() for c in cfgs],
            "analysis": good,
        },
        {
            "profile": "rtt20-1g",
            "workload": "W1r",
            "configs": [c.to_json() for c in cfgs],
            "analysis": bad,
        },
    ]
    v = sweep.candidate_verdict(cells, "cache.request_size=4M", 0.95)
    assert v["passes_all"] is False
    assert v["cells"]["none/W1r"]["passes"] is True
    assert v["cells"]["rtt20-1g/W1r"]["passes"] is False
    md = sweep.report({"meta": _meta(), "cells": [], "candidate_verdict": v})
    assert "FAILS (not every cell passes)" in md
    v = sweep.candidate_verdict(cells[:1], "cache.request_size=4M", 0.95)
    assert v["passes_all"] is True
    # best_static is labelled exploratory and never the A/A control
    assert good["best_static_exploratory"] is True
    assert good["best_static"] != "default-aa"


def test_S3_linear_drift_cancels_within_mirrored_blocks() -> None:
    # 1% per slot of linear drift, no noise: identical configs must come
    # out at exactly 1.0 for even and odd round counts.
    knob = sweep.parse_knob("cache.request_size=1M:16M")
    cfgs = sweep.grid([knob])
    for rounds in (4, 5, 8):
        a = sweep.analyse_cell(
            _cell(cfgs, lambda r, c, pos: 1.0 + 0.01 * pos, rounds), 0.03, 0.9
        )
        for cid, e in a["configs"].items():
            if cid == "default":
                continue
            assert e["vs_default"]["ratio"] == pytest.approx(1.0, abs=1e-12), (
                rounds,
                cid,
            )


def test_S3_round_order_is_randomised_and_mirrored() -> None:
    n = 11
    first = []
    for r in range(0, 400, 2):
        a, b = st.round_order(n, r, seed=7), st.round_order(n, r + 1, seed=7)
        assert b == a[::-1] and sorted(a) == list(range(n))
        first.append(a.index(0))
    # the default's slot is spread over all positions, not pinned to an edge
    assert len(set(first)) == n
    assert st.round_order(n, 0, seed=7) == st.round_order(n, 0, seed=7)
    assert st.round_order(n, 0, seed=7) != st.round_order(n, 0, seed=8)


def test_S3_pad_iteration_absorbs_round_start_effect() -> None:
    # The first iteration of every round is 25% slower (a round-boundary
    # effect). With the untimed pad, no timed config sees it.
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M,2M,4M")])
    wp = FakeWorker(lambda cfg, k: 1.0, first_penalty=0.25)
    a = sweep.args_for(["--pilot", "4", "--max-rounds", "4"])
    cell = sweep.run_cell(wp, "none", "W1r", cfgs, a, 1e9)
    for r in cell["rounds"]:
        if r.get("warmup"):
            continue
        assert "pad" in r
        assert all(x["time_s"] == 1.0 for x in r["results"].values())


class FakeWorker:
    """Stands in for WorkerProc in run_cell tests."""

    def __init__(self, time_fn, first_penalty: float = 0.0) -> None:
        self.time_fn = time_fn
        self.first_penalty = first_penalty
        self.k = 0
        self.fresh_round = True
        self.flushes = 0
        self.resets = 0

    def run(self, w, cfg, seed):
        self.k += 1
        # timed round index: the warm-up round is -1, then 0, 1, ...
        t = self.time_fn(cfg, self.flushes - 1)
        if isinstance(t, dict):
            return t
        if self.fresh_round:
            t *= 1 + self.first_penalty
            self.fresh_round = False
        return _res(t)

    def flush(self):
        self.flushes += 1
        self.fresh_round = True
        return {"flush_s": 0.0}

    def reset(self):
        self.resets += 1
        return {}

    def pid(self):
        return None


def test_S4_power_planning_keeps_false_fails_low() -> None:
    # Full pipeline: 3-block pilot, plan from an upper confidence limit of
    # the sd, then the final test, at true ratio 1.0 (an acceptable config).
    rng = random.Random(5)
    sd, reps, fails = 0.03, 300, 0
    for _ in range(reps):
        pilot = [rng.gauss(0, sd) for _ in range(3)]
        s = statistics.stdev(pilot)
        dec = st.choose_blocks([s], 3, 0.03, 50, 50)
        d = pilot + [rng.gauss(0, sd) for _ in range(dec.planned - 3)]
        fails += not st.ratio_from_logs(d, 0.9).passes(0.95)
    assert fails / reps <= 0.15
    dec = st.choose_blocks([0.03], 3, 0.03, 6, 50)
    assert 0.0 <= dec.expected_false_fail <= 1.0
    assert dec.needed_power >= 3
    # sd upper limit: chi-square table, df=2, 80%: chi2_{0.2,2} = 0.4463
    assert st.sd_upper(1.0, 2, 0.8) == pytest.approx(math.sqrt(2 / 0.4463), rel=1e-3)
    assert st.chi2_ppf(0.95, 4) == pytest.approx(9.4877, rel=1e-4)


def test_S5_deadband_uses_t_with_the_aa_df() -> None:
    z = st.deadband_from_noise(0.03, 1)
    t = st.deadband_from_noise(0.03, 1, df=3)
    assert t > 1.3 * z
    assert st.samples_to_detect(0.03, 0.05, df=3) >= st.samples_to_detect(0.03, 0.05)
    cfgs = sweep.grid([])
    rng = random.Random(3)
    a = sweep.analyse_cell(
        _cell(cfgs, lambda r, c, p: math.exp(rng.gauss(0, 0.03)), 8), 0.03, 0.9
    )
    nz = a["noise"]
    assert nz["aa_df"] == 3
    assert nz["deadband_n1"] == pytest.approx(
        st.deadband_from_noise(nz["aa_sd_log"], 1, df=3)
    )
    assert nz["aa_sd_upper"] > nz["aa_sd_log"]


def test_S6_labels_follow_conf_and_margin() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    cell = _cell(cfgs, lambda r, c, p: 1.0 + 0.01 * (r % 3), 8)
    a = sweep.analyse_cell(cell, 0.03, 0.80, margin=0.90)
    assert a["margin"] == 0.90
    md = sweep.report(
        {"meta": _meta(conf=0.80, margin=0.90), "cells": [{**cell, "analysis": a}]}
    )
    assert "lower 80%" in md and "90%" not in md.split("lower 80%")[0][-30:]
    assert "≥ 0.90" in md
    # t and bootstrap on opposite sides of the margin are flagged
    e = {"vs_default": {"lower": 0.96}, "vs_default_bootstrap": {"lower": 0.94}}
    assert sweep.methods_disagree(e, 0.95)


def test_F1_one_instance_per_config_and_fresh_by_default(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    sc = sweep.SCALES["smoke"]
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=64K")])
    w = sweep.SweepWorker("memory", "/sweeptest-f1", sc, instances="warm")
    try:
        fd, faa, fc = (w.fs_for(c) for c in cfgs)
        assert fd is not faa and fd is not fc and faa is not fc
        w.reset()
        assert w.fs_for(cfgs[0]) is not fd  # a new cell starts from scratch
        w2 = sweep.SweepWorker("memory", "/sweeptest-f1b", sc)
        try:
            assert w2.instances == "fresh"
            r = w2.run("W1r", cfgs[0], 1)
            assert r["instance"] == "fresh"
            assert "endpoint_limit_before" in r and "endpoint_limit_after" in r
        finally:
            w2.drop()
    finally:
        w.drop()


def test_F2_w2_ranges_do_not_overlap_and_waste_uses_the_union() -> None:
    rng = random.Random(1)
    size, n, width = 256 << 20, 32, 4 << 20
    rs = sweep.w2_ranges(rng, size, n, width)
    assert len(rs) == n
    spans = sorted(rs)
    for (a0, a1), (b0, _b1) in itertools.pairwise(spans):
        assert a1 <= b0
    assert all(0 <= s < e <= size and e - s == width for s, e in rs)
    assert sweep.union_len([(0, 10), (5, 20), (30, 40)]) == 30
    # wasted counts fetched bytes nobody asked for, against the union
    cfgs = sweep.grid([])
    cell = _cell(
        cfgs,
        lambda r, c, p: _res(
            1.0,
            useful_bytes=134,
            distinct_bytes=103,
            stats={"get": 1, "requests": 1, "bytes_fetched": 104},
        ),
        4,
        workload="W2",
    )
    b = sweep.analyse_cell(cell, 0.03, 0.9)["configs"]["default"]["bytes"]
    assert b["wasted"] == 1 and b["distinct"] == 103


def test_F3_knobs_only_where_they_act() -> None:
    k = [sweep.parse_knob("cache.request_size=1M,4M")]
    assert [c.id for c in sweep.cell_configs(k, "W2")] == ["default", "default-aa"]
    assert len(sweep.cell_configs(k, "W1r")) == 4
    assert len(sweep.cell_configs([sweep.parse_knob("open.block_size=8M")], "W1w")) == 3
    assert len(sweep.cell_configs([sweep.parse_knob("open.block_size=8M")], "W1r")) == 2
    with pytest.raises(ValueError, match="acts on none"):
        sweep.check_applicability([sweep.parse_knob("part_size=8M")], ["W1w"])
    sweep.check_applicability(k, ["W1r", "W2"])  # acts on W1r: fine
    # configs with the default's request/byte fingerprint are flagged
    cfgs = sweep.grid(k)
    a = sweep.analyse_cell(_cell(cfgs, lambda r, c, p: 1.0, 4), 0.03, 0.9)
    assert a["configs"]["cache.request_size=1M"]["same_wire_as_default"] is True


def test_F4_missed_target_is_extended_or_flagged() -> None:
    # A quiet pilot (block log ratios +-0.0035) plans 3 blocks; the blocks
    # after it swing by +-30%. The cell must not report "target reached".
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])

    def t(cfg, rnd):
        if cfg.id != "cache.request_size=1M" or rnd < 0:
            return 1.0
        block = rnd // 2
        if block < 2:
            return math.exp(-0.0035 if block == 0 else 0.0035)
        return math.exp(-0.3 if block % 2 == 0 else 0.3)

    a = sweep.args_for(["--pilot", "4", "--max-rounds", "8"])
    cell = sweep.run_cell(FakeWorker(t), "none", "W1r", cfgs, a, 1e9)
    dec = cell["rounds_decision"]
    assert dec["planned"] == 4 and dec.get("extended_to") == 4
    assert dec["target_missed"] is True
    assert "TARGET MISSED" in dec["reason"]
    md = sweep.report({"meta": _meta(), "cells": [cell]})
    assert "TARGET MISSED" in md


def test_F4_a_cell_capped_from_the_start_stays_capped() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    rng = random.Random(9)
    a = sweep.args_for(["--pilot", "4", "--max-rounds", "4"])
    cell = sweep.run_cell(
        FakeWorker(lambda cfg, rnd: math.exp(rng.gauss(0, 0.2))),
        "none",
        "W1r",
        cfgs,
        a,
        1e9,
    )
    dec = cell["rounds_decision"]
    assert dec["capped"] and not dec.get("target_missed")
    assert "max_rounds" in dec["reason"]


def test_F5_link_bound_cells_are_flagged() -> None:
    cfgs = sweep.grid([])
    # 100 MB in 0.85 s at a 125 MB/s cap = 94% of the link
    cell = _cell(
        cfgs,
        lambda r, c, p: _res(
            0.85, stats={"get": 1, "requests": 1, "bytes_fetched": 100_000_000}
        ),
        4,
        rate_bps=125e6,
    )
    a = sweep.analyse_cell(cell, 0.03, 0.9)
    assert a["configs"]["default"]["link_utilisation"] == pytest.approx(0.941, abs=1e-3)
    assert a["link_bound"] is True
    assert "LINK-BOUND" in sweep.report(
        {"meta": _meta(), "cells": [{**cell, "analysis": a}]}
    )


def test_F6_estimate_prices_knob_configs_pads_and_overheads(tmp_path: Path) -> None:
    c = st.CellPlan(
        "none", "W1r", 4, 10, 1.0, 0.0, knob_configs=2, knob_factor=1.5, pad=True
    )
    assert c.seconds == pytest.approx(11 * (2 * 1.0 + 2 * 1.5) + 10 * 1.0)
    doc = {
        "cells": [
            {
                "profile": "none",
                "workload": "W2",
                "iter_s_median": 1.0,
                "iter_wall_s_median": 3.0,
            }
        ]
    }
    p = tmp_path / "d.json"
    p.write_text(json.dumps(doc))
    assert sweep.load_estimates([p]) == {("none", "W2"): 3.0}


def test_F6_cells_that_no_longer_fit_are_skipped(tmp_path: Path) -> None:
    pytest.importorskip("fsfast")
    est = tmp_path / "est.json"
    est.write_text(
        json.dumps(
            {
                "cells": [
                    {"profile": "none", "workload": "W2", "iter_wall_s_median": 1e5}
                ]
            }
        )
    )
    out = tmp_path / "out"
    rc = sweep.main(
        [
            "--target",
            "memory",
            "--scale",
            "smoke",
            "-w",
            "W1r,W2",
            "--pilot",
            "4",
            "--max-rounds",
            "4",
            "--budget",
            "1",
            "--force",
            "--estimates",
            str(est),
            "--out",
            str(out),
        ]
    )
    assert rc == 3
    doc = json.loads(next(out.glob("*.json")).read_text())
    assert [c["workload"] for c in doc["cells"]] == ["W1r"]
    assert doc["skipped"][0]["cell"] == "none/W2"


def test_F7_net_profile_is_checked() -> None:
    cfgs = sweep.grid([])
    cell = _cell(cfgs, lambda r, c, p: _res(1.0, ttfb_min_p50_us=900.0), 4, rtt_s=0.02)
    a = sweep.analyse_cell(cell, 0.03, 0.9)
    assert a["net_check"]["ok"] is False
    cell = _cell(
        cfgs, lambda r, c, p: _res(1.0, ttfb_min_p50_us=21_000.0), 4, rtt_s=0.02
    )
    assert sweep.analyse_cell(cell, 0.03, 0.9)["net_check"]["ok"] is True

    calls = {"n": 0}

    def guard() -> None:
        calls["n"] += 1
        if calls["n"] > 3:
            raise sweep.NetChanged("slot 0 now carries rtt80-100m")

    a = sweep.args_for(["--pilot", "4", "--max-rounds", "4"])
    with pytest.raises(sweep.NetChanged):
        sweep.run_cell(
            FakeWorker(lambda cfg, k: 1.0), "rtt20-1g", "W1r", cfgs, a, 1e9, guard=guard
        )


def test_F9_contended_rounds_are_flagged_and_can_be_excluded() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    cell = _cell(
        cfgs, lambda r, c, p: 1.0 if r != 2 else (2.0 if c == "default" else 1.0), 8
    )
    for r in cell["rounds"]:
        r["contention"] = {"psi_some_share": 0.5 if r["round"] == 2 else 0.0}
    a = sweep.analyse_cell(cell, 0.03, 0.9)
    assert a["rounds_contended"] == 1
    b = sweep.analyse_cell(cell, 0.03, 0.9, exclude_contended=True)
    assert b["blocks_excluded_contended"] == 1
    assert b["configs"]["cache.request_size=1M"]["vs_default"][
        "ratio"
    ] == pytest.approx(1.0)
    assert sweep.contention(
        {"psi_cpu_some_us": 0, "cpu_busy_s": 0.0, "t": 0.0},
        {"psi_cpu_some_us": 300_000, "cpu_busy_s": 2.0, "t": 1.0},
    )["psi_some_share"] == pytest.approx(0.3)


def test_F10_metadata_workloads_report_response_bytes_not_waste() -> None:
    cfgs = sweep.grid([])
    cell = _cell(
        cfgs,
        lambda r, c, p: _res(
            1.0,
            useful_bytes=0,
            distinct_bytes=0,
            ops=2,
            stats={"list": 4, "requests": 4, "bytes_fetched": 801_558},
        ),
        4,
        workload="W5",
    )
    b = sweep.analyse_cell(cell, 0.03, 0.9)["configs"]["default"]["bytes"]
    assert b["wasted"] is None and b["response"] == 801_558


def test_F11_write_teardown_is_deferred_to_the_round_end() -> None:
    pytest.importorskip("fsfast")
    w = sweep.SweepWorker(
        "memory", "/sweeptest-f11", sweep.SCALES["smoke"], teardown="deferred"
    )
    try:
        w.run("W1w", sweep.Config("default"), 1)
        left = w.base.fs.find(w.base.path("w1w"))
        assert len(left) == 1  # still there: deleted outside the timings
        r = w.flush()
        assert r["flush_s"] >= 0
        assert w.base.fs.find(w.base.path("w1w")) == []
    finally:
        w.drop()


def test_disk_guard_waits_then_aborts(monkeypatch) -> None:
    free = {"gb": 1.0}

    class U:
        @property
        def free(self) -> float:
            return free["gb"] * 1e9

    monkeypatch.setattr(sweep.shutil, "disk_usage", lambda p: U())
    g = sweep.disk_guard(6.0, 0.0, path="/", poll_s=0.0)
    with pytest.raises(sweep.DiskLow):
        g()
    free["gb"] = 7.0
    g()  # enough space: returns at once


def test_F12_stale_roots_are_swept_and_crashes_clean_up(
    tmp_path: Path, monkeypatch
) -> None:
    pytest.importorskip("fsfast")
    data = tmp_path / "data"
    data.mkdir()
    old = data / "fsbench-sweep-20200101t000000z-1-fsfast"
    old.mkdir()
    (old / "x").write_bytes(b"1")
    fresh_name = sweep.root_name(sweep.utc_stamp()) + "-fsfast"
    (data / fresh_name).mkdir()
    other = data / "unrelated"
    other.mkdir()
    gone = sweep.sweep_stale("local", str(data), max_age_h=6)
    assert gone == [str(old)]
    assert not old.exists() and (data / fresh_name).exists() and other.exists()
    (data / fresh_name).rmdir()
    other.rmdir()

    def boom(*args, **kw):
        raise KeyboardInterrupt

    monkeypatch.setattr(sweep, "run_cell", boom)
    with pytest.raises(KeyboardInterrupt):
        sweep.main(
            [
                "--target",
                "local",
                "--scale",
                "smoke",
                "-w",
                "W1r",
                "--pilot",
                "4",
                "--max-rounds",
                "4",
                "--local-dir",
                str(data),
                "--out",
                str(tmp_path / "o"),
            ]
        )
    assert list(data.iterdir()) == []
    doc = json.loads(next((tmp_path / "o").glob("*.json")).read_text())
    assert "KeyboardInterrupt" in doc["error"]


def test_F13_cpu_per_unit_and_paired_cpu_ratio() -> None:
    cfgs = sweep.grid([sweep.parse_knob("cache.request_size=1M")])
    cell = _cell(
        cfgs,
        lambda r, c, p: _res(1.0, cpu_s=0.2 if c == "cache.request_size=1M" else 0.1),
        4,
    )
    a = sweep.analyse_cell(cell, 0.03, 0.9)
    e = a["configs"]["cache.request_size=1M"]
    assert e["cpu_per_gib"] == pytest.approx(0.2 / (10 / 1024))
    assert e["cpu_ratio"] == pytest.approx(2.0)
    md = sweep.report({"meta": _meta(), "cells": [{**cell, "analysis": a}]})
    assert "CPU s/GiB" in md
