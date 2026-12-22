//! The connection to an `ssh-agent`: a Unix-domain socket, or on Windows
//! a named pipe, carrying the messages of [`crate::agent`].

use std::fmt;
use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::agent::{self, Reply};

/// A stream to an agent.
trait AgentStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AgentStream for T {}

/// Why a request to the agent failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum AgentError {
    /// The stream to the agent failed.
    Io(io::Error),
    /// The agent answered `SSH_AGENT_FAILURE`: it does not have the key,
    /// or its user said no.
    Refused,
    /// The agent's answer does not parse or is not the answer to the
    /// request. The connection to the agent should be dropped.
    Protocol(String),
    /// The agent's signature cannot be used (it signed with another
    /// algorithm than asked for).
    Unusable(String),
    /// The connection to the agent is out of step: an earlier request
    /// was abandoned before its answer was read (its future was dropped),
    /// failed in the middle, or was answered with something that is not
    /// an answer to it. The next bytes on the stream may belong to that
    /// request, so nothing more is asked on this connection
    /// ([`AgentClient::is_poisoned`]); connect again.
    Poisoned,
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Refused => f.write_str("the agent refused the request"),
            Self::Protocol(message) | Self::Unusable(message) => f.write_str(message),
            Self::Poisoned => f.write_str(
                "the connection to the agent is out of step after an earlier request \
                 that was abandoned or badly answered; it is not used any more",
            ),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<io::Error> for AgentError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<crate::Error> for AgentError {
    fn from(e: crate::Error) -> Self {
        Self::Protocol(e.message().to_owned())
    }
}

/// A key the agent holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentity {
    /// The public key blob, as the agent sent it. It may be of a type
    /// [`crate::keys::PublicKey::from_blob`] refuses (a certificate, a
    /// security key).
    pub key_blob: Vec<u8>,
    /// The key's comment: raw bytes.
    pub comment: Vec<u8>,
}

/// A connection to an `ssh-agent`. One request at a time.
///
/// The protocol has no request numbers: an answer belongs to the request
/// before it. So a request whose answer was not read to its end (the
/// future of [`Self::sign`] or [`Self::identities`] was dropped, the
/// stream failed, the answer was too long or not an answer to the
/// request) leaves the connection **poisoned**: every later call fails
/// with [`AgentError::Poisoned`] instead of taking the old request's
/// answer (another request's signature) for its own.
pub struct AgentClient {
    stream: Box<dyn AgentStream>,
    /// The reply being read; reused.
    reply: Vec<u8>,
    /// Set before a request is written, cleared when its answer has been
    /// read whole and is one the request can have.
    poisoned: bool,
}

/// How long [`AgentClient::connect`] waits, on Windows, for a named pipe
/// whose instances are all busy (`ERROR_PIPE_BUSY`) before it gives up.
#[cfg(windows)]
const PIPE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long it sleeps between two tries.
#[cfg(windows)]
const PIPE_BUSY_RETRY: std::time::Duration = std::time::Duration::from_millis(50);
/// `ERROR_PIPE_BUSY`: "All pipe instances are busy."
#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;

impl fmt::Debug for AgentClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentClient").finish_non_exhaustive()
    }
}

impl AgentClient {
    /// Connects to the agent at `path`: a Unix-domain socket (the value
    /// of `SSH_AUTH_SOCK`).
    #[cfg(unix)]
    pub async fn connect(path: &Path) -> io::Result<Self> {
        let stream = tokio::net::UnixStream::connect(path).await?;
        Ok(Self::from_stream(stream))
    }

    /// Connects to the agent at `path`: a named pipe (OpenSSH for
    /// Windows listens on `\\.\pipe\openssh-ssh-agent`).
    ///
    /// A pipe server takes one client per instance, and the agent makes
    /// the next instance only after it has accepted a client: a second
    /// client in that moment gets `ERROR_PIPE_BUSY`. That is tried again
    /// for up to five seconds (what `WaitNamedPipe` is for; a sleep does
    /// the same without a blocking call); the error after that, and every
    /// other error at once, is returned.
    #[cfg(windows)]
    pub async fn connect(path: &Path) -> io::Result<Self> {
        let deadline = tokio::time::Instant::now() + PIPE_BUSY_TIMEOUT;
        loop {
            match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
                Ok(stream) => return Ok(Self::from_stream(stream)),
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY)
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(PIPE_BUSY_RETRY).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// There is no agent transport on this system.
    #[cfg(not(any(unix, windows)))]
    pub async fn connect(_path: &Path) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no ssh-agent transport on this system",
        ))
    }

    /// An agent reached over a stream the caller opened.
    pub fn from_stream(stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Self {
        Self {
            stream: Box::new(stream),
            reply: Vec::new(),
            poisoned: false,
        }
    }

    /// Whether the connection is out of step and refuses every request
    /// ([`AgentError::Poisoned`]): drop it, and connect again if the
    /// agent is still wanted.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Sends one framed request and reads the reply's body into
    /// `self.reply`. The length is checked against
    /// [`agent::MAX_REPLY_LEN`] before anything is allocated for it.
    ///
    /// The connection is poisoned from before the first byte is written:
    /// the caller clears that when the reply is one the request can
    /// have. Every other way out of here (an error, the future dropped
    /// at an `await`) leaves it set.
    async fn round_trip(&mut self, request: &[u8]) -> Result<(), AgentError> {
        if self.poisoned {
            return Err(AgentError::Poisoned);
        }
        self.poisoned = true;
        self.stream.write_all(request).await?;
        self.stream.flush().await?;
        let mut header = [0u8; 4];
        self.stream.read_exact(&mut header).await?;
        let len = agent::reply_len(header)?;
        self.reply.clear();
        self.reply.resize(len, 0);
        self.stream.read_exact(&mut self.reply).await?;
        Ok(())
    }

    /// The keys the agent holds, in its order.
    pub async fn identities(&mut self) -> Result<Vec<AgentIdentity>, AgentError> {
        self.round_trip(&agent::request_identities()).await?;
        match Reply::parse(&self.reply)? {
            Reply::Identities(identities) => {
                self.poisoned = false;
                Ok(identities
                    .map(|identity| AgentIdentity {
                        key_blob: identity.key_blob.to_vec(),
                        comment: identity.comment.to_vec(),
                    })
                    .collect())
            }
            Reply::Failure => {
                self.poisoned = false;
                Err(AgentError::Refused)
            }
            // Possibly the answer to another request: out of step.
            _ => Err(AgentError::Protocol(
                "the agent's answer is not a list of keys".to_owned(),
            )),
        }
    }

    /// Asks the agent to sign `data` with the key `key_blob`; `flags`
    /// selects the hash of an RSA signature ([`agent::signature_flags`]).
    /// Returns the signature as authentication sends it (`string
    /// algorithm, string blob`).
    pub async fn sign(
        &mut self,
        key_blob: &[u8],
        data: &[u8],
        flags: u32,
    ) -> Result<Vec<u8>, AgentError> {
        let request = agent::sign_request(key_blob, data, flags)?;
        self.round_trip(&request).await?;
        match Reply::parse(&self.reply)? {
            Reply::Signature(signature) => {
                self.poisoned = false;
                Ok(signature.to_vec())
            }
            Reply::Failure => {
                self.poisoned = false;
                Err(AgentError::Refused)
            }
            // Possibly the answer to another request: out of step.
            _ => Err(AgentError::Protocol(
                "the agent's answer is not a signature".to_owned(),
            )),
        }
    }
}
