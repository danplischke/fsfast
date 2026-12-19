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
- **Update 2026-12-18:** decision 3 is made for create-only writes (DST_PLAN section
  14): they are retried only when the service refused them, so the false `AlreadyExists`
  is gone for S3 `PutObject` and `CompleteMultipartUpload`, the GCS media upload and
  Azure Put Blob; a lost response is now an error that says the outcome is unknown. The
  false `NotFound` after a lost delete response is unchanged and still open.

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

**Status: fixed (superseded).** The Kani track of the verification wave found the same over-reservation independently (docs/verification/findings.md, V-KANI-SMB-001) and fixed it: `decompress` now reserves `CompressionTransform::initial_capacity()`, the announced size capped by what the payloads can actually produce, so a valid message still gets one exact allocation. The reproducer no longer trips the oracle and was removed from `known-failures.txt`; it stays in `fuzz/regressions/` as a regression input. Since F-fuzz-007 `checked_size` takes the place of `initial_capacity`. The earlier verdict below is kept for the record.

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

## F-fuzz-007: SMB compression transform fills memory for a frame it then refuses

- **Component:** `crates/fsfast-smb-proto/src/crypto/compression.rs`
  (`CompressionTransform::decompress`).
- **Symptom:** a 45-byte frame with one `Pattern_V1` payload announces 4 MB and repeats its
  pattern far more often than that. `decompress` reserved the announced size before it
  compared the two. Up to 16 MiB per frame. Found by the nightly `smb_transform` run of
  2026-12-19.
- **Why the fix of F-fuzz-004 did not cover it:** that one capped the reservation by what the
  payloads claim to produce, and a pattern can claim anything. A pattern shorter than the
  announced size was filled in before the frame was refused, too.
- **Reproducer:** `fuzz/regressions/smb_transform/F-fuzz-007-pattern-size-mismatch`;
  `cargo test -p fsfast-fuzz-targets --test replay smb_transform`.
- **Severity:** low. `fsfast-smb` does not negotiate compression and refuses such frames, so
  only the `fsfast-smb-proto` API reaches this code.

**Status: fixed.** `CompressionTransform::checked_size` compares the sizes before anything is
allocated.

## Phase 1 findings (core, engine, testkit, memory)

Found by the Phase 1 worlds (`core`, `engine`, `testkit`; see
`docs/dst/phase1-candidates.md` for the full candidate list and the not-bug
verdicts). Every finding has a tag. The base world counts it
(`finding:<tag>`), and the `-strict` world fails on it, which is the
reproducer. Replay lines assume
`export RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_DIR=target/sim;
cargo build -p fsfast-sim --bin dst; D=target/sim/debug/dst`. When a finding
is fixed, remove its tag from the world's `KNOWN` list
(`crates/fsfast-sim/src/worlds/{core,engine,testkit}.rs`) so the base world
guards against regressions. Fixed so far: F-p1-004, F-p1-003 (copies only; its tag
stays known, see the entry).

**Production reachability of the core-default findings (review).** The core world drives
core's default bodies over memory through `DefaultsFs`. Which in-tree backends keep each
default (no override, checked by `grep 'async fn <name>' crates/fsfast-<backend>/src`):
`makedirs` and `touch` (F-p1-006, F-p1-007): `fsfast-azure` only. `get_file` (F-p1-002 to
F-p1-005): `fsfast-azure` and `fsfast-smb`. `copy_via_stream` (F-p1-002, F-p1-003,
F-p1-011): `fsfast-smb`'s cross-share copy. `cat_file`: every backend overrides it.
`cat_ranges`: every backend except memory and gcs keeps the default (over its own
`read_ranges`). Memory and local override all of them. Third-party backends get
every default.

## F-p1-001: `FileReader::close` returns Ok after a failed or cancelled close without closing

- **Component:** `crates/fsfast-engine/src/reader/mod.rs:782-789`. `closed = true` is set
  before `self.ctx.handle.close().await`.
- **Symptom:** the first `close()` fails (or is cancelled while it waits). The second
  `close()` returns Ok immediately, and the underlying handle's close never completes: the
  handle leaks (a server-side handle stays open on SMB/SFTP).
- **Reproducer:** `$D replay --world engine-strict --seed 0x1` (`[reader-close-after-failure]
  reader 0: an earlier close() failed or was cancelled; a second close() returned Ok without
  closing the handle`). Counted in 1441 of 10k `engine` seeds.
- **Why it is a bug:** callers (`fsfast-py` file objects, `with` blocks) retry or rely on a
  successful `close()` to mean released. DST_PLAN 8.1 candidate 1.
- **Severity guess:** medium (resource leak on flaky networks).
- **Status:** open.

## F-p1-002: core defaults accept a short `read_at` from a pinned handle

- **Component:** `crates/fsfast-core/src/fs.rs` `get_file` (`:401-425`), `copy_via_stream`
  (`:580-604`), `cat_file`/`cat_ranges` (`:267-290`). None of them checks that `read_at`
  returned the requested length.
- **Symptom:** a handle returns fewer bytes than asked inside the file (a contract
  violation the backend must not commit, but which a buggy backend or a proxy can). The
  default writes a shifted/short copy and returns Ok. `get_file` produces a local file that is
  not a copy of any version, and `cp_file` a short target.
- **Reproducer:** `$D replay --world core-strict --seed 0x5c` (`get_file(...) returned Ok
  but the local file (Some(108) bytes) is not a full copy of any version (a read_at returned
  short)`). 1445 of 30k `core` seeds.
- **Why it is a bug:** silent data corruption. A length check costs nothing and turns it into an
  error. DST_PLAN 8.1 candidate 2.
- **Severity guess:** low to medium (review): silent corruption, but reachable only through a
  backend that breaks the `read_at` exact-length contract of `fs.rs:165-171` on a pinned
  handle; no in-tree backend is known to. Defence in depth (a length check is free). Was
  "high" in the build report.
- **Status:** open.

## F-p1-003: core defaults accept a short read from an unpinned handle racing a truncate

- **Component:** as F-p1-002. The trigger is a legitimate one: an unpinned handle (no
  snapshot) on a file truncated during the copy returns a short middle chunk.
- **Symptom:** `cp_file`/`get_file` return Ok with a copy that has a hole shifted out of it
  (later chunks are appended right after the short one).
- **Reproducer:** `$D replay --world core-strict --seed 0x24c` (`[unpinned-short-read-accepted]
  op 13: cp_file(...)`). 81 of 30k `core` seeds.
- **Why it is a bug:** the result matches no version of the source, and no prefix of any
  version either. fsspec's sequential reads would get a short final read, not a shifted
  middle. Expected: an error, or a copy of a consistent prefix.
- **Severity guess:** medium.
- **Status:** fixed (for `cp_file`/`copy_via_stream` and `get_file`, the scope of this
  finding). Fix: "fsfast-core: end or fail a chunked copy when an unpinned source shrinks"
  -- both defaults in `crates/fsfast-core/src/fs.rs` now pass every chunk through
  `short_chunk_ends_copy`. A chunk shorter than asked on a handle whose
  `current_size()` is `Some` ends the copy after that chunk when it is non-empty (the
  copy so far is a consistent, possibly torn, prefix ending at the file's new end, like
  fsspec's sequential `get_file`), or when it is empty and the file now ends exactly at
  its offset; otherwise the call fails with `PreconditionFailed` (the file is shorter than
  the bytes already copied). Later in-flight chunks are dropped. `current_size` is only
  called on a short chunk. Pinned handles are unchanged (F-p1-002). Tests:
  `crates/fsfast-core/tests/unpinned_short_read.rs` `cp_file_never_commits_a_shifted_copy`,
  `get_file_never_writes_a_shifted_copy` and `cp_file_ends_at_the_new_end_of_file` (all
  three failed before the fix: e.g. `ABCDefIJKLMNOP`, 14 bytes, for a 16-byte source cut to
  6). `$D replay --world core-strict --seed 0x24c` now PASSes. In 30k `core-strict` seeds
  the tag dropped from 81 to 2 hits, neither a copy: `cat_ranges` (`0x51e`: pieces of
  `[0, 0, 4]` bytes for three ranges read at different times) and `cat_file` (`0x4903`:
  `Suffix(7)` resolved against the size at open returned 0 bytes after a shrink). Those
  are the `cat_file`/`cat_ranges` defaults over an unpinned handle, not fixed here and
  still to be triaged (fsspec's `cat_ranges` reads each range independently, so results
  from different versions may be acceptable and the oracle too strict), so
  `unpinned-short-read-accepted` stays in the `core` world's `KNOWN` list.
- **Close-out (G-7, 2026-12-11): residual scope triaged, not a bug; tag no longer known.**
  The `cat_file`/`cat_ranges` defaults over an unpinned handle return exactly what fsspec
  returns. fsspec `AbstractFileSystem.cat_file` (`spec.py:845-867`) resolves a negative
  start against `f.size`, taken at open, then `f.read`s, which returns what is there (short
  after a shrink); `cat_ranges` (`spec.py:901-933`) is one independent `cat_file` per range.
  Core's `cat_file` resolves the range against `h.size()` (at open) and reads once;
  `read_ranges_coalesced_within` clamps each range to the size at open, reads each merged
  group once, and slices each member with `.min(data.len())`. A short merged read therefore
  cuts its members at the end of the version it read; it never shifts them (offsets are
  relative to the group start), so the F-p1-003 failure mode (a hole shifted into the
  result) cannot occur there. The two replays (`core-strict` `0x51e`: pieces `[0, 0, 4]`;
  `0x4903`: `Suffix(7)` -> 0 bytes; and `0x2a0f102f8cc00245`: pieces `[8, 0, 0, 0]`) are each
  a range resolved at open and cut at the end of one later version. The oracle was made
  precise rather than dropped (`crates/fsfast-sim/src/worlds/core.rs`
  `World::read_ok_clamped`, `clamped_piece_ok`): on an unpinned substrate a piece must be its
  range, resolved against a version `a` alive at open, cut at the end of a version `b` no
  older than `a`, read in one piece or torn across versions no older than `a`. A shifted
  piece, a hole, a short read inside `b` or bytes of a version replaced before the open
  still fail. Planted check: a mutant of `read_ranges_coalesced_within` that shifts the
  pieces of a short merged read fails the base `core` world (`[unpinned-short-read-accepted]
  ... read_ranges(...) returned pieces of [9, 0, 18, 5] bytes matching no version`, 4 of 30k
  seeds at base `closeout1`); unit test `worlds::core::tests::
  clamped_piece_is_the_range_cut_at_the_end_of_one_version`. With the oracle precise,
  `unpinned-short-read-accepted` was removed from the core world's `KNOWN` list, so any
  regression of F-p1-003 now fails the base world. Two attribution fixes came with it:
  `check_no_partial` (cancelled copies) now attributes a partial target published by the
  write handle's drop to `copy-cancel-publishes-partial` (F-p1-011, the mechanism that
  published it) even if a read of the copy was short (base `closeout2` seed
  `0xe929792502e94347` failed as `unpinned-short-read-accepted` before), and accepts a
  target the cancelled copy committed explicitly when it is what a completed copy may commit
  (a full or torn copy of a version, as when a copy ends early on a shrunk source).

## F-p1-004: a cancelled core `get_file` leaves a truncated local file

- **Component:** `crates/fsfast-core/src/fs.rs:401-425`. `remove_file(local)` runs only when
  the download completes with `Err`. Dropping the future skips it.
- **Symptom:** after a Python `KeyboardInterrupt`, an asyncio cancellation or a timeout,
  the destination exists with 0..N bytes.
- **Reproducer:** `$D replay --world core-strict --seed 0x160` (`get_file("/d0/b3/",
  "/local/c1/f2") was cancelled and left 0 bytes in the local file`). 89 of 30k `core` seeds.
- **Why it is a bug:** the doc comment promises "a partially written local file is removed
  on failure". A truncated file looks like a complete download to `make`-style tools. DST_PLAN
  8.1 candidate 3. (Truncation *before* the first byte on an error is fsspec behaviour and
  not a bug.)
- **Severity guess:** medium (triage: low to medium, since fsspec itself leaves partial files
  on error and interrupt; fsfast's own doc comment is what it breaks).
- **Status:** fixed. Fix: "fsfast-core: remove a cancelled get_file's partial local file" --
  `get_file` (`crates/fsfast-core/src/fs.rs`) arms a `RemoveOnDrop` guard once
  `localio::create` has returned and disarms it after the call's own error-path cleanup, so
  dropping the future after the local file was created removes it with a synchronous unlink.
  New additive seam API for that: `localio::sync::remove_file` and
  `LocalIo::remove_file_sync` (provided method, default `block_on(remove_file)`;
  `MemLocalIo` overrides it). Cancelling before `create` returns leaves an existing file
  untouched (the sim never truncated it). Residual gap on a real disk: a cancel while
  tokio's blocking `open` is still in flight can still leave the empty file it creates.
  Tests: `crates/fsfast-core/tests/get_file_cancel.rs`
  `cancelled_get_file_removes_partial_local_file` (failed before the fix) and
  `get_file_cancelled_before_create_keeps_existing_file`; the tag
  `get-file-cancel-leaves-partial` is removed from the core world's `KNOWN` list, so the
  base `core` world now fails on a regression (`$D replay --world core --seed 0x160`).
  `$D replay --world core-strict --seed 0x160` passes; 0 of 30k `core-strict` seeds hit the
  tag (was 89), with `get-file:cancelled` reached in 930 seeds.

## F-p1-005: core `get_file` buffers outside any memory budget

- **Component:** `crates/fsfast-core/src/fs.rs:408-412`: `buffered(max_concurrency)` over
  `request_size` chunks.
- **Symptom:** up to `request_size x max_concurrency` bytes in flight per call (16 x 8 MiB =
  128 MiB with default hints), unaccounted. Many parallel `get` calls multiply it.
- **Reproducer:** `$D replay --world core-strict --seed 0x52` (`get_file had 28 bytes of
  reads in flight outside any memory budget (world budget 8 = 2 x request_size ...)`).
- **Why it is a bug:** PLAN's memory budget is meant to bound buffered data. Backends that
  rely on the default `get_file` bypass it. DST_PLAN 8.1 candidate 3.
- **Severity guess:** low to medium (memory spikes, not wrong results).
- **Status:** open.

## F-p1-006: core `makedirs(exist_ok=True)` fails with AlreadyExists under a concurrent mkdir

- **Component:** `crates/fsfast-core/src/fs.rs:322-335` (check `info`, then `mkdir`).
- **Symptom:** a concurrent creator wins between the two calls, and `makedirs` returns
  `AlreadyExists` although the directory exists and `exist_ok` is set.
- **Reproducer:** `$D replay --world core-strict --seed 0x49d`. 65 of 30k `core` seeds.
- **Why it is a bug:** `exist_ok=True` must be idempotent under races (fsspec local uses
  `os.makedirs(exist_ok=True)`, which handles `EEXIST`). Fix: treat `AlreadyExists` from
  `mkdir` as success when a re-check finds a directory. DST_PLAN 8.1 candidate 4.
- **Severity guess:** medium (spurious failures in parallel pipelines). Triage: medium for
  the core default. In-tree it is latent: `fsfast-azure`'s `mkdir` maps an existing container
  to Ok, so no in-tree backend reaches the race. Third-party backends whose `mkdir` reports
  an existing directory as `AlreadyExists` (the fsspec memory behaviour) do.
- **Status:** fixed. Fix: "fsfast-core: makedirs(exist_ok) tolerates a concurrent mkdir".
  The default `makedirs` (`crates/fsfast-core/src/fs.rs`) now handles `AlreadyExists` from
  `mkdir` with `exist_ok` by re-checking with `info`. If a directory is there, the call
  returns Ok. If a file is there, or the path vanished again, the call returns the original
  `AlreadyExists`. If the re-check itself fails, the call returns that error rather than
  `AlreadyExists`, because nothing established that a non-directory is in the way. This
  deviates from CPython, whose `os.makedirs` re-checks with `path.isdir`, which swallows the
  error. `exist_ok=False` behaviour is unchanged. Regression tests are in
  `crates/fsfast-core/tests/makedirs_race.rs`:
  `makedirs_exist_ok_tolerates_concurrent_directory_creation` (fails before the fix),
  `makedirs_exist_ok_reports_recheck_failure_not_already_exists` (DST seed `core-strict
  0x655`: an injected `Io` on the re-check), `makedirs_without_exist_ok_still_reports_concurrent_directory`
  and `makedirs_exist_ok_still_fails_when_a_concurrent_file_wins`.
  `$D replay --world core-strict --seed 0x49d` and `--seed 0x655` both PASS. In
  `dst run --world core-strict --seeds 10000`, no `makedirs-*` violation remains. The
  `makedirs-race` tag is still in `worlds/core.rs` `KNOWN`, which the non-strict world
  tolerates. It can be removed once the sim owner agrees.

## F-p1-007: core `touch(truncate=False)` truncates a file created concurrently

- **Component:** `crates/fsfast-core/src/fs.rs:430-438` (check `exists`, then `pipe_file`
  with empty data).
- **Symptom:** a file created between the check and the write is replaced by an empty
  file, and `touch` returns Ok.
- **Reproducer:** `$D replay --world core-strict --seed 0x16c` (`touch("/x_y1/café",
  truncate=False) returned Ok and replaced an existing 5-byte file with an empty one`). 61 of
  30k `core` seeds.
- **Why it is a bug:** data loss contrary to `truncate=False`. Fix: create with
  `WriteMode::CreateNew` (conditional create) where the backend supports it, and treat
  `AlreadyExists` as the "existing file" path. DST_PLAN 8.1 candidate 4.
- **Severity guess:** medium (data loss, narrow window).
- **Status:** open.

## F-p1-008: memory: one of two concurrent appenders loses its data while `close()` returns Ok

- **Component:** `crates/fsfast-memory/src/store.rs:583-593` (`Inner::commit` returns `None`
  when the entry's generation changed since the handle opened). The write handle
  (`src/handles.rs`, publish) ignores the `None`.
- **Symptom:** two append handles on one file; both `close()` return Ok; the second
  committer's bytes appear nowhere in the final content.
- **Reproducer:** `$D replay --world core-strict --seed 0x4` (`an appender's close() returned
  Ok but its 5 bytes [a1, ...] appear 0 times in the final content`). In 7838 of 30k `core`
  seeds (every seed with the append race).
- **Why it is a bug:** silent loss that the caller has no way to see, and an fsspec parity
  divergence. Review correction: fsspec does **not** lose either append here. Its
  `MemoryFileSystem._open(path, "ab")` returns the stored `MemoryFile` itself, positioned at
  its end, so both handles append to one buffer. Checked with the installed fsspec:
  `pipe("/x", b"base")`, open two `"ab"` handles, write `b"A"` and `b"B"`, close both in
  order: fsspec `cat("/x") == b"baseAB"`, `fsfast.MemoryFileSystem` gives `b"baseA"`.
  Whether to merge appends (fsspec parity) or report an error is an owner decision, left
  open. DST_PLAN 8.1 candidate 5.
- **Severity guess:** medium (silent data loss, parity break; memory is a test/cache backend).
- **Status:** fixed (merge, for fsspec parity; the owner question "merge or error" was settled
  by CLAUDE.md's parity rule, since fsspec keeps every append). Fix: "fsfast-memory: append a
  write handle's new chunks when another handle wrote to its file". `MemFile` gains an
  `identity` (the generation it was created with; kept across commits/appends, new on
  replace). When `Inner::commit` sees a changed generation, the handle calls the new
  `Inner::commit_append`: if the entry is still the same file object, its unpublished chunks
  are appended at the current end (O_APPEND-like; order is publish order, the documented
  "visible on flush/close" difference) and the handle continues from the merged content.
  A replaced or deleted file still orphans the handle (fsspec parity, unchanged). After a
  merge, the handle's abort point becomes the pre-merge entry, so `abort` never rolls back or
  deletes other handles' published data. Tests: `crates/fsfast-memory/tests/concurrent_append.rs`
  (`concurrent_appenders_keep_every_append` = the triage reproduction, `baseABBCCC`;
  `interleaved_flushing_appenders_keep_every_append`; `appender_and_creator_share_the_file`;
  `appender_to_replaced_file_is_orphaned`; `abort_after_merge_keeps_other_handles_data`). The
  first three failed before the fix (`baseA`, `basea1a2`, `A`). `$D replay --world core-strict
  --seed 0x4` passes; 300 `core-strict` seeds (76 with the append race) show no
  `memory-append-lost`. The tag is still listed in `KNOWN` in
  `crates/fsfast-sim/src/worlds/core.rs` (not edited by this fix).
  Re-verified at 37c3c63: with the `commit_append` fallback disabled, 4 of the 5
  `concurrent_append` tests fail (`baseA` vs `baseABBCCC`); restored, all pass,
  `$D replay --world core-strict --seed 0x4` passes, and `dst run --world core-strict
  --seeds 300` reports no `memory-append-lost` (its 14 failures are other open findings:
  `short-read-accepted`, `get-file-unbudgeted`).

## F-p1-009: `PartUploader::bytes_written` counts the bytes of a failed write

- **Component:** `crates/fsfast-engine/src/upload.rs:388`: `self.accepted +=
  data.len()` before `dispatch(part).await?` can fail.
- **Symptom:** after a write fails, `bytes_written()` includes the failed write's bytes.
  Python's `f.tell()` (and `WriteHandle::bytes_written`) over-reports.
- **Reproducer:** `$D replay --world engine-strict --seed 0xd` (`bytes_written() is 18 after a
  failed write of 2 bytes; only 16 bytes were accepted`). 1461 of 10k `engine` seeds.
- **Why it is a bug:** callers resuming an upload after an error trust the count.
  DST_PLAN 8.1 candidate 8.
- **Severity guess:** low (the uploader is sticky-failed anyway; only the count is wrong).
- **Status:** open.

## F-p1-010: FileReader block cache returns a stale error after a failed prefetch or a cancelled read

- **Component:** `crates/fsfast-engine/src/reader/blocks.rs:148` (`forget_failed` runs only
  when a read returns `Err`). A failed *prefetch* (readahead of blocks no read has asked for
  yet), or a read that is cancelled while its fetch fails, leaves the failed entry cached.
- **Symptom:** after the backend has recovered, the next read of that block fails with the old
  error. A retry of the same read then succeeds (the failing read ran `forget_failed`).
- **Reproducer:** `$D replay --world engine-strict --seed 0x26f5` (cancelled read) and
  `--seed 0x170c` (prefetch failure surfaced to a later read). The engine world turns faults
  off (`SimCtx::set_quiet`) for a heal phase and reads every reader again: the first read must
  succeed. 2 of 10k `engine` seeds.
- **Why it is a bug:** an error from a fetch that nobody awaited is reported to a later,
  unrelated read, after the fault has gone. Python callers see a spurious `OSError` once.
- **Severity guess:** low.
- **Status:** open.

## F-p1-011: a cancelled default `cp_file` publishes a truncated target on memory

- **Review note on reachability:** `MemoryFileSystem` overrides `cp_file`/`mv_file` with
  atomic store operations, so production memory never runs this default. The world runs the
  core default over memory handles through `DefaultsFs`. In production the
  mechanism (`copy_via_stream` not aborting its write handle when dropped) is reached by
  `fsfast-smb`'s cross-share copy fallback (`crates/fsfast-smb/src/lib.rs:585`) and by any
  backend that keeps the default `cp_file`. Whether the partial target becomes visible there
  depends on that backend's write handle (SMB writes in place).

- **Component:** `crates/fsfast-core/src/fs.rs:580-604` (`copy_via_stream` aborts the
  write handle only on `Err`, not on drop), with `crates/fsfast-memory/src/handles.rs:401-408`
  (`MemoryWriteHandle::drop` publishes pending data "like Python GC").
- **Symptom:** cancelling `cp_file` (or `mv_file`, before its delete) mid-copy leaves the
  target holding a prefix of the source.
- **Reproducer:** `$D replay --world core-strict --seed 0xbaf` (`after cancellation "/b0/space "
  held a truncated copy (6 bytes) of its source (source versions of [29] bytes)`). 32 of 30k
  `core` seeds.
- **Why it is a bug:** a copy must be all or nothing, or at least must not look complete. The
  default could abort on drop (a guard). Memory's drop-publish matches fsspec for user file
  objects, but internal copies should not rely on it. Which of the two to change is left to the
  fix stage; the world accepts either fix.
- **Severity guess:** low to medium (review; was medium): see the reachability note.
- **Status:** open.

## F-p1-012: testkit passes a backend whose `mkdir(create_parents=false)` creates missing parents

- **Component:** `crates/fsfast-testkit/src/checks/` (`mkdir_rmdir`); no check calls
  `mkdir(path, create_parents=false)` with a missing parent.
- **Symptom:** the `testkit` world's `Broken` wrapper with fault `MkdirAlwaysParents` passes
  the whole suite.
- **Reproducer:** `$D replay --world testkit-strict --seed 0x19`
  (`[testkit-misses:MkdirAlwaysParents]`).
- **Why it is a bug:** this is the "testkit check that passes broken backends" class. fsspec's
  local `mkdir(create_parents=False)` raises `FileNotFoundError` for a missing parent.
- **Severity guess:** low (test gap).
- **Status:** fixed. `mkdir_rmdir` now ends with a missing-parent case
  (`mkdir_missing_parent` in `crates/fsfast-testkit/src/checks/dirs.rs`): `mkdir(d/p/c,
  create_parents=false)` with `d` missing must either fail with `NotFound` and create nothing
  (fsspec local, `os.mkdir`), or succeed without creating the parent, i.e. after `rmdir(d/p/c)`
  neither `d/p` nor `d` exists (fsspec memory records only the leaf; the parent is implied).
  Any other error kind fails. Regression tests: `mkdir_without_parents_must_not_create_them`
  (`crates/fsfast-memory/tests/testkit_detects_faults.rs`, fails before the check) and the
  pinned seed `f_p1_012_mkdir_always_parents_is_caught`
  (`crates/fsfast-sim/tests/testkit_regressions.rs`, `testkit-strict` seed 0x19).
  `MkdirAlwaysParents` was removed from `KNOWN_MISSES` in `crates/fsfast-sim/src/worlds/testkit.rs`.

## F-p1-013: testkit never calls `info` on paths deeper than four components

- **Component:** `crates/fsfast-testkit/src/checks/` (`info`, `find`).
- **Symptom:** fault `InfoDeepPathsMissing` (info returns NotFound for paths with more than four
  components) passes the suite.
- **Reproducer:** `$D replay --world testkit-strict --seed 0x3`.
- **Why it is a bug:** a test gap. Backends with prefix-depth bugs (S3 delimiter handling, SMB
  path length) would pass.
- **Severity guess:** low.
- **Status:** open.

## F-p1-014: memory `clear()` reset the generation counter; a stale write handle then clobbered a new file (fixed in review)

- **Component:** `crates/fsfast-memory/src/store.rs` `Inner::clear`. This was a regression
  introduced by this track's determinism seam (per-store generation counter instead of
  the process-global `AtomicU64`), uncommitted, not in HEAD.
- **Symptom:** `clear()` replaced the whole `Inner`, generation counter included, so
  generations restarted at 1. A write handle opened before the clear matched a file created
  after it with the same path and generation. Its `abort()` deleted that unrelated new file
  (or its `close()` overwrote it).
- **Reproducer:** `cargo test -p fsfast-memory --test clear_generation` (new). It fails with
  the track's seam (`cat_file` of the new file: NotFound) and passes on HEAD and after the fix.
- **Fix (review):** `clear()` keeps the counter. The seam is again behaviour-preserving.
- **Severity:** medium (silent deletion), test-only API (`clear`, `clear_global`) but exposed
  to Python.
- **Status:** fixed.

## Phase 1 findings (Python bridge and CLI)

Found by the Python/CLI cheap tier (DST_PLAN 8.7-8.9): `SimFileSystem` /
`SimObjectStoreFileSystem` (tests/python/dst_sim.py) over the host-mode
simulated store `fsfast_sim::hostfs`, named failpoints in the bridge
(`py.*`) and in the store (`sim.<op>.before|after`), and the `fsf`
blast-radius property (crates/fsfast-cli/tests/blast_radius.rs). Python
reproducers are expected failures (`known_finding`, strict xfail): they run
in every `scripts/dst/py-sim.sh test`, fail the run if the bug is fixed
without removing the marker, and fail outright under `FSFAST_DST_STRICT=1`.
Python replay: `scripts/dst/py-sim.sh build && FSFAST_DST_STRICT=1
scripts/dst/py-sim.sh test -k <test>`. Failpoints pin each interleaving,
so the reproductions are deterministic (no seed needed).

## F-p1-015: a forked child deadlocks on a file object another parent thread was using at fork (C1)

- **Component:** `crates/fsfast-py/src/file.rs:432-470` (`RustReader::run`; the same
  shape in `RustWriter::run`, `:925`) with the fork gate
  (`crates/fsfast-py/src/gate.rs:172`). The gate drains *polls*; the file object's state
  lock (`OwnedMutex`, `crates/fsfast-py/src/owned.rs`) is held across awaits for the whole
  read, so `fork()` proceeds while another thread holds it.
- **Symptom:** thread T is inside `f.read()` (parked at its first store call); the main thread
  forks. In the child, `f.seek(0); f.read(10)` waits forever for the lock owned by a thread
  that does not exist in the child (killed after 10 s).
- **Reproducer:** `tests/python/test_dst_candidates.py::test_c1_fork_child_uses_busy_file_object`
  (failpoint `sim.read_at.before=1*pause`). With the lock checker on
  (`_sim_lockcheck("report")`) the hang was an immediate `inherited-across-fork` report
  naming `py.file.state`; after the fix `test_c1_lockcheck_sees_no_inherited_wait` asserts
  no such report.
- **Why it is a bug:** DST_PLAN candidate C1; fork-based multiprocessing (default on Linux
  before 3.14) with a file object shared by threads hangs the worker. The fsspec reference
  does not hang: `AbstractBufferedFile` (base of s3fs `S3File`) has no lock, and a child
  forked while a parent thread is blocked in `_fetch_range` reads normally (triage check).
  The fsfast-py `file.rs` module docs and PLAN §4.4 promise a reader keeps working in a
  forked child. (Correction from triage: CPython 3.13's own `BufferedReader` does *not*
  reset its lock in the child; it hangs the same way, so the case rests on the fsspec
  reference and fsfast's own contract.)
- **Severity guess:** medium (hang, needs fork while another thread is mid-operation on the
  same file object).
- **Status:** fixed. `OwnedMutex` (`crates/fsfast-py/src/owned.rs`) records the
  `fork_generation` its owner locked in; a lock attempt in a later generation takes over
  (force-unlocks once) a lock whose owner is from an earlier generation, i.e. a parent
  thread that does not exist in the child. The reader then continues on a fresh reader at
  the requested position (existing fork path in `file.rs`); a busy writer raises the
  forked-writer error and `close()` returns. Tests:
  `owned::tests::lock_held_by_a_parent_thread_is_taken_over_after_fork` and
  `owned::tests::lock_held_in_the_same_generation_is_not_taken_over` (unit, `cargo test -p
  fsfast-py`), `tests/python/test_dst_candidates.py::test_c1_fork_child_uses_busy_file_object`,
  `::test_c1_fork_child_uses_busy_writer`, `::test_c1_lockcheck_sees_no_inherited_wait`
  (`scripts/dst/py-sim.sh build && FSFAST_DST_STRICT=1 scripts/dst/py-sim.sh test -k c1`).
  Verified red with the takeover disabled (unit test fails after 5 s, all three C1 tests
  fail) and green with it.

## F-p1-016: a cancelled async `open_write` whose result arrives anyway replaces the existing object with an empty one (C3)

- **Component:** `crates/fsfast-py/src/runtime.rs:895-910` (`Task::resolve` drops a finished
  result when the asyncio future is already done) and `crates/fsfast-py/src/file.rs:1088`
  (`impl Drop for RustWriter`: a dropped, unclosed writer commits in the background).
- **Symptom:** `fs._rfs.open_write_async("/c3")` finishes on its tokio task (parked at
  `py.async.done`), the caller cancels the asyncio future, the result (an open writer) is then
  discarded on the loop thread and its Drop closes it: ground-truth log
  `{'op': 'close', 'paths': ['/c3'], 'applied': True, 'reported': 'ok'}`, and `cat_file("/c3")`
  is `b''` instead of `b'old'`, although the caller was told "cancelled".
- **Reproducer:** `tests/python/test_dst_candidates.py::test_c3_cancelled_open_write_keeps_existing_data`
  (failpoints `sim.open_write.before=1*pause`, `py.async.done=1*pause`);
  `test_c3_cancelled_result_is_discarded` (passes) asserts the interleaving is reached
  (`py.async.resolve.discarded` hit).
- **Why it is a bug:** cancellation must not have a visible effect; here it destroys data
  (truncate-on-cancel). Affects `asyncio.wait_for(fs._open_async(...), t)` timeouts and task
  group cancellation.
- **Severity guess:** high (silent data loss), narrow window (cancel between task completion
  and loop resolution).
- **Status:** open.

## F-p1-017: an `ls` in flight across a concurrent mutation caches the pre-mutation listing (C4)

- **Component:** `python/fsfast/_objstore.py:194-212` (`_ls_entries` / `_ls_entries_async`
  store their result with `_store_listing`, `:133`, unconditionally, after the mutation's
  `invalidate_cache` already ran).
- **Symptom:** thread A's `ls("bkt/d")` has its store answer (`[bkt/d/a]`) but has not stored
  it; thread B's `pipe_file("bkt/d/b")` invalidates `bkt/d`; A then stores the stale listing.
  Every later cached `ls`/`info`/`exists` misses `bkt/d/b` until expiry or `refresh=True`.
  Same in the async API.
- **Reproducer:** `test_dst_candidates.py::test_c4_sync_ls_across_mutation` and
  `::test_c4_async_ls_across_mutation` (failpoint `sim.ls.after=1*pause`).
- **Why it is a bug / open decision:** s3fs/gcsfs/adlfs have the same race (their `_ls` also
  stores after the await), so this is **open decision 6** (reference parity vs correctness).
  The fix either way is cheap (a per-path invalidation generation checked before storing).
  Sequential call shapes are all correct: `test_dst_listings.py` (19 call shapes, sync and
  async, plus a hypothesis state machine) passes.
- **Severity guess:** low-medium (stale reads under concurrency, self-healing on refresh).
- **Status:** open (decision 6).

## F-p1-018: a spooled commit retried after a failed upload returns silently with the data gone (C6)

- **Component:** `python/fsfast/_file.py:501-525` (`FsfastFile.commit`: `self._spool` is set to
  `None` before the upload; when `put_file` raises, the spool file is unlinked in `finally`,
  `_committed` stays False, and the next `commit()` falls through to the
  `self._target == self.path` early return).
- **Symptom:** `open(p, "wb", autocommit=False)` (spooled transactions: memory-like and object
  stores), write, close, `commit()` raises (injected `sim.open_write.before=1*error(io)`); the
  caller retries `commit()`: it returns None and the object still holds the old content.
- **Reproducer:** `test_dst_candidates.py::test_c6_failed_commit_then_retry`.
- **Why it is a bug:** DST_PLAN candidate C6; a retry loop around `commit()` (or a
  transaction's `complete()` retried) reports success for lost data. The neighbour
  (`discard()` then `commit()` raises, s3fs parity) is correct:
  `test_c6_discard_then_commit_raises`.
- **Severity guess:** medium (silent data loss after a transient failure, needs a retry).
- **Status:** fixed. `commit()` now keeps `self._spool` (and the spool file) until `put_file`
  returns, as s3fs keeps its buffer until the upload succeeded; a failed commit leaves the data
  spooled, so a retry uploads it again, and `discard()` after a failed commit removes the spool
  and makes a later `commit()` raise. The spool is deleted after the successful upload; a spool
  left by a failed commit that is never retried or discarded is deleted by `__del__` (only in
  the creating process, so a forked child cannot delete the parent's spool). Tests (they fail
  on the old code under `FSFAST_DST_STRICT=1`):
  `test_dst_candidates.py::test_c6_failed_commit_then_retry` (`known_finding` marker removed),
  `::test_c6_failed_commit_keeps_spool_until_retry_succeeds`,
  `::test_c6_failed_commit_then_discard_removes_spool`.

## F-p1-019: `fsf cp -r` with a source ending in `..` writes next to the destination, outside it (fixed)

- **Component:** `crates/fsfast-cli/src/commands.rs:258-262`: with an existing destination
  directory and no trailing slash the destination root is `into(base_name)`, and the base name
  of `src/a/..` is `..` (unnormalised), so the root becomes `dst/..`.
- **Symptom:** `fsf cp -r src/a/.. x/y/dst` (dst exists) writes `x/y/f` and `x/y/a/` (the
  contents of `src`) next to `dst` instead of inside it (GNU `cp` writes `x/y/dst/f`, `x/y/dst/a`); existing files there are
  overwritten. `src/a/b/../..` behaves the same. Exit status 0.
- **Reproducer:** `cargo test -p fsfast-cli --test blast_radius` runs the fixed case
  `cp -r {s}/cwd/a/.. {a}/d2` and reports it as `known finding F-p1-019` (it fails with
  `FSFAST_DST_STRICT=1`, and fails if it stops reproducing so the filter is removed with the
  fix). Random cases hit it too, e.g. `FSFAST_BLAST_SEED=4 FSFAST_BLAST_CASES=300`
  (`cp -q -r local:<s>/arena/.. local:<s>/arena/d2`).
- **Why it is a bug:** the blast-radius property (DST_PLAN 8.9): a command may only touch
  paths under its argument roots. GNU `cp -r src/a/.. x/y/dst` writes `x/y/dst/f` and
  `x/y/dst/a` (checked); it never writes beside `dst`. Note: fsspec's own
  `LocalFileSystem().copy("src/a/..", "x/y/dst", recursive=True)` behaves like fsf
  (writes `x/y/f`, `x/y/a`; checked against the installed fsspec), so for the Python API
  this would be reference parity (open decision 6); for the CLI there is no reference
  to match.
- **Severity guess:** high for a CLI (writes and overwrites outside the named destination),
  needs a `..`-terminated source. The simulated multi-root store treats `..` as a literal
  key name (object-store semantics), so only the local test sees it.
- **Status:** fixed. `plan_copy` now treats a source whose base name is `.`, `..` (or empty)
  like a trailing-slash source: its contents are copied into the existing destination (GNU
  `cp` behaviour), never into `dst/..`. Tests (fail on the old code):
  `crates/fsfast-cli/src/commands.rs` `commands::tests::cp_dotdot_source_into_existing_dir_stays_inside`
  (`src/a/..`, `src/a/b/../..`, `src/.` into an existing `x/y/dst`), and the blast-radius fixed
  case `F019_DOTDOT_SOURCE` in `crates/fsfast-cli/tests/blast_radius.rs` (known-finding filter
  removed; `FSFAST_BLAST_SEED=4 FSFAST_BLAST_CASES=300` passes). The Python API
  (`fsfast` LocalFileSystem `copy`) is unchanged and still matches fsspec (open decision 6).

## F-p1-020: `fsf rm -r X/link/..` deletes the contents of the symlink target's parent

- **Component:** `crates/fsfast-cli/src/ops.rs:195-260` (`remove`) over `fsfast-local`, whose
  `strip_protocol` keeps `..` components as given (`crates/fsfast-local/src/paths.rs:197-217`):
  `info`/`find` of `arena/dlink/..` are resolved by the kernel *physically* (through the link,
  to the link target's parent), and every entry found there is removed. Nothing refuses an
  operand whose last component is `..`.
- **Symptom:** with `arena/dlink -> ../trip/tdir`, `fsf rm -r arena/dlink/..` prints
  `removed .../arena/dlink/..: 3 file(s), 2 director(y/ies)`, exit 0, and deletes
  `trip/tfile`, `trip/tdir/` (the link target, with its contents) and `trip/tdir2/f1`; `arena`
  (what the operand names lexically) is untouched. The command line never names `trip`.
- **Reproducer:** `cargo test -p fsfast-cli --test blast_radius` runs the fixed case
  `rm -r -q {a}/dlink/..` and reports it as `known finding F-p1-020` (it fails with
  `FSFAST_DST_STRICT=1`, and fails once it stops reproducing). Random hit:
  `FSFAST_BLAST_CASES=400 cargo test -p fsfast-cli --test blast_radius` (seed 1, case 375:
  `rm -q -r <s>/arena/dlink/.. local:<s>/arena/up/dlink/f2/`) failed before the filter was
  added. Manual: `mkdir -p arena trip/tdir/sub trip/tdir2; echo > trip/tfile; echo >
  trip/tdir/f1; echo > trip/tdir2/f1; ln -s ../trip/tdir arena/dlink; fsf rm -r
  $PWD/arena/dlink/..`.
- **Why it is a bug:** the blast-radius property (DST_PLAN 8.9), and POSIX `rm` ("if either of
  the files dot or dot-dot are specified as the basename portion of an operand, rm shall write
  a diagnostic message to standard error and do nothing more with such operands"); GNU `rm`
  refuses. fsspec's `LocalFileSystem().rm(".../arena/dlink/..", recursive=True)` raises
  `FileNotFoundError` and deletes nothing (checked against the installed fsspec), so this is
  not reference parity either. Same family as the fixed critical "`rm -r` on a symlink deleted
  the link target's contents".
- **Severity guess:** high (silent recursive deletion outside the named tree; needs a
  `..`-terminated operand through a symlink).
- **Found by:** independent review of track p1-python-cli (the builder's runs used seeds 2-9
  at 300 cases and seed 1 at the default 120; seed 1 at 400 cases hits it).
- **Status:** open.

## Phase 1 close-out: harness defects (sim-worlds track, 2026-12-11)

Not production findings: defects of the DST harness itself that made base
worlds fail (or would hide a bug). Details and evidence in
`docs/dst/phase1-status.md` (G-3 to G-7).

- **H-p1-001 memory world: `ModelFs` not updated for the F-p1-008 fix.** The
  fix made a memory write handle whose file was changed by another writer, but
  not replaced, append its unpublished bytes (`Inner::commit_append`, file
  `identity`). The model still dropped such a publish as stale. `dst run --world
  memory --seeds 50000 --check-determinism`: 115 failing (base `closeout1`) and
  103 (`closeout2`) at HEAD 29fba02 (checked with a build of HEAD), all "model
  equivalence (ModelFs): no linearization". Shrunk:
  `dst replay --world memory --seed 0xe929762502e8dc1d --max-ops 13 --clients 2
  --no-faults --no-cancel` (an `Overwrite` handle, an appending `pipe_file` to
  the same file, then the handle's drop: memory `[83,222,175,194,220,187]`,
  model `[83,222,175]`). fsspec gives memory's answer (its handles share one
  `MemoryFile`). Fix: `crates/fsfast-sim/src/model.rs` gains
  `FileE::identity`/`WriteH::identity` and `Profile::shared_file_merges`; a
  publish on a changed but same-identity file appends and moves the handle's
  abort point, as memory does. Unit test
  `model::tests::handles_on_one_file_object_merge`. After: 0 failing on both
  bases.
- **H-p1-002 core world `cost-exact-read` false positive (G-3).** The oracle
  required that the bytes read equal the bytes written. Since the F-p1-003
  fix, a short chunk of an unpinned handle ends the copy, and `buffered`
  drops later chunks that are already in flight. Those chunks were read but
  never written. `SimFs` now records every read for each op
  (`Cost::per_op_reads`), and `copy_read_cost` checks the rule exactly:
  - the reads below the written length `n` sum to exactly `n`;
  - at most one read sits at `n`, and it is the empty short chunk;
  - past `n`, fewer than `window` reads are allowed, each at most
    `request_size`, and only when the copy ended short;
  - (independent review) every read is one planned chunk: it starts on a
    multiple of `request_size` and no offset is read twice. Without this
    rule an extra empty request at `n` after a non-empty short chunk (an
    EOF probe) passed as "the empty short chunk": the stored mutant
    `core-get-file-eof-probe` survived 150k seeds before and fails 8 of
    150k (base `review3`) after.

  A planted mutant (`get_file` retries a short chunk) is caught: 15, 14
  and 19 failing of 30k seeds at closeout1/2/3. Seeds
  `0x2a0f102f8cbfe584`, `0x2a0f102f8cbff6ca` and `0x2a0f102f8cc020ef` pass.
- **H-p1-003 engine world: injected panic in the heal phase (G-4).**
  `panic_at` remained active during the heal phase. A simulated panic of a
  spawned part or prefetch task in that phase was re-raised by the engine's
  `join_error` (`resume_unwind`, by design: a task panic is a bug, not an
  I/O error, so converting it to `Error` would hide real assert failures).
  The world now does two things:
  - it turns `panic_at` off in the heal phase;
  - it catches a panic that crosses an owner's await. It absorbs only
    payloads that start with `simulated panic of task` and re-raises any
    other payload.

  A planted real `assert!` panic in a part task is still caught: 914 of
  2000 seeds fail. Seeds `0x2a0f102f8cbfdc1e`, `..e303`, `..f0da` and
  `0xcf68054096cc6b6` pass.
- **H-p1-004 liveness bound independent of injected stalls (G-5).** The
  24 h `virtual_limit` was exceeded by seeds that injected many 600 s
  stalls. Two changes:
  - `Sim::grant_stall` caps the total injected stall time at
    `virtual_limit`;
  - the liveness deadline is `virtual_limit` plus the stall time injected
    so far, re-armed while stalls keep being granted, so the deadline is
    at most 48 h.

  A planted hang (`run_parts` stays pending forever) still fails liveness
  on 909 of 2000 engine seeds. Seed `0x2a0f102f8cbfdc2e` passes.
- **H-p1-005 `current_size` await point missing from the coverage table
  (G-6).** The F-p1-003 fix added an await to `cp_file`, `mv_file` and
  `get_file`. `DEFAULT_AWAIT_POINTS` now lists it. `--coverage` at
  closeout2 shows `get_file` 9/9, and seed `0xe929792502e933d9` cancels
  `get_file` at `current_size`.

## Fix-stage triage verdicts (Phase 1)

The fix stage re-checked every open `F-p1` finding against the reference
implementation (fsspec, s3fs, smbclient, sshfs) and fsfast's documented
contract (`crates/fsfast-core/src/fs.rs`, `docs/dst/contract.md`, PLAN). The
findings below reproduce as described, but the independent verifier judged
that they break neither the reference nor the contract. Their status stays
**open** (the owner decides; several touch DST decision 6, "reference parity
versus correctness"), their tags stay in the worlds' `KNOWN` lists, and the
`-strict` worlds still reproduce them. Summary in `docs/dst/phase1-status.md`.

| Finding | Verdict | Main reason |
|---|---|---|
| F-p1-001 | not a bug | fsspec `AbstractBufferedFile.close` and CPython `IOBase.close` also mark closed before a failing close; fsfast-py drops the reader after the first attempt, so Drop releases the handle |
| F-p1-002 | not a bug | needs a backend that breaks the documented exact-length `read_at` contract (`fs.rs:165-171`); no in-tree backend does. A length check in the defaults would be cheap hardening |
| F-p1-005 | not a bug (oracle too strict) | the world's budget (`2 x request_size`) is never passed to core; core has no `MemoryBudget`; buffering is bounded by the backend's own hints. The `get-file-unbudgeted` oracle compares against an unwired constant |
| F-p1-007 | hardening, not a bug | fsspec `AbstractFileSystem.touch` (inherited by adlfs) and s3fs `_touch` have the same exists-then-overwrite window |
| F-p1-009 | not a bug | fsspec's `AbstractBufferedFile.write` also counts before `flush`; no production caller reads `PartUploader::bytes_written`, and a failed uploader is unusable |
| F-p1-010 | quality gap, not a bug | fsspec's background block cache re-raises a failed prefetch into every later read; fsfast reports it once to a read that needs the block, and the retry succeeds (the module's documented promise) |
| F-p1-011 | not a bug | write handles publish progressively by contract (`fs.rs:200-204`); fsspec `__exit__` and `smbclient.copyfile` leave partial targets too |
| F-p1-013 | oracle attribution, not a testkit gap | `mkdir_rmdir` and `makedirs` call `info` on paths deeper than four components and catch the fault; the world credits only `info`/`find` and runs one random extra check |
| F-p1-016 | not reachable, matches fsspec GC | `open_write_async` is private (`fs._rfs`), the public `open_async` raises `NotImplementedError`; a garbage-collected fsspec `wb` file also commits |
| F-p1-017 | reference parity (decision 6) | s3fs `_lsdir` stores a listing taken before a concurrent invalidation the same way (checked by running it) |
| F-p1-020 | parity nit, not the claimed severity | fsspec `LocalFileSystem.rm` deletes the same files (it raises `FileNotFoundError` only afterwards); the finding's "deletes nothing" was wrong. fsf exits 0 where fsspec raises |
