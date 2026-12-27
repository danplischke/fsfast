//! [`FtpFileSystem`] against the server in `common`: listings, metadata and
//! everything that changes directories.

// The helpers are test code as well; clippy.toml only covers the tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, UNIX_EPOCH};

use common::{Behaviour, Fake, Missing, pattern};
use fsfast_core::{
    ByteRange, Error, ErrorKind, FileInfo, FileSystem, FileType, FindOptions, Options, Value,
};
use fsfast_ftp::{DEFAULT_PORT, FtpConfig, FtpFileSystem};
use futures::StreamExt;

fn options(pairs: &[(&str, Value)]) -> Options {
    let pairs = pairs.iter().map(|(k, v)| (k.to_string(), v.clone()));
    pairs.collect::<BTreeMap<_, _>>()
}

fn filesystem(fake: &Fake, more: &[(&str, Value)]) -> FtpFileSystem {
    let mut all = vec![
        ("host", Value::from("127.0.0.1")),
        ("port", Value::Int(fake.address.port().into())),
        ("username", Value::from("user")),
        ("password", Value::from(common::password())),
    ];
    all.extend_from_slice(more);
    FtpFileSystem::from_options(options(&all)).unwrap()
}

/// A server and a filesystem that is already connected to it.
async fn start(mut behaviour: Behaviour) -> (Fake, FtpFileSystem) {
    let once = std::mem::take(&mut behaviour.once);
    let fake = Fake::start(behaviour).await;
    let fs = filesystem(&fake, &[]);
    // Fails on some of the servers; only the connection is wanted.
    let _ = fs.mkdir("/connect/ed", false).await;
    fake.take_commands();
    fake.arm(once);
    (fake, fs)
}

fn names(entries: &[FileInfo]) -> Vec<&str> {
    let mut names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn kind<T: std::fmt::Debug>(result: Result<T, Error>) -> ErrorKind {
    result.unwrap_err().kind()
}

fn tree() -> Behaviour {
    Behaviour::default()
        .directory("/a")
        .directory("/a/empty")
        .directory("/a/sub")
        .file("/a/f", pattern(1, 3))
        .file("/a/ sp [1] ä", pattern(1, 5))
        .file("/a/sub/g", pattern(1, 7))
        .file("/top", pattern(1, 9))
}

/// Every kind of server the operations have to give the same answers on.
fn servers() -> Vec<(&'static str, Behaviour)> {
    let mut all = Vec::new();
    for unix in [false, true] {
        for missing in [Missing::Refused, Missing::Empty, Missing::Late] {
            for (name, mut b) in [("MLSD", tree()), ("LIST", tree().list_only())] {
                (b.unix, b.missing) = (unix, missing);
                all.push((name, b));
            }
        }
    }
    all
}

// spec: RFC3659:7.1:3, RFC3659:7.1:4, RFC3659:7.1:6, RFC3659:7.1:1
// spec: RFC3659:7.2:1, RFC3659:7.2:3, RFC3659:7.2:15, RFC3659:7:2
// spec: RFC3659:7.3.1:1, RFC3659:2.2.2:1, RFC3659:4.4:1, RFC3659:7.5.7:1
// spec: RFC3659:7.5.7:2, RFC3659:7.5.1.1:1, RFC3659:7.5.1.3:1
// RFC 3659, 7.1: `MLST` answers on the control connection, for files and
// directories. The name is the one that was asked for, not the server's
// spelling of it.
#[tokio::test]
async fn info_is_one_command() {
    let (fake, fs) = start(tree()).await;
    let info = fs.info("/a/f").await.unwrap();
    assert_eq!((info.name.as_str(), info.size), ("/a/f", 3));
    assert_eq!(info.file_type, FileType::File);
    let modified = UNIX_EPOCH + Duration::from_secs(1_797_630_548);
    assert_eq!(info.modified, Some(modified));
    assert_eq!(info.extra["modify"], Value::from("20261218214908"));
    assert_eq!(info.extra["unix.mode"], Value::from("0644"));
    assert!(!info.extra.contains_key("type") && !info.extra.contains_key("size"));
    let commands = fake.take_commands();
    assert_eq!(commands, ["MLST /a/f"]);
    assert_eq!(fake.data_connections(), 0);
    fsfast_testkit::ledger::gate("ftp.info.mlst.commands", commands.len() as u64);

    let directory = fs.info("/a/sub").await.unwrap();
    assert!(directory.is_dir());
    assert_eq!(directory.size, 0, "the server said 4096");
    let odd = fs.info("a// sp [1] ä/").await.unwrap();
    assert_eq!((odd.name.as_str(), odd.size), ("/a/ sp [1] ä", 5));
    assert_eq!(fake.take_commands(), ["MLST /a/sub", "MLST /a/ sp [1] ä"]);
}

// spec: none
// The root as the reference has it (`ftp.py:184-195`), without a command.
#[tokio::test]
async fn info_of_the_root() {
    let (fake, fs) = start(tree()).await;
    assert_eq!(fs.info("").await.unwrap(), FileInfo::directory("/"));
    assert!(fake.take_commands().is_empty());
}

// spec: none
// Servers without `MLST`: the entry comes from the listing of the parent,
// with the keys of the reference (`ftp.py:402-442`).
#[tokio::test]
async fn info_on_a_server_with_only_list() {
    let (fake, fs) = start(tree().list_only()).await;
    let before = fake.data_connections();
    let info = fs.info("/a/ sp [1] ä").await.unwrap();
    assert_eq!((info.name.as_str(), info.size), ("/a/ sp [1] ä", 5));
    let extra = |key: &str| info.extra[key].clone();
    assert_eq!(extra("modify"), Value::from("Dec 18 21:49"));
    assert_eq!(extra("unix.mode"), Value::from("-rw-r--r--"));
    assert_eq!(extra("unix.owner"), Value::from("ann"));
    assert_eq!(extra("unix.group"), Value::from("users"));
    let commands = fake.take_commands();
    assert_eq!(commands, ["EPSV", "LIST /a"]);
    fsfast_testkit::ledger::gate("ftp.info.list_server.commands", commands.len() as u64);
    fsfast_testkit::ledger::gate(
        "ftp.info.list_server.data_connections",
        fake.data_connections() - before,
    );
}

// spec: none
// `LIST` hides names with a dot (vsftpd); a file that was just written must
// still be found.
#[tokio::test]
async fn hidden_names_exist_on_a_server_with_only_list() {
    let behaviour = tree()
        .list_only()
        .file("/a/.hidden", pattern(1, 11))
        .directory("/a/.git");
    let (_, fs) = start(behaviour).await;
    assert_eq!(fs.info("/a/.hidden").await.unwrap().size, 11);
    assert!(fs.info("/a/.git").await.unwrap().is_dir());
    assert!(!fs.exists("/a/.none").await.unwrap());
}

// spec: RFC3659:7.1:2, RFC3659:7.1:7, RFC3659:7.2:2, RFC3659:7.2:4
// spec: RFC3659:7.2:5, RFC3659:7.2:6, RFC3659:7.2:19, RFC3659:7.2:20
// spec: RFC3659:7.2:21, RFC3659:7.8:7, RFC3659:7.3.1:2, RFC3659:6.2:1
// RFC 3659, 7.2: the entries on a data connection, between a 150 and a 226,
// without any `TYPE` (the server here checks that).
#[tokio::test]
async fn ls_is_one_transfer() {
    let (fake, fs) = start(tree()).await;
    let entries = fs.ls("/a").await.unwrap();
    let expected = ["/a/ sp [1] ä", "/a/empty", "/a/f", "/a/sub"];
    assert_eq!(names(&entries), expected);
    let commands = fake.take_commands();
    assert_eq!(commands, ["EPSV", "MLSD /a"]);
    fsfast_testkit::ledger::gate("ftp.ls.mlsd.commands", commands.len() as u64);

    // An entry is what `info` gives.
    for entry in entries {
        assert_eq!(fs.info(&entry.name).await.unwrap(), entry);
    }
}

// spec: RFC959:4.1.3:32, RFC959:4.1.3:33, RFC959:4.1.3:36, RFC959:4.1.3:37
// spec: RFC959:4.1.2:2, RFC959:4.1.2:11, RFC959:3.1.1.1:1, RFC959:3.1.1.1:2
// spec: RFC959:3.4:3, RFC959:5.3.1:27, RFC959:5.4:20, RFC1123:4.1.2.7:2
// spec: RFC1123:4.1.2.13:2, RFC1123:4.1.2.13:9
// RFC 959, 4.1.3: `LIST` is in type ASCII, and the type stays as it was last
// set. It is set back when a file or a size needs it, not after every listing.
#[tokio::test]
async fn ls_with_list_is_in_type_a() {
    let (fake, fs) = start(tree().list_only()).await;
    let entries = fs.ls("/a").await.unwrap();
    let expected = ["/a/ sp [1] ä", "/a/empty", "/a/f", "/a/sub"];
    assert_eq!(names(&entries), expected);
    let commands = fake.take_commands();
    assert_eq!(commands, ["EPSV", "LIST /a"]);
    fsfast_testkit::ledger::gate("ftp.ls.list.commands", commands.len() as u64);
    for entry in &entries {
        assert_eq!(&fs.info(&entry.name).await.unwrap(), entry);
    }
    fake.take_commands();
    fs.ls("/a").await.unwrap();
    assert_eq!(fake.take_commands(), ["EPSV", "LIST /a"]);
    fs.cat_file("/a/f", ByteRange::Full).await.unwrap();
    assert_eq!(fake.take_commands(), ["TYPE I", "EPSV", "RETR /a/f"]);
    fs.ls("/a").await.unwrap();
    assert_eq!(fake.take_commands(), ["TYPE A", "EPSV", "LIST /a"]);
}

// spec: none
// `find` lists a directory that has something in it without asking about it
// first; the answer is that of the general way, which `withdirs` takes.
#[tokio::test]
async fn find_lists_each_directory_once() {
    for (behaviour, verb) in [(tree(), "MLSD"), (tree().list_only(), "LIST")] {
        let (fake, fs) = start(behaviour).await;
        let options = FindOptions {
            maxdepth: None,
            withdirs: false,
        };
        let found = fs.find("/a", &options).await.unwrap();
        assert_eq!(names(&found), ["/a/ sp [1] ä", "/a/f", "/a/sub/g"]);
        let commands = fake.take_commands();
        // Three directories; `LIST` says nothing about an empty one, whose
        // parent is then listed to see that it is a directory.
        let listings = commands.iter().filter(|c| c.starts_with(verb)).count();
        let empty_one = usize::from(verb == "LIST");
        assert_eq!(listings, 3 + empty_one, "{commands:?}");
        assert!(!commands.contains(&"LIST /".to_owned()), "{commands:?}");
        assert!(!commands.contains(&"MLST /a".to_owned()), "{commands:?}");

        let top = FindOptions {
            maxdepth: Some(1),
            withdirs: false,
        };
        let found = fs.find("/a", &top).await.unwrap();
        assert_eq!(names(&found), ["/a/ sp [1] ä", "/a/f"]);
        // A file, an empty directory and what is not there.
        let one = fs.find("/a/f", &options).await.unwrap();
        assert_eq!(names(&one), ["/a/f"]);
        assert!(fs.find("/a/empty", &options).await.unwrap().is_empty());
        assert!(fs.find("/a/none", &options).await.unwrap().is_empty());
    }
}

// spec: RFC3659:7:1, RFC3659:7.1:5, RFC3659:7.1:8, RFC3659:7.2.1:2
// spec: RFC3659:7.2.1:3, RFC959:4.1.3:34, RFC959:5.4:13, RFC959:5.3.1:4
// spec: RFC959:4.1.1:12
// RFC 3659, 7.2.1 has one code for "missing" and "not allowed", and servers
// send empty listings for both and for files. The answer is the same on all.
#[tokio::test]
async fn ls_of_anything_on_any_server() {
    for (name, behaviour) in servers() {
        let what = format!("{name} {:?} unix={}", behaviour.missing, behaviour.unix);
        let (fake, fs) = start(behaviour).await;
        assert_eq!(fs.ls("/a/empty").await.unwrap(), [], "{what}");
        for file in ["/a/f", "/a/ sp [1] ä", "/top"] {
            let listed = fs.ls(file).await.unwrap();
            assert_eq!(listed, [fs.info(file).await.unwrap()], "{what}");
            assert_eq!(listed[0].name, file);
        }
        for missing in ["/a/none", "/none/deep", "/a/[x]"] {
            assert_eq!(kind(fs.ls(missing).await), ErrorKind::NotFound, "{what}");
            assert_eq!(kind(fs.info(missing).await), ErrorKind::NotFound, "{what}");
            assert!(!fs.exists(missing).await.unwrap(), "{what}");
        }
        // A file is not inside of itself, even where `LIST` names it.
        assert!(!fs.exists("/a/f/f").await.unwrap(), "{what}");
        assert_eq!(names(&fs.ls("/").await.unwrap()), ["/a", "/top"], "{what}");
        // Nothing is left over on the one connection.
        assert!(!fake.take_commands().iter().any(|c| c.starts_with("USER")));
    }
}

// spec: none
// A directory whose only file has its name looks like a file to `LIST`.
#[tokio::test]
async fn a_directory_with_a_file_of_its_name() {
    let behaviour = tree()
        .list_only()
        .directory("/x")
        .file("/x/x", pattern(1, 2));
    let (_, fs) = start(behaviour).await;
    assert_eq!(names(&fs.ls("/x").await.unwrap()), ["/x/x"]);
    assert!(fs.info("/x").await.unwrap().is_dir());
    assert!(fs.info("/x/x").await.unwrap().is_file());
}

// spec: none
// Servers that take a name with brackets for a pattern answer with success
// and nothing (vsftpd), an error inside of a success, or another file (a
// home router). Believing it would make a full directory look empty.
#[tokio::test]
async fn names_that_look_like_patterns() {
    for (mut behaviour, patterns) in [(tree(), false), (tree(), true), (tree().list_only(), true)] {
        behaviour.patterns = patterns;
        let behaviour = behaviour
            .directory("/a/d[1]")
            .file("/a/d[1]/inner", pattern(1, 2))
            .file("/a/d[1]/x[2]", pattern(1, 4))
            .file("/a/d[1]/x2", pattern(1, 6))
            .directory("/a/d1")
            .file("/a/d1/wrong", pattern(1, 8));
        let (_, fs) = start(behaviour).await;
        let inside = fs.ls("/a/d[1]").await.unwrap();
        let expected = ["/a/d[1]/inner", "/a/d[1]/x2", "/a/d[1]/x[2]"];
        assert_eq!(names(&inside), expected);
        assert!(fs.info("/a/d[1]").await.unwrap().is_dir());
        for (name, size) in [("inner", 2), ("x[2]", 4), ("x2", 6)] {
            let info = fs.info(&format!("/a/d[1]/{name}")).await.unwrap();
            assert_eq!(info.size, size, "{name}");
            assert_eq!(fs.ls(&info.name).await.unwrap(), [info]);
        }
        assert!(!fs.exists("/a/d[1]/x[3]").await.unwrap());
        assert_eq!(
            kind(fs.rmdir("/a/d[1]").await),
            ErrorKind::DirectoryNotEmpty
        );
    }
}

// spec: RFC3659:7.5:1, RFC3659:7.5:2, RFC3659:7.5:3, RFC3659:7.5:4
// spec: RFC3659:7.2:10, RFC3659:7.2:11, RFC3659:7.2:12, RFC3659:7.2:17
// spec: RFC3659:7.2:27, RFC3659:7.5.1:1, RFC3659:7.5.1:2, RFC3659:7.5.1.2:1
// spec: RFC3659:7.5.1.2:2, RFC3659:7.5.1.2:3, RFC3659:7.5.1.4:1
// spec: RFC3659:7.5.1.4:2, RFC3659:7.5.1.5:1, RFC3659:7.5.1.5:2
// spec: RFC3659:7.5.1.6:1, RFC3659:7.5.2:2, RFC3659:7.5.10:1
// spec: RFC3659:7.6.1:1, RFC3659:7.6.2:1, RFC3659:7.6.2:2, RFC3659:7.3.1:3
// spec: RFC3659:7.3.1:4, RFC3659:7.3.1:5, RFC3659:7.3.1:6, RFC3659:6.1:1
// spec: RFC3659:6.1:2, RFC3659:6.2.1:4
// RFC 3659, 7.5: fact names in any case and order, any of them missing,
// unknown ones passed on with their value as it is. The directory and its
// parent are no entries, wherever and however often they appear.
#[tokio::test]
async fn facts_of_every_kind() {
    let data = "Type=CDIR; /odd\r\n\
                SIZE=7;Type=File;Modify=20261218214908.5;X.Note=Ab=C;Unique=aB; one\r\n\
                type=pdir; ..\r\n\
                type=cdir; .\r\n\
                type=OS.Unix=slink:/x;size=9; link\r\n\
                \x20no facts\r\n\
                type=dir;size=4096;modify=never; /odd/two\r\n\
                type=pdir; /\r\n\
                type=file;size=1; twice\r\n\
                type=dir; twice\r\n\
                type=file; \r\n\
                type=file;size=3; ../../etc/passwd\r\n\
                type=file;size=3; ..\r\n\
                type=file;size=x; last";
    let behaviour = Behaviour::default()
        .directory("/odd")
        .listing("/odd", data.as_bytes());
    let (_, fs) = start(behaviour).await;
    let entries = fs.ls("/odd").await.unwrap();
    let listed: Vec<_> = entries
        .iter()
        .map(|e| (e.name.as_str(), e.file_type, e.size))
        .collect();
    assert_eq!(
        listed,
        [
            ("/odd/one", FileType::File, 7),
            ("/odd/link", FileType::Other, 0),
            ("/odd/no facts", FileType::Other, 0),
            ("/odd/two", FileType::Directory, 0),
            ("/odd/twice", FileType::File, 1),
            ("/odd/twice", FileType::Directory, 0),
            ("/odd/last", FileType::File, 0),
        ]
    );
    assert_eq!(entries[0].extra["x.note"], Value::from("Ab=C"));
    assert_eq!(entries[0].extra["unique"], Value::from("aB"));
    let modified = UNIX_EPOCH + Duration::from_millis(1_797_630_548_500);
    assert_eq!(entries[0].modified, Some(modified));
    // As in the reference, the server's own word for the type.
    assert_eq!(entries[1].extra["type"], Value::from("OS.Unix=slink:/x"));
    assert_eq!(entries[3].modified, None);
    assert_eq!(entries[3].extra["modify"], Value::from("never"));
}

// spec: RFC3659:7.2:14
// RFC 3659, 7.2: one thing of several types has several entries in the reply
// to `MLST`. The first counts.
#[tokio::test]
async fn several_entries_for_one_path() {
    let raw = "250-x\r\n type=dir; /a\r\n type=file;size=3; /a\r\n250 End\r\n";
    let (_, fs) = start(Behaviour::default().reply("MLST", raw)).await;
    assert!(fs.info("/a").await.unwrap().is_dir());

    let empty = Behaviour::default().reply("MLST", "250 nothing\r\n");
    let (_, fs) = start(empty).await;
    assert_eq!(kind(fs.info("/a").await), ErrorKind::Protocol);
}

// spec: none
// RFC 3659, 7.3 would have undecodable names treated as octets. A name here
// is text, so the listing fails and says what helps; with `latin-1` every
// name works, and is sent back as the same octets (2.2).
#[tokio::test]
async fn names_that_are_not_utf_8() {
    let line = b"type=file;size=1; a\xe4\xff\r\n";
    let behaviour = Behaviour::default().directory("/d").listing("/d", line);
    let fake = Fake::start(behaviour).await;
    let error = filesystem(&fake, &[]).ls("/d").await.unwrap_err();
    assert!(error.message().contains("latin-1"), "{error}");
    let fs = filesystem(&fake, &[("encoding", Value::from("latin-1"))]);
    assert_eq!(names(&fs.ls("/d").await.unwrap()), ["/d/aäÿ"]);
}

// spec: RFC3659:2.2:2, RFC3659:6.2:2, RFC3659:6.2:3, RFC3659:6.2:4
// spec: RFC3659:6.2.1:1, RFC3659:6.2.1:2, RFC3659:6.2.1:3, RFC3659:2.2.1:1
// spec: RFC959:4.1.3:1, RFC959:8:2
// RFC 3659, 6.2: what is sent is absolute, has no double or trailing slash,
// and keeps its case and spaces.
#[tokio::test]
async fn paths_are_sent_in_one_form() {
    let (fake, fs) = start(tree()).await;
    for path in ["/A/ b ", "A/ b ", "//A// b //"] {
        assert!(!fs.exists(path).await.unwrap());
        assert_eq!(fake.take_commands(), ["MLST /A/ b "], "{path:?}");
    }
    fs.ls("").await.unwrap();
    assert_eq!(fake.take_commands(), ["EPSV", "MLSD /"]);
    for path in ["/a/../b", "..", "/a/.", "/a\r\nDELE b"] {
        assert_eq!(kind(fs.info(path).await), ErrorKind::InvalidInput);
        assert_eq!(kind(fs.mkdir(path, true).await), ErrorKind::InvalidInput);
        assert_eq!(
            kind(fs.mv_file("/top", path).await),
            ErrorKind::InvalidInput
        );
    }
    assert!(fake.take_commands().is_empty());
    assert!(fake.paths().contains(&"/top".to_owned()));
}

// spec: RFC3659:2.2.2:2
// RFC 3659, 2.2.2: patterns are matched by the client, over listings.
#[tokio::test]
async fn find_lists_every_directory() {
    for behaviour in [tree(), tree().list_only()] {
        let (_, fs) = start(behaviour).await;
        let found = fs.find("/", &FindOptions::default()).await.unwrap();
        let expected = ["/a/ sp [1] ä", "/a/f", "/a/sub/g", "/top"];
        assert_eq!(names(&found), expected);
    }
}

// spec: none
// RFC 3659, 7.2 wants long lines to be handled; one of 900 kB is. The limit
// of 1 MiB keeps an endless line from using up the memory.
#[tokio::test]
async fn long_lines() {
    for (length, fits) in [(900_000, true), (1_200_000, false)] {
        let line = format!("type=file; {}\r\n", "x".repeat(length));
        let behaviour = Behaviour::default()
            .directory("/d")
            .listing("/d", line.as_bytes());
        let (_, fs) = start(behaviour).await;
        match fs.ls("/d").await {
            Ok(entries) => assert!(fits && entries[0].name.len() == length + 3),
            Err(e) => assert!(!fits && e.kind() == ErrorKind::Protocol, "{e}"),
        }
    }
}

// spec: none
// Entries followed by an error: the listing is incomplete, and must not pass
// for a smaller directory. RFC 959, 5.4 has the 426, 451 and 550 for it.
#[tokio::test]
async fn a_listing_that_breaks_off_is_an_error() {
    let cases = ["426 cut\r\n", "450 cut\r\n", "451 cut\r\n", "550 cut\r\n"]
        .into_iter()
        .flat_map(|raw| [(raw, tree()), (raw, tree().list_only())])
        .map(|(raw, mut behaviour)| async move {
            behaviour.broken_off = Some(raw);
            let (_fake, fs) = start(behaviour).await;
            let error = fs.ls("/a").await.unwrap_err();
            assert!(error.message().contains("cut"), "{error}");
            assert_eq!(error.path(), Some("/a"));
            assert!(fs.ls_pages("/a").next().await.unwrap().is_err());
        });
    // Together, because most are retried with pauses.
    futures::future::join_all(cases).await;
}

// spec: none
// Pages arrive before the listing is over and hold the same as `ls`. One
// that is given up costs its connection, not the next operation.
#[tokio::test]
async fn pages() {
    let mut data = String::new();
    for i in 0..2500 {
        data += &format!("type=file;size={i}; f{i}\r\n");
    }
    let behaviour = Behaviour::default()
        .directory("/d")
        .listing("/d", data.as_bytes());
    let (_, fs) = start(behaviour).await;
    let pages: Vec<_> = fs.ls_pages("/d").map(Result::unwrap).collect().await;
    assert!(pages.len() >= 3, "{}", pages.len());
    assert_eq!(pages.concat(), fs.ls("/d").await.unwrap());
    assert_eq!(pages.concat().len(), 2500);

    let first = fs.ls_pages("/d").next().await.unwrap().unwrap();
    assert!(first.len() >= 1000);
    assert!(fs.info("/d").await.unwrap().is_dir());

    let mut missing = fs.ls_pages("/none");
    assert_eq!(kind(missing.next().await.unwrap()), ErrorKind::NotFound);
    assert!(missing.next().await.is_none());
}

// spec: RFC3659:7.2.1:1, RFC3659:7.2.1:4, RFC959:4.2:32, RFC959:4.2:33
// spec: RFC959:4.2.1:2, RFC959:4.2.2:29, RFC959:4.2.2:30, RFC959:4.2.2:31
// spec: RFC959:4.2.2:32, RFC959:4.2.2:33, RFC959:4.2.2:35, RFC959:4.2.2:37
// spec: RFC959:4.2.2:39, RFC959:4.2:21, RFC959:4.2:23, RFC959:4.2:26
// spec: RFC959:4.2:28, RFC959:4.1.1:11, RFC3659:2.2.1:2
// RFC 959, 4.2: kinds by known code, else by first digit, whatever 5.4 lists
// for the command.
#[tokio::test]
async fn refusals_have_a_kind() {
    use ErrorKind::{InvalidInput, Io, PermissionDenied, Protocol, Unsupported};
    for (code, expected) in [
        ("500", Protocol),
        ("501", Protocol),
        ("502", Unsupported),
        ("503", Protocol),
        ("504", Unsupported),
        ("530", PermissionDenied),
        ("532", PermissionDenied),
        ("332", PermissionDenied),
        ("551", Io),
        ("552", Io),
        ("599", Io),
    ] {
        let raw = format!("{code} no\r\n");
        let (fake, fs) = start(tree().reply("DELE", &raw)).await;
        let error = fs.rm_file("/top").await.unwrap_err();
        assert_eq!(error.kind(), expected, "{code}");
        assert_eq!(error.path(), Some("/top"));
        assert_eq!(fake.take_commands(), ["DELE /top"], "{code}");
    }
    // 553 is about the name, unless what is there explains it.
    let (_, fs) = start(tree().reply("MLST", "553 bad name\r\n")).await;
    assert_eq!(kind(fs.info("/top").await), InvalidInput);
    for (code, expected) in [("553", InvalidInput), ("550", PermissionDenied)] {
        let raw = format!("{code} no\r\n");
        let (_, fs) = start(tree().reply("MKD", &raw)).await;
        assert_eq!(kind(fs.mkdir("/a/x", false).await), expected, "{code}");
    }
    // 500 to a known command is about the line: no change to `LIST`.
    let once = tree().once("MLST", "500 line too long\r\n");
    let (fake, fs) = start(once).await;
    assert_eq!(kind(fs.info("/top").await), Protocol);
    assert!(fs.info("/top").await.unwrap().is_file());
    let expected = ["MLST /top", "MLST /", "MLST /top"];
    assert_eq!(fake.take_commands(), expected);
}

// spec: none
// `MLST` in `FEAT`, but not implemented: `LIST` from then on.
#[tokio::test]
async fn a_server_that_announces_too_much() {
    // 502 to a command that only prepares the listing is not about `MLSD`.
    let behaviour = tree().directory("/a/d[1]").once("CWD", "502 no\r\n");
    let (fake, fs) = start(behaviour).await;
    let _ = fs.ls("/a/d[1]").await;
    assert_eq!(fs.ls("/a/sub").await.unwrap().len(), 1);
    assert!(fake.take_commands().contains(&"MLSD /a/sub".to_owned()));
    for code in ["500", "502"] {
        let raw = format!("{code} what?\r\n");
        let behaviour = tree().reply("MLST", &raw).reply("MLSD", &raw);
        let (fake, fs) = start(behaviour).await;
        assert_eq!(fs.ls("/a/sub").await.unwrap().len(), 1);
        assert_eq!(fs.info("/top").await.unwrap().size, 9);
        let commands = fake.take_commands();
        let tried = commands.iter().filter(|c| c.starts_with("MLS")).count();
        assert!(tried <= 2, "{commands:?}");
    }
}

// spec: RFC959:4.2:2, RFC959:4.2.2:26, RFC959:4.2.2:27, RFC959:4.2:25
// RFC 959, 4.2: a 4yz is worth another try. What was done is not done twice,
// so a lost reply to a change is not followed by one.
#[tokio::test]
async fn transient_errors_are_retried() {
    let behaviour = tree()
        .once("MLST", "450 busy\r\n")
        .once("MLSD", "451 later\r\n")
        .once("EPSV", "425 no port\r\n")
        .once("DELE", "450 busy\r\n")
        .once("RNTO", "450 busy\r\n");
    let (fake, fs) = start(behaviour).await;
    assert!(fs.info("/top").await.unwrap().is_file());
    assert_eq!(fs.ls("/a").await.unwrap().len(), 4);
    fake.take_commands();
    fs.mv_file("/top", "/new").await.unwrap();
    let twice = ["RNFR /top", "RNTO /new", "RNFR /top", "RNTO /new"];
    assert_eq!(fake.take_commands(), twice);
    fs.rm_file("/new").await.unwrap();
    assert!(fake.is_spent());

    // "Busy" in place of a listing says nothing about what exists.
    for behaviour in [tree(), tree().list_only()] {
        let (fake, fs) = start(behaviour).await;
        fake.arm(vec![("MLSD", "450 busy\r\n"), ("LIST", "450 busy\r\n")]);
        assert_eq!(fs.ls("/a").await.unwrap().len(), 4);
        fake.arm(vec![("MLST", "450 busy\r\n"), ("LIST", "450 busy\r\n")]);
        assert!(fs.info("/top").await.unwrap().is_file());
    }
    let hidden = tree().list_only().directory("/a/.git");
    let (fake, fs) = start(hidden).await;
    fake.arm(vec![("CWD", "450 busy\r\n")]);
    assert!(fs.info("/a/.git").await.unwrap().is_dir());
    assert!(fake.is_spent());

    let silent = tree().reply("DELE", "");
    let fake = Fake::start(silent).await;
    let fs = filesystem(&fake, &[("timeout", Value::Float(0.3))]);
    let error = fs.rm_file("/top").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    let commands = fake.take_commands();
    let sent = commands.iter().filter(|c| c.starts_with("DELE")).count();
    assert_eq!(sent, 1, "{commands:?}");
}

// spec: RFC959:4.1.3:30, RFC959:4.2.2:19, RFC959:5.3.1:25, RFC959:5.4:26
// spec: RFC959:8:5, RFC959:8:6, RFC959:8:8, RFC959:8:10, RFC1123:4.1.2.13:8
// RFC 959, appendix II: `MKD` with the absolute path. The path in the 257 is
// not needed, so a reply without or with a strange one is a success.
#[tokio::test]
async fn mkdir_is_one_command() {
    let (fake, fs) = start(tree()).await;
    fs.mkdir("/a/new", true).await.unwrap();
    let commands = fake.take_commands();
    assert_eq!(commands, ["MKD /a/new"]);
    fsfast_testkit::ledger::gate("ftp.mkdir.commands", commands.len() as u64);

    fs.mkdir("/p/q/r/s", true).await.unwrap();
    let commands = fake.take_commands();
    let expected = [
        "MKD /p/q/r/s",
        "MKD /p/q/r",
        "MKD /p/q",
        "MKD /p",
        "MKD /p/q",
        "MKD /p/q/r",
        "MKD /p/q/r/s",
    ];
    assert_eq!(commands, expected);
    fsfast_testkit::ledger::gate(
        "ftp.mkdir.three_missing_parents.commands",
        commands.len() as u64,
    );
    for raw in ["257 \"/a \"\"b\"\"\" created\r\n", "250 fine\r\n"] {
        let (_, fs) = start(Behaviour::default().reply("MKD", raw)).await;
        fs.mkdir("/x", false).await.unwrap();
    }
}

// spec: none
// fsspec's `put` makes a tree's directories concurrently, so another of our
// own `MKD`s may make a parent between our two looks at it. vsftpd refuses
// with a 550 that does not say why.
#[tokio::test]
async fn mkdir_of_parents_that_appear_meanwhile() {
    for unix in [false, true] {
        for raced in [vec!["/p"], vec!["/p", "/p/q"], vec!["/p/q"]] {
            let behaviour = Behaviour {
                unix,
                raced: raced.clone(),
                ..Behaviour::default()
            };
            let (fake, fs) = start(behaviour).await;
            fs.mkdir("/p/q/r", true)
                .await
                .unwrap_or_else(|e| panic!("unix={unix} {raced:?}: {e}"));
            assert!(fake.paths().iter().any(|p| p == "/p/q/r/"), "{raced:?}");
        }
    }
}

// spec: RFC959:8:7, RFC959:4.2.2:36
// RFC 959, appendix II: an existing directory is an error, with a code that
// differs between servers and says nothing on most.
#[tokio::test]
async fn why_mkdir_fails() {
    for (name, behaviour) in servers() {
        let what = format!("{name} {:?} unix={}", behaviour.missing, behaviour.unix);
        let (fake, fs) = start(behaviour.directory("/locked")).await;
        let before = fake.paths();
        for parents in [false, true] {
            for there in ["/a", "/a/sub", "/a/f", "/"] {
                let got = kind(fs.mkdir(there, parents).await);
                assert_eq!(got, ErrorKind::AlreadyExists, "{there} {what}");
            }
            let got = kind(fs.mkdir("/locked/x", parents).await);
            assert_eq!(got, ErrorKind::PermissionDenied, "{what}");
        }
        let got = kind(fs.mkdir("/none/x", false).await);
        assert_eq!(got, ErrorKind::NotFound, "{what}");
        let got = kind(fs.mkdir("/a/f/x", false).await);
        assert_eq!(got, ErrorKind::NotADirectory, "{what}");
        assert_eq!(fake.paths(), before, "{what}");
        fs.makedirs("/a/sub", true).await.unwrap();
    }
    let (_, fs) = start(tree().reply("MKD", "521 \"/a\" exists\r\n")).await;
    assert_eq!(kind(fs.mkdir("/a", false).await), ErrorKind::AlreadyExists);
}

// spec: RFC959:4.1.3:27, RFC959:4.1.3:29, RFC959:5.3.1:23, RFC959:5.3.1:24
// spec: RFC959:5.4:24, RFC959:5.4:25, RFC959:8:4, RFC959:4.2.2:18
// RFC 959, 4.1.3: `DELE` for files, `RMD` for directories. Why either is
// refused is found out afterwards, at no cost when it is not.
#[tokio::test]
async fn deleting() {
    for (name, behaviour) in servers() {
        let what = format!("{name} {:?} unix={}", behaviour.missing, behaviour.unix);
        let behaviour = behaviour
            .directory("/locked")
            .directory("/locked/d")
            .file("/locked/f", pattern(1, 1));
        let (fake, fs) = start(behaviour).await;
        fs.rm_file("/a/f").await.unwrap();
        fs.rmdir("/a/empty").await.unwrap();
        let commands = fake.take_commands();
        assert_eq!(commands, ["DELE /a/f", "RMD /a/empty"]);
        fsfast_testkit::ledger::gate("ftp.rm_file.commands", commands.len() as u64 - 1);

        let before = fake.paths();
        use ErrorKind::*;
        for (path, rm, rmdir) in [
            ("/a/f", NotFound, NotFound),
            ("/a/sub", IsADirectory, DirectoryNotEmpty),
            ("/locked/f", PermissionDenied, NotADirectory),
            ("/locked/d", IsADirectory, PermissionDenied),
        ] {
            assert_eq!(kind(fs.rm_file(path).await), rm, "{path} {what}");
            assert_eq!(kind(fs.rmdir(path).await), rmdir, "{path} {what}");
        }
        assert_eq!(fake.paths(), before);
    }
}

// spec: RFC959:4.1.3:2, RFC959:4.1.3:17, RFC959:4.1.3:18, RFC959:4.1.3:19
// spec: RFC959:4.2.2:22, RFC959:5.3.1:20, RFC959:5.3.1:21, RFC959:5.4:22
// spec: RFC959:5.4:23, RFC959:6:6, RFC1123:4.1.2.13:7
// RFC 959, 4.1.3: `RNFR`, a 350, and at once `RNTO` on the same connection.
#[tokio::test]
async fn renaming() {
    for (name, behaviour) in servers() {
        let what = format!("{name} {:?} unix={}", behaviour.missing, behaviour.unix);
        let (fake, fs) = start(behaviour).await;
        fs.mv_file("/a/f", "/a/moved").await.unwrap();
        let commands = fake.take_commands();
        assert_eq!(commands, ["RNFR /a/f", "RNTO /a/moved"]);
        fsfast_testkit::ledger::gate("ftp.mv_file.commands", commands.len() as u64);
        fs.mv_file("/a/moved", "/a/moved").await.unwrap();
        assert!(fake.take_commands().is_empty());

        // Onto an existing file.
        fs.mv_file("/a/moved", "/top").await.unwrap();
        assert_eq!(fake.content("/top"), pattern(1, 3));

        let before = fake.paths();
        for (from, to, expected) in [
            ("/none", "/x", ErrorKind::NotFound),
            ("/top", "/none/x", ErrorKind::NotFound),
            ("/top", "/a/sub", ErrorKind::IsADirectory),
        ] {
            let got = kind(fs.mv_file(from, to).await);
            assert_eq!(got, expected, "{from} {to} {what}");
        }
        assert_eq!(fake.paths(), before);
    }
}

// spec: none
// Some servers do not replace a file: it is set aside first and deleted once
// the rename has worked. Where that was not the reason, it is put back.
#[tokio::test]
async fn renaming_on_a_server_that_does_not_replace() {
    for (_, mut behaviour) in servers() {
        behaviour.replaces = false;
        let (fake, fs) = start(behaviour).await;
        fs.mv_file("/a/f", "/top").await.unwrap();
        assert_eq!(fake.content("/top"), pattern(1, 3));
        let got = kind(fs.mv_file("/a/sub", "/top").await);
        assert_eq!(got, ErrorKind::AlreadyExists);
        assert_eq!(fake.content("/top"), pattern(1, 3));
        assert_eq!(fake.paths().len(), 6, "{:?}", fake.paths());
    }
    for replaces in [false, true] {
        let mut behaviour = tree().file("/stuck", pattern(1, 20));
        behaviour.replaces = replaces;
        let (fake, fs) = start(behaviour).await;
        let before = fake.paths();
        fs.mv_file("/stuck", "/top").await.unwrap_err();
        assert_eq!(fake.paths(), before);
        assert_eq!(fake.content("/top"), pattern(1, 9));
    }
}

// spec: none
// Operations at the same time use several connections, never more than
// allowed, and wait for a free one no longer than `timeout`.
#[tokio::test]
async fn connections_are_shared_and_limited() {
    let fake = Fake::start(tree()).await;
    let fs = filesystem(&fake, &[("connections", Value::Int(3))]);
    let all = futures::future::join_all((0..20).map(|_| fs.info("/top"))).await;
    assert!(all.iter().all(Result::is_ok));
    let commands = fake.take_commands();
    let logins = commands.iter().filter(|c| c.starts_with("USER")).count();
    assert!((2..=3).contains(&logins), "{logins}");

    let mut data = String::new();
    for i in 0..5000 {
        data += &format!("type=file; f{i}\r\n");
    }
    let busy = tree().listing("/a", data.as_bytes());
    let fake = Fake::start(busy).await;
    let one = [
        ("connections", Value::Int(1)),
        ("timeout", Value::Float(0.3)),
    ];
    let fs = filesystem(&fake, &one);
    let mut pages = fs.ls_pages("/a");
    pages.next().await.unwrap().unwrap();
    let started = std::time::Instant::now();
    let error = fs.info("/top").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Timeout);
    // Once, not once per attempt (at least 1.5 s).
    let waited = started.elapsed();
    assert!(waited < Duration::from_millis(1400), "{waited:?}");
    assert!(error.message().contains("all 1 connections"), "{error}");
}

// spec: none
// A connection the server closed while it was idle is replaced unnoticed,
// also for commands that are not sent twice.
#[tokio::test]
async fn a_closed_idle_connection_is_replaced() {
    let mut behaviour = tree();
    behaviour.last_words = Some(("DELE", b"421 idle for too long\r\n".to_vec()));
    let (fake, fs) = start(behaviour).await;
    fs.rm_file("/top").await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    fs.rm_file("/a/f").await.unwrap();
    fs.close().await.unwrap();
    assert!(!fake.paths().contains(&"/a/f".to_owned()));
    assert!(fs.info("/a").await.unwrap().is_dir(), "usable after close");
}

// spec: RFC959:8:1, RFC4217:16:1
// RFC 959, 8: port 21. The names and defaults are those of fsspec's
// `FTPFileSystem` (`ftp.py:49-62`).
#[test]
fn options_are_those_of_the_reference() {
    let host = ("host", Value::from("h"));
    let config = FtpConfig::from_options(options(std::slice::from_ref(&host))).unwrap();
    assert_eq!((config.port, DEFAULT_PORT), (21, 21));
    assert_eq!(config.timeout, Duration::from_secs(30));
    assert_eq!(config.connections, 4);
    assert_eq!(config.login.user, b"anonymous");

    let secured = options(&[host.clone(), ("tls", Value::Bool(true))]);
    assert!(FtpConfig::from_options(secured).unwrap().tls.is_some());

    let all = options(&[
        host.clone(),
        ("port", Value::Int(2121)),
        ("username", Value::from("ä")),
        ("password", Value::from("p")),
        ("acct", Value::from("c")),
        ("block_size", Value::Int(65536)),
        ("tempdir", Value::from("/tmp")),
        ("timeout", Value::Int(5)),
        ("encoding", Value::from("Latin_1")),
        ("tls", Value::Bool(false)),
        ("use_listings_cache", Value::Bool(false)),
    ]);
    let config = FtpConfig::from_options(all).unwrap();
    assert_eq!(config.login.user, b"\xe4");
    assert!(!format!("{config:?}").contains("\"p\""));

    use ErrorKind::{InvalidInput, Unsupported};
    for (name, value, expected) in [
        ("hots", Value::from("h"), InvalidInput),
        ("port", Value::Int(0), InvalidInput),
        ("port", Value::Int(70_000), InvalidInput),
        ("timeout", Value::Int(0), InvalidInput),
        ("connections", Value::Int(0), InvalidInput),
        ("encoding", Value::from("utf-16"), Unsupported),
        ("tls", Value::from("tls"), Unsupported),
        ("ssl_context", Value::from("x"), Unsupported),
    ] {
        let got = FtpConfig::from_options(options(&[host.clone(), (name, value)]));
        assert_eq!(kind(got), expected, "{name}");
    }
    assert_eq!(kind(FtpConfig::from_options(Options::new())), InvalidInput);
}
