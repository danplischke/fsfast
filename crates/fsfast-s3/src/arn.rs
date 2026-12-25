//! Bucket and key of access-point ARNs, matched as s3fs's four patterns
//! match them (`s3fs/core.py`, `_find_bucket_key`), tried in this order:
//!
//! ```text
//! 1 ^(?P<bucket>arn:(aws).*:s3:[a-z\-0-9]*:[0-9]{12}:accesspoint[:/][^/]+)/?(?P<key>.*)$
//! 2 ^(?P<bucket>arn:(aws).*:s3-outposts:[a-z\-0-9]+:[0-9]{12}:outpost[/:][a-zA-Z0-9\-]{1,63}
//!       [/:](bucket|accesspoint)[/:][a-zA-Z0-9\-]{1,63})[/:]?(?P<key>.*)$
//! 3 as 2, with only `bucket` in place of `(bucket|accesspoint)`
//! 4 ^(?P<bucket>arn:(aws).*:s3-object-lambda:[a-z\-0-9]+:[0-9]{12}:accesspoint
//!       [/:][a-zA-Z0-9\-]{1,63})[/:]?(?P<key>.*)$
//! ```
//!
//! Pattern 3 matches nothing that pattern 2 does not match in the same way,
//! so it is not tried. `.` does not match a line feed. `$` is the end of the
//! path; Python's `$` also matches before a final line feed, which this
//! crate has never followed: there, the path is split at its first `/`.
//!
//! The form of these ARNs is defined by AWS (Amazon S3 User Guide,
//! "Referencing access points"); the patterns are looser in places and
//! stricter in one: botocore allows `.` in an Object Lambda access point
//! name, where pattern 4 ends the bucket. s3fs is what we follow.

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

/// Bucket and key of `path` if it is an access-point, Outposts or Object
/// Lambda ARN. Linear in the length of the path.
pub(crate) fn split(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("arn:aws")?;
    work(2 * path.len());
    // The leading `.*` cannot pass a line feed.
    let line = rest.split('\n').next()?;
    let one_line = line.len() == rest.len();
    // The name of pattern 1 runs to the next `/` and may hold line feeds,
    // the key after it may not: the name must start after the last `/` that
    // a line feed follows.
    let min_start = if one_line {
        0
    } else {
        path.rfind('\n')
            .and_then(|feed| path.get(..feed)?.rfind('/'))
            .map_or(0, |slash| slash + 1)
    };
    let (mut outposts, mut lambda) = (None, None);
    // The `.*` is greedy, so the last service that fits wins; and an earlier
    // pattern wins over a later one.
    for (colon, _) in line.rmatch_indices(':') {
        work(":s3-object-lambda:".len());
        let Some(service) = line.get(colon..).and_then(|l| l.strip_prefix(":s3")) else {
            continue;
        };
        if let Some(after) = service.strip_prefix(':') {
            // `after` ends where `line` does.
            let found = access_point(path, "arn:aws".len() + line.len(), after, min_start);
            if found.is_some() {
                return found;
            }
        } else if !one_line {
            // Nothing in the other patterns matches a line feed.
        } else if let Some(after) = service.strip_prefix("-outposts:") {
            outposts = outposts.or_else(|| outpost(path, after));
        } else if let Some(after) = service.strip_prefix("-object-lambda:") {
            lambda = lambda.or_else(|| object_lambda(path, after));
        }
    }
    outposts.or(lambda)
}

/// Pattern 1 from the region on. `after` ends at `line_end` of `path`; the
/// name may not start before `min_start`.
fn access_point<'a>(
    path: &'a str,
    line_end: usize,
    after: &str,
    min_start: usize,
) -> Option<(&'a str, &'a str)> {
    let after = resource(account(after, 0)?, "accesspoint")?;
    let start = line_end - after.len();
    if start < min_start {
        return None;
    }
    let name = path.get(start..)?;
    work(name.len());
    let len = name.find('/').unwrap_or(name.len());
    (len > 0).then(|| cut(path, start + len, &['/']))?
}

/// Pattern 2 (and 3) from the region on; `after` ends where `path` does.
fn outpost<'a>(path: &'a str, after: &str) -> Option<(&'a str, &'a str)> {
    let after = resource(account(after, 1)?, "outpost")?;
    let after = after.get(name_len(after)?..)?;
    let after = after.strip_prefix(['/', ':'])?;
    let after = resource(after, "bucket").or_else(|| resource(after, "accesspoint"))?;
    let end = path.len() - after.len() + name_len(after)?;
    cut(path, end, &['/', ':'])
}

/// Pattern 4 from the region on; `after` ends where `path` does.
fn object_lambda<'a>(path: &'a str, after: &str) -> Option<(&'a str, &'a str)> {
    let after = resource(account(after, 1)?, "accesspoint")?;
    let end = path.len() - after.len() + name_len(after)?;
    cut(path, end, &['/', ':'])
}

/// `[a-z\-0-9]{min_region,}:[0-9]{12}:`: what follows.
/// A region holds no `:`, so the regions read for all the services of a line
/// do not overlap.
fn account(text: &str, min_region: usize) -> Option<&str> {
    let len = text
        .bytes()
        .position(|b| !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))?;
    work(len + 15);
    let (id, rest) = text.get(len..)?.strip_prefix(':')?.split_at_checked(12)?;
    (len >= min_region && id.bytes().all(|b| b.is_ascii_digit())).then(|| rest.strip_prefix(':'))?
}

/// `kind[/:]`: what follows.
fn resource<'a>(text: &'a str, kind: &str) -> Option<&'a str> {
    work(kind.len() + 1);
    text.strip_prefix(kind)?.strip_prefix(['/', ':'])
}

/// The length of `[a-zA-Z0-9\-]{1,63}`, as long as possible.
fn name_len(text: &str) -> Option<usize> {
    let len = text
        .bytes()
        .take(63)
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    work(len + 1);
    (len > 0).then_some(len)
}

/// Bucket and key around `end`, without one separator between them.
fn cut<'a>(path: &'a str, end: usize, separators: &[char]) -> Option<(&'a str, &'a str)> {
    let (bucket, key) = path.split_at_checked(end)?;
    Some((bucket, key.strip_prefix(separators).unwrap_or(key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // A path can come from a listing or a manifest: a long one must not
    // cost quadratic time. Counted in bytes looked at. Each text makes a
    // matcher quadratic that searches on from every service.
    #[test]
    fn the_work_is_linear_in_the_path() {
        const SIZE: usize = 200_000;
        for (unit, end) in [
            (":", ""),
            (":s3:", ""),
            (":s3:a", ""),
            (":s3::123456789012:accesspoint:", "x/\n"),
            (":s3::123456789012:accesspoint/", "x/\n"),
            (":s3::123456789012:accesspoint:", ""),
            (":s3-outposts:r", ""),
            (":s3-outposts:r:123456789012:outpost:", "x\n"),
            (":s3-outposts:r:123456789012:outpost:a:bucket:", ""),
            (":s3-object-lambda:r:123456789012:accesspoint:", ""),
            ("a", ""),
            ("/", "\n"),
            ("\n", ""),
        ] {
            let path = format!("arn:aws{}{end}", unit.repeat(SIZE / unit.len()));
            WORK.with(|w| w.set(0));
            split(&path);
            let work = WORK.with(std::cell::Cell::get);
            assert!(
                work <= 60 * path.len(),
                "{unit:?} {end:?}: {work} bytes looked at for {}",
                path.len()
            );
        }
    }
}
