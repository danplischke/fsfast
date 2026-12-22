#!/usr/bin/env python3
"""Rewrites a PKCS#1 RSA private key with its two primes exchanged.

    python3 swap_primes.py pem_rsa_2048 > pem_rsa_2048_p_lt_q

openssl and ssh-keygen always write the larger prime as p. RFC 8017 (3.2)
does not ask for that order, and a key with p < q is a different input for
the Chinese remainder arithmetic (m1 - m2 is taken modulo the smaller
number). This makes one from a key they wrote: p and q exchanged, the two
exponents exchanged with them, and the coefficient computed anew as
(new q)^-1 mod (new p). n, e and d stay, so it is the same key pair.

Standard library only. Called by generate.sh; the input is a test key.
"""
import base64
import sys


def read_der(data, at):
    """(tag, contents, index after) of the value at `at`."""
    tag, first = data[at], data[at + 1]
    at += 2
    if first < 0x80:
        length = first
    else:
        count = first & 0x7F
        length = int.from_bytes(data[at:at + count], "big")
        at += count
    return tag, data[at:at + length], at + length


def write_der(tag, contents):
    length = len(contents)
    if length < 0x80:
        head = bytes([length])
    else:
        digits = length.to_bytes((length.bit_length() + 7) // 8, "big")
        head = bytes([0x80 | len(digits)]) + digits
    return bytes([tag]) + head + contents


def write_integer(value):
    # One byte more than the bits need when the top bit would be set.
    return write_der(0x02, value.to_bytes(value.bit_length() // 8 + 1, "big"))


def main():
    lines = open(sys.argv[1]).read().split("\n")
    if lines[0] != "-----BEGIN RSA PRIVATE KEY-----" or any(":" in line for line in lines):
        sys.exit("expected an unencrypted PKCS#1 file (-----BEGIN RSA PRIVATE KEY-----)")
    der = base64.b64decode("".join(line for line in lines if not line.startswith("-----")))
    tag, body, end = read_der(der, 0)
    assert tag == 0x30 and end == len(der)
    numbers, at = [], 0
    while at < len(body):
        tag, contents, at = read_der(body, at)
        assert tag == 0x02
        numbers.append(int.from_bytes(contents, "big"))
    version, n, e, d, p, q, dp, dq, qinv = numbers
    assert version == 0 and p * q == n and p > q
    assert dp == d % (p - 1) and dq == d % (q - 1) and qinv * q % p == 1
    p, q, dp, dq = q, p, dq, dp
    qinv = pow(q, -1, p)
    assert p < q and qinv * q % p == 1
    out = write_der(0x30, b"".join(write_integer(x) for x in (0, n, e, d, p, q, dp, dq, qinv)))
    text = base64.b64encode(out).decode()
    print("-----BEGIN RSA PRIVATE KEY-----")
    for i in range(0, len(text), 64):
        print(text[i:i + 64])
    print("-----END RSA PRIVATE KEY-----")


if __name__ == "__main__":
    main()
