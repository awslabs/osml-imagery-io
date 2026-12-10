//! PNG format support via the `png` crate (pure Rust).

mod image;
mod metadata;
pub(crate) mod reader;
mod writer;

pub use image::PNGImageAssetProvider;
pub use reader::PNGDatasetReader;
pub use writer::PNGDatasetWriter;
