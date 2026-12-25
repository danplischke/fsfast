//! Pinned storage for many futures of one type, without `unsafe`.

use std::pin::Pin;

use pin_project_lite::pin_project;

/// Futures per block.
const BLOCK: usize = 8;

/// Futures up to this size are stored [`BLOCK`] to an allocation. A larger
/// one gets its own: a block of them would waste memory in a small set, and
/// next to moving such a future the allocation costs little.
const BLOCK_MAX: usize = 512;

pin_project! {
    /// [`BLOCK`] slots in one allocation. Named fields and not an array,
    /// because a pinned array cannot be projected to an element without
    /// `unsafe`.
    struct Block<F> {
        #[pin] a: Option<F>,
        #[pin] b: Option<F>,
        #[pin] c: Option<F>,
        #[pin] d: Option<F>,
        #[pin] e: Option<F>,
        #[pin] f: Option<F>,
        #[pin] g: Option<F>,
        #[pin] h: Option<F>,
    }
}

impl<F> Block<F> {
    fn new() -> Self {
        Block {
            a: None,
            b: None,
            c: None,
            d: None,
            e: None,
            f: None,
            g: None,
            h: None,
        }
    }

    /// The slot `i % BLOCK`.
    fn slot(self: Pin<&mut Self>, i: usize) -> Pin<&mut Option<F>> {
        let this = self.project();
        match i % BLOCK {
            0 => this.a,
            1 => this.b,
            2 => this.c,
            3 => this.d,
            4 => this.e,
            5 => this.f,
            6 => this.g,
            _ => this.h,
        }
    }
}

/// Numbered slots, each empty or with a pinned future. A slot keeps its
/// memory when it is emptied.
pub(super) struct Slab<F> {
    store: Store<F>,
}

enum Store<F> {
    Blocks(Vec<Pin<Box<Block<F>>>>),
    Single(Vec<Pin<Box<Option<F>>>>),
}

impl<F> Slab<F> {
    pub(super) fn new() -> Self {
        let store = if size_of::<F>() <= BLOCK_MAX {
            Store::Blocks(Vec::new())
        } else {
            Store::Single(Vec::new())
        };
        Slab { store }
    }

    /// The slot `i`, if it was ever used.
    fn slot(&mut self, i: usize) -> Option<Pin<&mut Option<F>>> {
        match &mut self.store {
            Store::Blocks(blocks) => Some(blocks.get_mut(i / BLOCK)?.as_mut().slot(i)),
            Store::Single(slots) => Some(slots.get_mut(i)?.as_mut()),
        }
    }

    /// The future in slot `i`.
    pub(super) fn get(&mut self, i: usize) -> Option<Pin<&mut F>> {
        self.slot(i)?.as_pin_mut()
    }

    /// Put `future` into slot `i`: an empty one, or the first unused one.
    pub(super) fn insert(&mut self, i: usize, future: F) {
        match &mut self.store {
            Store::Blocks(blocks) if i / BLOCK == blocks.len() => {
                blocks.push(Box::pin(Block::new()));
            }
            Store::Single(slots) if i == slots.len() => {
                slots.push(Box::pin(Some(future)));
                return;
            }
            _ => {}
        }
        if let Some(mut slot) = self.slot(i) {
            slot.set(Some(future));
        } else {
            debug_assert!(false, "slot {i} is past the first unused one");
        }
    }

    /// Drop the future in slot `i` where it is.
    pub(super) fn remove(&mut self, i: usize) {
        if let Some(mut slot) = self.slot(i) {
            slot.set(None);
        }
    }
}
