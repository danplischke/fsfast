//! DEFLATE (RFC 1951) in both directions, with the zlib (RFC 1950) and gzip
//! (RFC 1952) containers.
//!
//! * [`Inflater`] and [`Deflater`] are the streaming decoder and encoder of
//!   the raw format; [`inflate`] and [`deflate`] the one-call forms.
//! * [`zlib`] and [`gzip`] wrap them in the two containers, each with a
//!   streaming encoder and decoder and one-call `compress`/`decompress`.
//! * [`ssh`] is the per-packet compression of the SSH transport.
//! * [`adler32`] and [`crc32`] are the checksums of the containers.
//!
//! Every decoder takes a maximum for the output of a call, so that input
//! from a peer or a file cannot make the process allocate without bound.
//! The crate has no dependencies. Its only `unsafe` is in the module of
//! the hardware checksums (`simd.rs`, which says why it is sound): calls of
//! functions that need a CPU feature, behind the detection of that feature.

mod checksum;
mod deflate;
mod error;
pub mod gzip;
mod inflate;
mod simd;
pub mod ssh;
mod util;
pub mod zlib;

pub use checksum::{Adler32, Crc32, adler32, crc32};
pub use deflate::{Deflater, Flush, Level, deflate};
pub use error::{Alphabet, Error, Result};
pub use inflate::{Inflater, Status, WINDOW_SIZE, inflate};
