//! Python bindings for DatasetWriter.
//!
//! This module provides the PyDatasetWriter wrapper that exposes the
//! DatasetWriter trait to Python with context manager support.

use std::sync::Arc;

use pyo3::prelude::*;

use crate::bindings::callback_provider::{
    is_duck_typed_image_provider, PyCallbackImageAssetProvider,
};
use crate::bindings::{
    PyAssetProvider, PyBufferedDataAssetProvider, PyBufferedImageAssetProvider,
    PyBufferedTextAssetProvider, PyDataAssetProvider, PyGraphicsAssetProvider,
    PyImageAssetProvider, PyMetadataProvider, PyTextAssetProvider,
};
use crate::error::CodecError;
#[cfg(test)]
use crate::sink::SinkCommit;
use crate::traits::AssetProvider;
#[cfg(test)]
use crate::traits::DatasetWriterImpl;
use crate::writer::DatasetWriter;

/// Provides write access to geospatial datasets.
///
/// A :class:`DatasetWriter` creates a new geospatial dataset (NITF, GeoTIFF,
/// etc.) and populates it with assets and metadata. Use :meth:`IO.open` with
/// mode ``"w"`` and a format name to obtain an instance. The writer handles
/// format-specific encoding details so you can focus on the content. It
/// supports the Python context manager protocol, so resources are flushed and
/// released automatically when the ``with`` block exits.
///
/// Example:
///
/// ```python
/// from aws.osml.io import IO, BufferedMetadataProvider
///
/// metadata = BufferedMetadataProvider()
/// metadata.set("IC", "NC")
///
/// with IO.open(["output.ntf"], "w", "nitf") as writer:
///     writer.metadata = metadata
///     writer.add_asset(
///         "image:0", image_provider,
///         "Primary Image", "RGB scene", ["data"],
///     )
/// ```
#[pyclass(name = "DatasetWriter")]
pub struct PyDatasetWriter {
    /// The format writer bound to its sinks ([`DatasetWriter`]), which commits
    /// every sink on a successful close and aborts them on failure or drop.
    /// `None` once closed: Python's `close()` does not consume, so the
    /// consuming [`DatasetWriter::close`] runs on the value taken out.
    inner: Option<DatasetWriter>,
}

impl PyDatasetWriter {
    /// Creates a PyDatasetWriter over a format writer and the commit halves of
    /// the sinks it writes to, in open order.
    ///
    /// For a library-opened remote destination the sink owns the fsspec handle:
    /// `close()` closes it (committing the upload) after the format writer
    /// finalizes, and a failed write — or dropping the writer unclosed —
    /// discards it instead. A caller-supplied stream's sink leaves the stream
    /// open either way; a local path's sink is a file. Production code builds
    /// the [`DatasetWriter`] through `crate::CreateOptions` and uses
    /// [`new`](Self::new).
    #[cfg(test)]
    pub(crate) fn with_sinks(inner: Box<dyn DatasetWriterImpl>, sinks: Vec<SinkCommit>) -> Self {
        Self::new(DatasetWriter::with_sinks(inner, sinks))
    }

    /// Creates a PyDatasetWriter over `inner`.
    pub(crate) fn new(inner: DatasetWriter) -> Self {
        Self { inner: Some(inner) }
    }

    /// Returns a mutable reference to the inner DatasetWriter, if available.
    fn get_inner_mut(&mut self) -> PyResult<&mut DatasetWriter> {
        self.inner.as_mut().ok_or_else(|| {
            CodecError::Io(std::io::Error::other("DatasetWriter has been closed")).into()
        })
    }
}

#[pymethods]
impl PyDatasetWriter {
    /// Add an asset to the dataset.
    ///
    /// Each asset is identified by a unique key and backed by an
    /// :class:`AssetProvider` (or any subtype such as
    /// :class:`BufferedImageAssetProvider`).
    ///
    /// :param key: Unique string identifier for the asset.
    /// :type key: str
    /// :param provider: The asset data to add.
    /// :type provider: AssetProvider | ImageAssetProvider | BufferedImageAssetProvider
    /// :param title: Human-readable title for the asset.
    /// :type title: str
    /// :param description: Detailed description of the asset.
    /// :type description: str
    /// :param roles: Semantic roles (e.g., ``"data"``, ``"thumbnail"``).
    /// :type roles: list[str]
    /// :raises ValueError: If an asset with the given key already exists.
    /// :raises TypeError: If *provider* is not a valid asset provider type.
    ///
    /// Example:
    ///
    /// ```python
    /// writer.add_asset(
    ///     "image:0", image_provider,
    ///     "Primary Image", "RGB scene", ["data"],
    /// )
    /// ```
    #[pyo3(signature = (key, provider, title, description, roles))]
    fn add_asset(
        &mut self,
        _py: Python<'_>,
        key: &str,
        provider: &Bound<'_, PyAny>,
        title: &str,
        description: &str,
        roles: Vec<String>,
    ) -> PyResult<()> {
        let inner = self.get_inner_mut()?;

        // Extract the AssetProvider enum from whichever Python type was passed
        let enum_provider = if let Ok(img) = provider.extract::<PyRef<PyImageAssetProvider>>() {
            AssetProvider::Image(img.inner().clone())
        } else if let Ok(buf) = provider.extract::<PyRef<PyBufferedImageAssetProvider>>() {
            AssetProvider::Image(buf.inner().clone())
        } else if let Ok(txt) = provider.extract::<PyRef<PyTextAssetProvider>>() {
            AssetProvider::Text(txt.inner().clone())
        } else if let Ok(buf_txt) = provider.extract::<PyRef<PyBufferedTextAssetProvider>>() {
            AssetProvider::Text(buf_txt.as_text_provider())
        } else if let Ok(data) = provider.extract::<PyRef<PyDataAssetProvider>>() {
            AssetProvider::Data(data.inner().clone())
        } else if let Ok(buf_data) = provider.extract::<PyRef<PyBufferedDataAssetProvider>>() {
            AssetProvider::Data(buf_data.as_data_provider())
        } else if let Ok(gfx) = provider.extract::<PyRef<PyGraphicsAssetProvider>>() {
            AssetProvider::Graphics(gfx.inner().clone())
        } else if let Ok(asset) = provider.extract::<PyRef<PyAssetProvider>>() {
            // PyAssetProvider wraps an AssetProvider enum internally
            asset.inner().clone()
        } else if is_duck_typed_image_provider(provider) {
            // Duck-typing fallback for Python-defined image providers
            let adapter = PyCallbackImageAssetProvider::new(_py, provider)?;
            AssetProvider::Image(Arc::new(adapter))
        } else {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "provider must be an AssetProvider, ImageAssetProvider, \
                 BufferedImageAssetProvider, TextAssetProvider, \
                 BufferedTextAssetProvider, DataAssetProvider, \
                 BufferedDataAssetProvider, GraphicsAssetProvider, \
                 or a duck-typed image provider with required methods \
                 (get_block, num_rows, etc.)",
            ));
        };

        inner.add_asset(key, enum_provider, title, description, roles)?;
        Ok(())
    }

    /// Set the dataset-level metadata.
    ///
    /// Assign a :class:`MetadataProvider` (or :class:`BufferedMetadataProvider`)
    /// containing file-level fields for the output file. For NITF, this populates
    /// the file header (security markings, originator, etc.). For TIFF, this has
    /// no effect — IFD tags and encoding hints are sourced from each asset
    /// provider's metadata instead.
    ///
    /// :raises IOError: If the metadata cannot be applied to the dataset.
    #[setter]
    fn metadata(&mut self, metadata: &PyMetadataProvider) -> PyResult<()> {
        let inner = self.get_inner_mut()?;
        let metadata_provider = Arc::clone(metadata.inner());
        inner.set_metadata(metadata_provider)?;
        Ok(())
    }

    /// Flush pending data and release all resources.
    ///
    /// After calling this method the writer should not be used. When using
    /// the context manager (``with`` statement), ``close`` is called
    /// automatically on exit.
    ///
    /// For a library-opened remote destination this also closes the Python file
    /// handle(s) the library opened, committing the object-store upload(s). The
    /// format writer is finalized **first**, then each handle is closed (one for
    /// a single-path write, one per remote key for a multi-path R-set pyramid).
    /// Every handle is attempted even if an earlier one fails to close; the first
    /// error wins. A commit failure is a real write failure and raises here.
    ///
    /// If finalizing fails (an encode error, a failed write), no handle is
    /// closed: each is discarded instead, so a failed remote write does not
    /// commit a partial object. A writer garbage-collected without ``close``
    /// discards its handles the same way. Caller-supplied streams are never
    /// closed or discarded; the caller owns them.
    ///
    /// Idempotent: a second ``close`` is a no-op.
    ///
    /// :raises IOError: If flushing data to storage, or committing it, fails.
    fn close(&mut self) -> PyResult<()> {
        if let Some(inner) = self.inner.take() {
            inner.close()?;
        }
        Ok(())
    }

    /// Context manager entry point.
    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// Enable or disable strict encoding validation for metadata fields.
    ///
    /// When *strict* is ``True``, numeric TRE fields are validated against
    /// their exact declared encoding (e.g. BCS-NPI rejects ``+``, ``-``,
    /// ``.``). When ``False`` (the default), numeric fields accept any
    /// printable ASCII, tolerating real-world deviations from the spec.
    ///
    /// :param strict: Whether to enforce strict encoding validation.
    /// :type strict: bool
    ///
    /// Example:
    ///
    /// ```python
    /// with IO.open("output.ntf", "w", "nitf") as writer:
    ///     writer.strict_encoding = True  # enforce spec-exact validation
    /// ```
    #[setter]
    fn strict_encoding(&mut self, strict: bool) -> PyResult<()> {
        let inner = self.get_inner_mut()?;
        inner.set_strict_encoding(strict);
        Ok(())
    }

    /// Context manager exit point.
    ///
    /// Automatically closes the writer when exiting the context.
    #[pyo3(signature = (_exc_type=None, _exc_val=None, _exc_tb=None))]
    fn __exit__(
        &mut self,
        _exc_type: Option<Py<PyAny>>,
        _exc_val: Option<Py<PyAny>>,
        _exc_tb: Option<Py<PyAny>>,
    ) -> PyResult<bool> {
        self.close()?;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::Role;
    use std::io::Write;

    use crate::bindings::stream::PyWriteStream;
    use crate::sink::{open_sink, ByteSink};

    /// A minimal [`DatasetWriter`] stub that mimics the real format writers'
    /// finalize behavior: on [`close`](DatasetWriter::close) it performs one
    /// `write_all` + `flush` through the held sink output — or, when
    /// `fail_close` is set, fails before writing, as an encode error does.
    struct StubWriter {
        output: std::sync::Mutex<Option<Box<dyn Write + Send>>>,
        fail_close: bool,
    }

    impl DatasetWriterImpl for StubWriter {
        fn add_asset(
            &mut self,
            _key: &str,
            _provider: AssetProvider,
            _title: &str,
            _description: &str,
            _roles: &[Role],
        ) -> Result<(), CodecError> {
            Ok(())
        }

        fn set_metadata(
            &mut self,
            _metadata: Arc<dyn crate::traits::MetadataProvider>,
        ) -> Result<(), CodecError> {
            Ok(())
        }

        fn close(&mut self) -> Result<(), CodecError> {
            if self.fail_close {
                return Err(CodecError::Encode("injected encode failure".into()));
            }
            if let Some(mut output) = self.output.lock().unwrap().take() {
                output.write_all(b"payload").map_err(CodecError::Io)?;
                output.flush().map_err(CodecError::Io)?;
            }
            Ok(())
        }
    }

    /// Opens `stream` as a sink and builds a `StubWriter` over it.
    fn stub_over(
        stream: PyWriteStream,
        fail_close: bool,
    ) -> (Box<dyn DatasetWriterImpl>, SinkCommit) {
        let (output, commit) = open_sink(ByteSink::writer(stream)).unwrap();
        let writer = Box::new(StubWriter {
            output: std::sync::Mutex::new(Some(output)),
            fail_close,
        });
        (writer, commit)
    }

    /// Builds a Python object that records the order of
    /// `write`/`flush`/`close`/`discard` calls into a `calls` list attribute.
    fn recording_handle(py: Python<'_>) -> Py<PyAny> {
        let code = "\
class RecordingHandle:
    def __init__(self):
        self.calls = []
        self.closed = False
    def write(self, data):
        self.calls.append('write')
        return len(data)
    def flush(self):
        self.calls.append('flush')
    def close(self):
        self.calls.append('close')
        self.closed = True
    def discard(self):
        self.calls.append('discard')
";
        let globals = pyo3::types::PyDict::new(py);
        py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
            .unwrap();
        globals
            .get_item("RecordingHandle")
            .unwrap()
            .unwrap()
            .call0()
            .unwrap()
            .unbind()
    }

    fn calls(py: Python<'_>, handle: &Py<PyAny>) -> Vec<String> {
        handle.bind(py).getattr("calls").unwrap().extract().unwrap()
    }

    /// An owned-handle writer finalizes the format writer (write + flush) before
    /// closing the Python handle: the recorded call order is
    /// `write`, `flush`, `close`, and the handle ends up closed.
    #[test]
    fn owned_handle_closed_after_finalize() {
        Python::attach(|py| {
            let handle = recording_handle(py);
            let (inner, sink) = stub_over(PyWriteStream::new_owning(handle.clone_ref(py)), false);
            let mut writer = PyDatasetWriter::with_sinks(inner, vec![sink]);
            writer.close().unwrap();

            assert_eq!(calls(py, &handle), vec!["write", "flush", "close"]);
            let closed: bool = handle
                .bind(py)
                .getattr("closed")
                .unwrap()
                .extract()
                .unwrap();
            assert!(closed, "owned handle should be closed after finalize");

            // Idempotent: a second close is a no-op (nothing left to close).
            writer.close().unwrap();
            assert_eq!(calls(py, &handle), vec!["write", "flush", "close"]);
        });
    }

    /// A failed finalize discards the owned handle instead of closing
    /// (committing) it.
    #[test]
    fn owned_handle_discarded_on_failure() {
        Python::attach(|py| {
            let handle = recording_handle(py);
            let (inner, sink) = stub_over(PyWriteStream::new_owning(handle.clone_ref(py)), true);
            let mut writer = PyDatasetWriter::with_sinks(inner, vec![sink]);
            assert!(writer.close().is_err());
            assert_eq!(calls(py, &handle), vec!["discard"]);
        });
    }

    /// Dropping the writer without `close` discards the owned handle.
    #[test]
    fn owned_handle_discarded_on_drop() {
        Python::attach(|py| {
            crate::bindings::test_support::import_fsspec(py);
            let handle = recording_handle(py);
            let (inner, sink) = stub_over(PyWriteStream::new_owning(handle.clone_ref(py)), false);
            drop(PyDatasetWriter::with_sinks(inner, vec![sink]));
            assert_eq!(calls(py, &handle), vec!["discard"]);
        });
    }

    /// Abort marks an fsspec `AbstractBufferedFile` closed, so its `__del__`
    /// does not `close()` — and commit — the partial object.
    #[test]
    fn owned_buffered_file_not_committed_at_gc() {
        Python::attach(|py| {
            crate::bindings::test_support::import_fsspec(py);
            let code = "\
import fsspec.spec
committed = []
class Fs(fsspec.spec.AbstractFileSystem):
    pass
class F(fsspec.spec.AbstractBufferedFile):
    def _initiate_upload(self):
        pass
    def _upload_chunk(self, final=False):
        if final:
            committed.append(self.buffer.getvalue())
        return True
handle = F(Fs(), 'x', mode='wb')
";
            let globals = pyo3::types::PyDict::new(py);
            py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
                .unwrap();
            let handle: Py<PyAny> = globals.get_item("handle").unwrap().unwrap().unbind();
            let (inner, sink) = stub_over(PyWriteStream::new_owning(handle.clone_ref(py)), true);
            let mut writer = PyDatasetWriter::with_sinks(inner, vec![sink]);
            assert!(writer.close().is_err());

            let closed: bool = handle
                .bind(py)
                .getattr("closed")
                .unwrap()
                .extract()
                .unwrap();
            assert!(closed, "aborted buffered file is marked closed");
            drop(handle);
            globals.del_item("handle").unwrap();
            py.import("gc").unwrap().call_method0("collect").unwrap();
            let committed = globals.get_item("committed").unwrap().unwrap();
            assert_eq!(committed.len().unwrap(), 0, "nothing committed at GC");
        });
    }

    /// Builds a Python handle whose `close()` raises, recording the attempt in a
    /// module-level `closed_attempts` list so a test can prove every handle was
    /// still closed even after an earlier one failed.
    fn raising_close_handle(py: Python<'_>, tag: &str, log: &Py<PyAny>) -> Py<PyAny> {
        let code = "\
class RaisingCloseHandle:
    def __init__(self, tag, log):
        self.tag = tag
        self.log = log
    def write(self, data):
        return len(data)
    def flush(self):
        pass
    def close(self):
        self.log.append(self.tag)
        raise IOError('commit failed: ' + self.tag)
";
        let globals = pyo3::types::PyDict::new(py);
        py.run(&std::ffi::CString::new(code).unwrap(), Some(&globals), None)
            .unwrap();
        globals
            .get_item("RaisingCloseHandle")
            .unwrap()
            .unwrap()
            .call1((tag, log.bind(py)))
            .unwrap()
            .unbind()
    }

    /// Two owned sinks where only the first is written by the format writer
    /// (mirrors the composite finalizing each sub-writer's own sink).
    fn two_sink_writer(py: Python<'_>, h0: &Py<PyAny>, h1: &Py<PyAny>) -> PyDatasetWriter {
        let (inner, s0) = stub_over(PyWriteStream::new_owning(h0.clone_ref(py)), false);
        let (_out1, s1) = open_sink(ByteSink::writer(PyWriteStream::new_owning(
            h1.clone_ref(py),
        )))
        .unwrap();
        PyDatasetWriter::with_sinks(inner, vec![s0, s1])
    }

    /// A multi-handle writer (multi-path remote R-set) closes **every** owned
    /// handle after finalize, in order, and each ends up closed.
    #[test]
    fn many_handles_all_closed_after_finalize() {
        Python::attach(|py| {
            let h0 = recording_handle(py);
            let h1 = recording_handle(py);
            let mut writer = two_sink_writer(py, &h0, &h1);
            writer.close().unwrap();

            for h in [&h0, &h1] {
                let closed: bool = h.bind(py).getattr("closed").unwrap().extract().unwrap();
                assert!(closed, "every owned handle should be closed after finalize");
            }
        });
    }

    /// When several owned handles fail to close, all are still attempted and the
    /// first error is the one surfaced.
    #[test]
    fn many_handles_all_attempted_first_error_wins() {
        Python::attach(|py| {
            let log: Py<PyAny> = pyo3::types::PyList::empty(py).into_any().unbind();
            let h0 = raising_close_handle(py, "h0", &log);
            let h1 = raising_close_handle(py, "h1", &log);
            let mut writer = two_sink_writer(py, &h0, &h1);
            let err = writer.close().unwrap_err();

            // Both handles were attempted despite the first raising.
            let attempts: Vec<String> = log.bind(py).extract().unwrap();
            assert_eq!(attempts, vec!["h0", "h1"]);
            // The first error (h0) wins.
            assert!(
                err.to_string().contains("h0"),
                "first close error should win, got: {err}"
            );
        });
    }

    /// A caller-supplied stream is finalized through but never closed — nor
    /// discarded on failure; the caller owns it.
    #[test]
    fn caller_stream_is_not_closed_or_discarded() {
        Python::attach(|py| {
            let handle = recording_handle(py);
            let (inner, sink) = stub_over(PyWriteStream::new(handle.clone_ref(py)), false);
            let mut writer = PyDatasetWriter::with_sinks(inner, vec![sink]);
            writer.close().unwrap();
            assert_eq!(calls(py, &handle), vec!["write", "flush"]);

            let failing = recording_handle(py);
            let (inner, sink) = stub_over(PyWriteStream::new(failing.clone_ref(py)), true);
            let mut writer = PyDatasetWriter::with_sinks(inner, vec![sink]);
            assert!(writer.close().is_err());
            assert!(calls(py, &failing).is_empty());
        });
    }
}
