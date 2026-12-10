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
| `.github/workflows/fuzz.yml` | Nightly job: four groups in parallel, a fixed time per target, corpus kept in the Actions cache, crashers uploaded as artifacts. |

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
| `ssh_config` | `resolve_str` (with `Include` lines removed, so the target never reads files), token expansion, `host_matches` | Line 1 = host alias, rest = config | **Differential**: `wildcard_match` against a reference dynamic-programming glob matcher |
| `known_hosts` | `KnownHosts::parse` (plain, hashed, negated, markers, russh key parsing), `check` with three fixed keys, `algorithms_for` | Line 1 = `host[:port]`, rest = file | |
| `sftp_url` | `strip_protocol`, `get_kwargs_from_urls`, `parent` for `sftp://` and `ssh://` | URL | |
| `azure_connstr` | Connection strings, SAS detection and normalisation, authority normalisation, `abfs://` path splitting and kwargs | String | `unquote(quote(s)) == s` |
| `aws_config` | `parse_ini`, `ProfileFiles::from_texts` (profiles, `sso-session`, `services`), nested keys, configured endpoints, `credential_process` splitting | config `\0` credentials | |
| `s3_paths` | s3fs path splitting (access-point and outposts ARNs), virtual-host checks, addressing names, endpoint URL building for untrusted keys and query values, SigV4 signing and presigning of the result | String | `url_decode_plus(uri_encode(s)) == s` |
| `paths` | SMB, GCS and core path helpers (`strip_protocol`, `parent`, kwargs, `join`, `ancestors`, dialect names) | String | Ancestors bounded by length |
| `cli_args` | `fsf` argument parsing (`parse_args`), `parse_location`, `parse_opt`, `auto_value`, `parse_size`, `scheme`, `redact_url` | Arguments separated by NUL | A size that parses re-parses from its decimal form; `redact_url` never keeps the password |

Differential oracles against Python references (smbprotocol for SMB
frames, paramiko and sshfs for ssh_config, fsspec's regexes run by
Python's `re` for HTML links) are not in the inner loop: a Python call per
input would cut throughput by orders of magnitude. They are the natural
next step as a batch replay of the corpus through one Python process.

## Oracles

* **No panic**: any panic in the code under test is a crash.
* **Bounded allocation** (`fuzz/targets/src/alloc.rs`): a counting global
  allocator records, per thread, the peak of live heap bytes during the
  call. The budget is `1 MiB + 128 bytes per input byte` (plus twice the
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
  (see the table).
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
* **Nightly** (`.github/workflows/fuzz.yml`): four groups (SMB; SFTP and
  SSH; object stores and HTTP; configuration and CLI) run in parallel,
  `fuzz/run.sh -t 180 -p 2` each, about 20 minutes of fuzzing per group
  after the build. The grown corpus is saved in the Actions cache and
  restored the next night; crashers and logs are uploaded as artifacts and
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

