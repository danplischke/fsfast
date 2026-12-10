# DST findings

Bugs found by the deterministic-simulation-testing tools (DST_PLAN). Each
entry: id, component, symptom, reproducer, why it is a bug, severity guess.
Entries are verified and fixed in a later stage.

## F-mock-001: S3 reports a committed multipart upload as failed after a lost `CompleteMultipartUpload` response

- **Component:** `crates/fsfast-s3/src/write.rs:200-236` (`S3PartSink::complete`, sent
  `retry_safe(true)`) and `crates/fsfast-s3/src/write.rs:445-457` (`close` aborts on any
  error).
- **Symptom:** S3 completes the upload, the response is lost (connection dropped before or
  in the middle of the response, or a 500 after the commit). The transport retries the
  POST; the upload no longer exists, so the retry gets `404 NoSuchUpload`. `close()` /
  `pipe_file` returns `ErrorKind::NotFound` ("The specified upload does not exist") and then
  sends `AbortMultipartUpload`, although the object is stored with exactly the caller's
  bytes. Observed for all three ways of losing the response.
- **Reproducer:** `cargo test -p fsfast-s3 --test requests -- --ignored
  lost_complete_multipart_response_keeps_the_committed_write` (in-process fake S3, no
  services; the test is `#[ignore]`d with this id until fixed). Ops seen:
  `CreateMultipartUpload, UploadPart x3, CompleteMultipartUpload, CompleteMultipartUpload,
  AbortMultipartUpload`.
- **Why it is a bug:** exactly-once oracle (DST_PLAN 4.5 family 2): an error's kind must be
  consistent with what happened; a write the server committed is reported as `NotFound`.
  The caller will typically retry or clean up a write that succeeded. AWS documents that a
  retried `CompleteMultipartUpload` can fail with `NoSuchUpload` after a successful first
  attempt; the client can disambiguate (e.g. `HeadObject` and compare the multipart ETag /
  size) before reporting failure. With `WriteMode::CreateNew` the same path ends in a false
  error as well. Listed as a candidate in DST_PLAN 8.3 ("First targets").
- **Severity guess:** medium (false failure of a successful large write; no data loss; the
  abort is a no-op on a completed upload).
- **Status:** fixed. Fix: "fsfast-s3: recognise our own multipart commit when a retried
  CompleteMultipartUpload gets NoSuchUpload" -- `S3PartSink::complete`
  (`crates/fsfast-s3/src/write.rs`) now, on `NoSuchUpload`, sends `HeadObject` and compares
  the object's ETag with the multipart ETag of exactly the uploaded parts
  (`"<md5 of the binary part MD5s>-<count>"`, verified against RustFS); a match means the
  object holds exactly the caller's bytes, so the write is reported as successful (and no
  abort is sent). Otherwise (no object, other bytes, part ETags that are not MD5s as with
  SSE-KMS/SSE-C, HEAD failure) the original `NotFound` is reported as before. The
  create-only 412 variant stays under F-mock-003 (decision 3). Tests:
  `lost_complete_multipart_response_keeps_the_committed_write` (un-ignored; fails without
  the fix for all three loss modes), `genuine_no_such_upload_on_complete_is_reported`
  (`crates/fsfast-s3/tests/requests.rs`), `write::tests::multipart_etag_is_md5_of_part_md5s`.
  The fake S3 in `requests.rs` now reports S3's multipart ETag for completed uploads.

## F-mock-002: S3 orphans a multipart upload when the `CreateMultipartUpload` response is lost

- **Component:** `crates/fsfast-s3/src/write.rs:113-133` (`ensure_upload`, `retry_safe(true)`
  with the comment "An orphaned upload from a lost response is harmless; botocore retries
  this too").
- **Symptom:** the first `CreateMultipartUpload` is applied, its response is lost, the retry
  creates a second upload. The write succeeds through the second upload; the first one is
  never completed or aborted and stays in `ListMultipartUploads` (until a lifecycle rule
  removes it). Observed for all three ways of losing the response: `2
  CreateMultipartUpload sent`, `1 multipart upload(s) left behind`, result `Ok`.
- **Reproducer:** `cargo test -p fsfast-s3 --test requests -- --ignored
  lost_create_multipart_response_leaks_no_upload` (no services). The fault-proxy tier
  counts such leftovers as the known issue `orphaned-multipart-upload`
  (`crates/fsfast-chaos`, final leak check).
- **Why it is a bug:** no-leaks-at-quiescence oracle (DST_PLAN 4.5 family 4: "multipart
  uploads"). The leftover upload holds no parts here, but it is server state the client
  created and lost track of; the code comment documents it as an accepted trade-off
  matching botocore, so this may be closed as "documented" rather than fixed. A fix could
  list uploads for the key after a retried create and abort the extra ones.
- **Severity guess:** low.

**Status: not fixed, judged not a bug by the independent verifier.** The reproducer does fail as described. `cargo test -p fsfast-s3 --test requests -- --ignored lost_create_multipart_response_leaks_no_upload` reports, for all three Lost modes (BeforeResponse, MidBody, ServerError), that 2 CreateMultipartUpload requests were sent and 1 empty upload was left behind, and the write itself succeeds with the correct bytes. So the observation is accurate, but it is not a bug. 1. The reference implementation behaves the same way. s3fs `_call_s3` retries `create_multipart_upload` on S3_RETRYABLE_ERRORS (socket.timeout, HTTPClientError, IncompleteRead, ResponseParserError, ClientPayloadError). botocore's standard retry handler also retries 500 InternalError and connection errors for every operation, CreateMultipartUpload included. So s3fs and boto3 leave exactly the same orphan when this response is lost. Matching the reference is fsfast's stated contract. 2. The behaviour is a documented, deliberate trade-off. The code at crates/fsfast-s3/src/write.rs:113-133 says "An orphaned upload from a lost response is harmless; botocore retries this too". The finding entry itself admits it "may be closed as documented". 3. It cannot be avoided in general.

## F-mock-003: false `AlreadyExists` / `NotFound` after a lost response (known open issue, decision 3)

- **Component:** create-only writes: `crates/fsfast-s3/src/write.rs:801-818` (small
  `PutObject` with `If-None-Match: *`), `crates/fsfast-gcs/src/write.rs:428` (media upload
  with `ifGenerationMatch=0`), `crates/fsfast-azure/src/write.rs:299-320` (`put_blob`
  with `If-None-Match: *`; the block-list commit path recognises its own commit, the
  single Put Blob path does not); deletes: `crates/fsfast-gcs/src/ops.rs:120-133`,
  `crates/fsfast-azure/src/ops.rs:546-564`; GCS `objects.move` against a server that
  ignores `x-goog-gcs-idempotency-token`: `crates/fsfast-gcs/src/ops.rs:240-245`.
- **Symptom (observed with the lost-response mocks):** the request is applied, the
  response is lost, the retry is refused because of the first attempt's effect:
  - create-only write: S3 412, GCS 412, Azure 409 -> `AlreadyExists` for the caller's own,
    successfully stored object (all three loss modes);
  - delete: GCS and Azure 404 -> `NotFound` for a delete that was applied (GCS answers Ok
    when the 204 itself arrived and only its empty body was cut); S3 is unaffected
    (`DeleteObject` answers 204 for missing keys);
  - GCS `mv` on a server that ignores the idempotency token: `NotFound` although the move
    happened (real GCS deduplicates on the token; covered by
    `lost_move_reply_with_idempotency_token_succeeds`).
  The stored state is always correct (exactly one application); only the reported outcome
  is wrong.
- **Reproducer:** `cargo test -p fsfast-s3 --test requests lost_create_only -- --nocapture`;
  `cargo test -p fsfast-gcs --test lost_response -- --nocapture`;
  `cargo test -p fsfast-azure --test lost_response -- --nocapture` (the tests accept both
  outcomes and print the one observed; they assert the state). The fault-proxy oracle
  reports these as known issues `false-already-exists` / `false-not-found`.
- **Why it is a bug (or not):** DST_PLAN section 14 decision 3 is pending: either
  disambiguate (re-read and compare; idempotency tokens where the service has them) or
  keep and document. The HTTP backend avoids the create-only case by never retrying
  create-only uploads (`crates/fsfast-http/src/write.rs:72-80`), at the price of reporting
  a transport error for a stored file.
- **Severity guess:** low to medium, pending decision 3.

**Status: not fixed, judged not a bug by the independent verifier.** I reproduced the behaviour exactly as reported, but it is not a defect under the reference implementations or fsfast's documented contract. What the three reproducers showed (all tests pass): - S3 create-only PutObject: AlreadyExists (HTTP 412 PreconditionFailed) in all three fault modes (BeforeResponse, MidBody, ServerError). - GCS: create-only upload gives AlreadyExists (412) in all modes. Delete gives NotFound (404) for BeforeResponse and ServerError, and Ok for MidBody. Move without token support gives NotFound in all modes. Move with the idempotency token succeeds. - Azure: create-only Put Blob gives AlreadyExists (409 BlobAlreadyExists) and Delete Blob gives NotFound (404), both in all modes. In every case the stored state was correct: the operation was applied exactly once. Why I judge it not a bug: 1. Reference parity. The fsspec reference implementations behave the same way. - s3fs: put_object with IfNoneMatch='*' goes through botocore, whose default retries cover connection errors and 5xx. A retried 412 PreconditionFailed is mapped to FileExistsError (s3fs/errors.py:146-149). - gcsfs: retry_request retries transient errors and 5xx (gcsfs/retry.py:148-185).

## F-spike-001: the first world in a process that uses the getrandom crate hashes differently (simulator)

- **Component:** `crates/fsfast-sim/src/bin/dst/interpose.rs:87-103` (the `getrandom`
  override counts every call, including zero-length ones) together with
  `crates/fsfast-sim/src/interpose.rs` `fill_random`/`counters` (the count is folded into
  the trace hash by `world.rs` at the end of a run). The trigger is getrandom 0.4.3's Linux
  backend: `backends/linux_android_with_fallback.rs:35` probes `getrandom(NULL, 0, 0)` once
  per *process* to cache a function pointer.
- **Symptom:** the first world in a process whose code reaches the getrandom crate (rand's
  `ThreadRng`, so every russh/SFTP Layer B world) records `interposer random draws 3`; every
  later run of the same seed records `2`. Everything else in the trace is identical, but the
  trace hash differs, so the double run, position independence and the cross-process replay
  report a divergence for whichever seed happens to run first (seen as "intermittent" because
  the explanation re-runs are both warm). Seen in spike 1: 1 of 300 russh seeds "diverged" in
  a sweep, always the first russh world of the process.
- **Reproducer:** `RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim
  SPIKE_WORLD=spike-russh SPIKE_SEED=0 cargo test -p fsfast-sim --test spike_wire first_run
  -- --ignored --nocapture` prints the first divergent event (`End interposer random draws 3,
  clock reads 120` vs `... draws 2, clock reads 120`) for any seed. A gdb breakpoint on the
  override shows the extra call coming from `getrandom::backends::linux_android_with_fallback::init`
  under `rand::rngs::thread::rng` from `russh::keys::key::safe_rng`.
- **Why it is a bug:** DST_PLAN 4.7: "seed X gives hash H wherever and whenever it runs".
  The counter is meant to detect code that draws randomness outside the seams; a process-wide
  one-time availability probe that returns no bytes is not such a draw, and counting it makes
  the hash depend on process history. The memory and net worlds do not reach the getrandom
  crate, which is why the existing checks never saw it. Suggested fix: do not count calls with
  `len == 0` (or count only bytes served). tests/spike_wire.rs works around it by running one
  throwaway russh world first.
- **Severity guess:** low for fsfast, medium for the simulator: false nondeterminism reports
  (and false cross-process replay failures) in every SFTP Layer B world until fixed.
- **Status:** fixed. Fix: "fsfast-sim: do not count zero-length random requests in the
  interposer (F-spike-001)". `fsfast_sim::interpose::fill_random` returns early for an empty
  buffer (still served or passed through as before) without touching `random_calls` or the
  stream, so getrandom's once-per-process probe no longer reaches the hash; the `getrandom`
  override only treats `len == 0` as such a probe (a null buffer with `len > 0` now goes to
  libc, which reports `EFAULT`, instead of returning 0). The warm-up world in
  `tests/spike_wire.rs` is removed. Tests: `interpose::tests::zero_length_random_is_not_counted`
  (unit, fails without the fix with counters `(1, 0)` instead of `(0, 0)`) and the reproducer
  `first_run` in `tests/spike_wire.rs`, which now asserts that the first and second runs of a
  process hash the same (it failed at event 152 without the fix; passes for seeds 0, 1, 2, 7,
  42). `sweep` with `SPIKE_SEEDS=300` and no warm-up: 0 of 300 russh seeds diverge.

## F-fuzz-001: S3 ISO 8601 parser panics on a non-ASCII character in a 4-byte UTC offset

- **Component:** `crates/fsfast-s3/src/encode.rs:205-206` (`parse_iso8601`, offset arm
  `4 => (&rest[..2], &rest[2..])`). Reached from every S3 XML timestamp
  (`crates/fsfast-s3/src/xml.rs:455` `LastModified` in listings, `:470`, `:514`, `:561`,
  `:718`) and from credential expirations (`crates/fsfast-s3/src/credentials/mod.rs:202`
  `AWS_CREDENTIAL_EXPIRATION`, `:617` ECS/IMDS/`credential_process` JSON).
- **Symptom:** panic `end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3
  of string)` at `encode.rs:206:28` when the text after `+`/`-` is 4 *bytes* long but
  contains a multi-byte character, e.g. `2024-01-01T00:00:00+1é1`. The length check counts
  bytes, the slice then cuts inside the character.
- **Reproducer:** `fuzz/regressions/http_headers/F-fuzz-001-iso8601-offset-char-boundary`
  (the bare timestamp) and `fuzz/regressions/s3_xml/F-fuzz-001-lastmodified-offset-char-boundary`
  (a `ListBucketResult` whose `<LastModified>` holds it); both listed in
  `fuzz/regressions/known-failures.txt`. Replay: `cargo test -p fsfast-fuzz-targets --test
  replay -- http_headers s3_xml` (passes while the inputs still fail). With cargo-fuzz (nightly):
  `cargo +nightly fuzz run --fuzz-dir fuzz --target-dir target/fuzz -O http_headers
  fuzz/regressions/http_headers/F-fuzz-001-iso8601-offset-char-boundary`. Found by the
  `s3_xml` probe and rediscovered by the `http_headers` fuzzer.
- **Why it is a bug:** a parser of server/environment-supplied text must reject malformed
  input (`None`), not panic. A malicious or broken S3-compatible endpoint can abort a
  listing (`ls`/`find`/`info`) with a panic, which in `fsfast-py` surfaces as a
  `PanicException` instead of an `OSError`. RFC 3339 offsets are ASCII digits only.
- **Severity guess:** medium (remote-triggerable panic from a hostile or broken endpoint;
  no memory unsafety).
- **Status:** fixed. Fix: "fsfast-s3: parse ISO 8601 UTC offsets on bytes, ASCII digits only
  (F-fuzz-001)". `parse_iso8601` now slices the offset as bytes and requires every offset
  field to be exactly two ASCII digits, so any non-ASCII or non-digit offset (also `+1:+1`,
  which `u32::from_str` used to accept) returns `None`. Regression tests:
  `fsfast-s3` `encode::tests::iso8601_offset_non_ascii_is_rejected` and
  `xml::tests::listing_with_non_ascii_last_modified_offset` (both panicked before the fix).
  Both fuzz inputs stay in `fuzz/regressions/` and were removed from `known-failures.txt`;
  `cargo test -p fsfast-fuzz-targets --test replay` passes with them as ordinary regressions.

## F-fuzz-002: Azure token response with a huge `expires_on` panics (SystemTime overflow)

- **Component:** `crates/fsfast-azure/src/auth/token.rs:110` (`parse_token_response`:
  `UNIX_EPOCH + Duration::from_secs(s)` unchecked; `json_secs` at `:92-98` saturates any
  large or float value to `u64::MAX`). Used for managed identity / workload identity /
  client-secret token endpoint responses.
- **Symptom:** panic ``overflow when adding duration to `SystemTime` `` at `token.rs:110:9` for
  `{"access_token":"t","expires_on":1e30}`.
- **Reproducer:** `fuzz/regressions/gcs_json/F-fuzz-002-token-expires-on-overflow` (listed in
  `known-failures.txt`); `cargo test -p fsfast-fuzz-targets --test replay gcs_json`. Found by
  the `gcs_json` probe (the target also covers the Azure token parsers).
- **Why it is a bug:** the response comes from the network (IMDS, an identity endpoint or a
  proxy in front of it); out-of-range values must produce a `Protocol` error or be clamped,
  not panic. `checked_add` (or `SystemTime::checked_add`) fixes it.
- **Severity guess:** low to medium (needs a broken or hostile token endpoint).
- **Status:** fixed. Fix: "fsfast-azure: reject token expiries SystemTime cannot hold
  instead of panicking (F-fuzz-002, F-fuzz-003)". A new helper `epoch_plus` uses
  `SystemTime::checked_add` and returns `ErrorKind::Protocol` ("... out of range") when it
  overflows. It covers both `expires_on` (epoch) and `expires_in` (relative to `now`), which
  had the same unchecked add. Regression test: `fsfast-azure`
  `auth::token::tests::token_response_expiry_overflow_is_an_error`, which panicked before the
  fix. The fuzz input stays in `fuzz/regressions/` and was removed from `known-failures.txt`;
  `cargo test -p fsfast-fuzz-targets --test replay gcs_json` passes with it as an ordinary
  regression.

## F-fuzz-003: Azure CLI output with a huge `expires_on` panics (SystemTime overflow)

- **Component:** `crates/fsfast-azure/src/auth/token.rs:450` (`AzureCli::parse_output`, same
  unchecked `UNIX_EPOCH + Duration::from_secs(s)` as F-fuzz-002).
- **Symptom:** panic ``overflow when adding duration to `SystemTime` `` at `token.rs:450:13` for
  `{"accessToken":"t","expires_on":18446744073709551615}`.
- **Reproducer:** `fuzz/regressions/gcs_json/F-fuzz-003-azure-cli-expires-on-overflow` (listed in
  `known-failures.txt`); `cargo test -p fsfast-fuzz-targets --test replay gcs_json`.
- **Why it is a bug:** as F-fuzz-002; the input is the output of the local `az` process, so
  the trigger is a broken or substituted CLI. Same fix.
- **Severity guess:** low.
- **Status:** fixed, by the same change as F-fuzz-002 ("fsfast-azure: reject token expiries
  SystemTime cannot hold instead of panicking (F-fuzz-002, F-fuzz-003)").
  `AzureCli::parse_output` now goes through `epoch_plus` and returns `ErrorKind::Protocol`.
  Regression test: `fsfast-azure` `auth::token::tests::cli_output_expiry_overflow_is_an_error`,
  which panicked before the fix. The input was removed from `known-failures.txt`, and the
  `gcs_json` replay passes.

## F-fuzz-004: SMB compression transform pre-allocates the announced size (allocation amplification)

- **Component:** `crates/fsfast-smb-proto/src/crypto/compression.rs:143`
  (`CompressionTransform::decompress`: `BytesMut::with_capacity(size)` where `size` is the
  header's `OriginalCompressedSegmentSize`, bounded only by `MAX_TRANSPORT_FRAME_LEN`
  = 16 MiB, `crates/fsfast-smb-proto/src/framing.rs:17`).
- **Symptom:** a 16-byte frame (`\xfcSMB` + `OriginalCompressedSegmentSize = 0x003dffff` +
  zero fields) makes `decompress` allocate about 4 MB before any payload is checked; the
  bounded-allocation oracle reports `peak 4063247 live bytes for a 16-byte input (budget
  1050624 ...)`. Up to 16 MiB per frame is possible.
- **Reproducer:** `fuzz/regressions/smb_transform/F-fuzz-004-decompress-prealloc` (listed in
  `known-failures.txt`); `cargo test -p fsfast-fuzz-targets --test replay smb_transform`.
  The `smb_transform` fuzzer found 209 crashers, all this bug.
- **Why it is a bug:** DST_PLAN fuzz oracle "allocation bounded by input size": a peer can
  make the decoder reserve up to 16 MiB for a few bytes of input. The capacity should grow
  with the payloads actually present (or be capped by the sum of the declared payload
  sizes after they are validated). Note: `fsfast-smb` does not negotiate compression today
  (no caller of `decompress` in `crates/fsfast-smb/src`), so this is reachable only through
  the `fsfast-smb-proto` API.
- **Severity guess:** low (not reachable from the SMB backend today; bounded at 16 MiB).

**Status: fixed (superseded).** The Kani track of the verification wave found the same over-reservation independently (docs/verification/findings.md, V-KANI-SMB-001) and fixed it: `decompress` now reserves `CompressionTransform::initial_capacity()`, the announced size capped by what the payloads can actually produce, so a valid message still gets one exact allocation. The reproducer no longer trips the oracle and was removed from `known-failures.txt`; it stays in `fuzz/regressions/` as a regression input. The earlier verdict below is kept for the record.

*Earlier verdict:* not fixed, judged not a bug by the independent verifier. I reproduced the oracle trip but rejected the finding. The input is 16 bytes: fc 53 4d 42 ff ff 3d 00 followed by zeros. It is listed in fuzz/regressions/known-failures.txt, and `cargo test -p fsfast-fuzz-targets --test replay smb_transform` passes, which means the input still fails the bounded-allocation check in fuzz/targets/src/alloc.rs, called from fuzz/targets/src/smb.rs:524 with Budget::DEFAULT. The code does what the finding says: crates/fsfast-smb-proto/src/crypto/compression.rs:143 calls `BytesMut::with_capacity(size)`, where `size` is the header's OriginalCompressedSegmentSize, after checking it against MAX_TRANSPORT_FRAME_LEN (0xFFFFFF). I still judge it not a bug. The cause is the test's rule, not the decoder: (1) The rule "allocation bounded by input size" does not fit a decompressor. Under MS-SMB2 a valid compressed message of a few dozen bytes (Pattern_V1: one pattern byte plus a 32-bit repeat count) must expand to OriginalCompressedSegmentSize bytes, up to about 16 MiB. A correct decoder has to allocate that much for valid input this small, so how much it allocates for a malformed input of the same size shows no flaw.

## F-fuzz-005: ssh_config wildcard matcher treats `*` in the pattern as a literal when the subject has `*`

- **Component:** `crates/fsfast-sftp/src/ssh/config.rs:428-437` (`wildcard_match`: the
  literal/`?` arm is tested before the `*` arm, so a pattern `*` facing a subject `*` is
  consumed as a literal and no backtrack point is recorded). Callers: `host_matches`
  (`:403`, `:407`, `Host`/`Match host` patterns) and `Include` globbing (`:214`).
- **Symptom:** `wildcard_match("*", "*?", false)` returns `false`; the expected result is
  `true` (`*` matches any string). The differential oracle in `fuzz/targets/src/sftp.rs:411`
  reports `wildcard_match("*", "*?", false) disagrees with the reference`.
- **Reproducer:** `fuzz/regressions/ssh_config/F-fuzz-005-glob-literal-star` (bytes `*\n*?`:
  pattern line, subject line; listed in `known-failures.txt`); `cargo test -p
  fsfast-fuzz-targets --test replay ssh_config`. The `ssh_config` fuzzer found 17 crashers,
  all this bug.
- **Why it is a bug:** OpenSSH `match_pattern()` (`match.c`) always treats `*` in the
  pattern as a wildcard; a `Host *` block (or `Host a*`) must match every subject, including
  one containing `*` or `?`. Wrong result rather than a crash. Host names with `*` are
  unusual, so practical impact is small (an `Include` glob against a file name containing
  `*` is the more plausible case).
- **Severity guess:** low.
- **Status:** fixed. Fix: "fsfast-sftp: treat `*` in ssh_config patterns as a wildcard
  even when the subject has a literal `*`" -- `wildcard_match`
  (`crates/fsfast-sftp/src/ssh/config.rs`) now tests the `*` arm before the literal/`?` arm,
  so a pattern `*` always records a backtrack point (as OpenSSH `match_pattern()` does).
  Regression test: `ssh::config::tests::wildcard_star_facing_literal_star` (`cargo test -p
  fsfast-sftp --lib wildcard_star_facing_literal_star`; fails without the fix). The fuzz input
  `fuzz/regressions/ssh_config/F-fuzz-005-glob-literal-star` stays as a regression and now
  passes (`cargo test -p fsfast-fuzz-targets --test replay ssh_config`); its line was
  removed from `fuzz/regressions/known-failures.txt`.

## F-fuzz-006: Azure ISO 8601 parser panics on a non-ASCII character in the UTC offset

- **Component:** `crates/fsfast-azure/src/time.rs:99` (`parse_iso8601`: `o.len() == 6 &&
  &o[3..4] == ":"` slices by byte without a char-boundary check; `o[1..3]` at `:100` has
  the same problem). Caller: `crates/fsfast-azure/src/auth/token.rs:454` (Azure CLI
  `expiresOn`).
- **Symptom:** panic `start byte index 3 is not a char boundary; it is inside 'é' (bytes
  2..4 of string)` at `time.rs:99:78` for `2024-01-01T00:00:00+1é:1` (offset text 6 bytes,
  4 characters).
- **Reproducer:** `fuzz/regressions/http_headers/F-fuzz-006-azure-iso8601-offset-char-boundary`
  (listed in `known-failures.txt`); `cargo test -p fsfast-fuzz-targets --test replay
  http_headers`. Found by code review while verifying F-fuzz-001 (the S3 input of F-fuzz-001
  does not reach this arm); the `http_headers` target reaches it, the fuzzer had not hit it
  yet. The GCS parser (`crates/fsfast-gcs/src/info.rs:94-100`) checks the ASCII `:` at byte
  3 first and is not affected.
- **Why it is a bug:** as F-fuzz-001: malformed text must be rejected with `None`, not panic.
  The input is the local `az` CLI's output, so the trigger is a broken or substituted CLI.
- **Severity guess:** low.
- **Status:** fixed. Fix: "fsfast-azure: parse ISO 8601 UTC offsets on bytes, ASCII digits
  only (F-fuzz-006)". `parse_iso8601` now matches the offset as the byte pattern
  `[+-]DD:DD` and requires ASCII digits, so non-ASCII or non-digit offsets return `None`.
  This also rejects `+01:+1`, which `i64::from_str` used to accept. Regression test:
  `fsfast-azure` `time::tests::iso_offset_non_ascii_is_rejected`, which panicked before the
  fix. The input was removed from `known-failures.txt`;
  `cargo test -p fsfast-fuzz-targets --test replay http_headers` passes with it as an ordinary
  regression.
