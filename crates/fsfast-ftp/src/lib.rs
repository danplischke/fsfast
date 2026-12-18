//! FTP client for fsfast (RFC 959, 1123, 2389, 2428, 3659).
//!
//! In progress: this crate follows `docs/phases/ftp-plan.md` step by step.
//! It has the protocol layer ([`proto`]) and one control connection with
//! its transfers ([`control`]); the `FileSystem` comes on top of them.

pub mod control;
mod error;
pub mod proto;
