//! `IO.open`: Python arguments translated to [`OpenOptions`] / [`CreateOptions`].
//!
//! Everything that is not type translation — format detection, R-set assembly
//! and role routing, writer selection, prefetch hints — lives in core
//! (`osml_imagery_io::io`). This module turns Python's `paths` / `mode` / `format` /
//! `roles` / `filesystem` into sources and sinks:
//!
//! | Python | Core |
//! |---|---|
//! | `str` path, `file://` | [`ByteSource::path`] / [`ByteSink::path`] |
//! | remote URL, `filesystem=` | fsspec handle → [`PyReadStream`] (`ByteSource::ranged`) or owning [`PyWriteStream`] (`ByteSink::writer`), named with the URL |
//! | `BinaryIO` | seekable with known size → `ByteSource::ranged`; otherwise read fully → `ByteSource::bytes` |
//! | `list[...]` + `roles=` | repeated `source_with_roles` / `sink_with_roles` |
//! | `format=` | [`Format::from_str`](std::str::FromStr) |
//! | `OSML_IO_STRUCTURE_PATH` | `structures(...)`: a registry with those search paths |

use std::sync::Arc;

use pyo3::exceptions::{PyIOError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyList};

use crate::error::to_py_err;
use crate::parser::env_structure_registry;
use crate::stream::{probe_fsspec_refs, PyReadStream, PyWriteStream};
use crate::{PyDatasetReader, PyDatasetWriter};
use osml_imagery_io::{ByteSink, ByteSource, CreateOptions, Format, OpenOptions};

/// Accepts a single string, a list of strings, a single file-like object,
/// or a list of file-like objects from Python.
///
/// This enum allows `IO.open()` to accept:
/// - `str` → `Single` (single file path)
/// - `list[str]` → `Multiple` (R-set file paths)
/// - file-like object → `Stream` (single stream)
/// - `list[BinaryIO]` → `StreamList` (multi-source streams, requires `roles`)
#[cfg_attr(test, derive(Debug))]
enum PathsArg {
    Single(String),
    Multiple(Vec<String>),
    Stream(Py<PyAny>),
    StreamList(Vec<Py<PyAny>>),
}

/// Returns true if the object is file-like (has a `.read` or `.write` attribute).
///
/// This is a duck-typing check that matches any object implementing the
/// standard Python read/write protocol — `io.BytesIO`, fsspec file handles,
/// HTTP response stream wrappers, etc.
fn is_file_like(obj: &Bound<'_, PyAny>) -> bool {
    obj.hasattr("read").unwrap_or(false) || obj.hasattr("write").unwrap_or(false)
}

impl<'a, 'py> FromPyObject<'a, 'py> for PathsArg {
    type Error = PyErr;

    fn extract(ob: Borrowed<'a, 'py, PyAny>) -> Result<Self, Self::Error> {
        // Try `str` first — this takes precedence so a bare Python string is
        // always treated as a file path, even though strings happen to have
        // attributes that collide with file-like probing.
        if let Ok(s) = ob.extract::<String>() {
            return Ok(PathsArg::Single(s));
        }

        // Try a list — the elements are either all strings (path list) or
        // all file-like objects (stream list); mixed lists are rejected.
        if let Ok(list) = ob.cast::<PyList>() {
            let mut strings: Vec<String> = Vec::new();
            let mut streams: Vec<Py<PyAny>> = Vec::new();

            for item in list.iter() {
                if let Ok(s) = item.extract::<String>() {
                    if !streams.is_empty() {
                        return Err(PyTypeError::new_err(
                            "List elements must be all strings or all file-like objects \
                             (mixed list not supported)",
                        ));
                    }
                    strings.push(s);
                } else if is_file_like(&item) {
                    if !strings.is_empty() {
                        return Err(PyTypeError::new_err(
                            "List elements must be all strings or all file-like objects \
                             (mixed list not supported)",
                        ));
                    }
                    streams.push(item.clone().unbind());
                } else {
                    return Err(PyTypeError::new_err(
                        "List elements must be all strings or all file-like objects",
                    ));
                }
            }

            if !strings.is_empty() {
                return Ok(PathsArg::Multiple(strings));
            }
            if !streams.is_empty() {
                return Ok(PathsArg::StreamList(streams));
            }
            return Err(PyValueError::new_err("paths list cannot be empty"));
        }

        // Not a str, not a list — try a single file-like object.
        if is_file_like(&ob) {
            return Ok(PathsArg::Stream(Py::<PyAny>::from(ob)));
        }

        Err(PyValueError::new_err("paths must be a str or list[str]"))
    }
}

/// Entry point for opening geospatial datasets for reading or writing.
///
/// The ``IO`` class provides a single static method, ``open``, that accepts
/// a file path string, a list of file paths, a file-like object (stream),
/// or a list of file-like objects, and returns either a
/// :class:`DatasetReader` or a :class:`DatasetWriter` depending on the
/// requested mode. When reading, the file format is detected from the file
/// header bytes, falling back to the path's extension — for paths and streams
/// alike. Both local file paths and ``file://`` URIs are supported.
///
/// Example:
///
/// ```python
/// from aws.osml.io import IO
///
/// # Read mode — single string path (format auto-detected)
/// with IO.open("image.ntf", "r") as dataset:
///     keys = dataset.get_asset_keys()
///     asset = dataset.get_asset(keys[0])
///
/// # Read mode — from an in-memory byte buffer (format detected from the header)
/// import io
/// with IO.open(io.BytesIO(raw_bytes), "r") as dataset:
///     keys = dataset.get_asset_keys()
///
/// # Write mode — returns a DatasetWriter
/// with IO.open("output.ntf", "w", "nitf") as writer:
///     writer.add_asset("image", provider, "Title", "Description", ["data"])
/// ```
#[pyclass(name = "IO")]
pub struct IO;

#[pymethods]
impl IO {
    /// Open a dataset for reading or writing.
    ///
    /// When reading, the format is detected from the file header bytes,
    /// falling back to the file extension; an explicit ``format`` overrides
    /// detection. When writing to a file, the format is inferred from the
    /// extension or may be provided explicitly. When writing to a file-like
    /// object (stream), the ``format`` parameter is required since there is no
    /// filename to inspect. Use a context manager (``with`` statement) on the
    /// returned object to ensure file handles are released.
    ///
    /// :param paths: A file path, list of file paths, file-like object, or
    ///     list of file-like objects. For single-file formats a bare string
    ///     is accepted (``"image.ntf"``). For multi-file R-set datasets a
    ///     list is required. File-like objects must implement ``.read()``
    ///     for read mode and ``.write()`` + ``.flush()`` for write mode
    ///     (e.g., ``io.BytesIO``, fsspec file handles). Accepts local paths,
    ///     ``file://`` URIs, and remote URLs such as ``s3://`` (resolved via
    ///     fsspec — see ``filesystem``).
    /// :type paths: str | list[str] | BinaryIO | list[BinaryIO]
    /// :param mode: ``"r"`` for reading or ``"w"`` for writing. Defaults to
    ///     ``"r"``.
    /// :type mode: str
    /// :param format: Format identifier (e.g., ``"nitf"``, ``"geotiff"``,
    ///     ``"png"``). Required when writing to a stream or list of streams,
    ///     and when writing to a file with an unrecognized extension.
    ///     Optional otherwise; when reading, it overrides format detection.
    /// :type format: str or None
    /// :param filesystem: An optional fsspec filesystem instance. When given,
    ///     ``paths`` is opened through it. In read mode, range reads run
    ///     concurrently over the filesystem's ``cat_ranges``; in write mode, the
    ///     library opens a write handle per key and commits it (closes it) when
    ///     the writer is closed. Accepts both a single path string and a list of
    ///     paths (an R-set pyramid) in either mode; the shared filesystem is
    ///     applied to every entry in the list. When omitted, a remote URL string
    ///     (e.g. ``s3://bucket/key.tif``) is resolved to a filesystem internally
    ///     via ``fsspec.core.url_to_fs``. Local paths, ``file://`` URIs, and
    ///     in-memory streams are unaffected and do not require it. Passing
    ///     ``filesystem`` together with an in-memory/file-like stream or a list
    ///     of streams is a ``ValueError`` (a stream carries its own transport).
    /// :type filesystem: fsspec.AbstractFileSystem or None
    /// :param roles: Explicit role strings for each source. ``list[str]``
    ///     when ``paths`` is a single source, ``list[list[str]]`` when
    ///     ``paths`` is a list. Recognised roles: ``"data"`` designates the
    ///     base source; ``"overview:N"`` (N >= 1) designates an R-set
    ///     overview at resolution level N. ``roles`` is required when
    ///     ``paths`` is a list of streams (no filename to derive roles
    ///     from). For a list of file paths, ``roles`` is optional; if
    ///     omitted, roles are inferred from the filenames: a ``.rN`` suffix
    ///     is ``overview:N``, anything else ``data``.
    /// :type roles: list[str] or list[list[str]] or None
    /// :returns: A :class:`DatasetReader` when *mode* is ``"r"``, or a
    ///     :class:`DatasetWriter` when *mode* is ``"w"``.
    /// :rtype: DatasetReader or DatasetWriter
    /// :raises ValueError: If *paths* is empty, the mode is invalid, the
    ///     roles are malformed, or ``format``/``roles`` is missing when
    ///     required.
    /// :raises TypeError: If ``paths`` has an invalid type, or a file-like
    ///     object is missing the required methods.
    /// :raises IOError: If the file cannot be opened, its format cannot be
    ///     determined, or the format is not supported.
    ///
    /// .. note::
    ///
    ///    A seekable stream with a known size is read on demand through range
    ///    reads. Any other stream is loaded into memory via ``.read()``; for
    ///    large files (multi-GB NITF) this is significantly more expensive
    ///    than the memory-mapped file path.
    ///
    /// Example:
    ///
    /// ```python
    /// from aws.osml.io import IO
    /// import io
    ///
    /// # Read mode — single string path
    /// with IO.open("image.ntf", "r") as dataset:
    ///     print(type(dataset))  # DatasetReader
    ///
    /// # Read mode — list of paths (R-set, .rN detection)
    /// with IO.open(["image.ntf", "image.ntf.r1"], "r") as dataset:
    ///     print(type(dataset))  # DatasetReader
    ///
    /// # Read mode — list of streams with explicit roles
    /// streams = [open("image.ntf", "rb"), open("image.ntf.r1", "rb")]
    /// with IO.open(streams, "r", roles=[["data"], ["overview:1"]]) as dataset:
    ///     print(type(dataset))  # DatasetReader
    ///
    /// # Write mode — to an in-memory buffer
    /// buf = io.BytesIO()
    /// with IO.open(buf, "w", "png") as writer:
    ///     writer.add_asset("image", provider, "Title", "Description", ["data"])
    /// encoded_bytes = buf.getvalue()
    /// ```
    #[staticmethod]
    #[pyo3(signature = (paths, mode="r", format=None, roles=None, filesystem=None))]
    fn open(
        py: Python<'_>,
        paths: PathsArg,
        mode: &str,
        format: Option<&str>,
        roles: Option<&Bound<'_, PyAny>>,
        filesystem: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        // A stream carries its own transport, so `filesystem=` with a stream
        // is contradictory; reject it before anything else.
        if filesystem.is_some() && matches!(paths, PathsArg::Stream(_) | PathsArg::StreamList(_)) {
            return Err(PyValueError::new_err(
                "filesystem= cannot be combined with an in-memory or file-like \
                 stream; pass a path string (e.g. 's3://bucket/key.tif') instead",
            ));
        }

        let (entries, roles) = match paths {
            PathsArg::Single(path) => {
                if path.is_empty() {
                    return Err(PyValueError::new_err("paths list cannot be empty"));
                }
                // `roles` for a single source is validated for shape only; one
                // file is always the dataset.
                normalize_roles(roles, 1)?;
                (Entries::Paths(vec![path]), None)
            }
            PathsArg::Multiple(paths) => {
                if paths.is_empty() || paths.iter().any(|p| p.is_empty()) {
                    return Err(PyValueError::new_err("paths list cannot be empty"));
                }
                let roles = normalize_roles(roles, paths.len())?;
                (Entries::Paths(paths), roles)
            }
            PathsArg::Stream(stream) => {
                if mode == "w" && format.is_none() {
                    return Err(stream_format_required());
                }
                normalize_roles(roles, 1)?;
                (Entries::Streams(vec![stream]), None)
            }
            PathsArg::StreamList(streams) => {
                if streams.is_empty() {
                    return Err(PyValueError::new_err("paths list cannot be empty"));
                }
                if mode == "w" && format.is_none() {
                    return Err(stream_format_required());
                }
                let roles = normalize_roles(roles, streams.len())?.ok_or_else(|| {
                    PyValueError::new_err(
                        "roles is required when the source list contains file-like objects; \
                         there is no filename to derive roles from",
                    )
                })?;
                (Entries::Streams(streams), Some(roles))
            }
        };

        // `jbp` names the JBP reader, which reads both NITF and NSIF; it has
        // never been a write format, since a writer must pick one of the two.
        if mode == "w" && format.is_some_and(|f| f.eq_ignore_ascii_case("jbp")) {
            return Err(PyIOError::new_err(
                "Unsupported format: 'jbp' is read-only; write 'nitf' or 'nsif'",
            ));
        }
        let format: Option<Format> = format.map(str::parse).transpose().map_err(to_py_err)?;
        match mode {
            "r" => {
                let reader = open_reader(py, entries, format, roles, filesystem)?;
                Ok(reader.into_pyobject(py)?.into_any().unbind())
            }
            "w" => {
                let writer = create_writer(py, entries, format, roles, filesystem)?;
                Ok(writer.into_pyobject(py)?.into_any().unbind())
            }
            _ => Err(PyValueError::new_err(format!(
                "Invalid mode '{}'. Expected 'r' for reading or 'w' for writing.",
                mode
            ))),
        }
    }
}

/// The files of one `IO.open` call.
enum Entries {
    Paths(Vec<String>),
    Streams(Vec<Py<PyAny>>),
}

fn stream_format_required() -> PyErr {
    PyValueError::new_err("format is required when writing to a stream")
}

/// Opens the dataset for reading: one [`ByteSource`] per entry, with roles when
/// given.
fn open_reader(
    py: Python<'_>,
    entries: Entries,
    format: Option<Format>,
    roles: Option<NormalizedRoles>,
    filesystem: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyDatasetReader> {
    let sources = match entries {
        Entries::Paths(paths) => paths
            .iter()
            .map(|p| source_for_path(py, p, filesystem))
            .collect::<PyResult<Vec<_>>>()?,
        Entries::Streams(streams) => streams
            .iter()
            .map(|s| source_for_stream(py, s))
            .collect::<PyResult<Vec<_>>>()?,
    };
    let mut opts = OpenOptions::new().structures(Arc::new(env_structure_registry()));
    if let Some(f) = format {
        opts = opts.format(f);
    }
    for (idx, source) in sources.into_iter().enumerate() {
        opts = match &roles {
            Some(roles) => opts.source_with_roles(source, roles[idx].iter().map(String::as_str)),
            None => opts.source(source),
        };
    }
    Ok(PyDatasetReader::new(opts.open().map_err(to_py_err)?))
}

/// Creates the dataset for writing: one [`ByteSink`] per entry, with roles
/// when given. Without `format`, it is inferred from the first path's
/// extension (an R-set `.rN` suffix is skipped).
fn create_writer(
    py: Python<'_>,
    entries: Entries,
    format: Option<Format>,
    roles: Option<NormalizedRoles>,
    filesystem: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyDatasetWriter> {
    let format = match (format, &entries) {
        (Some(f), _) => f,
        (None, Entries::Paths(paths)) => Format::from_path(&paths[0]).ok_or_else(|| {
            PyValueError::new_err(
                "Cannot determine output format: no format specified and file \
                 extension is not recognized",
            )
        })?,
        (None, Entries::Streams(_)) => return Err(stream_format_required()),
    };
    let sinks = match entries {
        Entries::Paths(paths) => paths
            .iter()
            .map(|p| sink_for_path(py, p, filesystem))
            .collect::<PyResult<Vec<_>>>()?,
        Entries::Streams(streams) => streams
            .into_iter()
            .map(|s| {
                validate_writable_stream(py, &s)?;
                // The caller owns the stream: the sink neither closes nor
                // discards it.
                Ok(ByteSink::writer(PyWriteStream::new(s)))
            })
            .collect::<PyResult<Vec<_>>>()?,
    };
    let mut opts = CreateOptions::new(format).structures(Arc::new(env_structure_registry()));
    for (idx, sink) in sinks.into_iter().enumerate() {
        opts = match &roles {
            Some(roles) => opts.sink_with_roles(sink, roles[idx].iter().map(String::as_str)),
            None => opts.sink(sink),
        };
    }
    Ok(PyDatasetWriter::new(opts.create().map_err(to_py_err)?))
}

/// A local path with any `file://` prefix removed.
fn local_path(path: &str) -> &str {
    path.strip_prefix("file://").unwrap_or(path)
}

/// The fsspec filesystem and path to open `path` through, or `None` for a
/// local path. An explicit `filesystem` opens `path` verbatim (the filesystem
/// strips any scheme itself); a remote URL resolves through
/// `fsspec.core.url_to_fs`.
fn resolve_remote<'py>(
    py: Python<'py>,
    path: &str,
    filesystem: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<(Bound<'py, PyAny>, String)>> {
    if let Some(fs) = filesystem {
        return Ok(Some((fs.clone(), path.to_string())));
    }
    if !is_remote_url(path) {
        return Ok(None);
    }
    let url_to_fs = py
        .import("fsspec")
        .map_err(|e| {
            PyValueError::new_err(format!(
                "fsspec is required to open remote URL '{}': {}",
                path, e
            ))
        })?
        .getattr("core")?
        .getattr("url_to_fs")?;
    let resolved = url_to_fs.call1((path,)).map_err(|e| {
        PyIOError::new_err(format!("failed to resolve remote URL '{}': {}", path, e))
    })?;
    let fs = resolved.get_item(0)?;
    let resolved_path: String = resolved.get_item(1)?.extract()?;
    Ok(Some((fs, resolved_path)))
}

/// The read source for one path: a remote URL or `filesystem=` entry opens an
/// fsspec handle (named with `path`, so its extension and `.rN` suffix still
/// count); a local path is memory-mapped.
fn source_for_path(
    py: Python<'_>,
    path: &str,
    filesystem: Option<&Bound<'_, PyAny>>,
) -> PyResult<ByteSource> {
    let Some((fs, open_path)) = resolve_remote(py, path, filesystem)? else {
        return Ok(ByteSource::path(local_path(path)));
    };
    let handle = fs
        .call_method1("open", (open_path.as_str(), "rb"))
        .map_err(|e| {
            PyIOError::new_err(format!("failed to open remote source '{}': {}", path, e))
        })?;
    Ok(source_for_stream(py, &handle.unbind())?.named(path))
}

/// The read source for a Python stream: range reads when it is seekable with a
/// known size (concurrent through `cat_ranges` for an fsspec handle), otherwise
/// its whole content via `.read()`.
fn source_for_stream(py: Python<'_>, stream_obj: &Py<PyAny>) -> PyResult<ByteSource> {
    match probe_seekable_size(py, stream_obj) {
        Some(size) => {
            let fsspec = probe_fsspec_refs(py, stream_obj);
            Ok(ByteSource::ranged(PyReadStream::new(
                stream_obj.clone_ref(py),
                size,
                fsspec,
            )))
        }
        None => Ok(ByteSource::bytes(read_stream_bytes(py, stream_obj)?)),
    }
}

/// The write sink for one path: a remote URL or `filesystem=` entry opens a
/// library-owned fsspec handle, committed (closed) on a successful close and
/// discarded otherwise; a local path is a local file.
fn sink_for_path(
    py: Python<'_>,
    path: &str,
    filesystem: Option<&Bound<'_, PyAny>>,
) -> PyResult<ByteSink> {
    let Some((fs, open_path)) = resolve_remote(py, path, filesystem)? else {
        return Ok(ByteSink::path(local_path(path)));
    };
    let handle = fs
        .call_method1("open", (open_path.as_str(), "wb"))
        .map_err(|e| {
            PyIOError::new_err(format!(
                "failed to open remote destination '{}': {}",
                path, e
            ))
        })?;
    let handle_obj: Py<PyAny> = handle.unbind();
    validate_writable_stream(py, &handle_obj)?;
    Ok(ByteSink::writer(PyWriteStream::new_owning(handle_obj)).named(path))
}

/// Normalized roles shape: one `Vec<String>` per source, indexed by source
/// position. See [`normalize_roles`].
type NormalizedRoles = Vec<Vec<String>>;

/// Normalizes the Python `roles` parameter into a `Vec<Vec<String>>`.
///
/// The parameter accepts two shapes from Python:
/// - `list[str]` (single-source form): one role list applied to the single
///   source. `num_sources` must be 1.
/// - `list[list[str]]` (multi-source form): one inner list per source. The
///   length must match `num_sources`.
///
/// Returns `Ok(None)` when `roles` was not provided.
fn normalize_roles(
    roles: Option<&Bound<'_, PyAny>>,
    num_sources: usize,
) -> PyResult<Option<NormalizedRoles>> {
    let Some(obj) = roles else {
        return Ok(None);
    };

    // Prefer the multi-source form: list[list[str]]
    if let Ok(outer) = obj.extract::<Vec<Vec<String>>>() {
        if outer.len() != num_sources {
            return Err(PyValueError::new_err(format!(
                "roles list length ({}) does not match number of sources ({})",
                outer.len(),
                num_sources
            )));
        }
        return Ok(Some(outer));
    }

    // Fall back to the single-source form: list[str]
    if let Ok(flat) = obj.extract::<Vec<String>>() {
        if num_sources != 1 {
            return Err(PyValueError::new_err(
                "roles must be list[list[str]] when there are multiple sources",
            ));
        }
        return Ok(Some(vec![flat]));
    }

    Err(PyTypeError::new_err(
        "roles must be list[str] or list[list[str]]",
    ))
}

/// Probes a Python stream for range-read capability.
///
/// Returns `Some(total_size)` when the stream is seekable and its size can be
/// determined (via a `.size` attribute or `seek(0, SEEK_END)`), and `None`
/// otherwise (non-seekable, unknown size, or a zero-length source) — signalling
/// the caller to fall back to the full-read path. Probing never consumes the
/// stream: the read position is restored to 0 before returning.
fn probe_seekable_size(py: Python<'_>, stream_obj: &Py<PyAny>) -> Option<u64> {
    let bound = stream_obj.bind(py);

    // Must be readable and seekable. `seekable()` is the authoritative check;
    // treat a missing/raising `seekable()` as non-seekable.
    if !bound.hasattr("read").unwrap_or(false) {
        return None;
    }
    let seekable = bound
        .call_method0("seekable")
        .ok()
        .and_then(|v| v.extract::<bool>().ok())
        .unwrap_or(false);
    if !seekable {
        return None;
    }

    // Prefer an explicit `.size` attribute (fsspec file handles expose it) to
    // avoid a seek round-trip; fall back to `seek(0, SEEK_END)`.
    let size = bound
        .getattr("size")
        .ok()
        .and_then(|v| v.extract::<u64>().ok())
        .or_else(|| {
            // whence=2 is SEEK_END; the return value is the resulting position.
            bound
                .call_method1("seek", (0u64, 2i32))
                .ok()
                .and_then(|v| v.extract::<u64>().ok())
        })?;

    // Restore the read position so the fetcher and any full-read fallback see a
    // stream positioned at the start.
    bound.call_method1("seek", (0u64, 0i32)).ok()?;

    if size == 0 {
        return None;
    }
    Some(size)
}

/// Returns `true` when `path` is a URL with a non-local scheme (e.g. `s3://`,
/// `gcs://`, `http://`) that should be resolved to an fsspec filesystem.
///
/// Plain paths, `file://`, and `local://` are local and return `false` so they
/// stay on the memory-mapped reader. The scheme is validated to be a plausible
/// URL scheme (alphanumerics plus `+`/`-`/`.`) to avoid treating a Windows
/// drive path or a `://`-containing filename as a remote URL.
fn is_remote_url(path: &str) -> bool {
    match path.find("://") {
        Some(idx) => {
            let scheme = &path[..idx];
            !scheme.is_empty()
                && scheme != "file"
                && scheme != "local"
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
        None => false,
    }
}

/// Reads all bytes from a Python stream via `.read()`.
///
/// Validates the stream has a `.read()` method, calls it, and returns the
/// result as an owned `Vec<u8>`. Copying to an owned buffer (rather than
/// borrowing the `PyBytes` content) ensures the byte slice outlives the
/// Python object for the duration of format parsing, which is important
/// because format readers may store references into the input data.
fn read_stream_bytes(py: Python<'_>, stream_obj: &Py<PyAny>) -> PyResult<Vec<u8>> {
    let bound = stream_obj.bind(py);
    if !bound.hasattr("read").unwrap_or(false) {
        return Err(PyTypeError::new_err(
            "Object is not a valid readable file-like object: missing .read() method",
        ));
    }

    let result = bound
        .call_method0("read")
        .map_err(|e| PyIOError::new_err(format!("Failed to read from stream: {}", e)))?;

    let py_bytes = result
        .cast::<PyBytes>()
        .map_err(|_| PyTypeError::new_err(".read() must return bytes"))?;
    let data = py_bytes.as_bytes().to_vec();

    if data.is_empty() {
        return Err(PyValueError::new_err("Stream contained no data"));
    }

    Ok(data)
}

/// Validates that a Python object has `.write()` and `.flush()` methods.
fn validate_writable_stream(py: Python<'_>, stream_obj: &Py<PyAny>) -> PyResult<()> {
    let bound = stream_obj.bind(py);
    if !bound.hasattr("write").unwrap_or(false) {
        return Err(PyTypeError::new_err(
            "Object is not a valid writable file-like object: missing .write() method",
        ));
    }
    if !bound.hasattr("flush").unwrap_or(false) {
        return Err(PyTypeError::new_err(
            "Object is not a valid writable file-like object: missing .flush() method",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::write_png;
    use osml_imagery_io::AssetType;

    #[test]
    fn test_local_path_strips_file_scheme() {
        assert_eq!(local_path("file:///tmp/a.ntf"), "/tmp/a.ntf");
        assert_eq!(local_path("/tmp/a.ntf"), "/tmp/a.ntf");
        assert_eq!(local_path("rel/a.ntf"), "rel/a.ntf");
    }

    // =========================================================================
    // PathsArg extraction tests
    // =========================================================================

    #[test]
    fn test_paths_arg_extract_string() {
        // A Python str should produce PathsArg::Single
        Python::attach(|py| {
            let py_str = "image.ntf".into_pyobject(py).unwrap();
            let any_ref = py_str.as_any();
            let arg = PathsArg::extract(any_ref.as_borrowed()).unwrap();
            match arg {
                PathsArg::Single(s) => assert_eq!(s, "image.ntf".to_string()),
                other => panic!("Expected PathsArg::Single, got: {:?}", other),
            }
        });
    }

    #[test]
    fn test_paths_arg_extract_list() {
        // A Python list[str] should produce PathsArg::Multiple
        Python::attach(|py| {
            let py_list = vec!["a.ntf", "b.ntf"].into_pyobject(py).unwrap();
            let any_ref = py_list.as_any();
            let arg = PathsArg::extract(any_ref.as_borrowed()).unwrap();
            match arg {
                PathsArg::Multiple(v) => {
                    assert_eq!(v, vec!["a.ntf".to_string(), "b.ntf".to_string()]);
                }
                other => panic!("Expected PathsArg::Multiple, got: {:?}", other),
            }
        });
    }

    #[test]
    fn test_paths_arg_extract_invalid_type() {
        // A Python int should produce an error
        Python::attach(|py| {
            crate::test_support::import_fsspec(py);
            let py_int = 42i64.into_pyobject(py).unwrap();
            let any_ref = py_int.as_any();
            let result = PathsArg::extract(any_ref.as_borrowed());
            assert!(result.is_err());
            let err_msg = result.unwrap_err().to_string();
            assert!(
                err_msg.contains("paths must be a str or list[str]"),
                "Expected 'paths must be a str or list[str]' in error, got: {}",
                err_msg
            );
        });
    }

    // =========================================================================
    // PathsArg stream variant tests (Task 8.1)
    // =========================================================================

    /// A Python file-like object (e.g., `io.BytesIO`) is extracted as
    /// `PathsArg::Stream`.
    #[test]
    fn test_paths_arg_extract_stream() {
        Python::attach(|py| {
            let io_module = py.import("io").unwrap();
            let bytesio = io_module.call_method0("BytesIO").unwrap();
            let any_ref = bytesio.as_any();
            let arg = PathsArg::extract(any_ref.as_borrowed()).unwrap();
            assert!(
                matches!(arg, PathsArg::Stream(_)),
                "Expected PathsArg::Stream, got: {:?}",
                arg
            );
        });
    }

    /// A Python list of file-like objects is extracted as
    /// `PathsArg::StreamList`.
    #[test]
    fn test_paths_arg_extract_stream_list() {
        Python::attach(|py| {
            let io_module = py.import("io").unwrap();
            let b1 = io_module.call_method0("BytesIO").unwrap();
            let b2 = io_module.call_method0("BytesIO").unwrap();
            let list = pyo3::types::PyList::new(py, &[b1, b2]).unwrap();
            let any_ref = list.as_any();
            let arg = PathsArg::extract(any_ref.as_borrowed()).unwrap();
            match arg {
                PathsArg::StreamList(v) => assert_eq!(v.len(), 2),
                other => panic!("Expected PathsArg::StreamList, got: {:?}", other),
            }
        });
    }

    /// A Python `str` is classified as a path even though strings happen to
    /// have attribute names that could collide with file-like probing.
    #[test]
    fn test_paths_arg_prefers_string_over_stream() {
        Python::attach(|py| {
            let py_str = "path.ntf".into_pyobject(py).unwrap();
            let any_ref = py_str.as_any();
            let arg = PathsArg::extract(any_ref.as_borrowed()).unwrap();
            assert!(
                matches!(arg, PathsArg::Single(ref s) if s == "path.ntf"),
                "Expected PathsArg::Single, got: {:?}",
                arg
            );
        });
    }

    /// A mixed list of `str` and file-like objects raises a `TypeError`.
    #[test]
    fn test_paths_arg_rejects_mixed_list() {
        Python::attach(|py| {
            let io_module = py.import("io").unwrap();
            let bytesio = io_module.call_method0("BytesIO").unwrap();
            let str_item = "path.ntf".into_pyobject(py).unwrap();
            let list = pyo3::types::PyList::new(
                py,
                &[str_item.as_any().clone(), bytesio.as_any().clone()],
            )
            .unwrap();
            let any_ref = list.as_any();
            let err = PathsArg::extract(any_ref.as_borrowed()).unwrap_err();
            let err_str = err.to_string();
            assert!(
                err_str.contains("all strings or all file-like"),
                "unexpected error: {}",
                err_str
            );
            assert!(
                err.is_instance_of::<PyTypeError>(py),
                "expected TypeError, got: {}",
                err_str
            );
        });
    }

    /// A non-str, non-list, non-file-like object (e.g., an int) raises
    /// `ValueError`.
    #[test]
    fn test_paths_arg_invalid_type() {
        Python::attach(|py| {
            let py_int = 42i64.into_pyobject(py).unwrap();
            let any_ref = py_int.as_any();
            let result = PathsArg::extract(any_ref.as_borrowed());
            assert!(result.is_err());
            let err_msg = result.unwrap_err().to_string();
            assert!(
                err_msg.contains("paths must be a str or list[str]"),
                "Expected 'paths must be a str or list[str]' in error, got: {}",
                err_msg
            );
        });
    }

    // =========================================================================
    // normalize_roles tests (Task 8.2)
    // =========================================================================

    #[test]
    fn test_normalize_roles_none() {
        Python::attach(|_py| {
            let result = normalize_roles(None, 1).unwrap();
            assert!(result.is_none());
        });
    }

    #[test]
    fn test_normalize_roles_single_flat() {
        // list[str] form for a single source: ["data"]
        Python::attach(|py| {
            let list = vec!["data".to_string(), "metadata".to_string()]
                .into_pyobject(py)
                .unwrap();
            let any = list.as_any();
            let result = normalize_roles(Some(any), 1).unwrap().unwrap();
            assert_eq!(result.len(), 1);
            assert_eq!(result[0], vec!["data".to_string(), "metadata".to_string()]);
        });
    }

    #[test]
    fn test_normalize_roles_multi_nested() {
        // list[list[str]] form for multiple sources
        Python::attach(|py| {
            let inner1 = vec!["data".to_string()];
            let inner2 = vec!["overview:1".to_string()];
            let list = vec![inner1.clone(), inner2.clone()]
                .into_pyobject(py)
                .unwrap();
            let any = list.as_any();
            let result = normalize_roles(Some(any), 2).unwrap().unwrap();
            assert_eq!(result, vec![inner1, inner2]);
        });
    }

    #[test]
    fn test_normalize_roles_length_mismatch() {
        Python::attach(|py| {
            let inner1 = vec!["data".to_string()];
            let list = vec![inner1].into_pyobject(py).unwrap();
            let any = list.as_any();
            let err = normalize_roles(Some(any), 3).unwrap_err();
            assert!(
                err.to_string().contains("does not match number of sources"),
                "unexpected error: {}",
                err
            );
        });
    }

    #[test]
    fn test_normalize_roles_wrong_shape_flat_for_multi() {
        // list[str] passed when there are multiple sources — error
        Python::attach(|py| {
            let list = vec!["data".to_string()].into_pyobject(py).unwrap();
            let any = list.as_any();
            let err = normalize_roles(Some(any), 2).unwrap_err();
            assert!(
                err.to_string()
                    .contains("roles must be list[list[str]] when there are multiple sources"),
                "unexpected error: {}",
                err
            );
        });
    }

    #[test]
    fn test_normalize_roles_invalid_type() {
        Python::attach(|py| {
            let py_int = 42i64.into_pyobject(py).unwrap();
            let any = py_int.as_any();
            let err = normalize_roles(Some(any), 1).unwrap_err();
            assert!(
                err.to_string()
                    .contains("roles must be list[str] or list[list[str]]"),
                "unexpected error: {}",
                err
            );
        });
    }

    // =========================================================================

    /// Build a Python file-like object from source code that logs `seek`/`read`
    /// calls, so a test can assert range reads never pull the whole file.
    #[cfg(test)]
    fn make_logging_stream<'py>(
        py: Python<'py>,
        data: &[u8],
        seekable: bool,
        expose_size: bool,
    ) -> Bound<'py, PyAny> {
        let code = format!(
            "\
import io
class LoggingStream:
    def __init__(self, data):
        self._buf = io.BytesIO(data)
        self.reads = []
        self.total_read = 0
        self._seekable = {seekable}
        if {expose_size}:
            self.size = len(data)
    def seekable(self):
        return self._seekable
    def seek(self, offset, whence=0):
        return self._buf.seek(offset, whence)
    def tell(self):
        return self._buf.tell()
    def read(self, n=-1):
        pos = self._buf.tell()
        b = self._buf.read(n)
        self.reads.append((pos, len(b)))
        self.total_read += len(b)
        return b
",
            seekable = if seekable { "True" } else { "False" },
            expose_size = if expose_size { "True" } else { "False" },
        );
        let globals = pyo3::types::PyDict::new(py);
        py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
            .unwrap();
        let cls = globals.get_item("LoggingStream").unwrap().unwrap();
        let py_bytes = PyBytes::new(py, data);
        cls.call1((py_bytes,)).unwrap()
    }

    #[test]
    fn test_is_remote_url() {
        // Non-local schemes are remote.
        assert!(is_remote_url("s3://bucket/key.tif"));
        assert!(is_remote_url("gcs://bucket/key.tif"));
        assert!(is_remote_url("http://host/key.tif"));
        assert!(is_remote_url("https://host/key.tif"));
        // Local schemes and plain paths are not.
        assert!(!is_remote_url("file:///path/to/image.ntf"));
        assert!(!is_remote_url("local:///path/to/image.ntf"));
        assert!(!is_remote_url("/path/to/image.ntf"));
        assert!(!is_remote_url("image.ntf"));
        assert!(!is_remote_url("relative/path/image.ntf"));
        // A `://` in a filename with an implausible scheme is not a URL.
        assert!(!is_remote_url("://weird"));
    }

    #[test]
    fn test_probe_seekable_size_via_seek_end() {
        Python::attach(|py| {
            let stream = make_logging_stream(py, &[7u8; 500], true, false);
            let obj: Py<PyAny> = stream.clone().unbind();
            let size = probe_seekable_size(py, &obj);
            assert_eq!(size, Some(500));
            // Probing must restore the read position to the start.
            let pos: u64 = stream.call_method0("tell").unwrap().extract().unwrap();
            assert_eq!(pos, 0);
        });
    }

    #[test]
    fn test_probe_seekable_size_prefers_size_attr() {
        Python::attach(|py| {
            let stream = make_logging_stream(py, &[0u8; 321], true, true);
            let obj: Py<PyAny> = stream.unbind();
            assert_eq!(probe_seekable_size(py, &obj), Some(321));
        });
    }

    #[test]
    fn test_probe_non_seekable_returns_none() {
        Python::attach(|py| {
            let stream = make_logging_stream(py, &[0u8; 100], false, false);
            let obj: Py<PyAny> = stream.unbind();
            assert_eq!(probe_seekable_size(py, &obj), None);
        });
    }

    #[test]
    fn test_probe_empty_stream_returns_none() {
        Python::attach(|py| {
            let stream = make_logging_stream(py, &[], true, false);
            let obj: Py<PyAny> = stream.unbind();
            // A zero-length source falls back to the full-read path (which
            // raises the "no data" error there), so probing yields None.
            assert_eq!(probe_seekable_size(py, &obj), None);
        });
    }

    // =========================================================================
    // Sources and sinks
    // =========================================================================

    #[test]
    fn test_remote_tiff_stream_reads_without_full_download() {
        // A seekable, sized TIFF stream is read through range reads: no single
        // read covers the whole file and less than the file is read in total.
        let tiff_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/unit/tiff-256x256-1band-8bit-tiled-deflate.tif"
        );
        let file_bytes = std::fs::read(tiff_path).unwrap();
        let file_len = file_bytes.len();

        Python::attach(|py| {
            let stream = make_logging_stream(py, &file_bytes, true, false);
            let obj: Py<PyAny> = stream.clone().unbind();
            let source = source_for_stream(py, &obj).unwrap();
            assert!(format!("{source:?}").starts_with("ByteSource::Ranged"));
            // No format given: detected from the header.
            let reader = OpenOptions::new().source(source).open().unwrap();
            let keys = reader.get_asset_keys(Some(AssetType::Image), None);
            assert!(!keys.is_empty(), "expected an image asset");

            let reads: Vec<(u64, usize)> = stream.getattr("reads").unwrap().extract().unwrap();
            assert!(
                reads.iter().all(|(_, len)| *len < file_len),
                "a single read covered the whole {file_len}-byte file: {reads:?}"
            );
            let total_read: usize = stream.getattr("total_read").unwrap().extract().unwrap();
            assert!(
                total_read < file_len,
                "read {total_read} of {file_len} bytes"
            );
        });
    }

    #[test]
    fn test_non_seekable_stream_falls_back_to_full_read() {
        Python::attach(|py| {
            let stream = make_logging_stream(py, &[1u8; 200], false, false);
            let obj: Py<PyAny> = stream.unbind();
            let source = source_for_stream(py, &obj).unwrap();
            assert_eq!(format!("{source:?}"), "ByteSource::Bytes { len: 200 }");
        });
    }

    #[test]
    fn test_source_for_local_path_is_a_path_source() {
        Python::attach(|py| {
            let source = source_for_path(py, "file:///tmp/x.ntf", None).unwrap();
            assert_eq!(format!("{source:?}"), "ByteSource::Path(\"/tmp/x.ntf\")");
        });
    }

    #[test]
    fn test_source_for_remote_url_is_named_and_ranged() {
        Python::attach(|py| {
            crate::test_support::import_fsspec(py);
            let fs = py
                .import("fsspec")
                .unwrap()
                .call_method1("filesystem", ("memory",))
                .unwrap();
            let data = std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../data/unit/nitf21-8x8-1band-8bit-nc.ntf"
            ))
            .unwrap();
            fs.call_method1("pipe", ("/src-reader/img.ntf.r1", PyBytes::new(py, &data)))
                .unwrap();
            let source = source_for_path(py, "memory://src-reader/img.ntf.r1", None).unwrap();
            assert_eq!(
                source.name().as_deref(),
                Some("memory://src-reader/img.ntf.r1")
            );
            assert!(format!("{source:?}").starts_with("ByteSource::Ranged"));
        });
    }

    /// A local path is a local-file sink, which commits as `SinkOutput::Path`.
    #[test]
    fn test_sink_for_local_path() {
        Python::attach(|py| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("src-writer.png");
            let sink = sink_for_path(py, path.to_str().unwrap(), None).unwrap();
            assert_eq!(
                write_png(sink),
                vec![osml_imagery_io::SinkOutput::Path(path)]
            );
        });
    }

    /// A `memory://` URL is a library-owned fsspec sink: finishing it closes
    /// the handle, and the object is present.
    #[test]
    fn test_sink_for_remote_url() {
        Python::attach(|py| {
            crate::test_support::import_fsspec(py);
            let sink = sink_for_path(py, "memory://src-writer/out.png", None).unwrap();
            assert_eq!(sink.name().as_deref(), Some("memory://src-writer/out.png"));
            assert_eq!(write_png(sink), vec![osml_imagery_io::SinkOutput::Writer]);
            let fs = py
                .import("fsspec")
                .unwrap()
                .call_method1("filesystem", ("memory",))
                .unwrap();
            let exists: bool = fs
                .call_method1("exists", ("/src-writer/out.png",))
                .unwrap()
                .extract()
                .unwrap();
            assert!(exists);
        });
    }

    /// An explicit `filesystem=` opens a library-owned sink even for a
    /// scheme-less key.
    #[test]
    fn test_sink_for_explicit_filesystem() {
        Python::attach(|py| {
            crate::test_support::import_fsspec(py);
            let fs = py
                .import("fsspec")
                .unwrap()
                .call_method1("filesystem", ("memory",))
                .unwrap();
            let sink = sink_for_path(py, "src-writer-fs.png", Some(&fs)).unwrap();
            assert_eq!(format!("{sink:?}"), "ByteSink::Writer(..)");
            assert_eq!(write_png(sink), vec![osml_imagery_io::SinkOutput::Writer]);
        });
    }

    /// Reading a stream needs no `format=`; writing one does.
    #[test]
    fn test_io_open_stream_detects_format_on_read_only() {
        Python::attach(|py| {
            let data = std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../data/unit/nitf21-8x8-1band-8bit-nc.ntf"
            ))
            .unwrap();
            let bytes_io = py.import("io").unwrap().getattr("BytesIO").unwrap();
            let stream = bytes_io.call1((PyBytes::new(py, &data),)).unwrap();
            let reader = IO::open(py, PathsArg::Stream(stream.unbind()), "r", None, None, None);
            assert!(reader.is_ok(), "{:?}", reader.err());

            let out = bytes_io.call0().unwrap();
            let err =
                IO::open(py, PathsArg::Stream(out.unbind()), "w", None, None, None).unwrap_err();
            assert!(err.to_string().contains("format is required"), "{err}");
        });
    }
}
