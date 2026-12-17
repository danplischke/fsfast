//! The pin table: what a user-supplied option means for the tuner
//! (ADR-0004 §6, PLAN §4.9 safety rule 1).
//!
//! Each backend crate declares `pub const PINS: &[PinRule]` next to its
//! option parser: the reference option name (a dotted path for nested
//! maps), the [`Knob`] it sets and its [`PinClass`]. [`resolve`] maps the
//! parsed [`OptionSources`] through the table:
//!
//! * absent and forwarded options (a Python class default) give
//!   [`KnobSource::Default`];
//! * an explicit wire-shaping option (part, request and chunk sizes) is an
//!   exact pin ([`KnobSource::UserPinned`]);
//! * an explicit concurrency option is an exact pin or a ceiling
//!   ([`KnobSource::UserCeiling`]) according to [`ConcurrencyPins`], the
//!   one switch for owner decision 8 (decided: ceiling, see
//!   [`DEFAULT_CONCURRENCY_PINS`]).
//!
//! **No value changes in A0b**: no controller exists, so a pin of either
//! kind leaves the user's value in place; only the reported source differs.

use std::collections::BTreeMap;

use fsfast_core::{OptionSource, OptionSources};

/// A tunable parameter (PLAN §4.9 "Knob inventory").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Knob {
    /// Size of one ranged read request.
    RequestSize,
    /// Parallel requests of one large read.
    StreamsPerRead,
    /// Requests in flight per endpoint (connection pool).
    EndpointConcurrency,
    /// Multipart upload part size.
    PartSize,
    /// Parts uploaded concurrently.
    UploadConcurrency,
    /// Resumable-upload chunk size (GCS).
    UploadChunkSize,
    /// Server-side copy part size.
    CopyPartSize,
    /// Largest gap bridged when coalescing ranges.
    CoalesceGap,
    /// Largest coalesced request.
    MaxCoalesced,
    /// Largest readahead window.
    ReadaheadMax,
    /// Blocks of a block cache.
    BlockCacheBlocks,
    /// Cache strategy of a file object (`cache_type`).
    CacheStrategy,
    /// Connections per pool (SMB, SFTP).
    Connections,
    /// SFTP requests in flight per handle.
    SftpMaxInflight,
    /// SFTP read/write chunk size.
    SftpChunk,
    /// SMB requests in flight.
    SmbMaxInflight,
    /// SMB credits requested.
    SmbMaxCredits,
    /// SMB read chunk size.
    SmbReadChunk,
    /// SMB write chunk size.
    SmbWriteChunk,
    /// Fan-out of batch operations.
    BatchFanOut,
    /// Upload part size of a file opened for writing when `open()` gives
    /// no `block_size`: a filesystem-level default the Python class
    /// forwards per open (S3's `default_block_size`), which can differ
    /// from the backend's own [`Knob::PartSize`] used by `put`/`pipe`.
    /// Reported by fsfast-py, not by the backends (ADR-0004 note 22).
    OpenPartSize,
    /// The governor's request-rate limit, in milli-requests per second
    /// (`0` = unlimited). Only the decision log reports it: it is not an
    /// option-visible knob.
    RequestRate,
}

impl Knob {
    /// Every knob, in declaration order.
    pub const ALL: [Knob; 22] = [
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
        Knob::CacheStrategy,
        Knob::Connections,
        Knob::SftpMaxInflight,
        Knob::SftpChunk,
        Knob::SmbMaxInflight,
        Knob::SmbMaxCredits,
        Knob::SmbReadChunk,
        Knob::SmbWriteChunk,
        Knob::BatchFanOut,
        Knob::OpenPartSize,
        Knob::RequestRate,
    ];

    /// snake_case name, the `stats()["tuner"]["knobs"]` key.
    pub fn name(self) -> &'static str {
        match self {
            Knob::RequestSize => "request_size",
            Knob::StreamsPerRead => "streams_per_read",
            Knob::EndpointConcurrency => "endpoint_concurrency",
            Knob::PartSize => "part_size",
            Knob::UploadConcurrency => "upload_concurrency",
            Knob::UploadChunkSize => "upload_chunk_size",
            Knob::CopyPartSize => "copy_part_size",
            Knob::CoalesceGap => "coalesce_gap",
            Knob::MaxCoalesced => "max_coalesced",
            Knob::ReadaheadMax => "readahead_max",
            Knob::BlockCacheBlocks => "block_cache_blocks",
            Knob::CacheStrategy => "cache_strategy",
            Knob::Connections => "connections",
            Knob::SftpMaxInflight => "sftp_max_inflight",
            Knob::SftpChunk => "sftp_chunk",
            Knob::SmbMaxInflight => "smb_max_inflight",
            Knob::SmbMaxCredits => "smb_max_credits",
            Knob::SmbReadChunk => "smb_read_chunk",
            Knob::SmbWriteChunk => "smb_write_chunk",
            Knob::BatchFanOut => "batch_fan_out",
            Knob::OpenPartSize => "open_part_size",
            Knob::RequestRate => "request_rate",
        }
    }

    /// The knob whose [`Knob::name`] is `name` (the inverse of `name`;
    /// used to read `autotune_bounds` keys).
    pub fn from_name(name: &str) -> Option<Knob> {
        Knob::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// What a user value means for the tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinClass {
    /// Changes what goes on the wire (part, request, chunk sizes, a per-open
    /// `block_size`, the cache strategy): always an exact pin.
    WireShaping,
    /// A concurrency limit: exact pin or ceiling, per [`ConcurrencyPins`].
    Concurrency,
}

/// How a pinned knob is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinKind {
    /// The tuner never moves it.
    Exact,
    /// The tuner may go below it, never above.
    Ceiling,
}

/// The one switch for PLAN decision 8 (open): does an explicit concurrency
/// option pin the knob exactly, or cap it?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyPins {
    /// Explicit concurrency options are exact pins.
    Exact,
    /// Explicit concurrency options are ceilings.
    Ceiling,
}

impl ConcurrencyPins {
    /// `"exact"` or `"ceiling"` (the `stats()["tuner"]["concurrency_pins"]`
    /// value).
    pub fn as_str(self) -> &'static str {
        match self {
            ConcurrencyPins::Exact => "exact",
            ConcurrencyPins::Ceiling => "ceiling",
        }
    }
}

/// PLAN decision 8 (owner, 2026-12-11): `Ceiling`. An explicit concurrency
/// option is an upper bound the tuner may stay below on a congested
/// endpoint but never exceeds; `autotune=False` or `autotune_bounds` give
/// exact control. Until a controller exists the effective values are the
/// same either way; only the reported source (`user-ceiling`) differs.
pub const DEFAULT_CONCURRENCY_PINS: ConcurrencyPins = ConcurrencyPins::Ceiling;

/// One row of a backend's pin table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRule {
    /// The reference option name (dotted path for nested maps).
    pub option: &'static str,
    /// The knob it sets.
    pub knob: Knob,
    /// Its class.
    pub class: PinClass,
}

impl PinRule {
    /// A wire-shaping rule.
    pub const fn wire(option: &'static str, knob: Knob) -> Self {
        PinRule {
            option,
            knob,
            class: PinClass::WireShaping,
        }
    }

    /// A concurrency rule.
    pub const fn concurrency(option: &'static str, knob: Knob) -> Self {
        PinRule {
            option,
            knob,
            class: PinClass::Concurrency,
        }
    }
}

/// Where a knob's value came from (the `stats()` source labels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KnobSource {
    /// The backend or class default.
    Default,
    /// A persisted profile (A3).
    Profile,
    /// The online tuner (A1a).
    Online,
    /// An exact user pin.
    UserPinned,
    /// A user ceiling.
    UserCeiling,
}

impl KnobSource {
    /// `"default"`, `"profile"`, `"online"`, `"user-pinned"`,
    /// `"user-ceiling"`.
    pub fn as_str(self) -> &'static str {
        match self {
            KnobSource::Default => "default",
            KnobSource::Profile => "profile",
            KnobSource::Online => "online",
            KnobSource::UserPinned => "user-pinned",
            KnobSource::UserCeiling => "user-ceiling",
        }
    }

    /// The pin kind this source implies (`None` for unpinned sources).
    pub fn pin_kind(self) -> Option<PinKind> {
        match self {
            KnobSource::UserPinned => Some(PinKind::Exact),
            KnobSource::UserCeiling => Some(PinKind::Ceiling),
            _ => None,
        }
    }
}

/// The state of one knob of one instance, as `stats()` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnobState {
    /// The effective value.
    pub value: u64,
    /// The value the backend uses when the user sets nothing.
    pub default: u64,
    /// Where `value` came from.
    pub source: KnobSource,
    /// Lowest value the tuner may choose (equal to `value` when exact).
    pub lo: u64,
    /// Highest value the tuner may choose.
    pub hi: u64,
}

impl KnobState {
    /// A knob whose value is fixed for now (no controller exists in A0b):
    /// the bounds are the value itself, except that a ceiling allows
    /// anything from 1 up to the value.
    pub fn fixed(value: u64, default: u64, source: KnobSource) -> Self {
        let lo = if source == KnobSource::UserCeiling {
            1.min(value)
        } else {
            value
        };
        KnobState {
            value,
            default,
            source,
            lo,
            hi: value,
        }
    }
}

/// The source label of one option under `policy`.
pub fn source_for(class: PinClass, src: OptionSource, policy: ConcurrencyPins) -> KnobSource {
    match src {
        OptionSource::Absent | OptionSource::Forwarded => KnobSource::Default,
        OptionSource::Explicit => match (class, policy) {
            (PinClass::WireShaping, _) | (PinClass::Concurrency, ConcurrencyPins::Exact) => {
                KnobSource::UserPinned
            }
            (PinClass::Concurrency, ConcurrencyPins::Ceiling) => KnobSource::UserCeiling,
        },
    }
}

/// Resolve every rule of `table` against the parsed sources. A knob set by
/// several options takes the strongest source (any explicit option pins
/// it). Knobs the table does not mention are absent from the result.
pub fn resolve(
    table: &[PinRule],
    sources: &OptionSources,
    policy: ConcurrencyPins,
) -> BTreeMap<Knob, (KnobSource, Option<PinKind>)> {
    let mut out: BTreeMap<Knob, (KnobSource, Option<PinKind>)> = BTreeMap::new();
    for rule in table {
        let src = source_for(rule.class, sources.source(rule.option), policy);
        let e = out.entry(rule.knob).or_insert((src, src.pin_kind()));
        if src > e.0 {
            *e = (src, src.pin_kind());
        }
    }
    out
}

/// The tuner-side configuration of one instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TuneConfig {
    /// Exact pins or ceilings for explicit concurrency options.
    pub concurrency_pins: ConcurrencyPins,
}

impl Default for TuneConfig {
    fn default() -> Self {
        TuneConfig {
            concurrency_pins: DEFAULT_CONCURRENCY_PINS,
        }
    }
}

/// A backend's knob report: the effective values with their sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnobReport {
    /// One entry per knob the backend has.
    pub knobs: BTreeMap<Knob, KnobState>,
    /// The policy the sources were resolved with.
    pub concurrency_pins: Option<ConcurrencyPins>,
}

impl KnobReport {
    /// A report resolved with `policy` from `table` and `sources`.
    /// `values` gives `(knob, effective value, default value)`; each knob's
    /// source comes from the table (`Default` when no rule names it).
    pub fn build(
        table: &[PinRule],
        sources: &OptionSources,
        policy: ConcurrencyPins,
        values: &[(Knob, u64, u64)],
    ) -> Self {
        let resolved = resolve(table, sources, policy);
        let knobs = values
            .iter()
            .map(|&(k, value, default)| {
                let src = resolved.get(&k).map_or(KnobSource::Default, |r| r.0);
                (k, KnobState::fixed(value, default, src))
            })
            .collect();
        KnobReport {
            knobs,
            concurrency_pins: Some(policy),
        }
    }

    /// The state of `knob`.
    pub fn get(&self, knob: Knob) -> Option<&KnobState> {
        self.knobs.get(&knob)
    }
}

#[cfg(test)]
mod tests {
    use fsfast_core::{EXPLICIT_KEYS_OPTION, OptionReader, Options, Value};

    use super::*;

    #[test]
    fn knob_from_name_round_trips() {
        for k in Knob::ALL {
            assert_eq!(Knob::from_name(k.name()), Some(k), "{k:?}");
        }
        assert_eq!(Knob::from_name("nope"), None);
        assert_eq!(Knob::from_name(""), None);
    }

    #[test]
    fn request_rate_knob_named_and_listed() {
        assert!(Knob::ALL.contains(&Knob::RequestRate));
        assert_eq!(Knob::RequestRate.name(), "request_rate");
        assert_eq!(Knob::from_name("request_rate"), Some(Knob::RequestRate));
        assert_eq!(Knob::ALL.len(), 22);
    }

    const TABLE: &[PinRule] = &[
        PinRule::wire("request_size", Knob::RequestSize),
        PinRule::concurrency("max_concurrency", Knob::StreamsPerRead),
        PinRule::concurrency("max_concurrency", Knob::UploadConcurrency),
        PinRule::wire("part_size", Knob::PartSize),
        PinRule::wire("default_block_size", Knob::PartSize),
        PinRule::concurrency(
            "config_kwargs.max_pool_connections",
            Knob::EndpointConcurrency,
        ),
    ];

    fn sources(pairs: &[(&str, Value)], explicit: Option<&[&str]>) -> OptionSources {
        let mut o: Options = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        if let Some(e) = explicit {
            o.insert(
                EXPLICIT_KEYS_OPTION.into(),
                Value::List(e.iter().map(|s| Value::Str((*s).into())).collect()),
            );
        }
        let mut r = OptionReader::new("s3", o);
        let mut nested = OptionSources::default();
        if let Some(mut n) = r.nested("config_kwargs").unwrap() {
            n.accept_ignored(&["max_pool_connections"]);
            nested = n.finish_with_sources().unwrap();
        }
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| *k).collect();
        r.accept_ignored(&keys);
        let mut s = r.finish_with_sources().unwrap();
        s.merge(nested);
        s
    }

    #[test]
    fn defaults_and_forwarded_are_default() {
        let s = sources(&[("max_concurrency", Value::Int(10))], Some(&[]));
        for policy in [ConcurrencyPins::Exact, ConcurrencyPins::Ceiling] {
            let r = resolve(TABLE, &s, policy);
            assert_eq!(r[&Knob::StreamsPerRead], (KnobSource::Default, None));
            assert_eq!(r[&Knob::RequestSize], (KnobSource::Default, None));
        }
    }

    #[test]
    fn explicit_wire_shaping_is_always_exact() {
        let s = sources(&[("request_size", Value::Int(1 << 20))], None);
        for policy in [ConcurrencyPins::Exact, ConcurrencyPins::Ceiling] {
            let r = resolve(TABLE, &s, policy);
            assert_eq!(
                r[&Knob::RequestSize],
                (KnobSource::UserPinned, Some(PinKind::Exact))
            );
        }
    }

    #[test]
    fn explicit_concurrency_follows_the_switch() {
        let s = sources(&[("max_concurrency", Value::Int(10))], None);
        let exact = resolve(TABLE, &s, ConcurrencyPins::Exact);
        assert_eq!(
            exact[&Knob::StreamsPerRead],
            (KnobSource::UserPinned, Some(PinKind::Exact))
        );
        assert_eq!(exact[&Knob::UploadConcurrency].0, KnobSource::UserPinned);
        let ceil = resolve(TABLE, &s, ConcurrencyPins::Ceiling);
        assert_eq!(
            ceil[&Knob::StreamsPerRead],
            (KnobSource::UserCeiling, Some(PinKind::Ceiling))
        );
    }

    #[test]
    fn any_explicit_alias_pins_and_nested_paths_resolve() {
        let mut ck = Options::new();
        ck.insert("max_pool_connections".into(), Value::Int(50));
        let s = sources(
            &[
                ("default_block_size", Value::Int(5 << 20)),
                ("part_size", Value::Int(8 << 20)),
                ("config_kwargs", Value::Map(ck)),
            ],
            Some(&["default_block_size", "config_kwargs"]),
        );
        let r = resolve(TABLE, &s, ConcurrencyPins::Ceiling);
        assert_eq!(r[&Knob::PartSize].0, KnobSource::UserPinned);
        assert_eq!(r[&Knob::EndpointConcurrency].0, KnobSource::UserCeiling);
    }

    #[test]
    fn report_values_are_unchanged_by_the_policy() {
        let s = sources(&[("max_concurrency", Value::Int(10))], None);
        let values = [(Knob::StreamsPerRead, 10, 16), (Knob::RequestSize, 8, 8)];
        let a = KnobReport::build(TABLE, &s, ConcurrencyPins::Exact, &values);
        let b = KnobReport::build(TABLE, &s, ConcurrencyPins::Ceiling, &values);
        for k in [Knob::StreamsPerRead, Knob::RequestSize] {
            assert_eq!(a.get(k).unwrap().value, b.get(k).unwrap().value);
        }
        let ceil = b.get(Knob::StreamsPerRead).unwrap();
        assert_eq!((ceil.lo, ceil.hi, ceil.default), (1, 10, 16));
        let exact = a.get(Knob::StreamsPerRead).unwrap();
        assert_eq!((exact.lo, exact.hi), (10, 10));
        assert_eq!(
            a.get(Knob::RequestSize).unwrap().source,
            KnobSource::Default
        );
    }

    #[test]
    fn names_are_unique_snake_case() {
        let mut seen = std::collections::BTreeSet::new();
        for k in Knob::ALL {
            let n = k.name();
            assert!(n.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{n}");
            assert!(seen.insert(n), "{n}");
        }
        for s in [
            KnobSource::Default,
            KnobSource::Profile,
            KnobSource::Online,
            KnobSource::UserPinned,
            KnobSource::UserCeiling,
        ] {
            assert!(!s.as_str().is_empty());
        }
        assert_eq!(DEFAULT_CONCURRENCY_PINS.as_str(), "ceiling");
    }
}
