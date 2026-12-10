//! ImageAssetProvider trait for blocked/tiled image access.
//!
//! This module defines the interface for accessing large imagery through
//! a blocked/tiled access pattern for memory efficiency.

use crate::codec::{CodecConfig, TileIndex};
use crate::error::Result;
use crate::tensor::DlTensor;
use crate::traits::asset::AssetMetadata;
use crate::types::PixelType;
use crate::window::Window;

/// Trait for blocked/tiled image access.
///
/// This trait extends `AssetMetadata` to provide efficient access to large imagery
/// through a blocked/tiled access pattern. Images are divided into rectangular blocks
/// that can be read independently, allowing processing of images larger than available memory.
///
/// # Image Pyramid
///
/// Images may have multiple resolution levels forming a pyramid, where level 0 is the
/// full resolution and higher levels are progressively downsampled.
///
/// # Thread Safety
///
/// Implementations must be thread-safe (`Send + Sync`) to allow concurrent access
/// from multiple threads.
pub trait ImageAssetProvider: AssetMetadata {
    /// Check if a block exists at the given coordinates.
    ///
    /// # Arguments
    ///
    /// * `block_row` - Row index of the block in the block grid
    /// * `block_col` - Column index of the block in the block grid
    /// * `resolution_level` - Resolution level (0 = full resolution)
    ///
    /// # Returns
    ///
    /// `true` if the block exists, `false` otherwise.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying image data is malformed and
    /// block existence cannot be determined (e.g. invalid codestream format).
    fn has_block(&self, block_row: u32, block_col: u32, resolution_level: u32) -> Result<bool>;

    /// Retrieve one block's pixels as a [`DlTensor`].
    ///
    /// # Arguments
    ///
    /// * `block_row` - Row index of the block in the block grid
    /// * `block_col` - Column index of the block in the block grid
    /// * `resolution_level` - Resolution level (0 = full resolution)
    /// * `bands` - Optional slice of band indices to retrieve, in the order wanted. If
    ///   `None`, all bands are returned.
    ///
    /// # Returns
    ///
    /// A tensor of shape `[bands, rows, cols]` (CHW) holding exactly the block's
    /// pixels: edge blocks are smaller than the nominal block size (padding to full
    /// blocks is the caller's job, using [`pad_pixel_value`](Self::pad_pixel_value)). The
    /// tensor is compact even for band subsets, native-endian, writable, on the CPU, and
    /// its dtype is [`pixel_value_type`](Self::pixel_value_type)'s. Sub-byte samples
    /// (1, 2, 4 bits) come back one `u8` each; 12-bit samples as `u16`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::OutOfRange`](crate::ErrorKind::OutOfRange) if the block coordinates or
    /// the resolution level are out of range.
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) for an empty or out-of-range band selection.
    fn get_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor>;

    /// Read an arbitrary pixel rectangle as one [`DlTensor`].
    ///
    /// `window` is in pixels at `resolution_level`. Reduced levels are taken to halve
    /// the image and block dimensions per level, rounding up.
    ///
    /// # Arguments
    ///
    /// * `window` - The pixel rectangle; it may extend past the image.
    /// * `resolution_level` - Resolution level (0 = full resolution)
    /// * `bands` - Optional band indices, in the order wanted, as in
    ///   [`get_block`](Self::get_block). If `None`, all bands are returned.
    /// * `fill` - Value for pixels outside the image and in blocks where
    ///   [`has_block`](Self::has_block) is false. Defaults to
    ///   [`pad_pixel_value`](Self::pad_pixel_value). Converted to the pixel type with a
    ///   saturating cast; for `Complex64` it fills both components.
    ///
    /// # Returns
    ///
    /// A tensor of exactly `[bands, window.height, window.width]`, meeting the same
    /// guarantees as [`get_block`](Self::get_block)'s: compact, native-endian, writable,
    /// on the CPU, with [`pixel_value_type`](Self::pixel_value_type)'s dtype.
    ///
    /// # Default implementation
    ///
    /// Assembles the window from `has_block` / `get_block` over the overlapping blocks,
    /// so every provider has it. A format that can decode a region natively may
    /// override it.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) for a window with zero width or height, or an
    /// empty or out-of-range band selection.
    /// [`ErrorKind::OutOfRange`](crate::ErrorKind::OutOfRange) if `resolution_level` is not below
    /// [`num_resolution_levels`](Self::num_resolution_levels).
    /// Propagates any error from `has_block` or `get_block`.
    fn read_window(
        &self,
        window: Window,
        resolution_level: u32,
        bands: Option<&[u32]>,
        fill: Option<f64>,
    ) -> Result<DlTensor> {
        Ok(crate::assembly::read_window_default(
            self,
            window,
            resolution_level,
            bands,
            fill,
        )?)
    }

    /// Returns the number of resolution levels in the image pyramid.
    ///
    /// The minimum value is 1 (full resolution only).
    fn num_resolution_levels(&self) -> u32;

    /// Returns the number of spectral bands.
    ///
    /// The minimum value is 1.
    fn num_bands(&self) -> u32;

    /// Returns the image height at full resolution in pixels.
    fn num_rows(&self) -> u32;

    /// Returns the image width at full resolution in pixels.
    fn num_columns(&self) -> u32;

    /// Returns the block width in pixels.
    fn num_pixels_per_block_horizontal(&self) -> u32;

    /// Returns the block height in pixels.
    fn num_pixels_per_block_vertical(&self) -> u32;

    /// Returns the nominal bits per pixel.
    fn num_bits_per_pixel(&self) -> u32;

    /// Returns the actual bits per pixel (may differ from nominal).
    fn actual_bits_per_pixel(&self) -> u32;

    /// Returns the pixel data type.
    fn pixel_value_type(&self) -> PixelType;

    /// Returns the value used for padding incomplete edge blocks.
    fn pad_pixel_value(&self) -> f64;

    /// Returns the image dimensions as `(bands, rows, columns)` (CHW format).
    ///
    /// This is a convenience method that combines `num_bands()`, `num_rows()`,
    /// and `num_columns()`.
    fn image_shape(&self) -> (u32, u32, u32) {
        (self.num_bands(), self.num_rows(), self.num_columns())
    }

    /// Returns the block dimensions as `(bands, rows, columns)` (CHW format).
    ///
    /// This is a convenience method that combines `num_bands()`,
    /// `num_pixels_per_block_vertical()`, and `num_pixels_per_block_horizontal()`.
    fn block_shape(&self) -> (u32, u32, u32) {
        (
            self.num_bands(),
            self.num_pixels_per_block_vertical(),
            self.num_pixels_per_block_horizontal(),
        )
    }

    /// Returns the number of blocks in each dimension as `(rows, cols)`.
    ///
    /// This computes the block grid size by dividing the image dimensions by
    /// the block dimensions, rounding up. If block dimensions are 0 (meaning
    /// the entire image is a single block, as in some JPEG 2000 NITF files),
    /// returns `(1, 1)`.
    fn block_grid_size(&self) -> (u32, u32) {
        let (_, h, w) = self.image_shape();
        let (_, bh, bw) = self.block_shape();
        // Block size of 0 means entire image is one block
        let rows = if bh == 0 { 1 } else { h.div_ceil(bh) };
        let cols = if bw == 0 { 1 } else { w.div_ceil(bw) };
        (rows, cols)
    }

    /// Where each chunk of the full-resolution level is stored in the source file.
    ///
    /// The index is a chunk grid with an explicit band axis; see [`crate::codec`]. Its
    /// chunks decode with [`codec::decode_tile`](crate::codec::decode_tile) and
    /// [`Self::codec_config`].
    ///
    /// Returns `None` for providers without a backing file (e.g.
    /// `BufferedImageAssetProvider`) or whose layout has no fixed per-chunk byte
    /// ranges (e.g. masked NITF blocks).
    fn tile_index(&self) -> Option<TileIndex> {
        None
    }

    /// The decode state for this image's chunks, as an opaque, serializable token.
    ///
    /// Returns `None` if the provider's chunks cannot be decoded independently (no
    /// [`Self::tile_index`], or a compression [`codec::decode_tile`](crate::codec::decode_tile)
    /// does not handle).
    fn codec_config(&self) -> Option<CodecConfig> {
        None
    }
}
