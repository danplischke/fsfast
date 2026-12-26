//! The parent listings that `info` keeps for a moment on a server with only
//! `LIST` (plan, 6.5): there one answer costs the listing of a directory, and
//! programs ask for one file after the other.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fsfast_core::{FileInfo, ListPage};
use parking_lot::Mutex;
use tokio::sync::MutexGuard;

/// Entries kept, over all directories. They stay until the next listing, so
/// this is memory (some 2 MB); it is also what a listing is read further for
/// than the file that was asked for.
const MOST: usize = 10_000;

/// How old the answer to a lookup may be.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Age {
    /// As old as `info_expiry_time` allows. A name that is missing in a kept
    /// listing is asked for again all the same.
    Kept(Instant),
    /// From a listing that was started after this moment.
    Since(Instant),
}

impl Age {
    pub(crate) fn kept() -> Age {
        Age::Kept(Instant::now())
    }

    pub(crate) fn now() -> Age {
        Age::Since(Instant::now())
    }
}

#[derive(Debug)]
struct Listed {
    started: Instant,
    /// [`Known::changes`] when it was started.
    changes: u64,
    entries: HashMap<String, FileInfo>,
}

/// Kept listings, by directory.
#[derive(Debug)]
pub(crate) struct Known {
    /// How long an answer is used; zero keeps nothing.
    time: Duration,
    /// Counts what this filesystem did to the server's files. A listing is
    /// used as long as nothing was done since it was started.
    changes: AtomicU64,
    listings: Mutex<HashMap<String, Arc<Listed>>>,
    /// Held while a listing is made, so that calls for the same directory
    /// wait for one. Directories share them by hash.
    turns: [tokio::sync::Mutex<()>; 16],
}

/// Ends the use of all kept listings when it is dropped, so also when the
/// change it stands for fails or is cancelled: it may have been made.
#[derive(Debug)]
pub(crate) struct Changing<'a>(&'a Known);

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        self.0.forget();
    }
}

/// A listing that is being read, to be kept if it is not too long.
#[derive(Debug)]
pub(crate) struct Keeping<'a> {
    known: &'a Known,
    listed: Listed,
    /// `None` if waiting for it took too long.
    _turn: Option<MutexGuard<'a, ()>>,
}

impl Known {
    pub(crate) fn new(time: Duration) -> Known {
        Known {
            time,
            changes: AtomicU64::new(0),
            listings: Mutex::default(),
            turns: Default::default(),
        }
    }

    pub(crate) fn is_on(&self) -> bool {
        !self.time.is_zero()
    }

    /// To be held from before a command that changes something until its
    /// reply is there.
    pub(crate) fn changing(&self) -> Changing<'_> {
        Changing(self)
    }

    /// End the use of all kept listings, and of those under way.
    pub(crate) fn forget(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    /// What the kept listing of `parent` says about `path`, if there is one
    /// that is new enough: `Some(None)` is a file that is not there.
    pub(crate) fn look(&self, parent: &str, path: &str, age: Age) -> Option<Option<FileInfo>> {
        if !self.is_on() {
            return None;
        }
        let listed = self.listings.lock().get(parent)?.clone();
        if listed.changes != self.changes.load(Ordering::SeqCst) {
            return None;
        }
        let entry = listed.entries.get(path);
        let good = match age {
            Age::Since(asked) => listed.started >= asked,
            Age::Kept(asked) => {
                listed.started >= asked || (entry.is_some() && listed.started.elapsed() < self.time)
            }
        };
        good.then(|| entry.cloned())
    }

    /// Wait for the turn to list `parent`, but not for long: whoever has it
    /// may be waiting for a connection. [`Known::look`] again after this.
    pub(crate) async fn turn(&self, parent: &str, limit: Duration) -> Option<MutexGuard<'_, ()>> {
        let mut hasher = DefaultHasher::new();
        parent.hash(&mut hasher);
        let index = usize::try_from(hasher.finish() % 16).unwrap_or(0);
        let turn = self.turns.get(index)?;
        tokio::time::timeout(limit, turn.lock()).await.ok()
    }

    /// Call this before the listing is asked for.
    pub(crate) fn keep<'a>(&'a self, turn: Option<MutexGuard<'a, ()>>) -> Keeping<'a> {
        Keeping {
            known: self,
            listed: Listed {
                started: Instant::now(),
                changes: self.changes.load(Ordering::SeqCst),
                entries: HashMap::new(),
            },
            _turn: turn,
        }
    }
}

impl<'a> Keeping<'a> {
    /// Add a page, or give up on a listing that is too long.
    pub(crate) fn add(mut self, page: ListPage) -> Option<Keeping<'a>> {
        let entries = &mut self.listed.entries;
        if entries.len() + page.len() > MOST {
            return None;
        }
        for info in page {
            // Of several entries for one path the first counts.
            entries.entry(info.name.clone()).or_insert(info);
        }
        Some(self)
    }

    /// The listing of `parent` is complete.
    pub(crate) fn done(self, parent: String) {
        let (known, listed) = (self.known, self.listed);
        let changes = known.changes.load(Ordering::SeqCst);
        let mut listings = known.listings.lock();
        listings.retain(|_, l| l.changes == changes && l.started.elapsed() < known.time);
        let kept: usize = listings.values().map(|l| l.entries.len()).sum();
        if kept + listed.entries.len() > MOST {
            listings.clear();
        }
        listings.insert(parent, Arc::new(listed));
    }
}
