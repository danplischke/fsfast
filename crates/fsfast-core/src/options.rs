//! Strict `storage_options` parsing.
//!
//! Every backend constructor takes an [`Options`] map (built from Python
//! keyword arguments) and reads it through an [`OptionReader`]. Unknown keys
//! are an error: silently ignoring a typo'd credential or endpoint option is a
//! classic source of "why is it talking to the wrong bucket" bugs.
//! Options that exist in the reference implementation but have no effect in
//! fsfast must be consumed explicitly with [`OptionReader::accept_ignored`].
//!
//! # Where a value came from (ADR-0004 §1)
//!
//! The reader also records which keys the *user* supplied, as opposed to
//! defaults that a Python class forwards on its own (s3fs's
//! `max_concurrency=10`). A caller that knows the difference sends the
//! reserved key [`EXPLICIT_KEYS_OPTION`] with the list of user keys; the
//! reader removes it before any getter or `finish()` sees it. Without it
//! (every Rust and CLI caller) each present, non-`None` key is
//! [`OptionSource::Explicit`]. The source never changes a parsed value; it
//! only labels it (for the autotuner's pin table and `stats()`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use crate::{Error, Result, Value};

/// Raw option map.
pub type Options = BTreeMap<String, Value>;

/// Reserved option key: the list of keys the user actually supplied (dotted
/// paths for nested maps, e.g. `"config_kwargs.max_pool_connections"`).
/// Read and removed by [`OptionReader::new`]; it never reaches a backend's
/// getters and is never an unknown option. Only the top-level map may carry
/// it: inside a nested map it is an ordinary (unknown) key.
pub const EXPLICIT_KEYS_OPTION: &str = "_fsfast_explicit";

/// Where an option's value came from, as far as the caller told us.
///
/// The derived order is the strength used when aliases disagree:
/// `Explicit > Forwarded > Absent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OptionSource {
    /// Absent, or present with a `None` value: the backend default applies.
    Absent,
    /// Present, but the caller declared it a forwarded class default (a
    /// Python class that passes s3fs's `max_concurrency=10` on its own).
    Forwarded,
    /// Present and supplied by the user.
    Explicit,
}

impl OptionSource {
    /// Stable lower-case name (`"absent"`, `"forwarded"`, `"explicit"`).
    pub fn as_str(self) -> &'static str {
        match self {
            OptionSource::Absent => "absent",
            OptionSource::Forwarded => "forwarded",
            OptionSource::Explicit => "explicit",
        }
    }
}

/// The sources of all present keys, kept by a backend after
/// [`OptionReader::finish_with_sources`]. Keys of nested maps are dotted
/// paths (`"config_kwargs.max_pool_connections"`). A key that is not
/// recorded is [`OptionSource::Absent`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionSources {
    map: BTreeMap<String, OptionSource>,
}

impl OptionSources {
    /// The source of `key` (a dotted path for nested keys).
    pub fn source(&self, key: &str) -> OptionSource {
        self.map.get(key).copied().unwrap_or(OptionSource::Absent)
    }

    /// Whether the user supplied `key`.
    pub fn is_explicit(&self, key: &str) -> bool {
        self.source(key) == OptionSource::Explicit
    }

    /// Every recorded key with its source, sorted by key.
    pub fn iter(&self) -> impl Iterator<Item = (&str, OptionSource)> {
        self.map.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// Record `key` (keeps the stronger source when it is already present).
    pub fn insert(&mut self, key: impl Into<String>, source: OptionSource) {
        if source == OptionSource::Absent {
            return;
        }
        let e = self.map.entry(key.into()).or_insert(source);
        *e = (*e).max(source);
    }

    /// Add every entry of `other` (the sources of a nested reader, whose
    /// keys are already dotted paths).
    pub fn merge(&mut self, other: OptionSources) {
        for (k, v) in other.map {
            self.insert(k, v);
        }
    }

    /// Number of recorded keys.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether no key is recorded.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// How a reader decides the source of a present key.
#[derive(Debug, Clone, Default)]
struct SourceRule {
    /// The keys listed in the reserved key (full dotted paths); `None`
    /// when the caller sent no list (everything present is explicit).
    listed: Option<Arc<BTreeSet<String>>>,
    /// Dotted prefix of this reader's keys (`""` at the top level,
    /// `"config_kwargs."` for a nested map).
    prefix: String,
    /// The source of the parent key of a nested map.
    parent: Option<OptionSource>,
}

impl SourceRule {
    fn source_of_present(&self, key: &str) -> OptionSource {
        if self.parent == Some(OptionSource::Explicit) {
            return OptionSource::Explicit;
        }
        match &self.listed {
            None => OptionSource::Explicit,
            Some(l) => {
                if l.contains(&format!("{}{key}", self.prefix)) {
                    OptionSource::Explicit
                } else {
                    OptionSource::Forwarded
                }
            }
        }
    }
}

/// Typed, consumption-tracking reader over an [`Options`] map.
#[derive(Debug)]
pub struct OptionReader {
    protocol: &'static str,
    opts: Options,
    consumed: BTreeSet<String>,
    rule: SourceRule,
    /// A malformed reserved key: reported by `finish()` (never ignored).
    reserved_error: Option<Error>,
}

impl OptionReader {
    /// A reader over `opts`. Removes and parses the reserved
    /// [`EXPLICIT_KEYS_OPTION`] key; a malformed one (not a list of strings)
    /// makes [`OptionReader::finish`] fail with `InvalidInput`.
    pub fn new(protocol: &'static str, mut opts: Options) -> Self {
        let mut reserved_error = None;
        let listed = match opts.remove(EXPLICIT_KEYS_OPTION) {
            None => None,
            Some(Value::List(items)) => {
                let mut set = BTreeSet::new();
                for v in items {
                    match v {
                        Value::Str(s) => {
                            set.insert(s);
                        }
                        other => {
                            reserved_error = Some(Error::invalid_input(format!(
                                "{protocol}: option '{EXPLICIT_KEYS_OPTION}' must be a list of \
                                 strings, got an item of type {}",
                                other.type_name()
                            )));
                        }
                    }
                }
                Some(Arc::new(set))
            }
            Some(other) => {
                reserved_error = Some(Error::invalid_input(format!(
                    "{protocol}: option '{EXPLICIT_KEYS_OPTION}' must be a list of strings, got {}",
                    other.type_name()
                )));
                None
            }
        };
        OptionReader {
            protocol,
            opts,
            consumed: BTreeSet::new(),
            rule: SourceRule {
                listed,
                prefix: String::new(),
                parent: None,
            },
            reserved_error,
        }
    }

    /// A nested reader: never reads a reserved key, inherits the parent's
    /// sources under `prefix`.
    fn new_nested(protocol: &'static str, opts: Options, rule: SourceRule) -> Self {
        OptionReader {
            protocol,
            opts,
            consumed: BTreeSet::new(),
            rule,
            reserved_error: None,
        }
    }

    /// Where the value of `key` came from (`Absent` for an absent key or a
    /// `None` value). Does not mark the key consumed.
    pub fn source(&self, key: &str) -> OptionSource {
        match self.opts.get(key) {
            None | Some(Value::Null) => OptionSource::Absent,
            Some(_) => self.rule.source_of_present(key),
        }
    }

    /// The strongest source among aliases (see [`OptionReader::string_any`]).
    pub fn source_any(&self, keys: &[&str]) -> OptionSource {
        keys.iter()
            .map(|k| self.source(k))
            .max()
            .unwrap_or(OptionSource::Absent)
    }

    /// The sources of every present key of this reader (dotted paths), as
    /// [`OptionReader::finish_with_sources`] reports them.
    pub fn sources(&self) -> OptionSources {
        let mut out = OptionSources::default();
        for k in self.opts.keys() {
            out.insert(format!("{}{k}", self.rule.prefix), self.source(k));
        }
        out
    }

    fn take(&mut self, key: &str) -> Option<&Value> {
        let v = self.opts.get(key)?;
        self.consumed.insert(key.to_owned());
        if v.is_null() { None } else { Some(v) }
    }

    fn type_err(&self, key: &str, want: &str, got: &Value) -> Error {
        Error::invalid_input(format!(
            "{}: option '{key}' must be {want}, got {}",
            self.protocol,
            got.type_name()
        ))
    }

    /// Raw value (any type). `None` if absent or `None` in Python.
    pub fn value(&mut self, key: &str) -> Option<Value> {
        self.take(key).cloned()
    }

    pub fn string(&mut self, key: &str) -> Result<Option<String>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(Value::Str(s)) => Ok(Some(s)),
            Some(v) => Err(self.type_err(key, "a string", &v)),
        }
    }

    /// First present key among aliases (all aliases are marked consumed).
    pub fn string_any(&mut self, keys: &[&str]) -> Result<Option<String>> {
        let mut found = None;
        for k in keys {
            let v = self.string(k)?;
            if found.is_none() {
                found = v;
            }
        }
        Ok(found)
    }

    pub fn bool(&mut self, key: &str) -> Result<Option<bool>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(b)),
            Some(Value::Int(i)) if i == 0 || i == 1 => Ok(Some(i == 1)),
            Some(Value::Str(s)) => match s.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Ok(Some(true)),
                "false" | "0" | "no" | "off" => Ok(Some(false)),
                _ => Err(Error::invalid_input(format!(
                    "{}: option '{key}' must be a boolean, got {s:?}",
                    self.protocol
                ))),
            },
            Some(v) => Err(self.type_err(key, "a boolean", &v)),
        }
    }

    pub fn i64(&mut self, key: &str) -> Result<Option<i64>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(v) => match v.as_i64() {
                Some(i) => Ok(Some(i)),
                None => match &v {
                    Value::Str(s) => s
                        .parse()
                        .map(Some)
                        .map_err(|_| self.type_err(key, "an integer", &v)),
                    _ => Err(self.type_err(key, "an integer", &v)),
                },
            },
        }
    }

    pub fn u64(&mut self, key: &str) -> Result<Option<u64>> {
        match self.i64(key)? {
            None => Ok(None),
            Some(i) if i >= 0 => Ok(Some(i as u64)),
            Some(i) => Err(Error::invalid_input(format!(
                "{}: option '{key}' must be non-negative, got {i}",
                self.protocol
            ))),
        }
    }

    pub fn usize(&mut self, key: &str) -> Result<Option<usize>> {
        Ok(self.u64(key)?.map(|v| v as usize))
    }

    pub fn f64(&mut self, key: &str) -> Result<Option<f64>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(v) => v
                .as_f64()
                .map(Some)
                .ok_or_else(|| self.type_err(key, "a number", &v)),
        }
    }

    /// Seconds as int/float → Duration.
    pub fn duration_secs(&mut self, key: &str) -> Result<Option<Duration>> {
        match self.f64(key)? {
            None => Ok(None),
            Some(s) if s >= 0.0 && s.is_finite() => Ok(Some(Duration::from_secs_f64(s))),
            Some(s) => Err(Error::invalid_input(format!(
                "{}: option '{key}' must be a non-negative number of seconds, got {s}",
                self.protocol
            ))),
        }
    }

    pub fn map(&mut self, key: &str) -> Result<Option<BTreeMap<String, Value>>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(Value::Map(m)) => Ok(Some(m)),
            Some(v) => Err(self.type_err(key, "a dict", &v)),
        }
    }

    /// A nested option map read with its own strict reader (e.g. s3fs
    /// `client_kwargs`). The nested reader's protocol label is the parent's.
    ///
    /// Keys of the nested reader are `Explicit` when the parent key is, or
    /// when their dotted path (`"<key>.<nested key>"`) is listed in the
    /// reserved key; a nested map never carries a reserved key of its own.
    pub fn nested(&mut self, key: &str) -> Result<Option<OptionReader>> {
        let parent = self.source(key);
        let rule = SourceRule {
            listed: self.rule.listed.clone(),
            prefix: format!("{}{key}.", self.rule.prefix),
            parent: Some(parent),
        };
        Ok(self
            .map(key)?
            .map(|m| OptionReader::new_nested(self.protocol, m, rule)))
    }

    pub fn string_map(&mut self, key: &str) -> Result<Option<BTreeMap<String, String>>> {
        match self.map(key)? {
            None => Ok(None),
            Some(m) => m
                .into_iter()
                .map(|(k, v)| match v {
                    Value::Str(s) => Ok((k, s)),
                    other => Err(self.type_err(key, "a dict of strings", &other)),
                })
                .collect::<Result<_>>()
                .map(Some),
        }
    }

    pub fn string_list(&mut self, key: &str) -> Result<Option<Vec<String>>> {
        match self.take(key).cloned() {
            None => Ok(None),
            Some(Value::Str(s)) => Ok(Some(vec![s])),
            Some(Value::List(l)) => l
                .into_iter()
                .map(|v| match v {
                    Value::Str(s) => Ok(s),
                    other => Err(self.type_err(key, "a list of strings", &other)),
                })
                .collect::<Result<_>>()
                .map(Some),
            Some(v) => Err(self.type_err(key, "a list of strings", &v)),
        }
    }

    /// Mark keys accepted for compatibility with the reference implementation
    /// that intentionally have no effect in fsfast.
    pub fn accept_ignored(&mut self, keys: &[&str]) {
        for k in keys {
            if self.opts.contains_key(*k) {
                self.consumed.insert((*k).to_owned());
            }
        }
    }

    /// Keys present but not yet consumed.
    pub fn remaining(&self) -> Vec<String> {
        self.opts
            .keys()
            .filter(|k| !self.consumed.contains(*k))
            .cloned()
            .collect()
    }

    /// Error if any key was not consumed (or the reserved key was
    /// malformed).
    pub fn finish(self) -> Result<()> {
        if let Some(e) = self.reserved_error {
            return Err(e);
        }
        let rest = self.remaining();
        if rest.is_empty() {
            Ok(())
        } else {
            Err(Error::invalid_input(format!(
                "{}: unknown or unsupported option(s): {}",
                self.protocol,
                rest.join(", ")
            )))
        }
    }
}

impl OptionReader {
    /// [`OptionReader::finish`] that also returns the sources of every
    /// present key. Errors are exactly those of `finish()`.
    pub fn finish_with_sources(self) -> Result<OptionSources> {
        let sources = self.sources();
        self.finish()?;
        Ok(sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, Value)]) -> Options {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn typed_reads_and_strictness() {
        let mut r = OptionReader::new(
            "s3",
            opts(&[
                ("key", "AK".into()),
                ("anon", Value::Str("true".into())),
                ("max_concurrency", Value::Int(8)),
                ("timeout", Value::Float(1.5)),
                ("typo", Value::Int(1)),
                ("secret", Value::Null),
            ]),
        );
        assert_eq!(r.string("key").unwrap().as_deref(), Some("AK"));
        assert_eq!(r.bool("anon").unwrap(), Some(true));
        assert_eq!(r.usize("max_concurrency").unwrap(), Some(8));
        assert_eq!(
            r.duration_secs("timeout").unwrap(),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(r.string("secret").unwrap(), None);
        let err = r.finish().unwrap_err();
        assert!(err.to_string().contains("typo"), "{err}");
    }

    #[test]
    fn type_errors() {
        let mut r = OptionReader::new("smb", opts(&[("port", "abc".into())]));
        assert!(r.u64("port").is_err());
    }

    fn list(keys: &[&str]) -> Value {
        Value::List(keys.iter().map(|k| Value::Str((*k).into())).collect())
    }

    #[test]
    fn without_reserved_key_every_present_key_is_explicit() {
        let r = OptionReader::new(
            "s3",
            opts(&[("a", Value::Int(1)), ("b", Value::Null), ("c", "x".into())]),
        );
        assert_eq!(r.source("a"), OptionSource::Explicit);
        assert_eq!(r.source("b"), OptionSource::Absent);
        assert_eq!(r.source("c"), OptionSource::Explicit);
        assert_eq!(r.source("missing"), OptionSource::Absent);
        let mut r = r;
        r.accept_ignored(&["a", "b", "c"]);
        let s = r.finish_with_sources().unwrap();
        assert_eq!(
            s.iter().collect::<Vec<_>>(),
            vec![("a", OptionSource::Explicit), ("c", OptionSource::Explicit)]
        );
        assert!(s.is_explicit("a"));
        assert_eq!(s.source("b"), OptionSource::Absent);
    }

    #[test]
    fn reserved_key_marks_forwarded_and_is_removed() {
        let mut r = OptionReader::new(
            "s3",
            opts(&[
                ("max_concurrency", Value::Int(10)),
                ("key", "AK".into()),
                ("gone", Value::Null),
                (EXPLICIT_KEYS_OPTION, list(&["key", "gone", "absent"])),
            ]),
        );
        assert_eq!(r.source("max_concurrency"), OptionSource::Forwarded);
        assert_eq!(r.source("key"), OptionSource::Explicit);
        assert_eq!(r.source("gone"), OptionSource::Absent);
        assert_eq!(r.source(EXPLICIT_KEYS_OPTION), OptionSource::Absent);
        // The value is unchanged: only the label differs.
        assert_eq!(r.usize("max_concurrency").unwrap(), Some(10));
        assert_eq!(r.string("key").unwrap().as_deref(), Some("AK"));
        assert_eq!(r.remaining(), vec!["gone".to_owned()]);
        r.accept_ignored(&["gone"]);
        let s = r.finish_with_sources().unwrap();
        assert_eq!(s.source("max_concurrency"), OptionSource::Forwarded);
        assert_eq!(s.source("key"), OptionSource::Explicit);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn finish_errors_are_unchanged_by_the_reserved_key() {
        let base = opts(&[("typo", Value::Int(1)), ("other", Value::Int(2))]);
        let plain = OptionReader::new("s3", base.clone()).finish().unwrap_err();
        let mut with = base.clone();
        with.insert(EXPLICIT_KEYS_OPTION.into(), list(&["typo"]));
        let marked = OptionReader::new("s3", with.clone()).finish().unwrap_err();
        assert_eq!(plain.to_string(), marked.to_string());
        assert_eq!(plain.kind(), marked.kind());
        let marked2 = OptionReader::new("s3", with)
            .finish_with_sources()
            .unwrap_err();
        assert_eq!(plain.to_string(), marked2.to_string());
    }

    #[test]
    fn malformed_reserved_key_is_an_error() {
        for bad in [
            Value::Str("key".into()),
            Value::Int(1),
            Value::List(vec![Value::Int(1)]),
            Value::List(vec!["a".into(), Value::Null]),
        ] {
            let r = OptionReader::new("s3", opts(&[(EXPLICIT_KEYS_OPTION, bad.clone())]));
            let err = r.finish().unwrap_err();
            assert_eq!(err.kind(), crate::ErrorKind::InvalidInput, "{bad:?}");
            assert!(err.to_string().contains(EXPLICIT_KEYS_OPTION), "{err}");
        }
        // An empty list is valid: nothing is explicit.
        let r = OptionReader::new(
            "s3",
            opts(&[(EXPLICIT_KEYS_OPTION, list(&[])), ("a", Value::Int(1))]),
        );
        assert_eq!(r.source("a"), OptionSource::Forwarded);
    }

    #[test]
    fn nested_readers_inherit_sources() {
        let mut inner = Options::new();
        inner.insert("max_pool_connections".into(), Value::Int(50));
        inner.insert("retries".into(), Value::Int(3));
        // Parent explicit: every nested key is explicit.
        let mut r = OptionReader::new(
            "s3",
            opts(&[
                ("config_kwargs", Value::Map(inner.clone())),
                (EXPLICIT_KEYS_OPTION, list(&["config_kwargs"])),
            ]),
        );
        let mut n = r.nested("config_kwargs").unwrap().unwrap();
        assert_eq!(n.source("retries"), OptionSource::Explicit);
        n.accept_ignored(&["retries", "max_pool_connections"]);
        let ns = n.finish_with_sources().unwrap();
        assert!(ns.is_explicit("config_kwargs.max_pool_connections"));
        let mut s = r.finish_with_sources().unwrap();
        s.merge(ns);
        assert!(s.is_explicit("config_kwargs"));
        assert!(s.is_explicit("config_kwargs.retries"));

        // Parent forwarded; one nested key listed by its dotted path.
        let mut r = OptionReader::new(
            "s3",
            opts(&[
                ("config_kwargs", Value::Map(inner.clone())),
                (
                    EXPLICIT_KEYS_OPTION,
                    list(&["config_kwargs.max_pool_connections"]),
                ),
            ]),
        );
        let n = r.nested("config_kwargs").unwrap().unwrap();
        assert_eq!(n.source("max_pool_connections"), OptionSource::Explicit);
        assert_eq!(n.source("retries"), OptionSource::Forwarded);

        // No reserved key: nested keys are explicit (today's meaning).
        let mut r = OptionReader::new("s3", opts(&[("config_kwargs", Value::Map(inner))]));
        let n = r.nested("config_kwargs").unwrap().unwrap();
        assert_eq!(n.source("retries"), OptionSource::Explicit);
    }

    #[test]
    fn nested_reserved_key_is_an_unknown_option() {
        let mut inner = Options::new();
        inner.insert(EXPLICIT_KEYS_OPTION.into(), list(&["x"]));
        let mut r = OptionReader::new("s3", opts(&[("client_kwargs", Value::Map(inner))]));
        let n = r.nested("client_kwargs").unwrap().unwrap();
        let err = n.finish().unwrap_err();
        assert!(err.to_string().contains("unknown"), "{err}");
    }

    #[test]
    fn aliases_take_the_strongest_source() {
        let r = OptionReader::new(
            "s3",
            opts(&[
                ("key", "a".into()),
                ("aws_access_key_id", "b".into()),
                (EXPLICIT_KEYS_OPTION, list(&["aws_access_key_id"])),
            ]),
        );
        assert_eq!(r.source("key"), OptionSource::Forwarded);
        assert_eq!(
            r.source_any(&["key", "aws_access_key_id"]),
            OptionSource::Explicit
        );
        assert_eq!(r.source_any(&["nope"]), OptionSource::Absent);
        assert!(OptionSource::Explicit > OptionSource::Forwarded);
        assert!(OptionSource::Forwarded > OptionSource::Absent);
    }
}
