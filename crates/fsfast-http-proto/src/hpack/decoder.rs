//! The decoder.

use bytes::{Bytes, BytesMut};

use super::primitive::decode_integer;
use super::table::{DynamicTable, ENTRY_OVERHEAD, STATIC_TABLE};
use super::{DecodeError, huffman, limits};

/// One decoded field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The name, as received.
    pub name: Bytes,
    /// The value, as received.
    pub value: Bytes,
}

/// Whether a block's header list stayed within the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListSize {
    /// Every field was handed to the caller.
    Within,
    /// The list reached the limit: the fields from there on were not handed
    /// out. The tables are as the peer's encoder expects them, so only this
    /// request fails.
    TooLarge,
}

/// The dynamic table and settings of one direction of a connection.
#[derive(Debug)]
pub struct Decoder {
    table: DynamicTable,
    /// The largest size update we accept: our acknowledged setting.
    allowed: usize,
    /// Set when `allowed` fell below the table's size: the next block must
    /// begin with an update of at most this.
    update_due: Option<usize>,
    max_list: usize,
    /// Where Huffman-coded strings are decoded to, so that the strings of a
    /// block share an allocation.
    arena: BytesMut,
    failed: Option<DecodeError>,
}

/// The arena grows by at least this.
const ARENA: usize = 4096;

/// A string of a block: its octets, or only the knowledge that there are
/// more than any table entry or header list may hold.
type Decoded = Option<Bytes>;

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The state of the block being read.
struct Block<F> {
    field: F,
    size: usize,
    too_large: bool,
}

impl<F: FnMut(Field)> Block<F> {
    // By value: a reference count is not taken only to be given back.
    fn emit(&mut self, max: usize, name: Bytes, value: Bytes) {
        if self.too_large {
            return;
        }
        self.size = self
            .size
            .saturating_add(name.len() + value.len() + ENTRY_OVERHEAD);
        if self.size >= max {
            self.too_large = true;
            return;
        }
        (self.field)(Field { name, value });
    }
}

impl Decoder {
    /// A decoder of a new connection: a table of
    /// [`limits::DEFAULT_TABLE_SIZE`], a list limit of
    /// [`limits::MAX_HEADER_LIST_SIZE`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_table_size(limits::DEFAULT_TABLE_SIZE)
    }

    /// A decoder whose peer already knows a table size of `size`.
    #[must_use]
    pub fn with_table_size(size: u32) -> Self {
        let size = to_usize(size);
        Decoder {
            table: DynamicTable::new(size),
            allowed: size,
            update_due: None,
            max_list: limits::MAX_HEADER_LIST_SIZE,
            arena: BytesMut::new(),
            failed: None,
        }
    }

    /// Refuses header lists of `max` octets or more (name + value + 32 per
    /// field).
    pub fn set_max_header_list_size(&mut self, max: usize) {
        self.max_list = max;
    }

    /// Takes our `SETTINGS_HEADER_TABLE_SIZE`. Call this when the peer
    /// acknowledges it, not when it is sent.
    pub fn set_max_table_size(&mut self, size: u32) {
        let size = to_usize(size);
        self.allowed = size;
        if size < self.table.max_size() {
            self.update_due = Some(self.update_due.map_or(size, |due| due.min(size)));
        }
    }

    /// The dynamic table.
    #[must_use]
    pub fn table(&self) -> &DynamicTable {
        &self.table
    }

    /// Decodes one whole header block, calling `field` for each field in
    /// block order.
    ///
    /// Raw strings are slices of `block`; a field kept by the caller keeps
    /// the block's memory alive. After an error the decoder returns that
    /// error for every block: the two tables no longer agree.
    pub fn decode(
        &mut self,
        block: &Bytes,
        field: impl FnMut(Field),
    ) -> Result<ListSize, DecodeError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let mut state = Block {
            field,
            size: 0,
            too_large: false,
        };
        match self.run(block, &mut state) {
            Ok(()) if state.too_large => Ok(ListSize::TooLarge),
            Ok(()) => Ok(ListSize::Within),
            Err(error) => {
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    fn run<F: FnMut(Field)>(
        &mut self,
        block: &Bytes,
        state: &mut Block<F>,
    ) -> Result<(), DecodeError> {
        let mut src: &[u8] = block;
        let mut updates = 0;
        let mut fields = false;
        while let Some(&first) = src.first() {
            if first & 0xe0 == 0x20 {
                // 6.3: dynamic table size update.
                if fields || updates == 2 {
                    return Err(DecodeError::TableSizeUpdatePosition);
                }
                updates += 1;
                let size = to_usize(decode_integer(&mut src, 5)?);
                if size > self.allowed {
                    return Err(DecodeError::TableSizeAboveLimit);
                }
                if self.update_due.is_some_and(|due| size > due) {
                    return Err(DecodeError::TableSizeUpdateMissing);
                }
                self.update_due = None;
                self.table.set_max(size);
                continue;
            }
            if self.update_due.is_some() {
                return Err(DecodeError::TableSizeUpdateMissing);
            }
            fields = true;
            if first & 0x80 != 0 {
                // 6.1: indexed field.
                let index = decode_integer(&mut src, 7)?;
                let (name, value) = self.entry(index)?;
                state.emit(self.max_list, name, value);
            } else {
                // 6.2: literal, with indexing (01), without (0000) or never
                // indexed (0001).
                let index_it = first & 0x40 != 0;
                let index = decode_integer(&mut src, if index_it { 6 } else { 4 })?;
                self.literal(block, &mut src, index, index_it, state)?;
            }
        }
        if self.update_due.is_some() {
            return Err(DecodeError::TableSizeUpdateMissing);
        }
        Ok(())
    }

    fn literal<F: FnMut(Field)>(
        &mut self,
        block: &Bytes,
        src: &mut &[u8],
        index: u32,
        index_it: bool,
        state: &mut Block<F>,
    ) -> Result<(), DecodeError> {
        // The name is taken (a reference count) before anything is evicted
        // (4.4). `owned` says whether it may be kept by the table.
        let (name, owned) = if index == 0 {
            (self.string(block, src)?, false)
        } else {
            (Some(self.entry(index)?.0), true)
        };
        let value = self.string(block, src)?;
        let (Some(mut name), Some(mut value)) = (name, value) else {
            // Longer than the header list and longer than the table: the
            // list is over, and indexing it empties the table (4.4).
            state.too_large = true;
            if index_it {
                self.table.clear();
            }
            return Ok(());
        };
        if index_it {
            // A copy, so that the table pins neither the block nor the
            // arena.
            if name.len() + value.len() + ENTRY_OVERHEAD <= self.table.max_size() {
                if !owned {
                    name = Bytes::copy_from_slice(&name);
                }
                value = Bytes::copy_from_slice(&value);
            }
            state.emit(self.max_list, name.clone(), value.clone());
            self.table.insert(name, value);
        } else {
            state.emit(self.max_list, name, value);
        }
        Ok(())
    }

    fn entry(&self, index: u32) -> Result<(Bytes, Bytes), DecodeError> {
        let index = to_usize(index);
        let at = index.checked_sub(1).ok_or(DecodeError::Index)?;
        if let Some(&(name, value)) = STATIC_TABLE.get(at) {
            return Ok((Bytes::from_static(name), Bytes::from_static(value)));
        }
        self.table
            .get(at - STATIC_TABLE.len())
            .cloned()
            .ok_or(DecodeError::Index)
    }

    /// 5.2: a string literal.
    fn string(&mut self, block: &Bytes, src: &mut &[u8]) -> Result<Decoded, DecodeError> {
        let coded = src.first().is_some_and(|b| b & 0x80 != 0);
        let len = to_usize(decode_integer(src, 7)?);
        let (octets, rest) = src.split_at_checked(len).ok_or(DecodeError::Truncated)?;
        *src = rest;
        if !coded {
            return Ok(Some(block.slice_ref(octets)));
        }
        // What is longer than this is neither handed out nor kept.
        let max = self.max_list.max(self.table.max_size());
        // The shortest code has 5 bits.
        let room = octets.len().saturating_mul(8) / 5;
        let room = room.min(max);
        if self.arena.capacity() < room {
            self.arena.reserve(room.max(ARENA));
        }
        let fits = huffman::decode(octets, max, &mut self.arena)?;
        let string = self.arena.split().freeze();
        Ok(fits.then_some(string))
    }
}

fn to_usize(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}
