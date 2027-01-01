//! In-memory image asset provider for synthetic image generation.
//!
//! This module provides [`BufferedImageAssetProvider`] which implements the
//! [`ImageAssetProvider`] trait for creating synthetic images in memory.
//! It allows setting image parameters and block data programmatically.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use crate::assembly::{pad_pixel_bytes, TileAssembler};
use crate::codec::CodecKind;
use crate::error::CodecError;
use crate::tensor::{resolve_bands, select_bands, DlTensor};
use crate::traits::{AssetMetadata, ImageAssetProvider, MetadataProvider};
use crate::types::PixelType;

/// Configuration for a memory image.
///
/// ```
/// use osml_imagery_io::{MemoryImageConfig, PixelType};
///
/// // 1000×700 pixels, 4 bands of 11-bit samples in u16, in 256×256 blocks.
/// let config = MemoryImageConfig::new(1000, 700)
///     .with_bands(4)
///     .with_block_size(256, 256)
///     .with_pixel_type(PixelType::UInt16)
///     .with_actual_bits_per_pixel(11);
/// assert_eq!((config.num_blocks_vertical(), config.num_blocks_horizontal()), (3, 4));
/// assert_eq!((config.bits_per_pixel, config.irep.as_str()), (16, "MULTI"));
/// ```
#[derive(Clone, Debug)]
pub struct MemoryImageConfig {
    /// Image width in pixels
    pub num_columns: u32,
    /// Image height in pixels
    pub num_rows: u32,
    /// Number of spectral bands
    pub num_bands: u32,
    /// Block width in pixels
    pub block_width: u32,
    /// Block height in pixels
    pub block_height: u32,
    /// Pixel data type
    pub pixel_type: PixelType,
    /// Nominal bits per pixel
    pub bits_per_pixel: u32,
    /// Actual bits per pixel (may be less than nominal)
    pub actual_bits_per_pixel: u32,
    /// Image representation (MONO, RGB, MULTI, etc.)
    pub irep: String,
}

impl Default for MemoryImageConfig {
    fn default() -> Self {
        Self {
            num_columns: 512,
            num_rows: 512,
            num_bands: 1,
            block_width: 256,
            block_height: 256,
            pixel_type: PixelType::UInt8,
            bits_per_pixel: 8,
            actual_bits_per_pixel: 8,
            irep: "MONO".to_string(),
        }
    }
}

impl MemoryImageConfig {
    /// Create a new configuration with the given dimensions.
    pub fn new(num_columns: u32, num_rows: u32) -> Self {
        Self {
            num_columns,
            num_rows,
            ..Default::default()
        }
    }

    /// Set the number of bands.
    pub fn with_bands(mut self, num_bands: u32) -> Self {
        self.num_bands = num_bands;
        // Update IREP based on band count
        self.irep = match num_bands {
            1 => "MONO".to_string(),
            3 => "RGB".to_string(),
            _ => "MULTI".to_string(),
        };
        self
    }

    /// Set the block dimensions.
    pub fn with_block_size(mut self, block_width: u32, block_height: u32) -> Self {
        self.block_width = block_width;
        self.block_height = block_height;
        self
    }

    /// Set the pixel type.
    pub fn with_pixel_type(mut self, pixel_type: PixelType) -> Self {
        self.pixel_type = pixel_type;
        self.bits_per_pixel = (pixel_type.bytes_per_pixel() * 8) as u32;
        self.actual_bits_per_pixel = self.bits_per_pixel;
        self
    }

    /// Set the nominal bits per pixel (NBPP — storage container size).
    ///
    /// For sub-byte imagery, this is the packed bit depth (1, 2, or 4).
    /// For multi-byte imagery where ABPP < NBPP (e.g. 11-bit in 16-bit
    /// container), set this to the container size and use
    /// `with_actual_bits_per_pixel` for the significant bits.
    ///
    /// Does not modify `actual_bits_per_pixel` — call these in any order.
    pub fn with_bits_per_pixel(mut self, nbpp: u32) -> Self {
        self.bits_per_pixel = nbpp;
        self
    }

    /// Set the actual bits per pixel (ABPP — significant bits).
    ///
    /// Does not modify `bits_per_pixel` — call these in any order.
    pub fn with_actual_bits_per_pixel(mut self, abpp: u32) -> Self {
        self.actual_bits_per_pixel = abpp;
        self
    }

    /// Calculate the number of blocks in the horizontal direction.
    pub fn num_blocks_horizontal(&self) -> u32 {
        self.num_columns.div_ceil(self.block_width)
    }

    /// Calculate the number of blocks in the vertical direction.
    pub fn num_blocks_vertical(&self) -> u32 {
        self.num_rows.div_ceil(self.block_height)
    }

    /// Calculate the total number of blocks.
    pub fn total_blocks(&self) -> u32 {
        self.num_blocks_horizontal() * self.num_blocks_vertical()
    }
}

/// Empty metadata provider for BufferedImageAssetProvider.
#[derive(Default)]
struct EmptyMetadataProvider {
    empty_bytes: Vec<u8>,
}

impl MetadataProvider for EmptyMetadataProvider {
    fn entries(&self, _prefix: Option<&str>) -> HashMap<String, serde_json::Value> {
        HashMap::new()
    }

    fn raw(&self) -> &[u8] {
        &self.empty_bytes
    }
}

/// In-memory image asset provider for synthetic image generation.
///
/// This provider stores image data in memory and allows setting block data
/// programmatically. It's useful for creating synthetic test images.
///
/// # Example
///
/// ```
/// use osml_imagery_io::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
/// use osml_imagery_io::{DlTensor, ImageAssetProvider, PixelType};
///
/// let config = MemoryImageConfig::new(512, 512)
///     .with_bands(3)
///     .with_block_size(256, 256)
///     .with_pixel_type(PixelType::UInt8);
///
/// let provider = BufferedImageAssetProvider::new("image_0", config);
///
/// // Set block data
/// let block = DlTensor::from_vec([3, 256, 256], vec![128u8; 3 * 256 * 256])?;
/// provider.set_block(0, 0, block)?;
/// assert!(provider.has_block(0, 0, 0)?);
/// assert_eq!(provider.get_block(0, 0, 0, Some(&[2]))?.shape(), [1, 256, 256]);
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
///
/// [`from_provider`](Self::from_provider) edits an existing image without copying
/// it: blocks not replaced are read from the source on demand.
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
/// use osml_imagery_io::{create, open, BufferedImageAssetProvider, ByteSink, ByteSource};
/// use osml_imagery_io::{DlTensor, Format, ImageAssetProvider, Role, SinkOutput};
///
/// let original = open(ByteSource::bytes(nitf))?.get_asset("image:0")?.into_image()?;
/// let edited = BufferedImageAssetProvider::from_provider("image:0", original)?;
/// edited.set_block(1, 1, DlTensor::from_vec([1, 32, 32], vec![99u8; 32 * 32])?)?;
///
/// let mut writer = create(ByteSink::memory(), Format::Nitf)?;
/// writer.add_asset("image:0", edited.into(), "Edited", "", [Role::DATA])?;
/// let Some(SinkOutput::Memory(bytes)) = writer.close()?.pop() else { unreachable!() };
/// let image = open(ByteSource::bytes(bytes))?.get_asset("image:0")?.into_image()?;
/// assert_eq!(image.get_block(1, 1, 0, None)?.as_slice::<u8>()?[0], 99); // replaced
/// assert_eq!(image.get_block(0, 1, 0, None)?.as_slice::<u8>()?[0], 1); // from the source
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub struct BufferedImageAssetProvider {
    /// Unique key identifying this asset
    key: String,
    /// Human-readable title
    title: String,
    /// Detailed description
    description: String,
    /// Semantic roles
    roles: Vec<crate::Role>,
    /// Image configuration
    config: MemoryImageConfig,
    /// Block storage (block_row, block_col) -> tensor, held exactly as `set_block`
    /// received it
    blocks: RwLock<HashMap<(u32, u32), DlTensor>>,
    /// Set of block coordinates that have been provided via set_block()
    /// Used for sparse image support with masked IC values
    provided_blocks: RwLock<HashSet<(u32, u32)>>,
    /// Metadata provider
    metadata: Arc<dyn MetadataProvider>,
    /// Optional source provider for lazy delegation.
    /// When present, `get_block` checks local overrides first, then falls
    /// back to this source. This enables copy-on-write semantics: only
    /// blocks explicitly set via `set_block` are stored in memory; all
    /// others are read on demand from the source.
    source: Option<Arc<dyn ImageAssetProvider>>,
}

impl BufferedImageAssetProvider {
    /// Create a new memory image asset provider.
    ///
    /// # Arguments
    /// * `key` - Unique identifier for this asset
    /// * `config` - Image configuration
    pub fn new(key: &str, config: MemoryImageConfig) -> Self {
        Self {
            key: key.to_string(),
            title: format!("Synthetic Image {}", key),
            description: format!(
                "{}x{} {}-band {} image",
                config.num_columns, config.num_rows, config.num_bands, config.irep
            ),
            roles: vec![crate::Role::DATA],
            config,
            blocks: RwLock::new(HashMap::new()),
            provided_blocks: RwLock::new(HashSet::new()),
            metadata: Arc::new(EmptyMetadataProvider::default()),
            source: None,
        }
    }

    /// Create with a custom title and description.
    pub fn with_title(mut self, title: &str, description: &str) -> Self {
        self.title = title.to_string();
        self.description = description.to_string();
        self
    }

    /// Create with a custom metadata provider.
    ///
    /// This allows attaching encoding hints and other metadata to the asset.
    /// The metadata will be accessible via the `metadata()` method and can be
    /// used by writers to control format-specific encoding options.
    ///
    /// # Arguments
    /// * `metadata` - The metadata provider to attach to this asset
    ///
    /// # Example
    ///
    /// ```
    /// use osml_imagery_io::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
    /// use osml_imagery_io::{AssetMetadata, BufferedMetadataProvider};
    /// use std::sync::Arc;
    ///
    /// let metadata = BufferedMetadataProvider::new();
    /// metadata.set("imode", serde_json::json!("P"));
    /// metadata.set("nppbh", serde_json::json!("256"));
    ///
    /// let config = MemoryImageConfig::new(512, 512);
    /// let provider = BufferedImageAssetProvider::new("image_0", config)
    ///     .with_metadata(Arc::new(metadata));
    /// assert_eq!(provider.metadata().get_value("imode"), Some(serde_json::json!("P")));
    /// ```
    pub fn with_metadata(mut self, metadata: Arc<dyn MetadataProvider>) -> Self {
        self.metadata = metadata;
        self
    }

    /// Set a source provider for lazy block delegation.
    ///
    /// When a source is set, `get_block` checks local overrides first
    /// (blocks set via `set_block`), then falls back to the source provider.
    /// This enables copy-on-write semantics without loading the entire image
    /// into memory.
    ///
    /// # Arguments
    /// * `source` - The source provider to delegate unmodified block reads to
    pub fn with_source(mut self, source: Arc<dyn ImageAssetProvider>) -> Self {
        self.source = Some(source);
        self
    }

    /// A copy-on-write view of `source`: same geometry, blocking, pixel type,
    /// title, description, and metadata. Blocks not replaced through
    /// [`set_block`](Self::set_block) are read from `source` on demand, so
    /// nothing is copied up front.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `source`
    /// has a zero dimension or band count.
    pub fn from_provider(key: &str, source: Arc<dyn ImageAssetProvider>) -> crate::Result<Self> {
        Self::from_provider_blocked(key, source, None, None)
    }

    /// [`from_provider`](Self::from_provider) with a different block size.
    /// `None` keeps the source's block width or height; a source block size of
    /// 0 (one block for the whole image) becomes the image size.
    ///
    /// # Errors
    ///
    /// As [`from_provider`](Self::from_provider).
    pub fn from_provider_blocked(
        key: &str,
        source: Arc<dyn ImageAssetProvider>,
        block_width: Option<u32>,
        block_height: Option<u32>,
    ) -> crate::Result<Self> {
        Ok(Self::from_provider_blocked_inner(
            key,
            source,
            block_width,
            block_height,
        )?)
    }

    fn from_provider_blocked_inner(
        key: &str,
        source: Arc<dyn ImageAssetProvider>,
        block_width: Option<u32>,
        block_height: Option<u32>,
    ) -> Result<Self, CodecError> {
        let (cols, rows, bands) = (source.num_columns(), source.num_rows(), source.num_bands());
        if cols == 0 || rows == 0 || bands == 0 {
            return Err(CodecError::InvalidInput(format!(
                "source image '{}' is {cols}x{rows} with {bands} bands; every dimension must be positive",
                source.key()
            )));
        }
        let or_whole = |b: u32, whole: u32| if b == 0 { whole } else { b };
        let bw =
            block_width.unwrap_or_else(|| or_whole(source.num_pixels_per_block_horizontal(), cols));
        let bh =
            block_height.unwrap_or_else(|| or_whole(source.num_pixels_per_block_vertical(), rows));
        if bw == 0 || bh == 0 {
            return Err(CodecError::InvalidInput(
                "block width and height must be positive".into(),
            ));
        }
        let config = MemoryImageConfig::new(cols, rows)
            .with_bands(bands)
            .with_block_size(bw, bh)
            .with_pixel_type(source.pixel_value_type())
            .with_actual_bits_per_pixel(source.actual_bits_per_pixel());
        Ok(Self::new(key, config)
            .with_title(source.title(), source.description())
            .with_metadata(source.metadata())
            .with_source(source))
    }

    /// Get the image configuration.
    pub fn config(&self) -> &MemoryImageConfig {
        &self.config
    }

    /// Get the set of block coordinates that have been provided via set_block().
    ///
    /// This is useful for determining which blocks have data when writing
    /// masked images with sparse block data.
    ///
    /// # Returns
    /// A HashSet containing (row, col) tuples for all provided blocks.
    pub fn provided_blocks(&self) -> HashSet<(u32, u32)> {
        self.provided_blocks
            .read()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    /// The true size `[bands, rows, cols]` of block `(block_row, block_col)`: edge
    /// blocks are smaller than the nominal block size.
    /// The true `[bands, rows, cols]` shape of one block — smaller than the
    /// nominal block size at the right and bottom edges. This is the shape
    /// [`set_block`](Self::set_block) requires.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::OutOfRange`](crate::ErrorKind::OutOfRange) for a block
    /// outside the grid.
    pub fn block_shape_at(&self, block_row: u32, block_col: u32) -> crate::Result<[u32; 3]> {
        let c = &self.config;
        if block_row >= c.num_blocks_vertical() || block_col >= c.num_blocks_horizontal() {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0).into());
        }
        Ok(self.block_dims(block_row, block_col))
    }

    pub(crate) fn block_dims(&self, block_row: u32, block_col: u32) -> [u32; 3] {
        let c = &self.config;
        let rows = c.block_height.min(c.num_rows - block_row * c.block_height);
        let cols = c.block_width.min(c.num_columns - block_col * c.block_width);
        [c.num_bands, rows, cols]
    }

    /// Checks that `tensor` is a CPU tensor of the configured pixel type and of
    /// `expected` shape.
    fn check_tensor(&self, tensor: &DlTensor, expected: [u32; 3]) -> Result<(), CodecError> {
        if tensor.pixel_type() != Some(self.config.pixel_type) {
            return Err(CodecError::InvalidInput(format!(
                "tensor dtype {:?} does not match the provider's pixel type {:?}",
                tensor.dtype(),
                self.config.pixel_type
            )));
        }
        if tensor.block_shape() != expected || tensor.shape() != expected.map(|d| d as usize) {
            return Err(CodecError::InvalidInput(format!(
                "tensor shape {:?} does not match the expected [bands, rows, cols] {:?}",
                tensor.shape(),
                expected
            )));
        }
        // Stored tensors are read back through `as_bytes`, so they must be on the CPU.
        tensor.as_bytes()?;
        Ok(())
    }

    /// Set one block's pixels.
    ///
    /// `tensor` must have the provider's pixel type and the block's true shape
    /// `[bands, rows, cols]` (edge blocks are smaller than the nominal block size), as
    /// `get_block` returns it. The tensor is stored as-is, without copying; a later
    /// `get_block` of this block returns a copy.
    ///
    /// # Errors
    /// `InvalidBlockCoordinates` for a block outside the grid; `InvalidInput` for a
    /// dtype or shape mismatch or a non-CPU tensor.
    pub fn set_block(&self, block_row: u32, block_col: u32, tensor: DlTensor) -> crate::Result<()> {
        Ok(self.set_block_inner(block_row, block_col, tensor)?)
    }

    fn set_block_inner(
        &self,
        block_row: u32,
        block_col: u32,
        tensor: DlTensor,
    ) -> Result<(), CodecError> {
        let num_blocks_h = self.config.num_blocks_horizontal();
        let num_blocks_v = self.config.num_blocks_vertical();

        if block_row >= num_blocks_v || block_col >= num_blocks_h {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }
        self.check_tensor(&tensor, self.block_dims(block_row, block_col))?;

        let mut blocks = self.blocks.write().map_err(|_| {
            CodecError::Decode("Failed to acquire write lock on blocks".to_string())
        })?;

        let mut provided = self.provided_blocks.write().map_err(|_| {
            CodecError::Decode("Failed to acquire write lock on provided_blocks".to_string())
        })?;

        blocks.insert((block_row, block_col), tensor);
        provided.insert((block_row, block_col));
        Ok(())
    }

    /// Set the whole image from one `[bands, rows, cols]` tensor of the provider's
    /// pixel type, split into blocks. A single-block image stores the tensor as-is;
    /// otherwise each block is copied out of it.
    ///
    /// # Errors
    /// `InvalidInput` for a dtype or shape mismatch or a non-CPU tensor.
    pub fn set_full_image(&self, tensor: DlTensor) -> crate::Result<()> {
        Ok(self.set_full_image_inner(tensor)?)
    }

    fn set_full_image_inner(&self, tensor: DlTensor) -> Result<(), CodecError> {
        let c = &self.config;
        self.check_tensor(&tensor, [c.num_bands, c.num_rows, c.num_columns])?;

        // Split into blocks (data is already in BSQ format)
        let num_blocks_h = self.config.num_blocks_horizontal();
        let num_blocks_v = self.config.num_blocks_vertical();

        let mut blocks = self.blocks.write().map_err(|_| {
            CodecError::Decode("Failed to acquire write lock on blocks".to_string())
        })?;

        let mut provided = self.provided_blocks.write().map_err(|_| {
            CodecError::Decode("Failed to acquire write lock on provided_blocks".to_string())
        })?;

        if num_blocks_h == 1 && num_blocks_v == 1 {
            blocks.insert((0, 0), tensor);
            provided.insert((0, 0));
            return Ok(());
        }

        let data = tensor.as_bytes()?;
        for block_row in 0..num_blocks_v {
            for block_col in 0..num_blocks_h {
                let block = self.extract_block_bsq(data, block_row, block_col)?;
                blocks.insert((block_row, block_col), block);
                provided.insert((block_row, block_col));
            }
        }

        Ok(())
    }

    /// Extract a block from the full BSQ image data, returning BSQ block data.
    fn extract_block_bsq(
        &self,
        bsq_data: &[u8],
        block_row: u32,
        block_col: u32,
    ) -> Result<DlTensor, CodecError> {
        let bytes_per_pixel = self.config.pixel_type.bytes_per_pixel();
        let num_bands = self.config.num_bands as usize;
        let num_rows = self.config.num_rows as usize;
        let num_cols = self.config.num_columns as usize;
        let band_size = num_rows * num_cols * bytes_per_pixel;

        // Calculate block bounds
        let start_row = (block_row * self.config.block_height) as usize;
        let start_col = (block_col * self.config.block_width) as usize;
        let end_row = (start_row + self.config.block_height as usize).min(num_rows);
        let end_col = (start_col + self.config.block_width as usize).min(num_cols);

        let block_rows = end_row - start_row;
        let block_cols = end_col - start_col;
        let block_band_size = block_rows * block_cols * bytes_per_pixel;

        let mut tensor = DlTensor::for_block(
            [num_bands as u32, block_rows as u32, block_cols as u32],
            self.config.pixel_type,
        )?;
        let block_data = tensor.as_mut_bytes()?;

        // Extract each band
        for band in 0..num_bands {
            let src_band_start = band * band_size;
            let dst_band_start = band * block_band_size;

            for (local_row, row) in (start_row..end_row).enumerate() {
                let src_row_start =
                    src_band_start + row * num_cols * bytes_per_pixel + start_col * bytes_per_pixel;
                let src_row_end = src_row_start + (end_col - start_col) * bytes_per_pixel;
                let dst_row_start = dst_band_start + local_row * block_cols * bytes_per_pixel;
                let dst_row_end = dst_row_start + (end_col - start_col) * bytes_per_pixel;

                block_data[dst_row_start..dst_row_end]
                    .copy_from_slice(&bsq_data[src_row_start..src_row_end]);
            }
        }

        Ok(tensor)
    }

    /// Get the raw image data in band-sequential format.
    fn get_raw_bsq(&self) -> Result<Vec<u8>, CodecError> {
        let bytes_per_pixel = self.config.pixel_type.bytes_per_pixel();
        let num_bands = self.config.num_bands as usize;
        let num_rows = self.config.num_rows as usize;
        let num_cols = self.config.num_columns as usize;
        let band_size = num_rows * num_cols * bytes_per_pixel;
        let total_size = num_bands * band_size;

        let mut bsq_data = vec![0u8; total_size];

        let blocks = self
            .blocks
            .read()
            .map_err(|_| CodecError::Decode("Failed to acquire read lock on blocks".to_string()))?;

        let num_blocks_h = self.config.num_blocks_horizontal();
        let num_blocks_v = self.config.num_blocks_vertical();

        for block_row in 0..num_blocks_v {
            for block_col in 0..num_blocks_h {
                if let Some(block) = blocks.get(&(block_row, block_col)) {
                    let block_data = block.as_bytes()?;
                    // Calculate block bounds
                    let start_row = (block_row * self.config.block_height) as usize;
                    let start_col = (block_col * self.config.block_width) as usize;
                    let end_row = (start_row + self.config.block_height as usize).min(num_rows);
                    let end_col = (start_col + self.config.block_width as usize).min(num_cols);

                    let block_rows = end_row - start_row;
                    let block_cols = end_col - start_col;
                    let block_band_size = block_rows * block_cols * bytes_per_pixel;

                    // Copy each band from block to full image
                    for band in 0..num_bands {
                        let src_band_start = band * block_band_size;
                        let dst_band_start = band * band_size;

                        for (local_row, row) in (start_row..end_row).enumerate() {
                            let src_row_start =
                                src_band_start + local_row * block_cols * bytes_per_pixel;
                            let src_row_end = src_row_start + block_cols * bytes_per_pixel;
                            let dst_row_start = dst_band_start
                                + row * num_cols * bytes_per_pixel
                                + start_col * bytes_per_pixel;
                            let dst_row_end = dst_row_start + block_cols * bytes_per_pixel;

                            if src_row_end <= block_data.len() && dst_row_end <= bsq_data.len() {
                                bsq_data[dst_row_start..dst_row_end]
                                    .copy_from_slice(&block_data[src_row_start..src_row_end]);
                            }
                        }
                    }
                }
            }
        }

        Ok(bsq_data)
    }
}

#[cfg(test)]
#[allow(dead_code)] // callers are format tests, absent from minimal feature builds
impl BufferedImageAssetProvider {
    /// Test-only: `set_block` from native-endian bytes of the block's true shape.
    pub(crate) fn set_block_bytes(
        &self,
        block_row: u32,
        block_col: u32,
        data: &[u8],
    ) -> Result<(), CodecError> {
        let c = &self.config;
        if block_row >= c.num_blocks_vertical() || block_col >= c.num_blocks_horizontal() {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }
        let shape = self.block_dims(block_row, block_col);
        let t = DlTensor::block_from_bytes(shape, c.pixel_type, data)?;
        self.set_block_inner(block_row, block_col, t)
    }

    /// Test-only: `set_full_image` from native-endian bytes of the image's shape.
    pub(crate) fn set_full_image_bytes(&self, data: &[u8]) -> Result<(), CodecError> {
        let c = &self.config;
        let shape = [c.num_bands, c.num_rows, c.num_columns];
        let t = DlTensor::block_from_bytes(shape, c.pixel_type, data)?;
        self.set_full_image_inner(t)
    }
}

impl AssetMetadata for BufferedImageAssetProvider {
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
        Ok(self.get_raw_bsq()?.into())
    }

    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.metadata.clone()
    }
}

impl ImageAssetProvider for BufferedImageAssetProvider {
    fn has_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
    ) -> crate::Result<bool> {
        if resolution_level != 0 {
            return Ok(false);
        }

        let num_blocks_h = self.config.num_blocks_horizontal();
        let num_blocks_v = self.config.num_blocks_vertical();

        if block_row >= num_blocks_v || block_col >= num_blocks_h {
            return Ok(false);
        }

        // Check local overrides first
        let provided = self
            .provided_blocks
            .read()
            .map_err(|_| CodecError::Decode("poisoned lock on provided_blocks".into()))?;

        if provided.contains(&(block_row, block_col)) {
            return Ok(true);
        }

        // Fall back to source provider
        if let Some(ref source) = self.source {
            let src_bw = source.num_pixels_per_block_horizontal();
            let src_bh = source.num_pixels_per_block_vertical();
            if src_bw == self.config.block_width && src_bh == self.config.block_height {
                return source.has_block(block_row, block_col, resolution_level);
            }
            // Grids differ — use geometry check against source extent
            let assembler = TileAssembler::new(
                source.as_ref(),
                self.config.block_width,
                self.config.block_height,
            );
            return Ok(assembler.has_block(block_row, block_col));
        }

        Ok(false)
    }

    fn get_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> crate::Result<DlTensor> {
        if resolution_level != 0 {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            )
            .into());
        }

        let num_blocks_h = self.config.num_blocks_horizontal();
        let num_blocks_v = self.config.num_blocks_vertical();

        if block_row >= num_blocks_v || block_col >= num_blocks_h {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            )
            .into());
        }

        // Serve local overrides first. The stored tensor cannot move out through
        // `&self`, and `get_block` returns a writable, owned buffer, so this copies.
        {
            let blocks = self.blocks.read().map_err(|_| {
                CodecError::Decode("Failed to acquire read lock on blocks".to_string())
            })?;
            if let Some(block) = blocks.get(&(block_row, block_col)) {
                return select_bands(
                    block.as_bytes()?,
                    block.block_shape(),
                    self.config.pixel_type,
                    bands,
                );
            }
        }

        let Some(ref source) = self.source else {
            return Err(CodecError::Decode(format!(
                "Block ({}, {}) not found",
                block_row, block_col
            ))
            .into());
        };

        let src_bw = source.num_pixels_per_block_horizontal();
        let src_bh = source.num_pixels_per_block_vertical();
        let (src_grid_rows, src_grid_cols) = source.block_grid_size();
        let block_within_source = block_row < src_grid_rows && block_col < src_grid_cols;

        // Matching grids: the source's tensor passes straight through, band
        // selection included.
        if src_bw == self.config.block_width
            && src_bh == self.config.block_height
            && block_within_source
        {
            return source.get_block(block_row, block_col, resolution_level, bands);
        }

        let requested_bands = resolve_bands(bands, self.config.num_bands)?;
        let [num_bands, block_rows, block_cols] = self.block_dims(block_row, block_col);
        let pad = pad_pixel_bytes(self.pad_pixel_value(), self.config.pixel_type);
        let out_shape = [requested_bands.len() as u32, block_rows, block_cols];

        let assembler = TileAssembler::new(
            source.as_ref(),
            self.config.block_width,
            self.config.block_height,
        );
        if !assembler.has_block(block_row, block_col) {
            // Block is entirely outside the source extent: all pad.
            return DlTensor::filled_block(out_shape, self.config.pixel_type, &pad);
        }

        // Assemble from the source grid, then copy the overlap (the whole tile, or
        // a partial overlap into the pad-filled block) for each requested band.
        let tile = assembler.get_output_tile(block_row, block_col)?;
        let [tile_bands, tile_rows, tile_cols] = tile.block_shape();
        if tile_bands != num_bands {
            return Err(CodecError::Decode(format!(
                "source tile has {tile_bands} bands, provider is configured for {num_bands}"
            ))
            .into());
        }
        if bands.is_none() && tile_rows == block_rows && tile_cols == block_cols {
            return Ok(tile);
        }
        let mut out = DlTensor::filled_block(out_shape, self.config.pixel_type, &pad)?;
        let bpp = pad.len();
        let tile_data = tile.as_bytes()?;
        let dst = out.as_mut_bytes()?;
        let out_band_size = (block_rows as usize) * (block_cols as usize) * bpp;
        let tile_band_size = (tile_rows as usize) * (tile_cols as usize) * bpp;
        let copy_rows = tile_rows.min(block_rows) as usize;
        let copy_bytes = (tile_cols.min(block_cols) as usize) * bpp;
        for (dst_band, &src_band) in requested_bands.iter().enumerate() {
            for row in 0..copy_rows {
                let src_off = src_band as usize * tile_band_size + row * (tile_cols as usize) * bpp;
                let dst_off = dst_band * out_band_size + row * (block_cols as usize) * bpp;
                dst[dst_off..dst_off + copy_bytes]
                    .copy_from_slice(&tile_data[src_off..src_off + copy_bytes]);
            }
        }
        Ok(out)
    }

    fn num_resolution_levels(&self) -> u32 {
        1
    }

    fn num_bands(&self) -> u32 {
        self.config.num_bands
    }

    fn num_rows(&self) -> u32 {
        self.config.num_rows
    }

    fn num_columns(&self) -> u32 {
        self.config.num_columns
    }

    fn num_pixels_per_block_horizontal(&self) -> u32 {
        self.config.block_width
    }

    fn num_pixels_per_block_vertical(&self) -> u32 {
        self.config.block_height
    }

    fn num_bits_per_pixel(&self) -> u32 {
        self.config.bits_per_pixel
    }

    fn actual_bits_per_pixel(&self) -> u32 {
        self.config.actual_bits_per_pixel
    }

    fn pixel_value_type(&self) -> PixelType {
        self.config.pixel_type
    }

    fn pad_pixel_value(&self) -> f64 {
        0.0
    }

    /// The source's: blocks not replaced are the source's pixels, and replaced
    /// blocks are taken to be in the same representation. `None` without a
    /// source.
    fn pixel_coding(&self) -> Option<CodecKind> {
        self.source
            .as_ref()
            .and_then(|source| source.pixel_coding())
    }
}

// Ensure BufferedImageAssetProvider is Send + Sync
unsafe impl Send for BufferedImageAssetProvider {}
unsafe impl Sync for BufferedImageAssetProvider {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = MemoryImageConfig::default();
        assert_eq!(config.num_columns, 512);
        assert_eq!(config.num_rows, 512);
        assert_eq!(config.num_bands, 1);
        assert_eq!(config.block_width, 256);
        assert_eq!(config.block_height, 256);
    }

    #[test]
    fn test_config_builder() {
        let config = MemoryImageConfig::new(1024, 768)
            .with_bands(3)
            .with_block_size(128, 128)
            .with_pixel_type(PixelType::UInt16)
            .with_actual_bits_per_pixel(11);

        assert_eq!(config.num_columns, 1024);
        assert_eq!(config.num_rows, 768);
        assert_eq!(config.num_bands, 3);
        assert_eq!(config.block_width, 128);
        assert_eq!(config.block_height, 128);
        assert_eq!(config.pixel_type, PixelType::UInt16);
        assert_eq!(config.bits_per_pixel, 16);
        assert_eq!(config.actual_bits_per_pixel, 11);
        assert_eq!(config.irep, "RGB");
    }

    #[test]
    fn test_block_count() {
        let config = MemoryImageConfig::new(500, 300).with_block_size(256, 256);

        assert_eq!(config.num_blocks_horizontal(), 2);
        assert_eq!(config.num_blocks_vertical(), 2);
        assert_eq!(config.total_blocks(), 4);
    }

    #[test]
    fn test_provider_creation() {
        let config = MemoryImageConfig::new(512, 512);
        let provider = BufferedImageAssetProvider::new("test_image", config);

        assert_eq!(provider.key(), "test_image");
        assert_eq!(provider.num_rows(), 512);
        assert_eq!(provider.num_columns(), 512);
    }

    #[test]
    fn set_block_stores_tensor_without_copy_and_get_block_copies() {
        let config = MemoryImageConfig::new(20, 10)
            .with_bands(2)
            .with_block_size(16, 16)
            .with_pixel_type(PixelType::UInt16);
        let provider = BufferedImageAssetProvider::new("img", config);

        // Edge block (0, 1) is 4 columns wide.
        let t = DlTensor::from_vec([2, 10, 4], (0..80u16).collect()).unwrap();
        let ptr = t.as_bytes().unwrap().as_ptr();
        provider.set_block(0, 1, t).unwrap();
        let stored = provider.blocks.read().unwrap();
        assert_eq!(
            stored[&(0, 1)].as_bytes().unwrap().as_ptr(),
            ptr,
            "stored as-is"
        );
        drop(stored);

        let out = provider.get_block(0, 1, 0, None).unwrap();
        assert_ne!(
            out.as_bytes().unwrap().as_ptr(),
            ptr,
            "get_block returns a copy"
        );
        assert!(!out.is_read_only());
        assert_eq!(
            out.as_slice::<u16>().unwrap(),
            (0..80u16).collect::<Vec<_>>()
        );

        let sub = provider.get_block(0, 1, 0, Some(&[1])).unwrap();
        assert_eq!(sub.shape(), [1, 10, 4]);
        assert_eq!(
            sub.as_slice::<u16>().unwrap(),
            (40..80u16).collect::<Vec<_>>()
        );
    }

    #[test]
    fn set_block_rejects_wrong_dtype_and_shape() {
        let config = MemoryImageConfig::new(20, 10)
            .with_block_size(16, 16)
            .with_pixel_type(PixelType::UInt8);
        let provider = BufferedImageAssetProvider::new("img", config);
        // Nominal-size tensor for an edge block.
        let full = DlTensor::zeros([1, 16, 16], PixelType::UInt8);
        assert!(matches!(
            provider.set_block(0, 0, full),
            Err(e) if e.kind() == crate::ErrorKind::InvalidInput
        ));
        let wrong_type = DlTensor::zeros([1, 10, 16], PixelType::UInt16);
        assert!(matches!(
            provider.set_block(0, 0, wrong_type),
            Err(e) if e.kind() == crate::ErrorKind::InvalidInput
        ));
        let out_of_grid = DlTensor::zeros([1, 10, 4], PixelType::UInt8);
        assert!(matches!(
            provider.set_block(1, 0, out_of_grid),
            Err(e) if e.kind() == crate::ErrorKind::OutOfRange
        ));
        provider
            .set_block(0, 1, DlTensor::zeros([1, 10, 4], PixelType::UInt8))
            .unwrap();
    }

    #[test]
    fn test_set_and_get_block() {
        let config = MemoryImageConfig::new(256, 256).with_block_size(256, 256);
        let provider = BufferedImageAssetProvider::new("test", config);

        // Create test data (1 band, 256x256 pixels, 1 byte per pixel) in BSQ format
        let block_data = vec![128u8; 256 * 256];
        provider.set_block_bytes(0, 0, &block_data).unwrap();

        assert!(provider.has_block(0, 0, 0).unwrap());

        let (data, shape) = provider.get_block(0, 0, 0, None).unwrap().into_test_parts();
        // Shape is now [bands, rows, cols] (CHW format)
        assert_eq!(shape, [1, 256, 256]);
        assert_eq!(data.len(), 256 * 256);
    }

    #[test]
    fn test_with_metadata() {
        use crate::buffered::metadata::BufferedMetadataProvider;

        // Create a metadata provider with encoding hints
        let metadata = BufferedMetadataProvider::new();
        metadata.set("imode", serde_json::json!("P"));
        metadata.set("nppbh", serde_json::json!("256"));

        let config = MemoryImageConfig::new(512, 512);
        let provider =
            BufferedImageAssetProvider::new("test_image", config).with_metadata(Arc::new(metadata));

        // Verify metadata is accessible
        let meta = provider.metadata();
        let dict = meta.entries(None);
        assert_eq!(dict.get("imode"), Some(&serde_json::json!("P")));
        assert_eq!(dict.get("nppbh"), Some(&serde_json::json!("256")));
    }

    #[test]
    fn test_default_metadata_is_empty() {
        let config = MemoryImageConfig::new(512, 512);
        let provider = BufferedImageAssetProvider::new("test_image", config);

        // Default metadata should be empty
        let meta = provider.metadata();
        let dict = meta.entries(None);
        assert!(dict.is_empty());
    }
}

/// Property-based tests for BufferedImageAssetProvider metadata round-trip.
#[cfg(test)]
mod property_tests {
    use super::*;
    use crate::buffered::metadata::BufferedMetadataProvider;
    use proptest::prelude::*;

    /// Strategy for generating valid metadata keys (NITF field names).
    fn valid_metadata_key() -> impl Strategy<Value = String> {
        // NITF field names are typically uppercase alphanumeric, 1-10 chars
        "[A-Z][A-Z0-9]{0,9}".prop_map(|s| s.to_string())
    }

    /// Strategy for generating valid metadata values.
    fn valid_metadata_value() -> impl Strategy<Value = String> {
        // Values can be alphanumeric with some special chars, 1-20 chars
        "[A-Za-z0-9._-]{1,20}".prop_map(|s| s.to_string())
    }

    proptest! {
        /// Property 5: BufferedImageAssetProvider Metadata Round-Trip
        ///
        /// For any BufferedMetadataProvider M with key-value pairs, if a
        /// BufferedImageAssetProvider is created with M, then calling
        /// metadata().entries(None) on the provider SHALL return the same
        /// key-value pairs as M.entries(None).
        ///
        /// **Validates: Requirements 2.2**
        #[test]
        fn property_metadata_round_trip(
            pairs in prop::collection::vec((valid_metadata_key(), valid_metadata_value()), 1..10)
        ) {
            // Create metadata provider with random key-value pairs
            let metadata = BufferedMetadataProvider::new();
            for (key, value) in &pairs {
                metadata.set(key, serde_json::json!(value));
            }

            // Get the original dict before attaching to provider
            let original_dict = metadata.entries(None);

            // Create BufferedImageAssetProvider with the metadata
            let config = MemoryImageConfig::new(256, 256);
            let provider = BufferedImageAssetProvider::new("test_image", config)
                .with_metadata(Arc::new(metadata));

            // Get metadata back from provider
            let retrieved_dict = provider.metadata().entries(None);

            // Verify all key-value pairs are preserved
            prop_assert_eq!(
                original_dict.len(),
                retrieved_dict.len(),
                "Metadata dict should have same number of entries"
            );

            for (key, value) in &original_dict {
                prop_assert!(
                    retrieved_dict.contains_key(key),
                    "Retrieved metadata should contain key: {}", key
                );
                prop_assert_eq!(
                    retrieved_dict.get(key),
                    Some(value),
                    "Value for key {} should match", key
                );
            }
        }

        /// Property 5b: Multiple metadata providers are independent
        ///
        /// Creating multiple BufferedImageAssetProviders with different metadata
        /// should not affect each other's metadata.
        #[test]
        fn property_metadata_independence(
            pairs1 in prop::collection::vec((valid_metadata_key(), valid_metadata_value()), 1..5),
            pairs2 in prop::collection::vec((valid_metadata_key(), valid_metadata_value()), 1..5)
        ) {
            // Create first metadata provider
            let metadata1 = BufferedMetadataProvider::new();
            for (key, value) in &pairs1 {
                metadata1.set(key, serde_json::json!(value));
            }
            let original_dict1 = metadata1.entries(None);

            // Create second metadata provider
            let metadata2 = BufferedMetadataProvider::new();
            for (key, value) in &pairs2 {
                metadata2.set(key, serde_json::json!(value));
            }
            let original_dict2 = metadata2.entries(None);

            // Create two providers with different metadata
            let config = MemoryImageConfig::new(256, 256);
            let provider1 = BufferedImageAssetProvider::new("image1", config.clone())
                .with_metadata(Arc::new(metadata1));
            let provider2 = BufferedImageAssetProvider::new("image2", config)
                .with_metadata(Arc::new(metadata2));

            // Verify each provider has its own metadata
            let retrieved1 = provider1.metadata().entries(None);
            let retrieved2 = provider2.metadata().entries(None);

            prop_assert_eq!(
                original_dict1.len(),
                retrieved1.len(),
                "Provider 1 should have correct metadata count"
            );
            prop_assert_eq!(
                original_dict2.len(),
                retrieved2.len(),
                "Provider 2 should have correct metadata count"
            );

            // Verify values match for each provider
            for (key, value) in &original_dict1 {
                prop_assert_eq!(
                    retrieved1.get(key),
                    Some(value),
                    "Provider 1 value for key {} should match", key
                );
            }
            for (key, value) in &original_dict2 {
                prop_assert_eq!(
                    retrieved2.get(key),
                    Some(value),
                    "Provider 2 value for key {} should match", key
                );
            }
        }
    }
}

#[cfg(test)]
mod retiling_tests {
    use super::*;

    fn make_source(
        width: u32,
        height: u32,
        block_w: u32,
        block_h: u32,
        bands: u32,
        pixel_type: PixelType,
    ) -> BufferedImageAssetProvider {
        let config = MemoryImageConfig::new(width, height)
            .with_bands(bands)
            .with_block_size(block_w, block_h)
            .with_pixel_type(pixel_type);
        let provider = BufferedImageAssetProvider::new("source", config);

        let bpp = pixel_type.bytes_per_pixel();
        let num_blocks_h = width.div_ceil(block_w);
        let num_blocks_v = height.div_ceil(block_h);
        for br in 0..num_blocks_v {
            for bc in 0..num_blocks_h {
                let start_row = br * block_h;
                let start_col = bc * block_w;
                let end_row = (start_row + block_h).min(height);
                let end_col = (start_col + block_w).min(width);
                let brows = end_row - start_row;
                let bcols = end_col - start_col;
                let pixels = (brows as usize) * (bcols as usize);
                let mut data = vec![0u8; pixels * (bands as usize) * bpp];
                for band in 0..bands as usize {
                    for row in 0..brows as usize {
                        for col in 0..bcols as usize {
                            let img_x = start_col as usize + col;
                            let img_y = start_row as usize + row;
                            let val = ((img_y * width as usize + img_x + band * 37) % 256) as u8;
                            let offset =
                                band * pixels * bpp + row * (bcols as usize) * bpp + col * bpp;
                            data[offset] = val;
                        }
                    }
                }
                provider.set_block_bytes(br, bc, &data).unwrap();
            }
        }
        provider
    }

    fn build_reference(width: u32, height: u32, bands: u32, bpp: usize) -> Vec<u8> {
        let w = width as usize;
        let h = height as usize;
        let mut reference = vec![0u8; w * h * (bands as usize) * bpp];
        for band in 0..bands as usize {
            for row in 0..h {
                for col in 0..w {
                    let val = ((row * w + col + band * 37) % 256) as u8;
                    let offset = band * w * h * bpp + row * w * bpp + col * bpp;
                    reference[offset] = val;
                }
            }
        }
        reference
    }

    #[test]
    fn matching_grids_delegates_directly() {
        let source = Arc::new(make_source(16, 16, 4, 4, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt8);
        let buffered =
            BufferedImageAssetProvider::new("buffered", config).with_source(source.clone());

        for row in 0..4u32 {
            for col in 0..4u32 {
                let (data, shape) = buffered
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                let (expected, expected_shape) = source
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, expected_shape);
                assert_eq!(data, expected);
            }
        }
    }

    #[test]
    fn mismatched_grids_assembles_correctly() {
        // Source: 4x4 blocks on 16x16 image
        // Buffered: 8x8 blocks on 16x16 image
        let source = Arc::new(make_source(16, 16, 4, 4, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(8, 8)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(16, 16, 1, 1);

        for row in 0..2u32 {
            for col in 0..2u32 {
                let (data, shape) = buffered
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 8, 8]);
                for r in 0..8usize {
                    for c in 0..8usize {
                        let img_x = col as usize * 8 + c;
                        let img_y = row as usize * 8 + r;
                        let ref_offset = img_y * 16 + img_x;
                        let tile_offset = r * 8 + c;
                        assert_eq!(
                            data[tile_offset], reference[ref_offset],
                            "Mismatch at block ({}, {}), pixel ({}, {})",
                            row, col, r, c
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mismatched_grids_smaller_output() {
        // Source: 8x8 blocks on 16x16 image
        // Buffered: 4x4 blocks on 16x16 image
        let source = Arc::new(make_source(16, 16, 8, 8, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(16, 16, 1, 1);

        for row in 0..4u32 {
            for col in 0..4u32 {
                let (data, shape) = buffered
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 4, 4]);
                for r in 0..4usize {
                    for c in 0..4usize {
                        let img_x = col as usize * 4 + c;
                        let img_y = row as usize * 4 + r;
                        let ref_offset = img_y * 16 + img_x;
                        let tile_offset = r * 4 + c;
                        assert_eq!(data[tile_offset], reference[ref_offset]);
                    }
                }
            }
        }
    }

    #[test]
    fn buffered_larger_than_source_full_outside() {
        // Source: 8x8 image, 4x4 blocks
        // Buffered: 16x16 image, 4x4 blocks → blocks beyond (2,2) are outside source
        let source = Arc::new(make_source(8, 8, 4, 4, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        // Block (3, 0) starts at y=12, source is only 8 tall → fully outside
        let (data, shape) = buffered.get_block(3, 0, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [1, 4, 4]);
        assert!(data.iter().all(|&b| b == 0)); // pad value is 0.0 → all zeros
    }

    #[test]
    fn buffered_larger_than_source_partial_overlap() {
        // Source: 10x10 image, 10x10 block (single block)
        // Buffered: 16x16 image, 8x8 blocks
        // Block (1,1) covers pixels (8,8)→(16,16) but source only has (0,0)→(10,10)
        // So overlap is (8,8)→(10,10) = 2x2 pixels, rest is pad
        let source = Arc::new(make_source(10, 10, 10, 10, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(8, 8)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(10, 10, 1, 1);

        let (data, shape) = buffered.get_block(1, 1, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [1, 8, 8]);

        // First 2 rows, 2 cols should have real data; rest should be zero (pad)
        for r in 0..8usize {
            for c in 0..8usize {
                let tile_offset = r * 8 + c;
                let img_x = 8 + c;
                let img_y = 8 + r;
                if img_x < 10 && img_y < 10 {
                    let ref_offset = img_y * 10 + img_x;
                    assert_eq!(
                        data[tile_offset], reference[ref_offset],
                        "Mismatch at pixel ({}, {})",
                        r, c
                    );
                } else {
                    assert_eq!(data[tile_offset], 0, "Expected pad at ({}, {})", r, c);
                }
            }
        }
    }

    #[test]
    fn buffered_larger_full_overlap() {
        // Source: 16x16 image, 8x8 blocks
        // Buffered: 16x16 image, 4x4 blocks (all blocks fully inside source)
        let source = Arc::new(make_source(16, 16, 8, 8, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(16, 16, 1, 1);

        // All blocks should be fully within source → no padding needed
        for row in 0..4u32 {
            for col in 0..4u32 {
                let (data, shape) = buffered
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 4, 4]);
                for r in 0..4usize {
                    for c in 0..4usize {
                        let img_x = col as usize * 4 + c;
                        let img_y = row as usize * 4 + r;
                        let ref_offset = img_y * 16 + img_x;
                        let tile_offset = r * 4 + c;
                        assert_eq!(data[tile_offset], reference[ref_offset]);
                    }
                }
            }
        }
    }

    #[test]
    fn nonzero_pad_value_uint16() {
        // Source: 4x4 image, 4x4 block
        // Buffered: 8x8 image, 4x4 blocks, UInt16 with pad=0 (default)
        // Block (1,1) is fully outside → all zeros
        let source = Arc::new(make_source(4, 4, 4, 4, 1, PixelType::UInt16));
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt16);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let (data, shape) = buffered.get_block(1, 1, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [1, 4, 4]);
        assert_eq!(data.len(), 4 * 4 * 2); // 16 pixels × 2 bytes
        assert!(data.iter().all(|&b| b == 0));
    }

    #[test]
    fn band_subsetting_after_assembly() {
        // Source: 8x8 image, 4x4 blocks, 3 bands
        // Buffered: 8x8 image, 8x8 blocks (mismatch), 3 bands
        let source = Arc::new(make_source(8, 8, 4, 4, 3, PixelType::UInt8));
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(3)
            .with_block_size(8, 8)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        // Request only band 1
        let (data, shape) = buffered
            .get_block(0, 0, 0, Some(&[1]))
            .unwrap()
            .into_test_parts();
        assert_eq!(shape, [1, 8, 8]);
        assert_eq!(data.len(), 8 * 8);

        // Verify it matches band 1 from full assembly
        let (full_data, _) = buffered.get_block(0, 0, 0, None).unwrap().into_test_parts();
        let band_size = 8 * 8;
        let band1_data = &full_data[band_size..2 * band_size];
        assert_eq!(data, band1_data);
    }

    #[test]
    fn local_override_takes_priority() {
        // Source: 8x8 image, 4x4 blocks
        // Buffered: 8x8 image, 8x8 blocks (mismatch)
        let source = Arc::new(make_source(8, 8, 4, 4, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        // Set a local override for block (0, 0)
        let override_data = vec![255u8; 8 * 8];
        buffered.set_block_bytes(0, 0, &override_data).unwrap();

        let (data, shape) = buffered.get_block(0, 0, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [1, 8, 8]);
        assert_eq!(data, override_data);
    }

    #[test]
    fn multi_band_retiling() {
        // Source: 8x8 image, 4x4 blocks, 3 bands
        // Buffered: 8x8 image, 8x8 blocks, 3 bands
        let source = Arc::new(make_source(8, 8, 4, 4, 3, PixelType::UInt8));
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(3)
            .with_block_size(8, 8)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(8, 8, 3, 1);

        let (data, shape) = buffered.get_block(0, 0, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [3, 8, 8]);
        assert_eq!(data, reference);
    }

    #[test]
    fn edge_blocks_non_divisible() {
        // Source: 10x10 image, 10x10 block (single block)
        // Buffered: 10x10 image, 4x4 blocks → edge blocks are 2 pixels wide/tall
        let source = Arc::new(make_source(10, 10, 10, 10, 1, PixelType::UInt8));
        let config = MemoryImageConfig::new(10, 10)
            .with_bands(1)
            .with_block_size(4, 4)
            .with_pixel_type(PixelType::UInt8);
        let buffered = BufferedImageAssetProvider::new("buffered", config).with_source(source);

        let reference = build_reference(10, 10, 1, 1);

        // Bottom-right block (2, 2) covers pixels (8,8)→(10,10) = 2x2
        let (data, shape) = buffered.get_block(2, 2, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, [1, 2, 2]);
        for r in 0..2usize {
            for c in 0..2usize {
                let img_x = 8 + c;
                let img_y = 8 + r;
                let ref_offset = img_y * 10 + img_x;
                let tile_offset = r * 2 + c;
                assert_eq!(data[tile_offset], reference[ref_offset]);
            }
        }
    }
}
