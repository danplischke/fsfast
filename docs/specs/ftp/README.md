# FTP / FTPS: specifications

Retrieved 2026-12-17. Used by: planned `crates/fsfast-ftp` (replaces fsspec `ftp` / ftplib); docs/PLAN.md §5 Tier 2 and §6.7 ("passive and EPSV, MLSD/MLST with LIST parsing as a fallback, REST for ranged reads, AUTH TLS (RFC 4217) with session reuse on data connections, pool of control connections").

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc959-ftp.txt | Base FTP protocol: commands, reply codes, PASV, TYPE/MODE/STRU, REST (stream-mode semantics are clarified in RFC 3659) | https://www.rfc-editor.org/rfc/rfc959.txt | IETF Trust (unmodified copy) |
| rfc1123-host-requirements.txt | Host Requirements (application layer). Only §4.1 is FTP: PASV mandatory, reply parsing, telnet handling, LIST vs NLST, corrections to RFC 959 | https://www.rfc-editor.org/rfc/rfc1123.txt | IETF Trust (unmodified copy) |
| rfc2228-ftp-security.txt | FTP security extensions: AUTH, ADAT, PROT, PBSZ, CCC, MIC/CONF/ENC | https://www.rfc-editor.org/rfc/rfc2228.txt | IETF Trust (unmodified copy) |
| rfc2389-feat-opts.txt | FEAT and OPTS: feature negotiation | https://www.rfc-editor.org/rfc/rfc2389.txt | IETF Trust (unmodified copy) |
| rfc2428-eprt-epsv.txt | EPRT / EPSV (IPv6 and NAT-friendly passive mode, "EPSV ALL") | https://www.rfc-editor.org/rfc/rfc2428.txt | IETF Trust (unmodified copy) |
| rfc2640-i18n.txt | Internationalization: UTF-8 pathnames, LANG, `OPTS UTF8` | https://www.rfc-editor.org/rfc/rfc2640.txt | IETF Trust (unmodified copy) |
| rfc3659-mlst-size-mdtm-rest.txt | MLST/MLSD machine listings and facts, SIZE, MDTM, REST in STREAM mode, TVFS | https://www.rfc-editor.org/rfc/rfc3659.txt | IETF Trust (unmodified copy) |
| rfc4217-ftp-tls.txt | FTP over TLS (explicit FTPS: AUTH TLS, PBSZ 0, PROT P/C, data-connection TLS) | https://www.rfc-editor.org/rfc/rfc4217.txt | IETF Trust (unmodified copy) |
| rfc7151-host.txt | HOST command (virtual hosts, sent before USER/AUTH) | https://www.rfc-editor.org/rfc/rfc7151.txt | IETF Trust (unmodified copy) |

Errata (links only; none copied): [959](https://www.rfc-editor.org/errata/rfc959), [1123](https://www.rfc-editor.org/errata/rfc1123), [2428](https://www.rfc-editor.org/errata/rfc2428), [2640](https://www.rfc-editor.org/errata/rfc2640), [3659](https://www.rfc-editor.org/errata/rfc3659), [4217](https://www.rfc-editor.org/errata/rfc4217). RFCs 2228, 2389 and 7151 had no errata on the retrieval date. Not fetched: RFC 5797 (IANA FTP command/extension registry, [link](https://www.rfc-editor.org/rfc/rfc5797.txt)) and RFC 1639 (LPRT/LPSV, superseded in practice by RFC 2428).

## Not committed (fetch with scripts/fetch-specs.sh)
| Cache path | What | Source URL | Why not committed |
|---|---|---|---|
| .cache/ftp/djb-ftp-list.md | D. J. Bernstein, "The LIST and NLST verbs": how real servers answer LIST/NLST | https://cr.yp.to/ftp/list.html | No license stated |
| .cache/ftp/djb-ftp-binls.md | `/bin/ls` (Unix `ls -l`) LIST format notes | https://cr.yp.to/ftp/list/binls.html | No license stated |
| .cache/ftp/djb-ftp-eplf.md | EPLF (Easily Parsed LIST Format) | https://cr.yp.to/ftp/list/eplf.html | No license stated |
| .cache/ftp/ftpparse.c | ftpparse: LIST parser covering Unix, MS-DOS/IIS ("Microsoft FTP Service", Windows NT), VMS, NetWare, NetPresenz, WFTPD, EPLF, with sample lines in comments | https://cr.yp.to/ftpparse/ftpparse.c | Use terms ("commercial use is fine if you let me know") are not a clear redistribution license |

Links only (server-side TLS session reuse on data connections):
- vsftpd `require_ssl_reuse` (default YES): https://security.appspot.com/vsftpd/vsftpd_conf.html
- ProFTPD mod_tls `TLSOptions NoSessionReuseRequired` (reuse is required by default): http://www.proftpd.org/docs/contrib/mod_tls.html and http://www.proftpd.org/docs/howto/TLS.html
- Apache Commons Net LIST parsers (Apache-2.0 Java; good regex catalogue of Unix/NT/VMS/OS400/MVS formats): https://github.com/apache/commons-net/tree/master/src/main/java/org/apache/commons/net/ftp/parser

## Notes for implementers
- Listing: prefer MLSD/MLST (RFC 3659 §7, §7.5 facts `type`, `size`, `modify`, `perm`, `unique`, `unix.*`), discovered via FEAT (RFC 2389). The reference fsspec implementation (`.venv/lib/python3.13/site-packages/fsspec/implementations/ftp.py`, `FTPFileSystem.ls` and `_mlsd2`) calls `mlsd` and falls back to `LIST` parsed as Unix `ls -l` only (split on whitespace into 9 fields; no MS-DOS/IIS support); match its `FileInfo` names and keys, use ftpparse/Commons Net for the other formats.
- Ranged reads: `REST <offset>` before `RETR` (RFC 3659 §5, STREAM mode); there is no end offset, so close or `ABOR` the data connection once enough bytes arrive and drain the `426`/`226` replies on the control connection. Sizes and mtimes: `SIZE` (depends on TYPE; use TYPE I) and `MDTM` (RFC 3659 §3, §4), both UTC.
- Passive mode: use `EPSV` (RFC 2428) first and fall back to `PASV`; ignore the IP in the PASV reply when it is private/unroutable (common NAT misconfiguration, which ftplib also does via `trust_server_pasv_ipv4_address`).
- FTPS: `AUTH TLS`, then `PBSZ 0`, `PROT P` (RFC 4217 §4, §9). vsftpd and ProFTPD by default refuse data connections whose TLS session does not resume the control connection's session. Python's ftplib (`/usr/local/lib/python3.13/ftplib.py`, `FTP_TLS.ntransfercmd`; PSF license, cite only) does not reuse sessions and fails against such servers, so fsfast should be better than the reference here. With TLS 1.3 the session ticket arrives after the handshake; wait for it before opening the first data connection.
- One transfer at a time per control connection: parallel ranged reads and concurrent listings need a pool of logged-in control connections (PLAN §6.7). Send `HOST` (RFC 7151) before `USER`/`AUTH` when targeting virtual hosts, and `OPTS UTF8 ON` (RFC 2640) when FEAT lists UTF8.
