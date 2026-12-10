//! [MS-FSCC] information classes, directory-entry iteration
//! (`NextEntryOffset` chains), FILE_NOTIFY_INFORMATION chains and FILETIME
//! conversions.

use super::{any_bytes, any_slice, grown_cap_bound};
use crate::fscc::*;
use crate::msg::decode_notify_information;

macro_rules! info_class {
    ($(#[$doc:meta])* $name:ident, $ty:ty, len = $len:expr, unwind = $unwind:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
        fn $name() {
            let buf = any_slice::<{ $len }>();
            let r = <$ty as InfoClass>::decode(&buf);
            kani::cover!(r.is_ok());
        }
    };
}

info_class!(file_basic, FileBasicInformation, len = 42, unwind = 2);
info_class!(file_standard, FileStandardInformation, len = 26, unwind = 2);
info_class!(file_internal, FileInternalInformation, len = 10, unwind = 2);
info_class!(file_ea, FileEaInformation, len = 6, unwind = 2);
info_class!(file_access, FileAccessInformation, len = 6, unwind = 2);
info_class!(file_position, FilePositionInformation, len = 10, unwind = 2);
info_class!(file_mode, FileModeInformation, len = 6, unwind = 2);
info_class!(
    file_alignment,
    FileAlignmentInformation,
    len = 6,
    unwind = 2
);
info_class!(
    file_end_of_file,
    FileEndOfFileInformation,
    len = 10,
    unwind = 2
);
info_class!(
    file_allocation,
    FileAllocationInformation,
    len = 10,
    unwind = 2
);
info_class!(file_name, FileNameInformation, len = 4 + 12, unwind = 8);
info_class!(file_all, FileAllInformation, len = 100 + 8, unwind = 6);
info_class!(
    file_network_open,
    FileNetworkOpenInformation,
    len = 58,
    unwind = 2
);
info_class!(
    file_attribute_tag,
    FileAttributeTagInformation,
    len = 10,
    unwind = 2
);
info_class!(file_rename, FileRenameInformation, len = 20 + 8, unwind = 6);
info_class!(file_link, FileLinkInformation, len = 20 + 8, unwind = 6);
info_class!(
    file_rename_ex,
    FileRenameInformationEx,
    len = 20 + 8,
    unwind = 6
);
info_class!(
    file_disposition,
    FileDispositionInformation,
    len = 3,
    unwind = 2
);
info_class!(
    file_disposition_ex,
    FileDispositionInformationEx,
    len = 6,
    unwind = 2
);
info_class!(file_id, FileIdInformation, len = 26, unwind = 2);
info_class!(fs_size, FileFsSizeInformation, len = 26, unwind = 2);
info_class!(
    fs_full_size,
    FileFsFullSizeInformation,
    len = 34,
    unwind = 2
);
info_class!(
    fs_attribute,
    FileFsAttributeInformation,
    len = 12 + 10,
    unwind = 7
);
info_class!(
    fs_volume,
    FileFsVolumeInformation,
    len = 18 + 10,
    unwind = 7
);
info_class!(fs_device, FileFsDeviceInformation, len = 10, unwind = 2);
info_class!(
    fs_sector_size,
    FileFsSectorSizeInformation,
    len = 30,
    unwind = 2
);

/// FileStreamInformation entry chain: `NextEntryOffset` is checked to be at
/// least the fixed entry size (24), so the loop always advances and the
/// number of entries is bounded by `len / 24 + 1`.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
fn file_stream_chain() {
    let buf = any_slice::<{ 2 * 24 + 4 }>();
    if let Ok(s) = FileStreamInformation::decode(&buf) {
        assert!(s.entries.len() <= buf.len() / 24 + 1);
        assert!(s.entries.capacity() <= grown_cap_bound(0, s.entries.len()));
        kani::cover!(s.entries.len() == 2);
    }
}

/// FILE_NOTIFY_INFORMATION chain (CHANGE_NOTIFY output): advances by at
/// least 12 bytes per entry and terminates within `len / 12 + 1` entries.
#[kani::proof]
#[kani::unwind(6)]
#[kani::stub(crate::wire::decode_utf16le, crate::kani_proofs::decode_utf16le_model)]
fn notify_information_chain() {
    let buf = any_slice::<{ 2 * 12 + 4 }>();
    if let Ok(v) = decode_notify_information(&buf) {
        assert!(v.len() <= buf.len() / 12 + 1);
        assert!(v.capacity() <= grown_cap_bound(0, v.len()));
        kani::cover!(v.len() == 2);
    }
}

/// Directory enumeration ([MS-FSCC] §2.4): iterating `DirectoryEntries`
/// over an arbitrary QUERY_DIRECTORY output buffer never panics, every name
/// slice lies inside the buffer, and the iterator terminates within
/// `len / fixed + 2` steps (each accepted `NextEntryOffset` advances by at
/// least the fixed entry size; a bad one yields one error, then `None`).
///
/// Bounds: the chain walk (`next`) is the same code for every class. It is
/// proven, with termination, for `FileNamesInformation` (fixed part 12
/// bytes, buffer up to 28 bytes, two decoded entries). Even that harness
/// takes 3.6 GB, because every step after the first decodes an entry at a
/// symbolic offset. For the six classes with the full 64 to 104-byte fixed
/// part, the harness decodes the first entry of an arbitrary buffer of up
/// to `fixed + 8` bytes. That covers `entry_at` at every offset:
/// `entry_at(pos)` only reads `buf[pos..]` and checks the name against
/// `buf.len()`, so it behaves exactly like `entry_at(0)` on
/// `buf.slice(pos..)`, and `next` only moves to offsets below `buf.len()`.
/// Decoding a second full entry at a symbolic offset passed 6.5 GB.
macro_rules! dir_class {
    ($(#[$doc:meta])* $name:ident, $class:expr, fixed = $fixed:expr, len = $len:expr, steps = $steps:expr, finish = $finish:expr, oks = $oks:expr) => {
        $(#[$doc])*
        #[kani::proof]
        #[kani::unwind(5)]
        fn $name() {
            const FIXED: usize = $fixed;
            let buf = any_bytes::<{ $len }>();
            let len = buf.len();
            let mut it = DirectoryEntries::new($class, buf).expect("directory class");
            let mut steps = 0usize;
            let mut oks = 0usize;
            let mut done = false;
            for _ in 0..$steps {
                match it.next() {
                    None => {
                        done = true;
                        break;
                    }
                    Some(Ok(e)) => {
                        assert!(e.file_name.as_bytes().len() <= len - FIXED);
                        let _ = e.reparse_tag();
                        oks += 1;
                    }
                    Some(Err(_)) => {}
                }
                steps += 1;
            }
            if $finish && !done {
                assert!(it.next().is_none());
            }
            assert!(steps <= len / FIXED + 2);
            kani::cover!(oks == $oks);
        }
    };
}

dir_class!(
    dir_names,
    FileInfoClass::NAMES,
    fixed = 12,
    len = 2 * 12 + 4,
    steps = 3,
    finish = true,
    oks = 2
);
dir_class!(
    dir_directory,
    FileInfoClass::DIRECTORY,
    fixed = 64,
    len = 64 + 8,
    steps = 1,
    finish = false,
    oks = 1
);
dir_class!(
    dir_full_directory,
    FileInfoClass::FULL_DIRECTORY,
    fixed = 68,
    len = 68 + 8,
    steps = 1,
    finish = false,
    oks = 1
);
dir_class!(
    dir_both_directory,
    FileInfoClass::BOTH_DIRECTORY,
    fixed = 94,
    len = 94 + 8,
    steps = 1,
    finish = false,
    oks = 1
);
dir_class!(
    dir_id_both_directory,
    FileInfoClass::ID_BOTH_DIRECTORY,
    fixed = 104,
    len = 104 + 8,
    steps = 1,
    finish = false,
    oks = 1
);
dir_class!(
    dir_id_full_directory,
    FileInfoClass::ID_FULL_DIRECTORY,
    fixed = 80,
    len = 80 + 8,
    steps = 1,
    finish = false,
    oks = 1
);
dir_class!(
    dir_id_extd_directory,
    FileInfoClass::ID_EXTD_DIRECTORY,
    fixed = 88,
    len = 88 + 8,
    steps = 1,
    finish = false,
    oks = 1
);

/// `DirectoryEntries::new` rejects every non-directory class without
/// panicking.
#[kani::proof]
fn dir_unknown_class() {
    let class = FileInfoClass(kani::any());
    let r = DirectoryEntries::new(class, bytes::Bytes::new());
    assert_eq!(r.is_ok(), is_directory_class(class));
    kani::cover!(r.is_err());
}

/// FILETIME conversions on any 64-bit wire value never panic or overflow
/// (`to_system_time`, `to_unix_f64`, `Display`-free paths).
#[kani::proof]
fn filetime_conversions() {
    let t = FileTime(kani::any());
    let s = t.to_system_time();
    let f = t.to_unix_f64();
    assert_eq!(s.is_some(), f.is_some());
    kani::cover!(s.is_some());
}
