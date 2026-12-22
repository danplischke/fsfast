//! fsfast's own SSH client (`docs/phases/dependencies-plan.md`, decision
//! D2 and section 14): I/O-free building blocks, and one module that
//! drives them over a byte stream.
//!
//! * **I/O-free**: [`bignum`] (arithmetic for finite-field
//!   Diffie-Hellman and RSA key files), [`kex`] (the key exchange
//!   methods), [`bcrypt_pbkdf`] and [`keys`] (the private key file
//!   formats, signing and verifying), [`wire`], and the state machines
//!   [`transport`], [`auth`], [`channel`] and [`agent`] (the messages of
//!   `ssh-agent`). They take bytes and give bytes; none of them opens a
//!   socket, reads a clock or spawns a task. This is what the crate has
//!   that the kept cryptography crates do not give us.
//! * **[`client`]** does the I/O, on tokio: it runs the state machines
//!   over a stream **the caller connected** (it resolves no name and
//!   opens no TCP connection), spawns one task per connection once the
//!   user is logged in, and reads tokio's clock for keepalives and key
//!   exchanges. The one thing it connects to itself is the `ssh-agent`,
//!   when asked: [`client::AgentClient::connect`] opens the agent's
//!   Unix-domain socket, or on Windows its named pipe.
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
