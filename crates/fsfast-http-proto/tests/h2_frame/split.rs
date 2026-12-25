//! H3: the result does not depend on where the octets were cut.

use bytes::BytesMut;
use fsfast_http_proto::h2::frame::{Frame, FrameDecoder, FrameError, Scope};

use super::hex;

/// Every frame type, and each kind of error.
const STREAMS: [&str; 4] = [
    "000000 04 00 00000000
     000006 04 00 00000000 0003 00000064
     000000 04 01 00000000
     000007 01 2c 00000001 00 00000000 10 82
     000001 09 04 00000001 84
     000006 00 08 00000001 01 61626364 00
     000005 02 00 00000003 0000000010
     000004 02 00 00000003 00000000
     000004 08 00 00000000 00010000
     000004 08 00 00000001 00000000
     000008 06 00 00000000 0102030405060708
     000003 42 00 00000001 616263
     000004 03 00 00000001 00000008
     00000a 07 00 00000000 00000001 00000000 6869",
    "000002 00 00 00000001 6f6b 000004 05 04 00000001 00000002",
    "000000 00 01 00000001 004001 00 00 00000001",
    "000002 00 08 00000001 09 61 000000 04 00 00000000",
];

type Events = Vec<Result<Frame, FrameError>>;

/// Decode `pieces` as they arrive, up to the first connection error.
fn events(pieces: &[&[u8]]) -> (Events, usize) {
    let mut decoder = FrameDecoder::new();
    let mut buf = BytesMut::new();
    let mut out = Vec::new();
    for piece in pieces {
        buf.extend_from_slice(piece);
        loop {
            match decoder.decode(&mut buf) {
                Ok(None) => break,
                Ok(Some(frame)) => out.push(Ok(frame)),
                Err(error) => {
                    out.push(Err(error));
                    if error.scope == Scope::Connection {
                        return (out, 0);
                    }
                }
            }
        }
    }
    let left = buf.len();
    (out, left)
}

// plan: H3
// spec: none
// The decoder is push style: self-consistency over the streams above, cut
// once at every position and into single octets.
#[test]
fn h3_frames_split_anywhere_give_the_same_events() {
    for (i, stream) in STREAMS.iter().enumerate() {
        let wire = hex(stream);
        let whole = events(&[&wire]);
        if i == 0 {
            assert_eq!(whole.0.len(), 14);
            assert_eq!(whole.0.iter().filter(|e| e.is_err()).count(), 2);
            assert_eq!(whole.1, 0);
        } else {
            assert_eq!(whole.0.len(), if i == 3 { 1 } else { 2 });
        }
        for at in 0..=wire.len() {
            let (head, tail) = wire.split_at(at);
            assert_eq!(events(&[head, tail]), whole, "{i} at {at}");
        }
        let octets: Vec<&[u8]> = wire.chunks(1).collect();
        assert_eq!(events(&octets), whole, "{i} in single octets");
    }
}
