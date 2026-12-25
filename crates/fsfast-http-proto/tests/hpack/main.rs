//! The tests of HPACK (docs/phases/http-client-plan.md, group G).
//!
//! The oracles are the text of RFC 7541, parsed when the tests run, octets
//! written out by hand from it, curl's nghttp2 encoder and the
//! `hpack-test-case` corpus. G7, the differential with the h2 crate, waits
//! for step 3.4c, which adds that dependency.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod corpus;
mod curl;
mod decoder;
mod encoder;
mod integers;
mod measure;
mod spec;
mod strings;
mod vectors;

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::hpack::{DecodeError, Decoder, Encoder, FieldRef, ListSize};

/// Names and values, as text where the test has text.
pub(crate) type Fields = Vec<(Vec<u8>, Vec<u8>)>;

pub(crate) fn owned(fields: &[(&str, &str)]) -> Fields {
    fields
        .iter()
        .map(|(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect()
}

/// Decodes one block, which must be within the list limit.
pub(crate) fn decode(decoder: &mut Decoder, block: &[u8]) -> Result<Fields, DecodeError> {
    let (size, fields) = decode_sized(decoder, block)?;
    assert_eq!(size, ListSize::Within);
    Ok(fields)
}

pub(crate) fn decode_sized(
    decoder: &mut Decoder,
    block: &[u8],
) -> Result<(ListSize, Fields), DecodeError> {
    let mut fields = Fields::new();
    let size = decoder.decode(&Bytes::copy_from_slice(block), |f| {
        fields.push((f.name.to_vec(), f.value.to_vec()));
    })?;
    Ok((size, fields))
}

pub(crate) fn encode(encoder: &mut Encoder, fields: &[FieldRef<'_>]) -> Vec<u8> {
    let mut out = BytesMut::new();
    encoder.encode(fields.iter().copied(), &mut out);
    out.to_vec()
}

pub(crate) fn table(table: &fsfast_http_proto::hpack::DynamicTable) -> Fields {
    let entries: Fields = table
        .iter()
        .map(|(n, v)| (n.to_vec(), v.to_vec()))
        .collect();
    let size: usize = entries.iter().map(|(n, v)| n.len() + v.len() + 32).sum();
    assert_eq!(table.size(), size);
    assert!(size <= table.max_size());
    entries
}

pub(crate) fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert!(digits.len().is_multiple_of(2), "{text}");
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
