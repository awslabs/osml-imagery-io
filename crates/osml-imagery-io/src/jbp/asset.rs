//! Asset providers for NITF segment types.
//!
//! This module provides asset provider implementations for each NITF segment type:
//! - [`JBPImageAssetProvider`] - Image segments
//! - [`JBPTextAssetProvider`] - Text segments
//! - [`JBPGraphicsAssetProvider`] - Graphic segments
//! - [`JBPDataAssetProvider`] - Data Extension Segments (DES)
//!
//! Each provider implements the [`AssetMetadata`] trait, providing access to
//! segment data and metadata through a unified interface.
//!
//! # Asset Key Generation
//!
//! Asset keys follow a consistent naming pattern: `{type}:{index}`
//!
//! Examples:
//! - `image:0` - First image segment
//! - `text:1` - Second text segment
//! - `graphic:0` - First graphic segment
//! - `des:0` - First DES segment
//! - `res:0` - First reserved extension segment
//!
//! Use [`generate_asset_key`] to create keys and [`parse_asset_key`] to parse them.

use std::sync::{Arc, OnceLock};

use crate::assembly::read_window_at_origin;
use crate::codec::{CodecConfig, TileIndex};
use crate::error::CodecError;
use crate::jbp::image::decoder::{create_block_decoder, BlockDecoder};
use crate::jbp::image::facade::ImageSubheaderFacade;
use crate::jbp::image::is_masked_ic;
use crate::jbp::image::mask::ImageDataMask;
use crate::jbp::image::types::InterleaveMode;
use crate::jbp::metadata::JBPSegmentMetadataProvider;
use crate::jbp::text::decode_and_normalize;
use crate::jbp::types::{NitfFormat, SegmentLocation, SegmentType};
use crate::owned_buffer::OwnedBuffer;
use crate::parser::StructureRegistry;
use crate::tensor::{resolve_bands, DlTensor};
use crate::traits::{
    AssetMetadata, DataAssetProvider, GraphicsAssetProvider, ImageAssetProvider, MetadataProvider,
    TextAssetProvider,
};
use crate::types::PixelType;
use crate::window::Window;

/// Generate an asset key from segment type and index.
///
/// Asset keys follow the pattern `{type}:{index}` where:
/// - `type` is the segment type prefix (image, graphic, text, des, res)
/// - `index` is the zero-based segment index within that type
///
/// # Arguments
/// * `segment_type` - The type of NITF segment
/// * `index` - Zero-based index of the segment within its type
///
/// # Returns
/// A string key in the format `{type}:{index}`
pub fn generate_asset_key(segment_type: SegmentType, index: usize) -> String {
    format!("{}:{}", segment_type.key_prefix(), index)
}

/// Parse an asset key to extract segment type and index.
///
/// This function parses keys in the format `{type}:{index}` and returns
/// the corresponding segment type and index. Returns `None` if the key format
/// is invalid.
///
/// # Arguments
/// * `key` - The asset key to parse
///
/// # Returns
/// `Some((SegmentType, usize))` if the key is valid, `None` otherwise
pub fn parse_asset_key(key: &str) -> Option<(SegmentType, usize)> {
    let (prefix, rest) = key.split_once(':')?;
    let index = rest.parse().ok()?;
    let segment_type = SegmentType::from_key_prefix(prefix)?;
    Some((segment_type, index))
}

/// Asset provider for NITF image segments.
///
/// Provides access to image segment data and metadata through the [`AssetMetadata`]
/// trait. Image segments contain raster imagery data with associated subheader
/// metadata describing dimensions, compression, and other image properties.
pub struct JBPImageAssetProvider {
    /// Unique key identifying this asset
    key: String,
    /// Human-readable title
    title: String,
    /// Detailed description
    description: String,
    /// Semantic roles for this asset
    roles: Vec<crate::Role>,
    /// Segment location in the file
    location: SegmentLocation,
    /// Reference to the file data
    source_data: OwnedBuffer,
    /// Segment metadata provider
    metadata: Arc<JBPSegmentMetadataProvider>,
    /// Structure registry for parsing
    registry: Arc<StructureRegistry>,
    /// NITF format variant
    format: NitfFormat,
    /// Lazy-initialized, materialized subheader bytes.
    ///
    /// Sliced once from `source_data` (zero-copy for resident backings, a single
    /// range fetch for a `Remote` backing) and cached here so `subheader_bytes()`
    /// can hand out a `&[u8]` that lives in `self` — which is what lets
    /// `subheader()` return a facade borrowing `self` under a `Remote` source.
    subheader_data: OnceLock<OwnedBuffer>,
    /// Lazy-initialized block decoder
    decoder: OnceLock<Box<dyn BlockDecoder>>,
    /// Image data mask (present for masked IC values like NM, M8, MD)
    mask: Option<ImageDataMask>,
}

impl JBPImageAssetProvider {
    /// Create a new image asset provider.
    ///
    /// # Arguments
    /// * `key` - Unique identifier for this asset
    /// * `title` - Human-readable title
    /// * `description` - Detailed description
    /// * `roles` - Semantic roles
    /// * `location` - Segment location in the file
    /// * `data` - Reference to the file data
    /// * `metadata` - Segment metadata provider
    /// * `registry` - Structure registry for parsing
    /// * `format` - NITF format variant
    ///
    /// # Returns
    /// A new `JBPImageAssetProvider`, or an error if mask parsing fails for masked images.
    pub fn new(
        key: String,
        title: String,
        description: String,
        roles: Vec<crate::Role>,
        location: SegmentLocation,
        source_data: OwnedBuffer,
        metadata: Arc<JBPSegmentMetadataProvider>,
        registry: Arc<StructureRegistry>,
        format: NitfFormat,
    ) -> Result<Self, CodecError> {
        // Parse subheader to check if this is a masked image. Slice-first so a
        // `Remote` source fetches only the subheader range (not the whole file).
        let subheader_start = location.subheader_offset as usize;
        let subheader_end = subheader_start + location.subheader_length as usize;
        let subheader_buffer = source_data.try_slice(subheader_start..subheader_end)?;

        let facade =
            ImageSubheaderFacade::from_bytes(subheader_buffer.as_bytes(), &registry, format)?;
        let ic = facade.ic()?;
        let ic_trimmed = ic.trim();

        // Parse mask if IC indicates a masked image
        let mask = if is_masked_ic(ic_trimmed) {
            let data_start = location.data_offset as usize;
            let data_end = data_start.saturating_add(location.data_length as usize);

            // Bounds check to prevent panic on malformed files
            if data_end > source_data.len() {
                return Err(CodecError::Decode(format!(
                    "Image data extends beyond file bounds: data_end={} > file_len={}",
                    data_end,
                    source_data.len()
                )));
            }

            let image_data = source_data.try_slice(data_start..data_end)?;

            // Get block grid dimensions
            let nbpr = facade.nbpr()?;
            let nbpc = facade.nbpc()?;
            let num_blocks = nbpr * nbpc;
            let num_bands = facade.band_count()? as u32;
            let imode = facade.imode()?;

            let (mask, _bytes_consumed) =
                ImageDataMask::parse(image_data.as_bytes(), num_blocks, num_bands, imode)?;

            Some(mask)
        } else {
            None
        };

        // Seed the subheader cache with the buffer we just fetched so a later
        // `subheader()` reuses it instead of re-fetching.
        let subheader_data = OnceLock::new();
        let _ = subheader_data.set(subheader_buffer);

        Ok(Self {
            key,
            title,
            description,
            roles,
            location,
            source_data,
            metadata,
            registry,
            format,
            subheader_data,
            decoder: OnceLock::new(),
            mask,
        })
    }

    /// Get the subheader bytes for this image segment.
    ///
    /// Slices the subheader range out of `source_data` on first use (zero-copy for
    /// resident backings, one range fetch for a `Remote` backing) and caches the
    /// resulting `OwnedBuffer` in `self` so the returned `&[u8]` borrows from
    /// `self` and outlives this call — the lifetime the facade needs. Returns
    /// `Err` if the slice/fetch fails.
    fn subheader_bytes(&self) -> Result<&[u8], CodecError> {
        // Cheap path: already materialized.
        if let Some(buffer) = self.subheader_data.get() {
            return Ok(buffer.as_bytes());
        }
        let start = self.location.subheader_offset as usize;
        let end = start + self.location.subheader_length as usize;
        let buffer = self.source_data.try_slice(start..end)?;
        // Another thread may have set it first; either way, return the stored one.
        let _ = self.subheader_data.set(buffer);
        Ok(self.subheader_data.get().unwrap().as_bytes())
    }

    /// Narrow the source buffer to the image data the decoder reads **without
    /// fetching**, so a `Remote` source stays `Remote` and the decoder pulls only
    /// the ranges it needs (header + the requested tile's parts) on demand. For a
    /// resident (`Mapped`/`Heap`) source this is a zero-copy sub-view, unchanged.
    ///
    /// A mask table without block records (BMRLNTH = 0, pad-pixel records only)
    /// gives no per-block offsets: the blocks follow the mask at IMDATOFF in the
    /// layout of the unmasked compression (JBP §5.13.4.1–5.13.4.2), so the view
    /// starts at IMDATOFF and the decoder's standard offset computation applies.
    /// With block records, offsets are relative to IMDATOFF and are added
    /// explicitly in `get_block`, so the view is the whole segment.
    fn image_data(&self) -> Result<OwnedBuffer, CodecError> {
        let start = self.location.data_offset as usize;
        let end = start + self.location.data_length as usize;

        // Bounds-check against the (logical) source length before narrowing, so an
        // out-of-range segment is a clean error rather than a `subview` panic.
        if end > self.source_data.len() {
            return Err(CodecError::Decode(format!(
                "Image segment data extends beyond file: offset {} + length {} > file size {}",
                start,
                self.location.data_length,
                self.source_data.len()
            )));
        }

        let start = match self.mask {
            Some(ref mask) if mask.block_mask_record_length == 0 => {
                let imdatoff = mask.image_data_offset as usize;
                if imdatoff > end - start {
                    return Err(CodecError::Decode(format!(
                        "Image data mask offset IMDATOFF={} exceeds image data length {}",
                        imdatoff,
                        end - start
                    )));
                }
                start + imdatoff
            }
            _ => start,
        };
        Ok(self.source_data.subview(start..end))
    }

    /// Get or create the block decoder.
    fn decoder(&self) -> Result<&dyn BlockDecoder, CodecError> {
        // Try to get existing decoder first
        if let Some(decoder) = self.decoder.get() {
            return Ok(decoder.as_ref());
        }

        // Initialize the decoder
        let subheader_bytes = self.subheader_bytes()?;
        let facade =
            ImageSubheaderFacade::from_bytes(subheader_bytes, &self.registry, self.format)?;
        let image_data = self.image_data()?;
        let new_decoder = create_block_decoder(&facade, image_data)?;

        // Try to set it (another thread might have set it already)
        let _ = self.decoder.set(new_decoder);

        // Return the decoder (either ours or the one another thread set)
        Ok(self.decoder.get().unwrap().as_ref())
    }

    /// Get the subheader facade for metadata access.
    fn subheader(&self) -> Result<ImageSubheaderFacade<'_>, CodecError> {
        let subheader_bytes = self.subheader_bytes()?;
        ImageSubheaderFacade::from_bytes(subheader_bytes, &self.registry, self.format)
    }

    /// Actual (edge-clipped) `(rows, cols)` of a block.
    fn actual_block_dimensions(
        subheader: &ImageSubheaderFacade<'_>,
        block_row: u32,
        block_col: u32,
    ) -> Result<(u32, u32), CodecError> {
        let nrows = subheader.nrows()?;
        let ncols = subheader.ncols()?;
        let nppbv = subheader.effective_nppbv()?;
        let nppbh = subheader.effective_nppbh()?;
        let rows = nppbv.min(nrows.saturating_sub(block_row * nppbv));
        let cols = nppbh.min(ncols.saturating_sub(block_col * nppbh));
        Ok((rows, cols))
    }

    /// The fill pixel for masked (absent) data: the mask's pad pixel value for
    /// single-byte pixels, otherwise zero.
    fn masked_fill_pixel(&self, mask: &ImageDataMask) -> Vec<u8> {
        let mut fill_pixel = vec![0u8; self.pixel_value_type().bytes_per_pixel()];
        if let Some(v) = mask.pad_pixel_value() {
            if fill_pixel.len() == 1 {
                fill_pixel[0] = v as u8;
            }
        }
        fill_pixel
    }

    /// Synthesize a `band_count`-band block of fill for a masked (absent) block.
    fn masked_fill_block(
        &self,
        mask: &ImageDataMask,
        subheader: &ImageSubheaderFacade<'_>,
        block_row: u32,
        block_col: u32,
        band_count: u32,
    ) -> crate::Result<DlTensor> {
        let (rows, cols) = Self::actual_block_dimensions(subheader, block_row, block_col)?;
        DlTensor::filled_block(
            [band_count, rows, cols],
            self.pixel_value_type(),
            &self.masked_fill_pixel(mask),
        )
    }

    /// Read a block of a masked IMODE=S image (IC=NM or M3) with a block table.
    ///
    /// Each band of each block has its own mask record (JBP §5.13.4.6): the band's
    /// plane (NM) or JPEG stream (M3) is read at IMDATOFF plus that record, or
    /// filled when the record marks it absent (0xFFFFFFFF).
    fn get_band_separated_masked_block(
        &self,
        mask: &ImageDataMask,
        subheader: &ImageSubheaderFacade<'_>,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> crate::Result<DlTensor> {
        let nbpr = subheader.nbpr()?;
        let nbpc = subheader.nbpc()?;
        let num_bands = subheader.band_count()? as u32;
        let selected = resolve_bands(bands.filter(|b| !b.is_empty()), num_bands)?;
        let offsets: Vec<Option<u64>> = selected
            .iter()
            .map(|&band| {
                mask.get_block_offset(block_row, block_col, nbpr, nbpc, band, InterleaveMode::S)
            })
            .collect();

        if offsets.iter().all(Option::is_none) {
            return self.masked_fill_block(
                mask,
                subheader,
                block_row,
                block_col,
                selected.len() as u32,
            );
        }

        let decoder = self.decoder()?;
        if resolution_level >= decoder.num_resolution_levels() {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            )
            .into());
        }

        let (rows, cols) = Self::actual_block_dimensions(subheader, block_row, block_col)?;
        let fill_pixel = self.masked_fill_pixel(mask);
        let mut tensor =
            DlTensor::for_block([selected.len() as u32, rows, cols], self.pixel_value_type())?;
        let plane_len = rows as usize * cols as usize * fill_pixel.len();
        let dst = tensor.as_mut_bytes()?;
        for (plane, offset) in dst.chunks_exact_mut(plane_len).zip(offsets) {
            match offset {
                Some(offset) => {
                    let band = decoder.decode_band_at_offset(
                        mask.image_data_offset as u64 + offset,
                        block_row,
                        block_col,
                        resolution_level,
                    )?;
                    plane.copy_from_slice(band.as_bytes()?);
                }
                None => {
                    for pixel in plane.chunks_exact_mut(fill_pixel.len()) {
                        pixel.copy_from_slice(&fill_pixel);
                    }
                }
            }
        }
        Ok(tensor)
    }
}

impl AssetMetadata for JBPImageAssetProvider {
    fn key(&self) -> &str {
        &self.key
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn media_type(&self) -> &str {
        "application/vnd.nitf.image"
    }

    fn roles(&self) -> &[crate::Role] {
        &self.roles
    }

    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        let start = self.location.data_offset as usize;
        let end = start + self.location.data_length as usize;

        if end > self.source_data.len() {
            return Err(CodecError::Decode(format!(
                "Image segment data extends beyond file: offset {} + length {} > file size {}",
                start,
                self.location.data_length,
                self.source_data.len()
            ))
            .into());
        }

        Ok(self.source_data.try_slice(start..end)?.to_bytes()?)
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

impl ImageAssetProvider for JBPImageAssetProvider {
    fn has_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
    ) -> crate::Result<bool> {
        if resolution_level != 0 {
            let decoder = self.decoder()?;
            if resolution_level >= decoder.num_resolution_levels() {
                return Ok(false);
            }
        }

        // For masked images, check the mask
        if let Some(ref mask) = self.mask {
            let subheader = self.subheader()?;
            let nbpr = subheader.nbpr()?;
            let nbpc = subheader.nbpc()?;
            let imode = subheader.imode()?;

            // Under IMODE=S each band has its own record: the block has data if any
            // band does. Other IMODEs have one record per block (band 0).
            let num_bands = if imode == InterleaveMode::S {
                subheader.band_count()? as u32
            } else {
                1
            };
            return Ok((0..num_bands)
                .any(|band| mask.has_block(block_row, block_col, nbpr, nbpc, band, imode)));
        }

        // For non-masked images, delegate to decoder
        let decoder = self.decoder()?;
        Ok(decoder.has_block(block_row, block_col))
    }

    fn get_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> crate::Result<DlTensor> {
        let subheader = self.subheader()?;
        let nbpr = subheader.nbpr()?;
        let nbpc = subheader.nbpc()?;

        // Block outside the valid grid is an error
        if block_row >= nbpc || block_col >= nbpr {
            return Err(CodecError::BlockNotFound {
                row: block_row,
                col: block_col,
            }
            .into());
        }

        // For masked images, check mask and synthesize fill for absent blocks
        if let Some(ref mask) = self.mask {
            let imode = subheader.imode()?;

            // Masked IMODE=S data with a block table: every band of a block has its
            // own offset (BMRnBNDm, JBP §5.13.4.6), so read band by band. Of the
            // compressions this library reads, only JPEG DCT (M3) allows IMODE=S
            // (JBP §5.13.2.32); its bands are separate streams (MIL-STD-188-198A
            // §5.2.3.3.2.2).
            if imode == InterleaveMode::S
                && mask.block_mask_record_length != 0
                && matches!(subheader.ic()?.trim(), "NM" | "M3")
            {
                return self.get_band_separated_masked_block(
                    mask,
                    &subheader,
                    block_row,
                    block_col,
                    resolution_level,
                    bands,
                );
            }

            if !mask.has_block(block_row, block_col, nbpr, nbpc, 0, imode) {
                let num_bands = subheader.band_count()? as u32;
                let band_count =
                    resolve_bands(bands.filter(|b| !b.is_empty()), num_bands)?.len() as u32;
                return self.masked_fill_block(mask, &subheader, block_row, block_col, band_count);
            }

            // Block is present in mask — decode it
            let decoder = self.decoder()?;
            if resolution_level >= decoder.num_resolution_levels() {
                return Err(CodecError::InvalidBlockCoordinates(
                    block_row,
                    block_col,
                    resolution_level,
                )
                .into());
            }

            if let Some(block_offset) =
                mask.get_block_offset(block_row, block_col, nbpr, nbpc, 0, imode)
            {
                let actual_offset = (mask.image_data_offset as u64) + block_offset;
                return decoder
                    .decode_block_at_offset(
                        actual_offset,
                        block_row,
                        block_col,
                        resolution_level,
                        bands,
                    )
                    .map_err(Into::into);
            }
        }

        // For non-masked images, check has_block via decoder
        let decoder = self.decoder()?;
        if resolution_level >= decoder.num_resolution_levels() {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            )
            .into());
        }

        if !decoder.has_block(block_row, block_col) {
            return Err(CodecError::BlockNotFound {
                row: block_row,
                col: block_col,
            }
            .into());
        }

        decoder
            .decode_block(block_row, block_col, resolution_level, bands)
            .map_err(Into::into)
    }

    /// Reduced levels are sized from the decoder's level origin (a JPEG 2000
    /// codestream's image origin), as OpenJPEG decodes them.
    fn read_window(
        &self,
        window: Window,
        resolution_level: u32,
        bands: Option<&[u32]>,
        fill: Option<f64>,
    ) -> crate::Result<DlTensor> {
        let origin = match resolution_level {
            0 => (0, 0),
            _ => self.decoder().map_or((0, 0), |d| d.level_origin()),
        };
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
        self.decoder()
            .map(|d| d.num_resolution_levels())
            .unwrap_or(1)
    }

    fn num_bands(&self) -> u32 {
        self.subheader()
            .and_then(|s| s.band_count())
            .map(|c| c as u32)
            .unwrap_or(1)
    }

    fn num_rows(&self) -> u32 {
        self.subheader().and_then(|s| s.nrows()).unwrap_or(0)
    }

    fn num_columns(&self) -> u32 {
        self.subheader().and_then(|s| s.ncols()).unwrap_or(0)
    }

    fn num_pixels_per_block_horizontal(&self) -> u32 {
        self.subheader()
            .and_then(|s| s.effective_nppbh())
            .unwrap_or(0)
    }

    fn num_pixels_per_block_vertical(&self) -> u32 {
        self.subheader()
            .and_then(|s| s.effective_nppbv())
            .unwrap_or(0)
    }

    fn num_bits_per_pixel(&self) -> u32 {
        self.subheader()
            .and_then(|s| s.nbpp())
            .map(|n| n as u32)
            .unwrap_or(8)
    }

    fn actual_bits_per_pixel(&self) -> u32 {
        self.subheader()
            .and_then(|s| s.abpp())
            .map(|n| n as u32)
            .unwrap_or(8)
    }

    fn pixel_value_type(&self) -> PixelType {
        self.subheader()
            .and_then(|s| {
                let pvtype = s.pvtype()?;
                let nbpp = s.nbpp()?;
                Ok(pvtype.to_pixel_type(nbpp))
            })
            .unwrap_or(PixelType::UInt8)
    }

    fn pad_pixel_value(&self) -> f64 {
        // For masked images, return the pad pixel value from the mask if defined
        if let Some(ref mask) = self.mask {
            if let Some(pad_value) = mask.pad_pixel_value() {
                return pad_value as f64;
            }
        }
        0.0
    }

    fn tile_index(&self) -> Option<TileIndex> {
        // For masked images, return None — mask table provides offsets but not lengths
        if self.mask.is_some() {
            return None;
        }

        // Delegate to the BlockDecoder, then make its segment-relative offsets
        // file-relative.
        let decoder = self.decoder().ok()?;
        Some(decoder.tile_index()?.offset_by(self.location.data_offset))
    }

    fn codec_config(&self) -> Option<CodecConfig> {
        let decoder = self.decoder().ok()?;
        decoder.codec_config()
    }
}

/// Asset provider for NITF text segments.
///
/// Provides access to text segment data and metadata through the [`AssetMetadata`]
/// trait. Text segments contain plain text content with associated subheader
/// metadata.
pub struct JBPTextAssetProvider {
    /// Unique key identifying this asset
    key: String,
    /// Human-readable title
    title: String,
    /// Detailed description
    description: String,
    /// Semantic roles for this asset
    roles: Vec<crate::Role>,
    /// Segment location in the file
    location: SegmentLocation,
    /// Reference to the file data
    source_data: OwnedBuffer,
    /// Segment metadata provider
    metadata: Arc<JBPSegmentMetadataProvider>,
    /// Text format code (STA, MTF, UT1, U8S)
    txtfmt: String,
}

impl JBPTextAssetProvider {
    /// Create a new text asset provider.
    pub fn new(
        key: String,
        title: String,
        description: String,
        roles: Vec<crate::Role>,
        location: SegmentLocation,
        source_data: OwnedBuffer,
        metadata: Arc<JBPSegmentMetadataProvider>,
        txtfmt: String,
    ) -> Self {
        Self {
            key,
            title,
            description,
            roles,
            location,
            source_data,
            metadata,
            txtfmt,
        }
    }
}

impl AssetMetadata for JBPTextAssetProvider {
    fn key(&self) -> &str {
        &self.key
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn media_type(&self) -> &str {
        match self.txtfmt.as_str() {
            "STA" => "text/plain; charset=us-ascii",
            "U8S" => "text/plain; charset=utf-8",
            "UT1" => "text/plain; charset=iso-8859-1",
            "MTF" => "text/plain",
            _ => "text/plain",
        }
    }

    fn roles(&self) -> &[crate::Role] {
        &self.roles
    }

    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        let start = self.location.data_offset as usize;
        let end = start + self.location.data_length as usize;

        if end > self.source_data.len() {
            return Err(CodecError::Decode(format!(
                "Text segment data extends beyond file: offset {} + length {} > file size {}",
                start,
                self.location.data_length,
                self.source_data.len()
            ))
            .into());
        }

        Ok(self.source_data.try_slice(start..end)?.to_bytes()?)
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

impl TextAssetProvider for JBPTextAssetProvider {
    fn text(&self) -> crate::Result<String> {
        let raw_bytes = self.raw_asset()?;
        decode_and_normalize(&raw_bytes, &self.txtfmt).map_err(Into::into)
    }

    fn encoding(&self) -> &str {
        match self.txtfmt.as_str() {
            "STA" => "ASCII",
            "U8S" => "UTF-8",
            "UT1" => "ECS",
            "MTF" => "MTF",
            _ => "UNKNOWN",
        }
    }

    fn format(&self) -> &str {
        &self.txtfmt
    }
}

/// Asset provider for NITF graphic segments.
///
/// Provides access to graphic segment data and metadata through the [`AssetMetadata`]
/// trait. Graphic segments contain CGM (Computer Graphics Metafile) vector graphics
/// with associated subheader metadata.
pub struct JBPGraphicsAssetProvider {
    /// Unique key identifying this asset
    key: String,
    /// Human-readable title
    title: String,
    /// Detailed description
    description: String,
    /// Semantic roles for this asset
    roles: Vec<crate::Role>,
    /// Segment location in the file
    location: SegmentLocation,
    /// Reference to the file data
    source_data: OwnedBuffer,
    /// Segment metadata provider
    metadata: Arc<JBPSegmentMetadataProvider>,
}

impl JBPGraphicsAssetProvider {
    /// Create a new graphics asset provider.
    pub fn new(
        key: String,
        title: String,
        description: String,
        roles: Vec<crate::Role>,
        location: SegmentLocation,
        source_data: OwnedBuffer,
        metadata: Arc<JBPSegmentMetadataProvider>,
    ) -> Self {
        Self {
            key,
            title,
            description,
            roles,
            location,
            source_data,
            metadata,
        }
    }
}

impl AssetMetadata for JBPGraphicsAssetProvider {
    fn key(&self) -> &str {
        &self.key
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn media_type(&self) -> &str {
        "image/cgm"
    }

    fn roles(&self) -> &[crate::Role] {
        &self.roles
    }

    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        let start = self.location.data_offset as usize;
        let end = start + self.location.data_length as usize;

        if end > self.source_data.len() {
            return Err(CodecError::Decode(format!(
                "Graphic segment data extends beyond file: offset {} + length {} > file size {}",
                start,
                self.location.data_length,
                self.source_data.len()
            ))
            .into());
        }

        Ok(self.source_data.try_slice(start..end)?.to_bytes()?)
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

impl GraphicsAssetProvider for JBPGraphicsAssetProvider {}

/// Asset provider for NITF Data Extension Segments (DES).
///
/// Provides access to DES data and metadata through the [`AssetMetadata`]
/// trait. DES segments contain structured data such as XML, TRE overflow,
/// or other application-specific content.
pub struct JBPDataAssetProvider {
    /// Unique key identifying this asset
    key: String,
    /// Human-readable title
    title: String,
    /// Detailed description
    description: String,
    /// Semantic roles for this asset
    roles: Vec<crate::Role>,
    /// Segment location in the file
    location: SegmentLocation,
    /// Reference to the file data
    source_data: OwnedBuffer,
    /// Segment metadata provider
    metadata: Arc<JBPSegmentMetadataProvider>,
}

impl JBPDataAssetProvider {
    /// Create a new data asset provider.
    pub fn new(
        key: String,
        title: String,
        description: String,
        roles: Vec<crate::Role>,
        location: SegmentLocation,
        source_data: OwnedBuffer,
        metadata: Arc<JBPSegmentMetadataProvider>,
    ) -> Self {
        Self {
            key,
            title,
            description,
            roles,
            location,
            source_data,
            metadata,
        }
    }
}

impl AssetMetadata for JBPDataAssetProvider {
    fn key(&self) -> &str {
        &self.key
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn media_type(&self) -> &str {
        "application/octet-stream"
    }

    fn roles(&self) -> &[crate::Role] {
        &self.roles
    }

    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        let start = self.location.data_offset as usize;
        let end = start + self.location.data_length as usize;

        if end > self.source_data.len() {
            return Err(CodecError::Decode(format!(
                "DES segment data extends beyond file: offset {} + length {} > file size {}",
                start,
                self.location.data_length,
                self.source_data.len()
            ))
            .into());
        }

        Ok(self.source_data.try_slice(start..end)?.to_bytes()?)
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

impl DataAssetProvider for JBPDataAssetProvider {
    fn mime_type(&self) -> &str {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{FieldDefinition, FieldType, SizeSpec, StructureDefinition};

    // Asset key generation tests
    #[test]
    fn generate_asset_key_image() {
        assert_eq!(generate_asset_key(SegmentType::Image, 0), "image:0");
        assert_eq!(generate_asset_key(SegmentType::Image, 5), "image:5");
        assert_eq!(generate_asset_key(SegmentType::Image, 999), "image:999");
    }

    #[test]
    fn generate_asset_key_graphic() {
        assert_eq!(generate_asset_key(SegmentType::Graphic, 0), "graphic:0");
        assert_eq!(generate_asset_key(SegmentType::Graphic, 3), "graphic:3");
    }

    #[test]
    fn generate_asset_key_text() {
        assert_eq!(generate_asset_key(SegmentType::Text, 0), "text:0");
        assert_eq!(generate_asset_key(SegmentType::Text, 1), "text:1");
    }

    #[test]
    fn generate_asset_key_des() {
        assert_eq!(generate_asset_key(SegmentType::DataExtension, 0), "des:0");
        assert_eq!(generate_asset_key(SegmentType::DataExtension, 2), "des:2");
    }

    #[test]
    fn generate_asset_key_res() {
        assert_eq!(
            generate_asset_key(SegmentType::ReservedExtension, 0),
            "res:0"
        );
        assert_eq!(
            generate_asset_key(SegmentType::ReservedExtension, 1),
            "res:1"
        );
    }

    #[test]
    fn parse_asset_key_image() {
        assert_eq!(parse_asset_key("image:0"), Some((SegmentType::Image, 0)));
        assert_eq!(parse_asset_key("image:5"), Some((SegmentType::Image, 5)));
        assert_eq!(
            parse_asset_key("image:999"),
            Some((SegmentType::Image, 999))
        );
    }

    #[test]
    fn parse_asset_key_graphic() {
        assert_eq!(
            parse_asset_key("graphic:0"),
            Some((SegmentType::Graphic, 0))
        );
        assert_eq!(
            parse_asset_key("graphic:3"),
            Some((SegmentType::Graphic, 3))
        );
    }

    #[test]
    fn parse_asset_key_text() {
        assert_eq!(parse_asset_key("text:0"), Some((SegmentType::Text, 0)));
        assert_eq!(parse_asset_key("text:1"), Some((SegmentType::Text, 1)));
    }

    #[test]
    fn parse_asset_key_des() {
        assert_eq!(
            parse_asset_key("des:0"),
            Some((SegmentType::DataExtension, 0))
        );
        assert_eq!(
            parse_asset_key("des:2"),
            Some((SegmentType::DataExtension, 2))
        );
    }

    #[test]
    fn parse_asset_key_res() {
        assert_eq!(
            parse_asset_key("res:0"),
            Some((SegmentType::ReservedExtension, 0))
        );
        assert_eq!(
            parse_asset_key("res:1"),
            Some((SegmentType::ReservedExtension, 1))
        );
    }

    #[test]
    fn parse_asset_key_invalid_format() {
        // No colon separator
        assert_eq!(parse_asset_key("image"), None);

        // Invalid type prefix
        assert_eq!(parse_asset_key("unknown:0"), None);
        assert_eq!(parse_asset_key("img:0"), None);

        // Invalid index
        assert_eq!(parse_asset_key("image:abc"), None);
        assert_eq!(parse_asset_key("image:-1"), None);
        assert_eq!(parse_asset_key("image:"), None);

        // Old format no longer recognized
        assert_eq!(parse_asset_key("image_segment_0"), None);

        // Empty string
        assert_eq!(parse_asset_key(""), None);
    }

    #[test]
    fn parse_asset_key_roundtrip() {
        // Test that generate -> parse produces the same values
        for segment_type in [
            SegmentType::Image,
            SegmentType::Graphic,
            SegmentType::Text,
            SegmentType::DataExtension,
            SegmentType::ReservedExtension,
        ] {
            for index in [0, 1, 5, 10, 100, 999] {
                let key = generate_asset_key(segment_type, index);
                let parsed = parse_asset_key(&key);
                assert_eq!(
                    parsed,
                    Some((segment_type, index)),
                    "Roundtrip failed for {:?} index {}",
                    segment_type,
                    index
                );
            }
        }
    }

    /// Create a simple test structure definition for segment subheaders.
    fn create_test_definition() -> Arc<StructureDefinition> {
        Arc::new(
            StructureDefinition::new("TestSubheader")
                .with_field(
                    FieldDefinition::new("ID", FieldType::String)
                        .with_size(SizeSpec::Fixed(10))
                        .with_doc("Segment identifier"),
                )
                .with_field(
                    FieldDefinition::new("TITLE", FieldType::String)
                        .with_size(SizeSpec::Fixed(20))
                        .with_doc("Segment title"),
                ),
        )
    }

    /// Create test data: subheader (30 bytes) + segment data
    fn create_test_file_data(segment_data: &[u8]) -> OwnedBuffer {
        let mut data = Vec::new();
        // Subheader: ID (10 bytes) + TITLE (20 bytes) = 30 bytes
        data.extend_from_slice(b"IMG_00001 Test Image Title    ");
        // Segment data
        data.extend_from_slice(segment_data);
        OwnedBuffer::from_vec(data)
    }

    fn create_test_metadata(
        definition: Arc<StructureDefinition>,
    ) -> Arc<JBPSegmentMetadataProvider> {
        let raw_bytes = OwnedBuffer::from_vec(b"IMG_00001 Test Image Title    ".to_vec());
        Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition, raw_bytes,
        ))
    }

    /// Create a test structure registry.
    fn create_test_registry() -> Arc<StructureRegistry> {
        Arc::new(StructureRegistry::new())
    }

    /// Get the default test format.
    fn test_format() -> NitfFormat {
        NitfFormat::Nitf21
    }

    /// Create a valid NITF image segment for testing.
    /// Returns (file_data, subheader_length, image_data_length)
    fn create_valid_image_segment() -> (OwnedBuffer, u64, u64) {
        build_image_segment(&ImageSegmentSpec::default(), vec![0u8; 64 * 64])
    }

    /// Image subheader fields the segment builder varies.
    struct ImageSegmentSpec {
        ic: &'static [u8; 2],
        imode: u8,
        nbands: u32,
        nrows: u32,
        ncols: u32,
        nbpr: u32,
        nbpc: u32,
        nppbh: u32,
        nppbv: u32,
    }

    impl Default for ImageSegmentSpec {
        /// 64x64, one block, one 8-bit band, IC=NC, IMODE=B.
        fn default() -> Self {
            Self {
                ic: b"NC",
                imode: b'B',
                nbands: 1,
                nrows: 64,
                ncols: 64,
                nbpr: 1,
                nbpc: 1,
                nppbh: 64,
                nppbv: 64,
            }
        }
    }

    /// Build an 8-bit INT image segment (subheader + `image_data`).
    /// Returns (file_data, subheader_length, image_data_length)
    fn build_image_segment(
        spec: &ImageSegmentSpec,
        image_data: Vec<u8>,
    ) -> (OwnedBuffer, u64, u64) {
        let mut subheader = Vec::new();

        // IM (2) - Image segment marker
        subheader.extend_from_slice(b"IM");

        // IID1 (10) - Image identifier 1
        subheader.extend_from_slice(b"TestImg01 ");

        // IDATIM (14) - Image date and time
        subheader.extend_from_slice(b"20240101120000");

        // TGTID (17) - Target identifier
        subheader.extend_from_slice(&[b' '; 17]);

        // IID2 (80) - Image identifier 2
        subheader.extend_from_slice(&[b' '; 80]);

        // Security fields (167 bytes total)
        subheader.push(b'U'); // ISCLAS (1)
        subheader.extend_from_slice(&[b' '; 2]); // ISCLSY (2)
        subheader.extend_from_slice(&[b' '; 11]); // ISCODE (11)
        subheader.extend_from_slice(&[b' '; 2]); // ISCTLH (2)
        subheader.extend_from_slice(&[b' '; 20]); // ISREL (20)
        subheader.extend_from_slice(&[b' '; 2]); // ISDCTP (2)
        subheader.extend_from_slice(&[b' '; 8]); // ISDCDT (8)
        subheader.extend_from_slice(&[b' '; 4]); // ISDCXM (4)
        subheader.push(b' '); // ISDG (1)
        subheader.extend_from_slice(&[b' '; 8]); // ISDGDT (8)
        subheader.extend_from_slice(&[b' '; 43]); // ISCLTX (43)
        subheader.push(b' '); // ISCATP (1)
        subheader.extend_from_slice(&[b' '; 40]); // ISCAUT (40)
        subheader.push(b' '); // ISCRSN (1)
        subheader.extend_from_slice(&[b' '; 8]); // ISSRDT (8)
        subheader.extend_from_slice(&[b' '; 15]); // ISCTLN (15)

        // ENCRYP (1)
        subheader.push(b'0');

        // ISORCE (42)
        subheader.extend_from_slice(&[b' '; 42]);

        // NROWS (8), NCOLS (8)
        subheader.extend_from_slice(format!("{:08}", spec.nrows).as_bytes());
        subheader.extend_from_slice(format!("{:08}", spec.ncols).as_bytes());

        // PVTYPE (3)
        subheader.extend_from_slice(b"INT");

        // IREP (8)
        subheader.extend_from_slice(if spec.nbands == 1 {
            b"MONO    "
        } else {
            b"MULTI   "
        });

        // ICAT (8)
        subheader.extend_from_slice(b"VIS     ");

        // ABPP (2) - 8 bits
        subheader.extend_from_slice(b"08");

        // PJUST (1)
        subheader.push(b'R');

        // ICORDS (1) - Using blank to skip IGEOLO
        subheader.push(b' ');

        // NICOM (1) - No comments
        subheader.push(b'0');

        // IC (2), plus COMRAT (4) unless IC is NC or NM
        subheader.extend_from_slice(spec.ic);
        if spec.ic != b"NC" && spec.ic != b"NM" {
            subheader.extend_from_slice(&[b' '; 4]);
        }

        // NBANDS (1)
        subheader.extend_from_slice(spec.nbands.to_string().as_bytes());

        // Band info per band
        for _ in 0..spec.nbands {
            // IREPBAND (2)
            subheader.extend_from_slice(if spec.nbands == 1 { b"M " } else { b"  " });
            subheader.extend_from_slice(&[b' '; 6]); // ISUBCAT (6)
            subheader.push(b'N'); // IFC (1)
            subheader.extend_from_slice(&[b' '; 3]); // IMFLT (3)
            subheader.push(b'0'); // NLUTS (1) - No LUTs
        }

        // ISYNC (1)
        subheader.push(b'0');

        // IMODE (1)
        subheader.push(spec.imode);

        // NBPR (4), NBPC (4), NPPBH (4), NPPBV (4)
        for v in [spec.nbpr, spec.nbpc, spec.nppbh, spec.nppbv] {
            subheader.extend_from_slice(format!("{:04}", v).as_bytes());
        }

        // NBPP (2) - 8 bits per pixel
        subheader.extend_from_slice(b"08");

        // IDLVL (3)
        subheader.extend_from_slice(b"001");

        // IALVL (3)
        subheader.extend_from_slice(b"000");

        // ILOC (10)
        subheader.extend_from_slice(b"0000000000");

        // IMAG (4)
        subheader.extend_from_slice(b"1.0 ");

        // UDIDL (5) - No user defined data
        subheader.extend_from_slice(b"00000");

        // IXSHDL (5) - No extended subheader data
        subheader.extend_from_slice(b"00000");

        let subheader_len = subheader.len() as u64;

        let image_data_len = image_data.len() as u64;

        let mut file_data = subheader;
        file_data.extend_from_slice(&image_data);

        (
            OwnedBuffer::from_vec(file_data),
            subheader_len,
            image_data_len,
        )
    }

    // JBPImageAssetProvider tests
    #[test]
    fn image_provider_key() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        assert_eq!(provider.key(), "image:0");
    }

    #[test]
    fn image_provider_title() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        assert_eq!(provider.title(), "Test Image");
    }

    #[test]
    fn image_provider_description() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        assert_eq!(provider.description(), "A test image segment");
    }

    #[test]
    fn image_provider_media_type() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        assert_eq!(provider.media_type(), "application/vnd.nitf.image");
    }

    #[test]
    fn image_provider_roles() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA, crate::Role::THUMBNAIL],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        assert_eq!(provider.roles(), &["data", "thumbnail"]);
    }

    #[test]
    fn image_provider_asset_type() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let _provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();
    }

    #[test]
    fn image_provider_raw_asset() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data.clone(),
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        let raw = provider.raw_asset().unwrap();
        // Image data is 64x64 = 4096 bytes of zeros
        assert_eq!(raw.len(), 64 * 64);
        assert!(raw.iter().all(|&b| b == 0));
    }

    #[test]
    fn image_provider_raw_asset_out_of_bounds() {
        let (file_data, subheader_len, _image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        // Location claims more data than exists
        let location = SegmentLocation::new(0, subheader_len, subheader_len, 100000);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        let result = provider.raw_asset();
        assert!(result.is_err());
    }

    #[test]
    fn image_provider_decoder_out_of_bounds() {
        let (file_data, subheader_len, _image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        // Location claims more data than exists — triggers bounds check in image_data()
        let location = SegmentLocation::new(0, subheader_len, subheader_len, 100000);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        // Calling has_block triggers decoder() -> image_data() which should return Err, not panic
        assert!(provider.has_block(0, 0, 0).is_err());
    }

    #[test]
    fn image_provider_metadata() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        let meta = provider.metadata();
        let dict = meta.entries(None);
        assert!(dict.contains_key("ID"));
        assert!(dict.contains_key("TITLE"));
    }

    // Masked NC (IC=NM) with a pad-pixel mask only (BMRLNTH=0): the blocks
    // follow the mask table at IMDATOFF in the unmasked layout.

    /// 8x8 image, 4x4 blocks (2x2 grid), 2 bands, every pixel distinct.
    fn pad_only_mask_spec(imode: u8) -> ImageSegmentSpec {
        ImageSegmentSpec {
            ic: b"NM",
            imode,
            nbands: 2,
            nrows: 8,
            ncols: 8,
            nbpr: 2,
            nbpc: 2,
            nppbh: 4,
            nppbv: 4,
        }
    }

    fn pad_only_mask_pixel(band: u32, row: u32, col: u32) -> u8 {
        (band * 64 + row * 8 + col) as u8
    }

    /// Image data for [`pad_only_mask_spec`]: a mask table with BMRLNTH=0,
    /// TMRLNTH=4 and an 8-bit pad code, then the pixels laid out per IMODE.
    /// `imdatoff` overrides the computed IMDATOFF.
    fn pad_only_mask_image_data(spec: &ImageSegmentSpec, imdatoff: Option<u32>) -> Vec<u8> {
        let blocks = spec.nbpr * spec.nbpc;
        let records = if spec.imode == b'S' {
            blocks * spec.nbands
        } else {
            blocks
        };
        // IMDATOFF(4) + BMRLNTH(2) + TMRLNTH(2) + TPXCDLNTH(2) + TPXCD(1) + TMR records
        let header_len = 11 + 4 * records;

        let mut data = Vec::new();
        data.extend_from_slice(&imdatoff.unwrap_or(header_len).to_be_bytes());
        data.extend_from_slice(&0u16.to_be_bytes()); // BMRLNTH: no block mask
        data.extend_from_slice(&4u16.to_be_bytes()); // TMRLNTH
        data.extend_from_slice(&8u16.to_be_bytes()); // TPXCDLNTH
        data.push(0xFF); // TPXCD
        for _ in 0..records {
            data.extend_from_slice(&0xFFFF_FFFFu32.to_be_bytes()); // no pad pixels
        }

        let px = |b, br: u32, bc: u32, r: u32, c: u32| {
            pad_only_mask_pixel(b, br * spec.nppbv + r, bc * spec.nppbh + c)
        };
        let block_grid =
            || (0..spec.nbpc).flat_map(move |br| (0..spec.nbpr).map(move |bc| (br, bc)));
        let (bands, rows, cols) = (0..spec.nbands, 0..spec.nppbv, 0..spec.nppbh);
        match spec.imode {
            b'B' => {
                for (br, bc) in block_grid() {
                    for b in bands.clone() {
                        for r in rows.clone() {
                            data.extend(cols.clone().map(|c| px(b, br, bc, r, c)));
                        }
                    }
                }
            }
            b'P' => {
                for (br, bc) in block_grid() {
                    for r in rows.clone() {
                        for c in cols.clone() {
                            data.extend(bands.clone().map(|b| px(b, br, bc, r, c)));
                        }
                    }
                }
            }
            b'R' => {
                for (br, bc) in block_grid() {
                    for r in rows.clone() {
                        for b in bands.clone() {
                            data.extend(cols.clone().map(|c| px(b, br, bc, r, c)));
                        }
                    }
                }
            }
            b'S' => {
                for b in bands.clone() {
                    for (br, bc) in block_grid() {
                        for r in rows.clone() {
                            data.extend(cols.clone().map(|c| px(b, br, bc, r, c)));
                        }
                    }
                }
            }
            _ => unreachable!("test IMODE"),
        }
        assert_eq!(data.len() as u32, header_len + 8 * 8 * 2);
        data
    }

    fn pad_only_mask_provider(imode: u8, imdatoff: Option<u32>) -> JBPImageAssetProvider {
        let spec = pad_only_mask_spec(imode);
        let image_data = pad_only_mask_image_data(&spec, imdatoff);
        let (file_data, subheader_len, image_data_len) = build_image_segment(&spec, image_data);
        let metadata = create_test_metadata(create_test_definition());
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            create_test_registry(),
            test_format(),
        )
        .unwrap()
    }

    fn assert_pad_only_mask_blocks(imode: u8) {
        let provider = pad_only_mask_provider(imode, None);
        for br in 0..2 {
            for bc in 0..2 {
                assert!(provider.has_block(br, bc, 0).unwrap());
                let (bytes, shape) = provider
                    .get_block(br, bc, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [2, 4, 4]);
                let expected: Vec<u8> = (0..2)
                    .flat_map(|b| {
                        (0..4).flat_map(move |r| {
                            (0..4).map(move |c| pad_only_mask_pixel(b, br * 4 + r, bc * 4 + c))
                        })
                    })
                    .collect();
                assert_eq!(
                    bytes, expected,
                    "IMODE {} block ({br}, {bc})",
                    imode as char
                );
            }
        }
    }

    #[test]
    fn pad_only_mask_imode_b_reads_pixels_after_imdatoff() {
        assert_pad_only_mask_blocks(b'B');
    }

    #[test]
    fn pad_only_mask_imode_p_reads_pixels_after_imdatoff() {
        assert_pad_only_mask_blocks(b'P');
    }

    #[test]
    fn pad_only_mask_imode_r_reads_pixels_after_imdatoff() {
        assert_pad_only_mask_blocks(b'R');
    }

    #[test]
    fn pad_only_mask_imode_s_reads_pixels_after_imdatoff() {
        assert_pad_only_mask_blocks(b'S');
    }

    #[test]
    fn pad_only_mask_imdatoff_beyond_data_is_an_error() {
        let provider = pad_only_mask_provider(b'B', Some(1_000_000));
        assert!(provider.get_block(0, 0, 0, None).is_err());
    }

    // Masked NC (IC=NM), IMODE=S, with a block table: one record per band per
    // block, band-major (JBP §5.13.4.6), so a block's band planes need not be
    // contiguous and each band can be masked on its own.

    /// Pad pixel code of [`imode_s_block_mask_provider`].
    const IMODE_S_PAD: u8 = 0xEE;
    /// (band, block index) left out of [`imode_s_block_mask_provider`]'s data.
    const IMODE_S_MASKED: (u32, u32) = (1, 1);

    /// 8x8, 3 bands, 4x4 blocks (2x2 grid), every pixel distinct
    /// ([`pad_only_mask_pixel`]). Band planes are stored in reverse (band, block)
    /// order, and band 1 of block (0, 1) is not stored at all.
    fn imode_s_block_mask_provider() -> JBPImageAssetProvider {
        let spec = ImageSegmentSpec {
            nbands: 3,
            ..pad_only_mask_spec(b'S')
        };
        let blocks = spec.nbpr * spec.nbpc;
        let records = blocks * spec.nbands;
        // IMDATOFF(4) + BMRLNTH(2) + TMRLNTH(2) + TPXCDLNTH(2) + TPXCD(1) + BMR records
        let header_len = 11 + 4 * records;

        let mut planes = Vec::new();
        let mut offsets = vec![0xFFFF_FFFFu32; records as usize];
        for band in (0..spec.nbands).rev() {
            for block in (0..blocks).rev() {
                if (band, block) == IMODE_S_MASKED {
                    continue;
                }
                offsets[(band * blocks + block) as usize] = planes.len() as u32;
                let (br, bc) = (block / spec.nbpr, block % spec.nbpr);
                for r in 0..spec.nppbv {
                    planes.extend((0..spec.nppbh).map(|c| {
                        pad_only_mask_pixel(band, br * spec.nppbv + r, bc * spec.nppbh + c)
                    }));
                }
            }
        }

        let mut data = Vec::new();
        data.extend_from_slice(&header_len.to_be_bytes()); // IMDATOFF
        data.extend_from_slice(&4u16.to_be_bytes()); // BMRLNTH
        data.extend_from_slice(&0u16.to_be_bytes()); // TMRLNTH: no pad pixel mask
        data.extend_from_slice(&8u16.to_be_bytes()); // TPXCDLNTH
        data.push(IMODE_S_PAD); // TPXCD
        for offset in offsets {
            data.extend_from_slice(&offset.to_be_bytes());
        }
        assert_eq!(data.len() as u32, header_len);
        data.extend_from_slice(&planes);

        let (file_data, subheader_len, image_data_len) = build_image_segment(&spec, data);
        let metadata = create_test_metadata(create_test_definition());
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            create_test_registry(),
            test_format(),
        )
        .unwrap()
    }

    /// Expected 4x4 plane of `band` in block (`br`, `bc`) of the IMODE=S fixture.
    fn imode_s_expected_plane(band: u32, br: u32, bc: u32) -> Vec<u8> {
        if (band, br * 2 + bc) == IMODE_S_MASKED {
            return vec![IMODE_S_PAD; 16];
        }
        (0..4)
            .flat_map(|r| (0..4).map(move |c| pad_only_mask_pixel(band, br * 4 + r, bc * 4 + c)))
            .collect()
    }

    #[test]
    fn masked_imode_s_reads_each_band_at_its_own_offset() {
        let provider = imode_s_block_mask_provider();
        for br in 0..2 {
            for bc in 0..2 {
                assert!(provider.has_block(br, bc, 0).unwrap());
                let (bytes, shape) = provider
                    .get_block(br, bc, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [3, 4, 4]);
                let expected: Vec<u8> = (0..3)
                    .flat_map(|b| imode_s_expected_plane(b, br, bc))
                    .collect();
                assert_eq!(bytes, expected, "block ({br}, {bc})");
            }
        }
    }

    #[test]
    fn masked_imode_s_band_subset_returns_the_selected_planes() {
        let provider = imode_s_block_mask_provider();
        for bands in [vec![2u32], vec![1], vec![2, 0], vec![1, 2]] {
            for br in 0..2 {
                for bc in 0..2 {
                    let (bytes, shape) = provider
                        .get_block(br, bc, 0, Some(&bands))
                        .unwrap()
                        .into_test_parts();
                    assert_eq!(shape, [bands.len() as u32, 4, 4]);
                    let expected: Vec<u8> = bands
                        .iter()
                        .flat_map(|&b| imode_s_expected_plane(b, br, bc))
                        .collect();
                    assert_eq!(bytes, expected, "bands {bands:?} block ({br}, {bc})");
                }
            }
        }
    }

    #[test]
    fn masked_imode_s_band_out_of_range_is_an_error() {
        let provider = imode_s_block_mask_provider();
        assert!(provider.get_block(0, 0, 0, Some(&[3])).is_err());
    }

    // Masked JPEG DCT (IC=M3), IMODE=S: one JPEG stream per block per band
    // (MIL-STD-188-198A §4.15.2), each with its own mask record (JBP §5.13.4.6).

    /// Value of every pixel of `band` in block `block` of the M3 IMODE=S fixture.
    #[cfg(feature = "jpeg")]
    fn m3_imode_s_value(band: u32, block: u32) -> u8 {
        (30 + band * 70 + block * 15) as u8
    }

    /// 7x6 (rows x cols), 3 bands, 4x4 blocks (2x2 grid, clipped on the right and
    /// bottom). Each band of each block is a constant full-size 4x4 one-band JPEG
    /// stream; the streams are stored in reverse (band, block) order and band 1 of
    /// block (0, 1) is not stored at all.
    #[cfg(feature = "jpeg")]
    fn m3_imode_s_provider() -> JBPImageAssetProvider {
        let spec = ImageSegmentSpec {
            ic: b"M3",
            imode: b'S',
            nbands: 3,
            nrows: 7,
            ncols: 6,
            nbpr: 2,
            nbpc: 2,
            nppbh: 4,
            nppbv: 4,
        };
        let blocks = spec.nbpr * spec.nbpc;
        let records = blocks * spec.nbands;
        // IMDATOFF(4) + BMRLNTH(2) + TMRLNTH(2) + TPXCDLNTH(2) + TPXCD(1) + BMR records
        let header_len = 11 + 4 * records;

        let mut streams = Vec::new();
        let mut offsets = vec![0xFFFF_FFFFu32; records as usize];
        for band in (0..spec.nbands).rev() {
            for block in (0..blocks).rev() {
                if (band, block) == IMODE_S_MASKED {
                    continue;
                }
                offsets[(band * blocks + block) as usize] = streams.len() as u32;
                let plane = vec![m3_imode_s_value(band, block); 16];
                streams.extend(crate::jpeg::ffi::compress_8bit(&plane, 4, 4, 1, 100).unwrap());
            }
        }

        let mut data = Vec::new();
        data.extend_from_slice(&header_len.to_be_bytes()); // IMDATOFF
        data.extend_from_slice(&4u16.to_be_bytes()); // BMRLNTH
        data.extend_from_slice(&0u16.to_be_bytes()); // TMRLNTH: no pad pixel mask
        data.extend_from_slice(&8u16.to_be_bytes()); // TPXCDLNTH
        data.push(IMODE_S_PAD); // TPXCD
        for offset in offsets {
            data.extend_from_slice(&offset.to_be_bytes());
        }
        assert_eq!(data.len() as u32, header_len);
        data.extend_from_slice(&streams);

        let (file_data, subheader_len, image_data_len) = build_image_segment(&spec, data);
        let metadata = create_test_metadata(create_test_definition());
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            file_data,
            metadata,
            create_test_registry(),
            test_format(),
        )
        .unwrap()
    }

    /// Checks block (`br`, `bc`) of [`m3_imode_s_provider`] read with `bands`.
    #[cfg(feature = "jpeg")]
    fn assert_m3_imode_s_block(provider: &JBPImageAssetProvider, br: u32, bc: u32, bands: &[u32]) {
        let (rows, cols) = (if br == 0 { 4 } else { 3 }, if bc == 0 { 4 } else { 2 });
        let request = (!bands.is_empty()).then_some(bands);
        let (bytes, shape) = provider
            .get_block(br, bc, 0, request)
            .unwrap()
            .into_test_parts();
        let selected: Vec<u32> = if bands.is_empty() {
            vec![0, 1, 2]
        } else {
            bands.to_vec()
        };
        assert_eq!(shape, [selected.len() as u32, rows, cols]);
        let plane = (rows * cols) as usize;
        for (got, &band) in bytes.chunks_exact(plane).zip(&selected) {
            let block = br * 2 + bc;
            if (band, block) == IMODE_S_MASKED {
                assert!(
                    got.iter().all(|&p| p == IMODE_S_PAD),
                    "band {band} block {block}"
                );
            } else {
                let want = m3_imode_s_value(band, block);
                assert!(
                    got.iter().all(|&p| p.abs_diff(want) <= 1),
                    "band {band} block {block}: {got:?}, want {want}"
                );
            }
        }
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn masked_m3_imode_s_reads_each_band_at_its_own_offset() {
        let provider = m3_imode_s_provider();
        for br in 0..2 {
            for bc in 0..2 {
                assert!(provider.has_block(br, bc, 0).unwrap());
                assert_m3_imode_s_block(&provider, br, bc, &[]);
            }
        }
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn masked_m3_imode_s_band_subset_returns_the_selected_bands() {
        let provider = m3_imode_s_provider();
        for bands in [vec![2u32], vec![1], vec![2, 0], vec![1, 2]] {
            for br in 0..2 {
                for bc in 0..2 {
                    assert_m3_imode_s_block(&provider, br, bc, &bands);
                }
            }
        }
    }

    // Remote-backing tests: the slice-first conversion must work over a `Remote`
    // `OwnedBuffer` (never tripping the full-buffer `as_bytes()` guard) and must
    // never fetch the whole file.

    /// Shared `(offset, len)` fetch log produced by the fake reader.
    type FetchLog = Arc<std::sync::Mutex<Vec<(u64, usize)>>>;

    /// Build a `Remote` `OwnedBuffer` over `data` (no eager header prefetch),
    /// returning it plus a handle to the fake reader's `(offset, len)` fetch log.
    fn make_remote_buffer(data: &[u8]) -> (OwnedBuffer, FetchLog) {
        use crate::remote::{FakeReader, HeaderAwarePolicy, RangeFetcher};
        let reader = FakeReader::new(data.to_vec());
        let log = reader.log_handle();
        let fetcher =
            RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
        (OwnedBuffer::from_remote(fetcher), log)
    }

    #[test]
    fn image_provider_raw_asset_over_remote() {
        let (file_data, subheader_len, image_data_len) = create_valid_image_segment();
        let file_bytes = file_data.as_bytes().to_vec();
        let file_len = file_bytes.len();
        let (remote, log) = make_remote_buffer(&file_bytes);

        let definition = create_test_definition();
        let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
            definition,
            OwnedBuffer::from_vec(file_bytes[..subheader_len as usize].to_vec()),
        ));
        let location = SegmentLocation::new(0, subheader_len, subheader_len, image_data_len);
        let registry = create_test_registry();

        let provider = JBPImageAssetProvider::new(
            "image:0".to_string(),
            "Test Image".to_string(),
            "A test image segment".to_string(),
            vec![crate::Role::DATA],
            location,
            remote,
            metadata,
            registry,
            test_format(),
        )
        .unwrap();

        // raw_asset() must slice-first (not trip the guard) and return the pixels.
        let raw = provider.raw_asset().unwrap();
        assert_eq!(raw.len(), 64 * 64);
        assert!(raw.iter().all(|&b| b == 0));

        // Metadata access over the remote source works too.
        assert_eq!(provider.num_rows(), 64);
        assert_eq!(provider.num_columns(), 64);

        // The whole file was never pulled in a single fetch.
        let fetches = log.lock().unwrap();
        assert!(
            fetches.iter().all(|&(_, len)| len < file_len),
            "a fetch covered the whole file: {:?}",
            *fetches
        );
    }

    #[test]
    fn text_provider_raw_asset_over_remote() {
        let segment_data = b"remote text segment content";
        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(b"IMG_00001 Test Image Title    "); // 30-byte subheader
        file_bytes.extend_from_slice(segment_data);
        let file_len = file_bytes.len();
        let (remote, log) = make_remote_buffer(&file_bytes);

        let definition = create_test_definition();
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            remote,
            metadata,
            "STA".to_string(),
        );

        assert_eq!(&provider.raw_asset().unwrap()[..], segment_data);
        let fetches = log.lock().unwrap();
        assert!(fetches.iter().all(|&(_, len)| len < file_len));
    }

    #[test]
    fn data_provider_raw_asset_over_remote() {
        let segment_data = b"<xml>remote DES data</xml>";
        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(b"IMG_00001 Test Image Title    "); // 30-byte subheader
        file_bytes.extend_from_slice(segment_data);
        let file_len = file_bytes.len();
        let (remote, log) = make_remote_buffer(&file_bytes);

        let definition = create_test_definition();
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPDataAssetProvider::new(
            "des:0".to_string(),
            "Test DES".to_string(),
            "A test DES segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            remote,
            metadata,
        );

        assert_eq!(&provider.raw_asset().unwrap()[..], segment_data);
        let fetches = log.lock().unwrap();
        assert!(fetches.iter().all(|&(_, len)| len < file_len));
    }

    // JBPTextAssetProvider tests
    #[test]
    fn text_provider_media_type() {
        let definition = create_test_definition();
        let segment_data = b"This is some text content";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );

        assert_eq!(provider.media_type(), "text/plain; charset=us-ascii");
    }

    #[test]
    fn text_provider_asset_type() {
        let definition = create_test_definition();
        let segment_data = b"This is some text content";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let _provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );
    }

    #[test]
    fn text_provider_raw_asset() {
        let definition = create_test_definition();
        let segment_data = b"This is some text content";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );

        let raw = provider.raw_asset().unwrap();
        assert_eq!(&raw[..], segment_data);
    }

    #[test]
    fn text_provider_media_type_u8s() {
        let definition = create_test_definition();
        let segment_data = "Hello UTF-8 world! 你好".as_bytes();
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "U8S".to_string(),
        );

        assert_eq!(provider.media_type(), "text/plain; charset=utf-8");
    }

    #[test]
    fn text_provider_media_type_ut1() {
        let definition = create_test_definition();
        let segment_data = b"Hello ECS world";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "UT1".to_string(),
        );

        assert_eq!(provider.media_type(), "text/plain; charset=iso-8859-1");
    }

    #[test]
    fn text_provider_media_type_mtf() {
        let definition = create_test_definition();
        let segment_data = b"MTF message text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "MTF".to_string(),
        );

        assert_eq!(provider.media_type(), "text/plain");
    }

    #[test]
    fn text_provider_media_type_unknown() {
        let definition = create_test_definition();
        let segment_data = b"Unknown format text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "XYZ".to_string(),
        );

        assert_eq!(provider.media_type(), "text/plain");
    }

    #[test]
    fn text_provider_encoding_sta() {
        let definition = create_test_definition();
        let segment_data = b"ASCII text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );

        assert_eq!(provider.encoding(), "ASCII");
    }

    #[test]
    fn text_provider_encoding_u8s() {
        let definition = create_test_definition();
        let segment_data = b"UTF-8 text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "U8S".to_string(),
        );

        assert_eq!(provider.encoding(), "UTF-8");
    }

    #[test]
    fn text_provider_encoding_ut1() {
        let definition = create_test_definition();
        let segment_data = b"ECS text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "UT1".to_string(),
        );

        assert_eq!(provider.encoding(), "ECS");
    }

    #[test]
    fn text_provider_encoding_mtf() {
        let definition = create_test_definition();
        let segment_data = b"MTF text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "MTF".to_string(),
        );

        assert_eq!(provider.encoding(), "MTF");
    }

    #[test]
    fn text_provider_encoding_unknown() {
        let definition = create_test_definition();
        let segment_data = b"Unknown text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "XYZ".to_string(),
        );

        assert_eq!(provider.encoding(), "UNKNOWN");
    }

    #[test]
    fn text_provider_format() {
        let definition = create_test_definition();
        let segment_data = b"Some text";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "U8S".to_string(),
        );

        assert_eq!(provider.format(), "U8S");
    }

    #[test]
    fn text_provider_text_decodes_ascii() {
        let definition = create_test_definition();
        let segment_data = b"Hello World";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );

        let text = provider.text().unwrap();
        assert_eq!(text, "Hello World");
    }

    #[test]
    fn text_provider_text_decodes_utf8() {
        let definition = create_test_definition();
        let segment_data = "Hello 世界".as_bytes();
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "U8S".to_string(),
        );

        let text = provider.text().unwrap();
        assert_eq!(text, "Hello 世界");
    }

    #[test]
    fn text_provider_text_normalizes_crlf() {
        let definition = create_test_definition();
        let segment_data = b"Line1\r\nLine2\r\nLine3";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPTextAssetProvider::new(
            "text:0".to_string(),
            "Test Text".to_string(),
            "A test text segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
            "STA".to_string(),
        );

        let text = provider.text().unwrap();
        // On Unix, CR/LF should be normalized to LF
        #[cfg(not(windows))]
        assert_eq!(text, "Line1\nLine2\nLine3");
        // On Windows, CR/LF should be preserved
        #[cfg(windows)]
        assert_eq!(text, "Line1\r\nLine2\r\nLine3");
    }

    // JBPGraphicsAssetProvider tests
    #[test]
    fn graphics_provider_media_type() {
        let definition = create_test_definition();
        let segment_data = b"CGM graphics data";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPGraphicsAssetProvider::new(
            "graphic:0".to_string(),
            "Test Graphic".to_string(),
            "A test graphic segment".to_string(),
            vec![crate::Role::new("annotation")],
            location,
            file_data,
            metadata,
        );

        assert_eq!(provider.media_type(), "image/cgm");
    }

    #[test]
    fn graphics_provider_asset_type() {
        let definition = create_test_definition();
        let segment_data = b"CGM graphics data";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let _provider = JBPGraphicsAssetProvider::new(
            "graphic:0".to_string(),
            "Test Graphic".to_string(),
            "A test graphic segment".to_string(),
            vec![crate::Role::new("annotation")],
            location,
            file_data,
            metadata,
        );
    }

    #[test]
    fn graphics_provider_raw_asset() {
        let definition = create_test_definition();
        let segment_data = b"CGM graphics data";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPGraphicsAssetProvider::new(
            "graphic:0".to_string(),
            "Test Graphic".to_string(),
            "A test graphic segment".to_string(),
            vec![crate::Role::new("annotation")],
            location,
            file_data,
            metadata,
        );

        let raw = provider.raw_asset().unwrap();
        assert_eq!(&raw[..], segment_data);
    }

    // JBPDataAssetProvider tests
    #[test]
    fn data_provider_media_type() {
        let definition = create_test_definition();
        let segment_data = b"<xml>DES data</xml>";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPDataAssetProvider::new(
            "des:0".to_string(),
            "Test DES".to_string(),
            "A test DES segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
        );

        assert_eq!(provider.media_type(), "application/octet-stream");
    }

    #[test]
    fn data_provider_asset_type() {
        let definition = create_test_definition();
        let segment_data = b"<xml>DES data</xml>";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let _provider = JBPDataAssetProvider::new(
            "des:0".to_string(),
            "Test DES".to_string(),
            "A test DES segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
        );
    }

    #[test]
    fn data_provider_raw_asset() {
        let definition = create_test_definition();
        let segment_data = b"<xml>DES data</xml>";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        let location = SegmentLocation::new(0, 30, 30, segment_data.len() as u64);

        let provider = JBPDataAssetProvider::new(
            "des:0".to_string(),
            "Test DES".to_string(),
            "A test DES segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
        );

        let raw = provider.raw_asset().unwrap();
        assert_eq!(&raw[..], segment_data);
    }

    #[test]
    fn data_provider_raw_asset_out_of_bounds() {
        let definition = create_test_definition();
        let segment_data = b"short";
        let file_data = create_test_file_data(segment_data);
        let metadata = create_test_metadata(definition);
        // Location claims more data than exists
        let location = SegmentLocation::new(0, 30, 30, 1000);

        let provider = JBPDataAssetProvider::new(
            "des:0".to_string(),
            "Test DES".to_string(),
            "A test DES segment".to_string(),
            vec![crate::Role::METADATA],
            location,
            file_data,
            metadata,
        );

        let result = provider.raw_asset();
        assert!(result.is_err());
    }

    /// The NITF provider's `read_window` sizes reduced levels from the J2K
    /// codestream's image origin, so it skips a tile that is empty at that level.
    #[cfg(feature = "jpeg2000")]
    #[test]
    fn test_j2k_read_window_skips_tiles_empty_at_reduced_level() {
        use crate::buffered::MemoryImageConfig;
        use crate::buffered::{BufferedImageAssetProvider, BufferedMetadataProvider};
        use crate::j2k::ffi::encode_with_empty_reduced_tiles;
        use crate::j2k::image::assert_reduced_window_is_first_tile_plus_fill;
        use crate::jbp::{JBPDatasetReader, JBPDatasetWriter, NitfFormat};
        use crate::traits::{AssetProvider, DatasetReaderImpl, DatasetWriterImpl};

        // Write a 5x5 IC=C8 NITF with 4x4 blocks, then swap its codestream for one
        // whose image area starts at (1, 1). The writer's own codestream has a
        // zero origin, so splice in the image segment and patch LI and FL.
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("C8"));
        meta.set("J2K_DECOMPOSITION_LEVELS", serde_json::json!(1));
        let config = MemoryImageConfig::new(5, 5).with_block_size(4, 4);
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        provider.set_full_image_bytes(&[0u8; 25]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(provider)),
                "Image",
                "",
                &[crate::Role::DATA],
            )
            .unwrap();
        writer.close().unwrap();
        let mut file = std::fs::read(&path).unwrap();

        // NITF 2.1 file header (MIL-STD-2500C Table A-1): FL at 342 (12), HL at 354
        // (6), NUMI at 360 (3), then LISH001 (6) and LI001 (10).
        assert_eq!(&file[..9], b"NITF02.10");
        assert_eq!(&file[360..363], b"001");
        let li: usize = std::str::from_utf8(&file[369..379])
            .unwrap()
            .parse()
            .unwrap();
        let soc = file
            .windows(4)
            .position(|w| w == [0xFF, 0x4F, 0xFF, 0x51])
            .unwrap();
        assert!(soc + li <= file.len());
        let cs = encode_with_empty_reduced_tiles();
        file.splice(soc..soc + li, cs.iter().copied());
        file[369..379].copy_from_slice(format!("{:010}", cs.len()).as_bytes());
        let fl = file.len();
        file[342..354].copy_from_slice(format!("{fl:012}").as_bytes());

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file)).unwrap();
        let image = reader
            .get_asset("image:0")
            .unwrap()
            .as_image()
            .unwrap()
            .clone();
        assert_eq!(image.num_resolution_levels(), 2);
        assert_reduced_window_is_first_tile_plus_fill(image.as_ref());
    }
}

/// Property-based tests for asset key generation.
///
/// These tests verify the correctness properties for asset key generation
/// and parsing as specified in the design document.
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    /// Strategy to generate valid segment types
    fn segment_type_strategy() -> impl Strategy<Value = SegmentType> {
        prop_oneof![
            Just(SegmentType::Image),
            Just(SegmentType::Graphic),
            Just(SegmentType::Text),
            Just(SegmentType::DataExtension),
            Just(SegmentType::ReservedExtension),
        ]
    }

    /// Property 4: Asset Key Enumeration Completeness
    /// For any NITF file with segment counts (NUMI, NUMS, NUMT, NUMDES, NUMRES),
    /// the `get_asset_keys(None, None)` SHALL return exactly NUMI + NUMS + NUMT + NUMDES + NUMRES keys,
    /// and each key SHALL match the pattern `{type}:{index}`.
    /// **Validates: Requirements 3.1, 3.6**
    ///
    /// Note: Since JBPDatasetReader is not yet implemented, we test the underlying
    /// key generation logic that will be used by get_asset_keys().
    mod prop_4_asset_key_enumeration_completeness {
        use super::*;

        /// Helper function to generate all asset keys for given segment counts.
        /// This simulates what get_asset_keys(None, None) will do.
        fn generate_all_asset_keys(
            numi: usize,
            nums: usize,
            numt: usize,
            numdes: usize,
            numres: usize,
        ) -> Vec<String> {
            let mut keys = Vec::with_capacity(numi + nums + numt + numdes + numres);

            for i in 0..numi {
                keys.push(generate_asset_key(SegmentType::Image, i));
            }
            for i in 0..nums {
                keys.push(generate_asset_key(SegmentType::Graphic, i));
            }
            for i in 0..numt {
                keys.push(generate_asset_key(SegmentType::Text, i));
            }
            for i in 0..numdes {
                keys.push(generate_asset_key(SegmentType::DataExtension, i));
            }
            for i in 0..numres {
                keys.push(generate_asset_key(SegmentType::ReservedExtension, i));
            }

            keys
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            /// Total key count equals sum of all segment counts
            #[test]
            fn total_key_count_equals_segment_sum(
                numi in 0usize..10,
                nums in 0usize..10,
                numt in 0usize..10,
                numdes in 0usize..10,
                numres in 0usize..10,
            ) {
                let keys = generate_all_asset_keys(numi, nums, numt, numdes, numres);
                let expected_total = numi + nums + numt + numdes + numres;

                prop_assert_eq!(keys.len(), expected_total,
                    "Expected {} keys, got {}", expected_total, keys.len());
            }

            /// All generated keys match the pattern {type}:{index}
            #[test]
            fn all_keys_match_pattern(
                numi in 0usize..5,
                nums in 0usize..5,
                numt in 0usize..5,
                numdes in 0usize..5,
                numres in 0usize..5,
            ) {
                let keys = generate_all_asset_keys(numi, nums, numt, numdes, numres);

                for key in &keys {
                    prop_assert!(key.contains(':'),
                        "Key '{}' does not contain ':'", key);

                    // Verify key can be parsed back
                    let parsed = parse_asset_key(key);
                    prop_assert!(parsed.is_some(),
                        "Key '{}' could not be parsed", key);
                }
            }

            /// All generated keys are unique
            #[test]
            fn all_keys_unique(
                numi in 0usize..5,
                nums in 0usize..5,
                numt in 0usize..5,
                numdes in 0usize..5,
                numres in 0usize..5,
            ) {
                let keys = generate_all_asset_keys(numi, nums, numt, numdes, numres);
                let unique_keys: std::collections::HashSet<_> = keys.iter().collect();

                prop_assert_eq!(keys.len(), unique_keys.len(),
                    "Found duplicate keys");
            }

            /// Image segment keys are correctly counted
            #[test]
            fn image_key_count_correct(numi in 0usize..20) {
                let keys = generate_all_asset_keys(numi, 0, 0, 0, 0);
                let image_keys: Vec<_> = keys.iter()
                    .filter(|k| k.starts_with("image:"))
                    .collect();

                prop_assert_eq!(image_keys.len(), numi,
                    "Expected {} image keys, got {}", numi, image_keys.len());
            }

            /// Graphic segment keys are correctly counted
            #[test]
            fn graphic_key_count_correct(nums in 0usize..20) {
                let keys = generate_all_asset_keys(0, nums, 0, 0, 0);
                let graphic_keys: Vec<_> = keys.iter()
                    .filter(|k| k.starts_with("graphic:"))
                    .collect();

                prop_assert_eq!(graphic_keys.len(), nums,
                    "Expected {} graphic keys, got {}", nums, graphic_keys.len());
            }

            /// Text segment keys are correctly counted
            #[test]
            fn text_key_count_correct(numt in 0usize..20) {
                let keys = generate_all_asset_keys(0, 0, numt, 0, 0);
                let text_keys: Vec<_> = keys.iter()
                    .filter(|k| k.starts_with("text:"))
                    .collect();

                prop_assert_eq!(text_keys.len(), numt,
                    "Expected {} text keys, got {}", numt, text_keys.len());
            }

            /// DES segment keys are correctly counted
            #[test]
            fn des_key_count_correct(numdes in 0usize..20) {
                let keys = generate_all_asset_keys(0, 0, 0, numdes, 0);
                let des_keys: Vec<_> = keys.iter()
                    .filter(|k| k.starts_with("des:"))
                    .collect();

                prop_assert_eq!(des_keys.len(), numdes,
                    "Expected {} DES keys, got {}", numdes, des_keys.len());
            }

            /// RES segment keys are correctly counted
            #[test]
            fn res_key_count_correct(numres in 0usize..20) {
                let keys = generate_all_asset_keys(0, 0, 0, 0, numres);
                let res_keys: Vec<_> = keys.iter()
                    .filter(|k| k.starts_with("res:"))
                    .collect();

                prop_assert_eq!(res_keys.len(), numres,
                    "Expected {} RES keys, got {}", numres, res_keys.len());
            }
        }
    }

    /// Property 5: Asset Key Type Filtering
    /// For any NITF file and any asset type filter, `get_asset_keys(Some(type), None)`
    /// SHALL return only keys whose segment type matches the filter, and the count
    /// SHALL equal the corresponding segment count field.
    /// **Validates: Requirements 3.2, 3.3, 3.4, 3.5**
    ///
    /// Note: Since JBPDatasetReader is not yet implemented, we test the underlying
    /// key generation and filtering logic.
    mod prop_5_asset_key_type_filtering {
        use super::*;

        /// Helper function to generate asset keys filtered by type.
        /// This simulates what get_asset_keys(Some(type), None) will do.
        fn generate_filtered_asset_keys(
            segment_type: SegmentType,
            numi: usize,
            nums: usize,
            numt: usize,
            numdes: usize,
            numres: usize,
        ) -> Vec<String> {
            let count = match segment_type {
                SegmentType::Image => numi,
                SegmentType::Graphic => nums,
                SegmentType::Text => numt,
                SegmentType::DataExtension => numdes,
                SegmentType::ReservedExtension => numres,
            };

            (0..count)
                .map(|i| generate_asset_key(segment_type, i))
                .collect()
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            /// Filtered keys only contain the requested type
            #[test]
            fn filtered_keys_match_type(
                segment_type in segment_type_strategy(),
                count in 0usize..20,
            ) {
                let keys = generate_filtered_asset_keys(segment_type, count, count, count, count, count);
                let expected_prefix = segment_type.key_prefix();

                for key in &keys {
                    prop_assert!(key.starts_with(expected_prefix),
                        "Key '{}' does not start with '{}'", key, expected_prefix);

                    // Verify parsed type matches
                    if let Some((parsed_type, _)) = parse_asset_key(key) {
                        prop_assert_eq!(parsed_type, segment_type,
                            "Parsed type {:?} does not match expected {:?}", parsed_type, segment_type);
                    } else {
                        prop_assert!(false, "Failed to parse key '{}'", key);
                    }
                }
            }

            /// Filtered key count equals segment count for that type
            #[test]
            fn filtered_count_equals_segment_count(
                segment_type in segment_type_strategy(),
                numi in 0usize..10,
                nums in 0usize..10,
                numt in 0usize..10,
                numdes in 0usize..10,
                numres in 0usize..10,
            ) {
                let keys = generate_filtered_asset_keys(segment_type, numi, nums, numt, numdes, numres);

                let expected_count = match segment_type {
                    SegmentType::Image => numi,
                    SegmentType::Graphic => nums,
                    SegmentType::Text => numt,
                    SegmentType::DataExtension => numdes,
                    SegmentType::ReservedExtension => numres,
                };

                prop_assert_eq!(keys.len(), expected_count,
                    "Expected {} keys for {:?}, got {}", expected_count, segment_type, keys.len());
            }

            /// Image filter returns only image keys
            #[test]
            fn image_filter_returns_only_images(numi in 0usize..20) {
                let keys = generate_filtered_asset_keys(SegmentType::Image, numi, 5, 5, 5, 5);

                prop_assert_eq!(keys.len(), numi);
                for key in &keys {
                prop_assert!(key.starts_with("image:"));
                }
            }

            /// Graphic filter returns only graphic keys
            #[test]
            fn graphic_filter_returns_only_graphics(nums in 0usize..20) {
                let keys = generate_filtered_asset_keys(SegmentType::Graphic, 5, nums, 5, 5, 5);

                prop_assert_eq!(keys.len(), nums);
                for key in &keys {
                prop_assert!(key.starts_with("graphic:"));
                }
            }

            /// Text filter returns only text keys
            #[test]
            fn text_filter_returns_only_text(numt in 0usize..20) {
                let keys = generate_filtered_asset_keys(SegmentType::Text, 5, 5, numt, 5, 5);

                prop_assert_eq!(keys.len(), numt);
                for key in &keys {
                prop_assert!(key.starts_with("text:"));
                }
            }

            /// DES filter returns only DES keys
            #[test]
            fn des_filter_returns_only_des(numdes in 0usize..20) {
                let keys = generate_filtered_asset_keys(SegmentType::DataExtension, 5, 5, 5, numdes, 5);

                prop_assert_eq!(keys.len(), numdes);
                for key in &keys {
                prop_assert!(key.starts_with("des:"));
                }
            }

            /// RES filter returns only RES keys
            #[test]
            fn res_filter_returns_only_res(numres in 0usize..20) {
                let keys = generate_filtered_asset_keys(SegmentType::ReservedExtension, 5, 5, 5, 5, numres);

                prop_assert_eq!(keys.len(), numres);
                for key in &keys {
                prop_assert!(key.starts_with("res:"));
                }
            }

            /// Key indices are sequential starting from 0
            #[test]
            fn key_indices_sequential(
                segment_type in segment_type_strategy(),
                count in 1usize..20,
            ) {
                let keys = generate_filtered_asset_keys(segment_type, count, count, count, count, count);

                for (expected_index, key) in keys.iter().enumerate() {
                    if let Some((_, actual_index)) = parse_asset_key(key) {
                        prop_assert_eq!(actual_index, expected_index,
                            "Expected index {}, got {} for key '{}'", expected_index, actual_index, key);
                    } else {
                        prop_assert!(false, "Failed to parse key '{}'", key);
                    }
                }
            }
        }
    }

    /// Additional property tests for asset key round-trip consistency
    mod prop_asset_key_roundtrip {
        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            /// Generate then parse produces original values
            #[test]
            fn generate_parse_roundtrip(
                segment_type in segment_type_strategy(),
                index in 0usize..1000,
            ) {
                let key = generate_asset_key(segment_type, index);
                let parsed = parse_asset_key(&key);

                prop_assert_eq!(parsed, Some((segment_type, index)),
                    "Roundtrip failed: generated '{}', parsed {:?}", key, parsed);
            }

            /// Generated keys always have correct format
            #[test]
            fn generated_key_format(
                segment_type in segment_type_strategy(),
                index in 0usize..1000,
            ) {
                let key = generate_asset_key(segment_type, index);
                let expected = format!("{}:{}", segment_type.key_prefix(), index);

                prop_assert_eq!(key, expected);
            }

            /// Parse rejects malformed keys
            #[test]
            fn parse_rejects_malformed(
                prefix in "[a-z]{1,10}",
                suffix in "[a-z0-9]{1,10}",
            ) {
                // Skip if we accidentally generate a valid key
                let key = format!("{}:{}", prefix, suffix);
                if SegmentType::from_key_prefix(&prefix).is_some()
                    && suffix.parse::<usize>().is_ok() {
                        // This is actually a valid key, skip
                        return Ok(());
                    }

                let parsed = parse_asset_key(&key);
                prop_assert_eq!(parsed, None,
                    "Expected None for malformed key '{}', got {:?}", key, parsed);
            }
        }
    }

    /// Property 14: ImageAssetProvider Trait Compliance
    /// For any JBPImageAssetProvider instance, the trait methods SHALL return values
    /// consistent with the underlying ImageSubheader: num_rows() = NROWS,
    /// num_columns() = NCOLS, num_bands() = band count, etc.
    /// **Validates: Requirements 18.1-18.7**
    mod prop_14_image_asset_provider_trait_compliance {
        use super::*;
        use crate::jbp::metadata::JBPSegmentMetadataProvider;
        use crate::parser::{FieldDefinition, FieldType, SizeSpec, StructureDefinition};
        use crate::traits::ImageAssetProvider;

        /// Create a test structure definition (same as in tests module)
        fn create_test_definition() -> Arc<StructureDefinition> {
            Arc::new(
                StructureDefinition::new("TestSubheader")
                    .with_field(
                        FieldDefinition::new("ID", FieldType::String)
                            .with_size(SizeSpec::Fixed(10))
                            .with_doc("Segment identifier"),
                    )
                    .with_field(
                        FieldDefinition::new("TITLE", FieldType::String)
                            .with_size(SizeSpec::Fixed(20))
                            .with_doc("Segment title"),
                    ),
            )
        }

        /// Create a test structure registry
        fn create_test_registry() -> Arc<StructureRegistry> {
            Arc::new(StructureRegistry::new())
        }

        /// Get the default test format
        fn test_format() -> NitfFormat {
            NitfFormat::Nitf21
        }

        /// Helper to create a valid NITF image subheader with configurable parameters.
        /// Returns (subheader_bytes, image_data, expected_values)
        fn create_test_image_segment(
            nrows: u32,
            ncols: u32,
            nbands: u8,
            nbpp: u8,
            nppbh: u32,
            nppbv: u32,
        ) -> (Vec<u8>, Vec<u8>, TestExpectedValues) {
            let mut subheader = Vec::new();

            // IM (2) - Image segment marker
            subheader.extend_from_slice(b"IM");

            // IID1 (10) - Image identifier 1
            subheader.extend_from_slice(b"TestImg01 ");

            // IDATIM (14) - Image date and time
            subheader.extend_from_slice(b"20240101120000");

            // TGTID (17) - Target identifier
            subheader.extend_from_slice(&[b' '; 17]);

            // IID2 (80) - Image identifier 2
            subheader.extend_from_slice(&[b' '; 80]);

            // Security fields (167 bytes total)
            subheader.push(b'U'); // ISCLAS (1)
            subheader.extend_from_slice(&[b' '; 2]); // ISCLSY (2)
            subheader.extend_from_slice(&[b' '; 11]); // ISCODE (11)
            subheader.extend_from_slice(&[b' '; 2]); // ISCTLH (2)
            subheader.extend_from_slice(&[b' '; 20]); // ISREL (20)
            subheader.extend_from_slice(&[b' '; 2]); // ISDCTP (2)
            subheader.extend_from_slice(&[b' '; 8]); // ISDCDT (8)
            subheader.extend_from_slice(&[b' '; 4]); // ISDCXM (4)
            subheader.push(b' '); // ISDG (1)
            subheader.extend_from_slice(&[b' '; 8]); // ISDGDT (8)
            subheader.extend_from_slice(&[b' '; 43]); // ISCLTX (43)
            subheader.push(b' '); // ISCATP (1)
            subheader.extend_from_slice(&[b' '; 40]); // ISCAUT (40)
            subheader.push(b' '); // ISCRSN (1)
            subheader.extend_from_slice(&[b' '; 8]); // ISSRDT (8)
            subheader.extend_from_slice(&[b' '; 15]); // ISCTLN (15)

            // ENCRYP (1)
            subheader.push(b'0');

            // ISORCE (42)
            subheader.extend_from_slice(&[b' '; 42]);

            // NROWS (8)
            subheader.extend_from_slice(format!("{:08}", nrows).as_bytes());

            // NCOLS (8)
            subheader.extend_from_slice(format!("{:08}", ncols).as_bytes());

            // PVTYPE (3)
            subheader.extend_from_slice(b"INT");

            // IREP (8)
            let irep = if nbands == 1 {
                b"MONO    "
            } else {
                b"MULTI   "
            };
            subheader.extend_from_slice(irep);

            // ICAT (8)
            subheader.extend_from_slice(b"VIS     ");

            // ABPP (2)
            subheader.extend_from_slice(format!("{:02}", nbpp).as_bytes());

            // PJUST (1)
            subheader.push(b'R');

            // ICORDS (1) - Using blank to skip IGEOLO
            subheader.push(b' ');

            // NICOM (1) - No comments
            subheader.push(b'0');

            // IC (2) - No compression
            subheader.extend_from_slice(b"NC");

            // NBANDS (1)
            subheader.push(b'0' + nbands);

            // Band info for each band
            for _ in 0..nbands {
                subheader.extend_from_slice(b"M "); // IREPBAND (2)
                subheader.extend_from_slice(&[b' '; 6]); // ISUBCAT (6)
                subheader.push(b'N'); // IFC (1)
                subheader.extend_from_slice(&[b' '; 3]); // IMFLT (3)
                subheader.push(b'0'); // NLUTS (1) - No LUTs
            }

            // ISYNC (1)
            subheader.push(b'0');

            // IMODE (1)
            subheader.push(b'B');

            // Calculate blocking parameters
            let nbpr = ncols.div_ceil(nppbh);
            let nbpc = nrows.div_ceil(nppbv);

            // NBPR (4)
            subheader.extend_from_slice(format!("{:04}", nbpr).as_bytes());

            // NBPC (4)
            subheader.extend_from_slice(format!("{:04}", nbpc).as_bytes());

            // NPPBH (4)
            subheader.extend_from_slice(format!("{:04}", nppbh).as_bytes());

            // NPPBV (4)
            subheader.extend_from_slice(format!("{:04}", nppbv).as_bytes());

            // NBPP (2)
            subheader.extend_from_slice(format!("{:02}", nbpp).as_bytes());

            // IDLVL (3)
            subheader.extend_from_slice(b"001");

            // IALVL (3)
            subheader.extend_from_slice(b"000");

            // ILOC (10)
            subheader.extend_from_slice(b"0000000000");

            // IMAG (4)
            subheader.extend_from_slice(b"1.0 ");

            // UDIDL (5) - No user defined data
            subheader.extend_from_slice(b"00000");

            // IXSHDL (5) - No extended subheader data
            subheader.extend_from_slice(b"00000");

            // Calculate image data size
            let bytes_per_pixel = (nbpp as usize).div_ceil(8);
            let block_size =
                (nppbh as usize) * (nppbv as usize) * (nbands as usize) * bytes_per_pixel;
            let total_blocks = (nbpr as usize) * (nbpc as usize);
            let image_data_size = block_size * total_blocks;

            // Create image data (zeros)
            let image_data = vec![0u8; image_data_size];

            let expected = TestExpectedValues {
                nrows,
                ncols,
                nbands: nbands as u32,
                nbpp: nbpp as u32,
                abpp: nbpp as u32,
                nppbh,
                nppbv,
                nbpr,
                nbpc,
            };

            (subheader, image_data, expected)
        }

        #[derive(Debug)]
        struct TestExpectedValues {
            nrows: u32,
            ncols: u32,
            nbands: u32,
            nbpp: u32,
            abpp: u32,
            nppbh: u32,
            nppbv: u32,
            #[allow(dead_code)]
            nbpr: u32,
            #[allow(dead_code)]
            nbpc: u32,
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(50))]

            /// ImageAssetProvider returns correct dimension values
            #[test]
            fn trait_returns_correct_dimensions(
                nrows in 1u32..256,
                ncols in 1u32..256,
            ) {
                let (subheader, image_data, expected) = create_test_image_segment(
                    nrows, ncols, 1, 8, 64, 64,
                );

                // Create file data: subheader + image data
                let subheader_len = subheader.len();
                let mut file_data = subheader;
                file_data.extend_from_slice(&image_data);
                let file_data = OwnedBuffer::from_vec(file_data);

                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len].to_vec()),
                ));
                let registry = create_test_registry();
                let location = SegmentLocation::new(
                    0,
                    subheader_len as u64,
                    subheader_len as u64,
                    image_data.len() as u64,
                );

                let provider = JBPImageAssetProvider::new(
                    "image:0".to_string(),
                    "Test Image".to_string(),
                    "Test".to_string(),
                    vec![crate::Role::DATA],
                    location,
                    file_data,
                    metadata,
                    registry,
                    test_format(),
                ).unwrap();

                prop_assert_eq!(provider.num_rows(), expected.nrows,
                    "num_rows() mismatch: expected {}, got {}", expected.nrows, provider.num_rows());
                prop_assert_eq!(provider.num_columns(), expected.ncols,
                    "num_columns() mismatch: expected {}, got {}", expected.ncols, provider.num_columns());
            }

            /// ImageAssetProvider returns correct band count
            #[test]
            fn trait_returns_correct_band_count(nbands in 1u8..9) {
                let (subheader, image_data, expected) = create_test_image_segment(
                    64, 64, nbands, 8, 64, 64,
                );

                let subheader_len = subheader.len();
                let mut file_data = subheader;
                file_data.extend_from_slice(&image_data);
                let file_data = OwnedBuffer::from_vec(file_data);

                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len].to_vec()),
                ));
                let registry = create_test_registry();
                let location = SegmentLocation::new(
                    0,
                    subheader_len as u64,
                    subheader_len as u64,
                    image_data.len() as u64,
                );

                let provider = JBPImageAssetProvider::new(
                    "image:0".to_string(),
                    "Test Image".to_string(),
                    "Test".to_string(),
                    vec![crate::Role::DATA],
                    location,
                    file_data,
                    metadata,
                    registry,
                    test_format(),
                ).unwrap();

                prop_assert_eq!(provider.num_bands(), expected.nbands,
                    "num_bands() mismatch: expected {}, got {}", expected.nbands, provider.num_bands());
            }

            /// ImageAssetProvider returns correct block size
            #[test]
            fn trait_returns_correct_block_size(
                nppbh in prop::sample::select(vec![32u32, 64, 128, 256]),
                nppbv in prop::sample::select(vec![32u32, 64, 128, 256]),
            ) {
                let (subheader, image_data, expected) = create_test_image_segment(
                    256, 256, 1, 8, nppbh, nppbv,
                );

                let subheader_len = subheader.len();
                let mut file_data = subheader;
                file_data.extend_from_slice(&image_data);
                let file_data = OwnedBuffer::from_vec(file_data);

                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len].to_vec()),
                ));
                let registry = create_test_registry();
                let location = SegmentLocation::new(
                    0,
                    subheader_len as u64,
                    subheader_len as u64,
                    image_data.len() as u64,
                );

                let provider = JBPImageAssetProvider::new(
                    "image:0".to_string(),
                    "Test Image".to_string(),
                    "Test".to_string(),
                    vec![crate::Role::DATA],
                    location,
                    file_data,
                    metadata,
                    registry,
                    test_format(),
                ).unwrap();

                prop_assert_eq!(provider.num_pixels_per_block_horizontal(), expected.nppbh,
                    "nppbh mismatch: expected {}, got {}", expected.nppbh, provider.num_pixels_per_block_horizontal());
                prop_assert_eq!(provider.num_pixels_per_block_vertical(), expected.nppbv,
                    "nppbv mismatch: expected {}, got {}", expected.nppbv, provider.num_pixels_per_block_vertical());
            }

            /// ImageAssetProvider returns correct bits per pixel
            #[test]
            fn trait_returns_correct_bits_per_pixel(
                nbpp in prop::sample::select(vec![8u8, 16, 32]),
            ) {
                let (subheader, image_data, expected) = create_test_image_segment(
                    64, 64, 1, nbpp, 64, 64,
                );

                let subheader_len = subheader.len();
                let mut file_data = subheader;
                file_data.extend_from_slice(&image_data);
                let file_data = OwnedBuffer::from_vec(file_data);

                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    OwnedBuffer::from_vec(file_data.as_bytes()[..subheader_len].to_vec()),
                ));
                let registry = create_test_registry();
                let location = SegmentLocation::new(
                    0,
                    subheader_len as u64,
                    subheader_len as u64,
                    image_data.len() as u64,
                );

                let provider = JBPImageAssetProvider::new(
                    "image:0".to_string(),
                    "Test Image".to_string(),
                    "Test".to_string(),
                    vec![crate::Role::DATA],
                    location,
                    file_data,
                    metadata,
                    registry,
                    test_format(),
                ).unwrap();

                prop_assert_eq!(provider.num_bits_per_pixel(), expected.nbpp,
                    "nbpp mismatch: expected {}, got {}", expected.nbpp, provider.num_bits_per_pixel());
                prop_assert_eq!(provider.actual_bits_per_pixel(), expected.abpp,
                    "abpp mismatch: expected {}, got {}", expected.abpp, provider.actual_bits_per_pixel());
            }
        }
    }

    /// Property 7: Bounds Validation Error
    /// For any graphic segment where the data portion extends beyond file bounds,
    /// raw_asset() SHALL return a CodecError.
    /// **Feature: jbp-graphic-segments, Property 7: Bounds Validation Error**
    /// **Validates: Requirements 5.3**
    mod prop_7_graphics_bounds_validation {
        use super::*;
        use crate::jbp::metadata::JBPSegmentMetadataProvider;
        use crate::parser::{FieldDefinition, FieldType, SizeSpec, StructureDefinition};

        /// Create a minimal test structure definition for metadata
        fn create_test_definition() -> Arc<StructureDefinition> {
            Arc::new(
                StructureDefinition::new("TestSubheader")
                    .with_field(
                        FieldDefinition::new("ID", FieldType::String)
                            .with_size(SizeSpec::Fixed(10))
                            .with_doc("Segment identifier"),
                    )
                    .with_field(
                        FieldDefinition::new("TITLE", FieldType::String)
                            .with_size(SizeSpec::Fixed(20))
                            .with_doc("Segment title"),
                    ),
            )
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            /// raw_asset() returns error when data extends beyond file bounds
            /// **Feature: jbp-graphic-segments, Property 7: Bounds Validation Error**
            /// **Validates: Requirements 5.3**
            #[test]
            fn raw_asset_returns_error_when_beyond_bounds(
                file_size in 100usize..1000,
                data_length_excess in 1usize..500,
            ) {
                // Create file data smaller than the claimed segment data length
                let file_data = OwnedBuffer::from_vec(vec![0u8; file_size]);

                // Create metadata with minimal subheader bytes
                let subheader_bytes = OwnedBuffer::from_vec(vec![b' '; 30]);
                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    subheader_bytes,
                ));

                // Create a location where data_offset + data_length > file_size
                // This simulates a corrupted or truncated file
                // Use file_size directly to ensure we always exceed bounds
                let data_offset = file_size as u64 / 2;
                let data_length = (file_size as u64 - data_offset) + data_length_excess as u64;

                let location = SegmentLocation::new(
                    0,                    // subheader_offset
                    30,                   // subheader_length
                    data_offset,          // data_offset
                    data_length,          // data_length (extends beyond file)
                );

                let provider = JBPGraphicsAssetProvider::new(
                    "graphic:0".to_string(),
                    "Test Graphic".to_string(),
                    "Test graphic segment".to_string(),
                    vec![crate::Role::new("annotation")],
                    location,
                    file_data,
                    metadata,
                );

                // raw_asset() should return an error
                let result = provider.raw_asset();
                prop_assert!(result.is_err(),
                    "Expected error when data extends beyond file bounds, got Ok");

                // Verify the error message mentions bounds
                let err_msg = result.err().unwrap().to_string();
                prop_assert!(err_msg.contains("extends beyond file"),
                    "Error message should mention 'extends beyond file', got: {}", err_msg);
            }

            /// raw_asset() succeeds when data is within bounds
            /// **Feature: jbp-graphic-segments, Property 7: Bounds Validation Error**
            /// **Validates: Requirements 5.1**
            #[test]
            fn raw_asset_succeeds_when_within_bounds(
                data_size in 1usize..500,
                padding in 0usize..100,
            ) {
                // Create file data with enough space for the segment data
                let total_size = 30 + data_size + padding; // subheader + data + padding
                let file_data = OwnedBuffer::from_vec(vec![0u8; total_size]);

                // Create metadata with minimal subheader bytes
                let subheader_bytes = OwnedBuffer::from_vec(vec![b' '; 30]);
                let definition = create_test_definition();
                let metadata = Arc::new(JBPSegmentMetadataProvider::from_definition(
                    definition,
                    subheader_bytes,
                ));

                // Create a location where data is within bounds
                let location = SegmentLocation::new(
                    0,                    // subheader_offset
                    30,                   // subheader_length
                    30,                   // data_offset (after subheader)
                    data_size as u64,     // data_length (within bounds)
                );

                let provider = JBPGraphicsAssetProvider::new(
                    "graphic:0".to_string(),
                    "Test Graphic".to_string(),
                    "Test graphic segment".to_string(),
                    vec![crate::Role::new("annotation")],
                    location,
                    file_data,
                    metadata,
                );

                // raw_asset() should succeed
                let result = provider.raw_asset();
                prop_assert!(result.is_ok(),
                    "Expected Ok when data is within bounds, got Err: {:?}", result.err());

                // Verify the returned data has the correct length
                let data = result.unwrap();
                prop_assert_eq!(data.len(), data_size,
                    "Expected data length {}, got {}", data_size, data.len());
            }
        }
    }
}
