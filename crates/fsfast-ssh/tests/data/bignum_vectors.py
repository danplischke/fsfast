#!/usr/bin/env python3
"""Known-answer vectors for crates/fsfast-ssh/src/bignum.rs, from Python's
pow(b, e, m), pow(a, -1, m), *, +, - and %.

    python3 bignum_vectors.py modexp > bignum_modexp.txt
    python3 bignum_vectors.py reduce > bignum_reduce.txt
    python3 bignum_vectors.py arith > bignum_arith.txt

Fields are hex strings of whole bytes, exactly the bytes handed to the
function (leading zero bytes are part of the input; "-" is the empty
string). The result is padded to the length of the modulus (of the prime).
"""
import random, sys

rng = random.Random(0x66736661)  # fixed seed: the files are reproducible

def hx(b): return b.hex() or "-"
def be(n, length=None):
    return n.to_bytes(length if length is not None else (n.bit_length() + 7) // 8, "big")
def odd(bits):
    return rng.getrandbits(bits) | (1 << (bits - 1)) | 1

# Limb counts between the ones above: the boundary cases stop at 5 limbs
# (257 bits) and the sizes of the groups are multiples of 8 limbs. A loop
# that handles limbs in blocks, or a carry that only shows with an odd
# number of them, is first seen here. Appended to each list, so that the
# lines before them stay as they were.
LIMBS = (6, 7, 9, 10, 11, 12, 13, 14, 15)
def ones(limbs): return (1 << (64 * limbs)) - 1
def top(limbs): return 1 << (64 * limbs - 1)

def modexp():
    out = []
    def case(label, b, e, m):
        r = pow(int.from_bytes(b, "big"), int.from_bytes(e, "big"), int.from_bytes(m, "big"))
        out.append((label, hx(b), hx(e), hx(m), hx(be(r, len(m)))))
    # One limb and smaller.
    for m in (3, 5, 0xff, 0xfffb, 0xffffffffffffffc5, 0x8000000000000001, 0xffffffffffffffff):
        mb = be(m)
        for b in (0, 1, 2, m - 1, m, m + 1, rng.getrandbits(64), rng.getrandbits(200)):
            for e in (b"", b"\0", b"\1", b"\2", b"\0\0\3", be(rng.getrandbits(64)), be(m - 1)):
                case("one-limb", be(b), e, mb)
    # Limb boundaries: 63, 64, 65, 127, 128, 129, 191, 192, 193 bits.
    for bits in (63, 64, 65, 127, 128, 129, 191, 192, 193, 255, 256, 257):
        for _ in range(3):
            m = odd(bits)
            for b in (0, 1, m - 1, m, m + 1, rng.getrandbits(bits), rng.getrandbits(3 * bits + 5)):
                case("boundary-%d" % bits, be(b), be(rng.getrandbits(bits)), be(m))
        m = odd(bits)
        case("boundary-%d-e0" % bits, be(rng.getrandbits(bits)), b"", be(m))
        case("boundary-%d-e1" % bits, be(rng.getrandbits(bits)), b"\1", be(m))
        case("boundary-%d-ezeros" % bits, be(rng.getrandbits(bits)), b"\0\0\0" + be(rng.getrandbits(70)), be(m))
        case("boundary-%d-mzeros" % bits, be(rng.getrandbits(bits)), be(rng.getrandbits(70)), b"\0\0\0" + be(m))
        case("boundary-%d-bzeros" % bits, bytes(11) + be(rng.getrandbits(bits)), be(rng.getrandbits(70)), be(m))
    # Extreme limbs: all ones and 2^k + 1.
    for limbs in (1, 2, 3, 4):
        for m in ((1 << (64 * limbs)) - 1, (1 << (64 * limbs - 1)) + 1, (1 << (64 * limbs)) + 1):
            for b in (m - 1, m - 2, (1 << (64 * limbs)) - 1, 2):
                case("extreme-%d" % limbs, be(b), be(rng.getrandbits(64 * limbs)), be(m))
                case("extreme-%d" % limbs, be(b), be((1 << (64 * limbs)) - 1), be(m))
    # The sizes of the groups: 2048, 4096 and 8192 bits, and the limit.
    for bits, ebits in ((2048, 2048), (2048, 512), (4096, 4096), (4096, 640), (8192, 1024), (8192, 8192)):
        m = odd(bits)
        case("size-%d-e%d" % (bits, ebits), be(rng.getrandbits(bits)), be(rng.getrandbits(ebits) | 1 << (ebits - 1)), be(m))
    for bits in (2048, 4096, 8192):
        m = odd(bits)
        e = be(rng.getrandbits(256))
        case("size-%d-b0" % bits, b"", e, be(m))
        case("size-%d-b0byte" % bits, b"\0", e, be(m))
        case("size-%d-b1" % bits, b"\1", e, be(m))
        case("size-%d-bm1" % bits, be(m - 1), e, be(m))
        case("size-%d-bm" % bits, be(m), e, be(m))
        case("size-%d-bbig" % bits, be(m + rng.getrandbits(bits - 2)), e, be(m))
        case("size-%d-e0" % bits, be(rng.getrandbits(bits)), b"", be(m))
        case("size-%d-e1" % bits, be(rng.getrandbits(bits)), b"\1", be(m))
        case("size-%d-ezeros" % bits, be(rng.getrandbits(bits)), bytes(5) + be(rng.getrandbits(200)), be(m))
    m = odd(16384)
    case("limit-16384", be(rng.getrandbits(16384), 2048), be(rng.getrandbits(128)), be(m))
    case("limit-16384-fullmask", b"\xff" * 2048, b"\0" * 14 + be(65537), b"\xff" * 2048)
    for limbs in LIMBS:
        bits = 64 * limbs
        for _ in range(3):
            m = odd(bits)
            for b in (rng.getrandbits(bits), m - 1, ones(limbs), rng.getrandbits(2 * bits + 7)):
                case("limbs-%d" % limbs, be(b), be(rng.getrandbits(bits)), be(m))
        m = ones(limbs)
        for b in (m - 1, m - 2, rng.getrandbits(bits), 2):
            case("limbs-%d-allones" % limbs, be(b), be(rng.getrandbits(bits)), be(m))
            case("limbs-%d-allones" % limbs, be(b), be(ones(limbs)), be(m))
        m = top(limbs) + 1
        for b in (m - 1, ones(limbs), rng.getrandbits(bits)):
            case("limbs-%d-topbit" % limbs, be(b), be(ones(limbs)), be(m))
        # One bit in the top limb: as few bits as this many limbs can hold.
        m = odd(bits - 63)
        case("limbs-%d-lowtop" % limbs, be(ones(limbs)), be(rng.getrandbits(bits)), be(m))
    return out

def reduce():
    out = []
    def case(label, v, p):
        r = int.from_bytes(v, "big") % (int.from_bytes(p, "big") - 1)
        out.append((label, hx(v), hx(p), hx(be(r, len(p)))))
    for p in (2, 3, 4, 5, 0xff, 0x100, 0x101, 0xffffffffffffffc5, 1 << 64, (1 << 64) + 1, (1 << 64) + 2):
        for v in (0, 1, p - 2, p - 1, p, p + 1, 2 * p - 2, 2 * p - 1, rng.getrandbits(64), rng.getrandbits(300)):
            case("small", be(v), be(p))
        case("small-vempty", b"", be(p))
        case("small-vzeros", bytes(3) + be(rng.getrandbits(100)), be(p))
        case("small-pzeros", be(rng.getrandbits(100)), bytes(9) + be(p))
    for bits in (63, 64, 65, 127, 128, 129, 512, 1024, 2048, 4096):
        for _ in range(3):
            p = odd(bits)
            case("d-%d" % bits, be(rng.getrandbits(2 * bits)), be(p))
            case("d-%d-short" % bits, be(rng.getrandbits(bits // 2)), be(p))
        p = odd(bits)
        case("d-%d-multiple" % bits, be((p - 1) * rng.getrandbits(bits)), be(p))
        case("d-%d-multiple-minus-1" % bits, be((p - 1) * (rng.getrandbits(bits) + 1) - 1), be(p))
        case("d-%d-allones" % bits, b"\xff" * (bits // 4 + 1), be(p))
    p = odd(8192)
    case("limit", be(rng.getrandbits(16384), 2048), be(p))
    case("limit-both", be(rng.getrandbits(16384), 2048), be(odd(16384)))
    for limbs in LIMBS:
        bits = 64 * limbs
        for _ in range(2):
            p = odd(bits)
            case("limbs-%d" % limbs, be(rng.getrandbits(2 * bits)), be(p))
            case("limbs-%d" % limbs, be(ones(2 * limbs)), be(p))
            case("limbs-%d" % limbs, be(ones(limbs)), be(p))
            case("limbs-%d" % limbs, be((p - 1) * (rng.getrandbits(bits) + 1) - 1), be(p))
        # prime - 1 = ff..fe and 80..00: a divisor of all ones but the last
        # bit, and one that is a single bit.
        for p in (ones(limbs), top(limbs) + 1):
            case("limbs-%d-extreme" % limbs, be(ones(2 * limbs)), be(p))
            case("limbs-%d-extreme" % limbs, be(ones(limbs)), be(p))
            case("limbs-%d-extreme" % limbs, be(rng.getrandbits(2 * bits)), be(p))
        case("limbs-%d-lowtop" % limbs, be(ones(2 * limbs)), be(odd(bits - 63)))
    return out

def arith():
    """mul, add, sub, reduce and the inverse modulo an odd m."""
    out = []
    def case(label, a, b, m):
        x, y, n = (int.from_bytes(v, "big") for v in (a, b, m))
        try:
            inverse = hx(be(pow(x, -1, n), len(m)))
        except ValueError:
            inverse = "none"
        out.append((label, hx(a), hx(b), hx(m), hx(be(x * y % n, len(m))), hx(be((x + y) % n, len(m))),
                    hx(be((x - y) % n, len(m))), hx(be(x % n, len(m))), inverse))
    for m in (3, 5, 9, 15, 0xff, 0xfffb, 0xffffffffffffffc5, 0x8000000000000001, 0xffffffffffffffff):
        for a in (0, 1, 2, 3, m - 1, m, m + 1, rng.getrandbits(64), rng.getrandbits(200)):
            for b in (0, 1, m - 1, m, rng.getrandbits(64), rng.getrandbits(130)):
                case("one-limb", be(a), be(b), be(m))
    for bits in (63, 64, 65, 127, 128, 129, 191, 192, 193, 255, 256, 257, 1024, 1536, 2048, 3072, 4096):
        for _ in range(3 if bits < 1024 else 1):
            m = odd(bits)
            values = (0, 1, 2, m - 1, m - 2, m, m + 1) if bits < 1024 else (m - 1,)
            for a in values + (rng.getrandbits(bits) % m, rng.getrandbits(2 * bits + 3)):
                case("bits-%d" % bits, be(a), be(rng.getrandbits(bits)), be(m))
            case("bits-%d-zeros" % bits, bytes(3) + be(rng.getrandbits(bits)), bytes(9) + be(rng.getrandbits(bits // 2)), bytes(2) + be(m))
            case("bits-%d-empty" % bits, b"", be(rng.getrandbits(bits)), be(m))
        # A value that shares a factor with the modulus has no inverse.
        f = odd(bits // 2 + 1)
        m = f * odd(bits // 2 + 1)
        case("bits-%d-common-factor" % bits, be(f * (rng.getrandbits(16) | 1)), be(rng.getrandbits(bits)), be(m))
        case("bits-%d-factor-itself" % bits, be(f), be(1), be(m))
    for limbs in (1, 2, 3, 4):
        for m in ((1 << (64 * limbs)) - 1, (1 << (64 * limbs - 1)) + 1, (1 << (64 * limbs)) + 1):
            for a in (m - 1, m - 2, (1 << (64 * limbs)) - 1, 2, (1 << (64 * limbs - 1))):
                case("extreme-%d" % limbs, be(a), be(m - 1), be(m))
    m = odd(16384)
    case("limit-16384", be(rng.getrandbits(16384), 2048), be(rng.getrandbits(16384), 2048), be(m))
    for limbs in LIMBS:
        bits = 64 * limbs
        for _ in range(2):
            m = odd(bits)
            for a in (rng.getrandbits(bits) % m, m - 1, ones(limbs), rng.getrandbits(2 * bits + 3)):
                case("limbs-%d" % limbs, be(a), be(rng.getrandbits(bits)), be(m))
                case("limbs-%d" % limbs, be(a), be(ones(limbs)), be(m))
        m = ones(limbs)
        for a in (m - 1, m - 2, 2, top(limbs), rng.getrandbits(bits)):
            case("limbs-%d-allones" % limbs, be(a), be(m - 1), be(m))
        m = top(limbs) + 1
        for a in (m - 1, ones(limbs), rng.getrandbits(bits)):
            case("limbs-%d-topbit" % limbs, be(a), be(ones(limbs)), be(m))
        m = odd(bits - 63)
        case("limbs-%d-lowtop" % limbs, be(ones(limbs)), be(ones(limbs)), be(m))
    return out

HEADERS = {"modexp": "label base exponent modulus pow(base,exponent,modulus)", "reduce": "label value prime value%(prime-1)",
           "arith": "label a b m a*b%m (a+b)%m (a-b)%m a%m pow(a,-1,m)|none"}
if sys.argv[1] == "arith":
    # Its own generator, so that adding this mode left the other two files as they are.
    rng = random.Random(0x61726974)
rows = {"modexp": modexp, "reduce": reduce, "arith": arith}[sys.argv[1]]()
print("# Generated by tests/data/bignum_vectors.py %s: Python %s." % (sys.argv[1], sys.version.split()[0]))
print("# %s" % HEADERS[sys.argv[1]])
for row in rows:
    print(" ".join(row))
