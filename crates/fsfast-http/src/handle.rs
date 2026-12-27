//! Read handles.
//!
//! A handle reads with ranged GETs when the size is known and the server did
//! not refuse ranges (`Accept-Ranges: none`). Reads are pinned with
//! `If-Match` when the server gave a *strong* `ETag` (weak validators never
//! match `If-Match`), so a concurrent overwrite surfaces as
//! `PreconditionFailed` instead of mixed bytes; the `Content-Range` total is
//! checked as well, which also catches changes on servers without ETags.
//!
//! Without range support, or when a server answers a ranged GET with the
//! whole representation (200), the handle downloads the file once and serves
//! every read from that copy. Concurrent readers share the single download.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::{Bytes, BytesMut};
use fsfast_core::{
    ByteRange, Error, ErrorKind, FileInfo, IoHints, ReadHandle, Result, async_trait,
};
use fsfast_engine::tune::hints::HintsView;
use fsfast_http_transport::header::{HeaderValue, IF_MATCH};
use fsfast_http_transport::{HttpClient, Request, Response};
use tokio::sync::OnceCell;

/// What one ranged attempt produced.
enum Got {
    Part(Bytes),
    Whole(Bytes),
    /// A page-aligned request came back without the wanted bytes: ask again
    /// for exactly the wanted range.
    Retry,
}

/// What one ranged attempt of a read into caller memory produced.
enum Filled {
    /// This many bytes were written at the current position.
    Part(usize),
    Whole(Bytes),
    /// See [`Got::Retry`].
    Retry,
}

/// Smallest ranged read whose start is moved down to a page boundary, see
/// [`wire_start`].
const ALIGN_MIN_LEN: u64 = 16 << 10;
const PAGE: u64 = 4096;

/// Where on the wire a ranged GET for `start..end` should start.
///
/// nginx (`sendfile on; tcp_nopush on`, the stock static-file setup) answers
/// a range that starts mid-page and spans a little more than one TCP segment
/// by writing the response as full segments plus a short tail, with Nagle's
/// algorithm still active on the keep-alive connection (nginx does not set
/// `TCP_NODELAY` before the response is complete). The tail waits for the
/// ACK of the segment before it and the client's kernel delays that ACK by
/// 40 ms, so every such request costs ~44 ms instead of ~0.3 ms. It is a
/// server/kernel interaction (a plain `http.client` on a kept-alive socket
/// shows it; `TCP_NODELAY` on the client is already set and is irrelevant to
/// the receive direction) and reqwest offers no hook to `TCP_QUICKACK` the
/// socket, so the client avoids it: a request whose start is page-aligned
/// never stalled. The few leading bytes are fetched and dropped. Short reads
/// are left alone (they fit in one segment and never stalled); the
/// amplification is below one page, bounded to 25% by `ALIGN_MIN_LEN`.
pub(crate) fn wire_start(start: u64, end: u64) -> u64 {
    if end.saturating_sub(start) >= ALIGN_MIN_LEN {
        start & !(PAGE - 1)
    } else {
        start
    }
}

/// `data`, a part that begins at `wire`, without the first `start - wire`
/// bytes. `None` if nothing is left.
pub(crate) fn trim_lead(data: Bytes, wire: u64, start: u64) -> Option<Bytes> {
    let skip = (start - wire) as usize;
    if skip == 0 {
        return Some(data).filter(|d| !d.is_empty());
    }
    (data.len() > skip).then(|| data.slice(skip..))
}

/// The `If-Match` value for `etag`, if it is a strong validator.
pub(crate) fn pin_to(etag: &str) -> Option<HeaderValue> {
    crate::info::is_strong_etag(etag)
        .then(|| HeaderValue::try_from(etag).ok())
        .flatten()
}

/// An open HTTP(S) file.
pub struct HttpReadHandle {
    client: HttpClient,
    url: Arc<str>,
    info: FileInfo,
    /// `If-Match` value (a strong ETag) when reads are pinned.
    pin: Option<HeaderValue>,
    /// Treat a changed `Content-Range` total as `PreconditionFailed`.
    check_total: bool,
    hints: HintsView,
    /// Ranged GETs are used while this holds.
    ranged: AtomicBool,
    whole: OnceCell<Bytes>,
}

impl fmt::Debug for HttpReadHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpReadHandle")
            .field("url", &crate::log_url(&self.url))
            .field("size", &self.info.size)
            .field("pinned", &self.pin.is_some())
            .field("ranged", &self.ranged.load(Ordering::Relaxed))
            .field("downloaded", &self.whole.initialized())
            .finish()
    }
}

impl HttpReadHandle {
    /// A handle reading `info.size` bytes of `url`. `etag` pins reads when it
    /// is a strong validator and `pin` is set; `ranged == false` makes the
    /// first read download the whole file.
    pub(crate) fn new(
        client: HttpClient,
        url: Arc<str>,
        info: FileInfo,
        etag: Option<&str>,
        pin: bool,
        ranged: bool,
        hints: HintsView,
    ) -> Self {
        let pin_value = etag.filter(|_| pin).and_then(pin_to);
        HttpReadHandle {
            client,
            url,
            info,
            pin: pin_value,
            check_total: pin,
            hints,
            ranged: AtomicBool::new(ranged),
            whole: OnceCell::new(),
        }
    }

    /// A handle over content that has already been downloaded.
    pub(crate) fn from_bytes(
        client: HttpClient,
        url: Arc<str>,
        info: FileInfo,
        data: Bytes,
        hints: HintsView,
    ) -> Self {
        HttpReadHandle {
            client,
            url,
            info,
            pin: None,
            check_total: false,
            hints,
            ranged: AtomicBool::new(false),
            whole: OnceCell::new_with(Some(data)),
        }
    }

    /// Whether reads carry `If-Match`.
    pub fn is_pinned(&self) -> bool {
        self.pin.is_some()
    }

    /// Whether reads still use ranged GETs (false once the handle fell back
    /// to a full download).
    pub fn is_ranged(&self) -> bool {
        self.ranged.load(Ordering::Acquire) && !self.whole.initialized()
    }

    fn request(&self) -> Result<Request> {
        let mut req = Request::get(&self.url)?.path(&*self.url);
        if let Some(p) = &self.pin {
            req = req.header(IF_MATCH, p.clone());
        }
        Ok(req)
    }

    fn changed(&self, what: impl fmt::Display) -> Error {
        Error::new(
            ErrorKind::PreconditionFailed,
            format!("file changed since it was opened: {what}"),
        )
        .with_path(&*self.url)
    }

    /// Verify a full body: right size and, when pinned, the same ETag.
    fn check_whole(&self, data: &Bytes, etag: Option<&str>) -> Result<()> {
        if data.len() as u64 != self.info.size {
            return Err(self.changed(format_args!(
                "size {} is now {}",
                self.info.size,
                data.len()
            )));
        }
        if let (Some(pin), Some(etag)) = (&self.pin, etag)
            && pin.as_bytes() != etag.as_bytes()
        {
            return Err(self.changed(format_args!("ETag is now {etag}")));
        }
        Ok(())
    }

    /// Take a 200 answer to a ranged GET as the whole file.
    async fn adopt_whole(&self, resp: Response) -> Result<Bytes> {
        self.ranged.store(false, Ordering::Release);
        tracing::debug!(
            url = %crate::log_url(&self.url),
            "server ignored Range; using one full download"
        );
        let data = self
            .whole
            .get_or_try_init(|| async move {
                let etag = resp.etag().map(str::to_owned);
                let data = resp.bytes().await?;
                self.check_whole(&data, etag.as_deref())?;
                Ok::<_, Error>(data)
            })
            .await?;
        Ok(data.clone())
    }

    /// The whole file, downloaded once and shared by all readers.
    async fn whole(&self) -> Result<Bytes> {
        let data = self
            .whole
            .get_or_try_init(|| async {
                let req = self.request()?;
                self.client
                    .send_with(req, |resp| async move {
                        let etag = resp.etag().map(str::to_owned);
                        let data = resp.bytes().await?;
                        self.check_whole(&data, etag.as_deref())?;
                        Ok(data)
                    })
                    .await
            })
            .await?;
        Ok(data.clone())
    }

    async fn read_range(&self, start: u64, end: u64) -> Result<Bytes> {
        let mut parts: Vec<Bytes> = Vec::new();
        let mut pos = start;
        let mut align = true;
        while pos < end {
            let wire = if align && pos == start {
                wire_start(pos, end)
            } else {
                pos
            };
            let r = ByteRange::Bounded { start: wire, end };
            let req = self.request()?.range(r);
            let got = self
                .client
                .send_with(req, |resp| async move {
                    match resp.status().as_u16() {
                        416 => {
                            Err(self
                                .changed(format_args!("it is now shorter than {} bytes", pos + 1)))
                        }
                        206 => {
                            let body = resp.range_bytes(r).await?;
                            if self.check_total
                                && let Some(t) = body.total
                                && t != self.info.size
                            {
                                return Err(self
                                    .changed(format_args!("size {} is now {t}", self.info.size)));
                            }
                            match trim_lead(body.data, wire, pos) {
                                Some(d) => Ok(Got::Part(d)),
                                None if wire < pos => Ok(Got::Retry),
                                None => Ok(Got::Part(Bytes::new())),
                            }
                        }
                        _ => Ok(Got::Whole(self.adopt_whole(resp).await?)),
                    }
                })
                .await?;
            match got {
                Got::Whole(all) => return Ok(all.slice(start as usize..end as usize)),
                Got::Retry => align = false,
                Got::Part(data) if data.is_empty() => {
                    return Err(Error::protocol(format!(
                        "server returned no data for bytes {pos}-{}",
                        end - 1
                    ))
                    .with_path(&*self.url));
                }
                Got::Part(data) => {
                    pos += data.len() as u64;
                    parts.push(data);
                }
            }
        }
        Ok(match parts.len() {
            1 => parts.pop().unwrap_or_default(),
            _ => {
                let mut buf = BytesMut::with_capacity((end - start) as usize);
                for p in &parts {
                    buf.extend_from_slice(p);
                }
                buf.freeze()
            }
        })
    }
}

impl HttpReadHandle {
    /// [`HttpReadHandle::read_range`] into `dst` (`end - start` bytes):
    /// body frames go straight to their place, and the bytes a page-aligned
    /// request fetches before `start` are skipped as they arrive instead of
    /// being buffered and sliced off.
    async fn read_range_into(&self, start: u64, end: u64, dst: &mut [u8]) -> Result<usize> {
        let mut pos = start;
        let mut align = true;
        while pos < end {
            let wire = if align && pos == start {
                wire_start(pos, end)
            } else {
                pos
            };
            let on_wire = ByteRange::Bounded { start: wire, end };
            let wanted = ByteRange::Bounded { start: pos, end };
            let req = self.request()?.range(on_wire);
            // `send_with` may run the response closure once per attempt,
            // each filling the destination from `pos` again; attempts are
            // sequential, so the lock only lends the exclusive borrow.
            let out = tokio::sync::Mutex::new(&mut dst[(pos - start) as usize..]);
            let out = &out;
            let got = self
                .client
                .send_with(req, |resp| async move {
                    match resp.status().as_u16() {
                        416 => {
                            Err(self
                                .changed(format_args!("it is now shorter than {} bytes", pos + 1)))
                        }
                        206 => {
                            let mut out = out.lock().await;
                            let fill = match resp.range_into(wanted, &mut out).await {
                                Ok(f) => f,
                                // The answer to a page-aligned request ended
                                // before `pos`: ask for exactly the wanted
                                // range, as `read_range` does.
                                Err(e) if wire < pos && e.kind() == ErrorKind::Protocol => {
                                    return Ok(Filled::Retry);
                                }
                                Err(e) => return Err(e),
                            };
                            if self.check_total
                                && let Some(t) = fill.total
                                && t != self.info.size
                            {
                                return Err(self
                                    .changed(format_args!("size {} is now {t}", self.info.size)));
                            }
                            match fill.len {
                                0 if wire < pos => Ok(Filled::Retry),
                                n => Ok(Filled::Part(n)),
                            }
                        }
                        _ => Ok(Filled::Whole(self.adopt_whole(resp).await?)),
                    }
                })
                .await?;
            match got {
                Filled::Whole(all) => {
                    dst.copy_from_slice(&all[start as usize..end as usize]);
                    return Ok(dst.len());
                }
                Filled::Retry => align = false,
                Filled::Part(0) => {
                    return Err(Error::protocol(format!(
                        "server returned no data for bytes {pos}-{}",
                        end - 1
                    ))
                    .with_path(&*self.url));
                }
                Filled::Part(n) => pos += n as u64,
            }
        }
        Ok(dst.len())
    }
}

#[async_trait]
impl ReadHandle for HttpReadHandle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        self.hints.snapshot()
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let size = self.info.size;
        if len == 0 || offset >= size {
            return Ok(Bytes::new());
        }
        let end = offset.saturating_add(len as u64).min(size);
        let slice = |all: &Bytes| all.slice(offset as usize..end as usize);
        if let Some(all) = self.whole.get() {
            return Ok(slice(all));
        }
        if !self.ranged.load(Ordering::Acquire) {
            return Ok(slice(&self.whole().await?));
        }
        self.read_range(offset, end).await
    }

    fn fills_caller_buffers(&self) -> bool {
        true
    }

    async fn read_at_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let size = self.info.size;
        if dst.is_empty() || offset >= size {
            return Ok(0);
        }
        let end = offset.saturating_add(dst.len() as u64).min(size);
        let n = (end - offset) as usize;
        let dst = &mut dst[..n];
        if let Some(all) = self.whole.get() {
            dst.copy_from_slice(&all[offset as usize..end as usize]);
            return Ok(n);
        }
        if !self.ranged.load(Ordering::Acquire) {
            let all = self.whole().await?;
            dst.copy_from_slice(&all[offset as usize..end as usize]);
            return Ok(n);
        }
        self.read_range_into(offset, end, dst).await
    }
}
