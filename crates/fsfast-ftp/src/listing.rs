//! Listing a directory: `MLSD`, or `LIST` in `TYPE A`, read as it arrives.

use bytes::{Buf, BytesMut};
use fsfast_core::{Error, FileInfo, ListPage, Result};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::control::{Control, Server, io_error};
use crate::error::{code, is_refusal, reply_error};
use crate::info::{Listed, from_list, from_mlsd};
use crate::pool::Lease;
use crate::proto::{Encoding, Listing};

/// Entries per page of `ls_pages`.
const PAGE: usize = 1000;

/// Longest entry accepted. RFC 3659, 7.2 sets no limit, but an endless line
/// must not exhaust the memory; no path comes near this.
const MAX_LINE: usize = 1 << 20;

/// What a listing turned out to be, as far as the server's answer tells.
#[derive(Debug)]
pub(crate) enum End {
    /// A directory, and these are its last entries.
    Directory(ListPage),
    /// Nothing was listed, with or without an error. That is an empty
    /// directory, a file, a missing path, or a refusal.
    Nothing(Option<Error>),
    /// One line with the name that was asked for: `LIST` of a file, or a
    /// directory with a single child of its own name.
    Single(FileInfo),
}

/// One step of a [`Lister`].
#[derive(Debug)]
pub(crate) enum Step {
    More(ListPage),
    End(End),
}

/// A listing in progress.
#[derive(Debug)]
pub(crate) struct Lister {
    lease: Lease,
    data: TcpStream,
    buf: BytesMut,
    directory: String,
    encoding: Encoding,
    mlsd: bool,
    page: ListPage,
    /// Children so far, over all pages.
    children: usize,
    /// The server listed the directory itself: it exists.
    exists: bool,
}

/// True for names that a server may take for a pattern. Seen: vsftpd answers
/// `LIST /a/x[1]` with an empty listing although `x[1]` exists, and the
/// server of a home router answers `MLSD /a/x[1]` with that of `x1`, both
/// with success, and against RFC 3659, 2.2.2. Commands that change something
/// take names literally on both.
pub(crate) fn is_pattern(path: &str) -> bool {
    path.contains(['*', '?', '[', ']', '{', '}', '\\', '~'])
}

impl Lister {
    /// Ask for the listing of `directory`, a normalised path.
    pub(crate) async fn start(
        mut lease: Lease,
        directory: &str,
        encoding: Encoding,
    ) -> Result<std::result::Result<Lister, End>> {
        let argument = encoding.encode(directory)?;
        let pool = lease.pool.clone();
        let mut mlsd = *lease.control.listing() != Listing::List && !pool.server.mlsd_given_up();
        let mut started = Err(Error::unsupported("MLSD"));
        if mlsd {
            let control = &mut lease.control;
            started = start(control, &pool.server, "MLSD", directory, &argument).await;
            if let Err(e) = &started
                && is_missing_command(control, e).await?
            {
                pool.server.give_up_mlsd();
                mlsd = false;
            }
        }
        if !mlsd {
            let control = &mut lease.control;
            control.set_image(false).await?;
            started = start(control, &pool.server, "LIST", directory, &argument).await;
            if started.is_err() && control.is_in_step() {
                control.set_image(true).await?;
            }
        }
        match started {
            Ok(data) => Ok(Ok(Lister {
                lease,
                data,
                buf: BytesMut::with_capacity(16 * 1024),
                directory: directory.to_owned(),
                encoding,
                mlsd,
                page: Vec::new(),
                children: 0,
                exists: false,
            })),
            Err(e) => {
                lease.give_back();
                // 501 is RFC 3659's word for "not a directory".
                if is_refusal(&e) || code(&e) == Some(501) {
                    Ok(Err(End::Nothing(Some(e))))
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Read up to the next full page or to the end. After an error or the
    /// end the listing is over.
    pub(crate) async fn step(mut self) -> Result<(Step, Option<Lister>)> {
        let limit = self.lease.control.timeout();
        loop {
            self.take_lines()?;
            if self.page.len() >= PAGE {
                let page = std::mem::take(&mut self.page);
                return Ok((Step::More(page), Some(self)));
            }
            let read = timeout(limit, self.data.read_buf(&mut self.buf)).await;
            match read {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(io_error("reading a listing", e)),
                Err(_) => return Err(Error::timeout("a listing stopped arriving")),
            }
        }
        if !self.buf.is_empty() {
            // The last line may lack its line end.
            self.buf.extend_from_slice(b"\n");
            self.take_lines()?;
        }
        let control = &mut self.lease.control;
        let verb = if self.mlsd { "MLSD" } else { "LIST" };
        let finished = control.finish(verb, self.data).await;
        if !self.mlsd && control.is_in_step() {
            control.set_image(true).await?;
        }
        self.lease.give_back();
        let end = match finished {
            // Only the final reply says that the listing is complete.
            Err(e) if self.children > 0 || !is_refusal(&e) => return Err(e),
            Err(e) => End::Nothing(Some(e)),
            Ok(_) if self.children == 0 && !self.exists => End::Nothing(None),
            Ok(_) => match <[FileInfo; 1]>::try_from(self.page) {
                Ok([only]) if self.children == 1 && !self.mlsd && !only.is_dir() => {
                    End::Single(only)
                }
                Ok([only]) => End::Directory(vec![only]),
                Err(page) => End::Directory(page),
            },
        };
        Ok((Step::End(end), None))
    }

    /// Turn the complete lines of the buffer into entries.
    fn take_lines(&mut self) -> Result<()> {
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let line = self.buf.split_to(end);
            self.buf.advance(1);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            let listed = if self.mlsd {
                from_mlsd(&self.directory, line, self.encoding)?
            } else {
                from_list(&self.directory, line, self.encoding)?
            };
            match listed {
                Listed::Child(info) => {
                    self.children += 1;
                    self.page.push(info);
                }
                Listed::Itself => self.exists = true,
                Listed::Skipped => {}
            }
        }
        if self.buf.len() > MAX_LINE {
            return Err(Error::protocol(format!(
                "an entry of the listing is longer than {MAX_LINE} bytes"
            )));
        }
        Ok(())
    }
}

/// Start `verb` (`MLSD` or `LIST`) for `directory`. A name that may be taken
/// for a pattern is entered with `CWD`, which is literal everywhere, and then
/// listed without a name. No other command depends on the working directory.
async fn start(
    control: &mut Control,
    server: &Server,
    verb: &str,
    directory: &str,
    argument: &[u8],
) -> Result<TcpStream> {
    let pattern = is_pattern(directory);
    if pattern {
        let reply = control.command("CWD", Some(argument)).await?;
        if reply.class() != 2 {
            return Err(reply_error("CWD", &reply));
        }
    }
    let argument = (!pattern).then_some(argument);
    control.transfer(server, verb, argument, 0, None).await
}

/// Whether `error`, the answer to `MLST` or `MLSD`, says that the server
/// does not have the command. 500 also means "line too long" (RFC 959,
/// 4.2.1), so after it the command is tried on the root.
pub(crate) async fn is_missing_command(control: &mut Control, error: &Error) -> Result<bool> {
    if !error.message().starts_with("MLS") {
        // About `CWD`, `EPSV` or `PASV`, which go before `MLSD`.
        return Ok(false);
    }
    match code(error) {
        Some(502) => Ok(true),
        Some(500) => Ok(!control.has_mlst().await?),
        _ => Ok(false),
    }
}
