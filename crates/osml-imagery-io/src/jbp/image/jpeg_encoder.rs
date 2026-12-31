//! JPEG DCT block encoder.
//!
//! This module provides the JpegBlockEncoder for encoding image blocks
//! to JPEG DCT format for NITF image segments.
//!
//! # Supported Configurations
//!
//! The layouts are those of MIL-STD-188-198A §4.15 and §5.2.3.3:
//!
//! | Configuration | Bands | IMODE | Layout |
//! |--------------|-------|-------|--------|
//! | Mono 8-bit | 1 | B, P, S | One one-component frame per block |
//! | Mono 12-bit | 1 | B | Not supported (returns error) |
//! | RGB 24-bit | 3 | P | One frame per block, one interleaved scan: YCbCr601 4:2:0 (IREP=YCbCr601), or RGB at full resolution (IREP=RGB) |
//! | RGB 24-bit | 3 | B | One frame per block, one scan per band, no colour transform |
//! | Multiband 8-bit | 2-999 | S | One one-band frame per block per band, band-major |
//!
//! # Requirements
//! - 2.1: Encode JPEG DCT compressed blocks (IC=C3)
//! - 2.2: Encode 8-bit monochrome JPEG blocks
//! - 2.3: Return error for 12-bit JPEG requests
//! - 2.4: Encode 3-band RGB images (IMODE=P)
//! - 2.5: Convert RGB to YCbCr601 before compression
//! - 2.6: Encode multiband images (IMODE=B with 3 bands, or S)

use std::collections::HashSet;

use crate::error::CodecError;
use crate::jbp::image::encoder::BlockEncoder;
use crate::jbp::image::types::InterleaveMode;

use crate::jbp::image::jpeg_decoder::JpegColorSpace;

use crate::jpeg::comrat::JpegTables;

#[cfg(feature = "jpeg")]
use super::jpeg_scans::{merge_band_streams, with_nitf_app6, NitfApp6};

/// What the NITF application data segment of every JPEG stream records about
/// the image as a whole (MIL-STD-188-198A Table XV), which a block encoder
/// cannot see: masked images are encoded with one one-block encoder per block,
/// or per block and band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegImageInfo {
    /// The image subheader's IMODE.
    pub imode: InterleaveMode,
    /// Image blocks per row (NBPR).
    pub blocks_per_row: u32,
    /// Image blocks per column (NBPC).
    pub blocks_per_column: u32,
    /// Whether the image is RGB rather than monochrome.
    pub rgb: bool,
    /// Whether a three-band IMODE=P frame is coded in YCbCr601 rather than
    /// directly in RGB (MIL-STD-188-198A §5.1.1.2.1): its IREP is YCbCr601.
    pub ycbcr: bool,
    /// Actual bits per pixel (ABPP), the original sample precision.
    pub abpp: u8,
}

impl JpegImageInfo {
    /// The information for an image of `nbands` bands with the given IREP and
    /// ABPP. Under IMODE B and P a three-band frame is RGB (MIL-STD-188-198A
    /// Tables VI, VII); under S each band is its own frame, so the image is RGB
    /// only when its IREP says so. A three-band IMODE=P frame is coded in
    /// YCbCr601 when the IREP is YCbCr601, and directly in RGB otherwise; an
    /// IMODE=B frame always codes the bands directly (Table VII).
    pub fn new(
        imode: InterleaveMode,
        nbands: u32,
        irep: &str,
        abpp: u32,
        blocks_per_row: u32,
        blocks_per_column: u32,
    ) -> Self {
        Self {
            imode,
            blocks_per_row,
            blocks_per_column,
            rgb: nbands == 3 && (imode != InterleaveMode::S || irep.trim() == "RGB"),
            ycbcr: nbands == 3 && imode == InterleaveMode::P && irep.trim() == "YCbCr601",
            abpp: abpp.clamp(1, 16) as u8,
        }
    }
}

/// MCU rows per restart interval. MIL-STD-188-198A §5.2.3.3.1.4 and §5.2.3.3.5.3
/// require restart markers with an interval of at most the MCUs in a block-row,
/// for every IMODE, precision, and component count; one MCU row is that bound.
#[cfg(feature = "jpeg")]
const RESTART_ROWS: u16 = 1;

/// Block encoder for JPEG DCT compressed imagery.
///
/// Encodes image blocks to JPEG format for NITF files with IC=C3, M3, or I1.
#[derive(Debug)]
pub struct JpegBlockEncoder {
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
    /// The quantization and Huffman tables of the streams
    tables: JpegTables,
    /// The image the blocks belong to, for each stream's APP6 segment
    image: JpegImageInfo,
}

impl JpegBlockEncoder {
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

    /// Get the interleave mode.
    #[cfg(test)]
    pub fn imode(&self) -> InterleaveMode {
        self.imode
    }

    /// Get the color space.
    #[cfg(test)]
    pub fn color_space(&self) -> JpegColorSpace {
        self.color_space
    }

    /// Get the tables the streams are coded with.
    #[cfg(test)]
    pub fn tables(&self) -> JpegTables {
        self.tables
    }

    /// Create a new JPEG block encoder.
    ///
    /// # Arguments
    /// * `bits_per_pixel` - Bits per pixel (8 or 12)
    /// * `num_bands` - Number of image bands
    /// * `block_width` - Width of each block in pixels
    /// * `block_height` - Height of each block in pixels
    /// * `imode` - Interleave mode (B, P, R, or S)
    /// * `color_space` - Color space for encoding
    /// * `quality` - JPEG quality factor (1-100)
    ///
    /// # Requirements
    /// - 2.1, 2.2, 2.4: Basic encoder construction
    pub fn new(
        bits_per_pixel: u8,
        num_bands: usize,
        block_width: usize,
        block_height: usize,
        imode: InterleaveMode,
        color_space: JpegColorSpace,
        quality: u8,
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

        // Validate quality
        if quality == 0 || quality > 100 {
            return Err(CodecError::InvalidFormat(format!(
                "Quality must be 1-100, got {}",
                quality
            )));
        }

        // Validate color space vs band count
        match color_space {
            JpegColorSpace::Grayscale => {
                // Grayscale can be used for single band or multiband (each band encoded separately)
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
            tables: JpegTables::Quality(quality),
            image: JpegImageInfo {
                imode,
                blocks_per_row: 1,
                blocks_per_column: 1,
                rgb: num_bands == 3 && imode != InterleaveMode::S,
                ycbcr: color_space == JpegColorSpace::YCbCr601,
                abpp: bits_per_pixel,
            },
        })
    }

    /// Codes the streams with `tables` instead of libjpeg's at the quality
    /// given to [`Self::new`]. The MIL-STD-188-198A default tables are for
    /// 8-bit gray scale only (Appendix A §40.2, Appendix B §40.1.2).
    pub fn with_tables(mut self, tables: JpegTables) -> Result<Self, CodecError> {
        match tables {
            JpegTables::Default(level) => {
                if !(1..=5).contains(&level) {
                    return Err(CodecError::InvalidFormat(format!(
                        "default JPEG table quality level must be 1-5, got {level}"
                    )));
                }
                if self.bits_per_pixel != 8 || self.color_space != JpegColorSpace::Grayscale {
                    return Err(CodecError::Unsupported(
                        "MIL-STD-188-198A defines default JPEG tables for 8-bit gray scale \
                         imagery only"
                            .into(),
                    ));
                }
            }
            JpegTables::Quality(quality) => {
                if quality == 0 || quality > 100 {
                    return Err(CodecError::InvalidFormat(format!(
                        "Quality must be 1-100, got {quality}"
                    )));
                }
            }
        }
        self.tables = tables;
        Ok(self)
    }

    /// The libjpeg quality factor of streams not coded with default tables.
    #[cfg(feature = "jpeg")]
    fn quality(&self) -> u8 {
        match self.tables {
            JpegTables::Quality(q) => q,
            JpegTables::Default(_) => crate::jpeg::comrat::DEFAULT_JPEG_QUALITY,
        }
    }

    /// Sets the image the encoded blocks belong to (by default a one-block
    /// image of this encoder's IMODE and band count).
    pub fn with_image(mut self, image: JpegImageInfo) -> Self {
        self.image = image;
        self
    }

    /// The APP6 segment for a stream coded in `stream_color` (Table XV).
    #[cfg(feature = "jpeg")]
    fn app6(&self, stream_color: u8) -> NitfApp6 {
        let clamp = |n: u32| n.min(u16::MAX as u32) as u16;
        NitfApp6 {
            imode: self.image.imode.to_char() as u8,
            blocks_per_row: clamp(self.image.blocks_per_row),
            blocks_per_column: clamp(self.image.blocks_per_column),
            image_color: u8::from(self.image.rgb),
            image_bits: self.image.abpp,
            stream_color,
            stream_bits: self.bits_per_pixel,
            quality: match self.tables {
                JpegTables::Default(level) => level,
                JpegTables::Quality(_) => 0,
            },
        }
    }

    /// Encode a block to JPEG format.
    ///
    /// # Arguments
    /// * `pixel_data` - The raw pixel data in band-sequential format (BSQ).
    ///   For 8-bit images, each byte is one pixel value.
    ///   For 12-bit images, each pixel is stored as 2 bytes (little-endian u16).
    ///
    /// # Returns
    /// The JPEG compressed data.
    ///
    /// # Requirements
    /// - 2.2: 8-bit grayscale encoding
    /// - 2.3: 12-bit returns error (not supported)
    /// - 2.4: 8-bit RGB encoding
    /// - 2.5: YCbCr601 color space handling
    #[cfg(feature = "jpeg")]
    pub fn encode_block(&self, pixel_data: &[u8]) -> Result<Vec<u8>, CodecError> {
        use crate::jpeg::ffi;

        // Validate input size
        let expected_size = self.expected_input_size();
        if pixel_data.len() != expected_size {
            return Err(CodecError::Encode(format!(
                "Input buffer size {} doesn't match expected size {} ({}x{}x{} bands, {} bits)",
                pixel_data.len(),
                expected_size,
                self.block_width,
                self.block_height,
                self.num_bands,
                self.bits_per_pixel
            )));
        }

        if self.bits_per_pixel == 12 {
            // 12-bit encoding is not supported
            return Err(CodecError::Unsupported(
                "12-bit JPEG encoding is not supported. \
                 Consider using JPEG 2000 (IC=C8) or uncompressed format (IC=NC) instead."
                    .into(),
            ));
        }

        // 8-bit encoding. Every stream has restart markers and starts with the
        // APP6 segment, in place of TurboJPEG's JFIF APP0 (MIL-STD-188-198A
        // §5.2.3.3.1.4, §5.2.3.3.5.5.1).
        match self.color_space {
            JpegColorSpace::Grayscale if self.num_bands == 1 => self.encode_band(pixel_data),
            JpegColorSpace::Grayscale => Err(CodecError::Encode(format!(
                "a {}-band block has no single grayscale JPEG stream; encode each band",
                self.num_bands
            ))),
            JpegColorSpace::YCbCr601 if self.imode == InterleaveMode::P => {
                // TurboJPEG converts the RGB samples to YCbCr601 and subsamples
                // the chrominance 4:2:0 (MIL-STD-188-198A §5.1.1.2.1.2-.4).
                let interleaved = self.band_sequential_to_pixel(pixel_data);
                let stream = ffi::compress_8bit_with_restarts(
                    &interleaved,
                    self.block_width,
                    self.block_height,
                    3,
                    self.quality(),
                    RESTART_ROWS,
                )?;
                with_nitf_app6(&stream, &self.app6(2))
            }
            JpegColorSpace::Rgb if self.imode == InterleaveMode::P => {
                // The R, G, B components as they are, at full resolution
                // (MIL-STD-188-198A §5.1.1.2.1.1).
                let interleaved = self.band_sequential_to_pixel(pixel_data);
                let stream = ffi::compress_8bit_rgb_with_restarts(
                    &interleaved,
                    self.block_width,
                    self.block_height,
                    self.quality(),
                    RESTART_ROWS,
                )?;
                with_nitf_app6(&stream, &self.app6(1))
            }
            JpegColorSpace::Rgb | JpegColorSpace::YCbCr601 => {
                // IMODE=B: one frame with one scan per band, coding the bands
                // directly (MIL-STD-188-198A §5.2.3.3.1.3, Table VII).
                let plane = self.block_width * self.block_height;
                let streams = pixel_data
                    .chunks_exact(plane)
                    .map(|band| self.compress_band(band))
                    .collect::<Result<Vec<_>, _>>()?;
                with_nitf_app6(&merge_band_streams(&streams)?, &self.app6(1))
            }
        }
    }

    /// Encode one band of a block (`block_width x block_height` samples) as a
    /// one-component JPEG stream.
    ///
    /// The stream's APP6 segment records the image's colour as the stream's:
    /// the band is coded as it is, with no colour transform.
    #[cfg(feature = "jpeg")]
    pub fn encode_band(&self, band: &[u8]) -> Result<Vec<u8>, CodecError> {
        let stream = self.compress_band(band)?;
        with_nitf_app6(&stream, &self.app6(u8::from(self.image.rgb)))
    }

    /// One band of a block as TurboJPEG writes it, with restart markers.
    #[cfg(feature = "jpeg")]
    fn compress_band(&self, band: &[u8]) -> Result<Vec<u8>, CodecError> {
        if self.bits_per_pixel == 12 {
            return Err(CodecError::Unsupported(
                "12-bit JPEG encoding is not supported. \
                 Consider using JPEG 2000 (IC=C8) or uncompressed format (IC=NC) instead."
                    .into(),
            ));
        }
        use crate::jpeg::comrat as tables;
        use crate::jpeg::ffi;
        match self.tables {
            // The tables of Table A-I level `level` and Appendix B. They are not
            // placed in the stream (MIL-STD-188-198A §5.2.2.4.1, §5.2.2.5.1.8):
            // `with_nitf_app6` removes them, as the APP6 quality is `level`.
            JpegTables::Default(level) => ffi::compress_gray_8bit_with_tables(
                band,
                self.block_width,
                self.block_height,
                &ffi::GrayTables {
                    quant_zigzag: &tables::GRAY8_QUANT_TABLES[level as usize - 1],
                    dc: (&tables::GRAY8_DC_BITS, &tables::GRAY8_DC_HUFFVAL),
                    ac: (&tables::GRAY8_AC_BITS, &tables::GRAY8_AC_HUFFVAL),
                },
                RESTART_ROWS,
            ),
            JpegTables::Quality(quality) => ffi::compress_8bit_with_restarts(
                band,
                self.block_width,
                self.block_height,
                1,
                quality,
                RESTART_ROWS,
            ),
        }
    }

    /// Encode a block to JPEG format (stub when libjpeg-turbo is not available).
    #[cfg(not(feature = "jpeg"))]
    pub fn encode_block(&self, _pixel_data: &[u8]) -> Result<Vec<u8>, CodecError> {
        Err(CodecError::Unsupported(
            "JPEG encoding requires the jpeg feature".into(),
        ))
    }

    /// Calculate the expected input buffer size.
    fn expected_input_size(&self) -> usize {
        let pixels_per_band = self.block_width * self.block_height;
        let bytes_per_pixel = if self.bits_per_pixel == 12 { 2 } else { 1 };
        pixels_per_band * self.num_bands * bytes_per_pixel
    }

    /// Convert band-sequential data to pixel-interleaved format.
    ///
    /// Input: RRR...GGG...BBB... (band sequential)
    /// Output: RGBRGBRGB... (pixel interleaved)
    fn band_sequential_to_pixel(&self, data: &[u8]) -> Vec<u8> {
        let num_pixels = self.block_width * self.block_height;
        let num_bands = 3; // Only used for RGB/YCbCr
        let mut output = vec![0u8; num_pixels * num_bands];

        for pixel in 0..num_pixels {
            for band in 0..num_bands {
                output[pixel * num_bands + band] = data[band * num_pixels + pixel];
            }
        }

        output
    }
}

// =============================================================================
// JpegNitfBlockEncoder - JPEG DCT encoder for NITF (IC=C3, M3, I1)
// =============================================================================

/// Block encoder for JPEG DCT compressed NITF imagery (IC=C3, M3, I1).
///
/// This encoder wraps the [`JpegBlockEncoder`] and implements the [`BlockEncoder`]
/// trait for integration with the JBP image writer infrastructure.
///
/// # Supported IC Codes
/// - `C3`: JPEG DCT compressed imagery
/// - `M3`: JPEG DCT compressed imagery with block mask
/// - `I1`: Downsampled JPEG (single block ≤2048×2048)
///
/// # Requirements
/// - 2.1: Encode JPEG DCT compressed blocks (IC=C3)
/// - 2.2: Encode 8-bit monochrome JPEG blocks
/// - 2.3: Return error for 12-bit JPEG (not supported)
/// - 2.4: Encode 3-band RGB images (IMODE=P)
/// - 2.5: Convert RGB to YCbCr601 before compression
/// - 2.6: Encode multiband images (IMODE=B or S)
#[cfg(feature = "jpeg")]
pub struct JpegNitfBlockEncoder {
    /// The underlying JPEG encoder
    jpeg_encoder: JpegBlockEncoder,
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
    ///
    /// Used at construction to derive `bytes_per_pixel`; retained on the struct
    /// for diagnostics but not read back thereafter.
    #[allow(dead_code)]
    nbpp: u8,
    /// Accumulated encoded data buffer (IMODE B or P: every block's stream)
    encoded_data: Vec<u8>,
    /// IMODE=S with more than one band: each band's streams, block by block.
    /// They are written band-major (MIL-STD-188-198A §5.2.3.3.2.2).
    band_data: Vec<Vec<u8>>,
    /// Track which blocks have been encoded
    encoded_blocks: HashSet<(u32, u32)>,
    /// Bytes per pixel
    bytes_per_pixel: usize,
}

#[cfg(feature = "jpeg")]
impl JpegNitfBlockEncoder {
    /// Create a new JPEG NITF block encoder.
    ///
    /// # Arguments
    /// * `ic` - Image compression code (C3, M3, or I1)
    /// * `nrows` - Image height in pixels
    /// * `ncols` - Image width in pixels
    /// * `nbands` - Number of bands
    /// * `nbpp` - Bits per pixel (8 or 12)
    /// * `imode` - Interleave mode
    /// * `nppbh` - Block width in pixels
    /// * `nppbv` - Block height in pixels
    /// * `tables` - The tables the streams are coded with (see
    ///   [`JpegComrat::for_write`](crate::jpeg::comrat::JpegComrat::for_write)); by
    ///   default libjpeg's at the default quality
    /// * `image` - The image the blocks belong to; by default this encoder's
    ///   own image, IMODE, and block grid
    ///
    /// # Returns
    /// A new `JpegNitfBlockEncoder` or an error if parameters are invalid.
    ///
    /// # Requirements
    /// - 2.1: JPEG DCT encoding support
    /// - 4.4: I1 dimension constraint validation (≤2048×2048)
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ic: &str,
        nrows: u32,
        ncols: u32,
        nbands: u32,
        nbpp: u8,
        imode: InterleaveMode,
        nppbh: u32,
        nppbv: u32,
        tables: Option<JpegTables>,
        image: Option<&JpegImageInfo>,
    ) -> Result<Self, CodecError> {
        let ic_trimmed = ic.trim().to_string();

        // Validate I1 dimension constraint (Requirement 4.4)
        if ic_trimmed == "I1" && (nrows > 2048 || ncols > 2048) {
            return Err(CodecError::InvalidFormat(format!(
                "IC=I1 (Downsampled JPEG) requires dimensions ≤2048×2048, got {}×{}",
                ncols, nrows
            )));
        }

        let color_space = layout_color_space(nbands, imode, image)?;

        // Calculate block grid
        let nbpr = ncols.div_ceil(nppbh);
        let nbpc = nrows.div_ceil(nppbv);

        // Create the underlying JPEG encoder
        let jpeg_encoder = JpegBlockEncoder::new(
            nbpp,
            nbands as usize,
            nppbh as usize,
            nppbv as usize,
            imode,
            color_space,
            crate::jpeg::comrat::DEFAULT_JPEG_QUALITY,
        )?
        .with_tables(tables.unwrap_or(JpegTables::Quality(
            crate::jpeg::comrat::DEFAULT_JPEG_QUALITY,
        )))?;
        let image = image.copied().unwrap_or(JpegImageInfo {
            blocks_per_row: nbpr,
            blocks_per_column: nbpc,
            ..jpeg_encoder.image
        });
        let jpeg_encoder = jpeg_encoder.with_image(image);

        // Calculate bytes per pixel
        let bytes_per_pixel = (nbpp as usize).div_ceil(8);

        Ok(Self {
            jpeg_encoder,
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            encoded_data: Vec::new(),
            band_data: if imode == InterleaveMode::S && nbands > 1 {
                vec![Vec::new(); nbands as usize]
            } else {
                Vec::new()
            },
            encoded_blocks: HashSet::new(),
            bytes_per_pixel,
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
}

#[cfg(feature = "jpeg")]
impl BlockEncoder for JpegNitfBlockEncoder {
    fn encode_block(
        &mut self,
        block_row: u32,
        block_col: u32,
        data: &[u8],
        shape: [u32; 3],
    ) -> Result<(), CodecError> {
        // Validate block coordinates
        if block_row >= self.nbpc || block_col >= self.nbpr {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }

        // Validate data size matches shape
        let expected_size =
            (shape[0] as usize) * (shape[1] as usize) * (shape[2] as usize) * self.bytes_per_pixel;
        if data.len() != expected_size {
            return Err(CodecError::Encode(format!(
                "Data size {} doesn't match shape {:?} with {} bytes/pixel (expected {})",
                data.len(),
                shape,
                self.bytes_per_pixel,
                expected_size
            )));
        }

        // Get actual block dimensions for edge blocks
        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);

        // For edge blocks, we may need to handle partial data
        // The input data should already be sized for the actual block dimensions
        if shape[1] != actual_rows || shape[2] != actual_cols {
            return Err(CodecError::Encode(format!(
                "Block shape {:?} doesn't match expected dimensions ({}, {})",
                shape, actual_rows, actual_cols
            )));
        }

        // Every block is encoded at full NPPBV x NPPBH (JBP-2021.2-063/064);
        // edge blocks are filled by replication first.
        let padded_buf;
        let data_to_encode = if actual_rows < self.nppbv || actual_cols < self.nppbh {
            padded_buf = fill_edge_block(
                data,
                self.nbands as usize,
                [actual_rows as usize, actual_cols as usize],
                [self.nppbv as usize, self.nppbh as usize],
                self.bytes_per_pixel,
            );
            &padded_buf
        } else {
            data
        };

        if self.band_data.is_empty() {
            // IMODE B or P: one stream per block holding every band (one band,
            // or three in one frame). For NITF JPEG each block is stored in order.
            let jpeg_data = self.jpeg_encoder.encode_block(data_to_encode)?;
            self.encoded_data.extend_from_slice(&jpeg_data);
        } else {
            // IMODE=S: one stream per band of the block.
            let plane = (self.nppbv * self.nppbh) as usize * self.bytes_per_pixel;
            for (band, out) in data_to_encode
                .chunks_exact(plane)
                .zip(self.band_data.iter_mut())
            {
                out.extend_from_slice(&self.jpeg_encoder.encode_band(band)?);
            }
        }

        // Track encoded block
        self.encoded_blocks.insert((block_row, block_col));

        Ok(())
    }

    fn finalize(self: Box<Self>) -> Result<Vec<u8>, CodecError> {
        // Verify all blocks were encoded
        let expected_blocks = self.nbpc * self.nbpr;
        if self.encoded_blocks.len() != expected_blocks as usize {
            return Err(CodecError::Encode(format!(
                "Incomplete encoding: {} of {} blocks encoded",
                self.encoded_blocks.len(),
                expected_blocks
            )));
        }

        if self.band_data.is_empty() {
            Ok(self.encoded_data)
        } else {
            Ok(self.band_data.concat())
        }
    }

    #[cfg(test)]
    fn block_grid_size(&self) -> (u32, u32) {
        (self.nbpc, self.nbpr)
    }

    #[cfg(test)]
    fn block_dimensions(&self) -> (u32, u32) {
        (self.nppbv, self.nppbh)
    }
}

/// The colour space a block's JPEG stream is coded in, from the band count and
/// IMODE, or an error for a combination MIL-STD-188-198A does not define.
///
/// A frame has one or three components (Table IV), so under IMODE B and P a
/// block holds one band, or three as one frame: one interleaved scan for P, one
/// scan per band for B (§5.2.3.3.1.3). Under S each band of a block is its own
/// one-component frame, for two or more bands (§5.2.3.3.2.2). JBP §5.13.2.32 gives
/// JPEG DCT no IMODE=R layout. Three bands under P are coded in YCbCr601 unless
/// `image` says the image is coded directly in RGB; under B they are always
/// coded directly (Table VII).
#[cfg(feature = "jpeg")]
fn layout_color_space(
    nbands: u32,
    imode: InterleaveMode,
    image: Option<&JpegImageInfo>,
) -> Result<JpegColorSpace, CodecError> {
    match (imode, nbands) {
        (InterleaveMode::R, _) => Err(CodecError::Unsupported(
            "JPEG DCT has no IMODE=R layout (JBP §5.13.2.32); use B, P, or S".into(),
        )),
        (InterleaveMode::S, 1) => Err(CodecError::Unsupported(
            "JPEG DCT with IMODE=S needs more than one band (MIL-STD-188-198A \
             §5.2.3.3.2.2); use IMODE=B for a single band"
                .into(),
        )),
        (_, 1) | (InterleaveMode::S, _) => Ok(JpegColorSpace::Grayscale),
        // Three interleaved components are YCbCr601 unless the image is
        // coded directly in RGB (MIL-STD-188-198A §5.1.1.2.1).
        (InterleaveMode::P, 3) if image.is_none_or(|i| i.ycbcr) => Ok(JpegColorSpace::YCbCr601),
        (InterleaveMode::B | InterleaveMode::P, 3) => Ok(JpegColorSpace::Rgb),
        (_, n) => Err(CodecError::Unsupported(format!(
            "JPEG DCT with IMODE={} holds 1 or 3 bands in a frame (MIL-STD-188-198A \
             §5.2.3.3.1.3), got {n}; use IMODE=S for other band counts",
            imode.to_char()
        ))),
    }
}

/// Fills a clipped band-sequential edge block out to the full block size.
///
/// JBP-2021.2-063/064 require every block to be NPPBV x NPPBH, with fill rows
/// at the bottom and fill columns on the right, but leave the fill value open.
/// Each row is extended by repeating its last sample, then the last row is
/// repeated downward: the same sample replication MIL-STD-188-198A §5.1.1.1
/// mandates for partial 8x8 DCT blocks. A flat continuation keeps the boundary
/// DCT blocks free of the hard edge a constant fill would add, which would ring
/// into the valid pixels and cost bits. Readers crop the fill away.
///
/// `data` holds `nbands` planes of `actual[0] x actual[1]` samples of `bpp`
/// bytes; the result holds `nbands` planes of `full[0] x full[1]`.
#[cfg(any(test, feature = "jpeg"))]
pub(crate) fn fill_edge_block(
    data: &[u8],
    nbands: usize,
    actual: [usize; 2],
    full: [usize; 2],
    bpp: usize,
) -> Vec<u8> {
    let [act_h, act_w] = actual;
    let [full_h, full_w] = full;
    let act_row = act_w * bpp;
    let full_row = full_w * bpp;
    let mut buf = vec![0u8; nbands * full_h * full_row];
    if act_h == 0 || act_w == 0 {
        return buf;
    }
    for (src, dst) in data
        .chunks_exact(act_h * act_row)
        .zip(buf.chunks_exact_mut(full_h * full_row))
    {
        for (src_row, dst_row) in src
            .chunks_exact(act_row)
            .zip(dst.chunks_exact_mut(full_row))
        {
            dst_row[..act_row].copy_from_slice(src_row);
            let last = &src_row[act_row - bpp..];
            for fill in dst_row[act_row..].chunks_exact_mut(bpp) {
                fill.copy_from_slice(last);
            }
        }
        let (valid, fill_rows) = dst.split_at_mut(act_h * full_row);
        let last_row = &valid[(act_h - 1) * full_row..];
        for fill in fill_rows.chunks_exact_mut(full_row) {
            fill.copy_from_slice(last_row);
        }
    }
    buf
}

// Safety: JpegNitfBlockEncoder is thread-safe
// - jpeg_encoder contains only primitive types
// - All other fields are primitive types or standard collections
#[cfg(feature = "jpeg")]
unsafe impl Send for JpegNitfBlockEncoder {}

#[cfg(feature = "jpeg")]
unsafe impl Sync for JpegNitfBlockEncoder {}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Constructor Tests
    // =========================================================================

    #[test]
    fn test_new_8bit_grayscale() {
        let encoder = JpegBlockEncoder::new(
            8,
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(encoder.is_ok());
        let encoder = encoder.unwrap();
        assert_eq!(encoder.bits_per_pixel(), 8);
        assert_eq!(encoder.num_bands(), 1);
        assert_eq!(encoder.block_dimensions(), (64, 64));
        assert_eq!(encoder.tables(), JpegTables::Quality(75));
    }

    #[test]
    fn test_new_8bit_rgb() {
        let encoder =
            JpegBlockEncoder::new(8, 3, 64, 64, InterleaveMode::P, JpegColorSpace::Rgb, 90);
        assert!(encoder.is_ok());
        let encoder = encoder.unwrap();
        assert_eq!(encoder.num_bands(), 3);
        assert_eq!(encoder.color_space(), JpegColorSpace::Rgb);
        assert_eq!(encoder.imode(), InterleaveMode::P);
    }

    #[test]
    fn test_new_8bit_ycbcr() {
        let encoder = JpegBlockEncoder::new(
            8,
            3,
            64,
            64,
            InterleaveMode::P,
            JpegColorSpace::YCbCr601,
            85,
        );
        assert!(encoder.is_ok());
        let encoder = encoder.unwrap();
        assert_eq!(encoder.color_space(), JpegColorSpace::YCbCr601);
    }

    #[test]
    fn test_new_12bit_grayscale() {
        // 12-bit encoder can be created, but encoding will fail
        let encoder = JpegBlockEncoder::new(
            12,
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(encoder.is_ok());
        let encoder = encoder.unwrap();
        assert_eq!(encoder.bits_per_pixel(), 12);
    }

    #[test]
    fn test_new_multiband() {
        let encoder = JpegBlockEncoder::new(
            8,
            4,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(encoder.is_ok());
        let encoder = encoder.unwrap();
        assert_eq!(encoder.num_bands(), 4);
    }

    // =========================================================================
    // Validation Error Tests
    // =========================================================================

    #[test]
    fn test_invalid_bits_per_pixel() {
        let result = JpegBlockEncoder::new(
            16, // Invalid - only 8 or 12 supported
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::Unsupported(_))));
    }

    #[test]
    fn test_zero_bands() {
        let result = JpegBlockEncoder::new(
            8,
            0, // Invalid - must be at least 1
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_invalid_quality_zero() {
        let result = JpegBlockEncoder::new(
            8,
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            0, // Invalid - must be 1-100
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_invalid_quality_over_100() {
        let result = JpegBlockEncoder::new(
            8,
            1,
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            101, // Invalid - must be 1-100
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_rgb_wrong_band_count() {
        let result = JpegBlockEncoder::new(
            8,
            4, // Invalid - RGB requires 3 bands
            64,
            64,
            InterleaveMode::P,
            JpegColorSpace::Rgb,
            75,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::InvalidFormat(_))));
    }

    #[test]
    fn test_12bit_multiband_not_supported() {
        let result = JpegBlockEncoder::new(
            12,
            3, // Invalid - 12-bit only supports single band
            64,
            64,
            InterleaveMode::B,
            JpegColorSpace::Grayscale,
            75,
        );
        assert!(result.is_err());
        assert!(matches!(result, Err(CodecError::Unsupported(_))));
    }

    // =========================================================================
    // Band Sequential to Pixel Conversion Tests
    // =========================================================================

    #[test]
    fn test_band_sequential_to_pixel() {
        let encoder =
            JpegBlockEncoder::new(8, 3, 2, 2, InterleaveMode::P, JpegColorSpace::Rgb, 75).unwrap();

        // Input: RRR...GGG...BBB... (band sequential)
        let input = vec![
            1, 4, 7, 10, // R band
            2, 5, 8, 11, // G band
            3, 6, 9, 12, // B band
        ];

        let output = encoder.band_sequential_to_pixel(&input);

        // Expected: RGBRGBRGBRGB (pixel interleaved)
        let expected = vec![
            1, 2, 3, // pixel 0: R=1, G=2, B=3
            4, 5, 6, // pixel 1: R=4, G=5, B=6
            7, 8, 9, // pixel 2: R=7, G=8, B=9
            10, 11, 12, // pixel 3: R=10, G=11, B=12
        ];

        assert_eq!(output, expected);
    }

    #[test]
    fn fill_edge_block_replicates_last_column_and_row() {
        // Two bands of 2x2 filled to 3x4: columns repeat the row's last sample,
        // then the last row repeats downward.
        let data = [1, 2, 3, 4, 10, 20, 30, 40];
        let out = fill_edge_block(&data, 2, [2, 2], [3, 4], 1);
        #[rustfmt::skip]
        let expected = [
            1, 2, 2, 2,  3, 4, 4, 4,  3, 4, 4, 4,
            10, 20, 20, 20,  30, 40, 40, 40,  30, 40, 40, 40,
        ];
        assert_eq!(out, expected);

        // Multi-byte samples replicate whole.
        let out = fill_edge_block(&[0x12, 0x34], 1, [1, 1], [2, 2], 2);
        assert_eq!(out, [0x12, 0x34, 0x12, 0x34, 0x12, 0x34, 0x12, 0x34]);
    }

    // =========================================================================
    // Encode Tests (require jpeg feature)
    // =========================================================================

    #[cfg(feature = "jpeg")]
    mod encode_tests {
        use super::*;
        use crate::jpeg::ffi::decompress_8bit;

        #[test]
        fn test_encode_8bit_grayscale_roundtrip() {
            // Create a simple 8x8 grayscale image
            let width = 8;
            let height = 8;
            let mut src = vec![0u8; width * height];
            for (i, val) in src.iter_mut().enumerate() {
                *val = (i * 4) as u8;
            }

            // Create encoder and encode
            let encoder = JpegBlockEncoder::new(
                8,
                1,
                width,
                height,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
                90,
            )
            .unwrap();

            let jpeg_data = encoder.encode_block(&src).unwrap();
            assert!(!jpeg_data.is_empty());

            // Decompress and verify
            let decoded = decompress_8bit(&jpeg_data, width, height, 1)
                .unwrap()
                .pixels;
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
        fn test_encode_8bit_rgb_roundtrip() {
            // Create a simple 8x8 RGB image in BSQ format
            let width = 8;
            let height = 8;
            let num_pixels = width * height;
            let mut src = vec![0u8; num_pixels * 3];

            // Fill with BSQ data (RRR...GGG...BBB...)
            for i in 0..num_pixels {
                src[i] = (i * 4) as u8; // R band
                src[num_pixels + i] = (i * 2) as u8; // G band
                src[2 * num_pixels + i] = (i * 3) as u8; // B band
            }

            // Create encoder and encode
            let encoder = JpegBlockEncoder::new(
                8,
                3,
                width,
                height,
                InterleaveMode::P,
                JpegColorSpace::Rgb,
                90,
            )
            .unwrap();

            let jpeg_data = encoder.encode_block(&src).unwrap();
            assert!(!jpeg_data.is_empty());

            // Decompress (returns pixel-interleaved)
            let decoded = decompress_8bit(&jpeg_data, width, height, 3)
                .unwrap()
                .pixels;
            assert_eq!(decoded.len(), num_pixels * 3);
        }

        #[test]
        fn test_encode_8bit_ycbcr_roundtrip() {
            // Create a simple 8x8 RGB image in BSQ format
            let width = 8;
            let height = 8;
            let num_pixels = width * height;
            let mut src = vec![0u8; num_pixels * 3];

            // Fill with BSQ data - reddish color
            for i in 0..num_pixels {
                src[i] = 200; // R band
                src[num_pixels + i] = 100; // G band
                src[2 * num_pixels + i] = 50; // B band
            }

            // Create encoder with YCbCr color space
            let encoder = JpegBlockEncoder::new(
                8,
                3,
                width,
                height,
                InterleaveMode::P,
                JpegColorSpace::YCbCr601,
                90,
            )
            .unwrap();

            let jpeg_data = encoder.encode_block(&src).unwrap();
            assert!(!jpeg_data.is_empty());

            // Decompress (turbojpeg handles YCbCr to RGB conversion)
            let decoded = decompress_8bit(&jpeg_data, width, height, 3)
                .unwrap()
                .pixels;
            assert_eq!(decoded.len(), num_pixels * 3);
        }

        #[test]
        fn test_encode_12bit_returns_unsupported_error() {
            let encoder = JpegBlockEncoder::new(
                12,
                1,
                8,
                8,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
                75,
            )
            .unwrap();

            // 12-bit data (8x8 pixels * 2 bytes per pixel)
            let src = vec![0u8; 8 * 8 * 2];
            let result = encoder.encode_block(&src);

            assert!(result.is_err());
            if let Err(CodecError::Unsupported(msg)) = result {
                assert!(
                    msg.contains("12-bit") || msg.contains("not supported"),
                    "Error message should mention 12-bit: {}",
                    msg
                );
            } else {
                panic!("Expected Unsupported error");
            }
        }

        #[test]
        fn test_encode_wrong_buffer_size() {
            let encoder =
                JpegBlockEncoder::new(8, 1, 8, 8, InterleaveMode::B, JpegColorSpace::Grayscale, 75)
                    .unwrap();

            // Wrong size - should be 64 bytes
            let src = vec![0u8; 32];
            let result = encoder.encode_block(&src);

            assert!(result.is_err());
            assert!(matches!(result, Err(CodecError::Encode(_))));
        }

        /// Splits `data` into its SOI..EOI streams.
        fn streams(data: &[u8]) -> Vec<&[u8]> {
            let mut out = Vec::new();
            let mut rest = data;
            while !rest.is_empty() {
                assert_eq!(&rest[..2], &[0xFF, 0xD8], "stream starts with SOI");
                let end = rest.windows(2).position(|w| w == [0xFF, 0xD9]).unwrap() + 2;
                out.push(&rest[..end]);
                rest = &rest[end..];
            }
            out
        }

        fn mean(data: &[u8]) -> f64 {
            data.iter().map(|&x| x as f64).sum::<f64>() / data.len() as f64
        }

        #[test]
        fn test_encode_rgb_imode_b_is_one_frame_with_a_scan_per_band() {
            // MIL-STD-188-198A §5.2.3.3.1.3: one frame, n = 3 scans, the bands
            // coded directly (no colour transform).
            let (width, height) = (16, 16);
            let plane = width * height;
            let levels = [40u8, 200, 120];
            let src: Vec<u8> = levels.iter().flat_map(|&v| vec![v; plane]).collect();
            let encoder = JpegBlockEncoder::new(
                8,
                3,
                width,
                height,
                InterleaveMode::B,
                JpegColorSpace::Rgb,
                90,
            )
            .unwrap();
            let jpeg = encoder.encode_block(&src).unwrap();
            assert_eq!(streams(&jpeg).len(), 1, "one stream per block");
            assert_eq!(
                jpeg.windows(2).filter(|w| *w == [0xFF, 0xDA]).count(),
                3,
                "one scan per band"
            );
            let parts = crate::jbp::image::jpeg_scans::split_component_scans(&jpeg)
                .unwrap()
                .unwrap();
            for (part, &level) in parts.iter().zip(&levels) {
                let band = crate::jpeg::ffi::decompress_8bit(part, width, height, 1)
                    .unwrap()
                    .pixels;
                assert!((mean(&band) - level as f64).abs() < 2.0);
            }
        }

        #[test]
        fn test_encode_multiband_grayscale_block_is_an_error() {
            // Several bands have no single grayscale stream: IMODE=S encodes
            // each band on its own.
            let encoder =
                JpegBlockEncoder::new(8, 4, 8, 8, InterleaveMode::S, JpegColorSpace::Grayscale, 90)
                    .unwrap();
            assert!(encoder.encode_block(&[0u8; 256]).is_err());
            assert_eq!(streams(&encoder.encode_band(&[7u8; 64]).unwrap()).len(), 1);
        }

        #[test]
        fn test_layout_color_space_follows_the_standard() {
            use InterleaveMode::*;
            for imode in [B, P] {
                assert_eq!(
                    layout_color_space(1, imode, None).unwrap(),
                    JpegColorSpace::Grayscale
                );
            }
            // MIL-STD-188-198A §5.1.1.2.1: three bands under P are YCbCr601
            // unless the image is RGB-coded; under B they are coded directly.
            let image = |irep: &str, imode| JpegImageInfo::new(imode, 3, irep, 8, 1, 1);
            assert_eq!(layout_color_space(3, B, None).unwrap(), JpegColorSpace::Rgb);
            assert_eq!(
                layout_color_space(3, B, Some(&image("YCbCr601", B))).unwrap(),
                JpegColorSpace::Rgb
            );
            assert_eq!(
                layout_color_space(3, P, None).unwrap(),
                JpegColorSpace::YCbCr601
            );
            assert_eq!(
                layout_color_space(3, P, Some(&image("YCbCr601", P))).unwrap(),
                JpegColorSpace::YCbCr601
            );
            assert_eq!(
                layout_color_space(3, P, Some(&image("RGB", P))).unwrap(),
                JpegColorSpace::Rgb
            );
            for n in [2, 3, 4, 12] {
                assert_eq!(
                    layout_color_space(n, S, None).unwrap(),
                    JpegColorSpace::Grayscale
                );
            }
            for (n, imode) in [(1, S), (2, B), (4, B), (2, P), (4, P), (1, R), (3, R)] {
                assert!(
                    matches!(
                        layout_color_space(n, imode, None),
                        Err(CodecError::Unsupported(_))
                    ),
                    "{n} bands, IMODE={}",
                    imode.to_char()
                );
            }
        }

        #[test]
        fn test_nitf_encoder_imode_s_writes_bands_in_sequence() {
            // MIL-STD-188-198A §5.2.3.3.2.2: every block of band 0, then every
            // block of band 1, each a one-band stream with no prefix.
            let (rows, cols, block) = (16u32, 16u32, 8u32);
            let mut encoder = JpegNitfBlockEncoder::new(
                "C3",
                rows,
                cols,
                2,
                8,
                InterleaveMode::S,
                block,
                block,
                Some(JpegTables::Quality(90)),
                None,
            )
            .unwrap();
            let plane = (block * block) as usize;
            for row in 0..2 {
                for col in 0..2 {
                    let cell = (row * 2 + col) as u8;
                    let mut data = vec![10 + cell * 10; plane];
                    data.extend(vec![150 + cell * 10; plane]);
                    encoder
                        .encode_block(row, col, &data, [2, block, block])
                        .unwrap();
                }
            }
            let data = Box::new(encoder).finalize().unwrap();
            let parts = streams(&data);
            assert_eq!(parts.len(), 8);
            for (i, part) in parts.iter().enumerate() {
                let (band, cell) = (i / 4, (i % 4) as f64);
                let pixels = crate::jpeg::ffi::decompress_8bit(part, 8, 8, 1)
                    .unwrap()
                    .pixels;
                let want = if band == 0 { 10.0 } else { 150.0 } + cell * 10.0;
                assert!((mean(&pixels) - want).abs() < 2.0, "stream {i}");
            }
        }

        /// A block of `bands` bands, `w` x `h`, band-sequential.
        fn ramp(bands: usize, w: usize, h: usize) -> Vec<u8> {
            (0..bands * w * h)
                .map(|i| ((i % w) * 5 + (i / w) * 3 + (i / (w * h)) * 60) as u8)
                .collect()
        }

        /// Checks a NITF JPEG stream's marker sequence (MIL-STD-188-198A
        /// §5.2.3.3.5.5.1, §5.2.3.3.1.4): SOI, then the APP6 segment and no
        /// other APPn, a DRI of at most `mcus_per_row`, and RSTn in every scan.
        /// Returns the APP6 body.
        fn check_markers(stream: &[u8], mcus_per_row: u16, scans: usize) -> Vec<u8> {
            use crate::jbp::image::jpeg_scans::MarkerLayout;
            let layout = MarkerLayout::of(stream);
            let markers = layout.markers();
            assert_eq!(&markers[..2], &[0xD8, 0xE6], "SOI then APP6");
            assert_eq!(
                markers
                    .iter()
                    .filter(|m| (0xE0..=0xEF).contains(*m))
                    .count(),
                1,
                "APP6 is the only application segment: {markers:02X?}"
            );
            let ri = layout.restart_interval().expect("DRI segment");
            assert!(ri >= 1 && ri <= mcus_per_row, "Ri {ri} > {mcus_per_row}");
            assert_eq!(layout.restarts_per_scan.len(), scans);
            assert!(layout.restarts_per_scan.iter().all(|&n| n > 0));
            let app6 = layout.body(0xE6).unwrap().to_vec();
            assert_eq!(app6.len(), 23);
            assert_eq!(&app6[..7], b"NITF\0\x02\x00");
            app6
        }

        /// (IMODE, H, V, image colour, image bits, process, quality, stream
        /// colour, stream bits) from an APP6 body.
        fn app6_fields(app6: &[u8]) -> (u8, u16, u16, u8, u8, u8, u8, u8, u8) {
            let h = u16::from_be_bytes([app6[8], app6[9]]);
            let v = u16::from_be_bytes([app6[10], app6[11]]);
            assert_eq!(&app6[19..], &[1, 1, 0, 0], "filtering 1, 1; flags 0");
            assert_eq!(app6[14], 0, "image class");
            (
                app6[7], h, v, app6[12], app6[13], app6[15], app6[16], app6[17], app6[18],
            )
        }

        fn nitf_encoder(nbands: u32, imode: InterleaveMode) -> JpegNitfBlockEncoder {
            // 80 x 48 in 40 x 24 blocks: a 2 x 2 grid.
            JpegNitfBlockEncoder::new("C3", 48, 80, nbands, 8, imode, 40, 24, None, None).unwrap()
        }

        /// Every stream of a 2 x 2 grid of 40 x 24 blocks.
        fn encode_grid(nbands: u32, imode: InterleaveMode) -> Vec<u8> {
            let mut encoder = nitf_encoder(nbands, imode);
            let data = ramp(nbands as usize, 40, 24);
            for row in 0..2 {
                for col in 0..2 {
                    let shape = [nbands, 24, 40];
                    encoder.encode_block(row, col, &data, shape).unwrap();
                }
            }
            Box::new(encoder).finalize().unwrap()
        }

        #[test]
        fn test_streams_carry_app6_and_restart_markers() {
            use InterleaveMode::*;
            // (bands, IMODE, streams, MCUs per row, scans per stream, IMODE byte,
            // image colour, stream colour)
            let cases = [
                (1, B, 4, 5, 1, b'B', 0, 0),  // 8 x 8 MCUs
                (3, P, 4, 3, 1, b'P', 1, 2),  // 16 x 16 MCUs (4:2:0), YCbCr
                (3, B, 4, 5, 3, b'B', 1, 1),  // a scan per band, coded as RGB
                (4, S, 16, 5, 1, b'S', 0, 0), // a stream per block per band
            ];
            for (nbands, imode, count, mcus, scans, byte, image_color, stream_color) in cases {
                let data = encode_grid(nbands, imode);
                let parts = streams(&data);
                assert_eq!(parts.len(), count, "{nbands} bands IMODE={byte}");
                for part in parts {
                    let app6 = check_markers(part, mcus, scans);
                    assert_eq!(
                        app6_fields(&app6),
                        (byte, 2, 2, image_color, 8, 1, 0, stream_color, 8),
                        "{nbands} bands IMODE={}",
                        byte as char
                    );
                }
            }
        }

        #[test]
        fn test_streams_record_the_image_not_the_encoder() {
            // Masked images are encoded one block (and band) at a time; the
            // APP6 segment still describes the whole image.
            let image = JpegImageInfo::new(InterleaveMode::S, 3, "RGB", 7, 12, 34);
            assert!(image.rgb);
            let mut encoder = JpegNitfBlockEncoder::new(
                "C3",
                24,
                40,
                1,
                8,
                InterleaveMode::B,
                40,
                24,
                None,
                Some(&image),
            )
            .unwrap();
            encoder
                .encode_block(0, 0, &ramp(1, 40, 24), [1, 24, 40])
                .unwrap();
            let data = Box::new(encoder).finalize().unwrap();
            let app6 = check_markers(&data, 5, 1);
            // Bands of an RGB image coded as they are: RGB in, RGB out.
            assert_eq!(app6_fields(&app6), (b'S', 12, 34, 1, 7, 1, 0, 1, 8));
            assert!(!JpegImageInfo::new(InterleaveMode::S, 3, "MULTI", 8, 1, 1).rgb);
            assert!(JpegImageInfo::new(InterleaveMode::B, 3, "MULTI", 8, 1, 1).rgb);
            assert!(!JpegImageInfo::new(InterleaveMode::B, 1, "MONO", 8, 1, 1).rgb);
        }

        #[test]
        fn test_default_tables_code_and_record_the_quality_level() {
            // MIL-STD-188-198A Appendix A Table A-I and Appendix B: a gray
            // scale stream coded with default tables does not carry them
            // (§5.2.2.4.1, §5.2.2.5.1.8), and its APP6 quality field names
            // the level (Table XV) so a decoder can supply them.
            use crate::jbp::image::jpeg_scans::{with_default_tables, DefaultTables, MarkerLayout};
            for level in 1..=5u8 {
                let mut encoder = JpegNitfBlockEncoder::new(
                    "C3",
                    24,
                    40,
                    1,
                    8,
                    InterleaveMode::B,
                    40,
                    24,
                    Some(JpegTables::Default(level)),
                    None,
                )
                .unwrap();
                // A smooth ramp, which even Q1 keeps close.
                let src: Vec<u8> = (0..40 * 24)
                    .map(|i| ((i % 40) * 3 + (i / 40) * 2) as u8)
                    .collect();
                encoder.encode_block(0, 0, &src, [1, 24, 40]).unwrap();
                let data = Box::new(encoder).finalize().unwrap();
                let app6 = check_markers(&data, 5, 1);
                assert_eq!(app6_fields(&app6), (b'B', 1, 1, 0, 8, 1, level, 0, 8));
                let layout = MarkerLayout::of(&data);
                assert!(layout.body(0xDB).is_none(), "Q{level}: DQT in the stream");
                assert!(layout.body(0xC4).is_none(), "Q{level}: DHT in the stream");
                assert!(decompress_8bit(&data, 40, 24, 1).is_err());
                let tables = DefaultTables::gray8(level);
                let decoded = decompress_8bit(&with_default_tables(&data, &tables), 40, 24, 1)
                    .unwrap()
                    .pixels;
                // The level's tables coded it: the same pixels as libjpeg
                // coding with them directly.
                let direct = crate::jpeg::ffi::compress_gray_8bit_with_tables(
                    &src,
                    40,
                    24,
                    &crate::jpeg::ffi::GrayTables {
                        quant_zigzag: tables.quant_zigzag,
                        dc: tables.dc,
                        ac: tables.ac,
                    },
                    0,
                )
                .unwrap();
                assert_eq!(decoded, decompress_8bit(&direct, 40, 24, 1).unwrap().pixels);
                let worst = src.iter().zip(&decoded).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(worst.unwrap() <= 32, "Q{level}: error {worst:?}");
            }
            // libjpeg's tables at a quality factor: APP6 quality 0.
            let data = encode_grid(1, InterleaveMode::B);
            let app6 = check_markers(streams(&data)[0], 5, 1);
            assert_eq!(app6_fields(&app6).6, 0);
        }

        #[test]
        fn test_default_tables_are_for_8bit_gray_scale_only() {
            let gray = || {
                JpegBlockEncoder::new(8, 1, 8, 8, InterleaveMode::B, JpegColorSpace::Grayscale, 75)
                    .unwrap()
            };
            assert_eq!(
                gray().with_tables(JpegTables::Default(3)).unwrap().tables(),
                JpegTables::Default(3)
            );
            for level in [0, 6] {
                assert!(gray().with_tables(JpegTables::Default(level)).is_err());
            }
            for quality in [0, 101] {
                assert!(gray().with_tables(JpegTables::Quality(quality)).is_err());
            }
            let rgb = JpegBlockEncoder::new(8, 3, 8, 8, InterleaveMode::P, JpegColorSpace::Rgb, 75)
                .unwrap();
            assert!(matches!(
                rgb.with_tables(JpegTables::Default(3)),
                Err(CodecError::Unsupported(_))
            ));
            let twelve = JpegBlockEncoder::new(
                12,
                1,
                8,
                8,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
                75,
            )
            .unwrap();
            assert!(twelve.with_tables(JpegTables::Default(3)).is_err());
        }

        /// The frame components (Ci, HiVi, Tqi) and every scan's component
        /// selectors of a stream.
        fn components_and_selectors(stream: &[u8]) -> (Vec<[u8; 3]>, Vec<Vec<u8>>) {
            use crate::jbp::image::jpeg_scans::MarkerLayout;
            let layout = MarkerLayout::of(stream);
            let sof = layout.body(0xC0).expect("SOF0");
            let components = sof[6..].as_chunks::<3>().0.to_vec();
            let selectors = layout
                .segments
                .iter()
                .filter(|(m, _)| *m == 0xDA)
                .map(|(_, b)| (0..b[0] as usize).map(|k| b[1 + 2 * k]).collect())
                .collect();
            (components, selectors)
        }

        #[test]
        fn test_frames_follow_table_v() {
            // MIL-STD-188-198A Table V: C1 = 0 for gray; R, G, B or Y, Cb, Cr
            // = 0, 1, 2. RGB is coded at full resolution with Tq 0, 1, 2
            // (§5.1.1.2.1.1); YCbCr601 may subsample Cb, Cr and uses Tq 0, 1, 1.
            use InterleaveMode::*;
            let rgb_p = JpegImageInfo::new(P, 3, "RGB", 8, 2, 2);
            let ycc_p = JpegImageInfo::new(P, 3, "YCbCr601", 8, 2, 2);
            assert!(rgb_p.rgb && !rgb_p.ycbcr && ycc_p.rgb && ycc_p.ycbcr);
            let gray = vec![[0, 0x11, 0]];
            let ycc = vec![[0, 0x22, 0], [1, 0x11, 1], [2, 0x11, 1]];
            let rgb = vec![[0, 0x11, 0], [1, 0x11, 1], [2, 0x11, 2]];
            // (bands, IMODE, image, frame components, scan selectors, stream colour)
            let cases = [
                (1, B, None, gray.clone(), vec![vec![0]], 0),
                (3, P, None, ycc.clone(), vec![vec![0, 1, 2]], 2),
                (3, P, Some(ycc_p), ycc, vec![vec![0, 1, 2]], 2),
                (3, P, Some(rgb_p), rgb.clone(), vec![vec![0, 1, 2]], 1),
                (3, B, None, rgb, vec![vec![0], vec![1], vec![2]], 1),
                (2, S, None, gray, vec![vec![0]], 0),
            ];
            for (nbands, imode, image, components, selectors, stream_color) in cases {
                let mut encoder = JpegNitfBlockEncoder::new(
                    "C3",
                    24,
                    40,
                    nbands,
                    8,
                    imode,
                    40,
                    24,
                    None,
                    image.as_ref(),
                )
                .unwrap();
                let data = ramp(nbands as usize, 40, 24);
                encoder.encode_block(0, 0, &data, [nbands, 24, 40]).unwrap();
                let out = Box::new(encoder).finalize().unwrap();
                let label = format!("{nbands} bands IMODE={} {image:?}", imode.to_char());
                for part in streams(&out) {
                    let (c, s) = components_and_selectors(part);
                    assert_eq!((c, s), (components.clone(), selectors.clone()), "{label}");
                    let app6 = check_markers(part, 5, selectors.len());
                    assert_eq!(app6[17], stream_color, "{label}");
                }
                // RGB in, RGB out: the decoder undoes exactly the coding's
                // colour transform, if any.
                if nbands == 3 {
                    use crate::jbp::image::jpeg_decoder::JpegBlockDecoder;
                    let color = layout_color_space(nbands, imode, image.as_ref()).unwrap();
                    let decoded = JpegBlockDecoder::new(8, 3, 40, 24, imode, color)
                        .unwrap()
                        .decode_block(&out)
                        .unwrap();
                    let err = decoded
                        .iter()
                        .zip(&data)
                        .map(|(&a, &b)| (a as i32 - b as i32).abs())
                        .sum::<i32>() as f64
                        / data.len() as f64;
                    // 4:2:0 chroma costs some accuracy at the ramp's edges; a
                    // wrong colour transform would cost tens of levels.
                    let bound = if color == JpegColorSpace::YCbCr601 {
                        10.0
                    } else {
                        3.0
                    };
                    assert!(err < bound, "{label}: mean error {err}");
                }
            }
        }

        #[test]
        fn test_nitf_encoder_rejects_undefined_layouts() {
            for (nbands, imode) in [(2, InterleaveMode::B), (4, InterleaveMode::P)] {
                let result =
                    JpegNitfBlockEncoder::new("C3", 16, 16, nbands, 8, imode, 8, 8, None, None);
                assert!(matches!(result, Err(CodecError::Unsupported(_))));
            }
        }

        #[test]
        fn test_encode_quality_affects_size() {
            // Higher quality should produce larger files
            let width = 16;
            let height = 16;
            let mut src = vec![0u8; width * height];
            for (i, val) in src.iter_mut().enumerate() {
                *val = ((i * 7) % 256) as u8; // Some variation
            }

            let encoder_low = JpegBlockEncoder::new(
                8,
                1,
                width,
                height,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
                10, // Low quality
            )
            .unwrap();

            let encoder_high = JpegBlockEncoder::new(
                8,
                1,
                width,
                height,
                InterleaveMode::B,
                JpegColorSpace::Grayscale,
                95, // High quality
            )
            .unwrap();

            let jpeg_low = encoder_low.encode_block(&src).unwrap();
            let jpeg_high = encoder_high.encode_block(&src).unwrap();

            // High quality should generally produce larger files
            // (though this isn't always guaranteed for very small images)
            assert!(
                jpeg_high.len() >= jpeg_low.len(),
                "High quality {} should be >= low quality {}",
                jpeg_high.len(),
                jpeg_low.len()
            );
        }
    }
}
