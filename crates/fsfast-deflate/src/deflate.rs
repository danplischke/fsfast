//! The DEFLATE encoder (RFC 1951).

use crate::error::{Error, Result};
use crate::inflate::{DIST_EXTRA, LEN_EXTRA, WINDOW_SIZE};
use crate::util::{at, bump, set};

const WMASK: usize = WINDOW_SIZE - 1;
/// The input buffer: the window and as much again of data to compress.
const BUFFER_SIZE: usize = 2 * WINDOW_SIZE;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// A match is searched only with this much input ahead (unless flushing),
/// so that the longest match is always possible.
const MIN_LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH + 1;
/// The distances the encoder uses stay below this (as in zlib): that much
/// is guaranteed to still be in the buffer after it slides.
const MAX_DIST: usize = WINDOW_SIZE - MIN_LOOKAHEAD;
const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
/// Positions are found through a hash of this many bytes.
const MIN_HASH: usize = 4;
/// The buffer is followed by this many bytes that are never data, so that
/// eight bytes can be read at any position of the buffer.
const BUFFER_PAD: usize = 8;
const BUFFER_LEN: usize = BUFFER_SIZE + BUFFER_PAD;
const BUFFER_MASK: usize = BUFFER_SIZE - 1;
/// A block is closed after this many literals and references. With the
/// rule that a block also ends before the buffer slides, every block that
/// is not ended by a flush covers at least `MAX_DIST` input bytes.
const BLOCK_TOKENS: usize = 32 * 1024;
/// Level 1 looks at every position only for this many literals in a row;
/// after that it moves on by one position more per so many literals, up
/// to [`SKIP_MAX`]: data that does not compress is passed over quickly,
/// and the first match ends it.
const SKIP_SHIFT: u32 = 5;
const SKIP_MAX: usize = 32;
/// Level 1 takes a match of three bytes from at most this far back.
const NEAR: usize = 256;
/// The table of the hash of three bytes: only the last position of each,
/// for the matches of three bytes that the hash of four cannot find.
const HASH3_BITS: u32 = 13;
const HASH3_SIZE: usize = 1 << HASH3_BITS;
/// A match of the minimum length this far away costs more bits than the
/// three literals it replaces (zlib's TOO_FAR).
const TOO_FAR: usize = 4096;
/// The most data bytes of one stored block (LEN is 16 bits).
const STORED_MAX: usize = 65_535;

const CL_ORDER: [u8; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// How much effort the encoder spends: 1 (fastest) to 9 (smallest).
///
/// Levels 2 to 9 use the search parameters of zlib's levels of the same
/// number (but level 9 looks at 1024 candidates per position, not 4096):
/// 2 and 3 take the first acceptable match (greedy), 4 to 9 also try the
/// next position and keep the longer match (lazy). Level 1 is built for
/// speed: it looks at one earlier position per position, the last one
/// with the same four bytes (or, close by, the same three), and steps
/// over data in which it finds nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level(u8);

impl Level {
    /// Level 1.
    pub const FAST: Level = Level(1);
    /// Level 6, zlib's default.
    pub const DEFAULT: Level = Level(6);
    /// Level 9.
    pub const BEST: Level = Level(9);

    /// Level `n`; `None` unless `n` is 1 to 9.
    pub fn new(n: u8) -> Option<Level> {
        (1..=9).contains(&n).then_some(Level(n))
    }

    /// The number of the level.
    pub fn get(self) -> u8 {
        self.0
    }

    fn config(self) -> Config {
        let (good, lazy, nice, chain, greedy) = match self.0 {
            1 => (4, 4, 8, 4, true),
            2 => (4, 5, 16, 8, true),
            3 => (4, 6, 32, 32, true),
            4 => (4, 4, 16, 16, false),
            5 => (8, 16, 32, 32, false),
            6 => (8, 16, 128, 128, false),
            7 => (8, 32, 128, 256, false),
            8 => (32, 128, 258, 1024, false),
            // zlib looks at 4096 candidates here. Measured on 16 MiB of
            // source text: 4096 gives a ratio of 0.2492 at 17 MiB/s, 1024
            // gives 0.2494 at 31 MiB/s.
            _ => (32, 258, 258, 1024, false),
        };
        Config {
            good,
            lazy,
            nice,
            chain,
            greedy,
            fast: self.0 == 1,
        }
    }
}

impl Default for Level {
    fn default() -> Self {
        Level::DEFAULT
    }
}

#[derive(Debug, Clone, Copy)]
struct Config {
    /// With a match this long already, search a quarter of the chain.
    good: usize,
    /// Lazy: do not look for a better match after one this long. Greedy:
    /// do not enter the positions of a longer match into the hash table.
    lazy: usize,
    /// Stop searching at a match this long.
    nice: usize,
    /// The most candidates to look at per position.
    chain: usize,
    greedy: bool,
    /// Level 1: one candidate per position and no chains.
    fast: bool,
}

/// What [`Deflater::deflate`] does after compressing its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flush {
    /// Nothing: output appears when the encoder has a block's worth.
    None,
    /// Ends the current block, then writes an empty stored block (the bytes
    /// `00 00 FF FF` after padding to a byte boundary), so that a decoder
    /// can produce all input given so far from the output written so far.
    /// The window is kept: later data may refer to data before the flush.
    Sync,
    /// Ends the stream: the last block is marked final and padded to a
    /// byte boundary. No input is accepted afterwards.
    Finish,
}

/// Bits are appended at the low end of the stream (3.1.1).
#[derive(Debug, Default)]
struct BitWriter {
    buf: u64,
    cnt: u32,
}

impl BitWriter {
    /// Appends the low `n` (at most 32) bits of `value`, which has no bits
    /// above them.
    #[inline(always)]
    fn put(&mut self, value: u32, n: u32, out: &mut Vec<u8>) {
        self.buf |= u64::from(value) << self.cnt;
        self.cnt += n;
        if self.cnt >= 32 {
            out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.cnt -= 32;
        }
    }

    /// Pads with zero bits to a byte boundary and writes everything out.
    fn align(&mut self, out: &mut Vec<u8>) {
        let bytes = self.cnt.div_ceil(8) as usize;
        out.extend_from_slice(self.buf.to_le_bytes().get(..bytes).unwrap_or_default());
        self.buf = 0;
        self.cnt = 0;
    }
}

/// Symbol (minus 257), number of extra bits and their value for a match
/// length minus 3 (0..=255); the table of 3.2.5 in closed form.
#[inline(always)]
fn length_code(l: u32) -> (usize, u32, u32) {
    if l < 8 {
        (l as usize, 0, 0)
    } else if l == 255 {
        (28, 0, 0)
    } else {
        // Each power of two of lengths is split into four symbols.
        let top = 31 - l.leading_zeros();
        let extra = top - 2;
        (
            (4 * (top - 1) + ((l >> extra) & 3)) as usize,
            extra,
            l & ((1 << extra) - 1),
        )
    }
}

/// Symbol, number of extra bits and their value for a distance minus 1
/// (0..=32767).
#[inline(always)]
fn distance_code(d: u32) -> (usize, u32, u32) {
    if d < 4 {
        (d as usize, 0, 0)
    } else {
        // Each power of two of distances is split into two symbols.
        let top = 31 - d.leading_zeros();
        let extra = top - 1;
        (
            (2 * top + ((d >> extra) & 1)) as usize,
            extra,
            d & ((1 << extra) - 1),
        )
    }
}

/// Code length of a literal/length symbol in the fixed code (3.2.6).
#[inline(always)]
fn fixed_length(sym: usize) -> u8 {
    match sym {
        0..=143 => 8,
        144..=255 => 9,
        256..=279 => 7,
        _ => 8,
    }
}

/// The most symbols of an alphabet.
const MAX_SYMBOLS: usize = 288;

/// The working arrays of [`build_lengths`]; every element is written
/// before it is read.
#[derive(Debug)]
struct Scratch {
    /// The symbols in use: (frequency, symbol), sorted.
    used: [(u32, u16); MAX_SYMBOLS],
    /// The nodes of the Huffman tree: leaves, then inner nodes.
    weight: [u64; 2 * MAX_SYMBOLS],
    parent: [u16; 2 * MAX_SYMBOLS],
    depth: [u16; 2 * MAX_SYMBOLS],
}

impl Scratch {
    fn new() -> Self {
        Self {
            used: [(0, 0); MAX_SYMBOLS],
            weight: [0; 2 * MAX_SYMBOLS],
            parent: [0; 2 * MAX_SYMBOLS],
            depth: [0; 2 * MAX_SYMBOLS],
        }
    }
}

/// Computes code lengths of at most `max_bits` for the symbols with a
/// non-zero frequency, into `lens` (same length as `freqs`, at most
/// [`MAX_SYMBOLS`]). The result is always a complete code of at least two
/// codes: a decoder may refuse anything else, so with fewer than two
/// symbols in use one or two unused symbols get a code as well.
///
/// The working arrays come from the caller and are not cleared: a flushed
/// packet of a few bytes pays for three of these, and clearing 9 KiB each
/// time was a quarter of its cost.
fn build_lengths(freqs: &[u32], max_bits: usize, lens: &mut [u8], scratch: &mut Scratch) {
    lens.fill(0);
    let Scratch {
        used,
        weight,
        parent,
        depth,
    } = scratch;
    let mut n = 0;
    for (&f, s) in freqs.iter().zip(0u16..) {
        if f != 0 {
            set(used, n, (f, s));
            n += 1;
        }
    }
    if n < 2 {
        let present = (n == 1).then(|| at(used, 0).1);
        for s in 0u16..2 {
            if n < 2 && present != Some(s) {
                set(used, n, (1, s));
                n += 1;
            }
        }
    }
    let Some(used) = used.get_mut(..n) else {
        return;
    };
    used.sort_unstable();

    // Huffman's algorithm with two queues: the leaves in order of weight
    // and the inner nodes, which are created in order of weight.
    let nodes = 2 * n - 1;
    for (w, &(f, _)) in weight.iter_mut().zip(used.iter()) {
        *w = u64::from(f);
    }
    let (mut leaf, mut inner) = (0usize, n);
    for node in n..nodes {
        let mut sum = 0u64;
        for _ in 0..2 {
            let take_leaf = leaf < n && (inner >= node || at(weight, leaf) <= at(weight, inner));
            let child = if take_leaf {
                leaf += 1;
                leaf - 1
            } else {
                inner += 1;
                inner - 1
            };
            sum += at(weight, child);
            set(parent, child, node as u16);
        }
        set(weight, node, sum);
    }
    // Depths, from the root (the last node) down; a parent has a higher
    // index than its children. Count the leaves of each depth, putting the
    // ones that are too deep at the maximum for now.
    set(depth, nodes - 1, 0);
    let mut count = [0u32; 16];
    for node in (0..nodes - 1).rev() {
        let d = at(depth, usize::from(at(parent, node))) + 1;
        set(depth, node, d);
        if node < n {
            bump(&mut count, usize::from(d).min(max_bits));
        }
    }
    // Restore the Kraft sum to exactly one: each round removes one unit of
    // 2^-max_bits by turning one code of the maximum length and one shorter
    // code into two codes one bit longer than the shorter one.
    let mut total: u64 = (1..=max_bits)
        .map(|l| u64::from(at(&count, l)) << (max_bits - l))
        .sum();
    while total > 1u64 << max_bits {
        if let Some(c) = count.get_mut(max_bits) {
            *c = c.saturating_sub(1);
        }
        for l in (1..max_bits).rev() {
            if at(&count, l) > 0 {
                let (here, longer) = (at(&count, l), at(&count, l + 1));
                set(&mut count, l, here - 1);
                set(&mut count, l + 1, longer + 2);
                break;
            }
        }
        total -= 1;
    }
    // The rarest symbols get the longest codes.
    let mut symbols = used.iter().map(|&(_, s)| usize::from(s));
    for l in (1..=max_bits).rev() {
        for _ in 0..at(&count, l) {
            if let Some(s) = symbols.next() {
                set(lens, s, l as u8);
            }
        }
    }
}

/// The canonical codes of 3.2.2 for these lengths, each already reversed
/// so that it can be written from its low bit.
fn build_codes(lens: &[u8], codes: &mut [u16]) {
    let mut count = [0u32; 16];
    for &l in lens {
        if l != 0 {
            bump(&mut count, usize::from(l));
        }
    }
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for len in 1..16 {
        code = (code + at(&count, len - 1)) << 1;
        set(&mut next, len, code);
    }
    for (&l, slot) in lens.iter().zip(codes.iter_mut()) {
        let len = usize::from(l);
        if len == 0 {
            *slot = 0;
            continue;
        }
        let code = at(&next, len);
        set(&mut next, len, code + 1);
        *slot = ((code as u16).reverse_bits()) >> (16 - len);
    }
}

/// The codes of a block as [`write_tokens`] uses them: one word per
/// literal, and per length the code with its extra bits.
struct Codes {
    /// Per literal: the code (already reversed) below its length at bit 16.
    lit: [u32; 256],
    /// Per length less 3: the code and the extra bits (at most 15 + 5
    /// bits) below their number at bit 24.
    len: [u32; 256],
    /// Per distance symbol: as `lit`.
    dist: [u32; 30],
    /// The end-of-block symbol: as `lit`.
    end: u32,
}

/// A code and its length in one word: the code in the low 16 bits (already
/// reversed), the length above.
#[inline(always)]
fn pack(codes: &[u16], lens: &[u8], sym: usize) -> u32 {
    u32::from(at(codes, sym)) | (u32::from(at(lens, sym)) << 16)
}

impl Codes {
    /// The canonical codes of 3.2.2 for these lengths.
    fn new(lit_lens: &[u8], dist_lens: &[u8]) -> Self {
        let mut lit_codes = [0u16; MAX_SYMBOLS];
        let mut dist_codes = [0u16; 30];
        build_codes(lit_lens, &mut lit_codes);
        build_codes(dist_lens, &mut dist_codes);
        let mut codes = Codes {
            lit: [0; 256],
            len: [0; 256],
            dist: [0; 30],
            end: pack(&lit_codes, lit_lens, 256),
        };
        for (sym, slot) in codes.lit.iter_mut().enumerate() {
            *slot = pack(&lit_codes, lit_lens, sym);
        }
        for (l, slot) in (0u32..).zip(codes.len.iter_mut()) {
            let (sym, extra, value) = length_code(l);
            let code = pack(&lit_codes, lit_lens, 257 + sym);
            let code_len = code >> 16;
            *slot = (code & 0xffff) | (value << code_len) | ((code_len + extra) << 24);
        }
        for (sym, slot) in codes.dist.iter_mut().enumerate() {
            *slot = pack(&dist_codes, dist_lens, sym);
        }
        codes
    }
}

/// The codes of the fixed Huffman block type (3.2.6).
static FIXED_CODES: std::sync::LazyLock<Codes> = std::sync::LazyLock::new(|| {
    let lens: [u8; 288] = std::array::from_fn(fixed_length);
    Codes::new(&lens, &[5u8; 30])
});

/// A streaming DEFLATE encoder: LZ77 matching through a hash of four bytes
/// (with chains, from level 2) in a 32 KiB window, and for each block
/// whichever of the three block types is smallest (dynamic Huffman codes,
/// fixed codes, stored).
///
/// Because a stored block is always a candidate, data that does not
/// compress costs its own size plus 5 bytes per block, and a block that is
/// not ended by a flush covers at least 32 506 bytes of input.
#[derive(Debug)]
pub struct Deflater {
    config: Config,
    /// Input: `[.. pos)` is compressed (the window), `[pos .. end)` waits.
    /// The arrays have fixed sizes that are powers of two (the buffer plus
    /// padding), so that masked positions index them without a check.
    buf: Box<[u8; BUFFER_LEN]>,
    /// Most recent position of each hash of four bytes; 0 means none.
    head: Box<[u16; HASH_SIZE]>,
    /// For each window position, the previous position with the same hash.
    prev: Box<[u16; WINDOW_SIZE]>,
    /// Most recent position of each hash of three bytes; 0 means none.
    head3: Box<[u16; HASH3_SIZE]>,
    /// Where the input of the open block starts.
    block_start: usize,
    pos: usize,
    end: usize,
    /// Positions from here to `pos` are not in the hash table yet, because
    /// fewer than four bytes were there when they were passed.
    unhashed: usize,
    /// Lazy matching: a match (length, distance) found at `pos - 1`, whose
    /// first byte has not been emitted yet.
    pending: Option<(usize, usize)>,
    /// The references of the open block, each with the number of literals
    /// before it: `literals << 32 | length << 16 | distance`. The literals
    /// themselves stay in `buf`.
    seqs: Vec<u64>,
    /// Where the literals after the last reference start.
    lit_start: usize,
    /// How many bytes of the open block are covered by references.
    matched: usize,
    lit_freq: [u32; 286],
    dist_freq: [u32; 30],
    /// What a match of three bytes has to beat: see [`Costs`].
    costs: Costs,
    scratch: Scratch,
    bits: BitWriter,
    finished: bool,
}

/// The price in bits of the symbols that decide whether a match of three
/// bytes is worth taking, from the codes of the block before: where
/// literals are cheap (a log of digits) three of them cost less than a
/// length and a distance from far back, where they are dear (binary
/// numbers) the match wins from any distance. zlib's fixed rule (no match
/// of three bytes from more than 4096 back) is wrong for both.
#[derive(Debug, Clone)]
struct Costs {
    literal: [u8; 256],
    /// The length symbol of three bytes.
    length3: u8,
    /// Each distance symbol with its extra bits.
    distance: [u8; 30],
}

/// A match of three bytes from this near is always taken: the block
/// before may have been data of another kind, and in records of numbers
/// such matches come one after the other and become cheap by being used.
const ALWAYS_NEAR: usize = 64;
/// The assumed price of a symbol that the block before did not use.
const UNUSED_COST: u8 = 13;

impl Default for Costs {
    /// Before the first block: literals of 6 bits, as in text, and
    /// distances of 5 bits plus their extra bits.
    fn default() -> Self {
        Self {
            literal: [6; 256],
            length3: 5,
            distance: std::array::from_fn(|sym| 5 + at(&DIST_EXTRA, sym)),
        }
    }
}

impl Costs {
    fn set(&mut self, lit_lens: &[u8; 286], dist_lens: &[u8; 30]) {
        let price = |len: u8| if len == 0 { UNUSED_COST } else { len };
        for (cost, &len) in self.literal.iter_mut().zip(lit_lens) {
            *cost = price(len);
        }
        self.length3 = price(at(lit_lens, 257));
        for ((cost, &len), &extra) in self.distance.iter_mut().zip(dist_lens).zip(&DIST_EXTRA) {
            *cost = price(len) + extra;
        }
    }

    /// True if a reference of three bytes from `dist` back is cheaper
    /// than the three literals in the low bytes of `word`.
    #[inline(always)]
    fn short_match_pays(&self, word: u32, dist: usize) -> bool {
        let [a, b, c, _] = word.to_le_bytes();
        let literals = u32::from(at(&self.literal, usize::from(a)))
            + u32::from(at(&self.literal, usize::from(b)))
            + u32::from(at(&self.literal, usize::from(c)));
        let reference = u32::from(self.length3)
            + u32::from(at(&self.distance, distance_code(dist as u32 - 1).0));
        dist <= ALWAYS_NEAR || reference < literals
    }
}

impl Default for Deflater {
    fn default() -> Self {
        Self::new(Level::DEFAULT)
    }
}

/// A zeroed array on the heap (from zeroed pages, without a copy from the
/// stack).
fn zeroed<T: Copy + Default, const N: usize>() -> Box<[T; N]> {
    vec![T::default(); N]
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| Box::new([T::default(); N]))
}

#[inline(always)]
fn read4(buf: &[u8; BUFFER_LEN], p: usize) -> u32 {
    buf.get(p & BUFFER_MASK..)
        .and_then(|s| s.first_chunk::<4>())
        .map_or(0, |c| u32::from_le_bytes(*c))
}

#[inline(always)]
fn read8(buf: &[u8; BUFFER_LEN], p: usize) -> u64 {
    buf.get(p & BUFFER_MASK..)
        .and_then(|s| s.first_chunk::<8>())
        .map_or(0, |c| u64::from_le_bytes(*c))
}

/// The hash of the low three bytes.
#[inline(always)]
fn hash3(word: u32) -> usize {
    ((word << 8).wrapping_mul(0x9e37_79b1) >> (32 - HASH3_BITS)) as usize
}

/// The hash of four bytes.
#[inline(always)]
fn hash4(word: u32) -> usize {
    (word.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
}

/// How many bytes at `a` and at `b < a` agree, up to `max`. Compares eight
/// bytes at a time; what it reads past `a + max` (at most 7 bytes, inside
/// the buffer's padding at worst) does not count.
#[inline(always)]
fn match_len(buf: &[u8; BUFFER_LEN], a: usize, b: usize, max: usize) -> usize {
    let mut n = 0;
    while n < max {
        let diff = read8(buf, a + n) ^ read8(buf, b + n);
        if diff != 0 {
            return (n + (diff.trailing_zeros() >> 3) as usize).min(max);
        }
        n += 8;
    }
    max
}

/// The longest match for the data at `pos` (of the data up to `end`) among
/// the candidates of the hash chain starting at `candidate`, if it is
/// longer than `beat`.
#[inline(always)]
fn longest_match(
    buf: &[u8; BUFFER_LEN],
    prev: &[u16; WINDOW_SIZE],
    config: &Config,
    (pos, end): (usize, usize),
    mut candidate: usize,
    beat: usize,
) -> (usize, usize) {
    let max_len = MAX_MATCH.min(end - pos);
    let mut best = beat.max(MIN_MATCH - 1);
    if best >= max_len {
        return (0, 0);
    }
    let nice = config.nice.min(max_len);
    let mut chain = if beat >= config.good {
        (config.chain >> 2).max(1)
    } else {
        config.chain
    };
    let limit = pos.saturating_sub(MAX_DIST);
    let mut best_dist = 0;
    // A longer match must agree in the four bytes that end where the
    // best one so far ends (the three bytes of the shortest match, as
    // long as there is none): one comparison rejects most candidates.
    let mut offset = best.saturating_sub(3);
    let mut mask = if best < 3 { 0x00ff_ffff } else { u32::MAX };
    let mut want = read4(buf, pos + offset) & mask;
    while candidate > limit {
        if read4(buf, candidate + offset) & mask == want {
            let len = match_len(buf, pos, candidate, max_len);
            if len > best {
                best = len;
                best_dist = pos - candidate;
                if len >= nice {
                    break;
                }
                offset = best - 3;
                mask = u32::MAX;
                want = read4(buf, pos + offset);
            }
        }
        chain -= 1;
        let next = usize::from(at(prev, candidate & WMASK));
        if chain == 0 || next >= candidate {
            break;
        }
        candidate = next;
    }
    if best_dist == 0 {
        (0, 0)
    } else {
        (best, best_dist)
    }
}

impl Deflater {
    /// An encoder at the start of a stream.
    pub fn new(level: Level) -> Self {
        Self {
            config: level.config(),
            buf: zeroed(),
            head: zeroed(),
            prev: zeroed(),
            head3: zeroed(),
            block_start: 0,
            pos: 0,
            end: 0,
            unhashed: 0,
            pending: None,
            seqs: Vec::with_capacity(BLOCK_TOKENS),
            lit_start: 0,
            matched: 0,
            lit_freq: [0; 286],
            dist_freq: [0; 30],
            costs: Costs::default(),
            scratch: Scratch::new(),
            bits: BitWriter::default(),
            finished: false,
        }
    }

    /// Returns to the start of a new stream, keeping the allocations.
    pub fn reset(&mut self) {
        self.head.fill(0);
        self.prev.fill(0);
        self.head3.fill(0);
        self.block_start = 0;
        self.pos = 0;
        self.end = 0;
        self.unhashed = 0;
        self.pending = None;
        self.seqs.clear();
        self.lit_start = 0;
        self.matched = 0;
        self.lit_freq.fill(0);
        self.dist_freq.fill(0);
        self.costs = Costs::default();
        self.bits = BitWriter::default();
        self.finished = false;
    }

    /// True after [`Flush::Finish`].
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Compresses all of `input`, appending the output that is ready to
    /// `out`, then does what `flush` says.
    ///
    /// After [`Flush::Finish`] the stream is complete; a further call with
    /// input is [`Error::Finished`] and writes nothing.
    pub fn deflate(&mut self, mut input: &[u8], out: &mut Vec<u8>, flush: Flush) -> Result<()> {
        if self.finished {
            return if input.is_empty() && flush == Flush::Finish {
                Ok(())
            } else {
                Err(Error::Finished)
            };
        }
        loop {
            if self.end == BUFFER_SIZE {
                self.slide(out);
            }
            let n = input.len().min(BUFFER_SIZE - self.end);
            let (now, later) = input.split_at_checked(n).unwrap_or((input, &[]));
            if let Some(dst) = self.buf.get_mut(self.end..self.end + n) {
                dst.copy_from_slice(now);
            }
            self.end += n;
            input = later;
            // With more input to come, stop where a longest match could
            // run into data that is not here yet.
            let to_end = input.is_empty() && flush != Flush::None;
            self.hash_tail();
            if self.config.fast {
                self.tokenize_fast(out, to_end);
            } else {
                self.tokenize(out, to_end);
            }
            if input.is_empty() {
                break;
            }
        }
        match flush {
            Flush::None => {}
            Flush::Sync => {
                if self.pos > self.block_start {
                    self.write_block(out, false);
                }
                // The empty stored block: header 000, padding, LEN = 0,
                // NLEN = 0xFFFF.
                self.bits.put(0, 3, out);
                self.bits.align(out);
                out.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]);
            }
            Flush::Finish => {
                self.write_block(out, true);
                self.bits.align(out);
                self.finished = true;
            }
        }
        Ok(())
    }

    /// Makes room in the full buffer by dropping its older half. Called
    /// only when less than `MIN_LOOKAHEAD` bytes wait, so `pos` is in the
    /// upper half and what remains before it is at least `MAX_DIST` bytes.
    fn slide(&mut self, out: &mut Vec<u8>) {
        if self.block_start < WINDOW_SIZE {
            // The block's input is about to leave the buffer, and its
            // literals and a stored block need it.
            self.write_block(out, false);
        }
        self.buf.copy_within(WINDOW_SIZE..BUFFER_SIZE, 0);
        self.pos -= WINDOW_SIZE;
        self.end -= WINDOW_SIZE;
        self.block_start -= WINDOW_SIZE;
        self.lit_start -= WINDOW_SIZE;
        self.unhashed = self.unhashed.saturating_sub(WINDOW_SIZE);
        // Positions that left the buffer become 0, "none".
        // (One loop per table: a chained iterator is not vectorised.)
        for p in self.head.iter_mut() {
            *p = p.saturating_sub(WINDOW_SIZE as u16);
        }
        for p in self.head3.iter_mut() {
            *p = p.saturating_sub(WINDOW_SIZE as u16);
        }
        if !self.config.fast {
            for p in self.prev.iter_mut() {
                *p = p.saturating_sub(WINDOW_SIZE as u16);
            }
        }
    }

    /// Enters position `p` (with four bytes available) into the hash
    /// tables.
    #[inline(always)]
    fn insert(&mut self, p: usize) {
        let word = read4(&self.buf, p);
        let hash = hash4(word);
        let previous = at(&*self.head, hash);
        set(&mut *self.prev, p & WMASK, previous);
        set(&mut *self.head, hash, p as u16);
        set(&mut *self.head3, hash3(word), p as u16);
    }

    /// Enters the positions that an earlier call passed without four
    /// bytes to hash, now that more data is there. They are the last
    /// positions before `pos`, so the chains stay in order.
    fn hash_tail(&mut self) {
        let to = self.pos.min(self.end.saturating_sub(MIN_HASH - 1));
        if self.config.fast {
            for p in self.unhashed..to {
                let hash = hash4(read4(&self.buf, p));
                set(&mut *self.head, hash, p as u16);
            }
        } else {
            for p in self.unhashed..to {
                self.insert(p);
            }
        }
        self.unhashed = self.unhashed.max(to);
    }

    /// The literals and references of the open block, were it to end at
    /// `pos`.
    #[inline(always)]
    fn tokens(&self, pos: usize) -> usize {
        pos - self.block_start - self.matched + self.seqs.len()
    }

    /// Turns the waiting input into literals and references. Unless
    /// `to_end`, stops `MIN_LOOKAHEAD` bytes before the end of the data.
    fn tokenize(&mut self, out: &mut Vec<u8>, to_end: bool) {
        let end = self.end;
        let config = self.config;
        // Positions before `stop` are looked at; positions before
        // `hash_stop` have the four bytes that the tables need.
        let stop = if to_end {
            end
        } else {
            end.saturating_sub(MIN_LOOKAHEAD - 1)
        };
        let hash_stop = end.saturating_sub(MIN_HASH - 1);
        while self.pos < stop {
            // The loop keeps its state in locals: through `self` every
            // step would wait for the store of the step before.
            let mut pos = self.pos;
            // A length of 0: no match waits.
            let (mut pending_len, mut pending_dist) = self.pending.unwrap_or((0, 0));
            let mut lit_start = self.lit_start;
            let mut matched = self.matched;
            // Where the block is full if no reference follows: a literal
            // is a byte, and a reference moves the place by its length
            // less the one token it is.
            let mut full = pos + BLOCK_TOKENS.saturating_sub(self.tokens(pos));
            let mut bound = stop.min(full);
            let buf = &*self.buf;
            let head = &mut *self.head;
            let head3 = &mut *self.head3;
            let prev = &mut *self.prev;
            let lit_freq = &mut self.lit_freq;
            let costs = &self.costs;
            while pos < bound {
                let (mut len, mut dist) = (0, 0);
                if pos < hash_stop {
                    let word = read4(buf, pos);
                    let hash = hash4(word);
                    let candidate = usize::from(at(head, hash));
                    set(prev, pos & WMASK, candidate as u16);
                    set(head, hash, pos as u16);
                    let hash = hash3(word);
                    let candidate3 = usize::from(at(head3, hash));
                    set(head3, hash, pos as u16);
                    if config.greedy || pending_len < config.lazy {
                        if candidate != 0 {
                            (len, dist) = longest_match(
                                buf,
                                prev,
                                &config,
                                (pos, end),
                                candidate,
                                pending_len,
                            );
                            if len == MIN_MATCH && !costs.short_match_pays(word, dist) {
                                len = 0;
                            }
                        }
                        if len == 0 && pending_len < MIN_MATCH {
                            // Three bytes that the hash of four did not
                            // find?
                            let near = pos.wrapping_sub(candidate3);
                            if (near.wrapping_sub(1) < TOO_FAR)
                                && (read4(buf, candidate3) ^ word) & 0x00ff_ffff == 0
                                && costs.short_match_pays(word, near)
                            {
                                (len, dist) = (MIN_MATCH, near);
                            }
                        }
                    }
                }
                // The reference to record now: where it starts, how long.
                let (start, taken, taken_dist);
                if pending_len != 0 {
                    if len > pending_len {
                        // The match here is better: the byte before it
                        // becomes a literal and this match waits in turn.
                        bump(lit_freq, usize::from(at(buf, pos - 1)));
                        (pending_len, pending_dist) = (len, dist);
                        pos += 1;
                        continue;
                    }
                    (start, taken, taken_dist) = (pos - 1, pending_len, pending_dist);
                    pending_len = 0;
                } else if len >= MIN_MATCH {
                    if !config.greedy {
                        (pending_len, pending_dist) = (len, dist);
                        pos += 1;
                        continue;
                    }
                    (start, taken, taken_dist) = (pos, len, dist);
                } else {
                    bump(lit_freq, usize::from(at(buf, pos)));
                    pos += 1;
                    continue;
                }
                self.seqs.push(
                    (((start - lit_start) as u64) << 32)
                        | ((taken as u64) << 16)
                        | taken_dist as u64,
                );
                bump(lit_freq, 257 + length_code((taken - MIN_MATCH) as u32).0);
                bump(&mut self.dist_freq, distance_code(taken_dist as u32 - 1).0);
                let next = start + taken;
                // The positions of the reference go into the tables (not
                // the table of three bytes: only positions that were
                // searched from are worth its while); a greedy level
                // leaves out long references, as zlib does.
                if !config.greedy || taken <= config.lazy {
                    for p in pos + 1..next.min(hash_stop) {
                        let word = read4(buf, p);
                        let hash = hash4(word);
                        set(prev, p & WMASK, at(head, hash));
                        set(head, hash, p as u16);
                        set(head3, hash3(word), p as u16);
                    }
                }
                pos = next;
                lit_start = next;
                matched += taken;
                full += taken - 1;
                bound = stop.min(full);
            }
            self.pos = pos;
            self.pending = (pending_len != 0).then_some((pending_len, pending_dist));
            self.lit_start = lit_start;
            self.matched = matched;
            // (Not at the end of flushed data: the flush writes the block.)
            if pos >= full && !(to_end && pos >= end) {
                self.write_block(out, false);
            }
        }
        if to_end {
            self.unhashed = self.unhashed.max(hash_stop);
        } else {
            self.unhashed = self.pos;
        }
    }

    /// [`Deflater::tokenize`] for level 1: one candidate per position
    /// (the last position with the same hash of four bytes), the first
    /// match is taken, and stretches without matches are stepped over.
    fn tokenize_fast(&mut self, out: &mut Vec<u8>, to_end: bool) {
        let end = self.end;
        // Positions before `stop` are looked at.
        let stop = if to_end {
            end.saturating_sub(MIN_HASH - 1)
        } else {
            end.saturating_sub(MIN_LOOKAHEAD - 1)
        };
        while self.pos < stop {
            // The loop keeps its state in locals: through `self` every
            // step would wait for the store of the step before.
            let mut pos = self.pos;
            let mut lit_start = self.lit_start;
            let mut matched = self.matched;
            // Where the block is full if no reference follows: a literal
            // is a byte, and a reference moves the place by its length
            // less the one token it is.
            let mut full = pos + BLOCK_TOKENS.saturating_sub(self.tokens(pos));
            let mut bound = stop.min(full);
            let buf = &*self.buf;
            let head = &mut *self.head;
            let head3 = &mut *self.head3;
            let lit_freq = &mut self.lit_freq;
            while pos < bound {
                let word = read4(buf, pos);
                let hash = hash4(word);
                let mut candidate = usize::from(at(head, hash));
                set(head, hash, pos as u16);
                let mut dist = pos.wrapping_sub(candidate);
                // One test for "is a position" (0 is none, and at position
                // 0 itself the distance is 0) and "in the window", and no
                // short circuit: one branch per position.
                if !((dist.wrapping_sub(1) < MAX_DIST) & (read4(buf, candidate) == word)) {
                    // Three bytes, from near by?
                    let hash = hash3(word);
                    candidate = usize::from(at(head3, hash));
                    set(head3, hash, pos as u16);
                    dist = pos.wrapping_sub(candidate);
                    if !((dist.wrapping_sub(1) < NEAR)
                        & ((read4(buf, candidate) ^ word) & 0x00ff_ffff == 0))
                    {
                        let step = 1 + ((pos - lit_start) >> SKIP_SHIFT).min(SKIP_MAX - 1);
                        let next = (pos + step).min(bound);
                        count_literals(lit_freq, buf.get(pos..next).unwrap_or_default());
                        pos = next;
                        continue;
                    }
                }
                let len = match_len(buf, pos, candidate, MAX_MATCH.min(end - pos));
                self.seqs
                    .push((((pos - lit_start) as u64) << 32) | ((len as u64) << 16) | dist as u64);
                bump(lit_freq, 257 + length_code((len - MIN_MATCH) as u32).0);
                bump(&mut self.dist_freq, distance_code(dist as u32 - 1).0);
                matched += len;
                let next = pos + len;
                // The second and the last position of the match go into
                // the table as well: two stores that find later matches
                // (measured: 5 % smaller output on text for 2 % of time;
                // every position would cost 15 % for 3 % more).
                if next <= stop {
                    set(head, hash4(read4(buf, pos + 1)), (pos + 1) as u16);
                    set(head, hash4(read4(buf, next - 1)), (next - 1) as u16);
                }
                pos = next;
                lit_start = next;
                full += len - 1;
                bound = stop.min(full);
            }
            self.pos = pos;
            self.lit_start = lit_start;
            self.matched = matched;
            // (Not at the end of flushed data: the flush writes the block.)
            if pos >= full && !(to_end && pos >= stop) {
                self.write_block(out, false);
            }
        }
        if to_end {
            // The last bytes of flushed data: literals.
            count_literals(
                &mut self.lit_freq,
                self.buf.get(self.pos.min(end)..end).unwrap_or_default(),
            );
            self.pos = end;
            self.unhashed = self.unhashed.max(end.saturating_sub(MIN_HASH - 1));
        } else {
            self.unhashed = self.pos;
        }
    }

    /// Writes the open block in its smallest encoding and starts the next.
    fn write_block(&mut self, out: &mut Vec<u8>, last: bool) {
        // A pending lazy match belongs to the next block: its first byte
        // has no token yet.
        let block_end = self.pos - usize::from(self.pending.is_some());
        let stored_len = block_end - self.block_start;

        bump(&mut self.lit_freq, 256);
        let mut lit_lens = [0u8; 286];
        let mut dist_lens = [0u8; 30];
        build_lengths(&self.lit_freq, 15, &mut lit_lens, &mut self.scratch);
        build_lengths(&self.dist_freq, 15, &mut dist_lens, &mut self.scratch);
        let hlit = lit_lens
            .iter()
            .rposition(|&l| l != 0)
            .map_or(257, |i| (i + 1).max(257));
        let hdist = dist_lens.iter().rposition(|&l| l != 0).map_or(1, |i| i + 1);

        // The code lengths, run-length encoded with the symbols 16 to 18
        // (3.2.7); the run may cross from one alphabet into the other.
        let mut cl_symbols = ClSymbols::default();
        let mut cl_freq = [0u32; 19];
        let all = lit_lens
            .iter()
            .take(hlit)
            .chain(dist_lens.iter().take(hdist))
            .copied();
        let mut run: Option<(u8, usize)> = None;
        for l in all.map(Some).chain(std::iter::once(None)) {
            match (run, l) {
                (Some((value, n)), Some(l)) if l == value => run = Some((value, n + 1)),
                _ => {
                    if let Some((value, n)) = run {
                        encode_run(value, n, &mut cl_symbols, &mut cl_freq);
                    }
                    run = l.map(|l| (l, 1));
                }
            }
        }
        let mut cl_lens = [0u8; 19];
        build_lengths(&cl_freq, 7, &mut cl_lens, &mut self.scratch);
        let hclen = CL_ORDER
            .iter()
            .rposition(|&s| at(&cl_lens, usize::from(s)) != 0)
            .map_or(4, |i| (i + 1).max(4));

        // The size of the block in each encoding, in bits.
        let mut extra_bits = 0u64;
        let mut fixed_bits = 3u64;
        let mut dynamic_bits = 3 + 14 + 3 * hclen as u64;
        for (sym, (&f, &l)) in self.lit_freq.iter().zip(&lit_lens).enumerate() {
            let f = u64::from(f);
            dynamic_bits += f * u64::from(l);
            fixed_bits += f * u64::from(fixed_length(sym));
            if sym > 256 {
                extra_bits += f * u64::from(at(&LEN_EXTRA, sym - 257));
            }
        }
        for (sym, (&f, &l)) in self.dist_freq.iter().zip(&dist_lens).enumerate() {
            let f = u64::from(f);
            dynamic_bits += f * u64::from(l);
            fixed_bits += f * 5;
            extra_bits += f * u64::from(at(&DIST_EXTRA, sym));
        }
        for (sym, (&f, &l)) in cl_freq.iter().zip(&cl_lens).enumerate() {
            let extra = match sym {
                16 => 2,
                17 => 3,
                18 => 7,
                _ => 0,
            };
            dynamic_bits += u64::from(f) * (u64::from(l) + extra);
        }
        dynamic_bits += extra_bits;
        fixed_bits += extra_bits;
        // Stored: per block of up to 65535 bytes the header, padding to a
        // byte boundary and four bytes of LEN and NLEN.
        let first_pad = u64::from((8 - (self.bits.cnt + 3) % 8) % 8);
        let stored_blocks = stored_len.div_ceil(STORED_MAX).max(1) as u64;
        let stored_bits =
            3 + first_pad + (stored_blocks - 1) * 8 + stored_blocks * 32 + 8 * stored_len as u64;

        let data = self
            .buf
            .get(self.block_start..block_end)
            .unwrap_or_default();
        if stored_bits <= fixed_bits && stored_bits <= dynamic_bits {
            write_stored(&mut self.bits, out, data, last);
        } else if fixed_bits <= dynamic_bits {
            self.bits.put(u32::from(last) | 0b010, 3, out);
            write_tokens(
                &mut self.bits,
                out,
                (data, &self.seqs),
                &FIXED_CODES,
                fixed_bits,
            );
        } else {
            self.bits.put(u32::from(last) | 0b100, 3, out);
            self.bits.put((hlit - 257) as u32, 5, out);
            self.bits.put((hdist - 1) as u32, 5, out);
            self.bits.put((hclen - 4) as u32, 4, out);
            for &s in CL_ORDER.iter().take(hclen) {
                self.bits
                    .put(u32::from(at(&cl_lens, usize::from(s))), 3, out);
            }
            let mut cl_codes = [0u16; 19];
            build_codes(&cl_lens, &mut cl_codes);
            for &(sym, extra) in cl_symbols.as_slice() {
                let s = usize::from(sym);
                self.bits
                    .put(u32::from(at(&cl_codes, s)), u32::from(at(&cl_lens, s)), out);
                match sym {
                    16 => self.bits.put(u32::from(extra), 2, out),
                    17 => self.bits.put(u32::from(extra), 3, out),
                    18 => self.bits.put(u32::from(extra), 7, out),
                    _ => {}
                }
            }
            write_tokens(
                &mut self.bits,
                out,
                (data, &self.seqs),
                &Codes::new(&lit_lens, &dist_lens),
                dynamic_bits,
            );
        }

        self.costs.set(&lit_lens, &dist_lens);
        self.seqs.clear();
        self.matched = 0;
        self.lit_freq.fill(0);
        self.dist_freq.fill(0);
        self.block_start = block_end;
        self.lit_start = block_end;
    }
}

/// Adds the bytes of a run of literals to the frequencies.
#[inline(always)]
fn count_literals(freq: &mut [u32; 286], literals: &[u8]) {
    for &b in literals {
        if let Some(f) = freq.get_mut(usize::from(b)) {
            *f += 1;
        }
    }
}

/// Writes `data` as stored blocks.
fn write_stored(bits: &mut BitWriter, out: &mut Vec<u8>, data: &[u8], last: bool) {
    let mut chunks = data.chunks(STORED_MAX).peekable();
    if chunks.peek().is_none() {
        bits.put(u32::from(last), 3, out);
        bits.align(out);
        out.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]);
    }
    while let Some(chunk) = chunks.next() {
        let final_chunk = last && chunks.peek().is_none();
        bits.put(u32::from(final_chunk), 3, out);
        bits.align(out);
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
}

/// The code length symbols of a dynamic block's header with their extra
/// bits: at most one per code length.
struct ClSymbols {
    symbols: [(u8, u8); 286 + 30],
    len: usize,
}

impl Default for ClSymbols {
    fn default() -> Self {
        Self {
            symbols: [(0, 0); 286 + 30],
            len: 0,
        }
    }
}

impl ClSymbols {
    fn push(&mut self, symbol: (u8, u8)) {
        set(&mut self.symbols, self.len, symbol);
        self.len += 1;
    }

    fn as_slice(&self) -> &[(u8, u8)] {
        self.symbols.get(..self.len).unwrap_or_default()
    }
}

/// Appends the code length symbols for `n` code lengths of `value`.
fn encode_run(value: u8, mut n: usize, symbols: &mut ClSymbols, freq: &mut [u32; 19]) {
    let mut push = |sym: u8, extra: usize| {
        symbols.push((sym, extra as u8));
        bump(freq, usize::from(sym));
    };
    if value == 0 {
        while n >= 11 {
            let r = n.min(138);
            push(18, r - 11);
            n -= r;
        }
        if n >= 3 {
            push(17, n - 3);
            n = 0;
        }
    } else {
        // Symbol 16 copies the previous length, so the first stands alone.
        push(value, 0);
        n -= 1;
        while n >= 3 {
            let r = n.min(6);
            push(16, r - 3);
            n -= r;
        }
    }
    for _ in 0..n {
        push(value, 0);
    }
}

/// The writer of a block's symbols: bits collect in a 64-bit word that is
/// stored eight bytes at a time into a slice sized before the first symbol,
/// so that no symbol checks the capacity of a `Vec`.
struct Sink<'a> {
    out: &'a mut [u8],
    pos: usize,
    acc: u64,
    cnt: u32,
}

impl Sink<'_> {
    /// Adds `n` bits; with at most 7 bits left by [`Sink::flush`], up to
    /// 57 bits fit before the next one.
    #[inline(always)]
    fn add(&mut self, value: u64, n: u32) {
        self.acc |= value << (self.cnt & 63);
        self.cnt += n;
    }

    /// Adds a packed code.
    #[inline(always)]
    fn code(&mut self, packed: u32) {
        self.add(u64::from(packed & 0xffff), packed >> 16);
    }

    /// Stores the whole bytes collected so far.
    #[inline(always)]
    fn flush(&mut self) {
        if let Some(to) = self
            .out
            .get_mut(self.pos..)
            .and_then(|s| s.first_chunk_mut::<8>())
        {
            *to = self.acc.to_le_bytes();
        }
        self.pos += (self.cnt >> 3) as usize;
        self.acc >>= self.cnt & 56;
        self.cnt &= 7;
    }
}

/// Writes the literals and references of a block (`data` is its input,
/// `seqs` its references) and its end-of-block symbol with the given
/// codes. `total_bits` is the size of the block including its header.
fn write_tokens(
    bits: &mut BitWriter,
    out: &mut Vec<u8>,
    (data, seqs): (&[u8], &[u64]),
    codes: &Codes,
    total_bits: u64,
) {
    let start = out.len();
    // The block, the bits the writer still holds and the eight bytes a
    // store may touch.
    out.resize(start + (total_bits / 8) as usize + 16, 0);
    let mut sink = Sink {
        out: out.get_mut(start..).unwrap_or_default(),
        pos: 0,
        acc: bits.buf,
        cnt: bits.cnt,
    };
    sink.flush();

    let literals = |sink: &mut Sink<'_>, run: &[u8]| {
        // Three codes of at most 15 bits per store.
        let (threes, rest) = run.as_chunks::<3>();
        for &[a, b, c] in threes {
            sink.code(at(&codes.lit, usize::from(a)));
            sink.code(at(&codes.lit, usize::from(b)));
            sink.code(at(&codes.lit, usize::from(c)));
            sink.flush();
        }
        for &b in rest {
            sink.code(at(&codes.lit, usize::from(b)));
        }
        sink.flush();
    };
    let mut rest = data;
    for &seq in seqs {
        let run = (seq >> 32) as usize;
        let len = ((seq >> 16) & 0xffff) as usize;
        let distance = (seq & 0xffff) as u32;
        let (before, after) = rest.split_at_checked(run).unwrap_or((rest, &[]));
        literals(&mut sink, before);
        rest = after.get(len..).unwrap_or_default();
        // Length and distance with their extra bits: at most 20 + 28 bits.
        let code = at(&codes.len, len.wrapping_sub(MIN_MATCH) & 0xff);
        sink.add(u64::from(code & 0x00ff_ffff), code >> 24);
        let (sym, extra, value) = distance_code(distance.wrapping_sub(1));
        let code = at(&codes.dist, sym);
        let code_len = code >> 16;
        sink.add(
            u64::from((code & 0xffff) | (value << code_len)),
            code_len + extra,
        );
        sink.flush();
    }
    literals(&mut sink, rest);
    sink.code(codes.end);
    sink.flush();

    bits.buf = sink.acc;
    bits.cnt = sink.cnt;
    let end = start + sink.pos;
    out.truncate(end);
}

/// Compresses `input` as one complete DEFLATE stream.
pub fn deflate(input: &[u8], level: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2 + 16);
    let mut deflater = Deflater::new(level);
    // A new encoder is not finished, so this cannot fail.
    let _ = deflater.deflate(input, &mut out, Flush::Finish);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate::{DIST_BASE, LEN_BASE};

    // spec: RFC1951:3.2.5:8 RFC1951:3.2.5:9 RFC1951:3.2.5:10 RFC1951:3.2.5:12 RFC1951:3.2.5:13
    // RFC 1951, 3.2.5: the encoder computes symbol and extra bits of a
    // length or distance in closed form; for every length 3..=258 and
    // every distance 1..=32768 the result is the row of the tables.
    #[test]
    fn length_and_distance_codes_are_the_table_rows() {
        for len in 3..=258u32 {
            let (sym, extra, value) = length_code(len - 3);
            assert_eq!(u32::from(LEN_EXTRA[sym]), extra, "length {len}");
            assert_eq!(u32::from(LEN_BASE[sym]) + value, len);
            assert!(value < 1 << extra);
            // 258 has its own symbol, not symbol 284 with 31.
            assert_eq!(sym == 28, len == 258);
        }
        for dist in 1..=32_768u32 {
            let (sym, extra, value) = distance_code(dist - 1);
            assert_eq!(u32::from(DIST_EXTRA[sym]), extra, "distance {dist}");
            assert_eq!(u32::from(DIST_BASE[sym]) + value, dist);
            assert!(value < 1 << extra);
        }
    }

    /// The codes as (code read from its most significant bit, length).
    fn codes(lens: &[u8]) -> Vec<(u16, u8)> {
        let mut reversed = vec![0u16; lens.len()];
        build_codes(lens, &mut reversed);
        reversed
            .iter()
            .zip(lens)
            .map(|(&c, &l)| (c.reverse_bits() >> (16 - l), l))
            .collect()
    }

    // spec: RFC1951:3.2.2:1 RFC1951:3.2.2:2 RFC1951:3.2.2:3 RFC1951:3.2.2:4 RFC1951:3.2.2:5 RFC1951:3.2.2:6 RFC1951:3.2.2:7 RFC1951:3.2.2:9 RFC1951:3.1.1:3
    // RFC 1951, 3.2.2: the encoder's code assignment gives the codes of
    // the two worked examples; they are kept bit-reversed because Huffman
    // codes are packed from their most significant bit.
    #[test]
    fn codes_of_the_rfc_examples() {
        assert_eq!(
            codes(&[2, 1, 3, 3]),
            [(0b10, 2), (0b0, 1), (0b110, 3), (0b111, 3)]
        );
        assert_eq!(
            codes(&[3, 3, 3, 3, 3, 2, 4, 4]),
            [
                (0b010, 3),
                (0b011, 3),
                (0b100, 3),
                (0b101, 3),
                (0b110, 3),
                (0b00, 2),
                (0b1110, 4),
                (0b1111, 4)
            ]
        );
        // The fixed code of 3.2.6: first code of each row.
        let lens: [u8; 288] = std::array::from_fn(fixed_length);
        let mut fixed = [0u16; 288];
        build_codes(&lens, &mut fixed);
        let msb = |sym: usize| fixed[sym].reverse_bits() >> (16 - fixed_length(sym));
        // The same codes, as the block writer packs them.
        assert_eq!(FIXED_CODES.lit[0], 0b0000_1100 | 8 << 16);
        assert_eq!(FIXED_CODES.end, 7 << 16);
        assert_eq!(
            [
                msb(0),
                msb(143),
                msb(144),
                msb(255),
                msb(256),
                msb(279),
                msb(280),
                msb(287)
            ],
            [
                0b0011_0000,
                0b1011_1111,
                0b1_1001_0000,
                0b1_1111_1111,
                0,
                0b001_0111,
                0b1100_0000,
                0b1100_0111
            ]
        );
    }

    /// The cost of an optimal prefix code: the sum of the weights of the
    /// inner nodes of the Huffman tree, built here with a heap.
    fn optimal_cost(freqs: &[u32]) -> u64 {
        use std::cmp::Reverse;
        let mut heap: std::collections::BinaryHeap<Reverse<u64>> = freqs
            .iter()
            .filter(|&&f| f != 0)
            .map(|&f| Reverse(u64::from(f)))
            .collect();
        let mut cost = 0;
        while heap.len() > 1 {
            let a = heap.pop().unwrap().0 + heap.pop().unwrap().0;
            cost += a;
            heap.push(Reverse(a));
        }
        cost
    }

    fn kraft(lens: &[u8], max_bits: usize) -> u64 {
        lens.iter()
            .filter(|&&l| l != 0)
            .map(|&l| 1u64 << (max_bits - usize::from(l)))
            .sum()
    }

    // spec: RFC1951:3.2.1:2 RFC1951:3.2.7:13 RFC1951:3.2.7:6
    // RFC 1951, 3.2.1: "the Huffman codes for the various alphabets must
    // not exceed certain maximum code lengths" (15 bits; 7 for the code
    // length code, whose lengths are stored in 3 bits). For frequencies
    // whose Huffman tree is deeper (Fibonacci numbers) the lengths are
    // limited and still a complete code; where the tree fits, the code is
    // optimal; symbols that do not occur get no code.
    #[test]
    fn code_lengths_respect_the_maximum() {
        let mut fib = vec![1u32, 1];
        while fib.len() < 40 {
            fib.push(fib[fib.len() - 1] + fib[fib.len() - 2]);
        }
        for (freqs, max_bits) in [(&fib[..], 15), (&fib[..19], 7), (&fib[..9], 7)] {
            let mut lens = vec![0u8; freqs.len()];
            build_lengths(freqs, max_bits, &mut lens, &mut Scratch::new());
            assert!(lens.iter().all(|&l| (1..=max_bits as u8).contains(&l)));
            assert_eq!(kraft(&lens, max_bits), 1 << max_bits, "complete");
            // A more frequent symbol never has the longer code.
            for pair in lens.windows(2) {
                assert!(pair[0] >= pair[1]);
            }
        }

        let mut rng = 0x1234_5678_9abc_def1u64;
        for round in 0..300 {
            let n = 2 + round % 285;
            let freqs: Vec<u32> = (0..n)
                .map(|_| {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    // A third of the symbols do not occur.
                    if rng.is_multiple_of(3) {
                        0
                    } else {
                        (rng >> 40) as u32 % 1000 + 1
                    }
                })
                .collect();
            let mut lens = vec![0u8; n];
            build_lengths(&freqs, 15, &mut lens, &mut Scratch::new());
            let used = freqs.iter().filter(|&&f| f != 0).count();
            if used >= 2 {
                for (f, l) in freqs.iter().zip(&lens) {
                    assert_eq!(*f == 0, *l == 0, "codes exactly for the symbols in use");
                }
                let cost: u64 = freqs
                    .iter()
                    .zip(&lens)
                    .map(|(&f, &l)| u64::from(f) * u64::from(l))
                    .sum();
                assert_eq!(cost, optimal_cost(&freqs), "optimal");
            }
            assert_eq!(kraft(&lens, 15), 1 << 15);
        }

        // No symbol or one symbol in use: still two codes of one bit.
        for freqs in [[0u32, 0, 0, 0], [0, 0, 5, 0], [9, 0, 0, 0]] {
            let mut lens = [0u8; 4];
            build_lengths(&freqs, 15, &mut lens, &mut Scratch::new());
            assert_eq!(lens.iter().filter(|&&l| l == 1).count(), 2);
            assert_eq!(lens.iter().filter(|&&l| l == 0).count(), 2);
            for (f, l) in freqs.iter().zip(&lens) {
                assert!(*f == 0 || *l == 1);
            }
        }
    }

    // spec: RFC1951:3.3:2
    // RFC 1951, 3.3: "a compressor may limit the size of blocks so that a
    // compressible block fits in memory". Whatever the input and however
    // much of it, the encoder holds a fixed input buffer and at most
    // BLOCK_TOKENS pending symbols.
    #[test]
    fn memory_does_not_grow_with_the_input() {
        let mut deflater = Deflater::new(Level::DEFAULT);
        let capacity = deflater.seqs.capacity();
        let mut out = Vec::new();
        let mut piece = vec![0u8; 100_000];
        let mut state = 1u32;
        for round in 0..60 {
            for (i, b) in piece.iter_mut().enumerate() {
                // Zeros, text-like and random stretches in turn.
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = match round % 3 {
                    0 => 0,
                    1 => b'a' + ((state >> 24) % 4) as u8 + (i % 3) as u8,
                    _ => (state >> 24) as u8,
                };
            }
            out.clear();
            deflater.deflate(&piece, &mut out, Flush::None).unwrap();
            assert!(deflater.seqs.len() <= BLOCK_TOKENS);
            assert_eq!(deflater.seqs.capacity(), capacity);
            assert_eq!(deflater.buf.len(), BUFFER_LEN);
            assert_eq!(deflater.head.len() + deflater.prev.len(), 2 * WINDOW_SIZE);
            // A block never waits for more than the buffer holds.
            assert!(deflater.pos - deflater.block_start <= BUFFER_SIZE);
        }
    }
}
