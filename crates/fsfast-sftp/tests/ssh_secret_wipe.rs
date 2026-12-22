//! The plaintext of a payload that waits in the SSH transport does not
//! stay behind in freed memory.
//!
//! The test watches the allocator: every block that is freed is searched
//! for a marker that only the "secret" payload contains. It is alone in
//! its test binary because the allocator is global, and it lives in this
//! crate, not in `fsfast-ssh`, because an allocator needs `unsafe`, which
//! `fsfast-ssh` forbids for all of its targets.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use fsfast_ssh::transport::{Config, DisconnectReason, Transport};

/// What only the secret payload contains. On the stack and in the binary,
/// never in a heap block of the test itself.
const MARKER: [u8; 32] = *b"fsfast/secret-marker/0123456789!";

/// Freed blocks that still held the marker, while [`ARMED`].
static LEAKED: AtomicUsize = AtomicUsize::new(0);
/// Blocks looked at, to know that the allocator is in use at all.
static FREED: AtomicUsize = AtomicUsize::new(0);
static ARMED: AtomicBool = AtomicBool::new(false);

struct Scanning;

impl Scanning {
    /// Looks at a block that is about to be given back.
    ///
    /// # Safety
    ///
    /// `ptr` must be a live block of `len` bytes from this allocator.
    unsafe fn look(ptr: *const u8, len: usize) {
        if !ARMED.load(Ordering::Relaxed) || len < MARKER.len() {
            return;
        }
        FREED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller hands over a live block of `len` bytes, and
        // every byte of it was initialised: `alloc` below hands out
        // zeroed memory only.
        let block = unsafe { std::slice::from_raw_parts(ptr, len) };
        if block.windows(MARKER.len()).any(|w| w == MARKER) {
            LEAKED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// SAFETY: every method forwards to `System` with the layout it was given;
// `realloc` is `alloc`, copy, `dealloc`, as the trait's default is, so
// that a block that grows is always moved and its old place is looked at.
unsafe impl GlobalAlloc for Scanning {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Zeroed, so that `look` never reads a byte nobody wrote.
        // SAFETY: the caller's layout, passed on unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout, passed on unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` is a live block of `layout.size()` bytes that
        // `alloc` gave out, by the contract of `dealloc`.
        unsafe {
            Self::look(ptr, layout.size());
            System.dealloc(ptr, layout);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: by the contract of `realloc`, `ptr` is a live block of
        // `layout`, and `new_size` with its alignment is a valid layout;
        // the copy stays inside both blocks.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            let new = self.alloc(new_layout);
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

#[global_allocator]
static ALLOCATOR: Scanning = Scanning;

/// A payload of `len` bytes with the marker in it: something like
/// `SSH_MSG_USERAUTH_REQUEST` with a password. Built on the stack.
fn secret<const N: usize>() -> [u8; N] {
    let mut payload = [0x2e; N];
    payload[0] = 50;
    payload[8..8 + MARKER.len()].copy_from_slice(&MARKER);
    payload
}

/// Runs `scenario` with the allocator watching and returns how many freed
/// blocks still held the marker.
fn leaks(scenario: impl FnOnce()) -> usize {
    LEAKED.store(0, Ordering::SeqCst);
    FREED.store(0, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    scenario();
    ARMED.store(false, Ordering::SeqCst);
    assert!(
        FREED.load(Ordering::SeqCst) > 0,
        "the allocator saw nothing"
    );
    LEAKED.load(Ordering::SeqCst)
}

// spec: none
// Security review 2026-12-22, finding 7 (RFC 4251, section 9.4.5, asks
// that a password not stay where it can be read): a payload that the
// transport holds back during a key exchange is plaintext in a buffer of
// the transport. The buffer is wiped before its memory goes back to the
// allocator: when it grows, when the payloads are dropped unsent, and
// when the transport is dropped. The same for the buffer in which
// `send_payload_with` builds a payload that cannot be built in place.
//
// Not covered here: the wipe after the held payloads went out at
// SSH_MSG_NEWKEYS, which needs a server to complete a key exchange.
#[test]
fn a_held_payload_is_wiped_before_its_memory_is_freed() {
    // The allocator does find the marker in a block that is freed as it
    // is: without this the test would pass on an allocator that is not in
    // use.
    let control = leaks(|| drop(secret::<100>().to_vec()));
    assert_eq!(control, 1, "the allocator does not see freed blocks");

    // A new transport is in its first key exchange: what is given to it
    // is held back.
    let new = || {
        let transport = Transport::new(Config::default(), Instant::now()).unwrap();
        assert!(transport.is_holding_payloads());
        transport
    };

    // The buffer grows many times while it holds the secret.
    let grown = leaks(|| {
        let mut transport = new();
        transport.send_payload(&secret::<100>()).unwrap();
        for _ in 0..200 {
            transport.send_payload(&secret::<3000>()).unwrap();
        }
        assert!(transport.held_payload_bytes() > 600_000);
        drop(transport);
    });
    assert_eq!(grown, 0, "a held payload was left in freed memory");

    // Built by the caller in the transport's own buffer, in pieces.
    let built = leaks(|| {
        let mut transport = new();
        for _ in 0..20 {
            transport
                .send_payload_with(|payload| {
                    payload.push(50);
                    payload.put_u32(7);
                    for _ in 0..40 {
                        payload.extend_from_slice(&MARKER);
                    }
                })
                .unwrap();
        }
        drop(transport);
    });
    assert_eq!(
        built, 0,
        "a payload built in place was left in freed memory"
    );

    // Dropped unsent: the connection is closed, or fails, while the
    // payloads wait.
    let closed = leaks(|| {
        let mut transport = new();
        transport.send_payload(&secret::<3000>()).unwrap();
        transport
            .disconnect(DisconnectReason::BY_APPLICATION, "")
            .unwrap();
        assert_eq!(transport.held_payload_bytes(), 0);
        drop(transport);
    });
    assert_eq!(closed, 0, "a dropped payload was left in freed memory");
    let failed = leaks(|| {
        let mut transport = new();
        transport.send_payload(&secret::<3000>()).unwrap();
        // A server of protocol version 1: the transport fails.
        transport.feed(b"SSH-1.5-old\r\n");
        transport.poll_event(Instant::now()).unwrap_err();
        assert_eq!(transport.held_payload_bytes(), 0);
        drop(transport);
    });
    assert_eq!(
        failed, 0,
        "a payload of a failed transport was left in freed memory"
    );
}
