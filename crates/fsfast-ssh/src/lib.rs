//! I/O-free building blocks of fsfast's own SSH client
//! (`docs/phases/dependencies-plan.md`, decision D2 and section 14).
//!
//! Nothing here opens a socket. The crate holds what the kept cryptography
//! crates do not give us: big-number arithmetic for finite-field
//! Diffie-Hellman and RSA key files, the key exchange methods, `bcrypt_pbkdf`
//! and the private key file formats.
//!
//! # `ssh-rsa`: RSA signatures with SHA-1
//!
//! `ssh-rsa` (RFC 4253, section 6.6) signs with SHA-1, which is weak:
//! chosen-prefix collisions have been computed, RFC 8332 replaced the
//! algorithm with `rsa-sha2-256` and `rsa-sha2-512`, and OpenSSH has
//! refused it by default since 8.8. By default this crate neither makes
//! such a signature for a user key nor accepts one for a server's host
//! key, and a server that needs it fails with an error that names the
//! option. The option, [`client::Config::allow_ssh_rsa_sha1`], exists for
//! servers that have nothing else for RSA keys (OpenSSH before 7.2, some
//! appliances); it is one switch for both directions, and with it SHA-1
//! is still used only where the server leaves no SHA-2 choice.
//!
//! aws-lc-rs signs RSA with SHA-2 only, so the SHA-1 signature is made by
//! this crate's own code on [`bignum`] (`keys/rsa_sha1.rs`: the encoding
//! of RFC 8017, section 9.2, the private key operation with the Chinese
//! remainder theorem, base blinding, and a check of the result against
//! the public key before it is released). That code runs only when the
//! option is on and a server asks for `ssh-rsa`.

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
