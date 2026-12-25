//! The flag types against the tables of the specifications: MS-SMB2
//! (v20260928), MS-NLMP (v20261110) and MS-FSCC (v20251121).
//!
//! The tables below were extracted from the published PDF files by a script,
//! not copied from this crate's definitions.

use crate::auth::ntlm::NegotiateFlags;
use crate::fscc::{
    AccessMask, CreateOptions, DispositionFlags, FileAttributes, FsAttributes, RenameFlags,
    ShareAccess,
};
use crate::header::HeaderFlags;
use crate::msg::*;
use crate::types::{Capabilities, SecurityMode};

/// The first list pairs our constants with the document's names and values;
/// the second has the bits the document names or reserves and we do not name.
macro_rules! check {
    (
        $Type:ident, $width:literal $(byte)? $(bytes)?,
        [$($CONST:ident = $name:literal $value:literal,)*],
        [$($other:literal $bit:literal,)*]
    ) => {{
        assert_eq!(size_of::<$Type>(), $width, "width of the field");
        let known = [$(($Type::$CONST, $name, $value)),*];
        for (flag, name, value) in known {
            assert_eq!(flag.bits(), value, "{name}");
        }
        // No bit has a name here that has none in the document.
        let all = known.iter().fold(0, |all, (_, _, value)| all | value);
        assert_eq!($Type::all().bits(), all, "named bits");
        // A peer may set the others: they are kept, shown, and change no
        // answer about a bit we know.
        let others: &[(&str, _)] = &[$(($other, $bit)),*];
        for &(name, bit) in others {
            let alone = $Type::from_bits_retain(bit);
            assert_eq!(alone.bits(), bit, "{name}");
            assert_eq!(format!("{alone:?}"), format!("{}({bit:#x})", stringify!($Type)));
            for (flag, known_name, value) in known {
                assert!(!alone.contains(flag), "{name} and {known_name}");
                assert!($Type::from_bits_retain(bit | value).contains(flag));
            }
        }
    }};
}

// spec: MS-SMB2:2.2.1.1:1, MS-SMB2:2.2.1.2:1
// MS-SMB2, 2.2.1.1; MS-SMB2, 2.2.1.2: the names and values of the table.
#[test]
fn header_flags() {
    check!(
        HeaderFlags, 4 bytes,
        [
            SERVER_TO_REDIR = "SMB2_FLAGS_SERVER_TO_REDIR" 0x1,
            ASYNC_COMMAND = "SMB2_FLAGS_ASYNC_COMMAND" 0x2,
            RELATED_OPERATIONS = "SMB2_FLAGS_RELATED_OPERATIONS" 0x4,
            SIGNED = "SMB2_FLAGS_SIGNED" 0x8,
            PRIORITY_MASK = "SMB2_FLAGS_PRIORITY_MASK" 0x70,
            DFS_OPERATIONS = "SMB2_FLAGS_DFS_OPERATIONS" 0x10000000,
            REPLAY_OPERATION = "SMB2_FLAGS_REPLAY_OPERATION" 0x20000000,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.3:1, MS-SMB2:2.2.4:1, MS-SMB2:2.2.5:1
// MS-SMB2, 2.2.3; MS-SMB2, 2.2.4; MS-SMB2, 2.2.5: the names and values
// of the table.
// The field of 2.2.5 is one byte; the encoder of SESSION_SETUP writes the low
// one.
#[test]
fn security_mode() {
    check!(
        SecurityMode, 2 bytes,
        [
            SIGNING_ENABLED = "SMB2_NEGOTIATE_SIGNING_ENABLED" 0x1,
            SIGNING_REQUIRED = "SMB2_NEGOTIATE_SIGNING_REQUIRED" 0x2,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.3:2, MS-SMB2:2.2.4:2
// MS-SMB2, 2.2.3; MS-SMB2, 2.2.4: the names and values of the table.
#[test]
fn capabilities() {
    check!(
        Capabilities, 4 bytes,
        [
            DFS = "SMB2_GLOBAL_CAP_DFS" 0x1,
            LEASING = "SMB2_GLOBAL_CAP_LEASING" 0x2,
            LARGE_MTU = "SMB2_GLOBAL_CAP_LARGE_MTU" 0x4,
            MULTI_CHANNEL = "SMB2_GLOBAL_CAP_MULTI_CHANNEL" 0x8,
            PERSISTENT_HANDLES = "SMB2_GLOBAL_CAP_PERSISTENT_HANDLES" 0x10,
            DIRECTORY_LEASING = "SMB2_GLOBAL_CAP_DIRECTORY_LEASING" 0x20,
            ENCRYPTION = "SMB2_GLOBAL_CAP_ENCRYPTION" 0x40,
            NOTIFICATIONS = "SMB2_GLOBAL_CAP_NOTIFICATIONS" 0x80,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.5:2
// MS-SMB2, 2.2.5: the names and values of the table.
#[test]
fn session_setup_request_flags() {
    check!(
        SessionSetupRequestFlags, 1 byte,
        [
            BINDING = "SMB2_SESSION_FLAG_BINDING" 0x1,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.6:1
// MS-SMB2, 2.2.6: the names and values of the table.
#[test]
fn session_flags() {
    check!(
        SessionFlags, 2 bytes,
        [
            IS_GUEST = "SMB2_SESSION_FLAG_IS_GUEST" 0x1,
            IS_NULL = "SMB2_SESSION_FLAG_IS_NULL" 0x2,
            ENCRYPT_DATA = "SMB2_SESSION_FLAG_ENCRYPT_DATA" 0x4,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.9:1
// MS-SMB2, 2.2.9: the names and values of the table.
#[test]
fn tree_connect_flags() {
    check!(
        TreeConnectFlags, 2 bytes,
        [
            CLUSTER_RECONNECT = "SMB2_TREE_CONNECT_FLAG_CLUSTER_RECONNECT" 0x1,
            REDIRECT_TO_OWNER = "SMB2_TREE_CONNECT_FLAG_REDIRECT_TO_OWNER" 0x2,
            EXTENSION_PRESENT = "SMB2_TREE_CONNECT_FLAG_EXTENSION_PRESENT" 0x4,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.10:1, MS-SMB2:2.2.10:2
// MS-SMB2, 2.2.10: the names and values of the table.
#[test]
fn share_flags() {
    check!(
        ShareFlags, 4 bytes,
        [
            DFS = "SMB2_SHAREFLAG_DFS" 0x1,
            DFS_ROOT = "SMB2_SHAREFLAG_DFS_ROOT" 0x2,
            AUTO_CACHING = "SMB2_SHAREFLAG_AUTO_CACHING" 0x10,
            VDO_CACHING = "SMB2_SHAREFLAG_VDO_CACHING" 0x20,
            NO_CACHING = "SMB2_SHAREFLAG_NO_CACHING" 0x30,
            RESTRICT_EXCLUSIVE_OPENS = "SMB2_SHAREFLAG_RESTRICT_EXCLUSIVE_OPENS" 0x100,
            FORCE_SHARED_DELETE = "SMB2_SHAREFLAG_FORCE_SHARED_DELETE" 0x200,
            ALLOW_NAMESPACE_CACHING = "SMB2_SHAREFLAG_ALLOW_NAMESPACE_CACHING" 0x400,
            ACCESS_BASED_DIRECTORY_ENUM = "SMB2_SHAREFLAG_ACCESS_BASED_DIRECTORY_ENUM" 0x800,
            FORCE_LEVELII_OPLOCK = "SMB2_SHAREFLAG_FORCE_LEVELII_OPLOCK" 0x1000,
            ENABLE_HASH_V1 = "SMB2_SHAREFLAG_ENABLE_HASH_V1" 0x2000,
            ENABLE_HASH_V2 = "SMB2_SHAREFLAG_ENABLE_HASH_V2" 0x4000,
            ENCRYPT_DATA = "SMB2_SHAREFLAG_ENCRYPT_DATA" 0x8000,
            IDENTITY_REMOTING = "SMB2_SHAREFLAG_IDENTITY_REMOTING" 0x40000,
            COMPRESS_DATA = "SMB2_SHAREFLAG_COMPRESS_DATA" 0x100000,
            ISOLATED_TRANSPORT = "SMB2_SHAREFLAG_ISOLATED_TRANSPORT" 0x200000,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.10:3
// MS-SMB2, 2.2.10: the names and values of the table.
#[test]
fn share_capabilities() {
    check!(
        ShareCapabilities, 4 bytes,
        [
            DFS = "SMB2_SHARE_CAP_DFS" 0x8,
            CONTINUOUS_AVAILABILITY = "SMB2_SHARE_CAP_CONTINUOUS_AVAILABILITY" 0x10,
            SCALEOUT = "SMB2_SHARE_CAP_SCALEOUT" 0x20,
            CLUSTER = "SMB2_SHARE_CAP_CLUSTER" 0x40,
            ASYMMETRIC = "SMB2_SHARE_CAP_ASYMMETRIC" 0x80,
            REDIRECT_TO_OWNER = "SMB2_SHARE_CAP_REDIRECT_TO_OWNER" 0x100,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.13:1
// MS-SMB2, 2.2.13: the names and values of the table.
#[test]
fn share_access() {
    check!(
        ShareAccess, 4 bytes,
        [
            READ = "FILE_SHARE_READ" 0x1,
            WRITE = "FILE_SHARE_WRITE" 0x2,
            DELETE = "FILE_SHARE_DELETE" 0x4,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.13:2
// MS-SMB2, 2.2.13: the names and values of the table.
#[test]
fn create_options() {
    check!(
        CreateOptions, 4 bytes,
        [
            DIRECTORY_FILE = "FILE_DIRECTORY_FILE" 0x1,
            WRITE_THROUGH = "FILE_WRITE_THROUGH" 0x2,
            SEQUENTIAL_ONLY = "FILE_SEQUENTIAL_ONLY" 0x4,
            NO_INTERMEDIATE_BUFFERING = "FILE_NO_INTERMEDIATE_BUFFERING" 0x8,
            SYNCHRONOUS_IO_ALERT = "FILE_SYNCHRONOUS_IO_ALERT" 0x10,
            SYNCHRONOUS_IO_NONALERT = "FILE_SYNCHRONOUS_IO_NONALERT" 0x20,
            NON_DIRECTORY_FILE = "FILE_NON_DIRECTORY_FILE" 0x40,
            COMPLETE_IF_OPLOCKED = "FILE_COMPLETE_IF_OPLOCKED" 0x100,
            NO_EA_KNOWLEDGE = "FILE_NO_EA_KNOWLEDGE" 0x200,
            OPEN_REMOTE_INSTANCE = "FILE_OPEN_REMOTE_INSTANCE" 0x400,
            RANDOM_ACCESS = "FILE_RANDOM_ACCESS" 0x800,
            DELETE_ON_CLOSE = "FILE_DELETE_ON_CLOSE" 0x1000,
            OPEN_BY_FILE_ID = "FILE_OPEN_BY_FILE_ID" 0x2000,
            OPEN_FOR_BACKUP_INTENT = "FILE_OPEN_FOR_BACKUP_INTENT" 0x4000,
            NO_COMPRESSION = "FILE_NO_COMPRESSION" 0x8000,
            OPEN_REQUIRING_OPLOCK = "FILE_OPEN_REQUIRING_OPLOCK" 0x10000,
            DISALLOW_EXCLUSIVE = "FILE_DISALLOW_EXCLUSIVE" 0x20000,
            RESERVE_OPFILTER = "FILE_RESERVE_OPFILTER" 0x100000,
            OPEN_REPARSE_POINT = "FILE_OPEN_REPARSE_POINT" 0x200000,
            OPEN_NO_RECALL = "FILE_OPEN_NO_RECALL" 0x400000,
            OPEN_FOR_FREE_SPACE_QUERY = "FILE_OPEN_FOR_FREE_SPACE_QUERY" 0x800000,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.13.1.1:1
// MS-SMB2, 2.2.13.1.1: the names and values of the table.
#[test]
fn access_mask() {
    check!(
        AccessMask, 4 bytes,
        [
            FILE_READ_DATA = "FILE_READ_DATA" 0x1,
            FILE_WRITE_DATA = "FILE_WRITE_DATA" 0x2,
            FILE_APPEND_DATA = "FILE_APPEND_DATA" 0x4,
            FILE_READ_EA = "FILE_READ_EA" 0x8,
            FILE_WRITE_EA = "FILE_WRITE_EA" 0x10,
            FILE_EXECUTE = "FILE_EXECUTE" 0x20,
            FILE_DELETE_CHILD = "FILE_DELETE_CHILD" 0x40,
            FILE_READ_ATTRIBUTES = "FILE_READ_ATTRIBUTES" 0x80,
            FILE_WRITE_ATTRIBUTES = "FILE_WRITE_ATTRIBUTES" 0x100,
            DELETE = "DELETE" 0x10000,
            READ_CONTROL = "READ_CONTROL" 0x20000,
            WRITE_DAC = "WRITE_DAC" 0x40000,
            WRITE_OWNER = "WRITE_OWNER" 0x80000,
            SYNCHRONIZE = "SYNCHRONIZE" 0x100000,
            ACCESS_SYSTEM_SECURITY = "ACCESS_SYSTEM_SECURITY" 0x1000000,
            MAXIMUM_ALLOWED = "MAXIMUM_ALLOWED" 0x2000000,
            GENERIC_ALL = "GENERIC_ALL" 0x10000000,
            GENERIC_EXECUTE = "GENERIC_EXECUTE" 0x20000000,
            GENERIC_WRITE = "GENERIC_WRITE" 0x40000000,
            GENERIC_READ = "GENERIC_READ" 0x80000000,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.13.1.2:1
// MS-SMB2, 2.2.13.1.2: the names and values of the table.
#[test]
fn access_mask_of_a_directory() {
    check!(
        AccessMask, 4 bytes,
        [
            FILE_READ_EA = "FILE_READ_EA" 0x8,
            FILE_WRITE_EA = "FILE_WRITE_EA" 0x10,
            FILE_DELETE_CHILD = "FILE_DELETE_CHILD" 0x40,
            FILE_READ_ATTRIBUTES = "FILE_READ_ATTRIBUTES" 0x80,
            FILE_WRITE_ATTRIBUTES = "FILE_WRITE_ATTRIBUTES" 0x100,
            DELETE = "DELETE" 0x10000,
            READ_CONTROL = "READ_CONTROL" 0x20000,
            WRITE_DAC = "WRITE_DAC" 0x40000,
            WRITE_OWNER = "WRITE_OWNER" 0x80000,
            SYNCHRONIZE = "SYNCHRONIZE" 0x100000,
            ACCESS_SYSTEM_SECURITY = "ACCESS_SYSTEM_SECURITY" 0x1000000,
            MAXIMUM_ALLOWED = "MAXIMUM_ALLOWED" 0x2000000,
            GENERIC_ALL = "GENERIC_ALL" 0x10000000,
            GENERIC_EXECUTE = "GENERIC_EXECUTE" 0x20000000,
            GENERIC_WRITE = "GENERIC_WRITE" 0x40000000,
            GENERIC_READ = "GENERIC_READ" 0x80000000,
            FILE_LIST_DIRECTORY = "FILE_LIST_DIRECTORY" 0x1,
            FILE_ADD_FILE = "FILE_ADD_FILE" 0x2,
            FILE_ADD_SUBDIRECTORY = "FILE_ADD_SUBDIRECTORY" 0x4,
            FILE_TRAVERSE = "FILE_TRAVERSE" 0x20,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.13.2.8:1, MS-SMB2:2.2.14.2.10:1, MS-SMB2:2.2.23.2:1
// MS-SMB2, 2.2.13.2.8; MS-SMB2, 2.2.14.2.10; MS-SMB2, 2.2.23.2: the
// names and values of the table.
#[test]
fn lease_state() {
    check!(
        LeaseState, 4 bytes,
        [
            READ_CACHING = "SMB2_LEASE_READ_CACHING" 0x1,
            HANDLE_CACHING = "SMB2_LEASE_HANDLE_CACHING" 0x2,
            WRITE_CACHING = "SMB2_LEASE_WRITE_CACHING" 0x4,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.15:1, MS-SMB2:2.2.16:1
// MS-SMB2, 2.2.15; MS-SMB2, 2.2.16: the names and values of the table.
#[test]
fn close_flags() {
    check!(
        CloseFlags, 2 bytes,
        [
            POSTQUERY_ATTRIB = "SMB2_CLOSE_FLAG_POSTQUERY_ATTRIB" 0x1,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.19:1
// MS-SMB2, 2.2.19: the names and values of the table.
#[test]
fn read_flags() {
    check!(
        ReadFlags, 1 byte,
        [
            UNBUFFERED = "SMB2_READFLAG_READ_UNBUFFERED" 0x1,
            REQUEST_COMPRESSED = "SMB2_READFLAG_REQUEST_COMPRESSED" 0x2,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.21:1
// MS-SMB2, 2.2.21: the names and values of the table.
#[test]
fn write_flags() {
    check!(
        WriteFlags, 4 bytes,
        [
            WRITE_THROUGH = "SMB2_WRITEFLAG_WRITE_THROUGH" 0x1,
            UNBUFFERED = "SMB2_WRITEFLAG_WRITE_UNBUFFERED" 0x2,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.26.1:1
// MS-SMB2, 2.2.26.1: the names and values of the table.
#[test]
fn lock_flags() {
    check!(
        LockFlags, 4 bytes,
        [
            SHARED = "SMB2_LOCKFLAG_SHARED_LOCK" 0x1,
            EXCLUSIVE = "SMB2_LOCKFLAG_EXCLUSIVE_LOCK" 0x2,
            UNLOCK = "SMB2_LOCKFLAG_UNLOCK" 0x4,
            FAIL_IMMEDIATELY = "SMB2_LOCKFLAG_FAIL_IMMEDIATELY" 0x10,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.33:1
// MS-SMB2, 2.2.33: the names and values of the table.
#[test]
fn query_directory_flags() {
    check!(
        QueryDirectoryFlags, 1 byte,
        [
            RESTART_SCANS = "SMB2_RESTART_SCANS" 0x1,
            RETURN_SINGLE_ENTRY = "SMB2_RETURN_SINGLE_ENTRY" 0x2,
            INDEX_SPECIFIED = "SMB2_INDEX_SPECIFIED" 0x4,
            REOPEN = "SMB2_REOPEN" 0x10,
        ],
        []
    );
}

// spec: MS-SMB2:2.2.35:1
// MS-SMB2, 2.2.35: the names and values of the table.
#[test]
fn completion_filter() {
    check!(
        CompletionFilter, 4 bytes,
        [
            FILE_NAME = "FILE_NOTIFY_CHANGE_FILE_NAME" 0x1,
            DIR_NAME = "FILE_NOTIFY_CHANGE_DIR_NAME" 0x2,
            ATTRIBUTES = "FILE_NOTIFY_CHANGE_ATTRIBUTES" 0x4,
            SIZE = "FILE_NOTIFY_CHANGE_SIZE" 0x8,
            LAST_WRITE = "FILE_NOTIFY_CHANGE_LAST_WRITE" 0x10,
            LAST_ACCESS = "FILE_NOTIFY_CHANGE_LAST_ACCESS" 0x20,
            CREATION = "FILE_NOTIFY_CHANGE_CREATION" 0x40,
            EA = "FILE_NOTIFY_CHANGE_EA" 0x80,
            SECURITY = "FILE_NOTIFY_CHANGE_SECURITY" 0x100,
            STREAM_NAME = "FILE_NOTIFY_CHANGE_STREAM_NAME" 0x200,
            STREAM_SIZE = "FILE_NOTIFY_CHANGE_STREAM_SIZE" 0x400,
            STREAM_WRITE = "FILE_NOTIFY_CHANGE_STREAM_WRITE" 0x800,
        ],
        []
    );
}

// spec: MS-FSCC:2.4.43:1
// MS-FSCC, 2.4.43: the names and values of the table. Left out: its two names
// for a pair of bits, 0x30 and 0x180.
#[test]
fn rename_flags() {
    check!(
        RenameFlags, 4 bytes,
        [
            REPLACE_IF_EXISTS = "FILE_RENAME_REPLACE_IF_EXISTS" 0x1,
            POSIX_SEMANTICS = "FILE_RENAME_POSIX_SEMANTICS" 0x2,
            SUPPRESS_PIN_STATE_INHERITANCE = "FILE_RENAME_SUPPRESS_PIN_STATE_INHERITANCE" 0x4,
            SUPPRESS_STORAGE_RESERVE_INHERITANCE = "FILE_RENAME_SUPPRESS_STORAGE_RESERVE_INHERITANCE" 0x8,
            NO_INCREASE_AVAILABLE_SPACE = "FILE_RENAME_NO_INCREASE_AVAILABLE_SPACE" 0x10,
            NO_DECREASE_AVAILABLE_SPACE = "FILE_RENAME_NO_DECREASE_AVAILABLE_SPACE" 0x20,
            IGNORE_READONLY_ATTRIBUTE = "FILE_RENAME_IGNORE_READONLY_ATTRIBUTE" 0x40,
            FORCE_RESIZE_TARGET_SR = "FILE_RENAME_FORCE_RESIZE_TARGET_SR" 0x80,
            FORCE_RESIZE_SOURCE_SR = "FILE_RENAME_FORCE_RESIZE_SOURCE_SR" 0x100,
        ],
        []
    );
}

// spec: MS-FSCC:2.4.12:1
// MS-FSCC, 2.4.12: the names and values of the table.
#[test]
fn disposition_flags() {
    check!(
        DispositionFlags, 4 bytes,
        [
            DELETE = "FILE_DISPOSITION_DELETE" 0x1,
            POSIX_SEMANTICS = "FILE_DISPOSITION_POSIX_SEMANTICS" 0x2,
            FORCE_IMAGE_SECTION_CHECK = "FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK" 0x4,
            ON_CLOSE = "FILE_DISPOSITION_ON_CLOSE" 0x8,
            IGNORE_READONLY_ATTRIBUTE = "FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE" 0x10,
        ],
        []
    );
}

// spec: MS-FSCC:2.6:1
// MS-FSCC, 2.6: the names and values of the table.
#[test]
fn file_attributes() {
    check!(
        FileAttributes, 4 bytes,
        [
            READONLY = "FILE_ATTRIBUTE_READONLY" 0x1,
            HIDDEN = "FILE_ATTRIBUTE_HIDDEN" 0x2,
            SYSTEM = "FILE_ATTRIBUTE_SYSTEM" 0x4,
            DIRECTORY = "FILE_ATTRIBUTE_DIRECTORY" 0x10,
            ARCHIVE = "FILE_ATTRIBUTE_ARCHIVE" 0x20,
            NORMAL = "FILE_ATTRIBUTE_NORMAL" 0x80,
            TEMPORARY = "FILE_ATTRIBUTE_TEMPORARY" 0x100,
            SPARSE_FILE = "FILE_ATTRIBUTE_SPARSE_FILE" 0x200,
            REPARSE_POINT = "FILE_ATTRIBUTE_REPARSE_POINT" 0x400,
            COMPRESSED = "FILE_ATTRIBUTE_COMPRESSED" 0x800,
            OFFLINE = "FILE_ATTRIBUTE_OFFLINE" 0x1000,
            NOT_CONTENT_INDEXED = "FILE_ATTRIBUTE_NOT_CONTENT_INDEXED" 0x2000,
            ENCRYPTED = "FILE_ATTRIBUTE_ENCRYPTED" 0x4000,
            INTEGRITY_STREAM = "FILE_ATTRIBUTE_INTEGRITY_STREAM" 0x8000,
            NO_SCRUB_DATA = "FILE_ATTRIBUTE_NO_SCRUB_DATA" 0x20000,
            RECALL_ON_OPEN = "FILE_ATTRIBUTE_RECALL_ON_OPEN" 0x40000,
            PINNED = "FILE_ATTRIBUTE_PINNED" 0x80000,
            UNPINNED = "FILE_ATTRIBUTE_UNPINNED" 0x100000,
            RECALL_ON_DATA_ACCESS = "FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS" 0x400000,
        ],
        []
    );
}

// spec: MS-FSCC:2.5.1:1, MS-FSCC:2.5.1:2
// MS-FSCC, 2.5.1: the names and values of the table.
#[test]
fn fs_attributes() {
    check!(
        FsAttributes, 4 bytes,
        [
            CASE_SENSITIVE_SEARCH = "FILE_CASE_SENSITIVE_SEARCH" 0x1,
            CASE_PRESERVED_NAMES = "FILE_CASE_PRESERVED_NAMES" 0x2,
            UNICODE_ON_DISK = "FILE_UNICODE_ON_DISK" 0x4,
            PERSISTENT_ACLS = "FILE_PERSISTENT_ACLS" 0x8,
            FILE_COMPRESSION = "FILE_FILE_COMPRESSION" 0x10,
            VOLUME_QUOTAS = "FILE_VOLUME_QUOTAS" 0x20,
            SUPPORTS_SPARSE_FILES = "FILE_SUPPORTS_SPARSE_FILES" 0x40,
            SUPPORTS_REPARSE_POINTS = "FILE_SUPPORTS_REPARSE_POINTS" 0x80,
            SUPPORTS_REMOTE_STORAGE = "FILE_SUPPORTS_REMOTE_STORAGE" 0x100,
            VOLUME_IS_COMPRESSED = "FILE_VOLUME_IS_COMPRESSED" 0x8000,
            SUPPORTS_OBJECT_IDS = "FILE_SUPPORTS_OBJECT_IDS" 0x10000,
            SUPPORTS_ENCRYPTION = "FILE_SUPPORTS_ENCRYPTION" 0x20000,
            NAMED_STREAMS = "FILE_NAMED_STREAMS" 0x40000,
            READ_ONLY_VOLUME = "FILE_READ_ONLY_VOLUME" 0x80000,
            SUPPORTS_HARD_LINKS = "FILE_SUPPORTS_HARD_LINKS" 0x400000,
            SUPPORTS_EXTENDED_ATTRIBUTES = "FILE_SUPPORTS_EXTENDED_ATTRIBUTES" 0x800000,
            SUPPORTS_BLOCK_REFCOUNTING = "FILE_SUPPORTS_BLOCK_REFCOUNTING" 0x8000000,
            SUPPORTS_POSIX_UNLINK_RENAME = "FILE_SUPPORTS_POSIX_UNLINK_RENAME" 0x400,
        ],
        [
            "FILE_SUPPORTS_USN_JOURNAL" 0x2000000,
            "FILE_SUPPORTS_OPEN_BY_FILE_ID" 0x1000000,
            "FILE_SUPPORTS_TRANSACTIONS" 0x200000,
            "FILE_SEQUENTIAL_WRITE_ONCE" 0x100000,
            "FILE_RETURNS_CLEANUP_RESULT_INFO" 0x200,
            "FILE_SUPPORT_INTEGRITY_STREAMS" 0x4000000,
            "FILE_SUPPORTS_SPARSE_VDL" 0x10000000,
        ]
    );
}

// spec: MS-NLMP:2.2.2.5:1, MS-NLMP:2.2.2.5:2, MS-NLMP:2.2.2.5:3, MS-NLMP:2.2.2.5:4, MS-NLMP:2.2.2.5:5, MS-NLMP:2.2.2.5:6, MS-NLMP:2.2.2.5:7, MS-NLMP:2.2.2.5:8, MS-NLMP:2.2.2.5:9, MS-NLMP:2.2.2.5:10, MS-NLMP:2.2.2.5:11, MS-NLMP:2.2.2.5:12, MS-NLMP:2.2.2.5:13, MS-NLMP:2.2.2.5:14, MS-NLMP:2.2.2.5:15, MS-NLMP:2.2.2.5:16, MS-NLMP:2.2.2.5:17, MS-NLMP:2.2.2.5:18, MS-NLMP:2.2.2.5:19, MS-NLMP:2.2.2.5:20, MS-NLMP:2.2.2.5:21, MS-NLMP:2.2.2.5:22
// MS-NLMP, 2.2.2.5: the value is the place of the flag's letter in the
// diagram, which begins with bit 31.
#[test]
fn negotiate_flags() {
    check!(
        NegotiateFlags, 4 bytes,
        [
            KEY_56 = "NTLMSSP_NEGOTIATE_56" 0x80000000,
            KEY_EXCH = "NTLMSSP_NEGOTIATE_KEY_EXCH" 0x40000000,
            KEY_128 = "NTLMSSP_NEGOTIATE_128" 0x20000000,
            VERSION = "NTLMSSP_NEGOTIATE_VERSION" 0x2000000,
            TARGET_INFO = "NTLMSSP_NEGOTIATE_TARGET_INFO" 0x800000,
            REQUEST_NON_NT_SESSION_KEY = "NTLMSSP_REQUEST_NON_NT_SESSION_KEY" 0x400000,
            IDENTIFY = "NTLMSSP_NEGOTIATE_IDENTIFY" 0x100000,
            EXTENDED_SESSION_SECURITY = "NTLMSSP_NEGOTIATE_EXTENDED_SESSIONSECURITY" 0x80000,
            TARGET_TYPE_SERVER = "NTLMSSP_TARGET_TYPE_SERVER" 0x20000,
            TARGET_TYPE_DOMAIN = "NTLMSSP_TARGET_TYPE_DOMAIN" 0x10000,
            ALWAYS_SIGN = "NTLMSSP_NEGOTIATE_ALWAYS_SIGN" 0x8000,
            OEM_WORKSTATION_SUPPLIED = "NTLMSSP_NEGOTIATE_OEM_WORKSTATION_SUPPLIED" 0x2000,
            OEM_DOMAIN_SUPPLIED = "NTLMSSP_NEGOTIATE_OEM_DOMAIN_SUPPLIED" 0x1000,
            ANONYMOUS = "bit J" 0x800,
            NTLM = "NTLMSSP_NEGOTIATE_NTLM" 0x200,
            LM_KEY = "NTLMSSP_NEGOTIATE_LM_KEY" 0x80,
            DATAGRAM = "NTLMSSP_NEGOTIATE_DATAGRAM" 0x40,
            SEAL = "NTLMSSP_NEGOTIATE_SEAL" 0x20,
            SIGN = "NTLMSSP_NEGOTIATE_SIGN" 0x10,
            REQUEST_TARGET = "NTLMSSP_REQUEST_TARGET" 0x4,
            OEM = "NTLM_NEGOTIATE_OEM" 0x2,
            UNICODE = "NTLMSSP_NEGOTIATE_UNICODE" 0x1,
        ],
        [
            "r1" 0x10000000,
            "r2" 0x8000000,
            "r3" 0x4000000,
            "r4" 0x1000000,
            "r5" 0x200000,
            "r6" 0x40000,
            "r7" 0x4000,
            "r8" 0x400,
            "r9" 0x100,
            "r10" 0x8,
        ]
    );
}

// spec: none
// Our own default. The rows of MS-NLMP, 2.2.2.5, about the unused bits r1 to
// r10 are proved on the messages, in `auth/ntlm.rs`.
#[test]
fn the_client_asks_for_no_unused_bit() {
    let asked = NegotiateFlags::CLIENT_DEFAULT;
    assert!(NegotiateFlags::all().contains(asked), "{asked:?}");
}
