//! `bcrypt_pbkdf`: the key derivation of encrypted private keys in OpenSSH's
//! format (`kdfname` "bcrypt").
//!
//! No specification defines it. The definition is OpenBSD's
//! `lib/libutil/bcrypt_pbkdf.c` (OpenSSH carries it as
//! `openbsd-compat/bcrypt_pbkdf.c`): PBKDF2 with SHA-512 around a variant of
//! the bcrypt hash, with one deviation from PBKDF2, the order of the output
//! bytes. This module follows that file check for check; the Blowfish
//! underneath is our own ([`blowfish`], initial tables in `pi.rs`).
//!
//! # What is secret, and timing
//!
//! The passphrase and everything derived from it are secret: its SHA-512,
//! the Blowfish state, the intermediate hashes and the output. All of it is
//! wiped when it goes out of scope. The salt, the number of rounds and all
//! lengths are public (they are stored in the clear in the key file).
//!
//! The running time depends only on the public values, with one exception
//! that belongs to the algorithm: **Blowfish's round function looks up its
//! S-boxes at positions that depend on the key**, so the memory access
//! pattern depends on the passphrase. An attacker who can observe this
//! process's cache behaviour while a key file is decrypted learns something
//! about the state. That is true of every table-based implementation of
//! bcrypt (OpenBSD's, OpenSSH's, the RustCrypto crates); there is no
//! table-free formulation of Blowfish that is practical. There is no branch
//! on a secret.
//!
//! # Cost
//!
//! One round is two salted-and-keyed schedules of 64 iterations each:
//! 2 * 64 + 1 key schedules of 521 block encryptions per round and per 32
//! bytes of output block. The caller decides how many rounds it accepts from
//! a file: OpenBSD sets no upper limit and neither does this function.

mod blowfish;
mod pi;

use sha2::{Digest, Sha512};
use zeroize::{Zeroize, Zeroizing};

use self::blowfish::{Blowfish, key_words};
use crate::{Error, ErrorKind, Result};

/// Bytes of one bcrypt hash (`BCRYPT_HASHSIZE`): the output is produced in
/// blocks of this size.
const HASH_LEN: usize = 32;

/// Bytes of a SHA-512 digest.
const SHA512_LEN: usize = 64;

/// The longest output [`bcrypt_pbkdf`] produces: 32 blocks of 32 bytes
/// (`keylen > sizeof(out) * sizeof(out)` is refused by OpenBSD). With more
/// blocks than bytes per block the output order would leave gaps.
pub const MAX_OUTPUT_LEN: usize = HASH_LEN * HASH_LEN;

/// The longest salt [`bcrypt_pbkdf`] accepts: 2^20 bytes (`saltlen > 1<<20`
/// is refused by OpenBSD). OpenSSH writes 16 bytes.
pub const MAX_SALT_LEN: usize = 1 << 20;

/// The 256 bits that the bcrypt hash encrypts.
const MAGIC: &[u8; HASH_LEN] = b"OxychromaticBlowfishSwatDynamite";

/// How often the key schedule alternates between salt and passphrase, and
/// how often the magic is encrypted (both 64 in `bcrypt_hash`).
const HASH_ITERATIONS: usize = 64;

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidInput, message)
}

/// The bcrypt hash of `bcrypt_pbkdf.c` (`bcrypt_hash`): keys Blowfish with
/// the two digests and encrypts the magic 64 times.
///
/// `pass_words` (the passphrase's digest as key words) is secret; `sha2salt`
/// is secret from the second round on (it is the digest of a previous
/// output); `out` is secret.
fn bcrypt_hash(pass_words: &[u32; 18], sha2salt: &[u8; SHA512_LEN], out: &mut [u8; HASH_LEN]) {
    let salt_words = Zeroizing::new(key_words(sha2salt));

    // Key expansion. `Blowfish_expandstate(&state, sha2salt, sha2pass)`: the
    // salt digest is the data stream, the passphrase digest the key.
    let mut state = Blowfish::new();
    state.expand_key_salted(sha2salt, pass_words);
    for _ in 0..HASH_ITERATIONS {
        state.expand_key(&salt_words);
        state.expand_key(pass_words);
    }

    // Encryption: the magic as four blocks of two big-endian words.
    let mut cdata = Zeroizing::new([0u32; HASH_LEN / 4]);
    for (word, bytes) in cdata.iter_mut().zip(MAGIC.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for _ in 0..HASH_ITERATIONS {
        for [l, r] in cdata.as_chunks_mut::<2>().0 {
            (*l, *r) = state.encipher(*l, *r);
        }
    }

    // Copy out: each word little-endian (the C code stores byte 0 of a word
    // last), unlike the big-endian load above.
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(cdata.iter()) {
        *bytes = word.to_le_bytes();
    }
    // `state`, `cdata` and `salt_words` are wiped on drop.
}

/// SHA-512 into a buffer that is wiped on drop.
fn sha512(parts: &[&[u8]]) -> Zeroizing<[u8; SHA512_LEN]> {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    let mut digest = Zeroizing::new([0u8; SHA512_LEN]);
    digest.copy_from_slice(&hasher.finalize());
    digest
}

/// OpenBSD's `bcrypt_pbkdf`: fills `out` from a passphrase, a salt and a
/// number of rounds. This is the key derivation of encrypted private keys in
/// OpenSSH's format.
///
/// Refused with [`ErrorKind::InvalidInput`], as OpenBSD refuses them:
/// `rounds` of zero, an empty passphrase, an empty salt, an empty `out`, an
/// `out` longer than [`MAX_OUTPUT_LEN`] and a salt longer than
/// [`MAX_SALT_LEN`]. On an error `out` is left as it was (the C function
/// fills it with random bytes for callers that ignore its result; a
/// `Result` cannot be ignored silently).
///
/// The time is linear in `rounds` and in the number of 32-byte blocks of
/// `out`; nothing limits `rounds` here, so a caller that reads it from a
/// file must.
pub fn bcrypt_pbkdf(passphrase: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) -> Result<()> {
    // "nothing crazy", in the order of the C code.
    if rounds < 1 {
        return Err(invalid("bcrypt_pbkdf: rounds must be at least 1"));
    }
    if passphrase.is_empty() {
        return Err(invalid("bcrypt_pbkdf: empty passphrase"));
    }
    if salt.is_empty() {
        return Err(invalid("bcrypt_pbkdf: empty salt"));
    }
    if out.is_empty() {
        return Err(invalid("bcrypt_pbkdf: empty output"));
    }
    if out.len() > MAX_OUTPUT_LEN {
        return Err(invalid("bcrypt_pbkdf: output longer than 1024 bytes"));
    }
    if salt.len() > MAX_SALT_LEN {
        return Err(invalid("bcrypt_pbkdf: salt longer than 2^20 bytes"));
    }

    // The output is not written block after block: block `count` supplies
    // the bytes at `count - 1`, `count - 1 + stride`, ... so that no part of
    // the key can be computed without computing all blocks.
    let key_len = out.len();
    let stride = key_len.div_ceil(HASH_LEN); // number of blocks, 1..=32
    let amt = key_len.div_ceil(stride); // bytes taken from a block, at most

    // Collapse the passphrase. Secret.
    let sha2pass = sha512(&[passphrase]);
    let pass_words = Zeroizing::new(key_words(sha2pass.as_slice()));

    let mut block = Zeroizing::new([0u8; HASH_LEN]); // `out` of the C code
    let mut tmpout = Zeroizing::new([0u8; HASH_LEN]);
    let mut remaining = key_len;

    // The C loop is `for (count = 1; keylen > 0; count++)`. It ends after
    // exactly `stride` blocks: column `count - 1` of the output exists for
    // `count <= stride` only, and the columns together hold `key_len` bytes.
    // Bounding the loop by `stride` says so without relying on `remaining`.
    for count in (1u32..).take(stride) {
        // First round: the salt is the salt followed by the block counter.
        let mut sha2salt = sha512(&[salt, &count.to_be_bytes()]);
        bcrypt_hash(&pass_words, &sha2salt, &mut tmpout);
        block.copy_from_slice(tmpout.as_slice());

        for _ in 1..rounds {
            // Subsequent rounds: the salt is the previous output.
            sha2salt.zeroize();
            sha2salt = sha512(&[tmpout.as_slice()]);
            bcrypt_hash(&pass_words, &sha2salt, &mut tmpout);
            for (b, t) in block.iter_mut().zip(tmpout.iter()) {
                *b ^= t;
            }
        }

        // PBKDF2 deviation: output the key material non-linearly.
        // `dest = i * stride + (count - 1)`; the first `dest` beyond the end
        // ends the block.
        let column = usize::try_from(count - 1).unwrap_or(usize::MAX);
        let take = amt.min(remaining);
        let mut written = 0;
        for (i, byte) in block.iter().take(take).enumerate() {
            let Some(slot) = out.get_mut(i * stride + column) else {
                break;
            };
            *slot = *byte;
            written += 1;
        }
        remaining -= written;
    }
    debug_assert_eq!(remaining, 0);
    Ok(())
}
