// The crate docs are the README, so its examples are compiled as doctests and
// crates.io and docs.rs show the same text.
#![doc = include_str!("../README.md")]
// docs.rs builds with `--cfg docsrs` (see `[package.metadata.docs.rs]`) to label
// feature-gated items.
#![cfg_attr(docsrs, feature(doc_cfg))]

// Format implementations are private: consumers reach them only through
// `open` / `create`, the provider traits, and `codec::decode_tile`. These
// modules were public before 0.3.0, so they still carry API that nothing in
// the crate calls; `dead_code` / `unused_imports` are allowed on them until
// that surface is pruned.
pub(crate) mod assembly;
#[cfg(feature = "tiff")]
pub(crate) mod bitpack;
pub mod buffered;
pub mod codec;
pub(crate) mod composite;
#[cfg(feature = "dted")]
pub(crate) mod dted;
mod error;
mod format;
mod io;
pub(crate) mod j2k;
// Always compiled: without `nitf`, only the NITF value types (IMODE, PVTYPE,
// PJUST) and text encoding that other modules share remain.
pub(crate) mod jbp;
// Without `jpeg`, only the COMRAT vocabulary and default tables the NITF
// writer records remain (`comrat`, under `nitf`).
#[cfg(any(feature = "jpeg", feature = "nitf"))]
pub(crate) mod jpeg;
pub(crate) mod owned_buffer;
#[cfg(feature = "nitf")]
pub(crate) mod parser;
#[cfg(feature = "png")]
pub(crate) mod png;
mod reader;
pub(crate) mod remote;
mod role;
mod sink;
mod source;
#[cfg(feature = "nitf")]
#[cfg_attr(docsrs, doc(cfg(feature = "nitf")))]
pub mod structures;
pub mod tensor;
#[cfg(feature = "tiff")]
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
