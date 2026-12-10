//! Connection/session/tree pool and the per-operation context.
//!
//! A [`Client`] owns `connections` slots. Each slot lazily holds one live
//! connection with one authenticated session ([`Live`]); trees are connected
//! lazily per share and shared by every caller. Concurrent operations share
//! connections (requests are multiplexed by MessageId), and a slot whose
//! connection died is re-established on next use, with fsspec's
//! `register_session_retries` policy.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use fsfast_core::{Detail, Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_smb_proto::compound::CompoundBuilder;
use fsfast_smb_proto::msg::{EncodedMessage, Message, RawMessage};
use fsfast_smb_proto::{Dialect, NtStatus};
use parking_lot::{Mutex, RwLock};
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use crate::config::{SmbConfig, SmbPath};
use crate::conn::{Connection, Security, SessionCrypto, recv_all, was_not_sent};
use crate::session::{self, Tree, header_for};

/// A connected, authenticated connection.
pub(crate) struct Live {
    pub conn: Connection,
    pub crypto: Arc<SessionCrypto>,
    trees: Mutex<HashMap<String, Arc<OnceCell<Arc<Tree>>>>>,
    vni: OnceCell<()>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live")
            .field("conn", &self.conn)
            .field("session", &self.crypto)
            .finish_non_exhaustive()
    }
}

impl Live {
    /// A `Live` over an already established connection (unit tests against
    /// the fake server).
    #[cfg(test)]
    pub fn for_test(conn: Connection, crypto: Arc<SessionCrypto>) -> Live {
        Live {
            conn,
            crypto,
            trees: Mutex::new(HashMap::new()),
            vni: OnceCell::new(),
        }
    }

    /// The tree for `share`, connecting it on first use.
    ///
    /// A session expiry reported here (by TREE_CONNECT or the VNI ioctl, the
    /// first requests on a share) kills the connection, as `Client::run` does
    /// for later requests: the slot then reconnects with a new session
    /// instead of failing every tree connect on the dead one (V-TLA-002).
    pub async fn tree(&self, cfg: &SmbConfig, share: &str) -> Result<Arc<Tree>> {
        let r = self.tree_inner(cfg, share).await;
        if let Err(e) = &r
            && session_gone(e)
        {
            crate::conn::tla_event!(ev = "session_gone", conn = self.conn.shared.id);
            self.conn.kill("session expired");
        }
        r
    }

    async fn tree_inner(&self, cfg: &SmbConfig, share: &str) -> Result<Arc<Tree>> {
        let cell = self
            .trees
            .lock()
            .entry(share.to_ascii_lowercase())
            .or_default()
            .clone();
        let tree = cell
            .get_or_try_init(|| async {
                session::tree_connect(&self.conn, &self.crypto, cfg, share)
                    .await
                    .map(Arc::new)
            })
            .await?
            .clone();
        // FSCTL_VALIDATE_NEGOTIATE_INFO once per connection on 3.0/3.0.2.
        let d = self.conn.neg().dialect;
        if (d == Dialect::SMB_3_0 || d == Dialect::SMB_3_0_2) && self.crypto.signer.is_some() {
            self.vni
                .get_or_try_init(|| session::validate_negotiate(&self.conn, &self.crypto, &tree))
                .await?;
        }
        Ok(tree)
    }

    /// Forget `tree`, the tree of `share` the server disconnected.
    ///
    /// Only removes the map entry while it still holds that very tree: a
    /// `NETWORK_NAME_DELETED` answering a request sent on an older TreeId
    /// must not forget a newer tree another caller already connected (or is
    /// connecting), which would leak it on the server (V-TLA-003).
    pub fn drop_tree(&self, share: &str, tree: &Arc<Tree>) {
        let mut trees = self.trees.lock();
        let key = share.to_ascii_lowercase();
        let current = trees
            .get(&key)
            .and_then(|cell| cell.get())
            .is_some_and(|t| Arc::ptr_eq(t, tree));
        if current {
            trees.remove(&key);
        }
    }
}

/// One connection slot.
#[derive(Default)]
struct Slot {
    current: RwLock<Option<Arc<Live>>>,
    connecting: tokio::sync::Mutex<()>,
}

impl Slot {
    fn live(&self) -> Option<Arc<Live>> {
        self.current
            .read()
            .as_ref()
            .filter(|l| !l.conn.is_dead())
            .cloned()
    }
}

/// The connection pool of one filesystem instance.
pub(crate) struct Client {
    pub cfg: Arc<SmbConfig>,
    slots: Vec<Slot>,
    pub stats: Arc<Stats>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("host", &self.cfg.host)
            .field("port", &self.cfg.port())
            .field("connections", &self.slots.len())
            .finish()
    }
}

/// Everything an operation needs: a live session and a connected tree.
#[derive(Clone, Debug)]
pub(crate) struct Ctx {
    pub live: Arc<Live>,
    pub tree: Arc<Tree>,
}

impl Ctx {
    /// How requests on this tree are protected.
    pub fn sec(&self) -> Security {
        Security {
            session: Some(self.live.crypto.clone()),
            encrypt: self.tree.encrypt,
            force_sign: false,
        }
    }

    /// A new compound chain on this tree.
    pub fn chain(&self) -> Chain {
        Chain {
            b: CompoundBuilder::new(),
            session_id: self.live.crypto.session_id,
            tree_id: self.tree.tree_id,
            multi_credit: self.live.conn.shared.multi_credit(),
        }
    }

    /// Send a chain and wait for every response.
    pub async fn exec(&self, chain: Chain) -> Result<Vec<RawMessage>> {
        let msgs = chain.into_messages();
        let r = self.live.conn.shared.send(msgs, &self.sec()).await?;
        recv_all(r).await
    }

    /// Negotiated `MaxReadSize`.
    pub fn max_read(&self) -> usize {
        self.live.conn.neg().max_read_size as usize
    }

    /// Negotiated `MaxWriteSize`.
    pub fn max_write(&self) -> usize {
        self.live.conn.neg().max_write_size as usize
    }

    /// Negotiated `MaxTransactSize`.
    pub fn max_transact(&self) -> usize {
        self.live.conn.neg().max_transact_size as usize
    }

    /// Whether multi-credit (large MTU) requests are possible.
    pub fn multi_credit(&self) -> bool {
        self.live.conn.shared.multi_credit()
    }

    /// Largest payload one request may move given the current credit window.
    pub fn credit_limited(&self, want: usize) -> usize {
        if !self.multi_credit() {
            return want.min(65536);
        }
        let cap = usize::from(self.live.conn.shared.credits.max_charge()) * 65536;
        want.min(cap).max(1)
    }
}

/// A compound request under construction: the first message is unrelated,
/// later ones are related to it (`FileId::RELATED`).
pub(crate) struct Chain {
    b: CompoundBuilder,
    session_id: u64,
    tree_id: u32,
    multi_credit: bool,
}

impl Chain {
    /// Append a request (related to the previous one unless it is the first).
    pub fn push<M: Message>(&mut self, body: &M) -> Result<&mut Self> {
        let h = header_for(body, self.session_id, self.tree_id, self.multi_credit);
        if self.b.is_empty() {
            self.b.push(h, body)?;
        } else {
            self.b.push_related(h, body)?;
        }
        Ok(self)
    }

    /// The finished chain (padded, `NextCommand` set), ready to send.
    pub fn into_messages(self) -> Vec<EncodedMessage> {
        self.b.finish()
    }
}

/// Whether `e` says the server deleted or expired the session.
fn session_gone(e: &Error) -> bool {
    matches!(
        status_of(e),
        Some(NtStatus::USER_SESSION_DELETED | NtStatus::NETWORK_SESSION_EXPIRED)
    )
}

/// NTSTATUS attached to an error.
pub(crate) fn status_of(e: &Error) -> Option<NtStatus> {
    e.details().iter().find_map(|d| match d {
        Detail::NtStatus(s) => Some(NtStatus(*s)),
        _ => None,
    })
}

impl Client {
    /// A pool for `cfg` (nothing connects until first use).
    pub fn new(cfg: SmbConfig) -> Client {
        let n = cfg.connections.max(1);
        Client {
            cfg: Arc::new(cfg),
            slots: (0..n).map(|_| Slot::default()).collect(),
            stats: Arc::new(Stats::new()),
        }
    }

    /// Put `live` in the first slot (unit tests against the fake server).
    #[cfg(test)]
    pub fn install_for_test(&self, live: Arc<Live>) {
        *self.slots[0].current.write() = Some(live);
    }

    /// Establish (or reuse) the connection of the first slot.
    pub async fn connect(&self) -> Result<()> {
        self.live_in(&self.slots[0]).await.map(|_| ())
    }

    /// The live connection serving `key` (a path).
    ///
    /// Paths are spread over the slots by a hash of their lower-cased name
    /// (servers compare names case-insensitively), so every operation on one
    /// path uses one connection and the server sees them in program order —
    /// including CLOSEs sent in the background for dropped handles — while
    /// operations on different paths run on different connections (Samba
    /// serves each connection with its own process). Slots connect lazily.
    pub async fn live_for(&self, key: &str) -> Result<Arc<Live>> {
        let n = self.slots.len();
        let i = if n == 1 {
            0
        } else {
            // FNV-1a.
            let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
            });
            (h % n as u64) as usize
        };
        self.live_in(&self.slots[i]).await
    }

    /// Every established, live connection.
    pub fn live_connections(&self) -> Vec<Arc<Live>> {
        self.slots.iter().filter_map(Slot::live).collect()
    }

    async fn live_in(&self, slot: &Slot) -> Result<Arc<Live>> {
        if let Some(l) = slot.live() {
            return Ok(l);
        }
        let _guard = slot.connecting.lock().await;
        if let Some(l) = slot.live() {
            return Ok(l);
        }
        let live = Arc::new(self.establish_with_retries().await?);
        crate::conn::tla_event!(ev = "connect", conn = live.conn.shared.id);
        *slot.current.write() = Some(live.clone());
        Ok(live)
    }

    /// fsspec's `_connect` loop: `register_session_retries` extra attempts
    /// with exponentially growing waits; authentication failures and invalid
    /// configurations fail at once.
    async fn establish_with_retries(&self) -> Result<Live> {
        let retries = self.cfg.register_session_retries.max(0) as u32;
        let mut attempt = 0u32;
        loop {
            match self.establish().await {
                Ok(l) => return Ok(l),
                Err(e) => {
                    let fatal = matches!(
                        e.kind(),
                        ErrorKind::PermissionDenied
                            | ErrorKind::InvalidInput
                            | ErrorKind::Unsupported
                            | ErrorKind::NotFound
                    ) || (e.kind() == ErrorKind::Protocol && !e.is_retryable());
                    if fatal || attempt >= retries {
                        return Err(e);
                    }
                    let wait = self.cfg.retry_wait(attempt);
                    tracing::debug!(host = %self.cfg.host, attempt, ?wait, error = %e, "SMB connection attempt failed; retrying");
                    self.stats.add_retry();
                    attempt += 1;
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    /// One connection attempt: TCP connect, NEGOTIATE, SESSION_SETUP, all
    /// within `timeout`.
    async fn establish(&self) -> Result<Live> {
        let cfg = &self.cfg;
        let addr = (cfg.connect_host().to_owned(), cfg.port());
        let peer = format!("{}:{}", cfg.host, cfg.port());
        let fut = async {
            let stream = TcpStream::connect(addr).await.map_err(|e| {
                Error::from(e)
                    .with_kind(ErrorKind::ConnectionFailed)
                    .with_path(peer.clone())
            })?;
            let conn = Connection::start(
                stream,
                peer.clone(),
                cfg.max_credits,
                cfg.request_timeout,
                cfg.keepalive_interval,
            );
            let (neg, preauth) = session::negotiate(&conn, cfg).await?;
            conn.set_negotiated(neg.clone());
            let crypto = session::session_setup(&conn, cfg, &neg, &preauth).await?;
            conn.set_crypto(Some(crypto.clone()));
            Ok::<_, Error>(Live {
                conn,
                crypto,
                trees: Mutex::new(HashMap::new()),
                vni: OnceCell::new(),
            })
        };
        match tokio::time::timeout(cfg.timeout, fut).await {
            Ok(r) => r,
            Err(_) => Err(Error::timeout(format!(
                "SMB connection to {peer} timed out after {:?}",
                cfg.timeout
            ))),
        }
    }

    /// An operation context for path `p`.
    pub async fn ctx(&self, p: &SmbPath) -> Result<Ctx> {
        let live = self.live_for(&p.name).await?;
        let tree = live.tree(&self.cfg, &p.share).await?;
        Ok(Ctx { live, tree })
    }

    /// Two contexts on the same session (server-side copy, also across
    /// shares), on the connection of `a`.
    pub async fn ctx_pair(&self, a: &SmbPath, b: &SmbPath) -> Result<(Ctx, Ctx)> {
        let live = self.live_for(&a.name).await?;
        let ta = live.tree(&self.cfg, &a.share).await?;
        let tb = live.tree(&self.cfg, &b.share).await?;
        Ok((
            Ctx {
                live: live.clone(),
                tree: ta,
            },
            Ctx { live, tree: tb },
        ))
    }

    /// Run `f` with a context for `share`, retrying when the attempt failed
    /// without side effects: the request never went out, the server dropped
    /// the tree or session (the request was refused before it ran), or —
    /// for `idempotent` operations only — the connection was lost while the
    /// request was in flight.
    pub async fn run<T, F, Fut>(&self, p: &SmbPath, idempotent: bool, f: F) -> Result<T>
    where
        F: Fn(Ctx) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        const ATTEMPTS: u32 = 3;
        let mut attempt = 1;
        loop {
            let ctx = match self.ctx(p).await {
                Ok(ctx) => ctx,
                // The session expired before the tree connect: `Live::tree`
                // killed the connection, so the next attempt reconnects.
                Err(e) if session_gone(&e) && attempt < ATTEMPTS => {
                    tracing::debug!(path = p.name, attempt, error = %e, "retrying SMB operation");
                    self.stats.add_retry();
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let live = ctx.live.clone();
            let tree = ctx.tree.clone();
            let err = match f(ctx).await {
                Ok(v) => return Ok(v),
                Err(e) => e,
            };
            let status = status_of(&err);
            let tree_gone = status == Some(NtStatus::NETWORK_NAME_DELETED);
            let session_gone = session_gone(&err);
            if tree_gone {
                crate::conn::tla_event!(ev = "drop_tree", conn = live.conn.shared.id);
                live.drop_tree(&p.share, &tree);
            }
            if session_gone {
                crate::conn::tla_event!(ev = "session_gone", conn = live.conn.shared.id);
                live.conn.kill("session expired");
            }
            let retry = was_not_sent(&err)
                || tree_gone
                || session_gone
                || (idempotent && err.kind() == ErrorKind::ConnectionFailed);
            if !retry || attempt >= ATTEMPTS {
                return Err(err);
            }
            tracing::debug!(path = p.name, attempt, error = %err, "retrying SMB operation");
            self.stats.add_retry();
            attempt += 1;
        }
    }

    /// Disconnect everything (TREE_DISCONNECT, LOGOFF, close the sockets).
    /// The pool reconnects on next use.
    pub async fn close(&self) {
        for s in &self.slots {
            let _guard = s.connecting.lock().await;
            let Some(live) = s.current.write().take() else {
                continue;
            };
            if live.conn.is_dead() {
                continue;
            }
            let trees: Vec<Arc<Tree>> = live
                .trees
                .lock()
                .drain()
                .filter_map(|(_, c)| c.get().cloned())
                .collect();
            for t in &trees {
                session::tree_disconnect(&live.conn, &live.crypto, t).await;
            }
            session::logoff(&live.conn, &live.crypto).await;
            live.conn.kill("closed by the client");
        }
    }
}
