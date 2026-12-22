//! The `zlib` and `zlib@openssh.com` compression of the SSH transport
//! (RFC 4253, section 6.2): one zlib stream per direction that lives as
//! long as the keys, flushed at the end of every packet and never ended.
//!
//! The two methods differ only in when compression starts (at the first
//! NEWKEYS or after user authentication), which is the transport's
//! business: it creates the pair of objects at that point, and a new pair
//! after each key exchange.

use crate::deflate::{Deflater, Flush, Level};
use crate::error::{Error, Result};
use crate::inflate::{Inflater, Status};
use crate::zlib;

/// The sending direction: compresses packet payloads.
#[derive(Debug)]
pub struct SshCompressor {
    deflater: Deflater,
    header: Option<[u8; 2]>,
}

impl SshCompressor {
    /// A compressor at the start of the stream of one direction.
    pub fn new(level: Level) -> Self {
        Self {
            deflater: Deflater::new(level),
            header: Some(zlib::header(level)),
        }
    }

    /// Appends the compressed form of one packet's payload to `out`.
    ///
    /// The zlib header precedes the first packet only. Each packet ends
    /// with a sync flush, so the peer can decode it without the next one,
    /// and on a byte boundary; the window continues into the next packet.
    /// No final block and no ADLER32 are ever written.
    pub fn compress(&mut self, payload: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if let Some(header) = self.header.take() {
            out.extend_from_slice(&header);
        }
        self.deflater.deflate(payload, out, Flush::Sync)
    }
}

/// The receiving direction: decompresses packet payloads.
#[derive(Debug)]
pub struct SshDecompressor {
    inflater: Inflater,
    header: [u8; 2],
    header_len: usize,
    failed: Option<Error>,
}

impl Default for SshDecompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl SshDecompressor {
    /// A decompressor at the start of the stream of one direction.
    pub fn new() -> Self {
        Self {
            inflater: Inflater::new(),
            header: [0; 2],
            header_len: 0,
            failed: None,
        }
    }

    /// Appends the payload that one packet's compressed data decodes to,
    /// which must be at most `max_out` bytes ([`Error::OutputLimit`]
    /// otherwise: a peer must not be able to make a small packet expand
    /// without bound).
    ///
    /// The peer may end a packet with any flush: the empty stored block of
    /// a sync flush, or the empty fixed-code block of zlib's partial flush
    /// (what OpenSSH sends), whose last bits can arrive with the next
    /// packet. A final block is [`Error::Finished`]: the stream of an SSH
    /// connection never ends, and OpenSSH treats the end as an error too.
    pub fn decompress(&mut self, packet: &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<()> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let result = self.run(packet, out, max_out);
        if let Err(e) = &result {
            self.failed = Some(e.clone());
        }
        result
    }

    fn run(&mut self, mut packet: &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<()> {
        if self.header_len < 2 {
            if !zlib::fill(&mut self.header, &mut self.header_len, &mut packet) {
                return Ok(());
            }
            let [cmf, flg] = self.header;
            zlib::check_header(cmf, flg)?;
        }
        match self.inflater.inflate(packet, out, max_out)? {
            (_, Status::NeedInput) => Ok(()),
            (_, Status::OutputFull) => Err(Error::OutputLimit { limit: max_out }),
            (_, Status::Done) => Err(Error::Finished),
        }
    }
}
