//! Per-open tuning values and where they came from (autotuner phase A0a,
//! docs/PLAN.md §4.9 "Explicit options").
//!
//! The Python classes pass `None` for every per-open value the caller did
//! not supply (`block_size`, `cache_type`, each `cache_options` key) and
//! send the value they would have used instead - a class default such as
//! s3fs's 50 MiB `default_block_size`, or a filesystem-level option - in a
//! separate `defaults` dict. The effective value is `explicit` if given,
//! else the default, else the backend's own default (`None` here), so the
//! values the backend sees are exactly those of the older call shape, which
//! forwarded the default as if the caller had set it. That older shape
//! keeps working: without `defaults`, every value given is reported as
//! explicit.
//!
//! Nothing here changes behaviour; it only records the source so that
//! `RustReader.knobs` / `RustWriter.knobs` (and later the autotuner's pin
//! table, phase A0b) can tell a user pin from a default.

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

/// Where a per-open value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// Given by the caller of `open()`.
    Explicit,
    /// Not given by the caller: a default of the Python class or the
    /// filesystem, or (when the value is `None`) the backend's own default.
    Default,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Explicit => "explicit",
            Source::Default => "default",
        }
    }
}

/// One per-open value: the effective value (`None`: the backend decides)
/// and its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Knob<T> {
    pub value: Option<T>,
    pub source: Source,
}

impl<T> Knob<T> {
    /// The caller's value if given, else the default.
    pub fn resolve(explicit: Option<T>, default: Option<T>) -> Self {
        match explicit {
            Some(v) => Knob {
                value: Some(v),
                source: Source::Explicit,
            },
            None => Knob {
                value: default,
                source: Source::Default,
            },
        }
    }
}

impl<T: Clone> Knob<T> {
    /// The effective value.
    pub fn get(&self) -> Option<T> {
        self.value.clone()
    }
}

/// The per-open values of `open_read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadKnobs {
    /// fsspec `cache_type`; `"readahead"` when neither given nor defaulted.
    pub cache_type: Knob<String>,
    /// Block size of block caches.
    pub block_size: Knob<usize>,
    /// `cache_options["maxblocks"]`.
    pub max_blocks: Knob<usize>,
    /// `cache_options["request_size"]`.
    pub request_size: Knob<usize>,
    /// `cache_options["concurrency"]`.
    pub concurrency: Knob<usize>,
}

/// The default cache type when nothing is given (fsspec's
/// `AbstractBufferedFile` default).
pub(crate) const DEFAULT_CACHE_TYPE: &str = "readahead";

impl ReadKnobs {
    /// Resolve the explicit arguments of `open_read` against its
    /// `defaults` dict (keys `cache_type`, `block_size`, `max_blocks`,
    /// `request_size`, `concurrency`; `None` values mean "no default";
    /// other keys are an error).
    pub fn from_py(
        cache_type: Option<String>,
        block_size: Option<usize>,
        max_blocks: Option<usize>,
        request_size: Option<usize>,
        concurrency: Option<usize>,
        defaults: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let d = Defaults::new(
            defaults,
            &[
                "cache_type",
                "block_size",
                "max_blocks",
                "request_size",
                "concurrency",
            ],
        )?;
        let mut cache_type = Knob::resolve(cache_type, d.string("cache_type")?);
        if cache_type.value.is_none() {
            cache_type.value = Some(DEFAULT_CACHE_TYPE.to_owned());
        }
        Ok(ReadKnobs {
            cache_type,
            block_size: Knob::resolve(block_size, d.usize("block_size")?),
            max_blocks: Knob::resolve(max_blocks, d.usize("max_blocks")?),
            request_size: Knob::resolve(request_size, d.usize("request_size")?),
            concurrency: Knob::resolve(concurrency, d.usize("concurrency")?),
        })
    }

    /// The effective cache type.
    pub fn cache_type(&self) -> &str {
        self.cache_type
            .value
            .as_deref()
            .unwrap_or(DEFAULT_CACHE_TYPE)
    }

    /// `{name: {"value": v, "source": "explicit" | "default"}}`.
    pub fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        put(&d, "cache_type", &self.cache_type)?;
        put(&d, "block_size", &self.block_size)?;
        put(&d, "max_blocks", &self.max_blocks)?;
        put(&d, "request_size", &self.request_size)?;
        put(&d, "concurrency", &self.concurrency)?;
        Ok(d)
    }
}

/// The per-open values of `open_write`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteKnobs {
    /// Part-size hint of the backend (`WriteOptions::block_size`).
    pub block_size: Knob<usize>,
    /// Write-buffer size.
    pub buffer_size: Knob<usize>,
}

impl WriteKnobs {
    /// Resolve the explicit arguments of `open_write` against its
    /// `defaults` dict (keys `block_size`, `buffer_size`).
    pub fn from_py(
        block_size: Option<usize>,
        buffer_size: Option<usize>,
        defaults: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let d = Defaults::new(defaults, &["block_size", "buffer_size"])?;
        Ok(WriteKnobs {
            block_size: Knob::resolve(block_size, d.usize("block_size")?),
            buffer_size: Knob::resolve(buffer_size, d.usize("buffer_size")?),
        })
    }

    /// `{name: {"value": v, "source": "explicit" | "default"}}`.
    pub fn to_py<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        put(&d, "block_size", &self.block_size)?;
        put(&d, "buffer_size", &self.buffer_size)?;
        Ok(d)
    }
}

fn put<'py, T>(d: &Bound<'py, PyDict>, name: &str, k: &Knob<T>) -> PyResult<()>
where
    T: Clone + IntoPyObject<'py>,
{
    let py = d.py();
    let e = PyDict::new(py);
    match &k.value {
        Some(v) => e.set_item("value", v.clone().into_bound_py_any(py)?)?,
        None => e.set_item("value", py.None())?,
    }
    e.set_item("source", k.source.name())?;
    d.set_item(name, e)
}

/// A validated `defaults` dict.
struct Defaults<'a, 'py> {
    dict: Option<&'a Bound<'py, PyDict>>,
}

impl<'a, 'py> Defaults<'a, 'py> {
    fn new(dict: Option<&'a Bound<'py, PyDict>>, allowed: &[&str]) -> PyResult<Self> {
        if let Some(d) = dict {
            for k in d.keys() {
                let key: String = k
                    .extract()
                    .map_err(|_| PyTypeError::new_err("defaults keys must be str"))?;
                if !allowed.contains(&key.as_str()) {
                    return Err(PyValueError::new_err(format!(
                        "unknown default {key:?} (expected one of {})",
                        allowed.join(", ")
                    )));
                }
            }
        }
        Ok(Defaults { dict })
    }

    fn get(&self, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        match self.dict {
            Some(d) => Ok(d.get_item(key)?.filter(|v| !v.is_none())),
            None => Ok(None),
        }
    }

    // Bad values propagate pyo3's own extract error (TypeError for a
    // non-int or non-str, OverflowError for a negative int), the same error
    // the explicit `Option<usize>`/`Option<String>` argument raises, so
    // moving a value from `open()` to the filesystem changes no exception
    // type (F-a0-013).
    fn usize(&self, key: &str) -> PyResult<Option<usize>> {
        self.get(key)?.map(|v| v.extract::<usize>()).transpose()
    }

    fn string(&self, key: &str) -> PyResult<Option<String>> {
        self.get(key)?.map(|v| v.extract::<String>()).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_wins_over_default() {
        let k = Knob::resolve(Some(1usize), Some(2));
        assert_eq!(k.get(), Some(1));
        assert_eq!(k.source, Source::Explicit);
    }

    #[test]
    fn default_used_when_not_given() {
        let k = Knob::resolve(None, Some(2usize));
        assert_eq!(k.get(), Some(2));
        assert_eq!(k.source, Source::Default);
        let k: Knob<usize> = Knob::resolve(None, None);
        assert_eq!(k.get(), None);
        assert_eq!(k.source, Source::Default);
    }

    #[test]
    fn source_names() {
        assert_eq!(Source::Explicit.name(), "explicit");
        assert_eq!(Source::Default.name(), "default");
    }
}
