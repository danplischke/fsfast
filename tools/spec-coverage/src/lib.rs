//! The specification-coverage check.
//!
//! A *row* states one requirement of a registered specification: an ID
//! `<doc>:<section>:<n>`, a verbatim quote, a status and a note. A *tag* is a
//! comment `// spec: <id>[, <id>...]` (`# spec:` in Python) directly above a
//! test. The check fails when
//!
//! - a quote does not occur exactly once, as whole words, in the cited
//!   section of the registered text (this is what stops a requirement that
//!   was invented or misremembered: never write a row from memory),
//! - a row with status `tested` has no test that cites it, or a test cites
//!   an ID that does not exist or is not `tested`,
//! - a tag does not stand directly above a test.
//!
//! Everything here is pure: `main.rs` reads the tree and prints the report.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Everything the check reads.
#[derive(Debug, Default, Clone)]
pub struct Input {
    /// `spec-coverage/documents.tsv`.
    pub documents: String,
    /// `spec-coverage/<doc>.tsv` by document name.
    pub rows: BTreeMap<String, String>,
    /// The registered text of each document that is present, by name.
    pub texts: BTreeMap<String, String>,
    /// Source files searched for tags, by path.
    pub sources: BTreeMap<String, String>,
}

/// A registered specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The name rows and IDs use, e.g. `RFC9110`.
    pub name: String,
    /// Path of the plain text, relative to the repository root.
    pub text: String,
    /// Where the text comes from.
    pub source: String,
    /// The text may not be redistributed: it is fetched
    /// (`scripts/fetch-specs.sh`), not committed. Where it is absent its
    /// quotes are counted as unchecked instead of failing the check.
    pub fetched: bool,
}

/// What a row says about its requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// At least one test cites the row.
    Tested,
    /// Not implemented yet; the note names the step that will.
    Planned,
    /// States no behaviour of this program; the note says why.
    NotApplicable,
    /// We follow real servers instead of the text; the note names the
    /// evidence and the test that pins our behaviour.
    Deviation,
}

/// One problem. The check passes when there are none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable code, `SC001`..
    pub code: &'static str,
    /// `file:line` or the row ID.
    pub at: String,
    /// What is wrong.
    pub message: String,
}

/// Row counts of one document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Whether the registered text is present.
    pub text_present: bool,
    /// Rows per status.
    pub by_status: BTreeMap<Status, usize>,
    /// Quotes not checked because a fetched text is absent.
    pub unchecked: usize,
}

/// The outcome of [`check`].
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Every problem found, in a stable order.
    pub findings: Vec<Finding>,
    /// Per registered document.
    pub coverage: BTreeMap<String, Coverage>,
    /// Number of tags read (including `spec: none`).
    pub tags: usize,
}

fn finding(code: &'static str, at: impl Into<String>, message: impl Into<String>) -> Finding {
    Finding {
        code,
        at: at.into(),
        message: message.into(),
    }
}

/// Data lines of a TSV file: `(line number, fields)`, without blank lines
/// and `#` comments.
fn tsv(content: &str) -> impl Iterator<Item = (usize, Vec<&str>)> {
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|(i, line)| (i + 1, line.split('\t').map(str::trim).collect()))
}

/// Parse `documents.tsv`: `name <TAB> text path <TAB> source`, and
/// optionally `<TAB> fetched`.
pub fn documents(content: &str) -> (Vec<Document>, Vec<Finding>) {
    let mut docs: Vec<Document> = Vec::new();
    let mut findings = Vec::new();
    for (line, fields) in tsv(content) {
        let at = format!("spec-coverage/documents.tsv:{line}");
        let (fields, fetched) = match fields.as_slice() {
            [rest @ .., "fetched"] if rest.len() == 3 => (rest, true),
            all => (all, false),
        };
        match fields {
            [name, text, source] if !name.is_empty() && !text.is_empty() => {
                if docs.iter().any(|d| d.name == *name) {
                    findings.push(finding("SC002", at, format!("document {name} twice")));
                } else {
                    docs.push(Document {
                        name: (*name).to_owned(),
                        text: (*text).to_owned(),
                        source: (*source).to_owned(),
                        fetched,
                    });
                }
            }
            _ => findings.push(finding(
                "SC001",
                at,
                "expected: name <TAB> text path <TAB> source [<TAB> fetched]",
            )),
        }
    }
    (docs, findings)
}

/// Collapse every run of whitespace into one space.
fn normalise(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `token` is shaped like a section number (`14.1.2`, `3.2.4.1.1`,
/// `A.2`), with or without the trailing dot RFC headings carry.
fn section_number(token: &str) -> Option<&str> {
    let t = token.strip_suffix('.').unwrap_or(token);
    // Parts are numbers; the first may be one letter (an appendix, `A.2`).
    // `SMB2` or `HTTP/1.1` at the start of a wrapped line is not a number.
    let shaped = !t.is_empty()
        && t.split('.').enumerate().all(|(i, part)| {
            let number = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
            let letter = i == 0 && part.len() == 1 && part.chars().all(|c| c.is_ascii_uppercase());
            number || letter
        })
        && t.chars().any(|c| c.is_ascii_digit());
    shaped.then_some(t)
}

/// The parts of a section number, for ordering: appendix letters sort
/// after every numbered section.
fn section_key(number: &str) -> Vec<u32> {
    number
        .split('.')
        .map(|part| {
            part.parse::<u32>().unwrap_or_else(|_| {
                part.chars().next().map_or(u32::MAX, |c| {
                    u32::MAX - 26 + (c as u32).saturating_sub('A' as u32)
                })
            })
        })
        .collect()
}

/// The number of the heading on `line`, if it is one: a line that starts
/// in the first column with a section number followed by a title. Lines of
/// a table of contents (dot leaders) are not headings.
fn heading(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) || line.contains("....") || line.contains(". . .") {
        return None;
    }
    let (token, rest) = line.split_once(char::is_whitespace)?;
    (!rest.trim().is_empty())
        .then(|| section_number(token))
        .flatten()
}

/// The text of `section` (its heading, body and subsections), whitespace
/// normalised. The section runs from its last heading in the text to the
/// next heading that is not one of its subsections.
///
/// Sections ascend, so a line that starts with an *earlier* section number
/// is a wrapped back reference ("... as specified in section\n3.2.4.2.3.
/// The client ..."), not a heading. A body line that still looks like a
/// later heading can only cut the section short, which rejects a row; it
/// can never make the check accept a quote from elsewhere.
pub fn section_text(text: &str, section: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().rposition(|l| heading(l) == Some(section))?;
    let inside = format!("{section}.");
    let own = section_key(section);
    let len = lines
        .iter()
        .skip(start + 1)
        .position(|l| heading(l).is_some_and(|h| !h.starts_with(&inside) && section_key(h) > own))
        .unwrap_or(lines.len() - start - 1);
    let body: Vec<&str> = lines.iter().skip(start).take(len + 1).copied().collect();
    Some(normalise(&body.join("\n")))
}

/// How often `quote` occurs in `haystack` as whole words (both already
/// whitespace normalised).
pub fn occurrences(haystack: &str, quote: &str) -> usize {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    haystack
        .match_indices(quote)
        .filter(|(at, m)| {
            let before = haystack.get(..*at).and_then(|s| s.chars().next_back());
            let after = haystack.get(at + m.len()..).and_then(|s| s.chars().next());
            !word(before) && !word(after)
        })
        .count()
}

/// A quote must be long enough to be found once: three words, or one token
/// of twelve or more characters.
fn quote_long_enough(quote: &str) -> bool {
    let words: Vec<&str> = quote.split(' ').collect();
    words.len() >= 3 || words.iter().any(|w| w.chars().count() >= 12)
}

fn status(field: &str) -> Option<Status> {
    Some(match field {
        "tested" => Status::Tested,
        "planned" => Status::Planned,
        "not-applicable" => Status::NotApplicable,
        "deviation" => Status::Deviation,
        _ => return None,
    })
}

/// The IDs a run of tag lines names, or `None` for `spec: none`.
fn tag_ids(line: &str) -> Option<Vec<&str>> {
    let t = line.trim_start();
    let rest = t
        .strip_prefix("// spec:")
        .or_else(|| t.strip_prefix("# spec:"))?;
    Some(
        rest.split([',', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

/// Whether the lines after a tag lead to a test: comments and attributes
/// (decorators), then the function. Rust needs a `test` attribute, Python a
/// name that starts with `test`.
fn above_a_test<'a>(python: bool, rest: impl Iterator<Item = &'a str>) -> bool {
    let mut test_attribute = false;
    for line in rest {
        let t = line.trim_start();
        if python {
            if t.starts_with('#') || t.starts_with('@') {
                continue;
            }
            return t.starts_with("def test") || t.starts_with("async def test");
        }
        if t.starts_with("#[") {
            test_attribute |= t.contains("test");
        } else if !t.starts_with("//") {
            return test_attribute && t.contains("fn ");
        }
    }
    false
}

/// Run the whole check.
pub fn check(input: &Input) -> Report {
    let (docs, mut findings) = documents(&input.documents);
    let mut coverage: BTreeMap<String, Coverage> = BTreeMap::new();
    for d in &docs {
        coverage.insert(
            d.name.clone(),
            Coverage {
                text_present: input.texts.contains_key(&d.name),
                by_status: BTreeMap::new(),
                unchecked: 0,
            },
        );
    }

    // Rows.
    let mut rows: BTreeMap<String, Status> = BTreeMap::new();
    for (doc, content) in &input.rows {
        let file = format!("spec-coverage/{doc}.tsv");
        let Some(cov) = coverage.get_mut(doc) else {
            findings.push(finding(
                "SC013",
                file,
                format!("{doc} is not registered in documents.tsv"),
            ));
            continue;
        };
        let text = input.texts.get(doc);
        let fetched = docs.iter().any(|d| d.name == *doc && d.fetched);
        for (line, fields) in tsv(content) {
            let at = format!("{file}:{line}");
            let [id, quote, st, note] = fields.as_slice() else {
                findings.push(finding(
                    "SC001",
                    at,
                    "expected: id <TAB> quote <TAB> status <TAB> note",
                ));
                continue;
            };
            let parts: Vec<&str> = id.split(':').collect();
            let section = match parts.as_slice() {
                [d, section, n]
                    if d == doc
                        && section_number(section) == Some(section)
                        && n.parse::<u32>().is_ok() =>
                {
                    *section
                }
                _ => {
                    findings.push(finding(
                        "SC002",
                        at,
                        format!("ID {id} is not {doc}:<section>:<n>"),
                    ));
                    continue;
                }
            };
            let Some(st) = status(st) else {
                findings.push(finding("SC003", at, format!("unknown status {st}")));
                continue;
            };
            if st != Status::Tested && note.is_empty() {
                findings.push(finding(
                    "SC003",
                    at.clone(),
                    "a row that is not tested says why in its note",
                ));
            }
            if rows.insert((*id).to_owned(), st).is_some() {
                findings.push(finding("SC002", at, format!("ID {id} twice")));
                continue;
            }
            *cov.by_status.entry(st).or_default() += 1;
            let quote = normalise(quote);
            if !quote_long_enough(&quote) {
                findings.push(finding(
                    "SC004",
                    at,
                    "a quote has three words or a token of 12 characters",
                ));
                continue;
            }
            let Some(text) = text else {
                if fetched {
                    cov.unchecked += 1;
                    continue;
                }
                findings.push(finding(
                    "SC005",
                    at,
                    format!("the text of {doc} is not present, so the quote is unchecked"),
                ));
                continue;
            };
            let Some(body) = section_text(text, section) else {
                findings.push(finding(
                    "SC006",
                    at,
                    format!("section {section} not found in {doc}"),
                ));
                continue;
            };
            match occurrences(&body, &quote) {
                1 => {}
                0 => findings.push(finding(
                    "SC007",
                    at,
                    format!("quote not found in {doc} section {section}"),
                )),
                n => findings.push(finding(
                    "SC008",
                    at,
                    format!("quote occurs {n} times in {doc} section {section}"),
                )),
            }
        }
    }

    // Tags.
    let mut cited: BTreeSet<&str> = BTreeSet::new();
    let mut tags = 0usize;
    for (path, content) in &input.sources {
        let python = path.ends_with(".py");
        let lines: Vec<&str> = content.lines().collect();
        let mut i = 0usize;
        while let Some(line) = lines.get(i) {
            let Some(mut ids) = tag_ids(line) else {
                i += 1;
                continue;
            };
            let at = format!("{path}:{}", i + 1);
            i += 1;
            // A tag may run over several lines.
            while let Some(more) = lines.get(i).and_then(|l| tag_ids(l)) {
                ids.extend(more);
                i += 1;
            }
            tags += 1;
            if !above_a_test(python, lines.iter().skip(i).copied()) {
                findings.push(finding(
                    "SC012",
                    at.clone(),
                    "a spec tag stands directly above a test",
                ));
            }
            if ids.as_slice() == ["none"] {
                continue;
            }
            for id in ids {
                match rows.get(id) {
                    None => findings.push(finding("SC009", at.clone(), format!("unknown ID {id}"))),
                    Some(Status::Tested) => {
                        cited.insert(id);
                    }
                    Some(_) => findings.push(finding(
                        "SC011",
                        at.clone(),
                        format!("{id} has a test: its status is `tested`"),
                    )),
                }
            }
        }
    }
    for (id, st) in &rows {
        if *st == Status::Tested && !cited.contains(id.as_str()) {
            findings.push(finding("SC010", id.clone(), "no test cites this row"));
        }
    }
    Report {
        findings,
        coverage,
        tags,
    }
}

/// The report as text: coverage per document, then the findings.
pub fn render(report: &Report) -> String {
    let mut out = String::new();
    for (doc, cov) in &report.coverage {
        let n = |s: Status| cov.by_status.get(&s).copied().unwrap_or(0);
        let total: usize = cov.by_status.values().sum();
        let _ = writeln!(
            out,
            "{doc}: {total} rows ({} tested, {} planned, {} deviation, {} not applicable){}",
            n(Status::Tested),
            n(Status::Planned),
            n(Status::Deviation),
            n(Status::NotApplicable),
            match (cov.text_present, cov.unchecked) {
                (true, _) => String::new(),
                (false, 0) => "; text not present".to_owned(),
                (false, n) =>
                    format!("; text not present, {n} quotes unchecked (scripts/fetch-specs.sh)"),
            },
        );
    }
    let _ = writeln!(out, "{} spec tags", report.tags);
    for f in &report.findings {
        let _ = writeln!(out, "{} {}: {}", f.code, f.at, f.message);
    }
    let _ = writeln!(
        out,
        "{}",
        if report.findings.is_empty() {
            "spec-coverage: ok".to_owned()
        } else {
            format!("spec-coverage: {} findings", report.findings.len())
        }
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\
Table of Contents
14.1.  Range Units ....................... 3
14.1.2.  Byte Ranges ..................... 4

14.1.  Range Units

   Range units are used.

14.1.2.  Byte Ranges

   A client can request the last N bytes using a
   suffix range.  If the selected representation is shorter than the
   specified suffix-length, the entire representation is used.

14.2.  Range

   A server MAY ignore the Range header field.
";

    fn input(rows: &str, source: &str) -> Input {
        Input {
            documents:
                "# name\ttext\tsource\nRFC9110\tspecs/text/RFC9110.txt\thttps://example.invalid\n"
                    .to_owned(),
            rows: [("RFC9110".to_owned(), rows.to_owned())].into(),
            texts: [("RFC9110".to_owned(), TEXT.to_owned())].into(),
            sources: [("crates/x/tests/t.rs".to_owned(), source.to_owned())].into(),
        }
    }

    fn codes(report: &Report) -> Vec<&'static str> {
        report.findings.iter().map(|f| f.code).collect()
    }

    const ROW: &str = "RFC9110:14.1.2:1\tthe entire representation is used\ttested\t\n";
    const TEST: &str =
        "// spec: RFC9110:14.1.2:1\n// RFC 9110, 14.1.2.\n#[tokio::test]\nasync fn suffix() {}\n";

    #[test]
    fn a_quoted_row_with_a_tagged_test_passes() {
        let report = check(&input(ROW, TEST));
        assert_eq!(codes(&report), Vec::<&str>::new());
        assert_eq!(report.tags, 1);
        let cov = &report.coverage["RFC9110"];
        assert!(cov.text_present);
        assert_eq!(cov.by_status[&Status::Tested], 1);
        assert!(render(&report).ends_with("spec-coverage: ok\n"));
    }

    #[test]
    fn quotes_are_matched_across_line_breaks_inside_the_section_only() {
        let wrapped = "RFC9110:14.1.2:1\tusing a suffix range\ttested\t\n";
        assert_eq!(codes(&check(&input(wrapped, TEST))), Vec::<&str>::new());
        // The words exist, but in section 14.2.
        let elsewhere = "RFC9110:14.1.2:1\tignore the Range header field\ttested\t\n";
        assert_eq!(codes(&check(&input(elsewhere, TEST))), ["SC007"]);
        // A parent section contains its subsections.
        let parent = "RFC9110:14.1:1\tthe entire representation is used\tplanned\tstep 2\n";
        assert_eq!(codes(&check(&input(parent, ""))), Vec::<&str>::new());
    }

    #[test]
    fn invented_ambiguous_and_short_quotes_are_rejected() {
        let invented = "RFC9110:14.1.2:1\tservers must always answer 206\ttested\t\n";
        assert_eq!(codes(&check(&input(invented, TEST))), ["SC007"]);
        let twice = "RFC9110:14.1.2:1\tthe\ttested\t\n";
        assert_eq!(codes(&check(&input(twice, TEST))), ["SC004"]);
        let ambiguous = "RFC9110:14.1:1\tRange units are used\tplanned\tlater\n\
                         RFC9110:14.1.2:2\tA client can\ttested\t\n";
        // "A client can" is one occurrence: fine. Make a real duplicate.
        let report = check(&input(
            ambiguous,
            "// spec: RFC9110:14.1.2:2\n#[test]\nfn t() {}\n",
        ));
        assert_eq!(codes(&report), Vec::<&str>::new());
        let dup = "RFC9110:14.1:1\tsuffix range.\tplanned\tlater\n";
        assert_eq!(codes(&check(&input(dup, ""))), ["SC004"]);
        let dup = "RFC9110:14.1:1\tRange Units\tplanned\tlater\n";
        assert_eq!(codes(&check(&input(dup, ""))), ["SC004"]);
        let part = "RFC9110:14.1.2:1\tentire representation is use\ttested\t\n";
        assert_eq!(codes(&check(&input(part, TEST))), ["SC007"]);
    }

    #[test]
    fn duplicated_quotes_in_a_section_are_rejected() {
        let text = format!("{TEXT}\n15.  Twice\n\n   one two three and one two three\n");
        let mut i = input("RFC9110:15:1\tone two three\tplanned\tlater\n", "");
        i.texts.insert("RFC9110".to_owned(), text);
        assert_eq!(codes(&check(&i)), ["SC008"]);
    }

    #[test]
    fn rows_need_a_wellformed_id_status_note_section_and_text() {
        let cases = [
            (
                "RFC9110:14.1.2:1\tthe entire representation is used\ttested\n",
                "SC001",
            ),
            (
                "RFC7233:14.1.2:1\tthe entire representation is used\ttested\t\n",
                "SC002",
            ),
            (
                "RFC9110:fourteen:1\tthe entire representation is used\ttested\t\n",
                "SC002",
            ),
            (
                "RFC9110:14.1.2:1\tthe entire representation is used\tdone\t\n",
                "SC003",
            ),
            (
                "RFC9110:14.1.2:1\tthe entire representation is used\tplanned\t\n",
                "SC003",
            ),
            (
                "RFC9110:99.9:1\tthe entire representation is used\tplanned\tlater\n",
                "SC006",
            ),
        ];
        for (rows, code) in cases {
            assert_eq!(codes(&check(&input(rows, ""))), [code], "{rows}");
        }
        let twice = format!("{ROW}{ROW}");
        assert_eq!(codes(&check(&input(&twice, TEST))), ["SC002"]);

        let mut no_text = input(ROW, TEST);
        no_text.texts.clear();
        let report = check(&no_text);
        assert_eq!(codes(&report), ["SC005"]);
        assert!(render(&report).contains("text not present"));

        let mut unregistered = input(ROW, TEST);
        unregistered
            .rows
            .insert("MS-SMB2".to_owned(), String::new());
        assert_eq!(codes(&check(&unregistered)), ["SC013"]);
    }

    #[test]
    fn an_absent_fetched_text_leaves_quotes_unchecked_but_tags_gated() {
        let mut i = input(ROW, TEST);
        i.documents =
            "RFC9110\tspecs/text/RFC9110.txt\thttps://example.invalid\tfetched\n".to_owned();
        i.texts.clear();
        let report = check(&i);
        assert_eq!(codes(&report), Vec::<&str>::new());
        assert_eq!(report.coverage["RFC9110"].unchecked, 1);
        assert!(render(&report).contains("1 quotes unchecked"));
        // The row still needs its test.
        i.sources.clear();
        assert_eq!(codes(&check(&i)), ["SC010"]);
        // With the text present the quote is checked as usual.
        let mut wrong = input("RFC9110:14.1.2:1\tno such words here\ttested\t\n", TEST);
        wrong.documents = i.documents.clone();
        assert_eq!(codes(&check(&wrong)), ["SC007"]);
        // Anything else in the fourth column is malformed.
        let (_, findings) = documents("A\tb\tc\tcommitted\n");
        assert_eq!(findings.len(), 1);
    }

    #[test]
    fn tags_and_rows_must_agree() {
        // A tested row nobody cites.
        assert_eq!(codes(&check(&input(ROW, ""))), ["SC010"]);
        // A tag for an ID that does not exist.
        let unknown = "// spec: RFC9110:14.1.2:9\n#[test]\nfn t() {}\n";
        assert_eq!(codes(&check(&input(ROW, unknown))), ["SC009", "SC010"]);
        // A test for a row that says it is only planned.
        let planned = "RFC9110:14.1.2:1\tthe entire representation is used\tplanned\tlater\n";
        assert_eq!(codes(&check(&input(planned, TEST))), ["SC011"]);
        // Several IDs, over several lines.
        let rows = format!("{ROW}RFC9110:14.2:1\tMAY ignore the Range header field\ttested\t\n");
        let both = "// spec: RFC9110:14.1.2:1,\n// spec: RFC9110:14.2:1\n#[test]\nfn t() {}\n";
        let report = check(&input(&rows, both));
        assert_eq!(codes(&report), Vec::<&str>::new());
        assert_eq!(report.tags, 1);
    }

    #[test]
    fn tags_stand_directly_above_tests() {
        let on_helper = "// spec: RFC9110:14.1.2:1\nfn helper() {}\n";
        assert_eq!(codes(&check(&input(ROW, on_helper))), ["SC012"]);
        let code_between = "// spec: RFC9110:14.1.2:1\nlet x = 1;\n#[test]\nfn t() {}\n";
        assert_eq!(codes(&check(&input(ROW, code_between))), ["SC012"]);
        let none = "// spec: none\n// fsspec's behaviour, see http.py.\n#[test]\nfn t() {}\n";
        assert_eq!(codes(&check(&input("", none))), Vec::<&str>::new());

        let mut py = input(ROW, "");
        py.sources = [(
            "tests/python/test_x.py".to_owned(),
            "# spec: RFC9110:14.1.2:1\n@pytest.mark.parametrize('n', [1])\ndef test_suffix(n):\n    pass\n"
                .to_owned(),
        )]
        .into();
        assert_eq!(codes(&check(&py)), Vec::<&str>::new());
        py.sources = [(
            "tests/python/test_x.py".to_owned(),
            "# spec: RFC9110:14.1.2:1\ndef helper():\n    pass\n".to_owned(),
        )]
        .into();
        assert_eq!(codes(&check(&py)), ["SC012"]);
    }

    #[test]
    fn sections_of_documents_without_trailing_dots_and_with_contents_pages() {
        let text = "\
3.2.4.1.1 Signing the Message ........ 120
3.2.4.1.1 Signing the Message
The client MUST sign the message.
3.2.4.1.2 Requesting Credits from the Server
The client MUST NOT ask twice.
3.3 Server Details
";
        assert_eq!(
            section_text(text, "3.2.4.1.1").as_deref(),
            Some("3.2.4.1.1 Signing the Message The client MUST sign the message.")
        );
        assert!(section_text(text, "3.2.4").is_none());
        // Wrapped lines that start like a heading do not end a section.
        let wrapped = "\
3.2.5.5 Receiving a Response
SMB2 header of the response.
as specified in section
3.2.4.2.3. The client provides the credentials.
HTTP/1.1 is not a section either.
The client MUST validate.
3.2.5.6 Next
A.1 Appendix
";
        let body = section_text(wrapped, "3.2.5.5").unwrap_or_default();
        assert!(body.ends_with("The client MUST validate."), "{body}");
        assert_eq!(
            section_text(wrapped, "3.2.5.6").as_deref(),
            Some("3.2.5.6 Next")
        );
        assert_eq!(occurrences("a MUST b MUSTARD", "MUST"), 1);
    }
}
