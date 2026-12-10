// PyO3's #[pymethods] proc macro generates `.into()` calls on error paths
// that are identity conversions when the return type is already PyResult.
// This is a known issue (not fixable in user code), so we suppress it
// module-wide.
#![allow(clippy::useless_conversion)]

//! High-performance reading and writing of geospatial imagery datasets.
//!
//! The ``aws.osml.io`` package provides access to NITF, GeoTIFF, and other
//! geospatial formats through a unified Python API. Open a dataset with
//! :class:`IO`, then retrieve individual assets — images, metadata, text,
//! structured data, or vector graphics — through a :class:`DatasetReader` or
//! :class:`DatasetWriter` context manager.
//!
//! Key classes:
//!
//! * :class:`IO` — factory for opening datasets in read or write mode.
//! * :class:`DatasetReader` — read access to an existing dataset (context manager).
//! * :class:`DatasetWriter` — write access to a new or existing dataset (context manager).
//! * :class:`ImageAssetProvider` — blocked/tiled image access returning NumPy arrays.
//! * :class:`MetadataProvider` — key-value metadata access.
//! * :class:`TextAssetProvider` — text asset access.
//! * :class:`DataAssetProvider` — structured data (XML/JSON) access.
//! * :class:`GraphicsAssetProvider` — vector graphics (CGM) access.
//! * :class:`StructureRegistry`, :class:`StructureDefinition` — binary structure parsing and encoding via ``encode``/``decode``.

pub mod asset;
pub mod buffered_data;
pub mod buffered_image;
pub mod buffered_metadata;
pub mod buffered_text;
pub(crate) mod callback_provider;
pub mod codecs;
pub mod data;
pub(crate) mod error;
pub mod graphics;
pub mod image;
pub mod io;
pub mod metadata;
pub mod parser;
pub mod reader;
pub(crate) mod stream;
pub(crate) mod tensor;
pub mod text;
pub mod writer;

pub use asset::PyAssetProvider;
pub use buffered_data::PyBufferedDataAssetProvider;
pub use buffered_image::PyBufferedImageAssetProvider;
pub use buffered_metadata::PyBufferedMetadataProvider;
pub use buffered_text::PyBufferedTextAssetProvider;
pub use data::PyDataAssetProvider;
pub use graphics::PyGraphicsAssetProvider;
pub use image::PyImageAssetProvider;
pub use io::IO;
pub use metadata::PyMetadataProvider;
pub use parser::{PyStructureDefinition, PyStructureRegistry};
pub use reader::PyDatasetReader;
pub use text::PyTextAssetProvider;
pub use writer::PyDatasetWriter;

/// Test support shared by the binding test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use pyo3::prelude::*;
    use pyo3::sync::PyOnceLock;

    /// Import `fsspec` exactly once per test process before a test uses it.
    ///
    /// Tests run on parallel threads, and two threads importing `fsspec` for
    /// the first time at once can trip CPython's import deadlock avoidance,
    /// which hands one of them a partially initialized module
    /// (`AttributeError: partially initialized module 'fsspec' has no
    /// attribute 'utils'`). `PyOnceLock` runs the import on one thread while
    /// the others wait with the GIL released.
    pub(crate) fn import_fsspec(py: Python<'_>) {
        static FSSPEC: PyOnceLock<()> = PyOnceLock::new();
        FSSPEC.get_or_init(py, || {
            py.import("fsspec").expect("fsspec is importable");
            py.import("fsspec.spec").expect("fsspec.spec is importable");
            py.import("fsspec.implementations.memory")
                .expect("fsspec memory filesystem is importable");
        });
    }
}
