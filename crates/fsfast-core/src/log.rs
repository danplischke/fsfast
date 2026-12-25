//! Leveled log events with fields: what fsfast used of `tracing`.
//!
//! [`error!`], [`warn!`], [`info!`], [`debug!`] and [`trace!`] take the
//! syntax of `tracing`'s macros:
//!
//! ```
//! # let (error, path, tries) = (std::fmt::Error, "a/b", 3);
//! use fsfast_core::log;
//! log::warn!("the simplest event");
//! log::debug!(target: "fsfast::tune", %error, path, n = tries + 1, "gave up on {path}");
//! ```
//!
//! * `name = value` and the shorthand `name` take the types of [`ToValue`]
//!   (numbers, `bool`, strings, `format_args!`). Anything else needs `%`
//!   (its `Display`) or `?` (its `Debug`), before the value or, in the
//!   shorthand, before the name. A type that shows a secret in its `Debug`
//!   text is never formatted that way unless the call says `?`.
//! * `target: "..."` comes first; the default is the module path.
//! * The message comes last, with format arguments. It is the field
//!   `message` and, as in `tracing`, the first one a sink sees.
//!
//! **Cost.** An event that no sink wants costs one relaxed atomic load and a
//! compare, and evaluates none of its arguments. An event whose level is
//! wanted but whose target or fields are filtered out also evaluates none.
//!
//! **Sinks.** Events go to one [`Sink`]: the thread's own
//! ([`set_default`], [`with_default`]; meant for tests) or else the
//! process's ([`set_global_default`]). Without one they go nowhere, which is
//! what Python users have: `fsfast._core` installs none.
//! * The process's sink is set once and never replaced, so an event cannot
//!   meet a sink that is being exchanged, and reading it takes no lock.
//! * An event logged *by* a sink (its own code, or a `Display` impl it
//!   calls) is dropped: a sink that logs does not recurse.
//! * A panic in a sink, or in a `Display` impl it calls, reaches the code
//!   that logged, as with `tracing`; logging works again afterwards.
//! * After `fork()` the child has the same sink. Logging takes no lock of
//!   its own, so none can be left locked; the sink's locks are its concern.

#![forbid(unsafe_code)]
#![deny(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::cell::{Cell, RefCell};
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::sync::Mutex;

mod filter;
mod macros;
mod stderr;

pub use crate::{
    __log_debug as debug, __log_error as error, __log_info as info, __log_trace as trace,
    __log_warn as warn,
};
pub use filter::{Filter, FilterError};
pub use stderr::StderrSink;

/// How severe an event is. `ERROR` is the least, `TRACE` the greatest, so
/// `level <= Level::WARN` means "a warning or worse", as in `tracing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Level {
    /// An operation failed.
    ERROR = 1,
    /// Something the user should look at.
    WARN = 2,
    /// Progress.
    INFO = 3,
    /// What a developer needs to follow a decision.
    DEBUG = 4,
    /// Everything.
    TRACE = 5,
}

/// What is known about an event before it happens: one per call site.
#[derive(Debug)]
pub struct Metadata {
    level: Level,
    target: &'static str,
    fields: &'static [&'static str],
    /// What the process's sink answered for this call site: [`UNASKED`],
    /// [`WANTED`] or [`UNWANTED`]. The sink never changes, so neither does
    /// its answer; asking again for every filtered-out event took 10 ns.
    global: AtomicU8,
}

const UNASKED: u8 = 0;
const WANTED: u8 = 1;
const UNWANTED: u8 = 2;

impl Metadata {
    /// For the macros.
    #[doc(hidden)]
    pub const fn new(
        level: Level,
        target: &'static str,
        fields: &'static [&'static str],
    ) -> Metadata {
        Metadata {
            level,
            target,
            fields,
            global: AtomicU8::new(UNASKED),
        }
    }

    /// The event's level.
    pub fn level(&self) -> Level {
        self.level
    }

    /// The event's target: the module path of the call, or what it named.
    pub fn target(&self) -> &'static str {
        self.target
    }

    /// The names of the event's fields. A message is the field `message`.
    pub fn fields(&self) -> &'static [&'static str] {
        self.fields
    }
}

/// A field's value. Its `Debug` text is what the call asked for: `Display`
/// for a `%` value, `Debug` for a `?` value, strings in quotes.
#[derive(Clone, Copy)]
pub enum Value<'a> {
    /// A signed integer.
    I64(i64),
    /// An unsigned integer.
    U64(u64),
    /// A floating-point number.
    F64(f64),
    /// A flag.
    Bool(bool),
    /// A string.
    Str(&'a str),
    /// A `%` value, a message, or `format_args!`.
    Display(&'a dyn fmt::Display),
    /// A `?` value.
    Debug(&'a dyn fmt::Debug),
}

impl fmt::Debug for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::I64(v) => v.fmt(f),
            Value::U64(v) => v.fmt(f),
            Value::F64(v) => v.fmt(f),
            Value::Bool(v) => v.fmt(f),
            Value::Str(v) => v.fmt(f),
            Value::Display(v) => v.fmt(f),
            Value::Debug(v) => v.fmt(f),
        }
    }
}

/// Types that can be a field without `%` or `?`.
pub trait ToValue {
    /// The value to log.
    fn to_value(&self) -> Value<'_>;
}

macro_rules! to_value {
    ($($variant:ident($as:ty): $($t:ty)*;)*) => {$($(
        impl ToValue for $t {
            fn to_value(&self) -> Value<'_> {
                Value::$variant(<$as>::from(*self))
            }
        }
    )*)*};
}
to_value! {
    I64(i64): i8 i16 i32 i64;
    U64(u64): u8 u16 u32 u64;
    F64(f64): f32 f64;
    Bool(bool): bool;
}

// No target of Rust has a pointer wider than 64 bits.
impl ToValue for usize {
    fn to_value(&self) -> Value<'_> {
        Value::U64(*self as u64)
    }
}

impl ToValue for isize {
    fn to_value(&self) -> Value<'_> {
        Value::I64(*self as i64)
    }
}

impl ToValue for str {
    fn to_value(&self) -> Value<'_> {
        Value::Str(self)
    }
}

impl ToValue for String {
    fn to_value(&self) -> Value<'_> {
        Value::Str(self)
    }
}

impl ToValue for fmt::Arguments<'_> {
    fn to_value(&self) -> Value<'_> {
        Value::Display(self)
    }
}

impl<T: ToValue + ?Sized> ToValue for &T {
    fn to_value(&self) -> Value<'_> {
        (**self).to_value()
    }
}

/// One event, as a [`Sink`] gets it.
#[derive(Clone, Copy)]
pub struct Event<'a> {
    metadata: &'static Metadata,
    values: &'a [Value<'a>],
}

impl<'a> Event<'a> {
    /// Level, target and field names.
    pub fn metadata(&self) -> &'static Metadata {
        self.metadata
    }

    /// The fields with their values, the message (`message`) first.
    pub fn fields(&self) -> impl Iterator<Item = (&'static str, Value<'a>)> + use<'a> {
        let names = self.metadata.fields.iter().copied();
        names.zip(self.values.iter().copied())
    }
}

impl fmt::Debug for Event<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("level", &self.metadata.level)
            .field("target", &self.metadata.target)
            .field("fields", &self.fields().collect::<Vec<_>>())
            .finish()
    }
}

/// Where events go.
pub trait Sink: Send + Sync {
    /// The least severe level this sink ever wants (`None`: no event at
    /// all). Read once, when the sink is installed.
    fn max_level(&self) -> Option<Level> {
        Some(Level::TRACE)
    }

    /// Whether the sink wants an event of this call site. Its fields are
    /// evaluated only after a `true`. The answer must depend on `metadata`
    /// alone: the process's sink is asked once per call site.
    fn enabled(&self, metadata: &Metadata) -> bool {
        let _ = metadata;
        true
    }

    /// Take an event. Called on the thread that logs, from any thread.
    fn event(&self, event: &Event<'_>);
}

/// A sink with its level, read once.
struct Installed {
    max_level: Option<Level>,
    sink: Box<dyn Sink>,
}

impl Installed {
    fn new(sink: impl Sink + 'static) -> Self {
        Installed {
            max_level: sink.max_level(),
            sink: Box::new(sink),
        }
    }

    fn enabled(&self, metadata: &Metadata) -> bool {
        Some(metadata.level) <= self.max_level && self.sink.enabled(metadata)
    }
}

/// The process's sink.
static GLOBAL: OnceLock<Installed> = OnceLock::new();

/// The most verbose level any sink wants, 0 for none: the one value a
/// disabled event reads. Relaxed, because it guards no data: an event that
/// races with an installation may or may not be logged.
static MAX_LEVEL: AtomicU8 = AtomicU8::new(0);

/// How many threads' own sinks want each level; index 0 is "none". Guards
/// every store to [`MAX_LEVEL`]. No event takes this lock.
static THREADS: Mutex<[usize; 6]> = Mutex::new([0; 6]);

/// How many threads' own sinks there are, so that without any (every
/// production process) an event does not look for one.
static THREAD_SINKS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// This thread's own sink.
    static OWN: RefCell<Option<Arc<Installed>>> = const { RefCell::new(None) };
    /// Whether this thread is inside a sink.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn rank(level: Option<Level>) -> u8 {
    level.map_or(0, |l| l as u8)
}

/// Recompute [`MAX_LEVEL`] after `change`.
fn update_max_level(change: impl FnOnce(&mut [usize; 6])) {
    let mut threads = THREADS.lock();
    change(&mut threads);
    let own = threads.iter().rposition(|n| *n > 0).unwrap_or(0);
    let global = rank(GLOBAL.get().and_then(|g| g.max_level));
    MAX_LEVEL.store(global.max(own as u8), Ordering::Relaxed);
}

/// The process has a sink already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyInstalled;

impl fmt::Display for AlreadyInstalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a log sink is already installed in this process")
    }
}

impl std::error::Error for AlreadyInstalled {}

/// Make `sink` the process's sink, for good.
///
/// # Errors
/// If there is one already; it stays, and `sink` is dropped.
pub fn set_global_default(sink: impl Sink + 'static) -> Result<(), AlreadyInstalled> {
    GLOBAL
        .set(Installed::new(sink))
        .map_err(|_| AlreadyInstalled)?;
    update_max_level(|_| {});
    Ok(())
}

/// Ends what [`set_default`] began when dropped. Drop guards in the reverse
/// order of their creation.
#[must_use = "the sink is removed when this is dropped"]
pub struct DefaultGuard {
    previous: Option<Arc<Installed>>,
    level: u8,
    /// The sink is this thread's, so the guard must not leave it.
    not_send: PhantomData<*const ()>,
}

/// Send this thread's events to `sink` instead of the process's, until the
/// guard is dropped. For tests: while any thread has a sink of its own,
/// every enabled event of the process looks for one.
pub fn set_default(sink: impl Sink + 'static) -> DefaultGuard {
    let own = Arc::new(Installed::new(sink));
    let level = rank(own.max_level);
    THREAD_SINKS.fetch_add(1, Ordering::Relaxed);
    let previous = OWN.with(|slot| slot.replace(Some(own)));
    update_max_level(|threads| {
        if let Some(n) = threads.get_mut(usize::from(level)) {
            *n += 1;
        }
    });
    DefaultGuard {
        previous,
        level,
        not_send: PhantomData,
    }
}

/// Run `body` with [`set_default`].
pub fn with_default<T>(sink: impl Sink + 'static, body: impl FnOnce() -> T) -> T {
    let _guard = set_default(sink);
    body()
}

impl Drop for DefaultGuard {
    fn drop(&mut self) {
        update_max_level(|threads| {
            if let Some(n) = threads.get_mut(usize::from(self.level)) {
                *n = n.saturating_sub(1);
            }
        });
        let previous = self.previous.take();
        // The old sink is dropped after the borrow ends: it may log.
        let old = OWN.try_with(|slot| slot.replace(previous));
        THREAD_SINKS.fetch_sub(1, Ordering::Relaxed);
        drop(old);
    }
}

/// Marks the thread as inside a sink; `None` if it already is.
struct Busy;

impl Busy {
    fn enter() -> Option<Busy> {
        // `then`, not `then_some`: a `Busy` made in vain would clear the mark.
        (!BUSY.replace(true)).then(|| Busy)
    }
}

impl Drop for Busy {
    // Also when the sink panics.
    fn drop(&mut self) {
        BUSY.set(false);
    }
}

/// For the macros: whether any sink may want an event of `level`.
#[doc(hidden)]
#[inline(always)]
pub fn __wanted(level: Level) -> bool {
    level as u8 <= MAX_LEVEL.load(Ordering::Relaxed)
}

/// For the macros: whether it is known that no sink wants an event of this
/// call site. Kept inline: it is all a filtered-out event costs.
#[doc(hidden)]
#[inline(always)]
pub fn __filtered_out(metadata: &'static Metadata) -> bool {
    metadata.global.load(Ordering::Relaxed) == UNWANTED && THREAD_SINKS.load(Ordering::Relaxed) == 0
}

/// For the macros: a sink that wants an event.
#[doc(hidden)]
pub struct __Ready {
    metadata: &'static Metadata,
    /// This thread's own sink; otherwise the process's.
    own: Option<Arc<Installed>>,
}

/// For the macros: the sink for an event of this call site, if it wants it.
/// Separate from [`__Ready::log`], so that the fields are evaluated in
/// between, outside the sink.
#[doc(hidden)]
#[cold]
pub fn __ready(metadata: &'static Metadata) -> Option<__Ready> {
    let _busy = Busy::enter()?;
    let own = if THREAD_SINKS.load(Ordering::Relaxed) != 0 {
        OWN.try_with(|slot| slot.borrow().clone()).ok().flatten()
    } else {
        None
    };
    let enabled = match &own {
        Some(own) => own.enabled(metadata),
        None => match metadata.global.load(Ordering::Relaxed) {
            UNASKED => {
                let enabled = GLOBAL.get()?.enabled(metadata);
                let answer = if enabled { WANTED } else { UNWANTED };
                metadata.global.store(answer, Ordering::Relaxed);
                enabled
            }
            answer => answer == WANTED,
        },
    };
    enabled.then_some(__Ready { metadata, own })
}

impl __Ready {
    /// For the macros: hand the event over.
    #[cold]
    pub fn log(self, values: &[Value<'_>]) {
        let Some(sink) = self.own.as_deref().or_else(|| GLOBAL.get()) else {
            return;
        };
        let Some(_busy) = Busy::enter() else { return };
        sink.sink.event(&Event {
            metadata: self.metadata,
            values,
        });
    }
}
