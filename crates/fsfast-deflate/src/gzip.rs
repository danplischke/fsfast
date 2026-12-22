//! The gzip file format (RFC 1952): members of a header, a DEFLATE stream,
//! the CRC-32 of the uncompressed data and its length modulo 2^32.

use crate::checksum::Crc32;
use crate::deflate::{Deflater, Flush, Level};
use crate::error::{Error, Result};
use crate::inflate::{Inflater, Status};
use crate::zlib::fill;

const ID1: u8 = 0x1f;
const ID2: u8 = 0x8b;
const CM_DEFLATE: u8 = 8;
const FTEXT: u8 = 0x01;
const FHCRC: u8 = 0x02;
const FEXTRA: u8 = 0x04;
const FNAME: u8 = 0x08;
const FCOMMENT: u8 = 0x10;
const FRESERVED: u8 = 0xe0;

/// The OS value "unknown", the default of the encoder: the output does not
/// depend on the system it was made on.
pub const OS_UNKNOWN: u8 = 255;

/// The longest file name or comment (without its terminating zero byte)
/// the decoder accepts in a header. The format sets no limit; without one
/// a file could make the reader hold any amount of header. 65535 is the
/// limit the format itself gives the extra field.
pub const MAX_HEADER_STRING: usize = 65_535;

/// The header of a gzip member.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GzipHeader {
    /// FTEXT: the compressor thought the data is probably text.
    pub text: bool,
    /// MTIME: seconds since 1970-01-01 00:00:00 UTC; 0 means not known.
    pub mtime: u32,
    /// XFL: 2 for the compressor's slowest, 4 for its fastest algorithm.
    pub extra_flags: u8,
    /// OS: the file system the data came from; 3 is Unix, 255 unknown.
    pub os: u8,
    /// The extra field (FEXTRA): subfields of SI1, SI2, LEN and data.
    pub extra: Option<Vec<u8>>,
    /// The original file name (FNAME), ISO 8859-1, without the zero byte.
    pub name: Option<Vec<u8>>,
    /// The comment (FCOMMENT), ISO 8859-1, without the zero byte.
    pub comment: Option<Vec<u8>>,
}

/// A streaming gzip encoder, writing one member.
///
/// The header is minimal: no name, no comment, no extra field, no header
/// CRC, MTIME 0 and OS 255, unless set with [`GzipEncoder::mtime`] and
/// [`GzipEncoder::os`]. The same input therefore gives the same bytes on
/// every system and at every time.
#[derive(Debug)]
pub struct GzipEncoder {
    deflater: Deflater,
    header_written: bool,
    mtime: u32,
    os: u8,
    crc: Crc32,
    size: u32,
}

impl GzipEncoder {
    /// An encoder at the start of a member.
    pub fn new(level: Level) -> Self {
        Self {
            deflater: Deflater::new(level),
            header_written: false,
            mtime: 0,
            os: OS_UNKNOWN,
            crc: Crc32::new(),
            size: 0,
        }
    }

    /// Sets MTIME; to be called before the first write.
    pub fn mtime(mut self, seconds: u32) -> Self {
        self.mtime = seconds;
        self
    }

    /// Sets OS; to be called before the first write.
    pub fn os(mut self, os: u8) -> Self {
        self.os = os;
        self
    }

    /// Compresses all of `input`, appending the output that is ready to
    /// `out`. The header is written by the first call, CRC32 and ISIZE by
    /// the call with [`Flush::Finish`].
    pub fn write(&mut self, input: &[u8], out: &mut Vec<u8>, flush: Flush) -> Result<()> {
        if self.deflater.is_finished() {
            return self.deflater.deflate(input, out, flush);
        }
        if !self.header_written {
            self.header_written = true;
            out.extend_from_slice(&[ID1, ID2, CM_DEFLATE, 0]);
            out.extend_from_slice(&self.mtime.to_le_bytes());
            out.extend_from_slice(&[0, self.os]);
        }
        self.crc.update(input);
        // ISIZE is the length modulo 2^32.
        self.size = self.size.wrapping_add(input.len() as u32);
        self.deflater.deflate(input, out, flush)?;
        if flush == Flush::Finish {
            out.extend_from_slice(&self.crc.value().to_le_bytes());
            out.extend_from_slice(&self.size.to_le_bytes());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// Between members.
    Start,
    Fixed {
        got: [u8; 10],
        n: usize,
    },
    ExtraLength {
        got: [u8; 2],
        n: usize,
    },
    Extra {
        remaining: usize,
    },
    Name,
    Comment,
    HeaderCrc {
        got: [u8; 2],
        n: usize,
    },
    Body,
    Trailer {
        got: [u8; 8],
        n: usize,
    },
}

/// A streaming gzip decoder for files of one or more members.
///
/// Of each member it checks ID1, ID2, CM and the reserved flag bits, reads
/// the optional fields (verifying the header CRC if there is one), decodes
/// the data and verifies CRC32 and ISIZE. The output of all members is
/// concatenated, as `gzip -d` does.
///
/// Zero bytes after a member are skipped, up to the next member or the end
/// of the input: files are padded this way by `tar` and by tapes, GNU gzip
/// reads them ("trailing zero bytes ignored") and so does CPython's gzip
/// module, which this follows where the two differ (a member after the
/// zeros is read). RFC 1952 has no such padding; any other byte that is
/// not the start of a member is [`Error::GzipMagic`], and so are zero
/// bytes before the first member.
#[derive(Debug)]
pub struct GzipDecoder {
    state: State,
    flags: u8,
    header: GzipHeader,
    /// CRC-32 of the header bytes of the current member, for FHCRC.
    header_crc: Crc32,
    inflater: Inflater,
    crc: Crc32,
    size: u32,
    members: u64,
    failed: Option<Error>,
}

impl Default for GzipDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl GzipDecoder {
    /// A decoder at the start of a file.
    pub fn new() -> Self {
        Self {
            state: State::Start,
            flags: 0,
            header: GzipHeader::default(),
            header_crc: Crc32::new(),
            inflater: Inflater::new(),
            crc: Crc32::new(),
            size: 0,
            members: 0,
            failed: None,
        }
    }

    /// The header of the member being read, or of the last one read. It is
    /// complete once the first data of the member has been returned.
    pub fn header(&self) -> &GzipHeader {
        &self.header
    }

    /// The number of members read completely, trailer included.
    pub fn members(&self) -> u64 {
        self.members
    }

    /// Whether a dynamic block of any member read so far announced 31 or
    /// 32 distance codes: see
    /// [`Inflater::announced_more_than_30_distance_codes`]. For the
    /// differential tests; not part of the API.
    #[doc(hidden)]
    pub fn announced_more_than_30_distance_codes(&self) -> bool {
        self.inflater.announced_more_than_30_distance_codes()
    }

    /// To be called at the end of the input: an error unless the input
    /// ended after the trailer of a member or in the zero padding that
    /// follows one.
    pub fn finish(&self) -> Result<()> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        match self.state {
            State::Start if self.members > 0 => Ok(()),
            _ => Err(Error::UnexpectedEof),
        }
    }

    /// Decodes `input`, appending at most `max_out` bytes to `out`; see
    /// [`Inflater::inflate`] for the return value. [`Status::Done`] means
    /// the input ended after a member or in the zero padding behind it;
    /// more input is more padding or starts the next member.
    pub fn read(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<(usize, Status)> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let mut rest = input;
        match self.run(&mut rest, out, max_out) {
            Ok(status) => Ok((input.len() - rest.len(), status)),
            Err(e) => {
                self.failed = Some(e.clone());
                Err(e)
            }
        }
    }

    /// The state for the first optional field at or after `from` that the
    /// flags announce; the fields come in the order of their flag bits
    /// except that the header CRC (bit 1) is last.
    fn next_field(&self, from: u8) -> State {
        if from <= FEXTRA && self.flags & FEXTRA != 0 {
            State::ExtraLength { got: [0; 2], n: 0 }
        } else if from <= FNAME && self.flags & FNAME != 0 {
            State::Name
        } else if from <= FCOMMENT && self.flags & FCOMMENT != 0 {
            State::Comment
        } else if from <= FCOMMENT << 1 && self.flags & FHCRC != 0 {
            State::HeaderCrc { got: [0; 2], n: 0 }
        } else {
            State::Body
        }
    }

    fn run(&mut self, input: &mut &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<Status> {
        let start = out.len();
        loop {
            match &mut self.state {
                State::Start => {
                    // Zero bytes after a member are padding (tar's blocks,
                    // a tape's records): skipped, however many and in
                    // however many calls they come, as GNU gzip ("trailing
                    // zero bytes ignored") and CPython's gzip module do.
                    // The first other byte starts a member, as in CPython.
                    // Before the first member there is no padding.
                    if self.members > 0 {
                        let zeros = input.iter().position(|&b| b != 0);
                        let (_, rest) = input
                            .split_at_checked(zeros.unwrap_or(input.len()))
                            .unwrap_or((input, &[]));
                        *input = rest;
                    }
                    if input.is_empty() {
                        return Ok(if self.members > 0 {
                            Status::Done
                        } else {
                            Status::NeedInput
                        });
                    }
                    self.header = GzipHeader::default();
                    self.header_crc = Crc32::new();
                    self.crc = Crc32::new();
                    self.size = 0;
                    self.inflater.reset();
                    self.state = State::Fixed { got: [0; 10], n: 0 };
                }
                State::Fixed { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    let [id1, id2, cm, flg, m0, m1, m2, m3, xfl, os] = *got;
                    if id1 != ID1 || id2 != ID2 {
                        return Err(Error::GzipMagic);
                    }
                    if cm != CM_DEFLATE {
                        return Err(Error::GzipMethod(cm));
                    }
                    if flg & FRESERVED != 0 {
                        return Err(Error::GzipReservedFlags(flg));
                    }
                    self.header_crc.update(got);
                    self.flags = flg;
                    self.header.text = flg & FTEXT != 0;
                    self.header.mtime = u32::from_le_bytes([m0, m1, m2, m3]);
                    self.header.extra_flags = xfl;
                    self.header.os = os;
                    self.state = self.next_field(FEXTRA);
                }
                State::ExtraLength { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    self.header_crc.update(got);
                    let remaining = usize::from(u16::from_le_bytes(*got));
                    self.header.extra = Some(Vec::with_capacity(remaining));
                    self.state = State::Extra { remaining };
                }
                State::Extra { remaining } => {
                    let n = (*remaining).min(input.len());
                    let (data, rest) = input.split_at_checked(n).unwrap_or((input, &[]));
                    self.header_crc.update(data);
                    if let Some(extra) = &mut self.header.extra {
                        extra.extend_from_slice(data);
                    }
                    *input = rest;
                    *remaining -= n;
                    if *remaining > 0 {
                        return Ok(Status::NeedInput);
                    }
                    self.state = self.next_field(FNAME);
                }
                State::Name => {
                    let field = self.header.name.get_or_insert_default();
                    if !read_string(field, &mut self.header_crc, input)? {
                        return Ok(Status::NeedInput);
                    }
                    self.state = self.next_field(FCOMMENT);
                }
                State::Comment => {
                    let field = self.header.comment.get_or_insert_default();
                    if !read_string(field, &mut self.header_crc, input)? {
                        return Ok(Status::NeedInput);
                    }
                    self.state = self.next_field(FCOMMENT << 1);
                }
                State::HeaderCrc { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    // "the two least significant bytes of the CRC32 for all
                    // bytes of the gzip header up to and not including the
                    // CRC16".
                    let stored = u16::from_le_bytes(*got);
                    let computed = self.header_crc.value() as u16;
                    if stored != computed {
                        return Err(Error::GzipHeaderCrc { stored, computed });
                    }
                    self.state = State::Body;
                }
                State::Body => {
                    let before = out.len();
                    let room = max_out - (before - start);
                    let (used, status) = self.inflater.inflate(input, out, room)?;
                    *input = input.get(used..).unwrap_or_default();
                    let produced = out.get(before..).unwrap_or_default();
                    self.crc.update(produced);
                    self.size = self.size.wrapping_add(produced.len() as u32);
                    match status {
                        Status::Done => self.state = State::Trailer { got: [0; 8], n: 0 },
                        other => return Ok(other),
                    }
                }
                State::Trailer { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    let [c0, c1, c2, c3, s0, s1, s2, s3] = *got;
                    let stored = u32::from_le_bytes([c0, c1, c2, c3]);
                    let computed = self.crc.value();
                    if stored != computed {
                        return Err(Error::Crc32Mismatch { stored, computed });
                    }
                    let stored = u32::from_le_bytes([s0, s1, s2, s3]);
                    if stored != self.size {
                        return Err(Error::SizeMismatch {
                            stored,
                            computed: self.size,
                        });
                    }
                    self.members += 1;
                    self.state = State::Start;
                }
            }
        }
    }
}

/// Moves a zero-terminated string from `input` to `field` (without the
/// zero); false if the input ends before the zero byte.
fn read_string(field: &mut Vec<u8>, crc: &mut Crc32, input: &mut &[u8]) -> Result<bool> {
    let end = input.iter().position(|&b| b == 0);
    let text_len = end.unwrap_or(input.len());
    if field.len() + text_len > MAX_HEADER_STRING {
        return Err(Error::GzipHeaderTooLong);
    }
    let taken = text_len + usize::from(end.is_some());
    let (data, rest) = input.split_at_checked(taken).unwrap_or((input, &[]));
    crc.update(data);
    field.extend_from_slice(data.get(..text_len).unwrap_or_default());
    *input = rest;
    Ok(end.is_some())
}

/// Compresses `input` as a gzip file of one member with the default header.
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 32);
    let mut encoder = GzipEncoder::new(level);
    // A new encoder is not finished, so this cannot fail.
    let _ = encoder.write(input, &mut out, Flush::Finish);
    out
}

/// Decodes a complete gzip file (all its members) that must produce at
/// most `max_out` bytes. Zero bytes after a member are padding and are
/// skipped (see [`GzipDecoder`]).
pub fn decompress(input: &[u8], max_out: usize) -> Result<Vec<u8>> {
    // As the one-call `inflate`: room for the usual three-fold expansion,
    // never more than the caller allows. Without it the output of an
    // incompressible stream is copied again each time the vector doubles
    // (measured on an M1 Max, 16 MiB of random bytes: 7 800 MiB/s for zlib
    // without the reservation, 18 700 with it).
    let mut out = Vec::with_capacity(max_out.min(input.len().saturating_mul(3)));
    let mut decoder = GzipDecoder::new();
    match decoder.read(input, &mut out, max_out)? {
        (_, Status::OutputFull) => Err(Error::OutputLimit { limit: max_out }),
        _ => {
            decoder.finish()?;
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: RFC1952:2.3.1:56
    // RFC 1952, 2.3.1: ISIZE is "the size of the original (uncompressed)
    // input data modulo 2^32". Tested on the counter, without writing
    // 4 GiB: with 2^32 - 1 bytes counted, two more bytes give 1.
    #[test]
    fn isize_wraps_at_four_gibibytes() {
        let mut encoder = GzipEncoder::new(Level::DEFAULT);
        let mut out = Vec::new();
        encoder.write(b"", &mut out, Flush::None).unwrap();
        encoder.size = u32::MAX;
        encoder.write(b"ab", &mut out, Flush::Finish).unwrap();
        assert_eq!(out.get(out.len() - 4..), Some(&[1u8, 0, 0, 0][..]));
    }
}
