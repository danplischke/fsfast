//! The process's sink. One test, because the sink cannot be taken back; and
//! the sink of `fsf` in processes of its own, next to the `tracing` set-up
//! it replaces.

use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use fsfast_core::log::{self, AlreadyInstalled, Event, Level, Metadata, Sink, StderrSink};

static EVENTS: AtomicUsize = AtomicUsize::new(0);

struct Counts;

impl Sink for Counts {
    fn max_level(&self) -> Option<Level> {
        Some(Level::INFO)
    }
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.target() != "unwanted"
    }
    fn event(&self, event: &Event<'_>) {
        assert!(event.metadata().level() <= Level::INFO);
        assert_ne!(event.metadata().target(), "unwanted");
        EVENTS.fetch_add(1, Ordering::Relaxed);
    }
}

struct Never;

impl Sink for Never {
    fn event(&self, _: &Event<'_>) {
        panic!("a refused sink got an event");
    }
}

// spec: none
// Own rule (module docs), and what `tracing::subscriber::set_global_default`
// did: the first sink stays. Threads that log while it is being installed
// lose events but nothing else, and from then on every event arrives.
#[test]
fn the_first_sink_stays_and_threads_may_log_meanwhile() {
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    log::info!("busy");
                    log::debug!("never wanted");
                }
            });
        }
        std::thread::yield_now();
        assert_eq!(log::set_global_default(Counts), Ok(()));
        for _ in 0..100 {
            assert_eq!(log::set_global_default(Never), Err(AlreadyInstalled));
        }
        let before = EVENTS.load(Ordering::Relaxed);
        for _ in 0..3000 {
            if EVENTS.load(Ordering::Relaxed) > before + 1000 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(EVENTS.load(Ordering::Relaxed) > before);
        stop.store(true, Ordering::Relaxed);
    });

    let before = EVENTS.load(Ordering::Relaxed);
    for _ in 0..10 {
        log::warn!("wanted");
        log::debug!("not wanted");
    }
    assert_eq!(EVENTS.load(Ordering::Relaxed), before + 10);

    // The process's answer for a call site is remembered, and is not the
    // answer of a thread's own sink, whichever is asked first.
    struct Takes(&'static AtomicUsize);
    impl Sink for Takes {
        fn event(&self, _: &Event<'_>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    static OWN: AtomicUsize = AtomicUsize::new(0);
    let site = || log::warn!(target: "unwanted", "by the process");
    let other = || log::warn!(target: "unwanted", "asked by the thread first");
    log::with_default(Takes(&OWN), other);
    for _ in 0..3 {
        site();
        other();
    }
    log::with_default(Takes(&OWN), site);
    assert_eq!(OWN.load(Ordering::Relaxed), 2);
    assert_eq!(EVENTS.load(Ordering::Relaxed), before + 10);

    // A thread's own sink takes the thread's events away from it, and a
    // verbose one does not make it take more on other threads.
    struct Own;
    impl Sink for Own {
        fn event(&self, _: &Event<'_>) {}
    }
    log::with_default(Own, || {
        log::warn!("to the thread's own sink");
        std::thread::spawn(|| {
            log::trace!("wanted by nobody here");
            log::warn!("to the process's sink");
        })
        .join()
        .unwrap();
    });
    assert_eq!(EVENTS.load(Ordering::Relaxed), before + 11);

    // Without that verbose sink, its levels cost one load and a compare
    // again. (No other test of this process installs a sink.)
    log::with_default(Own, || assert!(log::__wanted(Level::TRACE)));
    assert!(log::__wanted(Level::INFO) && !log::__wanted(Level::DEBUG));
}

const CHILD: &str = "FSFAST_TEST_LOG_CHILD";

// spec: none
// Not a test of its own: what the processes of the next one run.
#[test]
fn child_that_logs_to_standard_error() {
    let Ok(which) = std::env::var(CHILD) else {
        return;
    };
    macro_rules! event {
        ($level:ident, $($tokens:tt)*) => {
            if which == "ours" {
                log::$level!($($tokens)*);
            } else {
                tracing::$level!($($tokens)*);
            }
        };
    }
    if which == "ours" {
        log::set_global_default(StderrSink::from_env(Level::WARN)).unwrap();
    } else {
        // `init_logging` of fsfast-cli/src/cli.rs at 2026-12-25, verbatim.
        use tracing_subscriber::EnvFilter;
        let default = "warn";
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init();
    }
    event!(error, code = 5, "one");
    event!(warn, path = "a b", "two");
    event!(info, target: "fsfast::tune", "three");
    event!(debug, "four");
    event!(trace, target: "fsfast_s3::client", "five");
}

// spec: none
// The oracle is the set-up `fsf` has today, in a process with the same
// environment: RUST_LOG (unset, empty, valid, not valid) and NO_COLOR.
#[test]
fn the_environment_means_what_it_meant() {
    let mut outputs = std::collections::BTreeSet::new();
    for rust_log in [
        None,
        Some(""),
        Some("info"),
        Some("off"),
        Some("fsfast_s3=trace"),
        Some("fsfast::tune=info,error"),
        Some("warn,fsfast_s3=nonsense"),
    ] {
        for no_color in [None, Some(""), Some("1")] {
            let run = |which: &str| {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args([
                        "--exact",
                        "child_that_logs_to_standard_error",
                        "--nocapture",
                    ])
                    .env(CHILD, which);
                for (name, value) in [("RUST_LOG", rust_log), ("NO_COLOR", no_color)] {
                    match value {
                        Some(value) => child.env(name, value),
                        None => child.env_remove(name),
                    };
                }
                let output = child.output().unwrap();
                assert!(output.status.success());
                // Without the times.
                String::from_utf8(output.stderr)
                    .unwrap()
                    .lines()
                    .map(|line| {
                        let at = line.find("20").expect("a time");
                        format!("{}{}\n", &line[..at], &line[at + 27..])
                    })
                    .collect::<String>()
            };
            let ours = run("ours");
            assert_eq!(ours, run("old"), "{rust_log:?} {no_color:?}");
            outputs.insert(ours);
        }
    }
    // None, off and empty; three others; each but the empty one twice.
    assert!(outputs.len() >= 8, "{outputs:?}");
}
