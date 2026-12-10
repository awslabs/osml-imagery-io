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
pub(crate) mod types;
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
pub use types::{PyAssetType, PyPixelType};
pub use writer::PyDatasetWriter;

use pyo3::prelude::*;

/// Python module for aws.osml.io._io
#[pymodule]
fn _io(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<PyAssetType>()?;
    m.add_class::<PyPixelType>()?;
    m.add_class::<PyMetadataProvider>()?;
    m.add_class::<PyBufferedMetadataProvider>()?;
    m.add_class::<PyAssetProvider>()?;
    m.add_class::<PyImageAssetProvider>()?;
    m.add_class::<PyBufferedImageAssetProvider>()?;
    m.add_class::<PyTextAssetProvider>()?;
    m.add_class::<PyBufferedTextAssetProvider>()?;
    m.add_class::<PyDataAssetProvider>()?;
    m.add_class::<PyBufferedDataAssetProvider>()?;
    m.add_class::<PyGraphicsAssetProvider>()?;
    m.add_class::<PyDatasetReader>()?;
    m.add_class::<PyDatasetWriter>()?;
    m.add_class::<IO>()?;
    // Parser bindings
    m.add_class::<PyStructureRegistry>()?;
    m.add_class::<PyStructureDefinition>()?;
    // Codec decode bindings
    m.add_function(wrap_pyfunction!(codecs::decode_jpeg2000, m)?)?;
    m.add_function(wrap_pyfunction!(codecs::decode_jpeg, m)?)?;
    m.add_function(wrap_pyfunction!(codecs::decode_jbp_block, m)?)?;
    m.add_function(wrap_pyfunction!(codecs::decode_tiff_tile, m)?)?;
    m.add_function(wrap_pyfunction!(codecs::decode_dted_tile, m)?)?;
    Ok(())
}

/// Test support shared by the binding test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use osml_imagery_io::{
        AssetProvider, BufferedImageAssetProvider, ByteSink, CreateOptions, DatasetWriter,
        DlTensor, Format, MemoryImageConfig, PixelType, Role, SinkOutput,
    };
    use pyo3::prelude::*;
    use pyo3::sync::PyOnceLock;

    /// A `size`×`size` one-band `u8` image. With `filled: false` no block is
    /// ever set, so reading it — and so encoding it — fails.
    fn image(key: &str, size: u32, filled: bool) -> AssetProvider {
        let config = MemoryImageConfig::new(size, size)
            .with_block_size(size, size)
            .with_pixel_type(PixelType::UInt8);
        let provider = BufferedImageAssetProvider::new(key, config);
        if filled {
            let n = size as usize;
            provider
                .set_full_image(DlTensor::zeros([1, n, n], PixelType::UInt8))
                .unwrap();
        }
        AssetProvider::from(provider)
    }

    /// A PNG writer over `sink` holding one 8×8 image. With `fails`, its
    /// `close` fails while encoding, before anything reaches the sink.
    pub(crate) fn png_writer(sink: ByteSink, fails: bool) -> DatasetWriter {
        let mut writer = osml_imagery_io::create(sink, Format::Png).unwrap();
        writer
            .add_asset("image:0", image("image:0", 8, !fails), "", "", [Role::DATA])
            .unwrap();
        writer
    }

    /// Writes a PNG through `sink` and returns what the commit produced.
    pub(crate) fn write_png(sink: ByteSink) -> Vec<SinkOutput> {
        png_writer(sink, false).close().unwrap()
    }

    /// A NITF R-set writer: a 16×16 base image to `base`, its 8×8
    /// `overview:1` to `r1`.
    pub(crate) fn rset_writer(base: ByteSink, r1: ByteSink) -> DatasetWriter {
        let mut writer = CreateOptions::new(Format::Nitf)
            .sink_with_roles(base, ["data"])
            .sink_with_roles(r1, ["overview:1"])
            .create()
            .unwrap();
        writer
            .add_asset("image:0", image("image:0", 16, true), "", "", [Role::DATA])
            .unwrap();
        writer
            .add_asset(
                "image:0:overview:1",
                image("image:0:overview:1", 8, true),
                "",
                "",
                [Role::OVERVIEW],
            )
            .unwrap();
        writer
    }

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
