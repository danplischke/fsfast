//! The link matchers against fsspec's own patterns.
//!
//! The expected values of the fixed cases were printed by Python 3.13 with
//! the two patterns of fsspec's `implementations/http.py`; the property
//! tests compare with the `regex` crate, which the matchers replaced.

use std::cell::Cell;
use std::hint::black_box;
use std::time::Instant;

use fsfast_http::links::extract_links;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use regex::Regex;

/// fsspec's `ex` and `ex2` as fsfast used them before. Python's `\s` also
/// matches U+001C to U+001F, which this crate's does not.
struct Oracle {
    href: Regex,
    bare: Regex,
}

impl Oracle {
    fn new() -> Self {
        Self {
            href: Regex::new(
                r#"<(a|A)[\s\x1C-\x1F]+(?:[^>]*?[\s\x1C-\x1F]+)?(href|HREF)=["'](?P<url>[^"']+)"#,
            )
            .unwrap(),
            bare: Regex::new(r"(?P<url>http[s]?://[-a-zA-Z0-9@:%_+.~#?&/=]+)").unwrap(),
        }
    }

    fn hrefs<'a>(&self, text: &'a str) -> Vec<&'a str> {
        self.href
            .captures_iter(text)
            .map(|c| c.name("url").unwrap().as_str())
            .collect()
    }

    fn links<'a>(&self, text: &'a str) -> Vec<&'a str> {
        let mut out: Vec<_> = self.bare.find_iter(text).map(|m| m.as_str()).collect();
        out.extend(self.hrefs(text));
        out
    }
}

/// A page, and what `[u[2] for u in ex.findall(page)]` gives.
#[rustfmt::skip]
const HREF: &[(&str, &[&str])] = &[
    ("<a href=\"x\">", &["x"]),
    ("<A HREF='x'>", &["x"]),
    ("<a Href=\"x\">", &[]),
    ("<a HREf=\"x\">", &[]),
    ("<b href=\"x\">", &[]),
    ("<ahref=\"x\">", &[]),
    ("<a>x href=\"x\"", &[]),
    ("<a/href=\"x\">", &[]),
    ("<a\n\thref=\"x\">", &["x"]),
    ("<a\u{3000}\u{1c}href=\"x\">", &["x"]),
    ("<a\u{200b}href=\"x\">", &[]),
    ("<a k=\"v\" href=\"x\">", &["x"]),
    ("<a k=\"v\"href=\"x\">", &[]),
    ("<a k=\"v\"\u{a0}href=\"x\">", &["x"]),
    ("<a data-href=\"x\">", &[]),
    ("<a h href=\"x\">", &["x"]),
    ("<a hhref=\"x\">", &[]),
    ("<a href=\"1\" href=\"2\">", &["2"]),
    ("<a href=\"1\" href=\"2\" href=\"3\">", &["2"]),
    ("<a href=\"1\" k href=\"2\">", &["2"]),
    ("<a href=\"1\" href=\"\">", &["1"]),
    ("<a href=\"1\" href=x>", &["1"]),
    ("<a href=\"1\"> href=\"2\"", &["1"]),
    ("<a href=\"\" href=\"2\">", &["2"]),
    ("<a href=\"\">", &[]),
    ("<a href='\">", &[]),
    ("<a href=\"", &[]),
    ("<a href=", &[]),
    ("<a href=\"x", &["x"]),
    ("<a href = \"x\">", &[]),
    ("<a href=x>", &[]),
    ("<a href=\"x'y\">", &["x"]),
    ("<a href=\"x>y\">", &["x>y"]),
    ("<a href=\">\">", &[">"]),
    ("<a href=\"a\nb\">", &["a\nb"]),
    ("<a href=\"\u{e9}\u{1f600}\">", &["\u{e9}\u{1f600}"]),
    ("<a k=\">\" href=\"x\">", &[]),
    ("<a <a href=\"x\">", &["x"]),
    ("<a k <a href=\"x\">", &["x"]),
    ("<a  <a  href=\"x\">", &["x"]),
    ("<a href=\"1\"<a href=\"2\">", &["2"]),
    ("<a href=\"1\" <a href=\"2\">", &["2"]),
    ("<a href=\"1\n<a href=\"2\">", &["2"]),
    ("<a ><a href=\"x\">", &["x"]),
    ("<<a href=\"x\">", &["x"]),
    ("<a", &[]),
    ("<a ", &[]),
    ("", &[]),
    ("<a href=\"1\"> <a k> <a href=\"2\">", &["1", "2"]),
    ("<\u{e9}a href=\"x\">", &[]),
    ("<a \u{e9}\u{2003}href=\"x\">", &["x"]),
];

/// A page, and what `ex2.findall(page)` gives.
#[rustfmt::skip]
const BARE: &[(&str, &[&str])] = &[
    ("http://h/x", &["http://h/x"]),
    ("https://h/x", &["https://h/x"]),
    ("HTTP://h/x", &[]),
    ("httpss://h/x", &[]),
    ("http://", &[]),
    ("https://", &[]),
    ("http:// x", &[]),
    ("http:/x", &[]),
    ("httphttp://h", &["http://h"]),
    ("https:http://h", &["http://h"]),
    ("http://http://h https://i", &["http://http://h", "https://i"]),
    ("http://a\"http://b", &["http://a", "http://b"]),
    ("see http://h/-a0@:%_+.~#?&/= .", &["http://h/-a0@:%_+.~#?&/="]),
    ("http://h/a,b;c!d(e)*[f]$", &["http://h/a"]),
    ("http://\u{e9}", &[]),
    ("http://h/\u{e9}http://i", &["http://h/", "http://i"]),
    ("http://[::1]/x", &[]),
    ("http://h/100%/%zz", &["http://h/100%/%zz"]),
    ("xhttp://h", &["http://h"]),
    ("http://h\nhttp://i", &["http://h", "http://i"]),
    ("htthttp://h", &["http://h"]),
    ("http", &[]),
];

// spec: none
// Source: fsspec 2026.9.0, implementations/http.py:27 (`ex`), run by Python.
#[test]
fn href_targets_are_pythons() {
    let oracle = Oracle::new();
    for (page, expected) in HREF {
        assert_eq!(extract_links(page, false), *expected, "{page:?}");
        assert_eq!(oracle.hrefs(page), *expected, "oracle: {page:?}");
    }
}

// spec: none
// Source: fsspec 2026.9.0, implementations/http.py:28 (`ex2`), run by Python.
#[test]
fn bare_urls_are_pythons() {
    let oracle = Oracle::new();
    for (page, expected) in BARE {
        assert_eq!(extract_links(page, true), *expected, "{page:?}");
        assert_eq!(oracle.links(page), *expected, "oracle: {page:?}");
    }
}

// spec: none
// Source: fsspec 2026.9.0, implementations/http.py:28 (`ex2`). RFC 3986, 2.2
// and 2.3, allows ten more characters in a URL, and 3.1 asks to accept
// "HTTP" too; fsspec ends or misses the URL there and fsfast follows it.
#[test]
fn bare_urls_end_at_ten_characters_of_rfc_3986() {
    // unreserved, gen-delims, sub-delims, and the `%` of pct-encoded.
    let rfc = |c: char| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c);
    let mut missing = String::new();
    for c in (0..=127u8).map(char::from) {
        let page = format!("http://h/{c}");
        let taken = extract_links(&page, true) == [page.as_str()];
        assert!(rfc(c) || !taken, "{c:?} is in no URL");
        if rfc(c) && !taken {
            missing.push(c);
        }
    }
    assert_eq!(missing, "!$'()*,;[]");
    assert!(extract_links("HTTP://h/", true).is_empty());
}

/// Pages of tags that match, nearly match, or are cut into pieces.
fn page() -> impl Strategy<Value = String> {
    let space = || {
        prop::sample::select(vec![
            " ", " ", " ", " ", " ", "  ", "\n", "\t ", "\u{1c}", "\u{1f}", "\u{85}", "\u{a0}",
            "\u{2003}", "\u{3000}", "\u{200b}", "",
        ])
    };
    let quote = || prop::sample::select(vec!["\"", "\"", "\"", "\"", "\"", "\"", "'", "'", ""]);
    let value = "(|x|y/|a/b\\.txt|https?://h/[a-z]{0,3}|[a-z>é ]{1,4}|\\?C=N)";
    let href = (
        prop::sample::select(vec![
            "href=",
            "href=",
            "href=",
            "href=",
            "href=",
            "HREF=",
            "HREF=",
            "Href=",
            "href",
            "hrefhref=",
        ]),
        quote(),
        value,
        quote(),
    )
        .prop_map(|(name, open, value, close)| format!("{name}{open}{value}{close}"));
    let attribute = prop_oneof![
        4 => href,
        1 => prop::sample::select(vec!["k=\"v\"", "k", "h", "data-", "é", "k='>'", "<a"])
            .prop_map(str::to_owned),
    ];
    let tag = (
        prop::sample::select(vec![
            "<a", "<a", "<a", "<a", "<a", "<a", "<A", "<A", "<b", "<ab", "<", "a",
        ]),
        prop::collection::vec((space(), attribute), 1..4),
        prop::sample::select(vec![">", ">", " >", "", "/>"]),
    )
        .prop_map(|(open, attributes, close)| {
            let attributes: String = attributes.iter().map(|(s, a)| format!("{s}{a}")).collect();
            format!("{open}{attributes}{close}")
        });
    let text = prop_oneof![
        "https?://[a-z./:=]{0,5}",
        "(http|https|s|:|/|://|h|\"|'|>|<|é|,| ){0,4}",
    ];
    let pieces = prop::collection::vec(prop_oneof![3 => tag, 1 => text], 0..8);
    (pieces, edits()).prop_map(|(pieces, edits)| edited(&pieces.concat(), &edits))
}

type Edits = Vec<(prop::sample::Index, u8, char)>;

/// None, one or two single-character changes.
fn edits() -> impl Strategy<Value = Edits> {
    let c = prop::sample::select("<aAhref=\"' >s:/\n\u{1d}é".chars().collect::<Vec<_>>());
    prop::collection::vec((any::<prop::sample::Index>(), 0u8..3, c), 0..3)
}

fn edited(text: &str, edits: &Edits) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    for (index, kind, c) in edits {
        let at = index.index(chars.len() + 1);
        match kind {
            0 => chars.insert(at, *c),
            1 if at < chars.len() => chars[at] = *c,
            _ if at < chars.len() => drop(chars.remove(at)),
            _ => {}
        }
    }
    chars.into_iter().collect()
}

// spec: none
// Source: fsspec 2026.9.0, implementations/http.py:27-28, through the `regex`
// crate (plan decision D4).
#[test]
fn links_are_those_of_the_patterns() {
    const CASES: u32 = 10_000;
    let oracle = Oracle::new();
    let (href, bare, several) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let config = Config {
        cases: CASES,
        failure_persistence: None,
        ..Config::default()
    };
    TestRunner::new(config)
        .run(&page(), |page| {
            let hrefs = oracle.hrefs(&page);
            let all = oracle.links(&page);
            prop_assert_eq!(&extract_links(&page, false), &hrefs, "{:?}", page);
            prop_assert_eq!(&extract_links(&page, true), &all, "{:?}", page);
            href.set(href.get() + u32::from(!hrefs.is_empty()));
            several.set(several.get() + u32::from(hrefs.len() > 1));
            bare.set(bare.get() + u32::from(all.len() > hrefs.len()));
            Ok(())
        })
        .unwrap();
    let counts = [href.get(), several.get(), bare.get()];
    println!("href, several, bare: {counts:?} of {CASES}");
    // Comparing pages without links would prove little.
    assert!(counts[0] > CASES / 3, "{counts:?}");
    assert!(counts[1] > CASES / 10, "{counts:?}");
    assert!(counts[2] > CASES / 5, "{counts:?}");
}

/// Median, fastest and slowest of 15 runs of each, alternating.
fn compare(name: &str, mut ours: impl FnMut(), mut old: impl FnMut()) {
    let time = |f: &mut dyn FnMut()| {
        let start = Instant::now();
        f();
        start.elapsed().as_secs_f64() * 1e6
    };
    let mut times = [Vec::new(), Vec::new()];
    for _ in 0..15 {
        times[0].push(time(&mut ours));
        times[1].push(time(&mut old));
    }
    for (who, mut t) in ["ours", "regex"].into_iter().zip(times) {
        t.sort_by(f64::total_cmp);
        println!(
            "{name:<28} {who:<6} {:9.1} us ({:.1} to {:.1})",
            t[7], t[0], t[14]
        );
    }
}

#[test]
#[ignore = "a measurement; run in release with --nocapture"]
fn throughput() {
    use std::fmt::Write as _;

    let oracle = Oracle::new();
    let (mut autoindex, mut table, mut absolute) = (String::new(), String::new(), String::new());
    for i in 0..10_000 {
        // nginx's autoindex, Apache's HTMLTable with icons, absolute links.
        let _ = writeln!(
            autoindex,
            "<a href=\"part-{i:05}.parquet\">part-{i:05}.parquet</a>          25-Dec-2026 10:00     1048576"
        );
        let _ = writeln!(
            table,
            "<tr><td valign=\"top\"><img src=\"/icons/unknown.gif\" alt=\"[   ]\"></td><td>\
             <a class=\"entry\" href=\"part-{i:05}.parquet\">part-{i:05}.parquet</a></td>\
             <td align=\"right\">2026-12-25 10:00  </td><td align=\"right\">1.0M</td></tr>"
        );
        let _ = writeln!(
            absolute,
            "<li><a href=\"https://files.example.org/data/part-{i:05}.parquet\">part-{i:05}</a></li>"
        );
    }
    for (name, page) in [
        ("autoindex", autoindex),
        ("table", table),
        ("absolute", absolute),
    ] {
        assert_eq!(extract_links(&page, true), oracle.links(&page));
        compare(
            &format!("{name}, {} KB", page.len() / 1000),
            || drop(black_box(extract_links(black_box(&page), true))),
            || drop(black_box(oracle.links(black_box(&page)))),
        );
    }
}
