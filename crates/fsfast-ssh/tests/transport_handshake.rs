//! The identification exchange, SSH_MSG_KEXINIT, the negotiation and the
//! key exchange, against a scripted server that does what a real one
//! never does.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod transport_common;

use std::time::Instant;

use fsfast_ssh::transport::{
    Config, DEFAULT_HOST_KEY_ALGORITHMS, MAX_ALGORITHM_NAME_LEN, MAX_IDENTIFICATION_LEN,
    MAX_PRE_IDENTIFICATION_BYTES, MAX_PRE_IDENTIFICATION_LINE_LEN, SSH_RSA_SHA1, Transport,
    TransportErrorKind, identification, msg,
};
use fsfast_ssh::wire::Reader;
use transport_common::{
    Ev, Pipe, ServerLists, connected, expect_error, kexinit_lists, names, service_request,
};

fn pipe() -> Pipe {
    Pipe::new(Config::default(), ServerLists::default())
}

/// The reason code of the SSH_MSG_DISCONNECT the client wants to send,
/// read by the scripted server.
fn disconnect_reason(pipe: &mut Pipe) -> Option<u32> {
    pipe.client_sent()
        .iter()
        .find(|p| p[0] == msg::DISCONNECT)
        .map(|p| Reader::new(&p[1..]).u32().unwrap())
}

// ----- identification -----------------------------------------------------

// spec: RFC4253:4.2:2 RFC4253:4.2:3 RFC4253:4.2:4 RFC4253:4.2:6 RFC4253:4.2:8 RFC4253:4.2:20 RFC4253:4.2:22 RFC4253:4.2:23 RFC4253:5.2:1 RFC4253:6:15 RFC4253:6.4:2 RFC4253:7:1 RFC4253:7:3 RFC4253:7.1:1 RFC4250:4.1.2:7
// RFC 4253, 4.2: what we put on the wire first is
// "SSH-2.0-softwareversion CR LF" without comments and without a null,
// and directly after it (section 5.2 allows not waiting) a binary packet
// with our SSH_MSG_KEXINIT: no MAC, no compression, padded to a multiple
// of 8 with the length field counted.
#[test]
fn our_identification_string_is_followed_at_once_by_kexinit() {
    let ssh = Transport::new(
        Config {
            software_version: "fsfast_1.2.3".into(),
            ..Config::default()
        },
        Instant::now(),
    )
    .unwrap();
    let out = ssh.output();
    let line = b"SSH-2.0-fsfast_1.2.3\r\n";
    assert_eq!(&out[..line.len()], line);
    // (No comment and no null: the bytes are exactly the line above. What
    // a software version with such bytes becomes is the next test.)
    assert_eq!(ssh.client_identification(), b"SSH-2.0-fsfast_1.2.3");
    let packet = &out[line.len()..];
    let length = u32::from_be_bytes(packet[..4].try_into().unwrap()) as usize;
    assert_eq!(packet.len(), 4 + length, "one packet, no MAC");
    assert_eq!(packet.len() % 8, 0);
    assert!(packet.len() >= 16);
    let padding = packet[4] as usize;
    assert!((4..=11).contains(&padding));
    assert_eq!(packet[5], msg::KEXINIT);
    // packet_length = 1 + payload + padding: what is left between the
    // padding length and the padding is one whole SSH_MSG_KEXINIT (cookie,
    // ten name-lists, first_kex_packet_follows, the reserved word) and
    // nothing else.
    let payload = &packet[5..4 + length - padding];
    let mut r = Reader::new(&payload[1..]);
    r.take(16).unwrap();
    for _ in 0..10 {
        r.string().unwrap();
    }
    assert_eq!(r.u8().unwrap(), 0);
    assert_eq!(r.u32().unwrap(), 0);
    assert!(r.is_empty(), "bytes between the KEXINIT and the padding");
}

// spec: RFC4253:4.2:5
// RFC 4253, 4.2: the softwareversion consists of printable US-ASCII
// without whitespace and minus sign; the string with CR LF has at most
// 255 bytes.
#[test]
fn the_software_version_is_made_fit_for_the_identification_string() {
    assert_eq!(identification("fsfast_0.1.0"), "SSH-2.0-fsfast_0.1.0");
    assert_eq!(
        identification("fsfast_0.2.0-rc.1+build5"),
        "SSH-2.0-fsfast_0.2.0_rc.1+build5"
    );
    assert_eq!(identification("a b-c\u{7f}d\u{e9}"), "SSH-2.0-a_b_c_d_");
    let long = identification(&"9".repeat(400));
    assert_eq!(long.len() + 2, MAX_IDENTIFICATION_LEN);
    let fits = identification(&"9".repeat(245));
    assert_eq!(fits.len() + 2, MAX_IDENTIFICATION_LEN);
    assert_eq!(identification(&"9".repeat(244)).len() + 2, 254);
}

// spec: RFC4253:4.2:2 RFC4253:4.2:4 RFC4253:4.2:5 RFC4253:4.2:7 RFC4253:4.2:10 RFC4253:4.2:11 RFC4253:4.2:13 RFC4253:4.2:15 RFC4253:4.2:16 RFC4253:4.2:17 RFC4253:4.2:21 RFC4253:4.2:23 RFC4253:5.1:3 RFC4253:5.1:7 RFC4253:8:15 RFC4253:8:16 RFC4253:8:17 RFC4253:8:18
// RFC 4253, 4.2: lines before the identification string are processed
// and have no effect; the first line that begins with "SSH-" is the
// identification string, with or without comments, ending in CR LF or in
// a bare LF; "1.99" is 2.0 (section 5.1). The example of the section is
// one of the cases. The server's KEXINIT may come in the same segment
// (5.1). In every case the key exchange completes, which it only does if
// V_C, V_S, I_C and I_S went into the exchange hash exactly as they were
// on the wire (section 8), comments included and CR LF excluded.
#[test]
fn server_identification_lines_in_every_allowed_form() {
    let cases: [(&[u8], &[u8]); 5] = [
        (b"SSH-2.0-billsSSH_3.6.3q3\r\n", b"SSH-2.0-billsSSH_3.6.3q3"),
        (
            b"SSH-2.0-OpenSSH_10.0 Debian-1 two words\r\n",
            b"SSH-2.0-OpenSSH_10.0 Debian-1 two words",
        ),
        (b"SSH-2.0-bare_lf\n", b"SSH-2.0-bare_lf"),
        (b"SSH-1.99-old_and_new\r\n", b"SSH-1.99-old_and_new"),
        (b"SSH-2.0-x\r\n", b"SSH-2.0-x"),
    ];
    for (line, expected) in cases {
        let mut pipe = pipe();
        pipe.server.identification = expected.to_vec();
        // Two lines first, then the identification line and the KEXINIT
        // in one piece.
        let mut bytes = b"Welcome\r\nssh- is not SSH-\n".to_vec();
        bytes.extend_from_slice(line);
        pipe.client_kexinit = pipe.client_sent().remove(0);
        pipe.server_kexinit = pipe.server.lists.payload();
        let kexinit = pipe.server.packet(&pipe.server_kexinit.clone());
        bytes.extend_from_slice(&kexinit);
        let events = pipe.deliver(&bytes).unwrap();
        assert_eq!(
            events,
            [
                Ev::PreIdent(b"Welcome".to_vec()),
                Ev::PreIdent(b"ssh- is not SSH-".to_vec())
            ]
        );
        assert_eq!(pipe.client.server_identification(), Some(expected));
        let from_client = pipe.client_sent();
        let init = from_client.iter().find(|p| p[0] == 30).unwrap().clone();
        let events = pipe.finish_kex(&init).unwrap();
        assert!(events.contains(&Ev::KexDone), "{expected:?}: {events:?}");
    }
}

// spec: RFC4253:4.2:15
// RFC 4253, 4.2: "The maximum length of the string is 255 characters,
// including the Carriage Return and Line Feed": 255 is taken, 256 is
// refused, also when the line never ends. The lines before it have our
// limits: 8 KiB a line, 64 KiB in all.
#[test]
fn identification_lines_at_their_limits() {
    // Exactly 255 with CR LF.
    let mut line = b"SSH-2.0-".to_vec();
    line.resize(MAX_IDENTIFICATION_LEN - 2, b'x');
    line.extend_from_slice(b"\r\n");
    let mut p = pipe();
    assert_eq!(p.deliver(&line).unwrap(), []);
    assert_eq!(p.client.server_identification().unwrap().len(), 253);

    // 256.
    let mut line = b"SSH-2.0-".to_vec();
    line.resize(MAX_IDENTIFICATION_LEN - 1, b'x');
    line.extend_from_slice(b"\r\n");
    let mut p = pipe();
    let e = expect_error(p.deliver(&line), TransportErrorKind::Protocol);
    assert!(e.message().contains("255"), "{e}");
    assert_eq!(disconnect_reason(&mut p), Some(2));

    // No line end in sight: refused at 255 bytes, not buffered further.
    let mut p = pipe();
    let mut line = b"SSH-2.0-".to_vec();
    line.resize(MAX_IDENTIFICATION_LEN - 1, b'x');
    assert_eq!(p.deliver(&line).unwrap(), []);
    expect_error(p.deliver(b"x"), TransportErrorKind::Protocol);

    // A line before the identification string: 8 KiB with its LF.
    let mut line = vec![b'a'; MAX_PRE_IDENTIFICATION_LINE_LEN - 1];
    line.push(b'\n');
    let mut p = pipe();
    assert_eq!(p.deliver(&line).unwrap().len(), 1);
    let mut p = pipe();
    let line = vec![b'a'; MAX_PRE_IDENTIFICATION_LINE_LEN];
    expect_error(p.deliver(&line), TransportErrorKind::Protocol);

    // 64 KiB of lines, then one byte too many.
    let line = [&[b'b'; 1023][..], b"\n"].concat();
    let mut p = pipe();
    for _ in 0..MAX_PRE_IDENTIFICATION_BYTES / 1024 {
        assert_eq!(p.deliver(&line).unwrap().len(), 1);
    }
    expect_error(p.deliver(b"\n"), TransportErrorKind::Protocol);
}

// spec: RFC4253:4.2:3 RFC4253:4.2:8 RFC4253:5:1 RFC4253:11.1:17
// RFC 4253, 5: a server whose protoversion is neither 2.0 nor 1.99 is
// not spoken to; it is told with SSH_DISCONNECT_PROTOCOL_VERSION_NOT_
// SUPPORTED (8). A null character in the line is a protocol error.
#[test]
fn other_protocol_versions_and_malformed_identification_are_refused() {
    for line in [&b"SSH-1.5-old\r\n"[..], b"SSH-3.0-new\r\n", b"SSH-2-x\r\n"] {
        let mut p = pipe();
        let e = expect_error(p.deliver(line), TransportErrorKind::VersionUnsupported);
        assert_eq!(e.reason().unwrap().0, 8);
        assert_eq!(disconnect_reason(&mut p), Some(8));
        // Dead: the same error again, and nothing is sent.
        expect_error(p.deliver(b""), TransportErrorKind::VersionUnsupported);
        assert_eq!(
            p.client
                .send_payload(&service_request())
                .unwrap_err()
                .kind(),
            TransportErrorKind::VersionUnsupported
        );
    }
    for line in [
        &b"SSH-2.0-a\0b\r\n"[..],
        b"SSH-2.0\r\n",
        b"SSH-2.0-\r\n",
        b"SSH--x\r\n",
    ] {
        let mut p = pipe();
        expect_error(p.deliver(line), TransportErrorKind::Protocol);
    }
}

// ----- SSH_MSG_KEXINIT ------------------------------------------------------

// spec: RFC4253:6:9 RFC4253:6.2:7 RFC4253:6.2:8 RFC4253:6.2:9 RFC4253:6.3:4 RFC4253:6.3:7 RFC4253:6.3:23 RFC4253:6.3:27 RFC4253:6.3:28 RFC4253:6.4:14 RFC4253:6.4:19 RFC4253:6.4:20 RFC4253:6.4:21 RFC4253:6.4:23 RFC4253:6.4:24 RFC4253:6.6:1 RFC4253:6.6:5 RFC4253:6.6:6 RFC4253:7:2 RFC4253:7:10 RFC4253:7.1:1 RFC4253:7.1:2 RFC4253:7.1:4 RFC4253:7.1:5 RFC4253:7.1:6 RFC4253:7.1:7 RFC4253:7.1:8 RFC4253:7.1:9 RFC4253:7.1:10 RFC4253:7.1:11 RFC4253:7.1:12 RFC4253:7.1:13 RFC4253:7.1:14 RFC4253:7.1:16 RFC4253:7.1:17 RFC4253:7.1:19 RFC4253:7.1:28 RFC4253:7.1:41 RFC4253:7.1:43 RFC4253:7.1:44 RFC4253:7.1:45 RFC4253:7.1:46 RFC4253:6.3:9 RFC4253:6.3:10 RFC4253:6.3:11 RFC4253:6.3:12 RFC4253:6.3:13 RFC4253:6.3:14 RFC4253:6.3:15 RFC4253:6.3:17 RFC4253:6.3:18 RFC4253:6.3:19 RFC4253:6.3:20 RFC4253:6.3:21 RFC4253:6.3:22 RFC4344:3.2:4 RFC4344:4:8 RFC4344:4:9 RFC4344:4:10 RFC4344:4:11 RFC4344:4:12 RFC4344:4:13 RFC4344:4:14 RFC4344:4:15 RFC4344:4:16 RFC4344:4:28 RFC4344:4:32 RFC4344:4:33 RFC4344:4:34 RFC4344:4:35 RFC4344:4:36 RFC4344:4:37 RFC4344:4:38 RFC4344:4:39 RFC4344:4:40 RFC6668:2:2 RFC6668:2:5 RFC8308:2.1:1 RFC8308:2.1:2 RFC8308:2.1:3 RFC8308:2.1:4 RFC8308:2.2:2 RFC8308:2.2:4 RFC8308:2.2:5 OPENSSH-PROTOCOL:1.2:1 OPENSSH-PROTOCOL:1.5:1 OPENSSH-PROTOCOL:1.6:2 OPENSSH-PROTOCOL:1.6:3 OPENSSH-PROTOCOL:1.10:1 OPENSSH-PROTOCOL:1.10:2 RFC4251:4.3:3 RFC4251:6:2 RFC4251:8:3 RFC4251:9.3.1:1 RFC4251:9.3.1:4 RFC4251:9.3.4:5 RFC4250:4.11.4:1 RFC9142:3:9 RFC9142:3.1.1:2 RFC9142:3.1.1:4 RFC9142:3.1.2:1 RFC9142:3.1.2:2 RFC9142:3.1.2:3 RFC9142:3.1.2:4 RFC9142:3.1.3:3 RFC9142:3.1.3:6 RFC9142:3.1.3:8 RFC9142:3.1.3:10 RFC9142:3.1.3:12 RFC9142:3.1.3:13 RFC9142:3.2.2:3 RFC9142:3.2.2:5 RFC9142:3.2.2:7 RFC9142:3.2.2:9 RFC9142:3.2.2:11 RFC9142:3.3:1 RFC9142:3.3:2 RFC9142:3.3:3 RFC9142:3.3:4 RFC9142:3.4:2 RFC9142:3.4:5 RFC9142:3.5:1 RFC9142:4:3 RFC9142:4:13 RFC9142:4:17 RFC9142:4:18 RFC9142:4:20 RFC9142:4:21 RFC9142:4:22 RFC9142:4:23 RFC9142:4:24 RFC9142:4:25 RFC9142:4:26 RFC9142:4:27 RFC9142:4:28 RFC9142:4:29 RFC9142:4:30 RFC9142:4:31 RFC9142:4:32 RFC9142:4:33 RFC9142:4:34 RFC9142:4:35 RFC9142:5:3 RFC8332:3.1:1 RFC4253:7.1:3 RFC4253:7.1:20
// RFC 4253, 7.1: the fields of our SSH_MSG_KEXINIT. The lists are the
// configured ones in order, the same for both directions; "none" is never
// a cipher or a MAC and always a compression; no AEAD name is a MAC; the
// language lists are empty; first_kex_packet_follows and the reserved
// field are zero; the markers of RFC 8308 and of strict key exchange come
// after the real methods; the cookie is new every time.
#[test]
fn our_kexinit_has_the_configured_lists_and_the_markers_last() {
    let mut p = Pipe::new(
        Config {
            compression: Config::compressed(),
            ..Config::default()
        },
        ServerLists::default(),
    );
    let first = p.client_sent().remove(0);
    let lists = kexinit_lists(&first);
    let config = Config::default();
    let mut kex = config.kex.clone();
    kex.extend(names(&["ext-info-c", "kex-strict-c-v00@openssh.com"]));
    assert_eq!(lists[0], kex);
    assert_eq!(lists[0][0], "mlkem768x25519-sha256");
    assert!(!lists[0].contains(&"ext-info-s".to_owned()));
    assert_eq!(
        lists[1],
        names(&[
            "ssh-ed25519",
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp521",
            "rsa-sha2-512",
            "rsa-sha2-256",
        ])
    );
    let ciphers = names(&[
        "aes128-gcm@openssh.com",
        "aes256-gcm@openssh.com",
        "chacha20-poly1305@openssh.com",
        "aes128-ctr",
        "aes192-ctr",
        "aes256-ctr",
    ]);
    assert_eq!(lists[2], ciphers);
    assert_eq!(lists[3], ciphers);
    let macs = names(&[
        "hmac-sha2-512-etm@openssh.com",
        "hmac-sha2-256-etm@openssh.com",
        "hmac-sha2-512",
        "hmac-sha2-256",
    ]);
    assert_eq!(lists[4], macs);
    assert_eq!(lists[5], macs);
    assert_eq!(lists[6], names(&["zlib@openssh.com", "zlib", "none"]));
    assert_eq!(lists[7], lists[6]);
    assert!(lists[8].is_empty() && lists[9].is_empty());
    for list in &lists[2..6] {
        assert!(!list.iter().any(|n| n == "none" || n.starts_with("AEAD_")));
    }
    // boolean first_kex_packet_follows, uint32 reserved: the last five
    // bytes, all zero.
    assert_eq!(first[first.len() - 5..], [0; 5]);
    // byte SSH_MSG_KEXINIT, byte[16] cookie.
    assert_eq!(first[0], 20);
    let other = Pipe::new(Config::default(), ServerLists::default())
        .client_sent()
        .remove(0);
    assert_ne!(first[1..17], other[1..17], "two cookies are equal");
    // Without compression asked for: only none.
    assert_eq!(kexinit_lists(&other)[6], names(&["none"]));
}

// spec: RFC4253:6.3:23 RFC4253:7.1:18 RFC4253:7.1:28 RFC4253:6.3:9 RFC4253:6.3:10 RFC4253:6.3:11 RFC4253:6.3:12 RFC4253:6.3:13 RFC4253:6.3:14 RFC4253:6.3:15 RFC4253:6.3:17 RFC4253:6.3:18 RFC4253:6.3:19 RFC4253:6.3:20 RFC4253:6.3:21 RFC4253:6.3:22 RFC4344:4:8 RFC4344:4:9 RFC4344:4:10 RFC4344:4:11 RFC4344:4:12 RFC4344:4:13 RFC4344:4:14 RFC4344:4:15 RFC4344:4:16 RFC4251:9.3.1:3 RFC4251:9.3.1:4 RFC4251:9.3.2:1
// RFC 4253, 7.1: "Each name-list MUST contain at least one algorithm
// name": a configuration that leaves a list empty, names an algorithm we
// do not have, or names one twice is refused before anything is sent.
#[test]
fn a_configuration_with_an_unusable_list_is_refused() {
    let bad = [
        Config {
            kex: vec![],
            ..Config::default()
        },
        Config {
            host_key: vec![],
            ..Config::default()
        },
        Config {
            ciphers: vec![],
            ..Config::default()
        },
        Config {
            macs: vec![],
            ..Config::default()
        },
        Config {
            compression: vec![],
            ..Config::default()
        },
        Config {
            ciphers: names(&["none"]),
            ..Config::default()
        },
        Config {
            ciphers: names(&["aes128-cbc"]),
            ..Config::default()
        },
        Config {
            macs: names(&["hmac-sha1"]),
            ..Config::default()
        },
        Config {
            kex: names(&["ext-info-c"]),
            ..Config::default()
        },
        Config {
            host_key: names(&["ssh-dss"]),
            ..Config::default()
        },
        Config {
            ciphers: names(&["aes128-ctr", "aes128-ctr"]),
            ..Config::default()
        },
        Config {
            max_packet_length: 34_999,
            ..Config::default()
        },
        Config {
            rekey_packets: 1 << 32,
            ..Config::default()
        },
    ];
    for config in bad {
        let e = Transport::new(config, Instant::now()).unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::InvalidConfig);
        assert_eq!(e.reason(), None);
    }
}

// spec: RFC4253:6.2:6 RFC4253:6.3:5 RFC4253:6.3:6 RFC4253:6.4:12 RFC4253:6.4:13 RFC4253:6.5:4 RFC4253:6.5:5 RFC4253:7.1:22 RFC4253:7.1:23 RFC4253:7.1:25 RFC4253:7.1:31 RFC4253:7.1:33 RFC4253:7.1:36 RFC4253:7.1:39 RFC4344:4:1 RFC6668:2:9 RFC8308:2.2:6 RFC4251:4.3:1 RFC4251:9.3.8:1 RFC9142:3.3:1
// RFC 4253, 7.1: each algorithm is the first on our list that the server
// has too, whatever the server's order, and each direction is chosen on
// its own: a different cipher, MAC and compression each way works.
#[test]
fn each_direction_gets_the_first_of_our_names_that_the_server_has() {
    let lists = ServerLists {
        // The client's indicator in a server's list is not ours to choose
        // and no reason to disconnect (RFC 8308, 2.2).
        kex: "unknown-kex,ext-info-c,diffie-hellman-group14-sha256,curve25519-sha256".into(),
        host_key: "rsa-sha2-512,ssh-ed25519".into(),
        cipher_c2s: "aes256-ctr,aes128-ctr".into(),
        cipher_s2c: "foo@example.com,chacha20-poly1305@openssh.com".into(),
        mac_c2s: "hmac-sha2-256,hmac-sha2-512-etm@openssh.com".into(),
        mac_s2c: "hmac-sha2-256".into(),
        compression_c2s: "zlib,none".into(),
        compression_s2c: "none".into(),
        ..ServerLists::not_strict()
    };
    let config = Config {
        compression: names(&["zlib", "none"]),
        ..Config::default()
    };
    // The scripted server takes the first name of each of its lists, so
    // give it the outcome.
    let mut p = Pipe::new(config, lists);
    let init = p.exchange_kexinit().unwrap();
    p.server.lists = ServerLists {
        cipher_c2s: "aes128-ctr".into(),
        cipher_s2c: "chacha20-poly1305@openssh.com".into(),
        mac_c2s: "hmac-sha2-512-etm@openssh.com".into(),
        ..p.server.lists.clone()
    };
    let events = p.finish_kex(&init).unwrap();
    assert!(events.contains(&Ev::KexDone));
    let n = *p.client.negotiated().unwrap();
    assert_eq!(n.kex, "curve25519-sha256");
    assert_eq!(n.host_key, "ssh-ed25519");
    assert_eq!(n.cipher_client_to_server, "aes128-ctr");
    assert_eq!(n.cipher_server_to_client, "chacha20-poly1305@openssh.com");
    assert_eq!(
        n.mac_client_to_server,
        Some("hmac-sha2-512-etm@openssh.com")
    );
    assert_eq!(n.mac_server_to_client, None);
    assert_eq!(n.compression_client_to_server, "zlib");
    assert_eq!(n.compression_server_to_client, "none");
    assert!(!n.strict_kex);
    // Both directions carry packets with their own algorithms.
    p.client.send_payload(&service_request()).unwrap();
    assert_eq!(p.client_sent(), [service_request()]);
    assert_eq!(
        p.send(&[6, 1, 2, 3]).unwrap(),
        [Ev::Payload(3, vec![6, 1, 2, 3])]
    );
}

// spec: RFC8332:5.2:1 RFC4253:7.1:4
// RFC 8332, 5.2: "implementations SHOULD start to disable "ssh-rsa" in
// their default configurations". Host keys: by default the name is not in
// our SSH_MSG_KEXINIT, a server that has only it fails the key exchange
// with an error that names the option, and a configuration that lists it
// without the option is refused. With `allow_ssh_rsa_sha1` it is offered,
// last, and the same server's lists are accepted. (User keys:
// tests/auth_publickey.rs. A real `ssh-rsa` host key signature:
// tests/transport_openssh.rs.)
#[test]
fn ssh_rsa_host_key_signatures_are_off_unless_allowed() {
    let only_sha1 = || ServerLists {
        host_key: "ssh-rsa".into(),
        ..ServerLists::default()
    };
    assert!(!Config::default().allow_ssh_rsa_sha1);
    assert!(!DEFAULT_HOST_KEY_ALGORITHMS.contains(&"ssh-rsa"));
    assert_eq!(SSH_RSA_SHA1, "ssh-rsa");

    // Off: not offered, and the failure says what would allow it.
    let mut p = Pipe::new(Config::default(), only_sha1());
    let offered = &kexinit_lists(&p.client_sent().remove(0))[1];
    assert!(!offered.contains(&"ssh-rsa".to_owned()), "{offered:?}");
    let mut p = Pipe::new(Config::default(), only_sha1());
    let e = p.exchange_kexinit().unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::NoCommonAlgorithm);
    assert_eq!(e.reason().unwrap().0, 3);
    assert!(e.message().contains("no common host key algorithm"), "{e}");
    assert!(e.message().contains("allow_ssh_rsa_sha1"), "{e}");
    assert!(e.message().contains("SHA-1"), "{e}");
    // A server without ssh-rsa gets no such hint.
    let mut p = Pipe::new(
        Config::default(),
        ServerLists {
            host_key: "ssh-dss".into(),
            ..ServerLists::default()
        },
    );
    let e = p.exchange_kexinit().unwrap_err();
    assert!(!e.message().contains("allow_ssh_rsa_sha1"), "{e}");

    // Off, but listed: refused before anything is sent, also when only
    // the flag is missing.
    let mut listed = Config::default();
    listed.host_key.push("ssh-rsa".into());
    let e = Transport::new(listed.clone(), Instant::now()).unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::InvalidConfig);
    assert!(e.message().contains("allow_ssh_rsa_sha1"), "{e}");
    listed.allow_ssh_rsa_sha1 = true;
    assert!(Transport::new(listed, Instant::now()).is_ok());

    // The flag alone adds nothing to the list.
    let mut p = Pipe::new(
        Config {
            allow_ssh_rsa_sha1: true,
            ..Config::default()
        },
        only_sha1(),
    );
    let offered = &kexinit_lists(&p.client_sent().remove(0))[1];
    assert!(!offered.contains(&"ssh-rsa".to_owned()), "{offered:?}");

    // On: offered last, once, and negotiated with the server that has
    // nothing else.
    let mut on = Config::default();
    on.enable_ssh_rsa_sha1();
    on.enable_ssh_rsa_sha1();
    assert!(on.allow_ssh_rsa_sha1);
    let mut expected = names(&DEFAULT_HOST_KEY_ALGORITHMS);
    expected.push("ssh-rsa".into());
    assert_eq!(on.host_key, expected);
    let mut p = Pipe::new(on.clone(), only_sha1());
    assert_eq!(kexinit_lists(&p.client_sent().remove(0))[1], expected);
    let mut p = Pipe::new(on.clone(), only_sha1());
    p.exchange_kexinit().unwrap();
    // A server that has both is not asked for SHA-1.
    let mut p = Pipe::new(
        on,
        ServerLists {
            host_key: "ssh-rsa,ssh-ed25519".into(),
            ..ServerLists::default()
        },
    );
    assert!(p.handshake().unwrap().contains(&Ev::KexDone));
    assert_eq!(p.client.negotiated().unwrap().host_key, "ssh-ed25519");
}

// spec: RFC4253:6.3:23 RFC4253:6.3:27 RFC4253:6.4:19 RFC4253:6.4:21 RFC4253:6.5:5 RFC4253:7:5 RFC4253:7.1:18 RFC4253:7.1:25 RFC4253:7.1:26 RFC4253:7.1:32 RFC4253:7.1:34 RFC4253:7.1:35 RFC4253:7.1:36 RFC4253:7.1:37 RFC4253:7.1:38 RFC4253:7.1:40 RFC4253:11.1:12 RFC8308:2.1:2 RFC8308:2.2:7 OPENSSH-PROTOCOL:1.6:4 OPENSSH-PROTOCOL:1.10:1 RFC4251:6:4 RFC4251:8:3 RFC4251:9.3.1:3 RFC4251:9.3.2:1 OPENSSH-CHACHA:2:2 OPENSSH-CHACHA:2:3
// RFC 4253, 7.1: without a common algorithm in any one list "both sides
// MUST disconnect": the reason sent is KEY_EXCHANGE_FAILED (3). "none"
// and the marker names are never chosen (RFC 8308, 2.2). With an AEAD
// cipher the MAC lists need not meet (OpenSSH PROTOCOL 1.6).
#[test]
fn no_common_algorithm_is_a_failed_key_exchange() {
    let d = ServerLists::default;
    let failing = [
        ServerLists {
            kex: "diffie-hellman-group1-sha1".into(),
            ..d()
        },
        ServerLists {
            kex: "ext-info-c,ext-info-s,kex-strict-c-v00@openssh.com".into(),
            ..d()
        },
        ServerLists {
            host_key: "ssh-dss".into(),
            ..d()
        },
        ServerLists {
            cipher_c2s: "none".into(),
            ..d()
        },
        ServerLists {
            cipher_s2c: "aes128-cbc,3des-cbc".into(),
            ..d()
        },
        ServerLists {
            cipher_c2s: "aes128-ctr".into(),
            mac_c2s: "hmac-sha1,none".into(),
            ..d()
        },
        ServerLists {
            cipher_s2c: "aes128-ctr".into(),
            mac_s2c: "hmac-md5".into(),
            ..d()
        },
        ServerLists {
            compression_c2s: "zlib".into(),
            ..d()
        },
        ServerLists {
            compression_s2c: "".into(),
            ..d()
        },
        // Names are case-sensitive (RFC 4251, section 6).
        ServerLists {
            cipher_c2s: "AES128-GCM@openssh.com,Aes128-Ctr".into(),
            ..d()
        },
        ServerLists {
            kex: "Curve25519-SHA256".into(),
            ..d()
        },
    ];
    for lists in failing {
        let mut p = Pipe::new(Config::default(), lists.clone());
        let e = p.exchange_kexinit().unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::NoCommonAlgorithm, "{lists:?}");
        assert_eq!(e.reason().unwrap().0, 3);
        assert!(e.message().contains("no common"), "{e}");
        assert_eq!(disconnect_reason(&mut p), Some(3));
    }
    // AEAD both ways: MAC lists with nothing in common do not matter.
    for cipher in [
        "aes128-gcm@openssh.com",
        "aes256-gcm@openssh.com",
        "chacha20-poly1305@openssh.com",
    ] {
        let mut p = Pipe::new(
            Config::default(),
            ServerLists {
                cipher_c2s: cipher.into(),
                cipher_s2c: cipher.into(),
                mac_c2s: "hmac-md5".into(),
                mac_s2c: "none".into(),
                ..d()
            },
        );
        assert!(p.handshake().unwrap().contains(&Ev::KexDone), "{cipher}");
        let negotiated = *p.client.negotiated().unwrap();
        assert_eq!(negotiated.cipher_server_to_client, cipher);
        assert_eq!(negotiated.mac_client_to_server, None);
        assert_eq!(negotiated.mac_server_to_client, None);
        assert_eq!(p.send(&[6, 1]).unwrap().len(), 1);
    }
}

fn raw_kexinit(kex: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut out = vec![20];
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&(kex.len() as u32).to_be_bytes());
    out.extend_from_slice(kex);
    for list in [
        "ssh-ed25519",
        "aes128-ctr",
        "aes128-ctr",
        "hmac-sha2-256",
        "hmac-sha2-256",
        "none",
        "none",
        "",
        "",
    ] {
        transport_common::put_names(&mut out, list);
    }
    out.extend_from_slice(tail);
    out
}

// spec: RFC4253:7.1:12 RFC4253:7.1:14 RFC4253:7.1:15 RFC4253:7.1:42 RFC4251:6:7 RFC5656:6.1:3
// RFC 4253, 7.1: "Each of the algorithm name-lists MUST be a
// comma-separated list of algorithm names". A list with an empty name is
// refused, and so is a name above the 64 bytes of RFC 4251, section 6; a
// name of exactly 64 is read (and ignored, being unknown). A KEXINIT that
// ends early or goes on after the reserved field is refused. The
// language lists are read and ignored.
#[test]
fn malformed_kexinit_payloads_are_protocol_errors() {
    let long = "k".repeat(MAX_ALGORITHM_NAME_LEN);
    let ok = format!("{long},curve25519-sha256");
    let mut p = pipe();
    p.deliver(b"SSH-2.0-x\r\n").unwrap();
    let packet = p
        .server
        .packet(&raw_kexinit(ok.as_bytes(), &[0, 0, 0, 0, 0]));
    assert_eq!(p.deliver(&packet).unwrap(), []);

    let too_long = format!("{long}k,curve25519-sha256");
    let bad: Vec<Vec<u8>> = vec![
        raw_kexinit(too_long.as_bytes(), &[0; 5]),
        raw_kexinit(b"curve25519-sha256,,x", &[0; 5]),
        raw_kexinit(b",curve25519-sha256", &[0; 5]),
        raw_kexinit(b"curve25519-sha256,", &[0; 5]),
        raw_kexinit(b"curve25519-sha256", &[0; 4]),
        raw_kexinit(b"curve25519-sha256", &[0; 6]),
        raw_kexinit(b"curve25519-sha256", &[]),
        vec![20, 1, 2, 3],
    ];
    for payload in bad {
        let mut p = pipe();
        p.deliver(b"SSH-2.0-x\r\n").unwrap();
        let packet = p.server.packet(&payload);
        let e = expect_error(p.deliver(&packet), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2);
        assert_eq!(disconnect_reason(&mut p), Some(2));
    }
    // Language lists with something in them change nothing.
    let mut with_languages = raw_kexinit(b"curve25519-sha256", &[]);
    with_languages.truncate(with_languages.len() - 8);
    transport_common::put_names(&mut with_languages, "en,de");
    transport_common::put_names(&mut with_languages, "fr");
    with_languages.extend_from_slice(&[0; 5]);
    let mut p = pipe();
    p.deliver(b"SSH-2.0-x\r\n").unwrap();
    let packet = p.server.packet(&with_languages);
    assert_eq!(p.deliver(&packet).unwrap(), []);
    assert!(p.client_sent().iter().any(|payload| payload[0] == 30));
}

// spec: RFC4253:7:4 RFC4253:7:6 RFC4253:7:7 RFC4253:7:8 RFC4253:7.1:13 RFC4253:7.1:21 RFC4253:7.1:47 RFC4253:7.1:48 RFC4253:7.1:49
// RFC 4253, 7: with first_kex_packet_follows set, the server's next
// packet is ignored if its guess was wrong (its first key exchange
// method or host key algorithm is not our first) and the exchange goes on
// as negotiated; if the guess was right the packet is handled as the
// method's first packet.
#[test]
fn the_guessed_packet_of_the_server_is_dropped_only_if_the_guess_was_wrong() {
    let lists = ServerLists {
        first_kex_packet_follows: true,
        ..ServerLists::not_strict()
    };
    // Wrong guess: our first method is mlkem768x25519-sha256.
    let mut p = Pipe::new(Config::default(), lists.clone());
    let init = p.exchange_kexinit().unwrap();
    // A packet that would end the exchange if it were looked at.
    assert_eq!(p.send(&[31, 0xff]).unwrap(), []);
    assert!(
        p.client.output().is_empty(),
        "an answer to the dropped packet"
    );
    assert!(p.finish_kex(&init).unwrap().contains(&Ev::KexDone));

    // Wrong guess because of the host key algorithm alone.
    let mut p = Pipe::new(
        Config {
            kex: names(&["curve25519-sha256"]),
            ..Config::default()
        },
        ServerLists {
            host_key: "rsa-sha2-512,ssh-ed25519".into(),
            ..lists.clone()
        },
    );
    let init = p.exchange_kexinit().unwrap();
    assert_eq!(p.send(&[31, 0xff]).unwrap(), []);
    assert!(p.finish_kex(&init).unwrap().contains(&Ev::KexDone));

    // Right guess: the same packet is the reply of the method, and a
    // malformed one.
    let mut p = Pipe::new(
        Config {
            kex: names(&["curve25519-sha256"]),
            ..Config::default()
        },
        lists,
    );
    p.exchange_kexinit().unwrap();
    expect_error(p.send(&[31, 0xff]), TransportErrorKind::KeyExchange);
}

// ----- the key exchange -----------------------------------------------------

// spec: RFC4253:7.1:54 RFC4253:7.2:2 RFC4253:7.3:1 RFC4253:7.3:2 RFC4253:7.3:3 RFC4253:7.3:5 RFC4253:8:5 RFC4253:8:6 RFC4253:8:23 RFC4251:9.3.3:1 RFC4250:4.1.2:8 RFC4419:3:12 RFC4419:3:13
// RFC 4253, 7.3 and 8: the host key is reported after the signature on H
// verified and before our SSH_MSG_NEWKEYS; until the caller decides,
// nothing is sent and no input is processed. Accepting sends exactly the
// byte 21 with the old keys, then what was held back with the new ones.
#[test]
fn newkeys_waits_for_the_host_key_decision() {
    let mut p = pipe();
    p.accept = false;
    p.client.send_payload(&service_request()).unwrap();
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    let events = p.send(&reply).unwrap();
    let blob = p.server.host_key.public_key().blob().to_vec();
    assert_eq!(events, [Ev::HostKey(blob, "ssh-ed25519")]);
    assert!(p.client.is_awaiting_host_key_decision());
    assert!(p.client.session_id().is_none());
    assert!(p.client.output().is_empty(), "NEWKEYS before the decision");
    // The server's NEWKEYS arrives; it waits.
    let newkeys = p.server.newkeys();
    assert_eq!(p.deliver(&newkeys).unwrap(), []);
    assert!(p.client.negotiated().is_none());
    assert!(p.client.is_holding_payloads());

    p.client.accept_host_key().unwrap();
    assert_eq!(
        p.client.accept_host_key().unwrap_err().kind(),
        TransportErrorKind::Usage
    );
    assert_eq!(p.client.session_id().unwrap().len(), 32);
    assert_eq!(
        p.client.session_id().unwrap(),
        p.server.session_id.as_ref().unwrap()
    );
    // NEWKEYS in clear, then the held payload under the new keys.
    assert_eq!(p.client_sent(), [vec![21], service_request()]);
    assert_eq!(p.deliver(&[]).unwrap(), [Ev::KexDone]);
    // Debug output shows no secret.
    let debug = format!("{:?}", p.client);
    let session_id = format!("{:?}", p.client.session_id().unwrap());
    assert!(debug.contains("negotiated"), "{debug}");
    assert!(!debug.contains(&session_id) && !debug.contains("session_id"));
}

// spec: RFC4253:8:5 RFC4253:11.1:18
// RFC 4253, 8: a host key the caller does not accept ends the
// connection: reason HOST_KEY_NOT_VERIFIABLE (9), no SSH_MSG_NEWKEYS, no
// session identifier, and the keys of the exchange are never used.
#[test]
fn a_rejected_host_key_ends_the_connection() {
    let mut p = pipe();
    p.accept = false;
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    p.send(&reply).unwrap();
    let e = p.client.reject_host_key("not in known_hosts");
    assert_eq!(e.kind(), TransportErrorKind::HostKeyRejected);
    assert_eq!(e.reason().unwrap().0, 9);
    let sent = p.client_sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0][..5], [1, 0, 0, 0, 9]);
    assert!(p.client.session_id().is_none());
    expect_error(p.deliver(&[]), TransportErrorKind::HostKeyRejected);
    assert_eq!(p.client.reject_host_key("again"), e);
}

// spec: RFC4253:6.6:1 RFC4253:6.6:8 RFC4253:6.6:13 RFC4253:7:9 RFC4253:8:1 RFC4253:8:7 RFC4253:8:10 RFC4253:8:24 RFC5656:4:13 RFC4419:3:14 RFC5656:4:12
// RFC 4253, 8: C "verifies the signature s on H". A signature that does
// not verify, a host key of another type than the negotiated algorithm
// needs, a certificate or unknown key type and a malformed reply all end
// the key exchange with KEY_EXCHANGE_FAILED before any key is used and
// before the caller is asked about the key: the pipes here do not answer
// `Event::HostKey` (`accept` is off), so a transport that asked first
// would wait for the decision instead of failing.
#[test]
fn a_bad_signature_or_host_key_fails_the_key_exchange() {
    let pipe = || {
        let mut p = pipe();
        p.accept = false;
        p
    };
    // The control: with an honest reply these pipes are asked, and wait.
    let mut p = pipe();
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    let events = p.send(&reply).unwrap();
    assert!(matches!(events[..], [Ev::HostKey(..)]), "{events:?}");
    assert!(p.client.is_awaiting_host_key_decision());

    // One bit of the signature.
    let mut p = pipe();
    p.server.corrupt_signature = true;
    let init = p.exchange_kexinit().unwrap();
    let e = p.finish_kex(&init).unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::KeyExchange);
    assert!(e.message().contains("signature"), "{e}");
    assert_eq!(disconnect_reason(&mut p), Some(3));
    assert!(p.client.session_id().is_none());
    assert!(!p.client.is_awaiting_host_key_decision());

    // The signature is right, but over another H: the server hashed
    // another identification string than the one it sent.
    let mut p = pipe();
    let init = p.exchange_kexinit().unwrap();
    p.server.identification = b"SSH-2.0-scripted_1.1".to_vec();
    let e = expect_error(p.finish_kex(&init), TransportErrorKind::KeyExchange);
    assert!(e.message().contains("signature"), "{e}");

    // rsa-sha2-512 negotiated, an Ed25519 key presented.
    let mut p = Pipe::new(
        Config::default(),
        ServerLists {
            host_key: "rsa-sha2-512".into(),
            ..ServerLists::default()
        },
    );
    p.accept = false;
    let init = p.exchange_kexinit().unwrap();
    let e = p.finish_kex(&init).unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::KeyExchange);
    assert!(e.message().contains("rsa-sha2-512"), "{e}");

    // A key type we do not have: a certificate's and an unknown one. The
    // server presents the blob and computes H over the same blob, and its
    // signature on that H is good: the key type is all that is wrong, and
    // it is what the error names.
    let own = p.server.host_key.public_key().blob().to_vec();
    let public = &own[4 + 11..];
    for name in ["ssh-ed25519-cert-v01@openssh.com", "ssh-Ed25519"] {
        let mut p = pipe();
        let init = p.exchange_kexinit().unwrap();
        let mut blob = Vec::new();
        fsfast_ssh::wire::put_string(&mut blob, name.as_bytes()).unwrap();
        blob.extend_from_slice(public);
        p.server.presented_host_key = Some(blob);
        let e = p.finish_kex(&init).unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::KeyExchange);
        assert_eq!(e.reason().unwrap().0, 3);
        assert!(
            e.message().contains("host key") && e.message().contains(name),
            "{name}: {e}"
        );
        assert!(!p.client.is_awaiting_host_key_decision());
    }

    // A reply with bytes after the signature.
    let mut p = pipe();
    let init = p.exchange_kexinit().unwrap();
    let mut reply =
        p.server
            .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    reply.push(0);
    let e = expect_error(p.send(&reply), TransportErrorKind::KeyExchange);
    assert_eq!(e.reason().unwrap().0, 3);
    assert!(e.message().contains("bytes after the signature"), "{e}");
}

// spec: RFC9142:3.1.3:14 RFC5656:10.1:2 RFC9142:3.1.3:2
// RFC 9142, 3.1.3: "It is advisable to match the Elliptic Curve Digital
// Signature Algorithm (ECDSA) and ECDH algorithm to use the same curve".
// We do not enforce the advice: the key exchange method and the host key
// algorithm are negotiated each from its own list, so a server whose
// ECDSA host key is on another curve than its ECDH method is taken, with
// either one the larger, as is one where the two match.
// RFC 5656, 10.1 and RFC 9142, 3.1.3: the three curves SHOULD always be
// enabled: our default configuration offers them.
#[test]
fn the_curves_of_ecdh_and_of_an_ecdsa_host_key_are_negotiated_independently() {
    use fsfast_ssh::kex::Method;
    for (method, host_key_algorithm, key_file) in [
        (
            Method::EcdhSha2Nistp256,
            "ecdsa-sha2-nistp384",
            "openssh_ecdsa_p384",
        ),
        (
            Method::EcdhSha2Nistp521,
            "ecdsa-sha2-nistp256",
            "openssh_ecdsa_p256",
        ),
        (
            Method::EcdhSha2Nistp384,
            "ecdsa-sha2-nistp384",
            "openssh_ecdsa_p384",
        ),
    ] {
        let what = format!("{} with {host_key_algorithm}", method.name());
        let mut p = Pipe::new(
            // The methods are offered by default, for a server like this one
            // that has nothing else.
            Config::default(),
            ServerLists {
                kex: format!("{},kex-strict-s-v00@openssh.com", method.name()),
                host_key: host_key_algorithm.into(),
                ..ServerLists::default()
            },
        );
        p.server.method = method;
        p.server.host_key_algorithm = host_key_algorithm;
        p.server.host_key = transport_common::test_key(key_file);
        let events = p.handshake().unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(events.contains(&Ev::KexDone), "{what}: {events:?}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Ev::HostKey(key, algorithm)
                if key == p.server.host_key.public_key().blob()
                    && *algorithm == host_key_algorithm)),
            "{what}: {events:?}"
        );
        let n = *p.client.negotiated().unwrap();
        assert_eq!((n.kex, n.host_key), (method.name(), host_key_algorithm));
        // The keys both sides derived are the same: a packet arrives.
        assert_eq!(
            p.send(&[6, 1, 2, 3]).unwrap(),
            [Ev::Payload(0, vec![6, 1, 2, 3])],
            "{what}"
        );
    }
}

// spec: RFC4253:7.1:50 RFC4253:7.1:55 RFC4253:7.1:56 RFC4253:7.3:4 RFC4253:7.3:5 RFC4253:12:10 RFC4250:4.1.3:2 RFC4419:5:9
// RFC 4253, 7.1: "further SSH_MSG_KEXINIT messages MUST NOT be sent"
// during an exchange; 7.3: NEWKEYS is only valid once the method is
// done; a message of another method (33 during an ECDH exchange) is not
// accepted. Without strict key exchange these are protocol errors.
#[test]
fn key_exchange_messages_out_of_order_are_refused() {
    type Step = fn(&mut Pipe, &[u8]) -> Vec<u8>;
    let steps: [Step; 4] = [
        |p, _| p.server.lists.payload(),
        |_, _| vec![21],
        |_, _| vec![33, 0, 0, 0, 0],
        |p, init| {
            let mut reply =
                p.server
                    .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), init);
            reply[0] = 32;
            reply
        },
    ];
    for step in steps {
        let mut p = Pipe::new(Config::default(), ServerLists::not_strict());
        let init = p.exchange_kexinit().unwrap();
        let payload = step(&mut p, &init);
        let e = expect_error(p.send(&payload), TransportErrorKind::Protocol);
        assert_eq!(e.reason().unwrap().0, 2);
    }
    // NEWKEYS with a byte after it, at the right moment.
    let mut p = Pipe::new(Config::default(), ServerLists::not_strict());
    let init = p.exchange_kexinit().unwrap();
    let reply = p
        .server
        .ecdh_reply(&p.client_kexinit.clone(), &p.server_kexinit.clone(), &init);
    p.send(&reply).unwrap();
    expect_error(p.send(&[21, 0]), TransportErrorKind::Protocol);
}

// ----- strict key exchange --------------------------------------------------

// spec: RFC4253:7:1 RFC4253:7.1:57 RFC4253:11:1 RFC4253:11.2:3 OPENSSH-PROTOCOL:1.10:6 OPENSSH-PROTOCOL:1.10:7 OPENSSH-PROTOCOL:1.10:8 OPENSSH-PROTOCOL:1.10:9
// OpenSSH PROTOCOL 1.10: under strict key exchange the server's KEXINIT
// must be its first packet, and until its NEWKEYS no message that the
// key exchange does not need may arrive: SSH_MSG_IGNORE, SSH_MSG_DEBUG,
// SSH_MSG_UNIMPLEMENTED and unknown messages end the connection with
// KEY_EXCHANGE_FAILED. Without the server's marker the same messages are
// handled as RFC 4253, section 11, says.
#[test]
fn strict_key_exchange_refuses_every_extra_message_in_the_first_exchange() {
    let extra: [&[u8]; 5] = [
        &[2, 0, 0, 0, 0],
        &[4, 0, 0, 0, 0, 1, b'x', 0, 0, 0, 0],
        &[3, 0, 0, 0, 0],
        &[9],
        &[192, 0, 0, 0, 0],
    ];
    for message in extra {
        // In front of KEXINIT.
        let mut p = pipe();
        p.deliver(b"SSH-2.0-x\r\n").unwrap();
        // Not strict yet as far as the client knows: tolerated or fatal
        // by the ordinary rules.
        let before = p.send(message);
        if message[0] != 192 {
            before.unwrap();
            let kexinit = p.server.lists.payload();
            let e = expect_error(p.send(&kexinit), TransportErrorKind::KeyExchange);
            assert!(e.message().contains("first packet"), "{e}");
            assert_eq!(disconnect_reason(&mut p), Some(3));
        } else {
            before.unwrap_err();
        }

        // Between KEXINIT and the reply, and between the reply and
        // NEWKEYS.
        for late in [false, true] {
            let mut p = pipe();
            let init = p.exchange_kexinit().unwrap();
            if late {
                let reply = p.server.ecdh_reply(
                    &p.client_kexinit.clone(),
                    &p.server_kexinit.clone(),
                    &init,
                );
                p.send(&reply).unwrap();
            }
            let e = expect_error(p.send(message), TransportErrorKind::KeyExchange);
            assert_eq!(e.reason().unwrap().0, 3, "{message:?}");
        }

        // The same without the server's marker: no error, except for
        // PING, which has no meaning before the first exchange is done.
        let mut p = Pipe::new(Config::default(), ServerLists::not_strict());
        let init = p.exchange_kexinit().unwrap();
        let result = p.send(message);
        if message[0] == 192 {
            expect_error(result, TransportErrorKind::Protocol);
            continue;
        }
        result.unwrap();
        let events = p.finish_kex(&init).unwrap();
        assert!(events.contains(&Ev::KexDone));
        assert!(!p.client.negotiated().unwrap().strict_kex);
    }
}

// spec: RFC4253:6.4:6 RFC4253:6.4:7 RFC4253:6.4:8 RFC4253:9:7 OPENSSH-PROTOCOL:1.10:3 OPENSSH-PROTOCOL:1.10:4 OPENSSH-PROTOCOL:1.10:5 OPENSSH-PROTOCOL:1.10:6 OPENSSH-PROTOCOL:1.10:10 OPENSSH-PROTOCOL:1.10:11 OPENSSH-CHACHA:5:1
// OpenSSH PROTOCOL 1.10: with strict key exchange both sequence numbers
// go back to zero at each NEWKEYS, at the first exchange and at every
// later one; without it they are "never reset" (RFC 4253, 6.4) and count
// every packet, the unencrypted ones too. The MAC over the sequence
// number tells: a server that counts the other way is not understood.
// The markers count in the first KEXINIT only: ours is absent from the
// second, and the server's in a later KEXINIT changes nothing.
#[test]
fn sequence_numbers_are_reset_at_newkeys_only_under_strict_key_exchange() {
    let ctr = |strict: bool| ServerLists {
        cipher_c2s: "aes128-ctr".into(),
        cipher_s2c: "aes128-ctr".into(),
        ..if strict {
            ServerLists::default()
        } else {
            ServerLists::not_strict()
        }
    };
    for strict in [true, false] {
        let mut p = connected(Config::default(), ctr(strict));
        assert_eq!(p.client.negotiated().unwrap().strict_kex, strict);
        // Three packets came before: KEXINIT, the reply, NEWKEYS.
        let first = if strict { 0 } else { 3 };
        assert_eq!(p.send(&[6, 7]).unwrap(), [Ev::Payload(first, vec![6, 7])]);
        assert_eq!(
            p.send(&[6, 8]).unwrap(),
            [Ev::Payload(first + 1, vec![6, 8])]
        );
        p.client.send_payload(&service_request()).unwrap();
        assert_eq!(p.client_sent(), [service_request()]);

        // A second exchange. The server now sends the marker if it did
        // not before, and leaves it out if it did.
        p.server.lists = ctr(!strict);
        let second_kexinit_at = p.client.output().len();
        assert_eq!(second_kexinit_at, 0);
        let events = p.server_rekey().unwrap();
        assert_eq!(events, [Ev::KexDone]);
        assert_eq!(p.client.negotiated().unwrap().strict_kex, strict);
        let lists = kexinit_lists(&p.client_kexinit);
        assert!(
            !lists[0]
                .iter()
                .any(|n| n.contains("strict") || n.contains("ext-info"))
        );
        let next = if strict { 0 } else { first + 5 };
        assert_eq!(p.send(&[6, 9]).unwrap(), [Ev::Payload(next, vec![6, 9])]);
        p.client.send_payload(&service_request()).unwrap();
        assert_eq!(p.client_sent(), [service_request()]);
    }

    // A server that announces strict key exchange and does not reset.
    let mut p = Pipe::new(Config::default(), ctr(true));
    p.server.strict = false;
    let init = p.exchange_kexinit().unwrap();
    p.finish_kex(&init).unwrap();
    let e = expect_error(p.send(&[6, 7]), TransportErrorKind::Integrity);
    assert_eq!(e.reason().unwrap().0, 5);
}

// spec: RFC4253:7.2:3 RFC4253:9:7 RFC4253:9:8 RFC4253:9:9 RFC4253:9:10 RFC8308:3.2.1:2 RFC8308:3.2.1:4
// Our own state machine: the scripted server's session identifier and
// ours are the same bytes, a second exchange keeps them, and a server
// that presents another host key in a later exchange is asked about
// again (RFC 4253, 9: "Host keys can also change").
#[test]
fn a_changed_host_key_in_a_later_exchange_is_asked_about_again() {
    let mut p = connected(Config::default(), ServerLists::default());
    let session_id = p.client.session_id().unwrap().to_vec();
    assert_eq!(p.server_rekey().unwrap(), [Ev::KexDone]);
    assert_eq!(p.client.session_id().unwrap(), session_id);
    assert_eq!(
        p.client.negotiated().unwrap().cipher_server_to_client,
        "aes128-gcm@openssh.com"
    );

    // RFC 4253, 9: a re-exchange may change the algorithms. The server
    // now has another cipher and a MAC; both are in use afterwards.
    p.server.lists = ServerLists {
        cipher_c2s: "aes256-ctr".into(),
        cipher_s2c: "chacha20-poly1305@openssh.com".into(),
        mac_c2s: "hmac-sha2-256".into(),
        ..ServerLists::default()
    };
    assert_eq!(p.server_rekey().unwrap(), [Ev::KexDone]);
    let negotiated = *p.client.negotiated().unwrap();
    assert_eq!(negotiated.cipher_client_to_server, "aes256-ctr");
    assert_eq!(negotiated.mac_client_to_server, Some("hmac-sha2-256"));
    assert_eq!(
        negotiated.cipher_server_to_client,
        "chacha20-poly1305@openssh.com"
    );
    assert_eq!(p.send(&[6, 1]).unwrap().len(), 1);
    p.client.send_payload(&service_request()).unwrap();
    assert_eq!(p.client_sent(), [service_request()]);
    assert_eq!(p.client.session_id().unwrap(), session_id);

    let other = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/keys/openssl_pkcs8_ed25519"),
    )
    .unwrap();
    p.server.host_key = fsfast_ssh::keys::PrivateKey::from_bytes(&other, None).unwrap();
    let events = p.server_rekey().unwrap();
    let blob = p.server.host_key.public_key().blob().to_vec();
    assert_eq!(events, [Ev::HostKey(blob, "ssh-ed25519"), Ev::KexDone]);
    assert_eq!(p.client.session_id().unwrap(), session_id);
}

// spec: RFC4251:6:2 RFC4251:6:3 RFC4251:6:6 RFC4251:6:7 RFC4251:6:8 RFC4251:6:9 RFC4251:6:10 RFC4251:6:11 RFC4251:6:13 RFC4250:4.6.1:1 RFC4250:4.6.1:2 RFC4250:4.6.1:3 RFC4250:4.6.1:4 RFC4250:4.6.1:5 RFC4250:4.6.1:6 RFC4250:4.6.1:8 RFC9142:3:9 RFC9142:3.4:2 RFC9142:5:3 RFC4251:4.5:2 RFC4251:5:15 RFC4251:5:33 RFC5656:6.1:3
// RFC 4251, section 6, and RFC 4250, 4.6.1, for the tables of this
// module: every algorithm name we can put in an SSH_MSG_KEXINIT is
// non-empty printable US-ASCII of at most 64 characters without comma or
// whitespace, with at most one at-sign, and a name with an at-sign has a
// domain after it.
#[test]
fn every_name_we_send_is_a_valid_algorithm_name() {
    let mut all: Vec<&str> = Vec::new();
    all.extend(fsfast_ssh::kex::Method::ALL.iter().map(|m| m.name()));
    all.extend(fsfast_ssh::transport::Cipher::ALL.map(|c| c.name()));
    all.extend(fsfast_ssh::transport::Mac::ALL.map(|m| m.name()));
    all.extend(fsfast_ssh::transport::Compression::ALL.map(|c| c.name()));
    all.extend(fsfast_ssh::transport::DEFAULT_HOST_KEY_ALGORITHMS);
    all.extend(fsfast_ssh::keys::verify::SIGNATURE_ALGORITHMS);
    all.extend([
        fsfast_ssh::transport::EXT_INFO_C,
        fsfast_ssh::transport::EXT_INFO_S,
        fsfast_ssh::transport::KEX_STRICT_C,
        fsfast_ssh::transport::KEX_STRICT_S,
    ]);
    assert!(all.len() > 30);
    for name in all {
        assert!(
            !name.is_empty() && name.len() <= MAX_ALGORITHM_NAME_LEN,
            "{name}"
        );
        assert!(
            name.bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && b != b','),
            "{name}"
        );
        match name.split_once('@') {
            None => {}
            Some((local, domain)) => {
                assert!(!local.is_empty() && domain.contains('.'), "{name}");
                assert!(!domain.contains('@'), "{name}");
            }
        }
    }
    // Everything the default configuration lists is in those tables.
    let config = Config::default();
    assert_eq!(
        config.kex,
        fsfast_ssh::kex::Method::DEFAULT_ORDER.map(|m| m.name().to_owned())
    );
}

// spec: SSH-MLKEM:2.1:18 SSH-MLKEM:2.1:21 RFC8731:3:11 RFC8731:3:12
// RFC 8731, section 3, and the ML-KEM hybrid draft, 2.1: a reply whose
// values the method refuses (an X25519 public key that gives the all-zero
// shared secret; a hybrid reply of the wrong length) aborts the key
// exchange: SSH_MSG_DISCONNECT with KEY_EXCHANGE_FAILED, and nothing of
// the reply is used.
#[test]
fn a_reply_the_method_refuses_aborts_with_key_exchange_failed() {
    let reply = |p: &Pipe, value: &[u8]| {
        let mut out = vec![31];
        fsfast_ssh::wire::put_string(&mut out, p.server.host_key.public_key().blob()).unwrap();
        fsfast_ssh::wire::put_string(&mut out, value).unwrap();
        let signature = p.server.host_key.sign("ssh-ed25519", b"anything").unwrap();
        fsfast_ssh::wire::put_string(&mut out, &signature).unwrap();
        out
    };
    // curve25519-sha256: the point of order one.
    let mut p = Pipe::new(
        Config {
            kex: names(&["curve25519-sha256"]),
            ..Config::default()
        },
        ServerLists::default(),
    );
    p.exchange_kexinit().unwrap();
    let bad = reply(&p, &[0; 32]);
    let e = expect_error(p.send(&bad), TransportErrorKind::KeyExchange);
    assert_eq!(e.reason().unwrap().0, 3);
    assert!(!e.message().contains("signature"), "{e}");
    assert_eq!(disconnect_reason(&mut p), Some(3));
    assert!(p.client.session_id().is_none());
    assert!(!p.client.is_awaiting_host_key_decision());

    // mlkem768x25519-sha256: S_REPLY is 1088 + 32 bytes, nothing else.
    for len in [0usize, 32, 1119, 1121] {
        let lists = ServerLists {
            kex: "mlkem768x25519-sha256".into(),
            ..ServerLists::default()
        };
        let mut p = Pipe::new(Config::default(), lists);
        let init = p.exchange_kexinit().unwrap();
        assert_eq!(init.len(), 1 + 4 + 1184 + 32, "C_INIT");
        let bad = reply(&p, &vec![7; len]);
        let e = expect_error(p.send(&bad), TransportErrorKind::KeyExchange);
        assert_eq!(e.reason().unwrap().0, 3, "length {len}");
        assert!(!e.message().contains("signature"), "{e}");
        assert_eq!(disconnect_reason(&mut p), Some(3));
    }
}

// spec: RFC5656:6.1:2 RFC5656:6.1:5 RFC5656:10.1:6
// RFC 5656, 6.1: "implementations MUST use the string identifiers for the
// three REQUIRED NIST curves, even when an OID exists for that curve". A
// server that names the three curves, and two of the RECOMMENDED ones of
// 10.2, by their object identifiers has no key exchange method and no host
// key algorithm in common with us, although ours include all of
// ecdh-sha2-nistp256, 384 and 521.
#[test]
fn a_curve_named_by_its_oid_is_not_the_nist_curve() {
    let oids = [
        "1.2.840.10045.3.1.7",
        "1.3.132.0.34",
        "1.3.132.0.35",
        "1.3.132.0.1",
        "1.3.132.0.36",
    ];
    let config = Config {
        kex: names(&[
            "ecdh-sha2-nistp256",
            "ecdh-sha2-nistp384",
            "ecdh-sha2-nistp521",
        ]),
        ..Config::default()
    };
    let spelled = |prefix: &str| {
        oids.iter()
            .map(|oid| format!("{prefix}{oid}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    for lists in [
        ServerLists {
            kex: spelled("ecdh-sha2-"),
            ..ServerLists::default()
        },
        ServerLists {
            kex: "ecdh-sha2-nistp256".into(),
            host_key: spelled("ecdsa-sha2-"),
            ..ServerLists::default()
        },
    ] {
        let mut p = Pipe::new(config.clone(), lists);
        let e = p.exchange_kexinit().unwrap_err();
        assert_eq!(e.kind(), TransportErrorKind::NoCommonAlgorithm, "{e}");
    }
}

// spec: none
// RFC 8709, 3: "Standard implementations of SSH SHOULD implement these
// signature algorithms" (ssh-ed25519 and ssh-ed448). Deviation: ssh-ed448
// is not implemented. It is not offered, and a server that has only an
// ed448 host key shares no host key algorithm with us.
#[test]
fn ssh_ed448_is_not_offered() {
    let mut p = Pipe::new(
        Config::default(),
        ServerLists {
            host_key: "ssh-ed448".into(),
            ..ServerLists::default()
        },
    );
    let e = p.exchange_kexinit().unwrap_err();
    assert_eq!(e.kind(), TransportErrorKind::NoCommonAlgorithm, "{e}");
    let first = Pipe::new(Config::default(), ServerLists::default())
        .client_sent()
        .remove(0);
    let offered = &kexinit_lists(&first)[1];
    assert!(offered.contains(&"ssh-ed25519".to_owned()));
    assert!(!offered.contains(&"ssh-ed448".to_owned()));
}

// spec: RFC5656:9:10 OPENSSH-PROTOCOL:1.4:3
// RFC 5656, 9: ephemeral private keys "are not reused outside of the
// context of the protocol in this document": each key exchange of one
// connection sends another public value.
#[test]
fn every_key_exchange_of_a_connection_has_its_own_ephemeral_key() {
    let mut p = Pipe::new(
        Config {
            kex: names(&["ecdh-sha2-nistp256"]),
            ..Config::default()
        },
        ServerLists {
            kex: "ecdh-sha2-nistp256".into(),
            ..ServerLists::default()
        },
    );
    p.server.method = fsfast_ssh::kex::Method::EcdhSha2Nistp256;
    let first = p.exchange_kexinit().unwrap();
    p.finish_kex(&first).unwrap();
    p.client.rekey().unwrap();
    let second = p.kexinit_only().unwrap();
    assert_eq!(first.len(), second.len());
    assert_ne!(first, second);
    p.finish_kex(&second).unwrap();
}
