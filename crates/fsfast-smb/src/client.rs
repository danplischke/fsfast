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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use fsfast_core::{Detail, Error, ErrorKind, Result};
use fsfast_engine::stats::Stats;
use fsfast_smb_proto::compound::CompoundBuilder;
use fsfast_smb_proto::header::{Command, HeaderFlags};
use fsfast_smb_proto::msg::{EncodedMessage, Message, RawMessage};
use fsfast_smb_proto::{Dialect, NtStatus};
use parking_lot::{Mutex, RwLock};
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use crate::config::{SmbConfig, SmbPath};
use crate::conn::{Connection, Security, SessionCrypto, recv_all_timed, was_not_sent};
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

    /// Whether this connection holds a connected tree for `share`.
    pub fn has_tree(&self, share: &str) -> bool {
        self.trees
            .lock()
            .get(&share.to_ascii_lowercase())
            .is_some_and(|c| c.initialized())
    }

    /// The tree for `share`, connecting it on first use.
    ///
    /// A session expiry reported here (by TREE_CONNECT or the VNI ioctl, the
    /// first requests on a share) kills the connection, as `Client::run` does
    /// for later requests: the slot then reconnects with a new session
    /// instead of failing every tree connect on the dead one (V-TLA-002).
    pub async fn tree(&self, cfg: &SmbConfig, share: &str) -> Result<Arc<Tree>> {
        self.tree_fresh(cfg, share).await.map(|(t, _)| t)
    }

    /// [`Live::tree`], and whether this call found the share not connected
    /// yet (so that it was connected now, by this call or a concurrent one).
    pub async fn tree_fresh(&self, cfg: &SmbConfig, share: &str) -> Result<(Arc<Tree>, bool)> {
        let r = self.tree_inner(cfg, share).await;
        if let Err(e) = &r
            && session_gone(e)
        {
            crate::conn::tla_event!(ev = "session_gone", conn = self.conn.shared.id);
            self.conn.kill("session expired");
        }
        r
    }

    async fn tree_inner(&self, cfg: &SmbConfig, share: &str) -> Result<(Arc<Tree>, bool)> {
        let cell = self
            .trees
            .lock()
            .entry(share.to_ascii_lowercase())
            .or_default()
            .clone();
        let fresh = !cell.initialized();
        let tree = cell
            .get_or_try_init(|| async {
                session::tree_connect(&self.conn, &self.crypto, cfg, share)
                    .await
                    .map(Arc::new)
            })
            .await?
            .clone();
        // FSCTL_VALIDATE_NEGOTIATE_INFO once per connection. [MS-SMB2]
        // 3.2.5.5: required when the connection's dialect is not 3.1.1
        // (which has the preauth integrity hash instead) and the client's
        // highest dialect is a 3.x one. That includes a connection
        // negotiated down to 2.0.2 or 2.1: stripping the 3.x dialects from
        // the NEGOTIATE is exactly the attack this detects, so the check
        // must not depend on the dialect the (possibly forged) NEGOTIATE
        // response selected. It needs a signing key: without one (guest,
        // anonymous) nothing could authenticate the answer.
        let n = self.conn.neg();
        let offers_smb3 = n.offered_dialects.iter().any(|d| *d >= Dialect::SMB_3_0);
        if n.dialect != Dialect::SMB_3_1_1 && offers_smb3 && self.crypto.signer.is_some() {
            self.vni
                .get_or_try_init(|| session::validate_negotiate(&self.conn, &self.crypto, &tree))
                .await?;
        }
        Ok((tree, fresh))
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
    /// Held while connecting. The flag records that a background attempt
    /// ([`Client::warm`]) failed and no operation has accounted for it yet.
    connecting: tokio::sync::Mutex<bool>,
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
    /// This client, for the background task of [`Client::warm`].
    me: Weak<Client>,
    /// Whether the other slots were started since the last `close`.
    warming: AtomicBool,
    /// Shares a tree was connected for since the last `close` (lowercase
    /// name to name): background connections connect them too.
    shares: Mutex<HashMap<String, String>>,
    /// Bumped by `close`: a background connection established across a
    /// `close` is discarded instead of installed.
    epoch: AtomicU64,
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
        // CREATE ... CLOSE of the handle the CREATE opens.
        let closes_its_open = msgs.len() > 2
            && msgs
                .first()
                .is_some_and(|m| m.header().command == Command::CREATE)
            && msgs.last().is_some_and(|m| {
                let h = m.header();
                h.command == Command::CLOSE && h.flags.contains(HeaderFlags::RELATED_OPERATIONS)
            });
        let r = self.live.conn.shared.send(msgs, &self.sec()).await?;
        let (msgs, ttfb) = recv_all_timed(r).await?;
        if let Some(t) = ttfb {
            crate::ttfb::note(t);
        }
        if closes_its_open {
            self.close_after_failed_chain(&msgs).await;
        }
        Ok(msgs)
    }

    /// [MS-SMB2] 3.3.5.2.7.2: when an operation of a related chain fails,
    /// the server fails the following ones that need its FileId with the
    /// same error, the CLOSE too. The CREATE's handle is then still open
    /// (one leaked handle per `ls` of a file, per read that failed): close
    /// it with a request of its own. Awaited, like the chain's CLOSE, so a
    /// later operation never races it; its outcome changes nothing for the
    /// caller, who gets the chain's responses.
    async fn close_after_failed_chain(&self, responses: &[RawMessage]) {
        let (Some(create), Some(close)) = (responses.first(), responses.last()) else {
            return;
        };
        if create.is_error_response() || !close.is_error_response() {
            return;
        }
        let Ok(c) = create.decode::<fsfast_smb_proto::msg::CreateResponse>() else {
            return;
        };
        let mut chain = self.chain();
        let sent = async {
            chain.push(&fsfast_smb_proto::msg::CloseRequest {
                flags: fsfast_smb_proto::msg::CloseFlags::empty(),
                file_id: c.file_id,
            })?;
            let r = self
                .live
                .conn
                .shared
                .send(chain.into_messages(), &self.sec())
                .await?;
            recv_all_timed(r).await
        }
        .await;
        if let Err(e) = sent {
            tracing::debug!(error = %e, "closing the handle of a failed compound");
        }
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
    pub fn new(cfg: SmbConfig) -> Arc<Client> {
        let n = cfg.connections.max(1);
        Arc::new_cyclic(|me| Client {
            cfg: Arc::new(cfg),
            slots: (0..n).map(|_| Slot::default()).collect(),
            stats: Arc::new(Stats::new()),
            me: me.clone(),
            warming: AtomicBool::new(false),
            shares: Mutex::new(HashMap::new()),
            epoch: AtomicU64::new(0),
        })
    }

    /// Put `live` in the first slot (unit tests against the fake server).
    #[cfg(test)]
    pub fn install_for_test(&self, live: Arc<Live>) {
        *self.slots[0].current.write() = Some(live);
    }

    /// Establish (or reuse) the connection of the first slot.
    pub async fn connect(&self) -> Result<()> {
        self.live_in(&self.slots[0]).await?;
        self.warm();
        Ok(())
    }

    /// Connect the slots that are not connected yet in the background (and,
    /// on each, the trees of the shares used so far, see
    /// [`Client::note_share`]), once per pool lifetime; called after a
    /// connection authenticated.
    ///
    /// Paths are pinned to slots, so without this the first batch on a
    /// fresh instance (after a first small operation, or the constructor's
    /// `register_session`) paid TCP + NEGOTIATE + SESSION_SETUP +
    /// TREE_CONNECT (~4-5 round trips) inside it on every other slot: W4r at
    /// 80 ms RTT ran at ~290 files/s instead of ~520 with all slots open.
    /// Starting only after a successful logon means bad credentials never
    /// cost more than one failed logon (account lockout). Each background
    /// attempt is single-shot and its failure is ignored: the slot stays
    /// lazy and connects (with retries) on use; an operation that waited
    /// for the failed attempt counts it as its own first attempt.
    fn warm(&self) {
        // Called on every operation: a plain load first keeps the shared
        // cache line read-only once warming started.
        if self.slots.len() < 2
            || self.warming.load(Ordering::Relaxed)
            || self.warming.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let epoch = self.epoch.load(Ordering::Acquire);
        rt.spawn(async move {
            let jobs = (0..me.slots.len()).map(|i| me.warm_slot(i, epoch));
            futures::future::join_all(jobs).await;
        });
    }

    /// The slot's connection holds the lock while it is set up, so an
    /// operation arriving meanwhile waits for it instead of opening a
    /// second session.
    async fn warm_slot(&self, i: usize, epoch: u64) {
        let slot = &self.slots[i];
        let live = match slot.live() {
            Some(l) => l,
            None => {
                let mut failed = slot.connecting.lock().await;
                match slot.live() {
                    Some(l) => l,
                    None => {
                        let live = match self.establish().await {
                            Ok(l) => Arc::new(l),
                            Err(e) => {
                                tracing::debug!(host = %self.cfg.host, slot = i, error = %e, "background SMB connection failed");
                                *failed = true;
                                return;
                            }
                        };
                        if self.epoch.load(Ordering::Acquire) != epoch {
                            // `close` ran meanwhile: do not resurrect the pool.
                            session::logoff(&live.conn, &live.crypto).await;
                            live.conn.kill("closed by the client");
                            return;
                        }
                        crate::conn::tla_event!(ev = "connect", conn = live.conn.shared.id);
                        *slot.current.write() = Some(live.clone());
                        live
                    }
                }
            }
        };
        // Read after the install: a share noted before this sees the
        // connection is connected here, one noted after by `note_share`.
        let shares: Vec<String> = self.shares.lock().values().cloned().collect();
        for share in shares {
            if let Err(e) = live.tree(&self.cfg, &share).await {
                tracing::debug!(share, slot = i, error = %e, "background tree connect failed");
            }
        }
    }

    /// `share` was just connected (successfully) on some connection: the
    /// first time per pool lifetime, connect its tree on every other live
    /// connection in the background, and remember it for connections that
    /// [`Client::warm`] is still setting up. Only shares that connected are
    /// noted, so a mistyped share costs no round trips on the other slots.
    fn note_share(&self, share: &str) {
        if self.slots.len() < 2 {
            return;
        }
        {
            let mut shares = self.shares.lock();
            let key = share.to_ascii_lowercase();
            if shares.contains_key(&key) {
                return;
            }
            shares.insert(key, share.to_owned());
        }
        let Some(me) = self.me.upgrade() else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let share = share.to_owned();
        rt.spawn(async move {
            let lives = me.live_connections();
            let jobs = lives.iter().map(|l| l.tree(&me.cfg, &share));
            for r in futures::future::join_all(jobs).await {
                if let Err(e) = r {
                    tracing::debug!(share, error = %e, "background tree connect failed");
                }
            }
        });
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
        let (mut bg_failed, waited) = match slot.connecting.try_lock() {
            Ok(g) => (g, false),
            Err(_) => (slot.connecting.lock().await, true),
        };
        if let Some(l) = slot.live() {
            return Ok(l);
        }
        // A background attempt that failed while this operation waited for
        // it was this operation's first attempt: go on with the retries, so
        // warming never adds a whole attempt to a failing slot's latency.
        // (A failure nobody waited for is stale: start afresh.)
        let first = if std::mem::take(&mut *bg_failed) && waited {
            u32::from(self.cfg.register_session_retries > 0)
        } else {
            0
        };
        let live = Arc::new(self.establish_with_retries(first).await?);
        crate::conn::tla_event!(ev = "connect", conn = live.conn.shared.id);
        *slot.current.write() = Some(live.clone());
        Ok(live)
    }

    /// fsspec's `_connect` loop: `register_session_retries` extra attempts
    /// with exponentially growing waits; authentication failures and invalid
    /// configurations fail at once.
    /// `first` attempts already failed (a background attempt, see
    /// `live_in`): wait as after them, then go on.
    async fn establish_with_retries(&self, first: u32) -> Result<Live> {
        let retries = self.cfg.register_session_retries.max(0) as u32;
        let mut attempt = first.min(retries);
        if attempt > 0 {
            self.stats.add_retry();
            tokio::time::sleep(self.cfg.retry_wait(attempt - 1)).await;
        }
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
        self.warm();
        let (tree, fresh) = live.tree_fresh(&self.cfg, &p.share).await?;
        if fresh {
            self.note_share(&p.share);
        }
        Ok(Ctx { live, tree })
    }

    /// Two contexts on the same session (server-side copy, also across
    /// shares), on the connection of `a`.
    pub async fn ctx_pair(&self, a: &SmbPath, b: &SmbPath) -> Result<(Ctx, Ctx)> {
        let live = self.live_for(&a.name).await?;
        self.warm();
        let (ta, fresh) = live.tree_fresh(&self.cfg, &a.share).await?;
        if fresh {
            self.note_share(&a.share);
        }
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
        // Background connections still being set up are discarded, and the
        // next use starts warming again.
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.warming.store(false, Ordering::Release);
        self.shares.lock().clear();
        for s in &self.slots {
            let mut bg_failed = s.connecting.lock().await;
            *bg_failed = false;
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
