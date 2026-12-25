//! H2: each rule of size, stream and value, one scripted frame per case, with
//! the scope and code of the error.

use bytes::BytesMut;
use fsfast_http_proto::h2::frame::{
    ErrorCode, Fault, Frame, FrameDecoder, MaxFrameSize, Scope, Settings,
};

use super::{connection, data, error, headers, hex, id, one, raw, stream_error};

const SIZE: ErrorCode = ErrorCode::FRAME_SIZE_ERROR;
const PROTOCOL: ErrorCode = ErrorCode::PROTOCOL_ERROR;

fn length() -> fsfast_http_proto::h2::frame::FrameError {
    connection(SIZE, Fault::Length)
}

// plan: H2
// spec: RFC9113:4.2:4 RFC9113:4.2:5 RFC9113:4.2:6 RFC9113:4.2:10 RFC9113:6.5.2:26
// RFC 9113, 4.2 "Frame Size": 2^14 octets are always taken; more than we
// advertised is FRAME_SIZE_ERROR, for any type, before the payload is read.
#[test]
fn h2_a_frame_above_the_advertised_size_is_refused_from_its_header() {
    // SETTINGS takes the nearest multiple of 6; GOAWAY has debug data.
    for (kind, len, stream) in [
        (0_u8, 16_384, 1_u32),
        (1, 16_384, 1),
        (4, 16_380, 0),
        (7, 16_384, 0),
        (9, 16_384, 1),
        (0x42, 16_384, 1),
    ] {
        assert!(one(&raw(kind, 0, stream, &vec![0; len])).is_ok(), "{kind}");
    }
    // 16,385 announced, and not an octet of it sent.
    for kind in [0_u8, 1, 4, 5, 7, 9, 0x42] {
        let mut wire = hex("004001 00 00 00000001");
        wire[3] = kind;
        assert_eq!(error(&wire), connection(SIZE, Fault::TooLarge), "{kind}");
    }
    let mut decoder = FrameDecoder::new();
    decoder.set_max_frame_size(MaxFrameSize::new(16_385).unwrap());
    let mut buf = BytesMut::from(&raw(0, 0, 1, &[0; 16_385])[..]);
    assert!(matches!(
        decoder.decode(&mut buf),
        Ok(Some(Frame::Data { .. }))
    ));
}

// plan: H2
// spec: RFC9113:4.2:2 RFC9113:4.2:3 RFC9113:6.5.2:27
// RFC 9113, 4.2 and 6.5.2: the advertised size is between 2^14 and 2^24-1.
#[test]
fn h2_a_frame_size_we_advertise_is_within_its_limits() {
    assert_eq!(MaxFrameSize::new(16_383), None);
    assert_eq!(MaxFrameSize::new(16_384), Some(MaxFrameSize::MIN));
    assert_eq!(MaxFrameSize::new(16_777_215), Some(MaxFrameSize::MAX));
    assert_eq!(MaxFrameSize::new(16_777_216), None);
    assert_eq!(MaxFrameSize::default().get(), 16_384);
}

// plan: H2
// spec: RFC9113:4.2:7 RFC9113:4.2:9 RFC9113:4.2:11 RFC9113:6.4:12 RFC9113:6.5:11 RFC9113:6.5:15 RFC9113:6.7:13 RFC9113:6.9:18 RFC9113:7:9
// RFC 9113, 6.4, 6.5, 6.7 and 6.9: the fixed lengths, each a connection error.
#[test]
fn h2_a_wrong_fixed_length_ends_the_connection() {
    for (kind, flags, stream, lengths) in [
        (3_u8, 0_u8, 1_u32, &[0_usize, 3, 5][..]),
        (4, 0, 0, &[1, 5, 7, 11]),
        (4, 1, 0, &[6, 12]),
        (6, 0, 0, &[0, 7, 9]),
        (6, 1, 0, &[7, 9]),
        (8, 0, 0, &[3, 5]),
        (8, 0, 1, &[3, 5]),
    ] {
        for &len in lengths {
            // The header is enough: a short frame is not waited for.
            let wire = raw(kind, flags, stream, &vec![0; len]);
            assert_eq!(error(&wire[..9]), length(), "{kind} {len}");
            assert_eq!(error(&wire), length(), "{kind} {len}");
        }
    }
}

// plan: H2
// spec: RFC9113:4.2:8 RFC9113:6.2:9 RFC9113:6.8:9
// RFC 9113, 4.2: "too small to contain mandatory frame data": GOAWAY under 8
// octets, a HEADERS with PRIORITY under 5, a PADDED frame without its Pad
// Length.
#[test]
fn h2_a_frame_too_small_for_its_fields_is_a_size_error() {
    for len in 0..8 {
        assert_eq!(
            error(&raw(7, 0, 0, &vec![0; len])),
            length(),
            "GOAWAY {len}"
        );
    }
    for len in 0..5 {
        assert_eq!(error(&raw(1, 0x20, 1, &vec![0; len])), length(), "{len}");
    }
    // Pad Length and four of the five priority octets.
    for len in 0..6 {
        assert_eq!(error(&raw(1, 0x28, 1, &vec![0; len])), length(), "{len}");
    }
    assert_eq!(error(&raw(0, 0x08, 1, &[])), length());
    assert_eq!(error(&raw(1, 0x08, 1, &[])), length());
}

// plan: H2
// spec: RFC9113:6.1:19 RFC9113:6.2:24
// RFC 9113, 6.1 and 6.2: "If the length of the padding is the length of the
// frame payload or greater" it is a connection error PROTOCOL_ERROR. For
// HEADERS with priority fields, what stands before the padding must remain.
#[test]
fn h2_padding_that_does_not_fit_is_a_protocol_error() {
    let padding = connection(PROTOCOL, Fault::Padding);
    // Payloads of 4 octets: Pad Length 3 leaves no data, 4 and 5 do not fit.
    assert_eq!(
        one(&raw(0, 0x08, 1, &[3, 0, 0, 0])),
        Ok(data(1, false, "", 4))
    );
    assert_eq!(
        one(&raw(1, 0x08, 1, &[3, 0, 0, 0])),
        Ok(headers(1, false, false, ""))
    );
    for kind in [0, 1] {
        assert_eq!(error(&raw(kind, 0x08, 1, &[4, 0, 0, 0])), padding);
        assert_eq!(error(&raw(kind, 0x08, 1, &[5, 0, 0, 0])), padding);
        assert_eq!(error(&raw(kind, 0x08, 1, &[0xff])), padding);
    }
    // Pad Length, five priority octets, two of padding.
    let mut payload = [2, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        one(&raw(1, 0x28, 1, &payload)),
        Ok(headers(1, false, false, ""))
    );
    payload[0] = 3;
    assert_eq!(error(&raw(1, 0x28, 1, &payload)), padding);
}

// plan: H2
// spec: RFC9113:6.1:14 RFC9113:6.2:22 RFC9113:6.3:8 RFC9113:6.4:9 RFC9113:6.5:13 RFC9113:6.7:12 RFC9113:6.8:11 RFC9113:6.10:9 RFC9113:6.6:13 RFC9113:7:4
// RFC 9113, section 6: DATA, HEADERS, PRIORITY, RST_STREAM, PUSH_PROMISE and
// CONTINUATION need a stream; SETTINGS, PING and GOAWAY need stream 0.
#[test]
fn h2_a_frame_on_the_wrong_stream_ends_the_connection() {
    for (kind, len, stream) in [
        (0_u8, 1_usize, 0_u32),
        (1, 1, 0),
        (2, 5, 0),
        // A wrong length as well: still a connection error.
        (2, 4, 0),
        (3, 4, 0),
        (9, 1, 0),
        (4, 0, 1),
        (6, 8, 1),
        (7, 8, 1),
    ] {
        let wire = raw(kind, 0, stream, &vec![0; len]);
        assert_eq!(error(&wire), connection(PROTOCOL, Fault::Stream), "{kind}");
    }
    let push = connection(PROTOCOL, Fault::PushPromise);
    assert_eq!(error(&raw(5, 0x04, 0, &[0, 0, 0, 2])), push);
}

// plan: H2
// spec: RFC9113:6.3:11 RFC9113:4.2:9
// RFC 9113, 6.3: a PRIORITY of another length than 5 is a stream error
// FRAME_SIZE_ERROR, and the connection goes on.
#[test]
fn h2_a_wrong_priority_length_ends_the_stream_alone() {
    for len in [0, 4, 6, 16_384] {
        let mut wire = raw(2, 0, 3, &vec![0; len]);
        wire.extend(hex("000002 00 00 00000001 6f6b"));
        let mut buf = BytesMut::from(&wire[..]);
        let mut decoder = FrameDecoder::new();
        assert_eq!(
            decoder.decode(&mut buf),
            Err(stream_error(3, SIZE, Fault::Length)),
            "{len}"
        );
        assert_eq!(decoder.decode(&mut buf), Ok(Some(data(1, false, "ok", 2))));
    }
}

// plan: H2
// spec: RFC9113:6.9:9 RFC9113:6.9:12 RFC9113:6.9:13
// RFC 9113, 6.9: an increment is 1 to 2^31-1; 0 is a stream error
// PROTOCOL_ERROR, on stream 0 a connection error.
#[test]
fn h2_a_window_increment_of_zero() {
    for (octets, increment) in [("00000001", 1), ("7fffffff", 0x7fff_ffff)] {
        assert_eq!(
            one(&hex(&format!("000004 08 00 00000001 {octets}"))),
            Ok(Frame::WindowUpdate {
                stream: Some(id(1)),
                increment
            })
        );
    }
    let zero = hex("000004 08 00 00000000 00000000");
    assert_eq!(error(&zero), connection(PROTOCOL, Fault::ZeroIncrement));
    // The reserved bit does not make it one.
    let mut wire = hex("000004 08 00 00000005 80000000");
    wire.extend(hex("000002 00 00 00000001 6f6b"));
    let mut buf = BytesMut::from(&wire[..]);
    let mut decoder = FrameDecoder::new();
    assert_eq!(
        decoder.decode(&mut buf),
        Err(stream_error(5, PROTOCOL, Fault::ZeroIncrement))
    );
    assert_eq!(decoder.decode(&mut buf), Ok(Some(data(1, false, "ok", 2))));
}

// plan: H2
// spec: RFC9113:6.6:1 RFC9113:6.6:7 RFC9113:6.6:11 RFC9113:6.6:15 RFC9113:6.6:20 RFC9113:6.6:22 RFC9113:6.6:23 RFC9113:6.5.2:6
// RFC 9113, 6.6: with push disabled, a PUSH_PROMISE is a connection error
// PROTOCOL_ERROR whatever it says, and nothing after it is read.
#[test]
fn h2_a_push_promise_ends_the_connection() {
    let push = connection(PROTOCOL, Fault::PushPromise);
    for (flags, stream, payload) in [
        (0x04_u8, 1_u32, "00000002 82"),
        (0x00, 3, "00000002 82"),
        // An illegal promised stream, bad padding, no payload at all.
        (0x04, 1, "00000001"),
        (0x0c, 1, "ff 00000002"),
        (0x00, 1, ""),
    ] {
        let mut wire = raw(5, flags, stream, &hex(payload));
        assert_eq!(error(&wire[..9]), push);
        wire.extend(hex("000002 00 00 00000001 6f6b"));
        let mut buf = BytesMut::from(&wire[..]);
        let mut decoder = FrameDecoder::new();
        assert_eq!(decoder.decode(&mut buf), Err(push));
        assert_eq!(decoder.decode(&mut buf), Err(push), "final");
        assert_eq!(push.scope, Scope::Connection);
    }
}

fn settings(entries: &str) -> Result<Settings, fsfast_http_proto::h2::frame::FrameError> {
    one(&raw(4, 0, 0, &hex(entries))).map(|frame| match frame {
        Frame::Settings(s) => s,
        other => panic!("{other:?}"),
    })
}

// plan: H5 (the values; applying them is the state machine's)
// spec: RFC9113:6.5.2:8 RFC9113:6.5.2:9 RFC9113:6.5.2:13
// RFC 9113, 6.5.2: SETTINGS_ENABLE_PUSH from a server is 0 or not there; 1 and
// every other value are a connection error PROTOCOL_ERROR.
#[test]
fn h5_enable_push_from_a_server_is_zero_or_absent() {
    assert_eq!(settings(""), Ok(Settings::default()));
    assert!(settings("0002 00000000").unwrap().push_disabled);
    for value in ["00000001", "00000002", "ffffffff"] {
        assert_eq!(
            settings(&format!("0002 {value}")),
            Err(connection(PROTOCOL, Fault::SettingValue)),
            "{value}"
        );
    }
}

// plan: H5
// spec: RFC9113:6.5.2:24 RFC9113:6.5.2:28 RFC9113:4.2:2 RFC9113:4.2:3
// RFC 9113, 6.5.2: a window above 2^31-1 is FLOW_CONTROL_ERROR; a frame size
// outside 2^14 to 2^24-1 is PROTOCOL_ERROR.
#[test]
fn h5_values_out_of_range_end_the_connection() {
    let window = connection(ErrorCode::FLOW_CONTROL_ERROR, Fault::SettingValue);
    for (value, window_size) in [("00000000", 0), ("7fffffff", 0x7fff_ffff)] {
        let s = settings(&format!("0004 {value}")).unwrap();
        assert_eq!(s.initial_window_size, Some(window_size));
    }
    for value in ["80000000", "ffffffff"] {
        assert_eq!(settings(&format!("0004 {value}")), Err(window), "{value}");
    }
    let protocol = connection(PROTOCOL, Fault::SettingValue);
    for value in ["00000000", "00003fff", "01000000", "ffffffff"] {
        assert_eq!(settings(&format!("0005 {value}")), Err(protocol), "{value}");
    }
    for (value, size) in [("00004000", 16_384), ("00ffffff", 16_777_215)] {
        let s = settings(&format!("0005 {value}")).unwrap();
        assert_eq!(s.max_frame_size.map(MaxFrameSize::get), Some(size));
    }
}

// plan: H5
// spec: RFC9113:6.5:7 RFC9113:6.5:8 RFC9113:6.5.2:33 RFC9113:6.5.3:4
// RFC 9113, 6.5 and 6.5.2: the last value wins, each is checked as it comes,
// and unknown identifiers are ignored.
#[test]
fn h5_the_last_value_wins_and_unknown_settings_are_ignored() {
    let s = settings("0003 00000001 0000 00000007 0008 ffffffff 0003 00000002 ffff 00000000");
    assert_eq!(
        s,
        Ok(Settings {
            max_concurrent_streams: Some(2),
            ..Settings::default()
        })
    );
    assert_eq!(
        settings("0005 00000000 0005 00004000"),
        Err(connection(PROTOCOL, Fault::SettingValue))
    );
}
