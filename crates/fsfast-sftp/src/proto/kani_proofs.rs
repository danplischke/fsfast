//! Kani proof harnesses for the SFTP v3 codec (see
//! `docs/verification/kani.md`, section "SFTP").
//!
//! Compiled only under `cargo kani` (`#[cfg(kani)]`). Every harness feeds
//! bounded symbolic bytes (or symbolic structures) to the codec and proves:
//!
//! * no panic, arithmetic overflow or out-of-bounds access on any input of
//!   up to the stated size (Kani checks these automatically);
//! * count-driven allocations are bounded by the bytes actually present
//!   (`NAME` count, `ATTRS` extended count, `VERSION` extensions);
//! * encode -> decode round trips for structures with both directions;
//! * non-vacuity: each harness has `kani::cover!` points for its success
//!   and error paths, which Kani reports as SATISFIED.
//!
//! The byte bounds are small (CBMC unrolls every loop up to them) but every
//! branch of every decoder is reachable within them: the smallest packet of
//! each kind fits, and length/count fields are fully symbolic `u32`s, so
//! "huge count, short packet" cases are covered.

use bytes::{Bytes, BytesMut};

use super::attrs::{FileAttributes, flags};
use super::fxp;
use super::packet::{Limits, Payload, Reply, Statvfs, Version};
use super::wire::Cursor;

/// Stub for `alloc::fmt::format` (what `format!` expands to): error
/// messages are built with `format!`, and CBMC's encoding of the `core::fmt`
/// machinery (trait objects, padding, integer formatting) dominates every
/// proof (a single harness exceeded 9 GB / 10 min without it). The message
/// text is irrelevant to the properties proved here; `core::fmt` itself is
/// trusted standard-library code. The stub keeps the same signature and
/// returns an empty message.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn fmt_stub(_args: std::fmt::Arguments<'_>) -> String {
    String::new()
}

/// Over-approximating model of `core::str::from_utf8` (used by
/// `String::from_utf8` in the `string_utf8`/`string_lossy` readers) for the
/// decoder harnesses: any input may be accepted or refused. CBMC's encoding
/// of the real validator over symbolic bytes ran out of memory (5.8 GB) even
/// on a 2-byte string. The codec only branches on `Ok`/`Err` and never
/// looks inside the decoded text, so exploring both outcomes for every
/// input is a sound over-approximation for panic freedom and allocation
/// bounds; that exactly the valid encodings are accepted is the standard
/// library's contract (and is covered by the unit and property tests).
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn from_utf8_any_stub(v: &[u8]) -> Result<&str, std::str::Utf8Error> {
    if kani::any() {
        // SAFETY: not sound for non-UTF-8 `v` in general, but the codec
        // only moves the resulting `String` around (never iterates its
        // chars), so an invalid encoding cannot change what is checked.
        Ok(unsafe { std::str::from_utf8_unchecked(v) })
    } else {
        invalid_utf8()
    }
}

/// Exact model of `core::str::from_utf8` restricted to ASCII, for the
/// round-trip harnesses (whose strings are ASCII): ASCII is accepted, any
/// other byte is refused.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn from_utf8_ascii_stub(v: &[u8]) -> Result<&str, std::str::Utf8Error> {
    if v.iter().all(|b| b.is_ascii()) {
        // SAFETY: every byte is ASCII, and ASCII is valid UTF-8.
        Ok(unsafe { std::str::from_utf8_unchecked(v) })
    } else {
        invalid_utf8()
    }
}

/// A `Utf8Error` for the stubs' error branch. The type has no public
/// constructor and the only other source, `from_utf8_mut`, drags the real
/// validator (with its pointer-alignment fast path) into every call site,
/// which alone cost CBMC several GB. The codec never reads the error's
/// fields (it only takes the bytes back out of `FromUtf8Error`).
#[allow(dead_code)] // Used only by the stubs.
fn invalid_utf8() -> Result<&'static str, std::str::Utf8Error> {
    // SAFETY: `Utf8Error` is `{ valid_up_to: usize, error_len: Option<u8> }`;
    // all-zero bytes are a valid value of both fields (0 and `None`), which
    // `mem::zeroed`'s own validity check also enforces.
    Err(unsafe { std::mem::zeroed::<std::str::Utf8Error>() })
}

/// Model of `String::from_utf8_lossy` (only reached on invalid input, for
/// the display-only long name and status message): one replacement
/// character. The real function's `Utf8Chunks` loop is std code.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn from_utf8_lossy_stub(_v: &[u8]) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed("\u{fffd}")
}

/// Stub for `<Bytes as std::ops::Drop>::drop`: leak instead of releasing.
///
/// A `Bytes` drops through a function pointer in its vtable; CBMC resolves
/// every such call to all candidate functions of that signature (static,
/// promotable, shared and owned vtables, with atomics and nested function
/// pointers), and the codec's `Reply`/`Frame` values hold many `Bytes`, so
/// drop glue alone exhausted 6 GB. Leaking is memory safe; it only hides
/// bugs in the `bytes` crate's reference counting, which is not under
/// verification here.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn bytes_drop_stub(_b: &mut Bytes) {}

/// Stub for `<Bytes as std::clone::Clone>::clone` (also used by `slice`/`split_to`):
/// a static `Bytes` over the same memory, for the same reason as
/// [`bytes_drop_stub`].
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn bytes_clone_stub(b: &Bytes) -> Bytes {
    // SAFETY: with `bytes_drop_stub` in force no `Bytes` storage is ever
    // released during a harness, so the memory behind `b` lives for the
    // rest of the (finite) proof run, i.e. it is effectively `'static`.
    let s: &'static [u8] = unsafe { std::mem::transmute::<&[u8], &'static [u8]>(b.as_ref()) };
    Bytes::from_static(s)
}

/// Largest number of elements any single allocation may request in a
/// harness. Every harness input is at most a few dozen bytes, so a decoder
/// that sizes an allocation from the input (as it must) never needs more;
/// a count taken from an unchecked length field (up to `u32::MAX`) does.
const MAX_ALLOC_ELEMS: usize = 96;

/// Stub for `Vec::with_capacity` (also behind `BytesMut::with_capacity`;
/// `<[T]>::to_vec` goes through `with_capacity_in` and is not stubbed, but
/// it only copies bytes that are already present): **asserts the
/// allocation bound** (property (b)) and allocates a fixed capacity of
/// [`MAX_ALLOC_ELEMS`].
///
/// The assertion turns "no over-allocation" into a checked property: if a
/// decoder ever passed an input-controlled count to `with_capacity` before
/// checking it against the remaining bytes, Kani would report this
/// assertion as failed. Allocating a constant capacity (at least the
/// requested one, which is all callers may rely on) also spares CBMC
/// symbolic-size heap objects, which cost it several GB in the NAME and
/// framing harnesses.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn vec_with_capacity_stub<T>(n: usize) -> Vec<T> {
    assert!(
        n <= MAX_ALLOC_ELEMS,
        "allocation sized beyond the input (over-allocation)"
    );
    let mut v = Vec::new();
    // `reserve`, not `reserve_exact`: the latter is stubbed by
    // [`vec_reserve_exact_stub`]. From an empty `Vec` both allocate exactly
    // the requested capacity.
    v.reserve(MAX_ALLOC_ELEMS);
    v
}

/// Stub for `Vec::reserve_exact`: **asserts the allocation bound** like
/// [`vec_with_capacity_stub`], then reserves through `Vec::reserve`.
///
/// The ATTRS decoder sizes its extended-pair vector with
/// `reserve_exact(count)`, not `with_capacity`, so without this stub
/// property (b) was not checked for it: with the `count > remaining / 8`
/// guard deleted, `attrs_extended_count_bounded` still verified (the
/// oversized reservation succeeds in CBMC and the pair loop then fails on
/// the short input, so the functional assertions still held). With this
/// stub that mutation fails on the assertion below.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn vec_reserve_exact_stub<T, A: std::alloc::Allocator>(v: &mut Vec<T, A>, additional: usize) {
    assert!(
        additional <= MAX_ALLOC_ELEMS,
        "reservation sized beyond the input (over-allocation)"
    );
    v.reserve(additional);
}

/// Stub for the private `BytesMut::reserve_inner` (the slow path of
/// `BytesMut::reserve`, which every `put_*` calls): unreachable.
///
/// With [`vec_with_capacity_stub`] every `BytesMut` starts with
/// [`MAX_ALLOC_ELEMS`] bytes of capacity, more than any encoding in these
/// harnesses needs, so the slow path is never taken; Kani proves that by
/// reporting this panic unreachable. Its body (reallocation, reclaiming
/// space, the shared/Arc representation) would otherwise be expanded at
/// every `put_*` call site, which made the encoder harnesses exceed 9 GB.
#[allow(dead_code)] // Used only through `#[kani::stub]`.
fn bytes_mut_reserve_inner_stub(_b: &mut BytesMut, _additional: usize, _allocate: bool) -> bool {
    panic!("encoder outgrew the harness buffer")
}

/// Leak `buf` so it can back a `Bytes::from_static`.
///
/// Every input is a *static* `Bytes`: its clone/drop vtable is trivial,
/// whereas a heap-backed `Bytes` (promotable/shared vtables with atomic
/// reference counts and pointer tagging) costs CBMC several GB of memory
/// even for a four-byte read. The codec only ever slices its input, so the
/// representation does not change what is proved about the codec.
fn leak<const N: usize>(buf: [u8; N]) -> &'static [u8; N] {
    Box::leak(Box::new(buf))
}

/// A static `Bytes` holding a copy of `b` (for encoder output fed back to
/// a decoder).
fn to_static(b: &[u8]) -> Bytes {
    Bytes::from_static(Box::leak(b.to_vec().into_boxed_slice()))
}

/// Symbolic bytes: an array of `N` symbolic bytes cut to a symbolic length.
fn any_bytes<const N: usize>() -> Bytes {
    let buf = leak(kani::any::<[u8; N]>());
    let len: usize = kani::any_where(|l: &usize| *l <= N);
    Bytes::from_static(&buf[..len])
}

/// A fully symbolic big-endian `u32` followed by `0..=N-4` symbolic bytes.
/// Returns the `u32` and the whole buffer.
fn any_prefixed<const N: usize>() -> (u32, Bytes) {
    let buf = leak(kani::any::<[u8; N]>());
    let len: usize = kani::any_where(|l: &usize| *l >= 4 && *l <= N);
    let v = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    (v, Bytes::from_static(&buf[..len]))
}

/// A symbolic `Bytes` of at most `N` bytes, for structure fields.
fn any_field<const N: usize>() -> Bytes {
    any_bytes::<N>()
}

/// A `Bytes` of exactly `N` symbolic bytes, for the round-trip harnesses.
///
/// Field lengths are concrete there: symbolic lengths make every later
/// field land at a symbolic offset of the encoder's buffer, and CBMC ran
/// out of memory (> 9 GB) on such encode -> decode pairs. How the decoders
/// handle every length (and every truncation) is proved by the decoder
/// harnesses above; the round trips prove that the two directions agree.
fn fixed_field<const N: usize>() -> Bytes {
    Bytes::from_static(leak(kani::any::<[u8; N]>()))
}

/// Symbolic attributes: every fixed field independently present or absent
/// with symbolic values, no extended pairs (those are covered separately by
/// [`attrs_roundtrip_extended`]; combining both in one symbolic structure
/// made the encode -> decode harnesses exceed 9 GB in CBMC).
fn any_fixed_attrs() -> FileAttributes {
    FileAttributes {
        size: kani::any(),
        uid_gid: kani::any(),
        permissions: kani::any(),
        times: kani::any(),
        extended: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// (a) Primitive readers.
// ---------------------------------------------------------------------------

/// `Cursor` primitives: any sequence of reads over any short buffer never
/// panics, and `remaining()` only decreases by exactly what was consumed.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(4)]
fn cursor_primitives_total() {
    let input = any_bytes::<8>();
    let total = input.len();
    let mut c = Cursor::new(input);
    for _ in 0..3 {
        let before = c.remaining();
        let op: u8 = kani::any();
        let consumed = match op % 5 {
            0 => c.u8().map(|_| 1),
            1 => c.u32().map(|_| 4),
            2 => c.u64().map(|_| 8),
            3 => c.string().map(|s| 4 + s.len()),
            _ => {
                let r = c.rest();
                Ok(r.len())
            }
        };
        match consumed {
            Ok(n) => assert_eq!(c.remaining() + n, before),
            // A failed read consumes nothing except a string whose length
            // prefix was read before the body check failed (4 bytes).
            Err(_) => {
                assert!(before - c.remaining() == 0 || before - c.remaining() == 4);
            }
        }
        assert!(c.remaining() <= total);
    }
    kani::cover!(c.remaining() == 0 && total == 8, "all bytes consumed");
    kani::cover!(c.finish("x").is_err(), "trailing bytes reported");
}

/// `string`: a hostile length prefix (any `u32`) with a short body is an
/// error and never slices out of bounds; on success the slice is exactly
/// the announced length.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(2)]
fn cursor_string_hostile_length() {
    let (n, input) = any_prefixed::<8>();
    let body_len = input.len() - 4;
    let mut c = Cursor::new(input);
    match c.string() {
        Ok(s) => {
            assert_eq!(s.len() as u64, n as u64);
            assert!(s.len() <= body_len);
            kani::cover!(!s.is_empty(), "non-empty string");
        }
        Err(_) => {
            assert!(n as usize > body_len);
            kani::cover!(n == u32::MAX, "u32::MAX length rejected");
        }
    }
}

/// `string_utf8` / `string_lossy`: total on arbitrary bytes; the strict
/// decoder accepts exactly valid UTF-8 and the lossy one accepts whatever
/// `string` accepts.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
// Comparing the decoded strings is a `memcmp` of up to 6 bytes.
#[kani::unwind(8)]
fn cursor_string_utf8_total() {
    let input = any_bytes::<10>();
    let mut a = Cursor::new(input.clone());
    let mut b = Cursor::new(input.clone());
    let mut c = Cursor::new(input);
    let raw = a.string();
    let strict = b.string_utf8("name");
    let lossy = c.string_lossy();
    assert_eq!(raw.is_ok(), lossy.is_ok());
    match (&raw, &strict) {
        (Ok(r), Ok(s)) => assert_eq!(r.as_ref(), s.as_bytes()),
        (Err(_), Ok(_)) => unreachable!(),
        _ => {}
    }
    kani::cover!(raw.is_ok() && strict.is_err(), "invalid UTF-8 refused");
    kani::cover!(strict.is_ok(), "valid UTF-8 accepted");
}

// ---------------------------------------------------------------------------
// (a) Packet framing.
// ---------------------------------------------------------------------------

// `FrameAssembler::next_frame` is not proved here: even with a fully
// concrete 6-byte input (and every stub above), CBMC exhausted 7 GB in
// propositional reduction (most likely because the assembler keeps its `Bytes`
// chunks in a heap `VecDeque`). Every frame body it yields is decoded by the decoders
// proved below; the assembler itself is covered by unit tests, property
// tests and fuzzing (see docs/verification/kani.md, "Limits").

// ---------------------------------------------------------------------------
// (a) + (b) Reply decoders.
// ---------------------------------------------------------------------------

/// Reply type dispatch: every type byte (fully symbolic) is handled
/// without panic and every unknown type is an error. The body is empty so
/// the proof stays about the dispatch; each known type's body decoding has
/// its own harness below.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(2)]
fn reply_decode_dispatch() {
    let ty: u8 = kani::any();
    let r = Reply::decode(ty, Bytes::new());
    let known = matches!(
        ty,
        fxp::STATUS | fxp::HANDLE | fxp::DATA | fxp::NAME | fxp::ATTRS | fxp::EXTENDED_REPLY
    );
    if !known {
        assert!(r.is_err());
    }
    // An empty body is a valid EXTENDED_REPLY and nothing else.
    assert_eq!(r.is_ok(), ty == fxp::EXTENDED_REPLY);
    kani::cover!(!known && r.is_err(), "unknown type refused");
}

/// HANDLE, DATA and EXTENDED_REPLY bodies (the string-shaped replies) on
/// arbitrary bytes: no panic; HANDLE and DATA accept exactly one string
/// filling the body, EXTENDED_REPLY keeps the body as is.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(2)]
fn reply_decode_string_bodies() {
    let body = any_bytes::<10>();
    let len = body.len();
    let h = Reply::decode(fxp::HANDLE, body.clone());
    let d = Reply::decode(fxp::DATA, body.clone());
    let e = Reply::decode(fxp::EXTENDED_REPLY, body.clone());
    match &h {
        Ok(Reply::Handle(x)) => assert_eq!(x.len() + 4, len),
        Ok(_) => unreachable!(),
        Err(_) => {}
    }
    match &d {
        Ok(Reply::Data(p)) => assert_eq!(p.len() + 4, len),
        Ok(_) => unreachable!(),
        Err(_) => {}
    }
    assert_eq!(h.is_ok(), d.is_ok());
    assert!(matches!(&e, Ok(Reply::ExtendedReply(x)) if x.len() == len));
    kani::cover!(
        matches!(&h, Ok(Reply::Handle(x)) if !x.is_empty()),
        "HANDLE"
    );
    kani::cover!(h.is_err() && len >= 4, "string length mismatch");
}

/// STATUS: the code and both optional strings, including servers that end
/// the packet early, decode without panic; a full packet keeps its code.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(2)]
fn status_decode_total() {
    let body = any_bytes::<14>();
    let r = Reply::decode(fxp::STATUS, body.clone());
    if let Ok(Reply::Status(s)) = &r {
        assert_eq!(
            s.code,
            u32::from_be_bytes([body[0], body[1], body[2], body[3]])
        );
        kani::cover!(body.len() == 4, "code only (old server)");
        kani::cover!(body.len() > 8 && !s.message.is_empty(), "with message");
        kani::cover!(!s.lang.is_empty(), "with language tag");
    }
    kani::cover!(r.is_err(), "error");
}

/// NAME with a fully symbolic count and up to one entry's worth of bytes:
/// no panic, and (b) the allocation is bounded by the input: any count the
/// bytes cannot hold is refused before `Vec::with_capacity`, and a decoded
/// reply never has more entries than the minimum entry size allows.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn name_decode_bounded() {
    // 17 bytes: the count plus one minimal entry (12 bytes) and one byte
    // for a longname. Larger counts only exercise the refusal guard, which
    // this bound already reaches.
    let (count, body) = any_prefixed::<17>();
    let rest_len = body.len() - 4;
    let r = Reply::decode(fxp::NAME, body);
    // The guard in `Reply::decode` (count > remaining / 12) is what keeps
    // `Vec::with_capacity(count)` small: prove it fires for every count the
    // bytes cannot hold, so the allocation is never reached with one.
    if count as usize > rest_len / 12 {
        assert!(r.is_err());
        kani::cover!(count == u32::MAX, "count 0xFFFFFFFF refused");
    }
    if let Ok(Reply::Name(v)) = &r {
        assert_eq!(v.len(), count as usize);
        assert!(v.len() * 12 <= rest_len);
        kani::cover!(v.len() == 1, "one entry");
        kani::cover!(
            v.len() == 1 && !v[0].longname.is_empty(),
            "entry with longname"
        );
    }
    kani::cover!(r.is_err() && (count as usize) <= rest_len / 12, "bad entry");
}

/// Same as [`name_decode_bounded`] for the real-world shape that matters
/// most: a 0xFFFFFFFF count in an otherwise empty or short packet. Proved
/// with no bound on the count's effect (the loop is never entered).
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn name_huge_count_short_packet() {
    let (count, body) = any_prefixed::<12>();
    kani::assume(count >= 2);
    let rest_len = body.len() - 4;
    assert!(Reply::decode(fxp::NAME, body).is_err());
    kani::cover!(count == u32::MAX && rest_len == 8, "max count");
}

/// ATTRS: every flag combination (fully symbolic flag word), the optional
/// fields and the extended pairs, over arbitrary bytes: no panic, unknown
/// flag bits refused, and (b) the extended count is bounded by the input.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(5)]
fn attrs_decode_bounded() {
    // 32 bytes: the flag word plus every fixed field (8 + 8 + 4 + 8), or
    // the flag word, a pair count and up to three minimal pairs.
    let (f, input) = any_prefixed::<32>();
    let rest_len = input.len() - 4;
    let mut c = Cursor::new(input);
    let r = FileAttributes::decode(&mut c);
    let known = flags::SIZE | flags::UIDGID | flags::PERMISSIONS | flags::ACMODTIME;
    if f & !(known | flags::EXTENDED) != 0 {
        assert!(r.is_err());
    }
    if let Ok(a) = &r {
        assert_eq!(a.size.is_some(), f & flags::SIZE != 0);
        assert_eq!(a.uid_gid.is_some(), f & flags::UIDGID != 0);
        assert_eq!(a.permissions.is_some(), f & flags::PERMISSIONS != 0);
        assert_eq!(a.times.is_some(), f & flags::ACMODTIME != 0);
        // Every pair took at least 8 bytes of input.
        assert!(a.extended.len() * 8 <= rest_len);
        assert!(c.remaining() <= rest_len);
        kani::cover!(f == known && a.extended.is_empty(), "all fixed fields");
        kani::cover!(!a.extended.is_empty(), "extended pair");
    }
    kani::cover!(
        r.is_err() && f & !(known | flags::EXTENDED) == 0,
        "truncated"
    );
}

/// ATTRS with only the EXTENDED flag and a fully symbolic pair count over a
/// short tail: counts the bytes cannot hold are refused before
/// `reserve_exact` (checked by [`vec_reserve_exact_stub`]).
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn attrs_extended_count_bounded() {
    let buf = leak(kani::any::<[u8; 25]>());
    // Byte by byte: a slice comparison would be a `memcmp` loop.
    let fl = flags::EXTENDED.to_be_bytes();
    kani::assume(buf[0] == fl[0] && buf[1] == fl[1] && buf[2] == fl[2] && buf[3] == fl[3]);
    let len: usize = kani::any_where(|l: &usize| *l >= 8 && *l <= 25);
    let n = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let rest_len = len - 8;
    let mut c = Cursor::new(Bytes::from_static(&buf[..len]));
    let r = FileAttributes::decode(&mut c);
    if n as usize > rest_len / 8 {
        assert!(r.is_err());
        kani::cover!(n == u32::MAX, "count 0xFFFFFFFF refused");
    }
    if let Ok(a) = &r {
        assert_eq!(a.extended.len(), n as usize);
        kani::cover!(a.extended.len() == 2, "two pairs");
    }
}

/// VERSION with extensions: no panic on arbitrary packets, and the number
/// of extensions is bounded by the input (each takes at least 8 bytes).
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn version_decode_bounded() {
    let input = any_bytes::<18>();
    let len = input.len();
    let r = Version::decode(input);
    if let Ok(v) = &r {
        assert!(v.extensions.len() * 8 + 5 <= len);
        kani::cover!(v.extensions.len() == 1, "one extension");
        kani::cover!(v.extensions.is_empty(), "no extension");
    }
    kani::cover!(r.is_err(), "error");
}

/// EXTENDED_REPLY bodies: `limits@openssh.com` and `statvfs@openssh.com`
/// decoders are total; they accept exactly their fixed sizes.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_any_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(2)]
fn extended_reply_decoders_total() {
    // 90 > 88 (statvfs) > 32 (limits): both "exact", "short" and "trailing
    // bytes" are reachable.
    let body = any_bytes::<90>();
    let len = body.len();
    let l = Limits::decode(body.clone());
    assert_eq!(l.is_ok(), len == 32);
    let s = Statvfs::decode(body);
    assert_eq!(s.is_ok(), len == 88);
    kani::cover!(l.is_ok(), "limits");
    kani::cover!(s.is_ok(), "statvfs");
}

// `Request::decode` (used only by the test servers and property tests; the
// client never decodes requests) is not proved here: CBMC ran out of memory
// on it even with the type byte restricted to one group of types, because
// the type comes from the buffer and every branch of the 19-way dispatch is
// encoded. It is covered by unit tests, property tests and fuzzing.

// ---------------------------------------------------------------------------
// (c) Round trips.
// ---------------------------------------------------------------------------

fn check_attrs_roundtrip(a: &FileAttributes) {
    // Sized up front, as every production caller does (`Request::encode`).
    let mut b = BytesMut::with_capacity(a.encoded_len());
    a.encode(&mut b);
    assert_eq!(b.len(), a.encoded_len());
    let mut c = Cursor::new(to_static(&b));
    let d = FileAttributes::decode(&mut c).expect("decodes");
    assert!(c.finish("attrs").is_ok());
    assert_eq!(&d, a);
}

/// ATTRS with any combination of the fixed fields: encode -> decode is
/// the identity, `encoded_len` is exact and the decoder consumes exactly
/// what was encoded.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_ascii_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn attrs_roundtrip() {
    let a = any_fixed_attrs();
    check_attrs_roundtrip(&a);
    kani::cover!(a.flags() == 0x0000_000f, "every fixed field present");
    kani::cover!(a.flags() == 0, "no field present");
}

/// ATTRS with an extended pair of symbolic strings: round trip as above.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_ascii_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(3)]
fn attrs_roundtrip_extended() {
    // One pair of concrete shape: two pairs, or a pair plus optional fixed
    // fields, exceeded CBMC's memory budget (> 9 GB).
    let mut a = FileAttributes::default();
    a.extended.push((fixed_field::<2>(), fixed_field::<1>()));
    check_attrs_roundtrip(&a);
    kani::cover!(a.extended[0].0[0] == b'x', "round trip reached");
}

fn check_reply_roundtrip(r: &Reply) {
    let id: u32 = kani::any();
    // No copy: with the `Bytes` stubs, slicing the encoder output re-borrows it.
    let wire = r.encode(id);
    // Length field, type byte and id, then the body. The `FrameAssembler`
    // is not used here: it is beyond CBMC's memory budget (see "(a) Packet
    // framing" above).
    let len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
    assert_eq!(len + 4, wire.len());
    assert_eq!(u32::from_be_bytes([wire[5], wire[6], wire[7], wire[8]]), id);
    // The type byte is checked against the variant and then passed as the
    // constant it is: decoding with the type read back from the buffer
    // made CBMC explore every reply decoder at once.
    let ty = match r {
        Reply::Status(_) => fxp::STATUS,
        Reply::Handle(_) => fxp::HANDLE,
        Reply::Data(_) => fxp::DATA,
        Reply::Name(_) => fxp::NAME,
        Reply::Attrs(_) => fxp::ATTRS,
        Reply::ExtendedReply(_) => fxp::EXTENDED_REPLY,
    };
    assert_eq!(wire[4], ty);
    let d = Reply::decode(ty, wire.slice(9..)).expect("decodes");
    assert_eq!(&d, r);
}

/// One encode -> decode harness per packet variant, each with a concrete
/// shape (fixed field lengths, symbolic contents and integers).
///
/// A single harness choosing the variant symbolically merged every
/// variant's encoder state and exceeded CBMC's memory budget (> 9 GB); one
/// concrete-shape harness each takes well under a minute. Each takes its
/// own unwinding bound: comparing a 4-byte field is a `memcmp` that needs
/// 5, and every loop with a symbolic trip count is unrolled to the bound,
/// so a tighter one keeps STATUS within memory.
macro_rules! roundtrip {
    ($(#[$doc:meta])* $name:ident, $unwind:literal, $check:ident, $value:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::stub(std::fmt::format, fmt_stub)]
        #[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
        #[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
        #[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
        #[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
        #[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
        #[kani::stub(std::str::from_utf8, from_utf8_ascii_stub)]
        #[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
        #[kani::unwind($unwind)]
        fn $name() {
            let v = $value;
            $check(&v);
            kani::cover!(true, "round trip reached");
        }
    };
}

roundtrip!(
    /// STATUS with a symbolic code and empty message and language tag
    /// (even one symbolic message character exceeded CBMC's memory budget;
    /// `status_decode_total` covers decoding messages and tags).
    rt_status,
    6,
    check_reply_roundtrip,
    Reply::Status(super::packet::Status {
        code: kani::any(),
        message: String::new(),
        lang: String::new(),
    })
);
roundtrip!(
    /// HANDLE.
    rt_handle,
    13,
    check_reply_roundtrip,
    Reply::Handle(fixed_field::<4>())
);
roundtrip!(
    /// DATA.
    rt_data,
    13,
    check_reply_roundtrip,
    Reply::Data(Payload::from_bytes(fixed_field::<4>()))
);
roundtrip!(
    /// EXTENDED_REPLY.
    rt_extended_reply,
    13,
    check_reply_roundtrip,
    Reply::ExtendedReply(fixed_field::<4>())
);
// No NAME or ATTRS reply round trip: even one entry with a one-character
// name exceeded CBMC's memory budget. `Reply::encode` is used only by the
// test servers; the NAME and ATTRS decoders are proved by
// `name_decode_bounded` and `attrs_decode_bounded`, the ATTRS encoder by
// `attrs_roundtrip`.

/// `limits@openssh.com` and `statvfs@openssh.com` replies round-trip.
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_ascii_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
#[kani::unwind(12)]
fn ext_reply_roundtrip() {
    let l = Limits {
        max_packet_len: kani::any(),
        max_read_len: kani::any(),
        max_write_len: kani::any(),
        max_open_handles: kani::any(),
    };
    assert_eq!(Limits::decode(to_static(&l.encode())), Ok(l));
    let s = Statvfs {
        bsize: kani::any(),
        frsize: kani::any(),
        blocks: kani::any(),
        bfree: kani::any(),
        bavail: kani::any(),
        files: kani::any(),
        ffree: kani::any(),
        favail: kani::any(),
        fsid: kani::any(),
        flag: kani::any(),
        namemax: kani::any(),
    };
    assert_eq!(Statvfs::decode(to_static(&s.encode())), Ok(s));
    kani::cover!(s.namemax == 255 && l.max_read_len > 0, "non-trivial values");
}

/// `Payload::truncate` keeps exactly the first `n` bytes of a two-chunk
/// payload (used on short-read reassembly).
#[kani::proof]
#[kani::stub(std::fmt::format, fmt_stub)]
#[kani::stub(bytes::BytesMut::reserve_inner, bytes_mut_reserve_inner_stub)]
#[kani::stub(std::vec::Vec::with_capacity, vec_with_capacity_stub)]
#[kani::stub(std::vec::Vec::reserve_exact, vec_reserve_exact_stub)]
#[kani::stub(<Bytes as std::ops::Drop>::drop, bytes_drop_stub)]
#[kani::stub(<Bytes as std::clone::Clone>::clone, bytes_clone_stub)]
#[kani::stub(std::str::from_utf8, from_utf8_ascii_stub)]
#[kani::stub(std::string::String::from_utf8_lossy, from_utf8_lossy_stub)]
// Comparing the result is a `memcmp` of up to 6 bytes.
#[kani::unwind(8)]
fn payload_truncate_prefix() {
    let a = any_field::<3>();
    let b = any_field::<3>();
    let mut whole = Vec::new();
    whole.extend_from_slice(&a);
    whole.extend_from_slice(&b);
    let mut p = Payload::from_chunks(vec![a, b]);
    assert_eq!(p.len(), whole.len());
    let n: usize = kani::any_where(|n: &usize| *n <= 7);
    p.truncate(n);
    let keep = n.min(whole.len());
    assert_eq!(p.len(), keep);
    assert_eq!(&p.into_bytes()[..], &whole[..keep]);
    kani::cover!(keep > 0 && keep < whole.len(), "cut inside the payload");
}
