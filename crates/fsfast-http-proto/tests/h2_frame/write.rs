//! H1, the writing side: what a client sends, against octets written out from
//! the layouts.

use bytes::BytesMut;
use fsfast_http_proto::h2::frame::{
    EncodeError, ErrorCode, MaxFrameSize, Settings, data_header, write_field_block, write_goaway,
    write_ping, write_rst_stream, write_settings, write_settings_ack, write_window_update,
};

use super::{hex, id};

fn wrote(write: impl FnOnce(&mut BytesMut)) -> Vec<u8> {
    let mut out = BytesMut::new();
    write(&mut out);
    out.to_vec()
}

// plan: H1
// spec: RFC9113:6.1:7 RFC9113:6.1:10 RFC9113:6.1:12 RFC9113:6.1:13 RFC9113:4.1:5 RFC9113:4.1:12
// RFC 9113, 6.1: the header of a DATA frame; no padding, a stream that is
// never 0, and no reserved bit in its identifier.
#[test]
fn h1_the_header_of_a_data_frame() {
    let max = MaxFrameSize::MIN;
    for (stream, len, end, expected) in [
        (1, 2, false, "000002 00 00 00000001"),
        (3, 0, true, "000000 00 01 00000003"),
        (0x7fff_ffff, 16_384, true, "004000 00 01 7fffffff"),
    ] {
        let header = data_header(id(stream), len, end, max).unwrap();
        assert_eq!(header.to_vec(), hex(expected));
    }
    assert_eq!(
        data_header(id(1), 16_385, false, max),
        Err(EncodeError::FrameTooLarge)
    );
    assert_eq!(
        data_header(id(1), usize::MAX, false, MaxFrameSize::MAX),
        Err(EncodeError::FrameTooLarge)
    );
    assert_eq!(fsfast_http_proto::h2::frame::StreamId::new(0), None);
    assert_eq!(
        fsfast_http_proto::h2::frame::StreamId::new(0x8000_0000),
        None
    );
}

// plan: H1
// spec: RFC9113:4.3:4 RFC9113:4.3:9 RFC9113:6.2:11 RFC9113:6.2:15 RFC9113:6.2:16 RFC9113:6.2:18 RFC9113:6.2:20 RFC9113:6.2:21 RFC9113:6.10:1 RFC9113:6.10:5 RFC9113:6.10:8 RFC9113:6.10:10
// RFC 9113, 4.3, 6.2 and 6.10: a field block that does not fit in one HEADERS
// goes on in CONTINUATION frames of the same stream; only the last one has
// END_HEADERS, and only the HEADERS has END_STREAM.
#[test]
fn h1_a_field_block_is_cut_into_headers_and_continuations() {
    let max = MaxFrameSize::MIN;
    let block: Vec<u8> = (0..40_000_u32).map(|i| (i % 251) as u8).collect();
    let cases: [(usize, bool, &[&str]); 6] = [
        (0, true, &["000000 01 05 00000005"]),
        (3, false, &["000003 01 04 00000005"]),
        (16_384, false, &["004000 01 04 00000005"]),
        (
            16_385,
            true,
            &["004000 01 01 00000005", "000001 09 04 00000005"],
        ),
        (
            32_768,
            false,
            &["004000 01 00 00000005", "004000 09 04 00000005"],
        ),
        (
            40_000,
            true,
            &[
                "004000 01 01 00000005",
                "004000 09 00 00000005",
                "001c40 09 04 00000005",
            ],
        ),
    ];
    for (len, end_stream, headers) in cases {
        let out = wrote(|out| write_field_block(id(5), &block[..len], end_stream, max, out));
        let mut expected = Vec::new();
        let mut rest = &block[..len];
        for header in headers {
            let header = hex(header);
            let n = usize::from(header[1]) << 8 | usize::from(header[2]);
            expected.extend(header);
            expected.extend(&rest[..n]);
            rest = &rest[n..];
        }
        assert!(rest.is_empty());
        assert_eq!(out, expected, "{len}");
    }
    let out = wrote(|out| write_field_block(id(5), &block, false, MaxFrameSize::MAX, out));
    assert_eq!(out[..9], hex("009c40 01 04 00000005"));
}

// plan: H1
// spec: RFC9113:4.1:10 RFC9113:6.4:8 RFC9113:6.5:10 RFC9113:6.5:12 RFC9113:6.9:9 RFC9113:6.9:11
// RFC 9113, section 6: the frames of a client, with no undefined flag set.
#[test]
fn h1_the_control_frames() {
    assert_eq!(
        wrote(|out| write_rst_stream(id(3), ErrorCode::CANCEL, out)),
        hex("000004 03 00 00000003 00000008")
    );
    assert_eq!(wrote(write_settings_ack), hex("000000 04 01 00000000"));
    assert_eq!(
        wrote(|out| write_ping(false, [1, 2, 3, 4, 5, 6, 7, 8], out)),
        hex("000008 06 00 00000000 0102030405060708")
    );
    assert_eq!(
        wrote(|out| write_ping(true, [0xff; 8], out)),
        hex("000008 06 01 00000000 ffffffffffffffff")
    );
    assert_eq!(
        wrote(|out| write_goaway(None, ErrorCode::PROTOCOL_ERROR, out)),
        hex("000008 07 00 00000000 00000000 00000001")
    );
    assert_eq!(
        wrote(|out| write_goaway(Some(id(9)), ErrorCode(0xffff_ffff), out)),
        hex("000008 07 00 00000000 00000009 ffffffff")
    );
    assert_eq!(
        wrote(|out| write_window_update(None, 0x7fff_ffff, out).unwrap()),
        hex("000004 08 00 00000000 7fffffff")
    );
    assert_eq!(
        wrote(|out| write_window_update(Some(id(1)), 1, out).unwrap()),
        hex("000004 08 00 00000001 00000001")
    );
    for increment in [0, 0x8000_0000, u32::MAX] {
        let out = wrote(|out| {
            assert_eq!(
                write_window_update(None, increment, out),
                Err(EncodeError::Increment)
            );
        });
        assert!(out.is_empty());
    }
}

// plan: H1
// spec: RFC9113:6.5:12 RFC9113:6.5.2:27
// RFC 9113, 6.5.1: identifier and value of each parameter that is set.
#[test]
fn h1_our_settings() {
    assert_eq!(
        wrote(|out| write_settings(&Settings::default(), out).unwrap()),
        hex("000000 04 00 00000000")
    );
    let ours = Settings {
        header_table_size: Some(4096),
        push_disabled: true,
        max_concurrent_streams: Some(100),
        initial_window_size: Some(16 << 20),
        max_frame_size: Some(MaxFrameSize::MIN),
        max_header_list_size: Some(16_384),
    };
    assert_eq!(
        wrote(|out| write_settings(&ours, out).unwrap()),
        hex(
            "000024 04 00 00000000 0001 00001000 0002 00000000 0003 00000064
             0004 01000000 0005 00004000 0006 00004000"
        )
        .to_vec()
    );
    let too_wide = Settings {
        initial_window_size: Some(0x8000_0000),
        ..Settings::default()
    };
    let out = wrote(|out| {
        assert_eq!(write_settings(&too_wide, out), Err(EncodeError::WindowSize));
    });
    assert!(out.is_empty());
}
