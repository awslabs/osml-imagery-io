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
//! the lower-level libjpeg API is used for 12-bit extended JPEG support and
//! for 8-bit streams coded with given tables (the NITF default tables).
//!
//! # Feature Flags
//!
//! - `jpeg` (default): Enables the libjpeg-turbo-based codec implementation,
//!   linked through `osml-libjpeg-turbo-sys`
//! - `jpeg-12bit` (off, unfinished): 12-bit JPEG through libjpeg-turbo's
//!   `jpeg12_*` entry points

#[cfg(feature = "nitf")]
pub mod comrat;

// Standalone reader/writer components
#[cfg(feature = "jpeg")]
pub(crate) mod image;
#[cfg(feature = "jpeg")]
pub(crate) mod metadata;
#[cfg(feature = "jpeg")]
pub(crate) mod reader;
#[cfg(feature = "jpeg")]
pub(crate) mod writer;

// Standalone reader/writer types
#[cfg(feature = "jpeg")]
pub use reader::JPEGDatasetReader;
#[cfg(feature = "jpeg")]
pub use writer::JPEGDatasetWriter;

// Safe wrappers over the raw declarations in `osml-libjpeg-turbo-sys`.
#[cfg(feature = "jpeg")]
pub(crate) mod ffi;
