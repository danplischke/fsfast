//! DEFLATE targets (`fsfast-deflate`): the raw decoder, the zlib and gzip
//! containers, the per-packet decompressor of the SSH transport, and the
//! encoder through a round trip.
//!
//! Beyond no-panic and bounded allocation the oracles are:
//!
//! * **the output limit holds**: no call appends more than its `max_out`;
//! * **chunking does not matter**: the one-call function and a streaming
//!   decoder that is fed the same bytes in pieces of fuzzer-chosen sizes,
//!   with fuzzer-chosen room for output per call, agree on the output, on
//!   the number of bytes consumed and on the error;
//! * **errors stick**: after an error every further call returns it again;
//! * **differential against flate2** (miniz_oxide, the oracle of plan
//!   decision D4 that `fsfast-deflate`'s own tests use): a stream one of
//!   the two decodes, the other decodes to the same bytes, except for the
//!   documented differences in [`allowed_difference`]; of a gzip file
//!   flate2 gets the members without the zero padding we skip
//!   ([`without_gzip_padding`]);
//! * **round trip**: what our encoder writes at any level, with any flush
//!   points, our decoder and flate2 both read back as the input.

use std::io::Read;

use fsfast_deflate::gzip::{GzipDecoder, GzipEncoder};
use fsfast_deflate::ssh::{SshCompressor, SshDecompressor};
use fsfast_deflate::zlib::{ZlibDecoder, ZlibEncoder};
use fsfast_deflate::{Deflater, Error, Flush, Inflater, Level, Status, gzip, zlib};

use crate::alloc::{Budget, check};

/// The output limits a decoding target chooses from with its third byte:
/// the edges (nothing, one byte), around the longest match (258), around
/// the window (32 KiB) and large enough for most inputs.
const LIMITS: [usize; 8] = [0, 1, 2, 257, 4096, 32 * 1024 + 1, 64 * 1024, 1 << 20];

/// The output limit of the differential runs. A stream that decodes to
/// more is not compared (DEFLATE expands up to 1032 times, so a 16 KiB
/// input can ask for 16 MiB).
const DIFF_CAP: usize = 1 << 20;

/// A deterministic generator (xorshift64*) for piece sizes: the fuzzer
/// chooses the seed, so a chunking that breaks the decoder is reproducible
/// from the input alone.
struct Rng(u64);

impl Rng {
    fn new(a: u8, b: u8) -> Self {
        Rng(0x9e37_79b9_7f4a_7c15 ^ (u64::from(a) << 8 | u64::from(b)))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A piece size of at least one byte: single bytes (every state of a
    /// decoder is entered with an empty input at some point), a few bytes,
    /// a few hundred, and pieces larger than the window.
    fn size(&mut self) -> usize {
        let r = self.next();
        let n = (r >> 8) as usize;
        match r % 4 {
            0 => 1,
            1 => 1 + n % 8,
            2 => 1 + n % 300,
            _ => 1 + n % 70_000,
        }
    }
}

/// Pseudo-random bytes (xorshift64*, as [`Rng`]) from a seed that is a hash
/// (FNV-1a) of some bytes: noise that is a function of the fuzzer's input.
struct Noise {
    rng: Rng,
    word: u64,
    left: u8,
}

impl Noise {
    fn new(seed: &[u8]) -> Self {
        let hash = seed.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        // Never the all-zero state, which xorshift does not leave.
        Noise {
            rng: Rng(hash | 1),
            word: 0,
            left: 0,
        }
    }

    fn byte(&mut self) -> u8 {
        if self.left == 0 {
            self.word = self.rng.next();
            self.left = 8;
        }
        self.left -= 1;
        let b = self.word as u8;
        self.word >>= 8;
        b
    }
}

/// The three streaming decoders behind one call.
trait Decoder {
    fn step(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        room: usize,
    ) -> Result<(usize, Status), Error>;
}

impl Decoder for Inflater {
    fn step(&mut self, i: &[u8], o: &mut Vec<u8>, room: usize) -> Result<(usize, Status), Error> {
        self.inflate(i, o, room)
    }
}

impl Decoder for ZlibDecoder {
    fn step(&mut self, i: &[u8], o: &mut Vec<u8>, room: usize) -> Result<(usize, Status), Error> {
        self.read(i, o, room)
    }
}

impl Decoder for GzipDecoder {
    fn step(&mut self, i: &[u8], o: &mut Vec<u8>, room: usize) -> Result<(usize, Status), Error> {
        self.read(i, o, room)
    }
}

/// Feeds `stream` to `d` in pieces chosen by `rng`, giving each call room
/// for a number of bytes chosen by `rng`, at most `max_out` in total.
/// Returns the output, the number of bytes consumed and the last status.
///
/// `multi` is gzip: `Done` is the end of a member, not of the input.
/// Reaching `max_out` with more output waiting is `Error::OutputLimit`, as
/// in the one-call functions. `one_piece` gives the whole input at once and
/// only varies the room.
fn chunked<D: Decoder>(
    d: &mut D,
    stream: &[u8],
    max_out: usize,
    rng: &mut Rng,
    multi: bool,
    one_piece: bool,
) -> Result<(Vec<u8>, usize, Status), Error> {
    let mut out = Vec::new();
    let mut piece = Vec::new();
    let mut pos = 0;
    let mut last;
    loop {
        let left_in = stream.len() - pos;
        let n = if one_piece {
            left_in
        } else {
            rng.size().min(left_in)
        };
        let chunk = &stream[pos..pos + n];
        let mut off = 0;
        loop {
            let left = max_out - out.len();
            let room = rng.size().min(left);
            // "the caller may pass a different or emptied Vec each time".
            piece.clear();
            let (used, status) = d.step(&chunk[off..], &mut piece, room)?;
            assert!(
                piece.len() <= room,
                "a call appended {} bytes with room for {room}",
                piece.len()
            );
            assert!(used <= chunk.len() - off, "consumed more than was given");
            out.extend_from_slice(&piece);
            off += used;
            last = status;
            match status {
                Status::NeedInput => {
                    assert_eq!(off, chunk.len(), "NeedInput with input left over");
                    break;
                }
                Status::OutputFull => {
                    assert_eq!(piece.len(), room, "OutputFull with room left");
                    if out.len() == max_out {
                        return Err(Error::OutputLimit { limit: max_out });
                    }
                }
                Status::Done if multi => {
                    assert_eq!(off, chunk.len(), "gzip Done with input left over");
                    break;
                }
                Status::Done => return Ok((out, pos + off, status)),
            }
        }
        pos += n;
        if pos == stream.len() {
            return Ok((out, pos, last));
        }
    }
}

/// "After an error every further call returns the same error."
fn error_sticks<D: Decoder>(d: &mut D, e: &Error) {
    // `OutputLimit` is made by `chunked`, not by the decoder.
    if matches!(e, Error::OutputLimit { .. }) {
        return;
    }
    let mut sink = Vec::new();
    for input in [&b""[..], &[0u8; 3][..]] {
        assert_eq!(
            d.step(input, &mut sink, 16).err().as_ref(),
            Some(e),
            "the error {e:?} did not stick"
        );
        assert!(sink.is_empty(), "output after an error");
    }
}

/// The header of a decoding target's input: two bytes that seed the
/// chunking (0, 0: the whole input in one piece) and one that selects the
/// output limit.
fn split_header(data: &[u8]) -> Option<(Rng, bool, usize, &[u8])> {
    let (&[a, b, lim], stream) = data.split_first_chunk::<3>()?;
    Some((
        Rng::new(a, b),
        a == 0 && b == 0,
        LIMITS[usize::from(lim) % LIMITS.len()],
        stream,
    ))
}

/// What flate2 made of a stream.
#[derive(Debug, PartialEq, Eq)]
enum Theirs {
    /// Decoded to the end of the stream: the output and, for the raw and
    /// zlib formats, the number of input bytes the stream occupies.
    End(Vec<u8>, Option<usize>),
    /// The input ended inside the stream.
    Truncated,
    /// Refused.
    Rejected,
    /// More than [`DIFF_CAP`] bytes of output.
    TooBig,
}

fn flate2_stream(stream: &[u8], zlib_header: bool) -> Theirs {
    let mut d = flate2::Decompress::new(zlib_header);
    let mut out = Vec::with_capacity(DIFF_CAP + 1);
    match d.decompress_vec(stream, &mut out, flate2::FlushDecompress::Finish) {
        Ok(flate2::Status::StreamEnd) if out.len() > DIFF_CAP => Theirs::TooBig,
        Ok(flate2::Status::StreamEnd) => {
            out.shrink_to_fit();
            Theirs::End(out, Some(d.total_in() as usize))
        }
        Ok(_) if out.len() == out.capacity() => Theirs::TooBig,
        Ok(_) => Theirs::Truncated,
        Err(_) => Theirs::Rejected,
    }
}

fn flate2_gzip(stream: &[u8]) -> Theirs {
    let mut out = Vec::new();
    let d = flate2::read::MultiGzDecoder::new(stream);
    match d.take(DIFF_CAP as u64 + 1).read_to_end(&mut out) {
        Ok(_) if out.len() > DIFF_CAP => Theirs::TooBig,
        Ok(_) => Theirs::End(out, None),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Theirs::Truncated,
        Err(_) => Theirs::Rejected,
    }
}

/// The three formats of the differential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Raw,
    Zlib,
    Gzip,
}

/// The differences between us and flate2's miniz_oxide that are decisions,
/// not bugs. Returns why a disagreement is expected, or `None` when it is a
/// finding.
///
/// Both decoders follow zlib where RFC 1951 leaves room (incomplete codes:
/// see the documentation of `fsfast_deflate::Inflater` and miniz_oxide's
/// `init_tree`), so the list is short:
///
/// * **HDIST 31 and 32.** We accept a header that announces 31 or 32
///   distance codes (RFC 1951 gives the field's range as 1 - 32); zlib
///   refuses it ("too many length or distance symbols"). Using symbol 30
///   or 31 is an error everywhere. `fsfast-deflate/tests/inflate_format.rs`,
///   `hdist_31_and_32_are_accepted_but_the_symbols_are_not`. Allowed when
///   we decode the stream, flate2 refuses it, and our decoder read such a
///   header in it: in any block, in any container, in any gzip member
///   ([`read_more_than_30_distance_codes`]).
/// * **The Adler-32 in a fuzzing build**: see the comment below.
///
/// A third decision, zero padding after a gzip member, is not in this list:
/// [`differential`] takes the padding out before flate2 sees the file, so
/// everything else about a padded file is still compared.
fn allowed_difference(
    format: Format,
    stream: &[u8],
    ours: &Result<(Vec<u8>, Option<usize>), Error>,
    theirs: &Theirs,
) -> Option<&'static str> {
    match (ours, theirs) {
        (Ok(_), Theirs::Rejected) if read_more_than_30_distance_codes(format, stream) => {
            Some("HDIST 31 and 32 are accepted by us")
        }
        // Not a difference of the formats but of the oracle's build:
        // miniz_oxide does not compare the Adler-32 when it is compiled
        // with `--cfg fuzzing` (so that a fuzzer gets past the checksum),
        // and every libFuzzer build of this target is. The replay test, a
        // normal build, compares it.
        (Err(Error::Adler32Mismatch { .. }), Theirs::End(..)) if cfg!(fuzzing) => {
            Some("miniz_oxide skips the Adler-32 under cfg(fuzzing)")
        }
        _ => None,
    }
}

/// Whether our decoder, reading `stream` once more, comes past a dynamic
/// block header with HDIST 30 or 31 (31 or 32 distance codes). The decoder
/// says so itself (a hidden accessor made for this): where a later block
/// or a gzip member's body starts is not known without decoding, and a
/// second block walker here would be a second decoder to keep right.
///
/// Only asked about streams that we decode and flate2 refuses. flate2
/// stops at the first such header; that the blocks before it are the same
/// to both is what the fuzzer's other inputs compare.
fn read_more_than_30_distance_codes(format: Format, stream: &[u8]) -> bool {
    let mut out = Vec::new();
    match format {
        Format::Raw | Format::Zlib => {
            // The zlib header is two bytes (no dictionary, or we would
            // have refused the stream).
            let body = match format {
                Format::Zlib => stream.get(2..).unwrap_or_default(),
                _ => stream,
            };
            let mut d = Inflater::new();
            let _ = d.inflate(body, &mut out, DIFF_CAP);
            d.announced_more_than_30_distance_codes()
        }
        Format::Gzip => {
            let mut d = GzipDecoder::new();
            let _ = d.read(stream, &mut out, DIFF_CAP);
            d.announced_more_than_30_distance_codes()
        }
    }
}

/// A gzip file without the zero bytes that follow its members.
///
/// Zero padding after a member is read by us, as by GNU gzip and CPython
/// (`fsfast-deflate/tests/gzip.rs`,
/// `zero_padding_after_a_member_is_skipped`); flate2 refuses it. Instead of
/// allowing every disagreement about a padded file, the differential gives
/// flate2 the file without the padding and compares as usual.
///
/// Where a member ends is what our decoder says, byte by byte: a byte after
/// which the member count has grown is the last of a member, and the zero
/// bytes that follow it are the padding. (If the decoder is wrong about the
/// end of a member, flate2 gets a damaged file and the comparison fails.)
/// From an error on, the bytes are kept as they are.
pub fn without_gzip_padding(stream: &[u8]) -> Vec<u8> {
    let mut kept = Vec::with_capacity(stream.len());
    let mut d = GzipDecoder::new();
    let mut sink = Vec::new();
    let mut after_member = false;
    let mut failed = false;
    for &byte in stream {
        if failed || !(after_member && byte == 0) {
            kept.push(byte);
        }
        if failed {
            continue;
        }
        let members = d.members();
        let mut input = &[byte][..];
        loop {
            sink.clear();
            match d.read(input, &mut sink, DIFF_CAP) {
                // Room for output was all that was missing.
                Ok((used, Status::OutputFull)) => input = &input[used..],
                Ok(_) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        after_member = d.members() > members || (after_member && byte == 0);
    }
    kept
}

/// Compares what we and flate2 make of `stream`.
fn differential(format: Format, stream: &[u8]) {
    let ours: Result<(Vec<u8>, Option<usize>), Error> = match format {
        Format::Raw => fsfast_deflate::inflate(stream, DIFF_CAP).map(|(o, n)| (o, Some(n))),
        Format::Zlib => zlib::decompress(stream, DIFF_CAP).map(|(o, n)| (o, Some(n))),
        Format::Gzip => gzip::decompress(stream, DIFF_CAP).map(|o| (o, None)),
    };
    if matches!(ours, Err(Error::OutputLimit { .. })) {
        return;
    }
    let theirs = match format {
        Format::Raw => flate2_stream(stream, false),
        Format::Zlib => flate2_stream(stream, true),
        Format::Gzip => flate2_gzip(&without_gzip_padding(stream)),
    };
    if theirs == Theirs::TooBig {
        return;
    }
    let agree = match (&ours, &theirs) {
        (Ok((out, used)), Theirs::End(their_out, their_used)) => {
            assert!(
                out == their_out,
                "{format:?}: flate2 and we decode to different bytes ({} and {} bytes)",
                their_out.len(),
                out.len()
            );
            assert_eq!(
                used, their_used,
                "{format:?}: flate2 and we disagree on where the stream ends"
            );
            true
        }
        // Which rule a broken stream breaks first, and whether a stream
        // that is cut short is also broken, is not compared.
        (Err(_), Theirs::Rejected | Theirs::Truncated) => true,
        _ => false,
    };
    if agree || allowed_difference(format, stream, &ours, &theirs).is_some() {
        return;
    }
    let ours = ours.map(|(o, n)| (o.len(), n));
    let theirs = match theirs {
        Theirs::End(o, n) => format!("End({} bytes, consumed {n:?})", o.len()),
        other => format!("{other:?}"),
    };
    panic!("{format:?}: differential against flate2: we {ours:?}, flate2 {theirs}");
}

/// The allocation budget of the decoding targets: the default, with the
/// output counted twice by the caller (a `Vec` that grows by doubling holds
/// its old and its new buffer while it moves).
const BUDGET: Budget = Budget::DEFAULT;

/// `deflate_inflate`: a raw DEFLATE stream after the three header bytes
/// (see [`split_header`]).
pub fn deflate_inflate(data: &[u8]) {
    let Some((mut rng, one_piece, max_out, stream)) = split_header(data) else {
        return;
    };
    let mut one_call = None;
    check("deflate_inflate", data.len(), BUDGET, || {
        let r = fsfast_deflate::inflate(stream, max_out);
        let produced = r.as_ref().map_or(0, |(o, _)| o.len());
        one_call = Some(r);
        2 * produced
    });
    let one_call = one_call.expect("the body ran");
    if let Ok((out, used)) = &one_call {
        assert!(out.len() <= max_out, "inflate exceeded max_out");
        assert!(*used <= stream.len());
    }
    let mut pieces = None;
    check("deflate_inflate", data.len(), BUDGET, || {
        let mut d = Inflater::new();
        let r = match chunked(&mut d, stream, max_out, &mut rng, false, one_piece) {
            Ok((out, used, Status::Done)) => {
                assert!(d.is_done());
                assert_eq!(d.total_out(), out.len() as u64);
                Ok((out, used))
            }
            Ok(_) => {
                assert!(!d.is_done());
                Err(Error::UnexpectedEof)
            }
            Err(e) => {
                error_sticks(&mut d, &e);
                Err(e)
            }
        };
        let produced = r.as_ref().map_or(0, |(o, _)| o.len());
        pieces = Some(r);
        2 * produced
    });
    assert!(
        one_call == pieces.expect("the body ran"),
        "deflate_inflate: the result depends on how the input is cut into pieces"
    );
    differential(Format::Raw, stream);
}

/// `deflate_zlib`: a zlib stream after the three header bytes.
pub fn deflate_zlib(data: &[u8]) {
    let Some((mut rng, one_piece, max_out, stream)) = split_header(data) else {
        return;
    };
    let mut one_call = None;
    check("deflate_zlib", data.len(), BUDGET, || {
        let r = zlib::decompress(stream, max_out);
        let produced = r.as_ref().map_or(0, |(o, _)| o.len());
        one_call = Some(r);
        2 * produced
    });
    let one_call = one_call.expect("the body ran");
    if let Ok((out, used)) = &one_call {
        assert!(out.len() <= max_out, "zlib::decompress exceeded max_out");
        assert!(*used <= stream.len());
        // The trailer is the Adler-32 of the output, most significant
        // byte first (RFC 1950, 2.2).
        assert_eq!(
            stream[*used - 4..*used],
            fsfast_deflate::adler32(out).to_be_bytes()
        );
    }
    let mut pieces = None;
    check("deflate_zlib", data.len(), BUDGET, || {
        let mut d = ZlibDecoder::new();
        let r = match chunked(&mut d, stream, max_out, &mut rng, false, one_piece) {
            Ok((out, used, Status::Done)) => {
                assert!(d.is_done());
                Ok((out, used))
            }
            Ok(_) => {
                assert!(!d.is_done());
                Err(Error::UnexpectedEof)
            }
            Err(e) => {
                error_sticks(&mut d, &e);
                Err(e)
            }
        };
        let produced = r.as_ref().map_or(0, |(o, _)| o.len());
        pieces = Some(r);
        2 * produced
    });
    assert!(
        one_call == pieces.expect("the body ran"),
        "deflate_zlib: the result depends on how the input is cut into pieces"
    );
    differential(Format::Zlib, stream);
}

/// `deflate_gzip`: a gzip file (any number of members, any header fields)
/// after the three header bytes.
pub fn deflate_gzip(data: &[u8]) {
    let Some((mut rng, one_piece, max_out, stream)) = split_header(data) else {
        return;
    };
    let mut one_call = None;
    check("deflate_gzip", data.len(), BUDGET, || {
        let r = gzip::decompress(stream, max_out);
        let produced = r.as_ref().map_or(0, Vec::len);
        one_call = Some(r);
        2 * produced
    });
    let one_call = one_call.expect("the body ran");
    if let Ok(out) = &one_call {
        assert!(out.len() <= max_out, "gzip::decompress exceeded max_out");
    }
    // The header and the member count of a decoder that got everything at
    // once, to compare with the one that gets pieces.
    let mut whole = GzipDecoder::new();
    let whole_ok = whole.read(stream, &mut Vec::new(), DIFF_CAP).is_ok();
    let mut pieces = None;
    check("deflate_gzip", data.len(), BUDGET, || {
        let mut d = GzipDecoder::new();
        let r = match chunked(&mut d, stream, max_out, &mut rng, true, one_piece) {
            Ok((out, used, _)) => {
                assert_eq!(used, stream.len());
                match d.finish() {
                    Ok(()) => {
                        assert!(d.members() >= 1);
                        if whole_ok && max_out >= DIFF_CAP {
                            assert_eq!(d.members(), whole.members(), "gzip member count");
                            assert_eq!(d.header(), whole.header(), "gzip header");
                        }
                        let h = d.header();
                        for field in [&h.name, &h.comment].into_iter().flatten() {
                            assert!(field.len() <= gzip::MAX_HEADER_STRING);
                            assert!(!field.contains(&0), "a zero byte inside a header string");
                        }
                        if let Some(extra) = &h.extra {
                            assert!(extra.len() <= usize::from(u16::MAX));
                        }
                        Ok(out)
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => {
                error_sticks(&mut d, &e);
                if !matches!(e, Error::OutputLimit { .. }) {
                    assert_eq!(d.finish().err().as_ref(), Some(&e), "finish after an error");
                }
                Err(e)
            }
        };
        let produced = r.as_ref().map_or(0, Vec::len);
        pieces = Some(r);
        2 * produced
    });
    assert!(
        one_call == pieces.expect("the body ran"),
        "deflate_gzip: the result depends on how the input is cut into pieces"
    );
    differential(Format::Gzip, stream);
}

/// `deflate_ssh`: the compressed payloads of a sequence of SSH packets of
/// one direction. Byte 0 selects the output limit per packet; then each
/// packet is a 16-bit little-endian length and that many bytes (the last
/// packet takes what is left).
pub fn deflate_ssh(data: &[u8]) {
    let Some((&lim, mut rest)) = data.split_first() else {
        return;
    };
    let max_out = LIMITS[usize::from(lim) % LIMITS.len()];
    let mut packets: Vec<&[u8]> = Vec::new();
    while let Some((len, tail)) = rest.split_first_chunk::<2>() {
        let n = usize::from(u16::from_le_bytes(*len)).min(tail.len());
        let (packet, tail) = tail.split_at(n);
        packets.push(packet);
        rest = tail;
    }
    // A decoder with the limit: each packet appends at most `max_out`, and
    // an error is final for the connection.
    let run = |packets: &[&[u8]], max_out: usize| -> (Vec<u8>, Option<(usize, Error)>) {
        let mut d = SshDecompressor::new();
        let mut out = Vec::new();
        let mut failed: Option<(usize, Error)> = None;
        for (i, packet) in packets.iter().enumerate() {
            let before = out.len();
            let r = d.decompress(packet, &mut out, max_out);
            assert!(
                out.len() - before <= max_out,
                "a packet expanded to {} bytes with a limit of {max_out}",
                out.len() - before
            );
            match (&failed, r) {
                (None, Ok(())) => {}
                (None, Err(e)) => failed = Some((i, e)),
                (Some((_, first)), r) => {
                    assert_eq!(r.as_ref().err(), Some(first), "the error did not stick");
                    assert_eq!(out.len(), before, "output after an error");
                }
            }
        }
        (out, failed)
    };
    let mut limited = None;
    check("deflate_ssh", data.len(), BUDGET, || {
        let r = run(&packets, max_out);
        let produced = r.0.len();
        limited = Some(r);
        2 * produced
    });
    let (limited_out, limited_err) = limited.expect("the body ran");

    // Where packets end does not matter to the stream ("the last bits of a
    // flush can arrive with the next packet"): the same bytes as one packet
    // per byte pair decode to the same payload bytes and fail the same way.
    // The limit is per packet, so this is compared without one, on inputs
    // that stay below the cap.
    let stream: Vec<u8> = packets.concat();
    let (whole_out, whole_err) = run(&[&stream], DIFF_CAP);
    if matches!(whole_err, Some((_, Error::OutputLimit { .. }))) {
        return;
    }
    let halves: Vec<&[u8]> = stream.chunks(2).collect();
    let (split_out, split_err) = run(&halves, DIFF_CAP);
    assert!(
        whole_out == split_out,
        "deflate_ssh: the payload depends on the packet boundaries"
    );
    assert_eq!(
        whole_err.as_ref().map(|(_, e)| e),
        split_err.as_ref().map(|(_, e)| e),
        "deflate_ssh: the error depends on the packet boundaries"
    );
    // With the limit, the output is a prefix of the unlimited one, and the
    // only new error is the limit.
    assert!(whole_out.starts_with(&limited_out));
    if let Some((_, e)) = &limited_err {
        assert!(
            matches!(e, Error::OutputLimit { .. }) || Some(e) == whole_err.as_ref().map(|(_, e)| e),
            "deflate_ssh: error {e:?} with a limit, {whole_err:?} without"
        );
    }
    // The stream is a zlib stream that never ends: what the SSH decoder
    // made of it is what the zlib decoder makes of the same bytes.
    let mut z = ZlibDecoder::new();
    let mut z_out = Vec::new();
    match (z.read(&stream, &mut z_out, DIFF_CAP), &whole_err) {
        (Ok((_, Status::NeedInput)), None) => {
            assert!(z_out == whole_out, "deflate_ssh: zlib decodes other bytes")
        }
        // The end of the stream is an error for SSH only.
        (Ok(_) | Err(Error::Adler32Mismatch { .. }), Some((_, Error::Finished))) => {
            assert!(z_out == whole_out)
        }
        (Err(a), Some((_, b))) => assert_eq!(a, *b, "deflate_ssh: zlib fails differently"),
        (z, ours) => panic!("deflate_ssh: zlib {z:?}, the SSH decoder {ours:?}"),
    }
}

/// Makes up to 128 KiB of input for the encoder out of the fuzzer's bytes:
/// as they are, as runs, repeated beyond the window, as copies from
/// earlier output (what an LZ77 encoder is built to find), or spread over
/// pseudo-random bytes (what it cannot compress).
///
/// The last mode is the only one that gives the encoder a long input
/// without matches: libFuzzer's inputs are at most 16 KiB (`-max_len` in
/// `fuzz/run.sh`), less than one block of the encoder and a quarter of its
/// buffer. The first two bytes are the length, (n + 1) * 2 bytes, up to
/// 128 KiB; the other bytes are spread evenly over noise whose generator
/// is seeded with all of the input, so the same input always expands to
/// the same bytes.
fn expand(mode: u8, data: &[u8]) -> Vec<u8> {
    const CAP: usize = 128 * 1024;
    let mut out = Vec::new();
    match mode % 5 {
        4 => {
            let (head, body) = data.split_at(data.len().min(2));
            let n = head
                .iter()
                .rev()
                .fold(0usize, |n, &b| n << 8 | usize::from(b));
            let want = (n + 1) * 2;
            let mut noise = Noise::new(data);
            let gap = want.saturating_sub(body.len()) / (body.len() + 1);
            for &b in body {
                out.extend(std::iter::repeat_with(|| noise.byte()).take(gap));
                out.push(b);
                if out.len() >= CAP {
                    break;
                }
            }
            let rest = want.saturating_sub(out.len());
            out.extend(std::iter::repeat_with(|| noise.byte()).take(rest));
        }
        0 => out.extend_from_slice(data),
        1 => {
            for pair in data.chunks(2) {
                let run = 1 + usize::from(*pair.get(1).unwrap_or(&0)) * 3;
                out.extend(std::iter::repeat_n(pair[0], run.min(CAP - out.len())));
            }
        }
        2 => {
            while !data.is_empty() && out.len() < 70_000 {
                out.extend_from_slice(data);
            }
        }
        _ => {
            let (literal, copies) = data.split_at(data.len().min(24));
            out.extend_from_slice(literal);
            for c in copies.chunks(3) {
                if out.is_empty() || out.len() >= CAP {
                    break;
                }
                if c.len() < 3 {
                    out.extend_from_slice(c);
                    break;
                }
                // Distances up to 64 KiB (beyond the window too), lengths
                // up to 3 + 255 * 2.
                let distance = 1 + (usize::from(c[0]) << 8 | usize::from(c[1])) % out.len();
                let len = 3 + usize::from(c[2]) * 2;
                for _ in 0..len.min(CAP - out.len()) {
                    out.push(out[out.len() - distance]);
                }
            }
        }
    }
    out.truncate(CAP);
    out
}

/// `deflate_roundtrip`: byte 0 is the level, byte 1 the container (raw,
/// zlib, gzip, SSH packets), byte 2 how the rest becomes the input (one of
/// the five modes of [`expand`]), byte 3 seeds the pieces and flush points;
/// the rest is data.
pub fn deflate_roundtrip(data: &[u8]) {
    let Some((&[level, container, mode, seed], rest)) = data.split_first_chunk::<4>() else {
        return;
    };
    let level = Level::new(level % 9 + 1).expect("1 to 9");
    let input = expand(mode, rest);
    let mut rng = Rng::new(seed, mode);
    // The pieces the encoder gets and what it does after each.
    let mut pieces: Vec<(&[u8], Flush)> = Vec::new();
    let mut at = 0;
    while at < input.len() {
        let n = rng.size().min(input.len() - at);
        let flush = if rng.next().is_multiple_of(3) {
            Flush::Sync
        } else {
            Flush::None
        };
        pieces.push((&input[at..at + n], flush));
        at += n;
    }
    // The compressor works on up to 128 KiB whatever the input's length.
    let budget = Budget {
        base: 4 << 20,
        per_byte: 128,
    };
    check("deflate_roundtrip", data.len(), budget, || {
        match container % 4 {
            0 => roundtrip_raw(level, &input, &pieces),
            1 => roundtrip_zlib(level, &input, &pieces),
            2 => roundtrip_gzip(level, &input, &pieces, seed),
            _ => roundtrip_ssh(level, &pieces),
        }
        4 * input.len()
    });
}

/// The data must come back with a limit of exactly its length, and one
/// byte less must be `OutputLimit`.
fn limit_is_exact<T>(input: &[u8], decode: impl Fn(usize) -> Result<T, Error>) -> T {
    if let Some(less) = input.len().checked_sub(1) {
        assert_eq!(
            decode(less).err(),
            Some(Error::OutputLimit { limit: less }),
            "a limit one byte below the output"
        );
    }
    decode(input.len()).unwrap_or_else(|e| panic!("our decoder refuses our encoder's output: {e}"))
}

fn roundtrip_raw(level: Level, input: &[u8], pieces: &[(&[u8], Flush)]) {
    let mut e = Deflater::new(level);
    let mut packed = Vec::new();
    for (piece, flush) in pieces {
        let before = packed.len();
        e.deflate(piece, &mut packed, *flush).expect("deflate");
        if *flush == Flush::Sync {
            // "an empty stored block (the bytes 00 00 FF FF after padding
            // to a byte boundary)".
            assert!(packed.ends_with(&[0, 0, 0xff, 0xff]), "no sync marker");
            assert!(packed.len() >= before + 4);
        }
    }
    assert!(!e.is_finished());
    e.deflate(&[], &mut packed, Flush::Finish).expect("finish");
    assert!(e.is_finished());
    // Finishing again is allowed and writes nothing; more input is not.
    let len = packed.len();
    assert_eq!(e.deflate(&[], &mut packed, Flush::Finish), Ok(()));
    assert_eq!(
        e.deflate(b"x", &mut packed, Flush::None),
        Err(Error::Finished)
    );
    assert_eq!(packed.len(), len, "output after the end of the stream");

    let (out, used) = limit_is_exact(input, |max| fsfast_deflate::inflate(&packed, max));
    assert!(out == input, "raw: inflate(deflate(x)) != x");
    assert_eq!(used, packed.len());
    match flate2_stream(&packed, false) {
        Theirs::End(out, used) => {
            assert!(out == input, "raw: flate2 reads other bytes");
            assert_eq!(used, Some(packed.len()));
        }
        other => panic!("raw: flate2 does not read our output: {other:?}"),
    }
    // The one-call form.
    let packed = fsfast_deflate::deflate(input, level);
    let (out, used) = fsfast_deflate::inflate(&packed, input.len()).expect("one-call deflate");
    assert!(out == input && used == packed.len(), "raw: one-call form");
}

fn roundtrip_zlib(level: Level, input: &[u8], pieces: &[(&[u8], Flush)]) {
    let mut e = ZlibEncoder::new(level);
    let mut packed = Vec::new();
    for (piece, flush) in pieces {
        e.write(piece, &mut packed, *flush).expect("write");
    }
    e.write(&[], &mut packed, Flush::Finish).expect("finish");
    assert_eq!(
        e.write(b"x", &mut packed, Flush::None),
        Err(Error::Finished)
    );
    let (out, used) = limit_is_exact(input, |max| zlib::decompress(&packed, max));
    assert!(out == input, "zlib: decompress(compress(x)) != x");
    assert_eq!(used, packed.len());
    match flate2_stream(&packed, true) {
        Theirs::End(out, used) => {
            assert!(out == input, "zlib: flate2 reads other bytes");
            assert_eq!(used, Some(packed.len()));
        }
        other => panic!("zlib: flate2 does not read our output: {other:?}"),
    }
    let packed = zlib::compress(input, level);
    let (out, used) = zlib::decompress(&packed, input.len()).expect("one-call zlib");
    assert!(out == input && used == packed.len(), "zlib: one-call form");
}

fn roundtrip_gzip(level: Level, input: &[u8], pieces: &[(&[u8], Flush)], seed: u8) {
    // Two members when there is more than one piece: the output of all
    // members is concatenated.
    let mtime = u32::from(seed) * 0x0101_0101;
    let split = pieces.len() / 2;
    let mut packed = Vec::new();
    let mut members = 0;
    for part in [&pieces[..split], &pieces[split..]] {
        if part.is_empty() && members > 0 {
            continue;
        }
        let mut e = GzipEncoder::new(level).mtime(mtime).os(seed);
        for (piece, flush) in part {
            e.write(piece, &mut packed, *flush).expect("write");
        }
        e.write(&[], &mut packed, Flush::Finish).expect("finish");
        assert_eq!(
            e.write(b"x", &mut packed, Flush::None),
            Err(Error::Finished)
        );
        members += 1;
    }
    let out = limit_is_exact(input, |max| gzip::decompress(&packed, max));
    assert!(out == input, "gzip: decompress(compress(x)) != x");
    let mut d = GzipDecoder::new();
    let mut sink = Vec::new();
    d.read(&packed, &mut sink, input.len()).expect("read");
    d.finish().expect("the input ends after a member");
    assert_eq!(d.members(), members);
    assert_eq!((d.header().mtime, d.header().os), (mtime, seed));
    match flate2_gzip(&packed) {
        Theirs::End(out, _) => assert!(out == input, "gzip: flate2 reads other bytes"),
        other => panic!("gzip: flate2 does not read our output: {other:?}"),
    }
    let packed = gzip::compress(input, level);
    assert!(
        gzip::decompress(&packed, input.len()).expect("one-call gzip") == input,
        "gzip: one-call form"
    );
}

fn roundtrip_ssh(level: Level, pieces: &[(&[u8], Flush)]) {
    let mut c = SshCompressor::new(level);
    let mut d = SshDecompressor::new();
    // flate2 as the peer: a zlib stream, read up to each sync flush.
    let mut peer = flate2::Decompress::new(true);
    let mut packet = Vec::new();
    let mut payload = Vec::new();
    for (piece, _) in pieces {
        packet.clear();
        c.compress(piece, &mut packet).expect("compress");
        // Each packet decodes without the next one, to exactly the payload,
        // with a limit of exactly its length.
        payload.clear();
        d.decompress(&packet, &mut payload, piece.len())
            .unwrap_or_else(|e| panic!("ssh: our decoder refuses our packet: {e}"));
        assert!(payload == *piece, "ssh: decompress(compress(x)) != x");
        let mut theirs = Vec::with_capacity(piece.len() + 16);
        peer.decompress_vec(&packet, &mut theirs, flate2::FlushDecompress::Sync)
            .unwrap_or_else(|e| panic!("ssh: flate2 refuses our packet: {e}"));
        assert!(theirs == *piece, "ssh: flate2 reads other bytes");
    }
}

/// Seed inputs: streams of every block type made by our encoder at each
/// level and by flate2, the header fields of gzip, and hand-made edges.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    use std::io::Write;

    let text: Vec<u8> = b"the quick brown fox jumps over the lazy dog; "
        .iter()
        .copied()
        .cycle()
        .take(600)
        .collect();
    let with = |head: [u8; 3], body: &[u8]| [&head[..], body].concat();
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();

    // Our encoder at each level; the limit byte 7 selects 1 MiB.
    for n in 1..=9u8 {
        let level = Level::new(n).expect("1 to 9");
        let head = [n, 3 * n, 7];
        match n % 3 {
            0 => out.push((
                "deflate_inflate",
                with(head, &fsfast_deflate::deflate(&text, level)),
            )),
            1 => out.push(("deflate_zlib", with(head, &zlib::compress(&text, level)))),
            _ => out.push(("deflate_gzip", with(head, &gzip::compress(&text, level)))),
        }
    }
    // flate2 (miniz_oxide) as the other writer, including stored blocks
    // (level 0) and a gzip header with every optional field.
    for level in [0, 1, 6, 9] {
        let c = flate2::Compression::new(level);
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), c);
        e.write_all(&text).expect("write");
        out.push((
            "deflate_inflate",
            with([0, 0, 7], &e.finish().expect("finish")),
        ));
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), c);
        e.write_all(&text).expect("write");
        out.push((
            "deflate_zlib",
            with([0, 0, 7], &e.finish().expect("finish")),
        ));
    }
    let mut e = flate2::GzBuilder::new()
        .filename("name.txt")
        .comment("a comment")
        .extra(vec![b'A', b'p', 2, 0, 1, 2])
        .mtime(1_700_000_000)
        .write(Vec::new(), flate2::Compression::default());
    e.write_all(&text).expect("write");
    let member = e.finish().expect("finish");
    out.push(("deflate_gzip", with([1, 2, 7], &member)));
    // Two members, and a member with a header CRC (FHCRC, flag bit 1): the
    // CRC-32 of the ten header bytes, low 16 bits.
    out.push((
        "deflate_gzip",
        with(
            [0, 0, 7],
            &[&member[..], &gzip::compress(b"second", Level::FAST)].concat(),
        ),
    ));
    let mut fhcrc = vec![0x1f, 0x8b, 8, 2, 0, 0, 0, 0, 0, 255];
    let crc = fsfast_deflate::crc32(&fhcrc) as u16;
    fhcrc.extend_from_slice(&crc.to_le_bytes());
    fhcrc.extend_from_slice(&gzip::compress(b"x", Level::DEFAULT)[10..]);
    out.push(("deflate_gzip", with([0, 0, 7], &fhcrc)));

    // Hand-made edges of the raw format.
    for (head, body) in [
        // An empty final stored block.
        ([0, 0, 0], &[0x01, 0x00, 0x00, 0xff, 0xff][..]),
        // A stored block of three bytes, with a limit of two.
        ([0, 0, 2], &[0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c']),
        // Fixed codes: 'a', then length 258 at distance 1, end of block;
        // 259 bytes against a limit of 257.
        ([5, 5, 3], &[0x4b, 0x1c, 0x05, 0x00]),
        // An empty fixed block that is not final (zlib's partial flush),
        // then an empty final one.
        ([0, 1, 7], &[0x02, 0x00, 0x03, 0x00]),
        // Reserved block type 3.
        ([0, 0, 7], &[0x07]),
        // A stored block whose NLEN is not the complement of LEN.
        ([0, 0, 7], &[0x01, 0x01, 0x00, 0x00, 0x00, b'a']),
        // A distance before the start of the output (fixed codes).
        ([0, 0, 7], &[0x03, 0x02, 0x00]),
    ] {
        out.push(("deflate_inflate", with(head, body)));
    }
    // A dynamic block that announces 30, 31 and 32 distance codes (HDIST
    // 29, 30, 31) and decodes to "A": zlib 1.2.12 reads the first and
    // refuses the two others ("too many length or distance symbols"), as
    // miniz_oxide does; we read all three (see `allowed_difference`).
    for hdist in [0xdd, 0xde, 0xdf] {
        let tail: [u8; 2] = match hdist {
            0xdd => [0x62, 0x89],
            0xde => [0xe2, 0x89],
            _ => [0x62, 0x8a],
        };
        let block = [
            &[0x05, hdist, 0x01, 0x09, 0, 0, 0, 0, 0x90, 0x6d, 0xfe, 0x9f][..],
            &tail,
        ]
        .concat();
        out.push(("deflate_inflate", with([0, 0, 7], &block)));
        let stream = [
            &[0x78, 0x9c][..],
            &block,
            &fsfast_deflate::adler32(b"A").to_be_bytes(),
        ]
        .concat();
        out.push(("deflate_zlib", with([3, 1, 7], &stream)));
    }
    // The same block (31 distance codes) where the old allow-list of the
    // differential did not look: after another block (an empty stored
    // one), and in a gzip member, first and later block.
    let wide = [
        0x05, 0xde, 0x01, 0x09, 0, 0, 0, 0, 0x90, 0x6d, 0xfe, 0x9f, 0xe2, 0x89,
    ];
    let later = [&[0x00, 0x00, 0x00, 0xff, 0xff][..], &wide].concat();
    out.push(("deflate_inflate", with([0, 0, 7], &later)));
    out.push((
        "deflate_zlib",
        with(
            [0, 0, 7],
            &[
                &[0x78, 0x9c][..],
                &later,
                &fsfast_deflate::adler32(b"A").to_be_bytes(),
            ]
            .concat(),
        ),
    ));
    let member = |body: &[u8]| {
        [
            &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255][..],
            body,
            &fsfast_deflate::crc32(b"A").to_le_bytes(),
            &1u32.to_le_bytes(),
        ]
        .concat()
    };
    out.push(("deflate_gzip", with([0, 0, 7], &member(&wide))));
    out.push((
        "deflate_gzip",
        with(
            [2, 5, 7],
            &[gzip::compress(b"first", Level::DEFAULT), member(&later)].concat(),
        ),
    ));
    // gzip with zero padding (tar's blocks): after the only member, and
    // between and after two members, in one piece and in pieces; then
    // padding followed by what is not a member.
    let a = gzip::compress(b"hi", Level::DEFAULT);
    let b = gzip::compress(b"there", Level::DEFAULT);
    out.push((
        "deflate_gzip",
        with([0, 0, 7], &[&a[..], &[0; 512]].concat()),
    ));
    for head in [[0, 0, 7], [3, 9, 7]] {
        out.push((
            "deflate_gzip",
            with(head, &[&a[..], &[0; 5], &b, &[0; 7]].concat()),
        ));
    }
    out.push((
        "deflate_gzip",
        with(
            [3, 9, 7],
            &[&a[..], &[0; 5], b"xyz, and no member"].concat(),
        ),
    ));

    // zlib: a preset dictionary (FDICT), a window above 32 KiB, a wrong
    // header check, a wrong Adler-32.
    for body in [
        &[0x78, 0xbb, 0, 0, 0, 0, 0x03, 0x00][..],
        &[0x88, 0x1c, 0x03, 0x00, 0, 0, 0, 1],
        &[0x78, 0x9d, 0x03, 0x00, 0, 0, 0, 1],
        &[0x78, 0x9c, 0x03, 0x00, 0, 0, 0, 2],
    ] {
        out.push(("deflate_zlib", with([0, 0, 7], body)));
    }

    // SSH: three packets of our compressor, and a stream that ends.
    let mut c = SshCompressor::new(Level::DEFAULT);
    let mut ssh = vec![7u8];
    for payload in [&b"\x05\x00\x00\x00\x0cssh-userauth"[..], &text[..200], b""] {
        let mut packet = Vec::new();
        c.compress(payload, &mut packet).expect("compress");
        ssh.extend_from_slice(&(packet.len() as u16).to_le_bytes());
        ssh.extend_from_slice(&packet);
    }
    out.push(("deflate_ssh", ssh));
    let ended = zlib::compress(b"an SSH stream never ends", Level::FAST);
    out.push(("deflate_ssh", [&[4u8, 5, 0][..], &ended].concat()));
    // OpenSSH's partial flush: an empty fixed block after the data
    // (flate2's sync flush of an empty write stands in for the stored one).
    let mut e = flate2::Compress::new(flate2::Compression::default(), true);
    let mut packet = Vec::with_capacity(256);
    e.compress_vec(
        b"partial flush",
        &mut packet,
        flate2::FlushCompress::Partial,
    )
    .expect("compress");
    out.push((
        "deflate_ssh",
        [&[7u8][..], &(packet.len() as u16).to_le_bytes(), &packet].concat(),
    ));

    // Round trip: each container and each way of making the input.
    for (i, body) in [
        &text[..],
        b"",
        b"a",
        &[0u8; 300],
        b"abcabcabcabd\x00\x05\x09\x00\x03\xff",
    ]
    .into_iter()
    .enumerate()
    {
        let i = i as u8;
        out.push((
            "deflate_roundtrip",
            [&[i * 2, i, i + 1, 17 * i][..], body].concat(),
        ));
    }
    // The pseudo-random mode of `expand` with the largest length: 128 KiB
    // that do not compress, at level 1 (its own tokenizer), 6 and 9, raw
    // and as gzip.
    for (level, container) in [(0, 0), (5, 0), (8, 2)] {
        out.push(("deflate_roundtrip", random_seed(level, container)));
    }
    out
}

/// An input of `deflate_roundtrip` that selects the pseudo-random mode of
/// [`expand`] at its largest length, with a few bytes of text mixed in.
fn random_seed(level: u8, container: u8) -> Vec<u8> {
    [
        &[level, container, 4, 0x5a, 0xff, 0xff][..],
        b"mixed into the noise",
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data lengths of the blocks of a stream of stored blocks only.
    fn stored_blocks(mut stream: &[u8]) -> Vec<usize> {
        let mut lens = Vec::new();
        loop {
            let header = stream[0];
            assert_eq!(header & 0b110, 0, "not a stored block");
            let len = u16::from_le_bytes([stream[1], stream[2]]);
            assert_eq!(!len, u16::from_le_bytes([stream[3], stream[4]]));
            lens.push(usize::from(len));
            stream = &stream[5 + usize::from(len)..];
            if header & 1 == 1 {
                assert!(stream.is_empty());
                return lens;
            }
        }
    }

    /// What the pseudo-random mode of `expand` is for: with libFuzzer's
    /// `-max_len` of 16 KiB the other modes give the encoder long inputs
    /// only as repetitions, which compress. This one gives it up to
    /// 128 KiB that do not, which is the only way to
    ///
    /// * a run of stored blocks longer than one stored block can be
    ///   (65 535 bytes);
    /// * a block closed because it holds `BLOCK_TOKENS` (32 768) literals
    ///   and references, not because of a flush or the end of the input;
    /// * the encoder's buffer (64 KiB) sliding over data without matches.
    ///
    /// The observables are in the output; the encoder has no hooks. See the
    /// comments at the assertions for what each one shows and does not.
    #[test]
    fn random_mode_gives_the_encoder_incompressible_data_beyond_its_buffer() {
        let seed = random_seed(0, 0);
        let input = expand(seed[2], &seed[4..]);
        assert_eq!(input.len(), 128 * 1024);
        // Deterministic, and the fuzzer's bytes are in it, in order.
        assert_eq!(input, expand(seed[2], &seed[4..]));
        let mut text = b"mixed into the noise".iter().peekable();
        for b in &input {
            text.next_if_eq(&b);
        }
        assert!(text.peek().is_none(), "the input bytes are not all there");
        // Another input gives other noise.
        assert_ne!(input[..64], expand(4, b"\xff\xffother")[..64]);
        // The length is the fuzzer's choice, from one byte up.
        assert_eq!(expand(4, &[]).len(), 2);
        assert_eq!(expand(4, &[9, 0]).len(), 20);
        assert_eq!(expand(4, &[0, 0x80, b'x']).len(), 65_538);
        assert_eq!(expand(4, &[0xff; 3000]).len(), 128 * 1024);

        for level in [Level::FAST, Level::DEFAULT, Level::BEST] {
            let packed = fsfast_deflate::deflate(&input, level);
            // The data does not compress: every block is a stored block.
            let blocks = stored_blocks(&packed);
            assert_eq!(blocks.iter().sum::<usize>(), input.len());
            // Stored data longer than one stored block, and longer than the
            // encoder's buffer of 64 KiB, which therefore slid (it is the
            // only way more input gets in) over data without matches.
            assert!(input.len() > 65_535 + 65_536);
            // Blocks that are not the last one were closed by the token
            // count: nothing else ends a block here (one call, no flush),
            // and each holds 32 768 tokens, almost all of them literals (a
            // few three-byte repetitions occur by chance in 128 KiB, so a
            // block can be a little longer than 32 768 bytes).
            let (_, full) = blocks.split_last().expect("blocks");
            assert!(full.len() >= 3, "{blocks:?}");
            assert!(
                full.iter().all(|len| (32_768..33_100).contains(len)),
                "{blocks:?}"
            );
            // Not reached, by this mode or any other: one block of more
            // than 65 535 bytes written as two stored blocks. Such a block
            // has at most 32 768 tokens, so half of them are references,
            // and then the Huffman encodings are smaller than stored.
            assert!(blocks.iter().all(|&len| len < 65_535));
        }
        // And the target itself runs on it (the replay test does the same
        // from the corpus file).
        for (level, container) in [(0, 0), (5, 0), (8, 2)] {
            deflate_roundtrip(&random_seed(level, container));
        }
    }
}
