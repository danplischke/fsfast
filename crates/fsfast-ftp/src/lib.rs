//! FTP client for fsfast (RFC 959, 1123, 2389, 2428, 3659).
//!
//! In progress: this crate follows `docs/phases/ftp-plan.md` step by step.
//! It has the protocol layer ([`proto`]), one control connection with its
//! transfers ([`control`]), and of [`FtpFileSystem`] all but writing files.

pub mod control;
mod error;
mod fs;
mod info;
mod listing;
mod options;
mod pool;
pub mod proto;
mod read;

pub use fs::FtpFileSystem;
pub use options::{DEFAULT_PORT, FtpConfig};
