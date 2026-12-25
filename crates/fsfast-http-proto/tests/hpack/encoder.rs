//! G8 and the encoder's choices.

use fsfast_http_proto::hpack::{Decoder, Encoder, FieldRef, Indexing, is_sensitive_name, limits};

use crate::{decode, encode, hex, owned, table};

const SECRETS: [&str; 9] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-amz-security-token",
    "x-amz-server-side-encryption-customer-key-md5",
    "x-amz-copy-source-server-side-encryption-customer-key",
    "x-goog-encryption-key-sha256",
    "x-ms-encryption-key",
    "x-ms-copy-source-authorization",
];

// plan: G8
// spec: RFC7541:7.1.3:1 RFC7541:7.1.3:2 RFC7541:7.1.3:6 RFC7541:6.2.3:6
// spec: RFC7541:7.1.2:1
// RFC 7541, 7.1.3: a secret is a never-indexed literal every time, is not in
// the table and is not sent as an index, whatever the caller asks.
#[test]
fn g8_secrets_are_never_indexed() {
    for name in SECRETS {
        assert!(is_sensitive_name(name.as_bytes()), "{name}");
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::new();
        for indexing in [Indexing::Auto, Indexing::Incremental, Indexing::Without] {
            let field = FieldRef {
                name: name.as_bytes(),
                value: b"secret-token",
                indexing,
            };
            let block = encode(&mut encoder, &[field, field]);
            let half = block.len() / 2;
            assert_eq!(block[..half], block[half..]);
            assert_eq!(block[0] & 0xf0, 0x10, "{name}");
            assert!(table(encoder.table()).is_empty());
            let decoded = decode(&mut decoder, &block).unwrap();
            assert_eq!(decoded, owned(&[(name, "secret-token"); 2]));
            assert!(table(decoder.table()).is_empty());
        }
    }
    // authorization is static index 23: 0x1f 0x08.
    let block = encode(
        &mut Encoder::new(),
        &[FieldRef::new(b"authorization", b"x")],
    );
    assert_eq!(block, hex("1f 08 01 78"));
}

// plan: G8
// spec: RFC7541:6.2.3:6
// Marked as a secret although the tables hold an equal field.
#[test]
fn g8_a_marked_field_is_not_sent_as_an_index() {
    let mut encoder = Encoder::new();
    encode(&mut encoder, &[FieldRef::new(b"x-key", b"abc")]);
    for (name, value) in [(&b"x-key"[..], &b"abc"[..]), (b":method", b"GET")] {
        let field = FieldRef {
            name,
            value,
            indexing: Indexing::Never,
        };
        let block = encode(&mut encoder, &[field]);
        assert_eq!(block[0] & 0xf0, 0x10);
        assert_eq!(encoder.table().len(), 1);
    }
}

// plan: G3
// spec: RFC7541:6.2:1 RFC7541:6.2.1:1 RFC7541:7.1.3:7 RFC7541:4.4:3
// What is indexed: fields that repeat are one octet the second time; paths,
// lengths, ranges, dates and tags are not inserted; nor is a field larger
// than the table, which would empty it.
#[test]
fn g3_the_encoders_choice_of_form() {
    let mut encoder = Encoder::new();
    let mut decoder = Decoder::new();
    let repeating = [
        FieldRef::new(b":authority", b"example.com"),
        FieldRef::new(b"user-agent", b"fsfast/1"),
        FieldRef::new(b"x-ms-version", b"2023-11-03"),
    ];
    let first = encode(&mut encoder, &repeating);
    let second = encode(&mut encoder, &repeating);
    assert_eq!(second, [0xc0, 0xbf, 0xbe]);
    for block in [&first, &second] {
        decode(&mut decoder, block).unwrap();
    }
    let rare = [
        FieldRef::new(b":path", b"/a"),
        FieldRef::new(b"content-length", b"5"),
        FieldRef::new(b"range", b"bytes=0-1"),
        FieldRef::new(b"date", b"now"),
        FieldRef::new(b"etag", b"\"x\""),
    ];
    let block = encode(&mut encoder, &rare);
    decode(&mut decoder, &block).unwrap();
    let huge = vec![b'a'; 4096];
    let block = encode(&mut encoder, &[FieldRef::new(b"x-big", &huge)]);
    assert_eq!(block[0], 0x00);
    decode(&mut decoder, &block).unwrap();
    assert_eq!(encoder.table().len(), 3);
    assert_eq!(table(decoder.table()), table(encoder.table()));
}

// plan: G5
// spec: RFC7541:4.2:2 RFC7541:4.2:3 RFC7541:4.2:5 RFC7541:4.2:6
// spec: RFC7541:6.3:4 RFC7541:7.3:2 RFC7541:4.3:1
// Plan 7.8: our table is min(the peer's setting, 4096), and a change is
// signalled at the start of the next block: the smallest, then the last.
#[test]
fn g5_the_encoder_signals_its_table_size() {
    let get = [FieldRef::new(b":method", b"GET")];
    let after = |sizes: &[u32]| {
        let mut encoder = Encoder::new();
        for &size in sizes {
            encoder.set_peer_max_table_size(size);
        }
        let block = encode(&mut encoder, &get);
        assert_eq!(encode(&mut encoder, &get), [0x82], "signalled once");
        block
    };
    assert_eq!(after(&[65_536]), [0x82]);
    assert_eq!(after(&[4096]), [0x82]);
    assert_eq!(after(&[0]), hex("20 82"));
    assert_eq!(after(&[100]), hex("3f 45 82"));
    assert_eq!(after(&[0, 4096]), hex("20 3f e1 1f 82"));
    assert_eq!(after(&[100, 0, 200, 65_536]), hex("20 3f e1 1f 82"));
    assert_eq!(after(&[0, 100]), hex("20 3f 45 82"));

    let mut encoder = Encoder::new();
    let mut decoder = Decoder::new();
    let two = [FieldRef::new(b"a", b"1"), FieldRef::new(b"b", b"2")];
    decode(&mut decoder, &encode(&mut encoder, &two)).unwrap();
    encoder.set_peer_max_table_size(40);
    assert_eq!(table(encoder.table()), owned(&[("b", "2")]));
    decoder.set_max_table_size(40);
    decode(&mut decoder, &encode(&mut encoder, &[])).unwrap();
    assert_eq!(table(decoder.table()), table(encoder.table()));
    // A server that allows nothing gets no entries.
    encoder.set_peer_max_table_size(0);
    let block = encode(&mut encoder, &two);
    assert_eq!(block, hex("20 00 01 61 01 31 00 01 62 01 32"));
    assert!(encoder.table().is_empty());
    assert_eq!(limits::MAX_ENCODER_TABLE, 4096);
}

/// A small generator of repeatable field lists.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

// plan: G3
// spec: RFC7541:2.3.2:5 RFC7541:4.1:1 RFC7541:2.2:1 RFC7541:1.1:1
// spec: RFC7541:1.1:2 RFC7541:5.2:6
// Many blocks with eviction and table size changes: our decoder reads what
// our encoder wrote, the tables stay equal and within their bound. This
// proves agreement only; the vectors and foreign peers prove the format.
#[test]
fn g3_round_trip_over_many_blocks() {
    let mut encoder = Encoder::new();
    let mut decoder = Decoder::new();
    decoder.set_max_header_list_size(usize::MAX);
    let mut state = 0x2545_f491_4f6c_dd1d;
    for block in 0..2000 {
        if block % 37 == 0 {
            let size = (next(&mut state) % 5000) as u32;
            encoder.set_peer_max_table_size(size);
        }
        let fields: Vec<(Vec<u8>, Vec<u8>)> = (0..next(&mut state) % 8)
            .map(|_| {
                let name = match next(&mut state) % 4 {
                    0 => b":path".to_vec(),
                    1 => b"cookie".to_vec(),
                    n => format!("x-{n}-{}", next(&mut state) % 3).into_bytes(),
                };
                let len = (next(&mut state) % 90) as usize;
                let low = next(&mut state).is_multiple_of(2);
                let value = (0..len)
                    .map(|_| {
                        let n = next(&mut state);
                        if low { b'a' + (n % 3) as u8 } else { n as u8 }
                    })
                    .collect();
                (name, value)
            })
            .collect();
        let refs: Vec<_> = fields.iter().map(|(n, v)| FieldRef::new(n, v)).collect();
        let wire = encode(&mut encoder, &refs);
        assert_eq!(decode(&mut decoder, &wire), Ok(fields), "block {block}");
        assert_eq!(table(decoder.table()), table(encoder.table()));
    }
}
