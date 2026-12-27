//! [`FtpFileSystem`].

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use fsfast_core::fs::find_bfs;
use fsfast_core::{
    ByteRange, Capabilities, Error, ErrorKind, FileInfo, FileSystem, FindOptions, ListPage,
    Options, ReadHandle, ReadOptions, Result, WriteHandle, WriteOptions, path as paths,
};
use fsfast_engine::download::LocalDownload;
use fsfast_engine::retry::{RetryPolicy, retry};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use tokio::io::AsyncWriteExt;

use crate::control::{Data, receive};
use crate::error::{code, is_refusal, reply_error, resolved, stated_kind};
use crate::info::from_facts;
use crate::known::Age;
use crate::listing::{End, Lister, Step, is_missing_command, is_pattern};
use crate::options::FtpConfig;
use crate::pool::{Lease, Pool};
use crate::proto::{Encoding, Listing, MlsxEntry, Reply};
use crate::read::Reader;

/// An FTP server as a filesystem. Paths are absolute, `/` is the root the
/// server shows.
///
/// Clones share the connections. An open write handle holds one of them until
/// it is closed or aborted, so `n` files open for writing need `connections`
/// of at least `n`.
///
/// # What writing cannot promise
///
/// FTP has no create-if-absent: `xb` looks first and then stores, and a file
/// that another client creates in between is replaced (with `atomic_writes`
/// the look is repeated just before the rename). Appended data is kept here
/// until `close` and sent as one `APPE`; if that breaks off, part of it is in
/// the file. When the server's verdict on a file is lost, `close` fails
/// although the file may be complete. A write handle that is dropped without
/// `close` or `abort` leaves what was sent under the name it wrote to, which
/// is another than the file's with `atomic_writes`.
///
/// FTP has no version of a file, so a file that is replaced while it is read
/// can give bytes of both versions.
#[derive(Debug, Clone)]
pub struct FtpFileSystem {
    pub(crate) pool: Arc<Pool>,
    pub(crate) encoding: Encoding,
    pub(crate) retry: RetryPolicy,
    pub(crate) atomic_writes: bool,
}

impl FtpFileSystem {
    /// Read the options ([`FtpConfig`]). Nothing is sent before the first
    /// operation.
    pub fn from_options(options: Options) -> Result<FtpFileSystem> {
        Ok(FtpFileSystem::new(FtpConfig::from_options(options)?))
    }

    /// Open a connection and log in, or find one open. The reference connects
    /// when it is constructed, so that a wrong password shows there.
    pub async fn connect(&self) -> Result<()> {
        self.pool.get().await?.give_back();
        Ok(())
    }

    /// A filesystem with typed options.
    pub fn new(config: FtpConfig) -> FtpFileSystem {
        FtpFileSystem {
            encoding: config.encoding,
            atomic_writes: config.atomic_writes,
            pool: Pool::new(config),
            retry: RetryPolicy::default(),
        }
    }

    /// Send a command that changes something and expect `class`. A refusal
    /// is an error with the reply's code.
    ///
    /// A 4yz means that nothing was done, so the command is sent again. A
    /// lost reply is not followed by a second attempt: the first may have
    /// been carried out, and the second would then report a wrong error.
    pub(crate) async fn change(&self, verb: &str, path: &str) -> Result<()> {
        let argument = self.encoding.encode(path)?;
        let _changing = self.pool.known.changing();
        retry(&self.retry, || async {
            let mut lease = self.pool.get().await?;
            let sent = lease.control.command(verb, Some(&argument)).await;
            lease.give_back();
            let reply = sent.map_err(|e| e.with_retryable(false))?;
            match reply.class() {
                2 => Ok(()),
                _ => Err(refusal(verb, &reply)),
            }
        })
        .await
        .map_err(|e| e.with_path(path))
    }

    /// What is at `path` now, if anything.
    pub(crate) async fn find_out(&self, path: &str) -> Result<Option<FileInfo>> {
        match self.look_up(path, Age::now()).await {
            Ok(info) => Ok(Some(info)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// [`FileSystem::info`] of a path in its normal form.
    pub(crate) async fn look_up(&self, path: &str, age: Age) -> Result<FileInfo> {
        if path == "/" {
            return Ok(FileInfo::directory(path));
        }
        // Without a connection: this is what the kept listings are for.
        if let Some(Some(info)) = self.pool.known.look(&paths::parent(path), path, age) {
            return Ok(info);
        }
        retry(&self.retry, || self.info_once(path, age))
            .await
            .map_err(|e| e.with_path(path))
    }

    /// `info` on a server that only has `LIST`: the entry in the listing of
    /// the parent, as in the reference. `LIST` of the path itself would not
    /// tell a file from a directory.
    ///
    /// With `age` the listing is read to its end and kept, or a kept one is
    /// used; without, it is read up to the entry.
    async fn info_from_parent(&self, path: &str, age: Option<Age>) -> Result<FileInfo> {
        let parent = paths::parent(path);
        let known = &self.pool.known;
        let mut keeping = None;
        if let Some(age) = age.filter(|_| known.is_on()) {
            let turn = known.turn(&parent, self.pool.config.timeout).await;
            match known.look(&parent, path, age) {
                Some(Some(info)) => return Ok(info),
                Some(None) => {
                    drop(turn);
                    return self.info_if_hidden(path, End::Nothing(None)).await;
                }
                None => keeping = Some(known.keep(turn)),
            }
        }
        let mut found = None;
        let mut lister = match self.start(&parent).await? {
            Ok(lister) => Some(lister),
            Err(end) => return self.info_if_hidden(path, end).await,
        };
        while let Some(current) = lister.take() {
            let (step, rest) = match (current.step().await, found.take()) {
                (Ok(step), before) => {
                    found = before;
                    step
                }
                // The rest was only to be kept.
                (Err(_), Some(info)) => return Ok(info),
                (Err(e), None) => return Err(e),
            };
            let (page, end) = match step {
                Step::More(page) | Step::End(End::Directory(page)) => (page, None),
                // `LIST` of a file names the file itself, which would then
                // be found inside of itself.
                Step::End(End::Single(_))
                    if paths::basename(&parent) == paths::basename(path)
                        && !self.can_enter(&parent).await? =>
                {
                    return Err(Error::not_found(path));
                }
                // This may be the parent, a file, and is not kept.
                Step::End(End::Single(info)) => {
                    keeping = None;
                    (vec![info], None)
                }
                Step::End(end) => {
                    keeping = None;
                    (Vec::new(), Some(end))
                }
            };
            if found.is_none() {
                found = page.iter().find(|info| info.name == path).cloned();
            }
            keeping = keeping.and_then(|keeping| keeping.add(page));
            if rest.is_none()
                && let Some(keeping) = keeping.take()
            {
                keeping.done(parent.clone());
            }
            if keeping.is_none()
                && let Some(info) = found.take()
            {
                // The rest of the listing is of no use; its connection ends
                // with it unless it was the last page.
                return Ok(info);
            }
            if let Some(end) = end {
                return self.info_if_hidden(path, end).await;
            }
            lister = rest;
        }
        self.info_if_hidden(path, End::Nothing(None)).await
    }

    /// `path` is not in the listing of its parent. `LIST` leaves out names
    /// that start with a dot, so those are asked for by name.
    async fn info_if_hidden(&self, path: &str, end: End) -> Result<FileInfo> {
        if let End::Nothing(Some(e)) = end {
            match stated_kind(&e) {
                Some(ErrorKind::PermissionDenied) => {
                    return Err(resolved(e, ErrorKind::PermissionDenied, path));
                }
                // Busy: that says nothing about the path.
                None if code(&e) == Some(450) => return Err(e.with_path(path)),
                _ => {}
            }
        }
        if !paths::basename(path).starts_with('.') {
            return Err(Error::not_found(path));
        }
        let argument = self.encoding.encode(path)?;
        let mut lease = self.pool.get().await?;
        let size = lease.control.size(&self.pool.server, &argument).await;
        lease.give_back();
        if let Some(size) = size? {
            return Ok(FileInfo::file(path, size));
        }
        match self.can_enter(path).await? {
            true => Ok(FileInfo::directory(path)),
            false => Err(Error::not_found(path)),
        }
    }

    async fn info_once(&self, path: &str, age: Age) -> Result<FileInfo> {
        let mut lease = self.pool.get().await?;
        if *lease.control.listing() != Listing::List && !self.pool.server.mlsd_given_up() {
            let argument = self.encoding.encode(path)?;
            let reply = lease.control.command("MLST", Some(&argument)).await?;
            if reply.class() == 2 {
                lease.give_back();
                // Entry lines start with a space. Of several entries for
                // one path the first counts.
                let mut lines = reply.inner_lines().iter();
                let line = lines.find_map(|line| line.strip_prefix(b" "));
                let entry = line.map(MlsxEntry::parse).transpose()?;
                let last = |path: &[u8]| path.rsplit(|&b| b == b'/').next().map(<[u8]>::to_vec);
                return match entry {
                    // Of a pattern the answer may be about another file, or
                    // a "250" with an error inside.
                    entry
                        if is_pattern(path)
                            && entry.as_ref().and_then(|e| last(e.name)) != last(&argument) =>
                    {
                        self.info_from_parent(path, None).await
                    }
                    Some(entry) => Ok(from_facts(path.to_owned(), &entry)),
                    None => Err(Error::protocol(format!(
                        "MLST was answered without an entry: {reply}"
                    ))
                    .with_path(path)),
                };
            }
            let error = refusal("MLST", &reply);
            let missing = is_missing_command(&mut lease.control, &error).await?;
            if !missing {
                lease.give_back();
                return Err(match stated_kind(&error) {
                    Some(kind) => resolved(error, kind, path),
                    // RFC 3659, 7.2.1 has the same 550 for a missing name
                    // and for one that may not be seen.
                    None if code(&error) == Some(550) => resolved(error, ErrorKind::NotFound, path),
                    None => error.with_path(path),
                });
            }
            self.pool.server.give_up_mlsd();
        }
        lease.give_back();
        self.info_from_parent(path, Some(age)).await
    }

    async fn start(&self, path: &str) -> Result<std::result::Result<Lister, End>> {
        Lister::start(self.pool.get().await?, path, self.encoding).await
    }

    /// The next page of a listing and what is left of it. `lister` is `None`
    /// at the start.
    async fn next_page(
        &self,
        path: &str,
        lister: Option<Lister>,
    ) -> Result<(ListPage, Option<Lister>)> {
        let lister = match lister {
            Some(lister) => Ok(lister),
            None => self.start(path).await?,
        };
        let end = match lister {
            Ok(lister) => match lister.step().await? {
                (Step::More(page), rest) => return Ok((page, rest)),
                (Step::End(end), _) => end,
            },
            Err(end) => end,
        };
        let page = match end {
            End::Directory(page) => page,
            End::Single(entry) => self.resolve_single(path, entry).await?,
            End::Nothing(error) => self.resolve_nothing(path, error).await?,
        };
        Ok((page, None))
    }

    /// `LIST` gave one line that is not a directory. If it has the name of
    /// `path` itself, `path` is probably that file.
    async fn resolve_single(&self, path: &str, entry: FileInfo) -> Result<ListPage> {
        if paths::basename(&entry.name) == paths::basename(path) && !self.can_enter(path).await? {
            let mut file = entry;
            file.name = path.to_owned();
            return Ok(vec![file]);
        }
        Ok(vec![entry])
    }

    /// An empty listing: some servers send one for a file or a missing path
    /// (vsftpd does both).
    async fn resolve_nothing(&self, path: &str, error: Option<Error>) -> Result<ListPage> {
        if let Some(e) = &error
            && stated_kind(e) == Some(ErrorKind::NotFound)
        {
            return Err(Error::not_found(path));
        }
        let info = if path == "/" {
            FileInfo::directory(path)
        } else {
            self.info_once(path, Age::now()).await?
        };
        match error {
            _ if !info.is_dir() => Ok(vec![info]),
            None => Ok(Vec::new()),
            // It is there, it is a directory, and it was refused.
            Some(e) if is_refusal(&e) => {
                let kind = stated_kind(&e).unwrap_or(ErrorKind::PermissionDenied);
                Err(resolved(e, kind, path))
            }
            Some(e) => Err(e),
        }
    }

    /// Whether `path` is a directory, asked with `CWD`.
    async fn can_enter(&self, path: &str) -> Result<bool> {
        let argument = self.encoding.encode(path)?;
        let mut lease = self.pool.get().await?;
        let reply = lease.control.command("CWD", Some(&argument)).await?;
        lease.give_back();
        match reply.class() {
            2 => Ok(true),
            5 => Ok(false),
            _ => Err(reply_error("CWD", &reply)),
        }
    }

    async fn open(&self, path: &str) -> Result<Reader> {
        // A kept entry will do where `SIZE` says that the file is there and
        // how long it is now.
        let kept = self
            .pool
            .known
            .look(&paths::parent(path), path, Age::kept());
        if let Some(Some(mut info)) = kept
            && !info.is_dir()
            && let Some(size) = self.exact_size(path).await?
        {
            info.size = size;
            return self.reader(path, info);
        }
        let mut info = self.look_up(path, Age::now()).await?;
        if info.is_dir() {
            return Err(Error::is_a_directory(path));
        }
        info.size = match self.exact_size(path).await? {
            Some(size) => size,
            None => {
                self.check_listed_size(path, info.size).await?;
                info.size
            }
        };
        self.reader(path, info)
    }

    fn reader(&self, path: &str, info: FileInfo) -> Result<Reader> {
        let argument = self.encoding.encode(path)?;
        Ok(Reader::new(self.clone(), path, argument, info))
    }

    /// [`FtpFileSystem::open`] for a caller that does not look at the `info`
    /// of the handle, without the command for it.
    async fn open_for_reads(&self, path: &str) -> Result<Reader> {
        match self.exact_size(path).await? {
            Some(size) => self.reader(path, FileInfo::file(path, size)),
            None => self.open(path).await,
        }
    }

    pub(crate) async fn exact_size(&self, path: &str) -> Result<Option<u64>> {
        let argument = self.encoding.encode(path)?;
        retry(&self.retry, || async {
            let mut lease = self.pool.get().await?;
            let size = lease.control.size(&self.pool.server, &argument).await;
            lease.give_back();
            size
        })
        .await
        .map_err(|e| e.with_path(path))
    }

    /// The size in a listing "may not be precise" (RFC 3659, 7.5.7), and
    /// this server has no better one. Make sure that the file does not go on
    /// after it, or its rest would be missing without a word. If it ends
    /// before, the read that finds out fails.
    async fn check_listed_size(&self, path: &str, size: u64) -> Result<()> {
        let argument = self.encoding.encode(path)?;
        let more = retry(&self.retry, || async {
            let server = &self.pool.server;
            if size > 0 && !server.can_restart() {
                return Ok(None);
            }
            let mut lease = self.pool.get().await?;
            let more = lease.control.has_bytes_at(server, &argument, size).await;
            lease.give_back();
            more
        })
        .await
        .map_err(|e| e.with_path(path))?;
        if more == Some(true) {
            return Err(Error::new(
                ErrorKind::PreconditionFailed,
                format!(
                    "the server lists this file with {size} bytes and has more of it; \
                     only reading it whole is possible"
                ),
            )
            .with_path(path));
        }
        Ok(())
    }

    async fn read_whole(&self, path: &str) -> Result<Bytes> {
        let mut download = self.download(path).await?;
        let mut content = BytesMut::with_capacity(64 << 10);
        while download.receive(&mut content).await? > 0 {
            if content.len() == content.capacity() {
                // Double it: growing by a little each time copies a lot.
                content.reserve(content.len());
            }
        }
        let complete = download.end(self, path, content.len() as u64).await;
        complete.map(|()| content.freeze())
    }

    /// Start one `RETR` of the whole of `path`. Its end is the server's to
    /// mark, so the size is not asked for.
    async fn download(&self, path: &str) -> Result<Download> {
        let argument = self.encoding.encode(path)?;
        let mut lease = self.pool.get().await?;
        let started = lease
            .control
            .transfer(&self.pool.server, "RETR", Some(&argument), 0)
            .await;
        match started {
            Ok(data) => Ok(Download { lease, data }),
            Err(e) => {
                lease.give_back();
                Err(e)
            }
        }
    }

    /// [`FileSystem::get_file`] into `local`, which is created once the
    /// server has begun to send, over `download`. A download that breaks off
    /// goes on from where it got to, through a [`Reader`].
    async fn save(&self, path: &str, local: &Path) -> Result<()> {
        let mut failures = 0;
        let mut created = None;
        let (mut file, got, error) = loop {
            let started = retry(&self.retry, || self.download(path)).await;
            let mut download = match started {
                Ok(download) => download,
                Err(e) => return Err(self.why_not_a_file(path, e).await),
            };
            let mut file = match created.take() {
                Some(file) => file,
                None => LocalFile::create(local).await?,
            };
            let mut got = 0;
            let mut piece = BytesMut::with_capacity(PIECE);
            let ended = loop {
                match download.receive(&mut piece).await {
                    Ok(0) => {
                        file.write_all(&piece).await?;
                        got += piece.len() as u64;
                        break download.end(self, path, got).await;
                    }
                    Ok(_) if piece.len() == piece.capacity() => {
                        file.write_all(&piece).await?;
                        got += piece.len() as u64;
                        piece.clear();
                    }
                    Ok(_) => {}
                    Err(e) => {
                        file.write_all(&piece).await?;
                        got += piece.len() as u64;
                        break Err(e);
                    }
                }
            };
            let Err(error) = ended else {
                return file.commit().await;
            };
            failures += 1;
            if !error.is_retryable() || failures >= self.retry.max_attempts {
                return Err(error);
            }
            if got > 0 {
                break (file, got, error);
            }
            // Nothing was written yet.
            created = Some(file);
            tokio::time::sleep(self.retry.delay_for(failures - 1)).await;
        };
        // What is here is kept, and the rest is read by range.
        tracing::debug!(path, %error, got, "going on with a download");
        let Some(size) = self.exact_size(path).await? else {
            return Err(error);
        };
        if size < got {
            return Err(Error::new(
                ErrorKind::PreconditionFailed,
                format!("the file has {size} bytes now, fewer than were received"),
            ));
        }
        let reader = self.reader(path, FileInfo::file(path, size))?;
        let mut at = got;
        while at < size {
            let part = reader.read_at(at, PIECE).await?;
            if part.is_empty() {
                break;
            }
            at += part.len() as u64;
            file.write_all(&part).await?;
        }
        reader.close().await?;
        file.commit().await
    }

    /// Why a command for a file (`RETR`, `DELE`) on `path` was refused with
    /// `error`.
    pub(crate) async fn why_not_a_file(&self, path: &str, error: Error) -> Error {
        self.why_refused(path, error, |info| match info.is_dir() {
            true => ErrorKind::IsADirectory,
            false => ErrorKind::PermissionDenied,
        })
        .await
    }

    /// Why `MKD path` was refused with `error`.
    async fn why_not_made(&self, path: &str, error: Error) -> Error {
        if !is_refusal(&error) {
            return error;
        }
        if let Some(kind) = stated_kind(&error) {
            return resolved(error, kind, path);
        }
        let kind = match self.find_out(path).await {
            Ok(Some(_)) => ErrorKind::AlreadyExists,
            Ok(None) => match self.find_out(&paths::parent(path)).await {
                Ok(None) => ErrorKind::NotFound,
                Ok(Some(parent)) if !parent.is_dir() => ErrorKind::NotADirectory,
                Ok(Some(_)) => ErrorKind::PermissionDenied,
                Err(_) => return error,
            },
            // The refusal says more than a failure to look into it.
            Err(_) => return error,
        };
        resolved(error, kind, path)
    }

    /// Why a command on an existing `path` was refused with `error`, where
    /// `kind` tells from what is there.
    async fn why_refused(
        &self,
        path: &str,
        error: Error,
        kind: impl FnOnce(&FileInfo) -> ErrorKind,
    ) -> Error {
        if !is_refusal(&error) {
            return error;
        }
        if let Some(kind) = stated_kind(&error) {
            return resolved(error, kind, path);
        }
        match self.find_out(path).await {
            Ok(Some(info)) => resolved(error, kind(&info), path),
            Ok(None) => resolved(error, ErrorKind::NotFound, path),
            Err(_) => error,
        }
    }

    /// `RNFR` and `RNTO`, which must follow each other on one connection.
    /// The outer error is about `from` or the connection; the inner one is
    /// the refusal of `to`.
    pub(crate) async fn rename(&self, from: &str, to: &str) -> Result<Result<()>> {
        let source = self.encoding.encode(from)?;
        let target = self.encoding.encode(to)?;
        let _changing = self.pool.known.changing();
        retry(&self.retry, || async {
            let mut lease = self.pool.get().await?;
            let reply = lease.control.command("RNFR", Some(&source)).await?;
            if reply.class() != 3 {
                lease.give_back();
                return Err(refusal("RNFR", &reply));
            }
            let sent = lease.control.command("RNTO", Some(&target)).await;
            lease.give_back();
            let reply = sent.map_err(|e| e.with_retryable(false))?;
            if reply.class() == 2 {
                return Ok(Ok(()));
            }
            let error = refusal("RNTO", &reply);
            match error.is_retryable() {
                true => Err(error),
                false => Ok(Err(error)),
            }
        })
        .await
    }

    /// Rename `src` onto the existing file `dst` on a server that refused to.
    /// The refusal may have had another reason, so `dst` is set aside and not
    /// deleted before the rename has worked.
    async fn replace(&self, src: &str, dst: &str) -> Result<()> {
        let aside = scratch_name(dst);
        let moved = self.rename(dst, &aside).await.flatten();
        moved.map_err(|e| e.with_path(dst))?;
        if let Err(e) = self.rename(src, dst).await.flatten() {
            return Err(match self.rename(&aside, dst).await.flatten() {
                Ok(()) => e.with_path(dst),
                Err(_) => Error::new(
                    e.kind(),
                    format!("{}; the file that was there is now {aside}", e.message()),
                )
                .with_path(dst),
            });
        }
        if let Err(e) = self.change("DELE", &aside).await {
            // The rename is done, so this is not a failure of it.
            tracing::warn!(path = aside, error = %e, "could not delete the replaced file");
        }
        Ok(())
    }
}

/// The size of the pieces a download is written to disk in.
const PIECE: usize = 1 << 20;

/// A `RETR` from the first byte to the end of the data.
struct Download {
    lease: Lease,
    data: Data,
}

impl Download {
    async fn receive(&mut self, into: &mut BytesMut) -> Result<usize> {
        let limit = self.lease.control.timeout();
        receive("a file", &mut self.data, into, limit).await
    }

    /// After the end of the data, of which there were `got` bytes.
    async fn end(mut self, fs: &FtpFileSystem, path: &str, got: u64) -> Result<()> {
        let announced = self.data.announced();
        let unclean = self.data.ended_without_notice();
        // Only this reply says that the end was not a broken connection.
        let complete = self.lease.control.finish("RETR", self.data).await;
        self.lease.give_back();
        complete?;
        // Fewer bytes than the server spoke of, or an end that TLS does not
        // vouch for and no size to compare with: the data may have been cut
        // without the server noticing, or the file changed. Its size says.
        let doubt = announced.map_or(unclean, |announced| got < announced);
        if !doubt {
            return Ok(());
        }
        match (fs.exact_size(path).await?, announced) {
            (Some(size), _) if size == got => Ok(()),
            // This server says nothing about sizes.
            (None, None) => Ok(()),
            (size, announced) => {
                let size = size.or(announced).unwrap_or_default();
                let what = format!("{got} bytes of a file of {size} arrived");
                Err(Error::connection(what).with_retryable(true))
            }
        }
    }
}

/// The local file of a download: the old one, if there is one, stays until
/// [`LocalFile::commit`].
struct LocalFile {
    file: tokio::fs::File,
    download: LocalDownload,
}

impl LocalFile {
    async fn create(local: &Path) -> Result<LocalFile> {
        let local = local.to_owned();
        let (file, download) = blocking(move || {
            let download = LocalDownload::create(&local)?;
            Ok((download.file().try_clone()?, download))
        })
        .await?;
        let file = tokio::fs::File::from_std(file);
        Ok(LocalFile { file, download })
    }

    async fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        Ok(self.file.write_all(bytes).await?)
    }

    async fn commit(mut self) -> Result<()> {
        self.file.flush().await?;
        // Windows renames no file that is open here.
        drop(self.file.into_std().await);
        let download = self.download;
        blocking(move || download.commit()).await
    }
}

/// Run a call that blocks where it holds up nothing else.
async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(call).await {
        Ok(done) => Ok(done?),
        Err(e) => Err(Error::new(
            ErrorKind::Io,
            format!("a blocking task failed: {e}"),
        )),
    }
}

/// Another name in the directory of `path`, that no file has.
pub(crate) fn scratch_name(path: &str) -> String {
    let tag = fsfast_core::entropy::u64_in(0..=u64::MAX);
    let name = paths::basename(path);
    let scratch = format!(".{name}.{tag:016x}.fsfast-tmp");
    paths::join(&paths::parent(path), &scratch)
}

/// The error for `reply`, which will not change by asking again if it states
/// its reason: ProFTPD has a 450 with "No such file or directory".
fn refusal(verb: &str, reply: &Reply) -> Error {
    let error = reply_error(verb, reply);
    match stated_kind(&error) {
        Some(_) => error.with_retryable(false),
        None => error,
    }
}

/// `path` in the form that is sent: absolute, without a trailing or double
/// slash. `.` and `..` have no defined meaning in FTP (RFC 3659, 6.2.1), and
/// what a server makes of them would not agree with the parent computed
/// here.
pub(crate) fn normal(path: &str) -> Result<String> {
    let path = paths::normalize(&format!("/{path}"));
    if path.split('/').any(|part| matches!(part, "." | "..")) {
        return Err(
            Error::invalid_input("FTP paths cannot contain `.` or `..` as a component")
                .with_path(path),
        );
    }
    if path.contains(['\r', '\n', '\0']) {
        // Found out here, it does not cost a connection.
        return Err(
            Error::invalid_input("FTP cannot carry CR, LF or NUL in a path").with_path(path),
        );
    }
    Ok(path)
}

#[async_trait]
impl FileSystem for FtpFileSystem {
    fn protocols(&self) -> &'static [&'static str] {
        &["ftp"]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            hierarchical: true,
            append: true,
            ..Capabilities::default()
        }
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        self.look_up(&normal(path)?, Age::kept()).await
    }

    /// All kept listings go, not only those `path` is in.
    fn invalidate_cache(&self, _: Option<&str>) {
        self.pool.known.forget();
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let path = normal(path)?;
        retry(&self.retry, || async {
            let (mut entries, mut rest) = self.next_page(&path, None).await?;
            while rest.is_some() {
                let (page, next) = self.next_page(&path, rest).await?;
                entries.extend(page);
                rest = next;
            }
            Ok(entries)
        })
        .await
        .map_err(|e| e.with_path(path))
    }

    /// Entries as they arrive, a thousand at a time. A failure is retried
    /// until the first page is out.
    fn ls_pages<'a>(&'a self, path: &'a str) -> BoxStream<'a, Result<ListPage>> {
        // `Some(None)` before the first page, `None` after the last.
        stream::unfold(
            Some(None),
            move |state: Option<Option<Lister>>| async move {
                let next = match state? {
                    Some(lister) => self.next_page(path, Some(lister)).await,
                    None => match normal(path) {
                        Ok(path) => retry(&self.retry, || self.next_page(&path, None)).await,
                        Err(e) => Err(e),
                    },
                };
                Some(match next {
                    Ok((page, rest)) => (Ok(page), rest.map(Some)),
                    Err(e) => (Err(e.with_path(path)), None),
                })
            },
        )
        .boxed()
    }

    async fn open_read(&self, path: &str, _: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        Ok(Arc::new(self.open(&normal(path)?).await?))
    }

    /// The whole file is one transfer, whose end the server marks; its size
    /// is not asked for. For a part of it the size is enough.
    async fn cat_file(&self, path: &str, range: ByteRange) -> Result<Bytes> {
        let path = normal(path)?;
        if range == ByteRange::Full {
            return match retry(&self.retry, || self.read_whole(&path)).await {
                Ok(data) => Ok(data),
                Err(e) => Err(self.why_not_a_file(&path, e).await.with_path(path)),
            };
        }
        let handle = self.open_for_reads(&path).await?;
        let range = range.resolve(handle.size());
        let len = usize::try_from(range.end.saturating_sub(range.start))
            .map_err(|_| Error::invalid_input("range too large for memory"))?;
        handle.read_at(range.start, len).await
    }

    async fn cat_ranges(&self, path: &str, ranges: &[Range<u64>]) -> Result<Vec<Bytes>> {
        let handle = self.open_for_reads(&normal(path)?).await?;
        handle.read_ranges(ranges).await
    }

    /// One `RETR` to the end of the file, without asking for its size. The
    /// local file appears when it is complete.
    async fn get_file(&self, remote: &str, local: &Path) -> Result<()> {
        let path = normal(remote)?;
        let saved = self.save(&path, local).await;
        saved.map_err(|e| e.with_path(path))
    }

    /// A directory that has something in it is listed without being asked
    /// about first: the listing says what `info` would have. Everything else,
    /// and `withdirs`, which needs the root's `info`, goes the general way.
    async fn find(&self, path: &str, opts: &FindOptions) -> Result<Vec<FileInfo>> {
        let root = normal(path)?;
        if opts.withdirs {
            return find_bfs(self, path, opts).await;
        }
        let entries = match self.ls(&root).await {
            Ok(entries)
                if !entries.is_empty()
                    && entries
                        .iter()
                        .all(|e| paths::parent(&e.name) == root && e.name != root) =>
            {
                entries
            }
            _ => return find_bfs(self, path, opts).await,
        };
        let mut found = Vec::new();
        let mut listings = vec![entries];
        let mut depth = 1;
        while !listings.is_empty() {
            let mut directories = Vec::new();
            for entry in listings.drain(..).flatten() {
                match entry.is_dir() {
                    true => directories.push(entry.name),
                    false => found.push(entry),
                }
            }
            if opts.maxdepth.is_some_and(|most| depth >= most) {
                break;
            }
            depth += 1;
            let listed: Vec<_> = stream::iter(directories)
                .map(|directory| async move {
                    let entries = self.ls(&directory).await;
                    entries.map(|mut entries| {
                        entries.retain(|e| e.name != directory);
                        entries
                    })
                })
                .buffer_unordered(self.io_hints().max_concurrency.max(1))
                .collect()
                .await;
            for entries in listed {
                match entries {
                    Ok(entries) => listings.push(entries),
                    // Gone since its parent was listed.
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        found.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(found)
    }

    async fn open_write(&self, path: &str, opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        let path = normal(path)?;
        Ok(Box::new(self.writer(path, opts.mode).await?))
    }

    async fn cp_file(&self, src: &str, dst: &str) -> Result<()> {
        self.copy(&normal(src)?, &normal(dst)?).await
    }

    async fn rm_file(&self, path: &str) -> Result<()> {
        let path = normal(path)?;
        match self.change("DELE", &path).await {
            Ok(_) => Ok(()),
            Err(e) => Err(self.why_not_a_file(&path, e).await),
        }
    }

    async fn mkdir(&self, path: &str, create_parents: bool) -> Result<()> {
        let path = normal(path)?;
        if path == "/" {
            return Err(Error::already_exists(path));
        }
        // The directory itself first: usually its parent is there.
        let Err(mut error) = self.change("MKD", &path).await else {
            return Ok(());
        };
        // Then upwards to the first that can be made, and down again. An
        // ancestor that exists is never looked at, only found in the way.
        let mut missing: Vec<String> = Vec::new();
        let mut ancestor = paths::parent(&path);
        while create_parents
            && ancestor != "/"
            && is_refusal(&error)
            && !matches!(
                stated_kind(&error),
                Some(ErrorKind::AlreadyExists | ErrorKind::NotADirectory)
            )
        {
            match self.change("MKD", &ancestor).await {
                Ok(_) => {
                    for directory in missing.iter().rev() {
                        // Someone else may have made it meanwhile; what
                        // counts is the last one.
                        let _ = self.change("MKD", directory).await;
                    }
                    match self.change("MKD", &path).await {
                        Ok(_) => return Ok(()),
                        Err(e) => error = e,
                    }
                    break;
                }
                // An ancestor that exists ends the search.
                Err(e) if !is_refusal(&e) => return Err(e),
                Err(e) if stated_kind(&e) == Some(ErrorKind::AlreadyExists) => break,
                Err(_) => {}
            }
            let above = paths::parent(&ancestor);
            missing.push(std::mem::replace(&mut ancestor, above));
        }
        // A parent may have appeared while we looked for it (`put` makes a
        // tree's directories concurrently), and most servers refuse the
        // `MKD` of one without saying that it is there. Go down once more.
        if create_parents
            && is_refusal(&error)
            && !matches!(
                stated_kind(&error),
                Some(ErrorKind::AlreadyExists | ErrorKind::NotADirectory)
            )
        {
            let mut chain: Vec<String> = Vec::new();
            let mut ancestor = paths::parent(&path);
            while ancestor != "/" {
                let above = paths::parent(&ancestor);
                chain.push(std::mem::replace(&mut ancestor, above));
            }
            if !chain.is_empty() {
                for directory in chain.iter().rev() {
                    let _ = self.change("MKD", directory).await;
                }
                match self.change("MKD", &path).await {
                    Ok(_) => return Ok(()),
                    Err(e) => error = e,
                }
            }
        }
        Err(self.why_not_made(&path, error).await)
    }

    async fn rmdir(&self, path: &str) -> Result<()> {
        let path = normal(path)?;
        let Err(error) = self.change("RMD", &path).await else {
            return Ok(());
        };
        let error = self
            .why_refused(&path, error, |info| match info.is_dir() {
                true => ErrorKind::DirectoryNotEmpty,
                false => ErrorKind::NotADirectory,
            })
            .await;
        // Not empty is a guess until something is seen in it.
        if error.kind() == ErrorKind::DirectoryNotEmpty
            && stated_kind(&error).is_none()
            && self.ls(&path).await.is_ok_and(|entries| entries.is_empty())
        {
            return Err(error.with_kind(ErrorKind::PermissionDenied));
        }
        Err(error)
    }

    async fn mv_file(&self, src: &str, dst: &str) -> Result<()> {
        let (src, dst) = (normal(src)?, normal(dst)?);
        if src == dst {
            return Ok(());
        }
        let error = match self.rename(&src, &dst).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e,
            Err(e) => {
                let e = e.with_path(&src);
                return Err(self
                    .why_refused(&src, e, |_| ErrorKind::PermissionDenied)
                    .await);
            }
        };
        if !is_refusal(&error) {
            return Err(error.with_path(dst));
        }
        match self.find_out(&dst).await {
            Ok(Some(target)) if target.is_dir() => {
                Err(resolved(error, ErrorKind::IsADirectory, &dst))
            }
            // Some servers do not replace files. Only for a file, which is
            // what this call is about: a directory must not cost a file.
            Ok(Some(_)) if matches!(self.find_out(&src).await, Ok(Some(i)) if i.is_file()) => {
                self.replace(&src, &dst).await
            }
            Ok(Some(_)) => Err(resolved(error, ErrorKind::AlreadyExists, &dst)),
            Ok(None) => Err(match self.find_out(&paths::parent(&dst)).await {
                Ok(None) => resolved(error, ErrorKind::NotFound, &dst),
                Ok(Some(_)) => resolved(error, ErrorKind::PermissionDenied, &dst),
                Err(_) => error.with_path(dst),
            }),
            Err(_) => Err(error.with_path(dst)),
        }
    }

    async fn close(&self) -> Result<()> {
        self.pool.close().await;
        Ok(())
    }
}
