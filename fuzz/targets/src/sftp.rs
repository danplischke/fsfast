//! SFTP and SSH targets (`fsfast-sftp`): the SFTP v3 packet codec and
//! stream splitter, ssh_config, known_hosts, and the URL helpers.

use arbitrary::{Result as AResult, Unstructured};
use bytes::{Bytes, BytesMut};

use fsfast_sftp::proto::wire::Cursor;
use fsfast_sftp::proto::{
    ExtRequest, FileAttributes, Frame, FrameAssembler, Limits, NameEntry, Payload, Reply, Request,
    Status, Statvfs, Version,
};
use fsfast_sftp::ssh::config::{self, Context, Tokens};
use fsfast_sftp::ssh::known_hosts::KnownHosts;

use crate::alloc::{Budget, check};

/// `decode(encode(r)) == r` for a decoded request.
fn request_reencode(id: u32, r: &Request) {
    let wire = Bytes::from(r.encode(id).to_vec());
    let (did, d) = Request::decode(wire.slice(4..))
        .unwrap_or_else(|e| panic!("re-decoding an encoded {r:?} failed: {e}"));
    assert_eq!(did, id);
    assert_eq!(&d, r, "request decode(encode(r)) != r");
}

fn reply_reencode(id: u32, r: &Reply) {
    let wire = r.encode(id);
    let mut a = FrameAssembler::default();
    a.push(wire);
    let f = a
        .next_frame()
        .unwrap_or_else(|e| panic!("re-framing an encoded {r:?} failed: {e}"))
        .expect("a complete frame");
    let Frame::Reply {
        ty,
        id: fid,
        body,
        data,
    } = f
    else {
        panic!("an encoded reply framed as VERSION");
    };
    assert_eq!(fid, id);
    let d = match data {
        Some(p) => Reply::Data(Payload::from_bytes(p.into_bytes())),
        None => Reply::decode(ty, body).unwrap_or_else(|e| panic!("re-decode {r:?}: {e}")),
    };
    assert_eq!(&d, r, "reply decode(encode(r)) != r");
}

/// `sftp_packet`: one packet body. Byte 0 is the packet type; the rest is
/// decoded as a reply body, a request, VERSION, attributes and the
/// `limits@openssh.com` / `statvfs@openssh.com` replies. Whatever decodes
/// must survive a re-encode.
pub fn sftp_packet(data: &[u8]) {
    check("sftp_packet", data.len(), Budget::DEFAULT, || {
        let Some((&ty, body)) = data.split_first() else {
            return 0;
        };
        let body = Bytes::copy_from_slice(body);
        if let Ok(r) = Reply::decode(ty, body.clone()) {
            let _ = r.type_name();
            reply_reencode(7, &r);
        }
        if let Ok((id, r)) = Request::decode(Bytes::copy_from_slice(data)) {
            let _ = r.packet_type();
            request_reencode(id, &r);
        }
        if let Ok(v) = Version::decode(Bytes::copy_from_slice(data)) {
            let _ = v.has("limits@openssh.com", "1");
            let enc = v.encode();
            // `encode` includes the length prefix.
            assert_eq!(
                Version::decode(enc.slice(4..)).unwrap(),
                v,
                "VERSION re-encode"
            );
        }
        let mut c = Cursor::new(body.clone());
        if let Ok(a) = FileAttributes::decode(&mut c) {
            let _ = (a.kind(), a.is_dir(), a.uid(), a.gid(), a.atime(), a.mtime());
            let mut b = BytesMut::new();
            a.encode(&mut b);
            assert_eq!(
                b.len(),
                a.encoded_len(),
                "encoded_len disagrees with encode"
            );
            let mut c2 = Cursor::new(b.freeze());
            assert_eq!(
                FileAttributes::decode(&mut c2).unwrap(),
                a,
                "attrs re-encode"
            );
            assert_eq!(c2.remaining(), 0);
        }
        if let Ok(l) = Limits::decode(body.clone()) {
            assert_eq!(Limits::decode(l.encode()).unwrap(), l, "limits re-encode");
        }
        if let Ok(s) = Statvfs::decode(body) {
            assert_eq!(Statvfs::decode(s.encode()).unwrap(), s, "statvfs re-encode");
        }
        0
    });
}

/// `sftp_frames`: a byte stream from the server, split into chunks whose
/// sizes come from the first bytes, through the frame assembler; every
/// frame is decoded. The assembler's frame limit is small (64 KiB) so
/// oversized length fields are exercised.
pub fn sftp_frames(data: &[u8]) {
    check("sftp_frames", data.len(), Budget::DEFAULT, || {
        if data.len() < 2 {
            return 0;
        }
        let (sizes, stream) = data.split_at(2);
        let mut a = FrameAssembler::new(64 << 10);
        let mut pos = 0;
        let mut i = 0;
        let mut frames = 0;
        'outer: while pos < stream.len() {
            let n = usize::from(sizes[i % 2]).max(1).min(stream.len() - pos);
            a.push(Bytes::copy_from_slice(&stream[pos..pos + n]));
            pos += n;
            i += 1;
            loop {
                match a.next_frame() {
                    Ok(Some(Frame::Reply {
                        ty, body, data: d, ..
                    })) => {
                        frames += 1;
                        assert!(frames <= stream.len() / 5 + 1, "more frames than possible");
                        if let Some(p) = d {
                            let _ = p.len();
                            let _ = p.into_bytes();
                        } else {
                            let _ = Reply::decode(ty, body);
                        }
                    }
                    Ok(Some(Frame::Version(v))) => {
                        frames += 1;
                        let _ = Version::decode(v);
                    }
                    Ok(None) => break,
                    Err(_) => break 'outer,
                }
            }
            // Never buffers more than was pushed.
            assert!(a.buffered() <= pos);
        }
        0
    });
}

fn bytes(u: &mut Unstructured<'_>, max: usize) -> AResult<Bytes> {
    let n = u.int_in_range(0..=max)?;
    Ok(Bytes::copy_from_slice(u.bytes(n.min(u.len()))?))
}

fn text(u: &mut Unstructured<'_>, max: usize) -> AResult<String> {
    let s: String = u.arbitrary()?;
    Ok(s.chars().take(max).collect())
}

fn attrs(u: &mut Unstructured<'_>) -> AResult<FileAttributes> {
    Ok(FileAttributes {
        size: u.arbitrary()?,
        uid_gid: u.arbitrary()?,
        permissions: u.arbitrary()?,
        times: u.arbitrary()?,
        extended: (0..u.int_in_range(0..=3)?)
            .map(|_| Ok((bytes(u, 12)?, bytes(u, 12)?)))
            .collect::<AResult<_>>()?,
    })
}

fn request(u: &mut Unstructured<'_>) -> AResult<Request> {
    let b = |u: &mut Unstructured<'_>| bytes(u, 60);
    Ok(match u.int_in_range(0..=17)? {
        0 => Request::Open {
            path: b(u)?,
            pflags: u.arbitrary()?,
            attrs: attrs(u)?,
        },
        1 => Request::Close { handle: b(u)? },
        2 => Request::Read {
            handle: b(u)?,
            offset: u.arbitrary()?,
            len: u.arbitrary()?,
        },
        3 => Request::Write {
            handle: b(u)?,
            offset: u.arbitrary()?,
            data: bytes(u, 2000)?,
        },
        4 => Request::Stat { path: b(u)? },
        5 => Request::Lstat { path: b(u)? },
        6 => Request::Setstat {
            path: b(u)?,
            attrs: attrs(u)?,
        },
        7 => Request::Fsetstat {
            handle: b(u)?,
            attrs: attrs(u)?,
        },
        8 => Request::Rename {
            old: b(u)?,
            new: b(u)?,
        },
        9 => Request::Symlink {
            link: b(u)?,
            target: b(u)?,
        },
        10 => Request::Opendir { path: b(u)? },
        11 => Request::Readdir { handle: b(u)? },
        12 => Request::Remove { path: b(u)? },
        13 => Request::Mkdir {
            path: b(u)?,
            attrs: attrs(u)?,
        },
        14 => Request::Realpath { path: b(u)? },
        15 => Request::Readlink { path: b(u)? },
        16 => Request::Rmdir { path: b(u)? },
        _ => Request::Extended(match u.int_in_range(0..=9)? {
            0 => ExtRequest::PosixRename {
                old: b(u)?,
                new: b(u)?,
            },
            1 => ExtRequest::Statvfs { path: b(u)? },
            2 => ExtRequest::Fstatvfs { handle: b(u)? },
            3 => ExtRequest::Hardlink {
                old: b(u)?,
                new: b(u)?,
            },
            4 => ExtRequest::Fsync { handle: b(u)? },
            5 => ExtRequest::Lsetstat {
                path: b(u)?,
                attrs: attrs(u)?,
            },
            6 => ExtRequest::Limits,
            7 => ExtRequest::ExpandPath { path: b(u)? },
            8 => ExtRequest::CopyData {
                read_handle: b(u)?,
                read_offset: u.arbitrary()?,
                length: u.arbitrary()?,
                write_handle: b(u)?,
                write_offset: u.arbitrary()?,
            },
            _ => ExtRequest::HomeDirectory { user: b(u)? },
        }),
    })
}

fn reply(u: &mut Unstructured<'_>) -> AResult<Reply> {
    Ok(match u.int_in_range(0..=5)? {
        0 => Reply::Status(Status {
            code: u.arbitrary()?,
            message: text(u, 40)?,
            lang: text(u, 8)?,
        }),
        1 => Reply::Handle(bytes(u, 64)?),
        2 => Reply::Data(Payload::from_bytes(bytes(u, 4000)?)),
        3 => Reply::Name(
            (0..u.int_in_range(0..=5)?)
                .map(|_| {
                    Ok(NameEntry {
                        filename: text(u, 40)?,
                        longname: text(u, 60)?,
                        attrs: attrs(u)?,
                    })
                })
                .collect::<AResult<_>>()?,
        ),
        4 => Reply::Attrs(attrs(u)?),
        _ => Reply::ExtendedReply(bytes(u, 64)?),
    })
}

/// `sftp_roundtrip`: structure-aware. Requests and replies built from the
/// input round-trip through encode, the frame assembler (fed in pieces)
/// and decode.
pub fn sftp_roundtrip(data: &[u8]) {
    check("sftp_roundtrip", data.len(), Budget::DEFAULT, || {
        let mut u = Unstructured::new(data);
        let mut replies = Vec::new();
        let mut wire = Vec::new();
        while !u.is_empty() {
            let Ok(is_req) = u.arbitrary::<bool>() else {
                break;
            };
            let Ok(id) = u.arbitrary::<u32>() else { break };
            if is_req {
                let Ok(r) = request(&mut u) else { break };
                request_reencode(id, &r);
            } else {
                let Ok(r) = reply(&mut u) else { break };
                wire.extend_from_slice(&r.encode(id));
                replies.push((id, r));
            }
        }
        // All replies as one stream, split at input-chosen points.
        let split = usize::from(data.first().copied().unwrap_or(1)).max(1);
        let mut a = FrameAssembler::default();
        let mut got = Vec::new();
        for c in wire.chunks(split) {
            a.push(Bytes::copy_from_slice(c));
            while let Some(f) = a.next_frame().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got.len(), replies.len(), "frame count");
        for (f, (id, r)) in got.into_iter().zip(replies) {
            let Frame::Reply {
                ty,
                id: fid,
                body,
                data,
            } = f
            else {
                panic!("unexpected VERSION frame");
            };
            assert_eq!(fid, id);
            let d = match data {
                Some(p) => Reply::Data(Payload::from_bytes(p.into_bytes())),
                None => Reply::decode(ty, body).unwrap(),
            };
            assert_eq!(d, r);
        }
        0
    });
}

/// Reference glob matcher for the differential oracle on
/// `wildcard_match`: a plain dynamic program over the two strings, with
/// the same case folding.
pub fn reference_glob(pattern: &str, s: &str, ci: bool) -> bool {
    let norm = |x: &str| -> Vec<char> {
        if ci {
            x.chars().flat_map(char::to_lowercase).collect()
        } else {
            x.chars().collect()
        }
    };
    let (p, t) = (norm(pattern), norm(s));
    // dp[j]: p[..i] matches t[..j].
    let mut dp = vec![false; t.len() + 1];
    dp[0] = true;
    for &pc in &p {
        let mut next = vec![false; t.len() + 1];
        if pc == '*' {
            let mut any = false;
            for j in 0..=t.len() {
                any |= dp[j];
                next[j] = any;
            }
        } else {
            for j in 1..=t.len() {
                next[j] = dp[j - 1] && (pc == '?' || pc == t[j - 1]);
            }
        }
        dp = next;
    }
    dp[t.len()]
}

/// Drop `Include` lines, which would read files named by the input.
fn without_includes(text: &str) -> String {
    text.lines()
        .filter(|l| !l.to_ascii_lowercase().contains("include"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `ssh_config`: line 1 is the host alias, the rest an ssh_config file
/// (`Include` lines removed). Resolution must not panic; the glob matcher
/// agrees with a reference implementation; token expansion of every
/// resolved path is total.
pub fn ssh_config(data: &[u8]) {
    check("ssh_config", data.len(), Budget::DEFAULT, || {
        let text = String::from_utf8_lossy(data);
        let (host, rest) = text.split_once('\n').unwrap_or((&text, ""));
        let cfg_text = without_includes(rest);
        let ctx = Context {
            home: Some("/home/u".into()),
            local_user: "me".into(),
            remote_user: None,
        };
        if let Ok(c) = config::resolve_str(host, &cfg_text, &ctx) {
            let t = Tokens {
                home: Some("/home/u"),
                host: c.hostname.as_deref().unwrap_or(host),
                alias: host,
                port: c.port.unwrap_or(22),
                remote_user: c.user.as_deref().unwrap_or("me"),
                local_user: "me",
            };
            for f in &c.identity_files {
                let _ = config::expand_tokens(f, &t);
            }
            if let Some(a) = &c.identity_agent {
                let _ = config::expand_tokens(a, &t);
            }
        }
        // Differential: the glob matcher against the reference, with the
        // first line as pattern and the second as subject.
        let mut lines = text.lines();
        if let (Some(p), Some(s)) = (lines.next(), lines.next()) {
            // Keep the reference's O(len(p) * len(t)) cost bounded.
            if p.len() * s.len() <= 1 << 20 {
                for ci in [false, true] {
                    assert_eq!(
                        config::wildcard_match(p, s, ci),
                        reference_glob(p, s, ci),
                        "wildcard_match({p:?}, {s:?}, {ci}) disagrees with the reference"
                    );
                }
            }
            let _ = config::host_matches(s, &[p.to_owned()]);
        }
        0
    });
}

const K1: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIE3s/G1nMC66ima9H+Z6Sv0pAYq0tUewS/52TAp/oZ+n";
const K2: &str = "AAAAC3NzaC1lZDI1NTE5AAAAILRE8DSyFxEgdZMM4miMVjqM5YgT1bwkzz5XRrp95Nyg";
const EC: &str = "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBFKcB7s+J+rjvBRb2Mld/UCy1ftO9/9jAZYod3XRAoYsQfCvu0xWBC+W5jfOwpfzFDKaZJCcRQuyhoMqftIA7oY=";

/// `known_hosts`: line 1 is `host[:port]` to look up, the rest a
/// known_hosts file. Parsing and lookups of three fixed keys must not
/// panic, and a key never matches as both known and revoked.
pub fn known_hosts(data: &[u8]) {
    check("known_hosts", data.len(), Budget::DEFAULT, || {
        let text = String::from_utf8_lossy(data);
        let (target, rest) = text.split_once('\n').unwrap_or((&text, ""));
        let (host, port) = match target.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().unwrap_or(22)),
            None => (target, 22),
        };
        let kh = KnownHosts::parse(rest, "fuzz");
        let _ = kh.len();
        let _ = kh.algorithms_for(host, port);
        for (algorithm, k) in [
            ("ssh-ed25519", K1),
            ("ssh-ed25519", K2),
            ("ecdsa-sha2-nistp256", EC),
        ] {
            let (key, _) =
                fsfast_ssh::keys::PublicKey::from_openssh_line(&format!("{algorithm} {k}"))
                    .unwrap();
            let _ = kh.check(host, port, &key);
        }
        let _ = fsfast_sftp::ssh::known_hosts::lookup_name(host, port);
        0
    });
}

/// `sftp_url`: fsspec's `_strip_protocol` and `_get_kwargs_from_urls` for
/// `sftp://` (and `ssh://`) URLs, and `parent`.
pub fn sftp_url(data: &[u8]) {
    check("sftp_url", data.len(), Budget::DEFAULT, || {
        let s = String::from_utf8_lossy(data);
        let _ = fsfast_sftp::strip_protocol(&s);
        let _ = fsfast_sftp::get_kwargs_from_urls(&s);
        let _ = fsfast_sftp::parent(&s);
        for scheme in ["sftp://", "ssh://"] {
            let url = format!("{scheme}{s}");
            let p = fsfast_sftp::strip_protocol(&url);
            let _ = fsfast_sftp::get_kwargs_from_urls(&url);
            let _ = fsfast_sftp::parent(&p);
        }
        0
    });
}

/// Seed inputs for the SFTP and SSH targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    let a = FileAttributes {
        size: Some(10),
        uid_gid: Some((1000, 1000)),
        permissions: Some(0o100644),
        times: Some((1, 2)),
        extended: vec![],
    };
    let replies = [
        Reply::Status(Status {
            code: 2,
            message: "No such file".into(),
            lang: "en".into(),
        }),
        Reply::Handle(Bytes::from_static(b"h1")),
        Reply::Data(Payload::from_bytes(Bytes::from_static(b"hello world"))),
        Reply::Name(vec![NameEntry {
            filename: "a.txt".into(),
            longname: "-rw-r--r-- 1 u g 10 Jan 1 00:00 a.txt".into(),
            attrs: a.clone(),
        }]),
        Reply::Attrs(a.clone()),
        Reply::ExtendedReply(
            Limits {
                max_packet_len: 262144,
                max_read_len: 261120,
                max_write_len: 261120,
                max_open_handles: 0,
            }
            .encode(),
        ),
    ];
    let mut stream = vec![7u8, 13u8];
    stream.extend_from_slice(
        &Version {
            version: 3,
            extensions: vec![("limits@openssh.com".into(), Bytes::from_static(b"1"))],
        }
        .encode(),
    );
    for (i, r) in replies.iter().enumerate() {
        let wire = r.encode(i as u32);
        // sftp_packet: type byte + body after the id.
        out.push(("sftp_packet", [&wire[4..5], &wire[9..]].concat()));
        stream.extend_from_slice(&wire);
    }
    out.push(("sftp_frames", stream));
    let req = Request::Open {
        path: Bytes::from_static(b"/tmp/x"),
        pflags: 0x1a,
        attrs: a,
    }
    .encode(3)
    .to_vec();
    out.push(("sftp_packet", req[4..].to_vec()));
    out.push(("sftp_roundtrip", (0u8..=255).cycle().take(1024).collect()));
    out.push((
        "ssh_config",
        b"myhost\nHost *.example !bad.example myhost\n  HostName %h.real.example\n  Port 2222\n  \
          User alice\n  IdentityFile ~/.ssh/id_%r@%h\n  IdentityAgent $SSH_AUTH_SOCK\n\
          Match host foo* user alice\n  Compression yes\nHost *\n  ConnectTimeout 10\n  \
          UserKnownHostsFile ~/.ssh/kh \"/etc/ssh/k h\"\n  StrictHostKeyChecking=accept-new\n"
            .to_vec(),
    ));
    out.push(("ssh_config", b"a*b?c*\naXXbYcZZ\n".to_vec()));
    out.push((
        "known_hosts",
        format!(
            "example.com\n# c\nexample.com,10.0.0.1 ssh-ed25519 {K1}\n\
             |1|MDEyMzQ1Njc4OWFiY2RlZmdoaWo=|ZXhhbXBsZWhhc2hleGFtcGxlaGFzaA== ssh-ed25519 {K1}\n\
             [alt.example]:2222 ssh-ed25519 {K2}\n@revoked * ssh-ed25519 {K2}\n\
             *.corp,!evil.corp ecdsa-sha2-nistp256 {EC}\n"
        )
        .into_bytes(),
    ));
    out.push((
        "sftp_url",
        b"user:p%40ss@host.example:2222/path/to/file".to_vec(),
    ));
    out.push(("sftp_url", b"sftp://[::1]:22/a/b".to_vec()));
    out
}
