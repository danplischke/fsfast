# Kani proofs for the wire decoders

[Kani](https://model-checking.github.io/kani/) 0.68.0 (CBMC 6.11.0) is a
bounded model checker for Rust. Given a harness that builds symbolic inputs,
it proves that **no** input within the bounds makes the code panic, overflow
arithmetic, index out of bounds or break an assertion. The harnesses compile
only under `cargo kani` (`#[cfg(kani)]`), so normal builds never see them.
Each crate declares `cfg(kani)` in its own `[lints.rust] unexpected_cfgs`, so
normal builds do not warn about it. CI runs every harness in
`.github/workflows/kani.yml`, with one matrix entry per crate.

## SMB2

_Maintained by the SMB2 track (`crates/fsfast-smb-proto`)._

## SFTP

`crates/fsfast-sftp` has two harness files:

- `src/proto/kani_proofs.rs` covers the SFTP v3 codec. It proves the field
  reader (`Cursor`), every reply decoder, the ATTRS decoder, and the
  encoders through round trips.
- The `kani_proofs` module at the end of `src/ssh/config.rs` covers
  `wildcard_match`, the `Host`/`Match` glob matcher.

Run them all with:

```sh
cargo kani -p fsfast-sftp -Z stubbing
```

To run one harness, add `--harness <full path> --exact`, for example
`--harness proto::kani_proofs::name_decode_bounded --exact`. The
`-Z stubbing` flag is required because the harnesses use `#[kani::stub]`,
which is still unstable in Kani 0.68 (see "Stubs" below).

The whole crate compiles under Kani, russh and tokio included, so no
refactor was needed. The harnesses call only the codec and the matcher, so
the SSH and async code is never reached and does not enter the proofs.

The CI matrix entry (`.github/workflows/kani.yml`) passes `-Z stubbing` and
runs one harness at a time (`--jobs 1`), because the largest SFTP harnesses
peak at 6–8 GB.

### What is proved

Every harness relies on Kani's default checks: no panic, no arithmetic
overflow, no out-of-bounds or dangling access, and no `unwrap`/`expect` on
`None` or `Err`. The table lists the explicit properties each harness
proves on top of those.

"N bytes" means a symbolic buffer cut to a symbolic length of 0..=N, so
every truncation of every input up to N is covered as well. Length and
count fields are fully symbolic `u32` values, so "huge count, short packet"
inputs are covered.

| Harness | Input | Proves (besides panic freedom) |
|---|---|---|
| `cursor_primitives_total` | 8 bytes, 3 reads in any order | `u8`/`u32`/`u64`/`string`/`rest` consume exactly their size. A failed read consumes nothing, or only a string's 4-byte length prefix. |
| `cursor_string_hostile_length` | any `u32` length + 0..=4 bytes | A `string` longer than the remaining bytes (`u32::MAX` included) is an error, never a slice past the end. On success the slice has exactly the announced length. |
| `cursor_string_utf8_total` | 10 bytes | `string`, `string_utf8` and `string_lossy` agree on framing. The strict reader returns exactly the raw bytes. |
| `reply_decode_dispatch` | any type byte, empty body | Every unknown reply type is an error, and only EXTENDED_REPLY accepts an empty body. |
| `reply_decode_string_bodies` | 10 bytes | HANDLE and DATA accept exactly one string that fills the body. EXTENDED_REPLY keeps the body as is. |
| `status_decode_total` | 14 bytes | Covers STATUS with only a code (old servers), with a message, and with a language tag. The decoded code is the first `u32`. |
| `name_decode_bounded` | any count + 0..=13 bytes | **Allocation bound:** every count the remaining bytes cannot hold (more than `remaining/12`) is refused before `Vec::with_capacity(count)`. A decoded NAME has exactly `count` entries, and `12*count <= remaining`. |
| `name_huge_count_short_packet` | count >= 2 (incl. `0xFFFFFFFF`) + 0..=8 bytes | Always an error. There is never a 4-billion-entry allocation. |
| `attrs_decode_bounded` | any flag word + 0..=28 bytes | Unknown flag bits are refused. Each optional field is present iff its flag is set. **Allocation bound:** extended pairs satisfy `8*pairs <= remaining`. |
| `attrs_extended_count_bounded` | EXTENDED + any pair count + 0..=17 bytes | Every pair count above `remaining/8` (incl. `0xFFFFFFFF`) is refused before `reserve_exact`. Two pairs decode. |
| `version_decode_bounded` | 18 bytes | **Allocation bound:** the number of extensions satisfies `8*n + 5 <= len`. The `while remaining > 0` loop always makes progress. |
| `extended_reply_decoders_total` | 90 bytes | `limits@openssh.com` accepts exactly 32 bytes and `statvfs@openssh.com` exactly 88. Shorter bodies and trailing bytes are errors. |
| `attrs_roundtrip` | every subset of the fixed fields, symbolic values | `decode(encode(a)) == a`. `encoded_len` is exact. The decoder consumes everything. |
| `attrs_roundtrip_extended` | one extended pair (2- and 1-byte symbolic strings) | The same, for the extended-pair encoder. |
| `rt_status`, `rt_handle`, `rt_data`, `rt_extended_reply` | each reply variant, symbolic integers and 4-byte fields (STATUS: symbolic code, empty texts) | `Reply::encode` writes a correct length field, type byte and id, and `Reply::decode` of the body returns the original. |
| `ext_reply_roundtrip` | symbolic `Limits` and `Statvfs` | Round trip. |
| `payload_truncate_prefix` | two chunks of 0..=3 bytes, any `n` | `Payload::truncate(n)` keeps exactly the first `min(n, len)` bytes. |
| `wildcard_match_terminates_and_is_correct` | pattern of 0..=3 and subject of 0..=4 chars over `{*, ?, a, b}` | `wildcard_match` **terminates** within the unwinding bound: Kani's unwinding assertions prove that no input needs more loop iterations than the bound of 22 allows. It also **equals a dynamic-programming reference implementation** of OpenSSH `match_pattern`, including a literal `*`/`?` in the subject (the F-fuzz-005 class of bug). The real UTF-8 `chars()` decoder is used, not a model. |

Every harness also has `kani::cover!` points for its interesting outcomes:
success and error, "count 0xFFFFFFFF refused", "two pairs", "star vs star",
"full length match", and so on. Kani reports each one as SATISFIED. An
UNSATISFIABLE cover would mean the harness is vacuous: its assertions held
only because the path was unreachable. CI treats that as a failure.

### Stubs, and why they are sound

The code as written was beyond CBMC: even a harness that only read a
4-byte `Cursor::u32` needed more than 9 GB and 10 minutes. The codec
harnesses therefore replace a few standard-library and `bytes` functions.
No stub replaces fsfast code.

| Stub | Replaces | Why it does not weaken the result |
|---|---|---|
| `fmt_stub` | `std::fmt::format` (what `format!` expands to) | It only builds error-message text, which no property depends on. `core::fmt` is trusted std code. |
| `from_utf8_any_stub` (decoder harnesses) | `core::str::from_utf8` | It is an **over-approximation**: any input may be accepted or refused. The codec only branches on `Ok`/`Err` and never iterates the text, so both branches are explored for every input. The real validator ran out of memory (5.8 GB) even on a 2-byte string. |
| `from_utf8_ascii_stub` (round-trip harnesses) | `core::str::from_utf8` | It is exact for ASCII, which covers every round-trip string. |
| `from_utf8_lossy_stub` | `String::from_utf8_lossy` | It is reached only for invalid display-only text (the longname and the status message) and returns U+FFFD. |
| `bytes_drop_stub` / `bytes_clone_stub` | `<Bytes as Drop>::drop`, `<Bytes as Clone>::clone` | Dropping leaks instead of freeing, and cloning re-borrows the same memory. A `Bytes` drops and clones through function pointers in its vtable, and CBMC expands every candidate at each call: the promotable, shared and owned vtables, with atomics and nested function pointers. That drop glue alone used more than 6 GB. Leaking is memory safe. The stubs only hide reference-counting bugs inside the `bytes` crate, which is not under verification. |
| `vec_with_capacity_stub` | `Vec::with_capacity` (also behind `BytesMut::with_capacity` and `to_vec`) | It **asserts** `n <= 96`, which turns "no over-allocation" (property (b)) into a checked assertion: an input-controlled count reaching `with_capacity` unchecked would fail it. It then reserves a fixed 96 elements, which is at least what was asked and all a caller may rely on. That spares CBMC symbolic-size heap objects. |
| `bytes_mut_reserve_inner_stub` | `BytesMut::reserve_inner` (the slow path of `reserve`) | `panic!`. Every `BytesMut` starts with 96 bytes, which is more than any encoding in these harnesses needs. Kani therefore proves this panic unreachable, so the stub hides nothing. |

The wildcard harness uses only its own `vec_with_capacity_stub`. It asserts
`n <= 4` and reserves 32, which is more than the unwinding bound. `collect`
pushes in a loop that CBMC unrolls to that bound, and with the larger
capacity the grow branch is constant-false in every unrolled iteration.
Without it, each iteration carried a symbolic-size reallocation, and the
harness ran out of memory at 9 GB even for 2-character inputs.

Every codec harness input is also a *static* `Bytes` (`Bytes::from_static`
over a leaked symbolic array). The codec only ever slices its input, so the
representation does not change what is proved.

### Limits

- **`FrameAssembler::next_frame` is not proved.** This is the part of item
  (a) that splits the byte stream into packets. CBMC exhausted 7–9 GB in
  propositional reduction on every variant tried:
  - 14 and 10 bytes, one or two chunks, the type space split into DATA and
    non-DATA;
  - a fully concrete 6-byte input.

  A heap `VecDeque<Bytes>` drives the state, which is the most likely
  cause. Every frame body that the assembler yields goes to the decoders
  proved above. The assembler itself is covered by unit tests, by property
  tests (`src/proto/proptests.rs`) and by the `sftp_frames` fuzz target.
- **`Request::decode` is not proved.** The client never decodes requests;
  only the test servers, property tests and the `sftp_packet`/
  `sftp_roundtrip` fuzz targets do. CBMC ran out of memory on it, even with
  the type byte restricted to one group of request types. The type comes
  from the buffer, so all 19 branches of the dispatch are encoded. For the
  same reason there are no request round trips: the 15 per-request
  harnesses (OPEN, READ, WRITE, and so on) all exceeded 9 GB.
- **Round trips are reduced.** There is no NAME, ATTRS-reply or VERSION
  round trip, and STATUS carries empty texts. Each fuller variant exceeded
  8–9 GB, including NAME with one entry and a one-character name. Their
  decoders are proved on arbitrary bytes by the decoder harnesses, and the
  ATTRS encoder by `attrs_roundtrip`. `Reply::encode` and `Version::encode`
  are used only by the test servers.
- **The bounds are small:** 8–32 bytes, one NAME entry, two extended
  pairs. They reach every branch of every decoder, and the coverage points
  show it. Behaviour that only appears with more entries is outside the
  bounds. The property tests and fuzz targets sample that space instead.
- **The case-insensitive matcher is not proved.** That is
  `wildcard_match(.., true)`, which `Match` keywords do not use. Unicode
  case folding (`char::to_lowercase`) is a large table search.
  Termination, which is what F-fuzz-005 was about, does not depend on case.
- **The real UTF-8 validator (`from_utf8`) is not verified,** because it is
  std code (see "Stubs"). The wildcard harness does run the real `chars()`
  decoder.
- **`known_hosts` parsing (`ssh/known_hosts.rs::parse_line`) is not
  covered.** Its untrusted-input work is base64 and SSH public-key parsing
  inside russh. That is out of scope here and far beyond what CBMC can
  handle in memory. Plain host patterns in `known_hosts` go through
  `config::wildcard_match`, which is proved. Hashed patterns are an HMAC
  comparison.
- **Encoders are proved only through the round trips.** The `as u32` length
  casts in the encoders assume fields of at most 4 GiB. Every caller is
  bounded by the 4 MiB chunk cap (`options.rs::check_chunk`,
  `session.rs::io_sizes`) or passes a path or handle.

### Results

Last full run: `cargo kani -p fsfast-sftp -Z stubbing --output-format terse
--jobs 1` on the 4-core development machine, which a concurrent CBMC job
from another track was also using. The result was **21 of 21 harnesses
verified, 0 failures, and every cover property SATISFIED**. The run took
1143 s in all, compilation included.

Times are from that run. Peak memory comes from single-harness runs; the
tilde marks figures measured on an earlier revision of the same harness
with fewer stubs.

| Harness | Covers | Time | Peak RSS |
|---|---|---|---|
| `cursor_primitives_total` | 2/2 | 10 s | ~0.5 GB |
| `cursor_string_hostile_length` | 2/2 | 1 s | ~0.1 GB |
| `cursor_string_utf8_total` | 2/2 | 6 s | ~0.3 GB |
| `reply_decode_dispatch` | 1/1 | 65 s | 4.4 GB |
| `reply_decode_string_bodies` | 2/2 | 11 s | ~0.5 GB |
| `status_decode_total` | 4/4 | 17 s | ~0.8 GB |
| `name_decode_bounded` | 4/4 | 192 s | 7.5 GB |
| `name_huge_count_short_packet` | 1/1 | 115 s | 6.3 GB |
| `attrs_decode_bounded` | 3/3 | 38 s | ~1.4 GB |
| `attrs_extended_count_bounded` | 2/2 | 20 s | ~0.9 GB |
| `version_decode_bounded` | 3/3 | 18 s | ~0.9 GB |
| `extended_reply_decoders_total` | 2/2 | 7 s | ~0.4 GB |
| `attrs_roundtrip` | 2/2 | 148 s | ~5.3 GB |
| `attrs_roundtrip_extended` | 1/1 | 81 s | 4.9 GB |
| `rt_status` | 1/1 | 30 s | 2.6 GB |
| `rt_handle` | 1/1 | 13 s | 0.6 GB |
| `rt_data` | 1/1 | 18 s | 0.8 GB |
| `rt_extended_reply` | 1/1 | 9 s | 0.5 GB |
| `ext_reply_roundtrip` | 1/1 | 6 s | 0.3 GB |
| `payload_truncate_prefix` | 1/1 | 143 s | 5.4 GB |
| `wildcard_match_terminates_and_is_correct` | 3/3 | 132 s | 2.8 GB |

No harness found a bug. Every panic, overflow, bounds, allocation and
round-trip property holds within the stated bounds.
