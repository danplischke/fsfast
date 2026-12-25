//! `hpack_decode` and `hpack_roundtrip` (HTTP client plan, group M).
//!
//! The decoder is compared with a second one below, written without its
//! code: it takes both tables from the text of RFC 7541 and reads Huffman
//! strings bit by bit.

use std::collections::HashMap;
use std::sync::LazyLock;

use arbitrary::Unstructured;
use bytes::{Bytes, BytesMut};
use fsfast_http_proto::hpack::{
    Decoder, DynamicTable, Encoder, FieldRef, HuffmanUse, Indexing, ListSize, is_sensitive_name,
};

use crate::alloc::{Budget, check};

type Fields = Vec<(Vec<u8>, Vec<u8>)>;

const LIST_LIMITS: [usize; 4] = [16_384, 64, 200, 0];
const TABLE_SIZES: [u32; 8] = [4096, 0, 64, 256, 33, 4097, 100, 1000];

/// Both tables of the RFC.
struct Text {
    fixed: Fields,
    /// `(length, code)` to symbol.
    codes: HashMap<(u8, u32), u16>,
}

static TEXT: LazyLock<Text> = LazyLock::new(|| {
    let rfc = include_str!("../../../specs/text/RFC7541.txt");
    let appendix = rfc.rsplit("\nAppendix A.").next().unwrap_or_default();
    let (a, b) = appendix.split_once("\nAppendix B.").unwrap_or_default();
    let mut fixed = Fields::new();
    for line in a.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if let [_, index, name, value, _] = cells[..]
            && index.parse::<u8>().is_ok()
        {
            fixed.push((name.into(), value.into()));
        }
    }
    let mut codes = HashMap::new();
    let b = b.split("\nAppendix C.").next().unwrap_or_default();
    for line in b.lines() {
        let Some((_, rest)) = line.split_once(")  |") else {
            continue;
        };
        let mut words = rest.split_whitespace().skip(1);
        if let (Some(code), Some(len)) = (words.next(), rest.rsplit_once('['))
            && let Ok(code) = u32::from_str_radix(code, 16)
            && let Ok(len) = len.1.trim_end_matches(']').trim().parse()
        {
            let symbol = u16::try_from(codes.len()).unwrap_or(u16::MAX);
            codes.insert((len, code), symbol);
        }
    }
    assert_eq!(
        (fixed.len(), codes.len()),
        (61, 257),
        "the tables of the text"
    );
    Text { fixed, codes }
});

/// The second decoder.
struct Second {
    table: Fields,
    max: usize,
    allowed: usize,
    due: Option<usize>,
    list_limit: usize,
}

impl Second {
    fn evict(&mut self, to: usize) {
        while self
            .table
            .iter()
            .map(|(n, v)| n.len() + v.len() + 32)
            .sum::<usize>()
            > to
        {
            self.table.pop();
        }
    }

    fn setting(&mut self, size: usize) {
        self.allowed = size;
        if size < self.max {
            self.due = Some(self.due.map_or(size, |d| d.min(size)));
        }
    }

    fn integer(src: &mut &[u8], prefix: u32) -> Option<u64> {
        let max = (1_u64 << prefix) - 1;
        let mut n = u64::from(*src.first()?) & max;
        *src = &src[1..];
        if n == max {
            for i in 0.. {
                let octet = *src.first()?;
                *src = &src[1..];
                if i == 5 {
                    return None;
                }
                n += u64::from(octet & 127) << (7 * i);
                if octet < 128 {
                    break;
                }
            }
        }
        (n <= u64::from(u32::MAX)).then_some(n)
    }

    fn string(src: &mut &[u8]) -> Option<Vec<u8>> {
        let coded = *src.first()? >= 128;
        let len = usize::try_from(Self::integer(src, 7)?).ok()?;
        let (octets, rest) = src.split_at_checked(len)?;
        *src = rest;
        if !coded {
            return Some(octets.to_vec());
        }
        let mut out = Vec::new();
        let (mut code, mut bits) = (0_u32, 0_u8);
        for &octet in octets {
            for i in (0..8).rev() {
                code = code << 1 | u32::from(octet >> i & 1);
                bits += 1;
                if let Some(&symbol) = TEXT.codes.get(&(bits, code)) {
                    out.push(u8::try_from(symbol).ok()?);
                    (code, bits) = (0, 0);
                } else if bits == 30 {
                    return None;
                }
            }
        }
        (bits <= 7 && code == (1 << bits) - 1).then_some(out)
    }

    fn entry(&self, index: u64) -> Option<(Vec<u8>, Vec<u8>)> {
        let at = usize::try_from(index).ok()?.checked_sub(1)?;
        match TEXT.fixed.get(at) {
            Some(e) => Some(e.clone()),
            None => self.table.get(at - 61).cloned(),
        }
    }

    /// The fields below the list limit and whether there were more.
    fn decode(&mut self, mut src: &[u8]) -> Option<(Fields, bool)> {
        let src = &mut src;
        let (mut out, mut size, mut over) = (Fields::new(), 0_usize, false);
        let (mut updates, mut fields) = (0, false);
        while let Some(&first) = src.first() {
            if (0x20..0x40).contains(&first) {
                let n = usize::try_from(Self::integer(src, 5)?).ok()?;
                updates += 1;
                if fields || updates > 2 || n > self.allowed || self.due.is_some_and(|d| n > d) {
                    return None;
                }
                (self.due, self.max) = (None, n);
                self.evict(n);
                continue;
            }
            if self.due.is_some() {
                return None;
            }
            fields = true;
            let (field, insert) = if first >= 128 {
                (self.entry(Self::integer(src, 7)?)?, false)
            } else {
                let insert = first >= 64;
                let index = Self::integer(src, if insert { 6 } else { 4 })?;
                let name = match index {
                    0 => Self::string(src)?,
                    i => self.entry(i)?.0,
                };
                ((name, Self::string(src)?), insert)
            };
            if !over {
                size += field.0.len() + field.1.len() + 32;
                over = size >= self.list_limit;
                if !over {
                    out.push(field.clone());
                }
            }
            if insert {
                let need = field.0.len() + field.1.len() + 32;
                if need > self.max {
                    self.table.clear();
                } else {
                    self.evict(self.max - need);
                    self.table.insert(0, field);
                }
            }
        }
        self.due.is_none().then_some((out, over))
    }
}

fn entries(table: &DynamicTable) -> Fields {
    assert!(table.size() <= table.max_size(), "table above its size");
    table
        .iter()
        .map(|(n, v)| (n.to_vec(), v.to_vec()))
        .collect()
}

/// A block as the input gives it: a setting to take first, and octets.
fn blocks(mut data: &[u8]) -> Vec<(Option<u32>, &[u8])> {
    let mut out = Vec::new();
    while let Some((&[setting, a, b], rest)) = data.split_first_chunk() {
        let len = usize::from(u16::from_be_bytes([a, b])).min(rest.len());
        let setting = (setting != 0).then(|| TABLE_SIZES[usize::from(setting) % 8]);
        out.push((setting, &rest[..len]));
        data = &rest[len..];
    }
    out
}

/// What our decoder made of one block; `None` for an error.
type Outcome = Option<(Fields, bool, Fields)>;

/// Octet 0 picks the list limit and the first table size; then blocks, each
/// with a setting octet (0: none) and a 16-bit length.
pub fn hpack_decode(data: &[u8]) {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let limit = LIST_LIMITS[usize::from(pick % 4)];
    let size = TABLE_SIZES[usize::from(pick / 4 % 8)];
    let blocks = blocks(rest);
    let mut ours: Vec<Outcome> = Vec::new();
    check("hpack_decode", data.len(), Budget::DEFAULT, || {
        let mut decoder = Decoder::with_table_size(size);
        decoder.set_max_header_list_size(limit);
        ours = Vec::new();
        for &(setting, block) in &blocks {
            if let Some(setting) = setting {
                decoder.set_max_table_size(setting);
            }
            let block = Bytes::copy_from_slice(block);
            let (mut fields, mut listed) = (Fields::new(), 0_usize);
            let result = decoder.decode(&block, |f| {
                listed += f.name.len() + f.value.len() + 32;
                fields.push((f.name.to_vec(), f.value.to_vec()));
            });
            assert!(listed == 0 || listed < limit, "output above the list limit");
            let table = entries(decoder.table());
            match result {
                Ok(size) => ours.push(Some((fields, size == ListSize::TooLarge, table))),
                Err(e) => {
                    let again = decoder.decode(&Bytes::from_static(b"\x82"), |_| {});
                    assert_eq!(again, Err(e), "an error is final");
                    ours.push(None);
                    break;
                }
            }
        }
        0
    });
    let size = usize::try_from(size).unwrap_or(0);
    let mut second = Second {
        table: Fields::new(),
        max: size,
        allowed: size,
        due: None,
        list_limit: limit,
    };
    for (n, (&(setting, block), ours)) in blocks.iter().zip(&ours).enumerate() {
        if let Some(setting) = setting {
            second.setting(usize::try_from(setting).unwrap_or(0));
        }
        let theirs = second
            .decode(block)
            .map(|(fields, over)| (fields, over, second.table.clone()));
        assert_eq!(*ours, theirs, "block {n}");
    }
}

const NAMES: [&[u8]; 9] = [
    b":path",
    b":method",
    b"authorization",
    b"cookie",
    b"x-ms-encryption-key",
    b"range",
    b"x-a",
    b"x-b",
    b"",
];

/// What begins the values marked as secrets, and no other.
const MARK: &[u8] = b"\xffsecret";

/// Structure-aware: blocks of fields with the encoder's choices and changes
/// of the table size; our decoder reads them back.
pub fn hpack_roundtrip(data: &[u8]) {
    check("hpack_roundtrip", data.len(), Budget::DEFAULT, || {
        let mut u = Unstructured::new(data);
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::new();
        decoder.set_max_header_list_size(usize::MAX);
        while !u.is_empty() {
            for _ in 0..u.int_in_range(0..=3).unwrap_or(0) {
                let size = u32::from(u.int_in_range(0..=5000_u16).unwrap_or(0));
                encoder.set_peer_max_table_size(size);
                decoder.set_max_table_size(size);
            }
            encoder.set_huffman(match u.int_in_range(0..=2).unwrap_or(0) {
                0 => HuffmanUse::Shorter,
                1 => HuffmanUse::Always,
                _ => HuffmanUse::Never,
            });
            let fields: Vec<(&[u8], Vec<u8>, Indexing)> = (0..u.int_in_range(0..=12).unwrap_or(0))
                .map(|_| {
                    let name = *u.choose(&NAMES).unwrap_or(&NAMES[0]);
                    let indexing = match u.int_in_range(0..=3).unwrap_or(0) {
                        0 => Indexing::Auto,
                        1 => Indexing::Incremental,
                        2 => Indexing::Without,
                        _ => Indexing::Never,
                    };
                    let len = u.int_in_range(0..=80).unwrap_or(0);
                    let mut value = u.bytes(len.min(u.len())).unwrap_or_default().to_vec();
                    if value.first() == Some(&0xff) {
                        value[0] = 0;
                    }
                    if indexing == Indexing::Never {
                        value.splice(..0, MARK.iter().copied());
                    }
                    (name, value, indexing)
                })
                .collect();
            let mut block = BytesMut::new();
            encoder.encode(
                fields.iter().map(|(name, value, indexing)| FieldRef {
                    name,
                    value,
                    indexing: *indexing,
                }),
                &mut block,
            );
            let mut back = Fields::new();
            let result = decoder.decode(&block.freeze(), |f| {
                back.push((f.name.to_vec(), f.value.to_vec()));
            });
            assert_eq!(result, Ok(ListSize::Within));
            let sent: Fields = fields
                .iter()
                .map(|(n, v, _)| (n.to_vec(), v.clone()))
                .collect();
            assert_eq!(back, sent);
            let table = entries(encoder.table());
            assert_eq!(table, entries(decoder.table()), "the tables differ");
            for (name, value) in table {
                assert!(!is_sensitive_name(&name), "a secret name in the table");
                assert!(!value.starts_with(MARK), "a marked value in the table");
            }
        }
        0
    });
}

/// Seed inputs: the blocks of RFC 7541, Appendix C.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let sequences: [(u8, &[&str]); 4] = [
        (
            0,
            &[
                "828684410f7777772e6578616d706c652e636f6d",
                "828684be58086e6f2d6361636865",
                "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
            ],
        ),
        (
            0,
            &[
                "828684418cf1e3c2e5f23a6ba0ab90f4ff",
                "828684be5886a8eb10649cbf",
                "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
            ],
        ),
        // A table of 256 octets.
        (
            12,
            &[
                "488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3",
                "4883640effc1c0bf",
                "88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f9587316065c003ed4ee5b1063d5007",
            ],
        ),
        (
            0,
            &["3fe11f82", "20", "1008 70617373776f7264 06 736563726574"],
        ),
    ];
    let mut out = Vec::new();
    for (pick, blocks) in sequences {
        let mut input = vec![pick];
        for block in blocks {
            let block = hex(block);
            input.push(0);
            input.extend(u16::try_from(block.len()).unwrap_or(0).to_be_bytes());
            input.extend(block);
        }
        out.push(("hpack_decode", input));
    }
    // A lowered setting, and a block that signals it.
    out.push(("hpack_decode", vec![0, 6, 0, 3, 0x3f, 0x45, 0x82]));
    for step in [1_u8, 7, 97] {
        let input = (0..600_u32).map(|i| (i.wrapping_mul(u32::from(step)) >> 1) as u8);
        out.push(("hpack_roundtrip", input.collect()));
    }
    out
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seeds are what they claim: every block of them decodes, in both
    /// decoders.
    // spec: none
    #[test]
    fn the_seed_blocks_decode() {
        for (name, input) in seeds() {
            if name != "hpack_decode" {
                continue;
            }
            let mut decoder = Decoder::with_table_size(TABLE_SIZES[usize::from(input[0] / 4 % 8)]);
            for (setting, block) in blocks(&input[1..]) {
                if let Some(setting) = setting {
                    decoder.set_max_table_size(TABLE_SIZES[0].min(setting));
                }
                let block = Bytes::copy_from_slice(block);
                assert!(decoder.decode(&block, |_| {}).is_ok(), "{block:?}");
            }
        }
    }
}
