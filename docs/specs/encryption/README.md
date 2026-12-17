# Client-side encryption with ranged reads: specifications

Retrieved 2026-12-17. Used by: GitHub issue #17 (client-side encryption layer with ranged reads;
candidates: age's STREAM construction, Tink's streaming AEAD, the cloud SDKs' client-side encryption
formats). No fsfast crate exists for this yet; it would wrap any `fsfast_core::FileSystem`
(`crates/fsfast-core/src/fs.rs` `ReadHandle::read_at` / `WriteHandle`) and reuse
`fsfast-engine`'s parallel ranged reads and part uploader.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| age-v1.md | age v1 file format: header, recipient stanzas (X25519, scrypt, ML-KEM hybrid), HMAC, payload = ChaCha20-Poly1305 STREAM in 64 KiB chunks with a last-chunk flag; test vectors pointer | https://github.com/C2SP/C2SP/blob/main/age.md (rendered: https://c2sp.org/age) | CC BY 4.0 (stated on https://c2sp.org/) One change from upstream: the example `AGE-SECRET-KEY-1...` in the identity file example is replaced by a placeholder, so secret scanning does not flag it. |
| tink-streaming-aead.md | Tink Streaming AEAD primitive: properties, key-type choice, limits | https://developers.google.com/tink/streaming-aead | CC BY 4.0 (Google Developers site) |
| tink-aes-gcm-hkdf-streaming.md | AES-GCM-HKDF streaming wire format: header (len, salt, 7-byte nonce prefix), HKDF key derivation, segment sizes, per-segment IV = prefix ‖ i ‖ last-flag | https://developers.google.com/tink/streaming-aead/aes_gcm_hkdf_streaming | CC BY 4.0 |
| tink-aes-ctr-hmac-streaming.md | AES-CTR-HMAC streaming wire format: same segmenting with AES-CTR + HMAC tag per segment | https://developers.google.com/tink/streaming-aead/aes_ctr_hmac_streaming | CC BY 4.0 |
| tink-wire-format.md | Tink wire format: keysets, output prefixes (streaming AEAD has none) | https://developers.google.com/tink/wire-format | CC BY 4.0 |
| tink-aes_gcm_hkdf_streaming.proto, tink-aes_ctr_hmac_streaming.proto | Key/parameter protobufs for the two streaming key types | https://github.com/tink-crypto/tink/tree/master/proto | Apache-2.0 |
| tink-encrypt-large-files.md | Tink how-to: encrypting large files/streams (code samples) | https://developers.google.com/tink/encrypt-large-files-or-data-streams | CC BY 4.0; code Apache-2.0 |
| gcs-client-side-keys.md | Google Cloud Storage's position on client-side encryption (use Tink + Cloud KMS; GCS has no CSE format of its own) | https://cloud.google.com/storage/docs/encryption/client-side-keys | CC BY 4.0 |
| gcp-kms-client-side-encryption-tink.md | Client-side encryption with Tink and Cloud KMS (envelope encryption, KEK URIs) | https://cloud.google.com/kms/docs/client-side-encryption | CC BY 4.0; code Apache-2.0 |
| aws-s3ec/ (README, client, encryption, decryption incl. "Ranged Gets", key-derivation, key-commitment, data-format/content-metadata, data-format/metadata-strategy, materials/keyrings, s3-keyring, s3-kms-keyring) | Amazon S3 Encryption Client v3 specification: V1/V2/V3 object metadata keys (`x-amz-cek-alg`, `x-amz-tag-len`, …), instruction files, algorithm suites, ranged GET via AES-CTR | https://github.com/awslabs/aws-encryption-sdk-specification/tree/master/s3-encryption | CC BY-SA 4.0 |
| aws-encryption-sdk/ (message, message-header, message-body, message-body-aad, message-footer, algorithm-suites, commitment-policy) | AWS Encryption SDK message format (framed body: per-frame IV and sequence number, final frame) and algorithm suites shared with the S3EC | https://github.com/awslabs/aws-encryption-sdk-specification/tree/master/data-format | CC BY-SA 4.0 |
| rfc5116-aead-interface.txt | AEAD interface and requirements (nonce, AAD, tag) | https://www.rfc-editor.org/rfc/rfc5116.txt | IETF Trust (unmodified copy) |
| rfc8439-chacha20-poly1305.txt | ChaCha20-Poly1305 AEAD (age's payload cipher) | https://www.rfc-editor.org/rfc/rfc8439.txt | IETF Trust (unmodified copy) |
| rfc5869-hkdf.txt | HKDF (age payload key, Tink derived keys) | https://www.rfc-editor.org/rfc/rfc5869.txt | IETF Trust (unmodified copy) |
| rfc8452-aes-gcm-siv.txt | AES-GCM-SIV (nonce-misuse-resistant alternative, reference only) | https://www.rfc-editor.org/rfc/rfc8452.txt | IETF Trust (unmodified copy) |
| nist-sp800-38d-gcm.pdf (+ .txt) | NIST SP 800-38D, GCM and GMAC (Tink AES-GCM-HKDF, S3EC, Azure v2) | https://nvlpubs.nist.gov/nistpubs/Legacy/SP/nistspecialpublication800-38d.pdf | US government work, public domain |

Converted pages (Tink, Google Cloud) start with an HTML comment giving the source URL and license;
they were converted with pandoc after removing site navigation and the AI "Page Summary" panel, and
LaTeX math is kept as `$...$`. The AWS spec files are unmodified (CC BY-SA 4.0: any changes must be
shared alike and attributed to Amazon.com Inc. or its affiliates).

Links only (not copied, publisher/author copyright):
- STREAM: Hoang, Reyhanitabar, Rogaway, Vizár, "Online Authenticated-Encryption and its Nonce-Reuse
  Misuse-Resistance", CRYPTO 2015 — https://eprint.iacr.org/2015/189 (DOI 10.1007/978-3-662-47989-6_24).
- Hoang, Shen, "Security of Streaming Encryption in Google's Tink Library", 2020 —
  https://eprint.iacr.org/2020/1019 (security analysis of Tink's AES-GCM-HKDF streaming).

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/encryption/aws-s3ec-what.md | What the Amazon S3 Encryption Client is; version matrix | https://docs.aws.amazon.com/amazon-s3-encryption-client/latest/developerguide/what-is-s3-encryption-client.html | AWS documentation, proprietary |
| .cache/encryption/aws-s3ec-concepts.md | S3EC concepts: envelope encryption, instruction files, commitment policy | https://docs.aws.amazon.com/amazon-s3-encryption-client/latest/developerguide/concepts.html | AWS documentation, proprietary |
| .cache/encryption/aws-s3ec-algs.md | Supported content/key-wrapping algorithms by version and SDK | https://docs.aws.amazon.com/amazon-s3-encryption-client/latest/developerguide/encryption-algorithms.html | AWS documentation, proprietary |
| .cache/encryption/azure-blob-client-side-encryption.md | Azure Blob client-side encryption v1 (AES-CBC, no ranges) and v2/v2.1 (AES-GCM in 4 MiB, or configurable, authenticated regions; range downloads), `encryptiondata` metadata | https://learn.microsoft.com/en-us/azure/storage/blobs/client-side-encryption | Kept with the other Microsoft Learn pages in `.cache` (as in `azure/`) |

The authoritative Azure v2 wire details (the `encryptiondata` JSON with `EncryptionAgent.Protocol`
"2.0"/"2.1", `EncryptedRegionInfo{DataLength, NonceLength}`, region = nonce ‖ ciphertext ‖ 16-byte
tag) are in the installed MIT-licensed SDK:
`.venv/lib/python3.13/site-packages/azure/storage/blob/_encryption.py`.

## Notes for implementers
- Ranged reads: all three streaming designs map a plaintext offset to fixed-size ciphertext
  segments, so `read_at(off, len)` becomes "fetch segments ⌊off/P⌋..⌊(off+len-1)/P⌋, decrypt, slice".
  age: the payload starts after the variable-length header with a 16-byte random nonce (salt for the
  HKDF payload key), then chunks of P = 64 KiB plaintext + 16-byte tag; chunk nonce = 11-byte
  big-endian counter ‖ last-flag byte, so the header must be fetched and parsed before any ranged
  read (age-v1.md "Payload"). Tink AES-GCM-HKDF: segment 0 is shorter
  by the header length, IV = 7-byte prefix ‖ 4-byte BE index ‖ last flag
  (tink-aes-gcm-hkdf-streaming.md). Use `fsfast-core::coalesce_ranges` on segment ranges.
- Truncation: the last-segment flag is what detects truncation; a reader must know the object size
  (from `FileInfo.size`) to decrypt the final segment with the flag set, and must treat "segment
  missing" and "authentication failed" as errors, not EOF (Tink "Decryption" section).
  `FileInfo.size` of the encrypted object ≠ plaintext size; compute plaintext size from header
  length, segment size and the overhead per segment.
- Cloud SDK formats: S3EC v3 permits ranged GET only by decrypting GCM ciphertext as AES-CTR without
  tag verification (aws-s3ec/decryption.md "Ranged Gets") — unauthenticated, a weaker guarantee than
  age/Tink. Azure v2 uses independently authenticated 4 MiB GCM regions (authenticated ranges, but
  no truncation/reordering protection beyond region nonces: check). GCS has no format of its own and
  points to Tink. Interop with these is a read-compatibility question, not a design choice.
- Metadata: S3EC keeps the wrapped key and algorithm in object metadata (`x-amz-meta-x-amz-*`) or an
  `.instruction` sidecar object (aws-s3ec/data-format/); Azure in `x-ms-meta-encryptiondata`. fsfast's
  `FileInfo.extra` for s3 (`crates/fsfast-s3`) and azure (`crates/fsfast-azure`) would need to expose
  user metadata to read these.
- Writes: segments are append-only and cannot be rewritten in place (Tink streaming-aead footnote 1);
  multipart uploads should align part boundaries to whole ciphertext segments so the part uploader in
  `fsfast-engine` can encrypt parts in parallel with known segment indices.
- No fsspec reference implementation exists for client-side encryption; reference implementations
  are the `age`/`rage` tools, Tink (Java/Go/C++/Python), the Java/Go S3 Encryption Clients and
  `azure-storage-blob`.
