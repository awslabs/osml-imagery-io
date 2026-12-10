//! JPEG DCT codec support.
//!
//! This module provides JPEG DCT encoding and decoding capabilities for
//! JPEG files with IC=C3 (JPEG DCT), IC=M3 (Masked JPEG DCT), and IC=I1
//! (Downsampled JPEG).
//!
//! # Architecture
//!
//! The module uses FFI bindings to libjpeg-turbo for high-performance JPEG
//! encoding and decoding. The turbojpeg API is used for 8-bit images, while
//! the lower-level libjpeg API is used for 12-bit extended JPEG support.
//!
//! # Feature Flags
//!
//! - `jpeg` (default): Enables the libjpeg-turbo-based codec implementation,
//!   linked through `osml-libjpeg-turbo-sys`
//! - `jpeg-12bit` (off, unfinished): 12-bit JPEG through libjpeg-turbo's
//!   `jpeg12_*` entry points
//!
//! # Example
//!
//! ```ignore
//! use osml_imagery_io::jpeg::{JpegBlockDecoder, JpegBlockEncoder};
//!
//! let decoder = JpegBlockDecoder::new(...)?;
//! let pixels = decoder.decode_block(&jpeg_data)?;
//! ```

#[cfg(feature = "nitf")]
pub mod comrat;

// Standalone reader/writer components
pub(crate) mod image;
pub(crate) mod metadata;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(feature = "nitf")]
pub use comrat::JpegComrat;

// Standalone reader/writer types
#[cfg(feature = "jpeg")]
pub use reader::JPEGDatasetReader;
#[cfg(feature = "jpeg")]
pub use writer::JPEGDatasetWriter;

// Safe wrappers over the raw declarations in `osml-libjpeg-turbo-sys`.
#[cfg(feature = "jpeg")]
pub(crate) mod ffi;
