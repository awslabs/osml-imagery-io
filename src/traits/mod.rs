//! Core traits defining the image IO API interfaces.
//!
//! The provider traits are public and implementable. The dataset reader and
//! writer traits are the crate-private contracts behind the
//! [`DatasetReader`](crate::DatasetReader) / [`DatasetWriter`](crate::DatasetWriter)
//! newtypes.

pub mod asset;
pub mod data;
pub mod graphics;
pub mod image;
pub mod metadata;
pub(crate) mod reader;
pub mod text;
pub(crate) mod writer;

pub use asset::{AssetMetadata, AssetProvider};
pub use data::DataAssetProvider;
pub use graphics::GraphicsAssetProvider;
pub use image::ImageAssetProvider;
pub use metadata::MetadataProvider;
pub(crate) use reader::DatasetReaderImpl;
pub use text::TextAssetProvider;
pub(crate) use writer::DatasetWriterImpl;
