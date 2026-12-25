//! G2: the two tables against the text of RFC 7541.

use bytes::BytesMut;
use fsfast_http_proto::hpack::{Encoder, FieldRef, STATIC_TABLE, huffman};

use crate::{decode, encode, owned};

pub(crate) const RFC: &str = include_str!("../../../../specs/text/RFC7541.txt");

/// The text from the heading `from` to the heading `to` (their last
/// occurrences, so not the table of contents).
pub(crate) fn section(from: &str, to: &str) -> &'static str {
    let start = RFC.rfind(&format!("\n{from}")).expect(from);
    let end = RFC[start + 1..].find(&format!("\n{to}")).expect(to);
    &RFC[start..start + 1 + end]
}

// plan: G2
// spec: RFC7541:8.2:1 RFC7541:8.2:2 RFC7541:1.3:1 RFC7541:2.3.3:1
// RFC 7541, Appendix A: Table 1, row by row.
#[test]
fn g2_the_static_table_is_the_one_of_appendix_a() {
    let mut rows = Vec::new();
    for line in section("Appendix A.", "Appendix B.").lines() {
        let cells: Vec<&str> = line.trim().split('|').map(str::trim).collect();
        let [_, index, name, value, _] = cells[..] else {
            continue;
        };
        if let Ok(index) = index.parse::<usize>() {
            rows.push((index, name, value));
        }
    }
    assert_eq!(rows.len(), 61);
    for (i, (index, name, value)) in rows.iter().enumerate() {
        assert_eq!(*index, i + 1);
        assert_eq!(
            STATIC_TABLE[i],
            (name.as_bytes(), value.as_bytes()),
            "index {index}"
        );
        // The encoder's own lookup by name finds every row.
        let field = FieldRef::new(name.as_bytes(), value.as_bytes());
        let block = encode(&mut Encoder::new(), &[field]);
        if !matches!(*name, "authorization" | "proxy-authorization" | "cookie") {
            assert_eq!(block, [0x80 | u8::try_from(*index).unwrap()], "{name}");
        }
        let octet = [0x80 | u8::try_from(*index).unwrap()];
        assert_eq!(
            decode(&mut Default::default(), &octet),
            Ok(owned(&[(name, value)]))
        );
    }
}

/// `(symbol, code, bits)` of every line of the table of Appendix B.
pub(crate) fn huffman_rows() -> Vec<(usize, u32, u8)> {
    let mut rows = Vec::new();
    for line in section("Appendix B.", "Appendix C.").lines() {
        let Some((head, len)) = line.rsplit_once('[') else {
            continue;
        };
        let (Some((head, bits)), Some(len)) = (head.split_once(")  |"), len.strip_suffix(']'))
        else {
            continue;
        };
        let symbol: usize = head.rsplit_once('(').unwrap().1.trim().parse().unwrap();
        let mut words = bits.split_whitespace();
        let bits: String = words.next().unwrap().replace('|', "");
        let code = u32::from_str_radix(words.next().unwrap(), 16).unwrap();
        let len: u8 = len.trim().parse().unwrap();
        // The two columns of the text agree with each other.
        assert_eq!(u32::from_str_radix(&bits, 2), Ok(code), "{line}");
        assert_eq!(bits.len(), usize::from(len), "{line}");
        rows.push((symbol, code, len));
    }
    rows
}

// plan: G2
// spec: RFC7541:8.2:3 RFC7541:8.2:4 RFC7541:5.2:7
// RFC 7541, Appendix B: all 257 codes; the code is complete and prefix-free,
// and EOS is thirty one-bits.
#[test]
fn g2_the_huffman_code_is_the_one_of_appendix_b() {
    let rows = huffman_rows();
    assert_eq!(rows.len(), 257);
    for (i, &(symbol, code, len)) in rows.iter().enumerate() {
        assert_eq!(symbol, i);
        assert_eq!(huffman::CODES[i], (code, len), "symbol {i}");
    }
    assert_eq!(rows[256], (256, 0x3fff_ffff, 30));
    let mut spans: Vec<(u64, u64)> = rows
        .iter()
        .map(|&(_, code, len)| (u64::from(code) << (32 - len), 1_u64 << (32 - len)))
        .collect();
    spans.sort_unstable();
    let end = spans.iter().fold(0, |at, &(start, width)| {
        assert_eq!(start, at, "a gap, or one code is the start of another");
        start + width
    });
    assert_eq!(end, 1 << 32);
}

// plan: G2
// spec: RFC7541:5.2:6 RFC7541:5.2:8 RFC7541:5.2:9 RFC7541:1.2:2
// Every symbol, encoded and decoded with the codes of the text: each one
// alone, and all of them back to back, most significant bit first.
#[test]
fn g2_every_symbol_is_coded_as_the_text_says() {
    let rows = huffman_rows();
    let reference = |octets: &[u8]| {
        let mut bits = String::new();
        for &b in octets {
            let (_, code, len) = rows[usize::from(b)];
            bits += &format!("{code:0width$b}", width = usize::from(len));
        }
        while !bits.len().is_multiple_of(8) {
            bits.push('1');
        }
        (0..bits.len())
            .step_by(8)
            .map(|i| u8::from_str_radix(&bits[i..i + 8], 2).unwrap())
            .collect::<Vec<u8>>()
    };
    let all: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
    let mut cases: Vec<Vec<u8>> = (0..=255).map(|b| vec![b]).collect();
    cases.push(all);
    for plain in cases {
        let coded = reference(&plain);
        let mut out = BytesMut::new();
        huffman::encode(&plain, &mut out);
        assert_eq!(out[..], coded[..], "{plain:?}");
        assert_eq!(huffman::encoded_len(&plain), coded.len());
        let mut back = BytesMut::new();
        assert_eq!(huffman::decode(&coded, plain.len(), &mut back), Ok(true));
        assert_eq!(back[..], plain[..]);
    }
}
