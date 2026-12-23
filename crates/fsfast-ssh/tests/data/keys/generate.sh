#!/usr/bin/env bash
# Makes the test keys of this directory. They are test keys made for this
# purpose; they protect nothing. The passphrase of every encrypted key is
# "fsfast-test". Running it again replaces every file here with new keys
# and new signatures; the tests pin none of their values. See README.md.
set -euo pipefail
cd "$(dirname "$0")"
P=fsfast-test
gen() { # file, then ssh-keygen arguments
  local f=$1; shift
  rm -f "$f" "$f.pub"
  ssh-keygen -q -f "$f" "$@"
}

# 1. OpenSSH format, unencrypted, every key type.
gen openssh_ed25519      -t ed25519 -N "" -C "ed25519 comment"
gen openssh_ecdsa_p256   -t ecdsa -b 256 -N "" -C "p256 comment"
gen openssh_ecdsa_p384   -t ecdsa -b 384 -N "" -C "p384 comment"
gen openssh_ecdsa_p521   -t ecdsa -b 521 -N "" -C "p521 comment"
gen openssh_rsa_2048     -t rsa -b 2048 -N "" -C "rsa comment"
gen openssh_rsa_3072     -t rsa -b 3072 -N "" -C ""
gen openssh_rsa_4096     -t rsa -b 4096 -N "" -C "rsa 4096"
gen openssh_rsa_1024     -t rsa -b 1024 -N "" -C "too small"

# 2. OpenSSH format, encrypted (bcrypt, 2 rounds to keep tests fast), every
#    cipher ssh-keygen -Z takes, and one key of every type with the default
#    cipher.
for c in aes256-ctr aes128-ctr aes192-ctr aes128-cbc aes192-cbc aes256-cbc \
         aes128-gcm@openssh.com aes256-gcm@openssh.com \
         chacha20-poly1305@openssh.com 3des-cbc; do
  gen "openssh_ed25519_enc_${c%@openssh.com}" -t ed25519 -N "$P" -a 2 -Z "$c" -C "enc $c"
done
gen openssh_ecdsa_p256_enc -t ecdsa -b 256 -N "$P" -a 2 -C "enc p256"
gen openssh_ecdsa_p384_enc -t ecdsa -b 384 -N "$P" -a 2 -C "enc p384"
gen openssh_ecdsa_p521_enc -t ecdsa -b 521 -N "$P" -a 2 -C "enc p521"
gen openssh_rsa_2048_enc   -t rsa -b 2048 -N "$P" -a 2 -C "enc rsa"
gen openssh_ed25519_rounds16 -t ed25519 -N "$P" -a 16 -C "16 rounds"

# 3. PEM forms written by ssh-keygen: -m PEM (PKCS#1, SEC1; legacy
#    encryption with a passphrase) and -m PKCS8.
gen pem_rsa_2048        -t rsa -b 2048 -m PEM -N ""
gen pem_rsa_2048_enc    -t rsa -b 2048 -m PEM -N "$P"
gen pem_ecdsa_p256      -t ecdsa -b 256 -m PEM -N ""
gen pem_ecdsa_p384      -t ecdsa -b 384 -m PEM -N ""
gen pem_ecdsa_p521      -t ecdsa -b 521 -m PEM -N ""
gen pem_ecdsa_p256_enc  -t ecdsa -b 256 -m PEM -N "$P"
gen pkcs8_rsa_2048      -t rsa -b 2048 -m PKCS8 -N ""
gen pkcs8_rsa_2048_enc  -t rsa -b 2048 -m PKCS8 -N "$P"
gen pkcs8_ecdsa_p256    -t ecdsa -b 256 -m PKCS8 -N ""
gen pkcs8_ecdsa_p384    -t ecdsa -b 384 -m PKCS8 -N ""
gen pkcs8_ecdsa_p521    -t ecdsa -b 521 -m PKCS8 -N ""
gen pkcs8_ecdsa_p256_enc -t ecdsa -b 256 -m PKCS8 -N "$P"
# (ssh-keygen of OpenSSH 10.6p1 with LibreSSL 3.3.6 cannot write Ed25519 as
# PKCS#8: "error in libcrypto"; openssl makes that one below.)

# 4. Forms written by openssl. `ssh-keygen -y` gives the public key lines.
pub() { ssh-keygen -y -P "${2:-}" -f "$1" > "$1.pub"; }
openssl genpkey -algorithm ed25519 -out openssl_pkcs8_ed25519; chmod 600 openssl_pkcs8_ed25519
openssl pkcs8 -topk8 -in openssl_pkcs8_ed25519 -v2 aes-256-cbc -v2prf hmacWithSHA256 \
  -iter 2048 -passout "pass:$P" -out openssl_pkcs8_ed25519_enc_aes256_sha256
openssl pkcs8 -topk8 -in pem_rsa_2048 -v2 aes-256-cbc -v2prf hmacWithSHA256 \
  -iter 2048 -passout "pass:$P" -out openssl_pkcs8_rsa_enc_aes256_sha256
openssl pkcs8 -topk8 -in pem_rsa_2048 -v2 aes-128-cbc -v2prf hmacWithSHA1 \
  -iter 2048 -passout "pass:$P" -out openssl_pkcs8_rsa_enc_aes128_sha1
openssl pkcs8 -topk8 -in pem_ecdsa_p384 -v2 aes-192-cbc -v2prf hmacWithSHA256 \
  -iter 2048 -passout "pass:$P" -out openssl_pkcs8_ecdsa_p384_enc_aes192_sha256
openssl pkcs8 -topk8 -in pem_rsa_2048 -v2 des3 \
  -iter 2048 -passout "pass:$P" -out openssl_pkcs8_rsa_enc_des3
openssl pkcs8 -topk8 -in pem_rsa_2048 -scrypt -scrypt_N 1024 \
  -passout "pass:$P" -out openssl_pkcs8_rsa_enc_scrypt
openssl rsa -in pem_rsa_2048 -traditional -aes128 -passout "pass:$P" -out openssl_legacy_rsa_aes128
openssl rsa -in pem_rsa_2048 -traditional -aes192 -passout "pass:$P" -out openssl_legacy_rsa_aes192
openssl rsa -in pem_rsa_2048 -traditional -aes256 -passout "pass:$P" -out openssl_legacy_rsa_aes256
openssl rsa -in pem_rsa_2048 -traditional -des3   -passout "pass:$P" -out openssl_legacy_rsa_des3
openssl ec -in pem_ecdsa_p521 -aes256 -passout "pass:$P" -out openssl_legacy_ecdsa_p521_aes256
# SEC1 keys without the optional public key: one that names its curve and
# one with explicit curve parameters.
openssl ec -in pem_ecdsa_p256 -no_public -param_enc named_curve -out openssl_sec1_p256_no_public
openssl ec -in pem_ecdsa_p256 -no_public -param_enc explicit -out openssl_sec1_p256_explicit_params
chmod 600 openssl_*
# Keys that name their curve (LibreSSL's ssh-keygen above writes explicit
# parameters), in SEC1 and in PKCS#8, and an RSA PKCS#8 file as openssl
# writes it.
openssl ecparam -name secp384r1 -genkey -noout -out openssl_sec1_p384
openssl ecparam -name secp521r1 -genkey -noout -out openssl_sec1_p521
# SEC1 keys as `openssl ecparam -genkey` writes them without -noout: an
# EC PARAMETERS block (the curve's name) in front of the EC PRIVATE KEY
# block.
openssl ecparam -name prime256v1 -genkey -out openssl_sec1_p256_with_params
openssl ecparam -name secp384r1 -genkey -out openssl_sec1_p384_with_params
openssl ecparam -name secp521r1 -genkey -out openssl_sec1_p521_with_params
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out openssl_pkcs8_ecdsa_p256
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-384 -out openssl_pkcs8_ecdsa_p384
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-521 -out openssl_pkcs8_ecdsa_p521
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out openssl_pkcs8_rsa_2048
chmod 600 openssl_*
for f in openssl_sec1_p384 openssl_sec1_p521 openssl_pkcs8_ecdsa_p256 openssl_pkcs8_ecdsa_p384 \
         openssl_pkcs8_ecdsa_p521 openssl_pkcs8_rsa_2048 openssl_sec1_p256_explicit_params \
         openssl_sec1_p256_with_params openssl_sec1_p384_with_params \
         openssl_sec1_p521_with_params; do
  ssh-keygen -y -f "$f" > "$f.pub"
done
# The public key lines of the openssl keys: `ssh-keygen -y` for those it
# reads; for Ed25519 in PKCS#8 (the system ssh-keygen, built with LibreSSL
# 3.3.6, cannot read it) the blob is put together from the 32 bytes at the
# end of openssl's SubjectPublicKeyInfo.
for f in openssl_pkcs8_rsa_enc_aes256_sha256 openssl_pkcs8_rsa_enc_aes128_sha1 \
         openssl_pkcs8_ecdsa_p384_enc_aes192_sha256 openssl_legacy_rsa_aes128 \
         openssl_legacy_rsa_aes192 openssl_legacy_rsa_aes256 \
         openssl_legacy_ecdsa_p521_aes256 openssl_sec1_p256_no_public; do
  ssh-keygen -y -P "$P" -f "$f" > "$f.pub"
done
printf 'ssh-ed25519 %s\n' "$( (printf '\0\0\0\013ssh-ed25519\0\0\0\040'
  openssl pkey -in openssl_pkcs8_ed25519 -pubout -outform DER | tail -c 32) | base64)" \
  > openssl_pkcs8_ed25519.pub
# The encrypted file holds the same key.
cp openssl_pkcs8_ed25519.pub openssl_pkcs8_ed25519_enc_aes256_sha256.pub

# 4b. RSA keys of two shapes that neither program writes by default.
#     p < q: openssl and ssh-keygen put the larger prime first; RFC 8017
#     does not ask for that. swap_primes.py exchanges the primes of
#     pem_rsa_2048 (same key pair, so the same public key), and `ssh-keygen
#     -p` rewrites a copy in OpenSSH's format, which keeps the order.
#     e = 3: the smallest public exponent, in PKCS#8 and in OpenSSH's
#     format.
python3 swap_primes.py pem_rsa_2048 > pem_rsa_2048_p_lt_q
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -pkeyopt rsa_keygen_pubexp:3 \
  -out openssl_pkcs8_rsa_2048_e3
cp pem_rsa_2048_p_lt_q openssh_rsa_2048_p_lt_q
cp openssl_pkcs8_rsa_2048_e3 openssh_rsa_2048_e3
chmod 600 pem_rsa_2048_p_lt_q openssl_pkcs8_rsa_2048_e3 openssh_rsa_2048_p_lt_q openssh_rsa_2048_e3
ssh-keygen -q -p -N "" -f openssh_rsa_2048_p_lt_q
ssh-keygen -q -p -N "" -f openssh_rsa_2048_e3
for f in pem_rsa_2048_p_lt_q openssl_pkcs8_rsa_2048_e3 openssh_rsa_2048_p_lt_q openssh_rsa_2048_e3; do
  ssh-keygen -y -f "$f" > "$f.pub"
done

# 5. Signatures made by other implementations, for the signing tests.
printf 'fsfast test message\n' > message.txt
# `ssh-keygen -Y sign` (PROTOCOL.sshsig) for every key it can read; the
# armour is removed so the tests need no base64 decoder of their own.
# Ed25519 and RSA signatures are deterministic, so the tests compare bytes.
askpass=$(mktemp); printf '#!/bin/sh\necho %s\n' "$P" > "$askpass"; chmod 700 "$askpass"
for f in openssh_* pem_* pkcs8_* openssl_legacy_rsa_aes128 openssl_sec1_* \
         openssl_pkcs8_ecdsa_p256 openssl_pkcs8_ecdsa_p384 openssl_pkcs8_ecdsa_p521 \
         openssl_pkcs8_rsa_2048 openssl_pkcs8_rsa_2048_e3; do
  case $f in *.pub|*.sshsig|*.sig|*.blob|*3des*|*_1024) continue ;; esac
  rm -f message.txt.sig
  SSH_ASKPASS="$askpass" SSH_ASKPASS_REQUIRE=force \
    ssh-keygen -q -Y sign -f "$f" -n fsfast-test message.txt </dev/null
  sed '1d;$d' message.txt.sig | base64 -d > "$f.sshsig"
  rm -f message.txt.sig
done
rm -f "$askpass"
# RSA PKCS#1 v1.5 with SHA-256 (rsa-sha2-256) and Ed25519 by openssl: the
# bare signatures.
openssl dgst -sha256 -sign pem_rsa_2048 -out pem_rsa_2048.rsa-sha2-256.sig message.txt
openssl dgst -sha512 -sign pem_rsa_2048 -out pem_rsa_2048.rsa-sha2-512.sig message.txt
openssl pkeyutl -sign -inkey openssl_pkcs8_ed25519 -rawin -in message.txt \
  -out openssl_pkcs8_ed25519.ed25519.sig
# RSA PKCS#1 v1.5 with SHA-1 (ssh-rsa) by openssl, for the keys of every
# size: what our own RSA code (src/keys/rsa_sha1.rs) must produce byte for
# byte. openssl does not read the OpenSSH format, so those keys are
# rewritten as PKCS#1 in a temporary directory first.
openssl dgst -sha1 -sign pem_rsa_2048 -out pem_rsa_2048.ssh-rsa.sig message.txt
tmp=$(mktemp -d)
for f in openssh_rsa_2048 openssh_rsa_3072 openssh_rsa_4096; do
  cp "$f" "$tmp/$f"; chmod 600 "$tmp/$f"
  ssh-keygen -q -p -m PEM -N "" -f "$tmp/$f"
  openssl dgst -sha1 -sign "$tmp/$f" -out "$f.ssh-rsa.sig" message.txt
done
# Genuine rsa-sha2-256 and rsa-sha2-512 signatures by the 1024-bit key: what
# our verifier must refuse because of the key's size and for no other
# reason (tests/transport_codec.rs).
f=openssh_rsa_1024
cp "$f" "$tmp/$f"; chmod 600 "$tmp/$f"
ssh-keygen -q -p -m PEM -N "" -f "$tmp/$f"
openssl dgst -sha256 -sign "$tmp/$f" -out "$f.rsa-sha2-256.sig" message.txt
openssl dgst -sha512 -sign "$tmp/$f" -out "$f.rsa-sha2-512.sig" message.txt
rm -rf "$tmp"
# The same three kinds of signature for the keys of section 4b. openssl
# signs with the file it can read; the OpenSSH file holds the same key.
for pair in pem_rsa_2048_p_lt_q:pem_rsa_2048_p_lt_q pem_rsa_2048_p_lt_q:openssh_rsa_2048_p_lt_q \
            openssl_pkcs8_rsa_2048_e3:openssl_pkcs8_rsa_2048_e3 \
            openssl_pkcs8_rsa_2048_e3:openssh_rsa_2048_e3; do
  openssl dgst -sha1 -sign "${pair%:*}" -out "${pair#*:}.ssh-rsa.sig" message.txt
  openssl dgst -sha256 -sign "${pair%:*}" -out "${pair#*:}.rsa-sha2-256.sig" message.txt
  openssl dgst -sha512 -sign "${pair%:*}" -out "${pair#*:}.rsa-sha2-512.sig" message.txt
done
# A message whose ssh-rsa signature begins with a zero byte (one in 256
# does), for the length of the signature: I2OSP keeps the leading zero.
i=0
while :; do
  printf 'fsfast test message %d\n' "$i" > message_leading_zero.txt
  openssl dgst -sha1 -sign pem_rsa_2048 -out pem_rsa_2048.ssh-rsa.leading-zero.sig \
    message_leading_zero.txt
  [ "$(head -c 1 pem_rsa_2048.ssh-rsa.leading-zero.sig | xxd -p)" = 00 ] && break
  i=$((i + 1))
done
# A certificate as OpenSSH writes it (PROTOCOL.certkeys): the Ed25519 key
# signed by the P-256 key as certificate authority; the blob without the
# base64 of the `-cert.pub` line. We do not support certificates: the
# tests need a well-formed one to show that it is refused for being one.
tmp=$(mktemp -d)
cp openssh_ecdsa_p256 "$tmp/ca"; chmod 600 "$tmp/ca"
cp openssh_ed25519.pub "$tmp/user.pub"
ssh-keygen -q -s "$tmp/ca" -I "fsfast test certificate" -n fsfast "$tmp/user.pub"
cut -d' ' -f2 "$tmp/user-cert.pub" | base64 -d > openssh_ed25519.cert.blob
rm -rf "$tmp"
# The explicit parameters of the three curves as openssl writes them, for
# the test of the digests in src/keys/pkcs.rs.
for c in prime256v1 secp384r1 secp521r1; do
  openssl ecparam -name "$c" -param_enc explicit -outform DER -out "ecparams_$c.der"
done
