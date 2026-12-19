//! An FTP server in the test process. It serves files from memory, can be
//! told to behave like servers seen in the field, and counts what reaches
//! it, so that costs are measured at the server and not claimed by the
//! client.

// Each test binary uses a part of it.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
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

/// Of data connections: small, so that a client that stops reading is
/// noticed and the bytes sent in vain are those in its own buffer.
const SEND_BUFFER: usize = 16 * 1024;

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

/// What `MLSD` and `LIST` say about a path that does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// 550 in place of the 150.
    Refused,
    /// An empty listing (vsftpd).
    Empty,
    /// An empty listing that ends with a 450 (ProFTPD).
    Late,
}

/// Behaviour of a [`Fake`].
#[derive(Clone)]
pub struct Behaviour {
    pub greeting: Vec<u8>,
    /// Raw replies that replace the usual one, by verb; empty for silence.
    pub replies: HashMap<&'static str, Vec<u8>>,
    /// Replies that replace the usual one a single time, over all
    /// connections.
    pub once: Once,
    pub files: HashMap<&'static str, Vec<u8>>,
    pub directories: Vec<&'static str>,
    /// Data sent for `MLSD` and `LIST` of a path instead of the truth.
    pub listings: HashMap<&'static str, Vec<u8>>,
    /// The final reply after the entries of a listing, in place of the 226.
    pub broken_off: Option<&'static str>,
    pub missing: Missing,
    /// Refusals end with the text of the Unix error (ProFTPD) instead of
    /// saying nothing (vsftpd), and `LIST` of a file gives its full path.
    pub unix: bool,
    /// `MLST`, `MLSD` and `LIST` take brackets for a pattern: `x[1]` is
    /// `x1` (seen on a home router; vsftpd does it for `LIST`).
    pub patterns: bool,
    /// `RNTO` replaces an existing file.
    pub replaces: bool,
    pub early: Early,
    /// Sent before the 150 of a transfer.
    pub before_preliminary: Vec<u8>,
    /// The 150 of a download, or what is sent in its place.
    pub preliminary: &'static str,
    /// Send replies one byte at a time.
    pub split: bool,
    /// The port in the reply to `EPSV` accepts no connection.
    pub dead_epsv: bool,
    /// After the reply to this verb, send this unasked and close.
    pub last_words: Option<(&'static str, Vec<u8>)>,
    /// Wait this long before every answer, like a network does.
    pub latency: Duration,
    /// `REST` is answered 350 and changes nothing.
    pub ignores_restart: bool,
    /// End the next downloads after so many bytes, with this final reply
    /// (empty for none), over all connections.
    pub cuts: Cuts,
}

impl Default for Behaviour {
    fn default() -> Self {
        Behaviour {
            greeting: b"220 ready\r\n".to_vec(),
            replies: HashMap::new(),
            once: Vec::new(),
            files: HashMap::new(),
            directories: Vec::new(),
            listings: HashMap::new(),
            broken_off: None,
            missing: Missing::Refused,
            unix: false,
            patterns: false,
            replaces: true,
            early: Early::TwoReplies,
            before_preliminary: Vec::new(),
            preliminary: "150 here it comes\r\n",
            split: false,
            dead_epsv: false,
            last_words: None,
            latency: Duration::ZERO,
            ignores_restart: false,
            cuts: Vec::new(),
        }
    }
}

impl Behaviour {
    pub fn reply(mut self, verb: &'static str, raw: &str) -> Self {
        self.replies.insert(verb, raw.as_bytes().to_vec());
        self
    }

    pub fn once(mut self, verb: &'static str, raw: &'static str) -> Self {
        self.once.push((verb, raw));
        self
    }

    pub fn directory(mut self, path: &'static str) -> Self {
        self.directories.push(path);
        self
    }

    pub fn listing(mut self, path: &'static str, data: &[u8]) -> Self {
        self.listings.insert(path, data.to_vec());
        self
    }

    /// Without `MLST` and `MLSD`.
    pub fn list_only(self) -> Self {
        self.reply("FEAT", "211-x\r\n SIZE\r\n211 End\r\n")
            .reply("MLST", "500 what?\r\n")
            .reply("MLSD", "500 what?\r\n")
    }

    pub fn file(mut self, name: &'static str, data: Vec<u8>) -> Self {
        self.files.insert(name, data);
        self
    }
}

/// Files with their content, directories with `None`.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Replies to give once, by verb.
type Once = Vec<(&'static str, &'static str)>;

type Cuts = Vec<(usize, &'static str)>;

/// What reached the server, over all connections.
#[derive(Default)]
struct Counters {
    data_connections: AtomicU64,
    /// Bytes written to data sockets, read by the client or not.
    data_bytes: AtomicU64,
    sessions: Gauge,
    downloads: Gauge,
}

/// How many there are now, and how many there were at most.
#[derive(Default)]
struct Gauge(Mutex<(usize, usize)>);

impl Gauge {
    fn enter(self: &Gauge) -> impl Drop + '_ {
        struct Entered<'a>(&'a Gauge);
        impl Drop for Entered<'_> {
            fn drop(&mut self) {
                self.0.0.lock().unwrap().0 -= 1;
            }
        }
        let mut counts = self.0.lock().unwrap();
        counts.0 += 1;
        counts.1 = counts.1.max(counts.0);
        Entered(self)
    }

    fn most(&self) -> usize {
        self.0.lock().unwrap().1
    }
}

pub struct Fake {
    tree: Arc<Mutex<Tree>>,
    once: Arc<Mutex<Once>>,
    pub address: SocketAddr,
    commands: Arc<Mutex<Vec<String>>>,
    counters: Arc<Counters>,
}

impl Fake {
    pub async fn start(behaviour: Behaviour) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Fake::serve(listener, behaviour)
    }

    pub fn serve(listener: TcpListener, behaviour: Behaviour) -> Fake {
        let mut tree = Tree::from([("/".to_owned(), None)]);
        tree.extend(behaviour.directories.iter().map(|d| (d.to_string(), None)));
        let files = behaviour.files.clone().into_iter();
        tree.extend(files.map(|(name, data)| (name.to_owned(), Some(data))));
        let fake = Fake {
            once: Arc::new(Mutex::new(behaviour.once.clone())),
            tree: Arc::new(Mutex::new(tree)),
            address: listener.local_addr().unwrap(),
            commands: Arc::default(),
            counters: Arc::default(),
        };
        let cuts = Arc::new(Mutex::new(behaviour.cuts.clone()));
        let (commands, counters) = (fake.commands.clone(), fake.counters.clone());
        let (tree, once) = (fake.tree.clone(), fake.once.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, write) = stream.into_split();
                let session = Session {
                    b: behaviour.clone(),
                    read: BufReader::new(read),
                    write,
                    commands: commands.clone(),
                    counters: counters.clone(),
                    cuts: cuts.clone(),
                    passive: None,
                    restart: 0,
                    tree: tree.clone(),
                    once: once.clone(),
                    ascii: true,
                    working: "/".to_owned(),
                    renaming: None,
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

    /// Set [`Behaviour::once`] on a running server.
    pub fn arm(&self, once: Once) {
        *self.once.lock().unwrap() = once;
    }

    /// Whether every reply to give once was given.
    pub fn is_spent(&self) -> bool {
        self.once.lock().unwrap().is_empty()
    }

    /// What is on the server, in order; directories end with a slash.
    pub fn paths(&self) -> Vec<String> {
        let tree = self.tree.lock().unwrap();
        tree.iter()
            .filter(|(path, _)| *path != "/")
            .map(|(path, data)| match data {
                Some(_) => path.clone(),
                None => format!("{path}/"),
            })
            .collect()
    }

    pub fn content(&self, path: &str) -> Vec<u8> {
        self.tree.lock().unwrap()[path].clone().unwrap()
    }

    pub fn data_connections(&self) -> u64 {
        self.counters.data_connections.load(Ordering::SeqCst)
    }

    pub fn data_bytes(&self) -> u64 {
        self.counters.data_bytes.load(Ordering::SeqCst)
    }

    /// The most control connections and downloads there were at a time.
    pub fn most(&self) -> (usize, usize) {
        let counters = &self.counters;
        (counters.sessions.most(), counters.downloads.most())
    }

    pub fn set_file(&self, path: &str, data: Vec<u8>) {
        self.tree
            .lock()
            .unwrap()
            .insert(path.to_owned(), Some(data));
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
    counters: Arc<Counters>,
    cuts: Arc<Mutex<Cuts>>,
    passive: Option<TcpListener>,
    restart: usize,
    tree: Arc<Mutex<Tree>>,
    once: Arc<Mutex<Once>>,
    ascii: bool,
    working: String,
    renaming: Option<String>,
}

/// Why something is refused, as `strerror` says it.
const MISSING: &str = "No such file or directory";
const EXISTS: &str = "File exists";
const NO_DIRECTORY: &str = "Not a directory";
const IS_DIRECTORY: &str = "Is a directory";
const NOT_EMPTY: &str = "Directory not empty";
const DENIED: &str = "Permission denied";

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(slash) => &path[..slash],
    }
}

fn base(path: &str) -> &str {
    &path[path.rfind('/').map_or(0, |slash| slash + 1)..]
}

/// Whether `path` is an entry of `directory`.
fn is_child(directory: &str, path: &str) -> bool {
    path != "/" && path.starts_with('/') && parent(path) == directory
}

fn facts(kind: &str, data: Option<&Vec<u8>>) -> String {
    let size = data.map_or(4096, Vec::len);
    format!("modify=20261218214908;perm=adfrw;size={size};type={kind};UNIX.mode=0644;")
}

impl Session {
    async fn run(mut self) {
        let counters = self.counters.clone();
        let _entered = counters.sessions.enter();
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
        if !self.b.latency.is_zero() {
            tokio::time::sleep(self.b.latency).await;
        }
        if verb == "TYPE" {
            self.ascii = argument == "A";
        }
        if let Some(raw) = self.b.replies.get(verb).cloned() {
            return self.say(&raw).await;
        }
        let once = {
            let mut once = self.once.lock().unwrap();
            let position = once.iter().position(|(v, _)| *v == verb);
            position.map(|position| once.remove(position).1)
        };
        if let Some(raw) = once {
            return self.say(raw.as_bytes()).await;
        }
        let text = match verb {
            "USER" => "331 password please\r\n".to_owned(),
            "PASS" => "230 hello\r\n".to_owned(),
            "ACCT" => "230 hello\r\n".to_owned(),
            "FEAT" => "211-Features:\r\n SIZE\r\n REST STREAM\r\n \
                       MLST type*;size*;modify*;perm;unique*;\r\n211 End\r\n"
                .to_owned(),
            "TYPE" | "NOOP" | "OPTS" => "200 ok\r\n".to_owned(),
            "MLST" | "CWD" | "MKD" | "RMD" | "DELE" | "RNFR" | "RNTO" => {
                match self.tree_command(verb, argument) {
                    Ok(reply) => reply,
                    Err(reason) if self.b.unix => format!("550 {argument}: {reason}\r\n"),
                    Err(_) => "550 Failed.\r\n".to_owned(),
                }
            }
            "MLSD" | "LIST" => return self.list(verb, argument).await,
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
                let digits = argument.bytes().all(|b| b.is_ascii_digit());
                assert!(digits, "REST takes a number, not {argument:?}");
                self.restart = argument.parse().unwrap();
                "350 send RETR\r\n".to_owned()
            }
            "SIZE" => {
                // In `TYPE A` the answer would be another number.
                assert!(!self.ascii, "SIZE is about TYPE I");
                match self.tree.lock().unwrap().get(argument) {
                    Some(Some(data)) => format!("213 {}\r\n", data.len()),
                    _ => "550 no such file\r\n".to_owned(),
                }
            }
            "RETR" => return self.retrieve(argument).await,
            _ => "500 what?\r\n".to_owned(),
        };
        self.say(text.as_bytes()).await
    }

    fn tree_command(&mut self, verb: &str, path: &str) -> Result<String, &'static str> {
        let mut tree = self.tree.lock().unwrap();
        let node = tree.get(path);
        let above = match tree.get(parent(path)) {
            Some(None) => Ok(()),
            Some(Some(_)) => Err(NO_DIRECTORY),
            None => Err(MISSING),
        };
        let ok = "250 ok\r\n".to_owned();
        match (verb, node) {
            ("MLST", Some(_)) if self.b.patterns && path.contains('[') => {
                let other = path.replace(['[', ']'], "");
                let line = match tree.get(&other) {
                    Some(data) => format!(" {} {other}", facts("file", data.as_ref())),
                    None => format!("550 {path}: {MISSING}"),
                };
                Ok(format!("250- x\r\n{line}\r\n250 End\r\n"))
            }
            ("MLST", Some(data)) => {
                let kind = if data.is_some() { "file" } else { "dir" };
                let facts = facts(kind, data.as_ref());
                // Another spelling of the name than the one asked for.
                Ok(format!("250-x\r\n {facts} /.{path}\r\n250 End\r\n"))
            }
            ("CWD", Some(None)) => {
                self.working = path.to_owned();
                // As in RFC 959's own example.
                Ok("200 directory changed\r\n".to_owned())
            }
            ("CWD", Some(_)) => Err(NO_DIRECTORY),
            ("MKD", Some(_)) => Err(EXISTS),
            ("MKD", None) => {
                above?;
                if parent(path) == "/locked" {
                    return Err(DENIED);
                }
                tree.insert(path.to_owned(), None);
                Ok(format!("257 \"{path}\" created\r\n"))
            }
            ("RMD", Some(Some(_))) => Err(NO_DIRECTORY),
            ("DELE", Some(None)) => Err(IS_DIRECTORY),
            ("DELE" | "RMD" | "RNFR", Some(_)) if parent(path) == "/locked" => Err(DENIED),
            ("RMD", Some(None)) if tree.keys().any(|p| is_child(path, p)) => Err(NOT_EMPTY),
            ("DELE" | "RMD", Some(_)) => {
                tree.remove(path);
                Ok(ok)
            }
            ("RNFR", Some(_)) => {
                self.renaming = Some(path.to_owned());
                Ok("350 and now?\r\n".to_owned())
            }
            ("RNTO", node) => {
                let from = self.renaming.take().expect("RNFR comes before RNTO");
                above?;
                match node {
                    Some(None) => return Err(IS_DIRECTORY),
                    Some(Some(_)) if !self.b.replaces => return Err("Already there"),
                    // Refused for a reason that has to do with the source.
                    _ if from.ends_with("stuck") => return Err("Cannot be moved"),
                    _ => {}
                }
                let inside = format!("{from}/");
                let moved: Vec<String> = tree
                    .keys()
                    .filter(|p| **p == from || p.starts_with(&inside))
                    .cloned()
                    .collect();
                for old in moved {
                    let data = tree.remove(&old).unwrap();
                    tree.insert(format!("{path}{}", &old[from.len()..]), data);
                }
                Ok(ok)
            }
            _ => Err(MISSING),
        }
    }

    async fn list(&mut self, verb: &str, argument: &str) -> std::io::Result<()> {
        assert_eq!(self.ascii, verb == "LIST", "{verb} in the wrong type");
        let path = if argument.is_empty() {
            self.working.clone()
        } else if verb == "MLSD" && self.b.patterns {
            argument.replace(['[', ']'], "")
        } else {
            argument.to_owned()
        };
        let tree = self.tree.lock().unwrap().clone();
        let pattern = argument.contains(['[', '*', '?']);
        let mut last = self.b.broken_off.unwrap_or("226 done\r\n").to_owned();
        let mut out = Vec::new();
        let long = |data: &Option<Vec<u8>>, name: &str| {
            let mode = if data.is_some() {
                "-rw-r--r--"
            } else {
                "drwxr-xr-x"
            };
            let size = data.as_ref().map_or(4096, Vec::len);
            format!("{mode}   1 ann      users  {size:>8} Dec 18 21:49 {name}\r\n")
        };
        match (verb, tree.get(&path)) {
            _ if self.b.listings.contains_key(path.as_str()) => {
                out.extend_from_slice(&self.b.listings[path.as_str()]);
            }
            ("LIST", _) if pattern => {}
            (_, Some(None)) => {
                if verb == "MLSD" {
                    out.extend(format!("{} .\r\n", facts("cdir", None)).bytes());
                }
                for (child, data) in tree.iter().filter(|(p, _)| is_child(&path, p)) {
                    let name = base(child);
                    if verb == "LIST" {
                        if !name.starts_with('.') {
                            out.extend(long(data, name).bytes());
                        }
                        continue;
                    }
                    let kind = if data.is_some() { "file" } else { "dir" };
                    out.extend(format!("{} {name}\r\n", facts(kind, data.as_ref())).bytes());
                }
            }
            ("LIST", Some(data)) => {
                let name = if self.b.unix { &path } else { base(&path) };
                out.extend(long(data, name).bytes());
            }
            (_, Some(Some(_))) => return self.say(b"501 a file\r\n").await,
            (_, None) => match self.b.missing {
                Missing::Refused => return self.say(b"550 Failed.\r\n").await,
                Missing::Empty => {}
                Missing::Late => last = format!("450 {path}: {MISSING}\r\n"),
            },
        }
        let Some(listener) = self.passive.take() else {
            std::future::pending::<()>().await;
            return Ok(());
        };
        let (stream, _) = listener.accept().await?;
        // macOS does not take it over from the listener.
        socket2::SockRef::from(&stream).set_send_buffer_size(SEND_BUFFER)?;
        self.counters
            .data_connections
            .fetch_add(1, Ordering::SeqCst);
        self.say(b"150 here it comes\r\n").await?;
        send(stream, &out, &self.counters.data_bytes).await?;
        self.say(last.as_bytes()).await
    }

    async fn listen(&mut self) -> u16 {
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_send_buffer_size(SEND_BUFFER as u32).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let port = listener.local_addr().unwrap().port();
        self.passive = (!self.b.dead_epsv).then_some(listener);
        port
    }

    async fn retrieve(&mut self, name: &str) -> std::io::Result<()> {
        let mut restart = std::mem::take(&mut self.restart);
        if self.b.ignores_restart {
            restart = 0;
        }
        assert!(!self.ascii, "files are transferred in TYPE I");
        let data = self.tree.lock().unwrap().get(name).cloned().flatten();
        let Some(data) = data else {
            return self.say(b"550 no such file\r\n").await;
        };
        if restart > data.len() && self.b.unix {
            return self.say(b"554 Restart offset out of range\r\n").await;
        }
        let cut = {
            let mut cuts = self.cuts.lock().unwrap();
            (!cuts.is_empty()).then(|| cuts.remove(0))
        };
        let counters = self.counters.clone();
        let _entered = counters.downloads.enter();
        let Some(listener) = self.passive.take() else {
            // Like the real ones: wait for a connection that never comes.
            std::future::pending::<()>().await;
            return Ok(());
        };
        let (stream, _) = listener.accept().await?;
        // macOS does not take it over from the listener.
        socket2::SockRef::from(&stream).set_send_buffer_size(SEND_BUFFER)?;
        self.counters
            .data_connections
            .fetch_add(1, Ordering::SeqCst);
        let before = self.b.before_preliminary.clone();
        self.say(&before).await?;
        self.say(self.b.preliminary.as_bytes()).await?;
        let mut rest = data.get(restart..).unwrap_or_default();
        if let Some((len, _)) = cut {
            rest = &rest[..len];
        }
        let sent = send(stream, rest, &counters.data_bytes).await;
        if let Some((_, last)) = cut {
            return self.say(last.as_bytes()).await;
        }
        if sent.is_ok() {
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
async fn send(mut stream: TcpStream, mut data: &[u8], sent: &AtomicU64) -> std::io::Result<()> {
    for size in [1, 1461, 65536].into_iter().cycle() {
        if data.is_empty() {
            break;
        }
        let (piece, rest) = data.split_at(size.min(data.len()));
        stream.write_all(piece).await?;
        sent.fetch_add(piece.len() as u64, Ordering::SeqCst);
        data = rest;
    }
    stream.shutdown().await?;
    // Like vsftpd and ProFTPD: the final reply waits for the client's end.
    stream.read(&mut [0]).await.map(drop)
}
