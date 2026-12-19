//! Pure state machines of the engine, extracted for model checking
//! (docs/DST_PLAN.md section 4.6, docs/dst/concurrency.md).
//!
//! Each file here holds the decision logic of one engine component, free of
//! I/O, timers and task spawning:
//!
//! | file | component | shared between threads | checked by |
//! |------|-----------|------------------------|------------|
//! | [`window`] | AIMD limit/epoch/success counters and the latency EWMA ([`crate::aimd`]) | yes (atomics, CAS loops) | loom + shuttle |
//! | [`budget`] | memory budget accounting, resize and the resize-aware wait ([`crate::budget`]) | yes (atomics, a mutex, `Notify`) | loom (sync paths) + shuttle |
//! | [`upload`] | part-uploader admission and budget reservation policy ([`crate::upload`]) | no (one owner), but shares a budget | shuttle (protocol skeleton) |
//! | [`readahead`] | readahead window growth and chunk planning ([`crate::reader`]) | no (one owner) | equivalence proptests |
//! | [`jumps`] | repeating jumps through a file ([`crate::reader`]) | no (one owner) | unit tests |
//! | [`backoff`] | retry decision after a failed attempt ([`crate::retry`]) | no (per call) | equivalence proptests |
//!
//! The debt accounting of [`crate::elastic`] was already pure (atomics plus
//! one tokio semaphore) and is modelled in place.
//!
//! **Self-containment rule.** `crates/fsfast-models/build.rs` `include!`s
//! these files (and `elastic.rs`) into model crates, rewriting a fixed list
//! of `use` lines to loom's or shuttle's primitives (and planting the
//! concurrency mutants). A file may therefore only import what that list
//! rewrites: `std` atomics, `parking_lot::Mutex`, `tokio::sync::Notify`,
//! `crate::elastic`, plus `std` items that need no rewrite. Production code
//! is not generic over the primitives and pays nothing for the models. If a
//! rewrite no longer matches, the model crate fails to build with a message
//! naming it.
//!
//! Production tests of each file sit after a `#[cfg(test)]` line, which the
//! model generator cuts off; keep them last.

pub(crate) mod backoff;
pub(crate) mod budget;
#[cfg(test)]
mod equivalence;
pub(crate) mod jumps;
pub(crate) mod readahead;
pub(crate) mod upload;
pub(crate) mod window;
