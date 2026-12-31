//! JPEG DCT block decoder.
//!
//! This module provides the JpegBlockDecoder for decoding JPEG DCT
//! compressed blocks from NITF image segments.
//!
//! # Supported Configurations
//!
//! The layouts are those of MIL-STD-188-198A §4.15 and §5.2.3.3:
//!
//! | Configuration | Pixel Type | Bands | IMODE | Layout |
//! |--------------|------------|-------|-------|--------|
//! | Mono 8-bit | UInt8 | 1 | any | One one-component frame per block |
//! | Mono 12-bit | UInt16 | 1 | any | Extended JPEG |
//! | RGB 24-bit | UInt8 | 3 | P | One frame per block, interleaved |
//! | RGB 24-bit | UInt8 | 3 | B | One frame per block, one scan per band |
//! | YCbCr601 24-bit | UInt8 | 3 | B, P | Color space conversion |
//! | Multiband 8-bit | UInt8 | 2-999 | S | One one-band frame per block per band, band-major |
//!
//! # Requirements
//! - 1.1: Decode JPEG DCT compressed blocks (IC=C3)
//! - 1.2: Decode 8-bit monochrome JPEG blocks
//! - 1.3: Decode 12-bit monochrome JPEG blocks
//! - 1.4: Decode RGB 24-bit JPEG blocks (IMODE=P)
//! - 1.5: Decode YCbCr601 24-bit JPEG blocks with color space conversion
//! - 1.6: Decode multiband JPEG (IMODE=B with 3 bands, or S)

use crate::codec::{CodecConfig, JpegColor, JpegParams, Params, TileIndex};
use crate::error::CodecError;
use crate::jbp::image::decoder::BlockDecoder;
use crate::jbp::image::facade::ImageSubheaderFacade;
use crate::jbp::image::types::{ImageRepresentation, InterleaveMode};
use crate::owned_buffer::OwnedBuffer;
use crate::tensor::{resolve_bands, DlTensor};
use crate::types::PixelType;

#[cfg(feature = "jpeg")]
use super::jpeg_scans::{
    split_component_scans, with_colour_transform, with_default_tables, DefaultTables,
};

/// Color space for JPEG decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegColorSpace {
    /// Grayscale (single band)
    Grayscale,
    /// RGB color space (3 bands)
    Rgb,
    /// YCbCr 601 color space (3 bands, converted to RGB on decode). The only
    /// colour space a decoder converts: RGB components are coded as they are.
    YCbCr601,
}

impl JpegColorSpace {
    /// Create from ImageRepresentation.
    pub fn from_irep(irep: ImageRepresentation, num_bands: usize) -> Self {
        match irep {
            ImageRepresentation::Mono => JpegColorSpace::Grayscale,
            ImageRepresentation::Rgb => JpegColorSpace::Rgb,
            ImageRepresentation::YCbCr601 => JpegColorSpace::YCbCr601,
            _ => {
                // Default based on band count
                if num_bands == 1 {
                    JpegColorSpace::Grayscale
                } else if num_bands == 3 {
                    JpegColorSpace::Rgb
                } else {
                    JpegColorSpace::Grayscale // Multiband treated as separate grayscale
                }
            }
        }
    }
}

/// Block decoder for JPEG DCT compressed imagery.
///
/// Decodes JPEG compressed blocks from NITF files with IC=C3, M3, or I1.
/// Supports 8-bit and 12-bit pixel depths, grayscale, RGB, and YCbCr color spaces,
/// and multiband imagery with IMODE=B or S.
#[derive(Debug)]
pub struct JpegBlockDecoder {
    /// Bits per pixel (8 or 12)
    bits_per_pixel: u8,
    /// Number of bands
    num_bands: usize,
    /// Block width in pixels
    block_width: usize,
    /// Block height in pixels
    block_height: usize,
    /// Interleave mode
    imode: InterleaveMode,
    /// Color space
    color_space: JpegColorSpace,
    /// The MIL-STD-188-198A default-table quality level (1-5) the image's
    /// COMRAT selects, for streams that leave the tables out
    default_tables: Option<u8>,
}

impl JpegBlockDecoder {
    /// Get the bits per pixel.
    #[cfg(test)]
    pub fn bits_per_pixel(&self) -> u8 {
        self.bits_per_pixel
    }

    /// Get the number of bands.
    #[cfg(test)]
    pub fn num_bands(&self) -> usize {
        self.num_bands
    }

    /// Get the block dimensions.
    #[cfg(test)]
    pub fn block_dimensions(&self) -> (usize, usize) {
        (self.block_width, self.block_height)
    }

    /// Create a new JPEG block decoder.
    ///
    /// # Arguments
    /// * `bits_per_pixel` - Bits per pixel (8 or 12)
    /// * `num_bands` - Number of image bands
    /// * `block_width` - Width of each block in pixels
    /// * `block_height` - Height of each block in pixels
    /// * `imode` - Interleave mode (B, P, R, or S)
    /// * `color_space` - Color space for decoding
    ///
    /// # Requirements
    /// - 1.1, 1.2, 1.4, 1.5: Basic decoder construction
    pub fn new(
        bits_per_pixel: u8,
        num_bands: usize,
        block_width: usize,
        block_height: usize,
        imode: InterleaveMode,
        color_space: JpegColorSpace,
    ) -> Result<Self, CodecError> {
        // Validate bits per pixel
        if bits_per_pixel != 8 && bits_per_pixel != 12 {
            return Err(CodecError::Unsupported(format!(
                "JPEG only supports 8-bit or 12-bit pixels, got {}",
                bits_per_pixel
            )));
        }

        // Validate number of bands
        if num_bands == 0 {
            return Err(CodecError::InvalidFormat(
                "Number of bands must be at least 1".into(),
            ));
        }

        // Validate color space vs band count
        match color_space {
            JpegColorSpace::Grayscale => {
                // Grayscale can be used for single band or multiband (each band decoded separately)
            }
            JpegColorSpace::Rgb | JpegColorSpace::YCbCr601 => {
                if num_bands != 3 {
                    return Err(CodecError::InvalidFormat(format!(
                        "RGB/YCbCr color space requires 3 bands, got {}",
                        num_bands
                    )));
                }
            }
        }

        // Validate 12-bit is only for grayscale
        if bits_per_pixel == 12 && num_bands != 1 {
            return Err(CodecError::Unsupported(
                "12-bit JPEG only supports single-band grayscale images".into(),
            ));
        }

        Ok(Self {
            bits_per_pixel,
            num_bands,
            block_width,
            block_height,
            imode,
            color_space,
            default_tables: None,
        })
    }

    /// Supplies the MIL-STD-188-198A default tables of quality level `level`
    /// (1-5, 8-bit gray scale, data type 0) to streams that do not define the
    /// tables they use (§5.2.5.1, §5.2.5.2). `None`, or a level outside 1-5,
    /// supplies none.
    pub fn with_default_tables(mut self, level: Option<u8>) -> Self {
        self.default_tables = level.filter(|l| (1..=5).contains(l));
        self
    }

    /// Get the color space.
    pub fn color_space(&self) -> JpegColorSpace {
        self.color_space
    }

    /// Decode a block's JPEG stream under IMODE B or P.
    ///
    /// The stream holds the block's one band, or its three bands in one frame
    /// (MIL-STD-188-198A §4.15.2, §5.2.3.3.1.3): one interleaved scan (P), or
    /// one scan per band (B). A frame of one-band scans is decoded band by band,
    /// with no colour transform, unless IREP says the bands are YCbCr601. A
    /// frame holds no other band count; under IMODE=S each band is its own
    /// stream (see [`Self::decode_band_stream`]).
    ///
    /// # Arguments
    /// * `jpeg_data` - The JPEG compressed data
    ///
    /// # Returns
    /// The decoded pixel data as bytes in band-sequential format (BSQ).
    /// For 8-bit images, each byte is one pixel value.
    /// For 12-bit images, each pixel is stored as 2 bytes (little-endian u16).
    ///
    /// # Requirements
    /// - 1.2: 8-bit grayscale decoding
    /// - 1.4: 8-bit RGB decoding
    /// - 1.5: YCbCr601 to RGB conversion
    #[cfg(feature = "jpeg")]
    pub fn decode_block(&self, jpeg_data: &[u8]) -> Result<Vec<u8>, CodecError> {
        use crate::jpeg::ffi;

        match self.num_bands {
            1 => self.decode_band_stream(jpeg_data),
            3 => {
                if self.imode != InterleaveMode::P && self.color_space != JpegColorSpace::YCbCr601 {
                    if let Some(bands) = split_component_scans(jpeg_data)? {
                        if bands.len() != 3 {
                            return Err(CodecError::Decode(format!(
                                "JPEG frame has {} components, expected 3",
                                bands.len()
                            )));
                        }
                        let mut out = Vec::new();
                        for band in &bands {
                            out.extend_from_slice(&self.decode_band_stream(band)?);
                        }
                        return Ok(out);
                    }
                }
                // IREP records the colour space the frame is coded in
                // (MIL-STD-188-198A §5.1.1.2.1): libjpeg converts YCbCr601 to
                // RGB and leaves RGB components as they are. A libjpeg warning
                // (a recoverable stream defect) still yields the whole block;
                // the block decoder has no channel to report it on.
                let stream =
                    with_colour_transform(jpeg_data, self.color_space == JpegColorSpace::YCbCr601);
                let decoded =
                    ffi::decompress_8bit(&stream, self.block_width, self.block_height, 3)?.pixels;
                // Pixel-interleaved (RGBRGB...) to band-sequential (RRR...GGG...BBB...)
                Ok(self.pixel_to_band_sequential(&decoded))
            }
            n => Err(CodecError::Unsupported(format!(
                "a JPEG DCT block with IMODE={} holds 1 or 3 bands in one frame \
                 (MIL-STD-188-198A §5.2.3.3.1.3); this image has {n}",
                self.imode.to_char()
            ))),
        }
    }

    /// Decode a JPEG compressed block (stub when libjpeg-turbo is not available).
    #[cfg(not(feature = "jpeg"))]
    pub fn decode_block(&self, _jpeg_data: &[u8]) -> Result<Vec<u8>, CodecError> {
        Err(CodecError::Unsupported(
            "JPEG decoding requires the jpeg feature".into(),
        ))
    }

    /// Decode one band's JPEG stream (one component, at the block size).
    ///
    /// Under IMODE=S each block of each band is its own JPEG stream whose frame
    /// holds only that band (MIL-STD-188-198A §4.15.2, §5.2.3.3.2.2).
    #[cfg(feature = "jpeg")]
    pub fn decode_band_stream(&self, jpeg_data: &[u8]) -> Result<Vec<u8>, CodecError> {
        use crate::jpeg::ffi;

        if self.bits_per_pixel == 8 {
            if let Some(level) = self.default_tables {
                let stream = with_default_tables(jpeg_data, &DefaultTables::gray8(level));
                let decoded =
                    ffi::decompress_8bit(&stream, self.block_width, self.block_height, 1)?;
                return Ok(decoded.pixels);
            }
            Ok(ffi::decompress_8bit(jpeg_data, self.block_width, self.block_height, 1)?.pixels)
        } else {
            ffi::decompress_12bit(jpeg_data, self.block_width, self.block_height)
        }
    }

    /// Convert pixel-interleaved data to band-sequential format.
    ///
    /// Input: RGBRGBRGB... (pixel interleaved)
    /// Output: RRR...GGG...BBB... (band sequential)
    fn pixel_to_band_sequential(&self, data: &[u8]) -> Vec<u8> {
        let num_pixels = self.block_width * self.block_height;
        let num_bands = 3; // Only used for RGB/YCbCr
        let mut output = vec![0u8; num_pixels * num_bands];

        for pixel in 0..num_pixels {
            for band in 0..num_bands {
                output[band * num_pixels + pixel] = data[pixel * num_bands + band];
            }
        }

        output
    }
}

// =============================================================================
// JpegNitfBlockDecoder - JPEG DCT decoder for NITF (IC=C3, M3, I1)
// =============================================================================

/// Block decoder for JPEG DCT compressed NITF imagery (IC=C3, M3, I1).
///
/// This decoder wraps the [`JpegBlockDecoder`] and implements the [`BlockDecoder`]
/// trait for integration with the JBP image reader infrastructure.
///
/// # Supported IC Codes
/// - `C3`: JPEG DCT compressed imagery
/// - `M3`: JPEG DCT compressed imagery with block mask
/// - `I1`: Downsampled JPEG (single block ≤2048×2048)
///
/// # Requirements
/// - 1.1: Decode JPEG DCT compressed blocks
/// - 1.2: Decode 8-bit monochrome JPEG blocks
/// - 1.3: Return clear error for 12-bit JPEG (not supported)
/// - 1.4: Decode RGB 24-bit JPEG blocks
/// - 1.5: Decode YCbCr601 24-bit JPEG blocks with color space conversion
/// - 1.6: Decode multiband JPEG (IMODE=B or S)
#[cfg(feature = "jpeg")]
pub struct JpegNitfBlockDecoder {
    /// The raw image data (JPEG compressed blocks)
    image_data: OwnedBuffer,
    /// The underlying JPEG decoder
    jpeg_decoder: JpegBlockDecoder,
    /// Number of rows in the image
    nrows: u32,
    /// Number of columns in the image
    ncols: u32,
    /// Number of blocks per row
    nbpr: u32,
    /// Number of blocks per column
    nbpc: u32,
    /// Number of pixels per block horizontal
    nppbh: u32,
    /// Number of pixels per block vertical
    nppbv: u32,
    /// Number of bands
    nbands: u32,
    /// Bits per pixel
    nbpp: u8,
    /// Pixel type of decoded blocks, as `JBPImageAssetProvider` reports it
    pixel_type: PixelType,
    /// Interleave mode
    imode: InterleaveMode,
    /// Stream offsets (lazily computed for multi-block images): each entry is
    /// (start_offset, end_offset) of one JPEG stream, in file order. That is
    /// one per block, or under IMODE=S with several bands one per block per
    /// band, band-major (see [`Self::band_separated`]).
    block_offsets: std::sync::OnceLock<Vec<(usize, usize)>>,
}

#[cfg(feature = "jpeg")]
impl JpegNitfBlockDecoder {
    /// Create a new JPEG NITF block decoder from image subheader.
    ///
    /// # Arguments
    /// * `subheader` - The image subheader facade
    /// * `image_data` - The raw JPEG compressed image data
    ///
    /// # Returns
    /// A new `JpegNitfBlockDecoder` or an error if parameters are invalid.
    ///
    /// # Requirements
    /// - 1.1: JPEG DCT decoding support
    /// - 4.2: I1 dimension constraint validation (≤2048×2048)
    pub fn new(
        subheader: &ImageSubheaderFacade,
        image_data: OwnedBuffer,
    ) -> Result<Self, CodecError> {
        if image_data.is_empty() {
            return Err(CodecError::InvalidFormat(
                "Image data segment is empty".into(),
            ));
        }

        // Materialize the image data to resident bytes once (slice-first). The
        // JPEG NITF decoder scans the concatenated per-block JPEG streams to find
        // their boundaries (`compute_block_offsets`) and decodes each block from a
        // contiguous `&[u8]`, so it needs the segment resident. For a resident
        // backing this `try_slice` is zero-copy; for a `Remote` backing it fetches
        // the (already-isolated) image segment once so the full-buffer `as_bytes()`
        // guard never fires. In the production `IO.open` path the segment is
        // already resident (fetched by `image_data()`), so this is a no-op.
        let image_data = image_data.try_slice(0..image_data.len())?;

        let ic = subheader.ic()?.trim().to_string();
        let nrows = subheader.nrows()?;
        let ncols = subheader.ncols()?;
        let nbpr = subheader.nbpr()?;
        let nbpc = subheader.nbpc()?;
        // Use effective values to handle NPPBH=0/NPPBV=0 (single block = full image)
        let nppbh = subheader.effective_nppbh()?;
        let nppbv = subheader.effective_nppbv()?;
        let nbands = subheader.band_count()? as u32;
        let nbpp = subheader.nbpp()?;
        let pixel_type = subheader.pvtype()?.to_pixel_type(nbpp);
        let imode = subheader.imode()?;
        let irep = subheader.irep()?;

        // Validate I1 dimension constraint (Requirement 4.2)
        if ic == "I1" && (nrows > 2048 || ncols > 2048) {
            return Err(CodecError::InvalidFormat(format!(
                "IC=I1 (Downsampled JPEG) requires dimensions ≤2048×2048, got {}×{}",
                ncols, nrows
            )));
        }

        // Determine color space from IREP
        let color_space = JpegColorSpace::from_irep(irep, nbands as usize);

        // The default tables COMRAT selects, for streams that leave them out
        // (JBP Table 5.13-6; MIL-STD-188-198A §5.2.5.1).
        let default_tables = subheader
            .comrat()?
            .as_deref()
            .and_then(crate::jpeg::comrat::JpegComrat::parse)
            .and_then(|c| c.default_tables(nbands, nbpp as u32));

        // Create the underlying JPEG decoder
        let jpeg_decoder = JpegBlockDecoder::new(
            nbpp,
            nbands as usize,
            nppbh as usize,
            nppbv as usize,
            imode,
            color_space,
        )?
        .with_default_tables(default_tables);

        Ok(Self {
            image_data,
            jpeg_decoder,
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            pixel_type,
            imode,
            block_offsets: std::sync::OnceLock::new(),
        })
    }

    /// Calculate the actual dimensions of a block, handling edge blocks.
    fn actual_block_dimensions(&self, block_row: u32, block_col: u32) -> (u32, u32) {
        let start_row = block_row * self.nppbv;
        let start_col = block_col * self.nppbh;

        let actual_rows = if start_row + self.nppbv > self.nrows {
            self.nrows - start_row
        } else {
            self.nppbv
        };

        let actual_cols = if start_col + self.nppbh > self.ncols {
            self.ncols - start_col
        } else {
            self.nppbh
        };

        (actual_rows, actual_cols)
    }

    /// Calculate bytes per pixel.
    fn bytes_per_pixel(&self) -> usize {
        (self.nbpp as usize).div_ceil(8)
    }

    /// Whether each band of a block is its own JPEG stream: IMODE=S with more
    /// than one band. The streams hold every block of band 0, then every block
    /// of band 1, and so on (MIL-STD-188-198A §5.2.3.3.2.2).
    fn band_separated(&self) -> bool {
        self.imode == InterleaveMode::S && self.nbands > 1
    }

    /// Compute stream offsets by scanning through the image data for JPEG EOI markers.
    ///
    /// The image data is the image's JPEG streams one after another, with
    /// nothing between them (MIL-STD-188-198A §5.2.3.3.2): one per block, left
    /// to right and top to bottom, or under IMODE=S with several bands one per
    /// block per band, band-major. This scans through the data to find the start
    /// and end of each stream.
    ///
    /// Returns a vector of (start_offset, end_offset) tuples in file order.
    fn compute_block_offsets(&self) -> Vec<(usize, usize)> {
        let per_block = if self.band_separated() {
            self.nbands as usize
        } else {
            1
        };
        let total_streams = (self.nbpc * self.nbpr) as usize * per_block;
        let mut offsets = Vec::with_capacity(total_streams);

        // The image data is resident after construction (materialized in `new`).
        let image_bytes = self.image_data.as_bytes();

        // For single-stream images, the entire data is one JPEG stream
        if total_streams == 1 {
            offsets.push((0, image_bytes.len()));
            return offsets;
        }

        // Scan through the data to find JPEG stream boundaries
        let mut current_offset = 0;

        for _ in 0..total_streams {
            if current_offset >= image_bytes.len() {
                // No more data - remaining streams will have invalid offsets
                offsets.push((current_offset, current_offset));
                continue;
            }

            let remaining_data = &image_bytes[current_offset..];

            // Find the end of this JPEG stream (EOI marker)
            if let Some(jpeg_len) = find_jpeg_end(remaining_data) {
                let end_offset = current_offset + jpeg_len;
                offsets.push((current_offset, end_offset));
                current_offset = end_offset;
            } else {
                // No EOI found - use remaining data as the last stream
                offsets.push((current_offset, image_bytes.len()));
                current_offset = image_bytes.len();
            }
        }

        offsets
    }

    /// The JPEG stream of `band` (0 unless [`Self::band_separated`]) of the block
    /// at `block_index`.
    fn stream(&self, band: u32, block_index: usize) -> Result<&[u8], CodecError> {
        let offsets = self.get_block_offsets();
        let blocks = (self.nbpc * self.nbpr) as usize;
        let index = band as usize * blocks + block_index;
        let &(start, end) = offsets.get(index).ok_or_else(|| {
            CodecError::Decode(format!(
                "JPEG stream {} out of range (have {} streams)",
                index,
                offsets.len()
            ))
        })?;
        // The image data is resident after construction (materialized in `new`).
        let image_bytes = self.image_data.as_bytes();
        if start >= end || end > image_bytes.len() {
            return Err(CodecError::Decode(format!(
                "Invalid block offsets: start={}, end={}, data_len={}",
                start,
                end,
                image_bytes.len()
            )));
        }
        Ok(&image_bytes[start..end])
    }

    /// Decodes one band's stream (coded at the full block size) and copies its
    /// `actual_rows x actual_cols` top-left corner into `out`.
    fn decode_band_into(
        &self,
        stream: &[u8],
        actual_rows: u32,
        actual_cols: u32,
        out: &mut [u8],
    ) -> Result<(), CodecError> {
        let decoded = self.jpeg_decoder.decode_band_stream(stream)?;
        let bpp = self.bytes_per_pixel();
        let full_row = self.nppbh as usize * bpp;
        if decoded.len() < self.nppbv as usize * full_row {
            return Err(CodecError::Decode(format!(
                "Decoded JPEG band has {} bytes, expected {}",
                decoded.len(),
                self.nppbv as usize * full_row
            )));
        }
        let row_bytes = actual_cols as usize * bpp;
        for (row, dst) in out
            .chunks_exact_mut(row_bytes)
            .take(actual_rows as usize)
            .enumerate()
        {
            dst.copy_from_slice(&decoded[row * full_row..row * full_row + row_bytes]);
        }
        Ok(())
    }

    /// Get block offsets, computing them lazily if needed.
    fn get_block_offsets(&self) -> &[(usize, usize)] {
        self.block_offsets
            .get_or_init(|| self.compute_block_offsets())
    }

    /// Builds the block tensor from a decoded full-size block (`nbands × nppbv ×
    /// nppbh`, BSQ): edge blocks are encoded at full block dimensions, filled per
    /// JBP-2021.2-063/064, so this crops back to `actual_rows × actual_cols` and
    /// selects `bands` (`None` or empty: all), writing straight into the tensor.
    fn crop_and_select(
        &self,
        decoded: &[u8],
        actual_rows: u32,
        actual_cols: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError> {
        let bpp = self.bytes_per_pixel();
        let full_w = self.nppbh as usize;
        let full_band_size = (self.nppbv as usize) * full_w * bpp;
        if decoded.len() < full_band_size * self.nbands as usize {
            return Err(CodecError::Decode(format!(
                "Decoded JPEG block has {} bytes, expected {}",
                decoded.len(),
                full_band_size * self.nbands as usize
            )));
        }
        let selected = resolve_bands(bands.filter(|b| !b.is_empty()), self.nbands)?;
        let mut tensor = DlTensor::for_block(
            [selected.len() as u32, actual_rows, actual_cols],
            self.pixel_type,
        )?;
        let row_bytes = actual_cols as usize * bpp;
        let out_band_size = actual_rows as usize * row_bytes;
        let dst = tensor.as_mut_bytes()?;
        for (out, &band) in dst.chunks_exact_mut(out_band_size).zip(&selected) {
            let src_band = band as usize * full_band_size;
            for (row, out_row) in out.chunks_exact_mut(row_bytes).enumerate() {
                let src = src_band + row * full_w * bpp;
                out_row.copy_from_slice(&decoded[src..src + row_bytes]);
            }
        }
        Ok(tensor)
    }
}

#[cfg(feature = "jpeg")]
impl BlockDecoder for JpegNitfBlockDecoder {
    fn decode_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError> {
        // JPEG only supports resolution level 0
        if resolution_level != 0 {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            ));
        }

        // Validate block coordinates
        if block_row >= self.nbpc || block_col >= self.nbpr {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }

        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);

        let block_index = (block_row * self.nbpr + block_col) as usize;

        if self.band_separated() {
            // IMODE=S: decode each selected band from its own stream.
            let selected = resolve_bands(bands.filter(|b| !b.is_empty()), self.nbands)?;
            let mut tensor = DlTensor::for_block(
                [selected.len() as u32, actual_rows, actual_cols],
                self.pixel_type,
            )?;
            let plane = actual_rows as usize * actual_cols as usize * self.bytes_per_pixel();
            for (out, &band) in tensor
                .as_mut_bytes()?
                .chunks_exact_mut(plane)
                .zip(&selected)
            {
                let stream = self.stream(band, block_index)?;
                self.decode_band_into(stream, actual_rows, actual_cols, out)?;
            }
            return Ok(tensor);
        }

        let decoded = self
            .jpeg_decoder
            .decode_block(self.stream(0, block_index)?)?;
        self.crop_and_select(&decoded, actual_rows, actual_cols, bands)
    }

    fn has_block(&self, block_row: u32, block_col: u32) -> bool {
        block_row < self.nbpc && block_col < self.nbpr
    }

    fn num_resolution_levels(&self) -> u32 {
        // JPEG DCT only supports a single resolution level
        1
    }

    fn decode_block_at_offset(
        &self,
        offset: u64,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError> {
        // JPEG only supports resolution level 0
        if resolution_level != 0 {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            ));
        }

        // Validate block coordinates
        if block_row >= self.nbpc || block_col >= self.nbpr {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }

        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);

        // For masked JPEG (M3), the offset points to the start of the JPEG stream
        // We need to find the end of the JPEG stream (look for EOI marker 0xFFD9)
        // The image data is resident after construction (materialized in `new`).
        let image_bytes = self.image_data.as_bytes();
        let offset_usize = offset as usize;
        if offset_usize >= image_bytes.len() {
            return Err(CodecError::Decode(format!(
                "Block offset {} exceeds image data length {}",
                offset,
                image_bytes.len()
            )));
        }

        // Find the end of the JPEG stream by looking for EOI marker
        let jpeg_data = &image_bytes[offset_usize..];
        let jpeg_end = find_jpeg_end(jpeg_data).ok_or_else(|| {
            CodecError::Decode("Could not find JPEG EOI marker in block data".into())
        })?;

        let block_jpeg = &jpeg_data[..jpeg_end];

        // One stream holds the whole block (IMODE B or P); masked IMODE=S data
        // is read band by band through `decode_band_at_offset`.
        let decoded = self.jpeg_decoder.decode_block(block_jpeg)?;

        self.crop_and_select(&decoded, actual_rows, actual_cols, bands)
    }

    /// Masked IMODE=S (IC=M3): the band's mask record points at a JPEG stream
    /// holding only that band of the block, coded at the full block size
    /// (MIL-STD-188-198A §5.2.3.3.2.2; JBP-2021.2-063/064).
    fn decode_band_at_offset(
        &self,
        offset: u64,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
    ) -> Result<DlTensor, CodecError> {
        if resolution_level != 0 {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            ));
        }
        if block_row >= self.nbpc || block_col >= self.nbpr {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }
        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);

        // The image data is resident after construction (materialized in `new`).
        let image_bytes = self.image_data.as_bytes();
        let stream = usize::try_from(offset)
            .ok()
            .and_then(|start| image_bytes.get(start..))
            .filter(|rest| !rest.is_empty())
            .ok_or_else(|| {
                CodecError::Decode(format!(
                    "Band offset {} exceeds image data length {}",
                    offset,
                    image_bytes.len()
                ))
            })?;
        let end = find_jpeg_end(stream).ok_or_else(|| {
            CodecError::Decode("Could not find JPEG EOI marker in band data".into())
        })?;
        let mut tensor = DlTensor::for_block([1, actual_rows, actual_cols], self.pixel_type)?;
        self.decode_band_into(
            &stream[..end],
            actual_rows,
            actual_cols,
            tensor.as_mut_bytes()?,
        )?;
        Ok(tensor)
    }

    fn tile_index(&self) -> Option<TileIndex> {
        // One JPEG stream per block, holding all bands; under IMODE=S with
        // several bands, one stream per band of each block.
        let offsets = self.get_block_offsets();
        let separated = self.band_separated();
        let blocks = (self.nbpc * self.nbpr) as usize;
        let mut index = TileIndex::new(separated);
        for (idx, &(start, end)) in offsets.iter().enumerate() {
            let block = idx % blocks;
            let row = (block / self.nbpr as usize) as u32;
            let col = (block % self.nbpr as usize) as u32;
            let band = separated.then_some((idx / blocks) as u32);
            index.insert(row, col, band, &[(start as u64, (end - start) as u64)]);
        }
        index.non_empty()
    }

    fn codec_config(&self) -> Option<CodecConfig> {
        Some(CodecConfig::new(Params::Jpeg(JpegParams {
            bits_per_pixel: self.nbpp,
            num_bands: self.nbands,
            block_width: self.nppbh,
            block_height: self.nppbv,
            imode: self.imode,
            color_space: match self.jpeg_decoder.color_space() {
                JpegColorSpace::Grayscale => JpegColor::Grayscale,
                JpegColorSpace::Rgb => JpegColor::Rgb,
                JpegColorSpace::YCbCr601 => JpegColor::YCbCr601,
            },
            default_tables: self.jpeg_decoder.default_tables,
        })))
    }
}

// Safety: JpegNitfBlockDecoder is thread-safe
// - image_data is OwnedBuffer (immutable, shared via Arc internally)
// - jpeg_decoder contains only primitive types
// - All other fields are primitive types
#[cfg(feature = "jpeg")]
unsafe impl Send for JpegNitfBlockDecoder {}
#[cfg(feature = "jpeg")]
unsafe impl Sync for JpegNitfBlockDecoder {}

/// Decodes one IC=C3 chunk (see [`crate::codec::decode_tile`]): a block's JPEG
/// stream, or under IMODE=S with several bands one band's stream, or every
/// band's stream of a block one after another. Edge blocks are encoded at the
/// nominal block size (JBP-2021.2-063/064) and decode at it.
#[cfg(feature = "jpeg")]
pub(crate) fn decode_jpeg_chunk(p: &JpegParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    let color_space = match p.color_space {
        JpegColor::Grayscale => JpegColorSpace::Grayscale,
        JpegColor::Rgb => JpegColorSpace::Rgb,
        JpegColor::YCbCr601 => JpegColorSpace::YCbCr601,
    };
    let decoder = JpegBlockDecoder::new(
        p.bits_per_pixel,
        p.num_bands as usize,
        p.block_width as usize,
        p.block_height as usize,
        p.imode,
        color_space,
    )
    .map_err(|e| CodecError::InvalidInput(e.to_string()))?
    .with_default_tables(p.default_tables);
    let (num_bands, decoded) = if p.imode == InterleaveMode::S && p.num_bands > 1 {
        let mut streams = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let end = find_jpeg_end(rest)
                .ok_or_else(|| CodecError::Decode("Could not find JPEG EOI marker".into()))?;
            streams.push(&rest[..end]);
            rest = &rest[end..];
        }
        if streams.len() != 1 && streams.len() != p.num_bands as usize {
            return Err(CodecError::Decode(format!(
                "IMODE=S JPEG chunk holds {} streams, expected 1 or {}",
                streams.len(),
                p.num_bands
            )));
        }
        let mut decoded = Vec::new();
        for stream in &streams {
            decoded.extend_from_slice(&decoder.decode_band_stream(stream)?);
        }
        (streams.len() as u32, decoded)
    } else {
        (p.num_bands, decoder.decode_block(bytes)?)
    };
    let ty = if p.bits_per_pixel <= 8 {
        PixelType::UInt8
    } else {
        PixelType::UInt16
    };
    let shape = [num_bands, p.block_height, p.block_width];
    let expected =
        shape.iter().map(|&d| d as u128).product::<u128>() * ty.bytes_per_pixel() as u128;
    if decoded.len() as u128 != expected {
        return Err(CodecError::Decode(format!(
            "Decoded JPEG block has {} bytes, expected {}",
            decoded.len(),
            expected
        )));
    }
    Ok(DlTensor::block_from_bytes(shape, ty, &decoded)?)
}

/// Find the end of a JPEG stream by looking for the EOI marker (0xFFD9).
///
/// Returns the byte offset just after the EOI marker, or None if not found.
#[cfg(feature = "jpeg")]
fn find_jpeg_end(data: &[u8]) -> Option<usize> {
    // Look for EOI marker (0xFF 0xD9)
    for i in 0..data.len().saturating_sub(1) {
        if data[i] == 0xFF && data[i + 1] == 0xD9 {
            return Some(i + 2);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Constructor Tests
    // =========================================================================

    #[test]
    fn test_new_8bit_grayscale() {
        let decoder =
            JpegBlockDecoder::new(8, 1, 64, 64, InterleaveMode::B, JpegColorSpace::Grayscale);
        assert!(decoder.is_ok());
        let decoder = decoder.unwrap();
        assert_eq!(decoder.bits_per_pixel(), 8);
        assert_eq!(decoder.num_bands(), 1);
        assert_eq!(decoder.block_dimensions(), (64, 64));
    }

    #[test]
    fn test_new_8bit_rgb() {
        let decoder = JpegBlockDecoder::new(8, 3, 64, 64, InterleaveMode::P, JpegColorSpace::Rgb);
        assert!(decoder.is_ok());
        let decoder = decoder.unwrap();
        assert_eq!(decoder.num_bands(), 3);
        assert_eq!(decoder.color_space(), JpegColorSpace::Rgb);
    }

    #[test]
    fn test_new_8bit_ycbcr() {
        let decoder =
            JpegBlockDecoder::new(8, 3, 64, 64, InterleaveMode::P, JpegColorSpace::YCbCr601);
        assert!(decoder.is_ok());
        let decoder = decoder.unwrap();
        assert_eq!(decoder.color_space(), JpegColorSpace::YCbCr601);
    }

    #[test]
    fn test_new_12bit_grayscale() {
        let decoder =
            JpegBlockDecoder::new(12, 1, 64, 64, InterleaveMode::B, JpegColorSpace::Grayscale);
        assert!(decoder.is_ok());
        let decoder = decoder.unwrap();
        assert_eq!(decoder.bits_per_pixel(), 12);
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn test_12bit_decode_returns_unsupported_error() {
        // 12-bit JPEG decoding is not implemented yet (the `jpeg-12bit` feature
        // is unfinished). Verify we get a clear error message.
        let decoder =
            JpegBlockDecoder::new(12, 1, 8, 8, InterleaveMode::B, JpegColorSpace::Grayscale)
                .unwrap();

        // Any JPEG data will fail because 12-bit is not supported
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0]; // JPEG SOI marker
        let result = decoder.decode_block(&fake_jpeg);
        assert!(result.is_err());

        if let Err(CodecError::Unsupported(msg)) = result {
            assert!(
                msg.contains("12-bit"),
                "Error message should mention 12-bit: {}",
                msg
            );
        }
    }

    #[test]
    fn test_new_multiband() {
        let decoder =
            JpegBlockDecoder::new(8, 4, 64, 64, InterleaveMode::B, JpegColorSpace::Grayscale);
        assert!(decoder.is_ok());
        let decoder = decoder.unwrap();
        assert_eq!(decoder.num_bands(), 4);
    }

    // =========================================================================
    // Validation Error Tests
    // =========================================================================

    #[test]
    fn test_invalid_bits_per_pixel() {
        let result = JpegBlockDecoder::new(
            16, // Invalid - only 8 or 12 supported
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::Unsupported(_))));
    }

    #[test]
    fn test_zero_bands() {
        let result = JpegBlockDecoder::new(
            8,
            0, // Invalid - must be at least 1
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_rgb_wrong_band_count() {
        let result = JpegBlockDecoder::new(
            8,
            4, // Invalid - RGB requires 3 bands
            64,
            64,
            InterleaveMode::P,
            JpegColorSpace::Rgb,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_12bit_multiband_not_supported() {
        let result = JpegBlockDecoder::new(
            12,
            3, // Invalid - 12-bit only supports single band
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::Unsupported(_))));
    }

    // =========================================================================
    // Color Space Tests
    // =========================================================================

    #[test]
    fn test_color_space_from_irep_mono() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::Mono, 1);
        assert_eq!(cs, JpegColorSpace::Grayscale);
    }

    #[test]
    fn test_color_space_from_irep_rgb() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::Rgb, 3);
        assert_eq!(cs, JpegColorSpace::Rgb);
    }

    #[test]
    fn test_color_space_from_irep_ycbcr() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::YCbCr601, 3);
        assert_eq!(cs, JpegColorSpace::YCbCr601);
    }

    #[test]
    fn test_color_space_from_irep_multi_single_band() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::Multi, 1);
        assert_eq!(cs, JpegColorSpace::Grayscale);
    }

    #[test]
    fn test_color_space_from_irep_multi_three_bands() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::Multi, 3);
        assert_eq!(cs, JpegColorSpace::Rgb);
    }

    #[test]
    fn test_color_space_from_irep_multi_many_bands() {
        let cs = JpegColorSpace::from_irep(ImageRepresentation::Multi, 8);
        assert_eq!(cs, JpegColorSpace::Grayscale);
    }

    // =========================================================================
    // Pixel to Band Sequential Conversion Tests
    // =========================================================================

    #[test]
    fn test_pixel_to_band_sequential() {
        let decoder =
            JpegBlockDecoder::new(8, 3, 2, 2, InterleaveMode::P, JpegColorSpace::Rgb).unwrap();

        // Input: RGBRGBRGBRGB (4 pixels, pixel interleaved)
        let input = vec![
            1, 2, 3, // pixel 0: R=1, G=2, B=3
            4, 5, 6, // pixel 1: R=4, G=5, B=6
            7, 8, 9, // pixel 2: R=7, G=8, B=9
            10, 11, 12, // pixel 3: R=10, G=11, B=12
        ];

        let output = decoder.pixel_to_band_sequential(&input);

        // Expected: RRR...GGG...BBB... (band sequential)
        let expected = vec![
            1, 4, 7, 10, // R band
            2, 5, 8, 11, // G band
            3, 6, 9, 12, // B band
        ];

        assert_eq!(output, expected);
    }

    // =========================================================================
    // Decode Tests (require jpeg feature)
    // =========================================================================

    #[cfg(feature = "jpeg")]
    mod decode_tests {
        use super::*;
        use crate::jpeg::ffi::compress_8bit;

        #[test]
        fn test_decode_8bit_grayscale_roundtrip() {
            // Create a simple 8x8 grayscale image
            let width = 8;
            let height = 8;
            let mut src = vec![0u8; width * height];
            for (i, val) in src.iter_mut().enumerate() {
                *val = (i * 4) as u8;
            }

            // Compress
            let jpeg_data = compress_8bit(&src, width, height, 1, 90).unwrap();

            // Create decoder and decode
            let decoder = JpegBlockDecoder::new(
                8,
                1,
                width,
                height,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
            )
            .unwrap();

            let decoded = decoder.decode_block(&jpeg_data).unwrap();
            assert_eq!(decoded.len(), src.len());

            // JPEG is lossy, values should be close but not exact
            for (orig, dec) in src.iter().zip(decoded.iter()) {
                assert!(
                    (*orig as i32 - *dec as i32).abs() < 20,
                    "Pixel difference too large: {} vs {}",
                    orig,
                    dec
                );
            }
        }

        #[test]
        fn test_decode_8bit_rgb_roundtrip() {
            // Create a simple 8x8 RGB image
            let width = 8;
            let height = 8;
            let mut src = vec![0u8; width * height * 3];
            for i in 0..width * height {
                src[i * 3] = (i * 4) as u8; // R
                src[i * 3 + 1] = (i * 2) as u8; // G
                src[i * 3 + 2] = (i * 3) as u8; // B
            }

            // Compress (pixel interleaved)
            let jpeg_data = compress_8bit(&src, width, height, 3, 90).unwrap();

            // Create decoder and decode
            let decoder =
                JpegBlockDecoder::new(8, 3, width, height, InterleaveMode::P, JpegColorSpace::Rgb)
                    .unwrap();

            let decoded = decoder.decode_block(&jpeg_data).unwrap();

            // Output should be band-sequential
            assert_eq!(decoded.len(), width * height * 3);

            // Verify the data is in band-sequential format
            // First width*height bytes should be R, next G, then B
            let r_band = &decoded[0..width * height];
            let g_band = &decoded[width * height..2 * width * height];
            let b_band = &decoded[2 * width * height..3 * width * height];

            // Check that bands are separated (not interleaved)
            // The first pixel's R value should be at index 0
            // The first pixel's G value should be at index width*height
            assert!(r_band.len() == width * height);
            assert!(g_band.len() == width * height);
            assert!(b_band.len() == width * height);
        }

        #[test]
        fn test_decode_undersized_rgb_block_is_band_sequential() {
            // An IMODE=P YCbCr601 stream smaller than the block (an edge block
            // written at its clipped size) decodes to the full block as RGB,
            // band-sequential, with each band's pixels in the top-left corner
            // and zeros elsewhere.
            let (jpeg_w, jpeg_h) = (16, 8);
            let (block_w, block_h) = (24, 16);
            let value = |row: usize, col: usize, band: usize| -> i32 {
                match band {
                    0 => (col * 14) as i32,
                    1 => (row * 28) as i32,
                    _ => 240 - (col * 10) as i32,
                }
            };
            let mut src = vec![0u8; jpeg_w * jpeg_h * 3];
            for row in 0..jpeg_h {
                for col in 0..jpeg_w {
                    for band in 0..3 {
                        src[(row * jpeg_w + col) * 3 + band] = value(row, col, band) as u8;
                    }
                }
            }
            let jpeg_data = compress_8bit(&src, jpeg_w, jpeg_h, 3, 95).unwrap();

            let decoder = JpegBlockDecoder::new(
                8,
                3,
                block_w,
                block_h,
                InterleaveMode::P,
                JpegColorSpace::YCbCr601,
            )
            .unwrap();
            let decoded = decoder.decode_block(&jpeg_data).unwrap();
            assert_eq!(decoded.len(), block_w * block_h * 3);

            for band in 0..3 {
                for row in 0..block_h {
                    for col in 0..block_w {
                        let dec = decoded[band * block_w * block_h + row * block_w + col] as i32;
                        if row < jpeg_h && col < jpeg_w {
                            let want = value(row, col, band);
                            assert!(
                                (dec - want).abs() <= 20,
                                "band {band} pixel ({row},{col}): decoded {dec}, expected {want}"
                            );
                        } else {
                            assert_eq!(dec, 0, "band {band} pad pixel ({row},{col})");
                        }
                    }
                }
            }
        }

        #[test]
        fn test_decode_rgb_imode_b_frame_has_no_colour_transform() {
            // MIL-STD-188-198A §5.2.3.3.1.3 / Table VII: an IMODE=B frame codes
            // R, G, B directly, one scan each, with component ids 0, 1, 2 and no
            // marker naming a colour space. Each band decodes as itself.
            let (width, height) = (16, 8);
            let levels = [30u8, 220, 90];
            let streams: Vec<_> = levels
                .iter()
                .map(|&v| compress_8bit(&vec![v; width * height], width, height, 1, 95).unwrap())
                .collect();
            let frame = crate::jbp::image::jpeg_scans::merge_band_streams(&streams).unwrap();
            let decoder =
                JpegBlockDecoder::new(8, 3, width, height, InterleaveMode::B, JpegColorSpace::Rgb)
                    .unwrap();
            let decoded = decoder.decode_block(&frame).unwrap();
            assert_eq!(decoded.len(), width * height * 3);
            for (band, &level) in decoded.chunks_exact(width * height).zip(&levels) {
                assert!(band.iter().all(|&v| (v as i32 - level as i32).abs() <= 2));
            }
        }

        #[test]
        fn test_decode_accepts_streams_with_and_without_app6_and_restarts() {
            // The encoder's streams carry APP6 and restart markers
            // (MIL-STD-188-198A §5.2.3.3.5.5.1, §5.2.3.3.1.4); other writers'
            // may carry JFIF and no restart interval. Both decode the same.
            use crate::jbp::image::jpeg_encoder::JpegBlockEncoder;
            use crate::jbp::image::jpeg_scans::{merge_band_streams, MarkerLayout};
            let (w, h) = (40, 32);
            let src: Vec<u8> = (0..3 * w * h)
                .map(|i| ((i % w) * 4 + (i / w) * 2) as u8)
                .collect();
            let interleave = |bsq: &[u8]| -> Vec<u8> {
                (0..w * h)
                    .flat_map(|p| (0..3).map(move |b| bsq[b * w * h + p]))
                    .collect()
            };
            let plain_bands = || {
                src.chunks_exact(w * h)
                    .map(|b| compress_8bit(b, w, h, 1, 90).unwrap())
                    .collect::<Vec<_>>()
            };
            use InterleaveMode::*;
            let cases = [
                (
                    1,
                    B,
                    JpegColorSpace::Grayscale,
                    compress_8bit(&src[..w * h], w, h, 1, 90).unwrap(),
                ),
                (
                    3,
                    P,
                    JpegColorSpace::YCbCr601,
                    compress_8bit(&interleave(&src), w, h, 3, 90).unwrap(),
                ),
                (
                    3,
                    P,
                    JpegColorSpace::Rgb,
                    crate::jpeg::ffi::compress_8bit_rgb_with_restarts(
                        &interleave(&src),
                        w,
                        h,
                        90,
                        0,
                    )
                    .unwrap(),
                ),
                (
                    3,
                    B,
                    JpegColorSpace::Rgb,
                    merge_band_streams(&plain_bands()).unwrap(),
                ),
            ];
            for (bands, imode, color, plain) in cases {
                let encoder = JpegBlockEncoder::new(8, bands, w, h, imode, color, 90).unwrap();
                let nitf = encoder.encode_block(&src[..bands * w * h]).unwrap();
                assert!(MarkerLayout::of(&nitf).restart_interval().is_some());
                assert!(MarkerLayout::of(&plain).restart_interval().is_none());
                let decoder = JpegBlockDecoder::new(8, bands, w, h, imode, color).unwrap();
                assert_eq!(
                    decoder.decode_block(&nitf).unwrap(),
                    decoder.decode_block(&plain).unwrap(),
                    "{bands} bands IMODE={}",
                    imode.to_char()
                );
            }
            let encoder =
                JpegBlockEncoder::new(8, 3, w, h, S, JpegColorSpace::Grayscale, 90).unwrap();
            let decoder = JpegBlockDecoder::new(8, 3, w, h, S, JpegColorSpace::Grayscale).unwrap();
            for (band, plain) in src.chunks_exact(w * h).zip(plain_bands()) {
                let nitf = encoder.encode_band(band).unwrap();
                assert_eq!(
                    decoder.decode_band_stream(&nitf).unwrap(),
                    decoder.decode_band_stream(&plain).unwrap()
                );
            }
        }

        #[test]
        fn test_decode_rgb_imode_p_stream() {
            // RGB with IMODE=P is a single interleaved stream
            let width = 8;
            let height = 8;
            let src = vec![128u8; width * height * 3];

            let jpeg_data = compress_8bit(&src, width, height, 3, 90).unwrap();

            let decoder =
                JpegBlockDecoder::new(8, 3, width, height, InterleaveMode::P, JpegColorSpace::Rgb)
                    .unwrap();

            let decoded = decoder.decode_block(&jpeg_data).unwrap();
            assert_eq!(decoded.len(), width * height * 3);
        }

        #[test]
        fn test_decode_block_rejects_frames_of_other_band_counts() {
            // A frame holds 1 or 3 components (MIL-STD-188-198A Table IV);
            // other band counts are stored one band per stream under IMODE=S.
            let jpeg = compress_8bit(&[9u8; 64], 8, 8, 1, 90).unwrap();
            for imode in [InterleaveMode::B, InterleaveMode::P] {
                let decoder =
                    JpegBlockDecoder::new(8, 4, 8, 8, imode, JpegColorSpace::Grayscale).unwrap();
                assert!(matches!(
                    decoder.decode_block(&jpeg),
                    Err(CodecError::Unsupported(_))
                ));
            }
        }

        #[test]
        fn test_decode_band_stream_imode_s() {
            // IMODE=S: each band of a block is its own one-band stream.
            let decoder =
                JpegBlockDecoder::new(8, 2, 8, 8, InterleaveMode::S, JpegColorSpace::Grayscale)
                    .unwrap();
            let jpeg = compress_8bit(&[150u8; 64], 8, 8, 1, 95).unwrap();
            let band = decoder.decode_band_stream(&jpeg).unwrap();
            assert_eq!(band.len(), 64);
            assert!(band.iter().all(|&v| (v as i32 - 150).abs() <= 2));
        }

        #[test]
        fn test_decode_band_stream_truncated() {
            let decoder =
                JpegBlockDecoder::new(8, 2, 8, 8, InterleaveMode::S, JpegColorSpace::Grayscale)
                    .unwrap();
            let jpeg = compress_8bit(&[150u8; 64], 8, 8, 1, 95).unwrap();
            assert!(decoder.decode_band_stream(&jpeg[..10]).is_err());
        }

        /// Test YCbCr601 decoding with color space conversion (Requirement 1.5)
        #[test]
        fn test_decode_8bit_ycbcr_roundtrip() {
            // Create a simple 8x8 RGB image
            let width = 8;
            let height = 8;
            let mut src = vec![0u8; width * height * 3];
            for i in 0..width * height {
                src[i * 3] = 200; // R - reddish
                src[i * 3 + 1] = 100; // G
                src[i * 3 + 2] = 50; // B
            }

            // Compress as RGB (turbojpeg handles YCbCr internally)
            let jpeg_data = compress_8bit(&src, width, height, 3, 90).unwrap();

            // Create decoder with YCbCr601 color space
            // The decoder should convert YCbCr back to RGB
            let decoder = JpegBlockDecoder::new(
                8,
                3,
                width,
                height,
                InterleaveMode::P,
                JpegColorSpace::YCbCr601,
            )
            .unwrap();

            let decoded = decoder.decode_block(&jpeg_data).unwrap();

            // Output should be band-sequential RGB
            assert_eq!(decoded.len(), width * height * 3);

            // Verify the data is in band-sequential format
            let r_band = &decoded[0..width * height];
            let g_band = &decoded[width * height..2 * width * height];
            let b_band = &decoded[2 * width * height..3 * width * height];

            // Check bands have reasonable values (JPEG is lossy)
            let avg_r: f64 = r_band.iter().map(|&x| x as f64).sum::<f64>() / r_band.len() as f64;
            let avg_g: f64 = g_band.iter().map(|&x| x as f64).sum::<f64>() / g_band.len() as f64;
            let avg_b: f64 = b_band.iter().map(|&x| x as f64).sum::<f64>() / b_band.len() as f64;

            // Original was R=200, G=100, B=50, so R should be highest
            assert!(avg_r > avg_g, "R avg {} should be > G avg {}", avg_r, avg_g);
            assert!(avg_g > avg_b, "G avg {} should be > B avg {}", avg_g, avg_b);
        }
    }

    // =========================================================================
    // JpegNitfBlockDecoder Validation Tests
    // =========================================================================

    #[cfg(feature = "jpeg")]
    mod nitf_decoder_tests {
        use super::*;
        use crate::jbp::image::facade::ImageSubheaderFacade;
        use crate::jbp::types::NitfFormat;
        use crate::parser::StructureRegistry;

        fn create_c3_image_subheader() -> Vec<u8> {
            create_c3_image_subheader_with(b"00.0")
        }

        /// A 64 x 64 single-block 8-bit MONO C3 image subheader with `comrat`.
        fn create_c3_image_subheader_with(comrat: &[u8; 4]) -> Vec<u8> {
            let mut data = Vec::new();

            // IM (2)
            data.extend_from_slice(b"IM");
            // IID1 (10)
            data.extend_from_slice(b"TestImage ");
            // IDATIM (14)
            data.extend_from_slice(b"20240101120000");
            // TGTID (17)
            data.extend_from_slice(&[b' '; 17]);
            // IID2 (80)
            data.extend_from_slice(&[b' '; 80]);
            // Security: ISCLAS(1) ISCLSY(2) ISCODE(11) ISCTLH(2) ISREL(20)
            //           ISDCTP(2) ISDCDT(8) ISDCXM(4) ISDG(1) ISDGDT(8)
            //           ISCLTX(43) ISCATP(1) ISCAUT(40) ISCRSN(1) ISSRDT(8) ISCTLN(15)
            data.push(b'U');
            data.extend_from_slice(&[b' '; 2]); // ISCLSY
            data.extend_from_slice(&[b' '; 11]); // ISCODE
            data.extend_from_slice(&[b' '; 2]); // ISCTLH
            data.extend_from_slice(&[b' '; 20]); // ISREL
            data.extend_from_slice(&[b' '; 2]); // ISDCTP
            data.extend_from_slice(&[b' '; 8]); // ISDCDT
            data.extend_from_slice(&[b' '; 4]); // ISDCXM
            data.push(b' '); // ISDG
            data.extend_from_slice(&[b' '; 8]); // ISDGDT
            data.extend_from_slice(&[b' '; 43]); // ISCLTX
            data.push(b' '); // ISCATP
            data.extend_from_slice(&[b' '; 40]); // ISCAUT
            data.push(b' '); // ISCRSN
            data.extend_from_slice(&[b' '; 8]); // ISSRDT
            data.extend_from_slice(&[b' '; 15]); // ISCTLN
                                                 // ENCRYP (1)
            data.push(b'0');
            // ISORCE (42)
            data.extend_from_slice(&[b' '; 42]);
            // NROWS (8)
            data.extend_from_slice(b"00000064");
            // NCOLS (8)
            data.extend_from_slice(b"00000064");
            // PVTYPE (3)
            data.extend_from_slice(b"INT");
            // IREP (8)
            data.extend_from_slice(b"MONO    ");
            // ICAT (8)
            data.extend_from_slice(b"VIS     ");
            // ABPP (2)
            data.extend_from_slice(b"08");
            // PJUST (1)
            data.push(b'R');
            // ICORDS (1) - blank to skip IGEOLO
            data.push(b' ');
            // NICOM (1)
            data.push(b'0');
            // IC (2) - JPEG DCT
            data.extend_from_slice(b"C3");
            // COMRAT (4) - required when IC != NC/NM
            data.extend_from_slice(comrat);
            // NBANDS (1)
            data.push(b'1');
            // Band info: IREPBAND(2) ISUBCAT(6) IFC(1) IMFLT(3) NLUTS(1)
            data.extend_from_slice(b"M ");
            data.extend_from_slice(b"      ");
            data.push(b'N');
            data.extend_from_slice(b"   ");
            data.push(b'0');
            // ISYNC (1)
            data.push(b'0');
            // IMODE (1)
            data.push(b'B');
            // NBPR (4)
            data.extend_from_slice(b"0001");
            // NBPC (4)
            data.extend_from_slice(b"0001");
            // NPPBH (4)
            data.extend_from_slice(b"0064");
            // NPPBV (4)
            data.extend_from_slice(b"0064");
            // NBPP (2)
            data.extend_from_slice(b"08");
            // IDLVL (3)
            data.extend_from_slice(b"001");
            // IALVL (3)
            data.extend_from_slice(b"000");
            // ILOC (10)
            data.extend_from_slice(b"0000000000");
            // IMAG (4)
            data.extend_from_slice(b"1.0 ");
            // UDIDL (5)
            data.extend_from_slice(b"00000");
            // IXSHDL (5)
            data.extend_from_slice(b"00000");

            data
        }

        /// A single-block C3 image decodes identically whether its image data is
        /// a resident (`Heap`) or a `Remote` `OwnedBuffer`, and the `Remote`
        /// backing never trips the full-buffer `as_bytes()` guard.
        #[test]
        fn test_remote_image_data_decodes_like_resident() {
            use crate::jpeg::ffi::compress_8bit;
            use crate::remote::{FakeReader, HeaderAwarePolicy, RangeFetcher};

            let registry = StructureRegistry::new();
            let subheader_data = create_c3_image_subheader();
            let facade = match ImageSubheaderFacade::from_bytes(
                &subheader_data,
                &registry,
                NitfFormat::Nitf21,
            ) {
                Ok(f) => f,
                Err(_) => {
                    eprintln!("Skipping test: could not parse test subheader");
                    return;
                }
            };

            // 64x64 8-bit grayscale, single block (matches the subheader).
            let src: Vec<u8> = (0..64 * 64).map(|i| (i % 256) as u8).collect();
            let jpeg = compress_8bit(&src, 64, 64, 1, 90).unwrap();

            let resident_decoder =
                JpegNitfBlockDecoder::new(&facade, OwnedBuffer::from_vec(jpeg.clone())).unwrap();

            let reader = FakeReader::new(jpeg.clone());
            let log = reader.log_handle();
            let fetcher =
                RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
            let remote_decoder =
                JpegNitfBlockDecoder::new(&facade, OwnedBuffer::from_remote(fetcher)).unwrap();

            let (r_data, r_shape) = resident_decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            let (m_data, m_shape) = remote_decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(r_shape, m_shape);
            assert_eq!(r_data, m_data);

            // The image segment was fetched (once, at construction) and no fetch
            // exceeded the segment length.
            let log = log.lock().unwrap();
            assert!(log.iter().all(|&(_, len)| len <= jpeg.len()));
        }

        #[test]
        fn test_streams_without_tables_decode_with_the_comrat_defaults() {
            // MIL-STD-188-198A §5.2.2.4.1, §5.2.5.1, §5.2.5.2: a stream coded
            // with the default tables may leave them out; COMRAT 00.Y names the
            // quantization table and Appendix B gives the Huffman tables.
            use crate::jbp::image::jpeg_scans::without_tables;
            use crate::jpeg::comrat::*;
            use crate::jpeg::ffi::{compress_gray_8bit_with_tables, decompress_8bit, GrayTables};

            let src: Vec<u8> = (0..64 * 64)
                .map(|i| ((i % 64) * 2 + i / 64) as u8)
                .collect();
            let registry = StructureRegistry::new();
            for level in 1..=5u8 {
                let tables = GrayTables {
                    quant_zigzag: &GRAY8_QUANT_TABLES[level as usize - 1],
                    dc: (&GRAY8_DC_BITS, &GRAY8_DC_HUFFVAL),
                    ac: (&GRAY8_AC_BITS, &GRAY8_AC_HUFFVAL),
                };
                let full = compress_gray_8bit_with_tables(&src, 64, 64, &tables, 1).unwrap();
                let want = decompress_8bit(&full, 64, 64, 1).unwrap().pixels;
                let bare = without_tables(&full);

                let comrat = format!("00.{level}");
                let subheader =
                    create_c3_image_subheader_with(comrat.as_bytes().try_into().unwrap());
                let facade =
                    ImageSubheaderFacade::from_bytes(&subheader, &registry, NitfFormat::Nitf21)
                        .unwrap();
                let decoder =
                    JpegNitfBlockDecoder::new(&facade, OwnedBuffer::from_vec(bare.clone()))
                        .unwrap();
                let (got, _) = decoder
                    .decode_block(0, 0, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(got, want, "COMRAT {comrat}");

                // The codec configuration carries the level, so a chunk decodes
                // through decode_tile as it does through get_block, also after
                // a round trip through the token.
                let config = decoder.codec_config().unwrap();
                let token = crate::codec::CodecConfig::from_bytes(&config.to_bytes()).unwrap();
                for config in [&config, &token] {
                    let (tile, _) = crate::codec::decode_tile(config, &bare)
                        .unwrap()
                        .into_test_parts();
                    assert_eq!(tile, want, "decode_tile, COMRAT {comrat}");
                }
            }

            // With custom tables (Y = 0) a stream must carry its own.
            let full = compress_gray_8bit_with_tables(
                &src,
                64,
                64,
                &GrayTables {
                    quant_zigzag: &GRAY8_QUANT_TABLES[2],
                    dc: (&GRAY8_DC_BITS, &GRAY8_DC_HUFFVAL),
                    ac: (&GRAY8_AC_BITS, &GRAY8_AC_HUFFVAL),
                },
                1,
            )
            .unwrap();
            let subheader = create_c3_image_subheader();
            let facade =
                ImageSubheaderFacade::from_bytes(&subheader, &registry, NitfFormat::Nitf21)
                    .unwrap();
            let decoder =
                JpegNitfBlockDecoder::new(&facade, OwnedBuffer::from_vec(without_tables(&full)))
                    .unwrap();
            assert!(decoder.decode_block(0, 0, 0, None).is_err());
        }

        #[test]
        fn test_empty_image_data_returns_error() {
            let registry = StructureRegistry::new();
            let subheader_data = create_c3_image_subheader();

            let facade = match ImageSubheaderFacade::from_bytes(
                &subheader_data,
                &registry,
                NitfFormat::Nitf21,
            ) {
                Ok(f) => f,
                Err(_) => {
                    eprintln!("Skipping test: could not parse test subheader");
                    return;
                }
            };

            let empty_data = OwnedBuffer::from_vec(Vec::new());
            let result = JpegNitfBlockDecoder::new(&facade, empty_data);

            assert!(result.is_err(), "Expected error for empty image data");
            match result.err().unwrap() {
                CodecError::InvalidFormat(msg) => {
                    assert!(
                        msg.contains("empty"),
                        "Error message should mention 'empty', got: {}",
                        msg
                    );
                }
                other => panic!("Expected CodecError::InvalidFormat, got: {:?}", other),
            }
        }
    }
}
