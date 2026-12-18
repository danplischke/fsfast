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

use bytes::BytesMut;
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
    /// `user`, `password` and `account`; an empty user is `anonymous` with
    /// the password `anonymous@`, as in Python's ftplib.
    pub fn new(user: &[u8], password: &[u8], account: &[u8]) -> Login {
        let (user, password) = match user {
            b"" => (&b"anonymous"[..], &b"anonymous@"[..]),
            _ => (user, password),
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
    /// Bound on every connect and every reply.
    timeout: Duration,
    features: Features,
    listing: Listing,
}

impl Control {
    /// Connect to `address`, log in and learn what the server can do.
    pub async fn connect(address: SocketAddr, login: &Login, limit: Duration) -> Result<Control> {
        let stream = open(address, limit, None).await?;
        let mut control = Control {
            stream,
            peer: address,
            buf: BytesMut::with_capacity(4096),
            decoder: ReplyDecoder::default(),
            in_step: false,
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
        let binary = control.command("TYPE", Some(b"I")).await?;
        if binary.class() != 2 {
            return Err(needed("TYPE I", &binary));
        }
        control.listing = control.features.listing();
        if let Listing::MlsdAfterOpts(facts) = &control.listing {
            let argument = format!("MLST {facts}");
            let reply = control.command("OPTS", Some(argument.as_bytes())).await?;
            control.listing = match reply.class() {
                2 => Listing::Mlsd,
                _ => Listing::List,
            };
        }
        Ok(control)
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
        receive_buffer: Option<u32>,
    ) -> Result<TcpStream> {
        let (address, extended) = self.passive(server).await?;
        let limit = self.timeout;
        let data = async {
            open(address, limit, receive_buffer).await.inspect_err(|_| {
                if extended && address.is_ipv4() {
                    server.use_pasv.store(true, Ordering::Relaxed);
                }
            })
        };
        let (data, ()) = tokio::try_join!(data, self.start(verb, argument, offset))?;
        Ok(data)
    }

    async fn start(&mut self, verb: &str, argument: Option<&[u8]>, offset: u64) -> Result<()> {
        if offset > 0 {
            let restart = self
                .command("REST", Some(offset.to_string().as_bytes()))
                .await?;
            if restart.class() != 3 {
                return Err(reply_error("REST", &restart));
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

    /// Say goodbye. The reply is not waited for: the connection is closed
    /// either way.
    pub async fn quit(mut self) {
        let _ = self.send("QUIT", None).await;
    }

    /// Where the next data connection goes, and whether `EPSV` said so. The
    /// address is always the control connection's peer (RFC 2428, 3); the
    /// one in a `PASV` reply is often unreachable behind NAT.
    async fn passive(&mut self, server: &Server) -> Result<(SocketAddr, bool)> {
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

/// Open a TCP connection; `receive_buffer` bounds what a server can send
/// beyond what is read.
async fn open(
    address: SocketAddr,
    limit: Duration,
    receive_buffer: Option<u32>,
) -> Result<TcpStream> {
    let connect = async {
        let socket = if address.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        if let Some(size) = receive_buffer {
            // Before connecting: the window scale is fixed by the handshake.
            socket.set_recv_buffer_size(size)?;
        }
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

fn io_error(what: &str, e: std::io::Error) -> Error {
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
