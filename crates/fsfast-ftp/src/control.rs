//! One control connection: login, commands, and the start and end of
//! transfers.
//!
//! # Reply accounting
//!
//! FTP replies carry no request identifier, so a reply is matched to its
//! command by counting. A connection is *in step* when every reply owed has
//! been read. It stops being so before a command is sent and is so again
//! only after the last reply, so an error, an unexpected reply or a future
//! dropped half way leaves it out of step, and it is not used again
//! ([`Control::is_reusable`]).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::{BufMut, BytesMut};
use fsfast_core::{Error, ErrorKind, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::error::reply_error;
use crate::proto::{Features, Listing, Reply, ReplyDecoder, encode, parse_epsv, parse_pasv};

/// How to log in.
#[derive(Clone)]
pub struct Login {
    /// User name in the connection's encoding; empty means anonymous.
    pub user: Vec<u8>,
    /// Password.
    pub password: Zeroizing<Vec<u8>>,
    /// Account, for the few servers that ask for one.
    pub account: Vec<u8>,
}

impl Login {
    /// `user`, `password` and `account`. As in Python's ftplib, an empty user
    /// is `anonymous`, and `anonymous@` completes that user's password if it
    /// is empty or `-`.
    pub fn new(user: &[u8], password: &[u8], account: &[u8]) -> Login {
        let user = if user.is_empty() { b"anonymous" } else { user };
        let password: &[u8] = match (user, password) {
            (b"anonymous", b"") => b"anonymous@",
            (b"anonymous", b"-") => b"-anonymous@",
            _ => password,
        };
        Login {
            user: user.to_vec(),
            password: Zeroizing::new(password.to_vec()),
            account: account.to_vec(),
        }
    }
}

/// The password is not shown.
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("user", &String::from_utf8_lossy(&self.user))
            .finish_non_exhaustive()
    }
}

/// What was learned about a server and holds for all its connections.
#[derive(Debug, Default)]
pub struct Server {
    /// `EPSV` does not work here: refused, or its ports cannot be reached
    /// (a middlebox that only understands `PASV`).
    use_pasv: AtomicBool,
    /// `MLSD` or `MLST` is not implemented although `FEAT` lists it.
    use_list: AtomicBool,
    /// `SIZE` is not implemented.
    no_size: AtomicBool,
    /// `REST` is refused, or accepted and then ignored: every download
    /// starts at the first byte.
    no_restart: AtomicBool,
    /// `REST` was seen to work.
    restart_proven: AtomicBool,
}

impl Server {
    /// From now on list with `LIST`.
    pub(crate) fn give_up_mlsd(&self) {
        self.use_list.store(true, Ordering::Relaxed);
    }

    pub(crate) fn mlsd_given_up(&self) -> bool {
        self.use_list.load(Ordering::Relaxed)
    }

    /// Whether downloads can start anywhere, as far as is known.
    pub(crate) fn can_restart(&self) -> bool {
        !self.no_restart.load(Ordering::Relaxed)
    }

    pub(crate) fn restart_is_proven(&self) -> bool {
        self.restart_proven.load(Ordering::Relaxed)
    }

    /// Remember what a test of `REST` showed.
    pub(crate) fn set_restart(&self, works: bool) {
        let fact = if works {
            &self.restart_proven
        } else {
            &self.no_restart
        };
        fact.store(true, Ordering::Relaxed);
    }
}

/// A logged-in control connection in `TYPE I`.
#[derive(Debug)]
pub struct Control {
    stream: TcpStream,
    peer: SocketAddr,
    buf: BytesMut,
    decoder: ReplyDecoder,
    /// Every reply owed has been read (see the module documentation).
    in_step: bool,
    /// `TYPE I` is in effect; only false around a `LIST`.
    image: bool,
    /// Bound on every connect and every reply.
    timeout: Duration,
    features: Features,
    listing: Listing,
}

impl Control {
    /// Connect to `address`, log in and learn what the server can do.
    pub async fn connect(address: SocketAddr, login: &Login, limit: Duration) -> Result<Control> {
        let stream = open(address, limit).await?;
        let mut control = Control {
            stream,
            peer: address,
            buf: BytesMut::with_capacity(4096),
            decoder: ReplyDecoder::default(),
            in_step: false,
            image: false,
            timeout: limit,
            features: Features::default(),
            listing: Listing::List,
        };
        let mut greeting = control.read_reply().await?;
        if greeting.code() == 120 {
            // "Ready in nnn minutes": the 220 is still to come.
            greeting = control.read_reply().await?;
        }
        if greeting.class() != 2 {
            return Err(reply_error("connecting", &greeting));
        }
        control.in_step = true;
        control.log_in(login).await?;
        let feat = control.command("FEAT", None).await?;
        control.features = Features::from_reply(&feat);
        control.set_image(true).await?;
        control.listing = control.features.listing();
        if feat.class() != 2 && control.has_mlst().await? {
            // Without `FEAT` each extension is to be tried (RFC 2389, 3.2).
            control.listing = Listing::Mlsd;
        }
        if let Listing::MlsdAfterOpts(facts) = &control.listing {
            let argument = format!("MLST {facts}");
            let reply = control.command("OPTS", Some(argument.as_bytes())).await?;
            control.listing = if sends_type(&reply) {
                Listing::Mlsd
            } else {
                Listing::List
            };
        }
        Ok(control)
    }

    /// Whether `MLST` works and gives types: asked about the root, which
    /// every server has.
    pub(crate) async fn has_mlst(&mut self) -> Result<bool> {
        let reply = self.command("MLST", Some(b"/")).await?;
        let mut lines = reply.inner_lines().iter();
        Ok(reply.class() == 2
            && lines.any(|l| l.to_ascii_lowercase().windows(5).any(|w| w == b"type=")))
    }

    /// `TYPE I` for files, `TYPE A` for `LIST` (RFC 959, 4.1.3).
    pub(crate) async fn set_image(&mut self, image: bool) -> Result<()> {
        let (what, argument) = if image {
            ("TYPE I", b"I")
        } else {
            ("TYPE A", b"A")
        };
        self.image = false;
        let reply = self.command("TYPE", Some(argument)).await?;
        if reply.class() != 2 {
            return Err(needed(what, &reply));
        }
        self.image = image;
        Ok(())
    }

    /// `USER`, then `PASS` and `ACCT` as far as the server asks for them
    /// (the login diagram of RFC 959, 6).
    async fn log_in(&mut self, login: &Login) -> Result<()> {
        let mut verb = "USER";
        let mut reply = self.command(verb, Some(&login.user)).await?;
        if reply.code() == 331 {
            verb = "PASS";
            reply = self.command(verb, Some(&login.password)).await?;
        }
        if reply.code() == 332 && !login.account.is_empty() {
            verb = "ACCT";
            reply = self.command(verb, Some(&login.account)).await?;
        }
        match reply.class() {
            2 => Ok(()),
            _ => Err(reply_error(verb, &reply)),
        }
    }

    /// The features the server announced.
    pub fn features(&self) -> &Features {
        &self.features
    }

    /// How to list directories here; never [`Listing::MlsdAfterOpts`].
    pub fn listing(&self) -> &Listing {
        &self.listing
    }

    /// True when the server owes nothing and has sent nothing unasked, so
    /// that the next reply will belong to the next command, and transfers
    /// are in `TYPE I`.
    pub fn is_reusable(&self) -> bool {
        self.in_step && self.image && self.buf.is_empty()
    }

    /// Every reply owed has been read, whatever the type in effect.
    pub(crate) fn is_in_step(&self) -> bool {
        self.in_step
    }

    /// [`Control::is_reusable`], and the server has not closed the
    /// connection while it was idle, as far as this side knows.
    pub fn is_alive(&mut self) -> bool {
        self.is_reusable() && self.check_silence("the next command").is_ok()
    }

    /// Bound on every connect and every reply.
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Send a command that has one reply, and return that reply whatever its
    /// code. A 1yz is an error: it belongs to transfers.
    pub async fn command(&mut self, verb: &str, argument: Option<&[u8]>) -> Result<Reply> {
        self.send(verb, argument).await?;
        let reply = self.read_reply().await?;
        if reply.class() == 1 {
            return Err(reply_error(verb, &reply));
        }
        self.in_step = true;
        Ok(reply)
    }

    /// Start `verb` (`RETR`, `STOR`, `MLSD`, …) at byte `offset` and return
    /// the data connection once the server said it will use it. The caller
    /// ends the transfer with [`Control::finish`] or [`Control::abort`].
    ///
    /// The commands go out while the data connection is being opened, which
    /// saves a round trip. If it cannot be opened the server waits for it in
    /// vain and this connection is lost; `server` then remembers to use
    /// `PASV`, so a retry succeeds where only `EPSV` is the problem.
    pub async fn transfer(
        &mut self,
        server: &Server,
        verb: &str,
        argument: Option<&[u8]>,
        offset: u64,
    ) -> Result<TcpStream> {
        let to = self.passive(server).await?;
        self.transfer_to(to, server, verb, argument, offset).await
    }

    /// The second half of [`Control::transfer`], for callers that decide
    /// about the offset only when it has to be sent.
    pub(crate) async fn transfer_to(
        &mut self,
        (address, extended): (SocketAddr, bool),
        server: &Server,
        verb: &str,
        argument: Option<&[u8]>,
        offset: u64,
    ) -> Result<TcpStream> {
        let limit = self.timeout;
        let data = async {
            open(address, limit).await.inspect_err(|_| {
                if extended && address.is_ipv4() {
                    server.use_pasv.store(true, Ordering::Relaxed);
                }
            })
        };
        let started = self.start(server, verb, argument, offset);
        let (data, ()) = tokio::try_join!(data, started)?;
        Ok(data)
    }

    async fn start(
        &mut self,
        server: &Server,
        verb: &str,
        argument: Option<&[u8]>,
        offset: u64,
    ) -> Result<()> {
        if offset > 0 {
            let restart = self
                .command("REST", Some(offset.to_string().as_bytes()))
                .await?;
            match restart.class() {
                3 => {}
                // Not implemented (RFC 3659, 5.3), whatever the code. The
                // retry starts at the first byte.
                5 if restart.code() != 530 => {
                    server.set_restart(false);
                    return Err(reply_error("REST", &restart).with_retryable(true));
                }
                _ => return Err(reply_error("REST", &restart)),
            }
        }
        self.send(verb, argument).await?;
        let started = self.read_preliminary(verb).await;
        if started.is_err() && offset > 0 {
            // The server may keep the restart point and apply it to the next
            // transfer (RFC 3659, 5.3).
            self.in_step = false;
        }
        started
    }

    /// End a transfer after all of the data: close `data` and wait for the
    /// server's verdict.
    ///
    /// The order matters: vsftpd and ProFTPD send the final reply only once
    /// both ends are closed, or after some ten seconds.
    pub async fn finish(&mut self, verb: &str, data: TcpStream) -> Result<Reply> {
        drop(data);
        let reply = self.read_reply().await?;
        self.in_step = matches!(reply.class(), 2 | 4 | 5);
        match reply.class() {
            2 => Ok(reply),
            _ => Err(reply_error(verb, &reply)),
        }
    }

    /// End a transfer before all of the data: `ABOR`, close `data`, and read
    /// the two replies owed, one for the transfer and one for `ABOR`.
    ///
    /// Closing alone is not enough: vsftpd and ProFTPD answer it with a 426,
    /// but a server on a home router was seen to send nothing and to drop
    /// the connection later. With `ABOR` all three send exactly two replies.
    /// Their codes do not matter, and neither does their order.
    pub async fn abort(&mut self, data: TcpStream) -> Result<()> {
        let sent = self.write("ABOR", &encode("ABOR", None)?).await;
        drop(data);
        sent?;
        for _ in 0..2 {
            let reply = self.read_reply().await?;
            if !matches!(reply.class(), 2 | 4 | 5) {
                return Err(reply_error("ABOR", &reply));
            }
        }
        self.in_step = true;
        Ok(())
    }

    /// The exact number of bytes a download of `path` gives (RFC 3659, 4),
    /// unless the server will not tell. That says nothing about the file: a
    /// 550 is also the answer where counting would be too much work.
    pub(crate) async fn size(&mut self, server: &Server, path: &[u8]) -> Result<Option<u64>> {
        if server.no_size.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let reply = self.command("SIZE", Some(path)).await?;
        match reply.class() {
            2 => match String::from_utf8_lossy(reply.text()).trim().parse() {
                Ok(size) if reply.code() == 213 => Ok(Some(size)),
                _ => Err(Error::protocol(format!("SIZE was answered {reply}"))),
            },
            5 => {
                if reply.code() == 502 {
                    server.no_size.store(true, Ordering::Relaxed);
                }
                Ok(None)
            }
            _ => Err(reply_error("SIZE", &reply)),
        }
    }

    /// Whether a download of `path` from byte `offset` gives any bytes.
    /// `None` if the server refused to start it there, which costs the
    /// connection unless `offset` is 0.
    pub(crate) async fn has_bytes_at(
        &mut self,
        server: &Server,
        path: &[u8],
        offset: u64,
    ) -> Result<Option<bool>> {
        let started = self.transfer(server, "RETR", Some(path), offset);
        let mut data = match started.await {
            Ok(data) => data,
            Err(e) if crate::error::code(&e).is_some() && !e.is_retryable() => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut byte = [0; 1];
        match receive("a file", &mut data, &mut byte.as_mut_slice(), self.timeout).await? {
            0 => {
                self.finish("RETR", data).await?;
                Ok(Some(false))
            }
            _ => {
                self.abort(data).await?;
                Ok(Some(true))
            }
        }
    }

    /// Say goodbye. The reply is not waited for: the connection is closed
    /// either way.
    pub async fn quit(mut self) {
        let _ = self.send("QUIT", None).await;
    }

    /// Where the next data connection goes, and whether `EPSV` said so. The
    /// address is always the control connection's peer (RFC 2428, 3); the
    /// one in a `PASV` reply is often unreachable behind NAT.
    pub(crate) async fn passive(&mut self, server: &Server) -> Result<(SocketAddr, bool)> {
        let mut address = self.peer;
        if !server.use_pasv.load(Ordering::Relaxed) {
            let reply = self.command("EPSV", None).await?;
            if reply.code() == 229 {
                address.set_port(self.checked(parse_epsv(reply.text()))?);
                return Ok((address, true));
            }
            // Any refusal of the command itself; a 4yz or a 530 is about
            // the moment or the user.
            if reply.class() != 5 || reply.code() == 530 {
                return Err(reply_error("EPSV", &reply));
            }
            if address.is_ipv6() {
                return Err(needed("EPSV (required over IPv6)", &reply));
            }
            server.use_pasv.store(true, Ordering::Relaxed);
        }
        let reply = self.command("PASV", None).await?;
        if reply.code() != 227 {
            return Err(needed("PASV", &reply));
        }
        address.set_port(self.checked(parse_pasv(reply.text()))?);
        Ok((address, false))
    }

    /// A reply that does not decode says the peer cannot be trusted.
    fn checked<T>(&mut self, decoded: Result<T>) -> Result<T> {
        self.in_step = decoded.is_ok();
        decoded
    }

    async fn send(&mut self, verb: &str, argument: Option<&[u8]>) -> Result<()> {
        // Refuse a bad argument before anything changes.
        let line = encode(verb, argument)?;
        if !self.in_step {
            return Err(Error::protocol(format!(
                "{verb} on a connection that still waits for a reply"
            )));
        }
        self.in_step = false;
        self.check_silence(verb)?;
        self.write(verb, &line).await
    }

    /// The server may have closed an idle connection, usually after a 421.
    /// Reading that as the reply to the next command would shift every later
    /// reply by one.
    fn check_silence(&mut self, verb: &str) -> Result<()> {
        if self.buf.is_empty() {
            match self.stream.try_read_buf(&mut self.buf) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                // End of stream or an error: the buffer stays empty.
                _ => {}
            }
        }
        let what = if self.buf.is_empty() {
            "the server closed the connection".to_owned()
        } else {
            let text = String::from_utf8_lossy(&self.buf);
            format!("the server sent {:?} unasked", text.trim_end())
        };
        Err(Error::connection(format!("{what} before {verb}")))
    }

    async fn write(&mut self, verb: &str, line: &[u8]) -> Result<()> {
        tracing::trace!(peer = %self.peer, verb, "ftp command");
        match timeout(self.timeout, self.stream.write_all(line)).await {
            Ok(written) => written.map_err(|e| io_error(&format!("sending {verb}"), e)),
            Err(_) => Err(Error::timeout(format!("sending {verb} timed out"))),
        }
    }

    /// Read what a transfer command is answered with: a 1yz, or an error in
    /// its place.
    async fn read_preliminary(&mut self, verb: &str) -> Result<()> {
        let mut reply = self.read_reply().await?;
        if reply.class() == 2 {
            // Some servers send a 200 before the 150. ftplib skips it too.
            reply = self.read_reply().await?;
        }
        // After a 1yz the final reply is still owed.
        self.in_step = matches!(reply.class(), 4 | 5);
        match reply.class() {
            1 => Ok(()),
            _ => Err(reply_error(verb, &reply)),
        }
    }

    async fn read_reply(&mut self) -> Result<Reply> {
        let result = timeout(self.timeout, async {
            loop {
                if let Some(reply) = self.decoder.next(&mut self.buf)? {
                    return Ok(reply);
                }
                match self.stream.read_buf(&mut self.buf).await {
                    Ok(0) => {
                        return Err(Error::connection(
                            "the server closed the control connection",
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => return Err(io_error("reading a reply", e)),
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err(Error::timeout("no reply from the server in time")));
        if let Ok(reply) = &result {
            tracing::trace!(peer = %self.peer, code = reply.code(), "ftp reply");
        }
        result
    }
}

/// Open a TCP connection.
async fn open(address: SocketAddr, limit: Duration) -> Result<TcpStream> {
    let connect = async {
        let socket = if address.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        socket.set_keepalive(true)?;
        let stream = socket.connect(address).await?;
        stream.set_nodelay(true)?;
        Ok(stream)
    };
    match timeout(limit, connect).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(io_error(&format!("connecting to {address}"), e)),
        Err(_) => Err(Error::timeout(format!("connecting to {address} timed out"))),
    }
}

/// Whether the reply to `OPTS MLST` promises the type fact. It repeats the
/// facts it accepted (RFC 3659, 7.9.1); servers that answer with other words
/// are taken at their 200.
fn sends_type(reply: &Reply) -> bool {
    let text = String::from_utf8_lossy(reply.text()).to_ascii_lowercase();
    reply.class() == 2
        && text
            .strip_prefix("mlst opts")
            .is_none_or(|facts| facts.split([' ', ';']).any(|f| f == "type"))
}

/// Read some bytes from a data connection; 0 at the end of the data. `what`
/// is being transferred.
pub(crate) async fn receive<B: BufMut + Send>(
    what: &str,
    data: &mut TcpStream,
    into: &mut B,
    limit: Duration,
) -> Result<usize> {
    match timeout(limit, data.read_buf(into)).await {
        Ok(read) => read.map_err(|e| io_error(&format!("reading {what}"), e)),
        Err(_) => Err(Error::timeout(format!("{what} stopped arriving"))),
    }
}

pub(crate) fn io_error(what: &str, e: std::io::Error) -> Error {
    Error::connection(format!("{what}: {e}")).with_source(e)
}

/// A refusal of something this client cannot work without.
fn needed(what: &str, reply: &Reply) -> Error {
    let error = reply_error(what, reply);
    match reply.class() {
        5 if reply.code() != 530 => error.with_kind(ErrorKind::Unsupported),
        _ => error,
    }
}
