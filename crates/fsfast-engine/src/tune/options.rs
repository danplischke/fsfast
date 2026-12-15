//! The user-facing autotune options (PLAN §4.9 "Python API", safety rules 1
//! and 8, owner decisions 6, 8 and 10; A1a decision D-10).
//!
//! [`AutotuneOptions::take`] reads the `autotune*` keys of a `storage_options`
//! map through an [`OptionReader`], so a typo is still an unknown option at
//! `finish()`. The one environment read is [`AutotuneEnv::from_process`];
//! everything else gets the environment as a value, so a simulated world can
//! pass its own.
//!
//! **A1a semantics.** No tuner is attached yet (package 5): `True` and
//! `"online"` both select the online loops, `"profile"` is accepted and moves
//! nothing, `autotune_profile` and `autotune_equal_parts` are
//! [`ErrorKind::Unsupported`]. The kill switch (`autotune=False` or
//! `FSFAST_AUTOTUNE=0`) is the only thing that changes behaviour today: it
//! turns the limiter's slow start off ([`AutotuneOptions::slow_start_threshold`]).
//! An unset option keeps today's slow start.

use std::collections::BTreeMap;

use fsfast_core::{Error, ErrorKind, OptionReader, Result, Value};

use super::objective::{Objective, Preset, PriceTable};
use super::pins::Knob;

/// Environment variable that overrides the `autotune` option.
pub const ENV_AUTOTUNE: &str = "FSFAST_AUTOTUNE";
/// Environment variable naming the default objective preset.
pub const ENV_OBJECTIVE: &str = "FSFAST_TUNE_OBJECTIVE";

/// Whether and how the tuner runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// No tuner (the default).
    #[default]
    Off,
    /// The online loops run (`True` or `"online"`).
    Online,
    /// A stored profile is applied and nothing is probed (A3; accepted and
    /// inert in A1a).
    Profile,
}

/// The environment the autotune options read, as a value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutotuneEnv {
    /// `FSFAST_AUTOTUNE`.
    pub autotune: Option<String>,
    /// `FSFAST_TUNE_OBJECTIVE`.
    pub objective: Option<String>,
}

impl AutotuneEnv {
    /// The process environment: the only place the autotune environment is
    /// read.
    ///
    /// # Panics
    ///
    /// Under feature `sim`, when called on a thread that runs a simulated
    /// world: world code passes its own [`AutotuneEnv`].
    pub fn from_process() -> Self {
        #[cfg(feature = "sim")]
        assert!(
            !fsfast_core::sim::in_world(),
            "world code read the process autotune environment"
        );
        // dst-allow(environment): the one place the autotune environment is read; worlds pass AutotuneEnv explicitly
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        AutotuneEnv {
            autotune: get(ENV_AUTOTUNE),
            objective: get(ENV_OBJECTIVE),
        }
    }
}

/// Parsed autotune options of one instance.
#[derive(Debug, Clone, PartialEq)]
pub struct AutotuneOptions {
    /// Whether and how the tuner runs.
    pub mode: Mode,
    /// `True` (every level) rather than `"online"` (levels 0 and 1 only).
    pub on_all_levels: bool,
    /// Explicit `autotune=False` or `FSFAST_AUTOTUNE=0`: today's knob values
    /// exactly, and slow start off.
    pub kill_switch: bool,
    /// What the tuner minimises.
    pub objective: Objective,
    /// Whether the user (an option or `FSFAST_TUNE_OBJECTIVE`) chose the
    /// objective; `false` reports it as unset in `stats()`.
    pub objective_set: bool,
    /// The objective is a dict or has a `autotune_value_of_time` override
    /// (reported as `"custom"`; a V override keeps the preset's other
    /// parameters and its identity for the loops that key on it).
    pub custom: bool,
    /// Seed of the tuner's RNG (`None`: drawn once at tuner creation).
    pub seed: Option<u64>,
    /// `autotune_bounds`: per-knob `(lo, hi)`; `lo == hi` pins the knob.
    pub bounds: BTreeMap<Knob, (u64, u64)>,
    /// The option-only state, so [`AutotuneOptions::apply_env`] can resolve
    /// the environment again (an instance whose tuner context carries its
    /// own environment).
    #[doc(hidden)]
    pub src: OptionSrc,
}

/// What the `autotune*` options said before any environment applied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OptionSrc {
    mode: Mode,
    on_all_levels: bool,
    kill_switch: bool,
    autotune_present: bool,
    objective: Option<Objective>,
    objective_dict: bool,
    value_of_time: Option<f64>,
    egress_billed: Option<bool>,
}

impl Default for AutotuneOptions {
    fn default() -> Self {
        AutotuneOptions {
            mode: Mode::Off,
            on_all_levels: false,
            kill_switch: false,
            objective: Objective::default(),
            objective_set: false,
            custom: false,
            seed: None,
            bounds: BTreeMap::new(),
            src: OptionSrc::default(),
        }
    }
}

fn bad(msg: impl Into<String>) -> Error {
    Error::invalid_input(msg)
}

/// `Preset` from its name.
fn preset_by_name(name: &str) -> Option<Preset> {
    match name.to_ascii_lowercase().as_str() {
        "balanced" => Some(Preset::Balanced),
        "throughput" => Some(Preset::Throughput),
        "cost" => Some(Preset::Cost),
        "latency" => Some(Preset::Latency),
        _ => None,
    }
}

/// The name of a preset (the `stats()["tuner"]["objective"]` value).
pub fn preset_name(p: Preset) -> &'static str {
    match p {
        Preset::Balanced => "balanced",
        Preset::Throughput => "throughput",
        Preset::Cost => "cost",
        Preset::Latency => "latency",
    }
}

fn number(key: &str, v: &Value) -> Result<f64> {
    v.as_f64()
        .filter(|x| x.is_finite())
        .ok_or_else(|| bad(format!("autotune_objective.{key} must be a number")))
}

fn objective_from_map(m: &BTreeMap<String, Value>) -> Result<Objective> {
    let mut o = Objective {
        preset: None,
        ..Objective::default()
    };
    for (k, v) in m {
        match k.as_str() {
            "value_of_time" => {
                let x = number(k, v)?;
                if x <= 0.0 {
                    return Err(bad("autotune_objective.value_of_time must be > 0"));
                }
                o.value_of_time = x;
            }
            "slack" => {
                let x = number(k, v)?;
                if x < 0.0 {
                    return Err(bad("autotune_objective.slack must be >= 0"));
                }
                o.slack = x;
            }
            "latency_weight" => {
                let x = number(k, v)?;
                if x < 0.0 {
                    return Err(bad("autotune_objective.latency_weight must be >= 0"));
                }
                o.latency_weight = x;
            }
            "prices" => {
                let Value::Map(p) = v else {
                    return Err(bad("autotune_objective.prices must be a dict"));
                };
                let mut t = PriceTable::ZERO;
                for (pk, pv) in p {
                    let x = number(&format!("prices.{pk}"), pv)?;
                    if x < 0.0 {
                        return Err(bad(format!("autotune_objective.prices.{pk} must be >= 0")));
                    }
                    match pk.as_str() {
                        "get" => t.get = x,
                        "put" => t.put = x,
                        "egress_per_gb" => t.egress_per_byte = x / 1e9,
                        other => {
                            return Err(bad(format!(
                                "unknown key '{other}' in autotune_objective.prices \
                                 (expected get, put, egress_per_gb)"
                            )));
                        }
                    }
                }
                o.prices = t;
            }
            other => {
                return Err(bad(format!(
                    "unknown key '{other}' in autotune_objective (expected value_of_time, \
                     slack, latency_weight, prices)"
                )));
            }
        }
    }
    Ok(o)
}

/// The knobs `autotune_bounds` can bound: every numeric knob the tuner moves.
/// `request_rate` (decision log only), `open_part_size` (report only) and
/// `cache_strategy` (not a number) are not boundable.
const BOUNDABLE: [Knob; 19] = [
    Knob::RequestSize,
    Knob::StreamsPerRead,
    Knob::EndpointConcurrency,
    Knob::PartSize,
    Knob::UploadConcurrency,
    Knob::UploadChunkSize,
    Knob::CopyPartSize,
    Knob::CoalesceGap,
    Knob::MaxCoalesced,
    Knob::ReadaheadMax,
    Knob::BlockCacheBlocks,
    Knob::Connections,
    Knob::SftpMaxInflight,
    Knob::SftpChunk,
    Knob::SmbMaxInflight,
    Knob::SmbMaxCredits,
    Knob::SmbReadChunk,
    Knob::SmbWriteChunk,
    Knob::BatchFanOut,
];

fn bounds_from_value(v: Value) -> Result<BTreeMap<Knob, (u64, u64)>> {
    let Value::Map(m) = v else {
        return Err(bad(format!(
            "autotune_bounds must be a dict of knob name to [lo, hi], got {}",
            v.type_name()
        )));
    };
    let mut out = BTreeMap::new();
    for (name, range) in m {
        let knob = Knob::from_name(&name)
            .filter(|k| BOUNDABLE.contains(k))
            .ok_or_else(|| {
                let names: Vec<&str> = BOUNDABLE.iter().map(|k| k.name()).collect();
                bad(format!(
                    "autotune_bounds: unknown or unboundable knob '{name}' (expected one of {})",
                    names.join(", ")
                ))
            })?;
        let shape = || {
            bad(format!(
                "autotune_bounds['{name}'] must be a [lo, hi] list of integers"
            ))
        };
        let Value::List(items) = &range else {
            return Err(shape());
        };
        let [lo, hi] = items.as_slice() else {
            return Err(shape());
        };
        let (Some(lo), Some(hi)) = (lo.as_i64(), hi.as_i64()) else {
            return Err(shape());
        };
        if lo < 1 || hi < 1 {
            return Err(bad(format!(
                "autotune_bounds['{name}'] must be at least 1 (a zero floor means no capacity)"
            )));
        }
        if lo > hi {
            return Err(bad(format!(
                "autotune_bounds['{name}']: lo {lo} is above hi {hi}"
            )));
        }
        out.insert(knob, (lo as u64, hi as u64));
    }
    Ok(out)
}

impl AutotuneOptions {
    /// Every option key [`AutotuneOptions::take`] consumes.
    pub const KEYS: [&'static str; 8] = [
        "autotune",
        "autotune_objective",
        "autotune_value_of_time",
        "autotune_egress_billed",
        "autotune_seed",
        "autotune_bounds",
        "autotune_profile",
        "autotune_equal_parts",
    ];

    /// Consume the `autotune*` keys of `r`. `env` is the environment (see
    /// [`AutotuneEnv::from_process`]); `FSFAST_AUTOTUNE=0` overrides an
    /// explicit option, the other environment values apply only when the
    /// option is absent.
    pub fn take(r: &mut OptionReader, env: &AutotuneEnv) -> Result<Self> {
        let mut o = AutotuneOptions::default();

        // autotune: bool | "online" | "profile"
        match r.value("autotune") {
            None => {}
            Some(v) => {
                o.src.autotune_present = true;
                match &v {
                    Value::Bool(b) => o.set_bool(*b),
                    Value::Int(i) if *i == 0 || *i == 1 => o.set_bool(*i == 1),
                    Value::Str(s) => match s.to_ascii_lowercase().as_str() {
                        "online" => o.mode = Mode::Online,
                        "profile" => o.mode = Mode::Profile,
                        "true" | "on" | "1" => o.set_bool(true),
                        "false" | "off" | "0" => o.set_bool(false),
                        _ => {
                            return Err(bad(format!(
                                "option 'autotune' must be True, False, \"online\" or \"profile\", got {s:?}"
                            )));
                        }
                    },
                    other => {
                        return Err(bad(format!(
                            "option 'autotune' must be True, False, \"online\" or \"profile\", got {}",
                            other.type_name()
                        )));
                    }
                }
            }
        }
        o.src.mode = o.mode;
        o.src.on_all_levels = o.on_all_levels;
        o.src.kill_switch = o.kill_switch;

        // objective
        match r.value("autotune_objective") {
            None => {}
            Some(Value::Str(name)) => {
                let p = preset_by_name(&name).ok_or_else(|| {
                    bad(format!(
                        "option 'autotune_objective' must be one of balanced, throughput, cost, \
                         latency or a dict, got {name:?}"
                    ))
                })?;
                o.src.objective = Some(Objective::preset(p));
            }
            Some(Value::Map(m)) => {
                o.src.objective = Some(objective_from_map(&m)?);
                o.src.objective_dict = true;
            }
            Some(other) => {
                return Err(bad(format!(
                    "option 'autotune_objective' must be a preset name or a dict, got {}",
                    other.type_name()
                )));
            }
        }
        if let Some(v) = r.f64("autotune_value_of_time")? {
            if !v.is_finite() || v <= 0.0 {
                return Err(bad("option 'autotune_value_of_time' must be a number > 0"));
            }
            o.src.value_of_time = Some(v);
        }
        o.src.egress_billed = r.bool("autotune_egress_billed")?;
        o.apply_env(env)?;

        o.seed = r.u64("autotune_seed")?;
        if let Some(v) = r.value("autotune_bounds") {
            o.bounds = bounds_from_value(v)?;
        }
        if r.value("autotune_profile").is_some() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "option 'autotune_profile' is not supported yet: profile stores arrive with phase A3",
            ));
        }
        if r.value("autotune_equal_parts").is_some() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "option 'autotune_equal_parts' is not supported yet: it arrives with phase A1b",
            ));
        }
        Ok(o)
    }

    /// Resolve the environment over the options as parsed: `FSFAST_AUTOTUNE=0`
    /// overrides an explicit option, the other values apply only when the
    /// option is absent, and `FSFAST_TUNE_OBJECTIVE` applies only when
    /// `autotune_objective` is absent. Idempotent: every call starts from the
    /// option-only state, so a later call with another environment replaces
    /// the effect of an earlier one.
    pub fn apply_env(&mut self, env: &AutotuneEnv) -> Result<()> {
        let src = self.src.clone();
        self.mode = src.mode;
        self.on_all_levels = src.on_all_levels;
        self.kill_switch = src.kill_switch;
        let option_absent = !src.autotune_present;
        if let Some(e) = env.autotune.as_deref() {
            match e.to_ascii_lowercase().as_str() {
                "0" | "false" | "off" => {
                    self.mode = Mode::Off;
                    self.on_all_levels = false;
                    self.kill_switch = true;
                }
                "1" | "true" | "on" if option_absent => {
                    self.mode = Mode::Online;
                    self.on_all_levels = true;
                }
                "online" if option_absent => self.mode = Mode::Online,
                "profile" if option_absent => self.mode = Mode::Profile,
                "1" | "true" | "on" | "online" | "profile" => {}
                _ => {
                    return Err(bad(format!(
                        "{ENV_AUTOTUNE} must be one of 0, false, off, 1, true, on, online, \
                         profile, got {e:?}"
                    )));
                }
            }
        }
        let mut set = false;
        let mut obj = Objective::default();
        match (&src.objective, env.objective.as_deref()) {
            (Some(o), _) => {
                obj = o.clone();
                set = true;
            }
            (None, Some(name)) => {
                let p = preset_by_name(name).ok_or_else(|| {
                    bad(format!(
                        "{ENV_OBJECTIVE} must be one of balanced, throughput, cost, latency, \
                         got {name:?}"
                    ))
                })?;
                obj = Objective::preset(p);
                set = true;
            }
            (None, None) => {}
        }
        if let Some(v) = src.value_of_time {
            obj.value_of_time = v;
            set = true;
        }
        if let Some(b) = src.egress_billed {
            obj.egress_billed = b;
            set = true;
        }
        self.objective = obj;
        self.objective_set = set;
        self.custom = src.objective_dict || src.value_of_time.is_some();
        Ok(())
    }

    fn set_bool(&mut self, on: bool) {
        if on {
            self.mode = Mode::Online;
            self.on_all_levels = true;
        } else {
            self.mode = Mode::Off;
            self.on_all_levels = false;
            self.kill_switch = true;
        }
    }

    /// The slow start threshold the limiter gets: `0` under the kill switch,
    /// else `configured` (today's value). The one place to flip owner flag 1
    /// of A1a (unset versus killed).
    pub fn slow_start_threshold(&self, configured: usize) -> usize {
        if self.kill_switch { 0 } else { configured }
    }

    /// `"off"`, `"on"` (`True`), `"online"` or `"profile"`: the
    /// `stats()["tuner"]["mode"]` value.
    pub fn mode_str(&self) -> &'static str {
        match self.mode {
            Mode::Off => "off",
            Mode::Online if self.on_all_levels => "on",
            Mode::Online => "online",
            Mode::Profile => "profile",
        }
    }

    /// The objective's name: its preset, or `"custom"`.
    pub fn objective_name(&self) -> &'static str {
        if self.custom {
            return "custom";
        }
        self.objective.preset.map_or("custom", preset_name)
    }
}

#[cfg(test)]
mod tests {
    use fsfast_core::Options;

    use super::*;

    fn reader(pairs: &[(&str, Value)]) -> OptionReader {
        let opts: Options = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        OptionReader::new("test", opts)
    }

    fn take(pairs: &[(&str, Value)]) -> Result<AutotuneOptions> {
        take_env(pairs, &AutotuneEnv::default())
    }

    fn take_env(pairs: &[(&str, Value)], env: &AutotuneEnv) -> Result<AutotuneOptions> {
        let mut r = reader(pairs);
        let o = AutotuneOptions::take(&mut r, env)?;
        r.finish()?;
        Ok(o)
    }

    fn env(autotune: Option<&str>, objective: Option<&str>) -> AutotuneEnv {
        AutotuneEnv {
            autotune: autotune.map(str::to_owned),
            objective: objective.map(str::to_owned),
        }
    }

    fn s(v: &str) -> Value {
        Value::Str(v.to_owned())
    }

    fn map(pairs: &[(&str, Value)]) -> Value {
        Value::Map(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn defaults_are_off_and_not_killed() {
        let o = take(&[]).unwrap();
        assert_eq!(o, AutotuneOptions::default());
        assert_eq!(o.mode, Mode::Off);
        assert!(!o.kill_switch && !o.on_all_levels);
        assert_eq!(o.objective, Objective::preset(Preset::Balanced));
        assert_eq!(o.mode_str(), "off");
        assert_eq!(o.seed, None);
        assert!(!o.objective_set);
        assert!(o.bounds.is_empty());
        assert!(
            take(&[("autotune_objective", s("balanced"))])
                .unwrap()
                .objective_set
        );
        assert!(
            take_env(&[], &env(None, Some("cost")))
                .unwrap()
                .objective_set
        );
        // A None value is the same as absent.
        assert_eq!(take(&[("autotune", Value::Null)]).unwrap(), o);
    }

    #[test]
    fn explicit_false_is_the_kill_switch() {
        for v in [Value::Bool(false), Value::Int(0), s("false"), s("off")] {
            let o = take(&[("autotune", v.clone())]).unwrap();
            assert_eq!(o.mode, Mode::Off, "{v:?}");
            assert!(o.kill_switch, "{v:?}");
        }
    }

    #[test]
    fn true_and_online_run_online() {
        let t = take(&[("autotune", Value::Bool(true))]).unwrap();
        assert_eq!(
            (t.mode, t.on_all_levels, t.kill_switch),
            (Mode::Online, true, false)
        );
        assert_eq!(t.mode_str(), "on");
        let o = take(&[("autotune", s("online"))]).unwrap();
        assert_eq!(
            (o.mode, o.on_all_levels, o.kill_switch),
            (Mode::Online, false, false)
        );
        assert_eq!(o.mode_str(), "online");
    }

    #[test]
    fn profile_mode_parses() {
        let o = take(&[("autotune", s("profile"))]).unwrap();
        assert_eq!(o.mode, Mode::Profile);
        assert_eq!(o.mode_str(), "profile");
        assert!(!o.kill_switch);
        let e = take(&[("autotune", s("fast"))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        let e = take(&[("autotune", Value::Int(7))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn env_zero_overrides_an_explicit_true() {
        for z in ["0", "false", "off", "OFF"] {
            let o = take_env(&[("autotune", Value::Bool(true))], &env(Some(z), None)).unwrap();
            assert_eq!(o.mode, Mode::Off, "{z}");
            assert!(o.kill_switch, "{z}");
            assert!(!o.on_all_levels, "{z}");
            let o = take_env(&[], &env(Some(z), None)).unwrap();
            assert!(o.kill_switch, "{z}");
        }
    }

    #[test]
    fn env_on_applies_only_when_option_absent() {
        let o = take_env(&[], &env(Some("1"), None)).unwrap();
        assert_eq!(
            (o.mode, o.on_all_levels, o.kill_switch),
            (Mode::Online, true, false)
        );
        let o = take_env(&[], &env(Some("online"), None)).unwrap();
        assert_eq!((o.mode, o.on_all_levels), (Mode::Online, false));
        let o = take_env(&[], &env(Some("profile"), None)).unwrap();
        assert_eq!(o.mode, Mode::Profile);
        // The option wins over a non-kill env value.
        let o = take_env(&[("autotune", Value::Bool(false))], &env(Some("1"), None)).unwrap();
        assert_eq!(o.mode, Mode::Off);
        assert!(o.kill_switch);
        let o = take_env(&[("autotune", s("online"))], &env(Some("true"), None)).unwrap();
        assert_eq!((o.mode, o.on_all_levels), (Mode::Online, false));
    }

    #[test]
    fn bad_env_value_is_an_error_naming_the_variable() {
        let e = take_env(&[], &env(Some("maybe"), None)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert!(e.message().contains("FSFAST_AUTOTUNE"), "{}", e.message());
        let e = take_env(&[], &env(None, Some("fastest"))).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert!(
            e.message().contains("FSFAST_TUNE_OBJECTIVE"),
            "{}",
            e.message()
        );
    }

    #[test]
    fn objective_presets_and_dict() {
        for (name, p) in [
            ("balanced", Preset::Balanced),
            ("throughput", Preset::Throughput),
            ("cost", Preset::Cost),
            ("latency", Preset::Latency),
        ] {
            let o = take(&[("autotune_objective", s(name))]).unwrap();
            assert_eq!(o.objective, Objective::preset(p), "{name}");
            assert_eq!(o.objective_name(), name);
        }
        // Balanced is V = 10 per hour, 3% slack (owner decision 10).
        let b = Objective::preset(Preset::Balanced);
        assert_eq!((b.value_of_time, b.slack), (10.0, 0.03));
        // The environment names the default preset; the option wins.
        let o = take_env(&[], &env(None, Some("cost"))).unwrap();
        assert_eq!(o.objective, Objective::preset(Preset::Cost));
        let o = take_env(
            &[("autotune_objective", s("throughput"))],
            &env(None, Some("cost")),
        )
        .unwrap();
        assert_eq!(o.objective, Objective::preset(Preset::Throughput));
        // A dict starts from balanced and is custom.
        let o = take(&[(
            "autotune_objective",
            map(&[
                ("value_of_time", Value::Float(2.5)),
                ("slack", Value::Float(0.07)),
                ("latency_weight", Value::Int(1)),
                (
                    "prices",
                    map(&[
                        ("get", Value::Float(4e-7)),
                        ("put", Value::Float(5e-6)),
                        ("egress_per_gb", Value::Float(0.09)),
                    ]),
                ),
            ]),
        )])
        .unwrap();
        assert_eq!(o.objective.preset, None);
        assert_eq!(o.objective_name(), "custom");
        assert_eq!(o.objective.value_of_time, 2.5);
        assert_eq!(o.objective.slack, 0.07);
        assert_eq!(o.objective.latency_weight, 1.0);
        assert_eq!(o.objective.prices.get, 4e-7);
        assert_eq!(o.objective.prices.put, 5e-6);
        assert!((o.objective.prices.egress_per_byte - 0.09e-9).abs() < 1e-21);
        // Errors.
        for bad_v in [
            s("fast"),
            Value::Int(3),
            map(&[("nope", Value::Int(1))]),
            map(&[("value_of_time", Value::Int(0))]),
            map(&[("value_of_time", s("x"))]),
            map(&[("slack", Value::Float(-0.1))]),
            map(&[("prices", map(&[("delete", Value::Int(1))]))]),
            map(&[("prices", Value::Int(1))]),
        ] {
            let e = take(&[("autotune_objective", bad_v.clone())]).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{bad_v:?}");
        }
    }

    #[test]
    fn value_of_time_overrides_preset() {
        let o = take(&[
            ("autotune_objective", s("cost")),
            ("autotune_value_of_time", Value::Float(2.0)),
        ])
        .unwrap();
        assert_eq!(o.objective.value_of_time, 2.0);
        // The rest of the preset stays.
        assert_eq!(o.objective.slack, Objective::preset(Preset::Cost).slack);
        assert_eq!(o.objective_name(), "custom");
        let o = take(&[("autotune_value_of_time", Value::Int(3))]).unwrap();
        assert_eq!(o.objective.value_of_time, 3.0);
        for v in [
            Value::Int(0),
            Value::Float(-1.0),
            Value::Float(f64::NAN),
            s("x"),
        ] {
            let e = take(&[("autotune_value_of_time", v.clone())]).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{v:?}");
        }
    }

    #[test]
    fn egress_billed_defaults_false() {
        assert!(!take(&[]).unwrap().objective.egress_billed);
        let o = take(&[("autotune_egress_billed", Value::Bool(true))]).unwrap();
        assert!(o.objective.egress_billed);
        // A preset name is kept when only the billing flag is set.
        assert_eq!(o.objective_name(), "balanced");
    }

    #[test]
    fn seed_parses_and_rejects_negative() {
        assert_eq!(
            take(&[("autotune_seed", Value::Int(42))]).unwrap().seed,
            Some(42)
        );
        assert_eq!(
            take(&[("autotune_seed", Value::Int(0))]).unwrap().seed,
            Some(0)
        );
        let e = take(&[("autotune_seed", Value::Int(-1))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn bounds_parse_and_reject_unknown_knob_and_inverted_range() {
        let ok = map(&[
            (
                "readahead_max",
                Value::List(vec![Value::Int(1 << 20), Value::Int(8 << 20)]),
            ),
            (
                "endpoint_concurrency",
                Value::List(vec![Value::Int(4), Value::Int(4)]),
            ),
        ]);
        let o = take(&[("autotune_bounds", ok)]).unwrap();
        assert_eq!(o.bounds.get(&Knob::ReadaheadMax), Some(&(1 << 20, 8 << 20)));
        assert_eq!(o.bounds.get(&Knob::EndpointConcurrency), Some(&(4, 4)));
        let l = |a: i64, b: i64| Value::List(vec![Value::Int(a), Value::Int(b)]);
        for bad_v in [
            map(&[("no_such_knob", l(1, 2))]),
            map(&[("readahead_max", l(5, 4))]),
            map(&[("readahead_max", Value::Int(5))]),
            map(&[("readahead_max", Value::List(vec![Value::Int(5)]))]),
            map(&[("readahead_max", Value::List(vec![s("a"), s("b")]))]),
            map(&[("readahead_max", l(-1, 4))]),
            // Report-only or decision-log-only knobs cannot be bounded.
            map(&[("request_rate", l(1, 2))]),
            map(&[("open_part_size", l(1, 2))]),
            map(&[("cache_strategy", l(1, 2))]),
            // A zero floor reaches the controllers as "no capacity".
            map(&[("endpoint_concurrency", l(0, 100))]),
            map(&[("readahead_max", l(0, 100))]),
            Value::Int(1),
        ] {
            let e = take(&[("autotune_bounds", bad_v.clone())]).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::InvalidInput, "{bad_v:?}");
        }
    }

    #[test]
    fn unknown_knob_error_lists_the_valid_names() {
        let l = Value::List(vec![Value::Int(1), Value::Int(2)]);
        let e = take(&[("autotune_bounds", map(&[("max_concurrency", l)]))]).unwrap_err();
        assert!(e.message().contains("streams_per_read"), "{}", e.message());
        assert!(!e.message().contains("request_rate"), "{}", e.message());
    }

    #[test]
    fn value_of_time_override_keeps_the_preset() {
        let o = take(&[
            ("autotune_objective", s("cost")),
            ("autotune_value_of_time", Value::Float(2.0)),
        ])
        .unwrap();
        assert_eq!(o.objective.preset, Some(Preset::Cost));
        assert_eq!(o.objective_name(), "custom");
        assert!(o.custom);
        // A dict is custom and has no preset.
        let o = take(&[("autotune_objective", map(&[("slack", Value::Float(0.1))]))]).unwrap();
        assert_eq!(o.objective.preset, None);
        assert_eq!(o.objective_name(), "custom");
        // A plain preset is not custom.
        let o = take(&[("autotune_objective", s("cost"))]).unwrap();
        assert!(!o.custom);
        assert_eq!(o.objective_name(), "cost");
    }

    #[test]
    fn apply_env_resolves_again_from_the_options() {
        let kill = env(Some("0"), Some("cost"));
        let mut o = take_env(&[("autotune", Value::Bool(true))], &AutotuneEnv::default()).unwrap();
        assert_eq!(o.mode, Mode::Online);
        o.apply_env(&kill).unwrap();
        assert!(o.kill_switch && o.mode == Mode::Off);
        assert_eq!(o.objective.preset, Some(Preset::Cost));
        // Back to no environment: the option alone again.
        o.apply_env(&AutotuneEnv::default()).unwrap();
        assert!(!o.kill_switch && o.mode == Mode::Online && o.on_all_levels);
        assert!(!o.objective_set);
        assert_eq!(o, take(&[("autotune", Value::Bool(true))]).unwrap());
        // An explicit objective beats the environment's.
        let mut o = take(&[("autotune_objective", s("latency"))]).unwrap();
        o.apply_env(&kill).unwrap();
        assert_eq!(o.objective.preset, Some(Preset::Latency));
        assert!(o.apply_env(&env(Some("maybe"), None)).is_err());
    }

    #[test]
    fn profile_and_equal_parts_are_unsupported() {
        let e = take(&[("autotune_profile", s("/tmp/p.json"))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.message().contains("A3"), "{}", e.message());
        let e = take(&[("autotune_equal_parts", Value::Bool(true))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        assert!(e.message().contains("A1b"), "{}", e.message());
        // A None value is absent.
        assert!(take(&[("autotune_profile", Value::Null)]).is_ok());
    }

    #[test]
    fn unknown_autotune_key_fails_finish() {
        let e = take(&[("autotune_speed", Value::Int(1))]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert!(e.message().contains("autotune_speed"), "{}", e.message());
    }

    #[test]
    fn slow_start_threshold_zero_only_under_kill() {
        let mut o = AutotuneOptions::default();
        assert_eq!(o.slow_start_threshold(64), 64);
        assert_eq!(o.slow_start_threshold(0), 0);
        o.mode = Mode::Online;
        assert_eq!(
            o.slow_start_threshold(64),
            64,
            "on keeps slow start until a tuner exists"
        );
        o.kill_switch = true;
        assert_eq!(o.slow_start_threshold(64), 0);
        assert_eq!(
            take(&[("autotune", Value::Bool(false))])
                .unwrap()
                .slow_start_threshold(64),
            0
        );
    }
}
