# SFTP (SSH File Transfer Protocol v3 over SSH-2): specifications

Retrieved 2026-12-17. Used by: `crates/fsfast-sftp` (replaces fsspec `sftp` / paramiko, and sshfs/asyncssh); docs/PLAN.md §7 compliance table ("SFTP draft-02 plus the OpenSSH PROTOCOL files") and the traceability matrix (§6.8). SSH transport is the `russh` crate, version 0.65.4 (Cargo.lock; features `aws-lc-rs`, `rsa`, `flate2`).

| File | What it specifies | Source URL | License |
|---|---|---|---|
| draft-ietf-secsh-filexfer-02.txt | SFTP protocol version 3: packet types, ATTRS, open flags, status codes. **The version OpenSSH (and fsfast) implement** | https://www.ietf.org/archive/id/draft-ietf-secsh-filexfer-02.txt | IETF Internet-Draft, ISOC 2001 copyright notice permits copying unmodified |
| draft-ietf-secsh-filexfer-13.txt | SFTP version 6 (last revision of the expired draft); reference only, for later-version semantics (block/lock, text mode, check-file) | https://www.ietf.org/archive/id/draft-ietf-secsh-filexfer-13.txt | IETF Internet-Draft (BCP 78, unmodified copy) |
| draft-ietf-secsh-filexfer-extensions-00.txt | SFTP extensions: `home-directory` (§5), `copy-data` (§7), `check-file`, `space-available`, ... | https://www.ietf.org/archive/id/draft-ietf-secsh-filexfer-extensions-00.txt | IETF Internet-Draft (unmodified copy) |
| openssh-PROTOCOL.txt | OpenSSH protocol deviations/extensions. §4 is SFTP: reversed SSH_FXP_SYMLINK args, extension announcement, `posix-rename`, `statvfs`/`fstatvfs`, `hardlink`, `fsync`, `lsetstat`, `limits`, `expand-path`, `copy-data`, `home-directory`, `users-groups-by-id`. §1 transport: EtM MACs, AES-GCM, chacha20-poly1305, ping, strict KEX, EXT_INFO | https://raw.githubusercontent.com/openssh/openssh-portable/master/PROTOCOL | OpenSSH LICENCE (BSD-style), see openssh-LICENCE.txt |
| openssh-PROTOCOL.key.txt | OpenSSH private key file format (`openssh-key-v1`, bcrypt KDF) | https://raw.githubusercontent.com/openssh/openssh-portable/master/PROTOCOL.key | OpenSSH LICENCE |
| openssh-PROTOCOL.agent.txt | OpenSSH extensions to the agent protocol (`session-bind@openssh.com`, ...) | https://raw.githubusercontent.com/openssh/openssh-portable/master/PROTOCOL.agent | OpenSSH LICENCE |
| openssh-LICENCE.txt | OpenSSH licence (all components BSD or more permissive) | https://raw.githubusercontent.com/openssh/openssh-portable/master/LICENCE | OpenSSH LICENCE |
| rfc4250-ssh-numbers.txt | SSH assigned numbers (message numbers, disconnect codes, channel open failures) | https://www.rfc-editor.org/rfc/rfc4250.txt | IETF Trust (unmodified copy) |
| rfc4251-ssh-architecture.txt | SSH architecture and data types (`string`, `mpint`, `name-list`) | https://www.rfc-editor.org/rfc/rfc4251.txt | IETF Trust (unmodified copy) |
| rfc4252-ssh-userauth.txt | User authentication: publickey, password, none | https://www.rfc-editor.org/rfc/rfc4252.txt | IETF Trust (unmodified copy) |
| rfc4253-ssh-transport.txt | Transport: version exchange, binary packet, KEX, rekeying, session id | https://www.rfc-editor.org/rfc/rfc4253.txt | IETF Trust (unmodified copy) |
| rfc4254-ssh-connection.txt | Connection protocol: channels, window adjust, `subsystem` request (SFTP runs in the `sftp` subsystem) | https://www.rfc-editor.org/rfc/rfc4254.txt | IETF Trust (unmodified copy) |
| rfc4256-ssh-keyboard-interactive.txt | keyboard-interactive authentication | https://www.rfc-editor.org/rfc/rfc4256.txt | IETF Trust (unmodified copy) |
| rfc4344-ssh-ctr-modes.txt | CTR cipher modes and rekeying recommendations | https://www.rfc-editor.org/rfc/rfc4344.txt | IETF Trust (unmodified copy) |
| rfc4419-ssh-dh-gex.txt | Diffie-Hellman group exchange | https://www.rfc-editor.org/rfc/rfc4419.txt | IETF Trust (unmodified copy) |
| rfc5656-ssh-ecc.txt | ECDH key exchange and ECDSA host/user keys | https://www.rfc-editor.org/rfc/rfc5656.txt | IETF Trust (unmodified copy) |
| rfc6668-ssh-sha2-mac.txt | hmac-sha2-256/512 | https://www.rfc-editor.org/rfc/rfc6668.txt | IETF Trust (unmodified copy) |
| rfc8268-ssh-modp-groups.txt | diffie-hellman-group14/16/18-sha256/512 | https://www.rfc-editor.org/rfc/rfc8268.txt | IETF Trust (unmodified copy) |
| rfc8308-ssh-ext-info.txt | Extension negotiation (`ext-info-c`, `server-sig-algs`) | https://www.rfc-editor.org/rfc/rfc8308.txt | IETF Trust (unmodified copy) |
| rfc8332-ssh-rsa-sha2.txt | rsa-sha2-256/512 signatures | https://www.rfc-editor.org/rfc/rfc8332.txt | IETF Trust (unmodified copy) |
| rfc8709-ssh-ed25519.txt | Ed25519/Ed448 keys and signatures | https://www.rfc-editor.org/rfc/rfc8709.txt | IETF Trust (unmodified copy) |
| rfc8731-ssh-curve25519.txt | curve25519-sha256 key exchange | https://www.rfc-editor.org/rfc/rfc8731.txt | IETF Trust (unmodified copy) |
| rfc9142-ssh-kex-update.txt | KEX method recommendations (what to offer, deprecate SHA-1 groups) | https://www.rfc-editor.org/rfc/rfc9142.txt | IETF Trust (unmodified copy) |
| rfc4716-ssh-pubkey-file.txt | SSH2 public key file format (`---- BEGIN SSH2 PUBLIC KEY ----`) | https://www.rfc-editor.org/rfc/rfc4716.txt | IETF Trust (unmodified copy) |
| rfc4255-sshfp.txt | SSHFP DNS records for host key verification (small; not implemented) | https://www.rfc-editor.org/rfc/rfc4255.txt | IETF Trust (unmodified copy) |
| rfc9987-ssh-agent.txt | SSH agent protocol (PROTOCOL.agent now points here; used for `IdentityAgent`/`SSH_AUTH_SOCK` auth) | https://www.rfc-editor.org/rfc/rfc9987.txt | IETF Trust (unmodified copy) |
| draft-ietf-sshm-strict-kex-03.txt | Strict KEX (`kex-strict-c-v00@openssh.com`, Terrapin mitigation) | https://www.ietf.org/archive/id/draft-ietf-sshm-strict-kex-03.txt | IETF Internet-Draft (BCP 78, unmodified copy) |
| draft-ietf-sshm-chacha20-poly1305-04.txt | `chacha20-poly1305@openssh.com` cipher | https://www.ietf.org/archive/id/draft-ietf-sshm-chacha20-poly1305-04.txt | IETF Internet-Draft (BCP 78, unmodified copy) |
| draft-miller-sshm-aes-gcm-01.txt | `aes128-gcm@openssh.com`/`aes256-gcm@openssh.com` (fixes RFC 5647's negotiation) | https://www.ietf.org/archive/id/draft-miller-sshm-aes-gcm-01.txt | IETF Internet-Draft (BCP 78, unmodified copy) |
| draft-ietf-sshm-cert-03.txt | OpenSSH certificate format (replaces PROTOCOL.certkeys, which was removed from openssh-portable) | https://www.ietf.org/archive/id/draft-ietf-sshm-cert-03.txt | IETF Internet-Draft (BCP 78, unmodified copy) |

OpenSSH files are from openssh-portable master at commit 30708019cdd1c4c3ad26c2c5022b9ad246126873 (2026-12-17). `PROTOCOL.certkeys` and `PROTOCOL.chacha20poly1305` no longer exist there (404); their content moved to the drafts above. Not copied (irrelevant to an SFTP client): PROTOCOL.krl, PROTOCOL.mux, PROTOCOL.u2f (FIDO `sk-` keys), PROTOCOL.sshsig.

## Not committed (fetch with scripts/fetch-specs.sh)
Nothing; every document above is redistributable. No `fetch.tsv`.

Links only:
- OpenSSH `known_hosts` format (hashed hosts, `@cert-authority`, `@revoked`): sshd(8) "SSH_KNOWN_HOSTS FILE FORMAT", https://man.openbsd.org/sshd.8#SSH_KNOWN_HOSTS_FILE_FORMAT ; `ssh_config(5)` (keywords the crate reads): https://man.openbsd.org/ssh_config.5
- OpenSSH sftp-server source (ground truth for v3 behaviour, e.g. READ size cap, `limits` values): https://github.com/openssh/openssh-portable/blob/master/sftp-server.c
- Errata: https://www.rfc-editor.org/errata/rfc4253 , https://www.rfc-editor.org/errata/rfc4254 , https://www.rfc-editor.org/errata/rfc4252

## Notes for implementers
- Where the pieces live: SFTP v3 codec `crates/fsfast-sftp/src/proto/` (`packet.rs` requests/replies and extension bodies, `attrs.rs` ATTRS incl. `SSH_FILEXFER_ATTR_EXTENDED`, `frame.rs`/`wire.rs` length framing and primitives, `mod.rs` constants and extension names); pipelining and request-id map `src/session.rs`; read/write handles `src/handle.rs`; connection pool `src/pool.rs`; SSH via russh in `src/ssh/connect.rs` (algorithm preferences, zlib@openssh.com), `src/ssh/auth.rs` (publickey incl. agent, password, keyboard-interactive, rsa-sha2 per `server-sig-algs`), `src/ssh/known_hosts.rs`, `src/ssh/config.rs` (ssh_config); errors `src/error.rs`, `info()` records `src/info.rs`, options `src/options.rs`.
- The normative text for the codec is draft-02 §3–§7 (packet types, ATTRS, SSH_FXP_OPEN pflags, SSH_FX_* status codes) plus openssh-PROTOCOL.txt §4. Draft-02 §6.1 lets the server answer requests out of order (replies are matched by request id; requests on one file handle keep their order); READ may return fewer bytes than asked and SSH_FX_EOF only at end (§6.4). OpenSSH departs from the draft in SSH_FXP_SYMLINK argument order (PROTOCOL §4.1) and SSH_FXP_RENAME fails if the target exists (use `posix-rename@openssh.com`).
- check: `users-groups-by-id@openssh.com` (PROTOCOL §4.12) is not implemented (only matters if `uid`/`gid` should become names); `@cert-authority` host certificates are ignored by design (`ssh/known_hosts.rs`), see draft-ietf-sshm-cert-03 if they are added; strict KEX (draft-ietf-sshm-strict-kex) and EXT_INFO are handled inside russh 0.65.4, so verify it there rather than in the crate. Draft-13/extensions-00 features (`check-file` hashes, `space-available`) are not offered by OpenSSH and need not be implemented.
- Reference implementations (installed): paramiko 5.1.0 `.venv/lib/python3.13/site-packages/paramiko/` (`sftp_client.py`, `sftp_file.py` prefetch, `sftp_attr.py`, `transport.py`, `hostkeys.py`), fsspec's SFTP filesystem `.venv/lib/python3.13/site-packages/fsspec/implementations/sftp.py`, sshfs 2026.11.0 `.venv/lib/python3.13/site-packages/sshfs/` (on asyncssh 2.24.1, `.venv/lib/python3.13/site-packages/asyncssh/sftp.py`, which also implements SFTP v4–v6 for comparison). Interop server: OpenSSH sftp-server (local test service on 127.0.0.1:2222).
- Secret scan: the only key-like strings are the public-key examples in RFC 4716 §3.6; nothing redacted.
