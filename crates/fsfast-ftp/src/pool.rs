//! The control connections of a filesystem. FTP runs one operation at a time
//! on each, so concurrent operations need several.

use std::sync::Arc;

use fsfast_core::{Error, Result};
use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

use crate::control::{Control, Server, io_error};
use crate::options::FtpConfig;

#[derive(Debug)]
pub(crate) struct Pool {
    config: FtpConfig,
    /// What holds for every connection to this server.
    pub(crate) server: Server,
    /// Logged in and unused, the most recently used last.
    idle: Mutex<Vec<Control>>,
    /// One permit per connection in use.
    permits: Arc<Semaphore>,
}

impl Pool {
    pub(crate) fn new(config: FtpConfig) -> Arc<Pool> {
        Arc::new(Pool {
            permits: Arc::new(Semaphore::new(config.connections)),
            server: Server::default(),
            idle: Mutex::default(),
            config,
        })
    }

    /// A connection for the caller alone: an idle one, else a new one. When
    /// all are in use, waits for one up to the `timeout` option.
    pub(crate) async fn get(self: &Arc<Self>) -> Result<Lease> {
        let config = &self.config;
        let permit = match timeout(config.timeout, self.permits.clone().acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            _ => {
                return Err(Error::timeout(format!(
                    "all {} connections of the FTP pool for {}:{} are in use",
                    config.connections, config.host, config.port
                ))
                // The wait was the retry; more of them would multiply it.
                .with_retryable(false));
            }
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
