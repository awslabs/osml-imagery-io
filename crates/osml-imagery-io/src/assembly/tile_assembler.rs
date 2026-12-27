use crate::assembly::pad_pixel_bytes;
use crate::error::CodecError;
use crate::tensor::{resolve_bands, DlTensor};
use crate::traits::ImageAssetProvider;
use crate::types::PixelType;
use crate::window::Window;

/// Assembles output tiles from a source provider with a potentially
/// different block grid.
///
/// An output tile is a window over the source, so tiles are built by the same
/// routine as [`ImageAssetProvider::read_window`] ([`assemble_window`]), at level 0
/// with every band and a zero fill.
pub struct TileAssembler<'a> {
    source: &'a dyn ImageAssetProvider,
    output_tile_width: u32,
    output_tile_height: u32,
    source_tile_width: u32,
    source_tile_height: u32,
    image_width: u32,
    image_height: u32,
    pixel_type: PixelType,
}

impl<'a> TileAssembler<'a> {
    /// Create a new assembler. If output tile dims == source block dims,
    /// get_output_tile short-circuits to a direct get_block delegation.
    pub fn new(
        source: &'a dyn ImageAssetProvider,
        output_tile_width: u32,
        output_tile_height: u32,
    ) -> Self {
        Self {
            source,
            output_tile_width,
            output_tile_height,
            source_tile_width: source.num_pixels_per_block_horizontal(),
            source_tile_height: source.num_pixels_per_block_vertical(),
            image_width: source.num_columns(),
            image_height: source.num_rows(),
            pixel_type: source.pixel_value_type(),
        }
    }

    /// Returns (grid_rows, grid_cols) for the output tile grid.
    pub fn output_grid_size(&self) -> (u32, u32) {
        let cols = self.image_width.div_ceil(self.output_tile_width);
        let rows = self.image_height.div_ceil(self.output_tile_height);
        (rows, cols)
    }

    /// Returns true if source and output grids are identical (fast path).
    pub fn grids_match(&self) -> bool {
        self.output_tile_width == self.source_tile_width
            && self.output_tile_height == self.source_tile_height
    }

    /// Pure geometry check: does this output tile's pixel region overlap
    /// the source image extent? No I/O — just a coordinate bounds check.
    pub fn has_block(&self, output_row: u32, output_col: u32) -> bool {
        let start_x = output_col * self.output_tile_width;
        let start_y = output_row * self.output_tile_height;
        start_x < self.image_width && start_y < self.image_height
    }

    /// Assemble one output tile as a `[bands, rows, cols]` tensor.
    ///
    /// Every overlapping source block is read (no `has_block` check); pixels no
    /// source block covers are zero.
    pub fn get_output_tile(
        &self,
        output_row: u32,
        output_col: u32,
    ) -> Result<DlTensor, CodecError> {
        let (grid_rows, grid_cols) = self.output_grid_size();
        if output_row >= grid_rows || output_col >= grid_cols {
            return Err(CodecError::InvalidBlockCoordinates(
                output_row, output_col, 0,
            ));
        }

        // Fast path: grids match, just delegate
        if self.grids_match() {
            return self
                .source
                .get_block(output_row, output_col, 0, None)
                .map_err(Into::into);
        }

        // The output tile's pixel region, clipped to the image.
        let start_x = output_col * self.output_tile_width;
        let start_y = output_row * self.output_tile_height;
        let end_x = (start_x + self.output_tile_width).min(self.image_width);
        let end_y = (start_y + self.output_tile_height).min(self.image_height);
        let window = Window::new(start_x, start_y, end_x - start_x, end_y - start_y);

        let zero = vec![0u8; self.pixel_type.bytes_per_pixel()];
        assemble_window(self.source, window, 0, None, &zero, false, (0, 0))
    }
}

/// Reassemble the full image from a multi-block provider into a single
/// contiguous BSQ buffer. Convenience wrapper over TileAssembler.
#[cfg(any(test, feature = "jpeg", feature = "png", feature = "dted"))]
pub(crate) fn reassemble_full_image(
    source: &dyn ImageAssetProvider,
) -> Result<DlTensor, CodecError> {
    let w = source.num_columns();
    let h = source.num_rows();
    let assembler = TileAssembler::new(source, w, h);
    assembler.get_output_tile(0, 0)
}

/// The default [`ImageAssetProvider::read_window`]: assembles the window from
/// `has_block` / `get_block`, filling pixels outside the image and in missing blocks.
pub(crate) fn read_window_default<P: ImageAssetProvider + ?Sized>(
    source: &P,
    window: Window,
    resolution_level: u32,
    bands: Option<&[u32]>,
    fill: Option<f64>,
) -> Result<DlTensor, CodecError> {
    read_window_at_origin(source, window, resolution_level, bands, fill, (0, 0))
}

/// [`read_window_default`] for a provider whose image area starts at `origin`, in
/// level-0 pixels of an absolute grid (JPEG 2000: the codestream's image origin on
/// the output grid). Only the reduced level sizes depend on it
/// ([`LevelGeometry::at_origin`]).
pub(crate) fn read_window_at_origin<P: ImageAssetProvider + ?Sized>(
    source: &P,
    window: Window,
    resolution_level: u32,
    bands: Option<&[u32]>,
    fill: Option<f64>,
    origin: (u32, u32),
) -> Result<DlTensor, CodecError> {
    let available = source.num_resolution_levels();
    if resolution_level >= available {
        return Err(CodecError::InvalidResolutionLevelRange {
            requested: resolution_level,
            available,
            max_valid: available.saturating_sub(1),
        });
    }
    let fill = fill.unwrap_or_else(|| source.pad_pixel_value());
    let fill = pad_pixel_bytes(fill, source.pixel_value_type());
    assemble_window(source, window, resolution_level, bands, &fill, true, origin)
}

/// A provider's pixel and block geometry at one resolution level.
///
/// Reduced levels follow JPEG 2000's coordinate reduction: a level-0 coordinate
/// `c` on the image's absolute grid maps to `ceil(c / 2^level)`, so an image area
/// `[o, o + w)` is `ceil((o + w) / 2^level) - ceil(o / 2^level)` wide. That is
/// what OpenJPEG returns for a reduced decode (`opj_decompress -r`); with the
/// origin at 0 (every other format) it is `ceil(w / 2^level)`. Block sizes halve
/// per level, rounding up, and blocks sit at multiples of that size from the image
/// origin: exact for JPEG 2000 when the tile size is a multiple of `2^level`;
/// other tilings make interior tiles alternate in size at deeper levels, which
/// this does not model. A block size of 0 means the whole image is one block. The
/// block grid is the provider's `block_grid_size()`, the same at every level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LevelGeometry {
    pub width: u64,
    pub height: u64,
    pub block_width: u64,
    pub block_height: u64,
    pub grid_rows: u32,
    pub grid_cols: u32,
}

impl LevelGeometry {
    /// Geometry at `level` for an image area starting at the grid origin.
    #[cfg(test)]
    pub(crate) fn of<P: ImageAssetProvider + ?Sized>(source: &P, level: u32) -> Self {
        Self::at_origin(source, level, (0, 0))
    }

    /// Geometry at `level` for an image area starting at `origin` (level-0 pixels
    /// on the image's absolute grid).
    pub(crate) fn at_origin<P: ImageAssetProvider + ?Sized>(
        source: &P,
        level: u32,
        (x0, y0): (u32, u32),
    ) -> Self {
        // ceil(c / 2^level); c < 2^33, so a shift of 63 already leaves 0 or 1.
        let reduce = |c: u64| -> u64 { c.div_ceil(1u64 << level.min(63)) };
        let extent = |o: u32, d: u32| -> u64 {
            let o = u64::from(o);
            reduce(o + u64::from(d)) - reduce(o)
        };
        let (width, height) = (source.num_columns(), source.num_rows());
        let bw = match source.num_pixels_per_block_horizontal() {
            0 => width,
            bw => bw,
        };
        let bh = match source.num_pixels_per_block_vertical() {
            0 => height,
            bh => bh,
        };
        let (grid_rows, grid_cols) = source.block_grid_size();
        Self {
            width: extent(x0, width),
            height: extent(y0, height),
            block_width: reduce(u64::from(bw)).max(1),
            block_height: reduce(u64::from(bh)).max(1),
            grid_rows,
            grid_cols,
        }
    }
}

/// Assembles `window` (pixels at `level`) from the source's blocks into a new
/// `[bands, height, width]` tensor that starts out filled with `fill` (one pixel's
/// native-endian bytes).
///
/// Only blocks overlapping both the window and the image are read; with
/// `skip_missing`, blocks whose `has_block` is false are left as fill. Each block's
/// pixels are placed at its nominal grid origin and clipped by the shape `get_block`
/// returned, so a provider whose edge blocks are smaller than predicted never reads
/// out of bounds. `origin` is the image area's origin for
/// [`LevelGeometry::at_origin`].
pub(crate) fn assemble_window<P: ImageAssetProvider + ?Sized>(
    source: &P,
    window: Window,
    level: u32,
    bands: Option<&[u32]>,
    fill: &[u8],
    skip_missing: bool,
    origin: (u32, u32),
) -> Result<DlTensor, CodecError> {
    if window.is_empty() {
        return Err(CodecError::InvalidInput(format!(
            "window {}x{} at ({}, {}) has a zero dimension",
            window.width, window.height, window.x, window.y
        )));
    }
    let ty = source.pixel_value_type();
    let num_bands = resolve_bands(bands, source.num_bands())?.len() as u32;
    let mut out = DlTensor::filled_block([num_bands, window.height, window.width], ty, fill)?;

    let g = LevelGeometry::at_origin(source, level, origin);
    let dst_rect = Rect::from(window);
    let x_end = dst_rect.x_end().min(g.width);
    let y_end = dst_rect.y_end().min(g.height);
    if dst_rect.x >= x_end || dst_rect.y >= y_end {
        return Ok(out); // entirely outside the image
    }
    let col_start = (dst_rect.x / g.block_width) as u32;
    let col_end = (((x_end - 1) / g.block_width) as u32 + 1).min(g.grid_cols);
    let row_start = (dst_rect.y / g.block_height) as u32;
    let row_end = (((y_end - 1) / g.block_height) as u32 + 1).min(g.grid_rows);

    let bpp = ty.bytes_per_pixel();
    let dst = out.as_mut_bytes()?;
    for block_row in row_start..row_end {
        for block_col in col_start..col_end {
            if skip_missing && !source.has_block(block_row, block_col, level)? {
                continue;
            }
            let block = source.get_block(block_row, block_col, level, bands)?;
            let [b, rows, cols] = block.shape();
            if b != num_bands as usize || block.pixel_type() != Some(ty) {
                return Err(CodecError::Decode(format!(
                    "block ({block_row}, {block_col}) at level {level} is {b} bands of {:?}, \
                     expected {num_bands} bands of {ty:?}",
                    block.pixel_type()
                )));
            }
            let src_rect = Rect {
                x: u64::from(block_col) * g.block_width,
                y: u64::from(block_row) * g.block_height,
                width: cols as u64,
                height: rows as u64,
            };
            copy_overlap(dst, dst_rect, block.as_bytes()?, src_rect, b, bpp);
        }
    }
    Ok(out)
}

/// A pixel rectangle in one level's coordinates, wide enough that `x + width`
/// cannot overflow.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rect {
    pub x: u64,
    pub y: u64,
    pub width: u64,
    pub height: u64,
}

impl Rect {
    fn x_end(&self) -> u64 {
        self.x + self.width
    }
    fn y_end(&self) -> u64 {
        self.y + self.height
    }
}

impl From<Window> for Rect {
    fn from(w: Window) -> Self {
        Self {
            x: u64::from(w.x),
            y: u64::from(w.y),
            width: u64::from(w.width),
            height: u64::from(w.height),
        }
    }
}

/// Copies the intersection of two compact BSQ rasters (`[bands, height, width]`,
/// `bpp` bytes per pixel) placed at `dst_rect` / `src_rect` in a shared pixel
/// space, from `src` into `dst`, band by band and row by row. No-op if they do not
/// overlap. The one copy routine behind windowed reads and output-tile assembly.
pub(crate) fn copy_overlap(
    dst: &mut [u8],
    dst_rect: Rect,
    src: &[u8],
    src_rect: Rect,
    bands: usize,
    bpp: usize,
) {
    let x0 = dst_rect.x.max(src_rect.x);
    let y0 = dst_rect.y.max(src_rect.y);
    let x1 = dst_rect.x_end().min(src_rect.x_end());
    let y1 = dst_rect.y_end().min(src_rect.y_end());
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let row_bytes = (x1 - x0) as usize * bpp;
    let dst_stride = dst_rect.width as usize * bpp;
    let src_stride = src_rect.width as usize * bpp;
    let dst_band = dst_stride * dst_rect.height as usize;
    let src_band = src_stride * src_rect.height as usize;
    let dst_x = (x0 - dst_rect.x) as usize * bpp;
    let src_x = (x0 - src_rect.x) as usize * bpp;
    for band in 0..bands {
        for y in y0..y1 {
            let d = band * dst_band + (y - dst_rect.y) as usize * dst_stride + dst_x;
            let s = band * src_band + (y - src_rect.y) as usize * src_stride + src_x;
            dst[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CodecError;
    #[allow(unused_imports)]
    use crate::tensor::DlTensor;
    use crate::traits::asset::AssetMetadata;
    use crate::traits::metadata::MetadataProvider;
    use crate::types::PixelType;
    use std::collections::HashMap;
    use std::sync::Arc;

    struct EmptyMetadataProvider;
    impl MetadataProvider for EmptyMetadataProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }
        fn entries(&self, _name: Option<&str>) -> HashMap<String, serde_json::Value> {
            HashMap::new()
        }
    }

    /// Mock provider for testing with configurable grid dimensions.
    struct MockProvider {
        image_width: u32,
        image_height: u32,
        block_width: u32,
        block_height: u32,
        num_bands: u32,
        bits_per_pixel: u32,
    }

    impl MockProvider {
        fn new(image_width: u32, image_height: u32, block_width: u32, block_height: u32) -> Self {
            Self {
                image_width,
                image_height,
                block_width,
                block_height,
                num_bands: 1,
                bits_per_pixel: 8,
            }
        }

        fn with_bands(mut self, bands: u32) -> Self {
            self.num_bands = bands;
            self
        }

        fn with_bits_per_pixel(mut self, bpp: u32) -> Self {
            self.bits_per_pixel = bpp;
            self
        }
    }

    impl AssetMetadata for MockProvider {
        fn key(&self) -> &str {
            "test"
        }
        fn title(&self) -> &str {
            "test"
        }
        fn description(&self) -> &str {
            ""
        }
        fn media_type(&self) -> &str {
            "application/octet-stream"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(EmptyMetadataProvider)
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(bytes::Bytes::new())
        }
    }

    impl ImageAssetProvider for MockProvider {
        fn has_block(
            &self,
            block_row: u32,
            block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            let (grid_rows, grid_cols) = self.block_grid_size();
            Ok(block_row < grid_rows && block_col < grid_cols)
        }

        fn get_block(
            &self,
            block_row: u32,
            block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            let (grid_rows, grid_cols) = self.block_grid_size();
            if block_row >= grid_rows || block_col >= grid_cols {
                return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0).into());
            }

            let start_x = block_col * self.block_width;
            let start_y = block_row * self.block_height;
            let end_x = (start_x + self.block_width).min(self.image_width);
            let end_y = (start_y + self.block_height).min(self.image_height);
            let w = end_x - start_x;
            let h = end_y - start_y;

            let bpp = self.bits_per_pixel.div_ceil(8) as usize;
            let pixels = (w as usize) * (h as usize);
            let mut data = vec![0u8; pixels * (self.num_bands as usize) * bpp];

            // Fill with a deterministic pattern: pixel value = (y * image_width + x) % 256
            // for the first byte of each pixel
            for band in 0..self.num_bands as usize {
                for row in 0..h as usize {
                    for col in 0..w as usize {
                        let img_x = start_x as usize + col;
                        let img_y = start_y as usize + row;
                        let value =
                            ((img_y * self.image_width as usize + img_x + band * 37) % 256) as u8;
                        let offset = band * pixels * bpp + row * (w as usize) * bpp + col * bpp;
                        data[offset] = value;
                    }
                }
            }

            DlTensor::block_from_bytes([self.num_bands, h, w], self.pixel_value_type(), &data)
        }

        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            self.num_bands
        }
        fn num_rows(&self) -> u32 {
            self.image_height
        }
        fn num_columns(&self) -> u32 {
            self.image_width
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            self.block_width
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            self.block_height
        }
        fn num_bits_per_pixel(&self) -> u32 {
            self.bits_per_pixel
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            self.bits_per_pixel
        }
        fn pixel_value_type(&self) -> PixelType {
            match self.bits_per_pixel {
                8 => PixelType::UInt8,
                16 => PixelType::UInt16,
                32 => PixelType::UInt32,
                _ => PixelType::UInt8,
            }
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    /// Helper: build a full-image reference by reading all pixels directly.
    fn build_reference_image(provider: &MockProvider) -> Vec<u8> {
        let w = provider.image_width as usize;
        let h = provider.image_height as usize;
        let bpp = provider.bits_per_pixel.div_ceil(8) as usize;
        let bands = provider.num_bands as usize;
        let mut reference = vec![0u8; w * h * bands * bpp];

        for band in 0..bands {
            for row in 0..h {
                for col in 0..w {
                    let value = ((row * w + col + band * 37) % 256) as u8;
                    let offset = band * w * h * bpp + row * w * bpp + col * bpp;
                    reference[offset] = value;
                }
            }
        }
        reference
    }

    // =========================================================================
    // Identity (grids match) tests
    // =========================================================================

    #[test]
    fn identity_grids_match_flag() {
        let provider = MockProvider::new(64, 64, 32, 32);
        let assembler = TileAssembler::new(&provider, 32, 32);
        assert!(assembler.grids_match());
    }

    #[test]
    fn identity_grid_size() {
        let provider = MockProvider::new(64, 64, 32, 32);
        let assembler = TileAssembler::new(&provider, 32, 32);
        assert_eq!(assembler.output_grid_size(), (2, 2));
    }

    #[test]
    fn identity_delegates_directly() {
        let provider = MockProvider::new(64, 64, 32, 32);
        let assembler = TileAssembler::new(&provider, 32, 32);

        let (data, shape) = assembler.get_output_tile(0, 0).unwrap().into_test_parts();
        let (expected, expected_shape) =
            provider.get_block(0, 0, 0, None).unwrap().into_test_parts();
        assert_eq!(shape, expected_shape);
        assert_eq!(data, expected);
    }

    #[test]
    fn identity_all_tiles_correct() {
        let provider = MockProvider::new(64, 48, 32, 32);
        let assembler = TileAssembler::new(&provider, 32, 32);
        let (rows, cols) = assembler.output_grid_size();

        for row in 0..rows {
            for col in 0..cols {
                let (data, shape) = assembler
                    .get_output_tile(row, col)
                    .unwrap()
                    .into_test_parts();
                let (expected, expected_shape) = provider
                    .get_block(row, col, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, expected_shape);
                assert_eq!(data, expected);
            }
        }
    }

    // =========================================================================
    // Retiling tests
    // =========================================================================

    #[test]
    fn retile_larger_output_tiles() {
        // Source: 4x4 blocks on a 16x16 image → output: 8x8 tiles
        let provider = MockProvider::new(16, 16, 4, 4);
        let assembler = TileAssembler::new(&provider, 8, 8);

        assert!(!assembler.grids_match());
        assert_eq!(assembler.output_grid_size(), (2, 2));

        let reference = build_reference_image(&provider);

        // Check each output tile
        for out_row in 0..2u32 {
            for out_col in 0..2u32 {
                let (data, shape) = assembler
                    .get_output_tile(out_row, out_col)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 8, 8]);

                // Verify pixel values against reference
                for row in 0..8usize {
                    for col in 0..8usize {
                        let img_x = out_col as usize * 8 + col;
                        let img_y = out_row as usize * 8 + row;
                        let ref_offset = img_y * 16 + img_x;
                        let tile_offset = row * 8 + col;
                        assert_eq!(
                            data[tile_offset], reference[ref_offset],
                            "Mismatch at output tile ({}, {}), pixel ({}, {})",
                            out_row, out_col, row, col
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn retile_smaller_output_tiles() {
        // Source: 8x8 blocks on a 16x16 image → output: 4x4 tiles
        let provider = MockProvider::new(16, 16, 8, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert!(!assembler.grids_match());
        assert_eq!(assembler.output_grid_size(), (4, 4));

        let reference = build_reference_image(&provider);

        for out_row in 0..4u32 {
            for out_col in 0..4u32 {
                let (data, shape) = assembler
                    .get_output_tile(out_row, out_col)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 4, 4]);

                for row in 0..4usize {
                    for col in 0..4usize {
                        let img_x = out_col as usize * 4 + col;
                        let img_y = out_row as usize * 4 + row;
                        let ref_offset = img_y * 16 + img_x;
                        let tile_offset = row * 4 + col;
                        assert_eq!(data[tile_offset], reference[ref_offset]);
                    }
                }
            }
        }
    }

    #[test]
    fn retile_scanline_source_to_tiled_output() {
        // Source: scanline (width x 1 blocks) → output: 4x4 tiles
        let provider = MockProvider::new(12, 8, 12, 1);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert!(!assembler.grids_match());
        assert_eq!(assembler.output_grid_size(), (2, 3));

        let reference = build_reference_image(&provider);

        for out_row in 0..2u32 {
            for out_col in 0..3u32 {
                let (data, shape) = assembler
                    .get_output_tile(out_row, out_col)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 4, 4]);

                for row in 0..4usize {
                    for col in 0..4usize {
                        let img_x = out_col as usize * 4 + col;
                        let img_y = out_row as usize * 4 + row;
                        let ref_offset = img_y * 12 + img_x;
                        let tile_offset = row * 4 + col;
                        assert_eq!(data[tile_offset], reference[ref_offset]);
                    }
                }
            }
        }
    }

    // =========================================================================
    // Edge tile tests (image not evenly divisible)
    // =========================================================================

    #[test]
    fn edge_tiles_partial_width() {
        // 10x8 image with 4x4 output tiles → last column has 2-pixel-wide tiles
        let provider = MockProvider::new(10, 8, 10, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert_eq!(assembler.output_grid_size(), (2, 3));

        let (data, shape) = assembler.get_output_tile(0, 2).unwrap().into_test_parts();
        assert_eq!(shape, [1, 4, 2]); // partial width

        let reference = build_reference_image(&provider);
        for row in 0..4usize {
            for col in 0..2usize {
                let img_x = 8 + col;
                let img_y = row;
                let ref_offset = img_y * 10 + img_x;
                let tile_offset = row * 2 + col;
                assert_eq!(data[tile_offset], reference[ref_offset]);
            }
        }
    }

    #[test]
    fn edge_tiles_partial_height() {
        // 8x10 image with 4x4 output tiles → last row has 2-pixel-tall tiles
        let provider = MockProvider::new(8, 10, 8, 10);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert_eq!(assembler.output_grid_size(), (3, 2));

        let (data, shape) = assembler.get_output_tile(2, 0).unwrap().into_test_parts();
        assert_eq!(shape, [1, 2, 4]); // partial height

        let reference = build_reference_image(&provider);
        for row in 0..2usize {
            for col in 0..4usize {
                let img_x = col;
                let img_y = 8 + row;
                let ref_offset = img_y * 8 + img_x;
                let tile_offset = row * 4 + col;
                assert_eq!(data[tile_offset], reference[ref_offset]);
            }
        }
    }

    #[test]
    fn edge_tiles_partial_both() {
        // 10x10 image with 4x4 output tiles → bottom-right tile is 2x2
        let provider = MockProvider::new(10, 10, 10, 10);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert_eq!(assembler.output_grid_size(), (3, 3));

        let (data, shape) = assembler.get_output_tile(2, 2).unwrap().into_test_parts();
        assert_eq!(shape, [1, 2, 2]);

        let reference = build_reference_image(&provider);
        for row in 0..2usize {
            for col in 0..2usize {
                let img_x = 8 + col;
                let img_y = 8 + row;
                let ref_offset = img_y * 10 + img_x;
                let tile_offset = row * 2 + col;
                assert_eq!(data[tile_offset], reference[ref_offset]);
            }
        }
    }

    // =========================================================================
    // Multi-band tests
    // =========================================================================

    #[test]
    fn multi_band_retiling() {
        let provider = MockProvider::new(8, 8, 4, 4).with_bands(3);
        let assembler = TileAssembler::new(&provider, 8, 8);

        assert_eq!(assembler.output_grid_size(), (1, 1));

        let (data, shape) = assembler.get_output_tile(0, 0).unwrap().into_test_parts();
        assert_eq!(shape, [3, 8, 8]);

        let reference = build_reference_image(&provider);
        assert_eq!(data, reference);
    }

    #[test]
    fn multi_band_edge_tiles() {
        let provider = MockProvider::new(10, 10, 10, 10).with_bands(2);
        let assembler = TileAssembler::new(&provider, 4, 4);

        let (data, shape) = assembler.get_output_tile(0, 0).unwrap().into_test_parts();
        assert_eq!(shape, [2, 4, 4]);

        let reference = build_reference_image(&provider);
        let img_w = 10usize;
        let img_h = 10usize;
        let bpp = 1usize;

        for band in 0..2usize {
            for row in 0..4usize {
                for col in 0..4usize {
                    let ref_offset = band * img_w * img_h * bpp + row * img_w * bpp + col * bpp;
                    let tile_offset = band * 4 * 4 * bpp + row * 4 * bpp + col * bpp;
                    assert_eq!(data[tile_offset], reference[ref_offset]);
                }
            }
        }
    }

    // =========================================================================
    // Multi-byte pixel type tests
    // =========================================================================

    #[test]
    fn uint16_retiling() {
        let provider = MockProvider::new(8, 8, 4, 4).with_bits_per_pixel(16);
        let assembler = TileAssembler::new(&provider, 8, 8);

        let (data, shape) = assembler.get_output_tile(0, 0).unwrap().into_test_parts();
        assert_eq!(shape, [1, 8, 8]);
        assert_eq!(data.len(), 8 * 8 * 2); // 16 bits = 2 bytes per pixel
    }

    // =========================================================================
    // has_block tests
    // =========================================================================

    #[test]
    fn has_block_within_extent() {
        let provider = MockProvider::new(16, 16, 8, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert!(assembler.has_block(0, 0));
        assert!(assembler.has_block(3, 3));
    }

    #[test]
    fn has_block_outside_extent() {
        let provider = MockProvider::new(16, 16, 8, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        // Grid is 4x4 (16/4), so (4, 0) would start at y=16 which is == image_height
        assert!(!assembler.has_block(4, 0));
        assert!(!assembler.has_block(0, 4));
        assert!(!assembler.has_block(100, 100));
    }

    #[test]
    fn has_block_edge_boundary() {
        let provider = MockProvider::new(10, 10, 10, 10);
        let assembler = TileAssembler::new(&provider, 4, 4);

        // Grid is 3x3 (ceil(10/4)). Last tile starts at pixel 8, which < 10.
        assert!(assembler.has_block(2, 2));
        // Tile (3, 0) would start at y=12, >= 10.
        assert!(!assembler.has_block(3, 0));
    }

    // =========================================================================
    // Error propagation tests
    // =========================================================================

    #[test]
    fn out_of_bounds_returns_error() {
        let provider = MockProvider::new(16, 16, 8, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        let result = assembler.get_output_tile(4, 0);
        assert!(result.is_err());

        let result = assembler.get_output_tile(0, 4);
        assert!(result.is_err());
    }

    /// Mock that always returns an error from get_block.
    struct ErrorProvider;

    impl AssetMetadata for ErrorProvider {
        fn key(&self) -> &str {
            "error"
        }
        fn title(&self) -> &str {
            "error"
        }
        fn description(&self) -> &str {
            ""
        }
        fn media_type(&self) -> &str {
            "application/octet-stream"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(EmptyMetadataProvider)
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(bytes::Bytes::new())
        }
    }

    impl ImageAssetProvider for ErrorProvider {
        fn has_block(&self, _: u32, _: u32, _: u32) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(&self, _: u32, _: u32, _: u32, _: Option<&[u32]>) -> crate::Result<DlTensor> {
            Err(CodecError::Decode("mock error".to_string()).into())
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            16
        }
        fn num_columns(&self) -> u32 {
            16
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            8
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            8
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> PixelType {
            PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    #[test]
    fn error_propagation_from_source() {
        let provider = ErrorProvider;
        // Use different tile sizes to avoid fast path
        let assembler = TileAssembler::new(&provider, 4, 4);

        let result = assembler.get_output_tile(0, 0);
        assert!(result.is_err());
        match result.unwrap_err() {
            CodecError::Decode(msg) => assert_eq!(msg, "mock error"),
            other => panic!("Expected Decode error, got: {:?}", other),
        }
    }

    // =========================================================================
    // reassemble_full_image tests
    // =========================================================================

    #[test]
    fn reassemble_full_image_single_block() {
        let provider = MockProvider::new(8, 8, 8, 8);
        let (data, shape) = reassemble_full_image(&provider).unwrap().into_test_parts();
        assert_eq!(shape, [1, 8, 8]);

        let (expected, _) = provider.get_block(0, 0, 0, None).unwrap().into_test_parts();
        assert_eq!(data, expected);
    }

    #[test]
    fn reassemble_full_image_multi_block() {
        let provider = MockProvider::new(16, 16, 4, 4);
        let (data, shape) = reassemble_full_image(&provider).unwrap().into_test_parts();
        assert_eq!(shape, [1, 16, 16]);

        let reference = build_reference_image(&provider);
        assert_eq!(data, reference);
    }

    #[test]
    fn reassemble_full_image_multi_band() {
        let provider = MockProvider::new(8, 8, 4, 4).with_bands(3);
        let (data, shape) = reassemble_full_image(&provider).unwrap().into_test_parts();
        assert_eq!(shape, [3, 8, 8]);

        let reference = build_reference_image(&provider);
        assert_eq!(data, reference);
    }

    #[test]
    fn reassemble_full_image_non_divisible() {
        let provider = MockProvider::new(10, 10, 4, 4);
        let (data, shape) = reassemble_full_image(&provider).unwrap().into_test_parts();
        assert_eq!(shape, [1, 10, 10]);

        let reference = build_reference_image(&provider);
        assert_eq!(data, reference);
    }

    #[test]
    fn reassemble_full_image_error_propagation() {
        let provider = ErrorProvider;
        let result = reassemble_full_image(&provider);
        assert!(result.is_err());
    }

    // =========================================================================
    // Single-block source → multi-tile output
    // =========================================================================

    #[test]
    fn single_block_source_to_multi_tile() {
        let provider = MockProvider::new(8, 8, 8, 8);
        let assembler = TileAssembler::new(&provider, 4, 4);

        assert_eq!(assembler.output_grid_size(), (2, 2));

        let reference = build_reference_image(&provider);

        for out_row in 0..2u32 {
            for out_col in 0..2u32 {
                let (data, shape) = assembler
                    .get_output_tile(out_row, out_col)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 4, 4]);

                for row in 0..4usize {
                    for col in 0..4usize {
                        let img_x = out_col as usize * 4 + col;
                        let img_y = out_row as usize * 4 + row;
                        let ref_offset = img_y * 8 + img_x;
                        let tile_offset = row * 4 + col;
                        assert_eq!(data[tile_offset], reference[ref_offset]);
                    }
                }
            }
        }
    }

    // =========================================================================
    // LevelGeometry
    // =========================================================================

    #[test]
    fn level_geometry_at_zero_origin_halves_rounding_up() {
        // At origin 0 (every provider but a J2K one with an offset image) a level is ceil(d / 2^level).
        for (w, h, bw, bh) in [
            (61, 99, 64, 64),
            (40, 37, 16, 16),
            (1, 1, 1, 1),
            (513, 7, 0, 0),
        ] {
            let provider = MockProvider::new(w, h, bw, bh);
            for level in [0, 1, 2, 5, 31, 32, 40] {
                let g = LevelGeometry::of(&provider, level);
                assert_eq!(g, LevelGeometry::at_origin(&provider, level, (0, 0)));
                let halve = |d: u32| u64::from(d).div_ceil(1u64 << level.min(63));
                assert_eq!(
                    (g.width, g.height),
                    (halve(w), halve(h)),
                    "{w}x{h} L{level}"
                );
                let (bw, bh) = (if bw == 0 { w } else { bw }, if bh == 0 { h } else { bh });
                assert_eq!(
                    (g.block_width, g.block_height),
                    (halve(bw).max(1), halve(bh).max(1))
                );
                assert_eq!((g.grid_rows, g.grid_cols), provider.block_grid_size());
            }
        }
    }

    #[test]
    fn level_geometry_uses_image_origin() {
        // [o, o + d) at level L spans ceil((o + d) / 2^L) - ceil(o / 2^L).
        let provider = MockProvider::new(39, 37, 16, 16);
        // Image area [5, 44) x [3, 40): one fewer than ceil(d / 2^L) on both axes.
        let g = LevelGeometry::at_origin(&provider, 1, (5, 3));
        assert_eq!((g.width, g.height), (19, 18));
        let g = LevelGeometry::at_origin(&provider, 2, (5, 3));
        assert_eq!((g.width, g.height), (9, 9));
        // Block size and grid do not depend on the origin.
        assert_eq!((g.block_width, g.block_height), (4, 4));
        assert_eq!((g.grid_rows, g.grid_cols), (3, 3));
        // Origins that are multiples of 2^L change nothing.
        assert_eq!(
            LevelGeometry::at_origin(&provider, 2, (8, 4)),
            LevelGeometry::of(&provider, 2)
        );
        // Level 0 is the image size whatever the origin.
        let g = LevelGeometry::at_origin(&provider, 0, (5, 3));
        assert_eq!((g.width, g.height), (39, 37));
        // No overflow at the largest coordinates: ceil((2^33 - 2) / 2) - ceil((2^32 - 1) / 2).
        let provider = MockProvider::new(u32::MAX, u32::MAX, 0, 0);
        let g = LevelGeometry::at_origin(&provider, 1, (u32::MAX, u32::MAX));
        assert_eq!((g.width, g.height), ((1u64 << 31) - 1, (1u64 << 31) - 1));
    }
}
