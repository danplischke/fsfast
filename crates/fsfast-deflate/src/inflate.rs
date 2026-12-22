//! The DEFLATE decoder (RFC 1951).

use std::sync::LazyLock;

use crate::error::{Alphabet, Error, Result};
use crate::util::{at, set};

/// The size of the LZ77 window: a distance reaches at most this far back
/// (RFC 1951, section 2).
pub const WINDOW_SIZE: usize = 32 * 1024;

/// The longest Huffman code of any alphabet.
const MAX_CODE_BITS: u32 = 15;
/// Index bits of the first-level table of each alphabet. A code no longer
/// than this is decoded with one lookup; longer codes take a second lookup
/// in a table that the first entry points to. 10 bits cover every literal
/// of typical data and most length codes, 8 bits every usual distance code.
const LIT_ROOT: u32 = 10;
const DIST_ROOT: u32 = 8;
const CL_ROOT: u32 = 7;
/// The sizes of the tables: see [`Table`].
const LIT_SIZE: usize = 4096;
const DIST_SIZE: usize = 512;
const CL_SIZE: usize = 1 << CL_ROOT;

/// The order in which the code length code lengths are stored (3.2.7).
const CL_ORDER: [u8; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Base length of the length symbols 257..=285 (3.2.5).
pub(crate) const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Extra bits of the length symbols 257..=285.
pub(crate) const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// Base distance of the distance symbols 0..=29.
pub(crate) const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// Extra bits of the distance symbols 0..=29.
pub(crate) const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// What a call of a decoder stopped for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// All input was consumed and the stream is not at its end: call again
    /// with more input. At the true end of the input this means the data is
    /// truncated.
    NeedInput,
    /// The call produced its maximum and at least one more byte is waiting:
    /// call again with room. A caller whose maximum is a safety limit treats
    /// this as the error (see [`Error::OutputLimit`]).
    OutputFull,
    /// The end of the stream was reached (the final block, for the
    /// containers the verified trailer). Input after it was not consumed.
    Done,
}

// A table entry packs, from the low bits:
//
// * 8 bits: how many bits the entry consumes: the code (for an entry of a
//   second-level table: the part of the code behind the first-level index)
//   plus, for a length or distance, its extra bits;
// * 4 bits: the code part of that count alone;
// * 3 bits: the kind;
// * 1 bit: set for a literal of the first level, so that the fast loop
//   recognises the most common entry with one test;
// * 16 bits: the value: literal, base length, base distance, symbol number,
//   or for a pointer to a second-level table its offset (12 bits) and the
//   number of its index bits (4 bits).
const OP_INVALID: u32 = 0;
const OP_LITERAL: u32 = 1;
const OP_BASE: u32 = 2;
const OP_END: u32 = 3;
const OP_SUBTABLE: u32 = 4;
const OP_BAD_SYMBOL: u32 = 5;
/// The flag of a first-level literal.
const FAST_LITERAL: u32 = 1 << 15;

#[inline(always)]
fn entry(op: u32, value: u32, extra: u32, bits: u32) -> u32 {
    (value << 16) | (op << 12) | (bits << 8) | (bits + extra)
}
/// The bits of the code (of this level).
#[inline(always)]
fn e_bits(e: u32) -> u32 {
    (e >> 8) & 0xf
}
/// The bits of the code and the extra bits together.
#[inline(always)]
fn e_total(e: u32) -> u32 {
    e & 0xff
}
#[inline(always)]
fn e_extra(e: u32) -> u32 {
    e_total(e) - e_bits(e)
}
#[inline(always)]
fn e_op(e: u32) -> u32 {
    (e >> 12) & 7
}
#[inline(always)]
fn e_value(e: u32) -> u32 {
    e >> 16
}
/// Offset and index bits of the second-level table an entry points to.
#[inline(always)]
fn e_subtable(e: u32) -> (usize, u32) {
    (((e >> 16) & 0xfff) as usize, e >> 28)
}

/// The table entry of symbol `sym` of `alphabet` with a code of `bits` bits
/// (at this level).
fn symbol_entry(alphabet: Alphabet, sym: usize, bits: u32) -> u32 {
    let value = sym as u32;
    match alphabet {
        Alphabet::CodeLength => entry(OP_LITERAL, value, 0, bits),
        Alphabet::LiteralLength => match sym {
            0..=255 => entry(OP_LITERAL, value, 0, bits),
            256 => entry(OP_END, 0, 0, bits),
            257..=285 => entry(
                OP_BASE,
                u32::from(at(&LEN_BASE, sym - 257)),
                u32::from(at(&LEN_EXTRA, sym - 257)),
                bits,
            ),
            _ => entry(OP_BAD_SYMBOL, value, 0, bits),
        },
        Alphabet::Distance => match sym {
            0..=29 => entry(
                OP_BASE,
                u32::from(at(&DIST_BASE, sym)),
                u32::from(at(&DIST_EXTRA, sym)),
                bits,
            ),
            _ => entry(OP_BAD_SYMBOL, value, 0, bits),
        },
    }
}

/// A two-level decoding table of one Huffman code: `1 << root` first-level
/// entries, then the second-level tables. `N` is a power of two that is
/// larger than any code needs (zlib's `enough` gives 2342 entries for 288
/// symbols with 11 index bits and 402 for 32 symbols with 8), so that an
/// index masked with `N - 1` needs no bounds check.
#[derive(Debug)]
struct Table<const N: usize> {
    entries: [u32; N],
}

impl<const N: usize> Table<N> {
    fn new() -> Self {
        Self { entries: [0; N] }
    }

    /// Builds the table of the canonical code with these code lengths
    /// (RFC 1951, 3.2.2).
    fn build(&mut self, alphabet: Alphabet, root: u32, lens: &[u8]) -> Result<()> {
        let mut count = [0u32; 16];
        for &l in lens {
            if l != 0 {
                crate::util::bump(&mut count, usize::from(l));
            }
        }
        let used: u32 = count.iter().sum();
        // The Kraft sum: `left` is the code space still free after the
        // codes of each length, in units of codes of that length.
        let mut left: i64 = 1;
        for &c in count.iter().skip(1) {
            left = left * 2 - i64::from(c);
            if left < 0 {
                return Err(Error::OversubscribedCode(alphabet));
            }
        }
        if left > 0 {
            // What zlib accepts (inflate_table): an incomplete code only if
            // it is a single code of one bit, and never for the code length
            // alphabet. A distance alphabet with no code at all is accepted
            // too (a block of literals only); using it is an error then.
            let single = used == 1 && at(&count, 1) == 1;
            let accepted = match alphabet {
                Alphabet::CodeLength => false,
                Alphabet::LiteralLength => single,
                Alphabet::Distance => single || used == 0,
            };
            if !accepted {
                return Err(Error::IncompleteCode(alphabet));
            }
        }

        let size = 1usize << root;
        // Only an incomplete code leaves entries unwritten.
        if left > 0 {
            self.entries.fill(0);
        }

        // The symbols in the order of their codes: by length, then by
        // number (3.2.2), with a counting sort.
        let mut next = [0u16; 16];
        let mut offset = 0u16;
        for (slot, &c) in next.iter_mut().zip(&count).skip(1) {
            *slot = offset;
            offset += c as u16;
        }
        let mut sorted = [0u16; 288 + 32];
        for (&l, sym) in lens.iter().zip(0u16..) {
            if l != 0 {
                let at_len = usize::from(l);
                set(&mut sorted, usize::from(at(&next, at_len)), sym);
                bump16(&mut next, at_len);
            }
        }
        let sorted = sorted.get(..used as usize).unwrap_or_default();

        // The first level. The code is kept bit-reversed, as the table is
        // indexed; codes of one length are entered into a table of that
        // many index bits, which is then doubled for the next length: one
        // store per symbol and `memcpy` for the rest, instead of a store
        // per entry.
        let mut symbols = sorted.iter();
        let mut code = 0usize;
        let longest = count.iter().rposition(|&c| c != 0).unwrap_or(0) as u32;
        for len in 1..=root {
            if len > longest {
                // Nothing longer: the pattern repeats to the end.
                let have = 1usize << (len - 1);
                let (done, rest) = self
                    .entries
                    .get_mut(..size)
                    .and_then(|t| t.split_at_mut_checked(have))
                    .unwrap_or((&mut [], &mut []));
                for chunk in rest.chunks_mut(have) {
                    chunk.copy_from_slice(done.get(..chunk.len()).unwrap_or_default());
                }
                break;
            }
            if len > 1 {
                let have = 1usize << (len - 1);
                self.entries.copy_within(0..have, have);
            }
            for _ in 0..at(&count, len as usize) {
                let Some(&sym) = symbols.next() else { break };
                let mut e = symbol_entry(alphabet, usize::from(sym), len);
                if e_op(e) == OP_LITERAL {
                    e |= FAST_LITERAL;
                }
                set(&mut self.entries, code, e);
                code = next_code(code, len);
            }
        }
        if longest <= root {
            return Ok(());
        }

        // The codes longer than the first level: how many index bits the
        // second-level table behind each first-level slot needs (the
        // longest code with that prefix), then the tables.
        let mut sub_bits = [0u8; 1 << LIT_ROOT];
        let mut dry = code;
        let mut long_symbols = symbols.clone();
        for len in root + 1..=longest {
            for _ in 0..at(&count, len as usize) {
                if long_symbols.next().is_none() {
                    break;
                }
                set(&mut sub_bits, dry & (size - 1), (len - root) as u8);
                dry = next_code(dry, len);
            }
        }
        let mut offset = size;
        for (prefix, &bits) in sub_bits.iter().enumerate().take(size) {
            if bits != 0 {
                set(
                    &mut self.entries,
                    prefix,
                    entry(
                        OP_SUBTABLE,
                        (offset as u32 & 0xfff) | (u32::from(bits) << 12),
                        0,
                        root,
                    ),
                );
                offset += 1usize << bits;
            }
        }
        for len in root + 1..=longest {
            for _ in 0..at(&count, len as usize) {
                let Some(&sym) = symbols.next() else { break };
                let pointer = at(&self.entries, code & (size - 1));
                let (offset, bits) = e_subtable(pointer);
                let e = symbol_entry(alphabet, usize::from(sym), len - root);
                if let Some(sub) = self.entries.get_mut(offset..offset + (1usize << bits)) {
                    for slot in sub
                        .iter_mut()
                        .skip(code >> root)
                        .step_by(1usize << (len - root))
                    {
                        *slot = e;
                    }
                }
                code = next_code(code, len);
            }
        }
        Ok(())
    }

    /// The entry for the code at the low end of `bits` and the code's
    /// length; length 0 if those bits are no code.
    #[inline(always)]
    fn lookup(&self, root: u32, bits: u64) -> (u32, u32) {
        let e = at(&self.entries, (bits as usize) & ((1usize << root) - 1));
        if e_op(e) != OP_SUBTABLE {
            return (e, e_bits(e));
        }
        let (offset, sub_bits) = e_subtable(e);
        let index = ((bits >> root) as usize) & ((1usize << sub_bits) - 1);
        let sub = at(&self.entries, offset + index);
        let n = e_bits(sub);
        (sub, if n == 0 { 0 } else { n + root })
    }
}

/// The code after `code` among the codes of `len` bits, both bit-reversed
/// (as the tables are indexed): an increment from the top bit down. The
/// first code of the next length is the same number, a 0 bit appended.
#[inline(always)]
fn next_code(code: usize, len: u32) -> usize {
    let mut bit = 1usize << (len - 1);
    let mut code = code;
    while code & bit != 0 {
        code ^= bit;
        bit >>= 1;
    }
    code | bit
}

/// `s[i] += 1`; nothing when `i` is out of range.
#[inline(always)]
fn bump16(s: &mut [u16], i: usize) {
    if let Some(slot) = s.get_mut(i) {
        *slot = slot.wrapping_add(1);
    }
}

/// The fixed Huffman codes of block type 1 (3.2.6).
static FIXED: LazyLock<(Table<LIT_SIZE>, Table<DIST_SIZE>)> = LazyLock::new(|| {
    let mut lens = [8u8; 288];
    for l in lens.iter_mut().take(256).skip(144) {
        *l = 9;
    }
    for l in lens.iter_mut().take(280).skip(256) {
        *l = 7;
    }
    let mut lit = Table::new();
    let mut dist = Table::new();
    // Both sets of lengths are complete codes, so neither build can fail.
    let _ = lit.build(Alphabet::LiteralLength, LIT_ROOT, &lens);
    let _ = dist.build(Alphabet::Distance, DIST_ROOT, &[5u8; 32]);
    (lit, dist)
});

/// The bit reader: bits are consumed from the low end.
#[derive(Debug, Clone, Copy, Default)]
struct Bits {
    buf: u64,
    cnt: u32,
}

impl Bits {
    /// Takes one byte of input into the buffer; false if there is none.
    #[inline(always)]
    fn pull(&mut self, input: &mut &[u8]) -> bool {
        match input.split_first() {
            Some((&b, rest)) => {
                self.buf |= u64::from(b) << self.cnt;
                self.cnt += 8;
                *input = rest;
                true
            }
            None => false,
        }
    }

    /// Makes `n` (at most 32) bits available, taking no more bytes than
    /// that needs; false if the input ends first.
    #[inline(always)]
    fn need(&mut self, n: u32, input: &mut &[u8]) -> bool {
        while self.cnt < n {
            if !self.pull(input) {
                return false;
            }
        }
        true
    }

    /// Fills the buffer to at least 56 bits; `input` must hold 8 bytes
    /// (nothing happens otherwise).
    #[inline(always)]
    fn refill(&mut self, input: &mut &[u8]) {
        if let Some((word, _)) = input.split_first_chunk::<8>() {
            // Bits above `cnt` are bits of the bytes that follow, which the
            // next refill ORs in again at the same place: harmless.
            self.buf |= u64::from_le_bytes(*word) << (self.cnt & 63);
            // Whole bytes that fit: 7 less the bytes already held. Written
            // so that the compiler sees a number below 8 and needs no
            // second check of the input's length.
            let bytes = 7 - ((self.cnt >> 3) & 7);
            *input = input.get(bytes as usize..).unwrap_or_default();
            self.cnt |= 56;
        }
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.buf >>= n & 63;
        self.cnt = self.cnt.wrapping_sub(n);
    }

    /// Removes and returns `n` (at most 32) bits; they must be available.
    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.skip(n);
        v
    }

    /// Clears everything above the counted bits.
    #[inline(always)]
    fn mask(&mut self) {
        self.buf &= (1u64 << self.cnt) - 1;
    }

    /// After refills that took `before` down to `rest`: gives back the
    /// whole bytes that were read ahead and not used, so that bytes after
    /// the end of the stream stay with the caller, and sets `input` to
    /// what is left.
    #[inline(always)]
    fn give_back<'a>(&mut self, input: &mut &'a [u8], before: &'a [u8], rest: &[u8]) {
        let taken = before.len() - rest.len();
        let back = ((self.cnt / 8) as usize).min(taken);
        self.cnt -= back as u32 * 8;
        self.mask();
        *input = before.get(taken - back..).unwrap_or_default();
    }
}

/// The last [`WINDOW_SIZE`] bytes of output of earlier calls, as a ring.
#[derive(Debug)]
struct Window {
    buf: Vec<u8>,
    /// Where the next byte goes.
    pos: usize,
    /// How many bytes are valid (up to the whole ring).
    have: usize,
}

impl Window {
    fn new() -> Self {
        Self {
            buf: vec![0; WINDOW_SIZE],
            pos: 0,
            have: 0,
        }
    }

    /// Records `data` as the most recent output.
    fn extend(&mut self, data: &[u8]) {
        if let Some(tail) = data
            .len()
            .checked_sub(WINDOW_SIZE)
            .and_then(|n| data.get(n..))
        {
            self.buf.copy_from_slice(tail);
            self.pos = 0;
            self.have = WINDOW_SIZE;
            return;
        }
        let first = data.len().min(WINDOW_SIZE - self.pos);
        let (a, b) = data.split_at_checked(first).unwrap_or((data, &[]));
        if let Some(dst) = self.buf.get_mut(self.pos..self.pos + a.len()) {
            dst.copy_from_slice(a);
        }
        if let Some(dst) = self.buf.get_mut(..b.len()) {
            dst.copy_from_slice(b);
        }
        self.pos = (self.pos + data.len()) % WINDOW_SIZE;
        self.have = (self.have + data.len()).min(WINDOW_SIZE);
    }

    /// The 16 bytes that start `back` bytes before the end of the window,
    /// if all of them are in the window and in one piece of the ring.
    #[inline(always)]
    fn chunk(&self, back: usize) -> Option<[u8; 16]> {
        if back < 16 || back > self.have {
            return None;
        }
        let from = (self.pos + WINDOW_SIZE - back) & (WINDOW_SIZE - 1);
        self.buf.get(from..)?.first_chunk::<16>().copied()
    }

    /// Fills `dst` with the bytes that start `back` bytes before the end
    /// of the window (`dst.len() <= back <= have`).
    fn copy_to(&self, dst: &mut [u8], back: usize) {
        let from = (self.pos + WINDOW_SIZE - back) % WINDOW_SIZE;
        let first = dst.len().min(WINDOW_SIZE - from);
        let (a, b) = dst
            .split_at_mut_checked(first)
            .unwrap_or((&mut [], &mut []));
        if let Some(src) = self.buf.get(from..from + first) {
            a.copy_from_slice(src);
        }
        if let Some(src) = self.buf.get(..b.len()) {
            b.copy_from_slice(src);
        }
    }
}

/// Writes at `out[pos..]` the `len` bytes that repeat the output `dist`
/// bytes back, exactly (`pos + len <= out.len()`). The output of this call
/// starts at `out[start]`; older output is in `window`.
fn copy_match(
    out: &mut [u8],
    start: usize,
    mut pos: usize,
    window: &Window,
    mut len: usize,
    dist: usize,
) -> Result<()> {
    let produced = pos - start;
    if dist > produced {
        // The reference starts in the output of an earlier call.
        let back = dist - produced;
        if back > window.have {
            return Err(Error::DistanceTooFar {
                distance: dist,
                available: produced + window.have,
            });
        }
        let n = back.min(len);
        if let Some(dst) = out.get_mut(pos..pos + n) {
            window.copy_to(dst, back);
        }
        pos += n;
        len -= n;
        if len == 0 {
            return Ok(());
        }
    }
    let from = pos - dist;
    if dist == 1 {
        // A run of one byte, the most common overlapping reference.
        let byte = at(out, from);
        if let Some(run) = out.get_mut(pos..pos + len) {
            run.fill(byte);
        }
        return Ok(());
    }
    // Where the reference overlaps what it produces (3.2.3) the output is
    // periodic with period `dist`, so each round can copy everything
    // written since `from`, doubling the span.
    let mut done = 0;
    while done < len {
        let n = (len - done).min(dist + done);
        if from + n > pos + done || pos + done + n > out.len() {
            break;
        }
        out.copy_within(from..from + n, pos + done);
        done += n;
    }
    Ok(())
}

/// Copies `K` bytes from `out[src..]` to `out[dst..]`, as one load and one
/// store; nothing if either range leaves the slice.
#[inline(always)]
fn copy_chunk<const K: usize>(out: &mut [u8], src: usize, dst: usize) {
    if let Some(chunk) = out.get(src..).and_then(|s| s.first_chunk::<K>()).copied()
        && let Some(to) = out.get_mut(dst..).and_then(|s| s.first_chunk_mut::<K>())
    {
        *to = chunk;
    }
}

/// The reference copy of the fast loop: `len` bytes from `dist <= pos`
/// bytes back, written in chunks that may run up to 15 bytes past the end
/// of the reference (the caller keeps [`FAST_OUTPUT`] bytes of room, and
/// whatever follows overwrites them).
#[inline(always)]
fn copy_fast(out: &mut [u8], pos: usize, len: usize, dist: usize) {
    let src = pos.wrapping_sub(dist);
    if dist >= 16 {
        // A chunk never reads what the same chunk writes, and what an
        // earlier chunk wrote is what the reference means.
        copy_chunk::<16>(out, src, pos);
        if len > 16 {
            copy_chunk::<16>(out, src + 16, pos + 16);
            if len > 32 {
                copy_long(out, src, pos, len, dist);
            }
        }
    } else if dist >= 8 {
        let mut i = 0;
        while i < len {
            copy_chunk::<8>(out, src + i, pos + i);
            i += 8;
        }
    } else {
        // The output is periodic with period `dist`: build eight bytes of
        // the period once and store them at steps that are a multiple of
        // the period.
        let Some(word) = out.get(src..).and_then(|s| s.first_chunk::<8>()) else {
            return;
        };
        let mut word = u64::from_le_bytes(*word) & (u64::MAX >> (64 - 8 * dist as u32));
        let mut filled = dist as u32;
        while filled < 8 {
            word |= word << (8 * filled);
            filled *= 2;
        }
        let step = 8 - 8 % dist;
        let mut i = 0;
        while i < len {
            if let Some(to) = out
                .get_mut(pos + i..)
                .and_then(|s| s.first_chunk_mut::<8>())
            {
                *to = word.to_le_bytes();
            }
            i += step;
        }
    }
}

/// The part of [`copy_fast`] after the first 32 bytes of a long reference.
#[inline(never)]
fn copy_long(out: &mut [u8], src: usize, pos: usize, len: usize, dist: usize) {
    if dist >= len {
        // Apart: one `memcpy`.
        let (head, tail) = out.split_at_mut_checked(pos).unwrap_or((&mut [], &mut []));
        if let (Some(from), Some(to)) = (head.get(src + 32..src + len), tail.get_mut(32..len)) {
            to.copy_from_slice(from);
        }
        return;
    }
    let mut i = 32;
    while i < len {
        copy_chunk::<16>(out, src + i, pos + i);
        i += 16;
    }
}

/// Makes at least `need` bytes of `out` writable behind `pos` (zeroed, to
/// be cut off again when the call ends), unless `limit` allows fewer. Grows
/// by at least `step` and by at least what the call has produced so far,
/// so that the zeroing stays proportional to the output.
#[inline(always)]
fn make_room(out: &mut Vec<u8>, start: usize, pos: usize, limit: usize, need: usize, step: usize) {
    if out.len() - pos < need && out.len() < limit {
        grow(out, start, pos, limit, need, step);
    }
}

#[cold]
#[inline(never)]
fn grow(out: &mut Vec<u8>, start: usize, pos: usize, limit: usize, need: usize, step: usize) {
    let target = pos.saturating_add(need.max(step).max(pos - start));
    out.resize(target.min(limit), 0);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// At the 3 header bits of a block.
    BlockHeader,
    /// At LEN and NLEN of a stored block.
    StoredLength,
    /// Inside the data of a stored block, with this many bytes to go.
    Stored(usize),
    /// At HLIT, HDIST and HCLEN of a dynamic block.
    DynamicHeader,
    /// Reading the code length code lengths.
    CodeLengthLengths,
    /// Reading the literal/length and distance code lengths.
    CodeLengths,
    /// At a literal/length symbol.
    Symbol,
    /// A decoded literal that did not fit in the output.
    Literal(u8),
    /// At the distance symbol of a reference of this length.
    Distance(usize),
    /// A reference that is still to be copied.
    Match { len: usize, dist: usize },
    /// After the final block.
    Done,
}

/// The minimum of input for the fast loop: two refills of 8 bytes.
const FAST_INPUT: usize = 16;
/// The room the fast loop needs in the output: two literals and then a
/// literal or the longest reference, which is written in chunks of 16
/// bytes that may pass its end.
const FAST_OUTPUT: usize = 2 + 258 + 28;

/// A streaming DEFLATE decoder.
///
/// Input is given in pieces of any size; the decoder keeps the 32 KiB window
/// and its position inside a block between calls. Output is appended to the
/// caller's `Vec`, at most `max_out` bytes per call, so that a small input
/// from a peer cannot make the process allocate without bound.
///
/// # What is rejected
///
/// Every violation of RFC 1951 has its own [`Error`]: block type 3, a
/// stored block whose NLEN is not the complement of LEN, more than 286
/// literal/length codes, a repeat code with nothing to repeat or running
/// past HLIT + HDIST lengths, a literal/length code without symbol 256,
/// over-subscribed codes, the symbols 286, 287 (literal/length) and 30, 31
/// (distance), and a distance that reaches before the first output byte.
///
/// Incomplete codes follow zlib, the implementation every peer is tested
/// against: the code length code must be complete; a literal/length or
/// distance code may be incomplete only if it consists of a single code of
/// one bit (RFC 1951 3.2.7: "If only one distance code is used, it is
/// encoded using one bit"); a distance code with no code at all is accepted
/// for blocks of literals. A bit pattern outside such a code is
/// [`Error::InvalidCode`]. One difference to zlib: HDIST values announcing
/// 31 or 32 distance codes are accepted, as the format's 5-bit field
/// allows; using symbol 30 or 31 remains an error.
///
/// After an error every further call returns the same error.
#[derive(Debug)]
pub struct Inflater {
    state: State,
    /// BFINAL of the block being decoded.
    last: bool,
    bits: Bits,
    window: Window,
    /// The current block uses the fixed codes.
    fixed: bool,
    lit: Box<Table<LIT_SIZE>>,
    dist: Box<Table<DIST_SIZE>>,
    code_lengths: Table<CL_SIZE>,
    /// Code lengths of the dynamic block being read: the code length
    /// alphabet first, then literal/length followed by distance.
    lens: [u8; 288 + 32],
    hlit: usize,
    hdist: usize,
    hclen: usize,
    /// Progress through the lengths of the current phase.
    index: usize,
    failed: Option<Error>,
    total_out: u64,
    /// The least by which a call extends the output buffer: see
    /// [`make_room`].
    step: usize,
    /// A dynamic block announced 31 or 32 distance codes: see
    /// [`Inflater::announced_more_than_30_distance_codes`].
    wide_hdist: bool,
}

impl Default for Inflater {
    fn default() -> Self {
        Self::new()
    }
}

impl Inflater {
    /// A decoder at the start of a DEFLATE stream.
    pub fn new() -> Self {
        Self {
            state: State::BlockHeader,
            last: false,
            bits: Bits::default(),
            window: Window::new(),
            fixed: false,
            lit: Box::new(Table::new()),
            dist: Box::new(Table::new()),
            code_lengths: Table::new(),
            lens: [0; 320],
            hlit: 0,
            hdist: 0,
            hclen: 0,
            index: 0,
            failed: None,
            total_out: 0,
            step: 0,
            wide_hdist: false,
        }
    }

    /// Returns to the start of a new stream, keeping the allocations.
    pub fn reset(&mut self) {
        self.state = State::BlockHeader;
        self.last = false;
        self.bits = Bits::default();
        self.window.pos = 0;
        self.window.have = 0;
        self.failed = None;
        self.total_out = 0;
    }

    /// True once the final block has been decoded completely.
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// Whether a dynamic block header read by this decoder since it was
    /// made (in any stream: [`Inflater::reset`] keeps the answer) announced
    /// 31 or 32 distance codes, the one header we accept and zlib refuses.
    ///
    /// For the differential tests against zlib-compatible decoders, which
    /// must know that a stream they refuse was refused for this reason; not
    /// part of the API.
    #[doc(hidden)]
    pub fn announced_more_than_30_distance_codes(&self) -> bool {
        self.wide_hdist
    }

    /// The number of bytes produced since the start of the stream.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Decodes `input`, appending at most `max_out` bytes to `out`.
    ///
    /// Returns how many bytes of `input` were consumed and why the call
    /// stopped. With [`Status::NeedInput`] all of `input` was consumed;
    /// with [`Status::OutputFull`] and [`Status::Done`] the rest is to be
    /// given again (after `Done`: to whatever follows the stream, such as a
    /// container's trailer). Everything that the consumed input decodes to
    /// has been appended when the call returns: nothing is held back, so a
    /// stream that is flushed (RFC 4253, 6.2) can be read up to the flush.
    ///
    /// Only the bytes appended by this call are read back from `out`
    /// (references further back use the decoder's own window), so the
    /// caller may pass a different or emptied `Vec` each time.
    pub fn inflate(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<(usize, Status)> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let start = out.len();
        let limit = start.saturating_add(max_out);
        // Output is written into a zeroed stretch behind `pos` that grows
        // as needed and is cut off at the end: writing into a slice is
        // what makes the fast loop fast. A small input gets a small first
        // stretch, so that a packet of an SSH stream does not pay for
        // clearing kilobytes.
        self.step = input.len().saturating_mul(8).clamp(1024, 1 << 16);
        let mut pos = start;
        let mut rest = input;
        let result = self.run(&mut rest, out, start, &mut pos, limit);
        out.truncate(pos);
        let produced = out.get(start..).unwrap_or_default();
        self.window.extend(produced);
        self.total_out += produced.len() as u64;
        match result {
            Ok(status) => Ok((input.len() - rest.len(), status)),
            Err(e) => {
                self.failed = Some(e.clone());
                Err(e)
            }
        }
    }

    fn after_block(&mut self) -> State {
        if self.last {
            // The rest of the last byte is padding.
            self.bits = Bits::default();
            State::Done
        } else {
            State::BlockHeader
        }
    }

    fn run(
        &mut self,
        input: &mut &[u8],
        out: &mut Vec<u8>,
        start: usize,
        pos: &mut usize,
        limit: usize,
    ) -> Result<Status> {
        loop {
            match self.state {
                State::BlockHeader => {
                    if !self.bits.need(3, input) {
                        return Ok(Status::NeedInput);
                    }
                    let header = self.bits.take(3);
                    self.last = header & 1 != 0;
                    self.state = match header >> 1 {
                        0 => State::StoredLength,
                        1 => {
                            self.fixed = true;
                            State::Symbol
                        }
                        2 => State::DynamicHeader,
                        _ => return Err(Error::ReservedBlockType),
                    };
                }
                State::StoredLength => {
                    // "Any bits of input up to the next byte boundary are
                    // ignored" (3.2.4). Idempotent, so repeating it after a
                    // call that ran out of input is harmless.
                    self.bits.skip(self.bits.cnt % 8);
                    if !self.bits.need(32, input) {
                        return Ok(Status::NeedInput);
                    }
                    let len = self.bits.take(16) as u16;
                    let nlen = self.bits.take(16) as u16;
                    if len != !nlen {
                        return Err(Error::StoredLengthMismatch { len, nlen });
                    }
                    self.state = State::Stored(usize::from(len));
                }
                State::Stored(mut remaining) => {
                    // Whole bytes that are still in the bit buffer come
                    // first (none in practice: bytes are taken as needed).
                    while remaining > 0 && self.bits.cnt >= 8 && *pos < limit {
                        make_room(out, start, *pos, limit, 1, self.step);
                        set(out, *pos, self.bits.take(8) as u8);
                        *pos += 1;
                        remaining -= 1;
                    }
                    if remaining == 0 {
                        self.state = self.after_block();
                        continue;
                    }
                    let n = remaining.min(input.len()).min(limit - *pos);
                    if n == 0 {
                        self.state = State::Stored(remaining);
                        return Ok(if input.is_empty() && self.bits.cnt < 8 {
                            Status::NeedInput
                        } else {
                            Status::OutputFull
                        });
                    }
                    let (data, rest) = input.split_at_checked(n).unwrap_or((input, &[]));
                    // Into the room that is there, and the rest appended:
                    // data that is all stored blocks is never cleared first.
                    let room = n.min(out.len() - *pos);
                    let (a, b) = data.split_at_checked(room).unwrap_or((data, &[]));
                    if let Some(dst) = out.get_mut(*pos..*pos + room) {
                        dst.copy_from_slice(a);
                    }
                    out.extend_from_slice(b);
                    *pos += n;
                    *input = rest;
                    self.state = State::Stored(remaining - n);
                }
                State::DynamicHeader => {
                    if !self.bits.need(14, input) {
                        return Ok(Status::NeedInput);
                    }
                    self.hlit = self.bits.take(5) as usize + 257;
                    self.hdist = self.bits.take(5) as usize + 1;
                    self.hclen = self.bits.take(4) as usize + 4;
                    if self.hlit > 286 {
                        return Err(Error::TooManyLengthCodes(self.hlit as u16));
                    }
                    // Accepted (see the type's documentation), and noted
                    // for the differential tests.
                    self.wide_hdist |= self.hdist > 30;
                    self.lens.fill(0);
                    self.index = 0;
                    self.state = State::CodeLengthLengths;
                }
                State::CodeLengthLengths => {
                    while self.index < self.hclen {
                        if !self.bits.need(3, input) {
                            return Ok(Status::NeedInput);
                        }
                        let symbol = usize::from(at(&CL_ORDER, self.index));
                        set(&mut self.lens, symbol, self.bits.take(3) as u8);
                        self.index += 1;
                    }
                    let lens = self.lens.get(..19).unwrap_or_default();
                    // An incomplete code is an error, so every entry is
                    // written.
                    self.code_lengths
                        .build(Alphabet::CodeLength, CL_ROOT, lens)?;
                    self.lens.fill(0);
                    self.index = 0;
                    self.state = State::CodeLengths;
                }
                State::CodeLengths => {
                    let total = self.hlit + self.hdist;
                    self.code_lengths_fast(input, total);
                    while self.index < total {
                        let Some((e, n)) = peek_code(
                            &self.code_lengths,
                            CL_ROOT,
                            &mut self.bits,
                            input,
                            Alphabet::CodeLength,
                        )?
                        else {
                            return Ok(Status::NeedInput);
                        };
                        let symbol = e_value(e);
                        if symbol < 16 {
                            self.bits.skip(n);
                            set(&mut self.lens, self.index, symbol as u8);
                            self.index += 1;
                            continue;
                        }
                        let (extra, base, value) = match symbol {
                            16 => {
                                if self.index == 0 {
                                    return Err(Error::RepeatWithoutPrevious);
                                }
                                (2, 3, at(&self.lens, self.index - 1))
                            }
                            17 => (3, 3, 0),
                            _ => (7, 11, 0),
                        };
                        if !self.bits.need(n + extra, input) {
                            return Ok(Status::NeedInput);
                        }
                        self.bits.skip(n);
                        let repeat = base + self.bits.take(extra) as usize;
                        // The repeat may cross from the literal/length
                        // lengths into the distance lengths, but not past
                        // the end of both.
                        if self.index + repeat > total {
                            return Err(Error::CodeLengthsOverflow);
                        }
                        if let Some(run) = self.lens.get_mut(self.index..self.index + repeat) {
                            run.fill(value);
                        }
                        self.index += repeat;
                    }
                    if at(&self.lens, 256) == 0 {
                        return Err(Error::MissingEndOfBlock);
                    }
                    let (lit, dist) = self.lens.split_at_checked(self.hlit).unwrap_or((&[], &[]));
                    self.lit.build(Alphabet::LiteralLength, LIT_ROOT, lit)?;
                    self.dist.build(
                        Alphabet::Distance,
                        DIST_ROOT,
                        dist.get(..self.hdist).unwrap_or_default(),
                    )?;
                    self.fixed = false;
                    self.state = State::Symbol;
                }
                State::Symbol => {
                    if input.len() >= FAST_INPUT && limit - *pos >= FAST_OUTPUT {
                        self.fast(input, out, start, pos, limit)?;
                        if self.state != State::Symbol {
                            continue;
                        }
                    }
                    let lit = if self.fixed { &FIXED.0 } else { &*self.lit };
                    let Some((e, n)) = peek_code(
                        lit,
                        LIT_ROOT,
                        &mut self.bits,
                        input,
                        Alphabet::LiteralLength,
                    )?
                    else {
                        return Ok(Status::NeedInput);
                    };
                    match e_op(e) {
                        OP_LITERAL => {
                            self.bits.skip(n);
                            self.state = State::Literal(e_value(e) as u8);
                        }
                        OP_END => {
                            self.bits.skip(n);
                            self.state = self.after_block();
                        }
                        OP_BASE => {
                            let extra = e_extra(e);
                            if !self.bits.need(n + extra, input) {
                                return Ok(Status::NeedInput);
                            }
                            self.bits.skip(n);
                            let len = e_value(e) + self.bits.take(extra);
                            self.state = State::Distance(len as usize);
                        }
                        _ => return Err(Error::InvalidLengthSymbol(e_value(e) as u16)),
                    }
                }
                State::Literal(byte) => {
                    if *pos >= limit {
                        return Ok(Status::OutputFull);
                    }
                    make_room(out, start, *pos, limit, 1, self.step);
                    set(out, *pos, byte);
                    *pos += 1;
                    self.state = State::Symbol;
                }
                State::Distance(len) => {
                    let table = if self.fixed { &FIXED.1 } else { &*self.dist };
                    let Some((e, n)) =
                        peek_code(table, DIST_ROOT, &mut self.bits, input, Alphabet::Distance)?
                    else {
                        return Ok(Status::NeedInput);
                    };
                    if e_op(e) != OP_BASE {
                        return Err(Error::InvalidDistanceSymbol(e_value(e) as u16));
                    }
                    let extra = e_extra(e);
                    if !self.bits.need(n + extra, input) {
                        return Ok(Status::NeedInput);
                    }
                    self.bits.skip(n);
                    let dist = (e_value(e) + self.bits.take(extra)) as usize;
                    let available = *pos - start + self.window.have;
                    if dist > available {
                        return Err(Error::DistanceTooFar {
                            distance: dist,
                            available,
                        });
                    }
                    self.state = State::Match { len, dist };
                }
                State::Match { len, dist } => {
                    let room = limit - *pos;
                    if room == 0 {
                        return Ok(Status::OutputFull);
                    }
                    let n = len.min(room);
                    make_room(out, start, *pos, limit, n, self.step);
                    copy_match(out, start, *pos, &self.window, n, dist)?;
                    *pos += n;
                    if n < len {
                        self.state = State::Match { len: len - n, dist };
                        return Ok(Status::OutputFull);
                    }
                    self.state = State::Symbol;
                }
                State::Done => return Ok(Status::Done),
            }
        }
    }

    /// Reads code lengths of a dynamic block's header while eight bytes of
    /// input are left, three symbols (of at most 7 + 7 bits) per refill of
    /// the bit buffer. Stops in front of anything that is an error, which
    /// the careful loop then reports, and of the last bytes of the input.
    fn code_lengths_fast(&mut self, input: &mut &[u8], total: usize) {
        const MASK: usize = CL_SIZE - 1;
        let before = *input;
        let mut bits = self.bits;
        let mut rest = *input;
        let mut index = self.index;
        'refill: while index < total && rest.len() >= 8 {
            bits.refill(&mut rest);
            for _ in 0..3 {
                if index >= total {
                    break 'refill;
                }
                let e = at(&self.code_lengths.entries, bits.buf as usize & MASK);
                let n = e_bits(e);
                let symbol = e_value(e);
                if n == 0 {
                    break 'refill;
                }
                if symbol < 16 {
                    bits.skip(n);
                    set(&mut self.lens, index, symbol as u8);
                    index += 1;
                    continue;
                }
                let (extra, base) = match symbol {
                    16 => (2, 3),
                    17 => (3, 3),
                    _ => (7, 11),
                };
                let repeat = base + ((bits.buf >> n) as usize & ((1 << extra) - 1));
                if (symbol == 16 && index == 0) || index + repeat > total {
                    break 'refill;
                }
                let value = if symbol == 16 {
                    at(&self.lens, index - 1)
                } else {
                    0
                };
                bits.skip(n + extra);
                if let Some(run) = self.lens.get_mut(index..index + repeat) {
                    run.fill(value);
                }
                index += repeat;
            }
        }
        self.index = index;
        bits.give_back(input, before, rest);
        self.bits = bits;
    }

    /// The loop for the common case: plenty of input and room, so that a
    /// whole symbol (code, extra bits, distance code, extra bits: at most
    /// 48 bits) is decoded from a 64-bit buffer without checking for the
    /// end of the input at every step, and written into a slice without
    /// checking for the end of the output. Leaves `self.state` at
    /// [`State::Symbol`] unless the block ended.
    fn fast(
        &mut self,
        input: &mut &[u8],
        out: &mut Vec<u8>,
        start: usize,
        pos: &mut usize,
        limit: usize,
    ) -> Result<()> {
        const LIT_MASK: usize = (1 << LIT_ROOT) - 1;
        const DIST_MASK: usize = (1 << DIST_ROOT) - 1;
        let (lit, dist) = if self.fixed {
            (&FIXED.0, &FIXED.1)
        } else {
            (&*self.lit, &*self.dist)
        };
        let before = *input;
        let mut bits = self.bits;
        let mut rest = *input;
        let mut at_out = *pos;
        let mut ended = false;
        let result = 'grow: loop {
            if rest.len() < FAST_INPUT || limit - at_out < FAST_OUTPUT {
                break Ok(());
            }
            make_room(out, start, at_out, limit, FAST_OUTPUT, self.step);
            let buf = out.as_mut_slice();
            let last = buf.len().saturating_sub(FAST_OUTPUT);
            while at_out <= last && rest.len() >= FAST_INPUT {
                bits.refill(&mut rest);
                // At least 56 bits. Two literals of the first level take
                // at most 20 of them, the entry after them at most 20
                // (a length with its extra bits).
                let mut e = at(&lit.entries, bits.buf as usize & LIT_MASK);
                if e & FAST_LITERAL != 0 {
                    bits.skip(e_total(e));
                    set(buf, at_out, e_value(e) as u8);
                    at_out += 1;
                    e = at(&lit.entries, bits.buf as usize & LIT_MASK);
                    if e & FAST_LITERAL != 0 {
                        bits.skip(e_total(e));
                        set(buf, at_out, e_value(e) as u8);
                        at_out += 1;
                        e = at(&lit.entries, bits.buf as usize & LIT_MASK);
                    }
                }
                if e_op(e) == OP_SUBTABLE {
                    bits.skip(LIT_ROOT);
                    let (offset, sub_bits) = e_subtable(e);
                    let index = bits.buf as usize & ((1usize << sub_bits) - 1);
                    e = at(&lit.entries, (offset + index) & (LIT_SIZE - 1));
                }
                match e_op(e) {
                    OP_LITERAL => {
                        bits.skip(e_total(e));
                        set(buf, at_out, e_value(e) as u8);
                        at_out += 1;
                    }
                    OP_BASE => {
                        let total = e_total(e);
                        let extra = (bits.buf as u32 & ((1u32 << total) - 1)) >> e_bits(e);
                        let len = (e_value(e) + extra) as usize;
                        bits.skip(total);
                        bits.refill(&mut rest);
                        let mut d = at(&dist.entries, bits.buf as usize & DIST_MASK);
                        if e_op(d) == OP_SUBTABLE {
                            bits.skip(DIST_ROOT);
                            let (offset, sub_bits) = e_subtable(d);
                            let index = bits.buf as usize & ((1usize << sub_bits) - 1);
                            d = at(&dist.entries, (offset + index) & (DIST_SIZE - 1));
                        }
                        match e_op(d) {
                            OP_BASE => {}
                            OP_INVALID => break 'grow Err(Error::InvalidCode(Alphabet::Distance)),
                            _ => break 'grow Err(Error::InvalidDistanceSymbol(e_value(d) as u16)),
                        }
                        let total = e_total(d);
                        let extra = (bits.buf as u32 & ((1u32 << total) - 1)) >> e_bits(d);
                        let distance = (e_value(d) + extra) as usize;
                        bits.skip(total);
                        if distance > at_out - start {
                            // Into the output of an earlier call, or before
                            // the first byte. A stream that is decoded in
                            // small pieces (the packets of an SSH
                            // connection) has most of its references here,
                            // so the short ones are one load and one store
                            // as well.
                            let back = distance - (at_out - start);
                            if len <= 16
                                && let Some(chunk) = self.window.chunk(back)
                                && let Some(to) = buf
                                    .get_mut(at_out..)
                                    .and_then(|s| s.first_chunk_mut::<16>())
                            {
                                *to = chunk;
                            } else if let Err(e) =
                                copy_match(buf, start, at_out, &self.window, len, distance)
                            {
                                break 'grow Err(e);
                            }
                        } else {
                            copy_fast(buf, at_out, len, distance);
                        }
                        at_out += len;
                    }
                    OP_END => {
                        bits.skip(e_total(e));
                        ended = true;
                        break 'grow Ok(());
                    }
                    OP_INVALID => break 'grow Err(Error::InvalidCode(Alphabet::LiteralLength)),
                    _ => break 'grow Err(Error::InvalidLengthSymbol(e_value(e) as u16)),
                }
            }
        };
        *pos = at_out;
        bits.give_back(input, before, rest);
        self.bits = bits;
        if ended {
            self.state = self.after_block();
        }
        result
    }
}

/// Finds the code at the front of the bit buffer without consuming it,
/// taking bytes from `input` only while the bits at hand do not decide it.
/// `None`: the input ended first.
#[inline(always)]
fn peek_code<const N: usize>(
    table: &Table<N>,
    root: u32,
    bits: &mut Bits,
    input: &mut &[u8],
    alphabet: Alphabet,
) -> Result<Option<(u32, u32)>> {
    loop {
        let (e, n) = table.lookup(root, bits.buf);
        // A code found in zero-padded bits is the real one if it lies
        // within the real bits: no code is a prefix of another.
        if n != 0 && n <= bits.cnt {
            return Ok(Some((e, n)));
        }
        if n == 0 && bits.cnt >= MAX_CODE_BITS {
            return Err(Error::InvalidCode(alphabet));
        }
        if !bits.pull(input) {
            return Ok(None);
        }
    }
}

/// Decodes a complete DEFLATE stream that must produce at most `max_out`
/// bytes. Returns the output and the number of input bytes the stream
/// occupies.
pub fn inflate(input: &[u8], max_out: usize) -> Result<(Vec<u8>, usize)> {
    // Room for the usual three-fold expansion, so that the output does not
    // move while it grows; never more than the caller allows.
    let mut out = Vec::with_capacity(max_out.min(input.len().saturating_mul(3)));
    let mut inflater = Inflater::new();
    match inflater.inflate(input, &mut out, max_out)? {
        (consumed, Status::Done) => Ok((out, consumed)),
        (_, Status::NeedInput) => Err(Error::UnexpectedEof),
        (_, Status::OutputFull) => Err(Error::OutputLimit { limit: max_out }),
    }
}
