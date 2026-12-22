//! The errors of the decoders and encoders.

use std::fmt;

/// The result type of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// One of the three Huffman alphabets of a DEFLATE block (RFC 1951, 3.2.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alphabet {
    /// The code length alphabet (symbols 0..=18) that encodes the two others.
    CodeLength,
    /// The literal/length alphabet (symbols 0..=285).
    LiteralLength,
    /// The distance alphabet (symbols 0..=29).
    Distance,
}

impl fmt::Display for Alphabet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Alphabet::CodeLength => "code length",
            Alphabet::LiteralLength => "literal/length",
            Alphabet::Distance => "distance",
        })
    }
}

/// Why data could not be decoded or encoded.
///
/// Every malformed input has its own variant, so that a caller (and a test)
/// can tell which rule of the format was broken.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A block header with BTYPE 11, which RFC 1951 reserves.
    ReservedBlockType,
    /// A stored block whose NLEN is not the one's complement of LEN.
    StoredLengthMismatch {
        /// The LEN field.
        len: u16,
        /// The NLEN field.
        nlen: u16,
    },
    /// A dynamic block that announces more than 286 literal/length codes.
    TooManyLengthCodes(u16),
    /// A set of code lengths that claims more codes than the code space
    /// has (the Kraft sum is above one).
    OversubscribedCode(Alphabet),
    /// A set of code lengths that leaves code space unused, in a place where
    /// zlib does not accept that either (see [`crate::Inflater`]).
    IncompleteCode(Alphabet),
    /// Code length symbol 16 ("copy the previous length") as the first
    /// symbol, where there is no previous length.
    RepeatWithoutPrevious,
    /// A repeat code that writes past the HLIT + HDIST code lengths.
    CodeLengthsOverflow,
    /// A dynamic block whose literal/length code has no code for symbol 256,
    /// so that the block could never end.
    MissingEndOfBlock,
    /// A bit sequence that is no code of the (incomplete) Huffman code in
    /// use.
    InvalidCode(Alphabet),
    /// Literal/length symbol 286 or 287, which have codes in the fixed
    /// Huffman code but no meaning.
    InvalidLengthSymbol(u16),
    /// Distance symbol 30 or 31, which have no meaning.
    InvalidDistanceSymbol(u16),
    /// A distance that points before the first byte of the output.
    DistanceTooFar {
        /// The distance of the reference.
        distance: usize,
        /// The number of bytes of history at that point (at most 32768).
        available: usize,
    },
    /// The input ended inside a block, a header or a trailer.
    UnexpectedEof,
    /// Decoding would produce more than the maximum the caller allows.
    OutputLimit {
        /// The maximum number of bytes the caller allowed.
        limit: usize,
    },
    /// The stream was already finished: input after the final block, or a
    /// write after `Flush::Finish`.
    Finished,
    /// zlib: CMF and FLG are not a multiple of 31 (RFC 1950, FCHECK).
    ZlibHeaderCheck,
    /// zlib: a compression method other than 8 (deflate).
    ZlibMethod(u8),
    /// zlib: CINFO above 7, a window larger than 32 KiB.
    ZlibWindow(u8),
    /// zlib: FDICT is set; no preset dictionary is known to this crate.
    ZlibPresetDictionary,
    /// zlib: the ADLER32 trailer is not the checksum of the output.
    Adler32Mismatch {
        /// The value stored in the stream.
        stored: u32,
        /// The checksum of the decoded data.
        computed: u32,
    },
    /// gzip: a member does not start with the bytes 1F 8B.
    GzipMagic,
    /// gzip: a compression method other than 8 (deflate).
    GzipMethod(u8),
    /// gzip: one of the reserved FLG bits 5 to 7 is set.
    GzipReservedFlags(u8),
    /// gzip: the header's CRC16 (FHCRC) is not that of the header bytes.
    GzipHeaderCrc {
        /// The value stored in the header.
        stored: u16,
        /// The low 16 bits of the CRC-32 of the header.
        computed: u16,
    },
    /// gzip: a file name or comment longer than
    /// [`crate::gzip::MAX_HEADER_STRING`].
    GzipHeaderTooLong,
    /// gzip: the CRC32 trailer is not the checksum of the output.
    Crc32Mismatch {
        /// The value stored in the trailer.
        stored: u32,
        /// The checksum of the decoded data.
        computed: u32,
    },
    /// gzip: ISIZE is not the length of the output modulo 2^32.
    SizeMismatch {
        /// The value stored in the trailer.
        stored: u32,
        /// The length of the decoded data modulo 2^32.
        computed: u32,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::ReservedBlockType => f.write_str("deflate: reserved block type 3"),
            Error::StoredLengthMismatch { len, nlen } => write!(
                f,
                "deflate: stored block length {len:#06x} does not match its complement {nlen:#06x}"
            ),
            Error::TooManyLengthCodes(n) => {
                write!(f, "deflate: {n} literal/length codes, more than 286")
            }
            Error::OversubscribedCode(a) => write!(f, "deflate: over-subscribed {a} code"),
            Error::IncompleteCode(a) => write!(f, "deflate: incomplete {a} code"),
            Error::RepeatWithoutPrevious => {
                f.write_str("deflate: code length repeat with no previous length")
            }
            Error::CodeLengthsOverflow => {
                f.write_str("deflate: code length repeat runs past the announced code lengths")
            }
            Error::MissingEndOfBlock => f.write_str("deflate: no code for the end-of-block symbol"),
            Error::InvalidCode(a) => write!(f, "deflate: invalid {a} code"),
            Error::InvalidLengthSymbol(s) => {
                write!(f, "deflate: invalid literal/length symbol {s}")
            }
            Error::InvalidDistanceSymbol(s) => write!(f, "deflate: invalid distance symbol {s}"),
            Error::DistanceTooFar {
                distance,
                available,
            } => write!(
                f,
                "deflate: distance {distance} points before the start of the output ({available} bytes available)"
            ),
            Error::UnexpectedEof => f.write_str("compressed data ends too early"),
            Error::OutputLimit { limit } => {
                write!(f, "decompressed data exceeds the limit of {limit} bytes")
            }
            Error::Finished => f.write_str("the compressed stream is already finished"),
            Error::ZlibHeaderCheck => f.write_str("zlib: incorrect header check"),
            Error::ZlibMethod(m) => write!(f, "zlib: unknown compression method {m}"),
            Error::ZlibWindow(w) => write!(f, "zlib: invalid window size (CINFO {w})"),
            Error::ZlibPresetDictionary => f.write_str("zlib: a preset dictionary is required"),
            Error::Adler32Mismatch { stored, computed } => write!(
                f,
                "zlib: Adler-32 mismatch (stored {stored:#010x}, computed {computed:#010x})"
            ),
            Error::GzipMagic => f.write_str("gzip: not a gzip member (bad magic)"),
            Error::GzipMethod(m) => write!(f, "gzip: unknown compression method {m}"),
            Error::GzipReservedFlags(flg) => write!(f, "gzip: reserved flag bits set ({flg:#04x})"),
            Error::GzipHeaderCrc { stored, computed } => write!(
                f,
                "gzip: header CRC mismatch (stored {stored:#06x}, computed {computed:#06x})"
            ),
            Error::GzipHeaderTooLong => f.write_str("gzip: file name or comment too long"),
            Error::Crc32Mismatch { stored, computed } => write!(
                f,
                "gzip: CRC-32 mismatch (stored {stored:#010x}, computed {computed:#010x})"
            ),
            Error::SizeMismatch { stored, computed } => write!(
                f,
                "gzip: size mismatch (stored {stored}, decoded {computed} modulo 2^32)"
            ),
        }
    }
}

impl std::error::Error for Error {}
