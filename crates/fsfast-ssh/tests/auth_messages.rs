//! The authentication state machine against hand-built server payloads:
//! every path, every refusal. The expected bytes are assembled here field
//! by field from the listings of RFC 4252 and RFC 4256.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod auth_common;

use auth_common::*;
use fsfast_ssh::ErrorKind;
use fsfast_ssh::auth::{
    Authenticator, Event, MAX_BANNERS, MAX_INFO_ROUNDS, MAX_KEY_BLOB_LEN, MAX_METHOD_LIST_LEN,
    MAX_PASSWORD_LEN, MAX_PROMPTS, MAX_REQUESTS, MAX_SESSION_ID_LEN, MAX_SIG_ALGS_LEN,
    MAX_USER_NAME_LEN, PasswordAnswer, msg,
};
use proptest::prelude::*;

fn fresh() -> Authenticator {
    Authenticator::new(USER, &SESSION_ID, true).unwrap()
}

fn accepted() -> Authenticator {
    let mut auth = fresh();
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    auth
}

fn kind(result: fsfast_ssh::Result<Event<'_>>) -> ErrorKind {
    result.unwrap_err().kind()
}

// spec: RFC4252:1:1 RFC4250:4.7:1
// RFC 4252, 1: "The 'service name' for this protocol is "ssh-userauth"."
// RFC 4253, 10 gives the layout: byte 5, string service name; the accept is
// byte 6 and the same string.
#[test]
fn the_service_request_names_ssh_userauth_and_only_its_accept_is_taken() {
    let mut auth = fresh();
    assert!(!auth.is_ready());
    assert_eq!(
        auth.service_request().unwrap(),
        b"\x05\0\0\0\x0cssh-userauth"
    );
    // Sent once.
    assert_eq!(
        auth.service_request().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    // No request before the accept.
    assert_eq!(
        auth.request_none().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        auth.receive(&service_accept()).unwrap(),
        Event::ServiceAccepted
    );
    assert!(auth.is_ready());

    // An accept for another service, with bytes after the name, or
    // without a request, is a protocol error.
    let mut other = fresh();
    other.service_request().unwrap();
    assert_eq!(
        kind(other.receive(&cat(&[&[6], &string(b"ssh-connection")]))),
        ErrorKind::InvalidPeerValue
    );
    let mut trailing = fresh();
    trailing.service_request().unwrap();
    assert_eq!(
        kind(trailing.receive(&cat(&[&service_accept(), &[0]]))),
        ErrorKind::Malformed
    );
    let mut early = fresh();
    assert_eq!(
        kind(early.receive(&service_accept())),
        ErrorKind::InvalidPeerValue
    );
    let mut twice = accepted();
    assert_eq!(
        kind(twice.receive(&service_accept())),
        ErrorKind::InvalidPeerValue
    );
}

// spec: RFC4252:4:3 RFC4252:5:2 RFC4252:5:3 RFC4252:5:4 RFC4252:5:5 RFC4252:5:6 RFC4252:5.2:1 RFC4252:5:26 RFC4252:6:5 RFC4254:1:1
// RFC 4252, 5: "byte SSH_MSG_USERAUTH_REQUEST, string user name in
// ISO-10646 UTF-8 encoding, string service name in US-ASCII, string method
// name in US-ASCII, .... method specific fields"; 5.2: the "none" request
// has no method specific fields. The user name goes out byte for byte.
#[test]
fn the_none_request_is_the_head_and_nothing_more() {
    let user = "zoë/Ω";
    let mut auth = Authenticator::new(user, &SESSION_ID, true).unwrap();
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    let sent = auth.request_none().unwrap();
    let expected = cat(&[
        &[50],
        &[0, 0, 0, 7],
        "zoë/Ω".as_bytes(),
        &[0, 0, 0, 14],
        b"ssh-connection",
        &[0, 0, 0, 4],
        b"none",
    ]);
    assert_eq!(sent, expected);
    assert_eq!(msg::USERAUTH_REQUEST, 50);
    assert_eq!(auth.requests_sent(), 1);
}

// spec: RFC4252:4:6 RFC4252:5.1:2 RFC4252:5.1:3 RFC4252:5.1:4 RFC4252:6:6 RFC4252:5:27 RFC4252:5.1:7
// RFC 4252, 5.1: "byte SSH_MSG_USERAUTH_FAILURE, name-list authentications
// that can continue, boolean partial success". The list replaces the
// previous one; names we do not implement are kept; an empty list is valid;
// any non-zero byte is TRUE (RFC 4251, 5).
#[test]
fn a_failure_gives_the_methods_that_can_continue() {
    let mut auth = accepted();
    assert!(auth.methods().is_none());
    auth.request_none().unwrap();
    assert_eq!(
        auth.receive(&failure(
            "publickey,gssapi-with-mic,hostbased,password",
            false
        ))
        .unwrap(),
        Event::Failure {
            partial_success: false
        }
    );
    let methods = auth.methods().unwrap();
    assert_eq!(
        methods.to_string(),
        "publickey,gssapi-with-mic,hostbased,password"
    );
    assert!(auth.allows("publickey") && auth.allows("password"));
    assert!(!auth.allows("keyboard-interactive") && !auth.allows("public"));
    assert_eq!(msg::USERAUTH_FAILURE, 51);

    // The next failure replaces the list; 0x02 is TRUE.
    auth.request_password(b"pw").unwrap();
    let partial = cat(&[&[51], &string(b"keyboard-interactive"), &[2]]);
    assert_eq!(
        auth.receive(&partial).unwrap(),
        Event::Failure {
            partial_success: true
        }
    );
    assert!(!auth.allows("password") && auth.allows("keyboard-interactive"));

    // An empty list: nothing can continue.
    auth.request_keyboard_interactive().unwrap();
    auth.receive(&failure("", false)).unwrap();
    assert!(auth.methods().unwrap().is_empty());
    assert_eq!(
        auth.request_password(b"pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

// spec: RFC4252:5.1:2
// RFC 4252, 5.1: the failure message is exactly a name-list and a boolean.
// Bytes after the boolean, a missing boolean, an empty name and a name that
// is not printable US-ASCII (RFC 4251, 6) are protocol errors.
#[test]
fn a_failure_that_is_not_a_name_list_and_a_boolean_is_refused() {
    for bad in [
        cat(&[&failure("password", false), &[0]]),
        cat(&[&[51], &string(b"password")]),
        cat(&[&[51], &string(b"password,,publickey"), &[0]]),
        cat(&[&[51], &string(b"pass word"), &[0]]),
        cat(&[&[51], &string(b"p\xc3\xa4ss"), &[0]]),
        vec![51],
    ] {
        let mut auth = accepted();
        auth.request_none().unwrap();
        assert_eq!(kind(auth.receive(&bad)), ErrorKind::Malformed, "{bad:?}");
        // Nothing is accepted after a protocol error.
        assert!(auth.receive(SUCCESS).is_err());
        assert!(auth.request_none().is_err());
    }
}

// spec: RFC4252:5:18 RFC4252:5.1:5
// RFC 4252, 5: "While there is usually little point for clients to send
// requests that the server does not list as acceptable"; 5.1: the list
// holds the methods "that may productively continue the authentication
// dialog". With a server that lists only "password" no "publickey" request
// is written, and after a new list a method that is gone is not tried.
#[test]
fn a_request_is_only_written_for_a_listed_method() {
    let mut auth = ready("password");
    let before = auth.requests_sent();
    assert_eq!(
        auth.query_publickey("ssh-ed25519", BLOB)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        auth.request_keyboard_interactive().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let request = auth.signature_request("ssh-ed25519", BLOB).unwrap();
    assert_eq!(
        auth.request_publickey(
            &request,
            &cat(&[&string(b"ssh-ed25519"), &string(&[0; 64])])
        )
        .unwrap_err()
        .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(auth.requests_sent(), before);
    assert!(auth.is_ready());

    // "none" is the probe: first, and once.
    assert_eq!(
        auth.request_none().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );

    // A method that appears only now may be used; one that is gone may not.
    auth.request_password(b"pw").unwrap();
    auth.receive(&failure("publickey", true)).unwrap();
    assert!(auth.request_password(b"pw").is_err());
    auth.query_publickey("ssh-ed25519", BLOB).unwrap();
}

// spec: RFC4252:5.1:14 RFC4252:5.1:17
// RFC 4252, 5.1: "A client MUST NOT send a subsequent request if it has not
// received a response from the server for a previous request." The MAY of
// the same paragraph (several requests without waiting) is not taken. A
// banner is not the response.
#[test]
fn at_most_one_request_is_outstanding() {
    let mut auth = ready("publickey,password,keyboard-interactive");
    auth.request_password(b"pw").unwrap();
    for _ in 0..2 {
        assert!(!auth.is_ready());
        assert!(auth.request_password(b"pw").is_err());
        assert!(auth.query_publickey("ssh-ed25519", BLOB).is_err());
        assert!(auth.request_keyboard_interactive().is_err());
        auth.receive(&banner(b"hello")).unwrap();
    }
    assert_eq!(auth.requests_sent(), 2);
    auth.receive(&failure("password", false)).unwrap();
    auth.request_password(b"pw").unwrap();
    assert_eq!(auth.requests_sent(), 3);
}

// spec: RFC4252:5.1:12 RFC4252:6:7
// RFC 4252, 5.1: "byte SSH_MSG_USERAUTH_SUCCESS" answers an authentication
// request. One that answers no request (before the service is accepted,
// before the first request, after a failure, after PK_OK, while an
// INFO_REQUEST awaits our response, in answer to a key query that carried
// no signature) or that has a body is a protocol error.
#[test]
fn success_is_only_accepted_as_the_answer_to_a_request() {
    assert_eq!(msg::USERAUTH_SUCCESS, 52);
    // Accepted: after "none", a signed key, a password, an info response.
    let mut none = accepted();
    none.request_none().unwrap();
    assert_eq!(none.receive(SUCCESS).unwrap(), Event::Success);
    assert!(none.is_authenticated());

    let mut password = ready("password");
    password.request_password(b"pw").unwrap();
    assert_eq!(password.receive(SUCCESS).unwrap(), Event::Success);

    let mut kbd = ready("keyboard-interactive");
    kbd.request_keyboard_interactive().unwrap();
    kbd.receive(&info_request(b"", b"", &[])).unwrap();
    kbd.respond_info(&[]).unwrap();
    assert_eq!(kbd.receive(SUCCESS).unwrap(), Event::Success);

    // Refused.
    let mut start = fresh();
    assert_eq!(kind(start.receive(SUCCESS)), ErrorKind::InvalidPeerValue);

    let mut requested = fresh();
    requested.service_request().unwrap();
    assert_eq!(
        kind(requested.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );

    let mut no_request = accepted();
    assert_eq!(
        kind(no_request.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );
    assert!(!no_request.is_authenticated());

    let mut after_failure = ready("password");
    assert_eq!(
        kind(after_failure.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );

    let mut query = ready("publickey");
    query.query_publickey("ssh-ed25519", BLOB).unwrap();
    assert_eq!(kind(query.receive(SUCCESS)), ErrorKind::InvalidPeerValue);

    let mut after_pk_ok = ready("publickey");
    after_pk_ok.query_publickey("ssh-ed25519", BLOB).unwrap();
    after_pk_ok
        .receive(&two_strings_60(b"ssh-ed25519", BLOB))
        .unwrap();
    assert_eq!(
        kind(after_pk_ok.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );

    let mut unanswered = ready("keyboard-interactive");
    unanswered.request_keyboard_interactive().unwrap();
    unanswered
        .receive(&info_request(b"", b"", &[(b"Password: ", false)]))
        .unwrap();
    assert_eq!(
        kind(unanswered.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );

    let mut after_change_request = ready("password");
    after_change_request.request_password(b"pw").unwrap();
    after_change_request
        .receive(&two_strings_60(b"expired", b""))
        .unwrap();
    assert_eq!(
        kind(after_change_request.receive(SUCCESS)),
        ErrorKind::InvalidPeerValue
    );

    let mut body = ready("password");
    body.request_password(b"pw").unwrap();
    assert_eq!(kind(body.receive(&[52, 0])), ErrorKind::Malformed);
    assert!(!body.is_authenticated());
}

// spec: RFC4252:5.3:1
// RFC 4252, 5.3: "Authentication is complete when the server has responded
// with SSH_MSG_USERAUTH_SUCCESS." Afterwards messages 50 to 79 are dropped
// and change nothing, and no request is written.
#[test]
fn nothing_restarts_authentication_after_success() {
    let mut auth = ready("password");
    auth.request_password(b"pw").unwrap();
    auth.receive(SUCCESS).unwrap();
    for late in [
        failure("password", false),
        SUCCESS.to_vec(),
        banner(b"late"),
        two_strings_60(b"a", b"b"),
        vec![79],
    ] {
        assert_eq!(auth.receive(&late).unwrap(), Event::Ignored);
        assert!(auth.is_authenticated());
    }
    assert!(auth.request_password(b"pw").is_err());
    assert!(auth.request_none().is_err());
    assert!(auth.service_request().is_err());
    // A connection protocol message is not ours to take: the driver that
    // hands us one gets an error, and the login it has is not undone by
    // it. Neither by an empty payload.
    for misrouted in [&[80][..], &[94, 0, 0, 0, 0], &[6], &[21], &[]] {
        assert!(auth.receive(misrouted).is_err(), "{misrouted:?}");
        assert!(auth.is_authenticated(), "{misrouted:?}");
        // And the machine still works as before.
        assert_eq!(auth.receive(&banner(b"late")).unwrap(), Event::Ignored);
    }
}

// spec: RFC4252:5.1:13 RFC4252:5:7
// RFC 4252, 5.1: success "is not sent after each step in a multi-method
// authentication sequence, but only when the authentication is complete":
// a step that worked is a failure with partial success. 5: "The 'user
// name' and 'service name' are repeated in every new authentication
// attempt, and MAY change": ours never change.
#[test]
fn partial_success_continues_with_the_listed_methods() {
    let mut auth = ready("publickey");
    let mut sent = Vec::new();
    let request = auth.signature_request("ssh-ed25519", BLOB).unwrap();
    let signature = cat(&[&string(b"ssh-ed25519"), &string(&[7; 64])]);
    sent.push(auth.request_publickey(&request, &signature).unwrap());
    assert_eq!(
        auth.receive(&failure("password", true)).unwrap(),
        Event::Failure {
            partial_success: true
        }
    );
    assert!(!auth.is_authenticated());
    sent.push(auth.request_password(b"pw").unwrap().to_vec());
    assert_eq!(
        auth.receive(&failure("keyboard-interactive", true))
            .unwrap(),
        Event::Failure {
            partial_success: true
        }
    );
    sent.push(auth.request_keyboard_interactive().unwrap());
    auth.receive(&info_request(b"", b"", &[])).unwrap();
    auth.respond_info(&[]).unwrap();
    assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);

    let common = cat(&[&[50], &string(USER.as_bytes()), &string(b"ssh-connection")]);
    for request in &sent {
        assert!(request.starts_with(&common), "{request:?}");
    }
    assert_eq!(auth.requests_sent(), 4);
}

// spec: RFC4252:5.4:1 RFC4252:5.4:2 RFC4252:5.4:3 RFC4252:5.4:4 RFC4252:6:8
// RFC 4252, 5.4: "The SSH server may send an SSH_MSG_USERAUTH_BANNER message
// at any time after this authentication protocol starts and before
// authentication is successful": "byte SSH_MSG_USERAUTH_BANNER, string
// message, string language tag". It never disturbs the exchange it falls
// into; the message is handed out as the server's bytes.
#[test]
fn banners_are_accepted_between_any_two_messages_before_success() {
    assert_eq!(msg::USERAUTH_BANNER, 53);
    let mut auth = accepted();
    let two_lines = b"Authorised use only\r\nsecond line \xff\x1b[2J";
    assert_eq!(
        auth.receive(&banner(two_lines)).unwrap(),
        Event::Banner {
            message: two_lines,
            language: b"en"
        }
    );
    auth.request_none().unwrap();
    auth.receive(&banner(b"before the none answer")).unwrap();
    auth.receive(&failure("keyboard-interactive,publickey", false))
        .unwrap();
    auth.receive(&banner(b"between requests")).unwrap();

    auth.query_publickey("ssh-ed25519", BLOB).unwrap();
    auth.receive(&banner(b"during a query")).unwrap();
    assert_eq!(
        auth.receive(&two_strings_60(b"ssh-ed25519", BLOB)).unwrap(),
        Event::PublicKeyOk
    );

    auth.request_keyboard_interactive().unwrap();
    auth.receive(&banner(b"before the info request")).unwrap();
    auth.receive(&info_request(b"", b"", &[(b"Password: ", false)]))
        .unwrap();
    auth.receive(&banner(b"while we think")).unwrap();
    auth.respond_info(&[b"pw"]).unwrap();
    auth.receive(&banner(b"before success")).unwrap();
    assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);

    // Before the service is accepted the protocol has not started.
    let mut early = fresh();
    early.service_request().unwrap();
    assert_eq!(
        kind(early.receive(&banner(b"too early"))),
        ErrorKind::InvalidPeerValue
    );

    // Malformed: one string only, bytes after the language tag.
    for bad in [
        cat(&[&[53], &string(b"only the message")]),
        cat(&[&banner(b"x"), &[0]]),
    ] {
        let mut auth = accepted();
        assert_eq!(kind(auth.receive(&bad)), ErrorKind::Malformed);
    }
}

// spec: none
// Our own bound (RFC 4252 names none): MAX_BANNERS banners are accepted,
// one more is a protocol error, so a server cannot keep a client busy with
// banners for ever.
#[test]
fn the_number_of_banners_is_bounded() {
    let mut auth = accepted();
    for _ in 0..MAX_BANNERS {
        auth.receive(&banner(b"again")).unwrap();
    }
    assert_eq!(
        kind(auth.receive(&banner(b"again"))),
        ErrorKind::InvalidPeerValue
    );
}

// spec: RFC4252:5:20 RFC4252:6:11 RFC4252:6:9 RFC4252:7:17 RFC4252:7:29 RFC4252:8:26 RFC4256:5:1 RFC4250:4.1.3:3
// RFC 4252, 6: "Different authentication methods reuse the same message
// numbers"; the range 60 to 79 is "reserved for method-specific messages".
// Message 60 is read as the message of the outstanding request's method;
// for a method that defines none, and for 62 to 79, it is a protocol error.
#[test]
fn message_60_means_what_the_outstanding_method_defines() {
    assert_eq!(msg::USERAUTH_PK_OK, 60);
    assert_eq!(msg::USERAUTH_PASSWD_CHANGEREQ, 60);
    assert_eq!(msg::USERAUTH_INFO_REQUEST, 60);
    let pk_ok = two_strings_60(b"ssh-ed25519", BLOB);
    let info = info_request(b"name", b"instruction", &[(b"Password: ", false)]);
    let methods = "publickey,password,keyboard-interactive";

    // The same two strings are PK_OK for a query ...
    let mut query = ready(methods);
    query.query_publickey("ssh-ed25519", BLOB).unwrap();
    assert_eq!(query.receive(&pk_ok).unwrap(), Event::PublicKeyOk);
    // ... and a password change request for a password.
    let mut password = ready(methods);
    password.request_password(b"pw").unwrap();
    assert_eq!(
        password.receive(&pk_ok).unwrap(),
        Event::PasswordChangeRequested {
            prompt: b"ssh-ed25519",
            language: BLOB
        }
    );
    // An info request is one only for keyboard-interactive.
    let mut kbd = ready(methods);
    kbd.request_keyboard_interactive().unwrap();
    assert!(matches!(kbd.receive(&info).unwrap(), Event::InfoRequest(_)));
    let mut query = ready(methods);
    query.query_publickey("ssh-ed25519", BLOB).unwrap();
    assert_eq!(kind(query.receive(&info)), ErrorKind::Malformed);
    let mut password = ready(methods);
    password.request_password(b"pw").unwrap();
    assert_eq!(kind(password.receive(&info)), ErrorKind::Malformed);
    // Two strings are not an info request.
    let mut kbd = ready(methods);
    kbd.request_keyboard_interactive().unwrap();
    assert_eq!(kind(kbd.receive(&pk_ok)), ErrorKind::Malformed);

    // "none" and the signed "publickey" request define no message 60.
    let mut none = accepted();
    none.request_none().unwrap();
    assert_eq!(kind(none.receive(&pk_ok)), ErrorKind::InvalidPeerValue);
    let mut signed = ready(methods);
    let request = signed.signature_request("ssh-ed25519", BLOB).unwrap();
    let signature = cat(&[&string(b"ssh-ed25519"), &string(&[7; 64])]);
    signed.request_publickey(&request, &signature).unwrap();
    assert_eq!(kind(signed.receive(&pk_ok)), ErrorKind::InvalidPeerValue);
    // No request outstanding at all.
    let mut idle = ready(methods);
    assert_eq!(kind(idle.receive(&pk_ok)), ErrorKind::InvalidPeerValue);

    // 62 to 79 are used by no method of ours.
    for number in 62..=79u8 {
        let mut auth = ready(methods);
        auth.request_password(b"pw").unwrap();
        assert_eq!(
            kind(auth.receive(&[number, 0, 0, 0, 0])),
            ErrorKind::InvalidPeerValue
        );
    }
}

// spec: RFC4252:6:1 RFC4252:6:2 RFC4252:6:10 RFC4256:5:2 RFC4254:11:1
// RFC 4252, 6: "All message numbers used by this authentication protocol
// are in the range from 50 to 79"; of the numbers from 80: "receiving one
// of them before authentication is complete is an error". "These messages
// are only sent by the server (client sends only SSH_MSG_USERAUTH_REQUEST
// messages)": a request (50) or an info response (61) from the server is
// an error as well.
#[test]
fn messages_that_a_server_may_not_send_during_authentication_are_errors() {
    assert_eq!(msg::USERAUTH_INFO_RESPONSE, 61);
    let global_request = cat(&[&[80], &string(b"hostkeys-00@openssh.com"), &[0]]);
    let channel_data = cat(&[&[94], &u32be(0), &string(b"data")]);
    for bad in [
        global_request,
        channel_data,
        vec![90],
        vec![100],
        vec![255],
        head(USER, "none"),
        cat(&[&[61], &u32be(0)]),
        vec![5],
        vec![0],
    ] {
        let mut auth = ready("password");
        auth.request_password(b"pw").unwrap();
        assert_eq!(
            kind(auth.receive(&bad)),
            ErrorKind::InvalidPeerValue,
            "{bad:?}"
        );
        assert!(!auth.is_authenticated());
    }
    let mut auth = ready("password");
    assert_eq!(kind(auth.receive(&[])), ErrorKind::Malformed);
}

// spec: RFC4252:7:8 RFC4252:7:9 RFC4252:7:10 RFC4252:7:11 RFC4252:7:18 RFC4252:7:19 OPENSSH-PROTOCOL:3.1:1 OPENSSH-PROTOCOL:3.1:2
// RFC 4252, 7: the query is "byte SSH_MSG_USERAUTH_REQUEST, string user
// name, string service name, string "publickey", boolean FALSE, string
// public key algorithm name, string public key blob"; the answer repeats
// "public key algorithm name from the request" and "public key blob from
// the request". A PK_OK for another algorithm or key is not an acceptance.
// The method name is "publickey", never OpenSSH's host-bound variant.
#[test]
fn the_key_query_and_its_answer() {
    let mut auth = ready("publickey");
    let sent = auth.query_publickey("ecdsa-sha2-nistp256", BLOB).unwrap();
    let expected = cat(&[
        &[50],
        &string(b"fsfast"),
        &string(b"ssh-connection"),
        &string(b"publickey"),
        &[0],
        &string(b"ecdsa-sha2-nistp256"),
        &string(BLOB),
    ]);
    assert_eq!(sent, expected);
    assert_eq!(
        auth.receive(&two_strings_60(b"ecdsa-sha2-nistp256", BLOB))
            .unwrap(),
        Event::PublicKeyOk
    );
    assert!(auth.is_ready());

    let mut other_blob = BLOB.to_vec();
    *other_blob.last_mut().unwrap() ^= 1;
    let mismatches: [(&[u8], &[u8]); 3] = [
        (b"ecdsa-sha2-nistp384", BLOB),
        (b"ecdsa-sha2-nistp256", &other_blob),
        (b"", b""),
    ];
    for (algorithm, blob) in mismatches {
        let mut auth = ready("publickey");
        auth.query_publickey("ecdsa-sha2-nistp256", BLOB).unwrap();
        assert_eq!(
            auth.receive(&two_strings_60(algorithm, blob)).unwrap(),
            Event::PublicKeyOkMismatch
        );
        // The query was answered: the next key may be offered.
        auth.query_publickey("ssh-ed25519", BLOB).unwrap();
    }

    // A PK_OK with a third field or a missing blob is malformed.
    for bad in [
        cat(&[&two_strings_60(b"ecdsa-sha2-nistp256", BLOB), &[0]]),
        cat(&[&[60], &string(b"ecdsa-sha2-nistp256")]),
    ] {
        let mut auth = ready("publickey");
        auth.query_publickey("ecdsa-sha2-nistp256", BLOB).unwrap();
        assert_eq!(kind(auth.receive(&bad)), ErrorKind::Malformed);
    }
}

// spec: RFC4252:7:18 RFC4252:7:19
// RFC 4252, 7: the answer holds the "public key algorithm name from the
// request" and the "public key blob from the request". Servers exist that
// answer an "rsa-sha2-512" query with the key's type, "ssh-rsa". OpenSSH's
// client (sshconnect2.c, input_userauth_pk_ok, V_10_0_P2) takes that: it
// asks that the name be one of the type of the key in the blob
// (sshkey_type_from_name gives KEY_RSA for all three RSA names) and that
// the blob be a key it offered, and then signs with the algorithm of its
// own choice. So do we: the blob must be the query's byte for byte, the
// name may be any of the three RSA names when the query's is one, and what
// is signed afterwards names the algorithm we asked for, never the
// answer's.
#[test]
fn a_pk_ok_may_name_another_rsa_algorithm_for_the_same_key() {
    const RSA: [&str; 3] = ["ssh-rsa", "rsa-sha2-256", "rsa-sha2-512"];
    for asked in ["rsa-sha2-256", "rsa-sha2-512"] {
        for answered in RSA {
            let mut auth = ready("publickey");
            auth.query_publickey(asked, BLOB).unwrap();
            assert_eq!(
                auth.receive(&two_strings_60(answered.as_bytes(), BLOB))
                    .unwrap(),
                Event::PublicKeyOk,
                "{asked} answered with {answered}"
            );
            // The machine holds no algorithm from the answer: the request
            // that follows is the one the caller builds, and without the
            // option ssh-rsa cannot even be asked for.
            let request = auth.signature_request(asked, BLOB).unwrap();
            assert_eq!(request.algorithm(), asked);
            assert_eq!(
                auth.signature_request("ssh-rsa", BLOB).unwrap_err().kind(),
                ErrorKind::Unsupported
            );
        }
    }
    // With SHA-1 signatures allowed, a query for ssh-rsa answered with a
    // SHA-2 name is the same case.
    let mut auth = ready("publickey");
    auth.set_allow_ssh_rsa_sha1(true);
    auth.query_publickey("ssh-rsa", BLOB).unwrap();
    assert_eq!(
        auth.receive(&two_strings_60(b"rsa-sha2-256", BLOB))
            .unwrap(),
        Event::PublicKeyOk
    );

    // Still a mismatch: another blob under any RSA name, a name of another
    // key type for an RSA query, an RSA name for a query of another type,
    // and names that only look alike.
    let mut other_blob = BLOB.to_vec();
    other_blob[0] ^= 1;
    let mismatches: [(&str, &[u8], &[u8]); 8] = [
        ("rsa-sha2-512", b"ssh-rsa", &other_blob),
        ("rsa-sha2-512", b"rsa-sha2-512", &other_blob),
        ("rsa-sha2-512", b"ssh-ed25519", BLOB),
        ("rsa-sha2-512", b"ssh-rsa-cert-v01@openssh.com", BLOB),
        ("rsa-sha2-512", b"rsa-sha2-384", BLOB),
        ("rsa-sha2-512", b"SSH-RSA", BLOB),
        ("ssh-ed25519", b"ssh-rsa", BLOB),
        ("ecdsa-sha2-nistp256", b"rsa-sha2-256", BLOB),
    ];
    for (asked, answered, blob) in mismatches {
        let mut auth = ready("publickey");
        auth.query_publickey(asked, BLOB).unwrap();
        assert_eq!(
            auth.receive(&two_strings_60(answered, blob)).unwrap(),
            Event::PublicKeyOkMismatch,
            "{asked} answered with {:?}",
            String::from_utf8_lossy(answered)
        );
    }
}

// spec: RFC4252:8:1 RFC4252:8:4 RFC4252:8:5 RFC4252:8:6 RFC4252:5:24 RFC4252:8:3
// RFC 4252, 8: "byte SSH_MSG_USERAUTH_REQUEST, string user name, string
// service name, string "password", boolean FALSE, string plaintext
// password in ISO-10646 UTF-8 encoding". The password's bytes go out
// unchanged; an empty password is a password.
#[test]
fn the_password_request() {
    let password = "pässwörd ✓";
    let mut auth = ready("password");
    let sent = auth.request_password(password.as_bytes()).unwrap();
    let expected = cat(&[
        &[50],
        &string(b"fsfast"),
        &string(b"ssh-connection"),
        &string(b"password"),
        &[0],
        &[0, 0, 0, 14],
        password.as_bytes(),
    ]);
    assert_eq!(*sent, expected);
    // Written into a buffer of exactly this size: it never reallocated.
    assert_eq!(sent.capacity(), sent.len());

    let mut auth = ready("password");
    let sent = auth.request_password(b"").unwrap();
    assert!(sent.ends_with(&cat(&[&string(b"password"), &[0], &[0, 0, 0, 0]])));
}

// spec: RFC4252:8:16 RFC4252:8:17 RFC4252:8:18 RFC4252:8:19 RFC4252:8:20 RFC4252:8:21 RFC4252:8:22 RFC4252:8:23 RFC4252:8:13 RFC4252:5:21 RFC4252:5.1:16
// RFC 4252, 8: "byte SSH_MSG_USERAUTH_PASSWD_CHANGEREQ, string prompt,
// string language tag"; "the client MAY continue with a different
// authentication method, or request a new password from the user and retry
// password authentication": we take the first alternative and never send
// the message with boolean TRUE. 5: "the client MAY at any time continue
// with a new SSH_MSG_USERAUTH_REQUEST message"; 5.1: that request aborts
// the pending one.
#[test]
fn a_password_change_request_ends_the_password_attempt() {
    let mut auth = ready("password,keyboard-interactive");
    let mut sent = vec![auth.request_password(b"old").unwrap().to_vec()];
    assert_eq!(
        auth.receive(&two_strings_60(b"Your password has expired\x07", b"en"))
            .unwrap(),
        Event::PasswordChangeRequested {
            prompt: b"Your password has expired\x07",
            language: b"en"
        }
    );
    // No answer is owed: another method may follow at once.
    assert!(auth.is_ready());
    sent.push(auth.request_keyboard_interactive().unwrap());
    auth.receive(&failure("password", false)).unwrap();
    sent.push(auth.request_password(b"old").unwrap().to_vec());

    // Every "password" request ever written has boolean FALSE and exactly
    // one string after it.
    let password_head = cat(&[&head(USER, "password"), &[0]]);
    for request in sent
        .iter()
        .filter(|r| r.starts_with(&head(USER, "password")))
    {
        assert!(request.starts_with(&password_head));
        assert_eq!(request.len(), password_head.len() + 4 + 3);
    }

    // Malformed change requests.
    for bad in [
        cat(&[&[60], &string(b"prompt")]),
        cat(&[&two_strings_60(b"prompt", b"en"), &[1]]),
    ] {
        let mut auth = ready("password");
        auth.request_password(b"old").unwrap();
        assert_eq!(kind(auth.receive(&bad)), ErrorKind::Malformed);
    }
}

// spec: RFC4252:1:3 RFC4252:8:11 RFC4252:8:12 RFC4256:6:1 RFC4251:9.4.1:1
// RFC 4252, 8: "Both the server and the client should check whether the
// underlying transport layer provides confidentiality"; "If no
// confidentiality is provided ("none" cipher), password authentication
// SHOULD be disabled." RFC 4256, 6 says the same of keyboard-interactive.
// Without an encrypting transport no password request, no
// keyboard-interactive request and no response is written.
#[test]
fn no_password_leaves_without_confidentiality() {
    let mut auth = Authenticator::new(USER, &SESSION_ID, false).unwrap();
    assert!(!auth.is_confidential());
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    auth.request_none().unwrap();
    auth.receive(&failure("publickey,password,keyboard-interactive", false))
        .unwrap();
    let before = auth.requests_sent();
    let error = auth.request_password(b"secret-pw").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.message().contains("not encrypted"));
    assert!(!error.message().contains("secret-pw"));
    assert!(auth.request_keyboard_interactive().is_err());
    assert_eq!(auth.requests_sent(), before);
    // Public keys need no confidentiality.
    auth.query_publickey("ssh-ed25519", BLOB).unwrap();
}

// spec: RFC4256:1:1 RFC4256:3:1 RFC4256:3.1:1 RFC4256:3.1:2 RFC4256:3.1:3 RFC4256:3.1:4 RFC4256:3.1:5 RFC4256:3.1:6 RFC4256:3.1:7 RFC4256:3.1:11 RFC4256:3.1:12 RFC4256:3.1:13
// RFC 4256, 3.1: "byte SSH_MSG_USERAUTH_REQUEST, string user name, string
// service name, string "keyboard-interactive", string language tag, string
// submethods"; "The language tag is deprecated and SHOULD be the empty
// string"; submethods: "Otherwise, it MUST send the empty string." The
// layout is the first example of section 4 (user "user23"), except that the
// example's service name "ssh-userauth" is a slip of the text: RFC 4252, 5
// makes it the service to start, "ssh-connection".
#[test]
fn the_keyboard_interactive_request() {
    let mut auth = Authenticator::new("user23", &SESSION_ID, true).unwrap();
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    auth.request_none().unwrap();
    auth.receive(&failure("keyboard-interactive", false))
        .unwrap();
    // An info response is never the first message of the exchange.
    assert!(auth.respond_info(&[]).is_err());
    let sent = auth.request_keyboard_interactive().unwrap();
    let expected = cat(&[
        &[50],
        &string(b"user23"),
        &string(b"ssh-connection"),
        &string(b"keyboard-interactive"),
        &string(b""),
        &string(b""),
    ]);
    assert_eq!(sent, expected);
    // The request carries no secret and ends with eight zero bytes.
    assert!(sent.ends_with(&[0; 8]));
}

// spec: RFC4256:3.2:3 RFC4256:3.2:4 RFC4256:3.2:5 RFC4256:3.2:6 RFC4256:3.2:7 RFC4256:3.2:8 RFC4256:3.2:9 RFC4256:3.2:10 RFC4256:3.4:1 RFC4256:3.4:2 RFC4256:3.4:3 RFC4256:3.4:4 RFC4256:3.4:5 RFC4256:4:1
// RFC 4256, 4, first example: the info request "CRYPTOCard
// Authentication" with one prompt that echoes, and the response "byte
// SSH_MSG_USERAUTH_INFO_RESPONSE, int 1, string "6d757575"", byte for byte.
#[test]
fn the_first_example_of_rfc_4256() {
    let request = cat(&[
        &[60],
        &[0, 0, 0, 25],
        b"CRYPTOCard Authentication",
        &[0, 0, 0, 27],
        b"The challenge is '14315716'",
        &[0, 0, 0, 5],
        b"en-US",
        &[0, 0, 0, 1],
        &[0, 0, 0, 10],
        b"Response: ",
        &[1],
    ]);
    let mut auth = ready("keyboard-interactive");
    auth.request_keyboard_interactive().unwrap();
    let Event::InfoRequest(info) = auth.receive(&request).unwrap() else {
        panic!("not an info request");
    };
    assert_eq!(info.name, b"CRYPTOCard Authentication");
    assert_eq!(info.instruction, b"The challenge is '14315716'");
    assert_eq!(info.language, b"en-US");
    assert_eq!(info.prompts.len(), 1);
    assert_eq!(info.prompts[0].text, b"Response: ");
    assert!(info.prompts[0].echo);
    // The password is not the answer to a prompt that echoes.
    assert_eq!(info.password_answer(), PasswordAnswer::RefusedEchoed);

    let response = auth.respond_info(&[b"6d757575"]).unwrap();
    assert_eq!(
        *response,
        cat(&[&[61], &[0, 0, 0, 1], &[0, 0, 0, 8], b"6d757575"])
    );
    assert_eq!(response.capacity(), response.len());
    assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);
}

// spec: RFC4256:3.2:1 RFC4256:3.2:17 RFC4256:3.2:19 RFC4256:3.4:10 RFC4256:3.4:11 RFC4256:3.4:12 RFC4256:3.3:8 RFC4256:4:2
// RFC 4256, 4, second example: four rounds (one prompt, two prompts, no
// prompt, success) with an empty instruction. 3.2: "the client MUST be
// prepared to handle multiple exchanges"; the instruction may be empty and
// "the client MUST be prepared to handle this correctly"; "The num-prompts
// field may be `0'"; 3.4: then "the client MUST send a response message
// with a `0' num-responses field"; "The responses MUST be ordered as the
// prompts were ordered."
#[test]
fn the_second_example_of_rfc_4256() {
    let mut auth = ready("keyboard-interactive");
    auth.request_keyboard_interactive().unwrap();

    let first = info_request(b"Password Authentication", b"", &[(b"Password: ", false)]);
    let Event::InfoRequest(info) = auth.receive(&first).unwrap() else {
        panic!("not an info request");
    };
    assert_eq!(info.instruction, b"");
    assert_eq!(info.password_answer(), PasswordAnswer::Password);
    assert_eq!(
        *auth.respond_info(&[b"password"]).unwrap(),
        cat(&[&[61], &u32be(1), &string(b"password")])
    );

    let second = info_request(
        b"Password Expired",
        b"Your password has expired.\r\nChoose a new one.\nNow.",
        &[
            (b"Enter new password: ", false),
            (b"Enter it again: ", false),
        ],
    );
    let Event::InfoRequest(info) = auth.receive(&second).unwrap() else {
        panic!("not an info request");
    };
    assert_eq!(
        info.instruction,
        b"Your password has expired.\r\nChoose a new one.\nNow."
    );
    assert_eq!(info.prompts.len(), 2);
    assert_eq!(info.prompts[1].text, b"Enter it again: ");
    assert_eq!(info.password_answer(), PasswordAnswer::RefusedSeveral);
    // One response per prompt, in the prompts' order.
    assert!(auth.respond_info(&[b"newpass"]).is_err());
    assert!(auth.respond_info(&[b"a", b"b", b"c"]).is_err());
    assert_eq!(
        *auth.respond_info(&[b"newpass1", b"newpass2"]).unwrap(),
        cat(&[&[61], &u32be(2), &string(b"newpass1"), &string(b"newpass2")])
    );

    let third = info_request(
        b"Password changed",
        b"Password successfully changed for user23.",
        &[],
    );
    assert_eq!(third.len(), 1 + 20 + 45 + 9 + 4);
    let Event::InfoRequest(info) = auth.receive(&third).unwrap() else {
        panic!("not an info request");
    };
    assert!(info.prompts.is_empty());
    assert_eq!(info.password_answer(), PasswordAnswer::NoResponses);
    assert!(auth.respond_info(&[b"unasked"]).is_err());
    assert_eq!(*auth.respond_info(&[]).unwrap(), [61, 0, 0, 0, 0]);
    assert_eq!(auth.receive(SUCCESS).unwrap(), Event::Success);
}

// spec: RFC4256:3.3:14 RFC4256:3.3:18
// RFC 4256, 3.3: "the corresponding echo field indicates whether the user
// input should be echoed as characters are typed"; "Clients MUST also
// accept empty responses from the user and pass them on as empty strings."
// The rule of fsfast-sftp's `kbdint_answers`: the password answers exactly
// one prompt that does not echo, whatever its text; an empty password is
// sent as an empty string.
#[test]
fn the_password_answers_one_hidden_prompt_only() {
    /// The prompts (text, echo) of one request and the expected answer.
    type Case<'a> = (&'a [(&'a [u8], bool)], PasswordAnswer);
    let cases: [Case<'_>; 7] = [
        (&[], PasswordAnswer::NoResponses),
        (&[(b"Password: ", false)], PasswordAnswer::Password),
        (
            &[(b"Mot de passe\xc2\xa0: ", false)],
            PasswordAnswer::Password,
        ),
        (&[(b"", false)], PasswordAnswer::Password),
        (&[(b"Password: ", true)], PasswordAnswer::RefusedEchoed),
        (
            &[(b"Password: ", false), (b"Code: ", false)],
            PasswordAnswer::RefusedSeveral,
        ),
        (
            &[(b"Login: ", true), (b"Password: ", false)],
            PasswordAnswer::RefusedSeveral,
        ),
    ];
    for (prompts, expected) in cases {
        let mut auth = ready("keyboard-interactive,password");
        auth.request_keyboard_interactive().unwrap();
        let payload = info_request(b"", b"", prompts);
        let Event::InfoRequest(info) = auth.receive(&payload).unwrap() else {
            panic!("not an info request");
        };
        assert_eq!(info.password_answer(), expected, "{prompts:?}");
        match expected {
            PasswordAnswer::Password => {
                assert_eq!(
                    *auth.respond_info(&[b""]).unwrap(),
                    [61, 0, 0, 0, 1, 0, 0, 0, 0]
                );
            }
            PasswordAnswer::NoResponses => {
                auth.respond_info(&[]).unwrap();
            }
            _ => {
                // The request stays unanswered; the next method aborts it.
                auth.abandon_info().unwrap();
                assert!(auth.respond_info(&[b"pw"]).is_err());
                auth.request_password(b"pw").unwrap();
            }
        }
    }
}

// spec: RFC4256:3.2:7 RFC4256:3.2:10
// RFC 4256, 3.2: "int num-prompts" and then exactly that many "string
// prompt[n], boolean echo[n]" pairs. A count beyond the pairs present,
// bytes after the last pair, and a huge count in a small packet are
// protocol errors (and no allocation); MAX_PROMPTS is our bound.
#[test]
fn the_prompt_count_must_match_the_prompts() {
    let prompt: (&[u8], bool) = (b"p", false);
    let at_limit = info_request(b"", b"", &vec![prompt; MAX_PROMPTS]);
    let mut auth = ready("keyboard-interactive");
    auth.request_keyboard_interactive().unwrap();
    let Event::InfoRequest(info) = auth.receive(&at_limit).unwrap() else {
        panic!("not an info request");
    };
    assert_eq!(info.prompts.len(), MAX_PROMPTS);

    let over_limit = info_request(b"", b"", &vec![prompt; MAX_PROMPTS + 1]);
    let mut counts_three_has_two = info_request(b"", b"", &[prompt, prompt]);
    counts_three_has_two[1 + 4 + 4 + 9 + 3] = 3;
    let mut counts_one_has_two = info_request(b"", b"", &[prompt, prompt]);
    counts_one_has_two[1 + 4 + 4 + 9 + 3] = 1;
    let huge = cat(&[
        &[60],
        &string(b""),
        &string(b""),
        &string(b""),
        &u32be(u32::MAX),
    ]);
    let no_echo = cat(&[
        &[60],
        &string(b""),
        &string(b""),
        &string(b""),
        &u32be(1),
        &string(b"prompt"),
    ]);
    for bad in [
        over_limit,
        counts_three_has_two,
        counts_one_has_two,
        huge,
        no_echo,
    ] {
        let mut auth = ready("keyboard-interactive");
        auth.request_keyboard_interactive().unwrap();
        assert_eq!(kind(auth.receive(&bad)), ErrorKind::Malformed);
    }
}

// spec: RFC4256:3.2:1
// RFC 4256, 3.2: "the client MUST be prepared to handle multiple
// exchanges"; it names no limit. Ours is MAX_INFO_ROUNDS (16, as today):
// the 16th request is answered, the 17th is not parsed, not answered and
// ends the attempt, and another method may follow.
#[test]
fn the_rounds_of_one_keyboard_interactive_request_are_bounded() {
    assert_eq!(MAX_INFO_ROUNDS, 16);
    let mut auth = ready("keyboard-interactive,password");
    auth.request_keyboard_interactive().unwrap();
    let round = info_request(b"", b"", &[(b"Password: ", false)]);
    for _ in 0..MAX_INFO_ROUNDS {
        assert!(matches!(
            auth.receive(&round).unwrap(),
            Event::InfoRequest(_)
        ));
        auth.respond_info(&[b"pw"]).unwrap();
    }
    assert_eq!(auth.receive(&round).unwrap(), Event::InfoRequestLimit);
    assert!(auth.respond_info(&[b"pw"]).is_err());
    auth.request_password(b"pw").unwrap();
    auth.receive(&failure("keyboard-interactive", false))
        .unwrap();
    // A new request starts a new count.
    auth.request_keyboard_interactive().unwrap();
    assert!(matches!(
        auth.receive(&round).unwrap(),
        Event::InfoRequest(_)
    ));
}

// spec: none
// Our own bounds on what we send and accept (the RFCs name none): each is
// accepted at the limit and refused one above it.
#[test]
fn limits_hold_at_the_limit_and_fail_above_it() {
    // User name.
    assert!(Authenticator::new(&"u".repeat(MAX_USER_NAME_LEN), &SESSION_ID, true).is_ok());
    assert!(Authenticator::new(&"u".repeat(MAX_USER_NAME_LEN + 1), &SESSION_ID, true).is_err());
    // Session identifier: the longest exchange hash, and never empty.
    assert!(Authenticator::new(USER, &[1; MAX_SESSION_ID_LEN], true).is_ok());
    assert!(Authenticator::new(USER, &[1; MAX_SESSION_ID_LEN + 1], true).is_err());
    assert!(Authenticator::new(USER, &[], true).is_err());

    // Password and info response.
    let mut auth = ready("password,keyboard-interactive");
    assert!(
        auth.request_password(&vec![b'p'; MAX_PASSWORD_LEN + 1])
            .is_err()
    );
    assert!(auth.is_ready());
    auth.request_password(&vec![b'p'; MAX_PASSWORD_LEN])
        .unwrap();
    auth.receive(&failure("keyboard-interactive", false))
        .unwrap();
    auth.request_keyboard_interactive().unwrap();
    auth.receive(&info_request(b"", b"", &[(b"p", false)]))
        .unwrap();
    assert!(
        auth.respond_info(&[&vec![b'p'; MAX_PASSWORD_LEN + 1]])
            .is_err()
    );
    auth.respond_info(&[&vec![b'p'; MAX_PASSWORD_LEN]]).unwrap();

    // Key blob and algorithm name.
    let mut auth = ready("publickey");
    assert!(
        auth.query_publickey("ssh-ed25519", &vec![1; MAX_KEY_BLOB_LEN + 1])
            .is_err()
    );
    assert!(auth.query_publickey("ssh-ed25519", &[]).is_err());
    assert!(auth.query_publickey(&"a".repeat(65), BLOB).is_err());
    assert!(auth.query_publickey("", BLOB).is_err());
    assert!(auth.is_ready());
    auth.query_publickey(&"a".repeat(64), &vec![1; MAX_KEY_BLOB_LEN])
        .unwrap();

    // The method list of a failure.
    let mut list = format!("password,{}", "m".repeat(MAX_METHOD_LIST_LEN - 9));
    assert_eq!(list.len(), MAX_METHOD_LIST_LEN);
    let mut auth = accepted();
    auth.request_none().unwrap();
    auth.receive(&failure(&list, false)).unwrap();
    let mut auth = accepted();
    auth.request_none().unwrap();
    list.push_str(",x");
    assert_eq!(
        kind(auth.receive(&failure(&list, false))),
        ErrorKind::Malformed
    );

    // server-sig-algs.
    let mut auth = fresh();
    let mut algs = vec!["a"; MAX_SIG_ALGS_LEN / 2].join(",");
    algs.push('b');
    assert_eq!(algs.len(), MAX_SIG_ALGS_LEN);
    auth.set_server_sig_algs(algs.as_bytes()).unwrap();
    algs.push('c');
    assert!(auth.set_server_sig_algs(algs.as_bytes()).is_err());
}

// spec: none
// Our own bound: MAX_REQUESTS authentication requests per connection, so a
// server that answers everything with "partial success" cannot keep a
// client for ever.
#[test]
fn the_number_of_requests_is_bounded() {
    let mut auth = ready("password");
    while auth.requests_sent() < MAX_REQUESTS {
        auth.request_password(b"pw").unwrap();
        auth.receive(&failure("password", true)).unwrap();
    }
    assert_eq!(
        auth.request_password(b"pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(auth.requests_sent(), MAX_REQUESTS);
}

/// The steps that lead to a state, and a message that the state accepts.
type AcceptingState = (fn() -> Authenticator, Vec<u8>);

/// One valid server message per state that accepts it, with the steps that
/// lead to the state.
fn accepting_states() -> Vec<AcceptingState> {
    fn requested() -> Authenticator {
        let mut auth = fresh();
        auth.service_request().unwrap();
        auth
    }
    fn none_outstanding() -> Authenticator {
        let mut auth = accepted();
        auth.request_none().unwrap();
        auth
    }
    fn query_outstanding() -> Authenticator {
        let mut auth = ready("publickey");
        auth.query_publickey("ssh-ed25519", BLOB).unwrap();
        auth
    }
    fn password_outstanding() -> Authenticator {
        let mut auth = ready("password");
        auth.request_password(b"pw").unwrap();
        auth
    }
    fn kbd_outstanding() -> Authenticator {
        let mut auth = ready("keyboard-interactive");
        auth.request_keyboard_interactive().unwrap();
        auth
    }
    vec![
        (requested, service_accept()),
        (none_outstanding, failure("publickey,password", true)),
        (none_outstanding, banner(b"a banner")),
        (query_outstanding, two_strings_60(b"ssh-ed25519", BLOB)),
        (password_outstanding, two_strings_60(b"prompt", b"en")),
        (
            kbd_outstanding,
            info_request(b"name", b"instruction", &[(b"one", false), (b"two", true)]),
        ),
    ]
}

// spec: none
// Our own robustness requirement: a message cut off at any byte is a
// protocol error (Malformed), never a panic and never an event, and a
// message with one byte too many is refused as well.
#[test]
fn messages_truncated_at_every_offset_are_refused() {
    for (state, message) in accepting_states() {
        state().receive(&message).unwrap();
        for cut in 0..message.len() {
            let mut auth = state();
            let result = auth.receive(&message[..cut]);
            assert_eq!(
                kind(result),
                ErrorKind::Malformed,
                "{message:?} cut at {cut}"
            );
        }
        let mut longer = message.clone();
        longer.push(0);
        assert_eq!(
            kind(state().receive(&longer)),
            ErrorKind::Malformed,
            "{message:?}"
        );
    }
}

proptest! {
    // spec: none
    // Our own robustness requirement: no payload makes the machine panic in
    // any state; an error is final; success is reported only for the one
    // byte 52 and only while a request that can succeed is outstanding.
    #[test]
    fn arbitrary_payloads_never_panic(
        state in 0usize..7,
        number in prop_oneof![Just(6u8), 50u8..62, any::<u8>()],
        body in proptest::collection::vec(any::<u8>(), 0..80),
        second in proptest::collection::vec(any::<u8>(), 0..40),
    ) {
        let states = accepting_states();
        let mut auth = match states.get(state) {
            Some((make, _)) => make(),
            None => ready("publickey,password,keyboard-interactive"),
        };
        let may_succeed = !auth.is_ready() && state != 0 && state != 3 && state != 6;
        let mut payload = vec![number];
        payload.extend_from_slice(&body);
        match auth.receive(&payload) {
            Ok(Event::Success) => {
                prop_assert!(may_succeed);
                prop_assert_eq!(&payload, &vec![52u8]);
                prop_assert!(auth.is_authenticated());
            }
            Ok(_) => prop_assert!(!auth.is_authenticated()),
            Err(_) => {
                prop_assert!(!auth.is_authenticated());
                prop_assert!(auth.receive(&second).is_err());
                prop_assert!(auth.receive(&[52]).is_err());
            }
        }
        let _ = auth.receive(&second);
    }

    // spec: none
    // Our own robustness requirement: an info request made of arbitrary
    // fields either parses to exactly those fields or is refused.
    #[test]
    fn info_requests_round_trip(
        name in proptest::collection::vec(any::<u8>(), 0..20),
        instruction in proptest::collection::vec(any::<u8>(), 0..40),
        prompts in proptest::collection::vec(
            (proptest::collection::vec(any::<u8>(), 0..12), any::<bool>()), 0..6),
    ) {
        let borrowed: Vec<(&[u8], bool)> =
            prompts.iter().map(|(text, echo)| (text.as_slice(), *echo)).collect();
        let payload = info_request(&name, &instruction, &borrowed);
        let mut auth = ready("keyboard-interactive");
        auth.request_keyboard_interactive().unwrap();
        let Event::InfoRequest(info) = auth.receive(&payload).unwrap() else {
            panic!("not an info request");
        };
        prop_assert_eq!(info.name, name.as_slice());
        prop_assert_eq!(info.instruction, instruction.as_slice());
        let parsed: Vec<(&[u8], bool)> = info.prompts.iter().map(|p| (p.text, p.echo)).collect();
        prop_assert_eq!(parsed, borrowed);
    }
}

// spec: none
// Security review 2026-12-22, note on `Debug`: the session identifier is
// the exchange hash, which the keys are derived from and every signature
// of the user covers; it is not for logs (the brief's rule for secrets:
// never logged, never in an error message). `{:?}` of the authenticator
// shows its length.
#[test]
fn debug_output_does_not_show_the_session_identifier() {
    let id: Vec<u8> = (0..32u8).map(|i| 0xa0 + i).collect();
    let auth = Authenticator::new(USER, &id, true).unwrap();
    for text in [format!("{auth:?}"), format!("{auth:#?}")] {
        // As a list of numbers (what `Vec<u8>` prints) and as hex.
        assert!(!text.contains("160, 161"), "{text}");
        assert!(!text.contains("161,\n"), "{text}");
        assert!(!text.to_lowercase().contains("a0a1"), "{text}");
        assert!(text.contains("session_id"), "{text}");
        assert!(text.contains("32 bytes"), "{text}");
        // The rest is still there to debug with.
        assert!(text.contains(USER), "{text}");
    }
}

/// Whether `text` shows `bytes` the way `{:?}` prints a byte container:
/// as a list of numbers (`Vec<u8>`, one line or one per line), as hex, or
/// as the characters themselves.
fn shows(text: &str, bytes: &[u8]) -> bool {
    let numbers: Vec<String> = bytes.iter().map(u8::to_string).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    text.contains(&numbers.join(", "))
        || text.contains(&numbers.join(",\n"))
        || text
            .replace(char::is_whitespace, "")
            .contains(&numbers.join(","))
        || text.to_lowercase().contains(&hex)
        || std::str::from_utf8(bytes).is_ok_and(|s| text.contains(s))
}

// spec: none
// Security review 2026-12-22, open item 1: the data of a signature request
// starts with the session identifier (RFC 4252, section 7), which is the
// exchange hash and not for logs; `{:?}` of the request shows the
// algorithm, the type and length of the key and the length of the data.
#[test]
fn debug_output_of_a_signature_request_does_not_show_what_is_signed() {
    let id: Vec<u8> = (0..32u8).map(|i| 0xa0 + i).collect();
    let mut auth = Authenticator::new(USER, &id, true).unwrap();
    auth.service_request().unwrap();
    auth.receive(&service_accept()).unwrap();
    let request = auth.signature_request("ssh-ed25519", BLOB).unwrap();
    assert!(request.data().windows(id.len()).any(|w| w == id));
    for text in [format!("{request:?}"), format!("{request:#?}")] {
        assert!(!shows(&text, &id), "{text}");
        assert!(!shows(&text, &id[..4]), "{text}");
        assert!(!shows(&text, request.data()), "{text}");
        // What is there to debug with: the algorithm, the key's type and
        // length, the length of the data.
        assert!(text.contains("algorithm: \"ssh-ed25519\""), "{text}");
        assert!(text.contains("key_type: \"ssh-ed25519\""), "{text}");
        assert!(text.contains(&format!("<{} bytes>", BLOB.len())), "{text}");
        assert!(
            text.contains(&format!("<{} bytes>", request.data().len())),
            "{text}"
        );
    }
}

// spec: none
// Security review 2026-12-22, open item 1 (the sweep): a payload with a
// password, or with the answers to a keyboard-interactive request, is
// plaintext; `{:?}` of it shows none of it. (It never did: `Zeroizing`
// prints no contents. The test keeps it so if the type changes.)
#[test]
fn debug_output_of_a_secret_payload_does_not_show_the_password() {
    let password = b"correct horse battery";
    let mut auth = ready("password");
    let sent = auth.request_password(password).unwrap();
    assert!(sent.windows(password.len()).any(|w| w == password));
    let mut kbd = ready("keyboard-interactive");
    kbd.request_keyboard_interactive().unwrap();
    kbd.receive(&info_request(b"", b"", &[(b"Password: ", false)]))
        .unwrap();
    let answered = kbd.respond_info(&[password]).unwrap();
    assert!(answered.windows(password.len()).any(|w| w == password));
    for payload in [sent, answered] {
        for text in [format!("{payload:?}"), format!("{payload:#?}")] {
            assert!(!shows(&text, password), "{text}");
            assert!(!shows(&text, &password[..4]), "{text}");
        }
    }
}

// spec: RFC4251:4.5:3 RFC4252:8:7 RFC4252:4:1 RFC4251:5:16
// RFC 4251, 4.5: user names "MUST be encoded using ISO 10646 UTF-8"; RFC
// 4252, 8 asks the same of the password. Both go out as the UTF-8 bytes
// they came as, neither case folded nor normalised (the decomposed "e"
// with its accent stays two code points). And RFC 4252, 4: "The client has
// the freedom to try the methods listed by the server in any order": the
// last one listed is tried first.
#[test]
fn user_name_and_password_are_the_utf8_bytes_given() {
    let user = "Jose\u{301} \u{df}\u{4e16}";
    let password = "p\u{e4}ss\u{1f511}";
    let mut auth = Authenticator::new(user, &[7; 32], true).unwrap();
    auth.service_request().unwrap();
    auth.receive(&cat(&[&[6], &string(b"ssh-userauth")]))
        .unwrap();
    auth.request_none().unwrap();
    auth.receive(&failure("publickey,keyboard-interactive,password", false))
        .unwrap();
    let request = auth.request_password(password.as_bytes()).unwrap();
    let expected = cat(&[
        &[50],
        &string(user.as_bytes()),
        &string(b"ssh-connection"),
        &string(b"password"),
        &[0],
        &string(password.as_bytes()),
    ]);
    assert_eq!(request.as_slice(), expected);
}
