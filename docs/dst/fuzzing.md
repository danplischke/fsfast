# Fuzzing the parsers and codecs

Part of the deterministic simulation testing plan (`docs/DST_PLAN.md`,
section 4.8 and Phase 0 track B). Every decoder that reads bytes from a
network peer, a configuration file or the command line has a
coverage-guided fuzz target. The same target code also runs on the pinned
stable toolchain as a deterministic replay of the committed corpora and
regressions, so a crasher found once is checked on every pull request.

## Layout

| Path | What |
|---|---|
| `fuzz/targets/` | `fsfast-fuzz-targets`: the target bodies (`fn(&[u8])`), the oracles, seed generation. A member of the main workspace, built on stable. |
| `fuzz/targets/tests/replay.rs` | Stable replay test: one `#[test]` per target over `fuzz/corpus/<target>/` and `fuzz/regressions/<target>/`. Runs in `cargo test --workspace`. |
| `fuzz/Cargo.toml`, `fuzz/fuzz_targets/*.rs` | The cargo-fuzz package (libFuzzer). Excluded from the main workspace (`exclude = ["fuzz"]` in the root `Cargo.toml`); built only with nightly. Each binary is one line calling the shared target. |
| `fuzz/corpus/<target>/` | Committed seed corpus: valid encodings, the smbprotocol/pyspnego reference vectors of `fsfast-smb-proto`, sample service responses and configuration files (`seed-*`, written by `gen-seeds`), plus a minimised corpus from local runs. |
| `fuzz/regressions/<target>/` | Minimised crashers. `F-fuzz-NNN-*` files are findings in `docs/dst/findings.md`. `oracle-*` files are past oracle false positives and must pass. |
| `fuzz/regressions/known-failures.txt` | Open findings: `<target>/<file> <finding id>`. The replay test requires these inputs to still fail (so a fix is noticed) and every other input to pass. |
| `fuzz/run.sh` | Build and run targets for a bounded time each (local and CI). |
| `.github/workflows/fuzz.yml` | Nightly job: eleven groups in parallel, a fixed time per target, corpus kept in the Actions cache, crashers uploaded as artifacts. |

## Targets

| Target | Code under test | Input shape | Oracles beyond no-panic and bounded allocation |
|---|---|---|---|
| `smb_frame` | `FrameDecoder` (streaming, chunk size from byte 0), `Header::decode`, `split_compound`, `RawMessage`, every SMB2 message decoder, `ErrorResponse` (symlink, share redirect, buffer size), `BreakMessage` | Direct TCP byte stream | Header round trip; every message that decodes re-encodes to the same value; error responses re-encode; frame count bounded by input |
| `smb_message` | One message body per type (byte 0 picks one of 32 request/response types; a valid header is synthesised) | Message body | `decode(encode(decode(x))) == decode(x)` |
| `smb_fscc` | FSCC information classes, directory listings of all 7 classes, change notifications, network interfaces, DFS referrals, symlink error data, share redirect, copychunk and validate-negotiate structures | Byte 0 selects the structure (and the directory class) | Re-encode idempotence of each structure; directory iteration terminates |
| `smb_auth` | NTLM NEGOTIATE/CHALLENGE/AUTHENTICATE, AV pairs, SPNEGO NegTokenInit/NegTokenResp, raw DER, the NTLM and SPNEGO client state machines fed the input as server tokens | Token bytes | Re-encode idempotence of every message; DER reader advances |
| `smb_transform` | `TransformHeader`, decryption with all four ciphers, signature verification with all three algorithms, `CompressionTransform` parse/encode/decompress | Frame bytes | Transform header and compression transform round trips; `decrypt(encrypt(x)) == x` with the input as plaintext; decompressed output is the only allowance beyond the input-proportional budget |
| `smb_roundtrip` | Structure-aware: headers, NEGOTIATE with contexts, CREATE with request/response contexts, READ/WRITE, IOCTL, QUERY_DIRECTORY/INFO, SET_INFO, error responses, directory listings, NTLM, SPNEGO, compound chains, compression transforms, signing | `arbitrary::Unstructured` drives construction | `decode(encode(v)) == v`; compound split restores each part byte for byte; a flipped bit fails signature verification |
| `sftp_packet` | `Reply::decode` (all types), `Request::decode`, `Version`, `FileAttributes`, `Limits`, `Statvfs` | Byte 0 = packet type, rest = body | Re-encode idempotence of everything that decodes; `encoded_len` agrees with `encode` |
| `sftp_frames` | `FrameAssembler` with a 64 KiB frame limit, chunk sizes from the first two bytes | Server byte stream | Frame count bounded; never buffers more than pushed |
| `sftp_roundtrip` | Structure-aware requests (all v3 and OpenSSH extension requests) and replies | `Unstructured` | `decode(encode(v)) == v`, replies through the frame assembler fed in pieces |
| `s3_xml` | `ListPage` (V2 and versions), ListBuckets, error documents, multipart upload id, copy/complete results, DeleteObjects results, versioning status, STS credentials, `Element`, `unescape` | Response body | **Differential**: the S3 and Azure XML parsers agree on acceptance and tree; escape/parse round trip of the body as text through both parsers; entries bounded by input |
| `azure_xml` | List Blobs (including `to_info` of each blob), List Containers, error bodies | Response body | XML differential as above |
| `gcs_json` | `objects.list` pages (`fuzz_list_page`), object and bucket resources, error bodies, OAuth token responses, ADC documents (`authorized_user`, `service_account` with PEM key parsing), Azure token responses and `az` CLI output, AWS credential JSON (ECS/IMDS/`credential_process`) | JSON body | |
| `http_links` | `decode_page` (charset from byte 0), fsspec's link regexes, `resolve_links`, `scheme_and_netloc` | Line 1 = page URL, rest = body | Every extracted link is a slice of the page; every resolved child is absolute `http(s)` or below the page URL |
| `http_headers` | `Content-Range`, the range classifier, `Retry-After`, HTTP dates, `size_from_headers`, strong ETags, the ISO 8601 parsers of S3, Azure and GCS, `redact_url` | Header values | Content-Range re-format round trip; **differential**: the three ISO 8601 parsers agree on the second when two accept; formatter/parser round trips for every second of years 1970..=9999; redaction never keeps the password |
| `http_fields` | `fsfast-http-proto`: `HeaderName`, `HeaderValue`, `Method`, `StatusCode`, `HeaderMap`; `has_option`; the `Transfer-Encoding` and `Content-Length` lists through `ResponseParser`; the request head encoder | Bytes 0-1 = status code, rest = one name, value or method, and field lines (`=` replaces, `!` removes, else added) | **Differential** against the `http` crate: same acceptance and text of names, values and methods, same fields in the same order after every input; no accepted value holds CR, LF or NUL; the combined value is the values joined with `, `; the list parsers agree with a second reading; what the encoder writes holds CR LF only as line ends and reads back as the fields given |
| `h1_response` | `h1::ResponseParser`, then `BodyDecoder` on what follows | Bytes 0-1 = method and piece sizes, rest = server byte stream | Same result for every split; no more than the head limit buffered; a head written out again reads the same; errors are final; **differential** against `httparse` with the differences listed in `fuzz/targets/src/h1.rs` |
| `h1_body` | `h1::BodyDecoder`: chunked, by length, until close | Byte 0 = framing, 1-2 = piece sizes, 3-4 = length | Same result for every split; never more content than input; errors are final; chunked: **differential** against a second decoder (`crates/fsfast-http-proto/tests/h1/reference.rs`) |
| `h2_frames` | `h2::frame::FrameDecoder` and the writers | Bytes 0-1 = piece sizes, rest = server byte stream | Same frames and errors for every split; never more than one frame of the advertised size buffered; connection errors are final; what decodes is written again as the same octets apart from padding, priority fields, reserved bits and undefined flags (SETTINGS: the same values); the input as a field block written by us reads back whole |
| `h2_conn` | `h2::conn::Connection` with the input as the server and the caller: server octets, opening, sending, reading, cancelling, the clock | Bytes 0-1 = piece sizes, rest = operations (described in `fuzz/targets/src/h2_conn.rs`) | A second account of the windows: no DATA beyond what was granted, no more credit given back than content received; never more streams than allowed; events of a stream in order; nothing but GOAWAY after a connection error; bounded tracking of closed streams; the same result however the server's octets are cut. H17 plays the corpus to `h2::client` too |
| `hpack_decode` | `hpack::Decoder` over a sequence of blocks, with table and list limits and settings changes | Byte 0 = limits, then blocks: setting byte, 16-bit length, octets | Table never above its size; output below the header list limit; errors are final; **differential** against a second decoder in `fuzz/targets/src/hpack.rs` that takes both tables from the text of RFC 7541 and decodes Huffman bit by bit (independent in code, not in authorship) |
| `hpack_roundtrip` | `hpack::Encoder` and `Decoder`, structure-aware | `Unstructured` drives fields, indexing, Huffman use and table size changes | `decode(encode(v)) == v` over many blocks; both tables equal; no sensitive name or marked value in the table |
| `ssh_config` | `resolve_str` (with `Include` lines removed, so the target never reads files), token expansion, `host_matches` | Line 1 = host alias, rest = config | **Differential**: `wildcard_match` against a reference dynamic-programming glob matcher |
| `known_hosts` | `KnownHosts::parse` (plain, hashed, negated, markers, key blobs through `fsfast_ssh::keys::PublicKey`), `check` with three fixed keys, `algorithms_for` | Line 1 = `host[:port]`, rest = file | |
| `sftp_url` | `strip_protocol`, `get_kwargs_from_urls`, `parent` for `sftp://` and `ssh://` | URL | |
| `azure_connstr` | Connection strings, SAS detection and normalisation, authority normalisation, `abfs://` path splitting and kwargs | String | `unquote(quote(s)) == s` |
| `aws_config` | `parse_ini`, `ProfileFiles::from_texts` (profiles, `sso-session`, `services`), nested keys, configured endpoints, `credential_process` splitting | config `\0` credentials | |
| `s3_paths` | s3fs path splitting (access-point and outposts ARNs), virtual-host checks, addressing names, endpoint URL building for untrusted keys and query values, SigV4 signing and presigning of the result | String | `url_decode_plus(uri_encode(s)) == s` |
| `paths` | SMB, GCS and core path helpers (`strip_protocol`, `parent`, kwargs, `join`, `ancestors`, dialect names) | String | Ancestors bounded by length |
| `cli_args` | `fsf` argument parsing (`parse_args`), `parse_location`, `parse_opt`, `auto_value`, `parse_size`, `scheme`, `redact_url` | Arguments separated by NUL | A size that parses re-parses from its decimal form; `redact_url` never keeps the password |
| `deflate_inflate` | `fsfast_deflate::inflate`, `Inflater` | Bytes 0-1 seed the chunking (0, 0: one piece), byte 2 selects the output limit, rest = raw DEFLATE | Never more than `max_out` per call; one-call and streaming results equal for any chunking of input and output room; errors stick; **differential** against flate2 (miniz_oxide): same accept/reject, same bytes, same end of stream (allow-list: a dynamic block announcing 31 or 32 distance codes, which we read and zlib refuses, in any block: the decoder reports that it read one) |
| `deflate_zlib` | `zlib::decompress`, `ZlibDecoder` | as above, zlib stream | as above; trailer is the Adler-32 of the output; flate2 differential |
| `deflate_gzip` | `gzip::decompress`, `GzipDecoder` (multi-member, header fields, FHCRC) | as above, gzip file | as above; header strings bounded and without NUL; member count and header independent of chunking; differential against flate2's `MultiGzDecoder`, which gets the file without the zero padding after members that we skip (as GNU gzip and CPython do) and flate2 refuses; the HDIST allow-list applies in every member |
| `deflate_ssh` | `ssh::SshDecompressor` | Byte 0 selects the per-packet limit, then packets (16-bit LE length + bytes) | Per-packet limit holds; an error is final; payload and error independent of packet boundaries; equal to what `ZlibDecoder` makes of the concatenation |
| `deflate_roundtrip` | `Deflater`, `ZlibEncoder`, `GzipEncoder`, `ssh::SshCompressor` at levels 1-9, with fuzzer-chosen pieces and sync flushes | Byte 0 level, 1 container, 2 how the rest is expanded (up to 128 KiB; five modes: as is, runs, repeated, copies, spread over pseudo-random bytes seeded by the input), 3 seed; rest = data | Our decoder returns the data with a limit of exactly its length and refuses one byte less; flate2 returns the data; sync flush marker; nothing after `Finish` |
| `ssh_private_key` | `keys::PrivateKey::from_bytes` (no passphrase, the test passphrase, a wrong one), `public_key_from_openssh_file`; through them the PEM, base64, DER, PKCS#1/SEC1/PKCS#8 and OpenSSH readers | Key file | A key that loads signs, and the signature verifies with its public key; its blob reads back equal through `from_blob`; the clear-text public key equals the private key's; a passphrase does not change the result of a file that needs none; parsing under 3 s. Key derivations above 4 bcrypt rounds / 16384 PBKDF2 iterations are not run |
| `ssh_public_key` | `PublicKey::from_blob`, `from_openssh_line`, `keys::verify::verify` with five committed keys | Blob, `.pub` line or signature blob | Blob round trip, blob to line to key; a signature that verifies names the algorithm |
| `ssh_wire` | `wire::Reader`, `kex::Reply::parse`, `dh::parse_kexdh_reply`, `parse_gex_reply`, `parse_gex_group`, `Group::from_peer`, the encoders of messages 30, 32, 34, `SharedSecret` | Payload | Whatever is read re-encodes to the bytes it was read from (one encoding per mpint); group within the request, odd, `1 < g < p - 1`, validates again |
| `ssh_kex` | `EcdhClient::finish` (five methods), `MlKem768X25519Client::finish` | Byte 0 = method, rest = reply payload or bare server value | Error of kind `InvalidPeerValue` or a secret of the right encoding and size; two clients agree. A key pair is generated per input (no public fixed-key constructor) |
| `ssh_kex_dh` | `DhClient::shared_secret`/`finish` for group 14 (fixed exponent) and for a server-sent group (`parse_gex_group`, `from_private_exponent`) | Byte 0 even: reply or bare `f`; odd: 16-bit length, group message, reply | K in range and equal to `bignum::mod_exp(f, x, p)`; `e` equal to `mod_exp(g, x, p)`. Slow: about 20 ms per exponentiation in the instrumented build |
| `ssh_transport` | `transport::Transport` with the fuzzer as the server, in two modes (the key exchange draws its ephemeral key from aws-lc, so no recorded stream gets past the signature check). **Raw stream**: identification lines, `SSH_MSG_KEXINIT`, negotiation, the reply parsers of all 13 methods. **Scripted server**: the target holds a real server side (ECDH on four curves, Ed25519/ECDSA/RSA host keys from `crates/fsfast-ssh/tests/data/keys`, the six ciphers, four MACs, three compressions, strict or not) and the input says what it does: packets with chosen payloads under the session keys, garbage, flipped bits, `KEXINIT`/reply/`NEWKEYS` in and out of order, tampered replies (wrong signature, other signer, zero value, changed host key), and the caller's `send_payload`, `rekey`, `send_ignore`, `set_authenticated`, `disconnect`, the clock | Byte 0: mode (bit 7) and form; bytes 1-2 seed the chunking; a raw stream, or options, limits and operations (4-bit code, 16-bit length, bytes) | The result does not depend on how the input is chunked (two runs); the receive buffer never offers more than the packet limit; bytes are taken or an event comes, never neither; no amplification of output; after an error every call returns that error and nothing more is written; everything the client writes opens under the session keys on the server side, in the order its caller sent it; payloads come out as sent, with their sequence numbers; every `PING` gets its `PONG`; after `KexDone` both sides hold the same session identifier and algorithms; `NEWKEYS` only after an honest reply; no host key or `KexDone` after a tampered one |
| `ssh_transport_packets` | `transport::codec::Opener` and `Sealer` with fixed keys: no cipher, AES-GCM (128, 256), ChaCha20-Poly1305, AES-CTR (128, 192, 256) with each of the four MACs | Byte 0 = form and direction, bytes 1-4 sequence number, 5-6 seed; then ciphertext to open, or a payload to seal | Opening at once and as the buffer grows give the same result; `NeedMore` is more than is there and within the limit; whatever opens is byte for byte what the sealer writes for that payload and padding; sealed packets open to their payload, also the second of a stream; one flipped bit never opens |
| `ssh_auth` | `auth::Authenticator`: every request method, `respond_info`, `abandon_info`, `set_server_sig_algs`, `signature_algorithm`, `SignatureRequest`, `receive` in each state (byte 0 prepares: nothing sent, service requested, ready, after `none`, a key query, a signed request, a password, keyboard-interactive) | Byte 0 = state and whether the transport encrypts; then operations: a server payload or a call of the driver | A model written from the module's documentation: every event only in a state that allows it, `SUCCESS` only as the answer to a request that can succeed (not to a key query, not unasked), a request only when ready and only for a method the server lists, no password or response without encryption, never `ssh-rsa`, limits (64 requests, 64 banners, 16 info rounds, 32 prompts), `PK_OK` matched byte for byte, our signed request verifies, nothing after a protocol error |
| `ssh_channel` | `channel::Connection`: `open`, `request_subsystem`, `keepalive`, `next_data`, `data_header`, `eof`, `close`, `receive` (all of 80 to 127), with windows and packet sizes from byte 0 (1 byte to 4 GiB) | Byte 0 = sizes; then operations: a server payload, data to send, a size | Windows counted independently from the payloads: we never send more than the server's window, its maximum packet or our limit, and nothing after EOF or close; data beyond our window or packet size is never an event; our window never exceeds the initial one and is given back exactly when half is used; every reply is the one the message asks for; nothing after a protocol error |
| `ssh_agent` | `agent::reply_len`, `Reply::parse`, `Identities`, `sign_request`, `signature_flags`; a `SIGN_RESPONSE` goes on into `Authenticator::request_publickey` | Byte 0 even: replies with their lengths, read as the driver reads them; odd: flags, key blob and data of a request | Lengths within 256 KiB; identities bounded by the limit and by the reply, re-encode to the reply's bytes, iterator complete; request frames parse back; flags other than 0, 2, 4 refused |
| `ssh_verify` | `keys::verify::verify` | Algorithm (index or name), key blob, signature, data | A signature that verifies (the seeds are `ssh-keygen`'s and `openssl`'s) no longer does with one bit of it flipped, with other data, or under another algorithm name; error kinds as documented |
| `text_codecs` | `fsfast-text`: `base64` (four codecs), `hex`, `percent` | Text to decode, and data to encode | What a base64 or hex decoder accepts is exactly what the encoder writes for the result; `decode(encode(x)) == x`; percent-decoded text is never longer; the encoders write only unreserved characters and triplets |
| `no_proxy` | `fsfast_http_transport` (native proxy rules) | Line 1 = URL, line 2 = a proxy variable, rest = `NO_PROXY` | A usable proxy is bypassed exactly where a second implementation of the list says; no value makes a covered host use a proxy |
| `http_date` | `fsfast_text::date` | Bytes 0-3 = current time, rest = date | Whatever parses lies in the years 1 to 9999, formats and parses again to the same second; an IMF-fixdate without a leap second formats to itself; the clock is asked for two-digit years only, and their date is at most 50 calendar years ahead of it and less than 50 behind |
| `json` | `fsfast_text::json` | A document | Read or refused as by `serde_json`, with the same value (floats at most two units in the last place apart, because it does not round every one correctly); written as it writes it, plain and indented (the last digit of a float half-way between two shortest texts aside), and read back as the same value |
| `ftp_reply` | `fsfast-ftp`: `ReplyDecoder` | Bytes 0-1 = piece sizes, rest = control connection byte stream | Same replies and same failure for every split; a reply written out reads back the same; codes 100-599; lines kept bounded |
| `ftp_mlsx` | `MlsxEntry::parse`, `facts`, `parse_time` | One `MLSD` line | The name is everything after the first space; what `parse_time` accepts formats back to the same digits (**differential** against `fsfast_text::date`) |
| `ftp_list` | `ListEntry::parse` | One `LIST` line | Fields hold no blanks; a link's name holds no arrow; an entry written again reads the same |
| `ftp_passive` | `parse_epsv`, `parse_pasv` | Reply text | The port is not 0 and stands in the text in the notation of the command |

Differential oracles against Python references (smbprotocol for SMB
frames, paramiko and sshfs for ssh_config, fsspec's regexes run by
Python's `re` for HTML links) are not in the inner loop: a Python call per
input would cut throughput by orders of magnitude. They are the natural
next step as a batch replay of the corpus through one Python process.

## Oracles

* **No panic**: any panic in the code under test is a crash.
* **Bounded allocation** (`fuzz/targets/src/alloc.rs`, with the measuring
  allocator of `fsfast_testkit::alloc`): a global allocator records, per
  thread, the peak of live heap bytes during the call. The budget is `1 MiB + 128 bytes per input byte` (plus twice the
  size of legitimately produced output, e.g. a successful decompression).
  An over-budget run is repeated once so that one-time lazy initialisation
  (a compiled regex) is not reported. While measuring, a single allocation
  above 256 MiB is refused, so an attacker-sized request aborts instead of
  swapping. libFuzzer additionally runs with `-rss_limit_mb=2048
  -malloc_limit_mb=1024` and ASan.
* **Round trip**: where a codec has both directions, a decoded value
  re-encodes and decodes to itself; structure-aware targets build values
  and check `decode(encode(v)) == v`.
* **Differential**: two implementations of the same contract must agree
  (see the table). The DEFLATE decoders are compared with flate2
  (miniz_oxide), a dependency of the targets package only. Where we
  decide differently from zlib on purpose, the comparison is kept exact
  instead of being switched off for the input: the decoder says whether
  it read the one header zlib refuses (a hidden accessor,
  `announced_more_than_30_distance_codes`), and a gzip file is given to
  flate2 without the zero padding (`without_gzip_padding`).
* **Model**: the state machines of `fsfast-ssh` (`ssh_auth`,
  `ssh_channel`, `ssh_transport`) run next to a model in the target that
  is written from their documentation; `ssh_transport`'s is a server that
  holds the other end of the session.
* **Hangs**: libFuzzer's `-timeout=10` per input.

## Running locally

```sh
# One-time: nightly and cargo-fuzz (only for fuzzing; the pinned stable
# toolchain stays the default).
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked

# Build all targets into target/fuzz and run each for 4 minutes, 3 at a time.
fuzz/run.sh -t 240 -p 3
# A subset, without rebuilding:
FUZZ_NO_BUILD=1 fuzz/run.sh -t 60 smb_frame s3_xml

# Equivalent cargo-fuzz invocation for one target:
cp Cargo.lock fuzz/Cargo.lock
cargo +nightly fuzz run --fuzz-dir fuzz --target-dir target/fuzz -O smb_frame \
    target/fuzz/work/smb_frame fuzz/corpus/smb_frame -- -max_total_time=60

# Stable replay of the corpora and regressions (what CI runs):
cargo test -p fsfast-fuzz-targets
# Regenerate the seed files after changing a seed:
cargo run -p fsfast-fuzz-targets --bin gen-seeds
```

`fuzz/run.sh` copies the root `Cargo.lock` into `fuzz/` before building so
the fuzz build uses the same dependency versions as the workspace
(`fuzz/Cargo.lock` is not committed). New corpus entries go to
`target/fuzz/work/<target>`; crashers to `target/fuzz/artifacts/<target>/`.

## Handling a crasher

1. Minimise: `target/fuzz/x86_64-unknown-linux-gnu/release/<target>
   -minimize_crash=1 -runs=100000 <crash file>` (or `cargo fuzz tmin`).
2. Copy the minimised input to `fuzz/regressions/<target>/F-fuzz-NNN-<short-name>`.
3. Add a section to `docs/dst/findings.md` with the reproducer, and a line
   `<target>/F-fuzz-NNN-<short-name> F-fuzz-NNN` to
   `fuzz/regressions/known-failures.txt`.
4. Whoever fixes the bug removes the line from `known-failures.txt`; the
   input then stays in `regressions/` and must pass on every pull request.
   (The replay test fails if a known failure starts passing, so a fix
   cannot forget this step.)

Before filing, check that the failure is the code's and not the oracle's:
an oracle that is too strict (a round trip through an encoder that
normalises on purpose, a "password leaked" check that matches the same text
in the host name) is fixed in `fuzz/targets/src/`, with a comment saying
why, and the target is rerun. The first campaign had eight such false positives (see
Results).

To keep fuzzing a target past an open finding, run it in fork mode so
known crashers are recorded but do not stop the run:
`FUZZ_EXTRA_ARGS="-fork=1 -ignore_crashes=1" fuzz/run.sh -t 240 <target>`.

A crasher that aborts the process (stack overflow, or a single allocation
above the oracle's 256 MiB refusal limit) cannot be caught by the replay
test's `catch_unwind`. Do not put such an input in `regressions/` until it
is fixed: store it under `fuzz/regressions/aborting/<target>/`, which the
replay test does not read, and name that path in the finding. None has
been found so far; the bounded-allocation oracle panics (catchable) rather
than aborting for anything under 256 MiB.

## CI

* **Every pull request**: `cargo test --workspace` includes
  `fsfast-fuzz-targets`'s replay test (milliseconds per target).
* **Nightly** (`.github/workflows/fuzz.yml`): eleven groups (SMB; SFTP and
  SSH configuration; object stores and HTTP; the HTTP/1.1 parser; the
  HTTP/2 and HPACK codecs and the HTTP/2 connection; HTTP field values;
  configuration and CLI; DEFLATE; SSH keys and key exchange; the SSH
  protocol state machines; the FTP decoders) run
  in parallel, `fuzz/run.sh -t 180 -p 2` each, 15 to 20 minutes of fuzzing
  per group after the build. A new target goes into a group in the
  workflow's matrix, or the nightly job does not run it. The grown corpus
  is saved in the Actions cache and restored the next night; crashers and logs are uploaded as artifacts and
  turn the job red. A manual run can choose the time per target and a
  subset of targets. The nightly job keeps failing while a known finding
  is rediscovered; that is intended (the finding is open).

## Results (first campaign, 2026-12-09)

All 22 targets, built with cargo-fuzz 0.13.2 on nightly rustc 1.102 with
`-O` (libFuzzer, no sanitizer). Run on 4 cores, 3 targets at a time:

- Round 1: the 13 SMB/SFTP/XML/JSON/HTML targets for 300 s each, the rest
  for 180 s each.
- Later rounds: targets that stopped early on a crash were rerun after
  triage, in fork mode where the crash was a real open finding.

Coverage is libFuzzer's `cov:` (edges).

| Target | Execs (round 1) | cov | Outcome |
|---|---|---|---|
| `smb_frame` | 1.17 M | 3442 | clean |
| `smb_message` | 1.06 M | 4717 | clean |
| `smb_fscc` | 1.29 M | 3149 | clean |
| `smb_auth` | 1.0 M (round 6) | 2223 | clean after four oracle fixes (see below) |
| `smb_transform` | fork mode, 240 s | 1306 | F-fuzz-004 (209 crashers, all one bug) |
| `smb_roundtrip` | 483 k | 4467 | clean |
| `sftp_packet` | 1.28 M | 1353 | clean |
| `sftp_frames` | 988 k | 474 | clean |
| `sftp_roundtrip` | 303 k | 1387 | clean |
| `s3_xml` | 737 k | 1984 | clean (F-fuzz-001 reachable; found by probe) |
| `azure_xml` | 1.15 M | 2777 | clean |
| `gcs_json` | 951 k + fork 240 s | 3696 | clean in timed runs; F-fuzz-002/003 found by probe |
| `http_links` | 921 k | 5706 | clean |
| `http_headers` | fork 240 s | 3713 | F-fuzz-001 (rediscovered by the fuzzer in round 2) |
| `ssh_config` | fork 240 s | 1548 | F-fuzz-005 (17 crashers, all one bug) |
| `known_hosts` | 565 k | 1238 | clean |
| `sftp_url` | 814 k | 355 | clean |
| `azure_connstr` | 654 k | 938 | clean |
| `aws_config` | 496 k | 1253 | clean |
| `s3_paths` | 204 k | 6468 | clean |
| `paths` | 637 k | 1088 | clean |
| `cli_args` | 220 k (round 3) | 5396 | clean after two oracle fixes |

Findings F-fuzz-001 to F-fuzz-006 are recorded in `docs/dst/findings.md`,
and their inputs are in `fuzz/regressions/` (F-fuzz-006 was found by code
review while verifying F-fuzz-001; the `http_headers` target reaches it).

Oracle false positives fixed during triage (not bugs):

- NTLM NEGOTIATE: the encoder derives `OEM_*_SUPPLIED` from the fields.
- NTLM AUTHENTICATE and CHALLENGE: the encoders write the VERSION field
  even when an old-layout message decoded without it, and they write
  Unicode only. The client refuses non-Unicode servers, so this is never
  reached.
- `redact_url`: the password text also appeared in the host name, in the
  user name, or overlapped the `***` marker.

The grown corpora (about 27 k inputs, 110 MB) were not committed. CI
keeps its own in the Actions cache. `fuzz/corpus/` holds the seeds
generated from the test vectors.

## Results (DEFLATE and SSH targets, 2026-12-22)

The 16 targets of `fsfast-deflate` and `fsfast-ssh`, built on nightly
2026-12-07 with the flags of `cargo fuzz build -O` (libFuzzer, no
sanitizer, debug assertions). One target at a time on a shared machine
with 4 cores under load (load average 15 to 20), so the execution counts
are low: the six state machine and codec targets for 300 s each, the
other ten (their second run) for 120 s each. One run each.

| Target | Time | Execs | cov | Outcome |
|---|---|---|---|---|
| `ssh_transport` | 300 s | 47 k | 4246 | clean after one oracle fix (see below) |
| `ssh_transport_packets` | 300 s | 1.35 M | 478 | clean |
| `ssh_auth` | 300 s | 205 k | 1197 | clean |
| `ssh_channel` | 300 s | 660 k | 436 | clean |
| `ssh_agent` | 300 s | 1.35 M | 526 | clean |
| `ssh_verify` | 300 s | 1.24 M | 395 | clean |
| `deflate_inflate` | 120 s | 446 k | 857 | clean |
| `deflate_zlib` | 120 s | 434 k | 917 | clean |
| `deflate_gzip` | 120 s | 422 k | 1268 | clean |
| `deflate_ssh` | 120 s | 410 k | 634 | clean |
| `deflate_roundtrip` | 120 s | 77 k | 1611 | clean |
| `ssh_private_key` | 120 s | 468 k | 1936 | clean |
| `ssh_public_key` | 120 s | 522 k | 512 | clean |
| `ssh_wire` | 120 s | 490 k | 368 | clean |
| `ssh_kex` | 120 s | 377 k | 376 | clean |
| `ssh_kex_dh` | 120 s | 6.0 k | 664 | clean |

No crash, timeout or slow unit in code under test. `ssh_transport` runs
every input twice through a whole session (a key exchange each, RSA host
keys among them): about 160 executions per second. `ssh_kex_dh` is slow
for the reason in the table of targets.

Oracle false positive fixed during triage (not a bug):

- `ssh_transport` (30 s into its first run): a scripted server that sends
  a packet before its identification line. RFC 4253, 4.2 lets a server
  send lines before the identification string, so the client reads the
  packet's bytes as such a line, and the payload the oracle expected is
  never delivered. The oracle now takes such a script as a raw stream.
  Input: `fuzz/regressions/ssh_transport/oracle-packet-before-identification`.

### After the review of the DEFLATE targets (2026-12-22)

Changes to the oracles and inputs, none of them from a fuzzer finding:

- The allow-list for HDIST 31/32 looked at the first block of a raw or
  zlib stream only. A stream with such a block later, or in a gzip member,
  is read by us and refused by flate2, and the target reported it. Inputs:
  the seeds with the block after an empty stored block and inside gzip
  members; `tests/replay.rs`,
  `hdist_31_is_allowed_in_any_block_and_any_container`.
- `gzip::decompress` and `GzipDecoder` now skip zero bytes after a member
  (tar's padding). `deflate_gzip` compares with flate2 on the file without
  that padding; `tests/replay.rs`, `gzip_zero_padding_is_not_a_finding`.
- `deflate_roundtrip` has a fifth way to make its input, pseudo-random
  bytes with the fuzzer's bytes spread over them. With `-max_len=16384`
  the encoder otherwise never sees more than 16 KiB that do not compress:
  less than one block (32 768 tokens) and a quarter of its buffer. The
  unit test `random_mode_gives_the_encoder_incompressible_data_beyond_its_buffer`
  shows from the output that blocks are closed by the token count and that
  more stored data than the buffer holds goes through. One path stays
  unreached, by this mode and by the tests: a single block of more than
  65 535 bytes written as two stored blocks (`write_stored`'s loop for one
  block). Such a block holds at most 32 768 tokens, so at least half of
  them are references, and no input was found for which stored is then
  the smallest encoding.
- `tests/replay.rs`, `the_nightly_workflow_runs_every_target`: the matrix
  of `.github/workflows/fuzz.yml` and the registry name the same targets.
