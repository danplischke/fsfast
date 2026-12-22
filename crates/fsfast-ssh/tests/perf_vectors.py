#!/usr/bin/env python3
"""Writes tests/perf_vectors.txt: the expectations of tests/perf_vectors.rs.

Python's integers (`pow(b, e, m)`, `%`) and hashlib are the independent
implementation. Fixed seed, so a rerun writes the same file:

    python3 tests/perf_vectors.py > tests/perf_vectors.txt
"""

import hashlib
import random
import sys

rng = random.Random(0x5353485F50455246)
W = 1 << 64


def hx(data: bytes) -> str:
    return data.hex() if data else "-"


def be(value: int, length: int) -> bytes:
    return value.to_bytes(length, "big")


def window_bits(bits: int) -> int:
    # As bignum::window_bits: the public choice the vectors must cover.
    return min(range(1, 7), key=lambda w: -(-bits // w) + (1 << w))


def exponents(length: int):
    """(label, bytes) for the edge values of an exponent of `length` bytes."""
    if length == 0:
        yield "empty", b""
        return
    yield "zero", bytes(length)
    yield "one", be(1, length)
    yield "ones", b"\xff" * length
    # The top window of every width (at most 6 bits) lies in the top byte.
    yield "topzero", b"\x00" + b"\xff" * (length - 1)
    yield "random", rng.randbytes(length)


def modulus(limbs: int, short: int = 0) -> bytes:
    """A random odd modulus of `limbs` 64-bit limbs less `short` bytes."""
    length = limbs * 8 - short
    value = rng.getrandbits(length * 8) | 1 | (1 << (length * 8 - 1))
    return be(value, length)


def pow_row(label: str, base: bytes, exponent: bytes, mod: bytes) -> None:
    m = int.from_bytes(mod, "big")
    result = pow(int.from_bytes(base, "big"), int.from_bytes(exponent, "big"), m)
    print("pow", label, hx(base), hx(exponent), hx(mod), hx(be(result, len(mod))))


def pow_rows() -> None:
    # Exponent lengths on both sides of every change of window width (0, 1,
    # 4, 13, 43 and 122 bytes) and of every count of comb tables (16 bytes
    # each), over moduli that end in a block of 8 limbs, a block of 4, one
    # to three single limbs, and that are not whole limbs long.
    lengths = [0, 1, 3, 4, 12, 13, 16, 17, 42, 43, 64, 121, 122, 128]
    shapes = [(1, 0), (1, 7), (2, 0), (3, 3), (4, 0), (5, 0), (7, 1), (8, 0), (9, 0), (12, 0), (13, 5)]
    for limbs, short in shapes:
        mod = modulus(limbs, short)
        m = int.from_bytes(mod, "big")
        bases = [b"\x02", b"\x05", be(rng.randrange(m), len(mod))]
        turn = 0
        for length in lengths:
            for name, exponent in exponents(length):
                label = f"k{limbs}-{short}/w{window_bits(length * 8)}/{length}/{name}"
                pow_row(label, bases[turn % 3], exponent, mod)
                turn += 1
    # The longest exponents: 256 bytes is the limit of FixedBase, 257 is
    # beyond it, 2048 the limit of the module.
    for limbs, length in [(1, 256), (4, 256), (9, 256), (1, 257), (4, 257), (1, 2048)]:
        mod = modulus(limbs)
        for name, exponent in exponents(length):
            if name in ("ones", "topzero", "random"):
                pow_row(f"k{limbs}-0/long/{length}/{name}", b"\x02", exponent, mod)
    # Real sizes: 16, 17, 32 and 33 limbs (2048 bits and one limb more).
    for limbs in (16, 17, 32, 33):
        mod = modulus(limbs)
        m = int.from_bytes(mod, "big")
        for base in (b"\x02", be(rng.randrange(m), len(mod))):
            for length in (1, 43, 64):
                pow_row(f"k{limbs}-0/big/{length}/ones", base, b"\xff" * length, mod)
                pow_row(f"k{limbs}-0/big/{length}/random", base, rng.randbytes(length), mod)
    # Public bases: every case of pow_public_base. Empty, zero and one;
    # the generators; the largest word-sized base and the first that is
    # not; leading zero bytes; bases above the modulus and equal to it.
    for limbs, short in [(1, 0), (1, 7), (3, 0), (8, 0), (9, 2)]:
        mod = modulus(limbs, short)
        m = int.from_bytes(mod, "big")
        bases = [b"", b"\x00", b"\x01", b"\x02", b"\x03", b"\x05", b"\x07", b"\x80", b"\xff",
                 b"\x01\x00", b"\x00\x00\x02", b"\x00\x00\x00\xff", b"\x00\x01\x01",
                 be(m, len(mod)), be(m + 2, len(mod) + 1), be(m - 1, len(mod))]
        for base in bases:
            for exponent in (b"", b"\x00", b"\x01", b"\x02", b"\xff\xff\xff", rng.randbytes(20), rng.randbytes(64)):
                pow_row(f"k{limbs}-{short}/base", base, exponent, mod)
    # Moduli below the base: 2 and 255 against 3, 5, 7 and 0xfb.
    for mod in (b"\x03", b"\x05", b"\x07", b"\xfb", b"\x00\x00\x03"):
        for base in (b"\x02", b"\x05", b"\xff", b"\xfb"):
            for exponent in (b"\x00", b"\x01", b"\x03", b"\xff\xff", rng.randbytes(9)):
                pow_row("tiny/base", base, exponent, mod)


def knuth_cases(value: int, m: int):
    """What long division by 64-bit words meets for value mod m: the set of
    (estimate - true quotient word) seen, and whether the top limb of a
    partial remainder equalled the divisor's."""
    k = max(1, -(-m.bit_length() // 64))
    shift = 64 * k - m.bit_length()
    v, d = value << shift, m << shift
    top = d >> (64 * (k - 1))
    seen, equal = set(), False
    remainder = 0
    limbs = max(1, -(-v.bit_length() // 64))
    for i in reversed(range(limbs)):
        remainder = (remainder << 64) | ((v >> (64 * i)) & (W - 1))
        high = remainder >> (64 * k)
        low = (remainder >> (64 * (k - 1))) & (W - 1)
        if high >= top:
            estimate, equal = W - 1, True
        else:
            estimate = ((high << 64) | low) // top
        true = remainder // d
        seen.add(estimate - true)
        remainder -= true * d
    return seen, equal


def reduce_rows() -> None:
    # Limbs that make the quotient estimate of long division one or two too
    # large, and partial remainders whose top limb equals the divisor's:
    # random numbers never do (once in 2^63). Candidates are kept until
    # each case has 40 rows; then come plain random rows.
    special = [0, 1, 2, (1 << 63) - 1, 1 << 63, (1 << 63) + 1, W - 2, W - 1]
    want = {"plus1": 40, "plus2": 40, "exact": 40}
    tries = 0
    while any(want.values()):
        tries += 1
        if tries > 2_000_000:
            sys.exit(f"reduce: cases not found: {want}")
        k = rng.choice([1, 2, 2, 3, 3, 4, 5])
        n = rng.choice([1, 2, 3, 4, 6, 9])
        pick = lambda: rng.choice(special) if rng.random() < 0.8 else rng.getrandbits(64)
        prime = sum(pick() << (64 * i) for i in range(k))
        value = sum(pick() << (64 * i) for i in range(n))
        if prime < 2:
            continue
        m = prime - 1
        if m == 0:
            continue
        seen, equal = knuth_cases(value, m)
        case = "plus2" if 2 in seen else "plus1" if 1 in seen else "exact"
        if equal or not want[case]:
            continue
        want[case] -= 1
        reduce_row(case, be(value, n * 8), be(prime, k * 8))
    # A partial remainder with the divisor's top limb: the value is such a
    # remainder (below the modulus, same top limb) followed by more limbs.
    found = 0
    while found < 40:
        k = rng.choice([2, 3, 4])
        m = sum(rng.choice(special + [rng.getrandbits(64)]) << (64 * i) for i in range(k - 1))
        m |= (rng.getrandbits(64) | rng.choice([1, 1 << 40, 1 << 63])) << (64 * (k - 1))
        floor = (m >> (64 * (k - 1))) << (64 * (k - 1))
        if m == floor:
            continue
        value = rng.randrange(floor, m)
        for _ in range(rng.choice([1, 2, 3])):
            value = (value << 64) | rng.choice(special + [rng.getrandbits(64)])
        if not knuth_cases(value, m)[1]:
            continue
        found += 1
        reduce_row("equal", be(value, (value.bit_length() + 7) // 8), be(m + 1, k * 8))
    # Lengths that are not whole limbs, leading zero bytes and limbs on
    # either side, a value shorter than the prime, and the edges m - 1, m,
    # m + 1 and a multiple of m.
    for _ in range(60):
        plen = rng.randrange(1, 40)
        prime = rng.getrandbits(8 * plen) | 2
        m = prime - 1
        pad = rng.choice([0, 0, 1, 8, 17])
        vlen = rng.randrange(0, 80)
        for value in (rng.getrandbits(8 * vlen), m - 1, m, m + 1, m * rng.getrandbits(64)):
            length = max(vlen, (value.bit_length() + 7) // 8) + rng.choice([0, 0, 3, 16])
            reduce_row("shape", be(value, length), be(prime, plen + pad))
    # Real sizes: d of an RSA key and one of its primes (2048, 3072, 4096
    # and 16384 bits, the largest operand).
    for bits in (2048, 3072, 4096):
        for _ in range(2):
            prime = rng.getrandbits(bits // 2) | (1 << (bits // 2 - 1)) | 1
            reduce_row(f"rsa{bits}", rng.randbytes(bits // 8), be(prime, bits // 16))
    reduce_row("limit", rng.randbytes(2048), be(rng.getrandbits(16384) | 3 | (1 << 16383), 2048))


def reduce_row(label: str, value: bytes, prime: bytes) -> None:
    m = int.from_bytes(prime, "big") - 1
    print("reduce", label, hx(value), hx(prime), hx(be(int.from_bytes(value, "big") % m, len(prime))))


def kdf_rows() -> None:
    # RFC 4253, 7.2, with hashlib: K1 = HASH(K || H || X || session_id),
    # Kn = HASH(K || H || K1 || ... || K(n-1)), key = the first bytes.
    for name in ("sha1", "sha256", "sha384", "sha512"):
        digest = hashlib.new(name).digest_size
        for klen in (5, 261):
            k = be(klen - 4, 4) + rng.randbytes(klen - 4)
            h = rng.randbytes(digest)
            session = rng.randbytes(digest)
            lengths = (1, 12, digest - 1, digest, digest + 1, 2 * digest, 2 * digest + 1, 256)
            for turn, letter in enumerate("ABCDEF"):
                for length in lengths[turn % 2::2]:
                    key = hashlib.new(name, k + h + letter.encode() + session).digest()
                    while len(key) < length:
                        key += hashlib.new(name, k + h + key).digest()
                    print("kdf", name, hx(k), hx(h), letter, hx(session), length, hx(key[:length]))


print(f"# Generated by tests/perf_vectors.py: Python {sys.version.split()[0]}.")
print("# pow label base exponent modulus pow(base,exponent,modulus)")
print("# reduce label value prime value%(prime-1)")
print("# kdf hash K H letter session_id length key")
pow_rows()
reduce_rows()
kdf_rows()
