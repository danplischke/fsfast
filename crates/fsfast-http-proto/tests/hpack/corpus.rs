//! G11: the stories of the `hpack-test-case` corpus, blocks of several other
//! encoders with the fields they stand for (`corpus-data/README`).

use std::path::{Path, PathBuf};

use fsfast_http_proto::hpack::{Decoder, Encoder, FieldRef};

use crate::{Fields, decode, encode};

/// What the corpus files use of JSON.
enum Json {
    Null,
    Number(u64),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn list(&self) -> &[Json] {
        match self {
            Json::List(items) => items,
            _ => panic!("no list"),
        }
    }

    fn text(&self) -> &str {
        match self {
            Json::Text(text) => text,
            _ => panic!("no string"),
        }
    }
}

fn next(src: &mut std::str::Chars<'_>) -> char {
    src.find(|c| !c.is_whitespace() && *c != ',' && *c != ':')
        .expect("an end")
}

fn string(src: &mut std::str::Chars<'_>) -> String {
    let mut out = String::new();
    loop {
        match src.next().expect("an end of string") {
            '"' => return out,
            '\\' => match src.next().unwrap() {
                'u' => {
                    let hex: String = src.by_ref().take(4).collect();
                    let code = u32::from_str_radix(&hex, 16).unwrap();
                    out.push(char::from_u32(code).expect("no surrogates in the corpus"));
                }
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                c @ ('"' | '\\' | '/') => out.push(c),
                c => panic!("escape {c}"),
            },
            c => out.push(c),
        }
    }
}

/// The value that starts with `first`, or `None` at the end of its container.
fn value(src: &mut std::str::Chars<'_>, first: char) -> Option<Json> {
    Some(match first {
        ']' | '}' => return None,
        '"' => Json::Text(string(src)),
        '[' => {
            let mut items = Vec::new();
            loop {
                let c = next(src);
                let Some(item) = value(src, c) else { break };
                items.push(item);
            }
            Json::List(items)
        }
        '{' => {
            let mut members = Vec::new();
            loop {
                match next(src) {
                    '}' => break,
                    '"' => {
                        let key = string(src);
                        let c = next(src);
                        members.push((key, value(src, c).unwrap()));
                    }
                    c => panic!("{c} for a key"),
                }
            }
            Json::Object(members)
        }
        'n' => {
            src.by_ref().take(3).for_each(drop);
            Json::Null
        }
        digit => {
            let mut n = u64::from(digit.to_digit(10).expect("a number"));
            let mut peek = src.clone();
            while let Some(d) = peek.next().and_then(|c| c.to_digit(10)) {
                n = n * 10 + u64::from(d);
                src.next();
            }
            Json::Number(n)
        }
    })
}

/// The story files below `dir`, one directory per encoder, sorted.
fn stories(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for encoder in std::fs::read_dir(dir).unwrap() {
        let encoder = encoder.unwrap().path();
        if !encoder.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&encoder).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_some_and(|e| e == "json") {
                out.push(file);
            }
        }
    }
    out.sort();
    out
}

// plan: G11
// spec: none
// Each story shares one connection's tables. Its blocks decode to its
// fields, and our encoder's blocks for the same fields decode back. The
// `raw-data` stories have fields only.
#[test]
fn g11_the_stories_of_the_corpus() {
    let dir = std::env::var_os("FSFAST_HPACK_CORPUS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hpack/corpus-data"),
        PathBuf::from,
    );
    let (mut blocks, mut encoders) = (0, std::collections::BTreeSet::new());
    for path in stories(&dir) {
        let text = std::fs::read_to_string(&path).unwrap();
        let mut src = text.chars();
        let first = next(&mut src);
        let story = value(&mut src, first).unwrap();
        let mut theirs = Decoder::new();
        let mut ours = Encoder::new();
        let mut back = Decoder::new();
        theirs.set_max_header_list_size(1 << 24);
        back.set_max_header_list_size(1 << 24);
        for (n, case) in story.get("cases").expect("cases").list().iter().enumerate() {
            let at = || format!("{} case {n}", path.display());
            let fields: Fields = case
                .get("headers")
                .unwrap()
                .list()
                .iter()
                .map(|pair| match pair {
                    Json::Object(members) => {
                        let (name, value) = &members[0];
                        (name.clone().into_bytes(), value.text().into())
                    }
                    _ => panic!("no field"),
                })
                .collect();
            if let Some(&Json::Number(size)) = case.get("header_table_size") {
                let size = u32::try_from(size).unwrap();
                theirs.set_max_table_size(size);
                ours.set_peer_max_table_size(size);
                back.set_max_table_size(size);
            }
            if let Some(wire) = case.get("wire") {
                let wire = crate::hex(wire.text());
                assert_eq!(decode(&mut theirs, &wire), Ok(fields.clone()), "{}", at());
                blocks += 1;
                encoders.insert(path.parent().unwrap().to_path_buf());
            }
            let refs: Vec<_> = fields.iter().map(|(n, v)| FieldRef::new(n, v)).collect();
            let block = encode(&mut ours, &refs);
            assert_eq!(decode(&mut back, &block), Ok(fields), "{}", at());
        }
    }
    println!("{blocks} blocks of {} encoders", encoders.len());
    assert!(blocks > 500 && encoders.len() >= 14, "{blocks} blocks");
}
