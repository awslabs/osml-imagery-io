//! JBP (Joint BIIF Profile) dataset integration.
//!
//! This module provides NITF/NSIF file access through the DatasetReader/DatasetWriter
//! interfaces. It uses the data-driven binary parser infrastructure to parse and
//! generate NITF headers without hardcoding format details.
//!
//! # Key Components
//!
//! - [`JBPDatasetReader`] - Reader for NITF/NSIF files implementing DatasetReader
//! - [`JBPDatasetWriter`] - Writer for NITF/NSIF files implementing DatasetWriter
//! - [`NitfFormat`] - Detected format variant (NITF 2.1, NSIF 1.0 or NSIF 01.01)
//! - [`SegmentOffsets`] - Pre-calculated segment offsets for direct access

#[cfg(feature = "nitf")]
pub mod asset;
#[cfg(feature = "nitf")]
mod error;
#[cfg(feature = "nitf")]
pub mod format;
#[cfg(feature = "nitf")]
pub mod graphics;
pub mod image;
#[cfg(feature = "nitf")]
mod metadata;
#[cfg(feature = "nitf")]
pub mod overflow;
#[cfg(feature = "nitf")]
mod reader;
pub mod text;
#[cfg(feature = "nitf")]
pub mod tre;
#[cfg(feature = "nitf")]
pub mod tre_fields;
#[cfg(feature = "nitf")]
mod types;
#[cfg(feature = "nitf")]
mod writer;

#[cfg(feature = "nitf")]
pub use types::NitfFormat;

// Re-export reader and writer
#[cfg(feature = "nitf")]
pub use reader::JBPDatasetReader;
#[cfg(feature = "nitf")]
pub use writer::JBPDatasetWriter;
