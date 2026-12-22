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
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Refused => f.write_str("the agent refused the request"),
            Self::Protocol(message) | Self::Unusable(message) => f.write_str(message),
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
pub struct AgentClient {
    stream: Box<dyn AgentStream>,
    /// The reply being read; reused.
    reply: Vec<u8>,
}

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
    #[cfg(windows)]
    pub async fn connect(path: &Path) -> io::Result<Self> {
        let stream = tokio::net::windows::named_pipe::ClientOptions::new().open(path)?;
        Ok(Self::from_stream(stream))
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
        }
    }

    /// Sends one framed request and reads the reply's body into
    /// `self.reply`. The length is checked against
    /// [`agent::MAX_REPLY_LEN`] before anything is allocated for it.
    async fn round_trip(&mut self, request: &[u8]) -> Result<(), AgentError> {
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
            Reply::Identities(identities) => Ok(identities
                .map(|identity| AgentIdentity {
                    key_blob: identity.key_blob.to_vec(),
                    comment: identity.comment.to_vec(),
                })
                .collect()),
            Reply::Failure => Err(AgentError::Refused),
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
            Reply::Signature(signature) => Ok(signature.to_vec()),
            Reply::Failure => Err(AgentError::Refused),
            _ => Err(AgentError::Protocol(
                "the agent's answer is not a signature".to_owned(),
            )),
        }
    }
}
