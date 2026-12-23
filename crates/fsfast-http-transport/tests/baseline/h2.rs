//! A scripted HTTP/2 server: frames written out octet by octet (RFC 9113,
//! section 4.1), response fields as HPACK literals (RFC 7541, 6.2.2).

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::peer::Io;

pub const DATA: u8 = 0;
pub const HEADERS: u8 = 1;
pub const RST_STREAM: u8 = 3;
pub const SETTINGS: u8 = 4;
pub const PING: u8 = 6;
pub const GOAWAY: u8 = 7;
pub const WINDOW_UPDATE: u8 = 8;
pub const CONTINUATION: u8 = 9;

pub const END_STREAM: u8 = 0x1;
pub const ACK: u8 = 0x1;
pub const END_HEADERS: u8 = 0x4;

pub const MAX_CONCURRENT_STREAMS: u16 = 3;

/// `:status: 200`, entry 8 of the static table.
pub const STATUS_200: &[u8] = &[0x88];

#[derive(Debug, Clone)]
pub struct Frame {
    pub kind: u8,
    pub flags: u8,
    pub stream: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    /// The error code of a RST_STREAM or GOAWAY.
    pub fn error_code(&self) -> u32 {
        let at = if self.kind == GOAWAY { 4 } else { 0 };
        u32::from_be_bytes(self.payload[at..at + 4].try_into().unwrap())
    }
}

/// The octets of one frame.
pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes()[1..]);
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A field as a literal without indexing, no Huffman code.
pub fn literal(name: &str, value: &[u8]) -> Vec<u8> {
    fn string(out: &mut Vec<u8>, s: &[u8]) {
        // An integer with a 7-bit prefix (RFC 7541, 5.1).
        if s.len() < 127 {
            out.push(s.len() as u8);
        } else {
            out.push(127);
            let mut rest = s.len() - 127;
            while rest >= 128 {
                out.push((rest % 128) as u8 | 0x80);
                rest /= 128;
            }
            out.push(rest as u8);
        }
        out.extend_from_slice(s);
    }
    let mut out = vec![0x00];
    string(&mut out, name.as_bytes());
    string(&mut out, value);
    out
}

/// The server's end of one HTTP/2 connection.
pub struct Conn<S> {
    pub io: S,
}

impl<S: Io> Conn<S> {
    /// Read the client's preface and answer with `settings`.
    pub async fn accept(mut io: S, settings: &[(u16, u32)]) -> Option<Self> {
        let mut preface = [0; 24];
        io.read_exact(&mut preface).await.ok()?;
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        let mut payload = Vec::new();
        for (id, value) in settings {
            payload.extend_from_slice(&id.to_be_bytes());
            payload.extend_from_slice(&value.to_be_bytes());
        }
        let mut c = Conn { io };
        c.send(&frame(SETTINGS, 0, 0, &payload)).await?;
        Some(c)
    }

    pub async fn send(&mut self, octets: &[u8]) -> Option<()> {
        self.io.write_all(octets).await.ok()?;
        self.io.flush().await.ok()
    }

    /// The next frame, whatever it is.
    pub async fn frame(&mut self) -> Option<Frame> {
        let mut head = [0; 9];
        self.io.read_exact(&mut head).await.ok()?;
        let len = u32::from_be_bytes([0, head[0], head[1], head[2]]);
        let mut payload = vec![0; len as usize];
        self.io.read_exact(&mut payload).await.ok()?;
        Some(Frame {
            kind: head[3],
            flags: head[4],
            stream: u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff,
            payload,
        })
    }

    /// The next frame that is not connection upkeep, which is answered:
    /// SETTINGS and PING are acknowledged, WINDOW_UPDATE is dropped.
    pub async fn event(&mut self) -> Option<Frame> {
        loop {
            let f = self.frame().await?;
            match f.kind {
                SETTINGS if f.flags & ACK == 0 => self.send(&frame(SETTINGS, ACK, 0, &[])).await?,
                PING if f.flags & ACK == 0 => {
                    self.send(&frame(PING, ACK, 0, &f.payload)).await?;
                }
                SETTINGS | PING | WINDOW_UPDATE => {}
                _ => return Some(f),
            }
        }
    }

    /// The stream of the next request (they have no body in these tests).
    pub async fn request(&mut self) -> Option<u32> {
        loop {
            let f = self.event().await?;
            if f.kind == HEADERS {
                assert_ne!(f.flags & END_STREAM, 0, "a request without a body");
                return Some(f.stream);
            }
        }
    }

    /// Answer `stream` with a 200 without a body.
    pub async fn ok(&mut self, stream: u32) -> Option<()> {
        self.send(&frame(
            HEADERS,
            END_STREAM | END_HEADERS,
            stream,
            STATUS_200,
        ))
        .await
    }
}

/// Answer the first request of the connection at once, and later ones in
/// batches: none of a batch before all `batch` of it are open.
pub async fn serve_batches<S: Io>(mut c: Conn<S>, batch: usize) {
    let mut open = Vec::new();
    let mut first = true;
    while let Some(stream) = c.request().await {
        open.push(stream);
        if first || open.len() == batch {
            first = false;
            for stream in open.drain(..) {
                if c.ok(stream).await.is_none() {
                    return;
                }
            }
        }
    }
}
