//! Which events a sink takes: the directives of `RUST_LOG`, in the syntax
//! `fsf` has always accepted (`tracing-subscriber`'s `EnvFilter`).

use std::fmt;

use super::{Level, Metadata};

/// A set of comma-separated directives `target[span{field=value}]=level`.
///
/// * Every part may be left out. A lone word is a level if it reads as one
///   (`error`, `warn`, `info`, `debug`, `trace` in any case, `off`, or `0`
///   to `5`) and a target otherwise. Without a level a directive takes
///   everything.
/// * A target matches the event targets that start with it, so `fsfast_s3`
///   also matches `fsfast_s3::client` (and `fsfast_s3x`).
/// * `{name}` wants events that have the field `name` (`message` is one).
///   Two names cannot be written: their comma ends the directive.
/// * The most specific directive that matches an event decides: the longest
///   target, then the most field names. Of two equal ones, the later.
/// * An event no directive matches is not taken, so an empty set takes
///   nothing.
/// * A directive with a span name or a field value is read and matches
///   nothing, because it selects spans and fsfast has none. (`EnvFilter`
///   also rejected a value that is not a valid regular expression; here it
///   is accepted.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    /// Most specific first.
    directives: Vec<Directive>,
}

/// One directive that can match an event.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Directive {
    target: Option<String>,
    fields: Vec<String>,
    /// `None` is `off`.
    level: Option<Level>,
}

/// A directive that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterError {
    directive: String,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid log filter directive {:?}", self.directive)
    }
}

impl std::error::Error for FilterError {}

impl Filter {
    /// Everything up to `level`.
    pub fn level(level: Level) -> Filter {
        Filter {
            directives: vec![Directive {
                target: None,
                fields: Vec::new(),
                level: Some(level),
            }],
        }
    }

    /// The filter of the environment variable `RUST_LOG`, or everything up
    /// to `default` if it is not set, not Unicode, or has any directive that
    /// cannot be read. Set but empty, it takes nothing.
    pub fn from_env(default: Level) -> Filter {
        std::env::var("RUST_LOG")
            .ok()
            .and_then(|text| Filter::parse(&text).ok())
            .unwrap_or_else(|| Filter::level(default))
    }

    /// Read directives. Empty ones are skipped.
    ///
    /// # Errors
    /// At the first directive that cannot be read.
    pub fn parse(text: &str) -> Result<Filter, FilterError> {
        let mut directives: Vec<Directive> = Vec::new();
        for text in text.split(',').filter(|d| !d.is_empty()) {
            let parsed = parse_directive(text).ok_or_else(|| FilterError {
                directive: text.to_owned(),
            })?;
            let Some(new) = parsed else { continue };
            // Fields are compared in the order written, as `EnvFilter` does.
            match directives
                .iter_mut()
                .find(|d| d.target == new.target && d.fields == new.fields)
            {
                Some(same) => *same = new,
                None => directives.push(new),
            }
        }
        directives.sort_by(|a, b| b.specificity().cmp(&a.specificity()));
        Ok(Filter { directives })
    }

    /// The most verbose level any directive takes.
    pub fn max_level(&self) -> Option<Level> {
        self.directives.iter().filter_map(|d| d.level).max()
    }

    /// Whether an event of this call site is taken.
    pub fn enabled(&self, metadata: &Metadata) -> bool {
        self.directives
            .iter()
            .find(|d| d.matches(metadata))
            .is_some_and(|d| d.level >= Some(metadata.level()))
    }
}

impl Directive {
    /// The order in which directives are tried, greatest first. The text
    /// itself decides between equally specific ones, as in `EnvFilter`:
    /// that matters only for field names, since two targets of the same
    /// length cannot both match.
    fn specificity(&self) -> impl Ord + use<'_> {
        (
            self.target.as_ref().map(String::len),
            self.fields.len(),
            &self.target,
            &self.fields,
        )
    }

    fn matches(&self, metadata: &Metadata) -> bool {
        let target = self.target.as_deref().unwrap_or("");
        metadata.target().starts_with(target)
            && self
                .fields
                .iter()
                .all(|name| metadata.fields().contains(&name.as_str()))
    }
}

/// A level, or `Some(None)` for `off`. Empty is the caller's concern.
fn parse_level(text: &str) -> Option<Option<Level>> {
    const NAMES: [(&str, Option<Level>); 6] = [
        ("off", None),
        ("error", Some(Level::ERROR)),
        ("warn", Some(Level::WARN)),
        ("info", Some(Level::INFO)),
        ("debug", Some(Level::DEBUG)),
        ("trace", Some(Level::TRACE)),
    ];
    if let Ok(number) = text.parse::<usize>() {
        return NAMES.get(number).map(|(_, level)| *level);
    }
    NAMES
        .iter()
        .find(|(name, _)| text.eq_ignore_ascii_case(name))
        .map(|(_, level)| *level)
}

/// One directive without commas. `None`: it cannot be read. `Some(None)`: it
/// selects only spans.
///
/// The rules are those of `Directive::parse` in `tracing-subscriber` 0.3.23
/// (`src/filter/env/directive.rs`), including one that looks like an
/// oversight: whitespace before a directive is skipped when it is scanned,
/// but its parts are then cut out of the unskipped text at the scanned
/// positions. So ` a=info` is refused, and ` info` is the target ` info`.
fn parse_directive(text: &str) -> Option<Option<Directive>> {
    let scanned = text.trim();
    // A cut at scanned positions. Where whitespace of several bytes puts it
    // inside a character, `tracing-subscriber` panics; this refuses.
    let cut = |from: usize, to: usize| text.get(from..to);
    let first = scanned.chars().next()?;
    if first != '[' && !['-', ':', '_'].contains(&first) && !first.is_alphanumeric() {
        return None;
    }

    let mut out = Directive {
        target: None,
        fields: Vec::new(),
        level: Some(Level::TRACE),
    };
    let mut spans_only = false;

    // The target, up to '=' or '['; without either, a level or a target.
    let Some(end) = scanned.find(['=', '[']) else {
        match parse_level(text) {
            Some(level) => out.level = level,
            None => out.target = Some(text.to_owned()),
        }
        return Some(Some(out));
    };
    if end > 0 {
        out.target = Some(cut(0, end)?.to_owned());
    }

    let mut at = end;
    if scanned.get(at..)?.starts_with('[') {
        let start = at + 1;
        let end = start + scanned.get(start..)?.find([']', '{'])?;
        // `[]` names a span with an empty name; `[{` names none.
        let braces = scanned.get(end..)?.starts_with('{');
        spans_only = !braces || end > start;
        at = end;
        if braces {
            let start = at + 1;
            let end = start + scanned.get(start..)?.find('}')?;
            let field = cut(start, end)?;
            if field.is_empty() {
                return None;
            }
            match field.split_once('=') {
                Some(_) => spans_only = true,
                None => out.fields.push(field.to_owned()),
            }
            at = end + 1;
        }
        // The ']' and, if anything follows, a '='.
        if !scanned.get(at..)?.starts_with(']') {
            return None;
        }
        at += 1;
        if at == scanned.len() {
            return Some((!spans_only).then_some(out));
        }
        if !scanned.get(at..)?.starts_with('=') {
            return None;
        }
    }
    let level = text.get(at + 1..)?;
    if !level.is_empty() {
        out.level = parse_level(level)?;
    }
    Some((!spans_only).then_some(out))
}
