//! Core traits and types shared by every fsfast backend.
//!
//! * [`FileSystem`], [`ReadHandle`], [`WriteHandle`]: the backend contract.
//! * [`FileInfo`]: metadata, carrying reference-implementation-compatible
//!   native fields for the Python `info()` dict.
//! * [`Error`]/[`ErrorKind`]: one error model, mapped to Python exceptions.
//! * [`OptionReader`]: strict `storage_options` parsing.
//! * [`ByteRange`], [`plan_ranges`] ([`RangePolicy`]), [`coalesce_ranges`]:
//!   range arithmetic and the one range planner.
//! * [`blocking()`]: run blocking work inline (when the polling thread
//!   allows it) or on tokio's blocking pool.
//! * [`stream`]: the `Stream` trait and the combinators over streams and
//!   futures.
//! * Determinism seams (docs/dst/contract.md): [`clock`] (wall clock),
//!   [`entropy`] (randomness), [`task`] (spawning), [`blocking`] (blocking
//!   pool and threads) and [`localio`] (local files). Each compiles to the
//!   plain std/tokio call; with the `sim` feature a simulator can install
//!   per-thread hooks through them (module [`sim`]).
//! * [`log`]: event macros and sinks; [`sync`]: locks without poisoning.
//!
//! Backend crates expose a constructor with the signature
//! `fn from_options(opts: fsfast_core::Options) -> fsfast_core::Result<Self>`
//! so the Python bindings can build any backend from keyword arguments.

pub mod blocking;
pub mod clock;
pub mod entropy;
pub mod error;
pub mod fs;
pub mod info;
pub mod localio;
pub mod log;
pub mod options;
pub mod path;
pub mod range;
#[cfg(feature = "sim")]
pub mod sim;
pub mod stream;
pub mod sync;
pub mod task;
pub mod value;

pub use async_trait::async_trait;
pub use bytes::Bytes;

pub use blocking::{Attempt, blocking, blocking_deferrable};
pub use error::{Detail, Error, ErrorKind, Result};
pub use fs::{
    Capabilities, FileSystem, FindOptions, IoHints, ListPage, RangeRead, ReadHandle, ReadOptions,
    WriteHandle, WriteMode, WriteOptions, copy_via_stream, find_bfs, read_range_via_handle,
    read_ranges_coalesced, read_ranges_coalesced_within,
};
pub use info::{FileInfo, FileType};
pub use options::{EXPLICIT_KEYS_OPTION, OptionReader, OptionSource, OptionSources, Options};
pub use range::{
    AmplificationGuard, ByteRange, CoalescedRange, EmptyRanges, RangePolicy, coalesce_ranges,
    plan_ranges, split_range,
};
pub use value::Value;

/// Shared, type-erased filesystem handle as used by the bindings.
pub type DynFileSystem = std::sync::Arc<dyn FileSystem>;
