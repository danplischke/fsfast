//! HPACK, the field compression of HTTP/2 (RFC 7541): octets in, octets out,
//! no I/O.
//!
//! * [`Decoder`] reads one complete header block and hands the fields to the
//!   caller one at a time, in block order.
//! * [`Encoder`] writes a header block for a list of [`FieldRef`]s.
//! * [`primitive`] is the integer and string coding below both, [`huffman`]
//!   the code of Appendix B and [`STATIC_TABLE`] the table of Appendix A.
//!
//! Names and values are opaque octets here: the checks on field names and
//! values are RFC 9113's and happen above the codec.
//!
//! Every error of [`Decoder::decode`] is a connection error
//! (`COMPRESSION_ERROR`). A header list above the limit is not one: the whole
//! block is still processed, so the connection can go on
//! ([`ListSize::TooLarge`]).

mod decoder;
mod encoder;
pub mod huffman;
pub mod primitive;
mod table;

use std::fmt;

pub use decoder::{Decoder, Field, ListSize};
pub use encoder::{Encoder, FieldRef, HuffmanUse, Indexing, is_sensitive_name};
pub use table::{DynamicTable, STATIC_TABLE};

/// What a peer may send, and what we keep (plan, 7.8).
pub mod limits {
    /// Octets of the dynamic table before any setting says otherwise
    /// (RFC 9113, 6.5.2), and what our decoder advertises.
    pub const DEFAULT_TABLE_SIZE: u32 = 4096;
    /// The most our encoder's dynamic table holds, whatever the peer allows.
    pub const MAX_ENCODER_TABLE: u32 = 4096;
    /// A decoded header list (name + value + 32 per field) must be smaller
    /// than this, as today's client has it (plan A7: 16,383 passes, 16,384
    /// does not). Advertised as `SETTINGS_MAX_HEADER_LIST_SIZE`.
    pub const MAX_HEADER_LIST_SIZE: usize = 16_384;
    /// Continuation octets of an integer.
    pub const MAX_INTEGER_CONTINUATIONS: u32 = 5;
}

/// Why a header block was refused. All are connection errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The block ends inside a representation.
    Truncated,
    /// An integer above 2^32-1, or with more than
    /// [`limits::MAX_INTEGER_CONTINUATIONS`] continuation octets.
    IntegerOverflow,
    /// Index 0, or one past both tables.
    Index,
    /// Huffman padding of more than 7 bits, or not the start of EOS.
    HuffmanPadding,
    /// The EOS symbol inside a Huffman-coded string.
    HuffmanEos,
    /// A table size update after a field, or a third one in a block.
    TableSizeUpdatePosition,
    /// A table size update above what we allowed.
    TableSizeAboveLimit,
    /// We lowered the allowed table size and the block does not begin with
    /// the update that says so.
    TableSizeUpdateMissing,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DecodeError::Truncated => "header block ends inside a field",
            DecodeError::IntegerOverflow => "integer above the limit in a header block",
            DecodeError::Index => "index outside the header tables",
            DecodeError::HuffmanPadding => "invalid Huffman padding",
            DecodeError::HuffmanEos => "EOS symbol in a Huffman-coded string",
            DecodeError::TableSizeUpdatePosition => "misplaced dynamic table size update",
            DecodeError::TableSizeAboveLimit => "dynamic table size above the limit",
            DecodeError::TableSizeUpdateMissing => "missing dynamic table size update",
        })
    }
}

impl std::error::Error for DecodeError {}
