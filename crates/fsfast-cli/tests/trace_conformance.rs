//! The workload-trace recorder is transparent: the fsfast-testkit
//! conformance suite passes through `RecordingFileSystem` over the memory
//! backend, and the trace it writes parses with the schema
//! (ADR-0004 step 8).

use std::io::Write;
use std::sync::Arc;

use fsfast_core::DynFileSystem;
use fsfast_engine::tune::trace::{Recorder, RecordingFileSystem, TraceLine, parse};
use fsfast_memory::MemoryFileSystem;
use fsfast_testkit::{SuiteConfig, assert_suite, check_names};
use parking_lot::Mutex;

/// A sink the test can read back.
#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recording_passes_the_suite_and_writes_a_valid_trace() {
    let buf = Buf::default();
    let rec = Recorder::new(Box::new(buf.clone()), "memory", None, false).unwrap();
    let inner: DynFileSystem = Arc::new(MemoryFileSystem::new());
    let fs = RecordingFileSystem::from_arc(inner, rec.clone());
    let report = assert_suite(Arc::new(fs), "/fsfast-trace", SuiteConfig::default()).await;
    assert_eq!(report.passed().count(), check_names().len(), "{report}");
    rec.finish().unwrap();
    let text = String::from_utf8(buf.0.lock().clone()).unwrap();
    let lines = parse(&text).expect("trace parses");
    assert!(matches!(lines.first(), Some(TraceLine::Header { .. })));
    assert!(matches!(lines.last(), Some(TraceLine::End { .. })));
    let events = lines
        .iter()
        .filter(|l| matches!(l, TraceLine::Ev { .. }))
        .count();
    assert!(events > 100, "only {events} events recorded");
    // Paths are ordinals unless asked otherwise: no suite path leaks.
    assert!(!text.contains("/fsfast-trace"));
}
