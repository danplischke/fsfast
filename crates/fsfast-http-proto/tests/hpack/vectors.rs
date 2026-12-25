//! G3: all of Appendix C.2 to C.6, parsed from the text.

use fsfast_http_proto::hpack::{Decoder, Encoder, FieldRef, HuffmanUse, Indexing};

use crate::spec::section;
use crate::{Fields, decode, encode, hex, table};

struct Example {
    block: Vec<u8>,
    fields: Fields,
    table: Fields,
    size: usize,
}

fn field(line: &str) -> (Vec<u8>, Vec<u8>) {
    // A pseudo-header starts with the colon that ends other names.
    let at = line[1..].find(": ").expect(line) + 1;
    (line[..at].into(), line[at + 2..].into())
}

/// The lines of the list that follows `heading`.
fn list(text: &str, heading: &str) -> Fields {
    text.split_once(heading)
        .expect(heading)
        .1
        .lines()
        .map(str::trim)
        .skip_while(|l| l.is_empty())
        .take_while(|l| !l.is_empty() && !l.starts_with("Hex dump"))
        .map(field)
        .collect()
}

fn example(from: &str, to: &str) -> Example {
    let text = section(from, to);
    let dump = text.split_once("Hex dump of encoded data:").unwrap().1;
    let dump = dump.split_once("Decoding process:").unwrap().0;
    let block = dump
        .lines()
        .filter_map(|l| l.split_once('|'))
        .flat_map(|(octets, _)| hex(octets))
        .collect();
    let after = text
        .split_once("(after decoding):")
        .expect("a table state")
        .1
        .split_once("Decoded header list:")
        .unwrap()
        .0;
    // `[  1] (s =  55) name: value`, a long value going on in the next line.
    let mut entries: Vec<(usize, String)> = Vec::new();
    let mut size = 0;
    for line in after.lines().map(str::trim) {
        if let Some(total) = line.strip_prefix("Table size:") {
            size = total.trim().parse().unwrap();
        } else if line.starts_with('[') {
            let (_, rest) = line.split_once("(s =").unwrap();
            let (of, entry) = rest.split_once(") ").unwrap();
            entries.push((of.trim().parse().unwrap(), entry.to_owned()));
        } else if !line.is_empty() && line != "empty." {
            let last = &mut entries.last_mut().unwrap().1;
            last.push(' ');
            last.push_str(line);
        }
    }
    let table: Fields = entries
        .iter()
        .map(|(of, entry)| {
            let (name, value) = field(entry);
            assert_eq!(name.len() + value.len() + 32, *of, "{entry}");
            (name, value)
        })
        .collect();
    Example {
        block,
        fields: list(text, "Decoded header list:"),
        table,
        size,
    }
}

/// Decodes the examples in sequence on one connection, and has one encoder
/// produce the same octets when told to choose as the text does.
fn run(examples: &[Example], table_size: u32, huffman: HuffmanUse, indexing: &[Indexing]) {
    let mut decoder = Decoder::with_table_size(table_size);
    let mut encoder = Encoder::with_table_size(table_size);
    encoder.set_huffman(huffman);
    for (n, example) in examples.iter().enumerate() {
        assert_eq!(
            decode(&mut decoder, &example.block),
            Ok(example.fields.clone()),
            "example {n}"
        );
        assert_eq!(table(decoder.table()), example.table, "example {n}");
        assert_eq!(decoder.table().size(), example.size, "example {n}");
        let fields: Vec<FieldRef<'_>> = example
            .fields
            .iter()
            .enumerate()
            .map(|(i, (name, value))| FieldRef {
                name,
                value,
                indexing: *indexing.get(i).unwrap_or(&Indexing::Incremental),
            })
            .collect();
        assert_eq!(encode(&mut encoder, &fields), example.block, "example {n}");
        assert_eq!(table(encoder.table()), example.table, "example {n}");
    }
}

// plan: G3
// spec: RFC7541:C.2.1:1 RFC7541:6.2.1:3 RFC7541:4.1:2
// RFC 7541, C.2.1.
#[test]
fn g3_c_2_1_a_literal_with_indexing() {
    let e = example("C.2.1.", "C.2.2.");
    assert_eq!(e.size, 55);
    run(&[e], 4096, HuffmanUse::Never, &[]);
}

// plan: G3
// spec: RFC7541:C.2.2:1 RFC7541:6.2.2:2
// RFC 7541, C.2.2.
#[test]
fn g3_c_2_2_a_literal_without_indexing() {
    let e = example("C.2.2.", "C.2.3.");
    run(&[e], 4096, HuffmanUse::Never, &[Indexing::Without]);
}

// plan: G3
// spec: RFC7541:C.2.3:1 RFC7541:6.2.3:4
// RFC 7541, C.2.3.
#[test]
fn g3_c_2_3_a_literal_never_indexed() {
    let e = example("C.2.3.", "C.2.4.");
    run(&[e], 4096, HuffmanUse::Never, &[Indexing::Never]);
}

// plan: G3
// spec: RFC7541:C.2.4:1 RFC7541:6.1:2
// RFC 7541, C.2.4.
#[test]
fn g3_c_2_4_an_indexed_field() {
    let e = example("C.2.4.", "C.3.  ");
    assert_eq!(e.block, [0x82]);
    run(&[e], 4096, HuffmanUse::Never, &[]);
}

// plan: G3
// spec: RFC7541:C.3:1 RFC7541:C.3.1:1 RFC7541:C.3.2:1 RFC7541:C.3.3:1
// spec: RFC7541:2.1:1 RFC7541:2.1:2 RFC7541:2.3.2:2 RFC7541:2.3.3:2
// spec: RFC7541:2.3.3:3 RFC7541:3.2:2 RFC7541:6.2.1:2
// spec: RFC7541:2.4:2 RFC7541:3.1:1 RFC7541:3.1:2 RFC7541:3.2:1
// RFC 7541, C.3: three requests on one connection.
#[test]
fn g3_c_3_requests_without_huffman() {
    let e = [
        example("C.3.1.", "C.3.2."),
        example("C.3.2.", "C.3.3."),
        example("C.3.3.", "C.4.  "),
    ];
    assert_eq!(e.each_ref().map(|e| e.size), [57, 110, 164]);
    run(&e, 4096, HuffmanUse::Never, &[]);
}

// plan: G3
// spec: RFC7541:C.4:1 RFC7541:C.4.1:1 RFC7541:C.4.2:1 RFC7541:C.4.3:1
// RFC 7541, C.4: the same requests with Huffman, which is shorter for every
// string there.
#[test]
fn g3_c_4_requests_with_huffman() {
    let e = [
        example("C.4.1.", "C.4.2."),
        example("C.4.2.", "C.4.3."),
        example("C.4.3.", "C.5.  "),
    ];
    assert_eq!(e.each_ref().map(|e| e.size), [57, 110, 164]);
    run(&e, 4096, HuffmanUse::Shorter, &[]);
}

// plan: G3
// spec: RFC7541:C.5:1 RFC7541:C.5.1:1 RFC7541:C.5.2:1 RFC7541:C.5.3:1
// spec: RFC7541:4.4:1 RFC7541:3.2:5
// RFC 7541, C.5: three responses with a table of 256 octets.
#[test]
fn g3_c_5_responses_without_huffman_evict() {
    let e = [
        example("C.5.1.", "C.5.2."),
        example("C.5.2.", "C.5.3."),
        example("C.5.3.", "C.6.  "),
    ];
    assert_eq!(e.each_ref().map(|e| e.size), [222, 222, 215]);
    run(&e, 256, HuffmanUse::Never, &[]);
}

// plan: G3
// spec: RFC7541:C.6:1 RFC7541:C.6.1:1 RFC7541:C.6.2:1 RFC7541:C.6.3:1
// spec: RFC7541:4.1:3
// RFC 7541, C.6: the same with Huffman, which the text uses also where it is
// not shorter; sizes and evictions are those of C.5.
#[test]
fn g3_c_6_responses_with_huffman_evict_the_same() {
    let text_end = "Acknowledgments";
    let e = [
        example("C.6.1.", "C.6.2."),
        example("C.6.2.", "C.6.3."),
        example("C.6.3.", text_end),
    ];
    assert_eq!(e.each_ref().map(|e| e.size), [222, 222, 215]);
    run(&e, 256, HuffmanUse::Always, &[]);
}
