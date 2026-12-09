//! SMB2/3 targets (`fsfast-smb-proto`): framing, headers, every message
//! body, compound chains, error responses, FSCC/FSCTL structures, the
//! transform (encryption) and compression headers, NTLM, SPNEGO and DER.
//!
//! Oracles: no panic; bounded allocation; and, for every structure that
//! decodes, `decode(encode(decode(x))) == decode(x)` (the decoded value
//! survives a re-encode). Structure-aware round trips (`smb_roundtrip`)
//! build values from the input and check `decode(encode(v)) == v`.

use arbitrary::{Result as AResult, Unstructured};
use bytes::{Bytes, BytesMut};
use std::fmt::Debug;

use fsfast_smb_proto::auth::der::DerReader;
use fsfast_smb_proto::auth::ntlm::{
    AuthenticateMessage, AvPair, AvPairs, ChallengeMessage, NegotiateFlags, NegotiateMessage,
    NtlmVersion,
};
use fsfast_smb_proto::auth::spnego::{NegState, NegTokenInit, NegTokenResp, NegotiationToken};
use fsfast_smb_proto::auth::{Authenticator, NtlmClient, NtlmCredentials, SpnegoClient};
use fsfast_smb_proto::compound::{CompoundBuilder, split_compound};
use fsfast_smb_proto::crypto::compression::CompressedPayload;
use fsfast_smb_proto::crypto::{
    Cipher, CompressionTransform, Signer, SigningAlgorithm, SmbCipher, TransformHeader,
};
use fsfast_smb_proto::framing::FrameDecoder;
use fsfast_smb_proto::fscc::*;
use fsfast_smb_proto::header::{Command, Header, HeaderFlags, HeaderId};
use fsfast_smb_proto::msg::*;
use fsfast_smb_proto::types::{Capabilities, Dialect, FileId, SecurityMode};
use fsfast_smb_proto::{Guid, NtStatus, Utf16Name};

use crate::alloc::{Budget, check};

fn header_for<M: Message>() -> Header {
    let mut h = Header::request(M::COMMAND);
    h.message_id = 42;
    h.session_id = 7;
    if M::RESPONSE {
        h.flags = HeaderFlags::SERVER_TO_REDIR;
    }
    h
}

/// `decode(encode(m)) == m` for a value that was itself decoded (encoding
/// may legitimately refuse a value; decoding what was encoded may not
/// fail or change it).
fn reencode<M: Message + PartialEq + Debug>(m: &M) {
    let Ok(enc) = encode_message(&header_for::<M>(), m) else {
        return;
    };
    let raw = RawMessage::parse(enc.into_contiguous().freeze())
        .expect("an encoded message parses as a RawMessage");
    let again: M = raw
        .decode()
        .unwrap_or_else(|e| panic!("re-decoding an encoded {m:?} failed: {e}"));
    assert_eq!(&again, m, "decode(encode(m)) != m");
}

fn decode_as<M: Message + PartialEq + Debug>(raw: &RawMessage) {
    if let Ok(m) = raw.decode::<M>() {
        reencode(&m);
    }
    let _ = raw.into_result::<M>();
}

macro_rules! decode_all_types {
    ($raw:expr) => {{
        let raw = $raw;
        decode_as::<NegotiateRequest>(raw);
        decode_as::<NegotiateResponse>(raw);
        decode_as::<SessionSetupRequest>(raw);
        decode_as::<SessionSetupResponse>(raw);
        decode_as::<LogoffRequest>(raw);
        decode_as::<LogoffResponse>(raw);
        decode_as::<TreeConnectRequest>(raw);
        decode_as::<TreeConnectResponse>(raw);
        decode_as::<TreeDisconnectRequest>(raw);
        decode_as::<TreeDisconnectResponse>(raw);
        decode_as::<CreateRequest>(raw);
        decode_as::<CreateResponse>(raw);
        decode_as::<CloseRequest>(raw);
        decode_as::<CloseResponse>(raw);
        decode_as::<FlushRequest>(raw);
        decode_as::<FlushResponse>(raw);
        decode_as::<ReadRequest>(raw);
        decode_as::<ReadResponse>(raw);
        decode_as::<WriteRequest>(raw);
        decode_as::<WriteResponse>(raw);
        decode_as::<LockRequest>(raw);
        decode_as::<LockResponse>(raw);
        decode_as::<IoctlRequest>(raw);
        decode_as::<IoctlResponse>(raw);
        decode_as::<CancelRequest>(raw);
        decode_as::<EchoRequest>(raw);
        decode_as::<EchoResponse>(raw);
        decode_as::<QueryDirectoryRequest>(raw);
        decode_as::<QueryDirectoryResponse>(raw);
        decode_as::<ChangeNotifyRequest>(raw);
        decode_as::<ChangeNotifyResponse>(raw);
        decode_as::<QueryInfoRequest>(raw);
        decode_as::<QueryInfoResponse>(raw);
        decode_as::<SetInfoRequest>(raw);
        decode_as::<SetInfoResponse>(raw);
        decode_as::<OplockBreakNotification>(raw);
        decode_as::<OplockBreakAck>(raw);
        decode_as::<OplockBreakResponse>(raw);
        decode_as::<LeaseBreakNotification>(raw);
        decode_as::<LeaseBreakAck>(raw);
        decode_as::<LeaseBreakResponse>(raw);
    }};
}

/// Everything a client does with a received message.
fn inspect_message(raw: &RawMessage) {
    let _ = raw.status();
    let _ = raw.command();
    let _ = raw.is_error_response();
    if let Ok(e) = raw.decode_error() {
        let _ = e.symlink();
        let _ = e.share_redirect();
        let _ = e.required_buffer_size();
        let _ = e.default_data();
        // Error responses re-encode to the same structure.
        let mut h = *raw.header();
        h.flags |= HeaderFlags::SERVER_TO_REDIR;
        if let Ok(enc) = encode_error_message(&h, &e) {
            let again = RawMessage::parse(enc.into_contiguous().freeze()).unwrap();
            assert_eq!(again.decode_error().unwrap(), e, "error response re-encode");
        }
    }
    let _ = BreakMessage::decode(raw);
    decode_all_types!(raw);
}

/// `smb_frame`: a byte stream from the server. The first byte picks the
/// chunk size the stream arrives in; the rest goes through the streaming
/// frame decoder, compound splitting and every message decoder.
pub fn smb_frame(data: &[u8]) {
    check("smb_frame", data.len(), Budget::DEFAULT, || {
        let Some((&c, stream)) = data.split_first() else {
            return 0;
        };
        let chunk = usize::from(c).max(1);
        let _ = Header::decode(stream);
        if let Ok(h) = Header::decode(stream) {
            // Header round trip (ASYNC_COMMAND is derived from the id form).
            let again = Header::decode(&h.to_bytes()).unwrap();
            assert_eq!(
                again,
                Header {
                    flags: h.wire_flags(),
                    ..h
                }
            );
        }
        // The stream as one already-deframed message chain.
        for m in split_compound(Bytes::copy_from_slice(stream))
            .take(64)
            .flatten()
        {
            inspect_message(&m);
        }
        // The stream through the transport framer.
        let mut dec = FrameDecoder::with_max_frame_len(1 << 20);
        let mut buf = BytesMut::new();
        let mut frames = 0usize;
        'outer: for part in stream.chunks(chunk) {
            buf.extend_from_slice(part);
            loop {
                match dec.decode(&mut buf) {
                    Ok(Some(f)) => {
                        frames += 1;
                        assert!(frames <= stream.len(), "more frames than bytes");
                        for m in split_compound(f.freeze()).take(64).flatten() {
                            inspect_message(&m);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break 'outer,
                }
            }
        }
        0
    });
}

/// `smb_message`: one message body. The first byte selects the message
/// type (its header is synthesised so the body decoder is reached), the
/// rest is the body.
pub fn smb_message(data: &[u8]) {
    check("smb_message", data.len(), Budget::DEFAULT, || {
        let Some((&sel, body)) = data.split_first() else {
            return 0;
        };
        macro_rules! pick {
            ($($t:ty),+ $(,)?) => {{
                let table: &[fn(&[u8])] = &[$(|b: &[u8]| {
                    let mut msg = header_for::<$t>().to_bytes().to_vec();
                    msg.extend_from_slice(b);
                    let raw = RawMessage::parse(Bytes::from(msg)).unwrap();
                    decode_as::<$t>(&raw);
                    inspect_message(&raw);
                }),+];
                table[usize::from(sel) % table.len()](body);
            }};
        }
        pick!(
            NegotiateRequest,
            NegotiateResponse,
            SessionSetupRequest,
            SessionSetupResponse,
            TreeConnectRequest,
            TreeConnectResponse,
            CreateRequest,
            CreateResponse,
            CloseRequest,
            CloseResponse,
            ReadRequest,
            ReadResponse,
            WriteRequest,
            WriteResponse,
            LockRequest,
            IoctlRequest,
            IoctlResponse,
            QueryDirectoryRequest,
            QueryDirectoryResponse,
            ChangeNotifyRequest,
            ChangeNotifyResponse,
            QueryInfoRequest,
            QueryInfoResponse,
            SetInfoRequest,
            OplockBreakNotification,
            LeaseBreakNotification,
            LeaseBreakAck,
            LeaseBreakResponse,
            EchoRequest,
            FlushRequest,
            LogoffRequest,
            TreeDisconnectRequest,
        );
        0
    });
}

fn info_idempotent<T: InfoClass + PartialEq + Debug>(data: &[u8]) {
    if let Ok(v) = T::decode(data)
        && let Ok(enc) = v.to_bytes()
    {
        let again = T::decode(&enc).unwrap_or_else(|e| panic!("re-decode {v:?}: {e}"));
        assert_eq!(again, v, "FSCC info class re-encode");
    }
}

fn fsctl_idempotent<T: FsctlData + PartialEq + Debug>(data: &[u8]) {
    if let Ok(v) = T::decode(data)
        && let Ok(enc) = v.to_bytes()
    {
        let again = T::decode(&enc).unwrap_or_else(|e| panic!("re-decode {v:?}: {e}"));
        assert_eq!(again, v, "FSCTL structure re-encode");
    }
}

const DIR_CLASSES: [FileInfoClass; 7] = [
    FileInfoClass::DIRECTORY,
    FileInfoClass::FULL_DIRECTORY,
    FileInfoClass::BOTH_DIRECTORY,
    FileInfoClass::ID_BOTH_DIRECTORY,
    FileInfoClass::ID_FULL_DIRECTORY,
    FileInfoClass::ID_EXTD_DIRECTORY,
    FileInfoClass::NAMES,
];

/// `smb_fscc`: FSCC information classes, directory listings, change
/// notifications, network interfaces, DFS referrals, symlink error data
/// and copychunk/validate-negotiate structures. The first byte selects the
/// structure.
pub fn smb_fscc(data: &[u8]) {
    check("smb_fscc", data.len(), Budget::DEFAULT, || {
        let Some((&sel, d)) = data.split_first() else {
            return 0;
        };
        match sel % 12 {
            0 => {
                info_idempotent::<FileBasicInformation>(d);
                info_idempotent::<FileStandardInformation>(d);
                info_idempotent::<FileInternalInformation>(d);
                info_idempotent::<FileEaInformation>(d);
                info_idempotent::<FileAccessInformation>(d);
                info_idempotent::<FilePositionInformation>(d);
                info_idempotent::<FileModeInformation>(d);
                info_idempotent::<FileAlignmentInformation>(d);
                info_idempotent::<FileEndOfFileInformation>(d);
                info_idempotent::<FileAllocationInformation>(d);
                info_idempotent::<FileNetworkOpenInformation>(d);
                info_idempotent::<FileAttributeTagInformation>(d);
                info_idempotent::<FileDispositionInformation>(d);
                info_idempotent::<FileDispositionInformationEx>(d);
                info_idempotent::<FileIdInformation>(d);
            }
            1 => {
                info_idempotent::<FileAllInformation>(d);
                info_idempotent::<FileNameInformation>(d);
                info_idempotent::<FileStreamInformation>(d);
            }
            2 => {
                info_idempotent::<FileRenameInformation>(d);
                info_idempotent::<FileRenameInformationEx>(d);
                info_idempotent::<FileLinkInformation>(d);
            }
            3 => {
                info_idempotent::<FileFsSizeInformation>(d);
                info_idempotent::<FileFsFullSizeInformation>(d);
                info_idempotent::<FileFsAttributeInformation>(d);
                info_idempotent::<FileFsVolumeInformation>(d);
                info_idempotent::<FileFsDeviceInformation>(d);
                info_idempotent::<FileFsSectorSizeInformation>(d);
            }
            4..=5 => {
                let class = DIR_CLASSES[usize::from(sel / 12) % DIR_CLASSES.len()];
                let buf = Bytes::copy_from_slice(d);
                let Ok(it) = DirectoryEntries::new(class, buf) else {
                    return 0;
                };
                let mut entries = Vec::new();
                for (n, e) in it.enumerate() {
                    // Each entry consumes input: a chain cannot yield more
                    // entries than there are bytes.
                    assert!(n <= d.len(), "directory iterator does not terminate");
                    match e {
                        Ok(e) => entries.push(e),
                        Err(_) => break,
                    }
                }
                let mut enc = BytesMut::new();
                if encode_directory_entries(class, &entries, &mut enc).is_ok() {
                    let again: Vec<DirEntry> = DirectoryEntries::new(class, enc.freeze())
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap_or_else(|e| panic!("re-decode directory entries: {e}"));
                    assert_eq!(again.len(), entries.len());
                    for (a, b) in again.iter().zip(&entries) {
                        assert_eq!(a.file_name, b.file_name, "directory entry name re-encode");
                        assert_eq!(a.file_index, b.file_index);
                        assert_eq!(a.end_of_file, b.end_of_file);
                    }
                }
            }
            6 => {
                if let Ok(v) = decode_notify_information(d) {
                    let mut b = BytesMut::new();
                    if encode_notify_information(&v, &mut b).is_ok() {
                        assert_eq!(
                            decode_notify_information(&b).unwrap(),
                            v,
                            "notify re-encode"
                        );
                    }
                }
            }
            7 => {
                if let Ok(v) = decode_network_interfaces(d) {
                    let mut b = BytesMut::new();
                    encode_network_interfaces(&v, &mut b);
                    assert_eq!(
                        decode_network_interfaces(&b).unwrap(),
                        v,
                        "interfaces re-encode"
                    );
                }
            }
            8 => {
                let _ = DfsReferralRequest::decode(d);
                let _ = DfsReferralRequestEx::decode(d);
                if let Ok(v) = DfsReferralResponse::decode(d)
                    && let Ok(enc) = v.to_bytes()
                {
                    let _ = DfsReferralResponse::decode(&enc)
                        .unwrap_or_else(|e| panic!("re-decode DFS referral {v:?}: {e}"));
                }
            }
            9 => {
                if let Ok(v) = SymlinkErrorResponse::decode(d) {
                    let _ = v.is_relative();
                    let mut b = BytesMut::new();
                    if v.encode(&mut b).is_ok() {
                        assert_eq!(SymlinkErrorResponse::decode(&b).unwrap(), v);
                    }
                }
                if let Ok(v) = ShareRedirect::decode(d) {
                    let mut b = BytesMut::new();
                    if v.encode(&mut b).is_ok() {
                        assert_eq!(ShareRedirect::decode(&b).unwrap(), v);
                    }
                }
            }
            _ => {
                fsctl_idempotent::<ValidateNegotiateInfoRequest>(d);
                fsctl_idempotent::<ValidateNegotiateInfoResponse>(d);
                fsctl_idempotent::<SrvRequestResumeKeyResponse>(d);
                fsctl_idempotent::<SrvCopyChunkCopy>(d);
                fsctl_idempotent::<SrvCopyChunkResponse>(d);
            }
        }
        0
    });
}

/// `smb_auth`: NTLM messages, AV pairs, SPNEGO tokens and raw DER, then
/// the NTLM and SPNEGO client state machines fed the input as server
/// tokens.
pub fn smb_auth(data: &[u8]) {
    check("smb_auth", data.len(), Budget::DEFAULT, || {
        if let Ok(v) = AvPairs::decode(data) {
            let mut enc = Vec::new();
            if v.encode(&mut enc).is_ok() {
                assert_eq!(AvPairs::decode(&enc).unwrap(), v, "AV pairs re-encode");
            }
            let _ = v.timestamp();
            let _ = v.flags();
            let _ = v.get_string(1);
        }
        if let Ok(mut v) = NegotiateMessage::decode(data)
            && let Ok(enc) = v.encode()
        {
            // The encoder derives the OEM_*_SUPPLIED bits from the fields
            // (decode ignores them), so compare with them normalised.
            v.flags
                .set(NegotiateFlags::OEM_DOMAIN_SUPPLIED, v.domain.is_some());
            v.flags.set(
                NegotiateFlags::OEM_WORKSTATION_SUPPLIED,
                v.workstation.is_some(),
            );
            assert_eq!(
                NegotiateMessage::decode(&enc).unwrap(),
                v,
                "NTLM NEGOTIATE re-encode"
            );
        }
        // As for AUTHENTICATE below: the encoder writes Unicode only.
        if let Ok(mut v) = ChallengeMessage::decode(data)
            && v.flags.contains(NegotiateFlags::UNICODE)
            && let Ok(enc) = v.encode()
        {
            // A short (pre-VERSION) message decodes without a version; the
            // encoder always writes the VERSION field.
            if v.version.is_none() && v.flags.contains(NegotiateFlags::VERSION) {
                v.version = Some(NtlmVersion::from_bytes([0; 8]));
            }
            assert_eq!(
                ChallengeMessage::decode(&enc).unwrap(),
                v,
                "NTLM CHALLENGE re-encode"
            );
        }
        // The encoder writes Unicode only (the client refuses non-Unicode
        // servers), so only Unicode messages round-trip.
        if let Ok(mut v) = AuthenticateMessage::decode(data)
            && v.flags.contains(NegotiateFlags::UNICODE)
            && let Ok(enc) = v.encode()
        {
            // An old-layout message (payload before offset 88) decodes
            // without VERSION/MIC; the encoder always writes the 88-byte
            // header, with a zero VERSION when the flag is set.
            if v.version.is_none() && v.flags.contains(NegotiateFlags::VERSION) {
                v.version = Some(NtlmVersion::from_bytes([0; 8]));
            }
            assert_eq!(
                AuthenticateMessage::decode(&enc).unwrap(),
                v,
                "NTLM AUTHENTICATE re-encode"
            );
        }
        match NegotiationToken::decode(data) {
            Ok(NegotiationToken::Init(t)) => {
                let enc = t.encode();
                assert_eq!(
                    NegotiationToken::decode(&enc).unwrap(),
                    NegotiationToken::Init(t),
                    "SPNEGO NegTokenInit re-encode"
                );
            }
            Ok(NegotiationToken::Resp(t)) => {
                let enc = t.encode();
                assert_eq!(
                    NegotiationToken::decode(&enc).unwrap(),
                    NegotiationToken::Resp(t),
                    "SPNEGO NegTokenResp re-encode"
                );
            }
            Err(_) => {}
        }
        let mut r = DerReader::new(data);
        let mut n = 0;
        while !r.is_empty() && r.read().is_ok() {
            n += 1;
            assert!(n <= data.len(), "DER reader does not advance");
        }
        let mut ntlm = NtlmClient::new(NtlmCredentials::new("u", "p"));
        let _ = ntlm.step(&[]);
        let _ = ntlm.step(data);
        let mut sp = SpnegoClient::ntlm(NtlmCredentials::new("u", "p"));
        for _ in 0..3 {
            let _ = sp.step(data);
        }
        0
    });
}

fn cipher_of(i: u8) -> Cipher {
    [
        Cipher::Aes128Ccm,
        Cipher::Aes128Gcm,
        Cipher::Aes256Ccm,
        Cipher::Aes256Gcm,
    ][usize::from(i) % 4]
}

/// `smb_transform`: the encryption transform header, decryption with
/// fixed keys (which must reject, not panic), signature verification, the
/// compression transform (parse, re-encode, decompress) and an
/// encrypt/decrypt round trip of the input.
pub fn smb_transform(data: &[u8]) {
    check("smb_transform", data.len(), Budget::DEFAULT, || {
        let mut produced = 0usize;
        if let Ok(h) = TransformHeader::decode(data) {
            assert_eq!(
                TransformHeader::decode(&h.to_bytes()).unwrap(),
                h,
                "transform header"
            );
        }
        let frame = Bytes::copy_from_slice(data);
        if let Ok(t) = CompressionTransform::parse(&frame) {
            let _ = t.original_size();
            let mut enc = BytesMut::new();
            if t.encode(&mut enc).is_ok() {
                assert_eq!(
                    CompressionTransform::parse(&enc.freeze()).unwrap(),
                    t,
                    "compression transform re-encode"
                );
            }
            if let Ok(out) = t.decompress() {
                produced = out.len();
            }
        }
        let c = cipher_of(data.first().copied().unwrap_or(0));
        let key = SmbCipher::new(c, &[7u8; 32][..c.key_len()]).unwrap();
        let _ = key.decrypt_in_place(BytesMut::from(data));
        let mut out = vec![0u8; data.len()];
        let _ = key.decrypt_into(data, &mut out);
        for alg in [
            SigningAlgorithm::HmacSha256,
            SigningAlgorithm::AesCmac,
            SigningAlgorithm::AesGmac,
        ] {
            let s = Signer::new(alg, &[3u8; 16]).unwrap();
            let _ = s.verify(data);
        }
        // Round trip: the input as plaintext (in up to three parts).
        let (a, rest) = data.split_at(data.len() / 3);
        let (b, cc) = rest.split_at(rest.len() / 2);
        let frame = key.encrypt(0x1234, &[a, b, cc]).unwrap();
        let (h, p) = key.decrypt_in_place(frame).unwrap();
        assert_eq!(h.session_id, 0x1234);
        assert_eq!(&p[..], data, "decrypt(encrypt(x)) != x");
        produced
    });
}

// ---------------------------------------------------------------------------
// Structure-aware round trips.

fn bytes(u: &mut Unstructured<'_>, max: usize) -> AResult<Bytes> {
    let n = u.int_in_range(0..=max)?;
    Ok(Bytes::copy_from_slice(u.bytes(n.min(u.len()))?))
}

fn name(u: &mut Unstructured<'_>) -> AResult<String> {
    // Printable names without NUL (a terminator in places).
    let s: String = u.arbitrary()?;
    Ok(s.chars().filter(|&c| c != '\0').take(40).collect())
}

fn ft(u: &mut Unstructured<'_>) -> AResult<FileTime> {
    Ok(FileTime(u.arbitrary()?))
}

fn file_id(u: &mut Unstructured<'_>) -> AResult<FileId> {
    Ok(FileId::new(u.arbitrary()?, u.arbitrary()?))
}

fn round_trip<M: Message + PartialEq + Debug>(m: &M) {
    let enc = encode_message(&header_for::<M>(), m)
        .unwrap_or_else(|e| panic!("encoding {m:?} failed: {e}"));
    let raw = RawMessage::parse(enc.into_contiguous().freeze()).unwrap();
    let d: M = raw
        .decode()
        .unwrap_or_else(|e| panic!("decoding encoded {m:?} failed: {e}"));
    assert_eq!(&d, m, "decode(encode(m)) != m");
}

fn negotiate_context(u: &mut Unstructured<'_>) -> AResult<NegotiateContext> {
    Ok(match u.int_in_range(0..=7)? {
        0 => NegotiateContext::PreauthIntegrity {
            hash_algorithms: (0..u.int_in_range(0..=3)?)
                .map(|_| u.arbitrary().map(HashAlgorithm))
                .collect::<AResult<_>>()?,
            salt: bytes(u, 40)?,
        },
        1 => NegotiateContext::Encryption {
            ciphers: (0..u.int_in_range(0..=4)?)
                .map(|_| u.arbitrary().map(CipherId))
                .collect::<AResult<_>>()?,
        },
        2 => NegotiateContext::Compression {
            flags: u.arbitrary()?,
            algorithms: (0..u.int_in_range(0..=4)?)
                .map(|_| u.arbitrary().map(CompressionAlgorithm))
                .collect::<AResult<_>>()?,
        },
        3 => NegotiateContext::NetName(name(u)?),
        4 => NegotiateContext::Transport {
            flags: u.arbitrary()?,
        },
        5 => NegotiateContext::RdmaTransform {
            transform_ids: (0..u.int_in_range(0..=3)?)
                .map(|_| u.arbitrary().map(RdmaTransformId))
                .collect::<AResult<_>>()?,
        },
        6 => NegotiateContext::Signing {
            algorithms: (0..u.int_in_range(0..=3)?)
                .map(|_| u.arbitrary().map(SigningAlgorithmId))
                .collect::<AResult<_>>()?,
        },
        _ => {
            let mut t: u16 = u.arbitrary()?;
            if [1, 2, 3, 5, 6, 7, 8].contains(&t) {
                t = 0x100;
            }
            NegotiateContext::Unknown {
                context_type: t,
                data: bytes(u, 20)?,
            }
        }
    })
}

fn lease(u: &mut Unstructured<'_>) -> AResult<Lease> {
    Ok(if u.arbitrary()? {
        Lease::V1 {
            key: u.arbitrary()?,
            state: LeaseState::from_bits_retain(u.arbitrary()?),
            flags: u.arbitrary()?,
            duration: u.arbitrary()?,
        }
    } else {
        Lease::V2 {
            key: u.arbitrary()?,
            state: LeaseState::from_bits_retain(u.arbitrary()?),
            flags: u.arbitrary()?,
            duration: u.arbitrary()?,
            parent_key: u.arbitrary()?,
            epoch: u.arbitrary()?,
        }
    })
}

fn create_request_context(u: &mut Unstructured<'_>) -> AResult<CreateRequestContext> {
    Ok(match u.int_in_range(0..=9)? {
        0 => CreateRequestContext::DurableHandleRequest,
        1 => CreateRequestContext::DurableHandleReconnect {
            file_id: file_id(u)?,
        },
        2 => CreateRequestContext::DurableHandleRequestV2 {
            timeout: u.arbitrary()?,
            flags: u.arbitrary()?,
            create_guid: Guid(u.arbitrary()?),
        },
        3 => CreateRequestContext::DurableHandleReconnectV2 {
            file_id: file_id(u)?,
            create_guid: Guid(u.arbitrary()?),
            flags: u.arbitrary()?,
        },
        4 => CreateRequestContext::QueryMaximalAccess {
            timestamp: if u.arbitrary()? { Some(ft(u)?) } else { None },
        },
        5 => CreateRequestContext::QueryOnDiskId,
        6 => CreateRequestContext::RequestLease(lease(u)?),
        7 => CreateRequestContext::AllocationSize(u.arbitrary()?),
        8 => CreateRequestContext::TimewarpToken(ft(u)?),
        _ => {
            // Names of 5..16 bytes cannot be mistaken for a known one.
            let n = u.int_in_range(5..=16)?;
            let mut nm = u.bytes(n.min(u.len()))?.to_vec();
            nm.resize(n, b'x');
            CreateRequestContext::Raw {
                name: Bytes::from(nm),
                data: bytes(u, 40)?,
            }
        }
    })
}

fn create_response_context(u: &mut Unstructured<'_>) -> AResult<CreateResponseContext> {
    Ok(match u.int_in_range(0..=5)? {
        0 => CreateResponseContext::DurableHandleResponse,
        1 => CreateResponseContext::DurableHandleResponseV2 {
            timeout: u.arbitrary()?,
            flags: u.arbitrary()?,
        },
        2 => CreateResponseContext::MaximalAccess {
            query_status: NtStatus(u.arbitrary()?),
            maximal_access: AccessMask::from_bits_retain(u.arbitrary()?),
        },
        3 => CreateResponseContext::OnDiskId {
            disk_file_id: u.arbitrary()?,
            volume_id: u.arbitrary()?,
        },
        4 => CreateResponseContext::Lease(lease(u)?),
        _ => {
            let n = u.int_in_range(5..=16)?;
            let mut nm = u.bytes(n.min(u.len()))?.to_vec();
            nm.resize(n, b'x');
            CreateResponseContext::Raw {
                name: Bytes::from(nm),
                data: bytes(u, 40)?,
            }
        }
    })
}

fn dir_entry(u: &mut Unstructured<'_>) -> AResult<DirEntry> {
    Ok(DirEntry {
        file_index: u.arbitrary()?,
        creation_time: ft(u)?,
        last_access_time: ft(u)?,
        last_write_time: ft(u)?,
        change_time: ft(u)?,
        end_of_file: u.arbitrary()?,
        allocation_size: u.arbitrary()?,
        file_attributes: FileAttributes::from_bits_retain(u.arbitrary()?),
        ea_size: u.arbitrary()?,
        short_name: if u.arbitrary()? {
            Some(Utf16Name::from_wire(bytes(u, 24)?))
        } else {
            None
        },
        file_id: u.arbitrary()?,
        file_id_128: u.arbitrary()?,
        reparse_point_tag: u.arbitrary()?,
        file_name: Utf16Name::from_wire(bytes(u, 40)?),
    })
}

fn roundtrip_one(u: &mut Unstructured<'_>) -> AResult<()> {
    match u.int_in_range(0..=11)? {
        0 => {
            let flags: u32 = u.arbitrary()?;
            let is_async: bool = u.arbitrary()?;
            let a: u64 = u.arbitrary()?;
            let id = if is_async {
                HeaderId::Async { async_id: a }
            } else {
                HeaderId::Sync {
                    process_id: (a >> 32) as u32,
                    tree_id: a as u32,
                }
            };
            let h = Header {
                credit_charge: u.arbitrary()?,
                status: NtStatus(u.arbitrary()?),
                command: Command(u.arbitrary()?),
                credits: u.arbitrary()?,
                flags: HeaderFlags::from_bits_retain(flags & !HeaderFlags::ASYNC_COMMAND.bits()),
                next_command: u.arbitrary()?,
                message_id: u.arbitrary()?,
                id,
                session_id: u.arbitrary()?,
                signature: u.arbitrary()?,
            };
            let d = Header::decode(&h.to_bytes()).unwrap();
            assert_eq!(
                Header {
                    flags: h.wire_flags(),
                    ..h
                },
                d
            );
        }
        1 => {
            let ctx: Vec<NegotiateContext> = (0..u.int_in_range(0..=5)?)
                .map(|_| negotiate_context(u))
                .collect::<AResult<_>>()?;
            let mut dialects: Vec<Dialect> = (0..u.int_in_range(0..=6)?)
                .map(|_| u.arbitrary().map(Dialect))
                .collect::<AResult<_>>()?;
            if !ctx.is_empty() && !dialects.contains(&Dialect::SMB_3_1_1) {
                dialects.push(Dialect::SMB_3_1_1);
            }
            round_trip(&NegotiateRequest {
                security_mode: SecurityMode::from_bits_retain(u.arbitrary()?),
                capabilities: Capabilities::from_bits_retain(u.arbitrary()?),
                client_guid: Guid(u.arbitrary()?),
                dialects,
                negotiate_contexts: ctx.clone(),
            });
            let dialect = if ctx.is_empty() {
                Dialect(u.arbitrary()?)
            } else {
                Dialect::SMB_3_1_1
            };
            let ctx = if dialect == Dialect::SMB_3_1_1 {
                ctx
            } else {
                vec![]
            };
            round_trip(&NegotiateResponse {
                security_mode: SecurityMode::from_bits_retain(u.arbitrary()?),
                dialect_revision: dialect,
                server_guid: Guid(u.arbitrary()?),
                capabilities: Capabilities::from_bits_retain(u.arbitrary()?),
                max_transact_size: u.arbitrary()?,
                max_read_size: u.arbitrary()?,
                max_write_size: u.arbitrary()?,
                system_time: ft(u)?,
                server_start_time: ft(u)?,
                security_buffer: bytes(u, 80)?,
                negotiate_contexts: ctx,
            });
        }
        2 => {
            round_trip(&CreateRequest {
                security_flags: u.arbitrary()?,
                requested_oplock_level: OplockLevel(u.arbitrary()?),
                impersonation_level: ImpersonationLevel(u.arbitrary()?),
                smb_create_flags: u.arbitrary()?,
                desired_access: AccessMask::from_bits_retain(u.arbitrary()?),
                file_attributes: FileAttributes::from_bits_retain(u.arbitrary()?),
                share_access: ShareAccess::from_bits_retain(u.arbitrary()?),
                create_disposition: CreateDisposition(u.arbitrary()?),
                create_options: CreateOptions::from_bits_retain(u.arbitrary()?),
                name: name(u)?,
                contexts: (0..u.int_in_range(0..=6)?)
                    .map(|_| create_request_context(u))
                    .collect::<AResult<_>>()?,
            });
            round_trip(&CreateResponse {
                oplock_level: OplockLevel(u.arbitrary()?),
                flags: u.arbitrary()?,
                create_action: CreateAction(u.arbitrary()?),
                creation_time: ft(u)?,
                last_access_time: ft(u)?,
                last_write_time: ft(u)?,
                change_time: ft(u)?,
                allocation_size: u.arbitrary()?,
                end_of_file: u.arbitrary()?,
                file_attributes: FileAttributes::from_bits_retain(u.arbitrary()?),
                file_id: file_id(u)?,
                contexts: (0..u.int_in_range(0..=6)?)
                    .map(|_| create_response_context(u))
                    .collect::<AResult<_>>()?,
            });
        }
        3 => {
            let fid = file_id(u)?;
            round_trip(&ReadRequest {
                padding: u.arbitrary()?,
                flags: ReadFlags::from_bits_retain(u.arbitrary()?),
                length: u.arbitrary()?,
                offset: u.arbitrary()?,
                file_id: fid,
                minimum_count: u.arbitrary()?,
                channel: u.arbitrary()?,
                remaining_bytes: u.arbitrary()?,
                read_channel_info: bytes(u, 40)?,
            });
            round_trip(&ReadResponse {
                data_remaining: u.arbitrary()?,
                flags: u.arbitrary()?,
                data: bytes(u, 4000)?,
            });
            let use_ci: bool = u.arbitrary()?;
            let (data, ci) = if use_ci {
                (Bytes::new(), bytes(u, 40)?)
            } else {
                (bytes(u, 4000)?, Bytes::new())
            };
            round_trip(&WriteRequest {
                offset: u.arbitrary()?,
                file_id: fid,
                channel: u.arbitrary()?,
                remaining_bytes: u.arbitrary()?,
                flags: WriteFlags::from_bits_retain(u.arbitrary()?),
                write_channel_info: ci,
                data,
            });
        }
        4 => {
            let fid = file_id(u)?;
            let (input, output) = (bytes(u, 200)?, bytes(u, 200)?);
            let (ctl_code, flags) = (u.arbitrary()?, u.arbitrary()?);
            round_trip(&IoctlRequest {
                ctl_code,
                file_id: fid,
                input: input.clone(),
                output: output.clone(),
                max_input_response: u.arbitrary()?,
                max_output_response: u.arbitrary()?,
                flags,
            });
            round_trip(&IoctlResponse {
                ctl_code,
                file_id: fid,
                input,
                output,
                flags,
            });
            round_trip(&QueryDirectoryRequest {
                file_information_class: FileInfoClass(u.arbitrary()?),
                flags: QueryDirectoryFlags::from_bits_retain(u.arbitrary()?),
                file_index: u.arbitrary()?,
                file_id: fid,
                file_name: name(u)?,
                output_buffer_length: u.arbitrary()?,
            });
            round_trip(&QueryInfoRequest {
                info_type: InfoType(u.arbitrary()?),
                file_info_class: u.arbitrary()?,
                output_buffer_length: u.arbitrary()?,
                additional_information: u.arbitrary()?,
                flags: u.arbitrary()?,
                file_id: fid,
                input_buffer: bytes(u, 64)?,
            });
            round_trip(&SetInfoRequest {
                info_type: InfoType(u.arbitrary()?),
                file_info_class: u.arbitrary()?,
                additional_information: u.arbitrary()?,
                file_id: fid,
                buffer: bytes(u, 200)?,
            });
        }
        5 => {
            let ctxs: Vec<ErrorContext> = (0..u.int_in_range(0..=4)?)
                .map(|_| {
                    Ok(ErrorContext {
                        error_id: u.arbitrary()?,
                        data: bytes(u, 40)?,
                    })
                })
                .collect::<AResult<_>>()?;
            let err = if ctxs.is_empty() {
                ErrorResponse {
                    error_contexts: vec![],
                    error_data: bytes(u, 80)?,
                }
            } else {
                ErrorResponse {
                    error_contexts: ctxs,
                    error_data: Bytes::new(),
                }
            };
            let mut h = Header::request(Command::CREATE);
            h.flags = HeaderFlags::SERVER_TO_REDIR;
            h.status = NtStatus(u.arbitrary::<u32>()? | 0xC000_0000);
            let raw = RawMessage::parse(
                encode_error_message(&h, &err)
                    .unwrap()
                    .into_contiguous()
                    .freeze(),
            )
            .unwrap();
            assert!(raw.is_error_response());
            assert_eq!(raw.decode_error().unwrap(), err);
        }
        6 => {
            let class = DIR_CLASSES[u.int_in_range(0..=6)?];
            let entries: Vec<DirEntry> = (0..u.int_in_range(0..=6)?)
                .map(|_| dir_entry(u))
                .collect::<AResult<_>>()?;
            let mut buf = BytesMut::new();
            encode_directory_entries(class, &entries, &mut buf).unwrap();
            let decoded: Vec<DirEntry> = DirectoryEntries::new(class, buf.clone().freeze())
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(decoded.len(), entries.len());
            for (d, e) in decoded.iter().zip(&entries) {
                assert_eq!(d.file_name, e.file_name);
                assert_eq!(d.file_index, e.file_index);
            }
            let mut again = BytesMut::new();
            encode_directory_entries(class, &decoded, &mut again).unwrap();
            assert_eq!(again, buf);
        }
        7 => {
            let version = NtlmVersion {
                major: u.arbitrary()?,
                minor: u.arbitrary()?,
                build: u.arbitrary()?,
                revision: 15,
            };
            let flags = NegotiateFlags::from_bits_retain(u.arbitrary()?)
                | NegotiateFlags::UNICODE
                | NegotiateFlags::VERSION;
            let info = AvPairs(
                (0..u.int_in_range(0..=6)?)
                    .map(|_| {
                        Ok(AvPair {
                            id: u.int_in_range(1..=10)?,
                            value: bytes(u, 30)?.to_vec(),
                        })
                    })
                    .collect::<AResult<_>>()?,
            );
            let c = ChallengeMessage {
                flags,
                server_challenge: u.arbitrary()?,
                target_name: name(u)?,
                target_info: info,
                version: Some(version),
            };
            assert_eq!(ChallengeMessage::decode(&c.encode().unwrap()).unwrap(), c);
            let a = AuthenticateMessage {
                flags,
                lm_response: bytes(u, 30)?.to_vec(),
                nt_response: bytes(u, 100)?.to_vec(),
                domain: name(u)?,
                user: name(u)?,
                workstation: name(u)?,
                encrypted_random_session_key: bytes(u, 16)?.to_vec(),
                version: Some(version),
                mic: u.arbitrary()?,
            };
            assert_eq!(
                AuthenticateMessage::decode(&a.encode().unwrap()).unwrap(),
                a
            );
        }
        8 => {
            let oid = |u: &mut Unstructured<'_>| -> AResult<Vec<u8>> {
                let n = u.int_in_range(1..=9)?;
                (0..n).map(|_| u.int_in_range(0u8..=0x7E)).collect()
            };
            let opt = |u: &mut Unstructured<'_>, max: usize| -> AResult<Option<Vec<u8>>> {
                Ok(if u.arbitrary()? {
                    Some(bytes(u, max)?.to_vec())
                } else {
                    None
                })
            };
            let init = NegTokenInit {
                mech_types: (0..u.int_in_range(0..=4)?)
                    .map(|_| oid(u))
                    .collect::<AResult<_>>()?,
                req_flags: None,
                mech_token: opt(u, 300)?,
                hint_name: if u.arbitrary()? {
                    Some(
                        (0..u.int_in_range(0..=40)?)
                            .map(|_| u.int_in_range(0x20u8..=0x7E))
                            .collect::<AResult<_>>()?,
                    )
                } else {
                    None
                },
                mech_list_mic: opt(u, 20)?,
            };
            assert_eq!(
                NegotiationToken::decode(&init.encode()).unwrap(),
                NegotiationToken::Init(init)
            );
            let neg_state = if u.arbitrary()? {
                Some(
                    [
                        NegState::AcceptCompleted,
                        NegState::AcceptIncomplete,
                        NegState::Reject,
                        NegState::RequestMic,
                    ][u.int_in_range(0..=3)?],
                )
            } else {
                None
            };
            let resp = NegTokenResp {
                neg_state,
                supported_mech: if u.arbitrary()? { Some(oid(u)?) } else { None },
                response_token: opt(u, 300)?,
                mech_list_mic: opt(u, 20)?,
            };
            assert_eq!(
                NegotiationToken::decode(&resp.encode()).unwrap(),
                NegotiationToken::Resp(resp)
            );
        }
        9 => {
            // A compound chain: build, frame, split; every part is intact.
            let n = u.int_in_range(1..=6)?;
            let mut chain = CompoundBuilder::new();
            for i in 0..n {
                let mut h = Header::request(Command::CREATE);
                h.message_id = i as u64;
                let related = i > 0;
                macro_rules! p {
                    ($m:expr) => {
                        if related {
                            chain.push_related(h, &$m).map(|_| ())
                        } else {
                            chain.push(h, &$m).map(|_| ())
                        }
                    };
                }
                match u.int_in_range(0..=3)? {
                    0 => p!(CreateRequest {
                        name: name(u)?,
                        ..Default::default()
                    }),
                    1 => p!(WriteRequest {
                        file_id: FileId::RELATED,
                        data: bytes(u, 600)?,
                        ..Default::default()
                    }),
                    2 => p!(QueryInfoRequest::for_class::<FileNetworkOpenInformation>(
                        FileId::RELATED,
                        56
                    )),
                    _ => p!(CloseRequest {
                        file_id: FileId::RELATED,
                        ..Default::default()
                    }),
                }
                .unwrap();
            }
            let msgs = chain.finish();
            let mut frame = BytesMut::new();
            for m in &msgs {
                m.write_to(&mut frame);
            }
            let parts: Vec<RawMessage> = split_compound(frame.freeze())
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(parts.len(), msgs.len());
            for (i, (p, m)) in parts.iter().zip(&msgs).enumerate() {
                assert_eq!(p.header().message_id, i as u64);
                assert_eq!(&p.bytes()[..], &m.clone().into_contiguous()[..]);
            }
        }
        10 => {
            // Compression transform: chained NONE / Pattern_V1 payloads.
            let prefix = bytes(u, 100)?;
            let reps: u32 = u.int_in_range(0..=5000)?;
            let pattern: u8 = u.arbitrary()?;
            let raw = bytes(u, 100)?;
            let total = (prefix.len() + reps as usize + raw.len()) as u32;
            let t = CompressionTransform::Chained {
                original_compressed_segment_size: total,
                payloads: vec![
                    CompressedPayload {
                        algorithm: CompressionAlgorithm::NONE,
                        flags: 1,
                        original_payload_size: None,
                        data: prefix.clone(),
                    },
                    CompressedPayload {
                        algorithm: CompressionAlgorithm::PATTERN_V1,
                        flags: 0,
                        original_payload_size: None,
                        data: fsfast_smb_proto::crypto::compression::pattern_v1_payload(
                            pattern, reps,
                        ),
                    },
                    CompressedPayload {
                        algorithm: CompressionAlgorithm::NONE,
                        flags: 0,
                        original_payload_size: None,
                        data: raw.clone(),
                    },
                ],
            };
            let mut b = BytesMut::new();
            t.encode(&mut b).unwrap();
            let parsed = CompressionTransform::parse(&b.freeze()).unwrap();
            assert_eq!(parsed, t);
            let out = parsed.decompress().unwrap();
            let mut expected = prefix.to_vec();
            expected.extend(std::iter::repeat_n(pattern, reps as usize));
            expected.extend_from_slice(&raw);
            assert_eq!(&out[..], &expected[..]);
        }
        _ => {
            // Signing: a signed message verifies; one flipped bit does not.
            let alg = [
                SigningAlgorithm::HmacSha256,
                SigningAlgorithm::AesCmac,
                SigningAlgorithm::AesGmac,
            ][u.int_in_range(0..=2)?];
            let key: [u8; 16] = u.arbitrary()?;
            let s = Signer::new(alg, &key).unwrap();
            let mut h = Header::request(Command::WRITE);
            h.message_id = u.arbitrary()?;
            let mut m = encode_message(
                &h,
                &WriteRequest {
                    data: bytes(u, 3000)?,
                    ..Default::default()
                },
            )
            .unwrap();
            s.sign(&mut m).unwrap();
            let mut b = m.into_contiguous().to_vec();
            s.verify(&b).unwrap();
            let i = u.int_in_range(0..=b.len() - 1)?;
            b[i] ^= 1 << u.int_in_range(0..=7)?;
            assert!(s.verify(&b).is_err(), "a flipped bit was not detected");
        }
    }
    Ok(())
}

/// `smb_roundtrip`: structure-aware. The input drives the construction of
/// headers, messages with contexts, error responses, directory listings,
/// NTLM/SPNEGO tokens, compound chains, compression transforms and signed
/// messages; each must survive `decode(encode(v)) == v`.
pub fn smb_roundtrip(data: &[u8]) {
    check("smb_roundtrip", data.len(), Budget::DEFAULT, || {
        let mut u = Unstructured::new(data);
        while !u.is_empty() {
            if roundtrip_one(&mut u).is_err() {
                break;
            }
        }
        0
    });
}

/// Seed inputs: valid encodings of rich structures (offsets and lengths
/// everywhere), used to seed the corpora of the SMB targets.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    fn msg<M: Message>(m: &M) -> Vec<u8> {
        encode_message(&header_for::<M>(), m)
            .unwrap()
            .into_contiguous()
            .to_vec()
    }
    fn framed(m: Vec<u8>) -> Vec<u8> {
        let mut out = vec![64u8];
        out.extend_from_slice(&fsfast_smb_proto::framing::transport_header(m.len()).unwrap());
        out.extend_from_slice(&m);
        out
    }
    let mut out = Vec::new();
    let neg = msg(&NegotiateResponse {
        dialect_revision: Dialect::SMB_3_1_1,
        security_buffer: Bytes::from_static(&[0x60, 0x03, 0x06, 0x01, 0x00]),
        negotiate_contexts: vec![
            NegotiateContext::PreauthIntegrity {
                hash_algorithms: vec![HashAlgorithm::SHA512],
                salt: Bytes::from_static(&[7; 32]),
            },
            NegotiateContext::Encryption {
                ciphers: vec![CipherId::AES_128_GCM],
            },
            NegotiateContext::NetName("srv".into()),
            NegotiateContext::Signing {
                algorithms: vec![SigningAlgorithmId::AES_GMAC],
            },
        ],
        ..Default::default()
    });
    out.push(("smb_frame", framed(neg.clone())));
    out.push(("smb_message", [vec![1u8], neg[64..].to_vec()].concat()));
    let lease = Lease::V2 {
        key: [1; 16],
        state: LeaseState::READ_CACHING,
        flags: 0,
        duration: 0,
        parent_key: [2; 16],
        epoch: 3,
    };
    let create = msg(&CreateResponse {
        contexts: vec![
            CreateResponseContext::MaximalAccess {
                query_status: NtStatus::SUCCESS,
                maximal_access: AccessMask::GENERIC_READ,
            },
            CreateResponseContext::Lease(lease),
            CreateResponseContext::OnDiskId {
                disk_file_id: 1,
                volume_id: 2,
            },
        ],
        ..Default::default()
    });
    out.push(("smb_frame", framed(create.clone())));
    out.push(("smb_message", [vec![7u8], create[64..].to_vec()].concat()));
    let creq = msg(&CreateRequest {
        name: "dir\\file.txt".into(),
        contexts: vec![
            CreateRequestContext::QueryMaximalAccess { timestamp: None },
            CreateRequestContext::RequestLease(lease),
            CreateRequestContext::DurableHandleRequestV2 {
                timeout: 0,
                flags: 0,
                create_guid: Guid([9; 16]),
            },
            CreateRequestContext::QueryOnDiskId,
        ],
        ..Default::default()
    });
    out.push(("smb_message", [vec![6u8], creq[64..].to_vec()].concat()));
    let entries: Vec<DirEntry> = ["a.txt", "sub", "long name with spaces.bin"]
        .iter()
        .map(|n| DirEntry {
            file_name: Utf16Name::from(*n),
            short_name: Some(Utf16Name::from("A~1.TXT")),
            file_id: Some(5),
            ..Default::default()
        })
        .collect();
    for (i, class) in DIR_CLASSES.iter().enumerate() {
        let mut b = BytesMut::new();
        encode_directory_entries(*class, &entries, &mut b).unwrap();
        // smb_fscc: selector 4 + 12 * class index.
        out.push(("smb_fscc", [vec![4 + 12 * i as u8], b.to_vec()].concat()));
        if i == 3 {
            let qd = msg(&QueryDirectoryResponse {
                output_buffer: b.freeze(),
            });
            out.push(("smb_frame", framed(qd.clone())));
            out.push(("smb_message", [vec![18u8], qd[64..].to_vec()].concat()));
        }
    }
    let mut b = BytesMut::new();
    encode_notify_information(
        &[
            FileNotifyInformation {
                action: FileAction::ADDED,
                file_name: "x".into(),
            },
            FileNotifyInformation {
                action: FileAction::REMOVED,
                file_name: "yy\\z".into(),
            },
        ],
        &mut b,
    )
    .unwrap();
    out.push(("smb_fscc", [vec![6u8], b.to_vec()].concat()));
    let mut b = BytesMut::new();
    encode_network_interfaces(
        &[NetworkInterfaceInfo {
            if_index: 1,
            capability: 1,
            link_speed: 10,
            address: Some("10.0.0.1:445".parse().unwrap()),
        }],
        &mut b,
    );
    out.push(("smb_fscc", [vec![7u8], b.to_vec()].concat()));
    let dfs = DfsReferralResponse {
        path_consumed: 10,
        header_flags: 3,
        referrals: vec![DfsReferral {
            version: 4,
            server_type: 1,
            referral_entry_flags: 0,
            proximity: 0,
            time_to_live: 300,
            target: DfsReferralTarget::Target {
                dfs_path: "\\dom\\dfs".into(),
                dfs_alternate_path: "\\dom\\dfs".into(),
                network_address: "\\srv\\share".into(),
            },
        }],
    };
    out.push((
        "smb_fscc",
        [vec![8u8], dfs.to_bytes().unwrap().to_vec()].concat(),
    ));
    let info = FileAllInformation {
        name: FileNameInformation {
            file_name: "a\\b.txt".into(),
        },
        ..Default::default()
    };
    out.push((
        "smb_fscc",
        [vec![1u8], info.to_bytes().unwrap().to_vec()].concat(),
    ));
    let mut sym = BytesMut::new();
    SymlinkErrorResponse {
        unparsed_path_length: 4,
        substitute_name: "\\??\\C:\\t".into(),
        print_name: "C:\\t".into(),
        flags: 0,
    }
    .encode(&mut sym)
    .unwrap();
    out.push(("smb_fscc", [vec![9u8], sym.to_vec()].concat()));
    let mut h = Header::request(Command::CREATE);
    h.flags = HeaderFlags::SERVER_TO_REDIR;
    h.status = NtStatus::STOPPED_ON_SYMLINK;
    let err = ErrorResponse {
        error_contexts: vec![ErrorContext {
            error_id: ERROR_ID_DEFAULT,
            data: sym.freeze(),
        }],
        error_data: Bytes::new(),
    };
    out.push((
        "smb_frame",
        framed(
            encode_error_message(&h, &err)
                .unwrap()
                .into_contiguous()
                .to_vec(),
        ),
    ));
    // Compound CREATE + QUERY_INFO + READ + CLOSE response.
    let mut chain = CompoundBuilder::new();
    let h = header_for::<CreateResponse>();
    chain.push(h, &CreateResponse::default()).unwrap();
    chain
        .push_related(
            h,
            &QueryInfoResponse {
                output_buffer: Bytes::from_static(&[1; 56]),
            },
        )
        .unwrap();
    chain
        .push_related(
            h,
            &ReadResponse {
                data: Bytes::from_static(b"hello world"),
                ..Default::default()
            },
        )
        .unwrap();
    chain.push_related(h, &CloseResponse::default()).unwrap();
    let mut frame = BytesMut::new();
    for m in chain.finish() {
        m.write_to(&mut frame);
    }
    out.push(("smb_frame", framed(frame.to_vec())));
    // Encrypted frame and compression transform.
    let key = SmbCipher::new(Cipher::Aes128Ccm, &[7u8; 16]).unwrap();
    out.push((
        "smb_transform",
        key.encrypt(1, &[&create[..]]).unwrap().to_vec(),
    ));
    let t = CompressionTransform::Chained {
        original_compressed_segment_size: 20,
        payloads: vec![
            CompressedPayload {
                algorithm: CompressionAlgorithm::NONE,
                flags: 1,
                original_payload_size: None,
                data: Bytes::from_static(b"0123456789"),
            },
            CompressedPayload {
                algorithm: CompressionAlgorithm::PATTERN_V1,
                flags: 0,
                original_payload_size: None,
                data: fsfast_smb_proto::crypto::compression::pattern_v1_payload(b'z', 10),
            },
        ],
    };
    let mut b = BytesMut::new();
    t.encode(&mut b).unwrap();
    out.push(("smb_transform", b.to_vec()));
    // NTLM / SPNEGO.
    let mut info = AvPairs::default();
    info.set(1, "SRV".encode_utf16().flat_map(u16::to_le_bytes).collect());
    info.set(7, 133_000_000_000_000_000u64.to_le_bytes().to_vec());
    let challenge = ChallengeMessage {
        flags: NegotiateFlags::CLIENT_DEFAULT | NegotiateFlags::TARGET_INFO,
        server_challenge: [3; 8],
        target_name: "SRV".into(),
        target_info: info,
        version: Some(NtlmVersion::DEFAULT),
    }
    .encode()
    .unwrap();
    out.push(("smb_auth", challenge.clone()));
    out.push((
        "smb_auth",
        NegTokenResp {
            neg_state: Some(NegState::AcceptIncomplete),
            supported_mech: Some(vec![
                0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A,
            ]),
            response_token: Some(challenge),
            mech_list_mic: None,
        }
        .encode(),
    ));
    out.push((
        "smb_auth",
        NegTokenInit {
            mech_types: vec![vec![
                0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A,
            ]],
            hint_name: Some(b"not_defined_in_RFC4178@please_ignore".to_vec()),
            ..Default::default()
        }
        .encode(),
    ));
    out.push(("smb_roundtrip", (0u8..=255).cycle().take(2048).collect()));
    out
}
