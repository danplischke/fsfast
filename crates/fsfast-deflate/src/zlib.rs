//! The zlib container (RFC 1950): a two-byte header, a DEFLATE stream and
//! the Adler-32 of the uncompressed data.

use crate::checksum::Adler32;
use crate::deflate::{Deflater, Flush, Level};
use crate::error::{Error, Result};
use crate::inflate::{Inflater, Status};

/// CM 8 (deflate) with CINFO 7 (a 32 KiB window): what the encoder writes.
const CMF: u8 = 0x78;

/// Checks the header bytes CMF and FLG (RFC 1950, 2.2 and 2.3).
pub(crate) fn check_header(cmf: u8, flg: u8) -> Result<()> {
    if (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err(Error::ZlibHeaderCheck);
    }
    let method = cmf & 0x0f;
    if method != 8 {
        return Err(Error::ZlibMethod(method));
    }
    let info = cmf >> 4;
    if info > 7 {
        return Err(Error::ZlibWindow(info));
    }
    if flg & 0x20 != 0 {
        // No other format defines a preset dictionary for us, so every
        // DICTID is unknown.
        return Err(Error::ZlibPresetDictionary);
    }
    Ok(())
}

/// The header for a stream compressed at `level`: FDICT is never set,
/// FLEVEL says roughly which algorithm was used and FCHECK makes the two
/// bytes a multiple of 31.
pub(crate) fn header(level: Level) -> [u8; 2] {
    let flevel: u8 = match level.get() {
        1 => 0,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let flg = flevel << 6;
    let rem = ((u16::from(CMF) * 256 + u16::from(flg)) % 31) as u8;
    [CMF, flg + (31 - rem) % 31]
}

/// A streaming zlib encoder.
#[derive(Debug)]
pub struct ZlibEncoder {
    deflater: Deflater,
    header: Option<[u8; 2]>,
    adler: Adler32,
}

impl ZlibEncoder {
    /// An encoder at the start of a stream.
    pub fn new(level: Level) -> Self {
        Self {
            deflater: Deflater::new(level),
            header: Some(header(level)),
            adler: Adler32::new(),
        }
    }

    /// Compresses all of `input`, appending the output that is ready to
    /// `out`. The header is written by the first call, the ADLER32 trailer
    /// by the call with [`Flush::Finish`].
    pub fn write(&mut self, input: &[u8], out: &mut Vec<u8>, flush: Flush) -> Result<()> {
        if self.deflater.is_finished() {
            return self.deflater.deflate(input, out, flush);
        }
        if let Some(header) = self.header.take() {
            out.extend_from_slice(&header);
        }
        self.adler.update(input);
        self.deflater.deflate(input, out, flush)?;
        if flush == Flush::Finish {
            out.extend_from_slice(&self.adler.value().to_be_bytes());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum State {
    Header { got: [u8; 2], n: usize },
    Body,
    Trailer { got: [u8; 4], n: usize },
    Done,
}

/// A streaming zlib decoder. The header is checked before any data is
/// decoded and the Adler-32 of the output against the trailer.
#[derive(Debug)]
pub struct ZlibDecoder {
    state: State,
    inflater: Inflater,
    adler: Adler32,
    failed: Option<Error>,
}

impl Default for ZlibDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibDecoder {
    /// A decoder at the start of a stream.
    pub fn new() -> Self {
        Self {
            state: State::Header { got: [0; 2], n: 0 },
            inflater: Inflater::new(),
            adler: Adler32::new(),
            failed: None,
        }
    }

    /// True once the trailer has been read and verified.
    pub fn is_done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// Decodes `input`, appending at most `max_out` bytes to `out`; see
    /// [`Inflater::inflate`] for the return value. [`Status::Done`] is
    /// returned after the ADLER32 trailer was verified; bytes after it are
    /// not part of the stream and are not consumed.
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
        let result = self.run(&mut rest, out, max_out);
        match result {
            Ok(status) => Ok((input.len() - rest.len(), status)),
            Err(e) => {
                self.failed = Some(e.clone());
                Err(e)
            }
        }
    }

    fn run(&mut self, input: &mut &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<Status> {
        let start = out.len();
        loop {
            match &mut self.state {
                State::Header { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    let [cmf, flg] = *got;
                    check_header(cmf, flg)?;
                    self.state = State::Body;
                }
                State::Body => {
                    let before = out.len();
                    let room = max_out - (before - start);
                    let (used, status) = self.inflater.inflate(input, out, room)?;
                    *input = input.get(used..).unwrap_or_default();
                    self.adler.update(out.get(before..).unwrap_or_default());
                    match status {
                        Status::Done => self.state = State::Trailer { got: [0; 4], n: 0 },
                        other => return Ok(other),
                    }
                }
                State::Trailer { got, n } => {
                    if !fill(got, n, input) {
                        return Ok(Status::NeedInput);
                    }
                    // Most significant byte first (RFC 1950, 2.1).
                    let stored = u32::from_be_bytes(*got);
                    let computed = self.adler.value();
                    if stored != computed {
                        return Err(Error::Adler32Mismatch { stored, computed });
                    }
                    self.state = State::Done;
                }
                State::Done => return Ok(Status::Done),
            }
        }
    }
}

/// Moves bytes from `input` into `got` until it is full; false if the
/// input ends first.
pub(crate) fn fill<const N: usize>(got: &mut [u8; N], n: &mut usize, input: &mut &[u8]) -> bool {
    for slot in got.iter_mut().skip(*n) {
        let Some((&b, rest)) = input.split_first() else {
            return false;
        };
        *slot = b;
        *n += 1;
        *input = rest;
    }
    true
}

/// Compresses `input` as one zlib stream.
pub fn compress(input: &[u8], level: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 16);
    let mut encoder = ZlibEncoder::new(level);
    // A new encoder is not finished, so this cannot fail.
    let _ = encoder.write(input, &mut out, Flush::Finish);
    out
}

/// Decodes one complete zlib stream that must produce at most `max_out`
/// bytes. Returns the output and the number of input bytes the stream
/// occupies ("any data which may appear after ADLER32 are not part of the
/// zlib stream").
pub fn decompress(input: &[u8], max_out: usize) -> Result<(Vec<u8>, usize)> {
    // As the one-call `inflate`: room for the usual three-fold expansion,
    // never more than the caller allows. Without it the output of an
    // incompressible stream is copied again each time the vector doubles
    // (measured on an M1 Max, 16 MiB of random bytes: 7 800 MiB/s for zlib
    // without the reservation, 18 700 with it).
    let mut out = Vec::with_capacity(max_out.min(input.len().saturating_mul(3)));
    let mut decoder = ZlibDecoder::new();
    match decoder.read(input, &mut out, max_out)? {
        (consumed, Status::Done) => Ok((out, consumed)),
        (_, Status::NeedInput) => Err(Error::UnexpectedEof),
        (_, Status::OutputFull) => Err(Error::OutputLimit { limit: max_out }),
    }
}
