//! The control connections of a filesystem. FTP runs one operation at a time
//! on each, so concurrent operations need several.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use fsfast_core::{Error, ErrorKind, Result};
use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until, timeout};

use crate::control::{Control, Server, io_error};
use crate::known::Known;
use crate::options::FtpConfig;
use crate::read::Transfer;

/// How long a download waits for a reader to go on with it. Its server sees
/// a client that does not read, and its connection serves nobody else.
const PARKING_TIME: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct Pool {
    pub(crate) config: FtpConfig,
    /// What holds for every connection to this server.
    pub(crate) server: Server,
    /// Logged in and unused, with the time of their last reply; the most
    /// recently used last.
    idle: Mutex<VecDeque<(Instant, Control)>>,
    /// How often the pool was closed; changed while `idle` is locked.
    closed: AtomicU64,
    /// Logged in connections that exist, used or not.
    live: Arc<AtomicUsize>,
    /// Permits taken away because the server refused more connections.
    withheld: Arc<AtomicUsize>,
    /// Connections held by open write handles.
    writers: Arc<AtomicUsize>,
    /// Paths that a `CreateNew` writer of this filesystem is at.
    creating: Mutex<HashSet<String>>,
    /// The task that sends `NOOP` is running; guarded by `idle`.
    pinging: std::sync::atomic::AtomicBool,
    /// One permit per connection in use.
    permits: Arc<Semaphore>,
    parked: Mutex<Parked>,
    /// Listings that `info` answers from.
    pub(crate) known: Known,
    /// Where connections are given back in the background. Known from the
    /// first operation on; a file can be dropped on any thread.
    pub(crate) runtime: OnceLock<Handle>,
}

/// Downloads that nobody reads at the moment. Their connections are free for
/// whoever needs one.
#[derive(Debug, Default)]
struct Parked {
    /// Ticket, end of the parking time, download; the oldest first.
    transfers: VecDeque<(u64, Instant, Transfer)>,
    next_ticket: u64,
    /// Operations that wait for a connection.
    waiting: usize,
    /// The task that ends parking is running.
    attended: bool,
}

impl Pool {
    pub(crate) fn new(config: FtpConfig) -> Arc<Pool> {
        Arc::new(Pool {
            permits: Arc::new(Semaphore::new(config.connections)),
            server: Server::default(),
            idle: Mutex::default(),
            closed: AtomicU64::new(0),
            live: Arc::default(),
            withheld: Arc::default(),
            writers: Arc::default(),
            creating: Mutex::default(),
            pinging: Default::default(),
            parked: Mutex::default(),
            known: Known::new(config.info_expiry_time),
            runtime: OnceLock::new(),
            config,
        })
    }

    /// A connection for the caller alone: an idle one, else a new one. When
    /// all are in use, waits for one up to the `timeout` option.
    ///
    /// A new connection that the server turns away while others work makes
    /// the pool smaller for a while: the caller then waits for one of those.
    pub(crate) async fn get(self: &Arc<Self>) -> Result<Lease> {
        self.runtime.get_or_init(Handle::current);
        let closed = self.closed.load(Ordering::SeqCst);
        loop {
            let permit = match self.permits.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => self.wait_for_permit().await?,
            };
            if let Some(control) = self.take_idle() {
                return Ok(self.lease(control, permit, closed));
            }
            match self.connect().await {
                Ok(control) => return Ok(self.lease(control, permit, closed)),
                Err((error, turned_away)) => {
                    if !turned_away || self.live.load(Ordering::SeqCst) == 0 {
                        return Err(error);
                    }
                    self.withhold(permit, &error);
                }
            }
        }
    }

    /// A second connection for a caller that holds one, if there is one to
    /// be had at once. Waiting for it could wait for the caller itself.
    pub(crate) async fn try_get(self: &Arc<Self>) -> Option<Lease> {
        let closed = self.closed.load(Ordering::SeqCst);
        let permit = self.permits.clone().try_acquire_owned().ok()?;
        if let Some(control) = self.take_idle() {
            return Some(self.lease(control, permit, closed));
        }
        match self.connect().await {
            Ok(control) => Some(self.lease(control, permit, closed)),
            Err((error, turned_away)) => {
                if turned_away && self.live.load(Ordering::SeqCst) > 0 {
                    self.withhold(permit, &error);
                }
                None
            }
        }
    }

    fn take_idle(&self) -> Option<Control> {
        loop {
            let (_, mut control) = self.idle.lock().pop_back()?;
            if control.is_alive() {
                return Some(control);
            }
        }
    }

    /// One connection less for a while (`FtpConfig::backoff`).
    fn withhold(&self, permit: OwnedSemaphorePermit, error: &Error) {
        tracing::info!(%error, "the server refused one more connection; using fewer");
        permit.forget();
        let (permits, withheld) = (self.permits.clone(), self.withheld.clone());
        withheld.fetch_add(1, Ordering::SeqCst);
        let backoff = self.config.backoff;
        tokio::spawn(async move {
            tokio::time::sleep(backoff).await;
            withheld.fetch_sub(1, Ordering::SeqCst);
            permits.add_permits(1);
        });
    }

    /// Count a write handle that holds a connection, while the guard lives.
    pub(crate) fn count_writer(&self) -> Counted {
        Counted::new(&self.writers)
    }

    /// Note that `path` is being created by this filesystem, until the guard
    /// is dropped. `None` if it already is.
    pub(crate) fn claim(self: &Arc<Self>, path: &str) -> Option<Claim> {
        let new = self.creating.lock().insert(path.to_owned());
        new.then(|| Claim {
            pool: self.clone(),
            path: path.to_owned(),
        })
    }

    async fn wait_for_permit(&self) -> Result<OwnedSemaphorePermit> {
        /// Counted while the wait lasts, also if it is cancelled.
        struct Waiting<'a>(&'a Pool);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.parked.lock().waiting -= 1;
            }
        }
        let oldest = {
            let mut parked = self.parked.lock();
            parked.waiting += 1;
            parked.transfers.pop_front()
        };
        let _waiting = Waiting(self);
        if let Some((_, _, transfer)) = oldest {
            transfer.retire(false);
        }

        let config = &self.config;
        match timeout(config.timeout, self.permits.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            _ => Err(self.exhausted()),
        }
    }

    fn exhausted(&self) -> Error {
        let config = &self.config;
        let withheld = self.withheld.load(Ordering::SeqCst);
        let ceiling = config.connections.saturating_sub(withheld);
        let mut message = format!(
            "all {ceiling} connections of the FTP pool for {}:{} are in use",
            config.host, config.port
        );
        let writers = self.writers.load(Ordering::SeqCst);
        if writers > 0 {
            message.push_str(&format!(", {writers} of them by open write handles"));
        }
        if withheld > 0 {
            message.push_str(&format!(
                " (the server refused more than {ceiling}; the option asks for {})",
                config.connections
            ));
        }
        // The wait was the retry; more of them would multiply it.
        Error::timeout(message).with_retryable(false)
    }

    /// Keep a download for a while, or end it if someone waits for its
    /// connection. Returns the ticket to take it back with.
    pub(crate) fn park(self: &Arc<Self>, transfer: Transfer) -> Option<u64> {
        let mut parked = self.parked.lock();
        let Some(runtime) = self.runtime.get().filter(|_| parked.waiting == 0) else {
            transfer.retire(false);
            return None;
        };
        let ticket = parked.next_ticket;
        parked.next_ticket += 1;
        let until = Instant::now() + PARKING_TIME;
        parked.transfers.push_back((ticket, until, transfer));
        if !std::mem::replace(&mut parked.attended, true) {
            runtime.spawn(self.clone().attend());
        }
        Some(ticket)
    }

    /// End the downloads whose time is up, until none is left.
    async fn attend(self: Arc<Self>) {
        loop {
            let until = {
                let mut parked = self.parked.lock();
                match parked.transfers.front() {
                    Some((_, until, _)) => *until,
                    None => {
                        parked.attended = false;
                        return;
                    }
                }
            };
            sleep_until(until).await;
            let mut parked = self.parked.lock();
            let now = Instant::now();
            while let Some((_, _, transfer)) =
                parked.transfers.pop_front_if(|(_, until, _)| *until <= now)
            {
                transfer.retire(false);
            }
        }
    }

    /// Take a parked download back, if it is still there.
    pub(crate) fn unpark(&self, ticket: u64) -> Option<Transfer> {
        let mut parked = self.parked.lock();
        let at = parked.transfers.iter().position(|(t, _, _)| *t == ticket)?;
        parked.transfers.remove(at).map(|(_, _, transfer)| transfer)
    }

    /// End a parked download.
    pub(crate) fn evict(&self, ticket: u64) {
        if let Some(transfer) = self.unpark(ticket) {
            transfer.retire(false);
        }
    }

    /// `closed` was read before the connection was looked for.
    fn lease(
        self: &Arc<Self>,
        control: Control,
        permit: OwnedSemaphorePermit,
        closed: u64,
    ) -> Lease {
        Lease {
            control,
            closed,
            pool: self.clone(),
            _permit: permit,
        }
    }

    /// Try the addresses of the host in turn. The flag of an error says
    /// that a server took the TCP connection and then would not have us.
    async fn connect(&self) -> std::result::Result<Control, (Error, bool)> {
        let config = &self.config;
        let host = (config.host.as_str(), config.port);
        let looked_up = timeout(config.timeout, tokio::net::lookup_host(host));
        let addresses = looked_up
            .await
            .map_err(|_| Error::timeout(format!("looking up {} timed out", config.host)))
            .and_then(|found| {
                found.map_err(|e| io_error(&format!("looking up {}", config.host), e))
            })
            .map_err(|e| (e, false))?;
        let mut last = Error::connection(format!("{} has no address", config.host));
        for address in addresses {
            let stream = match crate::control::open(address, config.timeout).await {
                Ok(stream) => stream,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            let tls = config.tls.as_ref().map(|tls| (tls, &self.server));
            match Control::log_on(stream, address, &config.login, config.timeout, tls).await {
                Ok(mut control) => {
                    control.counted = Some(Counted::new(&self.live));
                    return Ok(control);
                }
                // The server answered: its other addresses will not differ.
                Err(e) if crate::error::code(&e).is_some() => return Err((e, true)),
                Err(e) if e.kind() == ErrorKind::ConnectionFailed => return Err((e, true)),
                Err(e) => last = e,
            }
        }
        Err((last, false))
    }

    /// Keep a connection that is fit for the next operation. If the pool was
    /// closed while it was in use, say goodbye on it instead.
    fn keep(self: &Arc<Self>, control: Control, closed: u64) {
        let mut idle = self.idle.lock();
        if self.closed.load(Ordering::SeqCst) != closed {
            if let Some(runtime) = self.runtime.get() {
                runtime.spawn(control.quit());
            }
            return;
        }
        idle.push_back((Instant::now(), control));
        let every = self.config.keepalive_interval;
        if every.is_zero() || self.pinging.swap(true, Ordering::SeqCst) {
            return;
        }
        match self.runtime.get() {
            Some(runtime) => drop(runtime.spawn(keep_alive(Arc::downgrade(self), every))),
            None => self.pinging.store(false, Ordering::SeqCst),
        }
    }

    /// Send `NOOP` on each connection that has been idle for `every`
    /// (RFC 959, 4.1.3). One that does not answer it with a 2yz is dropped.
    async fn ping(self: &Arc<Self>, every: Duration) {
        loop {
            let closed = self.closed.load(Ordering::SeqCst);
            // Never more connections at work than the pool allows.
            let Ok(permit) = self.permits.clone().try_acquire_owned() else {
                return;
            };
            let due = {
                let mut idle = self.idle.lock();
                idle.pop_front_if(|(since, _)| since.elapsed() >= every)
            };
            let Some((_, control)) = due else { return };
            let mut lease = self.lease(control, permit, closed);
            if !lease.control.is_alive() {
                continue;
            }
            let reply = lease.control.command("NOOP", None).await;
            if reply.is_ok_and(|reply| reply.class() == 2) {
                lease.give_back();
            }
        }
    }

    /// End the parked downloads and say goodbye on the idle connections.
    /// Those in use end with what they are used for.
    pub(crate) async fn close(&self) {
        let parked = std::mem::take(&mut self.parked.lock().transfers);
        let ends = parked
            .into_iter()
            .map(|(_, _, transfer)| transfer.end(false));
        futures::future::join_all(ends).await;
        // Only now, so that those just ended say goodbye as well.
        let idle = {
            let mut idle = self.idle.lock();
            self.closed.fetch_add(1, Ordering::SeqCst);
            std::mem::take(&mut *idle)
        };
        let quits = idle.into_iter().map(|(_, control)| control.quit());
        futures::future::join_all(quits).await;
    }
}

/// The keepalive task: it ends when nothing is idle or the pool is gone.
async fn keep_alive(pool: Weak<Pool>, every: Duration) {
    loop {
        let wait = {
            let Some(pool) = pool.upgrade() else { return };
            let idle = pool.idle.lock();
            let Some((since, _)) = idle.front() else {
                pool.pinging.store(false, Ordering::SeqCst);
                return;
            };
            // The floor matters when all connections are busy.
            every.saturating_sub(since.elapsed()).max(every / 8)
        };
        tokio::time::sleep(wait).await;
        let Some(pool) = pool.upgrade() else { return };
        pool.ping(every).await;
    }
}

/// One in a count, while it lives.
#[derive(Debug)]
pub(crate) struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Counted {
        count.fetch_add(1, Ordering::SeqCst);
        Counted(count.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A path held by a `CreateNew` writer.
#[derive(Debug)]
pub(crate) struct Claim {
    pool: Arc<Pool>,
    path: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.pool.creating.lock().remove(&self.path);
    }
}

/// A connection taken from the pool. It goes back with [`Lease::give_back`];
/// dropping it instead, as a cancelled operation does, closes it.
#[derive(Debug)]
pub(crate) struct Lease {
    pub(crate) control: Control,
    pub(crate) pool: Arc<Pool>,
    /// `Pool::closed` when it was taken.
    closed: u64,
    _permit: OwnedSemaphorePermit,
}

impl Lease {
    /// For the next operation, unless the connection is not fit for one.
    pub(crate) fn give_back(self) {
        if self.control.is_reusable() {
            self.pool.keep(self.control, self.closed);
        }
    }
}
