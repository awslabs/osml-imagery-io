//! Python mirrors of core's [`AssetType`] and [`PixelType`].
//!
//! `#[pyclass]` cannot be applied to a type from another crate, so these
//! mirror the core enums variant for variant, with `From` both ways. The
//! Python-visible names (`AssetType`, `PixelType`, and their members) are the
//! core names.

// pyo3 0.29's `#[pyclass(from_py_object)]` generates an extraction impl beside
// each enum that clones the value, which clippy flags on these `Copy` types. An
// allow on the enum does not reach the generated impl, so it is module-wide;
// this module holds only the two enums and their `From` impls.
#![allow(clippy::clone_on_copy)]

use osml_imagery_io::{AssetType, PixelType};
use pyo3::prelude::*;

/// Categorizes assets within a dataset.
///
/// Assets are classified into one of four categories based on their content type.
/// This enumeration follows STAC (SpatioTemporal Asset Catalog) patterns.
#[pyclass(name = "AssetType", eq, eq_int, hash, frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PyAssetType {
    /// Raster image data (e.g., satellite imagery, aerial photos)
    Image,
    /// Text content (e.g., embedded text segments)
    Text,
    /// Vector graphics and annotations
    Graphics,
    /// Structured data (e.g., XML, JSON metadata)
    Data,
}

impl From<AssetType> for PyAssetType {
    fn from(t: AssetType) -> Self {
        match t {
            AssetType::Image => PyAssetType::Image,
            AssetType::Text => PyAssetType::Text,
            AssetType::Graphics => PyAssetType::Graphics,
            AssetType::Data => PyAssetType::Data,
        }
    }
}

impl From<PyAssetType> for AssetType {
    fn from(t: PyAssetType) -> Self {
        match t {
            PyAssetType::Image => AssetType::Image,
            PyAssetType::Text => AssetType::Text,
            PyAssetType::Graphics => AssetType::Graphics,
            PyAssetType::Data => AssetType::Data,
        }
    }
}

/// Supported pixel data types for image assets.
///
/// This enumeration represents the various numeric types that can be used
/// to store pixel values in imagery data.
#[pyclass(name = "PixelType", eq, eq_int, frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PyPixelType {
    /// Unsigned 8-bit integer (0-255)
    UInt8,
    /// Unsigned 16-bit integer (0-65535)
    UInt16,
    /// Unsigned 32-bit integer
    UInt32,
    /// Signed 8-bit integer (-128 to 127)
    Int8,
    /// Signed 16-bit integer
    Int16,
    /// Signed 32-bit integer
    Int32,
    /// 32-bit floating point
    Float32,
    /// 64-bit floating point
    Float64,
    /// Complex value of two 32-bit floats (real, imaginary); numpy `complex64`.
    Complex64,
}

#[pymethods]
impl PyPixelType {
    /// Convert to numpy dtype string.
    ///
    /// Returns the string representation used by numpy to identify this data type.
    pub fn to_numpy_dtype(&self) -> &'static str {
        PixelType::from(*self).to_numpy_dtype()
    }

    /// Returns the number of bytes required to store a single pixel of this type.
    pub fn bytes_per_pixel(&self) -> usize {
        PixelType::from(*self).bytes_per_pixel()
    }
}

macro_rules! mirror_pixel_type {
    ($($v:ident),* $(,)?) => {
        impl From<PixelType> for PyPixelType {
            fn from(t: PixelType) -> Self {
                match t { $(PixelType::$v => PyPixelType::$v,)* }
            }
        }
        impl From<PyPixelType> for PixelType {
            fn from(t: PyPixelType) -> Self {
                match t { $(PyPixelType::$v => PixelType::$v,)* }
            }
        }
    };
}

mirror_pixel_type!(UInt8, UInt16, UInt32, Int8, Int16, Int32, Float32, Float64, Complex64);

#[cfg(test)]
mod tests {
    use super::*;

    const PIXEL_TYPES: [PixelType; 9] = [
        PixelType::UInt8,
        PixelType::UInt16,
        PixelType::UInt32,
        PixelType::Int8,
        PixelType::Int16,
        PixelType::Int32,
        PixelType::Float32,
        PixelType::Float64,
        PixelType::Complex64,
    ];

    #[test]
    fn pixel_type_round_trips_and_keeps_methods() {
        for t in PIXEL_TYPES {
            let py = PyPixelType::from(t);
            assert_eq!(PixelType::from(py), t);
            assert_eq!(py.to_numpy_dtype(), t.to_numpy_dtype());
            assert_eq!(py.bytes_per_pixel(), t.bytes_per_pixel());
            assert_eq!(
                format!("{py:?}"),
                format!("{t:?}"),
                "Python name matches core"
            );
        }
    }

    #[test]
    fn asset_type_round_trips() {
        for t in [
            AssetType::Image,
            AssetType::Text,
            AssetType::Graphics,
            AssetType::Data,
        ] {
            let py = PyAssetType::from(t);
            assert_eq!(AssetType::from(py), t);
            assert_eq!(
                format!("{py:?}"),
                format!("{t:?}"),
                "Python name matches core"
            );
        }
    }
}
