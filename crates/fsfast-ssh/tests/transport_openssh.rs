//! The transport against a real OpenSSH server, started by the test as
//! the current user on a free port (no root, no shared service). Every
//! test skips with a message where `/usr/sbin/sshd` is missing.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod transport_common;

use std::time::Duration;

use fsfast_ssh::kex::Method;
use fsfast_ssh::transport::{Cipher, Config, Mac, TransportErrorKind};
use transport_common::{Ev, PumpError, Sshd, SshdOptions, names};

/// The methods OpenSSH 10 implements; it has no group 15 and no group 17.
const OPENSSH_KEX: [Method; 11] = [
    Method::MlKem768X25519Sha256,
    Method::Curve25519Sha256,
    Method::Curve25519Sha256Libssh,
    Method::EcdhSha2Nistp256,
    Method::EcdhSha2Nistp384,
    Method::EcdhSha2Nistp521,
    Method::DhGroupExchangeSha256,
    Method::DhGroup18Sha512,
    Method::DhGroup16Sha512,
    Method::DhGroup14Sha256,
    Method::DhGroup14Sha1,
];

fn all_ciphers() -> String {
    Cipher::ALL.map(Cipher::name).join(",")
}

fn all_macs() -> String {
    Mac::ALL.map(Mac::name).join(",")
}

fn config(kex: Method, cipher: Cipher, mac: Mac) -> Config {
    Config {
        kex: names(&[kex.name()]),
        ciphers: names(&[cipher.name()]),
        macs: names(&[mac.name()]),
        ..Config::default()
    }
}

// spec: RFC4253:6.5:4 RFC4253:7:8 RFC4253:7.1:50 RFC4253:7.1:56 RFC4253:7.2:1 RFC4253:7.3:4 RFC4253:8:15 RFC4253:8:17 RFC4253:8:18 RFC4253:12:9 RFC4253:12:10 RFC4251:7:4 RFC4250:4.1.3:2 RFC9142:3.4:1 RFC4419:3:11 RFC4419:3:12 RFC4419:3:14 RFC4419:3:24 RFC4419:3:42 RFC4419:4.2:2 RFC4419:5:9
// RFC 4253, 7.1 and 8: for every key exchange method OpenSSH has, a
// connection that offers only that method reaches NEWKEYS (so both sides
// computed the same K and H and derived the same keys), and section 10:
// the ssh-userauth service request is accepted under those keys. The
// cipher changes from method to method so that every key length is
// derived with every hash.
#[test]
fn every_key_exchange_method_completes_against_openssh() {
    let kex: Vec<&str> = OPENSSH_KEX.iter().map(|m| m.name()).collect();
    let Some(sshd) = Sshd::start(&SshdOptions {
        kex: Some(kex.join(",")),
        ciphers: Some(all_ciphers()),
        macs: Some(all_macs()),
        ..SshdOptions::default()
    }) else {
        return;
    };
    for (i, method) in OPENSSH_KEX.into_iter().enumerate() {
        let cipher = Cipher::ALL[i % Cipher::ALL.len()];
        let mac = Mac::ALL[i % Mac::ALL.len()];
        let mut conn = sshd.connect(config(method, cipher, mac));
        conn.handshake()
            .unwrap_or_else(|e| panic!("{method} with {}: {e:?}\n{}", cipher.name(), sshd.log()));
        let negotiated = *conn.ssh.negotiated().unwrap();
        assert_eq!(negotiated.kex, method.name());
        assert_eq!(negotiated.cipher_client_to_server, cipher.name());
        assert_eq!(negotiated.cipher_server_to_client, cipher.name());
        assert_eq!(negotiated.host_key, "ssh-ed25519");
        conn.request_userauth_service()
            .unwrap_or_else(|e| panic!("{method}: {e:?}"));
        assert_eq!(
            conn.ssh.session_id().unwrap().len(),
            method.hash().output_len()
        );
    }
}

// spec: RFC4253:6.3:1 RFC4253:6.3:5 RFC4253:6.3:28 RFC4253:6.4:12 RFC4253:6.4:24 RFC4344:4:1 RFC4344:4:4 RFC4344:4:5 RFC4344:4:6 RFC4344:4:18 RFC4344:4:27 RFC4344:4:29 RFC4344:4:30 RFC5647:5.1:3 RFC5647:5.1:4 RFC5647:5.1:5 RFC5647:5.1:6 RFC5647:5.1:7 RFC5647:5.1:8 RFC5647:5.1:10 RFC5647:7.2:6 RFC6668:2:2 RFC6668:2:4 RFC6668:2:5 RFC6668:2:7 OPENSSH-PROTOCOL:1.5:1 OPENSSH-PROTOCOL:1.6:1 OPENSSH-PROTOCOL:1.6:4 OPENSSH-PROTOCOL:1.7:1 OPENSSH-CHACHA:2:1 OPENSSH-CHACHA:3:1
// RFC 4253, 6; RFC 4344, 4; RFC 5647; RFC 6668, 2; OpenSSH PROTOCOL 1.5
// to 1.7 and PROTOCOL.chacha20poly1305: with every cipher, and for the
// AES-CTR ciphers with every MAC in its plain and encrypt-then-MAC form,
// OpenSSH accepts our packets and we accept its packets, through public
// key authentication and several requests after it (so counters, nonces
// and sequence numbers stay in step over more than one packet).
#[test]
fn every_cipher_and_mac_carries_packets_both_ways_against_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        ciphers: Some(all_ciphers()),
        macs: Some(all_macs()),
        ..SshdOptions::default()
    }) else {
        return;
    };
    let key = sshd.client_key();
    for cipher in Cipher::ALL {
        let macs: &[Mac] = if cipher.is_aead() {
            &Mac::ALL[..1]
        } else {
            &Mac::ALL
        };
        for mac in macs {
            let what = format!("{} with {}", cipher.name(), mac.name());
            let mut conn = sshd.connect(config(Method::Curve25519Sha256, cipher, *mac));
            conn.handshake()
                .unwrap_or_else(|e| panic!("{what}: {e:?}\n{}", sshd.log()));
            let negotiated = *conn.ssh.negotiated().unwrap();
            assert_eq!(negotiated.cipher_client_to_server, cipher.name());
            let expected_mac = (!cipher.is_aead()).then_some(mac.name());
            assert_eq!(negotiated.mac_client_to_server, expected_mac, "{what}");
            assert_eq!(negotiated.mac_server_to_client, expected_mac, "{what}");
            conn.authenticate(&key)
                .unwrap_or_else(|e| panic!("{what}: {e:?}\n{}", sshd.log()));
            for _ in 0..20 {
                conn.keepalive().unwrap_or_else(|e| panic!("{what}: {e:?}"));
            }
        }
    }
}

// spec: RFC4253:6.6:7 RFC4253:6.6:20 RFC4253:6.6:21 RFC4253:7:9 RFC4253:8:1 RFC4253:8:10 RFC4253:8:19 RFC4253:8:24 RFC8332:3:3 RFC8332:3.1:2 RFC8332:3.1:3 RFC8709:7:1 RFC5656:4:13 OPENSSH-PROTOCOL:1.4:1 RFC5656:3:1 RFC5656:6.2:1
// RFC 4253, 6.6 and 8: for every host key type and every signature
// algorithm of it, the signature OpenSSH makes on the exchange hash
// verifies, and the key blob reported to the caller is the server's host
// key as ssh-keygen wrote it. `ssh-rsa` (SHA-1) with
// `allow_ssh_rsa_sha1`, without which the name cannot be configured
// (tests/transport_handshake.rs,
// ssh_rsa_host_key_signatures_are_off_unless_allowed).
#[test]
fn every_host_key_algorithm_verifies_against_openssh() {
    let cases: [(&str, Option<u32>, &[&str]); 5] = [
        ("ed25519", None, &["ssh-ed25519"]),
        ("ecdsa", Some(256), &["ecdsa-sha2-nistp256"]),
        ("ecdsa", Some(384), &["ecdsa-sha2-nistp384"]),
        ("ecdsa", Some(521), &["ecdsa-sha2-nistp521"]),
        (
            "rsa",
            Some(2048),
            &["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"],
        ),
    ];
    for (key_type, bits, algorithms) in cases {
        let Some(sshd) = Sshd::start(&SshdOptions {
            host_key_type: key_type,
            host_key_bits: bits,
            host_key_algorithms: Some(algorithms.join(",")),
            ..SshdOptions::default()
        }) else {
            return;
        };
        for algorithm in algorithms {
            let mut conn = sshd.connect(Config {
                host_key: names(&[algorithm]),
                // `ssh-rsa` (SHA-1) is accepted only with the option.
                allow_ssh_rsa_sha1: *algorithm == "ssh-rsa",
                ..Config::default()
            });
            conn.handshake()
                .unwrap_or_else(|e| panic!("{algorithm}: {e:?}\n{}", sshd.log()));
            assert_eq!(conn.ssh.negotiated().unwrap().host_key, *algorithm);
            assert_eq!(
                conn.host_keys,
                [(sshd.host_public_key_blob(), *algorithm)],
                "{algorithm}"
            );
            conn.request_userauth_service().unwrap();
        }
    }
}

// spec: RFC4253:8:5
// RFC 4253, 8: "C verifies that K_S really is the host key for S". The
// decision is the caller's; when it rejects the key no NEWKEYS is sent,
// the server is told with reason 9 and the connection is dead.
#[test]
fn a_host_key_the_caller_rejects_ends_the_connection_with_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    let mut conn = sshd.connect(Config::default());
    conn.reject_host_key = true;
    let Err(PumpError::Transport(e)) = conn.handshake() else {
        panic!("the key exchange went on");
    };
    assert_eq!(e.kind(), TransportErrorKind::HostKeyRejected);
    assert_eq!(e.reason().unwrap().0, 9);
    assert!(conn.ssh.session_id().is_none());
    assert_eq!(
        conn.ssh.send_payload(&[80]).unwrap_err().kind(),
        TransportErrorKind::HostKeyRejected
    );
    // The server saw our SSH_MSG_DISCONNECT and closed.
    let mut rest = Vec::new();
    use std::io::Read;
    conn.tcp.read_to_end(&mut rest).unwrap_or(0);
    // sshd's own line for it: "Received disconnect from <address> port
    // <port>:9: <our description>", with the reason code in front of the
    // text we sent.
    let log = sshd.log();
    assert!(
        log.lines().any(|line| {
            line.starts_with("Received disconnect from 127.0.0.1 port ")
                && line.contains(":9: the server's host key was rejected")
        }),
        "{log}"
    );
}

// spec: RFC8308:2.1:1 RFC8308:2.2:1 RFC8308:2.4:3 OPENSSH-PROTOCOL:1.10:3 OPENSSH-PROTOCOL:1.10:10 OPENSSH-PROTOCOL:1.10:11
// OpenSSH PROTOCOL 1.10: OpenSSH 10 turns strict key exchange on when it
// sees our marker, and the connection only works if both sides reset the
// sequence numbers at NEWKEYS, at the first exchange and at a later one.
// RFC 8308: because we send ext-info-c, it sends SSH_MSG_EXT_INFO after
// its first NEWKEYS, with server-sig-algs.
#[test]
fn strict_key_exchange_and_ext_info_with_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        ciphers: Some(all_ciphers()),
        macs: Some(all_macs()),
        ..SshdOptions::default()
    }) else {
        return;
    };
    // hmac over the sequence number, and chacha20 with the sequence
    // number as nonce: both fail at once if a reset is missed.
    for cipher in [Cipher::Aes128Ctr, Cipher::ChaCha20Poly1305] {
        let mut conn = sshd.connect(config(Method::Curve25519Sha256, cipher, Mac::HmacSha256));
        conn.handshake().unwrap();
        assert!(conn.ssh.negotiated().unwrap().strict_kex);
        conn.authenticate(&sshd.client_key()).unwrap();
        let algorithms = conn.ssh.server_sig_algs().expect("server-sig-algs");
        for expected in ["ssh-ed25519", "rsa-sha2-512", "rsa-sha2-256"] {
            assert!(algorithms.iter().any(|a| a == expected), "{algorithms:?}");
        }
        conn.keepalive().unwrap();
        conn.ssh.rekey().unwrap();
        for _ in 0..5 {
            conn.keepalive().unwrap();
        }
        assert_eq!(conn.kex_done, 2);
    }
}

// spec: RFC4253:7.2:3 RFC4253:9:5 RFC4253:9:10 RFC4253:9:11 RFC5647:4.1:1 RFC5647:5.1:11 RFC5647:5.1:12
// RFC 4253, 9: a key exchange we start, by request and by the byte
// limit, in the middle of traffic. Requests sent while it runs are held
// back and answered afterwards, in order; the session identifier stays;
// the host key is the same and is not asked about again.
#[test]
fn rekeying_from_our_side_against_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        ciphers: Some(all_ciphers()),
        macs: Some(all_macs()),
        ..SshdOptions::default()
    }) else {
        return;
    };
    for cipher in Cipher::ALL {
        let mut conn = sshd.connect(Config {
            // Small enough to be reached many times by the requests below.
            rekey_bytes: 2000,
            ..config(Method::Curve25519Sha256, cipher, Mac::HmacSha512Etm)
        });
        conn.authenticate(&sshd.client_key()).unwrap();
        let session_id = conn.ssh.session_id().unwrap().to_vec();
        let after_auth = conn.kex_done;
        for _ in 0..200 {
            conn.keepalive()
                .unwrap_or_else(|e| panic!("{}: {e:?}\n{}", cipher.name(), sshd.log()));
        }
        assert!(
            conn.kex_done >= after_auth + 3,
            "{}: {} key exchanges",
            cipher.name(),
            conn.kex_done
        );
        // Three requests in one go while a key exchange is in flight.
        conn.ssh.rekey().unwrap();
        assert!(conn.ssh.is_holding_payloads());
        let mut request = vec![80];
        fsfast_ssh::wire::put_string(&mut request, b"keepalive@openssh.com").unwrap();
        request.push(1);
        for _ in 0..3 {
            conn.ssh.send_payload(&request).unwrap();
        }
        assert!(conn.ssh.held_payload_bytes() > 0);
        let mut replies = 0;
        conn.run_until(|_, event| match event {
            Ev::Payload(_, payload) if payload[..] == [82] => {
                replies += 1;
                (replies == 3).then_some(())
            }
            _ => None,
        })
        .unwrap();
        assert_eq!(conn.ssh.held_payload_bytes(), 0);
        assert_eq!(conn.ssh.session_id().unwrap(), session_id);
        assert_eq!(conn.host_keys.len(), 1, "asked about the same key again");
    }
}

// spec: RFC4253:9:3 RFC4253:9:4
// RFC 4253, 9: "Either party MAY initiate the re-exchange": with a small
// RekeyLimit the server starts key exchanges in the middle of our
// requests; we answer with our KEXINIT and carry on.
#[test]
fn rekeying_from_the_server_side_against_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        ciphers: Some(all_ciphers()),
        macs: Some(all_macs()),
        rekey_limit: Some("1K"),
        ..SshdOptions::default()
    }) else {
        return;
    };
    for (cipher, mac) in [
        (Cipher::Aes256Gcm, Mac::HmacSha256),
        (Cipher::ChaCha20Poly1305, Mac::HmacSha256),
        (Cipher::Aes256Ctr, Mac::HmacSha256),
        (Cipher::Aes192Ctr, Mac::HmacSha512Etm),
    ] {
        let mut conn = sshd.connect(config(Method::Curve25519Sha256, cipher, mac));
        conn.authenticate(&sshd.client_key()).unwrap();
        for _ in 0..300 {
            conn.keepalive()
                .unwrap_or_else(|e| panic!("{}: {e:?}\n{}", cipher.name(), sshd.log()));
        }
        assert!(
            conn.kex_done >= 3,
            "{}: the server started {} key exchanges",
            cipher.name(),
            conn.kex_done - 1
        );
        assert_eq!(conn.host_keys.len(), 1);
    }
}

// spec: RFC4253:6:8 RFC4253:6.2:3 RFC4253:6.2:11 RFC4253:6.2:15 OPENSSH-PROTOCOL:1.2:1 OPENSSH-PROTOCOL:1.2:2
// OpenSSH PROTOCOL 1.2: zlib@openssh.com is negotiated, nothing is
// compressed up to SSH_MSG_USERAUTH_SUCCESS, and everything after it is,
// in both directions; RFC 4253, 6.2: a key exchange starts a new
// compression context on both sides.
#[test]
fn delayed_compression_against_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions {
        compression: true,
        ..SshdOptions::default()
    }) else {
        return;
    };
    let mut conn = sshd.connect(Config {
        compression: Config::compressed(),
        ..Config::default()
    });
    conn.handshake().unwrap();
    let negotiated = *conn.ssh.negotiated().unwrap();
    assert_eq!(negotiated.compression_client_to_server, "zlib@openssh.com");
    assert_eq!(negotiated.compression_server_to_client, "zlib@openssh.com");
    assert!(!conn.ssh.is_authenticated());
    conn.authenticate(&sshd.client_key())
        .unwrap_or_else(|e| panic!("{e:?}\n{}", sshd.log()));
    assert!(conn.ssh.is_authenticated());
    for round in 0..3 {
        for _ in 0..20 {
            conn.keepalive()
                .unwrap_or_else(|e| panic!("round {round}: {e:?}\n{}", sshd.log()));
        }
        conn.ssh.rekey().unwrap();
    }
    conn.keepalive().unwrap();
    assert_eq!(conn.kex_done, 4);
}

// spec: RFC4253:9:12 RFC8308:3.2.1:3
// RFC 4253, 9: the keys are changed "after each hour". The clock is the
// caller's: nothing happens while it stands still, and moving it an hour
// on starts a key exchange. Before authentication the time limit does
// not count (RFC 8308, 3.2.1: no re-exchange before authentication).
#[test]
fn the_time_limit_starts_a_key_exchange_against_openssh() {
    let Some(sshd) = Sshd::start(&SshdOptions::default()) else {
        return;
    };
    let mut conn = sshd.connect(Config::default());
    conn.handshake().unwrap();
    let hour = Duration::from_secs(3600);
    assert_eq!(conn.ssh.rekey_deadline(), None);
    assert!(!conn.ssh.needs_rekey(conn.now + hour));
    conn.authenticate(&sshd.client_key()).unwrap();
    assert_eq!(conn.ssh.rekey_deadline(), Some(conn.now + hour));
    assert!(
        !conn
            .ssh
            .needs_rekey(conn.now + hour - Duration::from_secs(1))
    );
    for _ in 0..3 {
        conn.keepalive().unwrap();
    }
    assert_eq!(conn.kex_done, 1);
    conn.now += hour;
    assert!(conn.ssh.needs_rekey(conn.now));
    for _ in 0..3 {
        conn.keepalive().unwrap();
    }
    assert_eq!(conn.kex_done, 2);
    assert_eq!(conn.ssh.rekey_deadline(), Some(conn.now + hour));
}
