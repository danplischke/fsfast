#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
//! `bcrypt_pbkdf` against other implementations.
//!
//! No specification text defines the function, so every test is
//! `// spec: none` and names where its expectation comes from:
//!
//! - OpenBSD's regress vectors,
//!   `regress/lib/libutil/bcrypt_pbkdf/bcrypt_pbkdf_test.c` (revision 1.7);
//! - Python's `bcrypt.kdf(password, salt, desired_key_bytes, rounds)`
//!   (bcrypt 5.1.0, which is built on the RustCrypto `bcrypt-pbkdf` crate);
//! - OpenSSH 10.0p2's `openbsd-compat/bcrypt_pbkdf.c` and `blowfish.c`,
//!   compiled unmodified with a small `main` ("the C code" below). Every
//!   vector in this file was also reproduced by it.

use fsfast_ssh::ErrorKind;
use fsfast_ssh::bcrypt_pbkdf::{MAX_OUTPUT_LEN, MAX_SALT_LEN, bcrypt_pbkdf};

fn hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn derive(passphrase: &[u8], salt: &[u8], rounds: u32, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    bcrypt_pbkdf(passphrase, salt, rounds, &mut out).unwrap();
    out
}

/// OpenBSD's regress vectors: rounds, passphrase, salt, key (all hex; the C
/// strings are cut or NUL-extended to the lengths the C table gives).
const OPENBSD_REGRESS: &[(u32, &str, &str, &str)] = &[
    (
        4,
        "70617373776f7264",
        "73616c74",
        "5bbf0cc293587f1c3635555c27796598d47e579071bf427e9d8fbe842aba34d9",
    ),
    (
        4,
        "70617373776f7264",
        "00",
        "c12b566235eee04c212598970a579a67",
    ),
    (4, "00", "73616c74", "6051be18c2f4f82cbf0efee5471b4bb9"),
    (
        4,
        "70617373776f726400",
        "73616c7400",
        "7410e44cf4fa07bfaac8a928b1727fac001375e7bf7384370f48efd121743050",
    ),
    (
        4,
        "7061737300776f72",
        "7361006c",
        "c2bffd9db38f6569efef4372f4de83c0",
    ),
    (
        4,
        "7061737300776f7264",
        "7361006c74",
        "4ba4ac3925c0e8d7f0cdb6bb1684a56f",
    ),
    (
        8,
        "70617373776f7264",
        "73616c74",
        concat!(
            "e1367ec5151a33faac4cc1c144cd23fa15d5548493ecc99b9b5d9c0d3b27bec7",
            "6227ea66088b849b20ab7aa478010246e74bba51723fefa9f9474d6508845e8d",
        ),
    ),
    (
        42,
        "70617373776f7264",
        "73616c74",
        "833cf0dcf56db65608e8f0dc0ce882bd",
    ),
    (
        8,
        "4c6f72656d20697073756d20646f6c6f722073697420616d65742c20636f6e7365637465747572206164697069736963696e6720656c69742c2073656420646f20656975736d6f642074656d706f7220696e6369646964756e74207574206c61626f726520657420646f6c6f7265206d61676e6120616c697175612e20557420656e696d206164206d696e696d2076656e69616d2c2071756973206e6f737472756420657865726369746174696f6e20756c6c616d636f206c61626f726973206e69736920757420616c697175697020657820656120636f6d6d6f646f20636f6e7365717561742e2044756973206175746520697275726520646f6c6f7220696e20726570726568656e646572697420696e20766f6c7570746174652076656c697420657373652063696c6c756d20646f6c6f726520657520667567696174206e756c6c612070617269617475722e204578636570746575722073696e74206f6363616563617420637570696461746174206e6f6e2070726f6964656e742c2073756e7420696e2063756c706120717569206f666669636961206465736572756e74206d6f6c6c697420616e696d20696420657374206c61626f72756d2e",
        "73616c697300",
        "10978b07253df57f71a162eb0e8ad30a",
    ),
    (
        8,
        "0db3ac94b3ee53284f4a22893b3c24ae",
        "3a62f0f0dbcef823cfcc854856ea1028",
        "204438175eee7ce136c91b49a67923ff",
    ),
    (
        8,
        "0db3ac94b3ee53284f4a22893b3c24ae",
        "3a62f0f0dbcef823cfcc854856ea1028",
        concat!(
            "2054b9fff34e3721440334746828e9ed38de4b72e0a69adc170a13b5e8d64638",
            "5ea4034ae6d26600ee2332c5ed40ad557c86e3403fbb30e4e1dc1ae06b99a071",
            "368f518d2c426651c9e7e437fd6c915b1bbfc3a4cea71491490ea7afb7dd0290",
            "a678a4f441128db1792eab2776b21eb4238e0715add4127dff44e4b3e4cc4c4f",
            "9970083f3f74bd698873fdf648844f75c9bf7f9e0c4d9e5d89a7783997492966",
            "616707611cb901de31a19726b6e08c3a8001661f2d5c9dcc33b4aa072f90dd0b",
            "3f548d5eeba4211397e2fb062e526e1d68f46a4ce256185b4badc2685fbe78e1",
            "c7657b59f83ab9ab80cf9318d6add1f5933f12d6f36182c8e8115f68030a1244",
        ),
    ),
];

// spec: none
// OpenBSD regress/lib/libutil/bcrypt_pbkdf/bcrypt_pbkdf_test.c, all eleven
// vectors: basic, NUL bytes in passphrase and salt, a 64-byte key, 42
// rounds, a 446-byte passphrase, non-ASCII bytes, a 256-byte key.
#[test]
fn openbsd_regress_vectors() {
    assert_eq!(OPENBSD_REGRESS.len(), 11);
    for (index, (rounds, passphrase, salt, key)) in OPENBSD_REGRESS.iter().enumerate() {
        let key = hex(key);
        assert_eq!(
            derive(&hex(passphrase), &hex(salt), *rounds, key.len()),
            key,
            "regress vector {index}"
        );
    }
}

// spec: none
// The same regress file's first check ("OVERWRITE"): an 88-byte key leaves
// the bytes after it alone. 88 is not a multiple of the block size, so the
// last positions of the scattered output are the ones at risk.
#[test]
fn output_is_written_inside_the_buffer_only() {
    let mut buffer = [0xa5u8; 96];
    bcrypt_pbkdf(b"password", b"salt", 4, &mut buffer[..88]).unwrap();
    assert_eq!(buffer[88..], [0xa5u8; 8]);
    // No byte of the key was left unwritten: computed twice over different
    // fillers, the key is the same.
    let mut other = [0x5au8; 96];
    bcrypt_pbkdf(b"password", b"salt", 4, &mut other[..88]).unwrap();
    assert_eq!(buffer[..88], other[..88]);
}

const PASSPHRASE: &[u8] = b"correct horse battery staple";
const SALT: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Output length, rounds, key. From
/// `bcrypt.kdf(PASSPHRASE, SALT, length, rounds, ignore_few_rounds=True)`,
/// bcrypt 5.1.0; the 1024-byte key is from the C code alone, because
/// `bcrypt.kdf` refuses more than 512 bytes.
const LENGTH_VECTORS: &[(usize, u32, &str)] = &[
    (1, 2, "d2"),
    (
        31,
        2,
        "d2fe89081b589c0344cafe6dc45b1b6f566d1ae3e8a6c076a319d6c0f0fa95",
    ),
    (
        32,
        2,
        "d2fe89081b589c0344cafe6dc45b1b6f566d1ae3e8a6c076a319d6c0f0fa9515",
    ),
    (
        33,
        2,
        concat!(
            "d236fe6f893f08af1b0158ad9c0103e04424ca15fe126d34c4a85b6f1b696f21",
            "56",
        ),
    ),
    (
        48,
        16,
        concat!(
            "800e37c007983f658e60a0bb3d6d9da43b1adf37371d89ce9a5506d6ed3efcf9",
            "1f79d8b9d7617ea8f98bf45c362a3153",
        ),
    ),
    (
        64,
        2,
        concat!(
            "d236fe6f893f08af1b0158ad9c0103e04424ca15fe126d34c4a85b6f1b696f21",
            "56556d271a30e361e815a6b3c0eb76f7a31a196dd67ec0c8f02efad0959e1579",
        ),
    ),
    (
        100,
        2,
        concat!(
            "d236e268fe6f6053893ff73208af751b1b0113f558ad7d119c013f8703e0169f",
            "442496deca155769fe122cfd6d34ed0dc4a879df5b6f45c11b69d4536f218b1b",
            "565520b66d279aa91a30ee61e3612be9e8157520a6b3c7fec0ebd22676f7b391",
            "a31a17a8",
        ),
    ),
    (
        512,
        1,
        concat!(
            "917bfeb1867683e4da32da12b3a1042b7d6a2d86bc15dd546e241115d448ffb7",
            "3240751cfdf90015d754cd91c6acfd69254f70fc0306c9e3b4511c408d29c927",
            "7f2d20e83b5822b25ec4d9f115b7a78c6d81b4f18985c94ae5822e6da1ce0a13",
            "72773e88eaee55ae2e66a5fa45168f689c589ffe3fc831077d38f08ebbd6aaa0",
            "2f12e8c90af7c95c125ea228b1733bc7ed10f6b0a9b36cec3e4b173316777cda",
            "3608d5f50bae2e0876b538956890d17af4c02d605acfe599589b4e2aaa67efbc",
            "3eec44d2e99e831be644e48b6b8f80daa0bdba80bf9d9df68720a659b8a744de",
            "247738dc91d81d36825c9f637f3b528d4abac996b50adbc728dad4fd83ff41ff",
            "d5aadd312f5b4545693f835fbcb0c9725fd4f0c939fde8a7652ea3004f7b9133",
            "e20c5d578525e272626833283cff4c9279b101e47ad87adc7724ad29bdd81f27",
            "d1e75cbc20d5c492e543a51fb9e8ddb7b7d267de27bf17137492743f2cc17807",
            "dad0f7bf3034cbe13b04b722eb5b06a334d129d314e6294a0c67e34f72383493",
            "e415643978ba838ccf1cf37b9c4991d797b7230e6e26a79c46fcf64f0e3a247c",
            "ad7c37852005123cc8f3c84a925f72ade96602612a6b1bbd56eab780f931c03d",
            "776f62ae3cf81c7650fb940af59a962023730c08ad40772c65baf169207b95dc",
            "d1eb44f641626d05f0baf10d6c184792a715876e9253c5d5036bb5b77fb4bf23",
        ),
    ),
    (
        1024,
        1,
        concat!(
            "917bfeb1867683e4da32da12b3a1042b337e9018d3b653f2ab13fa5d7875d56b",
            "7d6a2d86bc15dd546e241115d448ffb782bd272e7f80ec33578ded27855ce3f3",
            "3240751cfdf90015d754cd91c6acfd694e8357b442a1a28140782868a24a8548",
            "254f70fc0306c9e3b4511c408d29c927ffded5502177a6d56b15cdab5b08e190",
            "7f2d20e83b5822b25ec4d9f115b7a78c9685d67a7c56f2a2447076edfbea091c",
            "6d81b4f18985c94ae5822e6da1ce0a139a0fbc7a690e189cfdfe6fa2d85db05a",
            "72773e88eaee55ae2e66a5fa45168f686fe4a3aeeabdb7b5dc776269676bd0bd",
            "9c589ffe3fc831077d38f08ebbd6aaa062e59c40c05619ef8eeabdd62d3fbc41",
            "2f12e8c90af7c95c125ea228b1733bc7c9edb0c17e38f28dd992cf6a53048721",
            "ed10f6b0a9b36cec3e4b173316777cda8cf11147b6f1624d76b5a1841646c0b2",
            "3608d5f50bae2e0876b538956890d17a85801acad5ceeec6f4bbf7871c6d13f3",
            "f4c02d605acfe599589b4e2aaa67efbcb07991eb88d24fd77d7f61fa7d99bd6c",
            "3eec44d2e99e831be644e48b6b8f80dab3b82566d9cf853efee800facc8bcc2e",
            "a0bdba80bf9d9df68720a659b8a744ded60f5a3fe9f0b0d8639dde87065f3c3b",
            "247738dc91d81d36825c9f637f3b528df37b96bfc18ccdc580f43dfdda853a66",
            "4abac996b50adbc728dad4fd83ff41ff55e936aaf75caaf5599f41e98b60c9ce",
            "d5aadd312f5b4545693f835fbcb0c972d8f75cbde3a0065ea9ad56d64b1d8457",
            "5fd4f0c939fde8a7652ea3004f7b9133eb45c11513b472fedc4820445cba5818",
            "e20c5d578525e272626833283cff4c92a1ba135eec8c0242fc495b0b9acaf968",
            "79b101e47ad87adc7724ad29bdd81f27a4d81169a441737b8bfb3ac1d59a67e9",
            "d1e75cbc20d5c492e543a51fb9e8ddb7bbbeafc897a554164b8ab8e992f0bf08",
            "b7d267de27bf17137492743f2cc1780749be9862e71b3a48fe62cbae7cee295d",
            "dad0f7bf3034cbe13b04b722eb5b06a3fbafc28c592fac3331f968896dc5ba59",
            "34d129d314e6294a0c67e34f7238349333ea83fa0c00cdc65fa3917aebd6a59f",
            "e415643978ba838ccf1cf37b9c4991d70e6140d99fde2ff639988d83a82f94db",
            "97b7230e6e26a79c46fcf64f0e3a247cf087a2d4ab5977d65bceb854dbb16504",
            "ad7c37852005123cc8f3c84a925f72ad919bb673129dd9efd88d7e0e506c318f",
            "e96602612a6b1bbd56eab780f931c03d7ccdf36985610aa377dbc25608aea6a9",
            "776f62ae3cf81c7650fb940af59a96208dd1f03799a49ecf5e41aa88cff294f3",
            "23730c08ad40772c65baf169207b95dce72a0f554ddc4644a2988fbbadcf4442",
            "d1eb44f641626d05f0baf10d6c184792d0074471a22b3d3f6985a16ec8071049",
            "a715876e9253c5d5036bb5b77fb4bf23160b92a74bf13d57324f86961ed795d8",
        ),
    ),
    (
        48,
        1,
        concat!(
            "917b7d6a3240254f7f2d6d8172779c582f12ed103608f4c03eeca0bd24774aba",
            "d5aa5fd4e20c79b1d1e7b7d2dad034d1",
        ),
    ),
    (
        32,
        24,
        "a94ecc74e6b47b1d19fda6617d66a21d4da3133960287a4e7ae53e994cb583b4",
    ),
];

// spec: none
// Python's bcrypt.kdf (and OpenSSH's C code for 1024 bytes). The output is
// not block after block: with `stride` blocks, block `count` supplies the
// bytes at `count - 1 + i * stride`. Lengths below, at and above one block
// (1, 31, 32, 33), aes256-ctr's key and IV (48, with OpenSSH's default 16
// rounds, and 24 rounds for 32 bytes), two blocks (64), a length that is no
// multiple of anything (100), Python's limit (512) and ours (1024).
#[test]
fn output_lengths_match_python_bcrypt_kdf() {
    let lengths: Vec<usize> = LENGTH_VECTORS.iter().map(|v| v.0).collect();
    assert_eq!(lengths, [1, 31, 32, 33, 48, 64, 100, 512, 1024, 48, 32]);
    for (len, rounds, key) in LENGTH_VECTORS {
        let key = hex(key);
        assert_eq!(key.len(), *len);
        assert_eq!(
            derive(PASSPHRASE, &SALT, *rounds, *len),
            key,
            "length {len}, rounds {rounds}"
        );
    }
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: block `count` depends on the passphrase, the
// salt, the rounds and `count`, not on the key length; only where its bytes
// go does (`dest = i * stride + (count - 1)`, `stride` = number of blocks).
// So every shorter key is a rearrangement of the bytes of the 1024-byte key,
// in which byte `i` of block `count` is at `i * 32 + (count - 1)`.
#[test]
fn shorter_keys_rearrange_the_blocks_of_the_longest() {
    let full = derive(PASSPHRASE, &SALT, 1, MAX_OUTPUT_LEN);
    for len in [2usize, 63, 65, 96, 97, 250, 1000, 1023] {
        let stride = len.div_ceil(32);
        let key = derive(PASSPHRASE, &SALT, 1, len);
        for (dest, byte) in key.iter().enumerate() {
            let (i, column) = (dest / stride, dest % stride);
            assert_eq!(*byte, full[i * 32 + column], "length {len}, byte {dest}");
        }
    }
}

fn refused(passphrase: &[u8], salt: &[u8], rounds: u32, len: usize) {
    let mut out = vec![0x77u8; len];
    let error = bcrypt_pbkdf(passphrase, salt, rounds, &mut out).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
    assert!(out.iter().all(|b| *b == 0x77), "output touched on an error");
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `if (rounds < 1) goto bad;`. The C code answers
// -1 ("refused").
#[test]
fn zero_rounds_are_refused() {
    refused(b"password", b"salt", 0, 32);
    assert_eq!(derive(b"password", b"salt", 1, 32).len(), 32);
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `passlen == 0` is refused. A passphrase of one
// NUL byte is not empty (regress vector 2).
#[test]
fn an_empty_passphrase_is_refused() {
    refused(b"", b"salt", 4, 32);
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `saltlen == 0` is refused. A salt of one NUL
// byte is not empty (regress vector 1).
#[test]
fn an_empty_salt_is_refused() {
    refused(b"password", b"", 4, 32);
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `keylen == 0` is refused.
#[test]
fn an_empty_output_is_refused() {
    refused(b"password", b"salt", 4, 0);
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `keylen > sizeof(out) * sizeof(out)` is refused,
// 1024 bytes are the most. The key at the limit is in LENGTH_VECTORS; the C
// code refuses 1025.
#[test]
fn an_output_over_1024_bytes_is_refused() {
    assert_eq!(MAX_OUTPUT_LEN, 1024);
    refused(PASSPHRASE, &SALT, 1, MAX_OUTPUT_LEN + 1);
    assert!(LENGTH_VECTORS.iter().any(|v| v.0 == MAX_OUTPUT_LEN));
}

// spec: none
// OpenBSD's bcrypt_pbkdf.c: `saltlen > 1<<20` is refused. The key for the
// salt of exactly 2^20 bytes (byte i is i mod 251) is from Python's
// bcrypt.kdf(b"p", salt, 16, 1) and from the C code, which refuses one byte
// more (Python does not).
#[test]
fn a_salt_over_one_mebibyte_is_refused() {
    assert_eq!(MAX_SALT_LEN, 1 << 20);
    let salt: Vec<u8> = (0..=MAX_SALT_LEN).map(|i| (i % 251) as u8).collect();
    assert_eq!(
        derive(b"p", &salt[..MAX_SALT_LEN], 1, 16),
        hex("3a663ddc95cca51807f9a3dc037db821")
    );
    refused(b"p", &salt, 1, 16);
}
