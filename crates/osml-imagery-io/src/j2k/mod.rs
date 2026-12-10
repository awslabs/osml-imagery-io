//! JPEG 2000 codec support.
//!
//! This module provides JPEG 2000 encoding and decoding capabilities,
//! supporting JPEG 2000 Part 1 (IC=C8) and HTJ2K Part 15 (IC=CD).
//!
//! # Architecture
//!
//! The module uses a pluggable codec abstraction (`J2KCodec` trait) that allows
//! different backend implementations (OpenJPEG, nvJPEG2000, etc.) to be used
//! without changing application code.
//!
//! # Feature Flags
//!
//! - `openjpeg` (default): Enables the OpenJPEG-based codec implementation
//!
//! # Example
//!
//! ```ignore
//! use osml_imagery_io::j2k::{OpenJpegCodec, J2KCodec, J2KDecodeParams};
//!
//! let codec = OpenJpegCodec::new();
//! let params = J2KDecodeParams::default();
//! let result = codec.decode_tile(&codestream, 0, &params)?;
//! ```

// Without `jpeg2000` only the format-sniffing signatures below remain, plus
// the COMRAT vocabulary the NITF writer records (`comrat`, under `nitf`).
#[cfg(feature = "jpeg2000")]
pub(crate) mod codec;
#[cfg(feature = "nitf")]
pub mod comrat;
#[cfg(feature = "jpeg2000")]
pub mod markers;

// Standalone reader/writer components
#[cfg(feature = "jpeg2000")]
pub(crate) mod image;
#[cfg(feature = "jpeg2000")]
pub(crate) mod metadata;
#[cfg(feature = "jpeg2000")]
pub(crate) mod reader;
#[cfg(feature = "jpeg2000")]
pub(crate) mod writer;

#[cfg(feature = "jpeg2000")]
pub use codec::{J2KCodec, J2KDecodeParams};
#[cfg(all(feature = "nitf", feature = "jpeg2000"))]
pub use codec::{J2KEncodeParams, J2KEncodeState};
#[cfg(all(feature = "nitf", feature = "jpeg2000"))]
pub use comrat::J2KEncodingHints;

/// JP2 file signature box (first 12 bytes of a JP2 file).
/// Box length (4) + box type "jP  " (4) + signature (4).
pub(crate) const JP2_SIGNATURE: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, // Box length = 12
    0x6A, 0x50, 0x20, 0x20, // Box type = "jP  "
    0x0D, 0x0A, 0x87, 0x0A, // JP2 signature
];

/// J2K SOC (Start of Codestream) marker.
pub(crate) const J2K_SOC: [u8; 2] = [0xFF, 0x4F];

// Standalone reader/writer types
#[cfg(feature = "jpeg2000")]
pub use reader::J2KDatasetReader;
#[cfg(feature = "jpeg2000")]
pub use writer::J2KDatasetWriter;

// OpenJPEG implementation (feature-gated). The raw declarations live in
// osml-openjpeg-sys; `ffi` holds the safe wrappers over them.
#[cfg(feature = "jpeg2000")]
pub(crate) mod ffi;

#[cfg(feature = "jpeg2000")]
mod openjpeg;

#[cfg(feature = "jpeg2000")]
pub use openjpeg::get_j2k_codec;

/// Decodes one JPEG 2000 chunk (see [`crate::codec::decode_tile`]).
///
/// With a main header, the chunk is one tile's tile-parts appended in codestream
/// order; they are framed as a single-tile codestream (every part's `Isot` patched,
/// SIZ rewritten to the tile's true extent). Without one, the chunk is a complete
/// codestream.
#[cfg(feature = "jpeg2000")]
pub(crate) fn decode_j2k_chunk(
    p: &crate::codec::J2kParams,
    bytes: &[u8],
) -> Result<crate::tensor::DlTensor, crate::error::CodecError> {
    use crate::error::CodecError;
    use crate::types::PixelType;
    use markers::{build_minimal_codestream_from_parts, split_tile_parts};

    let codec = get_j2k_codec();
    let params = J2KDecodeParams {
        resolution_level: p.resolution_level,
    };
    let result = match &p.main_header {
        Some(header) => {
            // A resolution-first progression (RLCP, RPCL) scatters one tile's parts
            // through the file; the caller appends them. Split them apart so each
            // part's SOT gets its Isot patched — patching only the first leaves
            // OpenJPEG dropping the rest, which decodes to plausible wrong pixels.
            let parts = split_tile_parts(bytes);
            let codestream = if parts.is_empty() {
                // Not SOT-led (e.g. a bare fragment): header + bytes + EOC.
                build_minimal_codestream_from_parts(header, &[bytes])
            } else {
                build_minimal_codestream_from_parts(header, &parts)
            };
            codec.decode_tile(&codestream, 0, &params)?
        }
        None => codec.decode_tile(bytes, 0, &params)?,
    };

    let pixel_type = match p.pixel_type {
        Some(t) => t,
        None => match (result.bits_per_component, result.is_signed) {
            (1..=8, false) => PixelType::UInt8,
            (1..=8, true) => PixelType::Int8,
            (9..=16, false) => PixelType::UInt16,
            (9..=16, true) => PixelType::Int16,
            (17..=32, false) => PixelType::UInt32,
            (17..=32, true) => PixelType::Int32,
            (bits, signed) => {
                return Err(CodecError::InvalidInput(format!(
                    "Unsupported J2K bit depth: {bits} bits, signed={signed}"
                )))
            }
        },
    };
    let shape = [result.num_components, result.height, result.width];
    let expected =
        shape.iter().map(|&d| d as u128).product::<u128>() * pixel_type.bytes_per_pixel() as u128;
    if result.data.len() as u128 != expected {
        return Err(CodecError::Decode(format!(
            "Decoded J2K tile has {} bytes; {:?} {:?} needs {}",
            result.data.len(),
            shape,
            pixel_type,
            expected
        )));
    }
    Ok(crate::tensor::DlTensor::block_from_bytes(
        shape,
        pixel_type,
        &result.data,
    )?)
}
