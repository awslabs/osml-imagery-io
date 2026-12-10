//! OSML Imagery IO - Geospatial image format codecs
//!
//! This crate provides Rust implementations of image format decoders and encoders
//! for geospatial imagery formats including NITF and GeoTIFF.

// Format implementations are private: consumers reach them only through
// `open` / `create`, the provider traits, and `codec::decode_tile`. These
// modules were public before 0.3.0, so they still carry API that nothing in
// the crate calls; `dead_code` / `unused_imports` are allowed on them until
// that surface is pruned.
#[allow(dead_code, unused_imports)]
pub(crate) mod assembly;
#[allow(dead_code, unused_imports)]
pub(crate) mod bitpack;
pub mod buffered;
pub mod codec;
#[allow(dead_code, unused_imports)]
pub(crate) mod composite;
#[cfg(feature = "dted")]
#[allow(dead_code, unused_imports)]
pub(crate) mod dted;
mod error;
mod format;
mod io;
#[allow(dead_code, unused_imports)]
pub(crate) mod j2k;
// Always compiled: without `nitf`, only the NITF value types (IMODE, PVTYPE,
// PJUST) and text encoding that other modules share remain.
#[allow(dead_code, unused_imports)]
pub(crate) mod jbp;
#[cfg(feature = "jpeg")]
#[allow(dead_code, unused_imports)]
pub(crate) mod jpeg;
#[allow(dead_code, unused_imports)]
pub(crate) mod owned_buffer;
#[cfg(feature = "nitf")]
#[allow(dead_code, unused_imports)]
pub(crate) mod parser;
#[cfg(feature = "png")]
#[allow(dead_code, unused_imports)]
pub(crate) mod png;
mod reader;
#[allow(dead_code, unused_imports)]
pub(crate) mod remote;
mod role;
mod sink;
mod source;
#[cfg(feature = "nitf")]
pub mod structures;
pub mod tensor;
#[cfg(feature = "tiff")]
#[allow(dead_code, unused_imports)]
pub(crate) mod tiff;
mod traits;
mod types;
mod window;
mod writer;

pub use buffered::{
    BufferedDataAssetProvider, BufferedImageAssetProvider, BufferedMetadataProvider,
    BufferedTextAssetProvider, MemoryImageConfig,
};
#[doc(hidden)]
pub use error::ErrorDetail;
pub use error::{Error, ErrorKind, Result};
pub use format::Format;
pub use io::{create, open, CreateOptions, OpenOptions};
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
