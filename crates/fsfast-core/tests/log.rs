//! `fsfast_core::log`: the macros, the sinks and the rules between them.
//! That lines, fields and filters are those of `tracing` is tested against
//! `tracing` itself in `log_differential.rs`.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fsfast_core::log::{self, Event, Filter, Level, Metadata, Sink, StderrSink, Value};

/// Keeps every event as `LEVEL target name=value ...`.
#[derive(Clone)]
struct Capture {
    most: Option<Level>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Capture {
    fn up_to(most: Level) -> Self {
        Capture {
            most: Some(most),
            seen: Arc::default(),
        }
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Sink for Capture {
    fn max_level(&self) -> Option<Level> {
        self.most
    }

    fn event(&self, event: &Event<'_>) {
        let meta = event.metadata();
        let mut line = format!("{:?} {}", meta.level(), meta.target());
        for (name, value) in event.fields() {
            line += &format!(" {name}={value:?}");
        }
        self.seen.lock().unwrap().push(line);
    }
}

/// Formats differently for `Display` and `Debug`.
struct Secret(&'static str);

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("shown")
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

// spec: none
// The plan, section 8, item 6: a disabled event evaluates none of its
// arguments. Disabled by level, and by the sink for the call site.
#[test]
fn a_disabled_event_evaluates_none_of_its_arguments() {
    struct NotThisTarget(Capture);
    impl Sink for NotThisTarget {
        fn enabled(&self, metadata: &Metadata) -> bool {
            metadata.target() != "unwanted"
        }
        fn event(&self, event: &Event<'_>) {
            self.0.event(event);
        }
    }

    let evaluated = Cell::new(0);
    let count = || {
        evaluated.set(evaluated.get() + 1);
        evaluated.get()
    };
    let events = || {
        log::debug!(target: "unwanted", a = count(), b = %count(), c = ?count(), "{}", count());
    };
    events();
    assert_eq!(evaluated.get(), 0, "without a sink");

    let sink = Capture::up_to(Level::INFO);
    log::with_default(sink.clone(), events);
    assert_eq!(evaluated.get(), 0, "a level the sink does not want");

    let sink = Capture::up_to(Level::TRACE);
    log::with_default(NotThisTarget(sink.clone()), events);
    assert_eq!(evaluated.get(), 0, "a target the sink does not want");
    assert_eq!(sink.take(), [""; 0]);

    log::with_default(sink.clone(), events);
    assert_eq!(evaluated.get(), 4, "each once");
    assert_eq!(
        sink.take(),
        ["DEBUG unwanted message=1 a=2 b=3 c=4"],
        "the message is evaluated and recorded first, as in tracing"
    );
}

// spec: none
// CLAUDE.md, "Phase gate" of the dependencies plan: no field may show more
// than the call asks for. `Debug` is used only for `?`.
#[test]
fn debug_text_is_used_only_when_asked_for() {
    let sink = Capture::up_to(Level::TRACE);
    let key = Secret("hunter2");
    log::with_default(sink.clone(), || {
        log::warn!(%key, k = %key, "{key}");
        log::warn!(?key, k = ?key);
    });
    assert_eq!(
        sink.take(),
        [
            "WARN log message=shown key=shown k=shown",
            "WARN log key=hunter2 k=hunter2",
        ]
    );
}

// spec: none
// The macros may stand wherever tracing's do: as a match arm, as the last
// expression, inside another macro, and in a future that must be `Send`.
#[test]
fn macros_fit_where_statements_and_unit_expressions_do() {
    fn send<T: Send>(t: T) -> T {
        t
    }
    macro_rules! at {
        ($level:ident) => {
            log::$level!(target: "fsfast::tune", level = stringify!($level), "forwarded")
        };
    }
    let sink = Capture::up_to(Level::TRACE);
    let _guard = log::set_default(sink.clone());
    match Some(1) {
        Some(n) => log::info!(n),
        None => log::error!("never"),
    }
    at!(warn);
    at!(trace);
    let not_send = std::rc::Rc::new(5);
    log::error!(rc = %not_send);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(send(async {
        let n = 7u8;
        log::debug!(n, "before");
        tokio::task::yield_now().await;
        log::debug!(n, "after")
    }));
    assert_eq!(
        sink.take(),
        [
            "INFO log n=1",
            "WARN fsfast::tune message=forwarded level=\"warn\"",
            "TRACE fsfast::tune message=forwarded level=\"trace\"",
            "ERROR log rc=5",
            "DEBUG log message=before n=7",
            "DEBUG log message=after n=7",
        ]
    );
}

// spec: none
// Own rule (module docs): a thread's sink covers that thread only, the
// innermost one counts, and each guard restores what was there before.
#[test]
fn a_sink_of_a_thread_is_scoped_and_nested() {
    let outer = Capture::up_to(Level::WARN);
    let inner = Capture::up_to(Level::TRACE);
    let guard = log::set_default(outer.clone());
    log::with_default(inner.clone(), || {
        log::trace!("inner");
        std::thread::spawn(|| log::error!("no sink here"))
            .join()
            .unwrap();
    });
    log::trace!("too verbose for the outer sink");
    log::warn!("outer");
    drop(guard);
    log::error!("no sink");
    assert_eq!(inner.take(), ["TRACE log message=inner"]);
    assert_eq!(outer.take(), ["WARN log message=outer"]);
}

// spec: none
// A more verbose sink on another thread does not make this thread's sink
// take what it does not want.
#[test]
fn another_threads_level_does_not_leak() {
    let (ready, wait) = std::sync::mpsc::channel();
    let (done, finish) = std::sync::mpsc::channel::<()>();
    let verbose = std::thread::spawn(move || {
        let _guard = log::set_default(Capture::up_to(Level::TRACE));
        ready.send(()).unwrap();
        let _ = finish.recv();
    });
    wait.recv().unwrap();
    let sink = Capture::up_to(Level::ERROR);
    log::with_default(sink.clone(), || {
        log::warn!("not wanted");
        log::error!("wanted");
    });
    drop(done);
    verbose.join().unwrap();
    assert_eq!(sink.take(), ["ERROR log message=wanted"]);
}

// spec: none
// Own rule (module docs): what a sink logs itself is dropped, in `event`, in
// `enabled` and in a `Display` impl it calls; an argument that logs while it
// is evaluated is outside the sink, and its event is taken.
#[test]
fn a_sink_that_logs_does_not_recurse() {
    struct Chatty(Capture);
    impl Sink for Chatty {
        fn enabled(&self, _: &Metadata) -> bool {
            log::error!("from enabled");
            true
        }
        fn event(&self, event: &Event<'_>) {
            log::error!("from event");
            self.0.event(event);
        }
    }
    struct Logs;
    impl std::fmt::Display for Logs {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            log::error!("from fmt");
            f.write_str("value")
        }
    }
    fn argument() -> u8 {
        log::info!("from an argument");
        1
    }
    let sink = Capture::up_to(Level::TRACE);
    log::with_default(Chatty(sink.clone()), || {
        log::warn!(a = argument(), b = %Logs, "outer");
    });
    assert_eq!(
        sink.take(),
        [
            "INFO log message=from an argument",
            "WARN log message=outer a=1 b=value"
        ]
    );
}

// spec: none
// Own rule (module docs): a panic in a sink reaches the caller, and does not
// leave the thread marked as inside the sink.
#[test]
fn logging_works_again_after_a_sink_panicked() {
    struct Once(Capture, std::sync::atomic::AtomicBool);
    impl Sink for Once {
        fn event(&self, event: &Event<'_>) {
            if !self.1.swap(true, std::sync::atomic::Ordering::Relaxed) {
                panic!("the sink fails");
            }
            self.0.event(event);
        }
    }
    let sink = Capture::up_to(Level::TRACE);
    log::with_default(Once(sink.clone(), false.into()), || {
        std::panic::catch_unwind(|| log::warn!("first")).unwrap_err();
        log::warn!("second");
    });
    assert_eq!(sink.take(), ["WARN log message=second"]);
}

fn time(micros: i64) -> SystemTime {
    let d = Duration::from_micros(micros.unsigned_abs());
    if micros < 0 {
        UNIX_EPOCH - d
    } else {
        UNIX_EPOCH + d
    }
}

/// Hands the lines of a [`StderrSink`] to the test.
struct Lines {
    sink: StderrSink,
    at: SystemTime,
    seen: Arc<Mutex<String>>,
}

impl Sink for Lines {
    fn event(&self, event: &Event<'_>) {
        *self.seen.lock().unwrap() += &self.sink.render(event, self.at).unwrap();
    }
}

fn rendered(at: SystemTime, body: impl FnOnce()) -> String {
    let seen = Arc::new(Mutex::new(String::new()));
    let lines = Lines {
        sink: StderrSink::new(Filter::level(Level::TRACE), false),
        at,
        seen: seen.clone(),
    };
    log::with_default(lines, body);
    let text = seen.lock().unwrap();
    text.clone()
}

// spec: RFC3339:3:1 RFC3339:3:2 RFC3339:5.1:1 RFC3339:5.4:1 RFC3339:5.6:1
// spec: RFC3339:5.6:2 RFC3339:5.6:3 RFC3339:5.6:4 RFC3339:5.6:5 RFC3339:5.6:6
// spec: RFC3339:5.6:7 RFC3339:5.6:8 RFC3339:5.6:9 RFC3339:5.7:1 RFC3339:5.7:2
// spec: RFC3339:5.7:3 RFC3339:5.8:1 RFC3339:5.8:2
// RFC 3339, 5.6 "Internet Date/Time Format": a full date with a year of four
// digits, "T", a time with its fraction, and "Z", in upper case; always six
// digits of the fraction, so that lines sort as their times do (5.1). The
// expected texts are the two UTC examples of 5.8 and, for the edges of
// months, years and leap years, CPython's
// `datetime(1970, 1, 1) + timedelta(microseconds=n)`, `isoformat()`.
#[test]
fn times_are_utc_with_microseconds() {
    for (micros, expected) in [
        (-62_135_596_800_000_000, "0001-01-01T00:00:00.000000Z"),
        (-11_670_912_000_000_001, "1600-02-29T23:59:59.999999Z"),
        (-2_203_891_201_000_000, "1900-02-28T23:59:59.000000Z"),
        (-2_203_891_200_000_000, "1900-03-01T00:00:00.000000Z"),
        (-1, "1969-12-31T23:59:59.999999Z"),
        (0, "1970-01-01T00:00:00.000000Z"),
        (482_196_050_520_000, "1985-04-12T23:20:50.520000Z"),
        // The leap second 1990-12-31T23:59:60Z of 5.8 is not a time of the
        // system's clock: the second after :59 is that of the new year.
        (662_687_999_000_000, "1990-12-31T23:59:59.000000Z"),
        (662_688_000_000_000, "1991-01-01T00:00:00.000000Z"),
        (851_042_397_000_000, "1996-12-20T00:39:57.000000Z"),
        (951_827_696_000_789, "2000-02-29T12:34:56.000789Z"),
        (1_704_067_199_999_999, "2023-12-31T23:59:59.999999Z"),
        (1_709_164_800_000_000, "2024-02-29T00:00:00.000000Z"),
        (1_709_251_200_000_000, "2024-03-01T00:00:00.000000Z"),
        (1_798_191_000_000_001, "2026-12-25T09:30:00.000001Z"),
        (4_107_542_399_000_000, "2100-02-28T23:59:59.000000Z"),
        (4_107_542_400_000_000, "2100-03-01T00:00:00.000000Z"),
        (253_402_300_799_999_999, "9999-12-31T23:59:59.999999Z"),
        // No four-digit year.
        (253_402_300_800_000_000, "<unknown time>"),
        (-62_167_219_200_000_001, "<unknown time>"),
    ] {
        // SystemTime of Windows cannot hold the years before 1601.
        if cfg!(windows) && micros < -11_644_473_600_000_000 {
            continue;
        }
        let line = rendered(time(micros), || log::warn!(target: "t", "m"));
        assert_eq!(line, format!("{expected}  WARN t: m\n"));
    }
    // Parts of a microsecond are cut off towards the past, on both sides of
    // 1970. (100 ns is the finest step Windows has.)
    let step = Duration::from_nanos(100);
    let line = rendered(UNIX_EPOCH - step, || log::warn!(target: "t", "m"));
    assert_eq!(line, "1969-12-31T23:59:59.999999Z  WARN t: m\n");
    let line = rendered(UNIX_EPOCH + step, || log::warn!(target: "t", "m"));
    assert_eq!(line, "1970-01-01T00:00:00.000000Z  WARN t: m\n");
}

// spec: none
// Log injection (CWE-117). tracing-subscriber 0.3.23 escapes ESC, BEL, BS,
// FF, DEL and the C1 controls in the message only; here every control
// character but tab, in the message and in every value, so one event is one
// line whatever a server sends.
#[test]
fn control_characters_cannot_forge_a_line_or_drive_a_terminal() {
    let text = "a\nb\r\x1b[31mc\x07\x08\x0c\x7f\u{9b}\u{85}\0\t\u{2028}\u{202e}\u{2066}\u{e9}\\n";
    let escaped = "a\\nb\\r\\x1b[31mc\\x07\\x08\\x0c\\x7f\\u{9b}\\u{85}\\x00\t\
                   \\u{2028}\\u{202e}\\u{2066}\u{e9}\\n";
    struct Raw(&'static str);
    impl std::fmt::Debug for Raw {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    let raw = Raw(text);
    let line = rendered(UNIX_EPOCH, || {
        log::warn!(target: "t", text, a = %text, ?raw, "{text}");
    });
    assert_eq!(
        line,
        format!(
            "1970-01-01T00:00:00.000000Z  WARN t: {escaped} text={} a={escaped} raw={escaped}\n",
            // `Debug` of a string escapes all of them itself.
            format_args!("{text:?}")
        )
    );
    assert_eq!(line.matches('\n').count(), 1);
}

// spec: none
// Own rule: a value that cannot be formatted costs the event, not the
// caller. (tracing-subscriber drops the event too.)
#[test]
fn a_value_that_fails_to_format_is_an_error_of_render() {
    struct Fails;
    impl std::fmt::Display for Fails {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            Err(std::fmt::Error)
        }
    }
    struct Expect;
    impl Sink for Expect {
        fn event(&self, event: &Event<'_>) {
            let sink = StderrSink::new(Filter::level(Level::TRACE), false);
            sink.render(event, UNIX_EPOCH).unwrap_err();
            sink.event(event);
        }
    }
    log::with_default(Expect, || log::warn!(x = %Fails, "m"));
}

// spec: none
// Every type that may stand without a sigil, and what a sink that wants
// typed values (the TLA+ trace of fsfast-smb) gets.
#[test]
fn values_keep_their_type() {
    struct Types;
    impl Sink for Types {
        fn event(&self, event: &Event<'_>) {
            let kinds: Vec<_> = event
                .fields()
                .map(|(name, value)| {
                    let kind = match value {
                        Value::I64(v) => format!("i {v}"),
                        Value::U64(v) => format!("u {v}"),
                        Value::F64(v) => format!("f {v}"),
                        Value::Bool(v) => format!("b {v}"),
                        Value::Str(v) => format!("s {v}"),
                        Value::Display(v) => format!("d {v}"),
                        Value::Debug(v) => format!("? {v:?}"),
                    };
                    (name, kind)
                })
                .collect();
            let expected = [
                ("i8", "i -1"),
                ("isize", "i -2"),
                ("u16", "u 65535"),
                ("u64", "u 18446744073709551615"),
                ("usize", "u 3"),
                ("f64", "f 0.5"),
                ("bool", "b true"),
                ("string", "s owned"),
                ("str", "s borrowed"),
                ("args", "d 0x10"),
            ];
            let expected: Vec<_> = expected.map(|(n, k)| (n, k.to_owned())).into();
            assert_eq!(kinds, expected);
        }
    }
    log::with_default(Types, || {
        log::info!(
            i8 = -1i8,
            isize = -2isize,
            u16 = u16::MAX,
            u64 = u64::MAX,
            usize = 3usize,
            f64 = 0.5,
            bool = true,
            string = String::from("owned"),
            str = "borrowed",
            args = format_args!("{:#x}", 16),
        );
    });
}
