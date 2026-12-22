#!/usr/bin/env python3
"""Writes transport_vectors.txt: SSH binary packets built with the Python
`cryptography` package (OpenSSL underneath) and the standard library's hmac,
from the text of RFC 4253 section 6, RFC 4344 section 4, RFC 5647 section 7,
OpenSSH's PROTOCOL (1.5 to 1.7) and PROTOCOL.chacha20poly1305. Nothing here
shares code with fsfast.

Run with a Python that has `cryptography`:  python3 transport_vectors.py

Line formats (hex fields):
  keys <cipher> <mac|-> <key> <iv> <mac_key|->
  packet <sequence> <payload> <padding> <wire>
The packets after a `keys` line are one stream: counters go on from packet to
packet. Keys, IVs and payloads come from SHA-256 of fixed labels, so the file
is reproducible.
"""
import hashlib
import hmac as hmac_mod
import os
import struct

from cryptography.hazmat.primitives import poly1305
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.ciphers.aead import AESGCM


def stream(label, n):
    out = b""
    i = 0
    while len(out) < n:
        out += hashlib.sha256(f"fsfast-transport-vector:{label}:{i}".encode()).digest()
        i += 1
    return out[:n]


def padding_len(payload_len, block, length_outside):
    counted = (1 if length_outside else 5) + payload_len
    pad = block - counted % block
    return pad + block if pad < 4 else pad


def chacha(key, counter, nonce8, data):
    # cryptography's 16-byte "nonce" is the 64-bit little-endian block
    # counter followed by the 64-bit nonce of the original ChaCha20.
    full = struct.pack("<Q", counter) + nonce8
    return Cipher(algorithms.ChaCha20(key, full), mode=None).encryptor().update(data)


CASES = []
for cipher, key_len in (("aes128-gcm@openssh.com", 16), ("aes256-gcm@openssh.com", 32)):
    CASES.append((cipher, None, key_len, 12, 0))
CASES.append(("chacha20-poly1305@openssh.com", None, 64, 0, 0))
for cipher, key_len in (("aes128-ctr", 16), ("aes192-ctr", 24), ("aes256-ctr", 32)):
    for mac, mac_len in (
        ("hmac-sha2-256", 32),
        ("hmac-sha2-512", 64),
        ("hmac-sha2-256-etm@openssh.com", 32),
        ("hmac-sha2-512-etm@openssh.com", 64),
    ):
        CASES.append((cipher, mac, key_len, 16, mac_len))

# Sequence numbers wrap from 2^32 - 1 to 0 inside the stream.
SEQUENCES = [0xFFFFFFFE, 0xFFFFFFFF, 0, 1, 2]
PAYLOAD_LENS = [1, 11, 12, 300, 2]

lines = [
    "# Written by transport_vectors.py with the Python cryptography package; do not edit.",
]
for cipher, mac, key_len, iv_len, mac_len in CASES:
    label = f"{cipher}:{mac}"
    key = stream(label + ":key", key_len)
    iv = stream(label + ":iv", iv_len)
    if cipher.endswith("ctr"):
        # The counter starts two blocks before 2^128 - 1 ... so that it
        # wraps around inside the first packets (RFC 4344: arithmetic is
        # modulo 2^128).
        iv = b"\xff" * 15 + b"\xfe"
    if "gcm" in cipher:
        # The invocation counter wraps from 2^64 - 1 to 0 after the second
        # packet (RFC 5647, 7.1: a 64-bit counter).
        iv = iv[:4] + b"\xff" * 7 + b"\xfe"
    mac_key = stream(label + ":mac", mac_len)
    lines.append(
        f"keys {cipher} {mac or '-'} {key.hex()} {iv.hex() or '-'} {mac_key.hex() or '-'}"
    )
    ctr = None
    if cipher.endswith("ctr"):
        ctr = Cipher(algorithms.AES(key), modes.CTR(iv)).encryptor()
    invocation = int.from_bytes(iv[4:], "big") if "gcm" in cipher else 0
    for n, (sequence, payload_len) in enumerate(zip(SEQUENCES, PAYLOAD_LENS)):
        payload = stream(f"{label}:payload:{n}", payload_len)
        aead = mac is None
        etm = mac is not None and "etm" in mac
        block = 8 if "chacha" in cipher else 16
        pad = stream(f"{label}:padding:{n}", padding_len(payload_len, block, aead or etm))
        body = bytes([len(pad)]) + payload + pad
        length = struct.pack(">I", len(body))
        seq = struct.pack(">I", sequence)
        if "gcm" in cipher:
            nonce = iv[:4] + struct.pack(">Q", invocation)
            invocation = (invocation + 1) % 2**64
            wire = length + AESGCM(key).encrypt(nonce, body, length)
        elif "chacha" in cipher:
            k2, k1 = key[:32], key[32:]
            nonce8 = struct.pack(">Q", sequence)
            enc_len = chacha(k1, 0, nonce8, length)
            poly_key = chacha(k2, 0, nonce8, bytes(32))
            enc_body = chacha(k2, 1, nonce8, body)
            tag = poly1305.Poly1305.generate_tag(poly_key, enc_len + enc_body)
            wire = enc_len + enc_body + tag
        else:
            digest = hashlib.sha512 if "512" in mac else hashlib.sha256
            if etm:
                enc = length + ctr.update(body)
                wire = enc + hmac_mod.new(mac_key, seq + enc, digest).digest()
            else:
                tag = hmac_mod.new(mac_key, seq + length + body, digest).digest()
                wire = ctr.update(length + body) + tag
        lines.append(f"packet {sequence} {payload.hex()} {pad.hex()} {wire.hex()}")

path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "transport_vectors.txt")
with open(path, "w") as f:
    f.write("\n".join(lines) + "\n")
print(f"{path}: {len(lines) - 1} lines")
