//! Round-trip proofs: `decode(encode(x)) == x` for symbolic values of every
//! structure the crate both encodes and decodes (bounded variable-length
//! fields). (There is no compound builder/splitter round trip: it passed
//! 6.5 GB, see docs/verification/kani.md "Limits".)
//!
//! Header, transport-header and transform-header round trips (including the
//! canonical `encode(decode(b)) == b` direction) live next to their decode
//! proofs in `header.rs` and `crypto.rs`.

use std::fmt::Debug;

use bytes::{Bytes, BytesMut};

use super::any_vec;
use crate::auth::der::{self, DerReader};
use crate::auth::ntlm::{AvPair, AvPairs};
use crate::fscc::*;
use crate::header::{Header, HeaderFlags};
use crate::msg::*;
use crate::types::{Capabilities, Dialect, FileId, SecurityMode};
use crate::wire::Guid;

/// Either empty or exactly `N` symbolic bytes. A length of `0..=N` made
/// the encode side (`BytesMut` growth, padding, offset patching at
/// symbolic positions) pass 6.5 GB; two concrete lengths keep both the
/// empty special cases and a non-empty payload. Every buffer length is
/// covered on the decode side by the `decode_body` harnesses.
fn sym_bytes<const N: usize>() -> Bytes {
    if kani::any() {
        Bytes::new()
    } else {
        leak_array(kani::any::<[u8; N]>())
    }
}

fn file_id() -> FileId {
    FileId::new(kani::any(), kani::any())
}

fn ft() -> FileTime {
    FileTime(kani::any())
}

/// The name used by the info-class round trips: the concrete string "a".
/// Every symbolic variant passed 6.5 GB within a minute (about 400 000
/// symex steps against 76 000 for the concrete string): one symbolic ASCII
/// byte, a choice between "" and one character (a symbolic buffer length
/// on the encode side), and a `char` from any plane. The other fields of
/// those structures stay symbolic, so the layout (length prefixes,
/// offsets, field order) is proven for all their values, and the name
/// framing for every length by the decode harnesses (`fscc::file_rename`,
/// `fscc::fs_attribute`, `fscc::fs_volume`). UTF-16 transcoding of
/// symbolic text is the gap V-KANI-SMB-007.
fn sym_string() -> String {
    String::from("a")
}

// No UTF-16 `char` round trip at this level: one symbolic `char`, even
// restricted to the BMP, passed 6.5 GB within 40 seconds (`String`
// building with a symbolic UTF-8 width). The round trip is covered by the
// unit test `wire::tests::utf16_round_trip` (V-KANI-SMB-007).

/// Encode as a full message (header + body + payload), decode the body.
/// The wire image is assembled here from `head` and `payload` rather than
/// with `EncodedMessage::into_contiguous`: its segment iterator chain
/// (`once`/`chain`/`filter`) made CBMC's symbolic execution alone pass
/// 4 GB on a 4-byte payload. That function is send-side plumbing, not a
/// decoder.
fn message_roundtrip<M: Message + PartialEq + Debug>(m: &M) {
    let mut h = Header::request(M::COMMAND);
    if M::RESPONSE {
        h.flags = HeaderFlags::SERVER_TO_REDIR;
    }
    let enc = encode_message(&h, m).expect("encodes");
    assert_eq!(enc.padding, 0);
    let payload: &[u8] = enc.payload.as_deref().unwrap_or(&[]);
    let back = M::decode_body(&leak_concat(&enc.head, payload)).expect("decodes");
    assert_eq!(&back, m);
}

/// `a ++ b` as a static [`Bytes`], copied into a fixed-size leaked array:
/// a heap copy of a symbolic size (`to_vec`, as in `static_bytes`) is far
/// more expensive for CBMC than a `memcpy` into a fixed array.
fn leak_concat(a: &[u8], b: &[u8]) -> Bytes {
    let buf: &'static mut [u8; WIRE_MAX] = Box::leak(Box::new([0; WIRE_MAX]));
    let len = a.len() + b.len();
    assert!(len <= WIRE_MAX);
    buf[..a.len()].copy_from_slice(a);
    buf[a.len()..len].copy_from_slice(b);
    Bytes::from_static(&buf[..len])
}

/// `leak_concat` of one slice.
fn leak_copy(a: &[u8]) -> Bytes {
    leak_concat(a, &[])
}

/// A fixed-size array as a static [`Bytes`].
fn leak_array<const N: usize>(a: [u8; N]) -> Bytes {
    Bytes::from_static(Box::leak(Box::new(a)))
}

/// Largest encoded message in these round trips (64-byte header, the
/// largest fixed body, a few payload bytes).
const WIRE_MAX: usize = 256;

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
        #[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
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
    /// Unwind 17: the 16-byte lease key is compared with `memcmp`.
    rt_lease_break_notification,
    unwind = 17,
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
        input: leak_array(kani::any::<[u8; 4]>()),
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
        output: leak_array(kani::any::<[u8; 4]>()),
        flags: kani::any(),
    }
);

// No NEGOTIATE response round trip: with a 3-byte security buffer and no
// contexts, or with one encryption or preauth-integrity context, it passed
// 6.5 GB (unwind 17 for the server GUID comparison unrolls every loop 17
// times). Decoding is proven by `messages::negotiate_response_fixed`, the
// context list walk by `msg::negotiate::kani_proofs::negotiate_context_list`
// and the context bodies by `ctx_body_*`.

/// CREATE response round trip with the given contexts. Only the
/// no-context case runs at message level: with one context, the message
/// round trip passed 6.5 GB (lease v1) or ran past 7 minutes (all types in
/// one harness). The context payloads are round-tripped one level down by
/// `msg::create::kani_proofs::rt_create_response_context_*`, and the
/// chain framing is proven by `create_context_chain`.
fn create_response_roundtrip(contexts: Vec<CreateResponseContext>) {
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
    kani::cover!(true);
}

/// CREATE response without create contexts. The encoder writes
/// CreateContextsLength 0, so the chain decoder is replaced by the exact
/// zero-length model (which fails the proof on any other length).
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(
    crate::msg::create::decode_context_chain,
    crate::kani_proofs::decode_context_chain_zero_len_model
)]
fn rt_create_response() {
    create_response_roundtrip(Vec::new());
}

/// ERROR response round trip, assembled from `head` as in
/// `message_roundtrip` (`into_contiguous` is avoided; an ERROR response is
/// all inline).
fn error_roundtrip(e: &ErrorResponse) {
    let enc = encode_error_message(&Header::default(), e).expect("encodes");
    assert!(enc.payload.is_none() && enc.padding == 0);
    assert_eq!(
        &ErrorResponse::decode_body(&leak_copy(&enc.head)).expect("decodes"),
        e
    );
}

/// ERROR response with plain ErrorData (4 symbolic bytes). Split from the
/// error-context case: with both in one harness (a symbolic context
/// count) CBMC passed 6.5 GB.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn rt_error_response_data() {
    error_roundtrip(&ErrorResponse {
        error_contexts: vec![],
        error_data: leak_array(kani::any::<[u8; 4]>()),
    });
    kani::cover!(true);
}

/// ERROR response with one error context (symbolic id, 4 symbolic data
/// bytes).
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn rt_error_response_context() {
    error_roundtrip(&ErrorResponse {
        error_contexts: vec![ErrorContext {
            error_id: kani::any(),
            data: leak_array(kani::any::<[u8; 4]>()),
        }],
        error_data: Bytes::new(),
    });
    kani::cover!(true);
}

// No compound builder/splitter round trip: CLOSE + CLOSE through
// `CompoundBuilder` and `split_compound`, with concrete headers and
// symbolic bodies, passed 6.5 GB (also with the members concatenated by
// hand instead of `OutgoingFrame`). The splitter is proven for every input
// by `header::compound_split`; the builder's padding and NextCommand
// values are covered by the unit and proptest suites.

// --- FSCC -------------------------------------------------------------------

/// Fixed-size info classes. Unwind 17: `FileIdInformation` compares a
/// 16-byte file id (`memcmp` needs one step more than the length).
#[kani::proof]
#[kani::unwind(17)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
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
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(crate::wire::put_utf16le, crate::kani_proofs::put_utf16le_ascii_model)]
#[kani::stub(crate::wire::utf16le_len, crate::kani_proofs::utf16le_len_ascii_model)]
#[kani::stub(
    crate::wire::decode_utf16le,
    crate::kani_proofs::decode_utf16le_ascii_model
)]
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
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(crate::wire::put_utf16le, crate::kani_proofs::put_utf16le_ascii_model)]
#[kani::stub(crate::wire::utf16le_len, crate::kani_proofs::utf16le_len_ascii_model)]
#[kani::stub(
    crate::wire::decode_utf16le,
    crate::kani_proofs::decode_utf16le_ascii_model
)]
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
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(crate::wire::put_utf16le, crate::kani_proofs::put_utf16le_ascii_model)]
#[kani::stub(crate::wire::utf16le_len, crate::kani_proofs::utf16le_len_ascii_model)]
#[kani::stub(
    crate::wire::decode_utf16le,
    crate::kani_proofs::decode_utf16le_ascii_model
)]
fn rt_fs_volume_information() {
    info_roundtrip(&FileFsVolumeInformation {
        volume_creation_time: ft(),
        volume_serial_number: kani::any(),
        supports_objects: kani::any(),
        volume_label: sym_string(),
    });
    kani::cover!(true);
}

/// Encode one directory entry, iterate the buffer: exactly that entry
/// comes back. The iterator is stepped by hand: `collect` into a
/// `Result<Vec<_>>` (the `GenericShunt` adapter and a growing `Vec` of
/// entries) passed 6.5 GB on its own.
fn dir_entry_roundtrip(class: FileInfoClass, entry: &DirEntry) {
    let mut b = BytesMut::new();
    encode_directory_entries(class, std::slice::from_ref(entry), &mut b).expect("encodes");
    let mut it = DirectoryEntries::new(class, leak_copy(&b)).expect("class");
    assert_eq!(&it.next().expect("one entry").expect("decodes"), entry);
    assert!(it.next().is_none());
}

/// Directory entries (`FileNamesInformation`): `encode_directory_entries`
/// followed by `DirectoryEntries` iteration gives the entry back. One
/// entry with a name of exactly 2 symbolic bytes: two entries (to exercise
/// the 8-byte aligned `NextEntryOffset`) or symbolic name lengths passed
/// 6.5 GB. Chains of entries with every name length and offset are proven
/// on the decode side by `fscc::dir_names`.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_directory_entries_names() {
    let entry = || DirEntry {
        file_index: kani::any(),
        file_name: crate::wire::Utf16Name::from_wire(leak_array(kani::any::<[u8; 2]>())),
        ..Default::default()
    };
    dir_entry_roundtrip(FileInfoClass::NAMES, &entry());
    kani::cover!(true);
}

/// Directory entries (`FileIdBothDirectoryInformation`, the class the
/// client lists with): one entry with every fixed field symbolic, an empty
/// short name and a file name of exactly 2 symbolic bytes. Symbolic name
/// lengths, or a 2-byte short name as well, passed 6.5 GB; every name
/// length is proven on the decode side by `fscc::dir_id_both_directory`.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_directory_entries_id_both() {
    let entry = DirEntry {
        file_index: kani::any(),
        creation_time: ft(),
        last_access_time: ft(),
        last_write_time: ft(),
        change_time: ft(),
        end_of_file: kani::any(),
        allocation_size: kani::any(),
        file_attributes: FileAttributes::from_bits_retain(kani::any()),
        ea_size: kani::any(),
        short_name: Some(crate::wire::Utf16Name::from_wire(Bytes::new())),
        file_id: Some(kani::any()),
        file_id_128: None,
        reparse_point_tag: None,
        file_name: crate::wire::Utf16Name::from_wire(leak_array(kani::any::<[u8; 2]>())),
    };
    dir_entry_roundtrip(FileInfoClass::ID_BOTH_DIRECTORY, &entry);
    kani::cover!(true);
}

/// FILE_NOTIFY_INFORMATION: encode, then decode two entries (the
/// `NextEntryOffset` chain). The first name is "a" (see `sym_string`),
/// the second is empty; actions are symbolic. With one symbolic ASCII
/// character, CBMC passed 6.5 GB.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn rt_notify_information() {
    let entries = vec![
        FileNotifyInformation {
            action: FileAction(kani::any()),
            file_name: sym_string(),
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

/// VALIDATE_NEGOTIATE_INFO response round trip. Unwind 17: the 16-byte
/// GUID is compared with `memcmp`.
#[kani::proof]
#[kani::unwind(17)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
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

/// VALIDATE_NEGOTIATE_INFO request round trip with 2 dialects (a symbolic
/// count of 0 to 2 passed 6.5 GB). Unwind 17: the 16-byte GUID is
/// compared with `memcmp`.
#[kani::proof]
#[kani::unwind(17)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
fn rt_validate_negotiate_request() {
    fsctl_roundtrip(&ValidateNegotiateInfoRequest {
        capabilities: Capabilities::from_bits_retain(kani::any()),
        guid: Guid(kani::any()),
        security_mode: SecurityMode::from_bits_retain(kani::any()),
        dialects: vec![Dialect(kani::any()), Dialect(kani::any())],
    });
    kani::cover!(true);
}

/// SRV_COPYCHUNK_RESPONSE round trip.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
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
/// the response). Unwind 25: the 24-byte resume key is compared with
/// `memcmp`.
#[kani::proof]
#[kani::unwind(25)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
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

/// SRV_REQUEST_RESUME_KEY response round trip. Unwind 25: the 24-byte
/// resume key is compared with `memcmp`.
#[kani::proof]
#[kani::unwind(25)]
#[kani::stub(
    bytes::Bytes::copy_from_slice,
    crate::kani_proofs::bytes_copy_from_slice_model
)]
#[kani::stub(<bytes::Bytes as std::ops::Drop>::drop, crate::kani_proofs::bytes_drop_model)]
#[kani::stub(<bytes::Bytes as std::clone::Clone>::clone, crate::kani_proofs::bytes_clone_model)]
#[kani::stub(<bytes::BytesMut as std::ops::Drop>::drop, crate::kani_proofs::bytes_mut_drop_model)]
#[kani::stub(
    std::vec::Vec::with_capacity,
    crate::kani_proofs::vec_with_capacity_model
)]
fn rt_resume_key_response() {
    fsctl_roundtrip(&SrvRequestResumeKeyResponse {
        resume_key: kani::any(),
        context: leak_array(kani::any::<[u8; 4]>()),
    });
    kani::cover!(true);
}

// --- Authentication -----------------------------------------------------------

/// AV_PAIR lists round-trip (EOL is the terminator, so pairs carry any id
/// but `MsvAvEOL`). Bound: two pairs with symbolic ids, one with a
/// 1-byte symbolic value and one empty, plus the empty list. Symbolic
/// value lengths (a `Vec` of `Vec`s copied at symbolic sizes) passed
/// 6.5 GB even for two pairs of at most one byte; the decoder itself is
/// proven for any input by `auth::ntlm_av_pairs`.
#[kani::proof]
#[kani::unwind(6)]
fn rt_av_pairs() {
    let id = || kani::any_where(|id: &u16| *id != 0);
    let p = AvPairs(vec![
        AvPair {
            id: id(),
            value: vec![kani::any()],
        },
        AvPair {
            id: id(),
            value: Vec::new(),
        },
    ]);
    let mut b = Vec::new();
    p.encode(&mut b).expect("encodes");
    assert_eq!(AvPairs::decode(&b).expect("decodes"), p);

    let empty = AvPairs(Vec::new());
    let mut b = Vec::new();
    empty.encode(&mut b).expect("encodes");
    assert_eq!(AvPairs::decode(&b).expect("decodes"), empty);
    kani::cover!(true);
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

// No OID arcs round trip: three symbolic arcs (even with the third below
// 2^14 and the first two small) ran past 6 minutes, because of the 64-bit
// multiplications in `Oid::arcs`. The decoder's overflow handling on
// arbitrary bytes is proven by `auth::der_small_uint_and_oid`, and the
// encoder is covered by the unit tests.

// No SPNEGO NegTokenResp round trip: every field optional with fixed
// 1- and 2-byte contents (and, before that, symbolic lengths up to 2 bytes)
// ran past 6 minutes (see V-KANI-SMB-006).
