//! `fsfast-ftp`: the decoders of what an FTP server sends: replies on the
//! control connection, `MLSD`/`MLST` entries, `LIST` lines and the port of
//! `EPSV`/`PASV`.

use std::time::SystemTime;

use bytes::BytesMut;
use fsfast_ftp::proto::{
    ListEntry, MlsxEntry, Reply, ReplyDecoder, parse_epsv, parse_pasv, parse_time,
};
use fsfast_text::date::format_http_date;

use crate::alloc::{Budget, check};

/// Every reply of `stream`, read in pieces of the sizes `pieces` gives in
/// turn, and the error that ended the connection, if one did.
fn decode(stream: &[u8], pieces: [u8; 2]) -> (Vec<Reply>, bool) {
    let mut decoder = ReplyDecoder::default();
    let mut buf = BytesMut::new();
    let mut replies = Vec::new();
    let mut at = 0;
    let mut turn = 0;
    loop {
        loop {
            match decoder.next(&mut buf) {
                Ok(Some(reply)) => replies.push(reply),
                Ok(None) => break,
                Err(_) => return (replies, true),
            }
        }
        if at == stream.len() {
            return (replies, false);
        }
        // Zero means the rest at once.
        let size = match usize::from(pieces[turn % 2]) {
            0 => stream.len(),
            n => n,
        };
        let end = stream.len().min(at.saturating_add(size));
        buf.extend_from_slice(&stream[at..end]);
        (at, turn) = (end, turn + 1);
    }
}

/// `reply` as a server would write it.
fn written(reply: &Reply) -> Vec<u8> {
    let mut out = reply.code().to_string().into_bytes();
    let inner = reply.inner_lines();
    // Whether there was one line or several is not to be seen from outside
    // when there is nothing between the first and the last; one is written.
    out.push(if inner.is_empty() { b' ' } else { b'-' });
    out.extend_from_slice(reply.text());
    out.extend_from_slice(b"\r\n");
    for line in inner {
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    if !inner.is_empty() {
        out.extend_from_slice(format!("{} end\r\n", reply.code()).as_bytes());
    }
    out
}

/// `ftp_reply`: bytes 0 and 1 are piece sizes, the rest is what the server
/// sends on the control connection.
pub fn ftp_reply(data: &[u8]) {
    let Some((&pieces, stream)) = data.split_first_chunk::<2>() else {
        return;
    };
    check("ftp_reply", data.len(), Budget::DEFAULT, || {
        let (replies, failed) = decode(stream, pieces);
        let (whole, ended) = decode(stream, [0, 0]);
        assert_eq!(
            (&replies, failed),
            (&whole, ended),
            "the replies depend on where a read ends"
        );
        for reply in &replies {
            assert!((100..600).contains(&reply.code()));
            assert_eq!(reply.class(), reply.code() / 100);
            // The first 64 lines are kept, and the one that ends the reply.
            assert!(reply.inner_lines().len() <= 63, "more lines than are kept");
            let _ = reply.to_string();
            let again = decode(&written(reply), [0, 0]);
            assert!(!again.1 && again.0.len() == 1, "{reply:?}");
            assert_eq!(again.0[0].code(), reply.code());
            assert_eq!(again.0[0].text(), reply.text());
            assert_eq!(again.0[0].inner_lines(), reply.inner_lines());
        }
        0
    });
}

/// The fields of a `modify` time, from the date the time is formatted as.
fn civil(time: SystemTime) -> Option<String> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    // `Sun, 06 Nov 1994 08:49:37 GMT`
    let date = format_http_date(time)?;
    let month = MONTHS.find(date.get(8..11)?)? / 3 + 1;
    Some(format!(
        "{}{month:02}{}{}{}{}",
        date.get(12..16)?,
        date.get(5..7)?,
        date.get(17..19)?,
        date.get(20..22)?,
        date.get(23..25)?,
    ))
}

/// `ftp_mlsx`: one line of `MLSD` or `MLST`, and the whole input as a time.
pub fn ftp_mlsx(data: &[u8]) {
    check("ftp_mlsx", data.len(), Budget::DEFAULT, || {
        let text = String::from_utf8_lossy(data);
        check_time(&text);
        let Ok(entry) = MlsxEntry::parse(data) else {
            assert!(!data.contains(&b' '), "a line with a space is an entry");
            return 0;
        };
        // The facts hold no space, so the name is all after the first one.
        let facts = &data[..data.len() - entry.name.len() - 1];
        assert!(!facts.contains(&b' ') && data.ends_with(entry.name));
        for (name, value) in entry.facts() {
            assert!(!name.contains([';', '=']) && !value.contains(';'));
            assert_eq!(name, name.to_ascii_lowercase());
            check_time(&value);
        }
        0
    });
}

/// What `parse_time` accepts is the date it says.
fn check_time(text: &str) {
    let Some(time) = parse_time(text) else {
        return;
    };
    let whole = text.split('.').next().unwrap_or_default();
    // A leap second is the first of the next minute.
    if whole.ends_with("60") {
        return;
    }
    if let Some(back) = civil(time) {
        assert_eq!(back, whole, "{text}");
    }
}

/// `ftp_list`: one line of `LIST`.
pub fn ftp_list(data: &[u8]) {
    check("ftp_list", data.len(), Budget::DEFAULT, || {
        let Some(entry) = ListEntry::parse(data) else {
            return 0;
        };
        let blank = |f: &[u8]| f.is_empty() || f.contains(&b' ') || f.contains(&b'\t');
        for field in [entry.mode, entry.owner, entry.group]
            .into_iter()
            .chain(entry.modify)
        {
            assert!(!blank(field), "{entry:?}");
        }
        let link = entry.mode.starts_with(b"l");
        assert!(!link || !entry.name.windows(4).any(|w| w == b" -> "));
        // Written again in the simplest form, it reads the same.
        if !entry.name.is_empty() {
            let mut line = entry.mode.to_vec();
            let size = entry.size.to_string();
            for field in [b"1", entry.owner, entry.group, size.as_bytes()]
                .into_iter()
                .chain(entry.modify)
            {
                line.push(b' ');
                line.extend_from_slice(field);
            }
            line.push(b' ');
            line.extend_from_slice(entry.name);
            assert_eq!(ListEntry::parse(&line), Some(entry), "{line:?}");
        }
        0
    });
}

/// `ftp_passive`: the text of a reply to `EPSV` or `PASV`.
pub fn ftp_passive(data: &[u8]) {
    check("ftp_passive", data.len(), Budget::DEFAULT, || {
        if let Ok(port) = parse_epsv(data) {
            assert_ne!(port, 0);
            // `(<d><d><d><port><d>)`, the port perhaps with leading zeros.
            let found = data.windows(5).enumerate().any(|(at, head)| {
                let d = head[1];
                if head[0] != b'(' || head[2] != d || head[3] != d {
                    return false;
                }
                let digits = data[at + 4..].iter().take_while(|b| b.is_ascii_digit());
                // The delimiter may be a digit, so every length is tried.
                (1..=digits.count()).any(|n| {
                    let value = std::str::from_utf8(&data[at + 4..at + 4 + n]);
                    value.ok().and_then(|v| v.parse().ok()) == Some(port)
                        && data.get(at + 4 + n..at + 6 + n) == Some(&[d, b')'])
                })
            });
            assert!(found, "port {port} is not in {data:?}");
        }
        if let Ok(port) = parse_pasv(data) {
            assert_ne!(port, 0);
            let numbers: Vec<u32> = data
                .split(|b| !b.is_ascii_digit())
                .filter_map(|n| std::str::from_utf8(n).ok()?.parse().ok())
                .collect();
            let (high, low) = (u32::from(port >> 8), u32::from(port & 0xff));
            assert!(
                numbers.windows(2).any(|w| w == [high, low]),
                "port {port} is not in {data:?}"
            );
        }
        0
    });
}

/// Replies, entries and ports as real servers write them, and the edges.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for stream in [
        "220 ready\r\n",
        "211-Features:\r\n SIZE\r\n MLST type*;size*;\r\n211 End\r\n",
        "150 opening\r\n226 done\r\n",
        "230-welcome\r\n230-more\r\n231 not the end\r\n230 in\r\n",
        "421\n",
        "099 low\r\n",
        "SSH-2.0-OpenSSH\r\n",
    ] {
        for pieces in [[0u8, 0], [1, 7]] {
            out.push(("ftp_reply", [&pieces[..], stream.as_bytes()].concat()));
        }
    }
    for line in [
        "type=file;size=5;modify=20260101000000;unix.mode=0644; a.txt",
        "Type=OS.unix=slink:/t;Modify=19991231235960.999; with  spaces ",
        "type=cdir; .",
        " /qualified/name",
        "20000229120000.5",
    ] {
        out.push(("ftp_mlsx", line.as_bytes().to_vec()));
    }
    for line in [
        "-rw-r--r--    1 1001     1001         10240 Dec 25 22:02 top.bin",
        "drwxr-xr-x   2 fsfast   fsfast       4096 Jan  1  2020  leading",
        "lrwxrwxrwx 1 u g 7 Dec 25 22:14 dangling -> nowhere",
        "crw-rw-rw- 1 root root 1, 3 Dec 25 22:14 null",
        "total 12",
    ] {
        out.push(("ftp_list", line.as_bytes().to_vec()));
    }
    for text in [
        "Entering Extended Passive Mode (|||6446|)",
        "Entering Extended Passive Mode (111121111)",
        "Entering Passive Mode (127,0,0,1,82,8).",
        "=127,0,0,1,0,21",
        "(|||0|)",
    ] {
        out.push(("ftp_passive", text.as_bytes().to_vec()));
    }
    out
}
