//! An FTP server in the test process. It serves files from memory, can be
//! told to behave like servers seen in the field, and counts what reaches
//! it, so that costs are measured at the server and not claimed by the
//! client.

// Each test binary uses a part of it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use fsfast_ftp::control::{Control, Login};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

/// Time limit of clients in tests that expect an answer.
pub const PATIENT: Duration = Duration::from_secs(20);

/// What the server does when the client ends a download early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Early {
    /// 426 for the transfer, then the reply to `ABOR` (vsftpd, ProFTPD).
    TwoReplies,
    /// The same, with nothing sent before `ABOR` arrived (a home router).
    OnlyAfterAbort,
    /// The reply to `ABOR` first.
    AbortFirst,
    /// 451 for the transfer.
    OtherCode,
    /// The file had been sent in full: 226 twice.
    AlreadyComplete,
    /// One reply too many, in the same segment.
    ThreeReplies,
    /// One reply for both.
    OneReply,
    /// The connection is closed without a word.
    Hangup,
}

/// Behaviour of a [`Fake`].
#[derive(Clone)]
pub struct Behaviour {
    pub greeting: Vec<u8>,
    /// Raw replies that replace the usual one, by verb; empty for silence.
    pub replies: HashMap<&'static str, Vec<u8>>,
    pub files: HashMap<&'static str, Vec<u8>>,
    pub early: Early,
    /// Sent before the 150 of a transfer.
    pub before_preliminary: Vec<u8>,
    /// Send replies one byte at a time.
    pub split: bool,
    /// The port in the reply to `EPSV` accepts no connection.
    pub dead_epsv: bool,
    /// After the reply to this verb, send this unasked and close.
    pub last_words: Option<(&'static str, Vec<u8>)>,
}

impl Default for Behaviour {
    fn default() -> Self {
        Behaviour {
            greeting: b"220 ready\r\n".to_vec(),
            replies: HashMap::new(),
            files: HashMap::new(),
            early: Early::TwoReplies,
            before_preliminary: Vec::new(),
            split: false,
            dead_epsv: false,
            last_words: None,
        }
    }
}

impl Behaviour {
    pub fn reply(mut self, verb: &'static str, raw: &str) -> Self {
        self.replies.insert(verb, raw.as_bytes().to_vec());
        self
    }

    pub fn file(mut self, name: &'static str, data: Vec<u8>) -> Self {
        self.files.insert(name, data);
        self
    }
}

pub struct Fake {
    pub address: SocketAddr,
    commands: Arc<Mutex<Vec<String>>>,
    data_connections: Arc<AtomicU64>,
}

impl Fake {
    pub async fn start(behaviour: Behaviour) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Fake::serve(listener, behaviour)
    }

    pub fn serve(listener: TcpListener, behaviour: Behaviour) -> Fake {
        let fake = Fake {
            address: listener.local_addr().unwrap(),
            commands: Arc::default(),
            data_connections: Arc::default(),
        };
        let (commands, data) = (fake.commands.clone(), fake.data_connections.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, write) = stream.into_split();
                let session = Session {
                    b: behaviour.clone(),
                    read: BufReader::new(read),
                    write,
                    commands: commands.clone(),
                    data_connections: data.clone(),
                    passive: None,
                    restart: 0,
                };
                tokio::spawn(session.run());
            }
        });
        fake
    }

    pub async fn connect(&self) -> fsfast_core::Result<Control> {
        self.connect_within(PATIENT).await
    }

    pub async fn connect_within(&self, limit: Duration) -> fsfast_core::Result<Control> {
        Control::connect(self.address, &login(), limit).await
    }

    /// The command lines received since the last call, over all
    /// connections.
    pub fn take_commands(&self) -> Vec<String> {
        std::mem::take(&mut self.commands.lock().unwrap())
    }

    pub fn data_connections(&self) -> u64 {
        self.data_connections.load(Ordering::SeqCst)
    }
}

/// The password of every test login: another one in each run, so that it
/// cannot appear anywhere by accident.
pub fn password() -> &'static str {
    static PASSWORD: LazyLock<String> =
        LazyLock::new(|| format!("pw-{:016x}", fsfast_core::entropy::u64()));
    &PASSWORD
}

pub fn login() -> Login {
    Login::new(b"user", password().as_bytes(), b"")
}

/// Content in which every position is recognisable.
pub fn pattern(seed: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (seed + i + (i >> 8) * 3 + (i >> 16) * 7) as u8)
        .collect()
}

struct Session {
    b: Behaviour,
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    commands: Arc<Mutex<Vec<String>>>,
    data_connections: Arc<AtomicU64>,
    passive: Option<TcpListener>,
    restart: usize,
}

impl Session {
    async fn run(mut self) {
        let greeting = self.b.greeting.clone();
        // An error means that the client is gone.
        let _ = self.say(&greeting).await;
        while let Some((verb, argument)) = self.command().await {
            if self.answer(&verb, &argument).await.is_err() {
                return;
            }
            if let Some((after, words)) = self.b.last_words.clone()
                && after == verb
            {
                let _ = self.say(&words).await;
                return;
            }
        }
    }

    async fn command(&mut self) -> Option<(String, String)> {
        let mut line = Vec::new();
        if self.read.read_until(b'\n', &mut line).await.ok()? == 0 {
            return None;
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.strip_suffix("\r\n").expect("commands end with CRLF");
        self.commands.lock().unwrap().push(line.to_owned());
        let (verb, argument) = line.split_once(' ').unwrap_or((line, ""));
        Some((verb.to_owned(), argument.to_owned()))
    }

    async fn say(&mut self, raw: &[u8]) -> std::io::Result<()> {
        if !self.b.split {
            return self.write.write_all(raw).await;
        }
        for byte in raw {
            self.write.write_all(&[*byte]).await?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn answer(&mut self, verb: &str, argument: &str) -> std::io::Result<()> {
        if let Some(raw) = self.b.replies.get(verb).cloned() {
            return self.say(&raw).await;
        }
        let text = match verb {
            "USER" => "331 password please\r\n".to_owned(),
            "PASS" => "230 hello\r\n".to_owned(),
            "ACCT" => "230 hello\r\n".to_owned(),
            "FEAT" => "211-Features:\r\n SIZE\r\n REST STREAM\r\n \
                       MLST type*;size*;modify*;perm;unique*;\r\n211 End\r\n"
                .to_owned(),
            "TYPE" | "NOOP" | "OPTS" => "200 ok\r\n".to_owned(),
            "EPSV" => {
                let port = self.listen().await;
                format!("229 Entering Extended Passive Mode (|||{port}|)\r\n")
            }
            "PASV" => {
                self.b.dead_epsv = false;
                let port = self.listen().await;
                // An address nobody can reach: the client must not use it.
                let (high, low) = (port / 256, port % 256);
                format!("227 Entering Passive Mode (0,0,0,0,{high},{low})\r\n")
            }
            "REST" => {
                self.restart = argument.parse().expect("REST takes a number");
                "350 send RETR\r\n".to_owned()
            }
            "SIZE" => match self.b.files.get(argument) {
                Some(data) => format!("213 {}\r\n", data.len()),
                None => "550 no such file\r\n".to_owned(),
            },
            "RETR" => return self.retrieve(argument).await,
            _ => "500 what?\r\n".to_owned(),
        };
        self.say(text.as_bytes()).await
    }

    async fn listen(&mut self) -> u16 {
        let socket = TcpSocket::new_v4().unwrap();
        // Small, so that a client that stops reading is noticed.
        socket.set_send_buffer_size(16 * 1024).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let port = listener.local_addr().unwrap().port();
        self.passive = (!self.b.dead_epsv).then_some(listener);
        port
    }

    async fn retrieve(&mut self, name: &str) -> std::io::Result<()> {
        let restart = std::mem::take(&mut self.restart);
        let Some(data) = self.b.files.get(name).cloned() else {
            return self.say(b"550 no such file\r\n").await;
        };
        let Some(listener) = self.passive.take() else {
            // Like the real ones: wait for a connection that never comes.
            std::future::pending::<()>().await;
            return Ok(());
        };
        let (stream, _) = listener.accept().await?;
        self.data_connections.fetch_add(1, Ordering::SeqCst);
        let before = self.b.before_preliminary.clone();
        self.say(&before).await?;
        self.say(b"150 here it comes\r\n").await?;
        if send(stream, &data[restart..]).await.is_ok() {
            return self.say(b"226 done\r\n").await;
        }
        if self.b.early == Early::Hangup {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        if self.b.early != Early::TwoReplies {
            let next = self.command().await;
            assert_eq!(next, Some(("ABOR".to_owned(), String::new())));
        }
        let raw: &[u8] = match self.b.early {
            // `ABOR` is still unread and gets its own reply.
            Early::TwoReplies => {
                self.say(b"426 aborted\r\n").await?;
                let next = self.command().await;
                assert_eq!(next, Some(("ABOR".to_owned(), String::new())));
                b"225 nothing to abort\r\n"
            }
            Early::OnlyAfterAbort => b"426 aborted\r\n226 ok\r\n",
            Early::AbortFirst => b"226 ok\r\n426 aborted\r\n",
            Early::OtherCode => b"451-local\r\n error\r\n451 sorry\r\n226 ok\r\n",
            Early::AlreadyComplete => b"226 done\r\n226 ok\r\n",
            Early::ThreeReplies => b"426 aborted\r\n226 ok\r\n226 ok\r\n",
            Early::OneReply => b"426 aborted\r\n",
            Early::Hangup => unreachable!(),
        };
        self.say(raw).await
    }
}

/// Send in pieces of uneven size, as networks deliver them.
async fn send(mut stream: TcpStream, mut data: &[u8]) -> std::io::Result<()> {
    for size in [1, 1461, 65536].into_iter().cycle() {
        if data.is_empty() {
            break;
        }
        let (piece, rest) = data.split_at(size.min(data.len()));
        stream.write_all(piece).await?;
        data = rest;
    }
    stream.shutdown().await?;
    // Like vsftpd and ProFTPD: the final reply waits for the client's end.
    stream.read(&mut [0]).await.map(drop)
}
