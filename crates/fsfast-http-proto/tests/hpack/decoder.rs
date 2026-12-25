//! G5, G6, G9: hand-built blocks against the decoder.

use bytes::Bytes;
use fsfast_http_proto::hpack::{DecodeError, Decoder, ListSize, limits};

use crate::{decode, decode_sized, hex, owned, table};

/// A literal with incremental indexing and a new name, raw strings.
pub(crate) fn literal(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = bytes::BytesMut::from(&[0x40][..]);
    for s in [name, value] {
        fsfast_http_proto::hpack::primitive::encode_integer(
            &mut out,
            0,
            7,
            u32::try_from(s.len()).unwrap(),
        );
        out.extend_from_slice(s);
    }
    out.to_vec()
}

fn error(block: &str) -> DecodeError {
    decode(&mut Decoder::new(), &hex(block)).unwrap_err()
}

// plan: G6
// spec: RFC7541:6.1:4 RFC7541:2.3.3:4 RFC7541:2.3.2:3 RFC7541:5.1:11
// RFC 7541, 2.3.3 and 6.1: index 0, and one past both tables, in every form.
#[test]
fn g6_indices_outside_both_tables_are_errors() {
    assert_eq!(error("80"), DecodeError::Index);
    // 62 with an empty dynamic table: indexed and as a name of each literal.
    for block in ["be", "7e 01 61", "0f 2f 01 61", "1f 2f 01 61", "ff 00"] {
        assert_eq!(error(block), DecodeError::Index, "{block}");
    }
    let mut decoder = Decoder::new();
    let mut block = literal(b"a", b"b");
    block.push(0xbe);
    assert_eq!(decode(&mut decoder, &block).unwrap().len(), 2);
    assert_eq!(decode(&mut decoder, &[0xbf]), Err(DecodeError::Index));
}

// plan: G6
// spec: RFC7541:6.1:1 RFC7541:6.1:3 RFC7541:3.2:3 RFC7541:6.2.1:4
// spec: RFC7541:6.2.1:5 RFC7541:6.2.1:6 RFC7541:6.2.1:7 RFC7541:6.2.2:1
// spec: RFC7541:6.2.2:3 RFC7541:6.2.2:4 RFC7541:6.2.2:5 RFC7541:6.2.2:6
// spec: RFC7541:6.2.2:7 RFC7541:6.2.3:1 RFC7541:6.2.3:3 RFC7541:6.2.3:5
// spec: RFC7541:6.2.3:8 RFC7541:3.2:4 RFC7541:2.4:1
// The three literal forms, with a name index of every prefix size and with a
// literal name; only the first changes the table.
#[test]
fn g6_the_literal_forms() {
    let mut decoder = Decoder::new();
    // Name index 31 (content-type) in each form.
    for (block, added) in [("5f 01 61", 1), ("0f 10 01 61", 0), ("1f 10 01 61", 0)] {
        let before = table(decoder.table());
        assert_eq!(
            decode(&mut decoder, &hex(block)),
            Ok(owned(&[("content-type", "a")]))
        );
        assert_eq!(decoder.table().len(), before.len() + added, "{block}");
    }
    for (block, added) in [("40", 1), ("00", 0), ("10", 0)] {
        let before = decoder.table().len();
        let block = [hex(block), hex("01 6e 01 76")].concat();
        assert_eq!(decode(&mut decoder, &block), Ok(owned(&[("n", "v")])));
        assert_eq!(decoder.table().len(), before + added);
    }
    // 62 is the newest entry, as a field and as a name in each form. 62 with
    // a 6-bit prefix is 0x7e; with 4 bits 0f 2f.
    for block in ["be", "7e 01 77", "0f 2f 01 77", "1f 2f 01 77"] {
        let fields = decode(&mut decoder, &hex(block)).unwrap();
        assert_eq!(fields[0].0, b"n", "{block}");
    }
    // 63 as a name of the incremental form fills the prefix: 7f 00.
    assert_eq!(decode(&mut decoder, &hex("7f 00 01 61")).unwrap().len(), 1);
    // A block that ends before the value.
    for block in ["5f", "0f 10", "40 01 6e", "00", "10 01 6e"] {
        assert_eq!(
            decode(&mut Decoder::new(), &hex(block)),
            Err(DecodeError::Truncated),
            "{block}"
        );
    }
}

// plan: G6
// spec: RFC7541:2.3.2:1 RFC7541:2.3.2:4 RFC7541:1.1:1 RFC7541:1.1:2
// spec: RFC7541:4.4:2 RFC7541:4.4:3 RFC7541:4.4:4 RFC7541:4.1:1
// spec: RFC7541:2.3.2:5 RFC7541:2.2:1
// Duplicates, opaque octets, an entry exactly as large as the table and one
// larger than it.
#[test]
fn g6_insertion() {
    let mut decoder = Decoder::with_table_size(100);
    let any: Vec<u8> = vec![0, 0xff, b'\r', b'A'];
    let twice = [literal(&any, &any), literal(&any, &any)].concat();
    let fields = decode(&mut decoder, &twice).unwrap();
    assert_eq!(fields, vec![(any.clone(), any.clone()); 2]);
    assert_eq!((decoder.table().len(), decoder.table().size()), (2, 80));
    // Exactly 100: alone in the table.
    let exact = literal(b"n", &[b'v'; 67]);
    decode(&mut decoder, &exact).unwrap();
    assert_eq!((decoder.table().len(), decoder.table().size()), (1, 100));
    // Larger: no error, the field is delivered, the table is empty.
    let larger = literal(b"n", &[b'v'; 68]);
    assert_eq!(decode(&mut decoder, &larger).unwrap().len(), 1);
    assert!(table(decoder.table()).is_empty());
    assert_eq!(decode(&mut decoder, &[0xbe]), Err(DecodeError::Index));
}

// plan: G6
// spec: RFC7541:4.4:5
// The name of a literal is that of the entry which its own insertion evicts.
#[test]
fn g6_a_name_reference_to_the_entry_being_evicted() {
    let mut decoder = Decoder::with_table_size(64);
    decode(&mut decoder, &literal(b"custom", &[b'a'; 20])).unwrap();
    let mut block = hex("7e 14");
    block.extend([b'b'; 20]);
    let expected = owned(&[("custom", &"b".repeat(20))]);
    assert_eq!(decode(&mut decoder, &block), Ok(expected.clone()));
    assert_eq!(table(decoder.table()), expected);
}

// plan: G5
// spec: RFC7541:6.3:1 RFC7541:6.3:2 RFC7541:6.3:3 RFC7541:6.3:7
// spec: RFC7541:4.3:1 RFC7541:4.2:7 RFC7541:7.3:1
// RFC 7541, 4.3 and 6.3: an update evicts the oldest at once; 0 empties the
// table and it can grow again.
#[test]
fn g5_a_size_update_evicts() {
    let mut decoder = Decoder::new();
    let two = [literal(b"a", b"1"), literal(b"b", b"2")].concat();
    decode(&mut decoder, &two).unwrap();
    // 34 octets an entry: 0x20 | 31, 3 more.
    assert_eq!(decode(&mut decoder, &hex("3f 03")), Ok(vec![]));
    assert_eq!(table(decoder.table()), owned(&[("b", "2")]));
    // Within one block, before the next representation.
    assert_eq!(decode(&mut decoder, &hex("20 be")), Err(DecodeError::Index));
    let mut decoder = Decoder::new();
    decode(&mut decoder, &two).unwrap();
    decode(&mut decoder, &hex("20 3f e1 1f")).unwrap();
    assert!(table(decoder.table()).is_empty());
    assert_eq!(decoder.table().max_size(), 4096);
    decode(&mut decoder, &two).unwrap();
    assert_eq!(decoder.table().len(), 2);
}

// plan: G5
// spec: RFC7541:4.2:3 RFC7541:4.2:6
// RFC 7541, 4.2: updates stand before the fields, two at the most.
#[test]
fn g5_updates_come_first_and_at_most_twice() {
    assert_eq!(
        decode(&mut Decoder::new(), &hex("20 3f 01 82"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(error("82 20"), DecodeError::TableSizeUpdatePosition);
    assert_eq!(error("20 20 20"), DecodeError::TableSizeUpdatePosition);
}

// plan: G5
// spec: RFC9113:4.3.1:8
// spec: RFC7541:6.3:4 RFC7541:6.3:5 RFC7541:4.2:5
// RFC 7541, 6.3: no update above our setting; after we lower it the next
// block begins with one. The new value counts from the acknowledgement on.
#[test]
fn g5_updates_stay_below_what_we_allow() {
    // 4096 is 3f e1 1f, 4097 is 3f e2 1f.
    assert_eq!(decode(&mut Decoder::new(), &hex("3f e1 1f")), Ok(vec![]));
    assert_eq!(error("3f e2 1f"), DecodeError::TableSizeAboveLimit);
    // Before the acknowledgement the old setting holds.
    let mut decoder = Decoder::new();
    assert_eq!(decode(&mut decoder, &hex("3f e1 1f")), Ok(vec![]));
    decoder.set_max_table_size(100);
    assert_eq!(
        decode(&mut decoder, &hex("3f e1 1f")),
        Err(DecodeError::TableSizeAboveLimit)
    );
    let lowered = |sizes: &[u32], block: &str| {
        let mut decoder = Decoder::new();
        for &size in sizes {
            decoder.set_max_table_size(size);
        }
        decode(&mut decoder, &hex(block))
    };
    let missing = Err(DecodeError::TableSizeUpdateMissing);
    for block in ["82", ""] {
        assert_eq!(lowered(&[100], block), missing, "{block}");
    }
    // 100 is 3f 45.
    assert!(lowered(&[100], "3f 45 82").is_ok());
    // Lowered and raised again between two blocks: the smallest must be
    // signalled, then the final one may follow.
    assert!(lowered(&[0, 4096], "20 3f e1 1f").is_ok());
    assert_eq!(lowered(&[0, 4096], "3f e1 1f"), missing);
    // A higher setting asks for nothing.
    assert!(lowered(&[65_536], "82").is_ok());
}

// plan: G9
// spec: RFC7541:7.3:3
// A large entry referenced many times: the fields stop at the limit, the
// table is as the peer expects and the next block decodes.
#[test]
fn g9_the_header_list_is_capped_and_the_connection_goes_on() {
    let value = vec![b'v'; 4000];
    let mut block = literal(b"a", &value);
    block.extend(std::iter::repeat_n(0xbe, 100));
    block.extend(literal(b"b", b"after"));
    let mut decoder = Decoder::new();
    let (size, fields) = decode_sized(&mut decoder, &block).unwrap();
    assert_eq!(size, ListSize::TooLarge);
    // 4033 each: four fit below 16,384.
    assert_eq!(fields.len(), 4);
    assert_eq!(decode(&mut decoder, &[0xbe]), Ok(owned(&[("b", "after")])));
}

// plan: G9
// spec: none
// Plan A7: a list of 16,383 octets passes and one of 16,384 does not.
#[test]
fn g9_the_limit_is_as_today() {
    assert_eq!(limits::MAX_HEADER_LIST_SIZE, 16_384);
    let size = |value: usize| {
        let block = literal(b"a", &vec![b'v'; value]);
        decode_sized(&mut Decoder::new(), &block).unwrap().0
    };
    assert_eq!(size(16_383 - 33), ListSize::Within);
    assert_eq!(size(16_384 - 33), ListSize::TooLarge);
}

// plan: G9
// spec: RFC7541:4.4:4
// A coded string longer than both the list limit and the table is not kept;
// indexing it still empties the table.
#[test]
fn g9_an_oversized_coded_string_keeps_the_tables_in_step() {
    let mut huge = bytes::BytesMut::new();
    fsfast_http_proto::hpack::huffman::encode(&vec![b'a'; 20_000], &mut huge);
    for (form, left) in [(0x40, 0), (0x00, 1)] {
        let mut block = bytes::BytesMut::from(&[form, 1, b'n'][..]);
        fsfast_http_proto::hpack::primitive::encode_integer(
            &mut block,
            0x80,
            7,
            u32::try_from(huge.len()).unwrap(),
        );
        block.extend_from_slice(&huge);
        let mut decoder = Decoder::new();
        decode(&mut decoder, &literal(b"a", b"b")).unwrap();
        let (size, fields) = decode_sized(&mut decoder, &block).unwrap();
        assert_eq!((size, fields), (ListSize::TooLarge, vec![]));
        assert_eq!(decoder.table().len(), left);
    }
}

// plan: G6
// spec: none
// After an error the two tables may differ: every later block fails too.
#[test]
fn g6_an_error_is_final() {
    let mut decoder = Decoder::new();
    assert_eq!(decode(&mut decoder, &[0x80]), Err(DecodeError::Index));
    assert_eq!(decode(&mut decoder, &[0x82]), Err(DecodeError::Index));
}

// plan: G3
// spec: RFC7541:5.2:5
// A raw string is a slice of the block, not a copy; a table entry is a copy,
// so the table pins no block.
#[test]
fn g3_raw_strings_are_not_copied() {
    let block = Bytes::from(hex("00 01 61 03 78 79 7a"));
    let mut seen = Vec::new();
    Decoder::new()
        .decode(&block, |f| seen.push(f.value))
        .unwrap();
    assert_eq!(seen[0].as_ptr(), block[4..].as_ptr());
}
