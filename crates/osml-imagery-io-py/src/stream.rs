//! Python stream adapters: `PyReadStream` (a [`RangeReader`]) and
//! `PyWriteStream` (a [`StreamWriter`]).
//!
//! `PyWriteStream` wraps a Python writable file-like object (one implementing
//! `.write()` and `.flush()`) and implements `std::io::Write` plus the
//! [`StreamWriter`] commit/abort hooks. It is the bridge between Rust's I/O
//! traits and Python's file-like protocol, allowing format writers to target
//! Python streams (e.g., `io.BytesIO`, fsspec handles) without knowing about
//! Python.
//!
//! Each `write()` and `flush()` call acquires the GIL and dispatches to the
//! corresponding Python method. The sink layer (`ByteSink::writer`) wraps every
//! `StreamWriter` in a `BufWriter`, batching small writes to reduce GIL
//! crossings.
//!
//! This struct is NOT exposed as a `#[pyclass]` — it is a crate-internal
//! implementation detail used only by the IO dispatch layer in
//! `crate::bindings::io`.

use std::ops::Range;

use bytes::Bytes;
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedBytes;
use pyo3::types::PyBytes;

use crate::error::Error;
use crate::remote::RangeReader;
use crate::sink::StreamWriter;

/// A transport error from the Python stream, built with [`Error::transport`].
fn transport(msg: String) -> Error {
    Error::transport(msg)
}

/// Take ownership of a Python `bytes` object as [`Bytes`] without copying: the
/// `Bytes` keeps the Python object alive and views its buffer.
fn bytes_from_py(b: Bound<'_, PyBytes>) -> Bytes {
    Bytes::from_owner(PyBackedBytes::from(b))
}

/// Adapts a Python **seekable** file-like object to the [`RangeReader`] seam so
/// a [`crate::remote::RangeFetcher`] (and, above it, a `Remote`
/// [`OwnedBuffer`](crate::owned_buffer::OwnedBuffer)) can pull arbitrary byte
/// ranges on demand instead of downloading the whole file.
///
/// Each [`get_bytes`](RangeReader::get_bytes) acquires the GIL, seeks the Python
/// stream to the absolute offset, and reads exactly the range. The total size
/// is probed once by the IO dispatch layer and passed to the constructor, then
/// cached here, so [`len`](RangeReader::len) never crosses the GIL. Returned
/// Python `bytes` objects are wrapped as [`Bytes`] without copying.
///
/// The IO dispatch layer is responsible for verifying the wrapped object is
/// seekable and has a known size before constructing this adapter (see
/// `probe_seekable_size` in `crate::bindings::io`); this struct assumes both.
///
/// When the wrapped object is an fsspec file handle, the IO dispatch layer also
/// recovers its `(filesystem, path)` back-references (via [`probe_fsspec_refs`])
/// and passes them to the constructor. With those present,
/// [`get_byte_ranges`](RangeReader::get_byte_ranges) fans the requested ranges out in one
/// concurrent `cat_ranges` call on the filesystem — the stateless, cursor-free
/// path that is parallelized across threads. Without them (an
/// `io.BytesIO` or plain-file handle), `get_byte_ranges` falls back to the serial
/// `get_bytes` loop.
pub(crate) struct PyReadStream {
    /// Reference to the wrapped Python readable+seekable object.
    py_obj: Py<PyAny>,
    /// Total size in bytes, probed once at construction.
    total_size: u64,
    /// `Some((fs, path))` for fsspec handles (enables concurrent `cat_ranges`);
    /// `None` for `io.BytesIO` / plain files (serial `get_bytes` fallback).
    fsspec: Option<(Py<PyAny>, String)>,
    /// Debug-only re-entry guard for the stateful `seek`+`read` cursor path.
    ///
    /// Enforces the **containment invariant**: [`get_bytes`](RangeReader::get_bytes)
    /// mutates the wrapped handle's single cursor (`seek` then `read`), so it is
    /// unsafe to enter concurrently. Concurrent fetches are supposed to flow
    /// through the cursor-free [`get_byte_ranges`](RangeReader::get_byte_ranges)→`cat_ranges`
    /// path instead; this flag makes a violation fail loudly in debug/test builds
    /// rather than silently corrupt the cursor. Compiled out of release builds.
    #[cfg(debug_assertions)]
    in_cursor_read: std::sync::atomic::AtomicBool,
}

/// RAII guard that clears [`PyReadStream::in_cursor_read`] when a `get_bytes`
/// returns, so an early `?` exit does not leave the flag stuck.
#[cfg(debug_assertions)]
struct CursorGuard<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg(debug_assertions)]
impl Drop for CursorGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl PyReadStream {
    /// Create a reader over `py_obj`, which the caller has already verified is
    /// seekable, readable, and `total_size` bytes long.
    ///
    /// `fsspec` carries the recovered `(filesystem, path)` back-references when
    /// `py_obj` is an fsspec handle (see [`probe_fsspec_refs`]), or `None` for a
    /// non-fsspec handle. It selects the [`get_byte_ranges`](RangeReader::get_byte_ranges)
    /// strategy: concurrent `cat_ranges` when present, serial otherwise.
    pub(crate) fn new(
        py_obj: Py<PyAny>,
        total_size: u64,
        fsspec: Option<(Py<PyAny>, String)>,
    ) -> Self {
        Self {
            py_obj,
            total_size,
            fsspec,
            #[cfg(debug_assertions)]
            in_cursor_read: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// Recovers an fsspec handle's `(filesystem, path)` back-references so range
/// reads can be routed through the filesystem's concurrent `cat_ranges` instead
/// of the handle's stateful `seek`+`read` cursor.
///
/// fsspec file handles expose `.fs` (the owning filesystem) and `.path` (the
/// object key); see the remote range-read design. Returns `None` for any handle
/// missing either attribute (e.g. `io.BytesIO`, a plain file object) or whose
/// `.fs` is `None`, signalling the caller to keep the serial fallback.
pub(crate) fn probe_fsspec_refs(
    py: Python<'_>,
    stream_obj: &Py<PyAny>,
) -> Option<(Py<PyAny>, String)> {
    let bound = stream_obj.bind(py);
    let fs = bound.getattr("fs").ok()?;
    if fs.is_none() {
        return None;
    }
    let path: String = bound.getattr("path").ok()?.extract().ok()?;
    Some((fs.unbind(), path))
}

impl RangeReader for PyReadStream {
    fn len(&self) -> u64 {
        self.total_size
    }

    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
        let offset = range.start;
        let len = range.end.saturating_sub(range.start) as usize;
        if len == 0 {
            return Ok(Bytes::new());
        }
        // Containment invariant: the seek+read cursor path must never be entered
        // by more than one thread at a time. Concurrent fetches are routed through
        // get_byte_ranges→cat_ranges (cursor-free); a debug re-entry assertion
        // catches any regression that lets two threads race this cursor.
        #[cfg(debug_assertions)]
        let _guard = {
            use std::sync::atomic::Ordering;
            let already_in = self.in_cursor_read.swap(true, Ordering::SeqCst);
            debug_assert!(
                !already_in,
                "PyReadStream::get_bytes (seek+read cursor) entered concurrently; \
                 concurrent reads must flow through get_byte_ranges/cat_ranges"
            );
            // Reset the flag when this read returns, even on early exit.
            CursorGuard(&self.in_cursor_read)
        };
        Python::attach(|py| {
            let bound = self.py_obj.bind(py);
            // Seek to the absolute offset (whence=0, SEEK_SET is the default).
            bound
                .call_method1("seek", (offset,))
                .map_err(|e| transport(format!("stream seek to {} failed: {}", offset, e)))?;
            let result = bound.call_method1("read", (len,)).map_err(|e| {
                transport(format!(
                    "stream read of {} bytes at {} failed: {}",
                    len, offset, e
                ))
            })?;
            let py_bytes = result
                .cast_into::<PyBytes>()
                .map_err(|_| transport(".read() must return bytes for range reads".to_string()))?;
            // A range source must return exactly `len` bytes; a short read means
            // the range could not be satisfied.
            let got = py_bytes.as_bytes().len();
            if got != len {
                return Err(transport(format!(
                    "short read: requested {} bytes at offset {}, got {}",
                    len, offset, got
                )));
            }
            Ok(bytes_from_py(py_bytes))
        })
    }

    /// Fetch multiple ranges in one shot.
    ///
    /// For an fsspec handle (`self.fsspec` is `Some`) this issues a single
    /// `fs.cat_ranges(paths, starts, ends)` call, which fans one concurrent GET
    /// out per range on fsspec's background event loop and blocks the caller on a
    /// `threading.Event` (releasing the GIL while blocked). For a non-fsspec
    /// handle it falls back to the serial `get_bytes` loop.
    ///
    /// `cat_ranges` returns `list[bytes]` in input order; each element must be
    /// exactly its requested length. Its `on_error` stays at the default
    /// `"raise"`, so any failed range surfaces as a Python exception —
    /// all-or-nothing, matching [`get_bytes`](RangeReader::get_bytes).
    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
        let Some((fs, path)) = &self.fsspec else {
            // Non-fsspec handle: serial fallback.
            return ranges.iter().map(|r| self.get_bytes(r.clone())).collect();
        };
        if ranges.is_empty() {
            return Ok(Vec::new());
        }
        Python::attach(|py| {
            let starts: Vec<u64> = ranges.iter().map(|r| r.start).collect();
            let ends: Vec<u64> = ranges.iter().map(|r| r.end).collect();
            let paths = vec![path.as_str(); ranges.len()];

            // Blocks on fsspec's background event loop; concurrent GETs; the GIL
            // is released while blocked. on_error defaults to "raise", so any
            // failed range surfaces here as a Python exception.
            let result = fs
                .bind(py)
                .call_method1("cat_ranges", (paths, starts, ends))
                .map_err(|e| transport(format!("cat_ranges failed: {}", e)))?;

            // result is list[bytes] in input order. Validate per-range length so a
            // short range is a hard error, matching get_bytes's contract.
            let items = result
                .try_iter()
                .map_err(|e| transport(format!("cat_ranges did not return an iterable: {}", e)))?;
            let mut out: Vec<Bytes> = Vec::with_capacity(ranges.len());
            for (i, item) in items.enumerate() {
                let item =
                    item.map_err(|e| transport(format!("cat_ranges iteration failed: {}", e)))?;
                let py_bytes = item.cast_into::<PyBytes>().map_err(|_| {
                    transport("cat_ranges must return bytes for each range".to_string())
                })?;
                let range = ranges
                    .get(i)
                    .ok_or_else(|| transport("cat_ranges returned too many ranges".to_string()))?;
                let expected = (range.end - range.start) as usize;
                let got = py_bytes.as_bytes().len();
                if got != expected {
                    return Err(transport(format!(
                        "short range: requested {} bytes at offset {}, got {}",
                        expected, range.start, got
                    )));
                }
                out.push(bytes_from_py(py_bytes));
            }
            if out.len() != ranges.len() {
                return Err(transport(format!(
                    "cat_ranges returned {} ranges, expected {}",
                    out.len(),
                    ranges.len()
                )));
            }
            Ok(out)
        })
    }
}

// SAFETY: `Py<PyAny>` is `Send` (PyO3 guarantees this — access is gated by the
// GIL, which every method re-acquires via `Python::attach`). The `fsspec`
// back-references are `Option<(Py<PyAny>, String)>` — both components `Send` for
// the same reason — and the debug re-entry guard is an `AtomicBool`, so
// `PyReadStream` has no non-`Send` fields and is safe to move between threads.
// (`PyReadStream` is also `Sync`: `Py<T>` is `Sync` and `AtomicBool` is `Sync`,
// which the `&self` `RangeReader` methods rely on so N threads can fetch through
// one reader. This explicit `Send` impl is retained to document the GIL contract;
// it matches the auto-derived bound.) Same contract `PyWriteStream` relies on.
unsafe impl Send for PyReadStream {}

/// Wraps a Python writable file-like object and implements `std::io::Write`.
///
/// Each `write()` call acquires the GIL and invokes `.write(bytes)` on the
/// wrapped Python object; `flush()` does the same for `.flush()`. Python
/// exceptions raised during either call are converted to `std::io::Error`
/// (via `std::io::Error::other`) so they can flow through the standard Rust
/// `Write` trait without panicking.
///
/// Constructors (the IO dispatch layer) are responsible for verifying that
/// the wrapped object has `.write()` and `.flush()` methods before
/// constructing this adapter — this struct does not validate at construction
/// time.
pub(crate) struct PyWriteStream {
    /// Reference to the wrapped Python writable object.
    py_obj: Py<PyAny>,
    /// Whether the library opened this handle (a remote destination) and so
    /// ends it: [`StreamWriter::finish`] closes it (committing an object-store
    /// upload) and [`StreamWriter::abort`] discards it. A caller-supplied stream
    /// is not owned; the caller closes it, and both hooks leave it alone.
    owned: bool,
}

impl PyWriteStream {
    /// Create a new `PyWriteStream` wrapping a caller-owned Python object.
    ///
    /// The caller must verify that `py_obj` has `.write()` and `.flush()`
    /// methods before constructing this adapter.
    pub(crate) fn new(py_obj: Py<PyAny>) -> Self {
        Self {
            py_obj,
            owned: false,
        }
    }

    /// Create a new `PyWriteStream` over a handle the library opened, which it
    /// therefore commits (`close()`) on finish and discards on abort.
    pub(crate) fn new_owning(py_obj: Py<PyAny>) -> Self {
        Self {
            py_obj,
            owned: true,
        }
    }
}

/// Ends the handle per the sink contract. Object-store uploads commit on the
/// handle's `.close()`, not `.flush()`, so the commit step is `close()`.
///
/// Abort never closes an owned handle, because closing commits. It calls the
/// handle's `discard()` when present (fsspec: s3fs aborts the multipart upload,
/// a non-autocommit local file removes its temporary), then marks an fsspec
/// `AbstractBufferedFile` closed so its `__del__` does not `close()` — and so
/// commit — the partial object at garbage collection. Handles that commit at
/// open or write in place (fsspec `memory://`, autocommitting local files) keep
/// whatever bytes already reached them, as a local path does.
impl StreamWriter for PyWriteStream {
    fn finish(self: Box<Self>) -> std::io::Result<()> {
        if !self.owned {
            return Ok(());
        }
        Python::attach(|py| {
            self.py_obj
                .call_method0(py, "close")
                .map(drop)
                .map_err(|e| std::io::Error::other(format!("Python close error: {}", e)))
        })
    }

    fn abort(self: Box<Self>) {
        if !self.owned {
            return;
        }
        Python::attach(|py| {
            let handle = self.py_obj.bind(py);
            if handle.hasattr("discard").unwrap_or(false) {
                // Abort is infallible: a failed discard leaves nothing to undo.
                let _ = handle.call_method0("discard");
            }
            // Look the class up in `sys.modules` rather than importing: a handle
            // can only be an `AbstractBufferedFile` if fsspec is already loaded,
            // and abort (which runs from `Drop`) should not trigger an import.
            let is_buffered_file = py
                .import("sys")
                .and_then(|sys| sys.getattr("modules"))
                .and_then(|m| m.get_item("fsspec.spec"))
                .and_then(|m| m.getattr("AbstractBufferedFile"))
                .and_then(|cls| handle.is_instance(&cls))
                .unwrap_or(false);
            if is_buffered_file {
                let _ = handle.setattr("closed", true);
            }
        });
    }
}

impl std::io::Write for PyWriteStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Python::attach(|py| {
            let py_bytes = PyBytes::new(py, buf);
            let result = self
                .py_obj
                .call_method1(py, "write", (py_bytes,))
                .map_err(|e| std::io::Error::other(format!("Python write error: {}", e)))?;
            // Python's write() returns the number of bytes written as an int.
            result.extract::<usize>(py).map_err(|e| {
                std::io::Error::other(format!(
                    "Python write() returned non-integer or negative value: {}",
                    e
                ))
            })
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Python::attach(|py| {
            self.py_obj
                .call_method0(py, "flush")
                .map_err(|e| std::io::Error::other(format!("Python flush error: {}", e)))?;
            Ok(())
        })
    }
}

// SAFETY: `Py<PyAny>` is `Send` (PyO3 guarantees this — the reference is
// opaque and access is gated by the GIL). `PyWriteStream` has no other
// fields, so it is also safe to move between threads.
unsafe impl Send for PyWriteStream {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Drive `get_byte_ranges` through a real fsspec `LocalFileSystem` handle: probe
    /// its `.fs`/`.path`, then fan several ranges out via `cat_ranges` and assert
    /// each range is byte-correct and exactly its requested length.
    #[test]
    fn pyreadstream_get_byte_ranges_over_fsspec_localfilesystem() {
        Python::attach(|py| {
            crate::bindings::test_support::import_fsspec(py);
            // Write a known 256-byte payload to a temp file, then open it through
            // fsspec's LocalFileSystem so the handle carries `.fs`/`.path`.
            let code = "\
import fsspec, tempfile, os
data = bytes(range(256))
d = tempfile.mkdtemp()
p = os.path.join(d, 'payload.bin')
with open(p, 'wb') as f:
    f.write(data)
fs = fsspec.filesystem('file')
handle = fs.open(p, 'rb')
";
            let globals = pyo3::types::PyDict::new(py);
            py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
                .unwrap();
            let handle: Py<PyAny> = globals.get_item("handle").unwrap().unwrap().unbind();

            let fsspec = probe_fsspec_refs(py, &handle);
            assert!(
                fsspec.is_some(),
                "LocalFileSystem handle should expose .fs/.path"
            );

            let stream = PyReadStream::new(handle, 256, fsspec);
            let ranges = [100u64..110, 0..4, 250..256];
            let result = stream.get_byte_ranges(&ranges).unwrap();

            assert_eq!(result.len(), 3);
            let expected: Vec<u8> = (0..=255).collect();
            assert_eq!(result[0], &expected[100..110]);
            assert_eq!(result[1], &expected[0..4]);
            assert_eq!(result[2], &expected[250..256]);

            // Empty input short-circuits to an empty result without touching the fs.
            assert!(stream.get_byte_ranges(&[]).unwrap().is_empty());
        });
    }

    /// A non-fsspec handle (`io.BytesIO`) has no `.fs`/`.path`, so
    /// `get_byte_ranges` falls back to the serial `get_bytes` loop and still
    /// returns correct bytes.
    #[test]
    fn pyreadstream_get_byte_ranges_serial_fallback_for_bytesio() {
        Python::attach(|py| {
            crate::bindings::test_support::import_fsspec(py);
            let io_module = py.import("io").unwrap();
            let payload: Vec<u8> = (0..=255).collect();
            let py_bytes = PyBytes::new(py, &payload);
            let bytesio = io_module.call_method1("BytesIO", (py_bytes,)).unwrap();
            let handle: Py<PyAny> = bytesio.unbind();

            // BytesIO exposes no fsspec back-references.
            let fsspec = probe_fsspec_refs(py, &handle);
            assert!(fsspec.is_none());

            let stream = PyReadStream::new(handle, 256, fsspec);
            let ranges = [100u64..110, 0..4, 250..256];
            let result = stream.get_byte_ranges(&ranges).unwrap();

            assert_eq!(result.len(), 3);
            assert_eq!(result[0], &payload[100..110]);
            assert_eq!(result[1], &payload[0..4]);
            assert_eq!(result[2], &payload[250..256]);
        });
    }

    /// A short range from the fsspec path is a hard transport error, not a
    /// silent short read — matching `get_bytes`'s all-or-nothing contract. A range
    /// running past EOF makes `cat_ranges` return fewer than `len` bytes.
    #[test]
    fn pyreadstream_get_byte_ranges_short_range_errors() {
        Python::attach(|py| {
            crate::bindings::test_support::import_fsspec(py);
            let code = "\
import fsspec, tempfile, os
d = tempfile.mkdtemp()
p = os.path.join(d, 'small.bin')
with open(p, 'wb') as f:
    f.write(bytes(range(16)))
fs = fsspec.filesystem('file')
handle = fs.open(p, 'rb')
";
            let globals = pyo3::types::PyDict::new(py);
            py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
                .unwrap();
            let handle: Py<PyAny> = globals.get_item("handle").unwrap().unwrap().unbind();

            let fsspec = probe_fsspec_refs(py, &handle);
            let stream = PyReadStream::new(handle, 16, fsspec);
            // Request 10 bytes starting at 12 — only 4 are available.
            let err = stream
                .get_byte_ranges(std::slice::from_ref(&(12..22)))
                .unwrap_err();
            assert_eq!(err.kind(), crate::ErrorKind::Transport, "{err:?}");
            assert!(err.to_string().contains("short range"), "{err}");
        });
    }

    /// Compile-time check: `PyWriteStream` implements `std::io::Write`.
    #[test]
    fn pywritestream_implements_write() {
        fn assert_write<T: Write>() {}
        assert_write::<PyWriteStream>();
    }

    /// Compile-time check: `PyWriteStream` is `Send`, so it can be stored in
    /// `Box<dyn Write + Send>` and moved across threads.
    #[test]
    fn pywritestream_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PyWriteStream>();
    }

    /// End-to-end smoke test: writing bytes to a `PyWriteStream` wrapping an
    /// `io.BytesIO` buffer produces the expected bytes on the Python side,
    /// and `flush()` succeeds without error.
    #[test]
    fn pywritestream_writes_and_flushes_to_bytesio() {
        Python::attach(|py| {
            let io_module = py.import("io").unwrap();
            let bytesio = io_module.call_method0("BytesIO").unwrap();
            let py_obj: Py<PyAny> = bytesio.clone().unbind();

            let mut stream = PyWriteStream::new(py_obj);
            let payload = b"hello, stream";
            let n = stream.write(payload).unwrap();
            assert_eq!(n, payload.len());
            stream.flush().unwrap();

            // Verify the BytesIO actually received the bytes.
            let written: Vec<u8> = bytesio.call_method0("getvalue").unwrap().extract().unwrap();
            assert_eq!(written, payload);
        });
    }

    /// A Python object that raises on `.write()` should produce an
    /// `std::io::Error` rather than panicking.
    #[test]
    fn pywritestream_write_error_converts_to_io_error() {
        Python::attach(|py| {
            let code = "\
class RaisingWriter:
    def write(self, data):
        raise RuntimeError('boom on write')
    def flush(self):
        pass
";
            let globals = pyo3::types::PyDict::new(py);
            py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
                .unwrap();
            let cls = globals.get_item("RaisingWriter").unwrap().unwrap();
            let instance = cls.call0().unwrap();
            let py_obj: Py<PyAny> = instance.unbind();

            let mut stream = PyWriteStream::new(py_obj);
            let err = stream.write(b"data").unwrap_err();
            assert!(
                err.to_string().contains("Python write error"),
                "unexpected error message: {}",
                err
            );
        });
    }

    /// A Python object that raises on `.flush()` should produce an
    /// `std::io::Error` rather than panicking.
    #[test]
    fn pywritestream_flush_error_converts_to_io_error() {
        Python::attach(|py| {
            let code = "\
class RaisingFlusher:
    def write(self, data):
        return len(data)
    def flush(self):
        raise RuntimeError('boom on flush')
";
            let globals = pyo3::types::PyDict::new(py);
            py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
                .unwrap();
            let cls = globals.get_item("RaisingFlusher").unwrap().unwrap();
            let instance = cls.call0().unwrap();
            let py_obj: Py<PyAny> = instance.unbind();

            let mut stream = PyWriteStream::new(py_obj);
            let err = stream.flush().unwrap_err();
            assert!(
                err.to_string().contains("Python flush error"),
                "unexpected error message: {}",
                err
            );
        });
    }
}
