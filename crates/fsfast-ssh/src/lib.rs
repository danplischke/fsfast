//! I/O-free building blocks of fsfast's own SSH client
//! (`docs/phases/dependencies-plan.md`, decision D2 and section 14).
//!
//! Nothing here opens a socket. The crate holds what the kept cryptography
//! crates do not give us: big-number arithmetic for finite-field
//! Diffie-Hellman and RSA key files, the key exchange methods, `bcrypt_pbkdf`
//! and the private key file formats.

pub mod agent;
pub mod auth;
pub mod bcrypt_pbkdf;
pub mod bignum;
pub mod channel;
pub mod client;
pub mod error;
pub mod kex;
pub mod keys;
pub mod transport;
pub mod wire;

pub use error::{Error, ErrorKind, Result};
