//! Writing files (plan, 6.6).
//!
//! # When a write has succeeded
//!
//! A `STOR` or `APPE` is complete when this side has sent everything, has
//! closed the data connection without an error and the server has answered
//! with a 2yz after that. In stream mode the close is the only mark of the end
//! of the file (RFC 959, 3.2), so a broken connection and a complete file look
//! the same to the server; the handle therefore never reports success after a
//! failed or cancelled `write`.
//!
//! Nothing is sent twice. A transfer command is repeated only while no byte of
//! the file has left: before it, or when the server refused it in place of
//! the 1yz.

use std::path::PathBuf;

use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use fsfast_core::localio::{self, File, OpenOptions};
use fsfast_core::{Error, ErrorKind, FileSystem, Result, WriteHandle, WriteMode, path as paths};
use fsfast_engine::retry::retry;
use fsfast_engine::{BudgetGuard, MemoryBudget};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::control::{Data, end_data, receive, send_data};
use crate::error::{code, is_refusal, resolved, stated_kind};
use crate::fs::{FtpFileSystem, scratch_name};
use crate::known::Age;
use crate::pool::{Claim, Counted, Lease};
use crate::proto::Listing;

/// The most of a file that is kept in memory when it has to be kept.
const SPOOL_MEMORY: usize = 8 << 20;

/// The piece in which data is read from a spool file or a download.
const PIECE: usize = 256 << 10;

/// A connection with a transfer command accepted on it.
#[derive(Debug)]
struct Upload {
    lease: Lease,
    data: Data,
}

/// How a `STOR` or `APPE` ended.
enum Verdict {
    Stored,
    /// The file on the server is not what was to be written.
    Failed(Error),
    /// Everything was sent and the server's word on it is missing.
    Unknown(Error),
}

impl Upload {
    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        let pool = self.lease.pool.clone();
        let _changing = pool.known.changing();
        let limit = self.lease.control.timeout();
        send_data(&mut self.data, bytes, limit).await
    }

    /// Why sending failed: the server's reply says more than a broken pipe,
    /// if there is one.
    async fn why_broken(mut self, verb: &str, error: Error) -> Error {
        let pool = self.lease.pool.clone();
        let _changing = pool.known.changing();
        // A server that takes no data has nothing to say either.
        if error.kind() == ErrorKind::Timeout {
            return error;
        }
        let said = self.lease.control.finish(verb, self.data).await;
        self.lease.give_back();
        match said {
            Err(e) if code(&e).is_some() => e.with_retryable(false),
            _ => error.with_retryable(false),
        }
    }

    /// Mark the end of the file and get the server's verdict.
    async fn complete(mut self, verb: &str) -> Verdict {
        let pool = self.lease.pool.clone();
        let _changing = pool.known.changing();
        let limit = self.lease.control.timeout();
        // A reply before the end of the file was sent cannot be about all
        // of it.
        let early = self.lease.control.has_unasked();
        let sent = match early {
            true => Err(Error::connection(format!(
                "the server answered {verb} before the end of the data"
            ))),
            false => end_data(&mut self.data, &self.lease.pool.server, limit).await,
        };
        let said = self.lease.control.finish(verb, self.data).await;
        // Who answers early may answer again.
        if !early {
            self.lease.give_back();
        }
        match (said, sent) {
            (Ok(_), Ok(())) => Verdict::Stored,
            (Ok(_), Err(e)) => Verdict::Failed(e.with_retryable(false)),
            (Err(e), _) if code(&e).is_some_and(|code| code >= 400) => {
                Verdict::Failed(e.with_retryable(false))
            }
            (Err(_), Err(e)) => Verdict::Failed(e.with_retryable(false)),
            (Err(e), Ok(())) => Verdict::Unknown(e),
        }
    }

    /// Read the reply that closing the data connection brings, and drop it.
    async fn close_unwanted(mut self) {
        let pool = self.lease.pool.clone();
        let _changing = pool.known.changing();
        let _ = self.lease.control.finish("STOR", self.data).await;
        self.lease.give_back();
    }
}

/// Data kept until it can be sent.
#[derive(Debug, Default)]
enum Spool {
    #[default]
    Empty,
    Memory(BytesMut, BudgetGuard),
    File(SpoolFile),
}

/// A file in the system's temporary directory, removed with this value.
#[derive(Debug)]
struct SpoolFile {
    /// `None` while the file is removed.
    file: Option<File>,
    path: PathBuf,
}

impl SpoolFile {
    async fn create() -> Result<SpoolFile> {
        let tag = fsfast_core::entropy::u64_in(0..=u64::MAX);
        let name = format!("fsfast-ftp-spool-{}-{tag:016x}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let mut options = OpenOptions::new();
        // The directory is shared: nobody else may read it or have put
        // something there under the name.
        options.write(true).create_new(true).mode(0o600);
        let file = options.open(&path).await.map_err(spool_error)?;
        Ok(SpoolFile {
            file: Some(file),
            path,
        })
    }

    async fn append(&mut self, data: &[u8]) -> Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Err(Error::new(ErrorKind::Other, "the spool file is closed"));
        };
        file.write_all(data).await.map_err(spool_error)
    }
}

impl Drop for SpoolFile {
    fn drop(&mut self) {
        // Windows does not remove an open file.
        self.file = None;
        let _ = localio::sync::remove_file(&self.path);
    }
}

fn spool_error(e: std::io::Error) -> Error {
    Error::new(ErrorKind::Io, format!("keeping data to be written: {e}")).with_source(e)
}

impl Spool {
    async fn push(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Spool::Empty => {
                let room = (data.len() <= SPOOL_MEMORY)
                    .then(|| MemoryBudget::global().try_acquire(SPOOL_MEMORY))
                    .flatten();
                match room {
                    Some(room) => *self = Spool::Memory(BytesMut::from(data), room),
                    None => {
                        let mut file = SpoolFile::create().await?;
                        file.append(data).await?;
                        *self = Spool::File(file);
                    }
                }
            }
            Spool::Memory(kept, _) if kept.len() + data.len() <= SPOOL_MEMORY => {
                kept.extend_from_slice(data);
            }
            Spool::Memory(kept, _) => {
                let mut file = SpoolFile::create().await?;
                file.append(kept).await?;
                file.append(data).await?;
                *self = Spool::File(file);
            }
            Spool::File(file) => file.append(data).await?,
        }
        Ok(())
    }

    /// Give all that was pushed to `upload`, in order.
    async fn send(self, upload: &mut Upload) -> Result<()> {
        match self {
            Spool::Empty => Ok(()),
            Spool::Memory(kept, _room) => upload.send(&kept).await,
            Spool::File(mut spool) => {
                let mut file = spool.open_for_reading().await?;
                let mut piece = vec![0; PIECE];
                loop {
                    let n = file.read(&mut piece).await.map_err(spool_error)?;
                    if n == 0 {
                        return Ok(());
                    }
                    upload.send(piece.get(..n).unwrap_or_default()).await?;
                }
            }
        }
    }
}

impl SpoolFile {
    async fn open_for_reading(&mut self) -> Result<File> {
        if let Some(mut file) = self.file.take() {
            file.flush().await.map_err(spool_error)?;
        }
        localio::open(&self.path).await.map_err(spool_error)
    }
}

#[derive(Debug)]
enum State {
    /// A `STOR` is under way.
    Streaming(Box<Upload>, Counted),
    /// An append, which is sent at `close`.
    Appending(Spool),
    Done,
    /// A write failed or was cancelled.
    Broken,
    Aborted,
}

/// A file open for writing.
#[derive(Debug)]
pub(crate) struct Writer {
    fs: FtpFileSystem,
    path: String,
    /// What `STOR` writes to: `path`, or a name beside it that is renamed.
    stored: String,
    mode: WriteMode,
    state: State,
    written: u64,
    /// `stored` holds a part of this write, or may, and is to be deleted if
    /// the write does not succeed.
    leftover: bool,
    claim: Option<Claim>,
}

impl Writer {
    fn failed_before(&self) -> Error {
        let what = match self.state {
            State::Done => "the file is closed",
            State::Aborted => "the write was aborted",
            _ => "an earlier write to the file failed; it is not complete",
        };
        Error::new(ErrorKind::Io, what).with_path(&self.path)
    }

    fn is_beside(&self) -> bool {
        self.stored != self.path
    }

    /// Get the verdict on an upload and, for a file stored beside, put it in
    /// place.
    async fn end(&mut self, upload: Upload, verb: &str) -> Result<()> {
        // From here on the file may be complete, so only a plain failure
        // makes it something to delete.
        let beside = self.is_beside();
        self.leftover = beside;
        // Only for a name that had nothing before does its size say
        // anything about this write.
        let new_name = beside || self.mode == WriteMode::CreateNew;
        match upload.complete(verb).await {
            Verdict::Stored => {}
            Verdict::Failed(e) => {
                self.leftover = verb == "STOR";
                return Err(self.fs.why_not_stored(&self.path, e).await);
            }
            Verdict::Unknown(e) => {
                let size = match new_name && verb == "STOR" {
                    true => self.fs.exact_size(&self.stored).await,
                    false => Ok(None),
                };
                if !matches!(size, Ok(Some(size)) if size == self.written) {
                    let message = format!(
                        "whether the server has the file is unknown: {}",
                        e.message()
                    );
                    return Err(Error::new(e.kind(), message)
                        .with_retryable(false)
                        .with_path(&self.path));
                }
            }
        }
        if beside {
            self.publish().await?;
        }
        self.leftover = false;
        Ok(())
    }

    /// Rename what was stored beside the file to its name.
    async fn publish(&self) -> Result<()> {
        if self.mode != WriteMode::CreateNew {
            return self.fs.mv_file(&self.stored, &self.path).await;
        }
        self.fs.ensure_absent(&self.path).await?;
        match self.fs.rename(&self.stored, &self.path).await? {
            Ok(()) => Ok(()),
            Err(e) => match self.fs.find_out(&self.path).await {
                Ok(Some(_)) => Err(Error::already_exists(&self.path)),
                _ => Err(e.with_path(&self.path)),
            },
        }
    }

    async fn append(&mut self, spool: Spool) -> Result<()> {
        let opened = self.fs.open_transfer("APPE", &self.path, None).await;
        let mut upload = match opened {
            Ok(upload) => upload,
            Err(e) => return Err(self.fs.why_not_stored(&self.path, e).await),
        };
        if let Err(e) = spool.send(&mut upload).await {
            let e = upload.why_broken("APPE", e).await;
            return Err(e.with_path(&self.path));
        }
        self.end(upload, "APPE").await
    }

    async fn delete_leftover(&mut self) -> Result<()> {
        if self.leftover {
            match self.fs.change("DELE", &self.stored).await {
                Ok(()) => {}
                // Refused because it is not there.
                Err(e)
                    if is_refusal(&e)
                        && matches!(self.fs.find_out(&self.stored).await, Ok(None)) => {}
                Err(e) => return Err(e),
            }
            self.leftover = false;
        }
        Ok(())
    }
}

#[async_trait]
impl WriteHandle for Writer {
    async fn write(&mut self, data: Bytes) -> Result<()> {
        // `Broken` until the data is known to be taken, so that a cancelled
        // write cannot be followed by a successful close.
        match std::mem::replace(&mut self.state, State::Broken) {
            State::Streaming(mut upload, held) => {
                if let Err(e) = upload.send(&data).await {
                    let e = upload.why_broken("STOR", e).await;
                    return Err(e.with_path(&self.path));
                }
                self.state = State::Streaming(upload, held);
            }
            State::Appending(mut spool) => {
                spool.push(&data).await?;
                self.state = State::Appending(spool);
            }
            other => {
                self.state = other;
                return Err(self.failed_before());
            }
        }
        self.written += data.len() as u64;
        Ok(())
    }

    async fn close(&mut self) -> Result<()> {
        let ended = match std::mem::replace(&mut self.state, State::Broken) {
            State::Streaming(upload, _held) => self.end(*upload, "STOR").await,
            State::Appending(spool) => self.append(spool).await,
            State::Done => Ok(()),
            other => {
                self.state = other;
                return Err(self.failed_before());
            }
        };
        match &ended {
            Ok(()) => {
                self.state = State::Done;
                self.claim = None;
            }
            // The name beside the file is of no use to anyone.
            Err(_) if self.is_beside() => {
                if let Err(e) = self.delete_leftover().await {
                    tracing::warn!(path = self.stored, error = %e, "could not delete a partial file");
                }
            }
            Err(_) => {}
        }
        ended
    }

    async fn abort(&mut self) -> Result<()> {
        match std::mem::replace(&mut self.state, State::Aborted) {
            State::Streaming(upload, _held) => upload.close_unwanted().await,
            State::Done => {
                self.state = State::Done;
                return Ok(());
            }
            _ => {}
        }
        self.claim = None;
        self.delete_leftover().await
    }

    fn bytes_written(&self) -> u64 {
        self.written
    }
}

/// Only a name beside the file is deleted here: by the time a background task
/// runs, the file's own name may hold what a later write put there.
impl Drop for Writer {
    fn drop(&mut self) {
        if !(self.leftover && self.is_beside()) {
            return;
        }
        // The data connection goes first, so that its control connection
        // does not wait for it.
        self.state = State::Aborted;
        let Some(runtime) = self.fs.pool.runtime.get().cloned() else {
            return;
        };
        let (fs, stored) = (self.fs.clone(), std::mem::take(&mut self.stored));
        runtime.spawn(async move {
            if let Err(e) = fs.change("DELE", &stored).await {
                tracing::warn!(path = stored, error = %e, "could not delete a partial file");
            }
        });
    }
}

impl FtpFileSystem {
    /// Open a data connection and have `verb` accepted on it. Repeated while
    /// that is safe: nothing has been sent or received yet.
    async fn open_transfer(&self, verb: &str, path: &str, first: Option<Lease>) -> Result<Upload> {
        let argument = self.encoding.encode(path)?;
        let argument = &argument;
        let _changing = (verb != "RETR").then(|| self.pool.known.changing());
        let mut first = first;
        retry(&self.retry, || {
            let first = first.take();
            async move {
                let mut lease = match first {
                    Some(lease) => lease,
                    None => self.pool.get().await?,
                };
                let server = &self.pool.server;
                match lease
                    .control
                    .transfer(server, verb, Some(argument), 0)
                    .await
                {
                    Ok(data) => Ok(Upload { lease, data }),
                    Err(e) => {
                        lease.give_back();
                        // A local error of the server: not worth repeating
                        // for a write (plan, 6.8).
                        match code(&e) == Some(451) && verb != "RETR" {
                            true => Err(e.with_retryable(false)),
                            false => Err(e),
                        }
                    }
                }
            }
        })
        .await
    }

    /// Start a writer. An error is what the server said; explaining it needs
    /// a connection ([`FtpFileSystem::why_not_stored`]).
    async fn start_writer(
        &self,
        path: String,
        mode: WriteMode,
        claim: Option<Claim>,
        first: Option<Lease>,
    ) -> Result<Writer> {
        let stored = match self.atomic_writes && mode != WriteMode::Append {
            true => scratch_name(&path),
            false => path.clone(),
        };
        let (state, leftover) = match mode {
            WriteMode::Append => (State::Appending(Spool::Empty), false),
            _ => {
                let upload = self.open_transfer("STOR", &stored, first).await?;
                (
                    State::Streaming(Box::new(upload), self.pool.count_writer()),
                    true,
                )
            }
        };
        Ok(Writer {
            fs: self.clone(),
            path,
            stored,
            mode,
            state,
            written: 0,
            leftover,
            claim,
        })
    }

    pub(crate) async fn writer(&self, path: String, mode: WriteMode) -> Result<Writer> {
        if path == "/" {
            return Err(Error::is_a_directory(path));
        }
        let mut claim = None;
        if mode == WriteMode::CreateNew {
            claim = Some(
                self.pool
                    .claim(&path)
                    .ok_or_else(|| Error::already_exists(&path))?,
            );
            self.ensure_absent(&path).await?;
        }
        match self.start_writer(path.clone(), mode, claim, None).await {
            Ok(writer) => Ok(writer),
            Err(e) => Err(self.why_not_stored(&path, e).await),
        }
    }

    /// Fail unless nothing is at `path`, as far as the server can tell.
    async fn ensure_absent(&self, path: &str) -> Result<()> {
        if self.find_out(path).await?.is_some() {
            return Err(Error::already_exists(path));
        }
        // `LIST` leaves names out, and a directory that cannot be read
        // looks empty.
        let lease = self.pool.get().await?;
        let listed = *lease.control.listing() == Listing::List || self.pool.server.mlsd_given_up();
        lease.give_back();
        if listed && self.exact_size(path).await?.is_some() {
            return Err(Error::already_exists(path));
        }
        Ok(())
    }

    async fn why_not_stored(&self, path: &str, error: Error) -> Error {
        if !is_refusal(&error) {
            return error.with_path(path);
        }
        if let Some(kind) = stated_kind(&error) {
            return resolved(error, kind, path);
        }
        let kind = match self.find_out(path).await {
            Ok(Some(info)) if info.is_dir() => ErrorKind::IsADirectory,
            Ok(Some(_)) => ErrorKind::PermissionDenied,
            Ok(None) => match self.find_out(&paths::parent(path)).await {
                Ok(None) => ErrorKind::NotFound,
                Ok(Some(parent)) if !parent.is_dir() => ErrorKind::NotADirectory,
                Ok(Some(_)) => ErrorKind::PermissionDenied,
                Err(_) => return error.with_path(path),
            },
            Err(_) => return error.with_path(path),
        };
        resolved(error, kind, path)
    }

    /// Copy through this client: one download feeds one upload where two
    /// connections are to be had, else the file is kept here in between.
    pub(crate) async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        if src == dst {
            // Storing would truncate what is to be read.
            return match self.look_up(src, Age::now()).await? {
                info if info.is_dir() => Err(Error::is_a_directory(src)),
                _ => Ok(()),
            };
        }
        let mut source = match self.open_transfer("RETR", src, None).await {
            Ok(source) => source,
            Err(e) => return Err(self.why_not_a_file(src, e).await.with_path(src)),
        };
        let claimless =
            |first| self.start_writer(dst.to_owned(), WriteMode::Overwrite, None, first);
        let Some(second) = self.pool.try_get().await else {
            let mut spool = Spool::Empty;
            let mut piece = BytesMut::with_capacity(PIECE);
            let mut written = 0;
            while read_piece(&mut source, &mut piece).await? > 0 {
                written += piece.len() as u64;
                spool.push(&piece).await?;
                piece.clear();
            }
            finish_download(source)
                .await
                .map_err(|e| e.with_path(src))?;
            let mut writer = match claimless(None).await {
                Ok(writer) => writer,
                Err(e) => return Err(self.why_not_stored(dst, e).await),
            };
            let State::Streaming(upload, _) = &mut writer.state else {
                return Err(writer.failed_before());
            };
            if let Err(e) = spool.send(upload).await {
                drop(writer.abort().await);
                return Err(e.with_path(dst));
            }
            writer.written = written;
            return writer.close().await;
        };
        let mut writer = match claimless(Some(second)).await {
            Ok(writer) => writer,
            Err(e) => {
                // Its connection is needed to find out what is wrong.
                source.close_download().await;
                return Err(self.why_not_stored(dst, e).await);
            }
        };
        let copied = async {
            let mut piece = BytesMut::with_capacity(PIECE);
            while read_piece(&mut source, &mut piece).await? > 0 {
                writer.write(piece.split().freeze()).await?;
                piece.reserve(PIECE);
            }
            // Only this reply says that the data did not end half way.
            finish_download(source).await.map_err(|e| e.with_path(src))
        }
        .await;
        match copied {
            Ok(()) => writer.close().await,
            Err(e) => {
                if let Err(abort) = writer.abort().await {
                    tracing::warn!(path = dst, error = %abort, "could not delete a partial copy");
                }
                Err(e)
            }
        }
    }
}

async fn read_piece(source: &mut Upload, piece: &mut BytesMut) -> Result<usize> {
    let limit = source.lease.control.timeout();
    let room = PIECE - piece.len();
    receive("a file", &mut source.data, &mut piece.limit(room), limit).await
}

async fn finish_download(mut source: Upload) -> Result<()> {
    let verdict = source.lease.control.finish("RETR", source.data).await;
    source.lease.give_back();
    verdict.map(drop)
}

impl Upload {
    /// End a download that is not wanted after all.
    async fn close_download(mut self) {
        if self.lease.control.abort(self.data).await.is_ok() {
            self.lease.give_back();
        }
    }
}
