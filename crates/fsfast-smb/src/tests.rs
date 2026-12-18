//! Unit tests of the connection layer against an in-process fake SMB server.
//!
//! The "server" is the test itself: a task accepts one TCP connection,
//! decodes (and, with keys, decrypts) every request frame and hands it to the
//! test through a channel; the test writes back whatever frames it wants. That
//! makes credit accounting, MessageId windows, out-of-order and interim
//! responses, cancellation, signing/encryption failures and connection loss
//! directly observable.

use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use fsfast_core::ErrorKind;
use fsfast_smb_proto::compound::{CompoundBuilder, split_compound};
use fsfast_smb_proto::crypto::{
    Cipher, SessionKeys, Signer, SigningAlgorithm, SmbCipher, derive_session_keys,
};
use fsfast_smb_proto::framing::FrameDecoder;
use fsfast_smb_proto::header::{Command, Header, HeaderFlags, HeaderId, TRANSFORM_PROTOCOL_ID};
use fsfast_smb_proto::msg::{
    EchoRequest, EchoResponse, EncodedMessage, ErrorResponse, Message, OutgoingFrame, RawMessage,
    ReadRequest, ReadResponse, encode_error_message, encode_message,
};
use fsfast_smb_proto::{Dialect, FileId, Guid, NtStatus, SecurityMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::conn::{Connection, Negotiated, Security, SessionCrypto, recv_all, was_not_sent};

/// JSON-lines subscriber for the TLA+ trace checker (active only when
/// `FSFAST_TLA_TRACE` is set; see specs/tla/trace/check_traces.py).
#[path = "../tests/common/tla_trace.rs"]
mod tla_trace;

/// One request frame as the server saw it.
struct Incoming {
    msgs: Vec<RawMessage>,
    encrypted: bool,
}

enum Out {
    Frame(Vec<u8>),
    Close,
}

/// The test-controlled server end of one connection.
struct Server {
    rx: mpsc::UnboundedReceiver<Incoming>,
    tx: mpsc::UnboundedSender<Out>,
    signer: Option<Signer>,
    encryptor: Option<SmbCipher>,
}

impl Server {
    /// Wait for the next request frame.
    async fn next(&mut self) -> Incoming {
        tokio::time::timeout(Duration::from_secs(10), self.rx.recv())
            .await
            .expect("timed out waiting for a request")
            .expect("client connection closed")
    }

    /// Write `msgs` as one frame (signed and/or encrypted as asked).
    fn send(&self, mut msgs: Vec<EncodedMessage>, sign: bool, encrypt: bool) {
        if sign {
            for m in &mut msgs {
                self.signer.as_ref().unwrap().sign(m).unwrap();
            }
        }
        let wire = if encrypt {
            let sid = msgs[0].header().session_id;
            let b = self
                .encryptor
                .as_ref()
                .unwrap()
                .encrypt_messages(sid, &msgs)
                .unwrap();
            OutgoingFrame::from_bytes(b.freeze()).unwrap().to_vec()
        } else {
            OutgoingFrame::from_messages(msgs).unwrap().to_vec()
        };
        let _ = self.tx.send(Out::Frame(wire));
    }

    fn close(&self) {
        let _ = self.tx.send(Out::Close);
    }
}

/// A response header for `req`.
fn resp(req: &Header, status: NtStatus, credits: u16) -> Header {
    let mut h = Header::response_to(req, status);
    h.credits = credits;
    h
}

fn echo_resp(req: &Header, credits: u16) -> EncodedMessage {
    encode_message(&resp(req, NtStatus::SUCCESS, credits), &EchoResponse).unwrap()
}

/// Start a fake server and a client connection to it.
async fn pair(
    keys: Option<&SessionKeys>,
    request_timeout: Option<Duration>,
    keepalive: Option<Duration>,
) -> (Connection, Server) {
    pair_as(
        keys,
        request_timeout,
        keepalive,
        Dialect::SMB_3_1_1,
        &[Dialect::SMB_3_1_1],
    )
    .await
}

/// [`pair`] on which `dialect` was negotiated out of `offered`.
async fn pair_as(
    keys: Option<&SessionKeys>,
    request_timeout: Option<Duration>,
    keepalive: Option<Duration>,
    dialect: Dialect,
    offered: &[Dialect],
) -> (Connection, Server) {
    tla_trace::install_from_env();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (in_tx, in_rx) = mpsc::unbounded_channel();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Out>();
    let server_keys = keys.map(SessionKeys::server_view);
    let decryptor = server_keys.as_ref().and_then(|k| {
        k.decryption_key
            .as_ref()
            .map(|dk| SmbCipher::new(Cipher::Aes128Gcm, dk).unwrap())
    });
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (mut rd, mut wr) = sock.into_split();
        tokio::spawn(async move {
            while let Some(o) = out_rx.recv().await {
                match o {
                    Out::Frame(f) => {
                        if wr.write_all(&f).await.is_err() {
                            return;
                        }
                    }
                    Out::Close => {
                        let _ = wr.shutdown().await;
                        return;
                    }
                }
            }
        });
        let mut buf = BytesMut::new();
        let mut dec = FrameDecoder::new();
        loop {
            while let Ok(Some(frame)) = dec.decode(&mut buf) {
                let (plain, encrypted) = if frame.starts_with(&TRANSFORM_PROTOCOL_ID) {
                    let (_, p) = decryptor.as_ref().unwrap().decrypt_in_place(frame).unwrap();
                    (p.freeze(), true)
                } else {
                    (frame.freeze(), false)
                };
                let msgs = split_compound(plain).map(|m| m.unwrap()).collect();
                if in_tx.send(Incoming { msgs, encrypted }).is_err() {
                    return;
                }
            }
            match rd.read_buf(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    });
    let stream = TcpStream::connect(addr).await.unwrap();
    let conn = Connection::start(stream, addr.to_string(), 512, request_timeout, keepalive);
    conn.set_negotiated(Negotiated {
        dialect,
        max_read_size: 8 << 20,
        max_write_size: 8 << 20,
        max_transact_size: 8 << 20,
        server_guid: Guid::default(),
        server_security_mode: SecurityMode::SIGNING_ENABLED,
        server_capabilities: fsfast_smb_proto::Capabilities::LARGE_MTU,
        client_guid: Guid::default(),
        client_security_mode: SecurityMode::SIGNING_ENABLED,
        client_capabilities: fsfast_smb_proto::Capabilities::LARGE_MTU,
        offered_dialects: offered.to_vec(),
        cipher: Some(Cipher::Aes128Gcm),
        signing_algorithm: None,
        security_buffer: Bytes::new(),
    });
    let signer = server_keys
        .as_ref()
        .map(|k| Signer::new(SigningAlgorithm::AesGmac, &k.signing_key[..]).unwrap());
    let encryptor = server_keys.as_ref().and_then(|k| {
        k.encryption_key
            .as_ref()
            .map(|ek| SmbCipher::new(Cipher::Aes128Gcm, ek).unwrap())
    });
    (
        conn,
        Server {
            rx: in_rx,
            tx: out_tx,
            signer,
            encryptor,
        },
    )
}

fn echo_msg(charge: u16) -> EncodedMessage {
    let mut h = Header::request(Command::ECHO);
    h.credit_charge = charge;
    encode_message(&h, &EchoRequest).unwrap()
}

fn read_msg(session_id: u64, offset: u64, len: u32) -> EncodedMessage {
    let r = ReadRequest {
        length: len,
        offset,
        file_id: FileId::new(1, 2),
        ..Default::default()
    };
    let h = crate::session::header_for(&r, session_id, 7, true);
    encode_message(&h, &r).unwrap()
}

/// Test keys for a 3.1.1 session with AES-128-GCM.
fn keys() -> SessionKeys {
    derive_session_keys(
        Dialect::SMB_3_1_1,
        &[0x11; 16],
        Some(&[0x22; 64]),
        Some(Cipher::Aes128Gcm),
    )
    .unwrap()
}

fn crypto(k: &SessionKeys, signing: bool, encrypt_all: bool) -> Arc<SessionCrypto> {
    Arc::new(SessionCrypto {
        session_id: 0x55,
        signer: Some(Signer::new(SigningAlgorithm::AesGmac, &k.signing_key[..]).unwrap()),
        signing,
        encryptor: Some(
            SmbCipher::new(Cipher::Aes128Gcm, k.encryption_key.as_ref().unwrap()).unwrap(),
        ),
        decryptor: Some(
            SmbCipher::new(Cipher::Aes128Gcm, k.decryption_key.as_ref().unwrap()).unwrap(),
        ),
        encrypt_all,
        peek: crate::peek::Peek::new(Cipher::Aes128Gcm, k.decryption_key.as_ref().unwrap()),
    })
}

/// Grant the initial credits: answer the first request with `credits`.
async fn handshake(conn: &Connection, server: &mut Server, credits: u16) {
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared
            .send(vec![echo_msg(1)], &Security::none())
            .await
            .unwrap();
        recv_all(r).await.unwrap();
    });
    let inc = server.next().await;
    assert_eq!(inc.msgs[0].header().message_id, 0);
    server.send(vec![echo_resp(inc.msgs[0].header(), credits)], false, false);
    t.await.unwrap();
}

#[tokio::test]
async fn message_ids_stay_inside_the_granted_window() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 8).await;
    assert_eq!(conn.shared.credits.available(), 8);
    // 40 concurrent requests charging 1..=3 credits with only 8 credits:
    // callers must wait for returned credits, never exceeding the window.
    let mut tasks = Vec::new();
    for i in 0..40u16 {
        let shared = conn.shared.clone();
        tasks.push(tokio::spawn(async move {
            let r = shared
                .send(vec![echo_msg(i % 3 + 1)], &Security::none())
                .await
                .unwrap();
            recv_all(r).await.unwrap()
        }));
    }
    // Server: track the window like Samba's bitmap ([low, low + granted)).
    let mut granted_upto: u64 = 1 + 8; // mid 0 consumed, 8 granted
    let mut used = std::collections::BTreeSet::new();
    let mut outstanding = Vec::new();
    let mut served = 0;
    while served < 40 {
        // Collect what is in flight, then answer the oldest, granting back
        // exactly its charge (a server that keeps the window constant).
        while let Ok(Some(inc)) =
            tokio::time::timeout(Duration::from_millis(20), server.rx.recv()).await
        {
            for m in inc.msgs {
                let h = *m.header();
                let charge = u64::from(h.credit_charge.max(1));
                for id in h.message_id..h.message_id + charge {
                    assert!(
                        id < granted_upto,
                        "MessageId {id} beyond window {granted_upto}"
                    );
                    assert!(used.insert(id), "MessageId {id} reused");
                }
                assert!(
                    h.credits >= h.credit_charge,
                    "CreditRequest below the charge"
                );
                outstanding.push(h);
            }
        }
        let h = outstanding.remove(0);
        let charge = h.credit_charge.max(1);
        granted_upto += u64::from(charge);
        server.send(vec![echo_resp(&h, charge)], false, false);
        served += 1;
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(conn.shared.credits.available(), 8);
    assert_eq!(conn.shared.credits.outstanding(), 0);
}

#[tokio::test]
async fn out_of_order_and_compound_responses_reach_their_callers() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 64).await;
    let mut tasks = Vec::new();
    for i in 0..5u64 {
        let shared = conn.shared.clone();
        tasks.push(tokio::spawn(async move {
            let r = shared
                .send(vec![read_msg(0, i * 1000, 100_000)], &Security::none())
                .await
                .unwrap();
            let raw = recv_all(r).await.unwrap().remove(0);
            let rd: ReadResponse = raw.decode().unwrap();
            (i, rd.data)
        }));
    }
    let mut reqs = Vec::new();
    for _ in 0..5 {
        let inc = server.next().await;
        let h = *inc.msgs[0].header();
        assert_eq!(h.credit_charge, 2, "100000 bytes charge 2 credits");
        let r: ReadRequest = inc.msgs[0].decode().unwrap();
        reqs.push((h, r.offset));
    }
    // Answer in reverse order, the last two in one compound frame.
    reqs.reverse();
    let body = |off: u64| ReadResponse {
        data: Bytes::from(off.to_le_bytes().to_vec()),
        ..Default::default()
    };
    for (h, off) in &reqs[..3] {
        let m = encode_message(&resp(h, NtStatus::SUCCESS, 2), &body(*off)).unwrap();
        server.send(vec![m], false, false);
    }
    let mut chain = CompoundBuilder::new();
    for (h, off) in &reqs[3..] {
        chain.push_encoded(encode_message(&resp(h, NtStatus::SUCCESS, 2), &body(*off)).unwrap());
    }
    server.send(chain.finish(), false, false);
    for t in tasks {
        let (i, data) = t.await.unwrap();
        assert_eq!(&data[..], &(i * 1000).to_le_bytes());
    }
}

#[tokio::test]
async fn interim_responses_wait_for_the_final_one_and_return_credits_once() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared
            .send(vec![echo_msg(1)], &Security::none())
            .await
            .unwrap();
        recv_all(r).await.unwrap().remove(0)
    });
    let inc = server.next().await;
    let req = *inc.msgs[0].header();
    // Interim STATUS_PENDING with an AsyncId, granting the credit back.
    let mut ih = resp(&req, NtStatus::PENDING, 1);
    ih.id = HeaderId::Async { async_id: 77 };
    server.send(
        vec![encode_error_message(&ih, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !t.is_finished(),
        "an interim response must not complete the request"
    );
    assert_eq!(conn.shared.credits.available(), 10);
    let mut fh = resp(&req, NtStatus::SUCCESS, 0);
    fh.id = HeaderId::Async { async_id: 77 };
    server.send(
        vec![encode_message(&fh, &EchoResponse).unwrap()],
        false,
        false,
    );
    let raw = t.await.unwrap();
    assert_eq!(raw.status(), NtStatus::SUCCESS);
    assert_eq!(conn.shared.credits.available(), 10);
    assert_eq!(conn.shared.credits.outstanding(), 0);
}

#[tokio::test]
async fn dropped_callers_do_not_corrupt_the_connection_and_async_ones_are_cancelled() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    // A sync request whose caller goes away before the response.
    let r = conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    drop(r);
    server.send(vec![echo_resp(inc.msgs[0].header(), 1)], false, false);
    // An async request whose caller goes away after the interim response.
    let r = conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    let req = *inc.msgs[0].header();
    let mut ih = resp(&req, NtStatus::PENDING, 1);
    ih.id = HeaderId::Async { async_id: 99 };
    server.send(
        vec![encode_error_message(&ih, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(r);
    let cancel = server.next().await;
    let ch = cancel.msgs[0].header();
    assert_eq!(ch.command, Command::CANCEL);
    assert_eq!(ch.async_id(), Some(99));
    assert_eq!(ch.message_id, req.message_id);
    assert!(ch.flags.contains(HeaderFlags::ASYNC_COMMAND));
    // The server finishes the cancelled request; nobody is waiting for it.
    let mut fh = resp(&req, NtStatus::CANCELLED, 0);
    fh.id = HeaderId::Async { async_id: 99 };
    server.send(
        vec![encode_error_message(&fh, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    // The connection still works and no credit was lost.
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared
            .send(vec![echo_msg(1)], &Security::none())
            .await
            .unwrap();
        recv_all(r).await.unwrap()
    });
    let inc = server.next().await;
    server.send(vec![echo_resp(inc.msgs[0].header(), 1)], false, false);
    t.await.unwrap();
    assert!(!conn.is_dead());
    assert_eq!(conn.shared.credits.window(), 10);
}

#[tokio::test]
async fn connection_loss_fails_everything_in_flight() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let shared = conn.shared.clone();
        tasks.push(tokio::spawn(async move {
            let r = shared
                .send(vec![echo_msg(1)], &Security::none())
                .await
                .unwrap();
            recv_all(r).await
        }));
    }
    for _ in 0..3 {
        server.next().await;
    }
    server.close();
    for t in tasks {
        let e = t.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    }
    assert!(conn.is_dead());
    let e = conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
    assert!(
        was_not_sent(&e),
        "a request on a dead connection is never sent"
    );
}

// spec: MS-SMB2:3.2.4.1.1:1, MS-SMB2:3.2.5.1.3:1, MS-SMB2:3.2.5.1.3:2
// [MS-SMB2] 3.2.4.1.1 "Signing the Message": a signed request has
// SMB2_FLAGS_SIGNED; 3.2.5.1.3 "Verifying the Signature": a response that
// fails verification is discarded, and we disconnect.
#[tokio::test]
async fn signed_requests_and_verified_responses() {
    let k = keys();
    let (conn, mut server) = pair(Some(&k), None, None).await;
    handshake(&conn, &mut server, 10).await;
    let c = crypto(&k, true, false);
    conn.set_crypto(Some(c.clone()));
    let sec = Security {
        session: Some(c.clone()),
        encrypt: false,
        force_sign: false,
    };
    let server_signer = server.signer.clone().unwrap();
    // Good signature both ways.
    let shared = conn.shared.clone();
    let s2 = sec.clone();
    let t = tokio::spawn(async move {
        let r = shared.send(vec![read_msg(0x55, 0, 10)], &s2).await.unwrap();
        recv_all(r).await
    });
    let inc = server.next().await;
    let m = &inc.msgs[0];
    assert!(m.header().is_signed());
    server_signer.verify(m.bytes()).expect("client signature");
    let body = ReadResponse {
        data: Bytes::from_static(b"0123456789"),
        ..Default::default()
    };
    let rm = encode_message(&resp(m.header(), NtStatus::SUCCESS, 1), &body).unwrap();
    server.send(vec![rm], true, false);
    let raw = t.await.unwrap().unwrap().remove(0);
    let rd: ReadResponse = raw.decode().unwrap();
    assert_eq!(&rd.data[..], b"0123456789");

    // An unsigned response on a signing session is rejected and kills the
    // connection.
    let shared = conn.shared.clone();
    let s2 = sec.clone();
    let t = tokio::spawn(async move {
        let r = shared.send(vec![read_msg(0x55, 0, 10)], &s2).await.unwrap();
        recv_all(r).await
    });
    let inc = server.next().await;
    let rm = encode_message(&resp(inc.msgs[0].header(), NtStatus::SUCCESS, 1), &body).unwrap();
    server.send(vec![rm], false, false);
    let e = t.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Protocol, "{e}");
    assert!(!e.is_retryable());
    assert!(conn.is_dead());
}

// spec: MS-SMB2:3.2.5.1.3:1
// [MS-SMB2] 3.2.5.1.3 "Verifying the Signature".
#[tokio::test]
async fn tampered_signature_is_detected() {
    let k = keys();
    let (conn, mut server) = pair(Some(&k), None, None).await;
    handshake(&conn, &mut server, 10).await;
    let c = crypto(&k, true, false);
    conn.set_crypto(Some(c.clone()));
    let sec = Security {
        session: Some(c),
        encrypt: false,
        force_sign: false,
    };
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared.send(vec![read_msg(0x55, 0, 4)], &sec).await.unwrap();
        recv_all(r).await
    });
    let inc = server.next().await;
    let body = ReadResponse {
        data: Bytes::from_static(b"good"),
        ..Default::default()
    };
    let mut rm = encode_message(&resp(inc.msgs[0].header(), NtStatus::SUCCESS, 1), &body).unwrap();
    server.signer.as_ref().unwrap().sign(&mut rm).unwrap();
    // Flip a payload byte after signing.
    let mut wire = OutgoingFrame::from_messages([rm]).unwrap().to_vec();
    let last = wire.len() - 1;
    wire[last] ^= 1;
    let _ = server.tx.send(Out::Frame(wire));
    let e = t.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Protocol);
    assert!(conn.is_dead());
}

#[tokio::test]
async fn encrypted_requests_and_responses() {
    let k = keys();
    let (conn, mut server) = pair(Some(&k), None, None).await;
    handshake(&conn, &mut server, 10).await;
    let c = crypto(&k, true, true);
    conn.set_crypto(Some(c.clone()));
    let sec = Security {
        session: Some(c),
        encrypt: true,
        force_sign: false,
    };
    for round in 0..2 {
        let shared = conn.shared.clone();
        let s2 = sec.clone();
        let t = tokio::spawn(async move {
            let r = shared
                .send(vec![read_msg(0x55, 0, 300_000)], &s2)
                .await
                .unwrap();
            recv_all(r).await
        });
        let inc = server.next().await;
        assert!(inc.encrypted, "the request must travel encrypted");
        assert!(
            !inc.msgs[0].header().is_signed(),
            "encrypted requests are not signed"
        );
        let body = ReadResponse {
            data: Bytes::from(vec![7u8; 300_000]),
            ..Default::default()
        };
        let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 5);
        h.session_id = 0x55;
        let rm = encode_message(&h, &body).unwrap();
        if round == 0 {
            server.send(vec![rm], false, true);
            let raw = t.await.unwrap().unwrap().remove(0);
            let rd: ReadResponse = raw.decode().unwrap();
            assert_eq!(rd.data.len(), 300_000);
        } else {
            // A plain response to an encrypted request is refused.
            server.send(vec![rm], false, false);
            let e = t.await.unwrap().unwrap_err();
            assert_eq!(e.kind(), ErrorKind::Protocol, "{e}");
            assert!(conn.is_dead());
        }
    }
}

#[tokio::test]
async fn request_timeout_fails_and_kills_a_silent_connection() {
    let (conn, mut server) = pair(None, Some(Duration::from_millis(200)), None).await;
    let r = conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap();
    let _ = server.next().await;
    let e = recv_all(r).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Timeout);
    assert!(conn.is_dead());
}

#[tokio::test]
async fn keepalive_probes_and_detects_a_dead_peer() {
    let (conn, mut server) = pair(None, None, Some(Duration::from_millis(200))).await;
    handshake(&conn, &mut server, 10).await;
    // The first probe is answered...
    let probe = server.next().await;
    assert_eq!(probe.msgs[0].header().command, Command::ECHO);
    server.send(vec![echo_resp(probe.msgs[0].header(), 1)], false, false);
    // ...the second is not: the connection is declared dead.
    let probe = server.next().await;
    assert_eq!(probe.msgs[0].header().command, Command::ECHO);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !conn.is_dead() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("connection not declared dead");
}

#[tokio::test]
async fn impossible_frames_kill_the_connection() {
    let (conn, mut server) = pair(None, None, None).await;
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared
            .send(vec![echo_msg(1)], &Security::none())
            .await
            .unwrap();
        recv_all(r).await
    });
    let _ = server.next().await;
    // A request (not a response) from the server.
    let m = echo_msg(1);
    let _ = server.tx.send(Out::Frame(
        OutgoingFrame::from_messages([m]).unwrap().to_vec(),
    ));
    let e = t.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed);
    assert!(conn.is_dead());
}

#[test]
fn compound_chains_are_related_padded_and_charged() {
    // The fs layer's chain helper: first unrelated, the rest related with
    // FileId::RELATED, 8-byte aligned, charges from the bodies.
    let mut b = CompoundBuilder::new();
    let r = ReadRequest {
        length: 3 << 20,
        file_id: FileId::RELATED,
        ..Default::default()
    };
    let h = crate::session::header_for(&EchoRequest, 1, 2, true);
    b.push(h, &EchoRequest).unwrap();
    let h = crate::session::header_for(&r, 1, 2, true);
    assert_eq!(h.credit_charge, 48);
    b.push_related(h, &r).unwrap();
    let msgs = b.finish();
    assert_eq!(msgs[0].len() % 8, 0);
    assert!(
        !msgs[0]
            .header()
            .flags
            .contains(HeaderFlags::RELATED_OPERATIONS)
    );
    assert!(
        msgs[1]
            .header()
            .flags
            .contains(HeaderFlags::RELATED_OPERATIONS)
    );
    assert_eq!(msgs[0].header().next_command as usize, msgs[0].len());
    assert_eq!(msgs[1].header().next_command, 0);
    assert_eq!(r.credit_charge(), 48);
    // 2.0.2 sends CreditCharge 0.
    assert_eq!(crate::session::header_for(&r, 1, 2, false).credit_charge, 0);
}

/// Send a READ with a destination buffer of `cap` bytes and return the
/// task waiting for its reply.
fn spawn_read_into(
    conn: &Connection,
    sec: Security,
    len: u32,
    cap: usize,
) -> tokio::task::JoinHandle<fsfast_core::Result<(Vec<u8>, bool)>> {
    let shared = conn.shared.clone();
    tokio::spawn(async move {
        let dest = BytesMut::zeroed(cap);
        let r = shared.send_read(read_msg(0x55, 0, len), &sec, dest).await?;
        Ok(match r.recv_read().await? {
            crate::conn::ReadReply::Direct { dest, len } => (dest[..len].to_vec(), true),
            crate::conn::ReadReply::Message { msg, dest } => {
                assert!(dest.len() >= len as usize, "destination handed back");
                if msg.is_error_response() {
                    return Err(msg.status().to_error(None));
                }
                let rd: ReadResponse = msg.decode().unwrap();
                (rd.data.to_vec(), false)
            }
        })
    })
}

#[tokio::test]
async fn large_reads_land_directly_in_the_callers_buffer() {
    let k = keys();
    for (sign, encrypt) in [(true, false), (false, false), (false, true)] {
        let (conn, mut server) = pair(Some(&k), None, None).await;
        handshake(&conn, &mut server, 64).await;
        let c = crypto(&k, sign, encrypt);
        conn.set_crypto(Some(c.clone()));
        let sec = Security {
            session: Some(c),
            encrypt,
            force_sign: false,
        };
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        // Large: received directly (plain) or decrypted directly (sealed).
        let t = spawn_read_into(&conn, sec.clone(), 300_000, 300_000);
        let inc = server.next().await;
        let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 5);
        h.session_id = 0x55;
        let body = ReadResponse {
            data: Bytes::from(payload.clone()),
            ..Default::default()
        };
        server.send(vec![encode_message(&h, &body).unwrap()], sign, encrypt);
        let (data, direct) = t.await.unwrap().unwrap();
        assert!(
            direct,
            "sign={sign} encrypt={encrypt}: not received directly"
        );
        assert_eq!(data, payload);
        assert_eq!(
            conn.shared
                .direct_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "plain READs are received, sealed ones decrypted, straight into the buffer"
        );
        // Small: regular path, destination handed back untouched.
        let t = spawn_read_into(&conn, sec.clone(), 100, 4096);
        let inc = server.next().await;
        let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 1);
        h.session_id = 0x55;
        let small = ReadResponse {
            data: Bytes::from_static(b"small"),
            ..Default::default()
        };
        server.send(vec![encode_message(&h, &small).unwrap()], sign, encrypt);
        let (data, direct) = t.await.unwrap().unwrap();
        assert!(!direct);
        assert_eq!(&data[..], b"small");
        // Errors take the regular path too.
        let t = spawn_read_into(&conn, sec.clone(), 300_000, 300_000);
        let inc = server.next().await;
        let mut h = resp(inc.msgs[0].header(), NtStatus::END_OF_FILE, 1);
        h.session_id = 0x55;
        server.send(
            vec![encode_error_message(&h, &ErrorResponse::default()).unwrap()],
            sign,
            encrypt,
        );
        let shared = conn.shared.clone();
        let e = t.await.unwrap().unwrap_err();
        assert_eq!(
            e.kind(),
            ErrorKind::Io,
            "END_OF_FILE arrives as a regular message"
        );
        assert!(!shared.is_dead());
        assert_eq!(shared.credits.outstanding(), 0);
    }
}

#[tokio::test]
async fn tampered_direct_reads_are_rejected() {
    let k = keys();
    for encrypt in [false, true] {
        let (conn, mut server) = pair(Some(&k), None, None).await;
        handshake(&conn, &mut server, 64).await;
        let c = crypto(&k, true, encrypt);
        conn.set_crypto(Some(c.clone()));
        let sec = Security {
            session: Some(c),
            encrypt,
            force_sign: false,
        };
        let t = spawn_read_into(&conn, sec, 200_000, 200_000);
        let inc = server.next().await;
        let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 5);
        h.session_id = 0x55;
        let body = ReadResponse {
            data: Bytes::from(vec![1u8; 200_000]),
            ..Default::default()
        };
        let mut m = encode_message(&h, &body).unwrap();
        let wire = if encrypt {
            let b = server
                .encryptor
                .as_ref()
                .unwrap()
                .encrypt_messages(0x55, &[m])
                .unwrap();
            OutgoingFrame::from_bytes(b.freeze()).unwrap().to_vec()
        } else {
            server.signer.as_ref().unwrap().sign(&mut m).unwrap();
            OutgoingFrame::from_messages([m]).unwrap().to_vec()
        };
        let mut wire = wire;
        let n = wire.len();
        wire[n - 10] ^= 0x40; // inside the data
        let _ = server.tx.send(Out::Frame(wire));
        let e = t.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Protocol, "encrypt={encrypt}: {e}");
        assert!(conn.is_dead());
    }
}

/// [MS-SMB2] §3.2.5.1.3: on a signing session the response must carry the
/// request's SessionId and a valid signature. A man in the middle that
/// zeroes the SessionId of an unsigned (forged) response must not get it
/// accepted — neither on the regular path nor on the direct READ path.
#[tokio::test]
async fn forged_session_id_does_not_bypass_signature_checks() {
    let k = keys();
    for (len, cap) in [(10u32, 4096usize), (200_000, 200_000)] {
        let (conn, mut server) = pair(Some(&k), None, None).await;
        handshake(&conn, &mut server, 64).await;
        let c = crypto(&k, true, false);
        conn.set_crypto(Some(c.clone()));
        let sec = Security {
            session: Some(c),
            encrypt: false,
            force_sign: false,
        };
        let t = spawn_read_into(&conn, sec, len, cap);
        let inc = server.next().await;
        let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 5);
        h.session_id = 0; // forged: "no session", so "no signature needed"
        let body = ReadResponse {
            data: Bytes::from(vec![7u8; len as usize]),
            ..Default::default()
        };
        server.send(vec![encode_message(&h, &body).unwrap()], false, false);
        let e = t
            .await
            .unwrap()
            .expect_err("forged unsigned response accepted");
        assert_eq!(e.kind(), ErrorKind::Protocol, "len={len}: {e}");
        assert!(conn.is_dead());
    }
}

/// A sealed READ response whose caller has gone away must still be
/// authenticated: the reader routes it by an unauthenticated peek, so
/// discarding it unchecked would accept forged frames (and their credit
/// grants) on an encrypted session.
#[tokio::test]
async fn sealed_reads_of_dropped_callers_are_still_authenticated() {
    let k = keys();
    let (conn, mut server) = pair(Some(&k), None, None).await;
    handshake(&conn, &mut server, 64).await;
    let c = crypto(&k, false, true);
    conn.set_crypto(Some(c.clone()));
    let sec = Security {
        session: Some(c),
        encrypt: true,
        force_sign: false,
    };
    // A second READ keeps a destination registered, so the reader keeps
    // peeking at encrypted frames.
    let keep = spawn_read_into(&conn, sec.clone(), 200_000, 200_000);
    let keep_req = server.next().await;
    let t = spawn_read_into(&conn, sec, 200_000, 200_000);
    let inc = server.next().await;
    t.abort();
    let _ = t.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut h = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 5);
    h.session_id = 0x55;
    let body = ReadResponse {
        data: Bytes::from(vec![1u8; 200_000]),
        ..Default::default()
    };
    let m = encode_message(&h, &body).unwrap();
    let b = server
        .encryptor
        .as_ref()
        .unwrap()
        .encrypt_messages(0x55, &[m])
        .unwrap();
    let mut wire = OutgoingFrame::from_bytes(b.freeze()).unwrap().to_vec();
    let n = wire.len();
    wire[n - 10] ^= 0x40; // break the tag check
    let _ = server.tx.send(Out::Frame(wire));
    let e = tokio::time::timeout(Duration::from_secs(5), keep)
        .await
        .expect("tampered frame went unnoticed")
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::ConnectionFailed, "{e}");
    assert!(conn.is_dead());
    drop(keep_req);
}

/// A standalone CREATE on tree 7 (no related CLOSE in its chain).
fn create_msg(session_id: u64) -> EncodedMessage {
    let r = crate::ops::read_open_req("f.txt", fsfast_smb_proto::fscc::ShareAccess::empty());
    let h = crate::session::header_for(&r, session_id, 7, true);
    encode_message(&h, &r).unwrap()
}

fn create_resp(req: &Header, fid: FileId) -> EncodedMessage {
    let body = fsfast_smb_proto::msg::CreateResponse {
        file_id: fid,
        end_of_file: 5,
        ..Default::default()
    };
    encode_message(&resp(req, NtStatus::SUCCESS, 1), &body).unwrap()
}

/// The next request frame, or `None` if nothing arrives within `ms`.
async fn next_within(server: &mut Server, ms: u64) -> Option<Incoming> {
    tokio::time::timeout(Duration::from_millis(ms), server.rx.recv())
        .await
        .ok()
        .flatten()
}

fn assert_close_of(inc: &Incoming, fid: FileId) {
    let h = inc.msgs[0].header();
    assert_eq!(h.command, Command::CLOSE, "expected a CLOSE");
    assert_eq!(h.tree_id(), Some(7));
    let c: fsfast_smb_proto::msg::CloseRequest = inc.msgs[0].decode().unwrap();
    assert_eq!(c.file_id, fid);
}

#[tokio::test]
async fn abandoned_create_that_succeeds_is_closed() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let r = conn
        .shared
        .send(vec![create_msg(0)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    drop(r);
    let fid = FileId::new(0x1234, 0x5678);
    server.send(vec![create_resp(inc.msgs[0].header(), fid)], false, false);
    let close = server.next().await;
    assert_close_of(&close, fid);
    assert!(!conn.is_dead());
}

#[tokio::test]
async fn create_delivered_but_never_consumed_is_closed() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let r = conn
        .shared
        .send(vec![create_msg(0)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    let fid = FileId::new(9, 10);
    server.send(vec![create_resp(inc.msgs[0].header(), fid)], false, false);
    // The response reaches the caller's channel, then the caller goes away
    // without reading it.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(r);
    let close = server.next().await;
    assert_close_of(&close, fid);
}

#[tokio::test]
async fn abandoned_compound_create_with_close_is_not_closed_twice() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let mut b = CompoundBuilder::new();
    let req = crate::ops::read_open_req("f.txt", fsfast_smb_proto::fscc::ShareAccess::empty());
    b.push(crate::session::header_for(&req, 0, 7, true), &req)
        .unwrap();
    let close = fsfast_smb_proto::msg::CloseRequest {
        flags: fsfast_smb_proto::msg::CloseFlags::empty(),
        file_id: FileId::RELATED,
    };
    b.push_related(crate::session::header_for(&close, 0, 7, true), &close)
        .unwrap();
    let r = conn
        .shared
        .send(b.finish(), &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    drop(r);
    let fid = FileId::new(3, 4);
    let ch = *inc.msgs[1].header();
    let close_resp = encode_message(
        &resp(&ch, NtStatus::SUCCESS, 1),
        &fsfast_smb_proto::msg::CloseResponse::default(),
    )
    .unwrap();
    let mut out = CompoundBuilder::new();
    out.push_encoded(create_resp(inc.msgs[0].header(), fid));
    out.push_encoded(close_resp);
    server.send(out.finish(), false, false);
    assert!(
        next_within(&mut server, 200).await.is_none(),
        "the compound's own CLOSE already closed the handle"
    );
}

#[tokio::test]
async fn abandoned_request_is_cancelled_when_the_interim_arrives_later() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let r = conn
        .shared
        .send(vec![create_msg(0)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    let req = *inc.msgs[0].header();
    // The caller goes away before the server says STATUS_PENDING.
    drop(r);
    let mut ih = resp(&req, NtStatus::PENDING, 1);
    ih.id = HeaderId::Async { async_id: 42 };
    server.send(
        vec![encode_error_message(&ih, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    let cancel = server.next().await;
    let ch = cancel.msgs[0].header();
    assert_eq!(ch.command, Command::CANCEL);
    assert_eq!(ch.async_id(), Some(42));
    assert_eq!(ch.message_id, req.message_id);
    // The CREATE completes anyway (the cancel came too late): its async
    // final response carries no TreeId, the CLOSE still targets tree 7.
    let fid = FileId::new(5, 6);
    let mut fh = resp(&req, NtStatus::SUCCESS, 0);
    fh.id = HeaderId::Async { async_id: 42 };
    let fin = encode_message(
        &fh,
        &fsfast_smb_proto::msg::CreateResponse {
            file_id: fid,
            ..Default::default()
        },
    )
    .unwrap();
    server.send(vec![fin], false, false);
    let close = server.next().await;
    assert_close_of(&close, fid);
    assert!(!conn.is_dead());
}

fn close_msg(fid: FileId) -> EncodedMessage {
    let body = fsfast_smb_proto::msg::CloseRequest {
        flags: fsfast_smb_proto::msg::CloseFlags::empty(),
        file_id: fid,
    };
    let h = crate::session::header_for(&body, 0, 7, true);
    encode_message(&h, &body).unwrap()
}

/// V-TLA-004: a CLOSE must complete even when nobody waits for its answer
/// (background CLOSEs from `close_detached`/`close_orphan` drop their
/// `Response` at once). Neither the interim of an already-abandoned CLOSE
/// nor dropping the caller after the interim may CANCEL it: a cancelled
/// CLOSE leaves the handle open on the server.
#[tokio::test]
async fn abandoned_async_close_is_never_cancelled() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    // 1. The caller leaves before the interim (the background-CLOSE case).
    let r = conn
        .shared
        .send(vec![close_msg(FileId::new(1, 2))], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    let req = *inc.msgs[0].header();
    assert_eq!(req.command, Command::CLOSE);
    drop(r);
    let mut ih = resp(&req, NtStatus::PENDING, 1);
    ih.id = HeaderId::Async { async_id: 77 };
    server.send(
        vec![encode_error_message(&ih, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    assert!(
        next_within(&mut server, 200).await.is_none(),
        "an orphaned async CLOSE must not be CANCELled"
    );
    let mut fh = resp(&req, NtStatus::SUCCESS, 0);
    fh.id = HeaderId::Async { async_id: 77 };
    server.send(
        vec![encode_message(&fh, &fsfast_smb_proto::msg::CloseResponse::default()).unwrap()],
        false,
        false,
    );
    // 2. The caller leaves after the interim.
    let r = conn
        .shared
        .send(vec![close_msg(FileId::new(3, 4))], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    let req = *inc.msgs[0].header();
    let mut ih = resp(&req, NtStatus::PENDING, 1);
    ih.id = HeaderId::Async { async_id: 78 };
    server.send(
        vec![encode_error_message(&ih, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(r);
    assert!(
        next_within(&mut server, 200).await.is_none(),
        "dropping the caller of an async CLOSE must not CANCEL it"
    );
    let mut fh = resp(&req, NtStatus::SUCCESS, 0);
    fh.id = HeaderId::Async { async_id: 78 };
    server.send(
        vec![encode_message(&fh, &fsfast_smb_proto::msg::CloseResponse::default()).unwrap()],
        false,
        false,
    );
    // The connection still works and no credit was lost.
    let shared = conn.shared.clone();
    let t = tokio::spawn(async move {
        let r = shared
            .send(vec![echo_msg(1)], &Security::none())
            .await
            .unwrap();
        recv_all(r).await.unwrap()
    });
    let inc = server.next().await;
    server.send(vec![echo_resp(inc.msgs[0].header(), 1)], false, false);
    t.await.unwrap();
    assert!(!conn.is_dead());
    assert_eq!(conn.shared.credits.window(), 10);
}

#[tokio::test]
async fn multi_credit_requires_the_servers_large_mtu_capability() {
    let (conn, _server) = pair(None, None, None).await;
    assert!(conn.shared.multi_credit());
    let (conn2, _server2) = pair(None, None, None).await;
    let mut n = conn2.neg().clone();
    n.server_capabilities = fsfast_smb_proto::Capabilities::empty();
    // `set_negotiated` only stores the first value of `negotiated`; the
    // multi-credit flag follows the latest call.
    conn2.set_negotiated(n);
    assert!(
        !conn2.shared.multi_credit(),
        "a 3.1.1 server without SMB2_GLOBAL_CAP_LARGE_MTU"
    );
}

/// A handle context on the fake server: tree 7, session 0x55 without signing
/// or encryption, after a handshake granting `credits`.
async fn handle_ctx(credits: u16) -> (crate::client::Ctx, Server) {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, credits).await;
    let live = Arc::new(crate::client::Live::for_test(
        conn,
        crypto(&keys(), false, false),
    ));
    let tree = Arc::new(crate::session::Tree {
        tree_id: 7,
        encrypt: false,
        share: "data".into(),
        flags: fsfast_smb_proto::msg::ShareFlags::empty(),
        maximal_access: fsfast_smb_proto::fscc::AccessMask::empty(),
    });
    (crate::client::Ctx { live, tree }, server)
}

fn shape() -> crate::handle::IoShape {
    crate::handle::IoShape {
        chunk: 64 << 10,
        inflight: 4,
    }
}

fn write_handle(
    ctx: &crate::client::Ctx,
    fid: FileId,
    undo: crate::handle::Undo,
) -> crate::handle::SmbWriteHandle {
    crate::handle::SmbWriteHandle::new(
        ctx.clone(),
        fid,
        "f.bin".into(),
        shape(),
        0,
        undo,
        Arc::new(fsfast_engine::stats::Stats::new()),
        Box::new(|| Box::pin(async { Ok(()) })),
    )
}

/// Use up the whole credit window with an ECHO the server has not answered.
async fn occupy_window(
    ctx: &crate::client::Ctx,
    server: &mut Server,
) -> (Header, Vec<crate::conn::Response>) {
    let r = ctx
        .live
        .conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    (*inc.msgs[0].header(), r)
}

/// V-TLA-001: a read handle's `close()` cancelled while it waits for credits
/// (nothing sent yet) must leave the CLOSE to `Drop`, not leak the FileId.
#[tokio::test]
async fn cancelled_read_handle_close_before_send_still_closes_the_file() {
    use fsfast_core::ReadHandle;
    let (ctx, mut server) = handle_ctx(1).await;
    let (echo, _r) = occupy_window(&ctx, &mut server).await;
    let fid = FileId::new(0xF2, 0xF2);
    let h = crate::handle::SmbReadHandle::new(
        ctx.clone(),
        fid,
        fsfast_core::FileInfo::file("f.bin", 5),
        shape(),
        Arc::new(fsfast_engine::stats::Stats::new()),
    );
    // The window is in use: close() suspends in the credit acquire and is
    // cancelled there.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), h.close())
            .await
            .is_err()
    );
    drop(h);
    // Credits come back: the CLOSE must now go out.
    server.send(vec![echo_resp(&echo, 1)], false, false);
    let close = next_within(&mut server, 1000)
        .await
        .expect("the cancelled close() leaked the server handle");
    assert_close_of(&close, fid);
}

/// V-TLA-001: the same for a write handle's `close()`.
#[tokio::test]
async fn cancelled_write_handle_close_before_send_still_closes_the_file() {
    use fsfast_core::WriteHandle;
    let (ctx, mut server) = handle_ctx(1).await;
    let (echo, _r) = occupy_window(&ctx, &mut server).await;
    let fid = FileId::new(0xF3, 0xF3);
    let mut h = write_handle(&ctx, fid, crate::handle::Undo::Delete);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), h.close())
            .await
            .is_err()
    );
    drop(h);
    server.send(vec![echo_resp(&echo, 1)], false, false);
    let close = next_within(&mut server, 1000)
        .await
        .expect("the cancelled close() leaked the server handle");
    assert_close_of(&close, fid);
}

/// V-TLA-001: a write handle's `abort()` cancelled during its SET_INFO
/// (truncate) round trip must not leak the FileId either.
#[tokio::test]
async fn cancelled_write_handle_abort_during_truncate_still_closes_the_file() {
    use fsfast_core::WriteHandle;
    let (ctx, mut server) = handle_ctx(1).await;
    let fid = FileId::new(0xF4, 0xF4);
    let mut h = write_handle(&ctx, fid, crate::handle::Undo::Truncate(0));
    let mut abort = Box::pin(h.abort());
    let set_info = tokio::select! {
        _ = &mut abort => panic!("abort finished without a SET_INFO reply"),
        inc = server.next() => inc,
    };
    let sh = *set_info.msgs[0].header();
    assert_eq!(sh.command, Command::SET_INFO);
    // The caller gives up while the truncate is in flight.
    drop(abort);
    drop(h);
    server.send(
        vec![
            encode_error_message(
                &resp(&sh, NtStatus::ACCESS_DENIED, 1),
                &ErrorResponse::default(),
            )
            .unwrap(),
        ],
        false,
        false,
    );
    let close = next_within(&mut server, 1000)
        .await
        .expect("the cancelled abort() leaked the server handle");
    assert_close_of(&close, fid);
}

/// V-TLA-002: a session expiry reported to TREE_CONNECT (the first request
/// on a share after the server expired the session) must kill the connection
/// carrying the dead session and retry on a fresh one, exactly like an expiry
/// reported to any later request. Before the fix `Client::run` returned the
/// TREE_CONNECT error before its session checks, so the expired session
/// stayed in the slot and every later tree connect on it failed the same way.
#[tokio::test]
async fn session_expiry_at_tree_connect_kills_the_connection_and_retries() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 8).await;
    let live = Arc::new(crate::client::Live::for_test(
        conn,
        crypto(&keys(), false, false),
    ));
    // Reconnects go to a closed port, so the retry fails fast and visibly.
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut opts = fsfast_core::Options::new();
    opts.insert("host".into(), fsfast_core::Value::Str("127.0.0.1".into()));
    opts.insert("port".into(), fsfast_core::Value::Int(closed.into()));
    opts.insert("connections".into(), fsfast_core::Value::Int(1));
    opts.insert(
        "register_session_retries".into(),
        fsfast_core::Value::Int(0),
    );
    let cfg = crate::config::SmbConfig::from_options(opts).unwrap();
    let client = crate::client::Client::new(cfg);
    client.install_for_test(live.clone());

    let c = client.clone();
    let op = tokio::spawn(async move {
        let p = crate::config::SmbPath::parse("/data/f").unwrap();
        c.run(&p, true, |_ctx| async { Ok(()) }).await
    });
    let inc = server.next().await;
    let h = inc.msgs[0].header();
    assert_eq!(h.command, Command::TREE_CONNECT);
    server.send(
        vec![
            encode_error_message(
                &resp(h, NtStatus::NETWORK_SESSION_EXPIRED, 1),
                &ErrorResponse::default(),
            )
            .unwrap(),
        ],
        false,
        false,
    );
    let err = tokio::time::timeout(Duration::from_secs(10), op)
        .await
        .expect("run did not finish")
        .unwrap()
        .unwrap_err();
    assert!(
        live.conn.is_dead(),
        "the connection with the expired session must be killed (error: {err})"
    );
    // NETWORK_SESSION_EXPIRED itself maps to ConnectionFailed, so the kind
    // alone does not show the retry: the error must come from the reconnect
    // (TCP refused, no NTSTATUS), not be the raw expiry.
    assert_eq!(
        err.kind(),
        ErrorKind::ConnectionFailed,
        "run must retry on a fresh connection, got: {err}"
    );
    assert_ne!(
        crate::client::status_of(&err),
        Some(NtStatus::NETWORK_SESSION_EXPIRED),
        "run must retry on a fresh connection instead of returning the expiry, got: {err}"
    );
}

/// Answer the TREE_CONNECT in `inc` with a disk share on `tree_id`.
fn tree_connect_ok(server: &Server, inc: &Incoming, tree_id: u32) {
    let h = inc.msgs[0].header();
    assert_eq!(h.command, Command::TREE_CONNECT);
    let mut rh = resp(h, NtStatus::SUCCESS, 1);
    rh.set_tree_id(tree_id);
    let body = fsfast_smb_proto::msg::tree::TreeConnectResponse {
        share_type: fsfast_smb_proto::msg::tree::ShareType::DISK,
        ..Default::default()
    };
    server.send(vec![encode_message(&rh, &body).unwrap()], false, false);
}

/// V-TLA-003: a `NETWORK_NAME_DELETED` answering a request sent on an old
/// TreeId must not forget the newer tree another caller already connected.
/// Two operations run on tree 1 when the server disconnects it. The first
/// fails, reconnects the share (tree 2) and succeeds. The second then gets
/// its own, stale, `NETWORK_NAME_DELETED` for tree 1: it must retry on tree
/// 2. Before the fix it removed tree 2 from the map and sent a third
/// TREE_CONNECT, leaking tree 2 on the server (`Client::close` only
/// disconnects the trees in the map).
#[tokio::test]
async fn stale_name_deleted_keeps_the_newer_tree() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 8).await;
    let live = Arc::new(crate::client::Live::for_test(
        conn,
        crypto(&keys(), false, false),
    ));
    let mut opts = fsfast_core::Options::new();
    opts.insert("host".into(), fsfast_core::Value::Str("127.0.0.1".into()));
    opts.insert("connections".into(), fsfast_core::Value::Int(1));
    let cfg = crate::config::SmbConfig::from_options(opts).unwrap();
    let client = crate::client::Client::new(cfg);
    client.install_for_test(live.clone());

    let name_deleted = || Err::<u32, _>(NtStatus::NETWORK_NAME_DELETED.to_error(Some("/data/f")));

    // B: holds its request on tree 1 until released, then gets the
    // (by then stale) NETWORK_NAME_DELETED.
    let (in_flight_tx, mut in_flight_rx) = mpsc::unbounded_channel::<()>();
    let release = Arc::new(tokio::sync::Notify::new());
    let (c, rel) = (client.clone(), release.clone());
    let b = tokio::spawn(async move {
        let p = crate::config::SmbPath::parse("/data/f").unwrap();
        c.run(&p, true, |ctx| {
            let (tx, rel) = (in_flight_tx.clone(), rel.clone());
            async move {
                if ctx.tree.tree_id != 1 {
                    return Ok(ctx.tree.tree_id);
                }
                let _ = tx.send(());
                rel.notified().await;
                name_deleted()
            }
        })
        .await
    });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 1);
    in_flight_rx.recv().await.unwrap();

    // A: on tree 1 too, fails first and reconnects the share as tree 2.
    let c = client.clone();
    let a = tokio::spawn(async move {
        let p = crate::config::SmbPath::parse("/data/f").unwrap();
        c.run(&p, true, |ctx| async move {
            if ctx.tree.tree_id == 1 {
                name_deleted()
            } else {
                Ok(ctx.tree.tree_id)
            }
        })
        .await
    });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 2);
    assert_eq!(a.await.unwrap().unwrap(), 2);

    // B's stale error arrives now.
    release.notify_one();
    let mut b = b;
    tokio::select! {
        r = &mut b => assert_eq!(r.unwrap().unwrap(), 2, "B must retry on tree 2"),
        inc = server.next() => panic!(
            "the stale NETWORK_NAME_DELETED dropped tree 2 and sent {:?} (tree 2 leaks)",
            inc.msgs[0].header().command
        ),
    }
}

/// A write handle's WRITE latency (the `ttfb` signal) runs from sending the
/// WRITE to its reply, not from when the handle starts waiting for it: the
/// handle only waits once its window is full or it closes, by which time
/// the reply may long have arrived (the sweep's SMB write TTFB used to
/// track chunk transmission time and contain no RTT at all).
#[tokio::test]
async fn write_latency_is_measured_from_sending_the_write() {
    use fsfast_core::WriteHandle;
    let (ctx, mut server) = handle_ctx(8).await;
    let fid = FileId::new(0xF5, 0xF5);
    let stats = Arc::new(fsfast_engine::stats::Stats::new());
    let mut h = crate::handle::SmbWriteHandle::new(
        ctx.clone(),
        fid,
        "f.bin".into(),
        shape(),
        0,
        crate::handle::Undo::Delete,
        stats.clone(),
        Box::new(|| Box::pin(async { Ok(()) })),
    );
    // One whole chunk: sent at once, not waited for.
    h.write(Bytes::from(vec![1u8; 64 << 10])).await.unwrap();
    let w = server.next().await;
    let wh = *w.msgs[0].header();
    assert_eq!(wh.command, Command::WRITE);
    // The server takes 300 ms to answer; the reply then sits until close.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let body = fsfast_smb_proto::msg::WriteResponse {
        count: 64 << 10,
        remaining: 0,
    };
    server.send(
        vec![encode_message(&resp(&wh, NtStatus::SUCCESS, 1), &body).unwrap()],
        false,
        false,
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut close = Box::pin(h.close());
    let c = tokio::select! {
        r = &mut close => panic!("close finished without a CLOSE reply: {r:?}"),
        inc = server.next() => inc,
    };
    assert_close_of(&c, fid);
    let ch = *c.msgs[0].header();
    server.send(
        vec![
            encode_message(
                &resp(&ch, NtStatus::SUCCESS, 1),
                &fsfast_smb_proto::msg::CloseResponse::default(),
            )
            .unwrap(),
        ],
        false,
        false,
    );
    close.await.unwrap();
    let s = stats.snapshot();
    let ttfb = s.ttfb(fsfast_engine::OpKind::Write);
    assert_eq!(ttfb.count, 1, "{s:?}");
    assert!(
        (300_000..500_000).contains(&ttfb.min_us),
        "WRITE latency {} us, expected the server's 300 ms",
        ttfb.min_us
    );
}

/// Answer a CREATE + CLOSE compound (`stat`) in one frame.
fn stat_reply(server: &Server, inc: &Incoming, status: NtStatus) {
    let ch = *inc.msgs[0].header();
    let xh = *inc.msgs[1].header();
    assert_eq!(ch.command, Command::CREATE);
    assert_eq!(xh.command, Command::CLOSE);
    let first = if status == NtStatus::SUCCESS {
        create_resp(&ch, FileId::new(0xF6, 0xF6))
    } else {
        encode_error_message(&resp(&ch, status, 1), &ErrorResponse::default()).unwrap()
    };
    let close = if status == NtStatus::SUCCESS {
        encode_message(
            &resp(&xh, NtStatus::SUCCESS, 1),
            &fsfast_smb_proto::msg::CloseResponse::default(),
        )
        .unwrap()
    } else {
        encode_error_message(&resp(&xh, status, 1), &ErrorResponse::default()).unwrap()
    };
    let mut b = CompoundBuilder::new();
    b.push_encoded(first);
    b.push_encoded(close);
    server.send(b.finish(), false, false);
}

/// `recv_all_timed` takes a frame's TTFB from the reader task's arrival
/// stamp, not from when the caller polls the responses: the server answers
/// 100 ms after the send and the caller collects the reply 300 ms later, so
/// the TTFB is ~100 ms, not ~400 ms.
#[tokio::test]
async fn frame_ttfb_is_stamped_on_arrival_not_when_collected() {
    let (conn, mut server) = pair(None, None, None).await;
    handshake(&conn, &mut server, 10).await;
    let r = conn
        .shared
        .send(vec![echo_msg(1)], &Security::none())
        .await
        .unwrap();
    let inc = server.next().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.send(vec![echo_resp(inc.msgs[0].header(), 1)], false, false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (msgs, ttfb) = crate::conn::recv_all_timed(r).await.unwrap();
    assert_eq!(msgs.len(), 1);
    let t = ttfb.expect("no TTFB");
    assert!(
        (Duration::from_millis(100)..Duration::from_millis(300)).contains(&t),
        "TTFB {t:?}, expected the server's 100 ms (collected after 400 ms)"
    );
}

/// A metadata compound's time to first byte runs from sending it to its
/// reply, not from the start of the operation: here the operation first
/// waits 300 ms for credits, then the server takes 250 ms to answer. The
/// sweep's network check needs a per-op TTFB for SMB `info`/`ls` (W5, W5d,
/// W6); a NotFound answer is still a reply and counts too.
#[tokio::test]
async fn metadata_compound_ttfb_is_measured_from_sending_it() {
    let (ctx, mut server) = handle_ctx(2).await;
    let stats = Arc::new(fsfast_engine::stats::Stats::new());
    for status in [NtStatus::SUCCESS, NtStatus::OBJECT_NAME_NOT_FOUND] {
        stats.reset();
        // The window is busy: the stat compound (charge 2) waits.
        let (echo, _r) = occupy_window(&ctx, &mut server).await;
        let op = {
            let (ctx, stats) = (ctx.clone(), stats.clone());
            tokio::spawn(async move {
                let p = crate::config::SmbPath::parse("/data/f.txt").unwrap();
                crate::ttfb::measure(&stats, fsfast_engine::OpKind::Info, async {
                    crate::ops::stat(&ctx, &p).await
                })
                .await
            })
        };
        assert!(next_within(&mut server, 300).await.is_none());
        server.send(vec![echo_resp(&echo, 1)], false, false);
        let inc = server.next().await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        stat_reply(&server, &inc, status);
        let r = op.await.unwrap();
        assert_eq!(r.is_ok(), status == NtStatus::SUCCESS, "{:?}", r.err());
        let s = stats.snapshot();
        let ttfb = s.ttfb(fsfast_engine::OpKind::Info);
        assert_eq!(ttfb.count, 1, "{status:?}: {s:?}");
        assert!(
            (250_000..450_000).contains(&ttfb.min_us),
            "{status:?}: TTFB {} us, expected the server's 250 ms",
            ttfb.min_us
        );
        let lat = s.latency(fsfast_engine::OpKind::Info);
        assert_eq!(lat.count, 1);
        assert!(
            lat.min_us >= 540_000,
            "{status:?}: op latency {} us covers the credit wait",
            lat.min_us
        );
        assert_eq!(s.requests, 1);
    }
}

/// Like F-a0-020 for SFTP: concurrent `read_at` calls on one handle
/// (fsfast-py's direct `cat_file` fans a large read out by the filesystem's
/// 64, not by the handle's `max_inflight`) share the handle's `max_inflight`
/// READ budget, so the option stays a ceiling (owner decision 8) and the
/// READs cannot take the whole credit window from other operations on the
/// connection. The server holds every READ until none arrived for 50 ms,
/// then answers all of them: the number held is what was outstanding.
#[tokio::test]
async fn concurrent_read_at_calls_share_the_max_inflight_budget() {
    use fsfast_core::ReadHandle;
    const CHUNK: usize = 64 << 10;
    const INFLIGHT: usize = 4;
    let size = 2 * 4 * CHUNK + 4 * CHUNK;
    let content: Vec<u8> = (0..size as u32).map(|i| (i % 251) as u8).collect();
    let (ctx, mut server) = handle_ctx(512).await;
    let fid = FileId::new(0xF7, 0xF7);
    let h = Arc::new(crate::handle::SmbReadHandle::new(
        ctx.clone(),
        fid,
        fsfast_core::FileInfo::file("f.bin", size as u64),
        crate::handle::IoShape {
            chunk: CHUNK,
            inflight: INFLIGHT,
        },
        Arc::new(fsfast_engine::stats::Stats::new()),
    ));
    // Two pipelined calls of 4 chunks and four single-READ calls: 12 READs.
    let calls: Vec<(usize, usize)> = (0..2)
        .map(|i| (i * 4 * CHUNK, 4 * CHUNK))
        .chain((0..4).map(|i| (8 * CHUNK + i * CHUNK, CHUNK)))
        .collect();
    let tasks: Vec<_> = calls
        .iter()
        .map(|&(off, len)| {
            let h = h.clone();
            tokio::spawn(async move { h.read_at(off as u64, len).await })
        })
        .collect();
    let mut answered = 0;
    let mut peak = 0;
    // 2 × 4 + 4 × 1 = 12 READs in all.
    while answered < 12 {
        let mut held = vec![server.next().await];
        while let Some(inc) = next_within(&mut server, 50).await {
            held.push(inc);
        }
        let n: usize = held.iter().map(|i| i.msgs.len()).sum();
        peak = peak.max(n);
        for inc in held {
            for m in &inc.msgs {
                let rh = *m.header();
                assert_eq!(rh.command, Command::READ);
                let r: ReadRequest = m.decode().unwrap();
                let off = r.offset as usize;
                let end = (off + r.length as usize).min(size);
                let mut hdr = resp(&rh, NtStatus::SUCCESS, 1);
                hdr.session_id = 0x55;
                let body = ReadResponse {
                    data: Bytes::copy_from_slice(&content[off..end]),
                    ..Default::default()
                };
                server.send(vec![encode_message(&hdr, &body).unwrap()], false, false);
                answered += 1;
            }
        }
    }
    for (t, &(off, len)) in tasks.into_iter().zip(&calls) {
        let got = t.await.unwrap().unwrap();
        assert_eq!(&got[..], &content[off..off + len], "read_at({off}, {len})");
    }
    assert_eq!(answered, 12);
    assert!(
        peak <= INFLIGHT,
        "{peak} READs were outstanding at once, max_inflight is {INFLIGHT}"
    );
    assert!(peak >= 2, "the reads were not pipelined at all: {peak}");
}

/// A connection to the fake server on which `negotiated` was selected out
/// of `offered`, with a signing session, and the configuration to connect
/// trees on it.
async fn negotiated_live(
    negotiated: Dialect,
    offered: &[Dialect],
) -> (Arc<crate::client::Live>, Server, crate::config::SmbConfig) {
    let k = keys();
    let (conn, mut server) = pair_as(Some(&k), None, None, negotiated, offered).await;
    handshake(&conn, &mut server, 8).await;
    let c = crypto(&k, false, false);
    conn.set_crypto(Some(c.clone()));
    let live = Arc::new(crate::client::Live::for_test(conn, c));
    let mut opts = fsfast_core::Options::new();
    opts.insert("host".into(), fsfast_core::Value::Str("127.0.0.1".into()));
    let cfg = crate::config::SmbConfig::from_options(opts).unwrap();
    (live, server, cfg)
}

const ALL_DIALECTS: [Dialect; 5] = [
    Dialect::SMB_2_0_2,
    Dialect::SMB_2_1,
    Dialect::SMB_3_0,
    Dialect::SMB_3_0_2,
    Dialect::SMB_3_1_1,
];

/// The signed VALIDATE_NEGOTIATE_INFO request that must follow the tree
/// connect.
async fn expect_validate_negotiate(server: &mut Server) -> Incoming {
    let inc = next_within(server, 2_000)
        .await
        .expect("the client must validate the negotiation");
    let h = inc.msgs[0].header();
    assert_eq!(h.command, Command::IOCTL);
    assert!(h.is_signed(), "the validation request is signed");
    server
        .signer
        .as_ref()
        .unwrap()
        .verify(inc.msgs[0].bytes())
        .expect("client signature");
    inc
}

// spec: MS-SMB2:3.2.5.5:1, MS-SMB2:3.2.5.14.12:2
// [MS-SMB2] 3.2.5.5 "Receiving an SMB2 TREE_CONNECT Response": a client
// whose highest dialect is 3.x validates the negotiation whenever the
// connection's dialect is not 3.1.1, so also when it was negotiated down to
// 2.x, which is what a man in the middle that strips the 3.x dialects
// produces. 3.2.5.14.12 "Handling a Validate Negotiate Info Response": the
// server's Dialect must be the connection's; otherwise the connection is
// terminated.
#[tokio::test]
async fn a_downgrade_to_smb2_is_detected() {
    use fsfast_smb_proto::msg::FsctlData as _;
    for negotiated in [Dialect::SMB_2_0_2, Dialect::SMB_2_1] {
        let (live, mut server, cfg) = negotiated_live(negotiated, &ALL_DIALECTS).await;
        let l = live.clone();
        let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
        let inc = server.next().await;
        tree_connect_ok(&server, &inc, 7);
        let inc = expect_validate_negotiate(&mut server).await;
        // The real server supports 3.1.1 and says so.
        let body = fsfast_smb_proto::msg::IoctlResponse {
            ctl_code: fsfast_smb_proto::msg::fsctl::VALIDATE_NEGOTIATE_INFO,
            file_id: FileId::RELATED,
            input: Bytes::new(),
            output: fsfast_smb_proto::msg::ValidateNegotiateInfoResponse {
                capabilities: fsfast_smb_proto::Capabilities::LARGE_MTU,
                guid: Guid::default(),
                security_mode: SecurityMode::SIGNING_ENABLED,
                dialect: Dialect::SMB_3_1_1,
            }
            .to_bytes()
            .unwrap(),
            flags: 0,
        };
        let mut rh = resp(inc.msgs[0].header(), NtStatus::SUCCESS, 1);
        rh.set_tree_id(7);
        server.send(vec![encode_message(&rh, &body).unwrap()], true, false);
        let e = op.await.unwrap().unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Protocol, "{negotiated}: {e}");
        assert!(!e.is_retryable(), "{negotiated}: {e}");
        assert!(
            live.conn.is_dead(),
            "{negotiated}: the connection is terminated"
        );
    }
}

// spec: MS-SMB2:3.2.5.14.12:1
// [MS-SMB2] 3.2.5.14.12: a validation response that is neither signed nor
// encrypted terminates the connection (anyone could have written it).
#[tokio::test]
async fn an_unsigned_validation_response_terminates_the_connection() {
    let (live, mut server, cfg) = negotiated_live(Dialect::SMB_2_1, &ALL_DIALECTS).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 7);
    let inc = expect_validate_negotiate(&mut server).await;
    let mut rh = resp(inc.msgs[0].header(), NtStatus::NOT_SUPPORTED, 1);
    rh.set_tree_id(7);
    server.send(
        vec![encode_error_message(&rh, &ErrorResponse::default()).unwrap()],
        false,
        false,
    );
    let e = op.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Protocol, "{e}");
    assert!(live.conn.is_dead());
}

// spec: none
// What servers that predate the FSCTL do (they answer the signed request
// with a signed NOT_SUPPORTED), and what a client without 3.x does: neither
// may cost a working connection.
#[tokio::test]
async fn honest_smb2_servers_and_smb2_only_clients_keep_working() {
    // An SMB 2.1 server that does not know the FSCTL.
    let (live, mut server, cfg) = negotiated_live(Dialect::SMB_2_1, &ALL_DIALECTS).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 7);
    let inc = expect_validate_negotiate(&mut server).await;
    let mut rh = resp(inc.msgs[0].header(), NtStatus::NOT_SUPPORTED, 1);
    rh.set_tree_id(7);
    server.send(
        vec![encode_error_message(&rh, &ErrorResponse::default()).unwrap()],
        true,
        false,
    );
    assert_eq!(op.await.unwrap().unwrap().tree_id, 7);
    assert!(!live.conn.is_dead());

    // A client that offers no 3.x dialect has nothing to be downgraded
    // from: no validation request.
    let (live, mut server, cfg) =
        negotiated_live(Dialect::SMB_2_1, &[Dialect::SMB_2_0_2, Dialect::SMB_2_1]).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 7);
    assert_eq!(op.await.unwrap().unwrap().tree_id, 7);
    assert!(next_within(&mut server, 200).await.is_none());

    // SMB 3.1.1 is protected by the preauth integrity hash instead.
    let (live, mut server, cfg) = negotiated_live(Dialect::SMB_3_1_1, &ALL_DIALECTS).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    tree_connect_ok(&server, &inc, 7);
    assert_eq!(op.await.unwrap().unwrap().tree_id, 7);
    assert!(next_within(&mut server, 200).await.is_none());
}

// spec: MS-SMB2:3.2.4.2.4:1
// [MS-SMB2] 3.2.4.2.4 "Connecting to the Share": on 3.1.1 the TREE_CONNECT
// of an authenticated, unencrypted session is signed even when the session
// does not require signing (3.3.5.7: the server disconnects otherwise).
#[tokio::test]
async fn tree_connect_is_signed_on_smb311_without_required_signing() {
    let (live, mut server, cfg) = negotiated_live(Dialect::SMB_3_1_1, &ALL_DIALECTS).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    let h = inc.msgs[0].header();
    assert_eq!(h.command, Command::TREE_CONNECT);
    assert!(h.is_signed(), "the TREE_CONNECT must be signed");
    server
        .signer
        .as_ref()
        .unwrap()
        .verify(inc.msgs[0].bytes())
        .expect("client signature");
    tree_connect_ok(&server, &inc, 7);
    assert_eq!(op.await.unwrap().unwrap().tree_id, 7);

    // Below 3.1.1 nothing asks for it: unsigned unless signing is required.
    let (live, mut server, cfg) =
        negotiated_live(Dialect::SMB_2_1, &[Dialect::SMB_2_0_2, Dialect::SMB_2_1]).await;
    let l = live.clone();
    let op = tokio::spawn(async move { l.tree(&cfg, "data").await });
    let inc = server.next().await;
    assert!(!inc.msgs[0].header().is_signed());
    tree_connect_ok(&server, &inc, 7);
    assert_eq!(op.await.unwrap().unwrap().tree_id, 7);
}

// spec: MS-SMB2:3.3.5.2.7.2:1
// [MS-SMB2] 3.3.5.2.7.2 "Handling Compounded Related Requests": when an
// operation of a related chain fails, the server fails the following ones
// that need its FileId with the same error, the CLOSE included. The handle
// the CREATE opened is then still open, so the client closes it with a
// request of its own.
#[tokio::test]
async fn a_close_that_failed_with_its_chain_is_sent_again() {
    let (ctx, mut server) = handle_ctx(64).await;
    let fid = FileId::new(0xF9, 0xF9);
    let op = {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let p = crate::config::SmbPath::parse("/data/f.txt").unwrap();
            crate::ops::read_small(
                &ctx,
                &p,
                fsfast_smb_proto::fscc::ShareAccess::empty(),
                0,
                10,
            )
            .await
            .map(|_| ())
        })
    };
    let inc = server.next().await;
    let cmds: Vec<Command> = inc.msgs.iter().map(|m| m.header().command).collect();
    assert_eq!(cmds, [Command::CREATE, Command::READ, Command::CLOSE]);
    let failed = |m: &RawMessage| {
        encode_error_message(
            &resp(m.header(), NtStatus::ACCESS_DENIED, 1),
            &ErrorResponse::default(),
        )
        .unwrap()
    };
    let mut b = CompoundBuilder::new();
    b.push_encoded(create_resp(inc.msgs[0].header(), fid));
    b.push_encoded(failed(&inc.msgs[1]));
    b.push_encoded(failed(&inc.msgs[2]));
    server.send(b.finish(), false, false);

    let inc = next_within(&mut server, 2_000)
        .await
        .expect("the handle must be closed");
    assert_close_of(&inc, fid);
    server.send(
        vec![
            encode_message(
                &resp(inc.msgs[0].header(), NtStatus::SUCCESS, 1),
                &fsfast_smb_proto::msg::CloseResponse::default(),
            )
            .unwrap(),
        ],
        false,
        false,
    );
    let e = op.await.unwrap().unwrap_err();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied, "{e}");

    // A chain whose CLOSE succeeded sends nothing more.
    let op = {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let p = crate::config::SmbPath::parse("/data/f.txt").unwrap();
            crate::ops::stat(&ctx, &p).await.map(|_| ())
        })
    };
    let inc = server.next().await;
    stat_reply(&server, &inc, NtStatus::SUCCESS);
    op.await.unwrap().unwrap();
    assert!(next_within(&mut server, 200).await.is_none());
}
