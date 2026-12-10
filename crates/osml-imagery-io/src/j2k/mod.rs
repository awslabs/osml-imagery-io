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
//! let result = codec.decode(&codestream, &params)?;
//! ```

// Codec trait and types (always available)
mod codec;
pub mod comrat;
pub mod markers;

// Standalone reader/writer components
pub(crate) mod image;
pub(crate) mod metadata;
pub(crate) mod reader;
pub(crate) mod writer;

pub use codec::{
    J2KCodec, J2KCodecCapabilities, J2KDecodeParams, J2KDecodeResult, J2KEncodeParams,
    J2KEncodeState,
};
pub use comrat::{generate_comrat, hints_to_comrat, J2KComrat, J2KEncodingHints};

// Standalone reader/writer types
pub use image::J2KImageAssetProvider;
#[cfg(feature = "jpeg2000")]
pub use reader::J2KDatasetReader;
#[cfg(feature = "jpeg2000")]
pub use writer::J2KDatasetWriter;

// OpenJPEG implementation (feature-gated)
#[cfg(feature = "jpeg2000")]
pub(crate) mod sys;

#[cfg(feature = "jpeg2000")]
pub(crate) mod ffi;

#[cfg(feature = "jpeg2000")]
mod openjpeg;

#[cfg(feature = "jpeg2000")]
pub use openjpeg::{get_j2k_codec, OpenJpegCodec, OpenJpegEncodeState};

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
        region: None,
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
