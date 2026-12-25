//! The encoder.

use bytes::{Bytes, BytesMut};

use super::primitive::encode_integer;
use super::table::{DynamicTable, ENTRY_OVERHEAD, STATIC_TABLE, static_name};
use super::{huffman, limits};

/// How a field may use the dynamic table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Indexing {
    /// The encoder decides: an index where the table has the field; else a
    /// literal that is indexed, unless its value rarely repeats or it does
    /// not fit the table.
    #[default]
    Auto,
    /// As `Auto`, but a literal is indexed also if its value rarely repeats.
    Incremental,
    /// A literal that does not enter the table (RFC 7541, 6.2.2).
    Without,
    /// A secret: a literal marked never indexed (6.2.3), also when the table
    /// holds an equal field.
    Never,
}

/// Whether the encoder uses the Huffman code for a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HuffmanUse {
    /// When it is shorter.
    #[default]
    Shorter,
    /// Always.
    Always,
    /// Never.
    Never,
}

/// One field to encode. The name is in lower case (RFC 9113, 8.2.1).
#[derive(Debug, Clone, Copy)]
pub struct FieldRef<'a> {
    /// The name.
    pub name: &'a [u8],
    /// The value.
    pub value: &'a [u8],
    /// How it may be compressed. The names of [`is_sensitive_name`] are
    /// never indexed whatever this says.
    pub indexing: Indexing,
}

impl<'a> FieldRef<'a> {
    /// A field with [`Indexing::Auto`].
    #[must_use]
    pub fn new(name: &'a [u8], value: &'a [u8]) -> Self {
        FieldRef {
            name,
            value,
            indexing: Indexing::Auto,
        }
    }
}

/// The names whose values are credentials or keys (RFC 7541, 7.1.3).
#[must_use]
pub fn is_sensitive_name(name: &[u8]) -> bool {
    const NAMES: [&str; 5] = [
        "authorization",
        "proxy-authorization",
        "cookie",
        "x-amz-security-token",
        "x-ms-copy-source-authorization",
    ];
    const PREFIXES: [&str; 4] = [
        "x-amz-server-side-encryption-customer-key",
        "x-amz-copy-source-server-side-encryption-customer-key",
        "x-goog-encryption-key",
        "x-ms-encryption-key",
    ];
    NAMES
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n.as_bytes()))
        || PREFIXES.iter().any(|p| {
            name.get(..p.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(p.as_bytes()))
        })
}

/// Names whose values rarely repeat: indexing them only evicts others.
fn rarely_repeats(name: &[u8]) -> bool {
    matches!(
        name,
        b":path" | b"content-length" | b"range" | b"date" | b"etag"
    )
}

/// The dynamic table and settings of one direction of a connection.
#[derive(Debug)]
pub struct Encoder {
    table: DynamicTable,
    /// The maximum the decoder knows of.
    signalled: usize,
    /// The smallest maximum since the last block.
    low: usize,
    huffman: HuffmanUse,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    /// An encoder of a new connection, with a table of 4096 octets.
    #[must_use]
    pub fn new() -> Self {
        Self::with_table_size(limits::DEFAULT_TABLE_SIZE)
    }

    /// An encoder whose decoder starts with a table of `size` octets, so
    /// that no update is written for it.
    #[must_use]
    pub fn with_table_size(size: u32) -> Self {
        let size = capped(size);
        Encoder {
            table: DynamicTable::new(size),
            signalled: size,
            low: size,
            huffman: HuffmanUse::Shorter,
        }
    }

    /// Chooses when strings are Huffman-coded.
    pub fn set_huffman(&mut self, huffman: HuffmanUse) {
        self.huffman = huffman;
    }

    /// Takes the peer's `SETTINGS_HEADER_TABLE_SIZE`. The table uses the
    /// smaller of it and [`limits::MAX_ENCODER_TABLE`], and the next block
    /// says so.
    pub fn set_peer_max_table_size(&mut self, size: u32) {
        let size = capped(size);
        self.low = self.low.min(size);
        self.table.set_max(size);
    }

    /// The dynamic table.
    #[must_use]
    pub fn table(&self) -> &DynamicTable {
        &self.table
    }

    /// Appends the header block of `fields`, in their order, to `out`.
    pub fn encode<'a>(
        &mut self,
        fields: impl IntoIterator<Item = FieldRef<'a>>,
        out: &mut BytesMut,
    ) {
        self.size_updates(out);
        for field in fields {
            self.field(field, out);
        }
    }

    /// 4.2: the smallest size since the last block, if it was below both the
    /// old and the new one, then the new one.
    fn size_updates(&mut self, out: &mut BytesMut) {
        let now = self.table.max_size();
        let lowered = self.low < self.signalled && self.low < now;
        if lowered {
            size_update(out, self.low);
        }
        if lowered || now != self.signalled {
            size_update(out, now);
        }
        self.signalled = now;
        self.low = now;
    }

    fn field(&mut self, field: FieldRef<'_>, out: &mut BytesMut) {
        let FieldRef {
            name,
            value,
            mut indexing,
        } = field;
        if is_sensitive_name(name) {
            indexing = Indexing::Never;
        }
        // The index of an equal field, and of an equal name.
        let mut same = None;
        let mut named = static_name(name);
        if let Some(first) = named {
            // Entries of one name are consecutive.
            same = STATIC_TABLE
                .iter()
                .enumerate()
                .skip(first - 1)
                .take_while(|(_, (n, _))| *n == name)
                .find(|(_, (_, v))| *v == value)
                .map(|(i, _)| i + 1);
        }
        if same.is_none() {
            for (i, (n, v)) in self.table.iter().enumerate() {
                if n != name {
                    continue;
                }
                let index = STATIC_TABLE.len() + 1 + i;
                named = named.or(Some(index));
                if v == value {
                    same = Some(index);
                    break;
                }
            }
        }
        if let (Some(index), true) = (same, indexing != Indexing::Never) {
            encode_integer(out, 0x80, 7, wire(index));
            return;
        }
        let fits = name.len() + value.len() + ENTRY_OVERHEAD <= self.table.max_size();
        let insert = fits
            && match indexing {
                Indexing::Auto => !rarely_repeats(name),
                Indexing::Incremental => true,
                Indexing::Without | Indexing::Never => false,
            };
        let (pattern, prefix) = match indexing {
            _ if insert => (0x40, 6),
            Indexing::Never => (0x10, 4),
            _ => (0x00, 4),
        };
        encode_integer(out, pattern, prefix, wire(named.unwrap_or(0)));
        if named.is_none() {
            self.string(name, out);
        }
        self.string(value, out);
        if insert {
            // A static name is not copied.
            let name = match static_name(name).and_then(|i| STATIC_TABLE.get(i - 1)) {
                Some(&(known, _)) => Bytes::from_static(known),
                None => Bytes::copy_from_slice(name),
            };
            self.table.insert(name, Bytes::copy_from_slice(value));
        }
    }

    fn string(&self, s: &[u8], out: &mut BytesMut) {
        let coded = match self.huffman {
            HuffmanUse::Never => None,
            HuffmanUse::Always => Some(huffman::encoded_len(s)),
            HuffmanUse::Shorter => Some(huffman::encoded_len(s)).filter(|&n| n < s.len()),
        };
        // Lengths above 2^32-1 do not occur in a field.
        match coded {
            Some(len) => {
                out.reserve(len + 8);
                encode_integer(out, 0x80, 7, wire(len));
                huffman::encode(s, out);
            }
            None => {
                out.reserve(s.len() + 8);
                encode_integer(out, 0, 7, wire(s.len()));
                out.extend_from_slice(s);
            }
        }
    }
}

fn size_update(out: &mut BytesMut, size: usize) {
    encode_integer(out, 0x20, 5, wire(size));
}

fn capped(size: u32) -> usize {
    usize::try_from(size.min(limits::MAX_ENCODER_TABLE)).unwrap_or(0)
}

fn wire(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
