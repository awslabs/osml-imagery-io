//! OSML Imagery IO - Geospatial image format codecs
//!
//! This crate provides Rust implementations of image format decoders and encoders
//! for geospatial imagery formats including NITF and GeoTIFF.

#![warn(clippy::cognitive_complexity)]

use pyo3::prelude::*;

pub mod assembly;
mod bindings;
pub mod bitpack;
pub mod buffered;
pub mod codec;
pub mod composite;
pub mod dted;
mod error;
mod format;
mod io;
pub mod j2k;
pub mod jbp;
#[cfg(feature = "libjpeg-turbo")]
pub mod jpeg;
pub mod owned_buffer;
pub mod parser;
pub mod png;
mod reader;
pub mod remote;
mod role;
mod sink;
mod source;
pub mod structures;
pub mod tensor;
#[cfg(feature = "libtiff")]
pub mod tiff;
mod traits;
mod types;
mod window;
mod writer;

pub use bindings::{
    PyAssetProvider, PyBufferedDataAssetProvider, PyBufferedImageAssetProvider,
    PyBufferedMetadataProvider, PyBufferedTextAssetProvider, PyDataAssetProvider, PyDatasetReader,
    PyDatasetWriter, PyGraphicsAssetProvider, PyImageAssetProvider, PyMetadataProvider,
    PyStructureDefinition, PyStructureRegistry, PyTextAssetProvider, IO,
};
pub use buffered::{
    BufferedDataAssetProvider, BufferedImageAssetProvider, BufferedMetadataProvider,
    BufferedTextAssetProvider, MemoryImageConfig,
};
pub use composite::{CompositeDatasetReader, OverviewAssetWrapper};
#[doc(hidden)]
pub use error::ErrorDetail;
pub use error::{Error, ErrorKind, Result};
pub use format::Format;
pub use io::{create, open, CreateOptions, OpenOptions};
pub use owned_buffer::OwnedBuffer;
pub use reader::DatasetReader;
pub use remote::RangeReader;
pub use role::Role;
pub use sink::{ByteSink, SinkOutput, StreamWriter};
pub use source::ByteSource;
pub use tensor::DlTensor;
pub use traits::{
    AssetMetadata, AssetProvider, DataAssetProvider, GraphicsAssetProvider, ImageAssetProvider,
    MetadataProvider, TextAssetProvider,
};
pub use types::{AssetType, PixelType};
pub use window::Window;
pub use writer::DatasetWriter;

/// Python module for aws.osml.io._io
#[pymodule]
fn _io(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<AssetType>()?;
    m.add_class::<PixelType>()?;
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
    #[cfg(feature = "openjpeg")]
    m.add_function(wrap_pyfunction!(bindings::codecs::decode_jpeg2000, m)?)?;
    #[cfg(feature = "libjpeg-turbo")]
    m.add_function(wrap_pyfunction!(bindings::codecs::decode_jpeg, m)?)?;
    m.add_function(wrap_pyfunction!(bindings::codecs::decode_jbp_block, m)?)?;
    #[cfg(feature = "libtiff")]
    m.add_function(wrap_pyfunction!(bindings::codecs::decode_tiff_tile, m)?)?;
    m.add_function(wrap_pyfunction!(bindings::codecs::decode_dted_tile, m)?)?;
    Ok(())
}
