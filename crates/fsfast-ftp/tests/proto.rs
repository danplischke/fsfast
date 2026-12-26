//! The decoders and the command encoder.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use bytes::BytesMut;
use fsfast_core::ErrorKind;
use fsfast_ftp::proto::{
    Encoding, Features, ListEntry, Listing, MlsxEntry, Reply, ReplyDecoder, encode, parse_epsv,
    parse_pasv, parse_time,
};
use proptest::prelude::*;

/// Decode everything in `raw`, fed in pieces of `step` bytes.
fn decode_in(raw: &[u8], step: usize) -> fsfast_core::Result<Vec<Reply>> {
    let (mut decoder, mut buf, mut out) = (ReplyDecoder::default(), BytesMut::new(), Vec::new());
    for piece in raw.chunks(step.max(1)) {
        buf.extend_from_slice(piece);
        while let Some(reply) = decoder.next(&mut buf)? {
            out.push(reply);
        }
    }
    Ok(out)
}

fn decode(raw: &[u8]) -> Reply {
    let mut replies = decode_in(raw, raw.len()).unwrap();
    assert_eq!(replies.len(), 1, "{replies:?}");
    replies.remove(0)
}

// spec: RFC959:4.2:3, RFC959:4.2:5, RFC3659:2.4:1
// RFC 959, 4.2: three digits, a space, one line of text, end of line. A bare
// LF and a missing text are tolerated.
#[test]
fn a_reply_is_a_code_and_text() {
    let reply = decode(b"230 User logged in, proceed.\r\n");
    assert_eq!((reply.code(), reply.class()), (230, 2));
    assert_eq!(reply.text(), b"User logged in, proceed.");
    assert!(reply.inner_lines().is_empty());
    assert_eq!(reply.to_string(), "230 User logged in, proceed.");
    assert_eq!(decode(b"200 ok\n").text(), b"ok");
    assert_eq!(decode(b"200\r\n").text(), b"");
}

// spec: RFC959:4.2:6, RFC959:4.2:7, RFC959:4.2:8, RFC959:4.2:9
// spec: RFC959:4.2:10, RFC1123:4.1.2.11:7
// RFC 959, 4.2: a multi-line reply ends at the same code followed by a
// space. Lines with another code, an indented code or the same code and a
// hyphen are text.
#[test]
fn a_multi_line_reply_ends_at_its_own_code_and_a_space() {
    let reply = decode(
        b"123-First line\r\nSecond line\r\n 123 indented\r\n234 other code\r\n\
          123-not the end\r\n1234 neither\r\n\r\n123 The last line\r\n",
    );
    assert_eq!(reply.code(), 123);
    assert_eq!(reply.text(), b"First line");
    let inner: Vec<_> = reply.inner_lines().iter().map(Vec::as_slice).collect();
    assert_eq!(
        inner,
        [
            &b"Second line"[..],
            b" 123 indented",
            b"234 other code",
            b"123-not the end",
            b"1234 neither",
            b"",
        ]
    );
    assert_eq!(decode(b"211-a\r\n211\r\n").code(), 211);
}

// spec: RFC1123:4.1.2.11:8
// RFC 1123, 4.1.2.11: a client whose limit on reply length is exceeded
// recovers by ignoring the excess lines up to the end of the reply.
#[test]
fn excess_lines_of_a_reply_are_dropped_and_its_end_is_found() {
    let mut raw = b"211-many\r\n".to_vec();
    for i in 0..10_000 {
        raw.extend_from_slice(format!(" line {i}\r\n").as_bytes());
    }
    raw.extend_from_slice(b"211 end\r\n200 next\r\n");
    let replies = decode_in(&raw, 1000).unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].inner_lines().len(), 63);
    assert_eq!(replies[0].inner_lines()[0], b" line 0");
    assert_eq!(replies[1].code(), 200);
}

// spec: RFC1123:4.1.2.11:1
// RFC 1123, 4.1.2.11: servers must send only well-formed replies, so
// anything else means the peer does not speak FTP. The bound on one line is
// ours.
#[test]
fn malformed_replies_are_errors() {
    for raw in [
        &b"hello\r\n"[..],
        b"\r\n",
        b"22\r\n",
        b"099 low\r\n",
        b"600 high\r\n",
        b"220_odd\r\n",
        b"SSH-2.0-OpenSSH\r\n",
    ] {
        let error = decode_in(raw, 1).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Protocol, "{raw:?}");
    }
    let endless = vec![b'2'; 70_000];
    let error = decode_in(&endless, 4096).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Protocol);
}

proptest! {
    // spec: RFC1123:4.1.2.10:1, RFC1123:4.1.2.10:2, RFC1123:4.1.2.10:3
    // RFC 1123, 4.1.2.10: nothing follows from where a read ends; a line is
    // read to its end, and one read may hold several.
    #[test]
    fn replies_do_not_depend_on_read_boundaries(step in 1usize..80) {
        let raw = b"150 opening\r\n211-Features:\r\n SIZE\r\n211 End\r\n226 done\r\n";
        prop_assert_eq!(decode_in(raw, step).unwrap(), decode_in(raw, raw.len()).unwrap());
        prop_assert_eq!(decode_in(raw, step).unwrap().len(), 3);
    }

    // spec: none
    // The peer is not trusted: any bytes give a value or an error.
    #[test]
    fn decoders_are_total(raw in proptest::collection::vec(any::<u8>(), 0..400), step in 1usize..50) {
        let _ = decode_in(&raw, step);
        let _ = parse_epsv(&raw);
        let _ = parse_pasv(&raw);
        let _ = ListEntry::parse(&raw);
        let _ = parse_time(&String::from_utf8_lossy(&raw));
        if let Ok(entry) = MlsxEntry::parse(&raw) {
            let _ = entry.facts().count();
        }
        let mut feat = b"211-x\r\n".to_vec();
        feat.extend_from_slice(&raw);
        feat.extend_from_slice(b"\r\n211 x\r\n");
        for reply in decode_in(&feat, feat.len()).unwrap_or_default() {
            let _ = Features::from_reply(&reply).listing();
        }
    }

    // spec: RFC3659:7.2:7, RFC3659:7.2:9, RFC3659:7.2:18
    // RFC 3659, 7.2: facts, one space, then the name, which may hold spaces,
    // `;` and `=`; a value may hold `=`.
    #[test]
    fn mlsx_entries_give_back_their_parts(
        facts in proptest::collection::vec(("[a-zA-Z.]{1,12}", "[!-:<-~]{0,20}"), 0..8),
        name in "[ -~]{1,40}",
    ) {
        let written: String = facts.iter().map(|(k, v)| format!("{k}={v};")).collect();
        let line = format!("{written} {name}");
        let entry = MlsxEntry::parse(line.as_bytes()).unwrap();
        prop_assert_eq!(entry.name, name.as_bytes());
        let read: Vec<_> = entry.facts().collect();
        let expected: Vec<_> = facts.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.clone())).collect();
        prop_assert_eq!(read, expected);
    }

    // spec: none
    // `ls -l` lines as fsspec reads them: any run of blanks between the
    // fields, one space before a name that may itself start or end with one.
    #[test]
    fn list_lines_give_back_their_fields(
        kind in "[-d]",
        owner in "[a-z0-9]{1,10}",
        group in "[a-z0-9]{1,10}",
        size in any::<u64>(),
        blanks in " {1,5}",
        name in "[ -~]{1,40}",
    ) {
        let mode = format!("{kind}rw-r--r--");
        let line = format!("{mode}{blanks}1{blanks}{owner}{blanks}{group}{blanks}{size} Dec{blanks}5 12:00 {name}");
        let entry = ListEntry::parse(line.as_bytes()).unwrap();
        prop_assert_eq!(entry.mode, mode.as_bytes());
        prop_assert_eq!(entry.owner, owner.as_bytes());
        prop_assert_eq!(entry.group, group.as_bytes());
        prop_assert_eq!(entry.size, size);
        prop_assert_eq!(entry.name, name.as_bytes());
    }

    // spec: RFC2428:3:7, RFC959:5.3.2:11
    // RFC 2428, 3 and RFC 959, 5.3.2: every port survives both notations.
    #[test]
    fn every_port_is_understood(port in 1u16..) {
        let extended = format!("Entering Extended Passive Mode (|||{port}|)");
        prop_assert_eq!(parse_epsv(extended.as_bytes()).unwrap(), port);
        let classic = format!("Entering Passive Mode (10,0,0,255,{},{})", port / 256, port % 256);
        prop_assert_eq!(parse_pasv(classic.as_bytes()).unwrap(), port);
    }
}

// spec: RFC2428:2:2, RFC2428:3:4, RFC2428:3:5, RFC2428:3:6
// RFC 2428, 3: `(<d><d><d><port><d>)` after free text, where the delimiter
// is any character from 33 to 126.
#[test]
fn epsv_replies() {
    for (text, port) in [
        ("Entering Extended Passive Mode (|||6446|)", 6446),
        ("(extended) passive (|||6446|) ok", 6446),
        ("(!!!6446!)", 6446),
        ("(11164461)", 6446),
        ("()))6446))", 6446),
    ] {
        assert_eq!(parse_epsv(text.as_bytes()).unwrap(), port, "{text}");
    }
    for text in [
        "",
        "Entering",
        "|||6446|",
        "(|||6446)",
        "(||6446|)",
        "(|1|10.0.0.1|6446|)",
        "(|||0|)",
        "(|||65536|)",
        "(|||+644|)",
        "(   6446 )",
    ] {
        let error = parse_epsv(text.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Protocol, "{text}");
    }
}

// spec: none
// Our own limit: a number in a 229 or 227 reply has at most five digits, so
// one padded with zeros beyond that is refused although its value would fit.
#[test]
fn passive_numbers_have_at_most_five_digits() {
    assert_eq!(parse_epsv(b"(|||00080|)").unwrap(), 80);
    let error = parse_epsv(b"(|||000080|)").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Protocol);

    assert_eq!(parse_pasv(b"(127,0,0,1,00019,137)").unwrap(), 5001);
    let error = parse_pasv(b"(127,0,0,1,000019,137)").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Protocol);
}

// spec: RFC1123:4.1.2.6:3, RFC1123:4.1.2.6:4, RFC959:5.2:9, RFC959:4.2.2:16
// spec: RFC959:4.1.2:5, RFC959:4.1.2:6, RFC959:5.3.2:9, RFC959:5.3.2:10
// RFC 1123, 4.1.2.6: the numbers are searched for, the parentheses may be
// missing (as in RFC 959's own example in 5.2).
#[test]
fn pasv_replies() {
    for text in [
        "Entering Passive Mode (127,0,0,1,19,137)",
        "Entering Passive Mode. 127,0,0,1,19,137",
        "=127,0,0,1,19,137",
        "Mode 2, 127,0,0,1,19,137, go",
    ] {
        assert_eq!(parse_pasv(text.as_bytes()).unwrap(), 5001, "{text}");
    }
    for text in [
        "Entering Passive Mode",
        "(127,0,0,1,19)",
        "(127,0,0,1,19,256)",
        "(1270,0,0,1,19,137)",
        "(127,0,0,1,0,0)",
        "(127,0,0,1,19,137,5)",
        "(127,,0,1,19,137)",
    ] {
        let error = parse_pasv(text.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Protocol, "{text}");
    }
}

// spec: none
// Deviation from RFC959:5.3.2:12, which lets a number start at 1; addresses and ports with a zero
// are announced all the same.
#[test]
fn pasv_numbers_may_be_zero() {
    assert_eq!(parse_pasv(b"(0,0,0,0,200,0)").unwrap(), 51200);
}

// spec: RFC959:4.1.3:46, RFC959:4.1.3:47, RFC959:4.1.3:48, RFC959:5.3:1
// spec: RFC959:5.3:3, RFC959:5.3:4, RFC959:5.3.2:17, RFC3659:2.2:3
// spec: RFC3659:2.2:4, RFC3659:2.2:5, RFC1123:4.1.4.1:1, RFC1123:4.1.4.1:2
// spec: RFC3659:8:1, RFC3659:7:3, RFC3659:7.3:1, RFC2389:3.1:1, RFC2389:3.1:2
// RFC 959, 5.3 and RFC 3659, 2.2: the verb, one space, and the argument
// unchanged up to CRLF, with the spaces it starts and ends with.
#[test]
fn commands_are_encoded_as_they_are() {
    assert_eq!(*encode("FEAT", None).unwrap(), b"FEAT\r\n");
    assert_eq!(
        *encode("SIZE", Some(b"  a b ")).unwrap(),
        b"SIZE   a b \r\n"
    );
    let allowed: Vec<u8> = (1..=255).filter(|b| !matches!(b, b'\r' | b'\n')).collect();
    let line = encode("DELE", Some(&allowed)).unwrap();
    assert_eq!(
        line.strip_prefix(b"DELE ").unwrap(),
        [&allowed[..], b"\r\n"].concat()
    );
    let long = vec![b'x'; 100_000];
    assert_eq!(encode("DELE", Some(&long)).unwrap().len(), 100_007);
}

// spec: RFC1123:4.1.4.1:3, RFC3659:2.2:8, RFC3659:8:2
// RFC 959, 5.3.2: an argument holds neither CR nor LF: a name with one would
// be a second command. NUL is refused as well (our choice): it ends the name
// in C servers.
#[test]
fn line_ends_and_nul_in_arguments_are_refused() {
    for argument in ["a\r\nDELE b", "a\nb", "a\rb", "a\0b"] {
        let error = encode("SIZE", Some(argument.as_bytes())).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{argument:?}");
    }
}

// spec: RFC1123:4.1.2.12:3, RFC1123:4.1.2.12:4, RFC3659:2.2:10
// Deviation from RFC3659:2.2:9. RFC 3659, 2.2 asks for 0xFF to be doubled, as Telnet does. Measured with
// vsftpd 3.0.5, a doubled byte creates a name with two; a single one works
// there and on ProFTPD 1.3.8. So it is sent once, and no Telnet sequence is
// ever sent (see tests/live.rs for the servers).
#[test]
fn byte_255_is_sent_once() {
    assert_eq!(*encode("MKD", Some(b"a\xffb")).unwrap(), b"MKD a\xffb\r\n");
}

// spec: RFC3659:6.1:3, RFC3659:7.3:2, RFC3659:2.2:1
// RFC 3659, 2.2: names travel as UTF-8 by default. Bytes above 127 go beyond
// RFC 959's ASCII; every current server takes them.
#[test]
fn names_are_encoded() {
    assert_eq!(Encoding::default(), Encoding::Utf8);
    assert_eq!(Encoding::Utf8.encode("ä€").unwrap(), "ä€".as_bytes());
    assert_eq!(Encoding::Latin1.encode("aäÿ").unwrap(), b"a\xe4\xff");
    let error = Encoding::Latin1.encode("€").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

fn features(raw: &str) -> Features {
    Features::from_reply(&decode(raw.as_bytes()))
}

// spec: RFC2389:3:1, RFC2389:3.2:5, RFC2389:3.2:6, RFC2389:3.2:7
// spec: RFC2389:3.2:8, RFC2389:3.2:9, RFC2389:3.2:10, RFC2389:3.2:11
// spec: RFC2389:3.2:13, RFC3659:3.3:1, RFC3659:3.3:2, RFC3659:3.3:3
// spec: RFC3659:4.3:1, RFC3659:4.3:2, RFC3659:4.3:3, RFC3659:5.4:1
// spec: RFC3659:5.4:2, RFC3659:5.4:4, RFC3659:6.3:1, RFC3659:6.3:2
// RFC 2389, 3.2: one feature per line, indented by exactly one space, names
// in any case, unknown ones included, any order.
#[test]
fn features_are_read() {
    let f = features(
        "211-size in the first line is text\r\n mdtm\r\n Size\r\n rest stream\r\n\
         \x20TVFS and more\r\n X-NEW a b c\r\n  EPSV\r\nUTF8\r\n211 End\r\n",
    );
    for label in ["MDTM", "SIZE", "TVFS"] {
        assert!(f.get(label).is_some(), "{label}");
    }
    assert_eq!(f.get("REST"), Some("stream"));
    assert_eq!(f.get("X-NEW"), Some("a b c"));
    assert_eq!(f.get("EPSV"), None, "indented twice");
    assert_eq!(f.get("UTF8"), None, "not indented");
    assert!(features("211 no features\r\n").get("NO").is_none());
}

// spec: RFC3659:7.8:2, RFC3659:7.8:3, RFC3659:7.8:4, RFC3659:7.8:5, RFC3659:7.8:6
// RFC 3659, 7.8: the facts with an asterisk are sent by default, the others
// only after `OPTS MLST`, which replaces the selection.
#[test]
fn the_way_to_list_follows_from_the_facts() {
    let listing = |line: &str| features(&format!("211-x\r\n{line}\r\n211 End\r\n")).listing();
    assert_eq!(listing(" MLST Type*;Size*;Modify*;Perm;"), Listing::Mlsd);
    assert_eq!(listing(" MLST type*;"), Listing::Mlsd);
    assert_eq!(
        listing(" MLST type;size*;Modify;perm;unix.mode*;"),
        Listing::MlsdAfterOpts("type;size;Modify;unix.mode;".to_owned())
    );
    for line in [" SIZE", " MLST", " MLST size*;modify*;", "  MLST type*;"] {
        assert_eq!(listing(line), Listing::List, "{line}");
    }
}

// spec: RFC3659:7.2:7, RFC3659:7.2:8, RFC3659:7.2:9, RFC3659:7.2:13
// spec: RFC3659:7.2:16, RFC3659:7.2:18, RFC3659:7.2:23, RFC3659:7.2:24
// spec: RFC3659:7.2:25, RFC3659:7.2:26, RFC3659:7.4:1, RFC3659:7.4:2
// spec: RFC3659:7.4:3, RFC3659:7.9:2, RFC3659:2.1:1, RFC3659:2.2:6
// RFC 3659, 7.2: `fact=value;` any number of times, one space, and the rest
// is the name, whatever it holds.
#[test]
fn mlsd_entries() {
    let parse = |line: &'static str| {
        let entry = MlsxEntry::parse(line.as_bytes()).unwrap();
        let facts: Vec<_> = entry.facts().map(|(k, v)| format!("{k}:{v}")).collect();
        (facts.join(","), std::str::from_utf8(entry.name).unwrap())
    };
    for (line, facts, name) in [
        ("Type=file;Size=3; a", "type:file,size:3", "a"),
        ("size=3;type=file;   a b ", "size:3,type:file", "  a b "),
        (" no facts", "", "no facts"),
        ("type=file; a;size=9; b", "type:file", "a;size=9; b"),
        ("type=OS.unix=symlink; l", "type:OS.unix=symlink", "l"),
        ("perm=;type=dir; d", "perm:,type:dir", "d"),
        ("type=dir; ", "type:dir", ""),
    ] {
        assert_eq!(parse(line), (facts.to_owned(), name), "{line}");
    }
    for line in ["", "type=file;name", "type=file;\tname"] {
        let error = MlsxEntry::parse(line.as_bytes()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Protocol, "{line:?}");
    }
}

// spec: RFC3659:2.3:1, RFC3659:2.3:2, RFC3659:2.3:3, RFC3659:2.3:4
// spec: RFC3659:2.3:5, RFC3659:2.3:6, RFC3659:2.3:7, RFC3659:2.3:8
// spec: RFC3659:2.3:10, RFC3659:2.3:11, RFC3659:7.5.3:1
// RFC 3659, 2.3: 14 digits and an optional fraction, in UTC. The expected
// seconds are from `date -u`.
#[test]
fn times() {
    let seconds = |text| {
        let time = parse_time(text)?;
        Some(match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => after.as_secs_f64(),
            Err(before) => -before.duration().as_secs_f64(),
        })
    };
    for (text, expected) in [
        ("19700101000000", 0.0),
        ("20261218214908", 1_797_630_548.0),
        ("20000229235959", 951_868_799.0),
        ("20000301000000", 951_868_800.0),
        ("19691231235959", -1.0),
        ("20261218214908.25", 1_797_630_548.25),
        ("20261218214908.2500000000001", 1_797_630_548.25),
        // The leap second is the first second of the next minute.
        ("20161231235960", 1_483_228_800.0),
    ] {
        assert_eq!(seconds(text), Some(expected), "{text}");
    }
    assert!(parse_time("99991231235959").is_some() || cfg!(windows));
    for text in [
        "",
        "20261218",
        "202612182149081",
        "20261218214908.",
        "20261218214908.x",
        "+0261218214908",
        "09991231235959",
        "20260018214908",
        "20261318214908",
        "20261200214908",
        "20261232214908",
        "20260229000000",
        "19000229000000",
        "20261218244908",
        "20261218216008",
        "20261218214961",
        // A well-known mistake of the year 2000.
        "191001218214908",
    ] {
        assert_eq!(parse_time(text), None, "{text:?}");
    }
}

// spec: RFC959:4.1.3:38
// RFC 959, 4.1.3 leaves the format open. This is that of `ls -l`, with the
// fields of fsspec's `_mlsd2` (`ftp.py:402-442`).
#[test]
fn list_entries() {
    let line = b"-rw-r--r--    1 1000     users           3 Dec 18 21:49  sp [1] -> x ";
    let entry = ListEntry::parse(line).unwrap();
    assert_eq!(entry.mode, b"-rw-r--r--");
    assert_eq!((entry.owner, entry.group), (&b"1000"[..], &b"users"[..]));
    assert_eq!(entry.size, 3);
    assert_eq!(entry.modify, [&b"Dec"[..], b"18", b"21:49"]);
    assert_eq!(entry.name, b" sp [1] -> x ");

    let name = |line: &'static str| ListEntry::parse(line.as_bytes()).map(|e| e.name);
    let link = "lrwxrwxrwx 1 a b 4 Jan  1  2020 l -> t -> u";
    assert_eq!(name(link), Some(&b"l"[..]));
    let device = "crw-rw-rw- 1 root root 1, 3 Jan  1  2020 null";
    assert_eq!(name(device), Some(&b"null"[..]));
    for line in [
        "",
        "total 12",
        "-rw-r--r-- 1 a b 3 Dec 18 21:49",
        "-rw-r--r-- 1 a b 3 Dec 18 21:49 ",
        "ls: cannot open directory /a: Permission denied, try later",
        "12-18-26  09:49PM       <DIR>          inetpub",
    ] {
        assert_eq!(name(line), None, "{line:?}");
    }
}

// spec: RFC3659:7.5.9:2, RFC959:3.1.1.1:3
// RFC 3659, 7.5.9: UTF-8 unless told otherwise.
#[test]
fn names_are_decoded() {
    assert_eq!(Encoding::Utf8.decode("ä€".as_bytes()).unwrap(), "ä€");
    let error = Encoding::Utf8.decode(b"a\xe4").unwrap_err();
    assert!(error.message().contains("latin-1"), "{error}");
    let every: Vec<u8> = (0..=255).collect();
    let text = Encoding::Latin1.decode(&every).unwrap();
    assert_eq!(Encoding::Latin1.encode(&text).unwrap(), every);
}
