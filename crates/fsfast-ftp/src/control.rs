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
use crate::tls::{Tls, TlsSession, Wire, handshake_error, wants_another_version};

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
    /// The server turned down a hello that offered TLS 1.2 alone.
    tls13: AtomicBool,
    /// The server did not close a data connection after an upload, and is
    /// not waited for again.
    keeps_data_open: AtomicBool,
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

/// A logged-in control connection.
#[derive(Debug)]
pub struct Control {
    stream: Wire,
    /// What the data connections handshake with, on a connection in TLS.
    tls: Option<TlsSession>,
    peer: SocketAddr,
    buf: BytesMut,
    decoder: ReplyDecoder,
    /// Every reply owed has been read (see the module documentation).
    in_step: bool,
    /// The transfer type: `Some(true)` for `TYPE I`, `Some(false)` for
    /// `TYPE A`, `None` while a `TYPE` is unanswered or was refused. A
    /// `LIST` leaves `TYPE A` in effect until something needs `TYPE I`, so
    /// that listing after listing asks for the type once.
    image: Option<bool>,
    /// Bound on every connect and every reply.
    timeout: Duration,
    features: Features,
    listing: Listing,
    /// Counts this connection among the pool's while it lives.
    pub(crate) counted: Option<crate::pool::Counted>,
}

impl Control {
    /// Connect to `address`, log in and learn what the server can do.
    pub async fn connect(address: SocketAddr, login: &Login, limit: Duration) -> Result<Control> {
        let stream = open(address, limit).await?;
        Control::log_on(stream, address, login, limit, None).await
    }

    /// [`Control::connect`] with explicit TLS (RFC 4217); `server` is what
    /// is known about this server.
    pub async fn connect_tls(
        address: SocketAddr,
        login: &Login,
        limit: Duration,
        tls: &Tls,
        server: &Server,
    ) -> Result<Control> {
        let stream = open(address, limit).await?;
        Control::log_on(stream, address, login, limit, Some((tls, server))).await
    }

    /// [`Control::connect`] after the TCP connection to `address` is open,
    /// with explicit TLS if `tls` says how. A server that turns down TLS
    /// 1.2 alone is connected to again, once, with TLS 1.3 offered too, and
    /// `server` remembers that.
    pub(crate) async fn log_on(
        stream: TcpStream,
        address: SocketAddr,
        login: &Login,
        limit: Duration,
        tls: Option<(&Tls, &Server)>,
    ) -> Result<Control> {
        let tls13 = tls.is_some_and(|(tls, server)| {
            tls.offers_tls13() || server.tls13.load(Ordering::Relaxed)
        });
        match Control::log_on_once(stream, address, login, limit, tls, tls13).await {
            Err(LogOn::Version(_)) if !tls13 => {
                if let Some((_, server)) = tls {
                    server.tls13.store(true, Ordering::Relaxed);
                }
                let stream = open(address, limit).await?;
                Control::log_on_once(stream, address, login, limit, tls, true)
                    .await
                    .map_err(LogOn::error)
            }
            result => result.map_err(LogOn::error),
        }
    }

    async fn log_on_once(
        stream: TcpStream,
        address: SocketAddr,
        login: &Login,
        limit: Duration,
        tls: Option<(&Tls, &Server)>,
        tls13: bool,
    ) -> std::result::Result<Control, LogOn> {
        let mut control = Control {
            stream: Wire::Clear(stream),
            tls: None,
            peer: address,
            buf: BytesMut::with_capacity(4096),
            decoder: ReplyDecoder::default(),
            in_step: false,
            image: None,
            timeout: limit,
            features: Features::default(),
            listing: Listing::List,
            counted: None,
        };
        let mut greeting = control.read_reply().await?;
        if greeting.code() == 120 {
            // "Ready in nnn minutes": the 220 is still to come.
            greeting = control.read_reply().await?;
        }
        if greeting.class() != 2 {
            return Err(reply_error("connecting", &greeting).into());
        }
        control.in_step = true;
        if let Some((tls, _)) = tls {
            control = control.secure(tls.session(tls13)?).await?;
        }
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

    /// `AUTH TLS`, the handshake, `PBSZ 0` and `PROT P` (RFC 4217, 4, 9).
    /// Nothing else is sent in the clear, and nothing that names the user
    /// before the server's certificate was accepted. A refusal ends the
    /// connection: there is no going on without TLS.
    async fn secure(mut self, tls: TlsSession) -> std::result::Result<Control, LogOn> {
        let reply = self.command("AUTH", Some(b"TLS")).await?;
        if reply.code() != 234 {
            // 334 asks for `ADAT`, which TLS does not use (RFC 4217, 4.2).
            let error = reply_error("AUTH TLS", &reply);
            let error = match reply.code() {
                // The server does not do TLS, or not as asked.
                500 | 334 => error.with_kind(ErrorKind::Unsupported),
                200..300 => error.with_kind(ErrorKind::Protocol),
                _ => error,
            };
            self.quit().await;
            return Err(error.into());
        }
        // Text that came with the 234 was not protected, and would be taken
        // for the server's first words under TLS.
        if !self.buf.is_empty() {
            return Err(Error::protocol("the server sent more after its 234 to AUTH TLS").into());
        }
        let Wire::Clear(stream) = self.stream else {
            return Err(Error::protocol("AUTH on a connection in TLS").into());
        };
        let stream = match timeout(self.timeout, tls.handshake(stream)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) if wants_another_version(&e) => {
                return Err(LogOn::Version(handshake_error("TLS handshake", e)));
            }
            // The connection is dropped; no more is said on it.
            Ok(Err(e)) => return Err(handshake_error("TLS handshake", e).into()),
            Err(_) => return Err(Error::timeout("the TLS handshake timed out").into()),
        };
        self.stream = Wire::Tls(Box::new(stream));
        self.tls = Some(tls);
        for (what, verb, argument) in [("PBSZ 0", "PBSZ", b"0"), ("PROT P", "PROT", b"P")] {
            let reply = self.command(verb, Some(argument)).await?;
            if reply.code() != 200 {
                let error = reply_error(what, &reply);
                self.quit().await;
                return Err(error.into());
            }
        }
        Ok(self)
    }

    /// Whether `MLST` works and gives types: asked about the root, which
    /// every server has.
    pub(crate) async fn has_mlst(&mut self) -> Result<bool> {
        let reply = self.command("MLST", Some(b"/")).await?;
        let mut lines = reply.inner_lines().iter();
        Ok(reply.class() == 2
            && lines.any(|l| l.to_ascii_lowercase().windows(5).any(|w| w == b"type=")))
    }

    /// Make sure of `TYPE I` (for files and their sizes) or `TYPE A` (for
    /// `LIST`), RFC 959, 4.1.3. Nothing is sent if it is in effect.
    pub(crate) async fn set_image(&mut self, image: bool) -> Result<()> {
        if self.image == Some(image) {
            return Ok(());
        }
        let (what, argument) = if image {
            ("TYPE I", b"I")
        } else {
            ("TYPE A", b"A")
        };
        self.image = None;
        let reply = self.command("TYPE", Some(argument)).await?;
        if reply.class() != 2 {
            return Err(needed(what, &reply));
        }
        self.image = Some(image);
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
    /// that the next reply will belong to the next command.
    pub fn is_reusable(&self) -> bool {
        self.in_step && self.buf.is_empty()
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
    ) -> Result<Data> {
        if moves_a_file(verb) {
            self.set_image(true).await?;
        }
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
    ) -> Result<Data> {
        if moves_a_file(verb) {
            self.set_image(true).await?;
        }
        let limit = self.timeout;
        let tls = self.tls.clone();
        // The TLS handshake of a data connection starts as soon as the
        // connection is made (RFC 4217, 10.2), not after the 150: that is a
        // round trip on every transfer. Not under TLS 1.3, where a ticket is
        // good once and a refused command would waste it.
        let eager = tls.clone().filter(|_| self.stream.resumes_again());
        let data = async {
            let data = open(address, limit).await.inspect_err(|_| {
                if extended && address.is_ipv4() {
                    server.use_pasv.store(true, Ordering::Relaxed);
                }
            })?;
            Ok(match eager {
                Some(tls) => Ok(secure_data(&tls, data, limit).await),
                None => Err(data),
            })
        };
        let started = self.start(server, verb, argument, offset);
        let (data, announced) = tokio::try_join!(data, started)?;
        let secured = match (data, tls) {
            (Ok(secured), _) => secured,
            (Err(data), Some(tls)) => secure_data(&tls, data, limit).await,
            (Err(data), None) => Ok(Wire::Clear(data)),
        };
        let failed = match secured {
            Ok(data) => return Ok(Data(data, announced)),
            Err(e) => e,
        };
        // The server's reply says why, if it has one: 522, for one, or 425.
        match self.read_reply().await {
            Ok(reply) if matches!(reply.class(), 4 | 5) => {
                self.in_step = true;
                Err(self.transfer_error(verb, &reply))
            }
            _ => Err(failed),
        }
    }

    async fn start(
        &mut self,
        server: &Server,
        verb: &str,
        argument: Option<&[u8]>,
        offset: u64,
    ) -> Result<Option<u64>> {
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
        let started = started.map(|reply| {
            (verb == "RETR" && offset == 0)
                .then(|| announced_size(reply.text()))
                .flatten()
        });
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
    pub async fn finish(&mut self, verb: &str, data: Data) -> Result<Reply> {
        let mut data = data.0;
        if data.is_tls() {
            // Our `close_notify`, which a server may wait for. It may also
            // be gone already.
            let _ = timeout(self.timeout, data.shutdown()).await;
        }
        drop(data);
        let reply = self.read_reply().await?;
        self.in_step = matches!(reply.class(), 2 | 4 | 5);
        match reply.class() {
            2 => Ok(reply),
            _ => Err(self.transfer_error(verb, &reply)),
        }
    }

    /// The error for a refused transfer.
    fn transfer_error(&self, verb: &str, reply: &Reply) -> Error {
        // What a server says when it wanted the session to be resumed.
        if self.tls.is_some() && matches!(reply.code(), 425 | 522) {
            let what =
                format!("{verb} (does the server require TLS session reuse? see tls_max_version)");
            return reply_error(&what, reply);
        }
        reply_error(verb, reply)
    }

    /// End a transfer before all of the data: `ABOR`, close `data`, and read
    /// the two replies owed, one for the transfer and one for `ABOR`.
    ///
    /// Closing alone is not enough: vsftpd and ProFTPD answer it with a 426,
    /// but a server on a home router was seen to send nothing and to drop
    /// the connection later. With `ABOR` all three send exactly two replies.
    /// Their codes do not matter, and neither does their order.
    pub async fn abort(&mut self, data: Data) -> Result<()> {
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
        // The size is that of the type in effect (RFC 3659, 4).
        self.set_image(true).await?;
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

    /// Say goodbye on a connection that owes nothing, and wait a moment for
    /// the 221 so that the server is the one to close. It is closed whatever
    /// the reply.
    pub async fn quit(mut self) {
        self.timeout = self.timeout.min(Duration::from_secs(2));
        let _ = self.command("QUIT", None).await;
    }

    /// Whether the server has said something that nobody asked for yet.
    pub(crate) fn has_unasked(&mut self) -> bool {
        if self.buf.is_empty() {
            // Nothing to read, the end of the stream and an error all leave
            // the buffer empty.
            let _ = self.stream.try_read_some(&mut self.buf);
        }
        !self.buf.is_empty()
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
            match self.stream.try_read_some(&mut self.buf) {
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
        let written = async {
            self.stream.write_all(line).await?;
            self.stream.flush().await
        };
        match timeout(self.timeout, written).await {
            Ok(written) => written.map_err(|e| io_error(&format!("sending {verb}"), e)),
            Err(_) => Err(Error::timeout(format!("sending {verb} timed out"))),
        }
    }

    /// Read what a transfer command is answered with: a 1yz, or an error in
    /// its place.
    async fn read_preliminary(&mut self, verb: &str) -> Result<Reply> {
        let mut reply = self.read_reply().await?;
        if reply.class() == 2 {
            // Some servers send a 200 before the 150. ftplib skips it too.
            reply = self.read_reply().await?;
        }
        // After a 1yz the final reply is still owed.
        self.in_step = matches!(reply.class(), 4 | 5);
        match reply.class() {
            1 => Ok(reply),
            _ => Err(self.transfer_error(verb, &reply)),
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

/// How long a server that does not close its end is still given.
const NOT_CLOSING: Duration = Duration::from_secs(1);

/// The client's handshake on a data connection.
async fn secure_data(tls: &TlsSession, stream: TcpStream, limit: Duration) -> Result<Wire> {
    match timeout(limit, tls.handshake(stream)).await {
        Ok(Ok(stream)) => Ok(Wire::Tls(Box::new(stream))),
        Ok(Err(e)) => Err(handshake_error("TLS handshake of the data connection", e)),
        Err(_) => Err(Error::timeout(
            "the TLS handshake of the data connection timed out",
        )),
    }
}

/// A data connection with its transfer command accepted.
#[derive(Debug)]
pub struct Data(Wire, Option<u64>);

impl Data {
    /// The size the 150 of a whole download spoke of, if it did.
    pub(crate) fn announced(&self) -> Option<u64> {
        self.1
    }

    /// At the end of the data: whether it came without TLS's `close_notify`,
    /// so that anybody on the way may have made it.
    pub(crate) fn ended_without_notice(&mut self) -> bool {
        self.0.ended_without_notice()
    }
}

/// Whether `verb` transfers a file, which takes `TYPE I`.
fn moves_a_file(verb: &str) -> bool {
    matches!(verb, "RETR" | "STOR" | "APPE")
}

/// `N` of a reply text that ends in `(N bytes)`, with or without a full stop.
/// No specification asks for it; vsftpd, ProFTPD and others write it in the
/// 150 of a download.
fn announced_size(text: &[u8]) -> Option<u64> {
    let text = text.trim_ascii_end();
    let text = text.strip_suffix(b".").unwrap_or(text);
    let text = text.strip_suffix(b" bytes)")?;
    let digits = text.rsplit(|&b| b == b'(').next()?;
    if digits.len() == text.len() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

impl tokio::io::AsyncRead for Data {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for Data {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Why logging in failed: [`LogOn::Version`] is worth another connection.
enum LogOn {
    Failed(Error),
    Version(Error),
}

impl LogOn {
    fn error(self) -> Error {
        match self {
            LogOn::Failed(error) | LogOn::Version(error) => error,
        }
    }
}

impl From<Error> for LogOn {
    fn from(error: Error) -> LogOn {
        LogOn::Failed(error)
    }
}

/// Open a TCP connection.
pub(crate) async fn open(address: SocketAddr, limit: Duration) -> Result<TcpStream> {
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
    data: &mut Data,
    into: &mut B,
    limit: Duration,
) -> Result<usize> {
    match timeout(limit, data.0.read_buf(into)).await {
        Ok(read) => read.map_err(|e| io_error(&format!("reading {what}"), e)),
        Err(_) => Err(Error::timeout(format!("{what} stopped arriving"))),
    }
}

/// The most that is handed to the system in one call. Windows takes a buffer
/// of any size at once while its own has room, and a server that reads slowly
/// or not at all would then go unnoticed until the end of the file, where the
/// wait for its reply is limited.
const AT_A_TIME: usize = 1 << 20;

/// Send all of `bytes` on a data connection. `limit` bounds each wait for the
/// server to take more, not the whole.
pub(crate) async fn send_data(data: &mut Data, mut bytes: &[u8], limit: Duration) -> Result<()> {
    let stalled = |_| Error::timeout("the server stopped taking data");
    while !bytes.is_empty() {
        let some = bytes.get(..AT_A_TIME).unwrap_or(bytes);
        let written = timeout(limit, data.0.write(some))
            .await
            .map_err(stalled)?
            .map_err(|e| io_error("sending a file", e))?;
        if written == 0 {
            return Err(Error::connection("the data connection takes no more data"));
        }
        bytes = bytes.get(written..).unwrap_or_default();
    }
    // TLS may still hold some of it.
    timeout(limit, data.0.flush())
        .await
        .map_err(stalled)?
        .map_err(|e| io_error("sending a file", e))
}

/// Say on a data connection that the file is complete, and wait for the
/// server to close its end. A server that closed before it had read
/// everything resets the connection, which shows here and not in its reply.
/// Under TLS 1.3 reading to the end also takes in the tickets the next data
/// connections resume with.
pub(crate) async fn end_data(data: &mut Data, server: &Server, limit: Duration) -> Result<()> {
    let limit = match server.keeps_data_open.load(Ordering::Relaxed) {
        true => limit.min(NOT_CLOSING),
        false => limit,
    };
    let ended = async {
        data.0.shutdown().await?;
        let mut unwanted = [0; 64];
        while data.0.read(&mut unwanted).await? > 0 {}
        std::io::Result::Ok(())
    };
    // A server that keeps its end open still has to send its reply.
    match timeout(limit, ended).await {
        Ok(ended) => ended.map_err(|e| io_error("ending a file", e)),
        Err(_) => {
            server.keeps_data_open.store(true, Ordering::Relaxed);
            Ok(())
        }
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
