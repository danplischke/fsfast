//! Request kinds the tuner prices and the engine's stats count.

use std::fmt;

/// Operation category for latency histograms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OpKind {
    /// Metadata lookup (HEAD, stat, QUERY_INFO).
    Info,
    /// Directory / prefix listing.
    List,
    /// Data read (ranged GET, SMB READ, SFTP READ).
    Read,
    /// Data write (PUT, part upload, SMB WRITE).
    Write,
    /// Deletion (single or batch).
    Delete,
    /// Server-side copy or rename.
    Copy,
    /// Opening a handle / session setup.
    Open,
    /// Closing a handle, completing an upload.
    Close,
    /// Anything else.
    Other,
}

impl OpKind {
    /// Number of variants.
    pub const COUNT: usize = 9;

    /// All variants in declaration order.
    pub const ALL: [OpKind; OpKind::COUNT] = [
        OpKind::Info,
        OpKind::List,
        OpKind::Read,
        OpKind::Write,
        OpKind::Delete,
        OpKind::Copy,
        OpKind::Open,
        OpKind::Close,
        OpKind::Other,
    ];

    /// Stable lower-case name (used as dict key in Python).
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Info => "info",
            OpKind::List => "list",
            OpKind::Read => "read",
            OpKind::Write => "write",
            OpKind::Delete => "delete",
            OpKind::Copy => "copy",
            OpKind::Open => "open",
            OpKind::Close => "close",
            OpKind::Other => "other",
        }
    }

    /// Position in [`OpKind::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for OpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Price class of a request, for the cost terms of the autotuner's
/// objective (PLAN §4.9): S3-style stores bill GET/HEAD in one tier,
/// PUT/POST/LIST/COPY in a higher one, and DELETE not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PriceClass {
    /// GET and HEAD.
    Get,
    /// PUT, POST, LIST and COPY (and everything not listed elsewhere).
    Put,
    /// DELETE and unpriced requests.
    Free,
}

impl PriceClass {
    /// Number of variants.
    pub const COUNT: usize = 3;
    /// All variants in declaration order.
    pub const ALL: [PriceClass; PriceClass::COUNT] =
        [PriceClass::Get, PriceClass::Put, PriceClass::Free];

    /// Stable lower-case name (`"get"`, `"put"`, `"free"`).
    pub fn as_str(self) -> &'static str {
        match self {
            PriceClass::Get => "get",
            PriceClass::Put => "put",
            PriceClass::Free => "free",
        }
    }

    /// The class a request of kind `op` has when nothing more is known
    /// (reads and metadata are `Get`, deletions `Free`, the rest `Put`).
    pub fn for_op(op: OpKind) -> PriceClass {
        match op {
            OpKind::Info | OpKind::Read => PriceClass::Get,
            OpKind::Delete => PriceClass::Free,
            _ => PriceClass::Put,
        }
    }

    /// Position in [`PriceClass::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }
}
