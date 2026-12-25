//! The server's side of the scripted tests: frames written out by hand, field
//! blocks as literals without indexing (RFC 7541, 6.2.2), so that nothing of
//! ours encodes what our decoder reads.

pub const DATA: u8 = 0;
pub const HEADERS: u8 = 1;
pub const PRIORITY: u8 = 2;
pub const RST_STREAM: u8 = 3;
pub const SETTINGS: u8 = 4;
pub const PUSH_PROMISE: u8 = 5;
pub const PING: u8 = 6;
pub const GOAWAY: u8 = 7;
pub const WINDOW_UPDATE: u8 = 8;
pub const CONTINUATION: u8 = 9;

pub const END_STREAM: u8 = 0x1;
pub const ACK: u8 = 0x1;
pub const END_HEADERS: u8 = 0x4;
pub const PADDED: u8 = 0x8;

pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.push(kind);
    out.push(flags);
    out.extend(stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn settings(entries: &[(u16, u32)]) -> Vec<u8> {
    let mut payload = Vec::new();
    for (id, value) in entries {
        payload.extend(id.to_be_bytes());
        payload.extend(value.to_be_bytes());
    }
    frame(SETTINGS, 0, 0, &payload)
}

pub fn settings_ack() -> Vec<u8> {
    frame(SETTINGS, ACK, 0, &[])
}

/// The server's preface: its `SETTINGS` and the acknowledgement of ours.
pub fn hello(entries: &[(u16, u32)]) -> Vec<u8> {
    let mut out = settings(entries);
    out.extend(settings_ack());
    out
}

fn string(out: &mut Vec<u8>, s: &[u8]) {
    let n = s.len();
    if n < 127 {
        out.push(n as u8);
    } else {
        out.push(127);
        let mut rest = n - 127;
        while rest >= 128 {
            out.push((rest % 128) as u8 | 0x80);
            rest /= 128;
        }
        out.push(rest as u8);
    }
    out.extend_from_slice(s);
}

/// One literal field without indexing, with a literal name.
pub fn literal(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    out.push(0);
    string(out, name);
    string(out, value);
}

pub fn block(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        literal(&mut out, name.as_bytes(), value.as_bytes());
    }
    out
}

/// A `HEADERS` frame with the whole block.
pub fn headers(stream: u32, end: bool, fields: &[(&str, &str)]) -> Vec<u8> {
    let flags = END_HEADERS | if end { END_STREAM } else { 0 };
    frame(HEADERS, flags, stream, &block(fields))
}

pub fn ok(stream: u32, end: bool) -> Vec<u8> {
    headers(stream, end, &[(":status", "200")])
}

pub fn data(stream: u32, end: bool, payload: &[u8]) -> Vec<u8> {
    frame(DATA, if end { END_STREAM } else { 0 }, stream, payload)
}

pub fn padded(stream: u32, end: bool, payload: &[u8], pad: u8) -> Vec<u8> {
    let mut p = vec![pad];
    p.extend_from_slice(payload);
    p.resize(p.len() + usize::from(pad), 0);
    let flags = PADDED | if end { END_STREAM } else { 0 };
    frame(DATA, flags, stream, &p)
}

pub fn rst(stream: u32, code: u32) -> Vec<u8> {
    frame(RST_STREAM, 0, stream, &code.to_be_bytes())
}

pub fn goaway(last: u32, code: u32) -> Vec<u8> {
    let mut p = last.to_be_bytes().to_vec();
    p.extend(code.to_be_bytes());
    frame(GOAWAY, 0, 0, &p)
}

pub fn window_update(stream: u32, increment: u32) -> Vec<u8> {
    frame(WINDOW_UPDATE, 0, stream, &increment.to_be_bytes())
}

pub fn ping(ack: bool, payload: [u8; 8]) -> Vec<u8> {
    frame(PING, u8::from(ack), 0, &payload)
}

pub fn unknown(stream: u32) -> Vec<u8> {
    frame(0x42, 0, stream, b"abc")
}

/// One frame the client wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub kind: u8,
    pub flags: u8,
    pub stream: u32,
    pub payload: Vec<u8>,
}

impl Sent {
    pub fn word(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.payload[at..at + 4].try_into().unwrap())
    }
}

/// Split what the client wrote, without the preface, into frames.
pub fn frames(mut octets: &[u8]) -> Vec<Sent> {
    if let Some(rest) = octets.strip_prefix(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n") {
        octets = rest;
    }
    let mut out = Vec::new();
    while !octets.is_empty() {
        let len = u32::from_be_bytes([0, octets[0], octets[1], octets[2]]) as usize;
        out.push(Sent {
            kind: octets[3],
            flags: octets[4],
            stream: u32::from_be_bytes(octets[5..9].try_into().unwrap()),
            payload: octets[9..9 + len].to_vec(),
        });
        octets = &octets[9 + len..];
    }
    out
}
