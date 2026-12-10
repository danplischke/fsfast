//! The ambiguity-aware oracle (DST_PLAN sections 4.5 and 9).
//!
//! This tier has no ground truth from inside the server: when an operation
//! fails or is cut off after its request may have left, it may or may not
//! have been applied. The oracle therefore keeps, per path, the *set* of
//! states the server may be in. A failed write adds its content to the set;
//! a successful operation or an observation (a read, `info`, a listing)
//! collapses the set to what was observed, and an observation that matches
//! no admissible state is a violation: a duplicated or partial object, a
//! corrupted or mixed read, data reported for a missing file, a successful
//! create-only write over an existing file.
//!
//! Backends whose writes are not atomic (SMB, SFTP write in place) leave
//! [`State::Unknown`] after a failed write: any content is admissible until
//! the next observation pins it, and from then on reads must agree.

use std::collections::BTreeMap;
use std::fmt;

use bytes::Bytes;
use fsfast_core::{ErrorKind, FileInfo};

/// One admissible state of a path on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// No file.
    Absent,
    /// A file with exactly these bytes.
    Present(Bytes),
    /// A file with unknown content (a failed in-place write).
    Unknown,
}

impl State {
    fn describe(&self) -> String {
        match self {
            State::Absent => "absent".into(),
            State::Present(b) => format!("{} bytes #{:016x}", b.len(), digest(b)),
            State::Unknown => "unknown content".into(),
        }
    }
}

/// A short content digest for messages (FNV-1a).
pub fn digest(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| {
        (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// How serious a violation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// A bug: the run fails.
    Hard,
    /// A documented open issue (DST_PLAN section 14 decision 3: false
    /// `AlreadyExists`/`NotFound` after a lost response). Reported, counted,
    /// not fatal.
    Known(&'static str),
}

/// A failed check.
#[derive(Debug, Clone)]
pub struct Violation {
    /// Index of the operation in the run (`usize::MAX`: final checks).
    pub op: usize,
    /// How serious.
    pub severity: Severity,
    /// What was wrong.
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.op == usize::MAX {
            "final".to_owned()
        } else {
            format!("op {}", self.op)
        };
        match self.severity {
            Severity::Hard => write!(f, "[{at}] VIOLATION: {}", self.message),
            Severity::Known(k) => write!(f, "[{at}] known issue ({k}): {}", self.message),
        }
    }
}

/// Per-path sets of admissible states.
#[derive(Debug, Default)]
pub struct Model {
    paths: BTreeMap<String, Vec<State>>,
    /// Whether failed writes leave [`State::Unknown`] (non-atomic backends).
    pub in_place_writes: bool,
    /// Violations found so far.
    pub violations: Vec<Violation>,
    /// The index of the operation being checked.
    pub op: usize,
}

impl Model {
    /// A model where every path starts absent.
    pub fn new(in_place_writes: bool) -> Self {
        Model {
            in_place_writes,
            ..Model::default()
        }
    }

    /// The tracked paths.
    pub fn paths(&self) -> Vec<String> {
        self.paths.keys().cloned().collect()
    }

    /// The admissible states of `p`.
    pub fn states(&self, p: &str) -> Vec<State> {
        self.paths
            .get(p)
            .cloned()
            .unwrap_or_else(|| vec![State::Absent])
    }

    /// Whether `p` has exactly one admissible state.
    pub fn determinate(&self, p: &str) -> bool {
        self.states(p).len() == 1
    }

    fn set(&mut self, p: &str, mut states: Vec<State>) {
        let mut out: Vec<State> = Vec::new();
        for s in states.drain(..) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        // Unknown subsumes every present content.
        if out.contains(&State::Unknown) {
            out.retain(|s| !matches!(s, State::Present(_)));
        }
        self.paths.insert(p.to_owned(), out);
    }

    fn add(&mut self, p: &str, s: State) {
        let mut v = self.states(p);
        v.push(s);
        self.set(p, v);
    }

    fn hard(&mut self, message: String) {
        self.violations.push(Violation {
            op: self.op,
            severity: Severity::Hard,
            message,
        });
    }

    fn known(&mut self, key: &'static str, message: String) {
        self.violations.push(Violation {
            op: self.op,
            severity: Severity::Known(key),
            message,
        });
    }

    fn describe(&self, p: &str) -> String {
        let v: Vec<String> = self.states(p).iter().map(State::describe).collect();
        format!("[{}]", v.join(" | "))
    }

    fn admits_absent(&self, p: &str) -> bool {
        self.states(p).contains(&State::Absent)
    }

    fn failed_write_state(&self, data: &Bytes) -> State {
        if self.in_place_writes {
            State::Unknown
        } else {
            State::Present(data.clone())
        }
    }

    /// A whole-file write (`pipe_file`, or `open_write` + `close`).
    pub fn write(&mut self, p: &str, data: &Bytes, r: &Result<(), ErrorKind>) {
        match r {
            Ok(()) => self.set(p, vec![State::Present(data.clone())]),
            Err(_) => {
                let s = self.failed_write_state(data);
                self.add(p, s);
            }
        }
    }

    /// A create-only write (`WriteMode::CreateNew`).
    pub fn create_new(&mut self, p: &str, data: &Bytes, r: &Result<(), ErrorKind>) {
        match r {
            Ok(()) => {
                if !self.admits_absent(p) {
                    let d = self.describe(p);
                    self.hard(format!(
                        "create-only write of {p} succeeded although it existed: {d}"
                    ));
                }
                self.set(p, vec![State::Present(data.clone())]);
            }
            Err(ErrorKind::AlreadyExists) => {
                let before = self.states(p);
                let mut after: Vec<State> = before
                    .iter()
                    .filter(|s| **s != State::Absent)
                    .cloned()
                    .collect();
                if after.is_empty() {
                    self.known(
                        "false-already-exists",
                        format!(
                            "create-only write of {p} reported AlreadyExists, but the file was \
                             absent: only our own (retried) write can have created it"
                        ),
                    );
                }
                if before.contains(&State::Absent) {
                    after.push(self.failed_write_state(data));
                }
                self.set(p, after);
            }
            Err(_) => {
                let s = self.failed_write_state(data);
                self.add(p, s);
            }
        }
    }

    /// A whole-file read.
    pub fn read(&mut self, p: &str, r: &Result<Bytes, ErrorKind>) {
        match r {
            Ok(b) => {
                let ok = self.states(p).iter().any(|s| match s {
                    State::Present(x) => x == b,
                    State::Unknown => true,
                    State::Absent => false,
                });
                if !ok {
                    let d = self.describe(p);
                    let mut msg = format!(
                        "read of {p} returned {} bytes #{:016x}, admissible: {d}",
                        b.len(),
                        digest(b)
                    );
                    if let Some(hint) = mismatch_hint(&self.states(p), b) {
                        msg.push_str(&format!(" ({hint})"));
                    }
                    self.hard(msg);
                }
                self.set(p, vec![State::Present(b.clone())]);
            }
            Err(ErrorKind::NotFound) => self.observed_absent(p, "read"),
            Err(_) => {}
        }
    }

    /// A ranged read of `start..end`.
    pub fn read_range(&mut self, p: &str, start: u64, end: u64, r: &Result<Bytes, ErrorKind>) {
        match r {
            Ok(b) => {
                let matches = |s: &State| match s {
                    State::Present(x) => {
                        let len = x.len() as u64;
                        let (a, z) = (start.min(len) as usize, end.min(len) as usize);
                        x[a..z.max(a)] == b[..]
                    }
                    State::Unknown => true,
                    State::Absent => false,
                };
                let states = self.states(p);
                let keep: Vec<State> = states.iter().filter(|s| matches(s)).cloned().collect();
                if keep.is_empty() {
                    let d = self.describe(p);
                    self.hard(format!(
                        "read of {p}[{start}..{end}] returned {} bytes #{:016x}, admissible: {d}",
                        b.len(),
                        digest(b)
                    ));
                    // Keep going with what was there.
                    return;
                }
                self.set(p, keep);
            }
            Err(ErrorKind::NotFound) => self.observed_absent(p, "ranged read"),
            Err(_) => {}
        }
    }

    /// `info` (or `exists`, with `size` `None`).
    pub fn info(&mut self, p: &str, r: &Result<Option<u64>, ErrorKind>) {
        match r {
            Ok(size) => {
                let states = self.states(p);
                let keep: Vec<State> = states
                    .iter()
                    .filter(|s| match (s, size) {
                        (State::Absent, _) => false,
                        (State::Present(x), Some(n)) => x.len() as u64 == *n,
                        _ => true,
                    })
                    .cloned()
                    .collect();
                if keep.is_empty() {
                    let d = self.describe(p);
                    self.hard(format!(
                        "info of {p} reported a file of size {size:?}, admissible: {d}"
                    ));
                    return;
                }
                self.set(p, keep);
            }
            Err(ErrorKind::NotFound) => self.observed_absent(p, "info"),
            Err(_) => {}
        }
    }

    fn observed_absent(&mut self, p: &str, what: &str) {
        if !self.admits_absent(p) {
            let d = self.describe(p);
            self.hard(format!("{what} of {p} reported NotFound, admissible: {d}"));
        }
        self.set(p, vec![State::Absent]);
    }

    /// `rm_file`.
    pub fn rm(&mut self, p: &str, r: &Result<(), ErrorKind>) {
        match r {
            Ok(()) => self.set(p, vec![State::Absent]),
            Err(ErrorKind::NotFound) => {
                if !self.admits_absent(p) {
                    let d = self.describe(p);
                    self.known(
                        "false-not-found",
                        format!(
                            "rm of {p} reported NotFound although it existed ({d}): only our own \
                             (retried) delete can have removed it"
                        ),
                    );
                }
                self.set(p, vec![State::Absent]);
            }
            Err(_) => self.add(p, State::Absent),
        }
    }

    /// `cp_file` (`moved`: `mv_file`).
    pub fn copy(&mut self, src: &str, dst: &str, moved: bool, r: &Result<(), ErrorKind>) {
        let what = if moved { "mv" } else { "cp" };
        let src_present: Vec<State> = self
            .states(src)
            .into_iter()
            .filter(|s| *s != State::Absent)
            .collect();
        match r {
            Ok(()) => {
                if src_present.is_empty() {
                    let d = self.describe(src);
                    self.hard(format!(
                        "{what} {src} -> {dst} succeeded although the source is absent: {d}"
                    ));
                    return;
                }
                self.set(dst, src_present.clone());
                if moved {
                    self.set(src, vec![State::Absent]);
                } else {
                    self.set(src, src_present);
                }
            }
            Err(ErrorKind::NotFound) if self.admits_absent(src) => {
                // The source was (possibly) missing: nothing happened.
                self.set(src, vec![State::Absent]);
            }
            Err(e) => {
                if *e == ErrorKind::NotFound {
                    let d = self.describe(src);
                    self.known(
                        "false-not-found",
                        format!(
                            "{what} {src} -> {dst} reported NotFound although the source existed \
                             ({d}): a retried request after an applied one"
                        ),
                    );
                }
                // Partially applied: the destination may hold the source's
                // content (or anything, for in-place copies), and a move
                // may have removed the source.
                let extra: Vec<State> = if self.in_place_writes {
                    vec![State::Unknown]
                } else {
                    src_present
                };
                let mut d = self.states(dst);
                d.extend(extra);
                self.set(dst, d);
                if moved {
                    self.add(src, State::Absent);
                }
            }
        }
    }

    /// A directory listing of the run's directory: `entries` are base names
    /// (with sizes) of the files listed.
    pub fn listing(&mut self, entries: &BTreeMap<String, u64>, name_of: impl Fn(&str) -> String) {
        for p in self.paths() {
            let base = name_of(&p);
            match entries.get(&base) {
                Some(size) => self.info(&p, &Ok(Some(*size))),
                None => {
                    if !self.admits_absent(&p) {
                        let d = self.describe(&p);
                        self.hard(format!("{p} is missing from the listing, admissible: {d}"));
                    }
                    self.set(&p, vec![State::Absent]);
                }
            }
        }
        let tracked: Vec<String> = self.paths().iter().map(|p| name_of(p)).collect();
        for (name, size) in entries {
            if !tracked.contains(name) {
                self.hard(format!(
                    "unexpected entry {name:?} ({size} bytes) in the listing: a leftover \
                     temporary or partial object"
                ));
            }
        }
    }
}

/// Explain a read that matches nothing: a truncation, a duplication or a
/// shifted copy of an admissible content.
fn mismatch_hint(states: &[State], got: &[u8]) -> Option<String> {
    for s in states {
        let State::Present(x) = s else { continue };
        if got.len() < x.len() && x.starts_with(got) {
            return Some(format!(
                "a truncated copy: {} of {} bytes",
                got.len(),
                x.len()
            ));
        }
        if got.len() > x.len() && got.starts_with(x) {
            return Some(format!(
                "the expected {} bytes followed by {} extra bytes (duplicated data?)",
                x.len(),
                got.len() - x.len()
            ));
        }
        if got.len() == x.len() {
            let first = got.iter().zip(x.iter()).position(|(a, b)| a != b);
            return first.map(|i| format!("same length, first difference at byte {i}"));
        }
    }
    None
}

/// Base names (and sizes) of the files in a listing.
pub fn entries(list: &[FileInfo]) -> BTreeMap<String, u64> {
    list.iter()
        .filter(|i| i.is_file())
        .map(|i| {
            let name = i.name.trim_end_matches('/');
            let base = name.rsplit('/').next().unwrap_or(name).to_owned();
            (base, i.size)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &'static [u8]) -> Bytes {
        Bytes::from_static(s)
    }

    #[test]
    fn failed_write_then_read_collapses() {
        let mut m = Model::new(false);
        m.write("a", &b(b"one"), &Ok(()));
        m.write("a", &b(b"two"), &Err(ErrorKind::ConnectionFailed));
        assert_eq!(m.states("a").len(), 2);
        m.read("a", &Ok(b(b"two")));
        assert!(m.determinate("a"));
        assert!(m.violations.is_empty());
        m.read("a", &Ok(b(b"one")));
        assert_eq!(m.violations.len(), 1, "a reverted read is caught");
    }

    #[test]
    fn truncated_and_duplicated_reads_are_violations() {
        let mut m = Model::new(false);
        m.write("a", &b(b"abcdef"), &Ok(()));
        m.read("a", &Ok(b(b"abc")));
        assert!(m.violations[0].message.contains("truncated"));
        m.write("a", &b(b"abc"), &Ok(()));
        m.read("a", &Ok(b(b"abcabc")));
        assert!(m.violations[1].message.contains("extra bytes"));
    }

    #[test]
    fn known_ambiguities_are_not_hard() {
        let mut m = Model::new(false);
        m.create_new("c", &b(b"x"), &Err(ErrorKind::AlreadyExists));
        assert_eq!(
            m.violations[0].severity,
            Severity::Known("false-already-exists")
        );
        assert_eq!(m.states("c"), vec![State::Present(b(b"x"))]);
        m.rm("c", &Err(ErrorKind::NotFound));
        assert_eq!(m.violations[1].severity, Severity::Known("false-not-found"));
        m.create_new("d", &b(b"x"), &Ok(()));
        m.create_new("d", &b(b"y"), &Ok(()));
        assert_eq!(m.violations[2].severity, Severity::Hard);
    }

    #[test]
    fn listings_find_leftovers_and_missing_files() {
        let mut m = Model::new(false);
        m.write("d/a", &b(b"abc"), &Ok(()));
        let mut e = BTreeMap::new();
        e.insert("tmp123".to_owned(), 5);
        m.listing(&e, |p| p.rsplit('/').next().unwrap().to_owned());
        assert_eq!(m.violations.len(), 2);
    }

    #[test]
    fn in_place_writes_admit_anything_until_observed() {
        let mut m = Model::new(true);
        m.write("a", &b(b"abc"), &Err(ErrorKind::Io));
        m.read("a", &Ok(b(b"zz")));
        assert!(m.violations.is_empty());
        m.read("a", &Ok(b(b"zzz")));
        assert_eq!(m.violations.len(), 1);
        m.read_range("a", 1, 2, &Ok(b(b"z")));
        assert_eq!(m.violations.len(), 1);
    }
}
