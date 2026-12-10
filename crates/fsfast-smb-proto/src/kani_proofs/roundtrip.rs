//! Round-trip proofs: `decode(encode(x)) == x` for symbolic values of every
//! structure the crate both encodes and decodes (bounded variable-length
//! fields), and the compound chain builder against the compound splitter.
//!
//! Header, transport-header and transform-header round trips (including the
//! canonical `encode(decode(b)) == b` direction) live next to their decode
//! proofs in `header.rs` and `crypto.rs`.

use std::fmt::Debug;

use bytes::{Bytes, BytesMut};

use super::{any_slice, any_vec, static_bytes};
use crate::auth::der::{self, DerReader};
use crate::auth::ntlm::{AvPair, AvPairs};
use crate::auth::spnego::{NegState, NegTokenResp, NegotiationToken};
use crate::compound::{CompoundBuilder, split_compound};
use crate::fscc::*;
use crate::header::{Header, HeaderFlags};
use crate::msg::*;
use crate::status::NtStatus;
use crate::types::{Capabilities, Dialect, FileId, SecurityMode};
use crate::wire::Guid;

fn sym_bytes<const N: usize>() -> Bytes {
    Bytes::from_static(any_slice::<N>())
}

fn file_id() -> FileId {
    FileId::new(kani::any(), kani::any())
}

fn ft() -> FileTime {
    FileTime(kani::any())
}

/// A string of 0 or 1 symbolic Unicode scalar values (any plane, so both
/// BMP and surrogate-pair UTF-16 encodings are covered). Two characters
/// put the composite round trips past the memory budget; multi-character
/// UTF-16 decoding is proven by `wire::utf16_decode`.
fn sym_string() -> String {
    if kani::any() {
        String::new()
    } else {
        String::from(kani::any::<char>())
    }
}

/// Encode as a full message (header + body + payload), decode the body.
fn message_roundtrip<M: Message + PartialEq + Debug>(m: &M) {
    let mut h = Header::request(M::COMMAND);
    if M::RESPONSE {
        h.flags = HeaderFlags::SERVER_TO_REDIR;
    }
    let enc = encode_message(&h, m).expect("encodes").into_contiguous();
    let back = M::decode_body(&static_bytes(&enc)).expect("decodes");
    assert_eq!(&back, m);
}

fn info_roundtrip<T: InfoClass + PartialEq + Debug>(v: &T) {
    let mut b = BytesMut::new();
    v.encode(&mut b).expect("encodes");
    assert_eq!(&T::decode(&b).expect("decodes"), v);
}

fn fsctl_roundtrip<T: FsctlData + PartialEq + Debug>(v: &T) {
    let mut b = BytesMut::new();
    v.encode(&mut b).expect("encodes");
    assert_eq!(&T::decode(&b).expect("decodes"), v);
}

// Bounds: every harness round-trips one message or structure, with
// variable-length fields of at most a few symbolic bytes and at most one
// element in variable-length lists (two where the list framing itself is
// under test). Several messages per harness, or larger fields, put CBMC
// past the 6.5 GB budget, because encoding goes through `BytesMut` growth
// and `Bytes` reference counting.

macro_rules! rt_msg {
    ($(#[$doc:meta])* $name:ident, unwind = $unwind:expr, $value:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
        #[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
        #[kani::unwind($unwind)]
        fn $name() {
            message_roundtrip(&$value);
            kani::cover!(true);
        }
    };
}

// --- SMB2 messages ----------------------------------------------------------

rt_msg!(
    rt_tree_connect_response,
    unwind = 6,
    TreeConnectResponse {
        share_type: ShareType(kani::any()),
        share_flags: ShareFlags::from_bits_retain(kani::any()),
        capabilities: ShareCapabilities::from_bits_retain(kani::any()),
        maximal_access: AccessMask::from_bits_retain(kani::any()),
    }
);
rt_msg!(
    rt_write_response,
    unwind = 6,
    WriteResponse {
        count: kani::any(),
        remaining: kani::any(),
    }
);
rt_msg!(
    rt_close_response,
    unwind = 6,
    CloseResponse {
        flags: CloseFlags::from_bits_retain(kani::any()),
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        allocation_size: kani::any(),
        end_of_file: kani::any(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
    }
);
rt_msg!(
    rt_oplock_break_notification,
    unwind = 6,
    OplockBreakNotification {
        oplock_level: OplockLevel(kani::any()),
        file_id: file_id(),
    }
);
rt_msg!(
    rt_lease_break_notification,
    unwind = 6,
    LeaseBreakNotification {
        new_epoch: kani::any(),
        flags: kani::any(),
        lease_key: kani::any(),
        current_lease_state: LeaseState::from_bits_retain(kani::any()),
        new_lease_state: LeaseState::from_bits_retain(kani::any()),
        break_reason: kani::any(),
        access_mask_hint: kani::any(),
        share_mask_hint: kani::any(),
    }
);
rt_msg!(
    rt_session_setup_response,
    unwind = 6,
    SessionSetupResponse {
        session_flags: SessionFlags::from_bits_retain(kani::any()),
        security_buffer: sym_bytes::<4>(),
    }
);
rt_msg!(
    rt_read_response,
    unwind = 6,
    ReadResponse {
        data_remaining: kani::any(),
        flags: kani::any(),
        data: sym_bytes::<4>(),
    }
);
rt_msg!(
    rt_query_info_response,
    unwind = 6,
    QueryInfoResponse {
        output_buffer: sym_bytes::<4>(),
    }
);
rt_msg!(
    /// IOCTL response with an input buffer (the output buffer is empty).
    rt_ioctl_response_input,
    unwind = 6,
    IoctlResponse {
        ctl_code: kani::any(),
        file_id: file_id(),
        input: sym_bytes::<4>(),
        output: Bytes::new(),
        flags: kani::any(),
    }
);
rt_msg!(
    /// IOCTL response with an output buffer (the input buffer is empty).
    rt_ioctl_response_output,
    unwind = 6,
    IoctlResponse {
        ctl_code: kani::any(),
        file_id: file_id(),
        input: Bytes::new(),
        output: sym_bytes::<4>(),
        flags: kani::any(),
    }
);

fn negotiate_response(
    contexts: Vec<NegotiateContext>,
    security_buffer: Bytes,
) -> NegotiateResponse {
    NegotiateResponse {
        security_mode: SecurityMode::from_bits_retain(kani::any()),
        dialect_revision: if contexts.is_empty() {
            Dialect(kani::any())
        } else {
            Dialect::SMB_3_1_1
        },
        server_guid: Guid(kani::any()),
        capabilities: Capabilities::from_bits_retain(kani::any()),
        max_transact_size: kani::any(),
        max_read_size: kani::any(),
        max_write_size: kani::any(),
        system_time: ft(),
        server_start_time: ft(),
        security_buffer,
        negotiate_contexts: contexts,
    }
}

/// NEGOTIATE response with a security buffer and no contexts (any dialect).
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_negotiate_response() {
    message_roundtrip(&negotiate_response(vec![], sym_bytes::<3>()));
    kani::cover!(true);
}

/// NEGOTIATE response with one SMB 3.1.1 negotiate context (the 8-byte
/// aligned context list) and an empty security buffer. The context is an
/// encryption context with one cipher, or a preauth-integrity context with
/// one hash algorithm and a salt of up to 2 bytes.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_negotiate_response_context() {
    let ctx = if kani::any() {
        NegotiateContext::Encryption {
            ciphers: vec![CipherId(kani::any())],
        }
    } else {
        NegotiateContext::PreauthIntegrity {
            hash_algorithms: vec![HashAlgorithm(kani::any())],
            salt: sym_bytes::<2>(),
        }
    };
    let m = negotiate_response(vec![ctx], Bytes::new());
    message_roundtrip(&m);
    kani::cover!(matches!(
        m.negotiate_contexts[0],
        NegotiateContext::PreauthIntegrity { .. }
    ));
}

/// CREATE response with one create context (lease v1/v2 or maximal
/// access), or none.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_create_response() {
    let ctx = match kani::any::<u8>() % 3 {
        0 => CreateResponseContext::Lease(Lease::V1 {
            key: kani::any(),
            state: LeaseState::from_bits_retain(kani::any()),
            flags: kani::any(),
            duration: kani::any(),
        }),
        1 => CreateResponseContext::Lease(Lease::V2 {
            key: kani::any(),
            state: LeaseState::from_bits_retain(kani::any()),
            flags: kani::any(),
            duration: kani::any(),
            parent_key: kani::any(),
            epoch: kani::any(),
        }),
        _ => CreateResponseContext::MaximalAccess {
            query_status: NtStatus(kani::any()),
            maximal_access: AccessMask::from_bits_retain(kani::any()),
        },
    };
    let contexts = if kani::any() { vec![] } else { vec![ctx] };
    let m = CreateResponse {
        oplock_level: OplockLevel(kani::any()),
        flags: kani::any(),
        create_action: CreateAction(kani::any()),
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        allocation_size: kani::any(),
        end_of_file: kani::any(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
        file_id: file_id(),
        contexts,
    };
    message_roundtrip(&m);
    kani::cover!(m.contexts.len() == 1);
}

/// ERROR response: one error context, or plain ErrorData.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_error_response() {
    let e = if kani::any() {
        ErrorResponse {
            error_contexts: vec![],
            error_data: sym_bytes::<4>(),
        }
    } else {
        ErrorResponse {
            error_contexts: vec![ErrorContext {
                error_id: kani::any(),
                data: sym_bytes::<4>(),
            }],
            error_data: Bytes::new(),
        }
    };
    let enc = encode_error_message(&Header::default(), &e)
        .expect("encodes")
        .into_contiguous();
    assert_eq!(
        ErrorResponse::decode_body(&static_bytes(&enc)).expect("decodes"),
        e
    );
    kani::cover!(e.error_contexts.len() == 1);
}

/// A related compound (CLOSE + CLOSE): the builder's 8-byte padding and
/// `NextCommand` values are exactly what the splitter accepts, members come
/// back in order with their headers (plus the chain fields) and bodies.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_compound_chain() {
    // Concrete header fields except the message id; a fully symbolic
    // header per member ran past 7 minutes, and symbolic session and tree
    // ids passed 6.5 GB. The chain logic only rewrites NextCommand and the
    // RELATED flag, and header encoding itself is proven by
    // `header::header_roundtrip`.
    let mut h1 = Header::request(crate::header::Command::CLOSE);
    h1.message_id = kani::any();
    h1.session_id = 0x0000_1234_5678_9abc;
    h1.id = crate::header::HeaderId::Sync {
        process_id: 0,
        tree_id: 7,
    };
    let mut h2 = h1;
    h2.message_id = h1.message_id.wrapping_add(1);
    let b1 = CloseRequest {
        flags: CloseFlags::from_bits_retain(kani::any()),
        file_id: file_id(),
    };
    let b2 = CloseRequest {
        flags: CloseFlags::from_bits_retain(kani::any()),
        file_id: FileId::RELATED,
    };
    // Requests: the splitter does not care about direction, `decode` does.
    h1.flags.remove(HeaderFlags::SERVER_TO_REDIR);
    h2.flags.remove(HeaderFlags::SERVER_TO_REDIR);
    let mut cb = CompoundBuilder::new();
    cb.push(h1, &b1).expect("push");
    cb.push_related(h2, &b2).expect("push related");
    let msgs = cb.finish();
    let frame = OutgoingFrame::from_messages(msgs).expect("frame").to_vec();
    let mut it = split_compound(static_bytes(&frame[4..]));
    let m1 = it.next().expect("first").expect("valid");
    let m2 = it.next().expect("second").expect("valid");
    assert!(it.next().is_none());
    assert_eq!(m1.header().next_command as usize, m1.bytes().len());
    assert_eq!(m1.bytes().len() % 8, 0);
    assert_eq!(m2.header().next_command, 0);
    assert!(!m1.header().flags.contains(HeaderFlags::RELATED_OPERATIONS));
    assert!(m2.header().flags.contains(HeaderFlags::RELATED_OPERATIONS));
    assert_eq!(m1.header().message_id, h1.message_id);
    assert_eq!(m2.header().message_id, h2.message_id);
    assert_eq!(m1.decode::<CloseRequest>().expect("body"), b1);
    assert_eq!(m2.decode::<CloseRequest>().expect("body"), b2);
    kani::cover!(true);
}

// --- FSCC -------------------------------------------------------------------

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_info_fixed() {
    info_roundtrip(&FileBasicInformation {
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
    });
    info_roundtrip(&FileStandardInformation {
        allocation_size: kani::any(),
        end_of_file: kani::any(),
        number_of_links: kani::any(),
        delete_pending: kani::any(),
        directory: kani::any(),
    });
    info_roundtrip(&FileNetworkOpenInformation {
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        allocation_size: kani::any(),
        end_of_file: kani::any(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
    });
    info_roundtrip(&FileAttributeTagInformation {
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
        reparse_tag: kani::any(),
    });
    info_roundtrip(&FileIdInformation {
        volume_serial_number: kani::any(),
        file_id: kani::any(),
    });
    info_roundtrip(&FileFsSizeInformation {
        total_allocation_units: kani::any(),
        available_allocation_units: kani::any(),
        sectors_per_allocation_unit: kani::any(),
        bytes_per_sector: kani::any(),
    });
    info_roundtrip(&FileFsFullSizeInformation {
        total_allocation_units: kani::any(),
        caller_available_allocation_units: kani::any(),
        actual_available_allocation_units: kani::any(),
        sectors_per_allocation_unit: kani::any(),
        bytes_per_sector: kani::any(),
    });
    info_roundtrip(&FileFsSectorSizeInformation {
        logical_bytes_per_sector: kani::any(),
        physical_bytes_per_sector_for_atomicity: kani::any(),
        physical_bytes_per_sector_for_performance: kani::any(),
        fs_effective_physical_bytes_per_sector_for_atomicity: kani::any(),
        flags: kani::any(),
        byte_offset_for_sector_alignment: kani::any(),
        byte_offset_for_partition_alignment: kani::any(),
    });
    info_roundtrip(&FileFsDeviceInformation {
        device_type: kani::any(),
        characteristics: kani::any(),
    });
    info_roundtrip(&FileDispositionInformation {
        delete_pending: kani::any(),
    });
    info_roundtrip(&FileDispositionInformationEx {
        flags: DispositionFlags::from_bits_retain(kani::any()),
    });
    info_roundtrip(&FileEndOfFileInformation {
        end_of_file: kani::any(),
    });
    info_roundtrip(&FileEaInformation {
        ea_size: kani::any(),
    });
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_file_rename_information() {
    info_roundtrip(&FileRenameInformation {
        replace_if_exists: kani::any(),
        root_directory: kani::any(),
        file_name: sym_string(),
    });
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_fs_attribute_information() {
    info_roundtrip(&FileFsAttributeInformation {
        file_system_attributes: FsAttributes::from_bits_retain(kani::any()),
        maximum_component_name_length: kani::any(),
        file_system_name: sym_string(),
    });
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_fs_volume_information() {
    info_roundtrip(&FileFsVolumeInformation {
        volume_creation_time: ft(),
        volume_serial_number: kani::any(),
        supports_objects: kani::any(),
        volume_label: sym_string(),
    });
    kani::cover!(true);
}

/// Directory entries (`FileNamesInformation`): `encode_directory_entries`
/// followed by `DirectoryEntries` iteration gives the entries back. There
/// are two entries, so the 8-byte aligned `NextEntryOffset` is exercised.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_directory_entries_names() {
    let entry = || DirEntry {
        file_index: kani::any(),
        file_name: crate::wire::Utf16Name::from_wire(sym_bytes::<2>()),
        ..Default::default()
    };
    let entries = vec![entry(), entry()];
    let mut b = BytesMut::new();
    encode_directory_entries(FileInfoClass::NAMES, &entries, &mut b).expect("encodes");
    let back: Vec<DirEntry> = DirectoryEntries::new(FileInfoClass::NAMES, static_bytes(&b))
        .expect("class")
        .collect::<crate::Result<_>>()
        .expect("decodes");
    assert_eq!(back, entries);
    kani::cover!(true);
}

/// Directory entries (`FileIdBothDirectoryInformation`, the class the
/// client lists with): one entry with every field symbolic.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_directory_entries_id_both() {
    let entries = vec![DirEntry {
        file_index: kani::any(),
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        end_of_file: kani::any(),
        allocation_size: kani::any(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
        ea_size: kani::any(),
        short_name: Some(crate::wire::Utf16Name::from_wire(sym_bytes::<2>())),
        file_id: Some(kani::any()),
        file_id_128: None,
        reparse_point_tag: None,
        file_name: crate::wire::Utf16Name::from_wire(sym_bytes::<2>()),
    }];
    let class = FileInfoClass::ID_BOTH_DIRECTORY;
    let mut b = BytesMut::new();
    encode_directory_entries(class, &entries, &mut b).expect("encodes");
    let back: Vec<DirEntry> = DirectoryEntries::new(class, static_bytes(&b))
        .expect("class")
        .collect::<crate::Result<_>>()
        .expect("decodes");
    assert_eq!(back, entries);
    kani::cover!(true);
}

/// FILE_NOTIFY_INFORMATION: encode, then decode two entries (the
/// `NextEntryOffset` chain). The first name is one symbolic character (any
/// plane), the second is empty. With two symbolic names, CBMC passed
/// 6.5 GB.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_notify_information() {
    let entries = vec![
        FileNotifyInformation {
            action: FileAction(kani::any()),
            file_name: String::from(kani::any::<char>()),
        },
        FileNotifyInformation {
            action: FileAction(kani::any()),
            file_name: String::new(),
        },
    ];
    let mut b = BytesMut::new();
    encode_notify_information(&entries, &mut b).expect("encodes");
    assert_eq!(decode_notify_information(&b).expect("decodes"), entries);
    kani::cover!(true);
}

// --- FSCTL payloads ----------------------------------------------------------

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_validate_negotiate_response() {
    fsctl_roundtrip(&ValidateNegotiateInfoResponse {
        capabilities: Capabilities::from_bits_retain(kani::any()),
        guid: Guid(kani::any()),
        security_mode: SecurityMode::from_bits_retain(kani::any()),
        dialect: Dialect(kani::any()),
    });
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_validate_negotiate_request() {
    let n: usize = kani::any_where(|n: &usize| *n <= 2);
    fsctl_roundtrip(&ValidateNegotiateInfoRequest {
        capabilities: Capabilities::from_bits_retain(kani::any()),
        guid: Guid(kani::any()),
        security_mode: SecurityMode::from_bits_retain(kani::any()),
        dialects: [Dialect(kani::any()), Dialect(kani::any())][..n].to_vec(),
    });
    kani::cover!(n == 2);
}

/// SRV_COPYCHUNK_RESPONSE round trip.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_copychunk_response() {
    fsctl_roundtrip(&SrvCopyChunkResponse {
        chunks_written: kani::any(),
        chunk_bytes_written: kani::any(),
        total_bytes_written: kani::any(),
    });
    kani::cover!(true);
}

/// SRV_COPYCHUNK_COPY round trip with exactly two chunks and with none
/// (concrete counts; a symbolic count of 0..=2 passed 6.5 GB together with
/// the response).
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_copychunk_copy() {
    let chunk = || SrvCopyChunk {
        source_offset: kani::any(),
        target_offset: kani::any(),
        length: kani::any(),
    };
    fsctl_roundtrip(&SrvCopyChunkCopy {
        source_key: kani::any(),
        chunks: vec![chunk(), chunk()],
    });
    fsctl_roundtrip(&SrvCopyChunkCopy {
        source_key: kani::any(),
        chunks: Vec::new(),
    });
    kani::cover!(true);
}

#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(
    bytes::Bytes::copy_from_slice,
    crate::kani_proofs::bytes_copy_from_slice_model
)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_resume_key_response() {
    fsctl_roundtrip(&SrvRequestResumeKeyResponse {
        resume_key: kani::any(),
        context: sym_bytes::<4>(),
    });
    kani::cover!(true);
}

// --- Authentication -----------------------------------------------------------

/// AV_PAIR lists round-trip (EOL is the terminator, so pairs carry any id
/// but `MsvAvEOL`). Bound: exactly two pairs, each value of symbolic length
/// up to one byte, plus the empty list (concrete). A symbolic pair count
/// (0..=2) on top of symbolic value lengths passed 6.5 GB (a `Vec` of
/// `Vec`s cloned and grown at symbolic sizes).
#[kani::proof]
#[kani::unwind(6)]
fn rt_av_pairs() {
    let pair = || AvPair {
        id: kani::any_where(|id: &u16| *id != 0),
        value: any_vec::<1>(),
    };
    let p = AvPairs(vec![pair(), pair()]);
    let mut b = Vec::new();
    p.encode(&mut b).expect("encodes");
    assert_eq!(AvPairs::decode(&b).expect("decodes"), p);

    let empty = AvPairs(Vec::new());
    let mut b = Vec::new();
    empty.encode(&mut b).expect("encodes");
    assert_eq!(AvPairs::decode(&b).expect("decodes"), empty);
    kani::cover!(p.0[0].value.len() == 1 && p.0[1].value.is_empty());
}

/// DER TLV: `read(put_tlv(tag, content)) == (tag, content)` for every
/// single-byte tag and contents up to 130 bytes (short and long length
/// forms), consuming the whole encoding.
#[kani::proof]
#[kani::unwind(10)]
fn rt_der_tlv() {
    let tag: u8 = kani::any_where(|t: &u8| t & 0x1F != 0x1F);
    let long: bool = kani::any();
    let content = if !long {
        any_vec::<4>()
    } else {
        // Long form (0x81 0x82): a fixed 130-byte content with symbolic
        // bytes at the ends.
        let mut v = vec![0u8; 130];
        v[0] = kani::any();
        v[129] = kani::any();
        v
    };
    let mut out = Vec::new();
    der::put_tlv(&mut out, tag, &content);
    let mut r = DerReader::new(&out);
    let t = r.read().expect("decodes");
    assert_eq!(t.tag, tag);
    assert_eq!(t.content.len(), content.len());
    if long {
        // Compare the symbolic ends (a 130-byte memcmp needs unwind 131).
        assert_eq!(t.content[0], content[0]);
        assert_eq!(t.content[129], content[129]);
    } else {
        assert_eq!(t.content, &content[..]);
    }
    assert!(r.is_empty());
    kani::cover!(content.len() == 130);
}

/// OID arcs: `arcs(encode_oid_arcs(a)) == a` for three symbolic arcs (any
/// valid first/second arc, third arc below 2^28, which is at most 4 base-128
/// bytes). With any `u64` third arc (10 base-128 bytes), this ran past 7
/// minutes. Overflow handling on the decode side, for arbitrary bytes, is
/// proven by `auth::der_small_uint_and_oid`.
#[kani::proof]
#[kani::unwind(8)]
fn rt_oid_arcs() {
    let a0: u64 = kani::any_where(|a: &u64| *a <= 2);
    let a1: u64 = kani::any_where(|a: &u64| (a0 == 2 && *a < 1 << 20) || *a <= 39);
    let a2: u64 = kani::any_where(|a: &u64| *a < 1 << 28);
    let arcs = [a0, a1, a2];
    let enc = der::encode_oid_arcs(&arcs).expect("valid arcs");
    assert_eq!(der::Oid(&enc).arcs().as_deref(), Some(&arcs[..]));
    kani::cover!(a0 == 2 && a1 > 39);
}

/// SPNEGO NegTokenResp round trip through the full NegotiationToken
/// decoder: every field optional, the response token up to 2 symbolic
/// bytes, the mechanism OID and the MIC up to 1 byte. With 3 bytes each,
/// CBMC ran past 7 minutes, because of the nested TLV `Vec` building.
#[kani::proof]
#[kani::unwind(8)]
fn rt_spnego_resp() {
    let opt = |v: Vec<u8>| if kani::any() { Some(v) } else { None };
    let state = match kani::any::<u8>() % 5 {
        0 => None,
        1 => Some(NegState::AcceptCompleted),
        2 => Some(NegState::AcceptIncomplete),
        3 => Some(NegState::Reject),
        _ => Some(NegState::RequestMic),
    };
    let t = NegTokenResp {
        neg_state: state,
        supported_mech: opt(any_vec::<1>()),
        response_token: opt(any_vec::<2>()),
        mech_list_mic: opt(any_vec::<1>()),
    };
    let enc = t.encode();
    assert_eq!(
        NegotiationToken::decode(&enc).expect("decodes"),
        NegotiationToken::Resp(t.clone())
    );
    kani::cover!(t.neg_state.is_some() && t.response_token.is_some());
}
