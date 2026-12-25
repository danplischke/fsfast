//! Matchers for fsspec's two link patterns
//! (`fsspec/implementations/http.py`, `ex` and `ex2`):
//!
//! ```text
//! ex  = <(a|A)\s+(?:[^>]*?\s+)?(href|HREF)=["'](?P<url>[^"']+)
//! ex2 = (?P<url>http[s]?://[-a-zA-Z0-9@:%_+.~#?&/=]+)
//! ```
//!
//! These patterns are the definition, not RFC 3986: `ex2` leaves out ten
//! characters a URL may hold (`!$'()*,;[]`) and upper-case schemes.
//!
//! Both give what `re.findall` gives: leftmost matches that do not overlap,
//! the next search starting where the last match ended. The page comes from
//! a server, so the time is linear in its length whatever it holds; every
//! step reports the bytes it looks at to `work`, which a test adds up.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

#[cfg(test)]
thread_local! {
    /// Bytes looked at by this thread.
    static WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Accounts for `bytes` bytes looked at (tests only).
#[inline(always)]
fn work(bytes: usize) {
    #[cfg(test)]
    WORK.with(|w| w.set(w.get() + bytes));
    #[cfg(not(test))]
    let _ = bytes;
}

/// Python's `\s` for `str` patterns, by its documentation "the whole range of
/// Unicode whitespace characters": the property `White_Space`, and U+001C to
/// U+001F, which do not have that property but match in Python.
fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Appends the URLs `ex2` finds in `text`.
pub(crate) fn bare_urls<'a>(text: &'a str, out: &mut Vec<&'a str>) {
    // `match_indices` passes over the text once, also over URLs found.
    work(text.len());
    let mut resume = 0;
    for (start, http) in text.match_indices("http") {
        if start < resume {
            continue;
        }
        let Some(rest) = text.get(start + http.len()..) else {
            continue;
        };
        work("s://".len());
        // The `s` cannot be part of the `://`, so there is nothing to retry
        // without it.
        let Some(rest) = rest.strip_prefix('s').unwrap_or(rest).strip_prefix("://") else {
            continue;
        };
        let run = rest
            .bytes()
            .position(|b| !is_url_byte(b))
            .unwrap_or(rest.len());
        work(run + 1);
        if run > 0 {
            resume = text.len() - rest.len() + run;
            out.extend(text.get(start..resume));
        }
    }
}

/// `[-a-zA-Z0-9@:%_+.~#?&/=]`.
fn is_url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'@'
                | b':'
                | b'%'
                | b'_'
                | b'+'
                | b'.'
                | b'~'
                | b'#'
                | b'?'
                | b'&'
                | b'/'
                | b'='
        )
}

/// Appends the `url` groups `ex` finds in `text`.
pub(crate) fn href_targets<'a>(text: &'a str, out: &mut Vec<&'a str>) {
    let mut at = 0;
    while let Some(rest) = text.get(at..) {
        let Some(lt) = rest.find('<') else {
            work(rest.len());
            return;
        };
        work(lt + 2);
        at += lt + 1;
        if !matches!(text.as_bytes().get(at), Some(b'a' | b'A')) {
            continue;
        }
        at += 1;
        let attributes = skip_spaces(text, at);
        if attributes == at {
            continue;
        }
        at = match find_href(text, attributes) {
            Ok(url) => {
                let rest = text.get(url..).unwrap_or_default();
                let len = rest
                    .bytes()
                    .position(|b| matches!(b, b'"' | b'\''))
                    .unwrap_or(rest.len());
                work(len + 1);
                out.extend(rest.get(..len));
                url + len
            }
            // Any other `<a` before the end of this tag would look for its
            // `href` in a part of what was just searched, so it fails too.
            // Skipping them all is what keeps `<a <a <a ...` linear.
            Err(tag_end) => tag_end,
        };
    }
}

/// The position after the whitespace at `at`.
fn skip_spaces(text: &str, at: usize) -> usize {
    let rest = text.get(at..).unwrap_or_default();
    let after = rest.trim_start_matches(is_space);
    let len = rest.len() - after.len();
    work(len + 1);
    at + len
}

/// Finds the `href` of a tag whose attributes start at `attributes`, right
/// after the (whole) whitespace that follows `<a`. Returns where its value
/// starts, or where the tag ends (its `>` or the end of the text).
///
/// The optional group of the pattern is greedy: an `href` further on, the
/// first one that follows whitespace, wins over one at `attributes`. So
/// `<a href="1" href="2" href="3">` gives `2`.
fn find_href(text: &str, attributes: usize) -> Result<usize, usize> {
    let mut end = text.len();
    let rest = text.as_bytes().get(attributes..).unwrap_or_default();
    for (i, b) in rest.iter().enumerate() {
        match b {
            b'>' => {
                end = attributes + i;
                break;
            }
            b'h' | b'H' if i > 0 => {
                let at = attributes + i;
                if let Some(url) = href_value(text, at)
                    && text
                        .get(..at)
                        .is_some_and(|before| before.ends_with(is_space))
                {
                    work(i + 1);
                    return Ok(url);
                }
            }
            _ => {}
        }
    }
    work(end - attributes + 1);
    href_value(text, attributes).ok_or(end)
}

/// Where the value starts if `(href|HREF)=["'][^"']` matches at `at`.
fn href_value(text: &str, at: usize) -> Option<usize> {
    work("href='x".len());
    let rest = text.as_bytes().get(at..)?;
    let value = rest
        .strip_prefix(b"href=")
        .or_else(|| rest.strip_prefix(b"HREF="))?;
    matches!(value, [b'"' | b'\'', first, ..] if !matches!(first, b'"' | b'\''))
        .then_some(at + "href='".len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work_of(text: &str) -> usize {
        WORK.with(|w| w.set(0));
        let mut out = Vec::new();
        bare_urls(text, &mut out);
        href_targets(text, &mut out);
        WORK.with(std::cell::Cell::get)
    }

    // spec: none
    // The page is untrusted: the work must grow with its length, not with
    // the square. Counted in bytes looked at, so a busy machine cannot fail
    // it. Each text makes a matcher that retries at every `<a`, `http`,
    // `href` or blank quadratic.
    #[test]
    fn the_work_is_linear_in_the_page() {
        const SIZE: usize = 200_000;
        // (once at the start, repeated to SIZE, once at the end)
        let texts = [
            ("", "<a ", ""),
            ("", "<a ", ">"),
            ("", "<A\u{3000}", ""),
            ("", "<a h", ""),
            ("", "<a href=", ""),
            ("", "<a href=\"", ""),
            ("", "<a href=''", ">"),
            ("", "<a xhref='u", ""),
            ("", "<a href='u' ", ""),
            ("", "<a href='u'>", ""),
            ("", "<a href='u'<a ", ""),
            ("", "<a href='u", ""),
            ("<a href='u' ", "<a ", ""),
            ("<a href='u'", " ", ""),
            ("<a", " ", ""),
            ("<a", " ", "href='u'"),
            ("<a", "\u{2003}", "href=''"),
            ("<a x", " ", "href="),
            ("<a ", " href=", ""),
            ("<a ", "h", ""),
            ("", "<", ""),
            ("", "<a", ""),
            ("", "http", ""),
            ("", "https://", ""),
            ("", "http://\"", ""),
            ("", "http://a ", ""),
            ("http://", "a", ""),
            ("<a href='", "<a http://", ""),
        ];
        for (start, unit, end) in texts {
            let text = format!("{start}{}{end}", unit.repeat(SIZE / unit.len()));
            let work = work_of(&text);
            assert!(
                work <= 12 * text.len(),
                "{start:?} {unit:?} {end:?}: {work} bytes looked at for {}",
                text.len()
            );
        }
    }
}
