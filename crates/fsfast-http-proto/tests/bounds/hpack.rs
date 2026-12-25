//! G9, the memory part: what a header block can make the decoder hold.

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::hpack::primitive::encode_integer;
use fsfast_http_proto::hpack::{Decoder, ListSize, huffman};
use fsfast_testkit::alloc::{installed, measure};

/// The peak of live bytes while `block` is decoded, the fields dropped.
fn peak(block: &Bytes) -> usize {
    assert!(installed());
    let mut decoder = Decoder::new();
    let (size, peak) = measure(|| decoder.decode(block, |_| {}));
    assert_eq!(size, Ok(ListSize::TooLarge));
    peak
}

// plan: G9
// spec: RFC7541:7.3:3
// 4,000 octets referenced 100,000 times would be 400 MB.
#[test]
fn g9_an_hpack_bomb_allocates_no_more_than_the_list() {
    let mut block = BytesMut::from(&[0x40, 1, b'a'][..]);
    encode_integer(&mut block, 0, 7, 4000);
    block.extend_from_slice(&[b'v'; 4000]);
    block.resize(block.len() + 100_000, 0xbe);
    assert!(peak(&block.freeze()) < 32 * 1024);
}

// plan: G9
// spec: RFC7541:7.4:3
// A coded string of 400,000 octets in a block of 250,000: no more than the
// list limit is stored.
#[test]
fn g9_a_huge_coded_string_is_not_stored() {
    let mut coded = BytesMut::new();
    huffman::encode(&vec![b'a'; 400_000], &mut coded);
    let mut block = BytesMut::from(&[0x00, 1, b'n'][..]);
    encode_integer(&mut block, 0x80, 7, u32::try_from(coded.len()).unwrap());
    block.extend_from_slice(&coded);
    assert!(peak(&block.freeze()) < 40 * 1024);
}
