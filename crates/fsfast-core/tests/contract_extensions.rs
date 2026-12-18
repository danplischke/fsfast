//! The defaulted contract extensions: `ReadHandle::read_at_into`,
//! `ReadOptions::known`, `FileSystem::read_range`, `FileSystem::ls_pages` and
//! `FileSystem::find_pages`.
//!
//! Every one of them is additive: a backend that implements only the required
//! methods (the `Minimal` filesystem below) must get behaviour that is
//! equivalent to the methods the extensions generalise (`read_at`,
//! `cat_file`, `ls`, `find`), including through `dyn FileSystem`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use fsfast_core::{
    ByteRange, Capabilities, Error, ErrorKind, FileInfo, FileSystem, FindOptions, ReadHandle,
    ReadOptions, Result, WriteHandle, WriteOptions, async_trait,
};
use futures::StreamExt;

#[derive(Debug)]
struct Handle {
    info: FileInfo,
    data: Bytes,
    /// Return this many extra bytes from `read_at` (a contract violation).
    overshoot: usize,
}

#[async_trait]
impl ReadHandle for Handle {
    fn info(&self) -> &FileInfo {
        &self.info
    }

    async fn read_at(&self, offset: u64, len: usize) -> Result<Bytes> {
        let s = (offset as usize).min(self.data.len());
        let e = (s + len + self.overshoot).min(self.data.len());
        Ok(self.data.slice(s..e))
    }
}

/// A backend that implements only what the trait requires.
#[derive(Debug, Default)]
struct Minimal {
    files: BTreeMap<String, Bytes>,
    opens: AtomicUsize,
    overshoot: usize,
}

impl Minimal {
    fn with(files: &[(&str, &[u8])]) -> Self {
        Minimal {
            files: files
                .iter()
                .map(|(k, v)| (k.to_string(), Bytes::copy_from_slice(v)))
                .collect(),
            ..Minimal::default()
        }
    }
}

#[async_trait]
impl FileSystem for Minimal {
    fn protocols(&self) -> &'static [&'static str] {
        &["minimal"]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    async fn info(&self, path: &str) -> Result<FileInfo> {
        if let Some(d) = self.files.get(path) {
            return Ok(FileInfo::file(path, d.len() as u64));
        }
        let prefix = format!("{}/", path.trim_end_matches('/'));
        if path.is_empty() || self.files.keys().any(|k| k.starts_with(&prefix)) {
            return Ok(FileInfo::directory(path));
        }
        Err(Error::not_found(path))
    }

    async fn ls(&self, path: &str) -> Result<Vec<FileInfo>> {
        let prefix = format!("{}/", path.trim_end_matches('/'));
        let mut out: BTreeMap<String, FileInfo> = BTreeMap::new();
        for (k, d) in &self.files {
            let Some(rest) = k.strip_prefix(&prefix) else {
                continue;
            };
            match rest.split_once('/') {
                None => out.insert(k.clone(), FileInfo::file(k.clone(), d.len() as u64)),
                Some((dir, _)) => {
                    let name = format!("{prefix}{dir}");
                    out.insert(name.clone(), FileInfo::directory(name))
                }
            };
        }
        if out.is_empty() {
            return Err(Error::not_found(path));
        }
        Ok(out.into_values().collect())
    }

    async fn open_read(&self, path: &str, _opts: &ReadOptions) -> Result<Arc<dyn ReadHandle>> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        let data = self
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| Error::not_found(path))?;
        Ok(Arc::new(Handle {
            info: FileInfo::file(path, data.len() as u64),
            data,
            overshoot: self.overshoot,
        }))
    }

    async fn open_write(&self, _path: &str, _opts: &WriteOptions) -> Result<Box<dyn WriteHandle>> {
        Err(Error::unsupported("write"))
    }

    async fn rm_file(&self, _path: &str) -> Result<()> {
        Err(Error::unsupported("rm"))
    }

    async fn mkdir(&self, _path: &str, _create_parents: bool) -> Result<()> {
        Err(Error::unsupported("mkdir"))
    }

    async fn rmdir(&self, _path: &str) -> Result<()> {
        Err(Error::unsupported("rmdir"))
    }
}

const DATA: &[u8] = b"0123456789abcdef";

fn fs() -> Minimal {
    Minimal::with(&[("/d/a", DATA), ("/d/b", b"bb"), ("/d/sub/c", b"c")])
}

// --- read_at_into ---------------------------------------------------------------

#[tokio::test]
async fn read_at_into_default_matches_read_at() {
    let fs = fs();
    let h = fs.open_read("/d/a", &ReadOptions::default()).await.unwrap();
    for offset in [0u64, 1, 7, 15, 16, 17, 100] {
        for len in [0usize, 1, 5, 16, 40] {
            let want = h.read_at(offset, len).await.unwrap();
            let mut dst = vec![0xEEu8; len];
            let n = h.read_at_into(offset, &mut dst).await.unwrap();
            assert_eq!(n, want.len(), "offset {offset} len {len}");
            assert_eq!(&dst[..n], &want[..], "offset {offset} len {len}");
        }
    }
}

/// A backend that returns more than it was asked for must not make the
/// default write past the caller's buffer.
#[tokio::test]
async fn read_at_into_default_never_overruns_the_destination() {
    let fs = Minimal {
        overshoot: 4,
        ..fs()
    };
    let h = fs.open_read("/d/a", &ReadOptions::default()).await.unwrap();
    let mut dst = [0u8; 3];
    assert_eq!(h.read_at_into(2, &mut dst).await.unwrap(), 3);
    assert_eq!(&dst, b"234");
}

// --- read_range -----------------------------------------------------------------

#[tokio::test]
async fn read_range_default_returns_bytes_range_and_info() {
    let fs = fs();
    let fs: &dyn FileSystem = &fs;
    let size = DATA.len() as u64;
    let cases = [
        (ByteRange::Full, 0..size),
        (ByteRange::Bounded { start: 2, end: 6 }, 2..6),
        (ByteRange::Bounded { start: 10, end: 99 }, 10..size),
        (
            ByteRange::Bounded {
                start: 99,
                end: 120,
            },
            size..size,
        ),
        (ByteRange::From(12), 12..size),
        (ByteRange::Suffix(3), size - 3..size),
        (ByteRange::Suffix(99), 0..size),
    ];
    for (range, want) in cases {
        let got = fs
            .read_range("/d/a", range, &ReadOptions::default())
            .await
            .unwrap();
        assert_eq!(got.range, want, "{range:?}");
        assert_eq!(
            &got.data[..],
            &DATA[want.start as usize..want.end as usize],
            "{range:?}"
        );
        assert_eq!(got.info.size, size);
        assert_eq!(got.info.name, "/d/a");
        // The same bytes `cat_file` returns.
        assert_eq!(got.data, fs.cat_file("/d/a", range).await.unwrap());
    }
}

#[tokio::test]
async fn read_range_default_reports_missing_files() {
    let err = fs()
        .read_range("/nope", ByteRange::Full, &ReadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
}

/// The "read the start, then decide" flow costs one open with the default,
/// and the returned info is accepted back as `known`.
#[tokio::test]
async fn read_range_info_round_trips_as_known() {
    let fs = fs();
    let head = fs
        .read_range(
            "/d/a",
            ByteRange::Bounded { start: 0, end: 4 },
            &ReadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(fs.opens.load(Ordering::Relaxed), 1);
    assert!(head.range.end < head.info.size);
    let opts = ReadOptions::default().with_known(head.info.clone());
    assert_eq!(opts.known.as_ref(), Some(&head.info));
    // A backend that ignores `known` still opens correctly.
    let h = fs.open_read("/d/a", &opts).await.unwrap();
    let rest = h
        .read_at(head.range.end, (head.info.size - head.range.end) as usize)
        .await
        .unwrap();
    assert_eq!(&rest[..], &DATA[4..]);
}

#[test]
fn known_defaults_to_none() {
    assert!(ReadOptions::default().known.is_none());
}

// --- ls_pages / find_pages ------------------------------------------------------

async fn collect(
    mut s: futures::stream::BoxStream<'_, Result<Vec<FileInfo>>>,
) -> Result<Vec<FileInfo>> {
    let mut out = Vec::new();
    while let Some(page) = s.next().await {
        out.extend(page?);
    }
    Ok(out)
}

#[tokio::test]
async fn ls_pages_default_holds_exactly_the_ls_entries() {
    let fs = fs();
    let fs: &dyn FileSystem = &fs;
    let want = fs.ls("/d").await.unwrap();
    assert_eq!(want.len(), 3);
    assert_eq!(collect(fs.ls_pages("/d")).await.unwrap(), want);
}

#[tokio::test]
async fn ls_pages_default_yields_the_error_as_the_first_item() {
    let fs = fs();
    let mut s = fs.ls_pages("/missing");
    let first = s.next().await.expect("one item");
    assert_eq!(first.unwrap_err().kind(), ErrorKind::NotFound);
    assert!(s.next().await.is_none());
}

#[tokio::test]
async fn find_pages_default_holds_exactly_the_find_entries() {
    let fs = fs();
    let fs: &dyn FileSystem = &fs;
    for opts in [
        FindOptions::default(),
        FindOptions {
            withdirs: true,
            maxdepth: None,
        },
        FindOptions {
            withdirs: false,
            maxdepth: Some(1),
        },
    ] {
        let want = fs.find("/d", &opts).await.unwrap();
        let mut got = collect(fs.find_pages("/d", &opts)).await.unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(got, want, "{opts:?}");
    }
}

/// The page streams must be usable from spawned tasks (`Send`).
#[tokio::test]
async fn page_streams_are_send() {
    let fs = Arc::new(fs());
    let n = tokio::spawn(async move {
        let opts = FindOptions::default();
        let a = collect(fs.ls_pages("/d")).await.unwrap().len();
        let b = collect(fs.find_pages("/d", &opts)).await.unwrap().len();
        a + b
    })
    .await
    .unwrap();
    assert_eq!(n, 3 + 3);
}
