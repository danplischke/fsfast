//! A minimal `tracing` subscriber for TLA+ trace validation.
//!
//! It records only the `fsfast_smb::tla` events of the connection layer
//! (see `tla_event!` in `src/conn.rs`) and appends each one as a JSON object
//! on its own line to the file named by `FSFAST_TLA_TRACE`, adding the
//! process id (connection ids are only unique within one process).
//! `specs/tla/trace/check_traces.py` turns the log into TLA+ traces and checks
//! them against `specs/tla/TraceSmbConnection.tla`.
//!
//! Shared by the in-crate mock-server tests (`src/tests.rs`, included with
//! `#[path]`) and the live Samba trace test (`tests/tla_trace.rs`). Without
//! `FSFAST_TLA_TRACE` nothing is installed and the events stay disabled.

#![allow(dead_code)]

use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// The trace-validation target.
pub const TARGET: &str = "fsfast_smb::tla";

/// Environment variable naming the JSON-lines output file.
pub const ENV: &str = "FSFAST_TLA_TRACE";

struct JsonLines {
    out: Mutex<std::fs::File>,
    pid: u32,
}

/// Collects one event's fields as JSON members.
struct Members(String);

impl Members {
    fn key(&mut self, f: &Field) {
        self.0.push_str(",\"");
        self.0.push_str(f.name());
        self.0.push_str("\":");
    }

    fn string(&mut self, f: &Field, s: &str) {
        self.key(f);
        self.0.push('"');
        for ch in s.chars() {
            match ch {
                '"' => self.0.push_str("\\\""),
                '\\' => self.0.push_str("\\\\"),
                c if (c as u32) < 0x20 => self.0.push_str(&format!("\\u{:04x}", c as u32)),
                c => self.0.push(c),
            }
        }
        self.0.push('"');
    }
}

impl Visit for Members {
    fn record_u64(&mut self, f: &Field, v: u64) {
        self.key(f);
        self.0.push_str(&v.to_string());
    }

    fn record_i64(&mut self, f: &Field, v: i64) {
        self.key(f);
        self.0.push_str(&v.to_string());
    }

    fn record_bool(&mut self, f: &Field, v: bool) {
        self.key(f);
        self.0.push_str(if v { "true" } else { "false" });
    }

    fn record_str(&mut self, f: &Field, v: &str) {
        self.string(f, v);
    }

    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        self.string(f, &format!("{v:?}"));
    }
}

impl Subscriber for JsonLines {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.target() == TARGET
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, e: &Event<'_>) {
        let mut m = Members(format!("{{\"pid\":{}", self.pid));
        e.record(&mut m);
        m.0.push_str("}\n");
        let _ = self
            .out
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .write_all(m.0.as_bytes());
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// Install the JSON-lines subscriber as the global default when
/// `FSFAST_TLA_TRACE` is set (once per process; later calls do nothing).
/// Returns whether tracing is active.
pub fn install_from_env() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        let Some(path) = std::env::var_os(ENV) else {
            return false;
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("cannot open {ENV}={path:?}: {e}"));
        tracing::subscriber::set_global_default(JsonLines {
            out: Mutex::new(file),
            pid: std::process::id(),
        })
        .is_ok()
    })
}
