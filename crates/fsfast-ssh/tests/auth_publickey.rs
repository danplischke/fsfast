//! The `publickey` method: what is signed, what is sent, and which
//! algorithm signs. The signed data and the request are assembled here by
//! hand from the listings of RFC 4252, section 7, and RFC 8332, section
//! 3.2; the signatures are checked with aws-lc-rs's verifiers
//! (`keys_common::verify`), which share nothing with our request encoder.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;
mod keys_common;

use auth_common::*;
use fsfast_ssh::ErrorKind;
use fsfast_ssh::auth::{
    AlgorithmRefusal, Authenticator, Event, choose_signature_algorithm,
    signature_algorithm_candidates,
};
use fsfast_ssh::keys::KeyAlgorithm;
use fsfast_ssh::wire::Reader;

/// One unencrypted test key of each type, with every algorithm it signs
/// under.
const KEYS: &[(&str, &[&str])] = &[
    ("openssh_ed25519", &["ssh-ed25519"]),
    ("openssh_ecdsa_p256", &["ecdsa-sha2-nistp256"]),
    ("openssh_ecdsa_p384", &["ecdsa-sha2-nistp384"]),
    ("openssh_ecdsa_p521", &["ecdsa-sha2-nistp521"]),
    ("openssh_rsa_2048", &["rsa-sha2-512", "rsa-sha2-256"]),
    ("openssh_rsa_3072", &["rsa-sha2-512", "rsa-sha2-256"]),
];

// spec: RFC4252:1:2 RFC4252:5:23 RFC4252:7:1 RFC4252:7:2 RFC4252:7:13 RFC4252:7:21 RFC4252:7:22 RFC4252:7:23 RFC4252:7:24 RFC4252:7:25 RFC8332:3.2:1 RFC8332:3.2:2
// RFC 4252, 7: "The value of 'signature' is a signature by the
// corresponding private key over the following data, in the following
// order: string session identifier, byte SSH_MSG_USERAUTH_REQUEST, string
// user name, string service name, string "publickey", boolean TRUE, string
// public key algorithm name, string public key to be used for
// authentication"; the request is the same without the session identifier
// and with "string signature" at its end. For every key type: the data to
// sign equals the hand-built bytes, the request equals the hand-built
// bytes, and the signature in it verifies over the hand-built data with an
// independent verifier.
#[test]
fn the_signed_request_is_laid_out_as_rfc_4252_section_7_says() {
    let user = "dän";
    let session_id: Vec<u8> = (1..=32).collect();
    for (name, algorithms) in KEYS {
        let key = keys_common::load(name);
        let blob = key.public_key().blob().to_vec();
        for algorithm in *algorithms {
            let mut auth = Authenticator::new(user, &session_id, true).unwrap();
            auth.service_request().unwrap();
            auth.receive(&service_accept()).unwrap();
            auth.request_none().unwrap();
            auth.receive(&failure("publickey", false)).unwrap();

            // Field by field, with the lengths written out.
            let request_without_signature = cat(&[
                &[50],
                &[0, 0, 0, 4],
                user.as_bytes(),
                &[0, 0, 0, 14],
                b"ssh-connection",
                &[0, 0, 0, 9],
                b"publickey",
                &[1],
                &(algorithm.len() as u32).to_be_bytes(),
                algorithm.as_bytes(),
                &(blob.len() as u32).to_be_bytes(),
                &blob,
            ]);
            let signed_data = cat(&[&[0, 0, 0, 32], &session_id, &request_without_signature]);

            let request = auth.signature_request(algorithm, &blob).unwrap();
            assert_eq!(request.data(), signed_data, "{name} {algorithm}");
            assert_eq!(request.algorithm(), *algorithm);
            assert_eq!(request.key_blob(), blob);
            // Asking what to sign sends nothing.
            assert!(auth.is_ready());
            assert_eq!(auth.requests_sent(), 1);

            let signature = request.sign_with(&key).unwrap();
            let sent = auth.request_publickey(&request, &signature).unwrap();
            assert_eq!(auth.requests_sent(), 2);

            // The request: the same bytes, then the signature as one string.
            let (front, back) = sent.split_at(request_without_signature.len());
            assert_eq!(front, request_without_signature);
            let mut r = Reader::new(back);
            let sent_signature = r.string().unwrap();
            assert!(r.is_empty(), "bytes after the signature");
            assert_eq!(sent_signature, signature);

            // The signature is "string algorithm, string blob" and verifies
            // over the data assembled above.
            keys_common::verify(key.public_key(), algorithm, &signed_data, sent_signature)
                .unwrap_or_else(|e| panic!("{name} {algorithm}: {e}"));
            // ... and over nothing else: not without the session identifier,
            // and not for the query form (boolean FALSE).
            assert!(
                keys_common::verify(
                    key.public_key(),
                    algorithm,
                    &request_without_signature,
                    sent_signature
                )
                .is_err()
            );
            let mut as_query = signed_data.clone();
            as_query[4 + 32 + 1 + 8 + 18 + 13] = 0;
            assert_ne!(as_query, signed_data);
            assert!(
                keys_common::verify(key.public_key(), algorithm, &as_query, sent_signature)
                    .is_err()
            );

            assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);
        }
    }
}

// spec: RFC8332:3.2:3
// RFC 8332, 3.2: a "publickey" request with an "rsa-sha2-512" signature
// "would be properly encoded as follows": byte SSH_MSG_USERAUTH_REQUEST,
// string user name, string service name, string "publickey", boolean TRUE,
// string "rsa-sha2-512", string public key blob (string "ssh-rsa", mpint e,
// mpint n), string signature (string "rsa-sha2-512", string
// rsa_signature_blob).
#[test]
fn an_rsa_request_names_the_sha2_algorithm_twice_and_the_key_as_ssh_rsa() {
    let key = keys_common::load("openssh_rsa_2048");
    let mut auth = ready("publickey");
    let request = auth
        .signature_request("rsa-sha2-512", key.public_key().blob())
        .unwrap();
    let signature = request.sign_with(&key).unwrap();
    let sent = auth.request_publickey(&request, &signature).unwrap();

    let mut r = Reader::new(&sent);
    assert_eq!(r.u8().unwrap(), 50);
    assert_eq!(r.string().unwrap(), USER.as_bytes());
    assert_eq!(r.string().unwrap(), b"ssh-connection");
    assert_eq!(r.string().unwrap(), b"publickey");
    assert_eq!(r.u8().unwrap(), 1);
    assert_eq!(r.string().unwrap(), b"rsa-sha2-512");
    let mut blob = Reader::new(r.string().unwrap());
    assert_eq!(blob.string().unwrap(), b"ssh-rsa");
    let e = blob.mpint().unwrap();
    let n = blob.mpint().unwrap();
    assert_eq!(e, [1, 0, 1]);
    assert_eq!(n.len(), 256);
    assert!(blob.is_empty());
    let mut sig = Reader::new(r.string().unwrap());
    assert_eq!(sig.string().unwrap(), b"rsa-sha2-512");
    assert_eq!(sig.string().unwrap().len(), 256);
    assert!(sig.is_empty());
    assert!(r.is_empty());
}

// spec: RFC8332:3.2:4 SSH-AGENT:3.6:8
// RFC 8332, 3.2: "the client MUST encode the same algorithm name in the
// signature as in SSH_MSG_USERAUTH_REQUEST". A signature that names another
// algorithm (an old agent that ignores the SHA-2 flags answers "ssh-rsa"),
// that is not two strings, or that has bytes after them is not sent, and
// the machine stays ready for the next key.
#[test]
fn a_signature_under_another_name_is_not_sent() {
    let key = keys_common::load("openssh_rsa_2048");
    let blob = key.public_key().blob();
    let mut auth = ready("publickey");
    let request = auth.signature_request("rsa-sha2-512", blob).unwrap();
    let good = request.sign_with(&key).unwrap();
    let sha256 = key.sign("rsa-sha2-256", request.data()).unwrap();
    let raw = Reader::new(&good).rest()[4 + 12..].to_vec();
    let as_ssh_rsa = cat(&[&string(b"ssh-rsa"), &raw]);
    let trailing = cat(&[&good, &[0]]);
    for bad in [
        &sha256[..],
        &as_ssh_rsa,
        &trailing,
        &good[..good.len() - 1],
        b"",
    ] {
        let error = auth.request_publickey(&request, bad).unwrap_err();
        assert!(matches!(
            error.kind(),
            ErrorKind::InvalidInput | ErrorKind::Malformed
        ));
        assert!(auth.is_ready());
        assert_eq!(auth.requests_sent(), 1);
    }
    auth.request_publickey(&request, &good).unwrap();
}

// spec: RFC8332:3.3:2
// RFC 8332, 5.2: "implementations SHOULD start to disable "ssh-rsa" in
// their default configurations"; 3.3: "clients MAY default to an "ssh-rsa"
// signature to avoid authentication penalties": not taken, ever. No request
// and no data to sign is produced under the name "ssh-rsa", and the key
// itself refuses to sign with it.
#[test]
fn ssh_rsa_with_sha1_is_never_signed_or_requested() {
    let key = keys_common::load("openssh_rsa_2048");
    let blob = key.public_key().blob();
    let mut auth = ready("publickey");
    assert!(!auth.allows_ssh_rsa_sha1());
    let error = auth.signature_request("ssh-rsa", blob).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(error.message().contains("SHA-1"), "{error}");
    assert!(error.message().contains("allow_ssh_rsa_sha1"), "{error}");
    // Allowed and forbidden again: refused again.
    auth.set_allow_ssh_rsa_sha1(true);
    assert!(auth.signature_request("ssh-rsa", blob).is_ok());
    auth.set_allow_ssh_rsa_sha1(false);
    assert!(auth.signature_request("ssh-rsa", blob).is_err());
    assert_eq!(
        auth.query_publickey("ssh-rsa", blob).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    assert!(auth.is_ready());
    assert_eq!(auth.requests_sent(), 1);
    assert_eq!(
        key.sign("ssh-rsa", b"data").unwrap_err().kind(),
        ErrorKind::Unsupported
    );
}

// spec: none
// Our own check: a signature request is signed by the key it names, and a
// request made for one session is not accepted by the machine of another
// connection.
#[test]
fn a_signature_request_is_bound_to_its_key() {
    let ed = keys_common::load("openssh_ed25519");
    let rsa = keys_common::load("openssh_rsa_2048");
    let auth = ready("publickey");
    let request = auth
        .signature_request("ssh-ed25519", ed.public_key().blob())
        .unwrap();
    assert_eq!(
        request.sign_with(&rsa).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(request.agent_flags(), 0);
    let request = auth
        .signature_request("rsa-sha2-256", rsa.public_key().blob())
        .unwrap();
    assert_eq!(request.agent_flags(), 2);
    let request = auth
        .signature_request("rsa-sha2-512", rsa.public_key().blob())
        .unwrap();
    assert_eq!(request.agent_flags(), 4);

    // Another connection (another session identifier) does not take it.
    let signature = request.sign_with(&rsa).unwrap();
    let mut other = Authenticator::new(USER, &[0x5a; 32], true).unwrap();
    other.service_request().unwrap();
    other.receive(&service_accept()).unwrap();
    other.request_none().unwrap();
    other.receive(&failure("publickey", false)).unwrap();
    assert_eq!(
        other
            .request_publickey(&request, &signature)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(other.requests_sent(), 1);
    let mut auth = auth;
    auth.request_publickey(&request, &signature).unwrap();
}

// spec: RFC8332:3.3:2 RFC8332:5.2:1 RFC4252:7:21 RFC4253:6.6:4 RFC8017:8.2.1:1
// RFC 8332, 3.3: "clients MAY default to an "ssh-rsa" signature"; 5.2:
// implementations "SHOULD start to disable "ssh-rsa" in their default
// configurations". With `set_allow_ssh_rsa_sha1(true)`, and only then, a
// request under "ssh-rsa" is built: the data to sign and the request are
// the hand-built bytes of RFC 4252, 7, with "ssh-rsa" as the public key
// algorithm name; the signature names "ssh-rsa", is as long as the
// modulus and verifies with aws-lc's SHA-1 verifier over the hand-built
// data; an agent is asked with flags 0 (no SHA-2 flag: it signs with
// SHA-1). For keys of 2048, 3072 and 4096 bits.
#[test]
fn with_the_option_an_rsa_key_signs_as_ssh_rsa() {
    for (name, bits) in [
        ("openssh_rsa_2048", 2048),
        ("openssh_rsa_3072", 3072),
        ("openssh_rsa_4096", 4096),
    ] {
        let key = keys_common::load(name);
        let blob = key.public_key().blob().to_vec();
        let mut auth = ready("publickey");
        auth.set_allow_ssh_rsa_sha1(true);
        assert!(auth.allows_ssh_rsa_sha1());

        let request_without_signature = cat(&[
            &head(USER, "publickey"),
            &[1],
            &string(b"ssh-rsa"),
            &string(&blob),
        ]);
        let signed_data = cat(&[&string(&SESSION_ID), &request_without_signature]);
        let request = auth.signature_request("ssh-rsa", &blob).unwrap();
        assert_eq!(request.data(), signed_data, "{name}");
        assert_eq!(request.algorithm(), "ssh-rsa");
        assert_eq!(request.agent_flags(), 0);

        let signature = request.sign_with(&key).unwrap();
        let mut r = Reader::new(&signature);
        assert_eq!(r.string().unwrap(), b"ssh-rsa");
        assert_eq!(r.string().unwrap().len(), bits / 8, "{name}");
        assert!(r.is_empty());
        fsfast_ssh::keys::verify::verify(key.public_key(), "ssh-rsa", &signed_data, &signature)
            .unwrap_or_else(|e| panic!("{name}: {e}"));

        let payload = auth.request_publickey(&request, &signature).unwrap();
        assert_eq!(
            payload,
            cat(&[&request_without_signature, &string(&signature)]),
            "{name}"
        );
        assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);

        // The query for an agent's key carries the name too.
        let mut auth = ready("publickey");
        auth.set_allow_ssh_rsa_sha1(true);
        let query = auth.query_publickey("ssh-rsa", &blob).unwrap();
        assert_eq!(
            query,
            cat(&[
                &head(USER, "publickey"),
                &[0],
                &string(b"ssh-rsa"),
                &string(&blob),
            ])
        );
        // An rsa-sha2 signature is not sent under the name ssh-rsa, nor
        // the other way round.
        let mut auth = ready("publickey");
        auth.set_allow_ssh_rsa_sha1(true);
        let sha2 = key.sign("rsa-sha2-256", &signed_data).unwrap();
        assert_eq!(
            auth.request_publickey(&request, &sha2).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    // Another key type cannot sign such a request.
    let ed25519 = keys_common::load("openssh_ed25519");
    let mut auth = ready("publickey");
    auth.set_allow_ssh_rsa_sha1(true);
    let request = auth
        .signature_request("ssh-rsa", ed25519.public_key().blob())
        .unwrap();
    assert_eq!(
        request.sign_with(&ed25519).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

fn list(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

// spec: RFC8308:3.1:2 RFC8308:3.1:3 RFC8308:3.1:6 RFC8308:3.1:9 RFC8308:3.1:10 RFC8332:3.3:3 OPENSSH-PROTOCOL:1.11:4
// RFC 8308, 3.1: "server-sig-algs" is a "name-list
// public-key-algorithms-accepted"; without it "a client MUST NOT make any
// assumptions about the server's public key algorithm support"; a client
// "MAY send a user authentication request using a public key algorithm not
// included". RFC 8332, 3.3: "clients MAY default to one of the new
// algorithms". An RSA key signs with the first of rsa-sha2-512 and
// rsa-sha2-256 that the server lists and the caller did not disable, under
// one name only; other keys do not consult the list; names we do not know
// are ignored; a later list replaces an earlier one (OpenSSH PROTOCOL
// 1.11).
#[test]
fn the_signature_algorithm_follows_server_sig_algs() {
    use AlgorithmRefusal::*;
    use KeyAlgorithm::*;
    let none: &[&str] = &[];
    /// Key type, server-sig-algs, disabled algorithms, the expected choice.
    type Case<'a> = (
        KeyAlgorithm,
        Option<&'a [&'a str]>,
        &'a [&'a str],
        Result<&'a str, AlgorithmRefusal>,
    );
    let cases: &[Case<'_>] = &[
        // No extension: nothing is concluded; SHA-512 first.
        (Rsa, None, none, Ok("rsa-sha2-512")),
        (Rsa, None, &["rsa-sha2-512"], Ok("rsa-sha2-256")),
        (Rsa, None, &["rsa-sha2-512", "rsa-sha2-256"], Err(Disabled)),
        (Rsa, None, &["ssh-rsa"], Ok("rsa-sha2-512")),
        // The server's list decides for RSA.
        (
            Rsa,
            Some(&["ssh-ed25519", "rsa-sha2-256", "rsa-sha2-512", "ssh-rsa"]),
            none,
            Ok("rsa-sha2-512"),
        ),
        (
            Rsa,
            Some(&["rsa-sha2-256", "ssh-rsa"]),
            none,
            Ok("rsa-sha2-256"),
        ),
        (
            Rsa,
            Some(&["rsa-sha2-512", "rsa-sha2-256"]),
            &["rsa-sha2-512"],
            Ok("rsa-sha2-256"),
        ),
        // Only SHA-1 is left: never.
        (Rsa, Some(&["ssh-rsa", "ssh-ed25519"]), none, Err(OnlySha1)),
        (
            Rsa,
            Some(&["rsa-sha2-256", "ssh-rsa"]),
            &["rsa-sha2-256"],
            Err(OnlySha1),
        ),
        (Rsa, Some(&["ssh-ed25519"]), none, Err(NotAccepted)),
        (Rsa, Some(none), none, Err(NotAccepted)),
        (
            Rsa,
            Some(&[
                "rsa-sha2-512-cert-v01@openssh.com",
                "sk-ssh-ed25519@openssh.com",
            ]),
            none,
            Err(NotAccepted),
        ),
        // Other keys: their one algorithm, listed or not.
        (Ed25519, None, none, Ok("ssh-ed25519")),
        (Ed25519, Some(&["rsa-sha2-512"]), none, Ok("ssh-ed25519")),
        (Ed25519, None, &["ssh-ed25519"], Err(Disabled)),
        (EcdsaP256, Some(none), none, Ok("ecdsa-sha2-nistp256")),
        (EcdsaP384, None, none, Ok("ecdsa-sha2-nistp384")),
        (EcdsaP521, None, &["ecdsa-sha2-nistp521"], Err(Disabled)),
        (
            EcdsaP521,
            None,
            &["ecdsa-sha2-nistp256"],
            Ok("ecdsa-sha2-nistp521"),
        ),
    ];
    for (key, server, disabled, expected) in cases {
        let server = server.map(list);
        let got = choose_signature_algorithm(*key, server.as_deref(), &list(disabled));
        assert_eq!(got, *expected, "{key:?} {server:?} {disabled:?}");
        if let Ok(name) = got {
            assert_ne!(name, "ssh-rsa");
        }
    }

    // The machine keeps the list the transport hands it; the latest wins.
    let mut auth = ready("publickey");
    assert_eq!(auth.server_sig_algs(), None);
    assert_eq!(auth.signature_algorithm(Rsa, &[]), Ok("rsa-sha2-512"));
    auth.set_server_sig_algs(b"ssh-ed25519,ssh-rsa").unwrap();
    assert_eq!(auth.signature_algorithm(Rsa, &[]), Err(OnlySha1));
    assert!(OnlySha1.to_string().contains("SHA-1"));
    auth.set_server_sig_algs(b"ssh-ed25519,rsa-sha2-256,ssh-rsa")
        .unwrap();
    assert_eq!(auth.signature_algorithm(Rsa, &[]), Ok("rsa-sha2-256"));
    assert_eq!(auth.server_sig_algs().unwrap().len(), 3);
    auth.set_server_sig_algs(b"").unwrap();
    assert_eq!(auth.signature_algorithm(Rsa, &[]), Err(NotAccepted));
    assert_eq!(auth.signature_algorithm(Ed25519, &[]), Ok("ssh-ed25519"));
    // A value that is not a name-list is refused and the list kept.
    assert!(auth.set_server_sig_algs(b"rsa-sha2-512,,x").is_err());
    assert!(auth.set_server_sig_algs(b"rsa sha2").is_err());
    assert_eq!(auth.server_sig_algs().unwrap().len(), 0);
}

// spec: RFC8332:3.3:2 RFC8332:3.3:3 RFC8332:5.2:1
// RFC 8332, 3.3: without "server-sig-algs" "clients MAY default to an
// "ssh-rsa" signature to avoid authentication penalties" or "to one of the
// new algorithms"; 5.2: "ssh-rsa" is to be disabled by default. The
// algorithms to try, in order. Without the option: one name, never
// "ssh-rsa", whatever the server lists. With it: "ssh-rsa" at once only
// where the server's list has it and neither rsa-sha2 name; without a list
// only as the attempt after an rsa-sha2 name; never for a server that
// lists an rsa-sha2 name, also when the caller disabled that name; never
// when the caller disabled "ssh-rsa"; never for another key type.
#[test]
fn ssh_rsa_is_a_candidate_only_with_the_option_and_only_as_the_last_resort() {
    use AlgorithmRefusal::*;
    use KeyAlgorithm::*;
    let none: &[&str] = &[];
    /// Key type, server-sig-algs, disabled, expected with the option off
    /// and on.
    type Case<'a> = (
        KeyAlgorithm,
        Option<&'a [&'a str]>,
        &'a [&'a str],
        Result<&'a [&'a str], AlgorithmRefusal>,
        Result<&'a [&'a str], AlgorithmRefusal>,
    );
    let cases: &[Case<'_>] = &[
        // No list from the server.
        (
            Rsa,
            None,
            none,
            Ok(&["rsa-sha2-512"]),
            Ok(&["rsa-sha2-512", "ssh-rsa"]),
        ),
        (
            Rsa,
            None,
            &["rsa-sha2-512"],
            Ok(&["rsa-sha2-256"]),
            Ok(&["rsa-sha2-256", "ssh-rsa"]),
        ),
        (
            Rsa,
            None,
            &["ssh-rsa"],
            Ok(&["rsa-sha2-512"]),
            Ok(&["rsa-sha2-512"]),
        ),
        (
            Rsa,
            None,
            &["rsa-sha2-512", "rsa-sha2-256"],
            Err(Disabled),
            Ok(&["ssh-rsa"]),
        ),
        (
            Rsa,
            None,
            &["rsa-sha2-512", "rsa-sha2-256", "ssh-rsa"],
            Err(Disabled),
            Err(Disabled),
        ),
        // The server lists ssh-rsa and no rsa-sha2 name.
        (
            Rsa,
            Some(&["ssh-rsa", "ssh-ed25519"]),
            none,
            Err(OnlySha1),
            Ok(&["ssh-rsa"]),
        ),
        (
            Rsa,
            Some(&["ssh-rsa"]),
            &["ssh-rsa"],
            Err(OnlySha1),
            Err(OnlySha1),
        ),
        // The server lists an rsa-sha2 name: never SHA-1.
        (
            Rsa,
            Some(&["rsa-sha2-256", "rsa-sha2-512", "ssh-rsa"]),
            none,
            Ok(&["rsa-sha2-512"]),
            Ok(&["rsa-sha2-512"]),
        ),
        (
            Rsa,
            Some(&["rsa-sha2-256", "ssh-rsa"]),
            none,
            Ok(&["rsa-sha2-256"]),
            Ok(&["rsa-sha2-256"]),
        ),
        (
            Rsa,
            Some(&["rsa-sha2-256", "ssh-rsa"]),
            &["rsa-sha2-256"],
            Err(OnlySha1),
            Err(OnlySha1),
        ),
        // The server lists no RSA algorithm at all.
        (
            Rsa,
            Some(&["ssh-ed25519"]),
            none,
            Err(NotAccepted),
            Err(NotAccepted),
        ),
        (Rsa, Some(none), none, Err(NotAccepted), Err(NotAccepted)),
        // Other key types are untouched by the option.
        (
            Ed25519,
            None,
            none,
            Ok(&["ssh-ed25519"]),
            Ok(&["ssh-ed25519"]),
        ),
        (
            Ed25519,
            Some(&["ssh-rsa"]),
            none,
            Ok(&["ssh-ed25519"]),
            Ok(&["ssh-ed25519"]),
        ),
        (
            EcdsaP256,
            None,
            &["ecdsa-sha2-nistp256"],
            Err(Disabled),
            Err(Disabled),
        ),
    ];
    for (key, server, disabled, off, on) in cases {
        let server = server.map(list);
        for (allow, expected) in [(false, off), (true, on)] {
            let got =
                signature_algorithm_candidates(*key, server.as_deref(), &list(disabled), allow);
            let expected = expected.map(|names| names.to_vec());
            assert_eq!(
                got, expected,
                "{key:?} {server:?} {disabled:?} allow={allow}"
            );
            if let (false, Ok(names)) = (allow, &got) {
                // Off: exactly the choice of choose_signature_algorithm.
                assert_eq!(names.len(), 1);
                assert_ne!(names[0], "ssh-rsa");
                assert_eq!(
                    choose_signature_algorithm(*key, server.as_deref(), &list(disabled)),
                    Ok(names[0])
                );
            }
            if let Ok(names) = &got {
                // SHA-1 never comes before SHA-2.
                assert!(
                    names
                        .iter()
                        .rposition(|n| *n == "ssh-rsa")
                        .is_none_or(|i| i == names.len() - 1)
                );
            }
        }
    }

    // The machine applies its own setting and the list it was given.
    let mut auth = ready("publickey");
    assert_eq!(
        auth.signature_algorithms(Rsa, &[]),
        Ok(vec!["rsa-sha2-512"])
    );
    auth.set_allow_ssh_rsa_sha1(true);
    assert_eq!(
        auth.signature_algorithms(Rsa, &[]),
        Ok(vec!["rsa-sha2-512", "ssh-rsa"])
    );
    auth.set_server_sig_algs(b"ssh-ed25519,ssh-rsa").unwrap();
    assert_eq!(auth.signature_algorithms(Rsa, &[]), Ok(vec!["ssh-rsa"]));
    auth.set_allow_ssh_rsa_sha1(false);
    assert_eq!(auth.signature_algorithms(Rsa, &[]), Err(OnlySha1));
    assert!(OnlySha1.to_string().contains("allow_ssh_rsa_sha1"));
}
