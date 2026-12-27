# Phase plan: FTP and FTPS backend (`fsfast-ftp`)

Status: **approved by the owner on 2026-12-18**, after one independent
review (30 findings, all worked in; section 15 lists every finding and what
was done with it). Approved with the recommended defaults: a certificate
verification failure is an error, the pool ceiling is 4, `atomic_writes` is
off; installing the test servers and creating `.venv` is approved. A change
of scope goes into this file first.

Facts this plan could not check against a text in the tree are marked
**(to verify)** and collected in section 14.

What was read: `CLAUDE.md`, `docs/PLAN.md` (§5 tier 2 item 10, §6.7, §8.3),
`crates/fsfast-core/src/fs.rs` and `error.rs`, `crates/fsfast-engine/src/reader/mod.rs`
and `parallel.rs`, `crates/fsfast-testkit/src/checks/{write,mutate,data}.rs`,
`crates/fsfast-sftp` (layout, pool, tests), `spec-coverage/`,
`tools/spec-coverage/src/lib.rs`, `scripts/fetch-specs.sh`,
`scripts/test-services.sh`, `docs/resource-ledger.tsv`, and the seven RFC
texts now in `specs/text/` (headings and requirement keywords counted with
a script, section 4).

**The reference implementation** was first read from the web (master)
and through the reviewer's line citations. In step 0(c) it was read in
full from the installed release, fsspec 2026.9.0, together with CPython
3.13.15's `ftplib.py`; section 3 and every `ftp.py:`/`ftplib.py:` citation
in this plan now refer to those two files. What that changed is listed at
the end of section 14.

---

## 1. Goal

A crate `crates/fsfast-ftp` with the public type `FtpFileSystem`
(`fsfast_core::FileSystem`, `from_options`, `protocols() == ["ftp"]`), a
Python class that is a drop-in for `fsspec.implementations.ftp.FTPFileSystem`,
and measurements showing it is the fastest FTP client available to Python
on the workloads of section 10, or a line saying where it is not.

Why FTP is slow today, which is what the design attacks:

1. The reference runs one `ftplib` control connection and one transfer at a
   time. Every block of a buffered read is a new `REST`+`RETR` with a new
   data connection, ended with `ABOR`; every block of a write is a new
   `STOR` with `rest=offset`.
2. Each transfer pays several strictly sequential round trips before the
   first byte.
3. ftplib does not resume the TLS session on data connections
   (`ftplib.py:770-775`), so the reference cannot talk to servers that require
   it.

## 2. Scope

### In scope (first cut)

| Item | Decision | Reason |
|---|---|---|
| Passive mode: `EPSV` first, `PASV` fallback | yes | Works through NAT. `EPSV` first is a **difference from ftplib**, which sends `PASV` on IPv4 and `EPSV` only on IPv6 (`ftplib.py:324-334`); chosen because the reply carries no address and one code path serves both families. The fallback rules are in 6.5a. |
| IPv6 | yes, through `EPSV` | `PASV` cannot carry an IPv6 address. Tested on `::1` where the machine has it. |
| Anonymous login | yes | The main public use (NOAA, NCBI). Empty `username` logs in as `anonymous` with password `anonymous@`, as ftplib does (`ftplib.py:397-411`). |
| `acct` (`ACCT` after 332) | yes | A reference option. |
| Explicit TLS (`AUTH TLS`, `PBSZ 0`, `PROT P`), `tls=True` | yes, **TLS 1.2 offered by default** (6.9) | RFC 4217; what the reference does for `tls=True`. |
| TLS session resumption on data connections | yes, required | vsftpd checks `SSL_session_reused()` on the data connection (`ssl.c:442-443`, as read by the reviewer); ProFTPD and FileZilla Server defaults **to verify**. |
| Pool of control connections | yes | The only way to get concurrent transfers in FTP. |
| `MLSD`/`MLST`, with Unix `LIST` fallback | yes | Reference does MLSD, then a Unix `LIST` parse. **Scope change (section 16, D3):** `OPTS MLST` is sent once per control connection when the server offers `type`, `size` or `modify` but does not send them by default. |
| `REST`+`RETR` ranged reads, `APPE`, `RNFR`/`RNTO`, `SIZE` | yes | `MDTM` is not needed (6.5). |
| `encoding`: `utf-8` and `latin-1` | yes | Other names fail with `InvalidInput` in this phase. |

### Deferred (each needs its own measurement before it is built)

| Item | What would have to be measured |
|---|---|
| Command pipelining (send-ahead of `EPSV`/`REST`/`RETR`) | Which servers tolerate it around transfers and `AUTH`; whether any probe predicts it. The control connection is built so it could send ahead, nothing more. |
| `NOOP` during transfers (`transfer_keepalive`) | It collides with reply accounting during an early close (6.2). TCP keepalive covers the need meanwhile. |
| Segmented `get_file` (several connections for one file) | `k-1` cold logins of 5 to 8 round trips each and `k-1` early closes against the gain on a link where one stream is the limit. |
| Encodings beyond UTF-8 and latin-1 | Demand. |
| DOS/IIS `LIST` parsing | A target server that has no MLSD and prints DOS listings. The reference does not parse them either. |
| `touch` on an existing file through `MFMT` | Demand; `Unsupported` meanwhile, as the core default. |
| Implicit TLS (`tls="tls"` etc.) | Demand; explicit TLS only in the first cut. A string value of `tls` fails with `Unsupported` naming this. |
| `current_size() = Some` (reads follow a growing file, `ReadOptions::known` usable) | See 6.2, "size". |
| Pre-armed data connections | Whether servers keep an unused passive listener; gain on the netem profile. |
| SIZE-only `open_read` on `LIST`-only servers | Whether a handle whose `info()` has fewer keys than `fs.info()` is acceptable. |

### Out of scope (with the reason)

| Item | Reason |
|---|---|
| Active mode (`PORT`/`EPRT`) | Needs inbound connections; fails behind NAT; the reference never enables it. |
| FXP, `SITE CPFR/CPTO` | Server-to-server needs active mode with a foreign address; no fsspec method maps to it. `server_side_copy = false`. |
| Proxies (HTTP CONNECT, SOCKS, FTP proxy hosts) | ftplib has none. `HTTP(S)_PROXY`, `ftp_proxy`, `ALL_PROXY` are **not applied** and the crate docs say so. |
| `PROT C` after TLS, `CCC`, `AUTH SSL`, `ADAT`/`MIC`/`CONF`/`ENC` | Downgrades or other mechanisms. |
| TLS 1.0/1.1 | rustls implements 1.2 and 1.3 only. |
| `ssl_context` (a Python `SSLContext`) | Cannot cross into Rust. Rejected when set; replaced by `tls_verify`, `tls_ca_file`. |
| `HOST` (RFC 7151) | ftplib does not send it. Not registered as a document. |
| `MODE B/C`, `STRU R/P`, `TYPE E/L`, restart markers | Stream mode, file structure, `TYPE I` (and `TYPE A` for `LIST`) only. |
| Non-TVFS path syntaxes (VMS, MVS) | Paths are `/`-separated absolute paths. |
| `fsfast-sim` and the toxiproxy tier for FTP | Data connections use dynamic ports the proxy setup does not model. A follow-up phase. |
| Autotuner integration | Fixed defaults in this phase. |

## 3. Drop-in surface (reference behaviour)

Read in full from the installed release, **fsspec 2026.9.0**
(`.venv/lib/python3.13/site-packages/fsspec/implementations/ftp.py`, 442
lines; cited as `ftp.py:N`) and CPython 3.13.15's `ftplib.py` (975 lines;
`ftplib.py:N`). Nothing here was run; statements about what the code does
on a server are readings of the source.

**Options** (`ftp.py:49-62`):

| Option | Default | Reference | fsfast |
|---|---|---|---|
| `host` | required | `ftp.py:51` | same |
| `port` | 21 | `ftp.py:52`; also for implicit TLS | same |
| `username`, `password`, `acct` | `None` | `ftp.py:53-55`; passed to `login` as `""` when unset (`ftp.py:103, 134`); ftplib turns an empty user into `anonymous` and an empty or `-` password of that user into `anonymous@` (`ftplib.py:397-411`) | same |
| `block_size` | `None` → 2**16 | `ftp.py:106-109`; the buffer size of files and the `recv`/`send` block of whole-file transfers | Python-side hint; `ReadOptions::block_size` |
| `tempdir` | `None` → `/tmp` | `ftp.py:102`; a write opened with `autocommit=False` goes to `<tempdir>/<uuid4>` (`ftp.py:343-345`), `commit` renames it to the target (`ftp.py:347-348`), `discard` removes it (`ftp.py:350-351`) | the Python class overrides `_transaction_temp_path` (`python/fsfast/_base.py:1318`, default: a hidden sibling) to `<tempdir>/<uuid4>`, as `_sftp.py:208` does for `temppath` |
| `timeout` | 30 | `ftp.py:58, 130`: ftplib's socket timeout | seconds: connect, each control reply, data idle, pool wait |
| `encoding` | `utf-8` | `ftp.py:59, 130`: commands and listings, strict decoding (`ftplib.py:161, 202, 460`) | `utf-8`, `latin-1` |
| `tls` | `False` | `True`: `FTP_TLS` (explicit); a string: implicit TLS through `ImplicitFTPTLS` (`ftp.py:19-39, 117-129`), accepted strings `tls`, `sslv23` and `tlsv1`, `tlsv1_1`, `tlsv1_2` where the `ssl` module has them (`ftp.py:10-16`); any other string raises `ValueError` (`ftp.py:120-125`) | `True` = explicit TLS; a string is `Unsupported` in the first cut |
| `**kwargs` | – | passed to `AbstractFileSystem.__init__` (`ftp.py:61, 99`): fsspec's own options, and **any unknown name is accepted silently** | fsspec's own options are handled by the Python base class as for the other backends; an unknown name is an error (the fsfast rule) |

There is **no `ssl_context` parameter in 2026.9.0** (the first draft took
it from master). In this release `ssl_context=…` falls into `**kwargs`
and is ignored. fsfast rejects it by name, so that code written for a
later fsspec does not silently lose its TLS settings.

fsfast extensions: `connections` (pool ceiling, default 4),
`atomic_writes` (default `false`), `keepalive_interval`, `tls_verify`,
`tls_max_version` (`"1.2"` by default, `"1.3"`; 6.9), `ca_bundle` (a PEM file; the HTTP transport's name, section 17, H12).

**Class attributes**: `protocol = "ftp"`, `root_marker = "/"`,
`cachable = False` (`ftp.py:45-47`): instances are not cached.

**URL** (`ftp.py:140-145`): `_get_kwargs_from_urls` is
`infer_storage_options(url)` without `path` and `protocol`, so `host`,
`port`, `username`, `password` (and `url_query`/`url_fragment` when
present) become options. **Paths** (`ftp.py:136-138`): a leading `/`,
no trailing slash, root `/`.

**`ls`** (`ftp.py:147-182`):

- `MLSD path` through `ftplib.mlsd` (`ftplib.py:565-591`: no `OPTS MLST`,
  fact names lower-cased, values strings, the name is what follows the
  first space); entries named `.`/`..` and of type `pdir`/`cdir` are
  dropped (`ftp.py:153-158`). On `error_perm` (any 5xx) the fallback is
  `_mlsd2` (`ftp.py:159-160`).
- Each record gets `name` (`"/".join([path or "", entry])`,
  `ftp.py:162-164`), `size` (`int` of the fact when `type == "file"`,
  else `0`, `ftp.py:165-168`) and `type` with `dir` renamed `directory`
  (`ftp.py:169-170`). Other types (`OS.unix=symlink` …) stay as the
  server sent them, with size 0.
- The result is stored in `dircache[path]` (`ftp.py:171`) and reused
  until `invalidate_cache`, which drops exactly that key, or everything
  (`ftp.py:305-310`); `rm`, `mkdir`, `rmdir`, `mv` invalidate the parent.
- Any `ftplib.Error` (4xx, 5xx, protocol) from the listing: `info(path)`
  is tried, and a file yields `[info]`, uncached (`ftp.py:172-176`);
  `Error`/`IndexError` there become `FileNotFoundError`
  (`ftp.py:177-178`); a non-file yields `[]`.
- **A missing path that the server answers with an empty listing is
  returned as `[]` and cached** (no error is raised on that path).
- `detail=False` returns the sorted **entry names as the server gave
  them, not full paths** (`ftp.py:180-181`).

**`_mlsd2`** (`ftp.py:402-442`): `LIST path` through `ftplib.dir`, which
sends `TYPE A` first (`ftplib.py:458`); each line is split on whitespace
with `maxsplit=8`; lines with fewer than nine fields are skipped; the
name is field 8, cut at ` -> ` when the mode starts with `l`; the record
is `modify` (fields 5–7 joined by a space, e.g. `Dec 18 10:42`),
`unix.owner` (2), `unix.group` (3), `unix.mode` (0), `size` (4, a string
until `ls` converts it), and `type`: `dir` when the mode starts with `d`,
else `file`. So **a symlink is a `file`** on the `LIST` path.

**`info`** (`ftp.py:184-195`): `/` is the fixed
`{"name": "/", "size": 0, "type": "directory"}`; otherwise the entry of
the parent's `ls` whose `name` equals the path, else `FileNotFoundError`.

**`cat_file`** (`ftp.py:218-235`): with `end` set it goes through the
base class (a buffered file and `_fetch_range`); otherwise one
`RETR path` with `rest=start` (`REST` is sent only when `start` is not
`None`, `ftplib.py:357-358`). Every `ftplib.Error` becomes
`FileNotFoundError`. A negative `start` is not handled specially.

**`get_file`** (`ftp.py:197-216`): a directory only creates the local
directory; otherwise one `RETR` written through a callback.

**Buffered reads** (`ftp.py:353-392`): each block is `TYPE I`,
`PASV`/`EPSV`, connect, `REST start`, `RETR` (`ftplib.py:435, 336-389`);
when enough bytes have arrived and the block ends before the file's size,
the callback raises, and the reference sends `ABOR` (out of band on plain
FTP, `ftplib.py:264-276`; in band under TLS, `ftplib.py:777-784`), which
must be answered 426, 225 or 226, then reads **one more** reply
(`ftp.py:387-388`). If either step raises `ftplib.Error` it opens a new
connection with `_connect()` (`ftp.py:389-390`). Since `prot_p()` is
called only in `__init__` (`ftp.py:112-113`), the data connections of
that new connection are not protected. The docstring states that this
fails on a server that does not honour `REST` (`ftp.py:359-360`).

**Buffered writes** (`ftp.py:394-399`): every flushed block is its own
`STOR path` with `rest=self.offset`. The first block sends `REST 0`
(`spec.py:2138-2148` sets the offset to 0), also in mode `ab`: read as
written, **`ab` restarts the file at 0 instead of appending**. `xb` is
not checked against an existing file here.

**Directories and names**: `mkdir` (`ftp.py:271-278`,
`create_parents=True` by default) creates a missing parent recursively
after an `exists` check, then `MKD`; an existing directory raises
`ftplib.error_perm`. `makedirs` (`ftp.py:280-288`): an existing path
raises `FileExistsError` unless `exist_ok`, and with `exist_ok` it is a
no-op **even when the path is a file**. `rmdir` (`ftp.py:290-293`):
`RMD`, errors are ftplib's. `mv` (`ftp.py:295-300`): `RNFR`/`RNTO`
(`ftplib.py:593-598`), errors are ftplib's. `rm` (`ftp.py:263-269`):
expands the path and, last entry first, deletes files (`DELE`,
`ftp.py:258-261`) and removes directories. There is no `modified`,
`created`, `cp_file` or `touch` override.

**TLS** (`ftp.py:115-134`, `ftplib.py:709-784`):

- `tls=True`: `AUTH TLS` at login (`ftplib.py:721-736`), then after login
  `PBSZ 0` and `PROT P` (`ftp.py:112-113`, `ftplib.py:746-760`).
- No context is passed, so ftplib uses `ssl._create_stdlib_context()`
  (`ftplib.py:714-715`): **the certificate and host name are not
  verified** in this release. (On master the reference tries a verifying
  context first and falls back with a `FutureWarning`; that code is not
  in 2026.9.0.)
- Data connections are wrapped without a session (`ftplib.py:770-775`):
  no session reuse.
- A string `tls`: the control socket is wrapped as soon as it is set
  (`ftp.py:34-39`); `prot_p()` is not called (`ftp.py:112`), so
  `_prot_p` stays false and **data connections are in clear**
  (`ftplib.py:772`). The `ssl_version` attribute the reference sets
  (`ftp.py:131-132`) is not read by ftplib 3.13.

**ftplib details the design depends on**: `PASV` on IPv4 and `EPSV` only
otherwise, and the address in a `PASV` reply is ignored by default
(`ftplib.py:107, 324-334`); `TYPE I` before every binary transfer and
`TYPE A` before every listing (`ftplib.py:435, 458, 494`); a **2xx reply
that arrives before the 1xx of a transfer command is discarded**
(`ftplib.py:360-368`: "some servers apparently send a 200 reply to a LIST
or STOR command, before the 150 reply"); a control line longer than 8192
characters is an error (`ftplib.py:101, 212-214`); CR or LF in a command
is refused (`ftplib.py:196-197`); `DELE` is successful on 250 or 200
(`ftplib.py:600-606`).

**Deliberate differences**, documented in the crate docs and excluded from
the differential test by name:

1. The server certificate and host name are verified and a failure is an
   error. The reference (2026.9.0) does not verify at all. Skipping
   verification is the explicit `tls_verify=False`. (Approved by the
   owner; note that every self-signed server that works with the
   reference needs `tls_verify=False` or `ca_bundle` with fsfast.)
2. Data connections of a TLS session resume the control session. ftplib
   does not, so the reference fails where fsfast works.
3. `tls` strings (implicit TLS) and `ssl_context` are rejected.
4. `EPSV` is tried first on IPv4 (ftplib: `PASV`).
5. `ls`/`info` of a missing path on a server that answers with an empty
   listing: the reference returns `[]` and caches it; fsfast probes and
   raises `FileNotFoundError`.
6. `info(path).name` is canonical.
7. Error classes are more precise than `ftplib.error_perm` /
   `error_temp`, which the reference lets through from `mkdir`, `rmdir`,
   `mv`, `rm`, and it reports every failure of `cat_file` as
   `FileNotFoundError`.
8. `xb` is a check followed by a store. `ab` appends (one `APPE` on
   `close()`); the reference's `ab` restarts the file at 0.
9. `ls(detail=False)` returns full paths, as fsspec's contract and every
   other fsfast backend do; the reference returns bare entry names.
10. `makedirs(path, exist_ok=True)` on an existing **file** raises
    `FileExistsError` (the core contract); the reference does nothing.
11. An unknown option is an error; the reference ignores it.
12. A reconnect never drops `PROT P`.
13. On a server whose `MLST` feature line offers `type`, `size` or
    `modify` without the asterisk, fsfast sends `OPTS MLST` and so gets
    those facts; the reference sends none and fails on the missing
    `type` key (`ftp.py:157`).
14. TLS 1.2 is offered by default (6.9); Python's `ssl` offers 1.3.
15. `ls` of a file on a `LIST`-only server (and on ProFTPD, whose `MLSD` of
    a file is refused): the reference's `LIST` fallback joins the file's
    path to itself (`…/a.txt/a.txt`, on ProFTPD the whole path twice);
    fsfast gives the file's own path. *(Added in step 8.)*
16. `cat_file` with a negative `start` reads the suffix; the reference sends
    `REST` with a negative number (refused by ProFTPD, ignored by vsftpd).
    *(Added in step 8.)*
17. `cp_file` (and so `copy`) streams through the client; the reference has
    none and raises `NotImplementedError`. *(Added in step 8.)*
18. A file opened for writing exists from `open` on (`STOR` is under way);
    the reference sends nothing before its first block is full.
    *(Added in step 8.)*
19. `info` of a symbolic link on ProFTPD: `MLST` tells of the link's target
    (`file` with its size, or `directory`), the reference's `MLSD` of the
    parent of the link (`OS.unix=symlink`, 0). `ls` and `find` agree with
    the reference. *(Added in step 8; section 17, H17: owner decision.)*

Not differences: ftplib already ignores the address in a `PASV` reply,
the reference keeps names with spaces, and it sends `TYPE A` for `LIST`.

## 4. Specifications

The seven texts are in `specs/text/` and registered in
`spec-coverage/documents.tsv`; `cargo run -q -p spec-coverage` passes with
no rows for them. **This plan still contains no rows and no quotes**:
extracting them is step 0 of the implementation, and exit criterion 11
forbids protocol code before the rows of the section being implemented
exist.

### 4.1 Can `tools/spec-coverage` find the sections as the files are?

The rule (`tools/spec-coverage/src/lib.rs`): `heading()` (lines 186-195)
accepts a line that starts in column 1 with a token `section_number()`
(lines 154-166) accepts, followed by a title; a section's text is
whitespace-normalised and a quote must occur exactly once in it. Checked
against each file:

| File | Headings in column 1 | Found as is? | Other obstacles (counted in the file) |
|---|---|---|---|
| `RFC959.txt` | only `1.`–`8.` (8 lines) | **No.** Every subsection is indented by 3 to 12 spaces (`   4.2.  FTP REPLIES`, `      4.1.3.  FTP SERVICE COMMANDS`). | 69 page footers and form feeds, some inside a sentence (lines 1819-1823 cut the `LIST` sentence about type ASCII); `3.1.1.5.2.` appears twice (lines 755 and 762), and the tool takes the last; `APPENDIX I/II/III` are in column 1 but have no number the ID grammar accepts; `4.2.1` and `4.2.2` carry no trailing dot (accepted); numbered list items indented like headings (`         1. The server has completed…`, line 1037; `            332.  On the other hand`, line 1455) must not become headings when indentation is allowed. |
| `RFC1123.txt` | only the chapter headings (`3.`, `4.`, `5.` …) | **No.** `4.1` is indented by 3, `4.1.x` by 6, `4.1.x.y` by 9. | 98 page footers; the table of contents repeats every heading with dot leaders (already skipped by the tool); `4.1.4.2` exists only as a contents line with a quote character in its title (not checked further). |
| `RFC2228.txt` | `1.`–`14.` | **Partly.** `5.1.`, `5.2.`, `8.1.`, `8.2.` are indented by 3; the commands of section 3 (`AUTH`, `ADAT`, `PBSZ`, `PROT`, `CCC`, `MIC`, `CONF`, `ENC`) are unnumbered blocks. Rows can cite `3`, `5`, `8` as they are, at the price of quotes having to be unique within the whole of section 3. | 27 page footers. Requirement words are lower case. |
| `RFC2389.txt` | all 11 | **Yes.** | 9 page footers. |
| `RFC2428.txt` | all 6 | **Yes** (six coarse sections). | 8 page footers. |
| `RFC3659.txt` | all (83 column-1 candidates; the heading list of 4.2 has 86 entries including `7.5.1.1`–`7.5.1.4` with lower-case titles) | **Yes.** The 83 candidates were not reconciled one by one against the contents. | 61 page footers. |
| `RFC4217.txt` | all (53 column-1 candidates) | **Yes.** Wrapped contents lines are indented and ignored. | 29 page footers. |

Page footers are in **all seven** files (the reviewer named RFC 959 only;
`RFC9110.txt`, the one RFC text the tool has been used on, has none). A
quote that crosses a page break fails in any of them.

Step 0 therefore does, in a change of its own and before any row:

1. Normalise the RFC texts when they are fetched (in
   `scripts/fetch-specs.sh`, described there): drop form feeds, the footer
   line (`… [Page N]`), the running header line and the blank lines around
   them, so that a paragraph is not cut. The committed text is the
   normalised one, and `documents.tsv` says so.
2. Make sections findable in RFC 959, RFC 1123 and RFC 2228, by one of:
   (a) the same normalisation step moves a heading to column 1 when the
   line is `<indent><section number><spaces><TITLE>` **and** its number
   continues the numbering (next sibling, first child, or next of an
   ancestor), which excludes list items like `1. The server …`; or (b)
   `heading()` accepts indented headings under the same continuity rule.
   (a) is preferred: the tool and the IDs of the two existing documents
   stay untouched.
3. RFC 959's duplicate `3.1.1.5.2`: both subsections are `not-applicable`
   territory (format controls); no row cites it. If one is ever needed,
   the normaliser renumbers the second to `3.1.1.5.3` as RFC 1123 4.1.2.2
   implies (**to verify** in that text).
4. `APPENDIX II` (the 257 path quoting): **not renamed.** As built, the
   normaliser leaves the appendix headings alone and the tool takes the
   appendix text as part of section `8`; its nine rows are
   `RFC959:8:2` … `RFC959:8:10`, each with a note saying it is APPENDIX
   II. (The earlier idea of renaming to `B.` was dropped.)
5. Re-run the tool on `RFC9110` and `MS-SMB2` to show nothing moved.

### 4.2 Sections that become rows

**Actual row counts** (the rows now exist in `spec-coverage/`; all are
`planned` or `not-applicable` until their step):

| Document | Rows | Note |
|---|---|---|
| RFC 959 | 328 | 246 `planned`, 82 `not-applicable` |
| RFC 1123 | 57 | |
| RFC 2228 | 77 | |
| RFC 2389 | 22 | |
| RFC 2428 | 21 | |
| RFC 3659 | 201 | |
| RFC 4217 | 57 | |
| **Total** | **763** | the estimate below was about 340 |

The per-section tables below are the pre-extraction estimate, kept for
the section lists and the keyword counts; **their "Rows (est.)" columns
and the "about N rows" lines are superseded** by the table above and by
the row files. Where a status in these tables differs from a row's, the
row is right; the known cases are corrected in place (section 16).

Read from the files. "Keywords" is a script count of
MUST/SHOULD/MAY/SHALL/REQUIRED/RECOMMENDED/OPTIONAL in the section's own
text (subsections not included), **case-insensitive for RFC 959 and RFC
2228**, which predate RFC 2119 and write them in lower case (so "may" in
ordinary prose is counted too: an upper bound). "Rows" is an **estimate**:
keywords that state a requirement on a client, plus message fields, syntax
productions and reply codes, which were not counted one by one.

**RFC 959**

| Section | Title | Keywords | Rows (est.) | Mostly |
|---|---|---|---|---|
| 3.1.1.1 | ASCII TYPE | 3 | 2 | tested (`TYPE A` for `LIST`) |
| 3.1.1.3 | IMAGE TYPE | 7 | 3 | tested |
| 3.1.2.1 | FILE STRUCTURE | 0 | 1 | tested (the default we rely on) |
| 3.2 | ESTABLISHING DATA CONNECTIONS | 6 | 5 | tested; active-mode parts `not-applicable` |
| 3.3 | DATA CONNECTION MANAGEMENT | 5 | 4 | tested |
| 3.4, 3.4.1 | TRANSMISSION MODES, STREAM MODE | 5 + 2 | 5 | tested (end of file is the close) |
| 3.5 | ERROR RECOVERY AND RESTART | 2 | 1 | `not-applicable` (block-mode markers; stream restart is RFC 3659 5) |
| 4.1.1 | ACCESS CONTROL COMMANDS | 14 | 8 | `USER PASS ACCT QUIT` tested; `CWD CDUP SMNT REIN` `not-applicable` or probe-only |
| 4.1.2 | TRANSFER PARAMETER COMMANDS | 4 | 5 | `PASV TYPE` tested; `PORT STRU MODE` `not-applicable` (defaults) |
| 4.1.3 | FTP SERVICE COMMANDS (33 command entries in 4.1.1–4.1.3) | 52 | 30 | `RETR STOR APPE REST RNFR RNTO ABOR DELE RMD MKD LIST NOOP` tested; `STOU ALLO NLST SITE SYST STAT HELP PWD` `not-applicable` |
| 4.2 | FTP REPLIES | 27 | 14 | tested (format, multi-line, digit meanings) |
| 4.2.1, 4.2.2 | Reply Codes by Function Groups; Numeric Order List | 5 | 20 | one row per code the error table of 6.8 maps (about 40 codes listed; those never sent to us in our scope `not-applicable`) |
| 5.1 | MINIMUM IMPLEMENTATION | 2 | 2 | tested |
| 5.2 | CONNECTIONS | 17 | 8 | tested; Telnet negotiation `not-applicable`/`deviation` as found |
| 5.3, 5.3.1, 5.3.2 | COMMANDS, FTP COMMANDS, FTP COMMAND ARGUMENTS | 3 | 15 | tested: the syntax of each command we send |
| 5.4 | SEQUENCING OF COMMANDS AND REPLIES | 8 | 18 | tested: the reply set of each command we send |
| 6 | STATE DIAGRAMS | 2 | 3 | tested (login, rename, transfer) |
| 8 (APPENDIX II is read as part of it) | CONNECTION ESTABLISHMENT; DIRECTORY COMMANDS | 10 | 4 | tested (`MKD`, `RMD`, 257 quoting) |

Not cited (not implemented): 3.1.1.2, 3.1.1.4, 3.1.1.5 and below, 3.1.2.2,
3.1.2.3, 3.4.2, 3.4.3, APPENDIX I. RFC 959: about **150 rows**.

**RFC 1123, section 4.1** (requirement words in capitals; counted)

| Section | Title | Keywords | Rows (est.) | Mostly |
|---|---|---|---|---|
| 4.1.2.5 | Data Connection Management | 1 | 1 | `not-applicable` (`PORT` before each transfer: passive only) |
| 4.1.2.6 | PASV Command | 2 | 2 | tested (reply parsing) |
| 4.1.2.7 | LIST and NLST Commands | 3 | 3 | tested / `not-applicable` (NLST) |
| 4.1.2.10 | Telnet End-of-line Code | 1 | 1 | tested |
| 4.1.2.11 | FTP Replies | 9 | 9 | tested (excess lines of a long reply are ignored, 421 is not special: section 16, C1, C2) |
| 4.1.2.12 | Connections | 4 | 4 | tested |
| 4.1.2.13 | Minimum Implementation | 2 | 2 | `not-applicable` / `deviation`, as the rows say (we implement less than the minimum on purpose: no `PORT`, `STRU`, `MODE` choices) |
| 4.1.3.1 | Non-standard Command Verbs | 1 | 1 | `not-applicable` (no `XMKD`-style fallback is sent) |
| 4.1.3.2 | Idle Timeout | 2 | 2 | server-side: `not-applicable`; our keepalive cites it |
| 4.1.3.3 | Concurrency of Data and Control | 0 | 1–2 | tested: this is the text behind the early-close design (6.2) |
| 4.1.3.4 | FTP Restart Mechanism | 2 | 1 | `not-applicable` (block mode); its reply codes 554 and 555 are in 6.8 |
| 4.1.4.1 | Pathname Specification | 3 | 2 | tested |
| 4.1.4.2 | "QUOTE" Command | – | – | `not-applicable` (no user interface) |
| 4.1.4.4 | Maintaining Synchronization | 1 | 1 | tested |
| 4.1.5 | FTP REQUIREMENTS SUMMARY (table) | – | 0 | the table repeats the sections above; not cited |

Not cited: 4.1.2.1–4.1.2.4, 4.1.2.8, 4.1.2.9, 4.1.4.3. RFC 1123: about
**30 rows**.

**RFC 2228** (lower-case requirement words; counted case-insensitively)

| Section | Title | Keywords | Rows (est.) | Mostly |
|---|---|---|---|---|
| 3 | New FTP Commands (unnumbered blocks `AUTH`, `ADAT`, `PBSZ`, `PROT`, `CCC`, `MIC`, `CONF`, `ENC`) | 74 for all eight | 12 | `AUTH`, `PBSZ`, `PROT` tested (counting them apart from the other five is impractical without splitting the section: estimate); the other five get one `not-applicable` row each |
| 4 | Login Authorization | 8 | 2 | tested |
| 5 (5.1) | New FTP Replies / New individual reply codes | 5 | 8 | 234, 534, 535, 536, 537, 431, 533 tested; 6xx `not-applicable` |
| 8 (8.1, 8.2) | Declarative specifications | 1 | 6 | syntax and reply sets of `AUTH`, `PBSZ`, `PROT` |
| 9 | State Diagrams | 4 | 1 | tested |

Not cited: 2, 5.2, 6, 7, 10. RFC 2228: about **30 rows**.

**RFC 2389**

| Section | Title | Keywords | Rows (est.) |
|---|---|---|---|
| 2.2 | Server Replies | 0 | 1 |
| 3.1 | Feature (FEAT) Command Syntax | 0 | 1 |
| 3.2 | FEAT Command Responses | 6 | 7 |
| 4 | The OPTS Command | 2 | `planned` for the `OPTS MLST` case (section 16, D3) |

RFC 2389: about **11 rows**, all `tested` but section 4.

**RFC 2428**

| Section | Title | Keywords | Rows (est.) |
|---|---|---|---|
| 2 | The EPRT Command | 12 | 2 (`not-applicable`) |
| 3 | The EPSV Command | 9 | 9 (229 format, delimiter; `EPSV ALL` `not-applicable`: it would forbid the `PASV` fallback) |
| 4 | Command Usage | 3 | 3 ("EPSV MUST be used": the `PASV` fallback is a `deviation`, section 16, B5) |

RFC 2428: about **14 rows**.

**RFC 3659**

| Section | Title | Keywords | Rows (est.) |
|---|---|---|---|
| 2.2, 2.2.1 | Pathnames, Pathname Syntax | 3 | 4 |
| 2.3 | Times | 2 | 4 |
| 2.4 | Server Replies | 0 | 1 |
| 3.1, 3.2, 3.3 | MDTM: Syntax, Error Responses, FEAT Response | 1 + 0 + 4 | 6 |
| 4, 4.1, 4.2, 4.3 | File SIZE: Syntax, Error Responses, FEAT Response | 1 + 1 + 1 + 4 | 7 |
| 5.1, 5.3, 5.4 | Restarting in STREAM Mode, Syntax, FEAT Response for REST | 0 + 1 + 4 | 7 |
| 6.1, 6.2, 6.3 | TVFS File Names, Pathnames, FEAT Response | 1 + 0 + 2 | 4 |
| 7.1 | Format of MLSx Requests | 1 | 3 |
| 7.2, 7.2.1 | Format of MLSx Response, Error Responses | 2 + 0 | 8 |
| 7.3, 7.3.1 | File Name Encoding, Notes about the File Name | 1 + 6 | 6 |
| 7.4 | Format of Facts | 0 | 3 |
| 7.5, 7.5.1, 7.5.1.1–7.5.1.6 | Standard Facts, The Type Fact (`file`, `cdir`, `dir`, `pdir`, system defined, multiple) | 1 + 1 + 1 | 9 |
| 7.5.2–7.5.10 | `unique`, `modify`, `create`, `perm`, `lang`, `size`, `media-type`, `charset`, Required Facts | 4 | 9 (facts are passed through; only `type`, `size`, `modify` are interpreted) |
| 7.6.1, 7.6.2 | System Dependent Facts, Local Facts | 0 | 2 |
| 7.8 | FEAT Response for MLSx | 1 | 3 |
| 7.9 | OPTS Parameters for MLST | 1 | `planned` for the case of section 16, D3 |
| 8 | Impact on Other FTP Commands | 0 | 1 |

RFC 3659: about **78 rows**. Section 7.8 was read for this plan: the
`MLST` feature line announces `MLST` and `MLSD` together, which settles
the first draft's open question.

**RFC 4217**

| Section | Title | Keywords | Rows (est.) |
|---|---|---|---|
| 1 | Introduction (it states requirements) | 11 | 4 |
| 4, 4.1, 4.2 | Session Negotiation on the Control Port; Client / Server Wants a Secured Session | 1 + 2 + 1 | 4 |
| 6 | Response to the FEAT Command | 1 | 1 |
| 7 | Data Connection Behaviour | 2 | 3 |
| 8 | Mechanisms for the AUTH Command | 2 | 2 |
| 9 | Data Connection Security | 5 | 5 (`PBSZ` before `PROT`; `PROT C` `not-applicable`) |
| 10.3, 10.4 | The Client's View of the Control / Data Connection | 4 + 0 | 5 |
| 14 | Discussion of the STAT and ABOR Commands | 2 | 2 |
| 15.1.1 | Server Certificates | 0 | 1 |
| 17 | Other Parameters | 2 | 1 |

Not cited: 5 (CCC), 10.1, 10.2 (server views), 11, 12 (diagrams;
examples), 13 (REIN). RFC 4217: about **28 rows**. The reviewer read
section 6 and section 9 (line 499): `FEAT` need not be sent again after
`AUTH`, and `PROT` must be preceded by `PBSZ`.

**Total: about 340 rows** (the first draft's 170–230 was from memory and
too low). RFC 2640 and RFC 7151 are not registered. TLS itself is
rustls's responsibility.

Behaviour no RFC defines (what a server answers when a data connection is
closed early, `LIST` output, vsftpd's session-reuse check, the reference's
dict shapes) is tested under `// spec: none` with a line naming the server
or the fsspec source.

## 5. Tests (written before the design)

### 5.1 The fake server

`crates/fsfast-ftp/tests/common/fake.rs`, in-process, on `127.0.0.1:0`, so
a plain `cargo test -p fsfast-ftp` covers the protocol on all three
systems.

- **Transcript mode**: expected command lines and scripted answers, with
  control over how replies are split across TCP writes, delays, drops.
- **Tree mode**: a server over an in-memory tree with personalities:
  - listing: MLSD; `LIST`-only; 550 or empty 226 for a missing path;
  - passive: `EPSV`; `PASV`-only; `EPSV` answered but the port never
    accepts; `PASV` answering `0.0.0.0`;
  - `REST`: honoured; refused (502); answered 350 but ignored;
    `REST STREAM` missing from FEAT;
  - a `200` sent before the `150` of a transfer command (ftplib discards
    it, so such servers work with the reference);
  - early close of a download by the client: final reply 426, 226, 451;
    final reply sent before the client read the 150; **control read
    during the transfer** (a command sent while the transfer is open is
    answered before the transfer's final reply); a second, unexpected
    reply; no final reply at all;
  - `RNTO` onto an existing file refused;
  - 226 lost; connection limit (421 at the Nth login); idle timeout;
  - login: 232 to `USER`; 334 to `AUTH TLS`; 336 to `USER`; 332 to a
    command after login;
  - refusals of `PASV` and of `TYPE I`; 521 and 522 instead of the 1xx
    of a transfer; `REST` answered 350 and the transfer command refused;
  - FEAT `MLST` line with and without asterisks on `type`/`size`/`modify`,
    and one that does not offer `type` at all;
  - a multi-line reply of 10 000 lines; an MLSD line of 1 MiB;
  - TLS 1.2 only, TLS 1.3 only (answers a 1.2 hello with a
    protocol-version alert), and "no ticket after a resumed handshake";
  - TLS (tokio-rustls server, generated certificate) that requires data
    connections to be resumed handshakes (how the server side learns
    this, `handshake_kind()`, is **to verify**).
- It counts, per connection: **commands received by verb, data
  connections accepted, bytes written to and read from data sockets,
  replies sent**. Ledger rows are measured here, not from client counters.
  Its data sockets have a pinned small `SO_SNDBUF`.
- Data is written in irregular fragments (1 byte, 1 461 bytes, 64 KiB);
  content is the testkit's position-dependent pattern.

### 5.2 Unit tests against the fake

`// spec:` IDs are assigned when the rows exist; the column names the
section the tag will come from.

| Area | Tests | Tag from |
|---|---|---|
| Reply parser | single line; multi-line; continuation lines starting with other digits, the same code plus hyphen, leading spaces; a reply split at every byte boundary (property test); CR LF and bare LF; code out of range is `Protocol`; 1xx then the final reply; a single line longer than 64 KiB is an error (ftplib's bound is 8192, `ftplib.py:212-214`); **a multi-line reply past 64 lines has its excess lines discarded, memory stays bounded and the final line is still parsed** (RFC 1123 4.1.2.11); a `200` before the `150` of a transfer is skipped; total on arbitrary bytes | RFC 959 4.2; RFC 1123 4.1.2.11 |
| Login | 230; 331→230; 331→332→`ACCT`→230; **232 to `USER` is logged in without `PASS`**; 336 to `USER` is `Unsupported`; 530 is `PermissionDenied`; a 421 greeting is an ordinary 4xx (retryable; the connection is dropped because the server closes it, not because of the code); a 332 to a command after login is `PermissionDenied`; empty user is `anonymous`/`anonymous@` | RFC 959 4.1.1, 5.4, 6; anonymous strings `spec: none` (ftplib) |
| FEAT | parsed; 500/502 means no features; names case-insensitive; `MLST` line implies MLSD; **`OPTS MLST` with the default facts and the missing ones is sent once per control connection exactly when the line offers `type`, `size` or `modify` without an asterisk; a line that does not offer `type` selects `LIST`**; FEAT is sent once (the texts do not say the list changes after login) | RFC 2389 3.2, 4; RFC 3659 7.8, 7.9 |
| `EPSV` | 229 with `|` and with another delimiter; text around the parentheses; 500/501/502/522 falls back to `PASV` and the pool remembers; **data connect after `EPSV` refused or timed out falls back to `PASV` once**; an IPv6 peer on a `PASV`-only server is an error that says `EPSV` is needed | RFC 2428 3, 4 |
| `PASV` | 227 with and without parentheses; an unroutable address and `0.0.0.0` in the reply: the control peer's address is used (a `deviation` of RFC 959 4.1.2, as ftplib; evidence: servers behind NAT announce a private address); the decoder **scans for the six numbers and does not rely on brackets**, accepts 0 in any field although RFC 959 5.3.2 defines a number as 1 through 255, and rejects fewer than six numbers or a value above 255 as `Protocol`; **`PASV` or `TYPE I` refused is `Unsupported` carrying the reply code** (neither is in RFC 959 5.1's minimum implementation) | RFC 959 4.1.2, 5.1, 5.2, 5.3.2; RFC 1123 4.1.2.6 |
| MLSD/MLST parsing | mixed-case fact names; values containing `=`; names with leading space, `;`, non-ASCII; `cdir`/`pdir` dropped; `type=OS.unix=symlink`; missing `size`; `modify` with and without fraction; a line without the space separator is `Protocol`; **several entries for one name with different types; a fully qualified path in an `MLST` reply; qualified names in `MLSD`; an entry with an empty name (skipped, counted); a line longer than the 1 MiB bound is an error naming the bound** (a `deviation` of 7.2, which asks for arbitrarily long lines) | RFC 3659 7.2, 7.3, 7.4, 7.5 |
| `LIST` parsing | names with spaces, symlink `a -> b` (type `file`), `modify` as fields 5–7 joined by one space, `size` 0 for directories, `total N`, fewer than nine fields skipped and counted; names with glob characters in the **parent** listing | `spec: none` (fsspec `_mlsd2`, `ftp.py:402-442`) |
| `LIST` type | `TYPE A` is sent before `LIST` and `TYPE I` restored after; none around `MLSD` | RFC 959 4.1.3 (LIST), 3.1.1.1; RFC 3659 7 |
| Ranged read | `REST off` then `RETR`, `REST` being the last command before the transfer; no `REST` for offset 0 and none on any write path; **`REST` answered 350 and the transfer command not answered by a 1xx: the connection is discarded, not pooled**; bytes equal the pattern at `off`; a read spanning EOF returns the tail; **reads at `size`, `size+100` and `u64::MAX/2` return empty and send nothing when the size came from `SIZE`**; on a server without `SIZE` the first such read probes once (6.2) | RFC 3659 5.1, 5.3 |
| `REST` trouble | refused: read-and-discard below the bound, `Unsupported` above it, and the pool remembers; ignored: a stream that reaches EOF with the wrong byte count is an error and the pool switches to discard mode | RFC 3659 5.3, 5.4; `spec: none` (`ftp.py:359-360`) |
| File shorter than at open | `REST` beyond the real end answered 5xx, or an empty transfer: `PreconditionFailed` naming the size at open | `spec: none` |
| Early close | for **every** early-close personality: the read returns the right bytes and the next command on the same control connection (pool of 1) gets its own reply; the two files have different sizes so a shifted reply is a wrong answer; unexpected second reply or silence: the connection is discarded and the next operation still succeeds on a new one | RFC 1123 4.1.3.3; `spec: none` (server behaviour) |
| Sequential through the engine | `FileReader` `read()` of a 64 MiB file, and `read(n)` in a loop with 64 KiB and 5 MiB reads: **one `RETR`, one data connection**; the same with the part tasks polled in reverse order | `spec: none` (ledger) |
| Waiters | a read whose offset is the end of the stream's reserved chain waits and is served by the same stream; a dropped waiter in the middle is skipped by discarding; a waiter beyond the skip bound opens its own stream | `spec: none` |
| Parked streams | continuation without a command; eviction when the pool needs the connection (`connections=1`: `info` right after a partial read succeeds with `ABOR` and one command); idle expiry (paused time); **a handle dropped without `close()` releases its parked stream** | `spec: none` |
| Concurrent random reads | 16 concurrent non-adjacent `read_at` with `connections=4`: correct bytes, never more than 4 control connections, never two transfers on one, **and 4 were in use at once** | `spec: none` |
| Over-read | 100 random 4 KiB reads of a 64 MiB file: bytes the fake wrote to data sockets per read stay within the bound of the ledger row | `spec: none` (ledger) |
| `read_at_into` | fills the destination in place; identical results to `read_at` for all of the above | `spec: none` |
| `read_ranges` | sorted, served on one stream with gaps discarded below the skip bound; results in input order | `spec: none` |
| Whole-file completeness | 226 received: complete; 150 carries `(N bytes)` and the count differs: error; data EOF without 226: error unless the count equals a size known from `SIZE` (an `MLST` or listing size is not enough, RFC 3659 7.5.7) | RFC 959 3.4.1; `spec: none` (the 150 text) |
| TLS | `AUTH TLS` → handshake → `PBSZ 0` → `PROT P` → `USER`, in that fixed order; nothing but `AUTH` in clear; **the hello offers TLS 1.2 only by default, 1.2 and 1.3 with `tls_max_version="1.3"`, and a protocol-version alert to the 1.2 hello leads to one reconnect offering 1.3**; data connection starts with a ClientHello and is resumed; **an upload's data connection is read until the server closes after our `close_notify`, bounded by `timeout`**; 20 uploads then 20 downloads on one control connection all resume, under 1.2 and under 1.3; four control connections at once each resume their own session; `PROT P` refused is an error; 521 or 522 instead of the 1xx; 334 to `AUTH TLS` is `Unsupported` naming the mechanism; a bad certificate aborts the handshake and the connection is dropped, unless `tls_verify=False` | RFC 4217 4, 9, 10.2, 10.3, 12.1; RFC 2228 3, 4, 8.1 |
| Lost reply, download | data EOF, no 226 before `timeout`: complete only if the count equals the size from `SIZE`, connection discarded; else retryable, resumed with `REST` | `spec: none` |
| Lost reply, upload | `STOR` to a new name (create-only or `atomic_writes` temp): accepted when `SIZE` equals the bytes sent; `STOR` over an existing path, **including one that already had the same length**: error "outcome unknown"; `APPE`: error; server without `SIZE`: error | `spec: none` |
| Half-closed data connection | 226 before the server closes data; data closed and 226 delayed; reset mid-transfer (426) retried from the received offset; upload where the server stops reading: `timeout`, `abort()` leaves no file | RFC 959 3.2, 3.3 |
| Keepalive, timeouts | idle `NOOP` after `keepalive_interval`; connect, greeting, reply, data idle timeouts; all with paused time | RFC 959 4.1.3 (NOOP); `spec: none` |
| Pool | grows under load; **a new connection refused at greeting or login while the pool has a working one lowers the ceiling, whatever the code**; a dead connection is replaced and an idempotent command retried once; **a caller that cannot get a connection within the wait fails with an error naming the pool, its ceiling and what holds the connections** | `spec: none` |
| `connections=1` | `cp_file` succeeds; writer open while a read is asked for: bounded wait, then the pool error; two writers: the second gets the pool error | `spec: none` |
| Writes | one `STOR` for many `write` calls; 6 MiB through a slow reader; `CreateNew` on an existing and an absent path; `abort()` of a new file leaves nothing; `atomic_writes` (temp in the target directory, rename, temp removed on abort); 552/452 mapping | RFC 959 4.1.3 |
| Append | `APPE` onto a **non-empty** file; append creates a missing file; **`abort()` of an append leaves the earlier content and sends no command**; a spool larger than the memory bound goes through a temp file | RFC 959 4.1.3 (APPE); `spec: none` (testkit `write.rs:296-310`) |
| Rename | `RNFR`/`RNTO`; over an existing file on a server that replaces; on a server that refuses: `DELE` then `RNFR`/`RNTO` | RFC 959 4.1.3, 6 |
| Directories | `mkdir` with parents present (1 command), with three missing levels, of an existing directory (`AlreadyExists`); `rmdir` of a non-empty directory (`DirectoryNotEmpty` through a listing), of a file, of a missing path | RFC 959 8 (APPENDIX II) |
| Error mapping | each row of the table in 6.8, including the 550 probes; **codes the RFC 959 5.4 tables do not list for a command (550 to `LIST`, 450 to `RMD`, 521 to `MKD` of an existing directory, 200 to `CWD`) are classified by first digit and known code**; 451 is retried for a read and not for a write | RFC 959 4.2, 4.2.1, 4.2.2, 5.4 |
| Paths | CR or LF in a path is `InvalidInput` before anything is sent; 0xFF in latin-1 names is sent once, not doubled (a `deviation` of RFC 3659 2.2, measured); **a non-ASCII name is sent as the bytes of `encoding` and round-trips** (`path_bytes_above_127_round_trip`: a `deviation` of RFC 959 5.3/5.3.2, whose arguments are 7-bit ASCII; evidence: RFC 2640 practice, vsftpd and ProFTPD live); 257 unquoting | RFC 959 8 (APPENDIX II), 5.3.2 |
| Options | every reference name accepted; unknown name is an error; `tls` strings and `ssl_context` rejected with the stated reason | `spec: none` (`ftp.py:49-62`) |

### 5.3 Conformance, live, differential

- **`tests/conformance.rs`**: the testkit suite against the fake in tree
  mode (always), and against each live server when `FSFAST_TEST_FTP_HOST`
  is set. Runs with `connections=1` and `connections=4`, small
  `block_size`, plain and explicit TLS, MLSD and `LIST`-only, the
  "`RNTO` refuses" and "`REST` refused" personalities, and one run where
  the fake drops every control connection after N commands. Skipped
  checks must be exactly those the capability flags imply
  (`conditional_create`, `random_write`).
- **`tests/live.rs`** (env-gated): vsftpd with `require_ssl_reuse=YES`
  under TLS 1.2 and 1.3; ProFTPD with session reuse required under 1.2,
  and under 1.3 as a **pinned known failure** (the test expects the
  `425 Unable to build data connection` on the transfer that has no
  ticket, so a change in either side is noticed); a per-IP connection limit;
  anonymous read-only login; idle timeout and reconnect; a 10 000-entry
  directory through `ls_pages` with bounded memory; the early-close
  replies of each server, recorded (the evidence for the `spec: none`
  tests and for the choice in 6.2).
- **Second real target**: the owner has a server on the LAN that speaks
  FTP and FTPS on port 21. The same live tests run against it when
  `FSFAST_TEST_FTP_REAL_*` are set. Its address and credentials are never
  written into the repository, this plan, CI or test output; the tests
  work only below a scratch directory named by a variable.
- **`tests/fsspec_differential.rs`** (gated on `FSFAST_TEST_FTP_HOST` and
  `FSFAST_TEST_FSSPEC_PYTHON`): phase 1 compares `info()`/`ls()` dicts key
  by key, `find()` names, `exists`, `isdir`, `cat_file` (whole, `start`,
  `start`+`end`) and error classes on a fixed tree (files, nested
  directories, a symlink, non-ASCII names, names with spaces and with
  glob characters, an empty directory, a 0-byte file) against an MLSD
  server and a `LIST`-only server; phase 2 runs the same mutating sequence
  on two mirrored trees. The differences of section 3 are listed in the
  file header and not exercised.
- **Python**: `fsspec.tests.abstract` and fsspec's `test_ftp.py` against
  the fsfast class, exclusions listed with reasons. `# spec: none`.
- **`tests/requests.rs`**: the ledger gates (section 7).
- **`tests/resources.rs`**: no control or data socket left after
  `close()`, a dropped read future, a cancelled upload, a handle dropped
  with a parked stream.
- **Fuzz targets** (`fuzz.yml`, group `ftp`): reply decoder, MLSx line,
  `LIST` line, `EPSV`/`PASV` reply.

### 5.4 Tests that would pass on a wrong implementation, and the guard

| Weak test | What it misses | Guard |
|---|---|---|
| "Eight sequential `read_at` calls are one `RETR`" (the first draft's test) | the engine never calls the handle that way: it issues request-size parts concurrently and keeps a readahead window in flight | the sequential tests go **through `FileReader`**, including parts polled in reverse order |
| Ranged read on constant or periodic data | a wrong `REST` offset | testkit pattern, odd offsets |
| Fake sends a file in one write | short-read handling | irregular fragments, delayed close |
| Early-close test that checks only the returned bytes | a stray reply left on the control connection | pool of 1 and a second operation whose reply must match |
| Early-close test against a sequential fake only | servers that read control during a transfer, or answer before the 150 is read | the personalities of 5.1 |
| TLS test that checks the control channel only | data in clear or not resumed | fake rejects both; vsftpd and ProFTPD live |
| TLS reuse test with downloads only | tickets used up by uploads, which never read the data connection | 20 uploads then 20 downloads |
| `ls` of a missing path against a server answering 550 | the empty-226 server | personality; expected `NotFound` |
| Conformance with a large pool only | per-connection state, pool starvation | runs with 1 and 4 connections, forced reconnects |
| "Concurrent reads use at most 4 connections" | an implementation that uses one | assert 4 were in use at once |
| Upload test that checks `close()` returned `Ok` | lost 226, truncated file | read back; the lost-226 cases |
| Lost-226 test on a fresh name only | a same-length file that was already there | that case, expected error |
| `APPE` onto an empty file | `STOR` used instead | non-empty start |
| Request counts from the client's own counter | a request the client forgot to count | counted by the fake |
| Ledger row measured on a non-default configuration | the cost users pay | every row is measured with default options (section 7) |
| Timeout tests with real sleeps | flakiness, then loosening | paused tokio time |

## 6. Design

### 6.1 Module layout

`proto/` (reply decoder, command encoder, `EPSV`/`PASV`, MLSx and `LIST`
parsers; total decoders, proptests), `control.rs` (one control connection:
login, FEAT, TLS, command/reply accounting), `data.rs` (data connection,
TLS with resumption, reads into caller memory), `pool.rs`, `handle.rs`
(read streams, write handle, append spool), `fs.rs`, `options.rs`,
`info.rs`, `error.rs`, `tls.rs`. Workspace lints from the first commit.

### 6.2 Reads

**Facts.** A control connection carries one transfer at a time; a
stream-mode data connection is single-use; `REST n` gives a start offset;
nothing gives an end.

**How the engine calls a handle** (`crates/fsfast-engine/src/reader/mod.rs`).
`FileReader` takes `request_size` and `concurrency` from the handle's
`io_hints()` (lines 516-518). A read or block of at least
`2 × request_size` is split into `request_size` parts with `concurrency`
of them in flight as separate tasks (`is_large`, `fetch`, lines 193-222;
block fetches, line 297). Sequential access keeps a window of prefetch
tasks in flight (module documentation, lines 17-21). So the handle sees
**several concurrent `read_at` calls at ascending, adjacent offsets**, in
no guaranteed arrival order, and aborted tasks when the reader seeks.
With hints of (8 MiB, 4), as the first draft proposed, `open().read()` of
1 GiB would have been about 128 `RETR`s, each closed early.

**Decision: a read waits for the stream that is arriving at its offset.**
The alternative, hints with `max_concurrency = 1`, was rejected: it only
limits the parts of one large read. Whether the readahead window honours
it was not established, a second reader or `read_ranges` on the same
handle does not, and correctness of the cost would rest on every caller
honouring a hint. Waiters make the handle itself turn adjacent reads into
one stream, whoever issues them.

- A handle owns **streams**: a leased control connection, a data
  connection whose next byte is file offset `p`, and a queue of waiting
  reads in offset order whose end is the stream's **reserved end**.
- `read_at(off, len)` / `read_at_into(off, dst)`, under the handle's lock:
  1. `off` is the reserved end of a stream (or beyond it by at most the
     **skip bound**): the read joins the queue and is served when the
     stream gets there, bytes going straight into its buffer. No command.
  2. A stream is still being set up (its `RETR` not sent) and this read
     ends where that stream starts: the stream's start moves back to
     `off`. This is what makes the arrival order of sibling tasks
     irrelevant.
  3. Otherwise a new stream: lease a connection, `EPSV`, `REST off`
     (omitted for 0), `RETR`.
- A waiter that is dropped (an aborted prefetch) leaves a gap; the stream
  discards it if a later waiter exists and the gap is within the skip
  bound, else the later waiter opens its own stream.
- When the queue is empty the stream is **parked** at its position and
  continues without a command if the next read starts there. A parked
  stream is closed when the pool needs its connection (6.10), after an
  idle time (default 1 s), at EOF, when the handle is closed or dropped.
- Skip bound: default 1 MiB; `IoHints::coalesce_gap` and the override of
  `read_ranges` (sorted ranges on one stream) use 8 MiB, because a new
  range costs three round trips and a connection. Both are first values,
  measured in step 4 on the netem profile.
- `io_hints()`: `request_size` 1 MiB, `max_concurrency` 4. With waiters
  these only set how many part buffers are filled ahead (4 MiB); they do
  not create streams. One file is one TCP stream in this phase; several
  connections for one file is the deferred segmented transfer.
- `read_at_into` reads (or decrypts) straight into `dst`;
  `fills_caller_buffers()` is `true`.
- **Whole-file paths.** `cat_file(Full)` is overridden: one `RETR` to EOF,
  no size needed. `get_file` is overridden too (2026-12-26): one `RETR`
  to EOF written beside the local file, which is replaced at the end
  (`fsfast_engine::download`), no `MLST` or `SIZE`; a transfer that
  breaks off goes on with `SIZE`, `REST`. A large read waits for a
  download at work up to 8 MiB behind it, and a parked download gathers
  the parts of one block for 1 ms before it skips.

**Ending a transfer early (reply accounting).** No marker command and no
timing rule. The control connection counts what the server owes:

- after `RETR` (or `LIST`, `MLSD`, `STOR`, `APPE`), the next reply is
  either a 1xx, after which **exactly one final reply** (2xx, 4xx or 5xx)
  is owed, or a 4xx/5xx at once (the transfer never started; this
  includes 521 and 522 under TLS, RFC 4217 10.2);
- if a `REST` was answered 350 and the transfer command is not answered
  by a 1xx, a restart point may be left on the server (RFC 3659 5.3):
  **the connection is discarded**;
- a **2xx as the first reply** to a transfer command is discarded and the
  1xx is still expected, as ftplib does (`ftplib.py:360-368`); without
  this, servers that work with the reference would be counted wrongly;
- to end early, send `ABOR`, close the data socket and read both replies,
  whatever their codes (226, 426, 451 …);
- `ABOR` owes one reply of its own; the two are attributed by count, **in
  either order**;
- anything else (a reply when none is owed, none within the wait) and the
  connection is discarded. **A connection returns to the pool only when
  nothing is owed.**

**Variant, measured in step 2 (2026-12-18): `ABOR`, then close, then read
two replies.** Always, not as a fallback:

| Server | close only | `ABOR` and close | `NOOP` during the transfer |
|---|---|---|---|
| vsftpd 3.0.5 | 426 at once (10 of 10) | 426, 225 | answered after the 426 |
| ProFTPD 1.3.8c | 426 at once (10 of 10) | 426, 226 | answered after the 426 |
| the owner's LAN server | **no reply**; the connection is dropped, or still silent after 6 s | 426, 226 | not tried |

None of the three reads the control connection before the data connection
fails or closes, except the LAN server, which reacts to `ABOR` itself. The
first choice, closing alone, would have cost a new login per early close on
the LAN server. `ABOR` costs one command line and no round trip, has no
timing rule, and is what the reference does. A server that sends one reply
for both costs `timeout` in the background and its connection.

**Close before waiting.** vsftpd and ProFTPD send the final reply of a
transfer only once the client has closed its end of the data connection, or
after about ten seconds. `Control::finish` therefore takes the data
connection and closes it first.

The wait for the owed replies runs in the background; the caller that
caused the close does not wait for it.

**Over-read.** After the client stops reading, the server keeps sending
until the client's receive window is full. The bound:

- a stream opened for a read that does not reach EOF, on a handle that
  has shown no sequential pattern, is a **probe stream**: its data socket
  gets `SO_RCVBUF` = 64 KiB before connecting, so the server can push at
  most that window (plus what the OS rounds up to) beyond what was asked;
- a handle is **sequential** once a stream of it has been continued
  twice, or a chain of two or more waiters formed, or the read reaches
  EOF; its streams use the system's default (autotuned) buffers. A probe
  stream on a handle that turns sequential is retired at the end of the
  read in progress and replaced (one extra `RETR`, once per handle,
  counted in the ledger), because a 64 KiB window caps throughput at
  64 KiB per round trip;
- two non-adjacent opens in a row turn a handle back to probing.

The exact number of bytes a server writes after the client stops is not
deterministic on real sockets (two kernels' buffers), so the ledger gates
it in steps of 256 KiB counted at the fake's data sockets (section 7).
All thresholds here are first values, to be measured.

**Size.** `current_size()` returns `None`: the size is fixed at open.

- **Which size is trusted for what** (RFC 3659 7.5.7 says the `size`
  fact "may not be precise" and may change between `MLST` and `RETR`):

  | Source | Trusted for |
  |---|---|
  | the stream's own end, with its 226 | what that `RETR` delivered; always |
  | `SIZE` in `TYPE I` (RFC 3659 4) | the handle's size at open; answering reads at or past it locally; detecting a file that shrank; completeness of a transfer whose 226 was lost |
  | the `size` fact of `MLST`/`MLSD`, the size column of `LIST` | the `size` in `info`/`ls` dicts (as in the reference); **nothing else** |

- `open_read` therefore sends **`MLST` (the `info`) and `SIZE` (the
  size)**: 2 commands, one more than the first plan, on every open. The
  handle's size and `info().size` are the `SIZE` value. On a `LIST`-only
  server it is the parent listing plus `SIZE`. `ReadOptions::known` is
  **not used**.
- Reads at or past the `SIZE` taken at open return empty and send
  nothing (testkit `checks/data.rs:318-321`). `REST` is never sent beyond
  it. A stream that ends with 226 before it, or a refused `REST`/`RETR`,
  means the file changed: `PreconditionFailed` ("file is shorter than
  when it was opened").
- **Server without `SIZE`** (not in FEAT, or refused): the listed size is
  provisional. The first read at or past it sends one real `REST`+`RETR`
  there: no bytes (or a refusal) confirms the size for the handle; bytes
  mean the listing was wrong and the read fails with `PreconditionFailed`
  naming both numbers, rather than returning empty for bytes that exist.
  A stream that ends with 226 before the provisional size fails the same
  way, with a message that says the server's listing was imprecise and
  the transfer itself completed (it is not reported as a truncated
  transfer and not retried). `cat_file(Full)` and `get_file` do not
  depend on any size and work regardless.
- No size at all (no `SIZE`, no MLST, a listing without a usable size):
  `open_read` fails with `Unsupported`; whole-file reads still work.
- `pinned_reads = false`: there is no version token; a file replaced
  during a read can yield mixed bytes, as with the reference.
- **Later option: `current_size() = Some`.** It would let reads follow a
  growing file and make `known` legal (an open with 0 commands). Its real
  costs: the engine asks `current_size` whenever a read reaches the known
  end (`reader/mod.rs:592, 705`) and core on every short chunk
  (`fs.rs:852`), one more `SIZE` per read-to-end; `SIZE` is optional in
  RFC 3659; reads past EOF could no longer be answered locally and
  servers differ on `REST` beyond EOF. Deferred.

**`REST` that does not work** (`ftp.py:359-360` says the reference fails on such servers).
Offset 0 never needs it. For other offsets: a 5xx to `REST` makes the
stream start at 0 and discard up to `off` when `off` is at most 16 MiB,
else `Unsupported`; the pool remembers. A server that answers 350 and
then sends from 0 is detected whenever a stream reaches EOF (byte count
against the size at open) and, where the 150 reply carries `(N bytes)`,
at the start (**to verify** what N means after `REST` on each server);
the pool then switches to discard mode. A bounded read from such a server
that is never continued to EOF cannot be detected by any client; the docs
say so.

**`read_range`** (overridden): `MLST`, `SIZE`, `EPSV`, [`REST`], `RETR`; `info`
from the `MLST`.

**Changed by step 4 (2026-12-19).** Where this differs from the text
above, this holds.

- **No probe streams.** Bytes sent in vain after one read of a new
  connection, in KiB, sender's buffer fixed at 8 KiB, 5 runs each on
  loopback (Linux 7.0 in Docker, macOS 27):

  | Read | Linux, default | Linux, `SO_RCVBUF` 64 KiB | macOS, default | macOS, 64 KiB |
  |---|---|---|---|---|
  | 4 KiB | 124 | 124 | 380–444 | 316–380 |
  | 64 KiB | 128 | 128 | 576 | 512 |
  | 1 MiB | 192–704 | 64–128 | 384 | 320 |

  (The macOS numbers include its sender's buffer, which ignored the 8 KiB.)
  A new connection starts with a small window by itself, so for the small
  reads the probe was meant for it saves nothing on Linux and one buffer of
  64 KiB on macOS. For that it would have cost a second download per
  sequential reader and a window of 64 KiB per round trip. Windows was not
  measured.
- **One skip bound, 2 MiB** (two parts of the reader's four), also between
  waiting reads and while a stream is being set up: with it the parts of a
  read find one stream in any order of arrival. 16 MiB where `REST` does not
  work. Chosen by this argument and not yet measured on a slow link.
- **`read_ranges` is not overridden.** The default issues the ranges as
  concurrent reads, which share a stream; the gaps are discarded and take
  no memory.
- **Opening a new stream ends the parked ones of the handle.** Their
  connections are then ready sooner; random reads take turns on two.
- **`REST` is tested when it is not promised.** A server whose `FEAT` does
  not list `REST STREAM` gets one download from the end of a file before
  its `REST` is trusted: bytes there mean that it is ignored. This replaces
  the detection at the end of the file, which came after wrong bytes had
  been returned. A server that lists it and ignores it is not detected.
- **Server without `SIZE`**: the listed size is confirmed at `open_read`
  (one download from there) and not at the first read past it, because the
  reader above would never make that read. An imprecise listing therefore
  fails the open with `PreconditionFailed`. A listing without a usable size
  counts as size 0 and ends the same way.
- **`cat_file` with a range** sends `SIZE` without `MLST`. `cat_file` of a
  whole file that breaks off is read again from the start (it has no size
  to check a continuation against); reads of an open file go on from the
  last byte.
- **The `(N bytes)` of the 150** (changed 2026-12-26, since `get_file`
  no longer asks for a size): fewer bytes than N after a 226 are looked
  into with `SIZE`; unless that equals the count, the file is read again.
  So is a whole download over TLS whose data ended without `close_notify`,
  where the 150 gave no size. The other downloads ask nothing.
  More than N is accepted (a file that grew).

### 6.3 Round trips per operation (warm pool, plain FTP, defaults)

One command per round trip; the data connect overlaps the next command.
TLS adds one resumed handshake per data connection; under 1.2 its hello
goes out with the command (2026-12-26), under 1.3 after the 150, so that a
refused command uses up no ticket. `TYPE` is sent only when the next
command needs another one (2026-12-26), so the `TYPE` in the table below
is paid where listings and files alternate, not by every listing.

| Operation | Commands | Round trips to first byte / to done |
|---|---|---|
| `info` on an MLST server | `MLST` | 1 |
| `open_read` on an MLST server | `MLST`, `SIZE` | 2 |
| `info` on a `LIST`-only server | [`TYPE A`], `EPSV`, `LIST <parent>` | 2 (3) and a data connection |
| `open_read` on a `LIST`-only server | the same and `SIZE` | 5 and a data connection |
| `cat_file` whole | `EPSV`, `RETR` | 2 |
| `open().read()` of any size | `MLST`, `SIZE`, `EPSV`, `RETR` | 4 |
| `read_range` small at offset 0 | `MLST`, `SIZE`, `EPSV`, `RETR` | 4 |
| `read_at`, adjacent to a stream | none | 0 |
| `read_at`, random | `EPSV`, `REST`, `RETR` | 3 (the previous stream's `ABOR` is sent in the background) |
| `ls` (MLSD) | `EPSV`, `MLSD` | 2 |
| `ls` (`LIST`) | [`TYPE A`], `EPSV`, `LIST` (+1 probe when empty) | 2 (3) |
| `get_file` | `EPSV`, `RETR` | 2 |
| `find` | one listing per directory; `info` of the root only when its listing does not prove it is a directory | |
| `pipe_file` small | `EPSV`, `STOR` | 2 + the 226 |
| same, `atomic_writes` | + `RNFR`, `RNTO` | 4 + 226 |
| append | `EPSV`, `APPE` (in `close()`) | 2 + 226 |
| `CreateNew` | `MLST` (550), `EPSV`, `STOR` | 3 + 226 |
| `rm_file`, `rmdir`, `mkdir` (parents exist) | 1 | 1 |
| `mv_file` | `RNFR`, `RNTO` | 2 |
| Cold connection, plain | TCP, greeting, `USER`, `PASS`, `FEAT`, `TYPE I` (+ `OPTS MLST` where needed) | 5 |
| Cold connection, explicit TLS | + `AUTH TLS`, handshake, `PBSZ 0`, `PROT P` | 9 with TLS 1.2 (two round trips), 8 with 1.3 |

For comparison the reference pays, per buffered block: `PASV`, connect,
`REST`, `RETR`, `ABOR` and a reply drain, in sequence on its only
connection.

### 6.4 Warm data connections

A stream-mode data connection cannot be reused. What stays warm: control
connections (logged in, `TYPE I`, TLS session cached, idle `NOOP`) and
parked read streams. Pre-arming is deferred (section 2).

### 6.5 Listings and metadata

- `MLSD` when FEAT has an `MLST` line that offers `type` (RFC 3659 7.8,
  confirmed by its rows), else `LIST`. A 500/502 to `MLSD` despite FEAT
  switches the pool to `LIST`.
- **`OPTS MLST`.** Only facts marked with an asterisk in the feature line
  arrive without it (7.8). When the line offers `type`, `size` or
  `modify` but one of them lacks the asterisk, the connection sends
  `OPTS MLST` with the default facts and the missing ones once, after login. When all
  three have it, nothing is sent and the dicts are the server's default,
  as with the reference. A refusal of `OPTS` falls back to `LIST`.
- An MLSD line is bounded at 1 MiB (a `deviation` of 7.2, which sets no
  maximum; the bound is far above any path a server can hold and keeps a
  hostile server from exhausting memory); an entry with an empty name is
  skipped and counted; several entries for one name are all returned.
  RFC 3659 2.2 refers to RFC 2640 for UTF-8 names: that document is not
  registered and none of its commands (`LANG`, `OPTS UTF8`) is sent;
  names are the bytes of `encoding`, which for UTF-8 is what it asks.
- `LIST <dir>` with no flags, in **`TYPE A`**: RFC 959 says the listing
  goes over the data connection in type ASCII or EBCDIC (`rfc959.txt`
  line 1819) and ftplib sends `TYPE A` before every listing
  (`ftplib.py:458`; `TYPE I` before transfers at `ftplib.py:435, 494`). `TYPE I` is restored before the next
  command that needs it (`RETR`, `STOR`, `APPE`, `SIZE`), not after each
  listing (changed 2026-12-26). MLSD is exempt (RFC 3659 7).
- **`info`**: `MLST path` where the server has it (for a symbolic link see
  section 3, item 19). On `LIST`-only servers
  `info` **lists the parent and picks the entry**, as the reference does:
  only that yields the reference's keys (`modify`, `unix.owner`,
  `unix.group`, `unix.mode`), and `LIST <file>` is unsafe for names with
  glob characters such as the testkit's `parens (1) [2] {3}`
  (`checks/meta.rs:305`). Cost: 4 commands and a data connection, in the
  ledger. MLST facts equal the MLSD facts of the same entry on
  ProFTPD and the LAN server (live test).
- A 550 to a listing, or an empty `LIST`, is resolved with one probe
  (`MLST`, or `CWD`): a file gives `[info]`, nothing gives `NotFound`, a
  directory gives `[]`.
- **Measured in step 3** (vsftpd 3.0.5, ProFTPD 1.3.8c, the LAN server):
  - Names with `[`, `*`, `?` … may be taken for patterns: vsftpd answers
    `LIST x[1]` with success and no entry; the LAN server answers
    `MLSD x[1]` with the listing of `x1` and `MLST x[1]` with a 250 that
    has a 550 line inside. `CWD`, `SIZE`, `RETR`, `DELE`, `RMD`, `RNFR`
    are literal on all three. So such a directory is entered with `CWD`
    and listed without a name (one command more, only for such names), and
    an `MLST` entry with another name than the one asked for is replaced
    by the entry of the parent's listing.
  - ProFTPD reports a missing path to `LIST` only in the final reply, with
    a 450. vsftpd reports it not at all, nor a directory without access.
  - `LIST` leaves out names that start with a dot; `info` asks for those
    with `SIZE`, then `CWD`.
  - `LIST` of a file prints its name (vsftpd) or full path (ProFTPD), so a
    single line with the name of the path is checked with `CWD`.
  - Replies that end with the text of a Unix error (ProFTPD) are believed
    and save the probe; vsftpd never gives a reason.
- `MDTM` is not sent: `MLST`/`MLSD` give the time, and on a `LIST`-only
  server it would cost a command per file for something the reference does
  not have.
- `.` and `..` in a path are `InvalidInput` (RFC 3659 6.2.1 gives them no
  meaning; the parent computed here could differ from the server's).
- `ls_pages` yields entries as the data connection delivers them.
- **Symlinks and other types.** The Python dict's `type` must be what
  the reference gives: on `LIST` a symlink is `file`, named by the part
  before ` -> ` (`ftp.py:424-426, 437-440`); on MLSD any type other than
  `file` and `dir` keeps the server's string (`OS.unix=symlink` …) with
  size 0 (`ftp.py:165-170`). `fsfast_core::FileType` has `File`,
  `Directory`, `Symlink`, `Other`, whose fsspec strings are `link` and
  `other`, so: `LIST` symlinks are `FileType::File`; MLSD entries of
  other types are `FileType::Other` and the Python class emits the raw
  `type` fact from `extra` instead of `other`. `find` does not descend
  into either, as the reference does not.
- `mkdir(path, create_parents)`: `MKD path` first (1 command when the
  parent exists). On failure with `create_parents`: `MKD` the parent, its
  parent and so on until one succeeds (existing ancestors are never
  touched), then back down to the leaf: `2k + 1` commands for `k` missing
  parents. If the walk reaches the root without success, one probe
  classifies the error. Without `create_parents` a refusal is
  classified by one probe (`AlreadyExists`, `NotFound` for a missing
  parent, `PermissionDenied`), **whatever 5yz the server chose** (RFC
  959's own appendix example answers 521). A probe by `CWD` counts any
  2yz as success (the appendix answers 200, the tables 250).
- `rmdir`: `RMD`; a refusal is classified on the error path by `MLST`/`CWD`
  and, for an existing directory, one listing (`DirectoryNotEmpty` or
  `PermissionDenied`).
- `find` is the core BFS over `ls`. `rm_files`, `find_pages`, `sign`
  (`Unsupported`) and `invalidate_cache` (no cache in Rust) keep the core
  defaults.
- **No listings cache.** The reference keeps every listing in `dircache`
  until it is invalidated (`ftp.py:150, 171, 179`), so its second `info`
  or `ls` in a directory costs nothing. `python/fsfast/_base.py` has no
  `dircache` (it only accepts and drops `use_listings_cache`,
  `listings_expiry_time`, `max_paths`, lines 59-69), and this crate adds
  none in this phase: results are always current, and a loop of `info`
  calls costs one `MLST` each, or **a parent listing each on a
  `LIST`-only server**. That last case can lose to the reference in a
  benchmark; it was measured in step 9 and lost, hence the next item.
- **Kept parent listings on `LIST`-only servers** (moved here from the
  deferred list on 2026-12-26, by the owner, after step 9 measured `info`
  there at 0.01x of the reference). `info` keeps the parent's listing it
  has read and answers from it for `info_expiry_time` seconds, 1 by default:
  the name and the rules of the object-store classes. 0 turns it off, and so
  does `use_listings_cache=False` unless the option is given.
  - The time counts from the start of the listing, so an answer is never
    older than that. A size or a deletion by somebody else may go unnoticed
    for that long.
  - A name that is not in a kept listing is asked for again: a new file is
    seen at once.
  - Every command of this filesystem that changes something, and every piece
    of a file it sends, ends the use of all kept listings, and of those that
    were under way.
  - Only `info` uses them. What decides over a write (`CreateNew`, `mv`, why
    something was refused) and `ls` ask the server. Opening a file takes the
    entry only together with an answer to `SIZE`.
  - Calls that need the same listing at the same time wait for one.
  - At most 10 000 entries are kept; in a larger directory `info` stops at
    the page with the file, as without the cache.
  - Servers with `MLST` are not affected: always current.
  - Considered instead: the reference's `dircache` (never expires: a program
    that polls for a change hangs) and `STAT path` (RFC 959, 4.1.3, a listing
    on the control connection, but one per call and optional).
  - Tests: `tests/known.rs`, each rule on the fake server; ledger rows
    `ftp.info.list_server.1000_files.*`.
- `FileInfo.mtime` from the `modify` fact (UTC); unset on `LIST`.

### 6.5a Passive mode

`EPSV` first. Fall back to `PASV` (IPv4 peers only), once, and remember
it for the pool (a `deviation` of RFC 2428 section 4, "EPSV MUST be
  used"; evidence to come from the LAN server if its FEAT lacks `EPSV`,
  else from vsftpd with `cmds_denied=EPSV`, **to verify** which), when
  `EPSV` is answered 500/501/502/522 **or when the
data connect to the announced port is refused or times out** (a middlebox
that rewrites only `PASV`). The address in a `PASV` reply is never used
(also when it is `0.0.0.0`); the control connection's peer address is.
An IPv6 peer whose server refuses `EPSV` is an error saying so.

### 6.6 Writes

- **Overwrite and create**: one `STOR`; `write()` goes to the data socket
  with backpressure; `close()` shuts the data connection down and waits
  for the 226. The write handle holds its control connection from
  `open_write` to `close`/`abort` (6.10).
- Default: **direct `STOR` to the target**, like the reference.
  `atomic_writes=True` stores to `<dir>/.<name>.<random>.fsfast-tmp` and
  renames (two more commands; on a server that does not replace on `RNTO`
  the rename is the non-atomic fallback below).
- **Abort**: close the data connection, read the owed reply, `DELE` the
  target or temp file. For a new path nothing remains, which is what the
  testkit requires of a hierarchical backend (`write.rs:258-276`). For a
  direct overwrite the old content is already gone; documented.
- **`WriteMode::CreateNew`**: FTP has no create-if-absent.
  `conditional_create = false`; the handle checks (`MLST`/`SIZE`), fails
  with `AlreadyExists`, else stores. Not atomic; documented.
- **`WriteMode::Append`**: the appended data is **spooled** (memory up to
  8 MiB from the engine's budget, then a local temp file) and sent as one
  `APPE` in `close()`. `abort()` discards the spool and sends nothing, so
  the earlier content is intact, as the testkit requires when `append` is
  true (`write.rs:296-310`). Streaming `APPE` cannot meet that: FTP has
  no truncate. Costs, stated: local disk equal to the append's size,
  nothing visible on the server before `close()`, and an `APPE` that
  fails midway leaves a partial append. Judged acceptable (large appends
  over FTP are rare, and the reference uploads per block anyway), so
  `append = true`.
- **Lost 226**. The outcome is unknown; the `SIZE` check is a
  **heuristic**, not proof (the old file may have had the same length,
  the server may store under a hidden name, the first server process may
  still be flushing). It is used only where the name is known to be new
  (`CreateNew`, the `atomic_writes` temp name) and `SIZE` exists; then
  `SIZE == bytes sent` is accepted. In every other case (overwrite of an
  existing path, `APPE`, no size command) the write fails with an error
  that says the outcome is unknown.
- **`mv_file`**: `RNFR`, `RNTO`. If `RNTO` is refused and a probe shows
  the target exists: rename the target to `.<name>.<random>.fsfast-tmp`,
  rename the source, `DELE` the old target; if the second rename fails, the
  target is renamed back. (Changed in step 3: the first version deleted the
  target before the second attempt. The refusal may have another reason,
  and then the target would have been lost.) The testkit moves a
  file onto an existing one (`mutate.rs:169-177`). Because of this
  fallback `atomic_rename = false`.
- **`cp_file`** is overridden: with two connections available, one `RETR`
  feeds one `STOR`; with a pool of one (or a refused second login) the
  source is spooled like an append and then stored. The core
  `copy_via_stream` would open the writer and then wait for a read
  connection forever on a pool of one.
- `touch` on a missing file is an empty `STOR`; on an existing file
  without truncation `Unsupported` (core default).
- `random_write = false`.

### 6.7 Timeouts and keepalive

- `timeout` (30 s) bounds: connect, the greeting, each control reply, a
  data connection without progress, the final reply after data EOF, and
  the wait for a pooled connection.
- Idle pooled connections get a `NOOP` every `keepalive_interval`
  (default 30 s). A connection the server closed is replaced and an
  idempotent command retried once through `fsfast_engine::retry`.
- During a transfer the control connection has **TCP keepalive**; no
  commands are sent on it (see "deferred").

### 6.8 Error mapping

The reply code is attached as `Detail::Code("550")` (`error.rs:293`
prints it); **no change to `fsfast-core`**. The reply text goes into the
message, the path is set when known.

| Reply | `ErrorKind` | Retry |
|---|---|---|
| 421 | `Io`, an ordinary 4yz (RFC 1123 4.1.2.11: not to be treated specially). The connection is discarded when the server actually closes it | yes |
| 425, 426 | `ConnectionFailed` | yes, reads resume at the delivered offset |
| 450 | `Io` | yes, bounded |
| 451 | `Io` | yes for reads, listings and metadata; no for a write |
| 452, 552 | `Io` with `Detail::Errno(ENOSPC)` (from `libc`/`rustix`) | no |
| 332 after login | `PermissionDenied` (the server wants an account for this command and none, or a refused one, was given) | no |
| 500, 501 | `Protocol`, or the feature fallback | no |
| 502, 504 | `Unsupported` | no |
| 503 | `Protocol` | no |
| 530, 532 | `PermissionDenied` | no |
| 521 (instead of the 1xx) | `PermissionDenied`: the server refuses the transfer under the current `PROT` setting (RFC 4217 10.2); as the answer to `MKD` it is an ordinary 5yz, classified by the probe | no |
| 522 (instead of the 1xx) | `ConnectionFailed`: TLS on the data connection failed (RFC 4217 10.2); the message names session reuse. As the answer to `EPSV` it is RFC 2428's "protocol not supported" and triggers the `PASV` fallback | no |
| 425 after `PROT P` | as 425, and the message names session reuse (ProFTPD's answer to a data connection that did not resume) | yes, once |
| 334 to `AUTH TLS`, 336 to `USER` | `Unsupported`, naming the mechanism the server asked for | no |
| 554 | `InvalidInput` (invalid `REST` parameter, RFC 1123 4.1.3.4); the connection is discarded | no |
| 555 | `Unsupported` (type or structure mismatch, RFC 1123 4.1.3.4) | no |
| 431, 533–537 | `PermissionDenied` / `Unsupported` by code | no |
| 550 | by operation, below | no |
| 551 | `Io` | no |
| 553 | `InvalidInput` | no |
| malformed reply | `Protocol` | no |
| TCP/TLS failures | `ConnectionFailed`, `Timeout` | yes |

Rules that hold for the whole table:

- Replies are classified **by first digit and known code, never by the
  per-command tables of RFC 959 5.4 alone**: servers send 550 to `LIST`
  and 450 to `RMD`, which those tables do not list. An unknown 4yz is
  `Io`, retryable; an unknown 5yz is `Io`, not retryable; any 2yz is
  success where one is expected (`CWD` answering 200).
- **4yz and retries** (RFC 959 4.2 encourages trying again): reads,
  listings and metadata commands are retried a bounded number of times
  through `fsfast_engine::retry`. A write is not: its data has been
  streamed and cannot be replayed, `APPE` is not idempotent, and 452 will
  not change by itself. The text encourages and does not require; this
  is `tested` for the idempotent half and noted for the rest.
- A refusal of `PASV` (after `EPSV`) or of `TYPE I` is `Unsupported` with
  the reply code: the backend cannot work without them.

550 is resolved (1) by known reply texts of common servers, then (2) by
**one probe on the error path only**: `DELE` → `NotFound`, `IsADirectory`
or `PermissionDenied`; `RMD` → `NotFound`, `NotADirectory`,
`DirectoryNotEmpty` or `PermissionDenied`; `MKD` → `AlreadyExists`,
`NotFound` or `PermissionDenied`; `RETR` → `NotFound`, `IsADirectory` or
`PermissionDenied`; `STOR` → `NotFound` (parent) or `PermissionDenied`.

### 6.9 TLS

- rustls with aws-lc-rs and `rustls-platform-verifier`; no second stack.
  (The step-1 spike ran rustls 0.23.49 with **ring**; the same runs are
  repeated with aws-lc-rs in step 7, **to verify**.)
- **Fixed order**: `AUTH TLS` → handshake → `PBSZ 0` → `PROT P` → `USER`
  [→ `PASS`] → `FEAT` (once; RFC 4217 section 6 does not ask for more,
  and RFC 2389 does not say the list changes after login). RFC 4217 10.3
  says a client must let the user override the timing of these commands:
  a planned **`deviation`** (evidence when tested: ftplib and curl use
  the same fixed order). Open to the owner's objection.
- `PBSZ 0` where RFC 2228 8.1 defines a decimal integer from 1: a
  `deviation` citing RFC 4217 section 9, which requires `PBSZ 0`.
- 232 to `USER` means logged in without `PASS` (RFC 4217 12.1,
  RFC 2228 4). 334 to `AUTH TLS` and 336 to `USER` ask for a security
  exchange this backend does not do: `Unsupported`, naming it.
- A certificate that fails verification aborts the rustls handshake, so
  there is no "negotiation failed, continue or not" choice as in RFC
  4217 10.3: the connection is dropped and the error says why.
- **Session resumption, as measured in step 1** (2026-12-18; 20 `STOR`
  then 20 `RETR` of 200 kB on one control connection, `EPSV`, one client
  configuration for control and data, servers in Docker):

  | Server | TLS 1.2 | TLS 1.3, upload drained | TLS 1.3, not drained |
  |---|---|---|---|
  | vsftpd 3.0.5, `require_ssl_reuse=YES` | 40/40, all resumed | 40/40, all resumed | fails on the third upload; vsftpd drops the control connection |
  | ProFTPD 1.3.8c, `mod_tls` 2.9.2, reuse required (its default) | 40/40, all resumed | **27/40**: `425 Unable to build data connection` on every third transfer | 3/40 |

  "Drained" means: after our `close_notify` on an upload, the data
  connection is read until the server closes it. Reading of the ProFTPD
  result: a full handshake yields two tickets and a resumed data
  connection yields none, so every third transfer has no ticket. rustls
  cannot hand one TLS 1.3 ticket out twice (`take_tls13_ticket` gives the
  value away; `Tls13ClientSessionValue` is not `Clone` and has no public
  constructor, rustls-0.23.49 `src/msgs/persist.rs:75-111`), while a TLS
  1.2 session stays in the store and is `Clone`. So the remedy "reuse
  one ticket" does not exist.
- **Decision (go, by the third remedy; accepted by the owner on
  2026-12-18):**
  1. FTPS control connections offer **TLS 1.2 only** by default; data
     connections resume the control session, which stays in the store.
  2. `tls_max_version="1.3"` (an fsfast addition) offers 1.2 and 1.3.
     Known to work on vsftpd, known to fail on ProFTPD with session
     reuse required; the docs say so.
  3. If a server answers the 1.2 hello with a protocol-version alert,
     the connection is made again offering 1.3, once, and the pool
     remembers.
  4. **Uploads always drain** after `close_notify`, bounded by `timeout`
     (a server that never closes costs the timeout once and the pool then
     stops waiting on that server; **to verify** that none of the targets
     does this). This is what makes 1.3 work on vsftpd and it is harmless
     under 1.2.
- Each control connection keeps **its own** session store and its data
  connections use that one: with a shared store a data connection would
  offer the session of whichever control connection handshook last. The
  spike had one control connection; four at once is a test of step 7
  (5.2) on both servers.
- A data connection that is not protected after `PROT P` is never used.
  521 or 522 instead of the 1xx are errors (6.8).
- `close_notify` on a download is not required for completeness (**to
  verify** per server); completeness is the final reply plus the byte
  count where `SIZE` is known.
- Passwords are zeroized; `PASS` is redacted in `tracing`.

### 6.10 Pool

- Starts with one connection and grows in the background up to
  `connections` (default 4) when an operation finds none free. When a
  **new** connection is refused at the greeting or at login (any 4yz or
  5yz, or a close) while the pool already has a working connection, the
  ceiling becomes the current count for a back-off period. The rule does
  not look at the code, so 421 is not treated specially (RFC 1123
  4.1.2.11); it is `spec: none` behaviour with server evidence (vsftpd
  `max_per_ip`, which answers the greeting with a 421: live test). The
  first connection's refusal is simply the error.
- **Who holds a connection**: a command in flight; a stream with waiters;
  a write handle from `open_write` to `close`/`abort`. A **parked stream
  does not hold**: any caller that finds no free connection evicts the
  least recently used parked stream (close its data socket, read the owed
  reply, no command) before it waits.
- **The wait is bounded** by `timeout`. When it runs out the caller gets
  an error (kind `Timeout`) that names the pool, its ceiling and what
  holds the connections ("all 1 connections of the FTP pool for host:21
  are held by open write handles"). So N open writers need N connections,
  and the docs say it.
- All paths are absolute; a pooled connection remembers its `TYPE`.

## 7. Resource-ledger rows

Every row is measured with **default options** against the fake, counted
at the fake. **Window**: from the call to the return of the operation
named, plus the close of any handle it opened, on a pool that already has
one logged-in connection; connection setup is its own row. "Commands" are
command lines received; "data connections" are accepts; "final replies"
are transfer-completion replies sent.

| Key | Value | Unit |
|---|---|---|
| `ftp.connect.plain.commands` | 4 (`USER PASS FEAT TYPE`) | commands |
| `ftp.connect.tls.commands` | 7 (`AUTH PBSZ PROT USER PASS FEAT TYPE`) | commands |
| `ftp.info.mlst.commands` | 1 | commands |
| `ftp.info.list_server.commands` | 4 (`TYPE EPSV LIST TYPE`) | commands |
| `ftp.info.list_server.data_connections` | 1 | connections |
| `ftp.info.evicts_parked_stream.commands` | 2 (`connections=1`: a partial read left a parked stream; the eviction sends `ABOR`) | commands |
| `ftp.open_read.commands` | 2 (`MLST SIZE`) | commands |
| `ftp.connect.plain.opts_mlst.commands` | 5 (`USER PASS FEAT TYPE OPTS`; a server whose `MLST` line lacks an asterisk on `type`) | commands |
| `ftp.cat_file.small.commands` | 2 | commands |
| `ftp.cat_file.small.data_connections` | 1 | connections |
| `ftp.read_range.small.commands` | 4 (`MLST SIZE EPSV RETR`) | commands |
| `ftp.reader.read_all_64mib.commands` | 4 (`MLST SIZE EPSV RETR`), through `FileReader` `open().read()` | commands |
| `ftp.reader.read_all_64mib.data_connections` | 1 | connections |
| `ftp.read_at.4k_in_a_row.downloads` | 1 (256 reads) | downloads |
| `ftp.read_at.first_part_then_close.commands` | 3 (`EPSV RETR ABOR`) | commands |
| `ftp.read_at.random.commands_per_read` | 4 (`EPSV REST RETR ABOR`) | commands |
| `ftp.read_at.random_4k.server_bytes_per_read` | 1 (bytes the fake wrote to the data socket for one 4 KiB read, in steps of 256 KiB rounded up, maximum of 100 reads) | 256 KiB steps |
| `ftp.ls.mlsd.commands` | 2 | commands |
| `ftp.ls.list.commands` | 4 | commands |
| `ftp.pipe_file.small.commands` | 2 | commands |
| `ftp.pipe_file.small.atomic.commands` | 4 | commands |
| `ftp.pipe_file.create_new.commands` | 3 (`MLST EPSV STOR`) | commands |
| `ftp.append.small.commands` | 2 (`EPSV APPE`) | commands |
| `ftp.mkdir.commands` | 1 | commands |
| `ftp.mkdir.three_missing_parents.commands` | 7 (leaf and two parents refused, then four `MKD`s down) | commands |
| `ftp.rm_file.commands` | 1 | commands |
| `ftp.mv_file.commands` | 2 | commands |
| `ftp.cp_file.small.connections1.commands` | 4 (`EPSV RETR EPSV STOR`) | commands |

Dropped in step 4: the final replies of an early end (always two, tested
for every kind of server), the bytes the client takes per byte delivered
(the fake cannot see it; the reads of 24 MiB in pieces bound what is sent),
and the allocations of `read_at_into` (the fake allocates in the same
process). The 64 KiB loop through `FileReader` is bounded and not gated: the
order in which its readahead tasks arrive is not fixed.

No row for a `SIZE` at end of file: with `current_size() = None` there is
none; the one `SIZE` in `ftp.reader.read_all_64mib.commands = 4` is the one
at open (6.2, "which size is trusted"). These three rows grew by one
command after approval; the reason is RFC 3659 7.5.7 and is recorded in
section 16, D2. A value
that turns out different in implementation changes this table first.

## 8. Alternatives considered

| Alternative | Verdict | Reason |
|---|---|---|
| Wrap `suppaftp` | rejected | One transfer per connection object; no reading into caller memory, no control over reply accounting on early close, parsers not ours to cite against the rows; session reuse with rustls reported as a limitation (**to verify**). It stays a benchmark competitor and a parser cross-check. |
| Wrap `async-ftp` / `ftp` | rejected | Thinner than suppaftp; maintenance state **to verify**. |
| libcurl through `curl-sys` | rejected | C dependency, own event loop and TLS; no handle-level ranged reads. The main benchmark competitor. |
| One control connection, like the reference | rejected | No concurrency; a writer blocks every read. |
| A connection per handle | rejected | Login costs 5 to 8 round trips. |
| A fresh `REST`+`RETR` per `read_at` | rejected | 3 round trips and a connection per part: the reference's cost, and what the engine's part splitting would cause. |
| Hints with `max_concurrency = 1` instead of waiting reads | rejected | 6.2. |
| `NOOP` marker or `ABOR` as the first way to end a transfer | not first | 6.2: no reply order is guaranteed; awaiting the one owed reply needs no extra command. Both are measured as fallbacks. |
| Streaming `APPE` | rejected | Cannot leave the file untouched on abort (6.6). |
| `append = false` | rejected | Spooling satisfies the contract; losing `ab` would be a visible gap against the reference. |
| Always atomic writes | rejected as default | Differs from the reference; depends on `RNTO` replacing. |
| `OPTS MLST` always, for a fixed fact set | rejected | Changes the dicts relative to the reference. Sent only where the server would otherwise withhold `type`, `size` or `modify` (6.5). |
| TLS 1.3 by default on FTPS | rejected for now | Fails on ProFTPD with session reuse required (27/40, 6.9); rustls cannot reuse a ticket. |
| A second TLS stack (OpenSSL) for ticket reuse | rejected | A C dependency for one server's TLS 1.3 behaviour, when TLS 1.2 works on both. |
| `MLST` size as the handle's size | rejected | RFC 3659 7.5.7: approximate. Costs one `SIZE` per open instead (6.2). |
| `Detail::Ftp(u16)` in core | rejected | `Detail::Code` exists; no core change for one backend. |

## 9. Test services

The FTP servers run **in Docker**, from `scripts/ftp-services/`
(`Dockerfile`, `entrypoint.sh`, `vsftpd.conf`, `proftpd.conf`, `run.sh`),
on Linux and on macOS alike: Homebrew's vsftpd and proftpd are built
without TLS, and the native part of `scripts/test-services.sh` is
Linux-only (`useradd`, `chpasswd`). On Windows the coverage is the fake
server. `scripts/test-services.sh` does **not yet** start or report these
containers (step 0(d), open).

| Service | Purpose | As built |
|---|---|---|
| vsftpd 3.0.5 (Debian), plain + explicit TLS | `LIST`-only target (no MLSD/MLST), `require_ssl_reuse=YES`, `max_per_ip` | port 2121, pinned passive range. Run with **`docker run --init`**: as PID 1 Debian's vsftpd exited with a segfault (139) after the first TLS session ended. Debian's build has no `ssl_tlsv1_2`/`ssl_tlsv1_3` options, so the TLS version is chosen by the client |
| ProFTPD 1.3.8c with `mod_tls` 2.9.2 | MLSD target, second TLS implementation, session reuse required (its default, confirmed) | port 2122 |
| anonymous read-only area | anonymous login | on the vsftpd instance (to be added) |

Debian's vsftpd and proftpd packages conflict, so there is **one image
per server** (build argument `SERVER`). Each server has its own state
directory holding a small CA (`ca.crt`) and a server certificate signed
by it for `localhost`: rustls refuses a self-signed CA certificate used
as the end-entity certificate. Tests trust that `ca.crt` through
`tls_ca_file` and connect to the name `localhost`.

`env` is to export `FSFAST_TEST_FTP_HOST`, `_PORT`, `_USER`, `_PASSWORD`,
`FSFAST_TEST_FTP_MLSD_PORT`, and `FSFAST_TEST_FTP_TLS_CA` /
`FSFAST_TEST_FTP_MLSD_TLS_CA` (the two `ca.crt` paths); `status`, `start`,
`stop`, `diagnose` learn the containers; `start` stays idempotent.

The owner's LAN server (FTP and FTPS on port 21) is the second, real
target through `FSFAST_TEST_FTP_REAL_*`, set only in the owner's shell.
Which TLS versions it accepts and whether it requires session reuse is
unknown (**to verify**).

## 10. Benchmarks

Reference: fsspec `ftp` (ftplib). Competitors, same input, server and
machine:

| Competitor | Why |
|---|---|
| libcurl through `pycurl` | The strongest general FTP client callable from Python. |
| `curl` CLI | Native ceiling for single-stream transfers. |
| `lftp` (`pget -n`, `mirror --parallel`) | The strongest multi-connection client; ceiling for segmented and many-file transfers. |
| `aria2c -x/-s` | Second segmented ceiling. |
| OpenDAL `ftp` (Python `opendal`) | A baseline in `docs/PLAN.md` §8.3; Rust, on suppaftp. |
| `ftplib` directly | Separates ftplib's cost from fsspec's buffering. |
| `aioftp` | The async Python client. |

Workloads: `open().read()` and `cat_file` of a large file, random reads,
`get` of a large file, `get`/`put` of 1 000 small files, `ls` of a
10 000-entry directory, `info` of 1 000 files in one directory (MLSD and
`LIST` servers; the reference answers these from its `dircache`), `find` over a tree, deletes; plain and TLS.

Environments: loopback vsftpd/ProFTPD (CPU and command overhead only), a
`bench/netem` profile with 20 ms RTT (**the gate**, exit criterion 7),
and the LAN server (supporting evidence, since nobody else can reproduce
it). Results go to `docs/BENCHMARKS.md` with machine, profile, input and
runs. Expected losses, to be stated there with a note in `docs/PLAN.md`:
large single files against `lftp pget`/`aria2c` (segmented transfer is
deferred), and anything where pipelining would have saved round trips.

Many-small-file rates are bounded for every client by one data connection
per file.

## 11. Operating systems

- Sockets through tokio and `socket2`. TCP keepalive parameters differ
  (probe count is not settable on Windows): set what each system allows.
- `SO_RCVBUF` on probe streams: Linux doubles the value and macOS and
  Windows round differently; the over-read row is gated in 256 KiB steps
  for this reason, and the test reads the effective value back instead of
  assuming one.
- No urgent data: `ABOR` is sent in-band, without the Telnet IP/Synch "special action" of RFC 959 4.1.3: a `deviation` (evidence: ftplib does the same under TLS, `ftplib.py:777-784`; acceptance by vsftpd and ProFTPD is shown in step 2).
- Closing a data socket with unread bytes resets the connection on all
  three systems, but the error the next call reports differs; tests
  assert on `ErrorKind`, never an errno literal.
- IPv6 loopback is not on every CI runner: `::1` tests skip with a
  message when binding fails.
- Trust store through `rustls-platform-verifier`; the test CA is passed
  explicitly.
- The append spool's temp file goes through `tokio::fs` in the system
  temp directory and is removed on close, abort and drop (on Windows it
  must be closed before removal).
- The fake server runs everywhere; service-backed live tests are
  Linux-only and env-gated. The `os-tests` Windows leg in
  `.github/workflows/ci.yml` (lines 188-189) is `experimental: true`
  today, so a red Windows run does not fail CI: exit criterion 8 reads
  that leg's result itself.
- Ephemeral port ranges and `TIME_WAIT` differ: the many-small-files test
  caps its rate.

## 12. Order of work

Each step ends with `scripts/gate.sh fsfast-ftp` green.

| Step | Content |
|---|---|
| 0 status (2026-12-18) | (a) **done**: `scripts/normalise-rfc.py`, wired into `scripts/fetch-specs.sh`; it removes page headers and footers and adds no word (checked by a word-level diff); APPENDIX II is read under section 8 (4.1). (b) **done**: 763 rows (4.2). (c) **done** (section 3, section 14). (d) **partly**: the Docker images in `scripts/ftp-services/` exist; `scripts/test-services.sh` does not know them yet. (e) **done** with step 2. |
| 1 status | **done**, result: go with TLS 1.2 by default (6.9, section 16 A). |
| 2 status (2026-12-18) | **done**: `proto/`, `control.rs`, the fake server, live tests on vsftpd, ProFTPD and the LAN server; the early-close variant is `ABOR` and close (6.2). `OPTS MLST` names the facts sent by default as well as the missing ones, because the command replaces the selection (RFC 3659 7.9) and the `UNIX.*` facts would be lost otherwise. The data connect overlaps `REST`/`RETR`; when an `EPSV` port cannot be reached the control connection is lost and the retry uses `PASV`. Rows of step 2 that belong to options and `TYPE A` moved to step 3. |
| 3 status (2026-12-18) | **done**: `FtpFileSystem` with `info`, `ls`, `ls_pages`, `find`, `mkdir`, `rmdir`, `rm_file`, `mv_file`; options; a first pool (limit, bounded wait, dead connections replaced; growth limits and keepalive stay in step 6). The same test matrix runs on the fake with every combination of `MLSD`/`LIST`, codes with and without reasons, and three ways to list a missing path, and the same live test on vsftpd, ProFTPD and the LAN server. Findings: 6.5, "Measured". |
| 4 status (2026-12-19) | **done**: `src/read.rs` (streams with waiting reads, parking in the pool, `REST` fallbacks), `cat_file`, `open_read`. The same reads on 13 kinds of fake server, and on vsftpd, ProFTPD and the LAN server. What turned out different from 6.2 is listed there under "Changed by step 4". Not measured: the skip bound on a real or `netem` link (step 9). |
| 5 status (2026-12-25) | **done**: `src/write.rs` (`STOR`, spooled `APPE`, `CreateNew`, abort, `atomic_writes`, lost 226, `cp_file`), `tests/write.rs` against the fake, five ledger rows. Not run against a live server: none is installed where this was built. Decisions: section 16, H1 to H7. |
| 6 status (2026-12-25) | **done on the fake**: the pool shrinks and grows again, `NOOP`, timeouts for uploads, retries; `tests/pool.rs`; `tests/conformance.rs` with 1 and 4 connections. **Open**: the live runs (no vsftpd or ProFTPD at hand), and `special_names` on servers whose `LIST` hides dot names (section 16, H5). |
| 7 status (2026-12-25) | **done**: `src/tls.rs`, `tls_verify`, `ca_bundle`, `tls_max_version`, `tests/tls.rs` (fake server with TLS), RFC 2228 and 4217 rows. Live on vsftpd (TLS 1.2 and 1.3) and ProFTPD (1.2): conformance with 1 and 4 connections, the spike's 20+20 transfers; ProFTPD under 1.3 is the pinned known failure. Also the live runs open from step 6: they pass, with `special_names` left out on vsftpd (H5). |
| 8 status (2026-12-25) | **done**: `python/fsfast/_ftp.py`, the `ftp` feature and registry entry, `tests/fsspec_differential.rs`, `tests/python/test_{net,abstract,fsspec}_ftp.py` against vsftpd and ProFTPD. Differences found beyond section 3 are its items 15 to 19. The Python FTP tests need servers and are skipped without them (CI has none yet: step 9). |
| 9 status (2026-12-25) | **done but for CI**: four fuzz targets (`ftp_reply`, `ftp_mlsx`, `ftp_list`, `ftp_passive`), `tests/resources.rs`, `tests/live_limits.rs`, FTP servers in `ci-services.sh`, benchmark cells and netem ports, documentation. **Open**: 4 CPU-hours per target (criterion 9), the netem run (criterion 7), the CI runs (criterion 8). Section 16, H22 to H29. |
| 0 (**blocking**) | (a) Normalise the seven RFC texts and make RFC 959, 1123, 2228 sections findable (4.1), in a change of its own, with `RFC9110` and `MS-SMB2` shown unchanged. (b) Extract the rows of **all** sections listed in 4.2 into `spec-coverage/RFC*.tsv` (`planned` until their step). (c) Create `.venv` with fsspec (owner approval) and check section 3 against the installed release. (d) Test services. (e) Add the crate to the root `Cargo.toml`. **No protocol code before (a) and (b).** |
| 1 | TLS session-reuse spike (throwaway code): rustls against vsftpd and ProFTPD, TLS 1.2 and 1.3, 20 uploads then 20 downloads on one control connection. Go/no-go per 6.9. |
| 2 | Fake server; reply decoder and command encoder; control connection with reply accounting, login, FEAT; `EPSV`/`PASV`; the three early-close variants measured on the live servers and the default chosen. |
| 3 | Listings and metadata: MLSD/MLST, `LIST` in `TYPE A`, `info` both ways, `ls`, `ls_pages`, `mkdir`, `rmdir`, `rm_file`, `mv_file` with its fallback, error mapping. |
| 4 | Reads: data connections, `cat_file`, streams with waiters, parking, probe streams, `REST` fallbacks, `read_range`, `read_ranges`. Thresholds measured on the netem profile. Read rows of the ledger. |
| 5 | Writes: `STOR`, spooled `APPE`, `CreateNew`, abort, `atomic_writes`, lost-226 rules, `cp_file`. Write rows. |
| 6 | Pool rules, keepalive, timeouts, retries, connection limits; conformance on the fake and live, with 1 and 4 connections. |
| 7 | Explicit TLS: 1.2 by default, `tls_max_version`, the 1.3 fallback on a protocol-version alert, draining uploads, per-connection session stores (four control connections at once), verification options; the spike's runs repeated with aws-lc-rs. |
| 8 | Python class `python/fsfast/_ftp.py`, registry entry and `ftp` feature in `fsfast-py`, differential test, fsspec's abstract and `test_ftp.py` suites. |
| 9 | Fuzz targets and CI; benchmarks; `docs/BENCHMARKS.md`; options table and known differences. |

Files outside `crates/fsfast-ftp` this phase touches, each in a change
made for that purpose: root `Cargo.toml` (member), `spec-coverage/RFC*.tsv`
and `documents.tsv`, `specs/text/RFC*.txt` (normalised),
`scripts/fetch-specs.sh`, `scripts/test-services.sh`,
`docs/resource-ledger.tsv`, `crates/fsfast-py` (registry, feature),
`python/fsfast/_ftp.py` and `__init__.py`, `bench/`, `docs/BENCHMARKS.md`,
`docs/PLAN.md` (gap notes), `.github/workflows/ci.yml` (services, the
`os-tests` legs), `.github/workflows/fuzz.yml` (an `ftp` target group)
and the fuzz crate's targets. `fsfast-core` and `tools/spec-coverage` are
not changed (the latter only if 4.1 option (b) is chosen).

## 13. Exit criteria

| # | Criterion | Evidence |
|---|---|---|
| 1 | `scripts/gate.sh fsfast-ftp` is green; the crate has `[lints] workspace = true`. | gate output |
| 2 | **Changed after approval, confirmed by the owner on 2026-12-18.** `spec-coverage` reports no finding, and for the seven documents: **no row is `planned`**; every `not-applicable` row's note says whether it is a server-only requirement or an out-of-scope feature, naming the line of section 2 that puts it out of scope; every `deviation` row names its evidence (a server's observed behaviour, or the reference client's) and the test that pins what we do. (The earlier list of sections allowed to be non-`tested` did not survive the real rows: server-only sentences occur in most sections.) | tool output; counts per document and status; the `deviation` rows listed with evidence and test |
| 3 | The testkit suite passes, with exactly the skips the capability flags imply, against: the fake (the personalities of 5.3) with 1 and with 4 connections; vsftpd plain; vsftpd explicit TLS with `require_ssl_reuse=YES` **under TLS 1.2 and under TLS 1.3** (`tls_max_version="1.3"`); ProFTPD plain and with TLS session reuse required **under TLS 1.2**; the owner's LAN server over FTP and FTPS (default options). ProFTPD under TLS 1.3 is **not** part of this criterion: it is a pinned known failure (5.3), reported with the criterion. | test output per target and TLS version |
| 4 | The differential test passes against an MLSD server and a `LIST`-only server; the excluded differences are exactly those of section 3. | test output |
| 5 | fsspec's abstract suite and `test_ftp.py` pass against the fsfast class; every exclusion is listed with a reason. | pytest output |
| 6 | Every row of section 7 is in `docs/resource-ledger.tsv`, measured with default options and gated by a test that counts at the fake. In particular `ftp.reader.read_all_64mib.data_connections = 1` and `ftp.read_at.random_4k.server_bytes_per_read = 1`. | ledger, test names |
| 7 | On the 20 ms netem profile, for every workload of section 10: the **median of 10 runs** (after 2 discarded warm-up runs) of fsfast is at least **0.95 ×** the median of the best Python-callable competitor (fsspec ftp, ftplib, pycurl, aioftp, opendal). The ratio to `curl`, `lftp` and `aria2c` is reported per workload, and every ratio below 1.0 has its line in `docs/BENCHMARKS.md` and its note in `docs/PLAN.md`. The LAN run is reported next to it and gates nothing. | tables with machine, profile, input, runs, medians and spread |
| 8 | The unit and fake-server tiers pass on Linux, macOS and Windows in CI; for Windows the `os-tests` leg's own result is green, whatever its `experimental` flag. | CI run |
| 9 | Decoders (reply, MLSx line, `LIST` line, `EPSV`/`PASV`): property tests in the crate, and at least **4 CPU-hours per fuzz target** with no finding, run through `fuzz.yml`. (`docs/PLAN.md` §6.8 asks 24 h for "done"; that remains open after this phase and is said so in `docs/STATUS.md`.) | fuzz logs with CPU time |
| 10 | No socket left open after `close()`, a dropped read, a cancelled upload, a dropped handle with a parked stream. | `tests/resources.rs` |
| 11 | No protocol code was written before the rows of step 0 existed: the commit that adds `spec-coverage/RFC*.tsv` rows precedes the first commit under `crates/fsfast-ftp/src/`. | git log |

If criterion 3 fails for TLS session reuse (the step-1 spike is the early
warning) or criterion 7 fails, the phase stops and goes back to the owner.

**Owner decisions.** Decided at approval (2026-12-18): a certificate
verification failure is an error; pool ceiling 4; `atomic_writes` off;
installing the test servers and creating `.venv` approved.

Accepted by the owner on 2026-12-18, after step 0 and step 1 (section 16):

1. FTPS offers TLS 1.2 only by default, with
   `tls_max_version="1.3"` to opt in (6.9). The alternative, 1.3 by
   default, fails against ProFTPD with session reuse required.
2. The new wording of exit criterion 2, changed
   after approval.
3. The fixed order of `AUTH`/`PBSZ`/`PROT`/`USER`
   as a `deviation` of RFC 4217 10.3.
4. One more `SIZE` per `open_read` (three ledger
   rows grew by one command) and `OPTS MLST` where a server withholds
   `type`/`size`/`modify` (a scope change).

Decided in this revision without a ruling, open to objection: `EPSV`
before `PASV` on IPv4 (6.5a); `append = true` with spooling rather than
`append = false` (6.6); a lost 226 on an overwrite is an error, not a
`SIZE` guess (6.6); heading normalisation in the fetch script rather than
a change to `tools/spec-coverage` (4.1).

## 14. Items marked "to verify"

Reference implementation: **all resolved in step 0(c)** by reading
fsspec 2026.9.0 and CPython 3.13.15's `ftplib.py` in full (items 1–4
keep their numbers so that later items do not move):

1. Resolved. Every `ftp.py:`/`ftplib.py:` citation now refers to the
   installed files; the reviewer's numbers were for master and differed
   everywhere.
2. Resolved differently: `ssl_context` is **not** in 2026.9.0 at all; it
   exists only on master. Which release will carry it is no longer
   needed: fsfast rejects the name.
3. Resolved: `_base.py` has no `dircache` (6.5, "No listings cache") and
   places deferred writes in a hidden sibling unless the class overrides
   `_transaction_temp_path` (`_base.py:1318`), which the FTP class does.
4. Resolved: `FileType` is `File`, `Directory`, `Symlink`, `Other`
   (`crates/fsfast-core/src/info.rs:10-15`); mapping in 6.5.

Specifications:

5. The row estimates of 4.2 (keywords were counted, rows were not).
6. That the 83 and 53 column-1 heading candidates in RFC 3659 and
   RFC 4217 are all real headings.
7. RFC 1123 4.1.4.2 and what it implies for RFC 959's duplicate
   `3.1.1.5.2`.
8. Resolved: `EPSV ALL` is `not-applicable` (it would forbid the `PASV`
   fallback).
9. Resolved (step 2): 0xFF is not doubled. vsftpd 3.0.5 creates a name
   with two bytes when it is; a single one works there and on ProFTPD.

Servers and libraries (steps 1 and 2):

10. Resolved (step 1): rustls 0.23.49 cannot hand one TLS 1.3 ticket
    out twice (`src/msgs/persist.rs:75-111`); TLS 1.2 sessions stay in
    the store. Still open: `handshake_kind()` on the fake's server side;
    the spike's results with aws-lc-rs instead of ring.
11. Resolved (step 1): with uploads drained, vsftpd under 1.3 gets a
    ticket per transfer (40/40); ProFTPD under 1.3 issues none on a
    resumed data connection (27/40).
12. Resolved for vsftpd (`require_ssl_reuse=YES` set explicitly) and
    ProFTPD (reuse required by default, confirmed). FileZilla Server:
    still open, not a target of this phase.
13. Whether servers omit `close_notify` on data connections.
14. Resolved (step 2): the table in 6.2.
15. Resolved (step 2): vsftpd gives the size of the whole file, ProFTPD
    what remains; the LAN server gives none in the part of the reply
    looked at. So N proves an ignored `REST` on no server by itself.
16. Resolved (step 3): they do on ProFTPD and the LAN server (live test).
17. Resolved (step 3): vsftpd, ProFTPD and the LAN server replace it.
18. suppaftp's session-reuse limitation with rustls; the state of
    `async-ftp`.
19. Per-IP connection limits and idle timeouts of the target servers.
20. TLS option names in `fsfast-http-transport`.
21. Whether the engine's readahead window honours `max_concurrency`
    (not needed by the chosen design; recorded because it was the reason
    to reject the alternative).
22. Partly resolved (step 4): probe streams are not needed (6.2,
    "Changed by step 4"). The skip bound, the parking time of 1 s and the
    discard bound are still unmeasured on a slow link (step 9).

Added by step 0 and step 1 (section 16):

23. Whether per-control-connection session stores resume correctly with
    four control connections at once, on both servers.
24. Whether any target never closes an upload's data connection after
    our `close_notify` (the drain would then cost `timeout`).
25. The LAN server's TLS versions and session-reuse policy.
26. Resolved (step 2): the LAN server has `EPSV` although its FEAT does
    not list it, so FEAT is never used to decide. The evidence for the
    fallback is ftplib, which uses `PASV` on IPv4 throughout. vsftpd with
    `cmds_denied=EPSV` answers 550, so any 5yz but 530 leads to `PASV`.
27. Resolved (step 2): vsftpd, ProFTPD and the LAN server accept an
    in-band `ABOR` without urgent data.
28. `REST` beyond the end of the file (step 2): vsftpd sends an empty
    transfer and 226, ProFTPD refuses the transfer with 554.

Settled since the first draft: the `MLST` FEAT line covers MLSD (RFC 3659
7.8, read); `FEAT` need not be repeated after `AUTH` (RFC 4217 6, per the
reviewer); vsftpd has no MLSD (per the reviewer).

**Corrections from reading the installed reference (step 0(c))**:

| Was | Is (fsspec 2026.9.0 / CPython 3.13.15) | Changed in |
|---|---|---|
| `ssl_context` is a reference option | not a parameter; swallowed by `**kwargs` (`ftp.py:49-62, 99`) | 3 |
| a failed verification warns and reconnects unverified | no verification at all: `ssl._create_stdlib_context()` (`ftplib.py:714-715`); the warning exists only on master | 3, difference 1 |
| implicit TLS "appears to" leave data in clear | it does: `prot_p()` only for a boolean `tls` (`ftp.py:112-113`), data wrapped only when `_prot_p` (`ftplib.py:772`) | 3 |
| unknown options | accepted silently by the reference | 3, difference 11 |
| `ls(detail=False)` not described | bare entry names, not paths (`ftp.py:180-181`) | 3, difference 9 |
| `ab` assumed to append | `STOR` with `rest=0` first: restarts the file (`ftp.py:394-399`) | 3, difference 8 |
| `makedirs(exist_ok=True)` on a file not described | a no-op (`ftp.py:282-286`) | 3, difference 10 |
| a reconnect after a failed `ABOR` not described | `_connect()` without `prot_p()` (`ftp.py:389-390, 112-113`) | 3, difference 12 |
| `cat_file`: "delegates when `end` is set or `start` is negative" | only when `end` is set (`ftp.py:219-220`) | 3 |
| listings cache "comes from `_base.py`" | the reference caches in `dircache`; fsfast has none | 6.5, section 2 (deferred), step 9 workload |
| symlink type "to verify" | `file` on `LIST`, the raw fact on MLSD | 6.5 |
| a transfer command is answered by a 1xx or a final reply | ftplib also skips a 2xx that precedes the 1xx (`ftplib.py:360-368`) | 6.2, 5.1, 5.2 |
| line citations from master | replaced throughout | 2, 3, 5, 6 |

Confirmed unchanged: option names and defaults; anonymous strings
(`ftplib.py:397-411`); `PASV` on IPv4 with the reply's address ignored
(`ftplib.py:107, 324-334`); no `OPTS MLST`; `_mlsd2`'s `maxsplit=8` and
the ` -> ` cut; `TYPE A` before listings; no session reuse on data
connections; protocol name `ftp`.

## 15. Review findings

Checked against the cited source where it was in the tree: the testkit
checks (F1, F3, F5), the engine reader (F10), `error.rs:293` (F26),
`tools/spec-coverage/src/lib.rs` and the RFC files (F9, F29),
`ci.yml:188-189` and `test-services.sh` (F30). All held. Citations of
`ftp.py`, `ftplib.py`, vsftpd and ProFTPD sources could not be checked
at the time (not in the tree) and were taken as given; the `ftp.py` and
`ftplib.py` ones have since been replaced from the installed files
(section 14), so line numbers quoted in the table below are the
reviewer's, for master.
No finding was rejected; F22 and F29 were applied with a stated
limitation or extension.

| Id | Severity | Finding | Disposition |
|---|---|---|---|
| F1 | blocker | Aborting a streamed `APPE` cannot leave earlier content intact, which the testkit requires when `append` is true | changed: 6.6 (appends spooled, one `APPE` in `close()`), 5.2 "Append", ledger `ftp.append.small.commands`, section 3 difference 8. `append = false` considered and rejected (8) |
| F2 | blocker | A write handle holds its connection; `copy_via_stream` deadlocks on a pool of 1 | changed: 6.10 (who holds, bounded wait, error naming pool and ceiling), 6.6 (`cp_file` override), 5.2 "`connections=1`", ledger `ftp.cp_file.small.connections1.commands` |
| F3 | major | `current_size() = Some` contradicts the EOF test, costs a `SIZE` per read-to-end, `SIZE` is optional | changed: 6.2 "Size" (`None`, `known` not used, past-EOF reads answered locally, shrunk-file and no-size cases, the `Some` option recorded with its costs); the 0-command open row dropped |
| F4 | major | `info` on a `LIST` server must come from the parent listing; `LIST <file>` is unsafe | changed: 6.5, 6.3, ledger `ftp.info.list_server.*`, glob names in 5.2/5.3 |
| F5 | major | `mv_file` onto an existing file has no fallback | changed: 6.6 (`DELE` then `RNFR`/`RNTO`), `atomic_rename = false`, fake personality, 5.2 "Rename" |
| F6 | major | No case for `REST` refused or ignored | changed: 6.2 "`REST` that does not work", personalities in 5.1, tests in 5.2 |
| F7 | minor | `EPSV` fallback incomplete | changed: 6.5a, 5.2 `EPSV`/`PASV` |
| F8 | minor | No design for `mkdir` with parents, `rmdir` non-empty, `read_ranges`, symlinks; defaults unstated | changed: 6.5 (all four, and the methods that keep core defaults), 6.2 (`read_ranges`, 8 MiB gap), ledger `ftp.mkdir.*` |
| F9 | minor | `LIST` is transferred in type ASCII; ftplib sends `TYPE A` | changed: 6.5 (`TYPE A` before, `TYPE I` after: 4 commands), ledger `ftp.ls.list.commands = 4`, test "`LIST` type". Verified at `rfc959.txt` line 1819. No deviation claimed |
| F10 | blocker | The engine splits large reads into parts and keeps a readahead window; parked streams never get continued | changed: 6.2 rewritten around the reader's calls (waiting reads, start moved back for out-of-order siblings), 5.2 "Sequential through the engine", 5.4 first row, ledger `ftp.reader.*`. Verified at `reader/mod.rs:193-222, 297, 516-518` |
| F11 | major | Resync test models sequential servers only | changed: personalities in 5.1, "Early close" in 5.2 |
| F12 | minor | Missing test cases (lost 226 with `APPE` and same length; 4 connections used; parked stream on drop) | changed: 5.2 "Lost reply, upload", "Concurrent random reads", "Parked streams"; 5.3 resources |
| F13 | blocker | `NOOP` marker assumes a reply order no RFC gives | changed: 6.2 "Ending a transfer early" (count-based; await the one owed reply first; `ABOR` and `NOOP` as measured fallbacks), 8 |
| F14 | major | ftplib is `PASV`-first on IPv4 and already ignores the `PASV` address | changed: section 2 and section 3 (difference 4; the address rule moved to "not differences") |
| F15 | minor | The reference keeps names with spaces | changed: section 3 (`maxsplit=8`, ` -> `), the difference removed |
| F16 | minor | Empty listing for a missing path: reference returns `[]` | changed: section 3 difference 5 |
| F17 | holds | Option names, defaults, `tls` strings, anonymous strings confirmed | changed: section 3 cites the lines; `ssl_context` release stays in section 14 |
| F18 | holds | RFC 4217 does not require `FEAT` again; `PBSZ` before `PROT` | changed: `ftp.connect.tls.commands = 7`, 6.9, 4.2 |
| F19 | partly checked | Per-connection stores supported by vsftpd's check; uploads may exhaust TLS 1.3 tickets | changed: 6.9 item 2 and step 1 (20 uploads, then 20 downloads, one control connection), 5.2 TLS, 5.4 |
| F20 | major | `SIZE == bytes sent` is not proof | changed: 6.6 "Lost 226" (heuristic, only for names known to be new; error for overwrite, `APPE`, no `SIZE`). Stricter than the ruling for overwrites, by choice |
| F21 | unverified | The pipelining probe may not predict tolerance | changed: pipelining deferred (section 2) |
| F22 | major | Over-read of an early close unbounded and ungated | changed: 6.2 "Over-read" (probe streams with a 64 KiB receive buffer), ledger `ftp.read_at.random_4k.server_bytes_per_read`. Limitation: gated in 256 KiB steps, because the exact byte count at two kernels' buffers is not deterministic and the ledger gate is an equality |
| F23 | major | A parked stream holds a connection; `connections=1` pays an eviction | changed: 6.10 (parked streams do not hold; eviction sends no command), ledger `ftp.info.evicts_parked_stream.commands`, test |
| F24 | major | Rows gated a non-default configuration and had no window; rows missing | changed: section 7 (window stated, defaults only, rows for the reader, `LIST`-server `info`, `mkdir` with parents, `CreateNew`, stream close; no EOF `SIZE` by design) |
| F25 | minor | Segmented `get_file` costs cold logins and over-reads | changed: deferred (section 2), with that cost named |
| F26 | major | Cut pipelining, transfer keepalive, segmented `get_file`, extra encodings, DOS `LIST`, `MFMT`, `Detail::Ftp`, implicit TLS | changed: section 2 "Deferred", 6.8 (`Detail::Code`), section 3, owner decisions removed |
| F27 | minor | Use the size in the 150 reply as a completeness check | changed: 5.2 "Whole-file completeness", 6.2 |
| F28 | major | Exit criteria without statistic, fuzz time, allowed non-`tested` rows; TLS reuse on one server only | changed: criteria 2, 3, 6, 7, 9 |
| F29 | major | No rows; section numbers from memory; the tool cannot find RFC 959/1123/2228 sections | changed: section 4 rewritten from the files (4.1 per-file check of `heading()`, 4.2 real sections with counted keywords), step 0 blocking, criterion 11. Extended: page footers are in all seven files, not only RFC 959. Rows themselves still not written, as instructed |
| F30 | minor | `test-services.sh` is Linux-only; no `.venv`; `fuzz.yml` and the Windows leg not listed | changed: sections 9, 11, 12 (step 0c, touched files), criterion 8 |

## 16. Findings from step 0 and step 1

Rulings are the coordinator's unless marked "decided here".

| Id | Item | Disposition |
|---|---|---|
| A | Step-1 spike: rustls resumes on vsftpd and ProFTPD under TLS 1.2 (40/40 each); under 1.3 vsftpd needs drained uploads (40/40) and ProFTPD fails every third transfer (27/40); a TLS 1.3 ticket cannot be reused in rustls | go by the third remedy: TLS 1.2 offered by default, 1.3 by option and on a protocol-version alert, uploads always drain. Changed: 2, 3 (extension, difference 14), 5.1, 5.2 "TLS", 5.3, 6.3, 6.9 (rewritten with the measurements), 8, 9, 12, 13 (criterion 3, owner decision 5), 14 (10–12 resolved, 23–25 added). **Decided here:** the option is `tls_max_version` with values `"1.2"` (default) and `"1.3"`. **Owner decision pending** on the default |
| A' | Spike side findings: `--init` for vsftpd in a container, no TLS-version options in Debian's vsftpd, one image per server, CA plus server certificate, Docker on macOS | changed: 9 |
| B1 | RFC 4217 10.3: the user must be able to override the timing of `AUTH`/`PBSZ`/`PROT`/`USER` | fixed order kept; planned `deviation` (evidence: ftplib, curl). 6.9; open to the owner's objection (13, item 7) |
| B2 | RFC 4217 10.2: 521 and 522 before any 1xx | changed: 6.8, 6.2 (reply accounting), 5.1, 5.2 |
| B3 | 232 to `USER`; 334 to `AUTH TLS`; 336 to `USER` | changed: 6.9, 6.8, 5.1, 5.2 "Login" and "TLS" |
| B4 | RFC 4217 10.3 failed negotiation | changed: 6.9 (a failed verification aborts the handshake; the connection is dropped) |
| B5 | RFC 2428 4: "EPSV MUST be used" | `PASV` fallback is a `deviation`; `EPSV ALL` `not-applicable`. Changed: 6.5a, 4.2, 14 (8 resolved, 26 added) |
| B6 | RFC 2389 does not say the feature list changes after login | the single `FEAT` stands. 6.9, 5.2 "FEAT" |
| C1 | RFC 1123 4.1.2.11: recover from an over-long reply by ignoring excess lines | changed: 5.2 "Reply parser" (excess lines discarded, final line parsed; only a single over-long line is an error). **Decided here:** 64 lines kept, 64 KiB per control line |
| C2 | RFC 1123 4.1.2.11: do not treat 421 specially; the pool-ceiling rule | changed: 6.8 (421 is an ordinary 4yz), 6.10, 5.2 "Login" and "Pool". **Decided here:** the ceiling rule is kept but no longer looks at the code (any refusal of a new connection while another works), so the 421 row can be `tested` and the pool rule is `spec: none` with vsftpd `max_per_ip` as evidence |
| C3 | RFC 1123 4.1.2.5, 4.1.2.13, 4.1.3.1, 4.1.4.2 are `not-applicable`/`deviation` | changed: 4.2 (RFC 1123 table) |
| C4 | RFC 1123 4.1.3.4: 554 and 555 | changed: 6.8 |
| C5 | RFC 2228 8.1 vs `PBSZ 0` | `deviation` citing RFC 4217 9. 6.9 |
| D1 | RFC 3659 7.8: `MLST` in FEAT implies MLSD | confirmed; 6.5 |
| D2 | RFC 3659 7.5.7: the `size` fact is approximate | **decided here:** the handle's size comes from `SIZE` in `TYPE I`, not from `MLST`; the listed size is used only in `info`/`ls` dicts; without `SIZE` the listed size is provisional and confirmed by one real read at the end. Cost: one more command per `open_read`. Changed: 6.2 "Size" (table of sources), 6.3, 5.2 (ranged read, completeness, lost reply), 7 (`ftp.open_read.commands` 1→2, `ftp.read_range.small.commands` 3→4, `ftp.reader.read_all_64mib.commands` 3→4), 8 |
| D3 | RFC 3659 7.8: only asterisked facts arrive without `OPTS MLST` | **scope change**: `OPTS MLST` with the default facts and the missing ones once per control connection when needed; `LIST` when `type` is not offered. Changed: 2, 3 (difference 13), 4.2 (RFC 2389 4 and RFC 3659 7.9 become `planned`), 5.1, 5.2 "FEAT", 6.3, 6.5, 7 (new row `ftp.connect.plain.opts_mlst.commands`), 8 |
| D4 | RFC 3659 5.3: a restart point left behind | changed: 6.2 (connection discarded), 5.1, 5.2 "Ranged read"; no write path sends `REST` |
| D5 | RFC 3659 7.2: no maximum line length | `deviation`. **Decided here:** 1 MiB per MLSD line. 6.5, 5.2 |
| D6 | Cases to pin: RFC 2640 reference, several entries for one name, qualified paths in MLST and MLSD, an empty name | changed: 5.2 "MLSD/MLST parsing", 6.5 (RFC 2640 out of scope: none of its commands is sent) |
| E | Exit criterion 2's list does not survive the real rows; actual counts | criterion 2 replaced by a rule, **changed after approval, confirmed by the owner** (13). 4.2 carries the actual counts (763) |
| F | Step 0 status | recorded in 12 |
| G1 | APPENDIX II is not renamed; rows are `RFC959:8:2`–`8:10` | changed: 4.1 item 4, 4.2, 5.2 tags |
| G2 | `<number>` is 1–255; Figure 3's 227 has no parentheses | changed: 5.2 "`PASV`" (scan for six numbers, accept 0, no reliance on brackets; fewer than six or above 255 is `Protocol`) |
| G3 | Arguments are 7-bit ASCII | `deviation`; test `path_bytes_above_127_round_trip`. 5.2 "Paths" |
| G4 | 4yz: "encouraged to try again" | **decided here:** changed. 4yz is retried for reads, listings and metadata (now including 451); never for a write, because its data cannot be replayed, `APPE` is not idempotent and 452 does not heal. 6.8, 5.2 |
| G5 | 5.4 tables are incomplete against real servers | changed: 6.8 (classify by first digit and known code), 6.5 (`MKD` any 5yz then the probe; `CWD` any 2yz), 5.2 |
| G6 | `PASV` and `TYPE I` are not in the minimum implementation | changed: 6.8, 5.1, 5.2 (`Unsupported` with the code) |
| G7 | 332 to a command after login | **decided here:** `PermissionDenied`. 6.8, 5.1, 5.2 |
| G8 | `ABOR` "special action" | in-band `ABOR` stays; `deviation` (evidence: `ftplib.py:777-784`; vsftpd and ProFTPD in step 2). 11, 14 (27) |
| G9 | The `PASV` reply's host is ignored | `deviation`, evidence servers behind NAT. 5.2 "`PASV`" |
| G10 | RFC 959: 328 rows; 763 in all | changed: 4.2 |

## 17. Findings from steps 5 to 8

Decided here, conservatively; open to the owner's objection.

| Id | Item | Disposition |
|---|---|---|
| H1 | 6.6 is silent about a write handle that is dropped | Only the name beside the file (`atomic_writes`) is deleted. A background `DELE` of the file's own name could hit what a later write put there. Without `atomic_writes` the server keeps what arrived |
| H2 | 6.6 "abort: `DELE` the target" after a `close` that failed | The target is deleted only where the server is known not to have the file (refusal after the data, data that could not be sent). After a lost verdict it is left, and an `APPE` never deletes |
| H3 | A 2yz before the end of the data was marked, and a server that closes with data unread | Both fail the write. After its `shutdown` an upload reads the data connection to the end (6.9 planned this for TLS; it is done in clear too), so a reset shows. A connection that answered early is not used again |
| H4 | `CreateNew` | Two writers of one filesystem: the second gets `AlreadyExists` at once. On a `LIST`-only server `SIZE` is asked too, because a listing can leave the file out (one command more there; the ledger row is the `MLST` server's). With `atomic_writes` the look is repeated before `RNTO`. A file that another client creates between look and `STOR`/`RNTO` is still replaced |
| H5 | `LIST` without flags leaves out dot names on vsftpd | `ls` does not show them, as with the reference, and so `rm(recursive=True)` of such a directory fails at `RMD`. The testkit's `special_names` fails there; the fake tier leaves it out on `LIST` personalities and pins the failure. Criterion 3 is **not met** for vsftpd as written. **Owner decision:** `LIST -a`, a difference from the reference |
| H6 | vsftpd answers 553 where access is denied | Kept as `InvalidInput` (6.8's table), although the probe would say `PermissionDenied` |
| H7 | `cp_file` of a file onto itself | Does nothing; storing would truncate the source |
| H8 | 6.10 "a back-off period" and what a refusal is | 60 s. A refusal is a reply or a close after the TCP connection was made; a refused or timed out connect is not one |
| H9 | 6.7 counts on TCP keepalive during a transfer | Only `SO_KEEPALIVE` with the system's times (2 h on Linux), which does not outlast a NAT timeout. Setting them needs `socket2` as a dependency of the crate; **open** |
| H10 | 5.3 "the fake drops every control connection after N commands" | A connection is dropped at the first command after N that may be sent again (`EPSV`, `PASV`, `MLST`, `SIZE`, `CWD`, `NOOP`, `TYPE A`); one lost at any other costs that operation, rightly. N is at least what the longest operation takes on one connection (6) |
| H11 | `close()` of the filesystem | Ends the parked downloads, sends `QUIT` and waits for the 221 (2 s at most) |
| H12 | 3 planned `tls_ca_file` | `ca_bundle`, the name of the same option in `fsfast-http-transport` |
| H13 | 6.9 "the certificate rules of the HTTP transport" | The transport now exports its verifier (`certificate_verifier`); the FTP crate uses that one and has no rules of its own |
| H14 | 6.9 takes a data connection that ends without `close_notify` as ended | Kept. vsftpd and ProFTPD sent it on every download of the live tests; the 226 and the size checks still decide |
| H15 | 6.9: a 425 after `PROT P` is retried "once" | It is retried by the ordinary read policy, so reads on ProFTPD under TLS 1.3 succeed on a later attempt while writes fail. The error names `tls_max_version` |
| H16 | 9, outside dependencies | `rustls` and `tokio-rustls`, already in the tree, are new direct dependencies of the crate (`forgecheck.deps`) |
| H17 | 6.5 "`MLST` facts equal the `MLSD` facts of the same entry" | Not for a symbolic link on ProFTPD (section 3, item 19; pinned in `tests/fsspec_differential.rs`). Matching the reference means listing the parent for every `info`: a data connection each. Kept as `MLST`; **owner decision** |
| H18 | 6.5, `mkdir` with parents: `put` makes a tree's directories concurrently, and vsftpd's 550 does not say that a parent appeared meanwhile | After a refusal the chain of parents is made once more, top down. Costs commands only when `mkdir` with parents is going to fail anyway or lost such a race |
| H19 | 6.5: `ls(detail=False)` | The Python class sorts the names, as the reference does |
| H20 | `FileInfo.extra` is sorted | The keys of an `MLSD` entry's dict are not in the server's order (values are equal); a `LIST` entry's are in the reference's |
| H21 | 6.2 "ending a transfer early": the connection stays usable | On ProFTPD 1.3.8b over TLS, mod_tls now and then ends the session instead ("unexpected OpenSSL error, disconnecting"). The connection is discarded and the next operation logs in again; no error reaches the caller. The live test allows it for that server alone |
| H22 | Step 9: section 10 benchmarks and section 7 "default options" | No `sch_netem` or toxiproxy where this was built, so criterion 7 is run by `bench-competitors.yml`. On loopback `info` on a `LIST`-only server was about a tenth of ftplib's rate, as 6.5 expected; the owner then decided for the kept parent listings (6.5), and it is ahead of every competitor. The competitors get four connections like fsfast; what a client cannot do is an error in the report. The row tests run with default options (`evicts_parked_stream` and `cp_file.small.connections1` stay at one connection, as their rows say); with four, a call made right after a download may open a second connection while the first is being given back, so the `read_range` row is measured on a filesystem of its own |
| H23 | 9 (test servers), 5.4 | The differential test failed 5 runs in 20: a `LIST` of a full directory was answered with no line and `226`. The cause was docker's port proxy, not a server or a client: it connects to the server late, so a data connection that the server had refused to use (fsspec asks vsftpd for `MLSD` first) reached the next transfer on the same passive port, which sent its data there. Measured with ftplib: 8 of 12 366 listings after a refused transfer came back empty, all 8 on a repeated port; none of 16 962 without the proxy. The servers now use the host's network, bound to 127.0.0.1; none of 46 687 since. The netem runs go through toxiproxy, which connects late as well: an empty listing there is this, and a workload that checks its result reports it as an error. So could any port-forwarding proxy in front of a real server, to any client |
| H25 | 5.4, differential test | A second, rarer failure (2 runs in 24): ProFTPD answered `PASV` with `425 PASV: Address already in use`, with 20 passive ports and once in 60 runs with 200. fsspec does not try again, and its `isdir` takes the error for "no directory". The reference's script asks again on a 425 to `PASV` and on nothing else; fsfast's own retries cover it |
| H26 | 5.3, `tests/live_limits.rs` | Its tests asked `info` many times to keep connections busy, which one kept listing now answers. They use `ls` |
| H27 | 6.10, `src/pool.rs` | A connection in use during `close()` went back to the pool afterwards and stayed open; a handle dropped just before was enough. Found on macOS and Windows, where the test does not wait for the data connection first; the same on Linux. It now ends with its operation |
| H28 | 6.7, `src/control.rs` | On Windows one `send` takes a buffer of any size, so a write of 32 MiB to a server that reads nothing returned at once and without an error. Uploads hand over at most 1 MiB at a time |
| H29 | `tests/common/certs.rs` | Apple's verifier refuses server certificates issued from July 2019 on that are valid for more than 825 days. The test certificates start in 2000 |
| H24 | 5.3, `tests/live.rs` | The connection limit, the anonymous login, the lost idle session and the 10 000 entries are in `tests/live_limits.rs`, a binary of its own, because they take the server's connections and end its sessions. The idle sessions are ended by killing the server's processes: vsftpd's own timeout is five minutes. With all 16 connections taken the error is `Io` with the 421 in its text (6.8) |
| H30 | 13, criterion 7 (2026-12-26) | **Not met.** The CI run missed 0.95x in 20 of 48 cells. After the changes of 6.2, 6.3, 6.5 and 6.9, measured with an emulated delay (not netem): `ls`, `find` and small writes are level or ahead; `cat_file` and `get_file` too (0.98 to 1.04, with two changes in the Python binding); still short are `open().read()` on `LIST`-only servers, and `info` on `MLSD` servers (H17). ProFTPD's small writes over TLS could not be reproduced. `docs/BENCHMARKS.md`, "FTP at 20 ms RTT"; the phase goes back to the owner |
