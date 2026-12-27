//! J2KImageAssetProvider — implements ImageAssetProvider for standalone JPEG 2000 images.
//!
//! Provides blocked/tiled access to JPEG 2000 image data. The file buffer is
//! retained as an `OwnedBuffer` with a sub-slice identifying the raw codestream.
//! Tiles are decoded on demand when `get_block()` is called.
//! The tile grid is derived from the SIZ marker.
//!
//! Supports multi-resolution decoding via the `resolution_level` parameter.

use std::sync::{Arc, OnceLock};

use crate::assembly::read_window_at_origin;
use crate::codec::{CodecConfig, J2kParams, Params, TileIndex};
use crate::error::CodecError;
use crate::j2k::codec::{J2KCodec, J2KDecodeParams};
use crate::j2k::markers::{scan_sot_markers, SizGeometry, TilePartOffsetTable};
use crate::j2k::metadata::J2KMetadataProvider;
use crate::owned_buffer::OwnedBuffer;
use crate::tensor::{select_bands, DlTensor};
use crate::traits::asset::AssetMetadata;
use crate::traits::image::ImageAssetProvider;
use crate::traits::metadata::MetadataProvider;
use crate::types::PixelType;
use crate::window::Window;

/// Image asset provider for a standalone JPEG 2000 image.
///
/// Retains the file buffer as an `OwnedBuffer` sliced to the codestream region.
/// Tiles are decoded on demand when `get_block()` is called.
/// For raw `.j2k` files the slice spans the entire buffer; for `.jp2` files
/// it covers only the `jp2c` box contents, avoiding a copy.
pub struct J2KImageAssetProvider {
    /// Unique key identifying this asset (always "image:0")
    key: String,
    /// Image width in pixels at full resolution
    width: u32,
    /// Image height in pixels at full resolution
    height: u32,
    /// Number of bands (components)
    num_bands: u32,
    /// Pixel data type
    pixel_type: PixelType,
    /// Bits per component sample
    bits_per_pixel: u8,
    /// Tile width in pixels
    tile_width: u32,
    /// Tile height in pixels
    tile_height: u32,
    /// Number of tiles horizontally
    num_tiles_x: u32,
    /// Number of tiles vertically
    num_tiles_y: u32,
    /// Owned buffer sliced to the codestream region
    source_data: OwnedBuffer,
    /// Byte offset of codestream start within the original file (for `tile_index`)
    codestream_file_offset: usize,
    /// STAC-aligned roles (e.g., "data")
    roles: Vec<crate::Role>,
    /// Per-image metadata
    metadata: Arc<J2KMetadataProvider>,
    /// Number of resolution levels available in the codestream
    num_resolution_levels: u32,
    /// J2K codec for decoding tiles
    codec: Arc<dyn J2KCodec>,
    /// Decode header (main header with TLM stripped)
    decode_header: Vec<u8>,
    /// Byte offset of first SOT in the codestream
    first_sot_offset: u64,
    /// Tile-part offset table (lazy if no TLM)
    tile_part_table: OnceLock<TilePartOffsetTable>,
}

impl J2KImageAssetProvider {
    /// Create a new `J2KImageAssetProvider`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: String,
        width: u32,
        height: u32,
        num_bands: u32,
        pixel_type: PixelType,
        bits_per_pixel: u8,
        tile_width: u32,
        tile_height: u32,
        num_tiles_x: u32,
        num_tiles_y: u32,
        source_data: OwnedBuffer,
        codestream_file_offset: usize,
        roles: Vec<crate::Role>,
        metadata: Arc<J2KMetadataProvider>,
        num_resolution_levels: u32,
        codec: Arc<dyn J2KCodec>,
        decode_header: Vec<u8>,
        first_sot_offset: u64,
        tile_part_table: OnceLock<TilePartOffsetTable>,
    ) -> Self {
        Self {
            key,
            width,
            height,
            num_bands,
            pixel_type,
            bits_per_pixel,
            tile_width,
            tile_height,
            num_tiles_x,
            num_tiles_y,
            source_data,
            codestream_file_offset,
            roles,
            metadata,
            num_resolution_levels,
            codec,
            decode_header,
            first_sot_offset,
            tile_part_table,
        }
    }

    /// Ensure the tile-part offset table is populated, triggering a SOT scan if needed.
    ///
    /// The SOT scan reads across the whole codestream. For a `Remote` source the
    /// bytes are fetched (via `try_slice`) rather than assumed resident; this
    /// path only runs when a caller requests `tile_index` (a bulk-read
    /// optimization) and the header carried no TLM table.
    fn ensure_tile_part_table(&self) -> Result<&TilePartOffsetTable, CodecError> {
        if let Some(table) = self.tile_part_table.get() {
            return Ok(table);
        }
        let codestream = self.source_data.try_slice(0..self.source_data.len())?;
        let table = scan_sot_markers(codestream.as_bytes(), self.first_sot_offset)?;
        let _ = self.tile_part_table.set(table);
        Ok(self.tile_part_table.get().unwrap())
    }
}

/// Groups a tile-part table into a `TileIndex`: one chunk per tile, its parts in
/// codestream order (`Fragments` when a tile has several), offsets shifted by `base`.
pub(crate) fn tile_index_from_parts(
    table: &TilePartOffsetTable,
    num_tiles_x: u32,
    base: u64,
) -> Option<TileIndex> {
    if num_tiles_x == 0 {
        return None;
    }
    let mut parts: std::collections::BTreeMap<u32, Vec<(u64, u64)>> = Default::default();
    for entry in table {
        parts
            .entry(entry.tile_index as u32)
            .or_default()
            .push((base + entry.offset, entry.length));
    }
    let mut index = TileIndex::new(false);
    for (tile, ranges) in parts {
        index.insert(tile / num_tiles_x, tile % num_tiles_x, None, &ranges);
    }
    index.non_empty()
}

// =============================================================================
// AssetProvider Implementation
// =============================================================================

impl AssetMetadata for J2KImageAssetProvider {
    fn key(&self) -> &str {
        &self.key
    }

    fn title(&self) -> &str {
        &self.key
    }

    fn description(&self) -> &str {
        "JPEG 2000 image segment"
    }

    fn media_type(&self) -> &str {
        "image/jp2"
    }

    fn roles(&self) -> &[crate::Role] {
        &self.roles
    }

    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        Err(CodecError::Unsupported(
            "raw_asset() not supported for J2K; use get_block()".to_string(),
        )
        .into())
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

// =============================================================================
// ImageAssetProvider Implementation
// =============================================================================

impl ImageAssetProvider for J2KImageAssetProvider {
    fn has_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
    ) -> crate::Result<bool> {
        Ok(resolution_level < self.num_resolution_levels
            && block_row < self.num_tiles_y
            && block_col < self.num_tiles_x)
    }

    fn get_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> crate::Result<DlTensor> {
        // Validate resolution level
        if resolution_level >= self.num_resolution_levels {
            return Err(CodecError::InvalidResolutionLevel(resolution_level).into());
        }

        // Validate block coordinates
        if block_row >= self.num_tiles_y || block_col >= self.num_tiles_x {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            )
            .into());
        }

        // Compute tile index (row-major order). Checked: a hostile SIZ can declare
        // a grid whose indices overflow; Isot is 16 bits anyway.
        let tile_index = block_row
            .checked_mul(self.num_tiles_x)
            .and_then(|i| i.checked_add(block_col))
            .ok_or(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            ))?;

        // Block (r, c) is tile (r, c) only when the tile grid starts at the image
        // origin (or has a single tile along an axis); otherwise the first tile
        // is narrower than the block size and every later block would shift.
        // (An unparseable SIZ is left for the codec to reject.)
        if let Ok(geometry) = SizGeometry::parse(&self.decode_header) {
            if !geometry.tiles_form_block_grid() {
                return Err(geometry.block_grid_unsupported().into());
            }
        }

        // Decode the tile from the shared buffer (zero-copy slice)
        let params = J2KDecodeParams { resolution_level };
        // Decode via the buffer-backed entry point: for a `Remote` source the
        // codec fetches only the codestream ranges this tile touches; for a
        // resident source it is a zero-copy slice.
        let result = self
            .codec
            .decode_tile_source(&self.source_data, tile_index, &params)?;

        select_bands(
            &result.data,
            [self.num_bands, result.height, result.width],
            self.pixel_type,
            bands,
        )
    }

    /// Reduced levels are sized from the codestream's image origin
    /// (`ceil((x0 + w) / 2^level) - ceil(x0 / 2^level)`), as OpenJPEG decodes them.
    fn read_window(
        &self,
        window: Window,
        resolution_level: u32,
        bands: Option<&[u32]>,
        fill: Option<f64>,
    ) -> crate::Result<DlTensor> {
        let origin = SizGeometry::parse(&self.decode_header)
            .map(|g| g.output_origin())
            .unwrap_or((0, 0));
        Ok(read_window_at_origin(
            self,
            window,
            resolution_level,
            bands,
            fill,
            origin,
        )?)
    }

    fn num_resolution_levels(&self) -> u32 {
        self.num_resolution_levels
    }

    fn num_bands(&self) -> u32 {
        self.num_bands
    }

    fn num_rows(&self) -> u32 {
        self.height
    }

    fn num_columns(&self) -> u32 {
        self.width
    }

    fn num_pixels_per_block_horizontal(&self) -> u32 {
        self.tile_width
    }

    fn num_pixels_per_block_vertical(&self) -> u32 {
        self.tile_height
    }

    fn num_bits_per_pixel(&self) -> u32 {
        self.bits_per_pixel as u32
    }

    fn actual_bits_per_pixel(&self) -> u32 {
        (self.pixel_type.bytes_per_pixel() * 8) as u32
    }

    fn pixel_value_type(&self) -> PixelType {
        self.pixel_type
    }

    fn pad_pixel_value(&self) -> f64 {
        0.0
    }

    fn tile_index(&self) -> Option<TileIndex> {
        let table = self.ensure_tile_part_table().ok()?;
        tile_index_from_parts(table, self.num_tiles_x, self.codestream_file_offset as u64)
    }

    fn codec_config(&self) -> Option<CodecConfig> {
        Some(CodecConfig::new(Params::J2k(J2kParams {
            main_header: Some(self.decode_header.clone()),
            resolution_level: 0,
            pixel_type: Some(self.pixel_type),
        })))
    }
}

/// Test check for an image holding `encode_with_empty_reduced_tiles`'s codestream:
/// a 3x3 level-1 window is block (0, 0) (2x2) with fill around it, and the empty
/// tile (0, 1) is not decoded.
#[cfg(test)]
pub(crate) fn assert_reduced_window_is_first_tile_plus_fill(image: &dyn ImageAssetProvider) {
    assert_eq!((image.num_columns(), image.num_rows()), (5, 5));
    assert_eq!(image.block_grid_size(), (2, 2));
    let (block, shape) = image.get_block(0, 0, 1, None).unwrap().into_test_parts();
    assert_eq!(shape, [1, 2, 2]);
    // Tile (0, 1) has no samples at level 1, and OpenJPEG cannot decode it.
    assert!(image.get_block(0, 1, 1, None).is_err());
    let (data, shape) = image
        .read_window(Window::new(0, 0, 3, 3), 1, None, Some(255.0))
        .unwrap()
        .into_test_parts();
    assert_eq!(shape, [1, 3, 3]);
    let expected = vec![
        block[0], block[1], 255, block[2], block[3], 255, 255, 255, 255,
    ];
    assert_eq!(data, expected);
}
