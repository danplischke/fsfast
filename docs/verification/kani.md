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

- `src/proto/kani_proofs.rs` holds the SFTP v3 codec: framing, the reply,
  request and ATTRS decoders, and the encoders through round trips.
- The `kani_proofs` module at the end of `src/ssh/config.rs` holds the
  `Host`/`Match` glob matcher `wildcard_match`.

Run them all with:

```sh
cargo kani -p fsfast-sftp -Z stubbing
```

To run one harness, add `--harness <name>`. `-Z stubbing` is required
because the harnesses use `#[kani::stub]`, which is still unstable in Kani
0.68; see "Stubs" below. The whole crate compiles under Kani, russh and tokio
included, so no refactor was needed. The harnesses call only the codec, so
the SSH and async code is never reached and adds nothing to the proofs.

### What is proved

Every harness relies on Kani's default checks: no panic, no arithmetic
overflow, no out-of-bounds or dangling access, and no `unwrap`/`expect` on
`None` or `Err`. The table adds the explicit properties each harness proves.
"N bytes" means a symbolic buffer cut to a symbolic length of 0..=N. Every
truncation of every input up to N is therefore covered too. Length and count
fields are fully symbolic `u32` values, so "huge count, short packet" inputs
are covered.

| Harness | Input | Proves (besides panic freedom) |
|---|---|---|
| `cursor_primitives_total` | 8 bytes, 3 reads in any order | `u8`/`u32`/`u64`/`string`/`rest` consume exactly their size. A failed read consumes nothing, or only the 4-byte length prefix of a string. |
| `cursor_string_hostile_length` | any `u32` length + 0..=4 bytes | A `string` longer than the remaining bytes (`u32::MAX` included) is an error, never a slice past the end. On success the slice has exactly the announced length. |
| `cursor_string_utf8_total` | 10 bytes | `string`, `string_utf8` and `string_lossy` agree on framing. The strict reader returns exactly the raw bytes. |
| `frame_one_chunk` | 14 bytes in one chunk, any frame limit 0..=32 | `FrameAssembler::next_frame` returns, for every input, a frame whose size accounts exactly for the bytes it removed (VERSION: `len+4`, reply: `body+9`, DATA: `data+13`), or `Ok(None)` without consuming anything, or an error. |
| `frame_two_chunks` | 14 bytes split at any point | The same, with the header, a body (`take_contiguous`, which slices or copies) or DATA (`take_chunks`, zero-copy) spanning two chunks. |
| `reply_decode_dispatch` | any type byte | Every unknown reply type is an error, and only EXTENDED_REPLY accepts an empty body. |
| `reply_decode_string_bodies` | 10 bytes | HANDLE and DATA accept exactly one string that fills the body. EXTENDED_REPLY keeps the body as it is. |
| `status_decode_total` | 14 bytes | STATUS with only a code (old servers), with a message, or with a language tag. The decoded code is the first `u32`. |
| `name_decode_bounded` | any count + 0..=24 bytes | **Allocation bound:** every count that the remaining bytes cannot hold (more than `remaining/12`) is refused before `Vec::with_capacity(count)`. A decoded NAME has exactly `count` entries and `12*count <= remaining`. Entries contain longnames and ATTRS. |
| `name_huge_count_short_packet` | count >= 2 (incl. `0xFFFFFFFF`) + 0..=12 bytes | Always an error. No 4-billion-entry allocation. |
| `attrs_decode_bounded` | any flag word + 0..=20 bytes | Unknown flag bits are refused. Each optional field is present iff its flag is set. **Allocation bound:** extended pairs satisfy `8*pairs <= remaining`. |
| `attrs_extended_count_bounded` | EXTENDED + any pair count + 0..=17 bytes | Every pair count above `remaining/8` (incl. `0xFFFFFFFF`) is refused before `reserve_exact`. |
| `version_decode_bounded` | 18 bytes | **Allocation bound:** the number of extensions satisfies `8*n + 5 <= len`. The `while remaining > 0` loop always makes progress. |
| `extended_reply_decoders_total` | 90 bytes | `limits@openssh.com` accepts exactly 32 bytes and `statvfs@openssh.com` exactly 88. Shorter bodies and trailing bytes are errors. |
| `request_decode_total` | 11 bytes, any type | The request decoder (used by the test servers) is total, unknown extensions included. |
| `attrs_roundtrip` | symbolic attrs, 0 or 1 extended pair | `decode(encode(a)) == a`. `encoded_len` is exact. The decoder consumes everything. |
| `request_roundtrip_attrs` | OPEN/SETSTAT/FSETSTAT/MKDIR/lsetstat with symbolic fields | `decode(encode(r)) == r`, with the right id and length field. |
| `request_roundtrip_plain` | READ/WRITE/RENAME/SYMLINK/CLOSE/STAT/copy-data/posix-rename/limits/statvfs | The same (WRITE's zero-copy payload included). |
| `reply_roundtrip` | every reply type, symbolic fields | `encode` -> `FrameAssembler` -> `Reply::decode` is the identity, as the session receives replies. |
| `version_roundtrip` | VERSION with 0 or 1 extension | Round trip. |
| `ext_reply_roundtrip` | symbolic `Limits` and `Statvfs` | Round trip. |
| `payload_truncate_prefix` | two chunks of 0..=3 bytes, any `n` | `Payload::truncate(n)` keeps exactly the first `min(n, len)` bytes. |
| `wildcard_match_terminates_and_is_correct` | pattern and subject of 0..=4 chars over `{*, ?, a, b}` | `wildcard_match` terminates within the unwinding bound and **equals a recursive reference implementation of OpenSSH `match_pattern`**, including a literal `*`/`?` in the subject (the F-fuzz-005 class). |
| `wildcard_match_case_insensitive_total` | 2 arbitrary `char`s each | Termination and panic freedom with Unicode case folding, where `to_lowercase` may expand one char into several. |

Every harness also has `kani::cover!` points for its interesting outcomes:
success and error, each reply type, "count 0xFFFFFFFF refused", "two
entries", and so on. Kani reports each as SATISFIED. An UNSATISFIABLE cover
would mean the harness is vacuous: the assertions held only because the path
was unreachable. CI treats that as a failure.

### Stubs, and why they are sound

CBMC needed more than 9 GB and 10 minutes for even a 4-byte `Cursor::u32`
harness with the code as written. The harnesses therefore replace a few
standard-library and `bytes` functions. None of the stubs touches fsfast
code.

| Stub | Replaces | Why it does not weaken the result |
|---|---|---|
| `fmt_stub` | `std::fmt::format` (what `format!` expands to) | It only builds error message text, which no property depends on. `core::fmt` is trusted std code. |
| `from_utf8_any_stub` (decoder harnesses) | `core::str::from_utf8` | It is an **over-approximation**: any input may be accepted or refused. The codec only branches on `Ok`/`Err` and never iterates the text, so both branches are explored for every input. The real validator ran out of memory (5.8 GB) even on a 2-byte string. |
| `from_utf8_ascii_stub` (round-trip harnesses) | `core::str::from_utf8` | It is exact for ASCII, which is all the round-trip strings are. |
| `from_utf8_lossy_stub` | `String::from_utf8_lossy` | It is reached only for invalid display-only text (the longname and status message) and returns U+FFFD. |
| `bytes_drop_stub` / `bytes_clone_stub` | `<Bytes as Drop>::drop`, `<Bytes as Clone>::clone` | Dropping leaks instead of freeing, and cloning re-borrows the same memory. A `Bytes` drops and clones through function pointers in its vtable, and CBMC expands every candidate (promotable, shared and owned vtables, with atomics and nested function pointers) at each call. That drop glue alone used more than 6 GB. Leaking is memory safe. The stubs only hide reference-counting bugs inside the `bytes` crate, which is not under verification. |

Every harness input is also a *static* `Bytes` (`Bytes::from_static` over a
leaked symbolic array). The codec only ever slices its input, so the
representation does not change what is proved.

### Limits

- The bounds are small (10–30 bytes, 2 NAME entries, 1–2 extended pairs).
  They reach every branch of every decoder, and the coverage points prove
  that. Behaviour that only shows up with more entries is outside the
  bounds. The property tests (`src/proto/proptests.rs`) and the fuzz targets
  sample that space instead.
- The real UTF-8 validator is not verified, because it is std code (see
  "Stubs").
- `known_hosts` parsing (`ssh/known_hosts.rs::parse_line`) is not covered.
  Its untrusted-input work is base64 and SSH public-key parsing inside
  russh, which is out of scope here and far beyond what CBMC can handle in
  memory. The plain host patterns in `known_hosts` go through
  `config::wildcard_match`, which is proved. Hashed patterns are an HMAC
  comparison.
- Encoders are proved only through the round trips. The `as u32` length
  casts in the encoders assume fields of at most 4 GiB. Every caller is
  bounded by the 4 MiB chunk cap (`options.rs::check_chunk`,
  `session.rs::io_sizes`) or carries a path or handle.

### Results

See the table below (filled from the last full run).
