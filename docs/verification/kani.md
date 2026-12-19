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

164 harnesses in `crates/fsfast-smb-proto/src/kani_proofs/` (`header`,
`crypto`, `messages`, `ioctl`, `fscc`, `auth`, `wire`, `roundtrip`) and in
`#[cfg(kani)]` modules next to private helpers (`msg/create.rs`,
`msg/negotiate.rs`, `auth/ntlm.rs`). Run them with:

```
cargo kani -p fsfast-smb-proto -Z stubbing
```

Every harness passed with Kani 0.68.0 / CBMC 6.11, one at a time on a
4-core machine with a 6.5 GB memory cap. The slowest took 163 s
(`compound_split`). The largest peaked at 6.3 GB (`ntlm_authenticate_mic`,
`dir_id_both_directory`). Run serially, the whole crate takes about 95
minutes, including one compile per harness. Every harness has at least one
`kani::cover!` on its success path (or on the error it exists to reach),
and all of them are satisfied.

### What is proved

Properties: **(a)** no panic, arithmetic overflow, out-of-bounds access or
failed assertion for every input within the bound; **(b)** allocations
sized from wire values are bounded by the input length or a documented
constant; **(c)** round trips; **(d)** a satisfied `kani::cover!`. All
decoders are also checked for termination (the unwinding assertions pass).

| Harness(es) | Bound (unwind) | Proves |
|---|---|---|
| `header::header_decode` | 0..=68 bytes | (a) sync and async SMB2 headers, the protocol-id check and the flag-dependent `HeaderId`. |
| `header::header_roundtrip`, `header_encode_decode_canonical`, `transport_header_roundtrip` | symbolic header / 64 bytes / 4 bytes | (c) `decode(encode(h)) == h`; `encode(decode(b)) == b` for every canonical header (reserved fields zero); the 4-byte Direct-TCP length prefix. |
| `header::frame_decoder_decode`, `frame_decoder_short` | 6-byte stream, max frame 0..=2 (5) / 0..=3 bytes | (a) `FrameDecoder`: oversize frames rejected before buffering, and partial frames consume nothing. |
| `header::compound_split` | 68-byte frame (5) | (a) compound splitting: `NextCommand` out of range or into a truncated header is an error, the walk advances, and each member slice is in bounds. One member at any offset covers every later position (translation invariance). |
| `header::raw_message_classify`, `break_message_decode` | 0..=68 / 0..=108 bytes (5) | (a) `RawMessage` classification and oplock/lease break parsing. |
| `crypto::transform_header_decode`, `transform_check_header`, `transform_header_roundtrip` | 0..=56 / 0..=60 bytes / symbolic header | (a) TRANSFORM_HEADER decode and `check_transform_header` (size check against the frame); (c) both directions (reserved bytes are the only non-canonical field). |
| `crypto::compression_parse_unchained`, `compression_parse_chained` | 0..=24 bytes (6) | (a) COMPRESSION_TRANSFORM_HEADER, both forms. Prefix and payload slices are in bounds. The chained loop ends after at most `(len-8)/8+1` payloads. (b) the payload `Vec` only grows with pushes. |
| `crypto::compression_decompress_unchained`, `_chained` | announced size 0..=8, 8-byte payloads (10) | (a) the decompress path, including the size guard. |
| `crypto::compression_size_guard` | sizes `MAX+1` and `u32::MAX` (6) | (b) an announced size above `MAX_TRANSPORT_FRAME_LEN` is rejected by `checked_size`, with which `decompress` begins (see V-KANI-SMB-001). |
| `crypto::compression_reservation_bounded` | any `u32` size, payloads up to 8 bytes (4) | the up-front output reservation is at most the announced size and, without Pattern_V1 payloads, at most the wire bytes (fix for V-KANI-SMB-001). |
| `messages::*_request`, `*_response` (33 `decode_body!` harnesses) | symbolic 64-byte header + body (body size per message, 6..=62 bytes) (3) | (a) every SMB2 message body decoder, including every response the client uses. |
| `messages::read_response_data_in_bounds`, `ioctl_{request,response}_{input,output}`, `write_request_data`, `write_request_channel_info` | 0..=64+56 bytes (3) | (a) buffer offsets relative to the header: data slices lie in the message. The other buffer is forced to length 0 (`decode_zeroed`) so each offset is proven separately. |
| `messages::negotiate_response_fixed` | 64+64+8 bytes, context count 0 (3) | (a) NEGOTIATE response, fixed part and security buffer. |
| `messages::lock_request` | 0..=64+24+48 bytes (two lock elements) (4) | (a), (b) the `with_capacity` request is at most 255 on every path, through `vec_with_capacity_model` (the code clamps the wire `u16` count to 64). |
| `messages::error_response_data`, `_one_context`, `_two_contexts` | 64+8+12 bytes, ErrorContextCount 0 / 1 / 2 (3, 3, 4) | (a) ERROR response and error contexts, plus the `default_data` / `required_buffer_size` selectors; (b) the pre-allocation is at most 255 (asserted by `vec_with_capacity_model`); each context consumes at least 8 bytes. |
| `messages::symlink_error_response`, `share_redirect` | 0..=40 / 0..=76 bytes (5, 4) | (a) STOPPED_ON_SYMLINK names and share-redirect IP lists; (b) the IP-list `with_capacity` request is at most 255 on every path (`vec_with_capacity_model`; the code checks the wire `u32` count against `len/24` first). |
| `ioctl::*` (FSCTL `fsctl!` harnesses, `resume_key_response`, `copychunk_copy`, `copychunk_response`, `network_interfaces`, `validate_negotiate_*`, `dfs_referral_request(_ex)`) | per structure, 0..=160 bytes (2..=8) | (a) every FSCTL payload the client decodes; (b) `NETWORK_INTERFACE_INFO` `Next >= 152`, so the chain terminates and the capacity follows the pushes; the SRV_COPYCHUNK_COPY `with_capacity` request is at most 255 on every path (`vec_with_capacity_model`; the code checks the wire `u32` count against `len/24` first). |
| `fscc::file_*`, `fscc::fs_*` (26 `info_class!` harnesses) | 0..=fixed part plus up to 10 name bytes (2..=7) | (a) every FSCC info class the crate decodes. |
| `fscc::dir_*` (7 classes), `dir_unknown_class` | a buffer holding up to 2 entries (5) | (a) directory iteration: `NextEntryOffset` is overflow-checked and must advance, so the iterator **terminates**; names are in bounds. |
| `fscc::file_stream_chain`, `notify_information_chain` | 0..=52 / 0..=28 bytes (2 entries) (6) | (a) `FILE_STREAM_INFORMATION` and `FILE_NOTIFY_INFORMATION` chains terminate (`Next` must advance). |
| `fscc::filetime_conversions` | any `u64` / any `SystemTime` | (a) FILETIME conversions never overflow. |
| `auth::ntlm_negotiate`, `ntlm_challenge`, `ntlm_authenticate_mic`, `ntlm::read_field_in_bounds` | 0..=48 / 0..=68 / 88 bytes / any descriptor (9, 2) | (a) NTLM messages. The CHALLENGE TargetInfo slice is in bounds. `read_field` (every offset/length pair) returns exactly `msg[off..off+len]` or an error. |
| `auth::ntlm_av_pairs` | 0..=12 bytes (6) | (a) AV_PAIR list: terminates at `MsvAvEOL` or the end, rejects truncated pairs, and (b) the `Vec` holds at most `len/4` pairs. |
| `auth::der_read`, `der_small_uint_and_oid` | 0..=12 / 0..=10 bytes (8, 12) | (a) DER TLV reader: short/long form, overflow-checked ends; small-uint and OID arc decoding (overflow detected). |
| `auth::spnego_gss_token`, `spnego_token_other` | 14 bytes (8) | (a) SPNEGO GSS wrapper (OID check, symbolic outer length) and the NegotiationToken dispatcher for every first byte that is not a choice tag. |
| `wire::utf16_decode_lossy`, `utf16z_decode` | 0..=3 / 0..=6 bytes, any offset (5) | (a) lossy UTF-16 decoding; NUL-terminated strings for every offset (the terminator lies inside the buffer). |
| `create::create_context_chain`, `create_request_context_bodies`, `create_response_context_bodies`, `create_response_fixed`, `create_request_name` | 24-byte message, offset/length 0..=32 / name 0..=4 + data 0..=52 bytes / 64+88 and 64+64 bytes (5, 6) | (a) create-context chain (`Next` 0 or >= 16, so the walk advances; at most `len/16+1` contexts; empty only for an empty region) and every context body. |
| `negotiate::negotiate_context_list`, `ctx_body_*` (8 types) | 24-byte region, count 0..=4 (6) / 0..=8 bytes (6) | (a) negotiate-context walk (8-byte alignment, every context consumes its header) and each context body; ID lists hold at most `len/2` entries. |
| `roundtrip::rt_*` (27 harnesses) and `create::rt_create_response_context_*` (3) | one symbolic value each; variable fields of fixed length 2..=4 bytes, names "a" (6, 17 for 16-byte GUID/lease-key compares, 25 for 24-byte keys) | (c) `decode(encode(x)) == x` for messages (CLOSE, CREATE, ERROR, IOCTL, LEASE/OPLOCK break, QUERY_INFO, READ, SESSION_SETUP, TREE_CONNECT, WRITE, ...), every fixed-size info class, rename/fs-attribute/fs-volume info, directory entries (NAMES and ID_BOTH), notify information, the FSCTL payloads (copychunk, resume key, validate negotiate), create-response contexts (lease v1/v2, maximal access), AV pairs and DER TLVs. |

### Stubs and models (`kani_proofs/mod.rs`), and why they are sound

All need `-Z stubbing`. No stub replaces production SMB2 code, except models of
decoders that have their own harness, or that are unreachable on the path
under test.

| Model | Replaces | Soundness |
|---|---|---|
| `bytes_drop_model`, `bytes_mut_drop_model` | `<Bytes as Drop>::drop`, `<BytesMut as Drop>::drop` | No-op. Every harness `Bytes` is backed by a leaked static buffer, whose real drop is a no-op too. Without it CBMC expands every `bytes` vtable function at each drop (more than 6.7 GB on one IOCTL harness). |
| `bytes_clone_model` | `<Bytes as Clone>::clone` | Re-borrows the same memory as a `from_static` `Bytes` (`unsafe`, with a `// SAFETY:` comment). Valid because the backing buffers are leaked and never freed. |
| `decode_utf16le_model`, `decode_utf16le_lossy_model` | `wire::decode_utf16le{,_lossy}` in composite harnesses | Over-approximation: odd lengths fail like the real function; even lengths may fail, or succeed with an empty string. Callers only store the string. |
| `put_utf16le_ascii_model`, `utf16le_len_ascii_model`, `decode_utf16le_ascii_model` | the UTF-16 helpers in the info-class round trips | Exact for ASCII. The ASCII precondition is asserted, so a non-ASCII input fails the proof instead of being silently mis-modelled. |
| `from_utf8_lossy_model`, `fmt_format_model` | `String::from_utf8_lossy`, `std::fmt::format` | Display-only text (OEM strings, error messages); any string is a sound result. |
| `av_pairs_decode_model`, `neg_token_init_model`, `neg_token_resp_model`, `decode_contexts_unreachable_model`, `decode_context_chain_zero_len_model`, `negotiate_context_decode_model` | inner decoders | Either over-approximations (any error, or a default value) of decoders proven by their own harness, or `panic!` models for paths the harness makes unreachable. A panic model fails the proof if the path is reached. |
| `bytes_copy_from_slice_model` | `Bytes::copy_from_slice` | The same contents in a leaked static buffer. |
| `vec_with_capacity_model` | `Vec::with_capacity` (ERROR response, LOCK request, share redirect, SRV_COPYCHUNK_COPY, negotiate-context list, some round trips) | **Asserts** `n <= 255` (`VEC_CAPACITY_BOUND`), which makes property (b) a checked assertion, then returns `Vec::new()`. Decoders fill with `push`, so their contents are unchanged. Library code that writes into reserved capacity would dereference the empty vector's dangling pointer, which Kani reports as a failure. The VALIDATE_NEGOTIATE request round trip hit exactly this, so it does not use the model. |

### Independent review (mutation checks)

An adversarial review re-ran a sample of the harnesses and planted bugs in
the decoders (each reverted afterwards; `git diff` of production code is
empty):

| Mutation | Harness | Result |
|---|---|---|
| `wire::slice_ref`: `end > buf.len()` becomes `end > buf.len() + 1` | `ntlm::read_field_in_bounds` | FAILED (out-of-bounds slice) |
| `DirectoryEntries::next`: `next >= self.fixed` becomes `next >= 1` | `fscc::dir_names` | FAILED (`it.next().is_none()`: the walk no longer terminates within the bound) |
| `CompoundIter::next`: `next > rest.len()` becomes `next > rest.len() + 8` | `header::compound_split` | FAILED (out-of-bounds slice) |
| `LockRequest::decode_body`: `n.min(64)` becomes `n` | `messages::lock_request` | **passed** with the original harness, FAILED after the fix below |
| `SrvCopyChunkCopy::decode`: count check against `remaining / 24` removed | `ioctl::copychunk_copy` | FAILED (after the fix below) |
| `ShareRedirect::decode`: count check against `remaining / 24` removed | `messages::share_redirect` | FAILED (after the fix below) |

The original `lock_request`, `copychunk_copy` and `share_redirect`
harnesses asserted `capacity()` only on the `Ok` path. On `Ok` every
counted element has been read, so the count is already bounded by the
input and the assertion cannot see an over-allocation that precedes a
failing element loop. The review routed `Vec::with_capacity` in those three
harnesses through `vec_with_capacity_model`, which asserts the request on
every path. Its bound (255) is looser than the code's (64, `len/24`), but
every wire count there is a `u16` or `u32`, so dropping a clamp or check is
caught. (A model recording the exact request in a `static` for an
unconditional `<= len/24` assertion made Kani 0.68 report spurious pointer
failures in the `Vec` code, so it was not kept.) The other capacity
assertions (`grown_cap_bound(0, ..)`) are on vectors that are not
pre-allocated, where growth only follows successful pushes.

### Techniques

Each technique below was introduced because CBMC ran out of memory or time
without it:

- **Leaked static inputs.** `any_slice` leaks a symbolic fixed array and
  returns a prefix of symbolic length; `Bytes::from_static` keeps the
  `bytes` reference counting out of the model. A heap copy of a symbolic
  length (`to_vec`) costs far more than a fixed array, so round trips
  assemble wire images with `leak_concat`, not `into_contiguous`.
- **Concrete bytes instead of assumptions.** CBMC does not prune paths
  under `kani::assume`, and values written into an array of more than 64
  bytes are not propagated through `Reader`. Harnesses therefore fix
  counts, lengths and dispatch bytes concretely (`decode_zeroed`, error
  context count) and split by variant (compression forms, ERROR context
  counts, negotiate-context types).
- **Translation invariance.** For chain walkers (compound, directory,
  stream, notify, create contexts, DFS), each step decodes `buf[pos..]` and
  `pos` only grows by a checked amount. One step at the first position
  therefore covers every later position.
- **`memcmp` unwind.** Comparing an N-byte array needs unwind N+1 (17 for
  GUIDs and lease keys, 25 for resume keys, 6 for the 4-byte protocol id).

### Limits

- Bounds are small: inputs of 6 to 160 bytes and chains of 1 or 2 elements.
  Round trips use fixed-length variable fields (2 to 4 bytes) and the
  concrete name "a". Every symbolic `String` content (even one ASCII byte)
  passed 6.5 GB.
- **No harness** (each one passed 6.5 GB, or ran past 6 minutes, in every
  formulation tried):
  - `DfsReferralResponse::decode` (V-KANI-SMB-005).
  - `NegTokenInit::decode_seq` and `NegTokenResp::decode_seq`, the two
    SPNEGO choices (V-KANI-SMB-006).
  - `wire::decode_utf16le` (strict), plus every round trip that builds a
    `String` from symbolic text (V-KANI-SMB-007). This also covers the OID
    arcs round trip, which uses 64-bit multiplication.
  - The NEGOTIATE response round trips and the response with contexts
    composed end to end. Its parts are proven separately.
  - The compound builder/splitter round trip.
  - The NEGOTIATE request and AUTHENTICATE_MESSAGE whole-message decoders.
    These are server-side only; the client never decodes them.
  These are covered by unit tests, proptests and the Samba integration
  tests instead.
- Kani checks the 64-bit target only. Unchecked `pos += next` additions in
  four chain walkers would overflow on 32-bit (V-KANI-SMB-004).
- Kani does not fail a harness with an unsatisfied cover. CI's "Every
  kani::cover! is satisfied" step does.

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
| `attrs_extended_count_bounded` | EXTENDED + any pair count + 0..=17 bytes | Every pair count above `remaining/8` (incl. `0xFFFFFFFF`) is refused before `reserve_exact` (the `vec_reserve_exact_stub` assertion checks it). Two pairs decode. |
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
only because the path was unreachable. Kani itself does **not** fail a
harness for that: a harness with "1 of 2 cover properties satisfied" still
prints VERIFICATION SUCCESSFUL and exits 0 (checked in review with an
impossible cover added to `reply_decode_dispatch`). The CI job therefore
has a separate step, "Every kani::cover! is satisfied", that fails when any
harness's satisfied count is below its total.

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
| `vec_with_capacity_stub` | `Vec::with_capacity` (also behind `BytesMut::with_capacity`; `<[T]>::to_vec` uses `with_capacity_in` and is not stubbed, but it only copies bytes already present) | It **asserts** `n <= 96`, which turns "no over-allocation" (property (b)) into a checked assertion: an input-controlled count reaching `with_capacity` unchecked would fail it. It then reserves a fixed 96 elements, which is at least what was asked and all a caller may rely on. That spares CBMC symbolic-size heap objects. |
| `vec_reserve_exact_stub` | `Vec::reserve_exact` | The same assertion (`additional <= 96`), then `Vec::reserve`. The ATTRS decoder sizes its extended pairs with `reserve_exact(count)`, not `with_capacity`, so without this stub the ATTRS allocation bound was **not** checked: in review, deleting the `count > remaining / 8` guard left `attrs_extended_count_bounded` and `attrs_decode_bounded` verifying, because the oversized reservation succeeds in CBMC and the pair loop then fails on the short input. With the stub both fail on the assertion. Naming the stub's `Allocator` parameter needs `#![cfg_attr(kani, feature(allocator_api))]` in `src/lib.rs`, which only Kani's nightly build sees. |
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

### Mutation checks (review)

To confirm the harnesses are not trivially true, the reviewer planted each
bug below in production code, ran the named harnesses, and reverted the
change exactly (`git diff` of the production files is empty afterwards).

| Planted bug | Harness result |
|---|---|
| NAME: `count > remaining / 12` guard removed (`packet.rs`) | `name_huge_count_short_packet` FAILED on "allocation sized beyond the input" in `Vec::<NameEntry>::with_capacity`; `name_decode_bounded` FAILED (CBMC out of memory, since the loop is no longer bounded) |
| ATTRS: `count > remaining / 8` guard removed (`attrs.rs`) | Before the `reserve_exact` stub: both ATTRS harnesses **verified** (gap). After: both FAILED on "reservation sized beyond the input" |
| `Cursor::need` off by one (`remaining() + 1 < n`, `wire.rs`) | `cursor_primitives_total` and `reply_decode_string_bodies` FAILED with index out of bounds in `Cursor::u8` and `Bytes::slice` |
| F-fuzz-005 reintroduced (literal compare tested before `*`, `config.rs`) | `wildcard_match_terminates_and_is_correct` FAILED: `got == spec(p, t)` |
| Impossible `kani::cover!` added to `reply_decode_dispatch` | Harness still reported SUCCESSFUL ("1 of 2 cover properties satisfied"), which is why CI checks the cover counts itself |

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

**Review re-run** (after adding `vec_reserve_exact_stub` to every codec
harness): `cargo kani -p fsfast-sftp -Z stubbing --output-format terse
--jobs 1` under `ulimit -v 9.5 GB`, with the SMB track's CBMC job (up to
6 GB) on the same machine: 20 of 21 verified in 1033 s, every cover
satisfied; `name_decode_bounded` ran out of memory. Re-run alone
(`--harness proto::kani_proofs::name_decode_bounded --exact`, `ulimit -v
10.5 GB`) it verified, 4/4 covers, 191 s, peak RSS 7.7 GB, the same as
before the stub. So 21 of 21 verify, but `name_decode_bounded` needs about
8 GB of free memory: keep `--jobs 1` for this crate on a 16 GB runner.

## Range planner (`fsfast-core`)

_Maintained by the autotuner track (ADR-0004 §9 step 2)._

`crates/fsfast-core/src/range.rs` `kani_proofs` has `plan_ranges_two` and
`plan_ranges_three`. They take fully symbolic ranges and a fully symbolic
`RangePolicy`, and assert the step-2 properties: no panic or overflow;
every index in exactly one group, or dropped if empty under `Drop`;
groups sorted by start; members inside their group; and multi-range
groups within `max_len`. Each harness also has `kani::cover!` points for
a merge, a split, and a guarded merge plus split.

**Status: not tractable, not in CI.** With Kani 0.68.0 / CBMC 6.11.0 on 4
cores, `plan_ranges_three` did not finish in 50 min. `plan_ranges_two`
did not finish in 24 CPU-min (kissat). A two-range variant with every
value bounded to `0..=6` or `u64::MAX-2..=u64::MAX` did not finish in 28
min. Bounding values did not help, so the cost is symbolic execution and
not the solver. The likely cause is std `sort_by_key` on a
symbolic-length `Vec`. The next step is a `#[kani::stub]` model of the
sort for N ≤ 3, as the SMB2 and SFTP harnesses stub other std code. Until
then, the same properties are checked by the proptests in
`crates/fsfast-core/tests/range_planner.rs` (ADR-0004 A0b note 17).
