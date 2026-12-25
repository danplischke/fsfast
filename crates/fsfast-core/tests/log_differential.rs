//! `fsfast_core::log` against `tracing` 0.1 and `tracing-subscriber` 0.3,
//! which it replaces (dependencies plan, decision D4 and section 8, item 6):
//! the same events give the same lines, and the same directives take the
//! same events.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use fsfast_core::log::{self, Event, Filter, Level, Metadata, Sink, StderrSink};
use proptest::prelude::*;
use tracing_subscriber::EnvFilter;

/// The length of `2026-12-25T09:30:00.000001Z`.
const TIME: usize = 27;

#[derive(Clone, Default)]
struct Text(Arc<Mutex<Vec<u8>>>);

impl Text {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

impl std::io::Write for Text {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Our sink, writing to a buffer.
struct Ours(StderrSink, Text);

impl Sink for Ours {
    fn max_level(&self) -> Option<Level> {
        self.0.max_level()
    }
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.0.enabled(metadata)
    }
    fn event(&self, event: &Event<'_>) {
        #[allow(clippy::disallowed_methods)] // compared with tracing's clock
        let line = self.0.render(event, SystemTime::now()).unwrap();
        self.1.0.lock().unwrap().extend_from_slice(line.as_bytes());
    }
}

/// Runs `body` with both sinks, and returns what each wrote: ours, theirs.
fn both(filter: Filter, env_filter: EnvFilter, ansi: bool, body: impl FnOnce()) -> [String; 2] {
    let (ours, theirs) = (Text::default(), Text::default());
    // As `init_logging` in fsfast-cli/src/cli.rs, but for the writer.
    let old = {
        let theirs = theirs.clone();
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(move || theirs.clone())
            .with_ansi(ansi)
            .finish()
    };
    log::with_default(Ours(StderrSink::new(filter, ansi), ours.clone()), || {
        tracing::subscriber::with_default(old, body);
    });
    [ours.take(), theirs.take()]
}

/// The same tokens to both macros.
macro_rules! event {
    ($level:ident, $($tokens:tt)*) => {
        log::$level!($($tokens)*);
        tracing::$level!($($tokens)*);
    };
}

#[derive(Debug)]
#[allow(dead_code)] // read by Debug
struct Shape {
    name: &'static str,
    parts: Vec<Option<u8>>,
}

/// Every form of call in the workspace (the survey of 2026-12-25: 169
/// calls), each in the module that makes `tracing` see the same target.
fn every_form() {
    struct This {
        path: String,
        id: u32,
    }
    impl This {
        fn name(&self) -> &str {
            &self.path
        }
    }
    let this = This {
        path: "bucket/key \"q\" \u{e9}".to_owned(),
        id: 9,
    };
    let e = fsfast_core::Error::not_found("a/b");
    let error = &e;
    let shape = Shape {
        name: "x",
        parts: vec![Some(1), None],
    };
    let (path, dir, limit, code, plain) =
        ("p\t\\q", std::path::Path::new("/d d"), 7usize, -3i32, false);
    let (rate, delay) = (0.1f64 + 0.2, std::time::Duration::from_millis(1500));
    const NAME: &str = "FSFAST_X";

    event!(warn, "only a message");
    event!(warn, "captured {path} {code:>5} {NAME}");
    event!(warn, "positional {}, named {n}", limit, n = code);
    event!(debug, "{path}: {{braces}} {shape:?}",);
    event!(warn, limit);
    event!(error, %error);
    event!(trace, ?shape);
    event!(trace, limit, "aimd increase");
    event!(debug, limit, code, plain, path, "shorthands");
    event!(debug, attempt = limit + 1, ?delay, error = %e, "retrying");
    event!(debug, %path, ?shape, error = ?error, "sigils");
    event!(warn, path = %this.path, id = this.id, name = this.name(), "members");
    event!(warn, dst = %dir.display(), "cleaning up failed: {e}");
    event!(debug, session = format_args!("{limit:#x}"), rate, "values");
    event!(
        info,
        whole = 1.0f32,
        tiny = 1e-9,
        huge = 1e300,
        not = f64::NAN,
        "floats"
    );
    event!(info, peer = %this.path, guest = plain, "unsigned SMB {} session", if plain { "guest" } else { "anonymous" });
    event!(info, target: "fsfast::tune", "target and message");
    event!(warn, target: "fsfast::tune", error = %e, "trace write failed");
    event!(trace, target: "fsfast_smb::tla", ev = "start", conn = this.id, avail = limit);
    event!(trace, target: "fsfast_smb::tla", ev = "send", trailing = %path,);
    event!(
        warn,
        target: "fsfast::tune",
        host = %this.path,
        knob = this.name(),
        old = limit,
        new = limit,
        reason = "r",
        stat = ?Some(1.5),
        log_ratio = ?None::<f64>,
        btlbw = ?Some(2),
        rtprop = ?(),
        r1 = ?[1, 2],
        error_rate = rate,
        seed = u64::MAX,
        "autotune decision"
    );
}

const FORMS: usize = 21;

// spec: none
// The oracle is tracing-subscriber's default format (the plan, section 8,
// item 6: "fields, targets and levels are rendered as before").
#[test]
fn every_form_of_call_gives_the_line_tracing_gives() {
    for ansi in [false, true] {
        let [ours, theirs] = both(
            Filter::level(Level::TRACE),
            EnvFilter::new("trace"),
            ansi,
            every_form,
        );
        let start = if ansi { "\x1b[2m".len() } else { 0 };
        let (ours, theirs): (Vec<_>, Vec<_>) = (ours.lines().collect(), theirs.lines().collect());
        assert_eq!((ours.len(), theirs.len()), (FORMS, FORMS));
        for (a, b) in ours.iter().zip(&theirs) {
            assert_eq!(a[..start], b[..start]);
            assert_eq!(a[start + TIME..], b[start + TIME..]);
            // Ours was logged first, and both forms sort by time.
            let (a, b) = (&a[start..start + TIME], &b[start..start + TIME]);
            assert!(a <= b, "{a} {b}");
            assert_eq!(a[..14], b[..14], "within the same hour");
        }
    }
}

/// Events that differ in what a directive can look at. Each has a number.
fn events_to_filter() {
    macro_rules! all {
        ($($n:literal $target:literal [$($field:ident)*];)*) => {$(
            $(let $field = 1;)*
            event!(error, target: $target, $($field,)* "{}.1", $n);
            event!(warn, target: $target, $($field,)* "{}.2", $n);
            event!(info, target: $target, $($field,)* "{}.3", $n);
            event!(debug, target: $target, $($field,)* "{}.4", $n);
            event!(trace, target: $target, $($field,)* "{}.5", $n);
        )*};
    }
    all! {
        1 "fsfast_s3::client" [];
        2 "fsfast_s3::client" [error];
        3 "fsfast_s3" [error path];
        4 "fsfast_s3x" [path];
        5 "fsfast::tune" [];
        6 "h2" [error];
        7 "info" [];
        8 "" [];
    }
    event!(info, target: "fsfast_s3", error = 1);
}

/// The numbers of the events in some output.
fn taken(output: &str) -> Vec<String> {
    let line = |l: &str| l[TIME..].to_owned();
    output.lines().map(line).collect()
}

/// `text` with every field value replaced by one that is no pattern.
fn without_patterns(text: &str) -> String {
    text.split(',')
        .map(|directive| {
            let Some((head, rest)) = directive.split_once('{') else {
                return directive.to_owned();
            };
            let Some((field, tail)) = rest.split_once('}') else {
                return directive.to_owned();
            };
            let field = field
                .split_once('=')
                .map_or(field.to_owned(), |(n, _)| format!("{n}=1"));
            format!("{head}{{{field}}}{tail}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Compares the two readings of `text`. Returns whether it was accepted.
fn compare(text: &str) -> bool {
    match (Filter::parse(text), EnvFilter::try_new(text)) {
        (Ok(ours), Ok(theirs)) => {
            let [a, b] = both(ours, theirs, false, events_to_filter);
            assert_eq!(taken(&a), taken(&b), "{text:?}");
            true
        }
        (Err(_), Err(_)) => false,
        // The one intended difference: a value that is not a valid regular
        // expression was refused.
        (Ok(_), Err(_)) if EnvFilter::try_new(without_patterns(text)).is_ok() => true,
        (ours, theirs) => panic!("{text:?}: ours {ours:?}, theirs {theirs:?}"),
    }
}

// spec: none
// The directives documented for tracing-subscriber's EnvFilter, the ones
// `fsf` builds from -v, and the edges of the syntax.
#[test]
fn documented_directives_take_the_same_events() {
    for text in [
        "error",
        "warn",
        "info",
        "debug",
        "trace",
        "off",
        "WARN",
        "Off",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "",
        ",",
        ",,info,",
        "fsfast_s3",
        "fsfast_s3=debug",
        "fsfast_s3::client=info",
        "warn,fsfast_s3=trace",
        "fsfast_s3=trace,warn",
        "trace,fsfast_s3=off",
        "info,fsfast=error,fsfast_s3=debug,fsfast_s3::client=warn",
        "fsfast::tune=info,h2=off",
        "fsfast_s3=info,fsfast_s3=error",
        "fsfast_s3=error,fsfast_s3=info",
        "warn,trace",
        "trace,warn",
        "fsfast_s3=",
        "fsfast_s3=5",
        "fsfast_s3=0",
        "info,info=trace",
        "[{error}]=trace",
        "[{error}]",
        "[{error}]=",
        "warn,[{error}]=debug",
        "fsfast_s3[{error}]=trace",
        "fsfast_s3[{path}]=info,fsfast_s3[{error}]=trace",
        "fsfast_s3[{error}]=info,fsfast_s3[{path}]=trace",
        "[{message}]=info",
        "[{none}]=trace",
        "[span]=trace",
        "warn,[span]=trace",
        "[span{error}]=trace",
        "[]=trace",
        "[{error=1}]=trace",
        "fsfast_s3[span{error=\"x\"}]=trace,warn",
        "[{error=.*}]=trace,h2=info",
        ":x",
        "-x",
        "_",
    ] {
        assert!(compare(text), "{text:?} is valid");
    }
}

// spec: none
// EnvFilter as the oracle. A comma always ends a directive, so two field
// names cannot be written, although the documentation of tracing suggests
// it; and a space after a comma is not skipped.
#[test]
fn directives_that_cannot_be_read_are_the_same() {
    for text in [
        "=info",
        "+3",
        "a=b",
        "a=6",
        "a=info=debug",
        "[",
        "a[",
        "a[b",
        "a[{",
        "a[{}]",
        "a[{b}",
        "a[{b]",
        "a[{b}]x",
        "a[b]x",
        "a[b]]",
        "[{a,b}]=info",
        " ",
        "warn, a=info",
        "*",
        "/x",
        "a[{b}{c}]",
        "a[{b}] =info",
        "a = info",
        "é[=",
        "a= info",
    ] {
        assert!(!compare(text), "{text:?} is not valid");
    }
    // Valid, and not what was meant: the target " info", at every level.
    assert!(compare("warn, info"));
    assert!(compare("info "));
    // The multi-byte space before "a=info" makes the scanned positions fall
    // inside it. tracing-subscriber 0.3.23 panics here.
    Filter::parse("\u{2003}a=info").unwrap_err();
    // The intended difference (docs of `Filter`).
    EnvFilter::try_new("[{a=(}]=info").unwrap_err();
    Filter::parse("[{a=(}]=info").unwrap();
}

thread_local! {
    static ACCEPTED: RefCell<[u32; 2]> = const { RefCell::new([0; 2]) };
}

// spec: none
// The plan, section 8, item 2: inputs from the grammar with small mutations,
// not arbitrary text, which would compare two refusals.
#[test]
fn random_directives_take_the_same_events() {
    let target = prop::sample::select(vec![
        "",
        "fsfast",
        "fsfast_s3",
        "fsfast_s3::client",
        "fsfast::tune",
        "h2",
        "info",
        "f",
        "é",
    ]);
    let level = prop::sample::select(vec![
        "", "=", "=error", "=warn", "=info", "=debug", "=trace", "=off", "=3", "=0", "=INFO",
    ]);
    let scope = prop::sample::select(vec![
        "",
        "",
        "",
        "[{error}]",
        "[{path}]",
        "[{message}]",
        "[{none}]",
        "[s]",
        "[s{error}]",
        "[{error=1}]",
        "[]",
    ]);
    let directive = (target, scope, level).prop_map(|(t, s, l)| match (t, s) {
        ("", "") => l.trim_start_matches('=').to_owned(),
        _ => format!("{t}{s}{l}"),
    });
    let noise = prop::option::weighted(
        0.3,
        (
            any::<prop::sample::Index>(),
            prop::sample::select(vec![
                '[', ']', '{', '}', '=', ',', ' ', '\t', 'x', ':', '-', '.', '9',
            ]),
            any::<bool>(),
        ),
    );
    let text = (prop::collection::vec(directive, 0..5), noise).prop_map(|(all, noise)| {
        let mut chars: Vec<char> = all.join(",").chars().collect();
        if let Some((at, c, replace)) = noise {
            let at = at.index(chars.len() + 1);
            if replace && at < chars.len() {
                chars[at] = c;
            } else {
                chars.insert(at, c);
            }
        }
        chars.into_iter().collect::<String>()
    });
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 1500,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    runner
        .run(&text, |text| {
            // Space before a directive with other than ASCII letters can
            // make the old parser panic (see the test above).
            let skipped = |d: &str| d.trim_start() != d && !d.is_ascii();
            if text.split(',').any(skipped) {
                let _ = Filter::parse(&text);
                return Ok(());
            }
            let accepted = compare(&text);
            ACCEPTED.with_borrow_mut(|n| n[usize::from(accepted)] += 1);
            Ok(())
        })
        .unwrap();
    let [refused, accepted] = ACCEPTED.take();
    assert!(refused > 50 && accepted > 500, "{refused} {accepted}");
}
