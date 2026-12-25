//! Shared by the `transport_*` tests: a real OpenSSH server started
//! without root, a blocking pump that drives a `Transport` over a socket,
//! and a scripted server for what a real one never does.
// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use fsfast_ssh::kex::ecdh::EcdhClient;
use fsfast_ssh::kex::{self, KeyDeriver, KeyUse, Method, Transcript};
use fsfast_ssh::keys::PrivateKey;
use fsfast_ssh::transport::codec::{Opened, Opener, Sealer};
use fsfast_ssh::transport::{
    Cipher, Config, Event, Mac, Transport, TransportError, TransportErrorKind, msg,
};
use fsfast_ssh::wire::{self, Reader};

// ----- small helpers ------------------------------------------------------

pub fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|n| (*n).to_owned()).collect()
}

pub fn put_names(out: &mut Vec<u8>, list: &str) {
    wire::put_string(out, list.as_bytes()).unwrap();
}

/// An event with its bytes copied, so that the transport can be used
/// while the test looks at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ev {
    PreIdent(Vec<u8>),
    HostKey(Vec<u8>, &'static str),
    KexDone,
    ExtInfo,
    Payload(u32, Vec<u8>),
    Debug(bool, Vec<u8>),
    Unimplemented(u32),
}

pub fn own(event: Event<'_>) -> Ev {
    match event {
        Event::PreIdentificationLine(line) => Ev::PreIdent(line.to_vec()),
        Event::HostKey { key, algorithm } => Ev::HostKey(key.to_vec(), algorithm),
        Event::KexDone => Ev::KexDone,
        Event::ExtInfo => Ev::ExtInfo,
        Event::Payload { sequence, payload } => Ev::Payload(sequence, payload.to_vec()),
        Event::Debug {
            always_display,
            message,
        } => Ev::Debug(always_display, message.to_vec()),
        Event::Unimplemented { sequence } => Ev::Unimplemented(sequence),
    }
}

/// `byte SSH_MSG_SERVICE_REQUEST, string "ssh-userauth"`.
pub fn service_request() -> Vec<u8> {
    let mut out = vec![msg::SERVICE_REQUEST];
    wire::put_string(&mut out, b"ssh-userauth").unwrap();
    out
}

// ----- a real OpenSSH server ----------------------------------------------

static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

/// A directory that is removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("fsfast-ssh-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SSHD: &str = "/usr/sbin/sshd";

/// Whether the tests against OpenSSH can run here. Says why not, loudly:
/// a test that returns early passes, and nothing else tells the reader
/// that it proved nothing.
///
/// On a Linux CI runner (`CI` is set, as GitHub Actions sets it) a
/// missing OpenSSH is a failure and not a skip: those runners have sshd,
/// and these tests ran there before, so its absence means the tests
/// stopped running without anybody deciding that. Not so on macOS and
/// Windows: a macOS runner need not have Remote Login's sshd binary where
/// we look, and Windows has no `/usr/sbin`.
pub fn sshd_available() -> bool {
    let ok = Path::new(SSHD).exists()
        && Command::new("ssh-keygen")
            .arg("-?")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok();
    if !ok {
        let test = std::thread::current().name().unwrap_or("a test").to_owned();
        let must_run = cfg!(target_os = "linux") && std::env::var_os("CI").is_some();
        assert!(
            !must_run,
            "{test}: {SSHD} or ssh-keygen is missing on a Linux CI runner: the tests against \
             OpenSSH would pass without running"
        );
        eprintln!(
            "\n*** SKIPPED: {test} did not run: {SSHD} or ssh-keygen is not available on \
             this system. Nothing was tested. ***\n"
        );
    }
    ok
}

/// The name of the user the tests run as, for a login at the test
/// server: `USER`, then `LOGNAME` (POSIX names that one; a container or a
/// CI step may set neither), then what `id -un` prints.
pub fn current_user() -> String {
    for name in ["USER", "LOGNAME"] {
        if let Ok(user) = std::env::var(name)
            && !user.is_empty()
        {
            return user;
        }
    }
    let output = Command::new("id")
        .arg("-un")
        .output()
        .expect("USER and LOGNAME are not set and `id -un` cannot be run");
    let user = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert!(
        output.status.success() && !user.is_empty(),
        "USER and LOGNAME are not set and `id -un` gave no name"
    );
    user
}

/// What the test server is told to do.
#[derive(Debug, Clone)]
pub struct SshdOptions {
    /// `ssh-keygen -t` and `-b` of the one host key.
    pub host_key_type: &'static str,
    pub host_key_bits: Option<u32>,
    pub kex: Option<String>,
    pub ciphers: Option<String>,
    pub macs: Option<String>,
    pub host_key_algorithms: Option<String>,
    pub compression: bool,
    pub rekey_limit: Option<&'static str>,
    /// Further lines of `sshd_config`, each ending in a line break.
    pub extra: String,
}

impl Default for SshdOptions {
    fn default() -> Self {
        Self {
            host_key_type: "ed25519",
            host_key_bits: None,
            kex: None,
            ciphers: None,
            macs: None,
            host_key_algorithms: None,
            compression: false,
            rekey_limit: None,
            extra: String::new(),
        }
    }
}

/// An `sshd -D` of the current user on a free port of 127.0.0.1, killed
/// and cleaned up when dropped. It accepts the user's login with the key
/// in `client_key`.
pub struct Sshd {
    pub port: u16,
    pub dir: std::sync::Arc<TempDir>,
    child: Child,
}

fn keygen(path: &Path, key_type: &str, bits: Option<u32>) {
    let mut command = Command::new("ssh-keygen");
    command
        .args(["-q", "-N", "", "-t", key_type, "-f"])
        .arg(path);
    if let Some(bits) = bits {
        command.args(["-b", &bits.to_string()]);
    }
    let status = command.status().unwrap();
    assert!(status.success(), "ssh-keygen -t {key_type} failed");
}

impl Sshd {
    /// Starts the server, or returns `None` (after printing why) when
    /// OpenSSH is not installed. A server that is installed and does not
    /// start is a failure, not a skip: a skip would pass every test of
    /// this file without running it (code review 2026-12-22, item C).
    pub fn start(options: &SshdOptions) -> Option<Self> {
        if !sshd_available() {
            return None;
        }
        let dir = TempDir::new("sshd");
        let host_key = dir.0.join("host_key");
        keygen(&host_key, options.host_key_type, options.host_key_bits);
        let client_key = dir.0.join("client_key");
        keygen(&client_key, "ed25519", None);
        std::fs::copy(dir.0.join("client_key.pub"), dir.0.join("authorized_keys")).unwrap();

        // The port is free when we ask and is not ours until sshd binds it:
        // tests run in parallel and Linux hands a just-released port to the
        // next caller, so two servers can be given the same one. The loser
        // exits ("Address already in use") while a connection to the port
        // still succeeds, against the other test's server. So readiness is
        // this server's own log line, and a server that exits is started
        // again on another port.
        let dir = std::sync::Arc::new(dir);
        let mut last_log = String::new();
        for _attempt in 0..8 {
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let mut config = format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nUsePAM no\n\
                 StrictModes no\nAuthorizedKeysFile {}\nPubkeyAuthentication yes\n\
                 PasswordAuthentication no\nKbdInteractiveAuthentication no\nLogLevel DEBUG1\n\
                 MaxStartups 100\nSubsystem sftp internal-sftp\n",
                host_key.display(),
                dir.0.join("pid").display(),
                dir.0.join("authorized_keys").display(),
            );
            let mut option = |name: &str, value: &Option<String>| {
                if let Some(value) = value {
                    config.push_str(&format!("{name} {value}\n"));
                }
            };
            option("KexAlgorithms", &options.kex);
            option("Ciphers", &options.ciphers);
            option("MACs", &options.macs);
            option("HostKeyAlgorithms", &options.host_key_algorithms);
            option("RekeyLimit", &options.rekey_limit.map(str::to_owned));
            config.push_str(&options.extra);
            config.push_str(if options.compression {
                "Compression yes\n"
            } else {
                "Compression no\n"
            });
            let config_path = dir.0.join("sshd_config");
            std::fs::write(&config_path, config).unwrap();
            let log = std::fs::File::create(dir.0.join("sshd.log")).unwrap();
            let child = Command::new(SSHD)
                .args(["-D", "-e", "-f"])
                .arg(&config_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log)
                .spawn();
            let child = child.unwrap_or_else(|e| panic!("{SSHD} could not be started: {e}"));
            let mut sshd = Self {
                port,
                dir: dir.clone(),
                child,
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if sshd.log().contains("Server listening on") {
                    return Some(sshd);
                }
                if sshd.child.try_wait().unwrap().is_some() {
                    // Lost the port to another server: try the next one.
                    break;
                }
                assert!(
                    Instant::now() <= deadline,
                    "sshd did not start as this user in 10 s: {}",
                    sshd.log()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            last_log = sshd.log();
        }
        panic!("sshd exited in each of eight attempts to start it; the last said: {last_log}");
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.0.join("sshd.log")).unwrap_or_default()
    }

    /// The key the server accepts for the current user.
    pub fn client_key(&self) -> PrivateKey {
        let bytes = std::fs::read(self.dir.0.join("client_key")).unwrap();
        PrivateKey::from_bytes(&bytes, None).unwrap()
    }

    /// The server's host key as its `.pub` file has it.
    pub fn host_public_key_blob(&self) -> Vec<u8> {
        let line = std::fs::read_to_string(self.dir.0.join("host_key.pub")).unwrap();
        let (key, _) = fsfast_ssh::keys::PublicKey::from_openssh_line(&line).unwrap();
        key.blob().to_vec()
    }

    pub fn connect(&self, config: Config) -> Conn {
        let tcp = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        tcp.set_nodelay(true).unwrap();
        Conn {
            ssh: Transport::new(config, Instant::now()).unwrap(),
            tcp,
            host_keys: Vec::new(),
            reject_host_key: false,
            now: Instant::now(),
            kex_done: 0,
        }
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A transport and its socket, driven by blocking reads and writes.
pub struct Conn {
    pub ssh: Transport,
    pub tcp: TcpStream,
    /// Every host key the transport asked about.
    pub host_keys: Vec<(Vec<u8>, &'static str)>,
    pub reject_host_key: bool,
    /// The time given to the transport; a test may move it forward.
    pub now: Instant,
    /// How many key exchanges completed.
    pub kex_done: usize,
}

/// Why the pump stopped without what the test waited for.
#[derive(Debug)]
pub enum PumpError {
    Transport(TransportError),
    /// The server closed the connection.
    Eof,
}

impl Conn {
    pub fn flush(&mut self) {
        while !self.ssh.output().is_empty() {
            match self.tcp.write(self.ssh.output()) {
                Ok(n) => self.ssh.consume_output(n),
                // The server may be gone already; the read will tell.
                Err(_) => {
                    let n = self.ssh.output().len();
                    self.ssh.consume_output(n);
                }
            }
        }
    }

    /// Runs the connection until `on_event` returns a value. Host keys
    /// are accepted (and recorded) unless `reject_host_key` is set.
    pub fn run_until<T>(
        &mut self,
        mut on_event: impl FnMut(&mut Transport, &Ev) -> Option<T>,
    ) -> Result<T, PumpError> {
        loop {
            self.flush();
            loop {
                let event = match self.ssh.poll_event(self.now) {
                    Ok(Some(event)) => own(event),
                    Ok(None) => break,
                    Err(e) => {
                        self.flush();
                        return Err(PumpError::Transport(e));
                    }
                };
                if let Ev::HostKey(key, algorithm) = &event {
                    self.host_keys.push((key.clone(), algorithm));
                    if self.reject_host_key {
                        let e = self.ssh.reject_host_key("the test does not know this key");
                        self.flush();
                        return Err(PumpError::Transport(e));
                    }
                    self.ssh.accept_host_key().unwrap();
                }
                if event == Ev::KexDone {
                    self.kex_done += 1;
                }
                if let Some(value) = on_event(&mut self.ssh, &event) {
                    self.flush();
                    return Ok(value);
                }
            }
            self.flush();
            let n = match self.tcp.read(self.ssh.recv_buf()) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => 0,
                // A signal, not the server; a read with a time limit returns
                // on one even where others are restarted (signal(7)).
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("reading from the server: {e}"),
            };
            if n == 0 {
                return Err(PumpError::Eof);
            }
            self.ssh.received(n);
        }
    }

    /// Runs until the first key exchange is done.
    pub fn handshake(&mut self) -> Result<(), PumpError> {
        self.run_until(|_, event| (*event == Ev::KexDone).then_some(()))
    }

    /// Sends a payload and waits for the next payload from the server
    /// whose message number is one of `numbers`.
    pub fn request(&mut self, payload: &[u8], numbers: &[u8]) -> Result<Vec<u8>, PumpError> {
        self.ssh.send_payload(payload).unwrap();
        self.run_until(|_, event| match event {
            Ev::Payload(_, payload) if numbers.contains(&payload[0]) => Some(payload.clone()),
            _ => None,
        })
    }

    /// `SSH_MSG_SERVICE_REQUEST` for `ssh-userauth` and its accept.
    pub fn request_userauth_service(&mut self) -> Result<(), PumpError> {
        let reply = self.request(&service_request(), &[msg::SERVICE_ACCEPT])?;
        let mut r = Reader::new(&reply[1..]);
        assert_eq!(r.string().unwrap(), b"ssh-userauth");
        assert!(r.is_empty());
        Ok(())
    }

    /// Public key authentication of the current user (RFC 4252, section
    /// 7), enough of it for the tests that need an authenticated
    /// connection: one signed request, and `SSH_MSG_USERAUTH_SUCCESS`.
    pub fn authenticate(&mut self, key: &PrivateKey) -> Result<(), PumpError> {
        self.request_userauth_service()?;
        let user = current_user();
        let algorithm = key.algorithm().signature_algorithms()[0];
        let mut request = vec![50];
        wire::put_string(&mut request, user.as_bytes()).unwrap();
        wire::put_string(&mut request, b"ssh-connection").unwrap();
        wire::put_string(&mut request, b"publickey").unwrap();
        request.push(1);
        wire::put_string(&mut request, algorithm.as_bytes()).unwrap();
        wire::put_string(&mut request, key.public_key().blob()).unwrap();
        let mut signed = Vec::new();
        wire::put_string(&mut signed, self.ssh.session_id().unwrap()).unwrap();
        signed.extend_from_slice(&request);
        let signature = key.sign(algorithm, &signed).unwrap();
        wire::put_string(&mut request, &signature).unwrap();
        let reply = self.request(&request, &[51, 52])?;
        assert_eq!(reply, [52], "authentication failed: {reply:?}");
        Ok(())
    }

    /// A `keepalive@openssh.com` global request that wants a reply: the
    /// server answers with `SSH_MSG_REQUEST_FAILURE` (82). Usable after
    /// authentication.
    pub fn keepalive(&mut self) -> Result<(), PumpError> {
        let mut request = vec![80];
        wire::put_string(&mut request, b"keepalive@openssh.com").unwrap();
        request.push(1);
        let reply = self.request(&request, &[81, 82])?;
        assert_eq!(reply, [82]);
        Ok(())
    }
}

// ----- a scripted server --------------------------------------------------

/// The name-lists of the scripted server's `SSH_MSG_KEXINIT`.
#[derive(Debug, Clone)]
pub struct ServerLists {
    pub kex: String,
    pub host_key: String,
    pub cipher_c2s: String,
    pub cipher_s2c: String,
    pub mac_c2s: String,
    pub mac_s2c: String,
    pub compression_c2s: String,
    pub compression_s2c: String,
    pub first_kex_packet_follows: bool,
}

impl Default for ServerLists {
    fn default() -> Self {
        Self {
            kex: "curve25519-sha256,kex-strict-s-v00@openssh.com".into(),
            host_key: "ssh-ed25519".into(),
            cipher_c2s: "aes128-gcm@openssh.com".into(),
            cipher_s2c: "aes128-gcm@openssh.com".into(),
            mac_c2s: "hmac-sha2-256".into(),
            mac_s2c: "hmac-sha2-256".into(),
            compression_c2s: "none".into(),
            compression_s2c: "none".into(),
            first_kex_packet_follows: false,
        }
    }
}

impl ServerLists {
    pub fn not_strict() -> Self {
        Self {
            kex: "curve25519-sha256".into(),
            ..Self::default()
        }
    }

    pub fn payload(&self) -> Vec<u8> {
        let mut out = vec![msg::KEXINIT];
        out.extend_from_slice(&[0x5a; 16]);
        for list in [
            &self.kex,
            &self.host_key,
            &self.cipher_c2s,
            &self.cipher_s2c,
            &self.mac_c2s,
            &self.mac_s2c,
            &self.compression_c2s,
            &self.compression_s2c,
        ] {
            put_names(&mut out, list);
        }
        out.extend_from_slice(&[0; 8]);
        out.push(u8::from(self.first_kex_packet_follows));
        out.extend_from_slice(&[0; 4]);
        out
    }
}

/// The fields of a client's `SSH_MSG_KEXINIT` as lists of names.
pub fn kexinit_lists(payload: &[u8]) -> Vec<Vec<String>> {
    let mut r = Reader::new(payload);
    assert_eq!(r.u8().unwrap(), msg::KEXINIT);
    r.take(16).unwrap();
    (0..10)
        .map(|_| {
            let list = String::from_utf8(r.string().unwrap().to_vec()).unwrap();
            if list.is_empty() {
                Vec::new()
            } else {
                list.split(',').map(str::to_owned).collect()
            }
        })
        .collect()
}

/// The server's side of the binary packet protocol and of a
/// curve25519-sha256 key exchange with an Ed25519 host key, with every
/// step under the test's control. It uses the crate's own `Sealer` and
/// `Opener` with the server's keys: what it proves is the state machine,
/// not the ciphers (those are proved against OpenSSH and the mirror
/// decoder of `transport_codec.rs`).
pub struct Server {
    pub lists: ServerLists,
    pub identification: Vec<u8>,
    pub host_key: PrivateKey,
    /// The signature algorithm the host key signs H with
    /// (`ssh-ed25519` unless a test sets another with its key).
    pub host_key_algorithm: &'static str,
    /// The method the server computes with (`curve25519-sha256` unless a
    /// test sets another ECDH method; the lists must lead to it).
    pub method: Method,
    /// Presented as K_S in place of the host key's own blob, in the reply
    /// and in H alike, so that the blob is the only thing wrong.
    pub presented_host_key: Option<Vec<u8>>,
    pub sealer: Sealer,
    pub opener: Opener,
    pub send_sequence: u32,
    pub recv_sequence: u32,
    /// Whether sequence numbers are reset at NEWKEYS.
    pub strict: bool,
    pub session_id: Option<Vec<u8>>,
    pub client_identification: Option<Vec<u8>>,
    inbuf: Vec<u8>,
    /// The keys of a finished exchange that are not in use yet.
    pub pending_sealer: Option<Sealer>,
    pub pending_opener: Option<Opener>,
    /// Compression of each direction as negotiated ("none", "zlib").
    pub compressor: Option<fsfast_deflate::ssh::SshCompressor>,
    pub decompressor: Option<fsfast_deflate::ssh::SshDecompressor>,
    /// Flip a bit of the signature in the next reply.
    pub corrupt_signature: bool,
}

pub fn test_key(name: &str) -> PrivateKey {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/keys")
        .join(name);
    PrivateKey::from_bytes(&std::fs::read(path).unwrap(), None).unwrap()
}

impl Server {
    pub fn new(lists: ServerLists) -> Self {
        Self {
            strict: lists.kex.contains("kex-strict-s-v00@openssh.com"),
            lists,
            identification: b"SSH-2.0-scripted_1.0".to_vec(),
            host_key: test_key("openssh_ed25519"),
            host_key_algorithm: "ssh-ed25519",
            method: Method::Curve25519Sha256,
            presented_host_key: None,
            sealer: Sealer::clear(),
            opener: Opener::clear(),
            send_sequence: 0,
            recv_sequence: 0,
            session_id: None,
            client_identification: None,
            inbuf: Vec::new(),
            pending_sealer: None,
            pending_opener: None,
            compressor: None,
            decompressor: None,
            corrupt_signature: false,
        }
    }

    /// One packet on the wire for `payload`, with the keys in force.
    pub fn packet(&mut self, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 5];
        match &mut self.compressor {
            Some(c) => c.compress(payload, &mut out).unwrap(),
            None => out.extend_from_slice(payload),
        }
        let padding = vec![0x77; self.sealer.padding_len(out.len() - 5)];
        self.sealer
            .seal(&mut out, 0, self.send_sequence, &padding)
            .unwrap();
        self.send_sequence = self.send_sequence.wrapping_add(1);
        out
    }

    /// Takes bytes from the client and returns the payloads of the
    /// packets that are complete. The identification line comes first.
    pub fn read(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.inbuf.extend_from_slice(bytes);
        if self.client_identification.is_none() {
            let Some(end) = self.inbuf.iter().position(|b| *b == b'\n') else {
                return Vec::new();
            };
            assert_eq!(self.inbuf[end - 1], b'\r');
            self.client_identification = Some(self.inbuf[..end - 1].to_vec());
            self.inbuf.drain(..=end);
        }
        let mut payloads = Vec::new();
        loop {
            match self
                .opener
                .open(&mut self.inbuf, self.recv_sequence, 1 << 20)
                .expect("the client's packet opens")
            {
                Opened::NeedMore(_) => return payloads,
                Opened::Packet { wire_len, payload } => {
                    self.recv_sequence = self.recv_sequence.wrapping_add(1);
                    let mut payload = self.inbuf[payload].to_vec();
                    self.inbuf.drain(..wire_len);
                    if let Some(d) = &mut self.decompressor {
                        let mut out = Vec::new();
                        d.decompress(&payload, &mut out, 1 << 20).unwrap();
                        payload = out;
                    }
                    if payload[0] == msg::NEWKEYS {
                        self.switch_in();
                    }
                    payloads.push(payload);
                }
            }
        }
    }

    /// The reply to the client's `SSH_MSG_KEX_ECDH_INIT`: computes K and
    /// H, signs H and derives the keys, which wait in `pending_*`.
    pub fn ecdh_reply(
        &mut self,
        client_kexinit: &[u8],
        server_kexinit: &[u8],
        init: &[u8],
    ) -> Vec<u8> {
        let mut r = Reader::new(init);
        assert_eq!(r.u8().unwrap(), 30);
        let q_c = r.string().unwrap().to_vec();
        // ECDH is the same computation on both sides.
        let hash = self.method.hash();
        let ours = EcdhClient::new(self.method).unwrap();
        let q_s = ours.public_key().to_vec();
        let k = ours.finish(&q_c).unwrap();
        let host_key = self
            .presented_host_key
            .clone()
            .unwrap_or_else(|| self.host_key.public_key().blob().to_vec());
        let transcript = Transcript {
            client_id: self.client_identification.as_ref().unwrap(),
            server_id: &self.identification,
            client_kexinit,
            server_kexinit,
            host_key: &host_key,
        };
        let h = kex::exchange_hash(hash, &transcript, &q_c, &q_s, &k).unwrap();
        let session_id = self
            .session_id
            .get_or_insert_with(|| h.as_bytes().to_vec())
            .clone();
        let mut signature = self
            .host_key
            .sign(self.host_key_algorithm, h.as_bytes())
            .unwrap();
        if self.corrupt_signature {
            *signature.last_mut().unwrap() ^= 1;
        }

        let lists = self.lists.clone();
        let first = |list: &str| list.split(',').next().unwrap().to_owned();
        let deriver = KeyDeriver::new(hash, k.encoded(), h.as_bytes());
        let derive = |key_use, len: usize| {
            if len == 0 {
                Vec::new()
            } else {
                deriver
                    .derive(key_use, &session_id, len)
                    .unwrap()
                    .as_bytes()
                    .to_vec()
            }
        };
        let c2s = Cipher::from_name(&first(&lists.cipher_c2s)).unwrap();
        let s2c = Cipher::from_name(&first(&lists.cipher_s2c)).unwrap();
        let mac_c2s = (!c2s.is_aead()).then(|| Mac::from_name(&first(&lists.mac_c2s)).unwrap());
        let mac_s2c = (!s2c.is_aead()).then(|| Mac::from_name(&first(&lists.mac_s2c)).unwrap());
        self.pending_opener = Some(
            Opener::new(
                c2s,
                mac_c2s,
                &derive(KeyUse::EncryptionClientToServer, c2s.key_len()),
                &derive(KeyUse::IvClientToServer, c2s.iv_len()),
                &derive(
                    KeyUse::IntegrityClientToServer,
                    mac_c2s.map_or(0, Mac::key_len),
                ),
            )
            .unwrap(),
        );
        self.pending_sealer = Some(
            Sealer::new(
                s2c,
                mac_s2c,
                &derive(KeyUse::EncryptionServerToClient, s2c.key_len()),
                &derive(KeyUse::IvServerToClient, s2c.iv_len()),
                &derive(
                    KeyUse::IntegrityServerToClient,
                    mac_s2c.map_or(0, Mac::key_len),
                ),
            )
            .unwrap(),
        );

        let mut reply = vec![31];
        wire::put_string(&mut reply, &host_key).unwrap();
        wire::put_string(&mut reply, &q_s).unwrap();
        wire::put_string(&mut reply, &signature).unwrap();
        reply
    }

    /// The `SSH_MSG_NEWKEYS` packet, after which the server sends with
    /// the new keys.
    pub fn newkeys(&mut self) -> Vec<u8> {
        let packet = self.packet(&[msg::NEWKEYS]);
        self.sealer = self.pending_sealer.take().expect("an exchange finished");
        if self.strict {
            self.send_sequence = 0;
        }
        self.compressor = (self.lists.compression_s2c.split(',').next() == Some("zlib"))
            .then(|| fsfast_deflate::ssh::SshCompressor::new(fsfast_deflate::Level::DEFAULT));
        packet
    }

    fn switch_in(&mut self) {
        self.opener = self.pending_opener.take().expect("an exchange finished");
        if self.strict {
            self.recv_sequence = 0;
        }
        self.decompressor = (self.lists.compression_c2s.split(',').next() == Some("zlib"))
            .then(fsfast_deflate::ssh::SshDecompressor::new);
    }
}

/// A client transport and a scripted server, joined in memory.
pub struct Pipe {
    pub client: Transport,
    pub server: Server,
    pub now: Instant,
    /// The payloads of the two KEXINITs of the exchange in progress.
    pub client_kexinit: Vec<u8>,
    pub server_kexinit: Vec<u8>,
    /// Accept host keys when they are asked about.
    pub accept: bool,
}

pub fn expect_error(
    result: Result<Vec<Ev>, TransportError>,
    kind: TransportErrorKind,
) -> TransportError {
    match result {
        Err(e) if e.kind() == kind => e,
        other => panic!("expected {kind:?}, got {other:?}"),
    }
}

impl Pipe {
    pub fn new(config: Config, lists: ServerLists) -> Self {
        let now = Instant::now();
        Self {
            client: Transport::new(config, now).unwrap(),
            server: Server::new(lists),
            now,
            client_kexinit: Vec::new(),
            server_kexinit: Vec::new(),
            accept: true,
        }
    }

    /// Moves what the client wants to send to the server; returns the
    /// payloads.
    pub fn client_sent(&mut self) -> Vec<Vec<u8>> {
        let bytes = self.client.output().to_vec();
        self.client.consume_output(bytes.len());
        self.server.read(&bytes)
    }

    /// What the client would send, without the server reading it.
    pub fn take_client_output(&mut self) -> Vec<u8> {
        let bytes = self.client.output().to_vec();
        self.client.consume_output(bytes.len());
        bytes
    }

    /// Gives bytes to the client and collects its events.
    pub fn deliver(&mut self, mut bytes: &[u8]) -> Result<Vec<Ev>, TransportError> {
        let mut events = Vec::new();
        loop {
            let taken = self.client.feed(bytes);
            bytes = &bytes[taken..];
            let mut any = false;
            while let Some(event) = self.client.poll_event(self.now)? {
                any = true;
                let event = own(event);
                if matches!(event, Ev::HostKey(..)) && self.accept {
                    self.client.accept_host_key()?;
                }
                events.push(event);
            }
            if bytes.is_empty() && !any {
                return Ok(events);
            }
            assert!(taken > 0 || any, "the client takes no more bytes");
        }
    }

    /// One packet from the server to the client.
    pub fn send(&mut self, payload: &[u8]) -> Result<Vec<Ev>, TransportError> {
        let packet = self.server.packet(payload);
        self.deliver(&packet)
    }

    /// The server's identification line and its KEXINIT; the client's
    /// KEXINIT and ECDH init are read. Returns the client's init payload.
    pub fn exchange_kexinit(&mut self) -> Result<Vec<u8>, TransportError> {
        let mut bytes = self.server.identification.clone();
        bytes.extend_from_slice(b"\r\n");
        self.deliver(&bytes)?;
        self.kexinit_only()
    }

    /// As `exchange_kexinit`, for a key exchange after the first: no
    /// identification line. The client's KEXINIT must be out or come out
    /// in answer.
    pub fn kexinit_only(&mut self) -> Result<Vec<u8>, TransportError> {
        let mut from_client = self.client_sent();
        self.server_kexinit = self.server.lists.payload();
        let packet = self.server.packet(&self.server_kexinit.clone());
        self.deliver(&packet)?;
        from_client.extend(self.client_sent());
        let kexinit = from_client
            .iter()
            .position(|p| p[0] == msg::KEXINIT)
            .expect("the client sent KEXINIT");
        self.client_kexinit = from_client[kexinit].clone();
        let init = from_client
            .iter()
            .find(|p| p[0] == 30)
            .expect("the client sent its init")
            .clone();
        Ok(init)
    }

    /// The reply and NEWKEYS from the server; the client's NEWKEYS is
    /// read. Returns the client's events.
    pub fn finish_kex(&mut self, init: &[u8]) -> Result<Vec<Ev>, TransportError> {
        let reply = self.server.ecdh_reply(
            &self.client_kexinit.clone(),
            &self.server_kexinit.clone(),
            init,
        );
        let mut events = self.send(&reply)?;
        let newkeys = self.server.newkeys();
        events.extend(self.deliver(&newkeys)?);
        self.client_sent();
        Ok(events)
    }

    /// The whole first key exchange.
    pub fn handshake(&mut self) -> Result<Vec<Ev>, TransportError> {
        let init = self.exchange_kexinit()?;
        self.finish_kex(&init)
    }

    /// A whole key exchange after the first, started by the server.
    pub fn server_rekey(&mut self) -> Result<Vec<Ev>, TransportError> {
        let init = self.kexinit_only()?;
        self.finish_kex(&init)
    }
}

/// A pipe after a successful first key exchange with the default lists.
pub fn connected(config: Config, lists: ServerLists) -> Pipe {
    let mut pipe = Pipe::new(config, lists);
    let events = pipe.handshake().unwrap();
    assert!(events.contains(&Ev::KexDone), "{events:?}");
    pipe
}
