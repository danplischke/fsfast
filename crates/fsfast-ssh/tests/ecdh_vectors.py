#!/usr/bin/env python3
"""The known answers of the key exchange tests: src/kex/ecdh.rs (the
constants of its test module), tests/ecdh_key_derivation.rs (KDF_VECTORS)
and tests/mlkem_openssl_vector.txt.

Independent implementations used (none of them is AWS-LC):
  * the OpenSSL command line (the vectors were made with OpenSSL 4.1.1):
    X25519 and ECDH on P-256/384/521 (`pkeyutl -derive`), ML-KEM-768 key
    generation, encapsulation and decapsulation (`genpkey`, `pkeyutl
    -encap`, `-decap`), SSHKDF (`kdf SSHKDF`).
  * This file: X25519 (the ladder of RFC 7748 section 5) and short
    Weierstrass scalar multiplication with Python integers, and the exchange
    hash and RFC 4253 7.2 derivation with hashlib.
Every shared secret was computed by both and they agree (asserted).

    python3 ecdh_vectors.py check
        Reads the committed inputs out of the three files (the client's
        private keys, the server's public values, the transcript below) and
        computes every committed answer again, with both implementations:
        Q_C, each shared secret, K as mpint, H, the refused points and
        encodings, the derived keys, K_PQ, K_CL and K of the hybrid. Exits
        with an error at the first value that is not the committed one.

    python3 ecdh_vectors.py new OUTDIR
    python3 ecdh_vectors.py new OUTDIR mlkem-leading-zero
        Makes new vectors (ecdh_vectors.rs, kdf_vectors.rs, mlkem_vector.txt
        in OUTDIR; the second form appends the leading-zero case to the
        last). The keys are random: this is how the committed values were
        found (the server keys were searched for secrets of each mpint
        shape and not kept), and it does not write the same values again.
        `check` is what reproduces them.

Standard library only; `openssl` is taken from PATH (or $OPENSSL).
"""
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile

OPENSSL = os.environ.get("OPENSSL") or shutil.which("openssl") or "openssl"
HERE = os.path.dirname(os.path.abspath(__file__))
TMP = tempfile.mkdtemp(prefix="vec")


def ossl(*args, check=True):
    r = subprocess.run([OPENSSL, *args], capture_output=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"openssl {args}: {r.stderr.decode()}")
    return r


def tmp(name, data=None):
    path = os.path.join(TMP, name)
    if data is not None:
        with open(path, "wb") as f:
            f.write(data)
    return path


# ---------------------------------------------------------------- X25519
P25519 = 2**255 - 19


def x25519(k: bytes, u: bytes) -> bytes:
    """RFC 7748, section 5."""
    k = bytearray(k)
    k[0] &= 248
    k[31] &= 127
    k[31] |= 64
    k = int.from_bytes(k, "little")
    u = int.from_bytes(u, "little") & ((1 << 255) - 1)
    x1, x2, z2, x3, z3, swap = u, 1, 0, u, 1, 0
    for t in reversed(range(255)):
        kt = (k >> t) & 1
        swap ^= kt
        if swap:
            x2, x3, z2, z3 = x3, x2, z3, z2
        swap = kt
        a = (x2 + z2) % P25519
        aa = a * a % P25519
        b = (x2 - z2) % P25519
        bb = b * b % P25519
        e = (aa - bb) % P25519
        c = (x3 + z3) % P25519
        d = (x3 - z3) % P25519
        da = d * a % P25519
        cb = c * b % P25519
        x3 = (da + cb) ** 2 % P25519
        z3 = x1 * (da - cb) ** 2 % P25519
        x2 = aa * bb % P25519
        z2 = e * (aa + 121665 * e) % P25519
    if swap:
        x2, x3, z2, z3 = x3, x2, z3, z2
    return (x2 * pow(z2, P25519 - 2, P25519) % P25519).to_bytes(32, "little")


BASE = (9).to_bytes(32, "little")
X_PKCS8 = bytes.fromhex("302e020100300506032b656e04220420")
X_SPKI = bytes.fromhex("302a300506032b656e032100")


def ossl_x25519(private: bytes, peer: bytes):
    """Shared secret by OpenSSL, or None when OpenSSL refuses."""
    r = ossl(
        "pkeyutl", "-derive",
        "-inkey", tmp("xk.der", X_PKCS8 + private), "-keyform", "DER",
        "-peerkey", tmp("xp.der", X_SPKI + peer), "-peerform", "DER",
        check=False,
    )
    return r.stdout if r.returncode == 0 else None


def ossl_x25519_public(private: bytes) -> bytes:
    der = ossl("pkey", "-in", tmp("xk.der", X_PKCS8 + private), "-inform", "DER",
               "-pubout", "-outform", "DER").stdout
    assert der[:12] == X_SPKI
    return der[12:]


# RFC 7748 section 6.1, to check the two implementations before use.
A = bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
B_PUB = bytes.fromhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
K_AB = bytes.fromhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
assert x25519(A, B_PUB) == K_AB and ossl_x25519(A, B_PUB) == K_AB


def mpint(magnitude: bytes) -> bytes:
    m = magnitude.lstrip(b"\0")
    if m and m[0] & 0x80:
        m = b"\0" + m
    return len(m).to_bytes(4, "big") + m


def string(b: bytes) -> bytes:
    return len(b).to_bytes(4, "big") + b


CASES = {
    # name: predicate on the fixed-length big-endian shared secret
    "plain": lambda s: 0 < s[0] < 0x80,
    "top_bit": lambda s: s[0] >= 0x80,
    "leading_zero": lambda s: s[0] == 0 and 0 < s[1] < 0x80,
    "leading_zero_then_top_bit": lambda s: s[0] == 0 and s[1] >= 0x80,
}


def x25519_vectors():
    client = os.urandom(32)
    q_c = ossl_x25519_public(client)
    assert q_c == x25519(client, BASE)
    out = {"client_private": client, "q_c": q_c, "cases": {}}
    todo = dict(CASES)
    while todo:
        server = os.urandom(32)
        q_s = x25519(server, BASE)
        shared = x25519(client, q_s)
        for name, pred in list(todo.items()):
            if pred(shared):
                assert ossl_x25519(client, q_s) == shared
                assert ossl_x25519(server, q_c) == shared
                assert ossl_x25519_public(server) == q_s
                out["cases"][name] = (q_s, shared)
                del todo[name]
                break
    return out


def small_order_points():
    """u-coordinates that give the all-zero output: the points of order 1,
    2, 4 and 8 of Curve25519 and of its twist, and their non-canonical
    forms. Each is checked: both implementations give zero / refuse."""
    p = P25519
    candidates = [
        (0).to_bytes(32, "little"),
        (1).to_bytes(32, "little"),
        bytes.fromhex("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"),
        bytes.fromhex("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157"),
        (p - 1).to_bytes(32, "little"),
        p.to_bytes(32, "little"),
        (p + 1).to_bytes(32, "little"),
    ]
    for u in candidates:
        for _ in range(4):
            k = os.urandom(32)
            assert x25519(k, u) == bytes(32), u.hex()
            assert ossl_x25519(k, u) is None, u.hex()
    return candidates


# ---------------------------------------------------------------- NIST curves
CURVES = {"nistp256": "prime256v1", "nistp384": "secp384r1", "nistp521": "secp521r1"}


def hexblock(text: str, label: str) -> bytes:
    m = re.search(rf"^{label}:?\s*\n((?:\s+[0-9a-f:]+\n)+)", text, re.M | re.I)
    assert m, label
    return bytes.fromhex(re.sub(r"[\s:]", "", m.group(1)))


def curve_params(ossl_name):
    text = ossl("ecparam", "-name", ossl_name, "-param_enc", "explicit", "-text", "-noout").stdout.decode()
    p = int.from_bytes(hexblock(text, "Prime"), "big")
    a = int.from_bytes(hexblock(text, "A"), "big")
    b = int.from_bytes(hexblock(text, "B"), "big")
    g = hexblock(text, r"Generator \(uncompressed\)")
    n = int.from_bytes(hexblock(text, "Order"), "big")
    size = (len(g) - 1) // 2
    assert g[0] == 4
    gx, gy = int.from_bytes(g[1:1 + size], "big"), int.from_bytes(g[1 + size:], "big")
    return p, a, b, (gx, gy), n, size


def ec_add(P, Q, p, a):
    if P is None:
        return Q
    if Q is None:
        return P
    if P[0] == Q[0]:
        if (P[1] + Q[1]) % p == 0:
            return None
        lam = (3 * P[0] * P[0] + a) * pow(2 * P[1], -1, p) % p
    else:
        lam = (Q[1] - P[1]) * pow(Q[0] - P[0], -1, p) % p
    x = (lam * lam - P[0] - Q[0]) % p
    return x, (lam * (P[0] - x) - P[1]) % p


def ec_mul(k, P, p, a):
    R = None
    while k:
        if k & 1:
            R = ec_add(R, P, p, a)
        P = ec_add(P, P, p, a)
        k >>= 1
    return R


def nist_vectors(name):
    ossl_name = CURVES[name]
    p, a, b, G, n, size = curve_params(ossl_name)
    key = tmp(f"{name}.pem")
    ossl("genpkey", "-algorithm", "EC", "-pkeyopt", f"ec_paramgen_curve:{ossl_name}", "-out", key)
    text = ossl("pkey", "-in", key, "-text", "-noout").stdout.decode()
    d = int.from_bytes(hexblock(text, "priv"), "big")
    q_c = hexblock(text, "pub")
    assert len(q_c) == 1 + 2 * size and q_c[0] == 4
    mine = ec_mul(d, G, p, a)
    assert q_c[1:] == mine[0].to_bytes(size, "big") + mine[1].to_bytes(size, "big")
    spki = ossl("pkey", "-in", key, "-pubout", "-outform", "DER").stdout
    prefix = spki[:-len(q_c)]
    assert spki[-len(q_c):] == q_c
    QC = mine

    def point_bytes(P):
        return b"\x04" + P[0].to_bytes(size, "big") + P[1].to_bytes(size, "big")

    def ossl_derive(q_s: bytes):
        r = ossl("pkeyutl", "-derive", "-inkey", key,
                 "-peerkey", tmp("peer.der", prefix + q_s), "-peerform", "DER", check=False)
        return r.stdout if r.returncode == 0 else None

    cases = dict(CASES)
    if name == "nistp521":
        # 521 bits in 66 bytes: the first byte is 0 or 1.
        cases = {
            "plain": lambda s: s[0] == 1,
            "leading_zero": lambda s: s[0] == 0 and 0 < s[1] < 0x80,
            "leading_zero_then_top_bit": lambda s: s[0] == 0 and s[1] >= 0x80,
        }
    out = {"client_private": d.to_bytes(size, "big"), "q_c": q_c, "cases": {}, "size": size}
    todo = dict(cases)
    while todo:
        s = int.from_bytes(os.urandom(size + 8), "big") % (n - 1) + 1
        shared = ec_mul(s, QC, p, a)[0].to_bytes(size, "big")
        for cname, pred in list(todo.items()):
            if pred(shared):
                q_s = point_bytes(ec_mul(s, G, p, a))
                assert ossl_derive(q_s) == shared, (name, cname)
                out["cases"][cname] = (q_s, shared)
                del todo[cname]
                break

    # Values that must be refused. Each is refused by OpenSSL too.
    q_s, _ = out["cases"]["plain"]
    x, y = int.from_bytes(q_s[1:1 + size], "big"), int.from_bytes(q_s[1 + size:], "big")
    on_curve = lambda X, Y: (Y * Y - (X * X * X + a * X + b)) % p == 0
    assert on_curve(x, y)
    bad = {}
    off = point_bytes((x, y ^ 1))
    assert not on_curve(x, y ^ 1)
    bad["off_curve"] = off
    # x = x + p does not fit for P-256/P-384 (the field fills the bytes), so
    # use the coordinate p itself, which is not below the prime; for P-521
    # also x + p of a valid point, which fits in 66 bytes.
    bad["x_is_p"] = point_bytes((p, y))
    bad["zero_zero"] = point_bytes((0, 0))
    assert not on_curve(0, 0)
    if name == "nistp521":
        bad["x_plus_p"] = point_bytes((x + p, y))
    for label, value in bad.items():
        assert ossl_derive(value) is None, (name, label)
    # Other encodings of the valid point q_s.
    forms = {
        "compressed": bytes([2 + (y & 1)]) + q_s[1:1 + size],
        "hybrid": bytes([6 + (y & 1)]) + q_s[1:],
        "infinity": b"\x00",
        "spki": prefix + q_s,
    }
    out["bad"] = bad
    out["forms"] = forms
    return out


# ---------------------------------------------------------------- hashes
HASHES = {"sha1": "SHA1", "sha256": "SHA2-256", "sha384": "SHA2-384", "sha512": "SHA2-512"}
TRANSCRIPT = {
    "v_c": b"SSH-2.0-fsfast_0.1",
    "v_s": b"SSH-2.0-OpenSSH_10.0 vector",
    "i_c": bytes([20]) + bytes(range(16)) + b"client kexinit payload",
    "i_s": bytes([20]) + bytes(range(16, 32)) + b"server kexinit payload, longer",
    "k_s": string(b"ssh-ed25519") + string(bytes(range(100, 132))),
}


def exchange_hash(hash_name, q_c, q_s, k_encoded):
    h = hashlib.new(hash_name)
    for field in ("v_c", "v_s", "i_c", "i_s", "k_s"):
        h.update(string(TRANSCRIPT[field]))
    h.update(string(q_c) + string(q_s) + k_encoded)
    return h.digest()


def kdf(hash_name, k_encoded, h, letter, session_id, length):
    """RFC 4253, section 7.2, with hashlib."""
    key = hashlib.new(hash_name, k_encoded + h + letter + session_id).digest()
    while len(key) < length:
        key += hashlib.new(hash_name, k_encoded + h + key).digest()
    return key[:length]


def ossl_kdf(hash_name, k_encoded, h, letter, session_id, length):
    r = ossl("kdf", "-keylen", str(length), "-binary",
             "-kdfopt", f"digest:{HASHES[hash_name]}",
             "-kdfopt", f"hexkey:{k_encoded.hex()}",
             "-kdfopt", f"hexxcghash:{h.hex()}",
             "-kdfopt", f"hexsession_id:{session_id.hex()}",
             "-kdfopt", f"type:{letter.decode()}", "SSHKDF")
    return r.stdout


# ---------------------------------------------------------------- ML-KEM
def mlkem_vector():
    key = tmp("mlkem.pem")
    ossl("genpkey", "-algorithm", "ML-KEM-768", "-out", key)
    text = ossl("pkey", "-in", key, "-text", "-noout").stdout.decode()
    dk, ek = hexblock(text, "dk"), hexblock(text, "ek")
    assert len(dk) == 2400 and len(ek) == 1184
    pub = tmp("mlkem_pub.pem")
    ossl("pkey", "-in", key, "-pubout", "-out", pub)
    ossl("pkeyutl", "-encap", "-inkey", pub, "-pubin", "-out", tmp("ct.bin"), "-secret", tmp("ss.bin"))
    ct, k_pq = open(tmp("ct.bin"), "rb").read(), open(tmp("ss.bin"), "rb").read()
    assert len(ct) == 1088 and len(k_pq) == 32
    # OpenSSL decapsulates its own ciphertext to the same secret.
    ossl("pkeyutl", "-decap", "-inkey", key, "-in", tmp("ct.bin"), "-secret", tmp("ss2.bin"))
    assert open(tmp("ss2.bin"), "rb").read() == k_pq
    x_client, x_server = os.urandom(32), os.urandom(32)
    c_pk1, s_pk1 = x25519(x_client, BASE), x25519(x_server, BASE)
    k_cl = x25519(x_client, s_pk1)
    assert ossl_x25519(x_server, c_pk1) == k_cl and k_cl != bytes(32)
    c_init, s_reply = ek + c_pk1, ct + s_pk1
    k = hashlib.sha256(k_pq + k_cl).digest()
    h = exchange_hash("sha256", c_init, s_reply, string(k))
    return {
        "decapsulation_key": dk, "x25519_private": x_client, "c_init": c_init,
        "s_reply": s_reply, "k_pq": k_pq, "k_cl": k_cl, "k": k, "h": h,
        "key_c_64": kdf("sha256", string(k), h, b"C", h, 64),
    }


def mlkem_leading_zero(path):
    """Appends to the vector file a second S_REPLY for the same client
    keys and the same ciphertext, with an X25519 server key chosen so that
    K_CL begins with a zero byte: as an mpint it would be 31 bytes long, as
    the fixed-length byte array the draft demands it is 32."""
    v = {}
    for line in open(path):
        if "=" in line and not line.startswith("#"):
            name, value = line.strip().split("=")
            v[name] = bytes.fromhex(value)
    c_pk1 = v["c_init"][1184:]
    assert c_pk1 == x25519(v["x25519_private"], BASE)
    while True:
        x_server = os.urandom(32)
        s_pk1 = x25519(x_server, BASE)
        k_cl = x25519(v["x25519_private"], s_pk1)
        if k_cl[0] == 0 and k_cl[1] != 0:
            break
    assert ossl_x25519(x_server, c_pk1) == k_cl
    s_reply = v["s_reply"][:1088] + s_pk1
    k = hashlib.sha256(v["k_pq"] + k_cl).digest()
    h = exchange_hash("sha256", v["c_init"], s_reply, string(k))
    with open(path, "a") as f:
        f.write("# The same ciphertext with an X25519 server key that makes K_CL begin with 00.\n")
        for name, value in (("zero_s_reply", s_reply), ("zero_k_cl", k_cl), ("zero_k", k), ("zero_h", h)):
            f.write(f"{name}={value.hex()}\n")


# ---------------------------------------------------------------- output
def rs(name, value: bytes, width=64):
    text = value.hex()
    if len(text) <= width:
        return f'const {name}: &str = "{text}";\n'
    lines = "\n".join(f"    {text[i:i + width]}\\" for i in range(0, len(text), width))
    return f'const {name}: &str = "\\\n{lines}\n";\n'


HASH_OF = {"x25519": "sha256", "nistp256": "sha256", "nistp384": "sha384", "nistp521": "sha512"}


# ---------------------------------------------------------------- check
def rust_constants(path):
    """`const NAME: &str = "hex";` of a Rust file, as bytes by name, and
    the X25519_SMALL_ORDER list. A string may continue over lines with a
    backslash at the end of each."""
    text = open(path).read()
    out = {}
    for name, value in re.findall(r'const (\w+): &str =\s*"((?:[0-9a-f]|\\\n|\s)*)";', text):
        assert name not in out, name
        out[name] = bytes.fromhex(re.sub(r"[\\\s]", "", value))
    block = re.search(r"const X25519_SMALL_ORDER: \[&str; (\d+)\] = \[(.*?)\];", text, re.S)
    small = [bytes.fromhex(u) for u in re.findall(r'"([0-9a-f]+)"', block.group(2))]
    assert len(small) == int(block.group(1))
    return out, small


class Checked:
    """Counts the comparisons and stops at the first difference."""

    def __init__(self):
        self.count = 0

    def same(self, what, committed, *computed):
        for value in computed:
            if value != committed:
                show = lambda v: v.hex() if isinstance(v, bytes) else repr(v)
                sys.exit(f"MISMATCH {what}: committed {show(committed)}, computed {show(value)}")
        self.count += 1

    def true(self, what, condition):
        if not condition:
            sys.exit(f"FAILED {what}")
        self.count += 1


def check_ecdh(ok):
    consts, small_order = rust_constants(os.path.join(HERE, "..", "src", "kex", "ecdh.rs"))
    used = set()

    def c(name):
        used.add(name)
        return consts[name]

    # X25519.
    private = c("X25519_CLIENT_PRIVATE")
    ok.same("X25519_Q_C", c("X25519_Q_C"), x25519(private, BASE), ossl_x25519_public(private))
    for case, shape in CASES.items():
        up = "X25519_" + case.upper()
        q_s = c(up + "_Q_S")
        shared = x25519(private, q_s)
        ok.same(up + "_SECRET", c(up + "_SECRET"), shared, ossl_x25519(private, q_s))
        ok.true(up + ": the shape of the secret", shape(shared))
        ok.same(up + "_K_MPINT", c(up + "_K_MPINT"), mpint(shared))
        ok.same(up + "_H", c(up + "_H"), exchange_hash("sha256", c("X25519_Q_C"), q_s, mpint(shared)))
    ok.same("X25519_SMALL_ORDER", small_order, small_order_points())

    # The three NIST curves.
    for name, ossl_name in CURVES.items():
        up = name.upper()
        p, a, b, G, n, size = curve_params(ossl_name)
        d = c(up + "_CLIENT_PRIVATE")
        ok.true(up + "_CLIENT_PRIVATE: its length", len(d) == size)
        # ECPrivateKey (RFC 5915) with the named curve, for openssl.
        oid = ossl("ecparam", "-name", ossl_name, "-outform", "DER").stdout
        body = b"\x02\x01\x01" + b"\x04" + bytes([size]) + d + b"\xa0" + bytes([len(oid)]) + oid
        assert len(body) < 128
        key = tmp(f"{name}.der", b"\x30" + bytes([len(body)]) + body)
        spki = ossl("pkey", "-in", key, "-inform", "DER", "-pubout", "-outform", "DER").stdout
        point = lambda P: b"\x04" + P[0].to_bytes(size, "big") + P[1].to_bytes(size, "big")
        q_c = point(ec_mul(int.from_bytes(d, "big"), G, p, a))
        ok.same(up + "_Q_C", c(up + "_Q_C"), q_c, spki[-len(q_c):])
        prefix = spki[:-len(q_c)]

        def derive(q_s):
            r = ossl("pkeyutl", "-derive", "-inkey", key, "-keyform", "DER",
                     "-peerkey", tmp("peer.der", prefix + q_s), "-peerform", "DER", check=False)
            return r.stdout if r.returncode == 0 else None

        shapes = dict(CASES)
        if name == "nistp521":
            shapes = {
                "plain": lambda s: s[0] == 1,
                "leading_zero": lambda s: s[0] == 0 and 0 < s[1] < 0x80,
                "leading_zero_then_top_bit": lambda s: s[0] == 0 and s[1] >= 0x80,
            }
        on_curve = lambda X, Y: (Y * Y - (X * X * X + a * X + b)) % p == 0
        for case, shape in shapes.items():
            cu = f"{up}_{case.upper()}"
            q_s = c(cu + "_Q_S")
            x, y = int.from_bytes(q_s[1:1 + size], "big"), int.from_bytes(q_s[1 + size:], "big")
            ok.true(cu + "_Q_S: a point of the curve", q_s[0] == 4 and len(q_s) == 1 + 2 * size and on_curve(x, y))
            shared = ec_mul(int.from_bytes(d, "big"), (x, y), p, a)[0].to_bytes(size, "big")
            ok.same(cu + "_SECRET", c(cu + "_SECRET"), shared, derive(q_s))
            ok.true(cu + ": the shape of the secret", shape(shared))
            ok.same(cu + "_K_MPINT", c(cu + "_K_MPINT"), mpint(shared))
            ok.same(cu + "_H", c(cu + "_H"), exchange_hash(HASH_OF[name], c(up + "_Q_C"), q_s, mpint(shared)))
        # The refused values, made from the "plain" point as `new` makes them.
        q_s = c(up + "_PLAIN_Q_S")
        x, y = int.from_bytes(q_s[1:1 + size], "big"), int.from_bytes(q_s[1 + size:], "big")
        bad = {"OFF_CURVE": point((x, y ^ 1)), "X_IS_P": point((p, y)), "ZERO_ZERO": point((0, 0))}
        if name == "nistp521":
            bad["X_PLUS_P"] = point((x + p, y))
        for label, value in bad.items():
            ok.same(f"{up}_BAD_{label}", c(f"{up}_BAD_{label}"), value)
            ok.true(f"{up}_BAD_{label}: refused by openssl", derive(value) is None)
        ok.true(up + "_BAD_OFF_CURVE: not on the curve", not on_curve(x, y ^ 1))
        forms = {
            "COMPRESSED": bytes([2 + (y & 1)]) + q_s[1:1 + size],
            "HYBRID": bytes([6 + (y & 1)]) + q_s[1:],
            "INFINITY": b"\x00",
            "SPKI": prefix + q_s,
        }
        for label, value in forms.items():
            ok.same(f"{up}_FORM_{label}", c(f"{up}_FORM_{label}"), value)
    unused = sorted(set(consts) - used)
    ok.true(f"every constant of ecdh.rs is computed again (not: {unused})", not unused)


def check_kdf(ok):
    text = open(os.path.join(HERE, "ecdh_key_derivation.rs")).read()
    table = text[text.index("const KDF_VECTORS"):]
    table = table[:table.index("\n];")]
    hexes = r'"([0-9a-f]*)"'
    rows = re.findall(
        rf"\(\s*\"(\w+)\",\s*{hexes},\s*{hexes},\s*{hexes},\s*b'(\w)',\s*(\d+),\s*{hexes},?\s*\)", table)
    # Every tuple of the table was read.
    ok.true("KDF_VECTORS: every row is read", len(rows) == table.count("b'") and len(rows) > 0)
    for hash_name, k, h, sid, letter, length, key in rows:
        k, h, sid, key, letter, length = (bytes.fromhex(k), bytes.fromhex(h), bytes.fromhex(sid),
                                          bytes.fromhex(key), letter.encode(), int(length))
        ok.same(f"KDF_VECTORS {hash_name} {letter.decode()} {length}", key,
                kdf(hash_name, k, h, letter, sid, length), ossl_kdf(hash_name, k, h, letter, sid, length))
    return len(rows)


def check_mlkem(ok):
    v = {}
    for line in open(os.path.join(HERE, "mlkem_openssl_vector.txt")):
        if "=" in line and not line.startswith("#"):
            name, value = line.strip().split("=")
            v[name] = bytes.fromhex(value)
    dk, x_private = v["decapsulation_key"], v["x25519_private"]
    ek, c_pk1 = v["c_init"][:1184], v["c_init"][1184:]
    # FIPS 203, algorithm 16: dk = dk_PKE || ek || H(ek) || z.
    ok.true("decapsulation_key: its length", len(dk) == 2400)
    ok.same("c_init: the encapsulation key inside the decapsulation key", ek, dk[1152:2336])
    ok.same("decapsulation_key: H(ek)", dk[2336:2368], hashlib.sha3_256(ek).digest())
    ok.same("c_init: the X25519 public key", c_pk1, x25519(x_private, BASE), ossl_x25519_public(x_private))
    # PKCS#8 with the expanded key alone (OpenSSL's "priv-only" form of an
    # ML-KEM-768 private key), for openssl's decapsulation.
    inner = b"\x04\x82" + len(dk).to_bytes(2, "big") + dk
    body = (b"\x02\x01\x00" + bytes.fromhex("300b0609608648016503040402")
            + b"\x04\x82" + len(inner).to_bytes(2, "big") + inner)
    key = tmp("mlkem.der", b"\x30\x82" + len(body).to_bytes(2, "big") + body)

    def decap(ciphertext):
        ossl("pkeyutl", "-decap", "-inkey", key, "-keyform", "DER",
             "-in", tmp("ct.bin", ciphertext), "-secret", tmp("ss.bin"))
        return open(tmp("ss.bin"), "rb").read()

    for prefix in ("", "zero_"):
        s_reply = v[prefix + "s_reply"]
        ct, s_pk1 = s_reply[:1088], s_reply[1088:]
        ok.true(prefix + "s_reply: its length", len(s_reply) == 1088 + 32)
        ok.same(prefix + "k_pq", v["k_pq"], decap(ct))
        k_cl = x25519(x_private, s_pk1)
        ok.same(prefix + "k_cl", v[prefix + "k_cl"], k_cl, ossl_x25519(x_private, s_pk1))
        k = hashlib.sha256(v["k_pq"] + k_cl).digest()
        ok.same(prefix + "k", v[prefix + "k"], k)
        h = exchange_hash("sha256", v["c_init"], s_reply, string(k))
        ok.same(prefix + "h", v[prefix + "h"], h)
    ok.true("zero_k_cl begins with one zero byte", v["zero_k_cl"][0] == 0 and v["zero_k_cl"][1] != 0)
    ok.same("key_c_64", v["key_c_64"], kdf("sha256", string(v["k"]), v["h"], b"C", v["h"], 64),
            ossl_kdf("sha256", string(v["k"]), v["h"], b"C", v["h"], 64))
    ok.true("every value of the file is computed again", set(v) == {
        "decapsulation_key", "x25519_private", "c_init", "s_reply", "k_pq", "k_cl", "k", "h",
        "key_c_64", "zero_s_reply", "zero_k_cl", "zero_k", "zero_h"})


def check():
    version = ossl("version").stdout.decode().strip()
    ok = Checked()
    check_ecdh(ok)
    ecdh = ok.count
    rows = check_kdf(ok)
    kdf_count = ok.count - ecdh
    check_mlkem(ok)
    print(f"ok: {ok.count} checks ({ecdh} for src/kex/ecdh.rs, {kdf_count} for the {rows} rows of "
          f"KDF_VECTORS, {ok.count - ecdh - kdf_count} for mlkem_openssl_vector.txt) with {version} "
          f"and Python {sys.version.split()[0]}")


def main():
    if sys.argv[1:] == ["check"]:
        check()
        return
    if len(sys.argv) < 3 or sys.argv[1] != "new":
        sys.exit(__doc__)
    outdir = sys.argv[2]
    if sys.argv[3:] == ["mlkem-leading-zero"]:
        # A later addition to an existing vector file; the other vectors
        # are random and must not be regenerated without replacing them
        # in the tests.
        mlkem_leading_zero(os.path.join(outdir, "mlkem_vector.txt"))
        return
    os.makedirs(outdir, exist_ok=True)
    ecdh = "// Generated by tests/ecdh_vectors.py: OpenSSL and Python integers agree on every secret.\n"
    hash_of = HASH_OF
    xv = x25519_vectors()
    allv = {"x25519": xv}
    for name in CURVES:
        allv[name] = nist_vectors(name)
    kdf_inputs = {}
    for name, v in allv.items():
        up = name.upper()
        ecdh += f"\n// {name}\n"
        ecdh += rs(f"{up}_CLIENT_PRIVATE", v["client_private"])
        ecdh += rs(f"{up}_Q_C", v["q_c"])
        for cname, (q_s, shared) in v["cases"].items():
            cu = cname.upper()
            k = mpint(shared)
            h = exchange_hash(hash_of[name], v["q_c"], q_s, k)
            ecdh += rs(f"{up}_{cu}_Q_S", q_s)
            ecdh += rs(f"{up}_{cu}_SECRET", shared)
            ecdh += rs(f"{up}_{cu}_K_MPINT", k)
            ecdh += rs(f"{up}_{cu}_H", h)
            kdf_inputs[(name, cname)] = (hash_of[name], k, h)
        for label, value in v.get("bad", {}).items():
            ecdh += rs(f"{up}_BAD_{label.upper()}", value)
        for label, value in v.get("forms", {}).items():
            ecdh += rs(f"{up}_FORM_{label.upper()}", value)
    ecdh += "\n// X25519 public values that give the all-zero secret\n"
    ecdh += "const X25519_SMALL_ORDER: [&str; 7] = [\n"
    for u in small_order_points():
        ecdh += f'    "{u.hex()}",\n'
    ecdh += "];\n"
    open(os.path.join(outdir, "ecdh_vectors.rs"), "w").write(ecdh)

    # Key derivation: K with the padding byte, K with leading zero bytes
    # removed, every letter, lengths below, at and above the digest.
    out = "// Generated by tests/ecdh_vectors.py: hashlib and `openssl kdf SSHKDF` agree on every key.\n"
    out += "// (hash, K encoded, H, session_id, letter, length, key)\n"
    out += "const KDF_VECTORS: &[(&str, &str, &str, &str, u8, usize, &str)] = &[\n"
    rows = []
    session = hashlib.sha256(b"the first exchange hash of the connection").digest()
    for (name, cname), (hash_name, k, h) in kdf_inputs.items():
        dlen = hashlib.new(hash_name).digest_size
        if (name, cname) in (("x25519", "top_bit"), ("x25519", "leading_zero")):
            lengths = ((b"A", 12), (b"B", 16), (b"C", dlen), (b"D", 64),
                       (b"E", dlen + 1), (b"F", 2 * dlen), (b"C", 100), (b"D", 256))
        elif (name, cname) in (("nistp384", "top_bit"), ("nistp521", "leading_zero")):
            lengths = ((b"C", dlen), (b"E", dlen + 1), (b"C", 100), (b"D", 256))
        else:
            continue
        for letter, length in lengths:
            rows.append((hash_name, k, h, session, letter, length))
    # SHA-1 (diffie-hellman-group14-sha1) with a made-up K and H.
    k1 = mpint(bytes([0x80]) + hashlib.sha256(b"k").digest())
    h1 = hashlib.sha1(b"h").digest()
    for letter, length in ((b"A", 16), (b"C", 20), (b"E", 21), (b"F", 64)):
        rows.append(("sha1", k1, h1, h1, letter, length))
    # K as a string (the hybrid).
    ks = string(hashlib.sha256(b"hybrid k").digest())
    hs = hashlib.sha256(b"hybrid h").digest()
    for letter, length in ((b"A", 12), (b"C", 64), (b"D", 33)):
        rows.append(("sha256", ks, hs, session, letter, length))
    for hash_name, k, h, sid, letter, length in rows:
        key = kdf(hash_name, k, h, letter, sid, length)
        assert ossl_kdf(hash_name, k, h, letter, sid, length) == key, (hash_name, letter, length)
        out += f'    ("{hash_name}", "{k.hex()}", "{h.hex()}", "{sid.hex()}", b\'{letter.decode()}\', {length}, "{key.hex()}"),\n'
    out += "];\n"
    open(os.path.join(outdir, "kdf_vectors.rs"), "w").write(out)

    m = mlkem_vector()
    # (then: python3 ecdh_vectors.py new OUTDIR mlkem-leading-zero)
    with open(os.path.join(outdir, "mlkem_vector.txt"), "w") as f:
        f.write("# mlkem768x25519-sha256 known answer. Generated by tests/ecdh_vectors.py\n"
                "# (`check` there computes it again): ML-KEM-768 key pair and encapsulation by OpenSSL\n"
                "# (`openssl genpkey -algorithm ML-KEM-768`, `openssl pkeyutl -encap`), X25519 by\n"
                "# Python integers checked against OpenSSL, K = SHA-256(K_PQ || K_CL), H and the\n"
                "# derived key by hashlib. Hex, one value per line.\n")
        for name, value in m.items():
            f.write(f"{name}={value.hex()}\n")
    print("ok", {n: list(v["cases"]) for n, v in allv.items()})


if __name__ == "__main__":
    main()
