//! RSA signature verification against encoded messages that are not the
//! one PKCS #1 v1.5 encoding of the hash (RFC 8332, section 5.3).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use fsfast_ssh::keys::{PublicKey, verify};
use fsfast_ssh::wire;

/// What every signature below is over.
const MESSAGE: &[u8] = b"fsfast rsa padding vector";

// The signatures were made with tests/data/keys/openssh_rsa_2048 by
// `openssl pkeyutl -sign -pkeyopt rsa_padding_mode:pkcs1` without a digest
// name, which pads the bytes it is given as they are. GOOD: the DigestInfo
// of SHA-256 and the hash of MESSAGE. TRAILING: the same with eight bytes
// after it (the padding is shorter by as many: the forgery shape of
// Bleichenbacher 2006). LONG_FORM: the outer length of the DigestInfo in
// the long form of BER.
const GOOD: &str = "\
    c5810cb75854c1bc2cf916bc4c6c88591c36d7643cec43b0f4bcbcf9d3dae1a6\
    5dc5ff2d49d3bbe98780c904f335c09b78d6a32f6efcc841ed692e03398a6f0e\
    030cbb3350c1f1c55adf3ab6a228ecdc3e7742f26ee3c8248e95246bc4964b64\
    c0c262b9d8b3e77657eb1e90b680348b4b4331d7bc51b235228ded6de9b52b7e\
    41222338e4eb648bca171baf754212df504e1bcf715c19f1dceb2e32aa43071f\
    de05ab1e6b99e04ba05df1f479893c1ddf959adb22cb1672c6f88764ed047e6a\
    43d7fd6079d6d4fa9e956c63e915c0ebd09190dc8b3df465eea125f3cde70353\
    8ff7f03b58179f2cdba2dd1e991b5afd46fa241ee632cc23b846ce3bebe2cc26\
    ";
const TRAILING: &str = "\
    b62970d7940a39d9737f6b11611a852a531ec1564a5fd0ed0a0bd509c88aaf1b\
    c11d134fd38e6f2676712d77d414869580e74043885b8aa721a5577c67c14133\
    e5eeecd15d640c5ec8985309055dc8309470822d4ea6e4f5c62c209bb902ca11\
    d9e56676f0346d066f9558742f3071e3ae99da7f95f82674c78785f1af912996\
    7e8577f8a9284a101923691a0438155f0161621aeedb3b86c144e7d6775fa4a2\
    a63350308e78f6ae47bf05930643e76a57c575d1a1992295ab2150b10f46ff4a\
    c7fbc5b21cc2f0832959567b0ab06cd7af44d0a5acda035db875830c9f8958c8\
    08b387e17306bddc996603786d8b5fdb02811069c25e145ab3f9d376effa4a03\
    ";
const LONG_FORM: &str = "\
    1016c7ddd5b5018db71c7525141de82606c552bc8e703c043af58bf13a946a78\
    93a505ff585d4b0d0ef40f08364d7a1418e0225e69984a4cb2ec97405cab3fac\
    29f450a3f83de7f4d8173f8d15cde8ddc49452512c1e17151b63361be4eb5eb9\
    bc7eabbe9eab9229479de6405751c7b5cb4e47700b52f025e306a27c2f5e3547\
    4d3a7aad9283687107f668a17e39c00ba0abbdbbc5420008fbd928c59c0fe2e9\
    f039a5d605bd902c41c5b19f927d1efc796d639bbda0f26c607359d9d9fcb3df\
    fda285058d5e8ccd1d546f92cec30229ad8e6e0669bb42b93d1fa0ccc739a437\
    75641a230317f25cb7711860711958f7ad3887f131ef7ca3d0c42062b47a55e1\
    ";

fn signature(hex: &str) -> Vec<u8> {
    let blob: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let mut out = Vec::new();
    wire::put_string(&mut out, b"rsa-sha2-256").unwrap();
    wire::put_string(&mut out, &blob).unwrap();
    out
}

// spec: RFC8332:5.3:1 RFC8332:5.3:2
// RFC 8332, 5.3: verification "MUST NOT be verified by applying the RSA key
// to the signature, and then parsing the output to extract the hash";
// "Verifiers MUST instead apply RSASSA-PKCS1-v1_5 padding to the expected
// hash" and compare. A verifier that parses accepts TRAILING or LONG_FORM:
// both carry the right hash.
#[test]
fn only_the_one_encoding_of_the_hash_verifies() {
    let line = include_str!("data/keys/openssh_rsa_2048.pub");
    let (key, _) = PublicKey::from_openssh_line(line).unwrap();
    let check = |hex| verify::verify(&key, "rsa-sha2-256", MESSAGE, &signature(hex));
    check(GOOD).unwrap();
    assert!(check(TRAILING).is_err(), "bytes after the hash");
    assert!(
        check(LONG_FORM).is_err(),
        "another encoding of the DigestInfo"
    );
}
