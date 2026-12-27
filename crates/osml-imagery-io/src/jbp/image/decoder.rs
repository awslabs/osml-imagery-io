//! Block decoder trait and implementations for NITF image data.
//!
//! This module provides the strategy pattern for decoding image blocks from
//! various compression formats. The [`BlockDecoder`] trait defines the interface,
//! and implementations handle specific compression types.
//!
//! # Supported Compression Types
//!
//! | IC Code | Description | Implementation |
//! |---------|-------------|----------------|
//! | NC | No compression | [`nc_decoder::UncompressedBlockDecoder`](super::nc_decoder::UncompressedBlockDecoder) |
//! | NM | No compression with mask | [`nc_decoder::UncompressedBlockDecoder`](super::nc_decoder::UncompressedBlockDecoder) |
//! | C3 | JPEG DCT | [`JpegNitfBlockDecoder`](super::jpeg_decoder::JpegNitfBlockDecoder) |
//! | M3 | JPEG DCT with mask | [`JpegNitfBlockDecoder`](super::jpeg_decoder::JpegNitfBlockDecoder) |
//! | I1 | Downsampled JPEG | [`JpegNitfBlockDecoder`](super::jpeg_decoder::JpegNitfBlockDecoder) |
//! | C8 | JPEG 2000 Part 1 | [`Jpeg2000BlockDecoder`] |
//! | CD | JPEG 2000 Part 15 (HTJ2K) | [`Jpeg2000BlockDecoder`] |
//! | M8 | JPEG 2000 with mask | [`Jpeg2000BlockDecoder`] |

use crate::codec::{CodecConfig, TileIndex};
use crate::error::CodecError;
use crate::jbp::image::facade::ImageSubheaderFacade;
use crate::jbp::image::nc_decoder::UncompressedBlockDecoder;
use crate::owned_buffer::OwnedBuffer;
use crate::tensor::DlTensor;

#[cfg(feature = "jpeg2000")]
use crate::j2k::get_j2k_codec;
#[cfg(feature = "jpeg2000")]
use crate::jbp::image::j2k_decoder::Jpeg2000BlockDecoder;

#[cfg(feature = "jpeg")]
use crate::jbp::image::jpeg_decoder::JpegNitfBlockDecoder;

/// Convert a byte buffer from big-endian to native-endian.
///
/// NITF mandates big-endian for uncompressed multi-byte pixel data
/// (JBP Section 4.6.2, requirement JBP-2021.2-013). This function converts
/// the raw on-disk bytes to native-endian so the internal `Vec<u8>` contract
/// is native throughout, consistent with 3rd-party codec output.
///
/// For single-byte data (`bytes_per_pixel == 1`) this is a no-op.
#[inline]
#[cfg(test)]
pub fn swap_be_to_ne(data: &[u8], bytes_per_pixel: usize) -> Vec<u8> {
    if cfg!(target_endian = "big") || bytes_per_pixel <= 1 {
        return data.to_vec();
    }
    match bytes_per_pixel {
        2 => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&c| u16::from_be_bytes(c).to_ne_bytes())
            .collect(),
        4 => data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&c| u32::from_be_bytes(c).to_ne_bytes())
            .collect(),
        8 => data
            .as_chunks::<8>()
            .0
            .iter()
            .flat_map(|&c| u64::from_be_bytes(c).to_ne_bytes())
            .collect(),
        _ => data.to_vec(),
    }
}

/// [`swap_be_to_ne`] into a caller-supplied `dst` of the same length, swapping in
/// units of `width` bytes (1, 2, 4, or 8; any other width copies unchanged).
///
/// The unit is the *scalar* size, not the pixel size: `Complex64` pixels are two
/// big-endian IEEE 754 `f32`s, real then imaginary (MIL-STD-2500C Table A-3, PVTYPE),
/// so they swap in 4-byte units. See [`swap_width`].
pub(crate) fn swap_be_to_ne_into(src: &[u8], dst: &mut [u8], width: usize) {
    debug_assert_eq!(src.len(), dst.len());
    if cfg!(target_endian = "big") || !matches!(width, 2 | 4 | 8) {
        dst.copy_from_slice(src);
        return;
    }
    // One loop per width, through fixed-size arrays: with a compile-time element
    // size the compiler vectorizes the swap, which a byte loop over a runtime
    // `width` does not (about 2x slower on large blocks).
    fn swap<const N: usize>(src: &[u8], dst: &mut [u8]) {
        for (d, s) in dst
            .as_chunks_mut::<N>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<N>().0)
        {
            *d = *s;
            d.reverse();
        }
    }
    match width {
        2 => swap::<2>(src, dst),
        4 => swap::<4>(src, dst),
        _ => swap::<8>(src, dst),
    }
}

/// Byte-swap unit for a pixel of `bytes_per_pixel` bytes and type `pvtype`: the pixel
/// size, except `C` (complex), whose two `f32` components swap independently.
pub(crate) fn swap_width(
    pvtype: crate::jbp::image::types::PixelValueType,
    bytes_per_pixel: usize,
) -> usize {
    if pvtype == crate::jbp::image::types::PixelValueType::Complex {
        bytes_per_pixel / 2
    } else {
        bytes_per_pixel
    }
}

/// Swaps the two 4-byte halves of each 8-byte `Complex64` pixel, on a little-endian
/// host (a no-op on big-endian, where no byte swap happens). Composed with a whole
/// 8-byte byte reversal — what the fused interleave kernels and block encoders apply
/// to 8-byte pixels — it yields two independent 4-byte reversals, the correct swap
/// for a pair of `f32`s. Apply it after the reversal when decoding, before it when
/// encoding.
pub(crate) fn swap_complex_halves(buf: &mut [u8]) {
    if cfg!(target_endian = "little") {
        for px in buf.as_chunks_mut::<8>().0 {
            let (a, b) = px.split_at_mut(4);
            a.swap_with_slice(b);
        }
    }
}

/// Trait for decoding image blocks from various compression formats.
///
/// This trait defines the interface for block-based image decoding. Different
/// compression formats implement this trait, allowing the image asset provider
/// to delegate to the appropriate decoder based on the IC field.
///
/// # Thread Safety
///
/// Implementations must be thread-safe (`Send + Sync`) to allow concurrent
/// block access from multiple threads.
pub trait BlockDecoder: Send + Sync {
    /// Decode a single block of image data.
    ///
    /// # Arguments
    /// * `block_row` - Row index of the block in the block grid (0-indexed)
    /// * `block_col` - Column index of the block in the block grid (0-indexed)
    /// * `resolution_level` - Resolution level to decode (0 = full resolution, N = 1/2^N)
    /// * `bands` - Optional slice of band indices to retrieve. If `None`, all bands are returned.
    ///
    /// # Returns
    /// The block as a native-endian `[bands, rows, cols]` (CHW) tensor at the
    /// requested resolution, with the dtype of the image's `PixelType`.
    ///
    /// # Errors
    /// Returns `CodecError::InvalidBlockCoordinates` if the block coordinates or resolution level
    /// are out of bounds.
    fn decode_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError>;

    /// Check if a block exists at the given coordinates.
    ///
    /// For uncompressed images, this checks if the coordinates are within
    /// the block grid. For masked images, this also checks the block mask.
    ///
    /// # Arguments
    /// * `block_row` - Row index of the block
    /// * `block_col` - Column index of the block
    ///
    /// # Returns
    /// `true` if the block exists and contains data, `false` otherwise.
    fn has_block(&self, block_row: u32, block_col: u32) -> bool;

    /// Get the number of resolution levels.
    ///
    /// For uncompressed images, this is always 1.
    /// For JPEG 2000, this depends on the number of decomposition levels.
    ///
    /// # Returns
    /// The number of resolution levels (minimum 1).
    fn num_resolution_levels(&self) -> u32;

    /// Decode a block at a specific byte offset.
    ///
    /// This method is used for masked images where block offsets come from
    /// the Image Data Mask table rather than being calculated from block
    /// coordinates. The offset is relative to the start of the image data
    /// (after the mask table).
    ///
    /// # Arguments
    /// * `offset` - Byte offset from the start of image data to the block
    /// * `block_row` - Row index of the block (for dimension calculation)
    /// * `block_col` - Column index of the block (for dimension calculation)
    /// * `resolution_level` - Resolution level to decode (0 = full resolution)
    /// * `bands` - Optional slice of band indices to retrieve
    ///
    /// # Returns
    /// The block as a native-endian `[bands, rows, cols]` (CHW) tensor.
    ///
    /// # Errors
    /// Returns `CodecError::Decode` if the offset is invalid or decoding fails.
    ///
    /// # Requirements
    /// - 2.4: Masked block decoding using offsets from mask table
    fn decode_block_at_offset(
        &self,
        offset: u64,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError>;

    /// Decode one band of a block at a specific byte offset.
    ///
    /// Masked IMODE=S images give each band of each block its own offset in the
    /// Image Data Mask (BMRnBNDm, JBP §5.13.4.6), so a block's band planes are read
    /// separately. The offset is relative to the start of the image data.
    ///
    /// # Returns
    /// The band as a native-endian `[1, rows, cols]` tensor.
    ///
    /// # Errors
    /// `CodecError::Unsupported` unless the decoder stores each band of a block
    /// separately (uncompressed planes, or one JPEG stream per band for IC=M3);
    /// `CodecError::Decode` if the offset is out of range.
    fn decode_band_at_offset(
        &self,
        offset: u64,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
    ) -> Result<DlTensor, CodecError> {
        let _ = (offset, block_row, block_col, resolution_level);
        Err(CodecError::Unsupported(
            "Per-band block offsets are supported only for uncompressed and JPEG DCT images".into(),
        ))
    }

    /// Where each block's bytes are, relative to the start of the image data.
    ///
    /// Returns `None` if the decoder cannot report fixed per-block ranges. The caller
    /// (`JBPImageAssetProvider`) shifts the offsets by `location.data_offset` to make
    /// them file-relative.
    fn tile_index(&self) -> Option<TileIndex> {
        None
    }

    /// Decode state for this segment's blocks (see [`crate::codec::decode_tile`]).
    fn codec_config(&self) -> Option<CodecConfig> {
        None
    }

    /// Origin `(x, y)` of the image area on the grid reduced resolution levels are
    /// computed on, in level-0 pixels (see `LevelGeometry::at_origin`). `(0, 0)`
    /// except for a JPEG 2000 codestream with a non-zero image origin.
    fn level_origin(&self) -> (u32, u32) {
        (0, 0)
    }
}

/// Factory function to create the appropriate block decoder based on IC field.
///
/// # Arguments
/// * `subheader` - The image subheader facade for accessing metadata
/// * `image_data` - The raw image data bytes
///
/// # Returns
/// A boxed `BlockDecoder` implementation appropriate for the compression type.
///
/// # Errors
/// Returns `CodecError::Unsupported` if the compression type is not supported.
///
/// # Supported Compression Types
/// - `NC`, `NM`: Uncompressed imagery
/// - `C3`, `M3`: JPEG DCT (requires `jpeg` feature)
/// - `I1`: Downsampled JPEG (requires `jpeg` feature)
/// - `C8`, `M8`: JPEG 2000 Part 1 (requires `jpeg2000` feature)
/// - `CD`, `MD`: JPEG 2000 Part 15 HTJ2K (requires `jpeg2000` feature)
pub fn create_block_decoder(
    subheader: &ImageSubheaderFacade,
    image_data: OwnedBuffer,
) -> Result<Box<dyn BlockDecoder>, CodecError> {
    use crate::jbp::image::{is_masked_ic, unmask_ic};

    let ic = subheader.ic()?;
    let ic_trimmed = ic.trim();

    // For masked IC codes, use the underlying compression type for decoder selection
    let effective_ic = if is_masked_ic(ic_trimmed) {
        unmask_ic(ic_trimmed)
    } else {
        ic_trimmed
    };

    match effective_ic {
        "NC" => {
            let decoder = UncompressedBlockDecoder::new(subheader, image_data)?;
            Ok(Box::new(decoder))
        }
        #[cfg(feature = "jpeg")]
        "C3" | "I1" => {
            let decoder = JpegNitfBlockDecoder::new(subheader, image_data)?;
            Ok(Box::new(decoder))
        }
        #[cfg(not(feature = "jpeg"))]
        "C3" | "I1" => Err(CodecError::Unsupported(format!(
            "JPEG DCT compression (IC='{}') requires the 'jpeg' feature to be enabled.",
            ic_trimmed
        ))),
        #[cfg(feature = "jpeg2000")]
        "C8" | "CD" => {
            let codec = get_j2k_codec();
            let decoder = Jpeg2000BlockDecoder::new(subheader, image_data, codec)?;
            Ok(Box::new(decoder))
        }
        #[cfg(not(feature = "jpeg2000"))]
        "C8" | "CD" => Err(CodecError::Unsupported(format!(
            "JPEG 2000 compression (IC='{}') requires the 'jpeg2000' feature to be enabled.",
            ic_trimmed
        ))),
        _ => Err(CodecError::Unsupported(format!(
            "Unsupported compression type: '{}'. Supported: NC, NM, C3, M3, I1, C8, M8, CD, MD.",
            ic_trimmed
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_into_matches_the_allocating_swap_for_every_width() {
        let src: Vec<u8> = (0..48u8).collect();
        for width in [1, 2, 4, 8] {
            let mut dst = vec![0u8; src.len()];
            swap_be_to_ne_into(&src, &mut dst, width);
            assert_eq!(dst, swap_be_to_ne(&src, width), "width {width}");
        }
        // Widths that are not a scalar size copy unchanged.
        let mut dst = vec![0u8; src.len()];
        swap_be_to_ne_into(&src, &mut dst, 3);
        assert_eq!(dst, src);
    }

    #[test]
    fn swap_into_reads_big_endian_values() {
        let mut dst = [0u8; 8];
        swap_be_to_ne_into(&0x0102_0304_0506_0708u64.to_be_bytes(), &mut dst, 8);
        assert_eq!(u64::from_ne_bytes(dst), 0x0102_0304_0506_0708);
        swap_be_to_ne_into(&[0xAB, 0xCD, 0x12, 0x34, 0, 1, 0xFF, 0xFE], &mut dst, 2);
        let halves: Vec<u16> = dst
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_ne_bytes(c))
            .collect();
        assert_eq!(halves, [0xABCD, 0x1234, 0x0001, 0xFFFE]);
    }
}
