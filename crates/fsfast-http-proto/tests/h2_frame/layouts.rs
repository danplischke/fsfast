//! H1: every frame type against its layout, with flags, padding and reserved
//! bits.

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::h2::frame::{
    ErrorCode, Frame, FrameDecoder, HEADER_LEN, MaxFrameSize, Settings,
};

use super::{data, frame, headers, hex, id, one, raw};

// plan: H1
// spec: RFC9113:4.1:1 RFC9113:4.1:2 RFC9113:4.1:3 RFC9113:4.1:5 RFC9113:4.1:6 RFC9113:4.1:8 RFC9113:4.1:14 RFC9113:6.1:1 RFC9113:6.1:10 RFC9113:6.1:12
// spec: RFC9113:2.2:2 RFC9113:2.2:3
// RFC 9113, 4.1 "Frame Format": Length (24), Type (8), Flags (8), Reserved
// (1), Stream Identifier (31); the length counts the payload alone.
#[test]
fn h1_the_header_is_nine_octets_and_data_follows_it() {
    assert_eq!(HEADER_LEN, 9);
    assert_eq!(frame("000002 00 00 00000001 6f6b"), data(1, false, "ok", 2));
    assert_eq!(frame("000002 00 01 00000003 6f6b"), data(3, true, "ok", 2));
    assert_eq!(
        frame("000000 00 01 7fffffff"),
        data(0x7fff_ffff, true, "", 0)
    );
    assert_eq!(frame("000000 00 01 00000001"), data(1, true, "", 0));
    // Length is 24 bits, big-endian: 0x010203 octets.
    let mut wire = hex("010203 00 00 00000001");
    wire.resize(HEADER_LEN + 0x01_0203, b'x');
    let mut decoder = FrameDecoder::new();
    decoder.set_max_frame_size(MaxFrameSize::MAX);
    let mut buf = BytesMut::from(&wire[..wire.len() - 1]);
    assert_eq!(decoder.decode(&mut buf), Ok(None));
    buf.extend_from_slice(b"x");
    match decoder.decode(&mut buf) {
        Ok(Some(Frame::Data { data, .. })) => assert_eq!(data.len(), 0x01_0203),
        other => panic!("{other:?}"),
    }
}

// plan: H1
// spec: RFC9113:4.1:9 RFC9113:6.3:7 RFC9113:6.4:4 RFC9113:6.8:10 RFC9113:6.9:10 RFC9113:6.10:4
// RFC 9113, 4.1: "Unused flags MUST be ignored on receipt". Every flag bit
// that a type does not define is set.
#[test]
fn h1_flags_a_type_does_not_define_are_ignored() {
    // (type, defined flags, stream, payload)
    for (kind, defined, stream, payload) in [
        (0_u8, 0x01 | 0x08, 1_u32, "6f6b"),
        (1, 0x01 | 0x04 | 0x08 | 0x20, 1, "82"),
        (2, 0, 1, "0000000010"),
        (3, 0, 1, "00000008"),
        (4, 0x01, 0, "000300000064"),
        (6, 0x01, 0, "0102030405060708"),
        (7, 0, 0, "0000000100000000"),
        (8, 0, 1, "00000400"),
        // END_STREAM and PADDED are not flags of CONTINUATION.
        (9, 0x04, 1, "82"),
    ] {
        let payload = hex(payload);
        let clear = one(&raw(kind, 0, stream, &payload));
        let set = one(&raw(kind, !defined, stream, &payload));
        assert!(clear.is_ok(), "type {kind}");
        assert_eq!(clear, set, "type {kind}");
    }
}

// plan: H1
// spec: RFC9113:4.1:11 RFC9113:4.1:13 RFC9113:6.8:9 RFC9113:6.9:8
// spec: RFC9113:2.2:4
// RFC 9113, 4.1: the reserved bit "MUST be ignored when receiving".
#[test]
fn h1_reserved_bits_are_ignored_on_receipt() {
    assert_eq!(frame("000002 00 00 80000001 6f6b"), data(1, false, "ok", 2));
    assert_eq!(
        frame("000004 08 00 80000000 80000001"),
        Frame::WindowUpdate {
            stream: None,
            increment: 1
        }
    );
    assert_eq!(
        frame("000008 07 00 80000000 80000005 00000000"),
        Frame::GoAway {
            last_stream: Some(id(5)),
            code: ErrorCode::NO_ERROR,
            debug: Bytes::new()
        }
    );
}

// plan: H1
// spec: RFC9113:6.1:2 RFC9113:6.1:3 RFC9113:6.1:4 RFC9113:6.1:5 RFC9113:6.1:6 RFC9113:6.1:8 RFC9113:6.1:9 RFC9113:6.1:18 RFC9113:6.1:20
// RFC 9113, 6.1 "DATA": Pad Length, Data, Padding; the padding is whatever
// Pad Length says, and we may not look at it.
#[test]
fn h1_data_padding_is_cut_off_and_counted() {
    assert_eq!(
        frame("000006 00 08 00000001 03 6f6b 000000"),
        data(1, false, "ok", 6)
    );
    // Zero octets of data at the end are data; non-zero padding is skipped.
    assert_eq!(
        frame("000005 00 08 00000001 02 6100 ffff"),
        data(1, false, "a\0", 5)
    );
    // Pad Length 0: the same data, one octet more on the flow-control count.
    assert_eq!(
        frame("000003 00 08 00000001 00 6f6b"),
        data(1, false, "ok", 3)
    );
    // 255 octets of padding, the most Pad Length can say.
    let mut payload = vec![255, b'a'];
    payload.resize(257, 0);
    assert_eq!(
        one(&raw(0, 0x08, 1, &payload)).unwrap(),
        data(1, false, "a", 257)
    );
    // Without PADDED the first octet is data.
    assert_eq!(
        frame("000002 00 00 00000001 0361"),
        data(1, false, "\u{3}a", 2)
    );
}

// plan: H1
// spec: RFC9113:6.2:10 RFC9113:6.2:15 RFC9113:6.2:18
// RFC 9113, 6.2 "HEADERS": END_STREAM 0x01, END_HEADERS 0x04, and the field
// block fragment.
#[test]
fn h1_headers_flags_and_fragment() {
    assert_eq!(
        frame("000002 01 00 00000001 6162"),
        headers(1, false, false, "ab")
    );
    assert_eq!(
        frame("000002 01 01 00000001 6162"),
        headers(1, true, false, "ab")
    );
    assert_eq!(
        frame("000002 01 04 00000001 6162"),
        headers(1, false, true, "ab")
    );
    assert_eq!(frame("000000 01 05 00000001"), headers(1, true, true, ""));
}

// plan: H1
// spec: RFC9113:6.2:4 RFC9113:6.2:5 RFC9113:6.2:6 RFC9113:6.2:7 RFC9113:6.2:8 RFC9113:6.2:9 RFC9113:6.2:12 RFC9113:6.2:13 RFC9113:6.2:14
// RFC 9113, 6.2: Pad Length, then Exclusive and Stream Dependency, Weight,
// fragment, padding.
#[test]
fn h1_headers_padding_and_priority_fields_are_read_past() {
    let expected = headers(1, false, true, "ab");
    assert_eq!(frame("000005 01 0c 00000001 02 6162 ffff"), expected);
    assert_eq!(frame("000007 01 24 00000001 80000003 ff 6162"), expected);
    assert_eq!(
        frame("00000a 01 2c 00000001 02 00000003 00 6162 0000"),
        expected
    );
}

// plan: H1
// spec: RFC9113:6.3:1 RFC9113:6.3:3 RFC9113:6.3:4 RFC9113:6.3:5 RFC9113:6.3:6
// RFC 9113, 6.3 "PRIORITY": five octets, which nothing is done with.
#[test]
fn h1_priority() {
    for payload in ["0000000000", "8000000310", "ffffffffff"] {
        assert_eq!(
            frame(&format!("000005 02 00 00000003 {payload}")),
            Frame::Priority { stream: id(3) }
        );
    }
}

// plan: H1
// spec: RFC9113:6.4:2 RFC9113:6.4:3 RFC9113:7:1 RFC9113:7:2
// RFC 9113, 6.4 and 7: an error code is a 32-bit field, the same codes in
// RST_STREAM and GOAWAY; an unknown one is kept as its number.
#[test]
fn h1_rst_stream_and_goaway_carry_any_error_code() {
    for (octets, code, name) in [
        ("00000000", ErrorCode::NO_ERROR, Some("NO_ERROR")),
        (
            "00000001",
            ErrorCode::PROTOCOL_ERROR,
            Some("PROTOCOL_ERROR"),
        ),
        (
            "00000002",
            ErrorCode::INTERNAL_ERROR,
            Some("INTERNAL_ERROR"),
        ),
        (
            "00000003",
            ErrorCode::FLOW_CONTROL_ERROR,
            Some("FLOW_CONTROL_ERROR"),
        ),
        (
            "00000004",
            ErrorCode::SETTINGS_TIMEOUT,
            Some("SETTINGS_TIMEOUT"),
        ),
        ("00000005", ErrorCode::STREAM_CLOSED, Some("STREAM_CLOSED")),
        (
            "00000006",
            ErrorCode::FRAME_SIZE_ERROR,
            Some("FRAME_SIZE_ERROR"),
        ),
        (
            "00000007",
            ErrorCode::REFUSED_STREAM,
            Some("REFUSED_STREAM"),
        ),
        ("00000008", ErrorCode::CANCEL, Some("CANCEL")),
        (
            "00000009",
            ErrorCode::COMPRESSION_ERROR,
            Some("COMPRESSION_ERROR"),
        ),
        ("0000000a", ErrorCode::CONNECT_ERROR, Some("CONNECT_ERROR")),
        (
            "0000000b",
            ErrorCode::ENHANCE_YOUR_CALM,
            Some("ENHANCE_YOUR_CALM"),
        ),
        (
            "0000000c",
            ErrorCode::INADEQUATE_SECURITY,
            Some("INADEQUATE_SECURITY"),
        ),
        (
            "0000000d",
            ErrorCode::HTTP_1_1_REQUIRED,
            Some("HTTP_1_1_REQUIRED"),
        ),
        ("0000000e", ErrorCode(14), None),
        ("ffffffff", ErrorCode(u32::MAX), None),
    ] {
        assert_eq!(code.name(), name, "{octets}");
        assert_eq!(
            frame(&format!("000004 03 00 00000001 {octets}")),
            Frame::RstStream {
                stream: id(1),
                code
            }
        );
        assert_eq!(
            frame(&format!("000008 07 00 00000000 00000000 {octets}")),
            Frame::GoAway {
                last_stream: None,
                code,
                debug: Bytes::new()
            }
        );
    }
}

// plan: H1
// spec: RFC9113:6.5.1:1 RFC9113:6.5.1:2 RFC9113:6.5.1:3 RFC9113:6.5:9
// RFC 9113, 6.5.1 "SETTINGS Format": a 16-bit identifier and a 32-bit value,
// any number of times; ACK is flag 0x01.
#[test]
fn h1_settings_and_their_acknowledgement() {
    assert_eq!(
        frame("000000 04 00 00000000"),
        Frame::Settings(Settings::default())
    );
    assert_eq!(frame("000000 04 01 00000000"), Frame::SettingsAck);
    let all = "0001 00010000 0002 00000000 0003 ffffffff 0004 7fffffff 0005 00ffffff 0006 00004000";
    assert_eq!(
        frame(&format!("000024 04 00 00000000 {all}")),
        Frame::Settings(Settings {
            header_table_size: Some(65_536),
            push_disabled: true,
            max_concurrent_streams: Some(u32::MAX),
            initial_window_size: Some(0x7fff_ffff),
            max_frame_size: Some(MaxFrameSize::MAX),
            max_header_list_size: Some(16_384),
        })
    );
}

// plan: H1
// spec: RFC9113:6.7:3 RFC9113:6.7:4 RFC9113:6.7:5 RFC9113:6.7:6 RFC9113:6.7:9
// RFC 9113, 6.7 "PING": eight octets of opaque data of any value; ACK is flag
// 0x01.
#[test]
fn h1_ping() {
    for (flags, ack) in [("00", false), ("01", true)] {
        for payload in ["0000000000000000", "ffffffffffffffff", "0102030405060708"] {
            assert_eq!(
                frame(&format!("000008 06 {flags} 00000000 {payload}")),
                Frame::Ping {
                    ack,
                    payload: hex(payload).try_into().unwrap()
                }
            );
        }
    }
}

// plan: H1
// spec: RFC9113:6.8:27 RFC9113:6.8:28 RFC9113:6.9:7 RFC9113:6.9:11 RFC9113:6.10:3
// RFC 9113, 6.8 to 6.10: GOAWAY's last stream, code and debug data; a window
// increment for a stream or, on stream 0, the connection; CONTINUATION's
// fragment.
#[test]
fn h1_goaway_window_update_and_continuation() {
    assert_eq!(
        frame("00000a 07 00 00000000 00000007 0000000b 6869"),
        Frame::GoAway {
            last_stream: Some(id(7)),
            code: ErrorCode::ENHANCE_YOUR_CALM,
            debug: Bytes::from_static(b"hi")
        }
    );
    for (stream_octets, stream) in [("00000000", None), ("00000009", Some(id(9)))] {
        assert_eq!(
            frame(&format!("000004 08 00 {stream_octets} 00010000")),
            Frame::WindowUpdate {
                stream,
                increment: 65_536
            }
        );
    }
    for (flags, end_headers) in [("00", false), ("04", true)] {
        assert_eq!(
            frame(&format!("000002 09 {flags} 00000001 6162")),
            Frame::Continuation {
                stream: id(1),
                end_headers,
                fragment: Bytes::from_static(b"ab")
            }
        );
    }
}

// spec: none
// RFC 9113, 4.1 and 5.5: an unknown type is returned for the state machine to
// count, its payload dropped, and the next frame reads normally. The rows
// that say to ignore it are the state machine's.
#[test]
fn a_frame_of_an_unknown_type_is_named_and_dropped() {
    for (kind, stream) in [(10_u8, 0_u32), (0x42, 1), (255, 0x7fff_ffff)] {
        let mut wire = raw(kind, 0xff, stream, b"anything");
        wire.extend(hex("000002 00 00 00000001 6f6b"));
        let mut buf = BytesMut::from(&wire[..]);
        let mut decoder = FrameDecoder::new();
        assert_eq!(
            decoder.decode(&mut buf),
            Ok(Some(Frame::Unknown {
                kind,
                stream: fsfast_http_proto::h2::frame::StreamId::new(stream)
            }))
        );
        assert_eq!(decoder.decode(&mut buf), Ok(Some(data(1, false, "ok", 2))));
    }
}

// spec: none
// Plan J10: payloads are slices of the read buffer, not copies.
#[test]
fn payloads_are_slices_of_the_read_buffer() {
    let mut buf = BytesMut::from(&hex("000006 00 08 00000001 01 61626364 00")[..]);
    let start = buf.as_ptr();
    match FrameDecoder::new().decode(&mut buf) {
        Ok(Some(Frame::Data { data, .. })) => assert_eq!(data.as_ptr(), start.wrapping_add(10)),
        other => panic!("{other:?}"),
    }
}
