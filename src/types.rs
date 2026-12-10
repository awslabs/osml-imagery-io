//! Core type definitions for the image IO API.
//!
//! This module contains enumerations and basic types used throughout the library.

use pyo3::prelude::*;

use crate::error::{CodecError, Error};
use crate::tensor::dlpack::{DLDataType, DLDataTypeCode};

/// Categorizes assets within a dataset.
///
/// Assets are classified into one of four categories based on their content type.
/// This enumeration follows STAC (SpatioTemporal Asset Catalog) patterns.
#[pyclass(eq, eq_int, hash, frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum AssetType {
    /// Raster image data (e.g., satellite imagery, aerial photos)
    Image,
    /// Text content (e.g., embedded text segments)
    Text,
    /// Vector graphics and annotations
    Graphics,
    /// Structured data (e.g., XML, JSON metadata)
    Data,
}

/// Supported pixel data types for image assets.
///
/// This enumeration represents the various numeric types that can be used
/// to store pixel values in imagery data.
#[pyclass(eq, eq_int, frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelType {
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
impl PixelType {
    /// Convert to numpy dtype string.
    ///
    /// Returns the string representation used by numpy to identify this data type.
    pub fn to_numpy_dtype(&self) -> &'static str {
        match self {
            PixelType::UInt8 => "uint8",
            PixelType::UInt16 => "uint16",
            PixelType::UInt32 => "uint32",
            PixelType::Int8 => "int8",
            PixelType::Int16 => "int16",
            PixelType::Int32 => "int32",
            PixelType::Float32 => "float32",
            PixelType::Float64 => "float64",
            PixelType::Complex64 => "complex64",
        }
    }

    /// Returns the number of bytes required to store a single pixel of this type.
    pub fn bytes_per_pixel(&self) -> usize {
        match self {
            PixelType::UInt8 | PixelType::Int8 => 1,
            PixelType::UInt16 | PixelType::Int16 => 2,
            PixelType::UInt32 | PixelType::Int32 | PixelType::Float32 => 4,
            PixelType::Float64 | PixelType::Complex64 => 8,
        }
    }
}

impl PixelType {
    /// The DLPack dtype for this pixel type: native-endian, `lanes = 1`.
    pub fn to_dl_dtype(&self) -> DLDataType {
        let (code, bits) = match self {
            PixelType::UInt8 => (DLDataTypeCode::UINT, 8),
            PixelType::UInt16 => (DLDataTypeCode::UINT, 16),
            PixelType::UInt32 => (DLDataTypeCode::UINT, 32),
            PixelType::Int8 => (DLDataTypeCode::INT, 8),
            PixelType::Int16 => (DLDataTypeCode::INT, 16),
            PixelType::Int32 => (DLDataTypeCode::INT, 32),
            PixelType::Float32 => (DLDataTypeCode::FLOAT, 32),
            PixelType::Float64 => (DLDataTypeCode::FLOAT, 64),
            PixelType::Complex64 => (DLDataTypeCode::COMPLEX, 64),
        };
        DLDataType::scalar(code, bits)
    }

    /// Memory alignment, in bytes, a buffer of this type needs for a typed slice to be
    /// sound: the Rust alignment of the matching [`Element`](crate::tensor::Element)
    /// type. Equal to the element size except for `Complex64` (`[f32; 2]`, 4-byte
    /// aligned, as numpy `complex64` is) and on targets where `u64`/`f64` alignment is
    /// below 8.
    pub(crate) fn element_align(&self) -> usize {
        match self {
            PixelType::UInt8 => std::mem::align_of::<u8>(),
            PixelType::UInt16 => std::mem::align_of::<u16>(),
            PixelType::UInt32 => std::mem::align_of::<u32>(),
            PixelType::Int8 => std::mem::align_of::<i8>(),
            PixelType::Int16 => std::mem::align_of::<i16>(),
            PixelType::Int32 => std::mem::align_of::<i32>(),
            PixelType::Float32 => std::mem::align_of::<f32>(),
            PixelType::Float64 => std::mem::align_of::<f64>(),
            PixelType::Complex64 => std::mem::align_of::<[f32; 2]>(),
        }
    }
}

impl TryFrom<DLDataType> for PixelType {
    type Error = Error;

    /// Maps a DLPack dtype to its `PixelType`; any other dtype (including `lanes != 1`)
    /// is `Unsupported`.
    fn try_from(dtype: DLDataType) -> Result<Self, Self::Error> {
        let unsupported = || {
            CodecError::Unsupported(format!(
                "DLPack dtype (code={}, bits={}, lanes={}) has no PixelType",
                dtype.code.0, dtype.bits, dtype.lanes
            ))
        };
        if dtype.lanes != 1 {
            return Err(unsupported().into());
        }
        match (dtype.code, dtype.bits) {
            (DLDataTypeCode::UINT, 8) => Ok(PixelType::UInt8),
            (DLDataTypeCode::UINT, 16) => Ok(PixelType::UInt16),
            (DLDataTypeCode::UINT, 32) => Ok(PixelType::UInt32),
            (DLDataTypeCode::INT, 8) => Ok(PixelType::Int8),
            (DLDataTypeCode::INT, 16) => Ok(PixelType::Int16),
            (DLDataTypeCode::INT, 32) => Ok(PixelType::Int32),
            (DLDataTypeCode::FLOAT, 32) => Ok(PixelType::Float32),
            (DLDataTypeCode::FLOAT, 64) => Ok(PixelType::Float64),
            (DLDataTypeCode::COMPLEX, 64) => Ok(PixelType::Complex64),
            _ => Err(unsupported().into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // AssetType equality tests
    #[test]
    fn asset_type_equality_same_variants() {
        assert_eq!(AssetType::Image, AssetType::Image);
        assert_eq!(AssetType::Text, AssetType::Text);
        assert_eq!(AssetType::Graphics, AssetType::Graphics);
        assert_eq!(AssetType::Data, AssetType::Data);
    }

    #[test]
    fn asset_type_inequality_different_variants() {
        assert_ne!(AssetType::Image, AssetType::Text);
        assert_ne!(AssetType::Image, AssetType::Graphics);
        assert_ne!(AssetType::Image, AssetType::Data);
        assert_ne!(AssetType::Text, AssetType::Graphics);
        assert_ne!(AssetType::Text, AssetType::Data);
        assert_ne!(AssetType::Graphics, AssetType::Data);
    }

    // PixelType::to_numpy_dtype() tests
    #[test]
    fn pixel_type_to_numpy_dtype_unsigned_integers() {
        assert_eq!(PixelType::UInt8.to_numpy_dtype(), "uint8");
        assert_eq!(PixelType::UInt16.to_numpy_dtype(), "uint16");
        assert_eq!(PixelType::UInt32.to_numpy_dtype(), "uint32");
    }

    #[test]
    fn pixel_type_to_numpy_dtype_signed_integers() {
        assert_eq!(PixelType::Int8.to_numpy_dtype(), "int8");
        assert_eq!(PixelType::Int16.to_numpy_dtype(), "int16");
        assert_eq!(PixelType::Int32.to_numpy_dtype(), "int32");
    }

    #[test]
    fn pixel_type_to_numpy_dtype_floats() {
        assert_eq!(PixelType::Float32.to_numpy_dtype(), "float32");
        assert_eq!(PixelType::Float64.to_numpy_dtype(), "float64");
    }

    // PixelType::bytes_per_pixel() tests
    #[test]
    fn pixel_type_bytes_per_pixel_one_byte() {
        assert_eq!(PixelType::UInt8.bytes_per_pixel(), 1);
        assert_eq!(PixelType::Int8.bytes_per_pixel(), 1);
    }

    #[test]
    fn pixel_type_bytes_per_pixel_two_bytes() {
        assert_eq!(PixelType::UInt16.bytes_per_pixel(), 2);
        assert_eq!(PixelType::Int16.bytes_per_pixel(), 2);
    }

    #[test]
    fn pixel_type_bytes_per_pixel_four_bytes() {
        assert_eq!(PixelType::UInt32.bytes_per_pixel(), 4);
        assert_eq!(PixelType::Int32.bytes_per_pixel(), 4);
        assert_eq!(PixelType::Float32.bytes_per_pixel(), 4);
    }

    #[test]
    fn pixel_type_bytes_per_pixel_eight_bytes() {
        assert_eq!(PixelType::Float64.bytes_per_pixel(), 8);
        assert_eq!(PixelType::Complex64.bytes_per_pixel(), 8);
    }

    #[test]
    fn pixel_type_complex64_numpy_dtype() {
        assert_eq!(PixelType::Complex64.to_numpy_dtype(), "complex64");
    }

    const ALL: [PixelType; 9] = [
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
    fn dl_dtype_matches_design_table() {
        use DLDataTypeCode as C;
        let expect = [
            (C::UINT, 8),
            (C::UINT, 16),
            (C::UINT, 32),
            (C::INT, 8),
            (C::INT, 16),
            (C::INT, 32),
            (C::FLOAT, 32),
            (C::FLOAT, 64),
            (C::COMPLEX, 64),
        ];
        for (ty, (code, bits)) in ALL.iter().zip(expect) {
            let d = ty.to_dl_dtype();
            assert_eq!((d.code, d.bits, d.lanes), (code, bits, 1), "{ty:?}");
            assert_eq!(usize::from(d.bits) / 8, ty.bytes_per_pixel(), "{ty:?}");
        }
    }

    #[test]
    fn dl_dtype_round_trips() {
        for ty in ALL {
            assert_eq!(PixelType::try_from(ty.to_dl_dtype()).unwrap(), ty);
        }
    }

    #[test]
    fn unmapped_dl_dtypes_are_rejected() {
        use DLDataTypeCode as C;
        let rejected = [
            DLDataType::scalar(C::FLOAT, 16),
            DLDataType::scalar(C::BFLOAT, 16),
            DLDataType::scalar(C::BOOL, 8),
            DLDataType::scalar(C::INT, 64),
            DLDataType::scalar(C::UINT, 64),
            DLDataType::scalar(C::COMPLEX, 128),
            DLDataType::scalar(C::OPAQUE_HANDLE, 64),
            DLDataType {
                code: C::UINT,
                bits: 8,
                lanes: 4,
            },
        ];
        for d in rejected {
            assert!(
                matches!(
                    PixelType::try_from(d),
                    Err(e) if e.kind() == crate::error::ErrorKind::Unsupported
                ),
                "{d:?}"
            );
        }
    }
}
