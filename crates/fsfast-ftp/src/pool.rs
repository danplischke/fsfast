//! The control connections of a filesystem. FTP runs one operation at a time
//! on each, so concurrent operations need several.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use fsfast_core::{Error, Result};
use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until, timeout};

use crate::control::{Control, Server, io_error};
use crate::options::FtpConfig;
use crate::read::Transfer;

/// How long a download waits for a reader to go on with it. Its server sees
/// a client that does not read, and its connection serves nobody else.
const PARKING_TIME: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct Pool {
    config: FtpConfig,
    /// What holds for every connection to this server.
    pub(crate) server: Server,
    /// Logged in and unused, the most recently used last.
    idle: Mutex<Vec<Control>>,
    /// One permit per connection in use.
    permits: Arc<Semaphore>,
    parked: Mutex<Parked>,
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
            parked: Mutex::default(),
            runtime: OnceLock::new(),
            config,
        })
    }

    /// A connection for the caller alone: an idle one, else a new one. When
    /// all are in use, waits for one up to the `timeout` option.
    pub(crate) async fn get(self: &Arc<Self>) -> Result<Lease> {
        self.runtime.get_or_init(Handle::current);
        let permit = match self.permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => self.wait_for_permit().await?,
        };
        loop {
            let Some(mut control) = self.idle.lock().pop() else {
                break;
            };
            if control.is_alive() {
                return Ok(self.lease(control, permit));
            }
        }
        Ok(self.lease(self.connect().await?, permit))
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
            _ => Err(Error::timeout(format!(
                "all {} connections of the FTP pool for {}:{} are in use",
                config.connections, config.host, config.port
            ))
            // The wait was the retry; more of them would multiply it.
            .with_retryable(false)),
        }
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

    fn lease(self: &Arc<Self>, control: Control, permit: OwnedSemaphorePermit) -> Lease {
        Lease {
            control,
            pool: self.clone(),
            _permit: permit,
        }
    }

    /// Try the addresses of the host in turn.
    async fn connect(&self) -> Result<Control> {
        let config = &self.config;
        let host = (config.host.as_str(), config.port);
        let addresses = timeout(config.timeout, tokio::net::lookup_host(host))
            .await
            .map_err(|_| Error::timeout(format!("looking up {} timed out", config.host)))?
            .map_err(|e| io_error(&format!("looking up {}", config.host), e))?;
        let mut last = Error::connection(format!("{} has no address", config.host));
        for address in addresses {
            match Control::connect(address, &config.login, config.timeout).await {
                Ok(control) => return Ok(control),
                // The server answered: its other addresses will not differ.
                Err(e) if crate::error::code(&e).is_some() => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Say goodbye on the idle connections. Those in use stay.
    pub(crate) async fn close_idle(&self) {
        let idle = std::mem::take(&mut *self.idle.lock());
        futures::future::join_all(idle.into_iter().map(Control::quit)).await;
    }
}

/// A connection taken from the pool. It goes back with [`Lease::give_back`];
/// dropping it instead, as a cancelled operation does, closes it.
#[derive(Debug)]
pub(crate) struct Lease {
    pub(crate) control: Control,
    pub(crate) pool: Arc<Pool>,
    _permit: OwnedSemaphorePermit,
}

impl Lease {
    /// For the next operation, unless the connection is not fit for one.
    pub(crate) fn give_back(self) {
        if self.control.is_reusable() {
            self.pool.idle.lock().push(self.control);
        }
    }
}
