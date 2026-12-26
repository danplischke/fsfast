//! The plaintext of a payload that waits in the SSH transport does not
//! stay behind in freed memory.
//!
//! The tests watch the allocator: every block that is freed is searched
//! for a marker that only the "secret" payload contains. They have a test
//! binary of their own because the allocator is global (and run one at a
//! time: [`ALONE`]), and they live in this crate, not in `fsfast-ssh`,
//! because an allocator needs `unsafe`, which `fsfast-ssh` forbids for all
//! of its targets.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::Instant;

use fsfast_ssh::kex::ecdh::EcdhClient;
use fsfast_ssh::kex::{self, HashAlg, Method, Transcript};
use fsfast_ssh::keys::PrivateKey;
use fsfast_ssh::transport::{
    Config, DEFAULT_MAX_SEND_PAYLOAD, DisconnectReason, Event, Transport, TransportErrorKind,
};

/// What only the secret payload contains. On the stack and in the binary,
/// never in a heap block of the test itself.
const MARKER: [u8; 32] = *b"fsfast/secret-marker/0123456789!";

/// While [`WATCH_K`]: the last 32 bytes of the shared secret K of the key
/// exchange under test, looked for besides the marker.
static K: [AtomicU8; 32] = [const { AtomicU8::new(0) }; 32];
static WATCH_K: AtomicBool = AtomicBool::new(false);
/// Freed blocks that still held the marker, while [`ARMED`].
static LEAKED: AtomicUsize = AtomicUsize::new(0);
/// Blocks looked at, to know that the allocator is in use at all.
static FREED: AtomicUsize = AtomicUsize::new(0);
static ARMED: AtomicBool = AtomicBool::new(false);
/// Blocks handed out to a thread that is [`COUNTING`].
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
/// The allocator is one for the whole binary: one test at a time.
static ALONE: Mutex<()> = Mutex::new(());

thread_local! {
    /// Whether this thread's allocations are counted. Without a
    /// destructor and with a constant start, so that the allocator can
    /// read it at any time.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// Whether the blocks this thread is handed are entered in [`LIVE`].
    static TRACKING: Cell<bool> = const { Cell::new(false) };
}

/// A block that a [`TRACKING`] thread was handed and that is not freed
/// yet: its address (0: the slot is free) and its size.
struct Slot {
    ptr: AtomicUsize,
    len: AtomicUsize,
}

/// The blocks that are alive, so that a test can look into memory that
/// is still in use: a buffer that is kept must not keep a secret either.
static LIVE: [Slot; 4096] = [const {
    Slot {
        ptr: AtomicUsize::new(0),
        len: AtomicUsize::new(0),
    }
}; 4096];
/// How many slots of [`LIVE`] are taken.
static LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// A block could not be entered: the table was full.
static LIVE_OVERFLOW: AtomicBool = AtomicBool::new(false);

fn track(ptr: *mut u8, len: usize) {
    if ptr.is_null() || !TRACKING.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    for slot in &LIVE {
        if slot
            .ptr
            .compare_exchange(0, ptr as usize, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            slot.len.store(len, Ordering::SeqCst);
            LIVE_COUNT.fetch_add(1, Ordering::SeqCst);
            return;
        }
    }
    LIVE_OVERFLOW.store(true, Ordering::SeqCst);
}

fn untrack(ptr: *mut u8) {
    if LIVE_COUNT.load(Ordering::SeqCst) == 0 {
        return;
    }
    for slot in &LIVE {
        if slot
            .ptr
            .compare_exchange(ptr as usize, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            LIVE_COUNT.fetch_sub(1, Ordering::SeqCst);
            return;
        }
    }
}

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
        // SAFETY: the caller hands over a live block of `len` bytes, so
        // the pointer is valid for reads of that many. That every byte
        // is initialised is NOT established: `alloc` below hands out
        // zeroed memory, but the owner may since have written a value
        // with padding or a `MaybeUninit` into it, which makes those
        // bytes uninitialised again, and reading them as `u8` is then
        // undefined by the letter of the language. This test binary
        // tolerates that, and only this binary: the bytes are physically
        // there and were physically zeroed, the read only compares them
        // with a marker, a wrong "found" or "not found" on such bytes
        // would be a test failure and nothing else, and an allocator
        // has no other way to look at what a freed block still holds.
        // Miri would report it; the scan is not a pattern for other code.
        let block = unsafe { std::slice::from_raw_parts(ptr, len) };
        let k = WATCH_K
            .load(Ordering::SeqCst)
            .then(|| std::array::from_fn::<u8, 32, _>(|i| K[i].load(Ordering::SeqCst)));
        if block
            .windows(MARKER.len())
            .any(|w| w == MARKER || k.is_some_and(|k| w == k))
        {
            LEAKED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// SAFETY: every method forwards to `System` with the layout it was given;
// `realloc` is `alloc`, copy, `dealloc`, as the trait's default is, so
// that a block that grows is always moved and its old place is looked at.
unsafe impl GlobalAlloc for Scanning {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOCATED.fetch_add(1, Ordering::Relaxed);
        }
        // Zeroed, so that `look` never reads a byte nobody wrote.
        // SAFETY: the caller's layout, passed on unchanged.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        track(ptr, layout.size());
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOCATED.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: the caller's layout, passed on unchanged.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        track(ptr, layout.size());
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` is a live block of `layout.size()` bytes that
        // `alloc` gave out, by the contract of `dealloc`.
        unsafe {
            Self::look(ptr, layout.size());
            untrack(ptr);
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
    WATCH_K.store(false, Ordering::SeqCst);
    ARMED.store(true, Ordering::SeqCst);
    scenario();
    ARMED.store(false, Ordering::SeqCst);
    assert!(
        FREED.load(Ordering::SeqCst) > 0,
        "the allocator saw nothing"
    );
    LEAKED.load(Ordering::SeqCst)
}

/// Runs `scenario` with every block it is handed entered in [`LIVE`], so
/// that [`live_blocks_with_the_marker`] can be asked inside it. The
/// blocks of the scenario must be freed, or not used any more, when it
/// returns.
fn tracked(scenario: impl FnOnce()) {
    LIVE_OVERFLOW.store(false, Ordering::SeqCst);
    TRACKING.with(|c| c.set(true));
    scenario();
    TRACKING.with(|c| c.set(false));
    assert!(!LIVE_OVERFLOW.load(Ordering::SeqCst), "LIVE is too small");
    // What the scenario left alive is forgotten.
    for slot in &LIVE {
        if slot.ptr.swap(0, Ordering::SeqCst) != 0 {
            LIVE_COUNT.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// How many blocks that are alive (handed to this thread since
/// [`tracked`] began, not freed) hold the marker. Only this thread may
/// own them: nothing else frees or writes them while they are read.
fn live_blocks_with_the_marker() -> usize {
    let mut found = 0;
    for slot in &LIVE {
        let ptr = slot.ptr.load(Ordering::SeqCst);
        let len = slot.len.load(Ordering::SeqCst);
        if ptr == 0 || len < MARKER.len() {
            continue;
        }
        // SAFETY: the slot holds a block of `len` bytes that this thread
        // was handed and has not freed (`dealloc` empties the slot
        // first), so the pointer is valid for reads of that many; and the
        // test that calls this runs alone and has given none of its
        // blocks to another thread, so nothing writes them meanwhile. As
        // in `look`, the bytes were zeroed when handed out but a later
        // write of a padded value may have made some of them
        // uninitialised again: reading those as `u8` is tolerated in
        // this test binary only, for the reasons given there.
        let block = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
        if block.windows(MARKER.len()).any(|w| w == MARKER) {
            found += 1;
        }
    }
    found
}

/// How many blocks this thread is handed while `scenario` runs
/// (reallocations included: each is a new block here).
fn allocations(scenario: impl FnOnce()) -> usize {
    ALLOCATED.store(0, Ordering::SeqCst);
    COUNTING.with(|c| c.set(true));
    scenario();
    COUNTING.with(|c| c.set(false));
    ALLOCATED.load(Ordering::SeqCst)
}

/// One packet without encryption, as before the first `SSH_MSG_NEWKEYS`
/// (RFC 4253, section 6): length, padding length, payload, padding.
fn clear_packet(payload: &[u8]) -> Vec<u8> {
    let mut padding = 8 - (5 + payload.len()) % 8;
    if padding < 4 {
        padding += 8;
    }
    let mut out = ((1 + payload.len() + padding) as u32)
        .to_be_bytes()
        .to_vec();
    out.push(padding as u8);
    out.extend_from_slice(payload);
    out.resize(out.len() + padding, 0);
    out
}

fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn string_at(bytes: &[u8], at: usize) -> &[u8] {
    let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    &bytes[at + 4..at + 4 + len]
}

/// Takes every event the transport has; a host key is accepted.
fn pump(transport: &mut Transport) {
    while let Some(event) = transport.poll_event(Instant::now()).unwrap() {
        if matches!(event, Event::HostKey { .. }) {
            transport.accept_host_key().unwrap();
        }
    }
}

/// Plays the server's part of the first key exchange (curve25519-sha256
/// and aes128-gcm, signed with a test key of `fsfast-ssh`), so that the
/// transport sends its `SSH_MSG_NEWKEYS` and what it held back, and is
/// connected afterwards.
///
/// Everything the server says in a first key exchange is sent without
/// encryption, and of the client's output only the unencrypted part is
/// read here: the payloads that follow the client's `SSH_MSG_NEWKEYS`
/// are never decrypted, so the test itself holds no copy of the marker.
/// The output is left in the transport for the caller.
fn complete_key_exchange(transport: &mut Transport) {
    const SERVER_ID: &[u8] = b"SSH-2.0-wipe_test";
    let host_key = PrivateKey::from_bytes(
        include_bytes!("../../fsfast-ssh/tests/data/keys/openssh_ed25519"),
        None,
    )
    .unwrap();
    let mut server_kexinit = vec![20];
    server_kexinit.extend_from_slice(&[0x5a; 16]);
    for list in [
        "curve25519-sha256,kex-strict-s-v00@openssh.com",
        "ssh-ed25519",
        "aes128-gcm@openssh.com",
        "aes128-gcm@openssh.com",
        "hmac-sha2-256",
        "hmac-sha2-256",
        "none",
        "none",
        "",
        "",
    ] {
        put_string(&mut server_kexinit, list.as_bytes());
    }
    server_kexinit.extend_from_slice(&[0; 5]);

    let mut hello = SERVER_ID.to_vec();
    hello.extend_from_slice(b"\r\n");
    hello.extend_from_slice(&clear_packet(&server_kexinit));
    assert_eq!(transport.feed(&hello), hello.len());
    pump(transport);

    // The client's identification line, its KEXINIT and its ECDH init.
    let sent = transport.output().to_vec();
    transport.consume_output(sent.len());
    let line_end = sent.iter().position(|b| *b == b'\n').unwrap();
    let client_id = &sent[..line_end - 1];
    let mut payloads = Vec::new();
    let mut at = line_end + 1;
    while at < sent.len() {
        let len = u32::from_be_bytes(sent[at..at + 4].try_into().unwrap()) as usize;
        let padding = usize::from(sent[at + 4]);
        payloads.push(&sent[at + 5..at + 4 + len - padding]);
        at += 4 + len;
    }
    let client_kexinit = payloads.iter().find(|p| p[0] == 20).unwrap();
    let init = payloads.iter().find(|p| p[0] == 30).unwrap();
    let q_c = string_at(init, 1);

    let ours = EcdhClient::new(Method::Curve25519Sha256).unwrap();
    let q_s = ours.public_key().to_vec();
    let k = ours.finish(q_c).unwrap();
    let blob = host_key.public_key().blob().to_vec();
    let transcript = Transcript {
        client_id,
        server_id: SERVER_ID,
        client_kexinit,
        server_kexinit: &server_kexinit,
        host_key: &blob,
    };
    let h = kex::exchange_hash(HashAlg::Sha256, &transcript, q_c, &q_s, &k).unwrap();
    let signature = host_key.sign("ssh-ed25519", h.as_bytes()).unwrap();
    let mut reply = vec![31];
    put_string(&mut reply, &blob);
    put_string(&mut reply, &q_s);
    put_string(&mut reply, &signature);
    // From here on the client computes K; the test's own copy goes first
    // (`SharedSecret` wipes itself).
    for (slot, byte) in K.iter().zip(&k.encoded()[k.encoded().len() - 32..]) {
        slot.store(*byte, Ordering::SeqCst);
    }
    drop(k);
    WATCH_K.store(ARMED.load(Ordering::SeqCst), Ordering::SeqCst);
    let mut bytes = clear_packet(&reply);
    // SSH_MSG_NEWKEYS, still without encryption.
    bytes.extend_from_slice(&clear_packet(&[21]));
    assert_eq!(transport.feed(&bytes), bytes.len());
    pump(transport);
    assert!(!transport.is_holding_payloads());
}

/// A transport after its first key exchange, with nothing to send.
fn connected() -> Transport {
    let mut transport = Transport::new(Config::default(), Instant::now()).unwrap();
    complete_key_exchange(&mut transport);
    let sent = transport.output().len();
    transport.consume_output(sent);
    transport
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
// The wipe after the held payloads went out at SSH_MSG_NEWKEYS is the
// next test's.
#[test]
fn a_held_payload_is_wiped_before_its_memory_is_freed() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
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

// spec: none
// Security review 2026-12-22, open item 2 (what finding 7's test left
// out): when the key exchange completes, the payloads that were held
// back go out encrypted, right after our SSH_MSG_NEWKEYS (RFC 4253,
// section 7.1), and the buffer that held their plaintext is wiped: a
// small one before it is kept for the next key exchange, a large one
// before it is freed.
#[test]
fn held_payloads_are_wiped_when_they_have_gone_out_at_newkeys() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());

    // Memory that is alive is looked at too: without this the test
    // would pass on a census that sees nothing.
    tracked(|| {
        let block = secret::<100>().to_vec();
        assert_eq!(live_blocks_with_the_marker(), 1);
        let mut block = block;
        block.fill(0);
        assert_eq!(live_blocks_with_the_marker(), 0);
    });

    // Four payloads fit the buffer that is kept for the next key
    // exchange; two hundred make one that is given back.
    for payloads in [4, 200] {
        let leaked = leaks(|| {
            tracked(|| {
                let mut transport = Transport::new(Config::default(), Instant::now()).unwrap();
                for _ in 0..payloads {
                    transport.send_payload(&secret::<3000>()).unwrap();
                }
                assert!(transport.held_payload_bytes() >= payloads * 3000);
                // While they wait they are there, in plaintext.
                assert_eq!(live_blocks_with_the_marker(), 1);

                complete_key_exchange(&mut transport);

                // They are in the output now, as ciphertext, and the
                // connection lives on: the plaintext must be gone now,
                // from the buffer that is kept as from the one that was
                // freed, not only when the transport is dropped.
                assert_eq!(transport.held_payload_bytes(), 0);
                let output = transport.output();
                assert!(output.len() > payloads * 3000);
                assert_eq!(
                    live_blocks_with_the_marker(),
                    0,
                    "{payloads} held payloads went out and their plaintext is still in memory"
                );
                drop(transport);
            });
        });
        assert_eq!(
            leaked, 0,
            "{payloads} held payloads were left in freed memory when they went out"
        );
    }
}

// spec: none
// Security review 2026-12-22, open item 2: `send_payload_with` builds the
// payload in the output buffer and encrypts it there. A `Vec` that grows
// moves to a new block and frees the old one as it is, so a builder that
// appends more than the buffer has room for used to leave the front of
// its payload, in plaintext, in freed memory; so did the room made for
// the padding and the MAC after the payload was written. Now the buffer
// grows only through a path that wipes the plaintext in the block it
// leaves, whatever the builder does: it has no access to the `Vec`.
#[test]
fn a_payload_built_in_the_output_buffer_is_never_left_in_freed_memory() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());

    // Appended in pieces, without reserving, into an output buffer that
    // nobody writes to the socket: it grows from nothing to megabytes
    // while payloads are being built in it.
    let unreserved = leaks(|| {
        let mut transport = connected();
        assert!(!transport.is_holding_payloads());
        for _ in 0..64 {
            transport
                .send_payload_with(|payload| {
                    payload.push(94);
                    payload.put_u32(7);
                    for _ in 0..1000 {
                        payload.extend_from_slice(&MARKER);
                    }
                })
                .unwrap();
        }
        let output = transport.output();
        assert!(output.len() > 64 * 32_000);
        assert!(!output.windows(MARKER.len()).any(|w| w == MARKER));
        drop(transport);
    });
    assert_eq!(
        unreserved, 0,
        "a payload built in the output buffer was left in freed memory"
    );

    // Reserved exactly, as the client's driver does for channel data:
    // the room for the padding and the MAC is made after the payload is
    // written, and that growth must not leave the payload behind either.
    let reserved = leaks(|| {
        let mut transport = connected();
        for _ in 0..64 {
            transport
                .send_payload_with(|payload| {
                    payload.reserve(9 + 1000 * MARKER.len());
                    payload.extend_from_slice(&[94, 0, 0, 0, 7, 0, 0, 125, 0]);
                    for _ in 0..1000 {
                        payload.extend_from_slice(&MARKER);
                    }
                })
                .unwrap();
        }
        drop(transport);
    });
    assert_eq!(
        reserved, 0,
        "a payload built in reserved room was left in freed memory"
    );

    // Far more than was reserved, and far more than a packet takes: the
    // builder asks for 16 bytes and appends half a megabyte. The call
    // fails (the payload is too long), the transport stays usable, and
    // the plaintext that was written is gone: neither in a block the
    // growth freed nor in the part of the buffer behind its end.
    let oversized = leaks(|| {
        tracked(|| {
            let mut transport = connected();
            let error = transport
                .send_payload_with(|payload| {
                    payload.reserve(16);
                    payload.push(94);
                    for _ in 0..16_384 {
                        payload.extend_from_slice(&MARKER);
                    }
                })
                .unwrap_err();
            assert_eq!(error.kind(), TransportErrorKind::Usage);
            assert!(transport.output().is_empty());
            assert_eq!(
                live_blocks_with_the_marker(),
                0,
                "a payload that was refused is still in the output buffer"
            );
            // Usable, and what it sends next is a packet of its own.
            transport.send_payload(&[94, 0, 0, 0, 7]).unwrap();
            assert!(!transport.output().is_empty());
            drop(transport);
        });
    });
    assert_eq!(
        oversized, 0,
        "a payload that was refused was left in freed memory"
    );

    // The same while a key exchange holds payloads back: the payload is
    // built in the transport's scratch buffer.
    let oversized_held = leaks(|| {
        let mut transport = Transport::new(Config::default(), Instant::now()).unwrap();
        assert!(transport.is_holding_payloads());
        let error = transport
            .send_payload_with(|payload| {
                payload.reserve(16);
                payload.push(94);
                for _ in 0..16_384 {
                    payload.extend_from_slice(&MARKER);
                }
            })
            .unwrap_err();
        assert_eq!(error.kind(), TransportErrorKind::Usage);
        assert_eq!(transport.held_payload_bytes(), 0);
        drop(transport);
    });
    assert_eq!(
        oversized_held, 0,
        "a refused payload built during a key exchange was left in freed memory"
    );
}

// spec: none
// fsfast-ssh's own promise (transport module docs, "Cost per packet"),
// kept by the fix of open item 2: once the output buffer has grown to the
// packet size, sending allocates nothing, whether the builder reserves
// or not, and whether the payload is copied in or built in place.
//
// What is counted: allocations through Rust's global allocator, which is
// every allocation of fsfast-ssh's own code and of the Rust crates under
// it. What is not: aws-lc is C and allocates with its own `malloc`
// (OPENSSL_malloc), which does not pass through `GlobalAlloc`, so an
// allocation inside the cipher or the MAC would not be seen here. The
// zero is a statement about our code, not about the whole process.
#[test]
fn sending_allocates_nothing_once_the_buffer_has_grown() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    const DATA: usize = 32 * 1024;
    const { assert!(DATA + 9 <= DEFAULT_MAX_SEND_PAYLOAD) };
    let data = vec![0x5a_u8; DATA];
    let mut copied = vec![94_u8; 9];
    copied.extend_from_slice(&data);
    let mut transport = connected();
    let round = |transport: &mut Transport| {
        transport
            .send_payload_with(|payload| {
                payload.reserve(9 + data.len());
                payload.extend_from_slice(&[94, 0, 0, 0, 7, 0, 0, 128, 0]);
                payload.extend_from_slice(&data);
            })
            .unwrap();
        transport
            .send_payload_with(|payload| {
                payload.push(94);
                payload.put_u32(7);
                payload.put_u32(DATA as u32);
                for piece in data.chunks(1000) {
                    payload.extend_from_slice(piece);
                }
            })
            .unwrap();
        transport.send_payload(&copied).unwrap();
        let sent = transport.output().len();
        assert!(sent > 3 * DATA);
        transport.consume_output(sent);
    };
    // The buffer grows to its size.
    round(&mut transport);
    let allocated = allocations(|| {
        for _ in 0..200 {
            round(&mut transport);
        }
    });
    assert_eq!(allocated, 0, "600 packets of 32 KiB took allocations");
}

// spec: RFC5656:9:11
// RFC 5656, 9: ephemeral values "and any keys derived from shared secrets"
// are "erased from memory when no longer needed": after the key exchange,
// and after the connection is gone, no block that was given back holds the
// shared secret K (curve25519-sha256; the ephemeral private key is held
// inside aws-lc-rs and is not seen by this allocator).
#[test]
fn the_shared_secret_is_wiped_before_its_memory_is_freed() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let leaked = leaks(|| {
        let mut transport = Transport::new(Config::default(), Instant::now()).unwrap();
        complete_key_exchange(&mut transport);
        assert!(transport.session_id().is_some());
        drop(transport);
    });
    assert!(WATCH_K.load(Ordering::SeqCst), "K was not looked for");
    assert_eq!(leaked, 0);
    // The control: a copy of K that is freed as it is, is found.
    let control = leaks(|| {
        WATCH_K.store(true, Ordering::SeqCst);
        let copy: Vec<u8> = K.iter().map(|b| b.load(Ordering::SeqCst)).collect();
        drop(copy);
    });
    WATCH_K.store(false, Ordering::SeqCst);
    assert_eq!(control, 1);
}
