# SMB 2/3: specifications

Retrieved 2026-12-17. Used by: `crates/fsfast-smb` and `crates/fsfast-smb-proto` (replaces fsspec `smb` / smbprotocol + smbclient); docs/PLAN.md §7 compliance table ("MS-SMB2, MS-FSCC, MS-DTYP, MS-ERREF, MS-SPNG, MS-NLMP, MS-KILE, MS-DFSC, MS-XCA") and the MS-SMB2 §3.2 traceability matrix (§6.8).

The Microsoft Open Specifications themselves are not committed (see below). The committed files are the IETF pieces the Microsoft documents normatively reference for authentication.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc4178-spnego.txt | SPNEGO (GSS-API negotiation): NegTokenInit/NegTokenResp, mechListMIC. MS-SPNG profiles it | https://www.rfc-editor.org/rfc/rfc4178.txt | IETF Trust (unmodified copy) |
| rfc2743-gssapi-v2u1.txt | GSS-API v2 update 1: context establishment, the mechanism-independent token framing (§3.1) used by SPNEGO and Kerberos tokens | https://www.rfc-editor.org/rfc/rfc2743.txt | IETF Trust (unmodified copy) |
| rfc4120-kerberos5.txt | Kerberos 5: AS/TGS/AP exchanges, ticket and authenticator ASN.1 (MS-KILE extends it) | https://www.rfc-editor.org/rfc/rfc4120.txt | IETF Trust (unmodified copy) |
| rfc4121-kerberos-gssapi.txt | Kerberos 5 GSS-API mechanism v2: AP-REQ wrapping, subkeys (the SMB session key source), MIC/Wrap tokens | https://www.rfc-editor.org/rfc/rfc4121.txt | IETF Trust (unmodified copy) |
| rfc1964-kerberos-gssapi-v1.txt | Original Kerberos 5 GSS-API mechanism (token framing still used with RC4-HMAC, the `1.2.840.48018.1.2.2` legacy OID context) | https://www.rfc-editor.org/rfc/rfc1964.txt | IETF Trust (unmodified copy) |
| rfc3961-kerberos-crypto-framework.txt | Kerberos encryption/checksum framework (key derivation, string-to-key) that 3962/8009 plug into | https://www.rfc-editor.org/rfc/rfc3961.txt | IETF Trust (unmodified copy) |
| rfc3962-kerberos-aes-sha1.txt | AES128/256-CTS-HMAC-SHA1-96 enctypes (the AD default) | https://www.rfc-editor.org/rfc/rfc3962.txt | IETF Trust (unmodified copy) |
| rfc8009-kerberos-aes-sha2.txt | AES128-CTS-HMAC-SHA256-128 / AES256-CTS-HMAC-SHA384-192 enctypes | https://www.rfc-editor.org/rfc/rfc8009.txt | IETF Trust (unmodified copy) |
| rfc4757-kerberos-rc4-hmac.txt | RC4-HMAC enctype as used by Windows (legacy, still met in the field) | https://www.rfc-editor.org/rfc/rfc4757.txt | IETF Trust (unmodified copy) |
| rfc5056-channel-bindings.txt | Channel bindings concept (MS-NLMP `MsvAvChannelBindings`, Extended Protection) | https://www.rfc-editor.org/rfc/rfc5056.txt | IETF Trust (unmodified copy) |
| rfc5929-tls-channel-bindings.txt | `tls-server-end-point` / `tls-unique` channel bindings (relevant only for SMB over QUIC/TLS) | https://www.rfc-editor.org/rfc/rfc5929.txt | IETF Trust (unmodified copy) |

## Not committed (fetch with scripts/fetch-specs.sh)
All from the Microsoft Open Specifications library (landing pages: `https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-<name>/`). `fetch.tsv` uses the undated "current version" URL (`.../MS-X/%5bMS-X%5d.pdf`), which is newer than any dated link in the landing page's history table; the version actually retrieved is recorded here. The PDFs are kept in the cache only when under 3 MiB; the `.txt` (pdftotext -layout) is always kept.

| Cache path | What | Version retrieved | Source URL | Why not committed |
|---|---|---|---|---|
| .cache/smb/ms-smb2.txt (1.6 MB; PDF 11.7 MB not kept) | MS-SMB2: SMB 2.0.2–3.1.1 messages (§2.2), client behaviour (§3.2), signing/encryption/key derivation (§3.1.4), compression transform (§2.2.42) | v20260928 (rev 88.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-SMB2/%5bMS-SMB2%5d.pdf | Microsoft Open Specifications notice: copies allowed "to develop implementations", redistribution of the whole document not clearly granted |
| .cache/smb/ms-fscc.txt (0.8 MB; PDF 7.2 MB not kept) | MS-FSCC: file information classes (FileBasicInformation, FileIdBothDirectoryInformation, ...), FSCTLs (copychunk, resume key), reparse points | v20251121 (rev 60.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-FSCC/%5bMS-FSCC%5d.pdf | same |
| .cache/smb/ms-dtyp.txt (0.4 MB; PDF 4.4 MB not kept) | MS-DTYP: FILETIME, GUID, SID, SECURITY_DESCRIPTOR, ACCESS_MASK | v20241119 (rev 42.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-DTYP/%5bMS-DTYP%5d.pdf | same |
| .cache/smb/ms-erref.txt (1.6 MB; PDF 10.2 MB not kept) | MS-ERREF: NTSTATUS values (§2.3) and Win32 error codes | v20241119 (rev 23.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-ERREF/%5bMS-ERREF%5d.pdf | same |
| .cache/smb/ms-spng.pdf (1.3 MB), ms-spng.txt | MS-SPNG: Microsoft's SPNEGO profile (NegTokenInit2, mechListMIC rules) | v20261026 (rev 23.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-SPNG/%5bMS-SPNG%5d.pdf | same |
| .cache/smb/ms-nlmp.pdf (3.0 MB), ms-nlmp.txt | MS-NLMP: NTLMv2 messages, AV_PAIRs, NTOWFv2, session key, MIC, sealing/signing | v20261110 (rev 38.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-NLMP/%5bMS-NLMP%5d.pdf | same |
| .cache/smb/ms-kile.pdf (2.9 MB), ms-kile.txt | MS-KILE: Kerberos extensions (PAC, AP options, SMB session key from the subkey) | v20261110 (rev 50.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-KILE/%5bMS-KILE%5d.pdf | same |
| .cache/smb/ms-dfsc.pdf (2.5 MB), ms-dfsc.txt | MS-DFSC: DFS referral request/response (V1–V4), referral cache, path rewriting | v20240916 (rev 31.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-DFSC/%5bMS-DFSC%5d.pdf | same |
| .cache/smb/ms-xca.pdf (1.1 MB), ms-xca.txt | MS-XCA: LZNT1, Plain LZ77, LZ77+Huffman compression (SMB 3.1.1 compression algorithms) | v20240423 (rev 10.0) | https://winprotocoldocs-bhdugrdyduf5h2e4.b02.azurefd.net/MS-XCA/%5bMS-XCA%5d.pdf | same |

Retrieval note: the dated link `[MS-DFSC]-240423.pdf` in the landing page history is an Office-IRM protected wrapper (a one-page "This PDF file is protected" stub) that pdftotext cannot read; the undated current URL serves the real 77-page document.

Links only (not fetched):
- MS-SMB (SMB1; only needed for the multi-protocol SMB_COM_NEGOTIATE that some servers still expect, which fsfast does not send): https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-smb/
- MS-RPCE (DCE/RPC extensions) and MS-SRVS (NetrShareEnum, for listing shares at `/`): https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rpce/ , https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-srvs/
- MS-SMBD (SMB over RDMA): https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-smbd/
- SMB3 POSIX extensions (Samba): https://wiki.samba.org/index.php/SMB3-Linux and the draft spec repo https://gitlab.com/smb3-posix-extensions/smb3-posix-extensions (the POSIX negotiate context 0x0100 is defined in `msg/negotiate.rs`)
- LZ4 frame/block format (compression algorithm 0x0005): https://raw.githubusercontent.com/lz4/lz4/dev/doc/lz4_Block_format.md
- Errata: https://www.rfc-editor.org/errata/rfc4178 , https://www.rfc-editor.org/errata/rfc4120 , https://www.rfc-editor.org/errata/rfc4121 ; Microsoft publishes per-spec diffs/errata on each landing page.

## Notes for implementers
- Where the pieces live: framing/NetBIOS length prefix `crates/fsfast-smb-proto/src/framing.rs`; SMB2 header and credits `src/header.rs` (+ `crates/fsfast-smb/src/credits.rs`); NEGOTIATE contexts `src/msg/negotiate.rs`; SESSION_SETUP `src/msg/session.rs`; CREATE and create contexts `src/msg/create.rs`; READ/WRITE `src/msg/rw.rs`; IOCTL/FSCTL (copychunk, VALIDATE_NEGOTIATE_INFO, DFS referral codec, network interfaces) `src/msg/ioctl.rs`; QUERY/SET_INFO and QUERY_DIRECTORY `src/msg/query.rs`, `src/fscc/{info,dir}.rs`; compounding `src/compound.rs`; NTSTATUS table `src/status.rs` (MS-ERREF §2.3); NTLMv2 `src/auth/ntlm.rs` (MS-NLMP), SPNEGO `src/auth/spnego.rs` + `src/auth/der.rs` (RFC 4178, MS-SPNG); preauth hash, SP800-108 KDF, signing, GMAC, TRANSFORM_HEADER, compression `src/crypto/*.rs` (MS-SMB2 §3.1.4, §3.2.5.3, §2.2.41–42). Client state machine: `crates/fsfast-smb/src/{conn,session,client,ops,handle,copy}.rs`.
- Traceability: MS-SMB2 §3.2 (client) is the matrix's backbone; §3.2.4.x (sending) and §3.2.5.x (receiving) map one-to-one onto request builders and response validation. MS-SMB2 §3.1.4.1–3.1.4.2 (signing, key derivation) and §3.2.5.3.1 (Session.SigningKey etc. per dialect) are where interop bugs hide; Appendix A (§6, "Product Behavior") lists the Windows deviations the main text does not.
- check: compression. `crypto/compression.rs` decodes NONE and Pattern_V1 only; LZNT1, LZ77, LZ77+Huffman (MS-XCA §2.1–2.5) and LZ4 are negotiable codes in `msg/negotiate.rs` but not decoders. Verify the client never offers an algorithm it cannot decompress.
- check: DFS. The FSCTL_DFS_GET_REFERRALS codec exists (`msg/ioctl.rs`, proven in `kani_proofs/ioctl.rs`) and `STATUS_PATH_NOT_COVERED` is mapped in `status.rs`, but `crates/fsfast-smb` does not appear to follow referrals (MS-DFSC §3.1.4, §3.1.5.4; MS-SMB2 §3.2.4.3 SMB2_FLAGS_DFS_OPERATIONS). Also check: Kerberos (MS-KILE, RFC 4120/4121) is not implemented (the `auth` trait in `src/auth/mod.rs` is designed for it); durable/persistent handle reconnect (MS-SMB2 §3.2.4.4, §3.2.7.1) and multichannel binding are not visibly exercised; SMB1-only servers are unsupported by design.
- Reference implementations (installed): smbprotocol `.venv/lib/python3.13/site-packages/smbprotocol/` (`connection.py` negotiate/signing/encryption, `session.py`, `open.py`, `dfs.py`, `ioctl.py`), smbclient `.venv/lib/python3.13/site-packages/smbclient/` (`_os.py` path semantics fsspec relies on, `_pool.py` DFS referral following), pyspnego `.venv/lib/python3.13/site-packages/spnego/` (`_ntlm_raw/`, `_spnego.py`, `_kerberos.py`). Interop servers: Samba (local test service) and Windows; Samba's `source3/smbd` and `libcli/smb` are the de-facto reference for non-Windows behaviour.
- Secret scan: no credential-like strings in the committed RFCs (the RFC 3962 test vectors are passphrases like `XXXX...`), nothing redacted.
