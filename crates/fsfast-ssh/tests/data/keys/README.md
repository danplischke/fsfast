# Test keys

These are test keys made for this purpose; they protect nothing. The
passphrase of every encrypted key is `fsfast-test`.

Everything here is written by `generate.sh` in this directory (run it as
`bash generate.sh`; it holds the exact commands and replaces every file).
The tests pin no value of a key: they compare what `fsfast_ssh::keys` reads
with the `.pub` and signature files made by the same run. The files were
made on macOS with

- `ssh-keygen` of OpenSSH_10.6p1, LibreSSL 3.3.6 (the system's), and
- `openssl` of OpenSSL 4.1.1.

Another build writes other forms in places: an ssh-keygen linked against
OpenSSL names the curve of an EC key where LibreSSL writes explicit curve
parameters, and can write Ed25519 as PKCS#8. The tests that look at these
forms (`keys_pem.rs`, `sec1_keys_are_read`) would then need the file names
adjusted.

## Files

| Files | Made by | What |
|---|---|---|
| `openssh_<type>` | `ssh-keygen -t ...` | OpenSSH format, unencrypted; `openssh_rsa_1024` is below our minimum |
| `openssh_ed25519_enc_<cipher>` | `ssh-keygen -Z <cipher> -a 2` | encrypted with each cipher of OpenSSH's table (`3des-cbc` is one we refuse) |
| `openssh_<type>_enc`, `openssh_ed25519_rounds16` | `ssh-keygen -a 2`, `-a 16` | encrypted with the default cipher |
| `pem_*` | `ssh-keygen -m PEM` | PKCS#1 and SEC1; `_enc`: legacy encryption (`Proc-Type`, `DEK-Info: AES-128-CBC`) |
| `pkcs8_*` | `ssh-keygen -m PKCS8` | PKCS#8; `_enc`: PBES2 with PBKDF2 (HMAC-SHA-1) and AES-128-CBC |
| `openssl_pkcs8_*` | `openssl genpkey`, `openssl pkcs8 -topk8` | PKCS#8, and PBES2 with the PRF and cipher in the name; `des3` and `scrypt` are ones we refuse |
| `openssl_legacy_*` | `openssl rsa -traditional -aes...`, `openssl ec -aes256` | legacy encryption; `des3` is one we refuse |
| `openssl_sec1_*` | `openssl ecparam -genkey`, `openssl ec` | SEC1 with a named curve, without the public key, with explicit parameters |
| `openssl_sec1_<curve>_with_params` | `openssl ecparam -name <curve> -genkey` (without `-noout`) | SEC1 with an `EC PARAMETERS` block in front of the key block; not in the tests' `LOADABLE` list, whose helpers take one block a file (`keys_pem.rs`, `ec_parameters_blocks_before_the_key_are_skipped`) |
| `pem_rsa_2048_p_lt_q`, `openssh_rsa_2048_p_lt_q` | `swap_primes.py pem_rsa_2048` (in this directory), then `ssh-keygen -p` on a copy | the key pair of `pem_rsa_2048` with the smaller prime first, in PKCS#1 and in OpenSSH's format (both programs write the larger first) |
| `openssl_pkcs8_rsa_2048_e3`, `openssh_rsa_2048_e3` | `openssl genpkey -pkeyopt rsa_keygen_pubexp:3`, then `ssh-keygen -p` on a copy | an RSA key with the public exponent 3, in PKCS#8 and in OpenSSH's format |
| `<key>.pub` | `ssh-keygen` (when it made the key) or `ssh-keygen -y` | the public key line; for `openssl_pkcs8_ed25519*` it is put together from the last 32 bytes of `openssl pkey -pubout -outform DER`, as this ssh-keygen cannot read Ed25519 in PKCS#8 |
| `message.txt` | `printf` | the signed message |
| `<key>.sshsig` | `ssh-keygen -Y sign -n fsfast-test message.txt` | the signature file (OpenSSH PROTOCOL.sshsig) without its armour |
| `pem_rsa_2048.rsa-sha2-256.sig`, `.rsa-sha2-512.sig` | `openssl dgst -sha256 -sign`, `-sha512` | bare RSASSA-PKCS1-v1_5 signatures of `message.txt` |
| `pem_rsa_2048.ssh-rsa.sig`, `openssh_rsa_<2048,3072,4096>.ssh-rsa.sig` | `openssl dgst -sha1 -sign` (the OpenSSH keys rewritten as PKCS#1 with `ssh-keygen -p -m PEM` on a copy) | bare RSASSA-PKCS1-v1_5 signatures of `message.txt` with SHA-1: what `ssh-rsa` signs |
| `openssh_rsa_1024.rsa-sha2-256.sig`, `.rsa-sha2-512.sig` | `openssl dgst -sha256 -sign`, `-sha512` (the key rewritten as PKCS#1 with `ssh-keygen -p -m PEM` on a copy) | genuine bare signatures of `message.txt` by the key below our minimum: the verifier refuses them for the key's size alone (`transport_codec.rs`, `genuine_signatures_of_a_1024_bit_rsa_key_are_refused`) |
| `<key>.ssh-rsa.sig`, `.rsa-sha2-256.sig`, `.rsa-sha2-512.sig` of the four keys above | `openssl dgst -sha1 -sign`, `-sha256`, `-sha512` (for the OpenSSH files with the file they were copied from) | the same three kinds of bare signature of `message.txt` |
| `message_leading_zero.txt`, `pem_rsa_2048.ssh-rsa.leading-zero.sig` | a search loop over `openssl dgst -sha1 -sign` | a message whose SHA-1 signature begins with a zero byte, and that signature |
| `openssl_pkcs8_ed25519.ed25519.sig` | `openssl pkeyutl -sign -rawin` | bare Ed25519 signature of `message.txt` |
| `openssh_ed25519.cert.blob` | `ssh-keygen -s` (the P-256 key as certificate authority, on copies), then `base64 -d` of the line's second field | the key blob of an `ssh-ed25519-cert-v01@openssh.com` user certificate for `openssh_ed25519`: well formed, and refused because we do not support certificates (`agent_codec.rs`) |
| `ecparams_<curve>.der` | `openssl ecparam -name <curve> -param_enc explicit -outform DER` | the explicit parameters of the three curves |

## Values pinned in the source

These do not depend on the keys and stay valid when `generate.sh` runs
again.

- `src/keys/crypt.rs`, `bytes_to_key_matches_openssl`: the key printed by

  ```sh
  openssl enc -aes-256-cbc -md md5 -pass pass:fsfast-test -S 0102030405060708 -P
  ```

  (and its first 16 bytes, which `-aes-128-cbc` prints).
- `src/keys/crypt.rs`, `pbkdf2_vectors`: the first vectors of RFC 6070 for
  HMAC-SHA-1, and for HMAC-SHA-256 the output of

  ```sh
  openssl kdf -keylen 32 -kdfopt digest:SHA256 -kdfopt pass:fsfast-test \
    -kdfopt hexsalt:0102030405060708 -kdfopt iter:2048 PBKDF2
  ```

- `src/keys/pkcs.rs`, `EXPLICIT_CURVES`: SHA-256 over the prime, a, b, the
  base point and the order of each curve (each with a four-byte length;
  leading zero bytes of the numbers removed), checked by the unit test there
  against `ecparams_<curve>.der`.

## The check by ssh-keygen

`FSFAST_TEST_SSH_KEYGEN=1 cargo test -p fsfast-ssh --test keys_sign` also
has the system's `ssh-keygen -Y verify` check a signature made by us with
every key and each of its algorithms.
