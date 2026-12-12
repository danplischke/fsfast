"""Pure statistics and planning helpers of the benchmark sweep
(``bench/sweep.py``; design in docs/autotune/sweep.md).

Everything here is deterministic and free of I/O so it can be unit-tested
(``bench/test_sweep.py``):

* the coarse sqrt(2) knob ladder;
* Student's t quantiles (no SciPy in the benchmark venv);
* the paired, one-sided test of new / old on interleaved rounds:
  ``paired_ratio`` (log-ratio t interval, the primary method) and
  ``bootstrap_ratio`` (percentile bootstrap, a cross-check);
* run-count selection from measured variance: power against the
  acceptance margin from an upper confidence limit of the pilot's sd
  (``choose_blocks``), plus a CI half-width target (``rounds_needed``);
* the Bonferroni adjustment for verdicts taken from an exploratory grid;
* calibration helpers for the tuner's deadband and sample counts;
* the randomised, mirrored round order (``round_order``).

The unit of analysis is a **block**: two consecutive rounds whose config
order is a random permutation and its mirror image. A block's log ratio is
the mean of its two rounds' log ratios, so a linear drift within the block
cancels exactly; the test has (blocks - 1) degrees of freedom.

Ratios are always **throughput new / throughput old**, i.e. time old /
time new: above 1 means "new is faster".
"""

from __future__ import annotations

import functools
import math
import random
import statistics
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from typing import Any

SQRT2 = math.sqrt(2.0)

# ---------------------------------------------------------------------------
# ladder


def _round_value(v: float, quantum: int) -> int:
    """Round to a multiple of ``quantum`` (at least one quantum)."""
    return max(quantum, round(v / quantum) * quantum)


def ladder(lo: float, hi: float, step: float = SQRT2, quantum: int = 1) -> list[int]:
    """The geometric ladder ``lo, lo*step, lo*step^2, ...`` up to ``hi``
    (inclusive within rounding), each value rounded to a multiple of
    ``quantum``; duplicates after rounding are dropped.

    >>> ladder(4, 16)
    [4, 6, 8, 11, 16]
    """
    if lo <= 0 or hi < lo:
        raise ValueError(f"ladder needs 0 < lo <= hi (got {lo}, {hi})")
    if step <= 1:
        raise ValueError("ladder step must be > 1")
    out: list[int] = []
    k = 0
    while True:
        v = lo * step**k
        if v > hi * (1 + 1e-9):
            break
        r = _round_value(v, quantum)
        if not out or r != out[-1]:
            out.append(r)
        k += 1
    return out


def ladder_around(
    center: float, down: int, up: int, step: float = SQRT2, quantum: int = 1
) -> list[int]:
    """``down`` sqrt(2) steps below ``center`` to ``up`` steps above it."""
    vals = [_round_value(center * step**k, quantum) for k in range(-down, up + 1)]
    out: list[int] = []
    for v in vals:
        if not out or v != out[-1]:
            out.append(v)
    return out


# ---------------------------------------------------------------------------
# Student's t


def _betacf(a: float, b: float, x: float) -> float:
    """Continued fraction of the incomplete beta function (Lentz)."""
    tiny = 1e-300
    qab, qap, qam = a + b, a + 1.0, a - 1.0
    c, d = 1.0, 1.0 - qab * x / qap
    d = 1.0 / (d if abs(d) > tiny else tiny)
    h = d
    for m in range(1, 400):
        m2 = 2 * m
        aa = m * (b - m) * x / ((qam + m2) * (a + m2))
        d = 1.0 + aa * d
        d = 1.0 / (d if abs(d) > tiny else tiny)
        c = 1.0 + aa / c
        c = c if abs(c) > tiny else tiny
        h *= d * c
        aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2))
        d = 1.0 + aa * d
        d = 1.0 / (d if abs(d) > tiny else tiny)
        c = 1.0 + aa / c
        c = c if abs(c) > tiny else tiny
        delta = d * c
        h *= delta
        if abs(delta - 1.0) < 1e-14:
            break
    return h


def _betainc(a: float, b: float, x: float) -> float:
    """Regularized incomplete beta I_x(a, b)."""
    if x <= 0.0:
        return 0.0
    if x >= 1.0:
        return 1.0
    lbeta = math.lgamma(a + b) - math.lgamma(a) - math.lgamma(b)
    front = math.exp(lbeta + a * math.log(x) + b * math.log1p(-x))
    if x < (a + 1.0) / (a + b + 2.0):
        return front * _betacf(a, b, x) / a
    return 1.0 - front * _betacf(b, a, 1.0 - x) / b


def t_cdf(t: float, df: float) -> float:
    """CDF of Student's t with ``df`` degrees of freedom."""
    if df <= 0:
        raise ValueError("df must be > 0")
    x = df / (df + t * t)
    tail = 0.5 * _betainc(df / 2.0, 0.5, x)
    return 1.0 - tail if t >= 0 else tail


@functools.lru_cache(maxsize=4096)
def t_ppf(p: float, df: float) -> float:
    """Quantile of Student's t (bisection on ``t_cdf``; |error| < 1e-9)."""
    if not 0.0 < p < 1.0:
        raise ValueError("p must be in (0, 1)")
    if p == 0.5:
        return 0.0
    if p < 0.5:
        return -t_ppf(1.0 - p, df)
    lo, hi = 0.0, 1.0
    while t_cdf(hi, df) < p:
        hi *= 2.0
        if hi > 1e12:
            return math.inf
    for _ in range(200):
        mid = 0.5 * (lo + hi)
        if t_cdf(mid, df) < p:
            lo = mid
        else:
            hi = mid
        if hi - lo < 1e-10:
            break
    return 0.5 * (lo + hi)


def z_ppf(p: float) -> float:
    return statistics.NormalDist().inv_cdf(p)


# ---------------------------------------------------------------------------
# chi-square (for an upper confidence limit of a standard deviation)


def _gammainc_lower(a: float, x: float) -> float:
    """Regularized lower incomplete gamma P(a, x) (series / continued
    fraction, Numerical Recipes 6.2)."""
    if x <= 0:
        return 0.0
    gln = math.lgamma(a)
    if x < a + 1.0:
        ap, total, delta = a, 1.0 / a, 1.0 / a
        for _ in range(1000):
            ap += 1.0
            delta *= x / ap
            total += delta
            if abs(delta) < abs(total) * 1e-15:
                break
        return total * math.exp(-x + a * math.log(x) - gln)
    tiny = 1e-300
    b = x + 1.0 - a
    c, d = 1.0 / tiny, 1.0 / b
    h = d
    for i in range(1, 1000):
        an = -i * (i - a)
        b += 2.0
        d = an * d + b
        d = tiny if abs(d) < tiny else d
        c = b + an / c
        c = tiny if abs(c) < tiny else c
        d = 1.0 / d
        delta = d * c
        h *= delta
        if abs(delta - 1.0) < 1e-15:
            break
    return 1.0 - math.exp(-x + a * math.log(x) - gln) * h


def chi2_cdf(x: float, df: float) -> float:
    if df <= 0:
        raise ValueError("df must be > 0")
    return _gammainc_lower(df / 2.0, x / 2.0)


@functools.lru_cache(maxsize=1024)
def chi2_ppf(p: float, df: float) -> float:
    """Quantile of the chi-square distribution (bisection)."""
    if not 0.0 < p < 1.0:
        raise ValueError("p must be in (0, 1)")
    lo, hi = 0.0, max(1.0, df)
    while chi2_cdf(hi, df) < p:
        hi *= 2.0
    for _ in range(200):
        mid = 0.5 * (lo + hi)
        if chi2_cdf(mid, df) < p:
            lo = mid
        else:
            hi = mid
        if hi - lo < 1e-12 * max(1.0, hi):
            break
    return 0.5 * (lo + hi)


def sd_upper(sd: float, df: int, conf: float = 0.80) -> float:
    """One-sided upper ``conf`` confidence limit of a standard deviation
    estimated with ``df`` degrees of freedom: sd * sqrt(df / chi2_{1-conf, df}).
    Planning from it instead of the point estimate (Stein's two-stage idea)
    keeps an optimistic pilot from under-sizing a cell."""
    if df < 1:
        raise ValueError("df must be >= 1")
    return sd * math.sqrt(df / chi2_ppf(1.0 - conf, df))


# ---------------------------------------------------------------------------
# the paired test


@dataclass(frozen=True)
class RatioEstimate:
    """New / old throughput from ``n`` interleaved pairs.

    ``ratio`` is the geometric mean of the per-pair ratios; ``lower`` is the
    one-sided lower confidence bound at ``conf`` (the acceptance test is
    ``lower >= 0.95``); ``lo_ci``/``hi_ci`` the two-sided ``conf`` interval
    and ``half_width`` its half-width on the log scale (run-count target).
    ``lower`` is ``None`` when ``n < 2`` (no variance estimate): that is a
    failed test, never a pass."""

    n: int
    ratio: float
    lower: float | None
    lo_ci: float | None
    hi_ci: float | None
    half_width: float | None
    sd_log: float | None
    conf: float
    method: str

    def passes(self, bound: float = 0.95) -> bool:
        return self.lower is not None and self.lower >= bound

    def to_json(self) -> dict[str, Any]:
        return asdict(self)


def log_ratios(new_times: Sequence[float], old_times: Sequence[float]) -> list[float]:
    """Per-pair log(throughput new / throughput old) = log(t_old / t_new).
    Pair i is (new_times[i], old_times[i]), measured in the same round."""
    if len(new_times) != len(old_times):
        raise ValueError("paired samples must have the same length")
    out = []
    for a, b in zip(new_times, old_times):
        if a <= 0 or b <= 0:
            raise ValueError("times must be > 0")
        out.append(math.log(b / a))
    return out


def paired_ratio(
    new_times: Sequence[float], old_times: Sequence[float], conf: float = 0.90
) -> RatioEstimate:
    """One-sided paired t test on log ratios of interleaved pairs (each
    pair one unit; see ``ratio_from_logs``)."""
    return ratio_from_logs(log_ratios(new_times, old_times), conf)


def ratio_from_logs(d: Sequence[float], conf: float = 0.90) -> RatioEstimate:
    """One-sided t test on independent log ratios d_i (pairs, or blocks of
    two mirrored rounds).

    With mean m and standard deviation s over n units:
    lower = exp(m - t_{conf, n-1} * s / sqrt(n)); the two-sided ``conf``
    interval uses t_{(1+conf)/2, n-1}."""
    d = list(d)
    n = len(d)
    if n == 0:
        raise ValueError("no pairs")
    m = statistics.fmean(d)
    if n < 2:
        return RatioEstimate(1, math.exp(m), None, None, None, None, None, conf, "t")
    s = statistics.stdev(d)
    se = s / math.sqrt(n)
    one = t_ppf(conf, n - 1) * se
    two = t_ppf((1 + conf) / 2, n - 1) * se
    return RatioEstimate(
        n=n,
        ratio=math.exp(m),
        lower=math.exp(m - one),
        lo_ci=math.exp(m - two),
        hi_ci=math.exp(m + two),
        half_width=two,
        sd_log=s,
        conf=conf,
        method="t",
    )


def bootstrap_ratio(
    new_times: Sequence[float],
    old_times: Sequence[float],
    conf: float = 0.90,
    reps: int = 4000,
    seed: int = 0x5EED,
) -> RatioEstimate:
    """Percentile bootstrap of the mean log ratio (pairs resampled whole,
    so the pairing is kept). Deterministic for a given ``seed``. A
    cross-check for skewed log ratios; with small n it under-covers, which
    is why ``paired_ratio`` is the acceptance method."""
    return bootstrap_from_logs(log_ratios(new_times, old_times), conf, reps, seed)


def bootstrap_from_logs(
    d: Sequence[float], conf: float = 0.90, reps: int = 4000, seed: int = 0x5EED
) -> RatioEstimate:
    """``bootstrap_ratio`` on ready log ratios (units resampled whole)."""
    d = list(d)
    n = len(d)
    if n == 0:
        raise ValueError("no pairs")
    m = statistics.fmean(d)
    if n < 2:
        return RatioEstimate(
            1, math.exp(m), None, None, None, None, None, conf, "bootstrap"
        )
    rng = random.Random(seed)
    means = sorted(statistics.fmean(rng.choices(d, k=n)) for _ in range(reps))

    def q(p: float) -> float:
        i = min(reps - 1, max(0, math.floor(p * (reps - 1))))
        return means[i]

    lo2, hi2 = q((1 - conf) / 2), q((1 + conf) / 2)
    return RatioEstimate(
        n=n,
        ratio=math.exp(m),
        lower=math.exp(q(1 - conf)),
        lo_ci=math.exp(lo2),
        hi_ci=math.exp(hi2),
        half_width=(hi2 - lo2) / 2,
        sd_log=statistics.stdev(d),
        conf=conf,
        method="bootstrap",
    )


def adjusted_conf(conf: float, k: int) -> float:
    """Bonferroni: the per-comparison confidence that keeps the chance of
    any false pass among ``k`` comparisons (or of a false pass of the one
    picked from them) at most 1 - ``conf``."""
    return 1.0 - (1.0 - conf) / max(1, k)


# ---------------------------------------------------------------------------
# run-count selection


def target_log_half_width(target: float) -> float:
    """A relative half-width target (0.03 = 3%) on the log scale."""
    if target <= 0:
        raise ValueError("target must be > 0")
    return math.log1p(target)


def rounds_needed(
    sd_log: float,
    target: float,
    conf: float = 0.90,
    n_min: int = 2,
    n_max: int = 1000,
) -> int:
    """Smallest n (``n_min <= n <= n_max``) for which the two-sided ``conf``
    interval of the mean log ratio, t_{(1+conf)/2, n-1} * sd / sqrt(n), is
    no wider than ``log(1 + target)``. Returns ``n_max + 1`` when even
    ``n_max`` rounds do not reach the target (the caller reports that)."""
    h = target_log_half_width(target)
    n_min = max(2, n_min)
    if sd_log <= 0:
        return n_min
    for n in range(n_min, n_max + 1):
        if t_ppf((1 + conf) / 2, n - 1) * sd_log / math.sqrt(n) <= h:
            return n
    return n_max + 1


def units_for_power(
    sd: float,
    margin: float = 0.95,
    plan_ratio: float = 1.0,
    conf: float = 0.90,
    power: float = 0.80,
    n_min: int = 2,
    n_max: int = 1000,
) -> int:
    """Smallest n (``n_min <= n <= n_max``) units with which a config whose
    true ratio is ``plan_ratio`` passes ``lower >= margin`` with probability
    about ``power``: (t_{conf,n-1} + t_{power,n-1}) * sd / sqrt(n) <=
    log(plan_ratio / margin). ``n_max + 1`` when unreachable."""
    if plan_ratio <= margin:
        return n_max + 1
    delta = math.log(plan_ratio / margin)
    n_min = max(2, n_min)
    if sd <= 0:
        return n_min
    for n in range(n_min, n_max + 1):
        q = t_ppf(conf, n - 1) + t_ppf(power, n - 1)
        if q * sd / math.sqrt(n) <= delta:
            return n
    return n_max + 1


def false_fail_rate(
    sd: float | None,
    n: int,
    margin: float = 0.95,
    plan_ratio: float = 1.0,
    conf: float = 0.90,
) -> float | None:
    """Approximate chance that a config whose true ratio is ``plan_ratio``
    fails ``lower >= margin`` with n units of log-ratio sd ``sd``:
    P(T_{n-1} > delta * sqrt(n) / sd - t_{conf,n-1}) (shifted-t approximation
    of the noncentral t)."""
    if sd is None or n < 2:
        return None
    if sd <= 0:
        return 0.0 if plan_ratio >= margin else 1.0
    delta = math.log(plan_ratio / margin)
    x = delta * math.sqrt(n) / sd - t_ppf(conf, n - 1)
    return 1.0 - t_cdf(x, n - 1)


@dataclass(frozen=True)
class RoundsDecision:
    """How many blocks (pairs of mirrored rounds) a cell gets, and why.

    ``needed`` = max(``needed_power``, ``needed_ci``); ``planned`` is
    ``needed`` capped by ``--max-rounds`` and the time budget.
    ``expected_false_fail`` is the chance, at the planned blocks and the
    pilot's (point) sd, that a config at the planning ratio fails the
    margin; ``target_missed`` is set after the run when the final sd turned
    out larger than planned for (``finish_decision``)."""

    needed: int
    planned: int
    capped: bool
    reason: str
    needed_power: int = 0
    needed_ci: int = 0
    sd_plan: float | None = None
    expected_false_fail: float | None = None
    target_missed: bool = False

    @property
    def rounds(self) -> int:
        return 2 * self.planned

    def to_json(self) -> dict[str, Any]:
        return {**asdict(self), "rounds": self.rounds}


def choose_blocks(
    pilot_sds: Sequence[float | None],
    pilot_blocks: int,
    target: float,
    max_blocks: int,
    budget_blocks: int,
    conf: float = 0.90,
    margin: float = 0.95,
    plan_ratio: float = 1.0,
    power: float = 0.80,
    sd_conf: float = 0.80,
) -> RoundsDecision:
    """Blocks for a cell after its pilot of ``pilot_blocks`` blocks.

    For every comparison (each config vs the default) with block-level sd
    s from the pilot: the power need uses the upper ``sd_conf`` limit of s
    (``sd_upper``, df = pilot_blocks - 1) against the margin at
    ``plan_ratio`` (``units_for_power``); the precision need is the CI
    half-width ``target`` at the point estimate (``rounds_needed``;
    ``target`` 0 disables it). The cell gets the largest need over its
    comparisons, capped by ``max_blocks`` and the budget, never fewer than
    the pilot; a cap is reported (``capped``)."""
    sds = [s for s in pilot_sds if s is not None]
    df = max(1, pilot_blocks - 1)
    if not sds:
        need_p = need_c = pilot_blocks
        sd_plan = None
    else:
        sd_plan = max(sds)
        need_p = max(
            units_for_power(
                sd_upper(s, df, sd_conf),
                margin,
                plan_ratio,
                conf,
                power,
                n_min=pilot_blocks,
                n_max=10_000,
            )
            for s in sds
        )
        need_c = (
            max(
                rounds_needed(s, target, conf, n_min=pilot_blocks, n_max=10_000)
                for s in sds
            )
            if target > 0
            else pilot_blocks
        )
    need = max(need_p, need_c, pilot_blocks)
    cap = max(pilot_blocks, min(max_blocks, budget_blocks))
    planned = min(need, cap)
    eff = false_fail_rate(sd_plan, planned, margin, plan_ratio, conf)
    common: dict[str, Any] = {
        "needed_power": need_p,
        "needed_ci": need_c,
        "sd_plan": sd_plan,
        "expected_false_fail": eff,
    }
    if need <= cap:
        return RoundsDecision(need, need, False, "target reached", **common)
    why = "max_rounds" if max_blocks <= budget_blocks else "time budget"
    return RoundsDecision(
        need,
        cap,
        True,
        f"capped by {why} ({2 * cap} < {2 * need} rounds needed)",
        **common,
    )


# ---------------------------------------------------------------------------
# deadband / sample-count calibration from null (A/A) noise


def _q(p: float, df: int | None) -> float:
    return z_ppf(p) if df is None else t_ppf(p, df)


def deadband_from_noise(
    sd_log: float, n: int, alpha: float = 0.05, df: int | None = None
) -> float:
    """Relative deadband so that a null comparison (two identical
    settings, log-ratio noise ``sd_log`` per pair) averaged over ``n``
    pairs crosses it with probability at most ``alpha`` (one-sided):
    exp(q_{1-alpha} * sd / sqrt(n)) - 1. ``q`` is Student's t with ``df``
    degrees of freedom (the df of the sd estimate: a few A/A pairs) or,
    with ``df`` None (sd known), the normal quantile."""
    if n < 1:
        raise ValueError("n must be >= 1")
    return math.expm1(_q(1 - alpha, df) * sd_log / math.sqrt(n))


def samples_to_detect(
    sd_log: float,
    effect: float,
    alpha: float = 0.05,
    power: float = 0.8,
    df: int | None = None,
) -> int:
    """Pairs needed to detect a real relative ``effect`` (0.05 = 5%) with a
    one-sided test at level ``alpha`` and the given power:
    ((q_{1-alpha} + q_{power}) * sd / log(1 + effect))^2, with t quantiles
    at ``df`` (the df of the sd estimate) or normal ones when ``df`` is
    None."""
    if effect <= 0:
        raise ValueError("effect must be > 0")
    if sd_log <= 0:
        return 1
    q = _q(1 - alpha, df) + _q(power, df)
    n = (q * sd_log / math.log1p(effect)) ** 2
    return max(1, math.ceil(n))


# ---------------------------------------------------------------------------
# interleaving


def round_order(n_configs: int, rnd: int, seed: int = 0) -> list[int]:
    """Order of the configs in round ``rnd``.

    Rounds come in blocks of two (2k, 2k+1): round 2k uses a random
    permutation drawn from (``seed``, k) and round 2k+1 its mirror image.
    Within a block every config's two positions sum to n - 1, so a linear
    drift adds the same to every config's block mean (it cancels in the
    block-level log ratios), and the random permutation spreads slot
    effects (the first config after a pause, a warm server cache) over all
    configs instead of pinning the default to an edge. Deterministic for a
    given seed; the sweep logs every order. Nothing runs as AAAA-BBBB."""
    if n_configs <= 0:
        return []
    rng = random.Random(f"{seed}:{rnd // 2}")
    base = list(range(n_configs))
    rng.shuffle(base)
    return base[::-1] if rnd % 2 else base


# ---------------------------------------------------------------------------
# runtime estimate


@dataclass(frozen=True)
class CellPlan:
    """One (profile, workload) cell of a sweep plan."""

    profile: str
    workload: str
    configs: int
    rounds: int
    #: wall seconds of one iteration of the default config (prep, timed
    #: body, teardown and the round's share of the flush included)
    iter_s: float
    setup_s: float = 0.0
    #: how many of ``configs`` set knobs, and their pessimistic cost
    #: factor relative to ``iter_s`` (small requests or low concurrency at
    #: a high RTT can be much slower than the default)
    knob_configs: int = 0
    knob_factor: float = 1.0
    #: one untimed pad iteration (of the default) leads every round
    pad: bool = False

    @property
    def round_s(self) -> float:
        plain = self.configs - self.knob_configs
        return self.iter_s * (plain + self.knob_configs * self.knob_factor)

    @property
    def seconds(self) -> float:
        # +1 warm-up round before the first timed round.
        pads = self.rounds * self.iter_s if self.pad else 0.0
        return self.setup_s + (self.rounds + 1) * self.round_s + pads

    def to_json(self) -> dict[str, Any]:
        return {**asdict(self), "seconds": self.seconds}


def plan_seconds(cells: Sequence[CellPlan]) -> float:
    return sum(c.seconds for c in cells)


def budget_rounds(
    remaining_s: float, configs: int, iter_s: float, done_rounds: int
) -> int:
    """Total rounds a cell can reach within ``remaining_s`` seconds, given
    the rounds already done."""
    per_round = max(1e-9, configs * iter_s)
    return done_rounds + max(0, int(remaining_s // per_round))
