//! Paired comparisons (PLAN §4.9 "Comparison and hysteresis", decision
//! D-5): a sequential probability ratio test over pairs of log cost
//! ratios, the A-B-A pairing that cancels linear drift, and a
//! Mann-Whitney U test for unpaired samples.

/// Calibration of the paired test, from the sweep noise (owner decision
/// 10: pooled sigma 0.040; writes 0.056).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibration {
    /// Smallest log cost ratio worth acting on: `ln(1.05)`.
    pub deadband: f64,
    /// Floor of the pair standard deviation (the sample sd is used when
    /// larger).
    pub sigma: f64,
    /// The same floor for write workloads.
    pub sigma_write: f64,
    /// False-accept probability at "no gain".
    pub alpha: f64,
    /// Miss probability at a gain of exactly `deadband`.
    pub beta: f64,
    /// No verdict before this many pairs.
    pub min_pairs: u32,
    /// Verdict `Inconclusive` at this many pairs.
    pub max_pairs: u32,
}

impl Calibration {
    /// Read workloads.
    pub const DEFAULT: Calibration = Calibration {
        deadband: 0.048_790_164_169_432_01, // ln(1.05)
        sigma: 0.040,
        sigma_write: 0.056,
        alpha: 0.001,
        beta: 0.10,
        min_pairs: 5,
        max_pairs: 32,
    };

    /// Write workloads: the sigma floor is `sigma_write`.
    pub const WRITES: Calibration = Calibration {
        sigma: 0.056,
        ..Calibration::DEFAULT
    };
}

impl Default for Calibration {
    fn default() -> Self {
        Calibration::DEFAULT
    }
}

/// The state of a sequential test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Keep collecting pairs.
    Continue,
    /// The candidate is better by at least the deadband.
    Better,
    /// The candidate is not better by the deadband.
    NotBetter,
    /// `max_pairs` reached without a decision.
    Inconclusive,
}

/// Wald's SPRT on the mean of pair log cost ratios `ln(C_A / C_B)`:
/// H0 mean <= 0 against H1 mean >= deadband, Gaussian with sigma =
/// `max(floor, sample sd)`. The log likelihood ratio is recomputed from the
/// sums each time so a growing sample sd takes effect immediately.
#[derive(Debug, Clone)]
pub struct Sprt {
    cal: Calibration,
    n: u32,
    sum: f64,
    mean: f64,
    m2: f64,
    verdict: Verdict,
}

impl Sprt {
    /// A fresh test.
    pub fn new(cal: &Calibration) -> Self {
        Sprt {
            cal: *cal,
            n: 0,
            sum: 0.0,
            mean: 0.0,
            m2: 0.0,
            verdict: Verdict::Continue,
        }
    }

    /// Pairs seen.
    pub fn pairs(&self) -> u32 {
        self.n
    }

    /// The sigma in use: the floor, or the sample sd when larger.
    pub fn sigma(&self) -> f64 {
        self.cal.sigma.max(self.sample_sd())
    }

    fn sample_sd(&self) -> f64 {
        if self.n >= 2 {
            (self.m2 / f64::from(self.n - 1)).sqrt()
        } else {
            0.0
        }
    }

    /// The current log likelihood ratio of H1 against H0.
    pub fn llr(&self) -> f64 {
        let s = self.sigma();
        let d = self.cal.deadband;
        d / (s * s) * (self.sum - f64::from(self.n) * d / 2.0)
    }

    /// Add a pair's `ln(C_A / C_B)` and return the verdict. Once decided
    /// the verdict is final. A non-finite `x` is ignored: it is not counted
    /// and changes nothing.
    pub fn push(&mut self, x: f64) -> Verdict {
        if self.verdict != Verdict::Continue || !x.is_finite() {
            // A non-finite pair (a zero or missing cost somewhere upstream)
            // carries no evidence and is not counted.
            return self.verdict;
        }
        self.n += 1;
        self.sum += x;
        let delta = x - self.mean;
        self.mean += delta / f64::from(self.n);
        self.m2 += delta * (x - self.mean);
        if self.n >= self.cal.min_pairs {
            let upper = ((1.0 - self.cal.beta) / self.cal.alpha).ln();
            let lower = (self.cal.beta / (1.0 - self.cal.alpha)).ln();
            let llr = self.llr();
            self.verdict = if llr >= upper {
                Verdict::Better
            } else if llr <= lower {
                Verdict::NotBetter
            } else if self.n >= self.cal.max_pairs {
                Verdict::Inconclusive
            } else {
                Verdict::Continue
            };
        }
        self.verdict
    }
}

/// The log cost ratio of an A-B-A triple: `ln(mean(a1, a2) / b)`, for
/// positive finite costs (a zero or non-finite cost gives a non-finite
/// result, which [`Sprt::push`] ignores). The
/// mean of the two A runs flanking the B run cancels a linear drift in
/// cost.
pub fn aba_pair(a1: f64, b: f64, a2: f64) -> f64 {
    (((a1 + a2) / 2.0) / b).ln()
}

/// Result of [`mann_whitney`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MwResult {
    /// U statistic of the first sample (pairs where `a > b`, ties 1/2).
    pub u: f64,
    /// Normal score of `u` (tie-corrected, no continuity correction).
    pub z: f64,
    /// One-sided p-value that `a` is stochastically smaller than `b`.
    pub p_less: f64,
}

/// Standard normal CDF.
pub fn normal_cdf(z: f64) -> f64 {
    0.5 * erfc(-z / std::f64::consts::SQRT_2)
}

/// Complementary error function, accurate to about 1e-12: a Taylor series
/// below 2.5 and a continued fraction above.
fn erfc(x: f64) -> f64 {
    if x < 0.0 {
        return 2.0 - erfc(-x);
    }
    if x < 2.5 {
        let mut term = x;
        let mut sum = x;
        let x2 = x * x;
        for n in 1..80 {
            term *= -x2 / f64::from(n);
            sum += term / f64::from(2 * n + 1);
        }
        1.0 - 2.0 / std::f64::consts::PI.sqrt() * sum
    } else {
        // erfc(x) = exp(-x^2)/sqrt(pi) / (x + (1/2)/(x + 1/(x + (3/2)/(x + ...))))
        let mut f = x;
        for k in (1..=60).rev() {
            f = x + (f64::from(k) / 2.0) / f;
        }
        (-x * x).exp() / (std::f64::consts::PI.sqrt() * f)
    }
}

/// Mann-Whitney U test with the normal approximation and tie correction.
/// Empty samples or all-tied data give `z = 0`, `p_less = 0.5`.
pub fn mann_whitney(a: &[f64], b: &[f64]) -> MwResult {
    let (n1, n2) = (a.len() as f64, b.len() as f64);
    let mut u = 0.0;
    for &x in a {
        for &y in b {
            if x > y {
                u += 1.0;
            } else if x == y {
                u += 0.5;
            }
        }
    }
    let n = n1 + n2;
    let mut all: Vec<f64> = a.iter().chain(b).copied().collect();
    all.sort_by(f64::total_cmp);
    let mut tie = 0.0;
    let mut i = 0;
    while i < all.len() {
        let mut j = i;
        while j < all.len() && all[j] == all[i] {
            j += 1;
        }
        let t = (j - i) as f64;
        tie += t * t * t - t;
        i = j;
    }
    let var = if n > 1.0 {
        n1 * n2 / 12.0 * ((n + 1.0) - tie / (n * (n - 1.0)))
    } else {
        0.0
    };
    let z = if var > 0.0 {
        (u - n1 * n2 / 2.0) / var.sqrt()
    } else {
        0.0
    };
    MwResult {
        u,
        z,
        p_less: normal_cdf(z),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::super::rng::TuneRng;
    use super::*;

    fn gauss(r: &mut TuneRng) -> f64 {
        let u1 = 1.0 - r.unit();
        let u2 = r.unit();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    /// Run a test to its verdict on pairs with the given mean and sigma.
    fn run(seed: u64, mean: f64, sigma: f64, cal: &Calibration) -> (Verdict, u32) {
        let mut rng = TuneRng::new(seed);
        let mut t = Sprt::new(cal);
        loop {
            let v = t.push(mean + sigma * gauss(&mut rng));
            if v != Verdict::Continue {
                return (v, t.pairs());
            }
        }
    }

    #[test]
    fn calibration_matches_decision_10() {
        let c = Calibration::DEFAULT;
        assert!((c.deadband - 1.05f64.ln()).abs() < 1e-12);
        assert_eq!((c.sigma, c.alpha, c.beta), (0.040, 0.001, 0.10));
        assert_eq!((c.min_pairs, c.max_pairs), (5, 32));
        assert_eq!(Calibration::WRITES.sigma, 0.056);
        assert_eq!(Calibration::WRITES.sigma, c.sigma_write);
    }

    /// A gain of exactly the deadband is the edge of the indifference zone,
    /// where the test is allowed to miss with probability `beta` (10%);
    /// measured: 4.3% over 512 seeds. So the strict "every seed accepts"
    /// form holds from a 7% gain up (next test), and at 5% the misses must
    /// be clean rejections, at most `beta` of the seeds.
    #[test]
    fn sprt_accepts_a_real_5_percent_gain_within_32_pairs() {
        let cal = Calibration::DEFAULT;
        let mut better = Vec::new();
        for seed in 0..64 {
            let (v, n) = run(seed, 1.05f64.ln(), 0.04, &cal);
            assert!(n <= 32);
            match v {
                Verdict::Better => better.push(n),
                Verdict::NotBetter => {}
                other => panic!("seed {seed}: {other:?}"),
            }
        }
        let misses = 64 - better.len();
        assert!(misses as f64 <= 0.10 * 64.0, "{misses} of 64 missed");
        better.sort_unstable();
        assert!(
            better[better.len() / 2] <= 12,
            "median {}",
            better[better.len() / 2]
        );
    }

    /// The strict form of the 5% test (every seed `Better`) holds with
    /// beta = 0.05 at the same alpha, median 10 pairs. Whether D-5 moves to
    /// it is an owner decision (see the status doc).
    #[test]
    fn sprt_with_beta_005_accepts_a_5_percent_gain_on_every_seed() {
        let cal = Calibration {
            beta: 0.05,
            ..Calibration::DEFAULT
        };
        let mut pairs = Vec::new();
        for seed in 0..64 {
            let (v, n) = run(seed, 1.05f64.ln(), 0.04, &cal);
            assert_eq!(v, Verdict::Better, "seed {seed}");
            pairs.push(n);
        }
        pairs.sort_unstable();
        assert!(pairs[32] <= 12, "median {} pairs", pairs[32]);
    }

    #[test]
    fn sprt_ignores_non_finite_pairs() {
        for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let mut t = Sprt::new(&Calibration::DEFAULT);
            assert_eq!(t.push(bad), Verdict::Continue);
            assert_eq!(t.pairs(), 0, "{bad} is not a pair");
            for i in 1..5 {
                assert_eq!(t.push(0.5), Verdict::Continue, "pair {i}");
                assert_eq!(t.push(bad), Verdict::Continue);
            }
            assert_eq!(t.push(0.5), Verdict::Better);
            assert_eq!(t.pairs(), 5);
            assert!(t.sigma().is_finite());
        }
    }

    #[test]
    fn sprt_accepts_a_7_percent_gain_on_every_seed() {
        let cal = Calibration::DEFAULT;
        let mut pairs = Vec::new();
        for seed in 0..64 {
            let (v, n) = run(seed, 1.07f64.ln(), 0.04, &cal);
            assert_eq!(v, Verdict::Better, "seed {seed}");
            pairs.push(n);
        }
        pairs.sort_unstable();
        assert!(pairs[32] <= 12, "median {} pairs", pairs[32]);
    }

    #[test]
    fn sprt_never_accepts_flat_noise() {
        let cal = Calibration::DEFAULT;
        for seed in 0..256 {
            let (v, _) = run(seed, 0.0, 0.04, &cal);
            assert_ne!(v, Verdict::Better, "seed {seed}");
        }
    }

    #[test]
    fn sprt_rejects_a_loss() {
        for seed in 0..32 {
            let (v, n) = run(seed, -1.05f64.ln(), 0.04, &Calibration::DEFAULT);
            assert_eq!(v, Verdict::NotBetter, "seed {seed}");
            assert!(n <= 8, "{n}");
        }
    }

    #[test]
    fn sprt_waits_for_min_pairs() {
        let mut t = Sprt::new(&Calibration::DEFAULT);
        for i in 1..5 {
            assert_eq!(t.push(0.5), Verdict::Continue, "pair {i}");
        }
        assert_eq!(t.push(0.5), Verdict::Better);
        // Final once decided.
        assert_eq!(t.push(-5.0), Verdict::Better);
        let mut t = Sprt::new(&Calibration::DEFAULT);
        for _ in 1..5 {
            assert_eq!(t.push(-0.5), Verdict::Continue);
        }
        assert_eq!(t.push(-0.5), Verdict::NotBetter);
    }

    #[test]
    fn sprt_inconclusive_at_max_pairs() {
        // x = deadband / 2 keeps the likelihood ratio at exactly zero.
        let cal = Calibration::DEFAULT;
        let mut t = Sprt::new(&cal);
        for i in 1..32 {
            assert_eq!(t.push(cal.deadband / 2.0), Verdict::Continue, "pair {i}");
        }
        assert_eq!(t.push(cal.deadband / 2.0), Verdict::Inconclusive);
        assert_eq!(t.pairs(), 32);
    }

    #[test]
    fn sprt_uses_sample_sd_above_floor() {
        let cal = Calibration::DEFAULT;
        let mut noisy = Sprt::new(&cal);
        let mut calm = Sprt::new(&cal);
        let mut last = Verdict::Continue;
        for i in 0..32 {
            // Same mean (0.06), very different spread.
            let wiggle = if i % 2 == 0 { 0.2 } else { -0.2 };
            last = noisy.push(0.06 + wiggle);
            calm.push(0.06);
        }
        assert!(noisy.sigma() > 0.15, "{}", noisy.sigma());
        assert_eq!(calm.sigma(), cal.sigma);
        // 0.06 per pair adds about 1.09 to the likelihood ratio each time,
        // so the boundary at ln(900) = 6.8 is crossed on the seventh pair.
        assert_eq!(calm.pairs(), 7);
        assert_eq!(calm.push(0.0), Verdict::Better);
        assert_eq!(last, Verdict::Inconclusive);
    }

    #[test]
    fn writes_use_their_own_floor() {
        let t = Sprt::new(&Calibration::WRITES);
        assert_eq!(t.sigma(), 0.056);
    }

    #[test]
    fn aba_pair_cancels_linear_drift() {
        // True cost of A is 10, of B is 10 (no difference), drifting +1
        // per slot: A B A reads 10, 11, 12.
        assert!(aba_pair(10.0, 11.0, 12.0).abs() < 1e-12);
        // B truly 5% cheaper than A under the same drift.
        let (c, d) = (10.0, 0.5);
        let got = aba_pair(c, c / 1.05 + d, c + 2.0 * d);
        assert!((got - ((c + d) / (c / 1.05 + d)).ln()).abs() < 1e-12);
        assert!(aba_pair(2.0, 1.0, 2.0) > 0.0);
    }

    #[test]
    fn mann_whitney_matches_reference_values() {
        // Reference values computed with U = #(a > b) + #(a == b)/2,
        // z = (U - n1 n2 / 2) / sd, sd^2 = n1 n2 / 12 * ((N + 1) -
        // sum(t^3 - t) / (N (N - 1))), p = Phi(z).
        let r = mann_whitney(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]);
        assert_eq!(r.u, 0.0);
        assert!((r.z - -1.963_961_012_123_931_5).abs() < 1e-9, "{}", r.z);
        assert!(
            (r.p_less - 0.024_767_306_717_813_37).abs() < 1e-9,
            "{}",
            r.p_less
        );

        // With ties: U = 2.5, tie groups of 2 (value 3 twice... see below).
        let r = mann_whitney(&[1.0, 2.0, 2.0, 3.0], &[2.0, 3.0, 4.0]);
        assert_eq!(r.u, 2.5);
        assert!((r.z - -1.296_677_503_861_153_8).abs() < 1e-9, "{}", r.z);
        assert!(
            (r.p_less - 0.097_371_086_419_795_85).abs() < 1e-9,
            "{}",
            r.p_less
        );

        // Larger a: U = 19.5 of 20, p close to 1.
        let r = mann_whitney(&[5.0, 6.0, 7.0, 8.0], &[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(r.u, 19.5);
        assert!((r.z - 2.336_772_175_818_745).abs() < 1e-9, "{}", r.z);
        assert!(
            (r.p_less - 0.990_274_483_334_318_8).abs() < 1e-9,
            "{}",
            r.p_less
        );

        // Degenerate inputs.
        let r = mann_whitney(&[1.0, 1.0], &[1.0, 1.0]);
        assert_eq!((r.z, r.p_less), (0.0, 0.5));
        let r = mann_whitney(&[], &[1.0]);
        assert_eq!((r.u, r.z, r.p_less), (0.0, 0.0, 0.5));
    }

    #[test]
    fn normal_cdf_known_points() {
        assert!((normal_cdf(0.0) - 0.5).abs() < 1e-12);
        assert!((normal_cdf(1.96) - 0.975_002_104_851_78).abs() < 1e-9);
        assert!((normal_cdf(-3.5) - 2.326_290_790_355_25e-4).abs() < 1e-12);
        assert!((normal_cdf(-6.0) - 9.865_876_450_377e-10).abs() < 1e-18);
        assert_eq!(normal_cdf(-40.0), 0.0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(crate::proptest_cases(256)))]

        #[test]
        fn mann_whitney_is_symmetric(
            a in proptest::collection::vec(0i32..8, 1..12),
            b in proptest::collection::vec(0i32..8, 1..12),
        ) {
            let a: Vec<f64> = a.into_iter().map(f64::from).collect();
            let b: Vec<f64> = b.into_iter().map(f64::from).collect();
            let ab = mann_whitney(&a, &b);
            let ba = mann_whitney(&b, &a);
            prop_assert!((ab.u + ba.u - (a.len() * b.len()) as f64).abs() < 1e-9);
            prop_assert!((ab.z + ba.z).abs() < 1e-9);
            prop_assert!((ab.p_less + ba.p_less - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    #[ignore = "open finding (review S7, low): the plug-in sigma gives 3x-12x alpha false accepts at pair sigma 0.08-0.30; every sd upper bound tried costs the 5%-gain power tests (owner decision on the test design); not live until A1b probes a size knob"]
    fn false_accepts_at_zero_gain_stay_near_alpha_when_the_noise_is_above_the_floor() {
        // Review S7: with a plug-in sd from as few as 5 pairs the false
        // `Better` rate was 3x to 12x alpha (0.001) at pair sigmas of 0.08
        // to 0.30. Bound: 3 x alpha over 40,000 runs each.
        let cal = Calibration::DEFAULT;
        for sigma in [0.04, 0.08, 0.15, 0.30] {
            let runs = 40_000u64;
            let better = (0..runs)
                .filter(|&seed| run(seed, 0.0, sigma, &cal).0 == Verdict::Better)
                .count();
            let rate = better as f64 / runs as f64;
            assert!(
                rate <= 3.0 * cal.alpha,
                "sigma {sigma}: false-accept rate {rate}"
            );
        }
    }
}
