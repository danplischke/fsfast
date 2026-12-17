# NFS (NFSv4.1, with 4.0 and 4.2): specifications

Retrieved 2026-12-17. Used by: planned `fsfast-nfs` crate, a user-space NFSv4.1 client (docs/PLAN.md §5, Tier 3). NFSv4.1 is the target; 4.0 is included for reference only, 4.2 for optional extensions.

| File | What it specifies | Source URL | License |
|---|---|---|---|
| rfc8881-nfsv4.1.txt | NFSv4.1 protocol (obsoletes RFC 5661): sessions, COMPOUND, operations, attributes, pNFS | https://www.rfc-editor.org/rfc/rfc8881.txt | IETF Trust (unmodified copy) |
| rfc5662-nfsv4.1-xdr.txt | NFSv4.1 XDR description (source of nfs4_1.x) | https://www.rfc-editor.org/rfc/rfc5662.txt | IETF Trust (unmodified copy) |
| nfs4_1.x | NFSv4.1 XDR extracted from RFC 5662 with the §2 method (`grep '^ *///' \| sed 's?^ */// ??' \| sed 's?^ *///$??'`); compiles with `rpcgen -h` | derived from https://www.rfc-editor.org/rfc/rfc5662.txt | IETF Trust (code component, Revised BSD, licence text inside the file) |
| rfc7862-nfsv4.2.txt | NFSv4.2 minor version: READ_PLUS, SEEK, COPY, CLONE, ALLOCATE/DEALLOCATE | https://www.rfc-editor.org/rfc/rfc7862.txt | IETF Trust (unmodified copy) |
| rfc7863-nfsv4.2-xdr.txt | NFSv4.2 XDR description (source of nfs4_2.x) | https://www.rfc-editor.org/rfc/rfc7863.txt | IETF Trust (unmodified copy) |
| nfs4_2.x | NFSv4.2 XDR extracted from RFC 7863 with its §2 method (`grep '^  *///' \| sed 's?^  */// ??' \| sed 's?^  *///$??'`); compiles with `rpcgen -h` | derived from https://www.rfc-editor.org/rfc/rfc7863.txt | IETF Trust (code component, Revised BSD) |
| rfc7530-nfsv4.0.txt | NFSv4.0 (reference only; not the target) | https://www.rfc-editor.org/rfc/rfc7530.txt | IETF Trust (unmodified copy) |
| rfc5531-onc-rpc.txt | ONC RPC v2: call/reply framing, record marking over TCP, AUTH_SYS | https://www.rfc-editor.org/rfc/rfc5531.txt | IETF Trust (unmodified copy) |
| rfc4506-xdr.txt | XDR encoding rules | https://www.rfc-editor.org/rfc/rfc4506.txt | IETF Trust (unmodified copy) |
| rfc2203-rpcsec-gss.txt | RPCSEC_GSS (Kerberos auth for RPC) | https://www.rfc-editor.org/rfc/rfc2203.txt | IETF Trust (unmodified copy) |
| rfc5403-rpcsec-gssv2.txt | RPCSEC_GSS version 2 (channel bindings; small, included) | https://www.rfc-editor.org/rfc/rfc5403.txt | IETF Trust (unmodified copy) |

## Not committed (fetch with scripts/fetch-specs.sh)
None: everything here is redistributable.

## Notes for implementers
- Connection setup for 4.1: EXCHANGE_ID (RFC 8881 §18.35), CREATE_SESSION (§18.36), then every COMPOUND (§16.2) starts with SEQUENCE (§18.46). Sessions (§2.10) give exactly-once semantics and slot-based concurrency: the slot table size is the natural in-flight limit for adaptive concurrency.
- Throughput: pipeline many READ (§18.22) / WRITE (§18.32) COMPOUNDs across session slots; respect the negotiated `ca_maxrequestsize`/`ca_maxresponsesize` and use UNSTABLE4 writes followed by COMMIT (§18.3). pNFS LAYOUTGET (§18.43) is a later optimisation.
- Listing and metadata: READDIR (§18.23) can return attributes inline (request size, type, mode, time_modify, change); map those to `FileInfo` and avoid per-entry GETATTR (§18.7). Attribute numbers and bitmaps are in RFC 8881 §5 and nfs4_1.x.
- Auth: AUTH_SYS (RFC 5531) works against most test servers; Kerberos needs RPCSEC_GSS (RFC 2203/5403) with krb5/krb5i/krb5p, discovered via SECINFO_NO_NAME (§18.45).
- NFSv4.2 extras worth using when the server supports them: SEEK and READ_PLUS for sparse files, CLONE/COPY for server-side copy (RFC 7862 §15).
- No fsspec implementation exists, so there is no reference Python implementation to match; path and `FileInfo.extra` conventions must be chosen (follow fsspec's `local`/`sftp` shapes). Real servers (Linux knfsd, Ganesha, NetApp) differ in supported attributes and 4.2 ops; probe with GETATTR of `supported_attrs`.
