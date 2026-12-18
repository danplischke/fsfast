//! Contract tests for fsfast-core's public value types: errors, options,
//! values and byte ranges.
//!
//! Written to kill the mutants cargo-mutants found surviving in the
//! formal + quality wave baseline (docs/verification/mutants.md). Each test
//! pins behaviour that backends and the Python layer rely on, so a change
//! that silently alters it (an errno, a Python type name in an error message,
//! an option coercion rule) fails here instead of in a backend.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::time::Duration;

use fsfast_core::{
    ByteRange, Detail, Error, ErrorKind, OptionReader, Options, Value, coalesce_ranges,
};

// --- ErrorKind ----------------------------------------------------------------

/// The Python layer raises `OSError(errno, ...)` with these numbers, so they
/// are part of the user-visible contract (Linux errno values).
#[test]
fn error_kind_errno_values() {
    let expect = [
        (ErrorKind::NotFound, Some(2)),
        (ErrorKind::PermissionDenied, Some(13)),
        (ErrorKind::AlreadyExists, Some(17)),
        (ErrorKind::NotADirectory, Some(20)),
        (ErrorKind::IsADirectory, Some(21)),
        (ErrorKind::InvalidInput, Some(22)),
        (ErrorKind::DirectoryNotEmpty, Some(39)),
        (ErrorKind::Unsupported, Some(95)),
        (ErrorKind::Timeout, Some(110)),
        (ErrorKind::ConnectionFailed, Some(104)),
        (ErrorKind::Io, Some(5)),
        (ErrorKind::Cancelled, Some(125)),
        (ErrorKind::Throttled, Some(11)),
        (ErrorKind::PreconditionFailed, None),
        (ErrorKind::Protocol, None),
        (ErrorKind::Other, None),
    ];
    for (kind, errno) in expect {
        assert_eq!(kind.errno(), errno, "{kind:?}");
    }
}

#[test]
fn error_kind_strings_and_display() {
    let expect = [
        (ErrorKind::NotFound, "not found"),
        (ErrorKind::PermissionDenied, "permission denied"),
        (ErrorKind::AlreadyExists, "already exists"),
        (ErrorKind::IsADirectory, "is a directory"),
        (ErrorKind::NotADirectory, "not a directory"),
        (ErrorKind::DirectoryNotEmpty, "directory not empty"),
        (ErrorKind::InvalidInput, "invalid input"),
        (ErrorKind::Unsupported, "unsupported"),
        (ErrorKind::Timeout, "timed out"),
        (ErrorKind::PreconditionFailed, "precondition failed"),
        (ErrorKind::Throttled, "throttled"),
        (ErrorKind::ConnectionFailed, "connection failed"),
        (ErrorKind::Protocol, "protocol error"),
        (ErrorKind::Io, "i/o error"),
        (ErrorKind::Cancelled, "cancelled"),
        (ErrorKind::Other, "error"),
    ];
    for (kind, s) in expect {
        assert_eq!(kind.as_str(), s);
        assert_eq!(kind.to_string(), s);
    }
}

// --- Error ----------------------------------------------------------------------

#[test]
fn error_accessors() {
    let e = Error::not_found("bucket/key");
    assert_eq!(e.message(), "no such file or directory");
    assert_eq!(e.path(), Some("bucket/key"));
    assert_eq!(Error::invalid_input("bad").path(), None);
    assert_eq!(Error::invalid_input("bad").message(), "bad");
}

#[test]
fn error_source_chain_is_exposed() {
    let io = std::io::Error::other("disk on fire");
    let e = Error::new(ErrorKind::Io, "write failed").with_source(io);
    let src = e.source().expect("source must be exposed");
    assert_eq!(src.to_string(), "disk on fire");
    assert!(Error::invalid_input("x").source().is_none());

    let from_io: Error = std::io::Error::from_raw_os_error(2).into();
    assert!(from_io.source().is_some());
}

/// Every `std::io::ErrorKind` arm of `From<io::Error>`.
#[test]
fn error_from_io_kinds() {
    use std::io::ErrorKind as Io;
    let expect = [
        (Io::NotFound, ErrorKind::NotFound),
        (Io::PermissionDenied, ErrorKind::PermissionDenied),
        (Io::AlreadyExists, ErrorKind::AlreadyExists),
        (Io::IsADirectory, ErrorKind::IsADirectory),
        (Io::NotADirectory, ErrorKind::NotADirectory),
        (Io::DirectoryNotEmpty, ErrorKind::DirectoryNotEmpty),
        (Io::InvalidInput, ErrorKind::InvalidInput),
        (Io::InvalidData, ErrorKind::InvalidInput),
        (Io::InvalidFilename, ErrorKind::InvalidInput),
        (Io::Unsupported, ErrorKind::Unsupported),
        (Io::TimedOut, ErrorKind::Timeout),
        (Io::ConnectionRefused, ErrorKind::ConnectionFailed),
        (Io::ConnectionReset, ErrorKind::ConnectionFailed),
        (Io::ConnectionAborted, ErrorKind::ConnectionFailed),
        (Io::NotConnected, ErrorKind::ConnectionFailed),
        (Io::BrokenPipe, ErrorKind::ConnectionFailed),
        (Io::HostUnreachable, ErrorKind::ConnectionFailed),
        (Io::NetworkUnreachable, ErrorKind::ConnectionFailed),
        (Io::NetworkDown, ErrorKind::ConnectionFailed),
        (Io::AddrNotAvailable, ErrorKind::ConnectionFailed),
        (Io::UnexpectedEof, ErrorKind::Protocol),
        (Io::Interrupted, ErrorKind::Throttled),
        (Io::WouldBlock, ErrorKind::Throttled),
        (Io::Other, ErrorKind::Io),
    ];
    for (io, kind) in expect {
        let e: Error = std::io::Error::from(io).into();
        assert_eq!(e.kind(), kind, "{io:?}");
        assert!(e.details().is_empty(), "no raw errno for {io:?}");
    }
    // EACCES; on Windows the system's codes are not errnos:
    // ERROR_ACCESS_DENIED.
    let denied = if cfg!(windows) { 5 } else { 13 };
    let e: Error = std::io::Error::from_raw_os_error(denied).into();
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    assert_eq!(e.details(), &[Detail::Errno(denied)]);
}

// --- OptionReader ---------------------------------------------------------------

fn opts(pairs: &[(&str, Value)]) -> Options {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

#[test]
fn option_value_returns_and_consumes() {
    let mut r = OptionReader::new("t", opts(&[("x", Value::Int(3)), ("n", Value::Null)]));
    assert_eq!(r.value("x"), Some(Value::Int(3)));
    assert_eq!(r.value("n"), None);
    assert_eq!(r.value("missing"), None);
    r.finish().unwrap();
}

/// `string_any` returns the first alias that is set and consumes all of them.
#[test]
fn option_string_any_aliases() {
    let mut r = OptionReader::new("t", opts(&[("b", "second".into()), ("c", "third".into())]));
    assert_eq!(
        r.string_any(&["a", "b", "c"]).unwrap().as_deref(),
        Some("second")
    );
    r.finish().unwrap();

    let mut r = OptionReader::new("t", Options::new());
    assert_eq!(r.string_any(&["a", "b"]).unwrap(), None);
}

#[test]
fn option_bool_coercions() {
    let mut r = OptionReader::new(
        "t",
        opts(&[
            ("b0", Value::Bool(false)),
            ("i0", Value::Int(0)),
            ("i1", Value::Int(1)),
            ("i2", Value::Int(2)),
            ("s_true", "Yes".into()),
            ("s_false", "off".into()),
            ("s_zero", "0".into()),
            ("s_bad", "maybe".into()),
            ("f", Value::Float(1.0)),
        ]),
    );
    assert_eq!(r.bool("b0").unwrap(), Some(false));
    assert_eq!(r.bool("i0").unwrap(), Some(false));
    assert_eq!(r.bool("i1").unwrap(), Some(true));
    assert!(r.bool("i2").is_err(), "only 0 and 1 are booleans");
    assert_eq!(r.bool("s_true").unwrap(), Some(true));
    assert_eq!(r.bool("s_false").unwrap(), Some(false));
    assert_eq!(r.bool("s_zero").unwrap(), Some(false));
    let err = r.bool("s_bad").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert!(err.to_string().contains("maybe"), "{err}");
    assert!(r.bool("f").is_err());
    assert_eq!(r.bool("missing").unwrap(), None);
}

#[test]
fn option_integers() {
    let mut r = OptionReader::new(
        "t",
        opts(&[
            ("s", "42".into()),
            ("neg", Value::Int(-1)),
            ("zero", Value::Int(0)),
            ("f", Value::Float(7.0)),
        ]),
    );
    assert_eq!(r.i64("s").unwrap(), Some(42), "numeric strings parse");
    let err = r.u64("neg").unwrap_err();
    assert!(err.to_string().contains("non-negative"), "{err}");
    assert_eq!(r.u64("zero").unwrap(), Some(0));
    assert_eq!(r.usize("f").unwrap(), Some(7));
}

#[test]
fn option_duration_rejects_negative_and_non_finite() {
    let mut r = OptionReader::new(
        "t",
        opts(&[
            ("neg", Value::Float(-0.5)),
            ("inf", Value::Float(f64::INFINITY)),
            ("nan", Value::Float(f64::NAN)),
            ("zero", Value::Int(0)),
        ]),
    );
    assert!(r.duration_secs("neg").is_err());
    assert!(r.duration_secs("inf").is_err());
    assert!(r.duration_secs("nan").is_err());
    assert_eq!(r.duration_secs("zero").unwrap(), Some(Duration::ZERO));
}

#[test]
fn option_maps_and_nested() {
    let inner: BTreeMap<String, Value> = opts(&[("k", "v".into()), ("n", Value::Int(1))]);
    let mut r = OptionReader::new(
        "t",
        opts(&[
            ("m", Value::Map(inner.clone())),
            ("nest", Value::Map(inner.clone())),
            (
                "sm",
                Value::Map(opts(&[("a", "1".into()), ("b", "2".into())])),
            ),
            ("bad_sm", Value::Map(inner.clone())),
            ("not_map", Value::Int(1)),
        ]),
    );
    assert_eq!(r.map("m").unwrap(), Some(inner));
    let mut nested = r.nested("nest").unwrap().expect("nested reader");
    assert_eq!(nested.string("k").unwrap().as_deref(), Some("v"));
    assert_eq!(nested.i64("n").unwrap(), Some(1));
    nested.finish().unwrap();
    let sm = r.string_map("sm").unwrap().unwrap();
    assert_eq!(
        sm,
        BTreeMap::from([
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "2".to_owned())
        ])
    );
    assert!(
        r.string_map("bad_sm").is_err(),
        "non-string values rejected"
    );
    assert!(r.map("not_map").is_err());
    assert_eq!(r.map("missing").unwrap(), None);
    r.finish().unwrap();
}

#[test]
fn option_string_list() {
    let mut r = OptionReader::new(
        "t",
        opts(&[
            ("one", "a".into()),
            ("many", Value::List(vec!["a".into(), "b".into()])),
            ("bad", Value::List(vec![Value::Int(1)])),
        ]),
    );
    assert_eq!(r.string_list("one").unwrap(), Some(vec!["a".to_owned()]));
    assert_eq!(
        r.string_list("many").unwrap(),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );
    assert!(r.string_list("bad").is_err());
    assert_eq!(r.string_list("missing").unwrap(), None);
}

#[test]
fn option_accept_ignored_consumes() {
    let mut r = OptionReader::new("t", opts(&[("legacy", Value::Int(1))]));
    r.accept_ignored(&["legacy", "absent"]);
    assert!(r.remaining().is_empty());
    r.finish().unwrap();
}

// --- Value ----------------------------------------------------------------------

/// Type names appear in user-facing option errors ("must be a string, got
/// int"), so they use Python's names.
#[test]
fn value_type_names() {
    let expect = [
        (Value::Null, "None"),
        (Value::Bool(true), "bool"),
        (Value::Int(1), "int"),
        (Value::Float(1.5), "float"),
        (Value::Str("s".into()), "str"),
        (Value::Bytes(vec![1]), "bytes"),
        (Value::Time(std::time::SystemTime::UNIX_EPOCH), "datetime"),
        (Value::List(vec![]), "list"),
        (Value::Map(BTreeMap::new()), "dict"),
    ];
    for (v, name) in expect {
        assert_eq!(v.type_name(), name);
    }
    let mut r = OptionReader::new("t", opts(&[("k", Value::Int(1))]));
    let err = r.string("k").unwrap_err();
    assert!(err.to_string().contains("got int"), "{err}");
}

#[test]
fn value_accessors() {
    assert_eq!(Value::Str("abc".into()).as_str(), Some("abc"));
    assert_eq!(Value::Int(1).as_str(), None);
    assert_eq!(Value::Bool(true).as_bool(), Some(true));
    assert_eq!(Value::Bool(false).as_bool(), Some(false));
    assert_eq!(Value::Int(1).as_bool(), None);
    assert_eq!(Value::Float(3.0).as_i64(), Some(3));
    assert_eq!(Value::Float(3.5).as_i64(), None);
    assert_eq!(Value::Int(4).as_f64(), Some(4.0));
    assert_eq!(Value::Str("4".into()).as_f64(), None);
    let m = BTreeMap::from([("k".to_owned(), Value::Int(1))]);
    assert_eq!(Value::Map(m.clone()).as_map(), Some(&m));
    assert_eq!(Value::Int(1).as_map(), None);
    let l = vec![Value::Int(1), Value::Int(2)];
    assert_eq!(Value::List(l.clone()).as_list(), Some(l.as_slice()));
    assert_eq!(Value::Int(1).as_list(), None);
}

// --- ByteRange / coalescing ----------------------------------------------------

#[test]
fn fsspec_needs_size_cases() {
    // A negative end, or a negative start with an explicit end, needs the size.
    assert!(ByteRange::fsspec_needs_size(None, Some(-1)));
    assert!(ByteRange::fsspec_needs_size(Some(-4), Some(10)));
    // Everything else does not.
    assert!(!ByteRange::fsspec_needs_size(None, Some(0)));
    assert!(!ByteRange::fsspec_needs_size(Some(0), Some(10)));
    assert!(!ByteRange::fsspec_needs_size(Some(3), Some(10)));
    assert!(!ByteRange::fsspec_needs_size(Some(-4), None));
    assert!(!ByteRange::fsspec_needs_size(None, None));
}

#[test]
fn byte_range_is_empty() {
    assert!(!ByteRange::Bounded { start: 0, end: 5 }.is_empty());
    assert!(ByteRange::Bounded { start: 5, end: 5 }.is_empty());
    assert!(!ByteRange::Full.is_empty());
    assert!(!ByteRange::From(3).is_empty());
    assert!(!ByteRange::Suffix(1).is_empty());
    assert!(ByteRange::Suffix(0).is_empty());
}

/// The merged-length limit is measured from the merged range's start, not
/// from offset 0: ranges far into a file must still coalesce.
#[test]
fn coalesce_len_limit_is_relative_to_start() {
    let ranges = [1000..1010, 1012..1020];
    let out = coalesce_ranges(&ranges, 10, 50);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].range, 1000..1020);
    assert_eq!(out[0].members, vec![0, 1]);
}
