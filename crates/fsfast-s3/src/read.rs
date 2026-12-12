//! Reads: pinned ranged GETs, parallel ranged GETs for large reads,
//! `cat_file` and `get_file` without a preliminary `HEAD`.
//!
//! A read handle pins every GET to the object it opened: by `If-Match` on
//! the ETag (s3fs does the same for its file objects), or by `versionId` on
//! version-aware filesystems, so an object replaced while it is being read
//! fails with `PreconditionFailed` instead of returning mixed bytes. With
//! s3fs's `local_expiry_check` the ETag is compared locally instead (for
//! servers that do not support `If-Match`).
//!
//! `cat_file` and `get_file` start with one ranged GET of the first
//! `request_size` bytes: small objects are done in that single request,
//! and the `Content-Range` total of larger ones tells how many further
//! parts to fetch concurrently, pinned to the ETag of the first response.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use fsfast_core::{
    ByteRange, Error, ErrorKind, FileInfo, IoHints, ReadHandle, ReadOptions, ReadStart, Result,
};
use fsfast_engine::budget::MemoryBudget;
use fsfast_engine::parallel::{read_parallel, read_parallel_into};
use fsfast_engine::tune::hints::{HintOverrides, HintsView};
use fsfast_http_transport::{Method, RangeBody};
use futures::{StreamExt, stream};

use crate::client::Call;
use crate::params::{Op, Params};
use crate::path::split_path;
use crate::{S3FileSystem, State};

/// How a handle's reads are tied to the object version it opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pin {
    /// No pinning.
    None,
    /// `If-Match: <etag>`.
    IfMatch(String),
    /// `?versionId=<id>`.
    Version(String),
    /// Compare the response ETag locally (`local_expiry_check`).
    Local(String),
}

/// The response to one ranged GET.
pub(crate) struct Fetched {
    pub body: RangeBody,
    pub etag: Option<String>,
    pub version_id: Option<String>,
}

/// One ranged GET of `bucket/key`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn get_range(
    st: &State,
    bucket: &str,
    key: &str,
    range: ByteRange,
    pin: &Pin,
    extra: Option<&Params>,
    path: &str,
) -> Result<Fetched> {
    let mut call = Call::new(Op::GetObject, Method::GET, path)
        .bucket(bucket)
        .key(key)
        .extra(extra);
    if let Some(h) = range.to_http_header() {
        call = call.header("range", &h)?.allow(416);
    }
    match pin {
        Pin::IfMatch(e) => call = call.header("if-match", e)?,
        Pin::Version(v) => call = call.query("versionId", v.clone()),
        Pin::None | Pin::Local(_) => {}
    }
    st.client
        .execute(call, |resp| async move {
            let etag = resp.etag().map(str::to_owned);
            let version_id = resp.header_str("x-amz-version-id").map(str::to_owned);
            if let Pin::Local(expected) = pin
                && etag.as_deref() != Some(expected.as_str())
            {
                return Err(Error::new(
                    ErrorKind::PreconditionFailed,
                    format!(
                        "The remote file corresponding to filename {path} and Etag {expected} no longer exists."
                    ),
                )
                .with_path(path)
                .with_retryable(false));
            }
            let body = resp.range_bytes(range).await?;
            Ok(Fetched {
                body,
                etag,
                version_id,
            })
        })
        .await
}

/// A single-GET read handle (the engine's parallel reader splits large
/// reads into calls of this one).
#[derive(Debug)]
pub(crate) struct RangeReader {
    st: Arc<State>,
    bucket: String,
    key: String,
    path: String,
    info: FileInfo,
    pin: Pin,
    extra: Option<Params>,
    hints: HintsView,
}

#[async_trait]
impl ReadHandle for RangeReader {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    fn io_hints(&self) -> IoHints {
        self.hints.snapshot()
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let size = self.info.size;
        let end = offset.saturating_add(len as u64).min(size);
        if offset >= end {
            return Ok(Bytes::new());
        }
        let mut out: Option<Bytes> = None;
        let mut pos = offset;
        let mut parts: Vec<Bytes> = Vec::new();
        // A server may answer a range with fewer bytes than asked; ask again
        // for the rest (bounded, to never spin on a broken server).
        for _ in 0..8 {
            let f = get_range(
                &self.st,
                &self.bucket,
                &self.key,
                ByteRange::Bounded { start: pos, end },
                &self.pin,
                self.extra.as_ref(),
                &self.path,
            )
            .await?;
            let got = f.body.data;
            if got.is_empty() {
                return Err(Error::new(
                    ErrorKind::Protocol,
                    format!(
                        "object ended at {pos} bytes, but it had {size} bytes when it was opened"
                    ),
                )
                .with_path(&self.path));
            }
            pos += got.len() as u64;
            if pos >= end && parts.is_empty() {
                out = Some(got);
                break;
            }
            parts.push(got);
            if pos >= end {
                break;
            }
        }
        if let Some(o) = out {
            return Ok(o);
        }
        if pos < end {
            return Err(
                Error::protocol("server keeps returning short ranges").with_path(&self.path)
            );
        }
        let mut buf = Vec::with_capacity((end - offset) as usize);
        for p in parts {
            buf.extend_from_slice(&p);
        }
        Ok(Bytes::from(buf))
    }
}

/// An open S3 object for reading.
///
/// `read_at` calls up to 2 × `request_size` are one ranged GET; larger ones
/// are split into concurrent `request_size` GETs assembled in one buffer
/// (`fsfast_engine::read_parallel`), within the global memory budget.
#[derive(Debug, Clone)]
pub struct S3ReadHandle {
    inner: Arc<RangeReader>,
    budget: MemoryBudget,
}

impl S3ReadHandle {
    /// The object's ETag observed at open time.
    pub fn etag(&self) -> Option<&str> {
        self.inner.info.version.as_deref()
    }

    /// Whether reads are pinned (by ETag or version id).
    pub fn is_pinned(&self) -> bool {
        self.inner.pin != Pin::None
    }

    fn dyn_inner(&self) -> Arc<dyn ReadHandle> {
        self.inner.clone()
    }
}

#[async_trait]
impl ReadHandle for S3ReadHandle {
    fn info(&self) -> &FileInfo {
        &self.inner.info
    }

    fn io_hints(&self) -> IoHints {
        self.inner.hints.snapshot()
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let hints = self.inner.hints.snapshot();
        let part = hints.request_size.max(1);
        let size = self.inner.info.size;
        let end = offset.saturating_add(len as u64).min(size);
        if offset >= end {
            return Ok(Bytes::new());
        }
        if (end - offset) as usize <= part.saturating_mul(2) {
            return self.inner.read_at(offset, len).await;
        }
        read_parallel(
            &self.dyn_inner(),
            offset..end,
            part,
            hints.max_concurrency,
            Some(&self.budget),
        )
        .await
    }

    async fn read_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        fsfast_core::read_ranges_coalesced(self, ranges).await
    }
}

impl S3FileSystem {
    pub(crate) async fn open_read_impl(
        &self,
        path: &str,
        opts: &ReadOptions,
    ) -> Result<S3ReadHandle> {
        let o = &self.inner.opts;
        let sp = split_path(path, o.version_aware);
        if sp.key.is_empty() {
            return Err(Error::invalid_input(format!(
                "Attempt to open non key-like path: {path}"
            )));
        }
        if opts.version.is_some() && !o.version_aware {
            return Err(Error::invalid_input(
                "version_id cannot be specified if the filesystem is not version aware",
            ));
        }
        let version = match (&opts.version, &sp.version_id) {
            (Some(a), Some(b)) if a != b => {
                return Err(Error::invalid_input(format!(
                    "Cannot coalesce version_ids where more than one are defined, {{{a:?}, {b:?}}}"
                )));
            }
            (Some(a), _) => Some(a.clone()),
            (None, b) => b.clone(),
        };
        let extra = if opts.extra.is_empty() {
            None
        } else {
            Some(Params::from_map(&opts.extra, "open")?)
        };
        let st = self.state().await?;
        let name = format!("{}/{}", sp.bucket, sp.key);
        let meta = self
            .head_object(
                &st,
                &sp.bucket,
                &sp.key,
                version.as_deref(),
                extra.as_ref(),
                &name,
            )
            .await?;
        let etag = meta.etag.clone().filter(|e| !e.is_empty());
        let pin = match (&version, opts.pin_version) {
            (Some(v), _) => Pin::Version(v.clone()),
            (None, false) => Pin::None,
            (None, true) => match (o.version_aware, &meta.version_id, &etag) {
                (true, Some(v), _) if v != "null" => Pin::Version(v.clone()),
                (_, _, Some(e)) if o.local_expiry_check => Pin::Local(e.clone()),
                (_, _, Some(e)) => Pin::IfMatch(e.clone()),
                _ => Pin::None,
            },
        };
        // A per-open `block_size` is an exact pin over the live hints.
        let hints = HintsView::new(
            self.inner.hints.clone(),
            HintOverrides {
                request_size: opts.block_size.filter(|b| *b > 0),
                ..HintOverrides::default()
            },
        );
        Ok(S3ReadHandle {
            inner: Arc::new(RangeReader {
                st: st.clone(),
                bucket: sp.bucket,
                key: sp.key,
                path: name.clone(),
                info: meta.to_info(name),
                pin,
                extra,
                hints,
            }),
            budget: st.budget.clone(),
        })
    }

    /// Fetch `[start, end)` (`end` `None`: to the end of the object) with a
    /// first GET of up to `request_size` bytes, then the rest concurrently,
    /// pinned to the first response's ETag (or version id).
    #[allow(clippy::too_many_arguments)]
    async fn fetch_window(
        &self,
        st: &Arc<State>,
        bucket: &str,
        key: &str,
        version: Option<&str>,
        start: u64,
        end: Option<u64>,
        extra: Option<&Params>,
        path: &str,
    ) -> Result<Bytes> {
        let hints = self.inner.hints.snapshot();
        let part = hints.request_size.max(1) as u64;
        let first_end = start.saturating_add(part).min(end.unwrap_or(u64::MAX));
        if first_end <= start {
            return Ok(Bytes::new());
        }
        let first_pin = match version {
            Some(v) => Pin::Version(v.to_owned()),
            None => Pin::None,
        };
        let first = get_range(
            st,
            bucket,
            key,
            ByteRange::Bounded {
                start,
                end: first_end,
            },
            &first_pin,
            extra,
            path,
        )
        .await?;
        let data = first.body.data;
        if !first.body.ranged {
            // The server ignored the range and sent the whole object, of
            // which only the first part was kept: ask for the whole window
            // (cut out of the full body while streaming).
            if (data.len() as u64) < first_end - start {
                return Ok(data);
            }
            let window = match end {
                Some(e) => ByteRange::Bounded { start, end: e },
                None => ByteRange::From(start),
            };
            return Ok(get_range(st, bucket, key, window, &first_pin, extra, path)
                .await?
                .body
                .data);
        }
        let Some(total) = first.body.total else {
            if (data.len() as u64) < first_end - start {
                // Fewer bytes than asked and no size: that was the end.
                return Ok(data);
            }
            // No total size (`bytes a-b/*`): read the rest in one request.
            let rest = get_range(
                st,
                bucket,
                key,
                match end {
                    Some(e) => ByteRange::Bounded {
                        start: first_end,
                        end: e,
                    },
                    None => ByteRange::From(first_end),
                },
                &match &first.etag {
                    Some(e) => Pin::IfMatch(e.clone()),
                    None => first_pin,
                },
                extra,
                path,
            )
            .await?;
            let mut buf = Vec::with_capacity(data.len() + rest.body.data.len());
            buf.extend_from_slice(&data);
            buf.extend_from_slice(&rest.body.data);
            return Ok(Bytes::from(buf));
        };
        let want_end = end.unwrap_or(total).min(total);
        if start + data.len() as u64 >= want_end {
            return Ok(data);
        }
        let pin = match (version, &first.version_id, &first.etag) {
            (Some(v), _, _) => Pin::Version(v.to_owned()),
            (None, Some(v), _) if self.inner.opts.version_aware && v != "null" => {
                Pin::Version(v.clone())
            }
            (None, _, Some(e)) if self.inner.opts.local_expiry_check => Pin::Local(e.clone()),
            (None, _, Some(e)) => Pin::IfMatch(e.clone()),
            _ => Pin::None,
        };
        let reader: Arc<dyn ReadHandle> = Arc::new(RangeReader {
            st: st.clone(),
            bucket: bucket.to_owned(),
            key: key.to_owned(),
            path: path.to_owned(),
            info: FileInfo::file(path, total),
            pin,
            extra: extra.cloned(),
            hints: HintsView::new(self.inner.hints.clone(), HintOverrides::default()),
        });
        let len = usize::try_from(want_end - start).map_err(|_| {
            Error::new(ErrorKind::Io, "object too large for memory").with_path(path)
        })?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).map_err(|_| {
            Error::new(ErrorKind::Io, format!("cannot allocate {len} bytes")).with_path(path)
        })?;
        buf.extend_from_slice(&data);
        buf.resize(len, 0);
        let got = read_parallel_into(
            &reader,
            start + data.len() as u64,
            &mut buf[data.len()..],
            part as usize,
            hints.max_concurrency,
            Some(&st.budget),
        )
        .await?;
        buf.truncate(data.len() + got);
        Ok(Bytes::from(buf))
    }

    /// [`FileSystem::read_start`]: one GET of the window's first
    /// `request_size` bytes (at most `probe`) tells a small object from a
    /// large one and, through `Content-Range` and the ETag, gives the size
    /// and version that the handle for the rest is pinned to. The probe is
    /// kept and no HEAD is sent, so a large read costs no extra round trip
    /// and no byte is fetched twice.
    ///
    /// [`FileSystem::read_start`]: fsfast_core::FileSystem::read_start
    pub(crate) async fn read_start_impl(
        &self,
        path: &str,
        start: u64,
        end: Option<u64>,
        probe: u64,
    ) -> Result<ReadStart> {
        let sp = split_path(path, self.inner.opts.version_aware);
        if sp.key.is_empty() {
            return Err(Error::is_a_directory(path));
        }
        let hints = self.inner.hints.snapshot();
        let part = (hints.request_size.max(1) as u64).min(probe.max(1));
        let first_end = start.saturating_add(part).min(end.unwrap_or(u64::MAX));
        if first_end <= start {
            return Ok(ReadStart {
                head: Bytes::new(),
                rest: None,
            });
        }
        let st = self.state().await?;
        let name = format!("{}/{}", sp.bucket, sp.key);
        let version = sp.version_id.as_deref();
        let first_pin = match version {
            Some(v) => Pin::Version(v.to_owned()),
            None => Pin::None,
        };
        let first = get_range(
            &st,
            &sp.bucket,
            &sp.key,
            ByteRange::Bounded {
                start,
                end: first_end,
            },
            &first_pin,
            None,
            &name,
        )
        .await?;
        let data = first.body.data;
        let short = (data.len() as u64) < first_end - start;
        let total = match first.body.total {
            Some(t) if first.body.ranged => t,
            // The server ignored the range or sent no size: if it was all,
            // it was all; otherwise read the window the plain way (rare,
            // and not the S3 protocol).
            _ if short => {
                return Ok(ReadStart {
                    head: data,
                    rest: None,
                });
            }
            _ => {
                let window = match end {
                    Some(e) => ByteRange::Bounded { start, end: e },
                    None => ByteRange::From(start),
                };
                return Ok(ReadStart {
                    head: self.cat_file_impl(path, window).await?,
                    rest: None,
                });
            }
        };
        let want_end = end.unwrap_or(total).min(total);
        if start + data.len() as u64 >= want_end {
            return Ok(ReadStart {
                head: data,
                rest: None,
            });
        }
        let pin = match (version, &first.version_id, &first.etag) {
            (Some(v), _, _) => Pin::Version(v.to_owned()),
            (None, Some(v), _) if self.inner.opts.version_aware && v != "null" => {
                Pin::Version(v.clone())
            }
            (None, _, Some(e)) if self.inner.opts.local_expiry_check => Pin::Local(e.clone()),
            (None, _, Some(e)) => Pin::IfMatch(e.clone()),
            _ => Pin::None,
        };
        let mut info = FileInfo::file(name.clone(), total)
            .with_version(first.etag.clone().filter(|e| !e.is_empty()));
        info.set("ETag", first.etag.clone().unwrap_or_default());
        Ok(ReadStart {
            head: data,
            rest: Some(Arc::new(S3ReadHandle {
                inner: Arc::new(RangeReader {
                    st: st.clone(),
                    bucket: sp.bucket,
                    key: sp.key,
                    path: name,
                    info,
                    pin,
                    extra: None,
                    hints: HintsView::new(self.inner.hints.clone(), HintOverrides::default()),
                }),
                budget: st.budget.clone(),
            })),
        })
    }

    /// [`FileSystem::cat_spans`] without the `HEAD` that opening a handle
    /// costs: every span's ranged GET goes out at once, unpinned, and the
    /// responses' ETags are compared. If they differ (the object was
    /// overwritten while they were in flight) or a server cut a range short,
    /// the spans are read again through a pinned handle, so the result is
    /// always one version of the object. Saves a round trip per
    /// `cat_ranges` call (25% of a W6 random-read op at 20 ms RTT).
    ///
    /// [`FileSystem::cat_spans`]: fsfast_core::FileSystem::cat_spans
    pub(crate) async fn cat_spans_impl(
        &self,
        path: &str,
        spans: &[Range<u64>],
    ) -> Result<Vec<Bytes>> {
        let sp = split_path(path, self.inner.opts.version_aware);
        if sp.key.is_empty() || spans.iter().all(|r| r.end <= r.start) {
            // Nothing to fetch: let the handle report a missing object or
            // a directory, as `cat_ranges` always has.
            return fsfast_core::cat_spans_via_handle(self, path, spans).await;
        }
        let st = self.state().await?;
        let name = format!("{}/{}", sp.bucket, sp.key);
        let pin = match &sp.version_id {
            Some(v) => Pin::Version(v.clone()),
            None => Pin::None,
        };
        let conc = self.inner.hints.snapshot().max_concurrency.max(1);
        let (st2, sp2, name2, pin2) = (&st, &sp, &name, &pin);
        let jobs: Vec<(usize, u64, u64)> = spans
            .iter()
            .enumerate()
            .map(|(i, r)| (i, r.start, r.end))
            .collect();
        let fetched: Vec<(usize, Result<Option<Fetched>>)> =
            stream::iter(jobs.into_iter().map(|(i, start, end)| async move {
                if end <= start {
                    return (i, Ok(None));
                }
                let range = if end == u64::MAX {
                    ByteRange::From(start)
                } else {
                    ByteRange::Bounded { start, end }
                };
                let f = get_range(st2, &sp2.bucket, &sp2.key, range, pin2, None, name2).await;
                (i, f.map(Some))
            }))
            .buffer_unordered(conc)
            .collect()
            .await;
        let mut out = vec![Bytes::new(); spans.len()];
        let mut etag: Option<String> = None;
        let mut consistent = true;
        for (i, f) in fetched {
            let Some(f) = f? else { continue };
            if let Some(e) = f.etag.filter(|e| !e.is_empty()) {
                match &etag {
                    None => etag = Some(e),
                    Some(seen) if *seen != e => consistent = false,
                    Some(_) => {}
                }
            }
            let r = &spans[i];
            let got = f.body.data.len() as u64;
            let at_eof = f.body.total.is_some_and(|t| r.start + got >= t);
            if got < r.end.saturating_sub(r.start) && !at_eof {
                // A short answer that is not the end of the object.
                consistent = false;
            }
            out[i] = f.body.data;
        }
        if !consistent {
            tracing::debug!(path, "cat_spans: responses disagree, rereading pinned");
            return fsfast_core::cat_spans_via_handle(self, path, spans).await;
        }
        Ok(out)
    }

    /// `cat_ranges` with the plain coalescing rule over [`Self::cat_spans_impl`]
    /// (no `HEAD`; ranges past the end come back truncated or empty).
    pub(crate) async fn cat_ranges_impl(
        &self,
        path: &str,
        ranges: &[Range<u64>],
    ) -> Result<Vec<Bytes>> {
        let hints = self.inner.hints.snapshot();
        let groups = fsfast_core::plan_ranges(ranges, &fsfast_core::RangePolicy::plain(&hints));
        let spans: Vec<Range<u64>> = groups.iter().map(|g| g.range.clone()).collect();
        let data = self.cat_spans_impl(path, &spans).await?;
        let mut out = vec![Bytes::new(); ranges.len()];
        for (g, d) in groups.iter().zip(data) {
            for &i in &g.members {
                let r = &ranges[i];
                let s = ((r.start - g.range.start) as usize).min(d.len());
                let e = (r.end.saturating_sub(g.range.start)).min(d.len() as u64) as usize;
                if s < e {
                    out[i] = d.slice(s..e);
                }
            }
        }
        if groups.is_empty() {
            // Only empty ranges: still fail for a missing object.
            fsfast_core::cat_spans_via_handle(self, path, &[]).await?;
        }
        Ok(out)
    }

    pub(crate) async fn cat_file_impl(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        self.cat_file_with(path, range, None).await
    }

    /// `cat_file` with per-call parameters (SSE-C key, `RequestPayer`, ...)
    /// on every GET.
    pub(crate) async fn cat_file_with(
        &self,
        path: &str,
        range: ByteRange,
        extra: Option<&Params>,
    ) -> Result<Bytes> {
        let sp = split_path(path, self.inner.opts.version_aware);
        if sp.key.is_empty() {
            return Err(Error::is_a_directory(path));
        }
        if range.is_empty() {
            return Ok(Bytes::new());
        }
        let st = self.state().await?;
        let name = format!("{}/{}", sp.bucket, sp.key);
        let version = sp.version_id.as_deref();
        match range {
            ByteRange::Full => {
                self.fetch_window(&st, &sp.bucket, &sp.key, version, 0, None, extra, &name)
                    .await
            }
            ByteRange::From(s) => {
                self.fetch_window(&st, &sp.bucket, &sp.key, version, s, None, extra, &name)
                    .await
            }
            ByteRange::Bounded { start, end } => {
                self.fetch_window(
                    &st,
                    &sp.bucket,
                    &sp.key,
                    version,
                    start,
                    Some(end),
                    extra,
                    &name,
                )
                .await
            }
            ByteRange::Suffix(_) => {
                let pin = match version {
                    Some(v) => Pin::Version(v.to_owned()),
                    None => Pin::None,
                };
                Ok(
                    get_range(&st, &sp.bucket, &sp.key, range, &pin, extra, &name)
                        .await?
                        .body
                        .data,
                )
            }
        }
    }

    pub(crate) async fn get_file_impl(&self, remote: &str, local: &Path) -> Result<()> {
        if tokio::fs::metadata(local).await.is_ok_and(|m| m.is_dir()) {
            // s3fs: downloading onto an existing directory does nothing.
            return Ok(());
        }
        let sp = split_path(remote, self.inner.opts.version_aware);
        if sp.key.is_empty() {
            return Err(Error::is_a_directory(remote));
        }
        let st = self.state().await?;
        let name = format!("{}/{}", sp.bucket, sp.key);
        let hints = self.inner.hints.snapshot();
        let part = hints.request_size.max(1) as u64;
        let first_pin = match &sp.version_id {
            Some(v) => Pin::Version(v.clone()),
            None => Pin::None,
        };
        let first = get_range(
            &st,
            &sp.bucket,
            &sp.key,
            ByteRange::Bounded {
                start: 0,
                end: part,
            },
            &first_pin,
            None,
            &name,
        )
        .await?;
        // A server that ignores ranges sent the whole object, of which
        // only the first part was kept: fetch it whole.
        let first = if !first.body.ranged && first.body.data.len() as u64 >= part {
            get_range(
                &st,
                &sp.bucket,
                &sp.key,
                ByteRange::Full,
                &first_pin,
                None,
                &name,
            )
            .await?
        } else {
            first
        };
        let res = async {
            let total = match (first.body.ranged, first.body.total) {
                (true, Some(t)) => t,
                _ => first.body.data.len() as u64,
            };
            let file = Arc::new(tokio::fs::File::create(local).await?.into_std().await);
            let first_data = first.body.data.clone();
            {
                let f = file.clone();
                blocking(move || {
                    // Preallocate (sparse) like s3fs, then write the first
                    // part.
                    f.set_len(total)?;
                    write_all_at(&f, 0, &first_data)
                })
                .await?;
            }
            let done = first.body.data.len() as u64;
            if done < total {
                let pin = match (&sp.version_id, &first.etag) {
                    (Some(v), _) => Pin::Version(v.clone()),
                    (None, Some(e)) if self.inner.opts.local_expiry_check => Pin::Local(e.clone()),
                    (None, Some(e)) => Pin::IfMatch(e.clone()),
                    _ => Pin::None,
                };
                let reader = RangeReader {
                    st: st.clone(),
                    bucket: sp.bucket.clone(),
                    key: sp.key.clone(),
                    path: name.clone(),
                    info: FileInfo::file(name.clone(), total),
                    pin,
                    extra: None,
                    hints: HintsView::new(self.inner.hints.clone(), HintOverrides::default()),
                };
                let reader = &reader;
                // Parts are fetched concurrently and written at their offsets
                // as they arrive (positional writes on a blocking thread, the
                // network buffer moved, not copied): no part waits for a
                // slower one before it, and memory stays bounded by
                // concurrency x request_size.
                let futs: Vec<_> = fsfast_core::split_range(done..total, part)
                    .into_iter()
                    .map(|r| {
                        let f = file.clone();
                        let budget = &st.budget;
                        async move {
                            // Each in-flight part holds a request_size
                            // buffer until it is written: count it against
                            // the global budget like every other bulk read.
                            let len = (r.end - r.start) as usize;
                            let guard = budget.acquire(len).await;
                            let data = reader.read_at(r.start, len).await?;
                            blocking(move || write_all_at(&f, r.start, &data)).await?;
                            drop(guard);
                            Ok::<_, Error>(())
                        }
                    })
                    .collect();
                let mut s = stream::iter(futs).buffer_unordered(hints.max_concurrency.max(1));
                while let Some(r) = s.next().await {
                    r?;
                }
            }
            Ok::<_, Error>(())
        }
        .await;
        if res.is_err() {
            let _ = tokio::fs::remove_file(local).await;
        }
        res
    }
}

/// Run blocking file I/O on tokio's blocking pool.
async fn blocking<F>(f: F) -> Result<()>
where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::new(ErrorKind::Other, format!("file task failed: {e}")))?
        .map_err(Error::from)
}

/// Write all of `data` at `offset` (positional: concurrent writers of one
/// file do not interfere).
fn write_all_at(f: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        f.write_all_at(data, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < data.len() {
            let n = f.seek_write(&data[done..], offset + done as u64)?;
            if n == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            done += n;
        }
        Ok(())
    }
}
