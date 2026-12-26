//! FTP client for fsfast (RFC 959, 1123, 2389, 2428, 3659).
//!
//! In progress: this crate follows `docs/phases/ftp-plan.md` step by step.
//! It has the protocol layer ([`proto`]), one control connection with its
//! transfers ([`control`]), explicit TLS ([`Tls`]; RFC 4217) and
//! [`FtpFileSystem`].

pub mod control;
mod error;
mod fs;
mod info;
mod known;
mod listing;
mod options;
mod pool;
pub mod proto;
mod read;
mod tls;
mod write;

pub use fs::FtpFileSystem;
pub use info::INFO_KEYS;
pub use options::{DEFAULT_PORT, FtpConfig};
pub use tls::Tls;
