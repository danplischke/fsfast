//! Shared by the `client_*` tests: just enough SFTP (version 3) to make
//! the channel carry real packets, and a hash to compare what arrived.
// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use fsfast_ssh::client::{ChannelReader, ChannelWriter, ClientError, Incoming};
use sha2::{Digest, Sha256};

/// Every test finishes in this time or fails: nothing may hang.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs `body` under [`TEST_TIMEOUT`].
pub async fn within<T>(body: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_TIMEOUT, body)
        .await
        .expect("the test did not finish in time")
}

pub fn sha256(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

/// Bytes that do not compress to nothing and differ along the file.
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        // xorshift64: not random, but every block is different.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(len);
    out
}

pub const FXP_INIT: u8 = 1;
pub const FXP_VERSION: u8 = 2;
pub const FXP_OPEN: u8 = 3;
pub const FXP_CLOSE: u8 = 4;
pub const FXP_READ: u8 = 5;
pub const FXP_WRITE: u8 = 6;
pub const FXP_STATUS: u8 = 101;
pub const FXP_HANDLE: u8 = 102;
pub const FXP_DATA: u8 = 103;

pub fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// One SFTP packet: `uint32 length, byte type, body`.
pub fn packet(ty: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    out.extend_from_slice(&(1 + body.len() as u32).to_be_bytes());
    out.push(ty);
    out.extend_from_slice(body);
    out
}

pub fn init_packet() -> Bytes {
    Bytes::from(packet(FXP_INIT, &3u32.to_be_bytes()))
}

pub fn open_packet(id: u32, path: &str, pflags: u32) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    put_string(&mut body, path.as_bytes());
    body.extend_from_slice(&pflags.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes()); // no attributes
    packet(FXP_OPEN, &body)
}

pub fn read_packet(id: u32, handle: &[u8], offset: u64, len: u32) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    put_string(&mut body, handle);
    body.extend_from_slice(&offset.to_be_bytes());
    body.extend_from_slice(&len.to_be_bytes());
    packet(FXP_READ, &body)
}

pub fn write_packet(id: u32, handle: &[u8], offset: u64, data: &[u8]) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    put_string(&mut body, handle);
    body.extend_from_slice(&offset.to_be_bytes());
    put_string(&mut body, data);
    packet(FXP_WRITE, &body)
}

/// The SFTP side of a channel: frames the byte stream into packets.
pub struct Sftp {
    pub writer: ChannelWriter,
    pub reader: ChannelReader,
    buffer: Vec<u8>,
    /// Bytes of extended data seen.
    pub stderr: Vec<u8>,
    /// The sizes of the data chunks the reader delivered.
    pub chunks: Vec<usize>,
}

impl Sftp {
    pub fn new(writer: ChannelWriter, reader: ChannelReader) -> Self {
        Self {
            writer,
            reader,
            buffer: Vec::new(),
            stderr: Vec::new(),
            chunks: Vec::new(),
        }
    }

    /// The next packet: its type and the bytes after it. `Ok(None)` when
    /// the channel ended.
    pub async fn next(&mut self) -> Result<Option<(u8, Vec<u8>)>, ClientError> {
        loop {
            if self.buffer.len() >= 4 {
                let len = u32::from_be_bytes(self.buffer[..4].try_into().unwrap()) as usize;
                assert!((1..=300_000).contains(&len), "SFTP packet length {len}");
                if self.buffer.len() >= 4 + len {
                    let rest: Vec<u8> = self.buffer.drain(..4 + len).skip(4).collect();
                    return Ok(Some((rest[0], rest[1..].to_vec())));
                }
            }
            match self.reader.recv().await? {
                Some(Incoming::Data(chunk)) => {
                    self.chunks.push(chunk.len());
                    self.buffer.extend_from_slice(&chunk);
                }
                Some(Incoming::ExtendedData { data, .. }) => self.stderr.extend_from_slice(&data),
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    pub async fn expect(&mut self, ty: u8) -> Vec<u8> {
        let (got, body) = self.next().await.unwrap().expect("the channel ended");
        assert_eq!(got, ty, "SFTP packet type; body {body:?}");
        body
    }

    /// SSH_FXP_INIT; returns the server's version.
    pub async fn init(&mut self) -> u32 {
        self.writer.send(init_packet()).await.unwrap();
        let body = self.expect(FXP_VERSION).await;
        u32::from_be_bytes(body[..4].try_into().unwrap())
    }

    /// Opens `path` (pflags: 1 read, 0x1a write|create|truncate) and
    /// returns the handle.
    pub async fn open(&mut self, path: &str, pflags: u32) -> Vec<u8> {
        self.writer
            .send(Bytes::from(open_packet(1, path, pflags)))
            .await
            .unwrap();
        let body = self.expect(FXP_HANDLE).await;
        let len = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
        body[8..8 + len].to_vec()
    }

    /// Reads `size` bytes of the open file with `inflight` READ requests
    /// of `chunk` bytes in flight at all times, replies matched by id.
    /// `each` is called after every reply with the number received.
    pub async fn read_pipelined(
        &mut self,
        handle: &[u8],
        size: usize,
        chunk: usize,
        inflight: usize,
        mut each: impl FnMut(usize),
    ) -> Result<Vec<u8>, ClientError> {
        let mut file = vec![0u8; size];
        let mut offsets: HashMap<u32, usize> = HashMap::new();
        let mut next_offset = 0;
        let mut next_id = 100u32;
        let mut done = 0;
        loop {
            // Top the pipeline up; all requests of a round are one send.
            let mut batch = Vec::new();
            while offsets.len() < inflight && next_offset < size {
                let len = chunk.min(size - next_offset);
                batch.extend_from_slice(&read_packet(
                    next_id,
                    handle,
                    next_offset as u64,
                    len as u32,
                ));
                offsets.insert(next_id, next_offset);
                next_id += 1;
                next_offset += len;
            }
            if !batch.is_empty() {
                self.writer.send(Bytes::from(batch)).await?;
            }
            if offsets.is_empty() {
                return Ok(file);
            }
            let Some((ty, body)) = self.next().await? else {
                panic!("the channel ended in the middle of the transfer");
            };
            assert_eq!(ty, FXP_DATA, "reply {body:?}");
            let id = u32::from_be_bytes(body[..4].try_into().unwrap());
            let len = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
            let offset = offsets
                .remove(&id)
                .expect("a reply for an id not in flight");
            file[offset..offset + len].copy_from_slice(&body[8..8 + len]);
            // internal-sftp returns whole chunks except at the end.
            assert!(len == chunk || offset + len == size, "short read of {len}");
            done += 1;
            each(done);
        }
    }
}
