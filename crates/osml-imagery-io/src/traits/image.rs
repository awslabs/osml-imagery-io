//! ImageAssetProvider trait for blocked/tiled image access.
//!
//! This module defines the interface for accessing large imagery through
//! a blocked/tiled access pattern for memory efficiency.

use crate::codec::{CodecConfig, CodecKind, TileIndex};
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
///
/// # Example
///
/// ```
/// # #[cfg(feature = "nitf")] {
/// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
/// use osml_imagery_io::{open, ByteSource, ImageAssetProvider};
///
/// let reader = open(ByteSource::bytes(nitf))?;
/// let image = reader.get_asset("image:0")?.into_image()?;
/// assert_eq!(image.image_shape(), (1, 64, 64)); // (bands, rows, columns)
/// assert_eq!(image.block_shape(), (1, 32, 32));
/// assert_eq!(image.block_grid_size(), (2, 2));
/// assert_eq!(image.num_resolution_levels(), 1);
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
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
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "nitf")] {
    /// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
    /// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
    /// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
    /// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
    /// #     image.set_block(r, c, block)?;
    /// # }
    /// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
    /// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
    /// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
    /// # let image = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(nitf))?
    /// #     .get_asset("image:0")?.into_image()?;
    /// // In the sample image, each 32×32 block holds its grid position, row-major.
    /// let block = image.get_block(1, 0, 0, None)?;
    /// assert_eq!(block.shape(), [1, 32, 32]);
    /// assert!(block.as_slice::<u8>()?.iter().all(|&v| v == 2));
    ///
    /// // Out of the 2×2 grid:
    /// let err = image.get_block(2, 0, 0, None).unwrap_err();
    /// assert_eq!(err.kind(), osml_imagery_io::ErrorKind::OutOfRange);
    /// # }
    /// # Ok::<(), osml_imagery_io::Error>(())
    /// ```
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
    /// the image and block dimensions per level, rounding up. The exception is a
    /// JPEG 2000 codestream whose image origin `(x0, y0)` (SIZ `XOsiz`, `YOsiz`, divided
    /// by the finest component sub-sampling, rounding up) is not a multiple of
    /// `2^level`: level `L` is then `ceil((x0 + width) / 2^L) -
    /// ceil(x0 / 2^L)` columns wide (likewise for rows), as OpenJPEG decodes it, which
    /// can be one fewer.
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
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "nitf")] {
    /// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
    /// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
    /// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
    /// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
    /// #     image.set_block(r, c, block)?;
    /// # }
    /// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
    /// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
    /// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
    /// # let image = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(nitf))?
    /// #     .get_asset("image:0")?.into_image()?;
    /// use osml_imagery_io::Window;
    ///
    /// // 8×8 pixels straddling all four 32×32 blocks of the 64×64 sample image.
    /// let chip = image.read_window(Window::new(28, 28, 8, 8), 0, None, None)?;
    /// assert_eq!(chip.shape(), [1, 8, 8]);
    /// let px = chip.as_slice::<u8>()?;
    /// assert_eq!((px[0], px[7], px[56], px[63]), (0, 1, 2, 3));
    ///
    /// // Past the edge, pixels take the fill value.
    /// let edge = image.read_window(Window::new(60, 60, 8, 8), 0, None, Some(255.0))?;
    /// assert_eq!(edge.as_slice::<u8>()?[63], 255);
    /// # }
    /// # Ok::<(), osml_imagery_io::Error>(())
    /// ```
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
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "nitf")] {
    /// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
    /// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
    /// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
    /// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
    /// #     image.set_block(r, c, block)?;
    /// # }
    /// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
    /// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
    /// # let Some(osml_imagery_io::SinkOutput::Memory(file)) = w.close()?.pop() else { unreachable!() };
    /// # let image = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(file.clone()))?
    /// #     .get_asset("image:0")?.into_image()?;
    /// use osml_imagery_io::codec::{ChunkKey, ChunkLocation};
    ///
    /// let index = image.tile_index().expect("an uncompressed NITF has fixed block ranges");
    /// assert_eq!(index.len(), 4);
    /// let Some(ChunkLocation::Contiguous(range)) = index.get(ChunkKey::new(0, 1)) else {
    ///     unreachable!()
    /// };
    /// // The block's bytes, straight from the file: 32×32 one-byte pixels.
    /// let raw = &file[range.start as usize..range.end as usize];
    /// assert!(raw.len() == 1024 && raw.iter().all(|&v| v == 1));
    /// # }
    /// # Ok::<(), osml_imagery_io::Error>(())
    /// ```
    fn tile_index(&self) -> Option<TileIndex> {
        None
    }

    /// The decode state for this image's chunks, as an opaque, serializable token.
    ///
    /// Returns `None` if the provider's chunks cannot be decoded independently (no
    /// [`Self::tile_index`], or a compression [`codec::decode_tile`](crate::codec::decode_tile)
    /// does not handle).
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "nitf")] {
    /// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
    /// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
    /// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
    /// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
    /// #     image.set_block(r, c, block)?;
    /// # }
    /// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
    /// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
    /// # let Some(osml_imagery_io::SinkOutput::Memory(file)) = w.close()?.pop() else { unreachable!() };
    /// # let image = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(file.clone()))?
    /// #     .get_asset("image:0")?.into_image()?;
    /// use osml_imagery_io::codec::{self, ChunkKey, CodecKind};
    ///
    /// let config = image.codec_config().expect("decodable chunks");
    /// assert_eq!(config.kind(), CodecKind::Uncompressed);
    ///
    /// let range = image.tile_index().unwrap().get(ChunkKey::new(1, 1)).unwrap().ranges()[0].clone();
    /// let pixels = codec::decode_tile(&config, &file[range.start as usize..range.end as usize])?;
    /// assert_eq!(pixels.as_bytes()?, image.get_block(1, 1, 0, None)?.as_bytes()?);
    /// # }
    /// # Ok::<(), osml_imagery_io::Error>(())
    /// ```
    fn codec_config(&self) -> Option<CodecConfig> {
        None
    }

    /// The compression this image's pixels were decoded from, or `None` when
    /// unknown.
    ///
    /// The kind of [`Self::codec_config`] by default. A provider that serves
    /// another provider's pixels, such as a
    /// [`BufferedImageAssetProvider`](crate::BufferedImageAssetProvider) made
    /// from a source, reports the source's, even though its own chunks are not
    /// decodable. The NITF writer uses it to tell stored YCbCr bands from
    /// pixels a JPEG decoder converted to RGB.
    ///
    /// **Not part of the semver-stable API.**
    #[doc(hidden)]
    fn pixel_coding(&self) -> Option<CodecKind> {
        self.codec_config().map(|config| config.kind())
    }
}
