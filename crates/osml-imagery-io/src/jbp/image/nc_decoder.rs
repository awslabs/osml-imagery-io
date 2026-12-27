//! Uncompressed (IC=NC, NM) block decoder for NITF image data.
//!
//! This module implements the [`UncompressedBlockDecoder`] which handles images
//! with no compression. It reads raw pixel data from the image data buffer and
//! converts it to band-sequential format, performing endian swaps and interleave
//! conversions as needed.

use crate::codec::{CodecConfig, JbpRawParams, Params, TileIndex};
use crate::error::CodecError;
use crate::jbp::image::facade::ImageSubheaderFacade;
use crate::jbp::image::interleave::{
    fused_bip_to_bsq_swap, fused_bip_to_bsq_swap_parallel, to_band_sequential,
};
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};
use crate::owned_buffer::OwnedBuffer;
use crate::tensor::{resolve_bands, DlTensor};
use crate::types::PixelType;

use super::decoder::{swap_be_to_ne_into, swap_complex_halves, swap_width, BlockDecoder};

/// Raw block bytes read from the image data, held so their `&[u8]` view outlives
/// the read.
///
/// Slicing a `Remote`-backed [`OwnedBuffer`] returns an *owned* `Heap` sub-buffer
/// (the fetched bytes), not a borrow of the source, so a full-block read cannot
/// return a `&[u8]` borrowing `self.image_data`. This holder owns whichever
/// representation the read produced — a freshly built `Vec` (bit-packed / edge
/// blocks) or a sliced `OwnedBuffer` (a full block: zero-copy for resident
/// backings, the fetched bytes for `Remote`) — and hands out a `&[u8]` view.
enum BlockBytes {
    /// Assembled bytes (bit-packed unpack, or an edge block gathered row-by-row).
    Owned(Vec<u8>),
    /// A contiguous sub-view of the image data (full block).
    Buffer(OwnedBuffer),
}

impl BlockBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            BlockBytes::Owned(v) => v,
            BlockBytes::Buffer(b) => b.as_bytes(),
        }
    }
}

/// Default tile height in rows for the tiled BIP→BSQ transpose.
/// Chosen so that one tile's worth of destination writes fits in L2 cache.
const DEFAULT_TILE_ROWS: usize = 64;

/// Minimum block data size (in bytes) to trigger Rayon parallelism.
/// Below this threshold, single-threaded execution avoids thread-pool overhead.
const PARALLEL_THRESHOLD: usize = 4 * 1024 * 1024; // 4 MB

/// Block decoder for uncompressed NITF imagery (IC=NC, NM).
///
/// This decoder handles images with no compression. It reads raw pixel data
/// from the image data buffer and converts it to band-sequential format.
pub struct UncompressedBlockDecoder {
    /// The raw image data
    image_data: OwnedBuffer,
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
    /// Number of bits per pixel (storage size)
    nbpp: u8,
    /// Actual bits per pixel (significant bits)
    abpp: u8,
    /// Pixel value type
    pvtype: PixelValueType,
    /// Pixel justification
    pjust: PixelJustification,
    /// Interleave mode
    imode: InterleaveMode,
}

impl UncompressedBlockDecoder {
    /// Create a decoder from raw parameters, bypassing subheader parsing.
    // Args mirror the parsed image-subheader fields this bypasses; a params
    // struct would just relocate them.
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub fn from_raw_params(
        image_data: OwnedBuffer,
        nrows: u32,
        ncols: u32,
        nbpr: u32,
        nbpc: u32,
        nppbh: u32,
        nppbv: u32,
        nbands: u32,
        nbpp: u8,
        abpp: u8,
        pvtype: PixelValueType,
        pjust: PixelJustification,
        imode: InterleaveMode,
    ) -> Self {
        Self {
            image_data,
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            abpp,
            pvtype,
            pjust,
            imode,
        }
    }

    /// Create a new uncompressed block decoder from image subheader.
    ///
    /// # Arguments
    /// * `subheader` - The image subheader facade
    /// * `image_data` - The raw image data bytes
    ///
    /// # Returns
    /// A new `UncompressedBlockDecoder` or an error if parameters are invalid.
    pub fn new(
        subheader: &ImageSubheaderFacade,
        image_data: OwnedBuffer,
    ) -> Result<Self, CodecError> {
        let nrows = subheader.nrows()?;
        let ncols = subheader.ncols()?;
        let nbpr = subheader.nbpr()?;
        let nbpc = subheader.nbpc()?;
        // Use effective values to handle NPPBH=0/NPPBV=0 (single block = full image)
        let nppbh = subheader.effective_nppbh()?;
        let nppbv = subheader.effective_nppbv()?;
        let nbands = subheader.band_count()? as u32;
        let nbpp = subheader.nbpp()?;
        let abpp = subheader.abpp()?;
        let pvtype = subheader.pvtype()?;
        let pjust = subheader.pjust()?;
        let imode = subheader.imode()?;

        Ok(Self {
            image_data,
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            abpp,
            pvtype,
            pjust,
            imode,
        })
    }

    /// Calculate the number of bytes per pixel in decoded output.
    fn bytes_per_pixel(&self) -> usize {
        (self.nbpp as usize).div_ceil(8)
    }

    /// Whether pixels are stored as a bit-packed bitstream on disk.
    ///
    /// Returns `true` for any NBPP that is not a multiple of 8 (e.g., 1, 2, 4, 12).
    /// Byte-aligned NBPP values (8, 16, 32, 64) return `false`.
    #[allow(clippy::manual_is_multiple_of)]
    fn is_bit_packed(&self) -> bool {
        self.nbpp % 8 != 0
    }

    /// On-disk size of one band's data within a block.
    ///
    /// Pixels form a continuous bitstream of `nppbh * nppbv * nbpp` total bits,
    /// zero-padded to the next byte boundary: `ceil(nppbh * nppbv * nbpp / 8)`.
    fn packed_band_size_bytes(&self) -> usize {
        ((self.nppbh as usize) * (self.nppbv as usize) * (self.nbpp as usize)).div_ceil(8)
    }

    /// Calculate the on-disk size of a single block in bytes.
    fn block_size_bytes(&self) -> usize {
        self.packed_band_size_bytes() * (self.nbands as usize)
    }

    /// Right shift that moves a pixel's significant bits to the low end.
    ///
    /// With PJUST=L and ABPP < NBPP the ABPP significant bits sit in the high bits
    /// of the NBPP-bit field and the low `NBPP - ABPP` bits are zero fill
    /// (JBP §5.13.2.15). PJUST=R needs no shift. An ABPP of 0 or not below NBPP is
    /// malformed; it is read as if ABPP equalled NBPP rather than shifting
    /// significant bits away.
    fn left_justified_shift(&self) -> u32 {
        match self.pjust {
            PixelJustification::Left if self.abpp > 0 && self.abpp < self.nbpp => {
                u32::from(self.nbpp - self.abpp)
            }
            _ => 0,
        }
    }

    /// Number of significant bits in each pixel value.
    ///
    /// ABPP adjacent bits within each NBPP-bit field represent the value
    /// (JBP §5.13.2.14). A malformed ABPP (0, or not below NBPP) is read as NBPP,
    /// as in [`Self::left_justified_shift`].
    fn significant_bits(&self) -> u32 {
        if self.abpp > 0 && self.abpp < self.nbpp {
            u32::from(self.abpp)
        } else {
            u32::from(self.nbpp)
        }
    }

    /// Unpack a bit-packed band into its decoded container representation.
    ///
    /// Each pixel occupies `nbpp` bits in the packed bitstream. The output uses
    /// `ceil(nbpp/8)` bytes per pixel (big-endian byte order matching NITF convention,
    /// which will be swapped to native-endian later by the caller). Left-justified
    /// values (PJUST=L) are shifted down so the output always holds the ABPP
    /// significant bits right-justified.
    ///
    /// PVTYPE=SI values are two's complement in their significant bits, so they are
    /// sign-extended from the top significant bit (bit ABPP−1 for either
    /// justification: the nonsignificant bits are 0, JBP §5.13.2.15) to the full
    /// container width.
    ///
    /// For NBPP <= 8: output is 1 byte per pixel.
    /// For NBPP 9-16 (e.g., 12): output is 2 bytes per pixel (big-endian u16).
    fn unpack_bitstream(&self, packed: &[u8], num_pixels: usize) -> Vec<u8> {
        let nbpp = self.nbpp as usize;
        let bpp = self.bytes_per_pixel();
        let mask: u32 = (1u32 << nbpp) - 1;
        let shift = self.left_justified_shift();
        // Left shift that puts the sign bit of an SI value at bit 31, so an
        // arithmetic right shift by the same amount sign-extends it.
        let sign_shift = match self.pvtype {
            PixelValueType::SignedInt => Some(32 - self.significant_bits()),
            _ => None,
        };
        let mut output = Vec::with_capacity(num_pixels * bpp);

        let mut bit_offset = 0usize;
        for _ in 0..num_pixels {
            // Extract nbpp bits from the packed bitstream (MSB-first)
            let mut value: u32 = 0;
            let mut bits_remaining = nbpp;
            let mut current_bit = bit_offset;

            while bits_remaining > 0 {
                let byte_idx = current_bit / 8;
                let bit_within_byte = current_bit % 8;
                let bits_available = 8 - bit_within_byte;
                let bits_to_take = bits_remaining.min(bits_available);

                let shift = bits_available - bits_to_take;
                let mask_u8 = ((1u16 << bits_to_take) - 1) as u8;
                let extracted = ((packed[byte_idx] >> shift) & mask_u8) as u32;

                value = (value << bits_to_take) | extracted;
                bits_remaining -= bits_to_take;
                current_bit += bits_to_take;
            }

            value = (value & mask) >> shift;
            if let Some(s) = sign_shift {
                value = (((value << s) as i32) >> s) as u32;
            }

            match bpp {
                1 => output.push(value as u8),
                2 => output.extend_from_slice(&(value as u16).to_be_bytes()),
                4 => output.extend_from_slice(&value.to_be_bytes()),
                _ => unreachable!("NBPP > 32 not supported for bit-packed"),
            }

            bit_offset += nbpp;
        }

        output
    }

    /// Unpacks one band of a bit-packed block and appends its top-left
    /// `actual_rows × actual_cols` pixels to `output`.
    ///
    /// A stored block is always NPPBH × NPPBV pixels: an image whose width or
    /// height is not a multiple of the block size is filled on the right and at
    /// the bottom (JBP-2021.2-063, JBP-2021.2-064). So every row of the bitstream
    /// is NPPBH pixels long, and an edge block is cropped with that row stride.
    fn unpack_band_into(
        &self,
        packed: &[u8],
        actual_rows: u32,
        actual_cols: u32,
        output: &mut Vec<u8>,
    ) {
        let nominal_pixels = (self.nppbh as usize) * (self.nppbv as usize);
        let unpacked = self.unpack_bitstream(packed, nominal_pixels);
        let bpp = self.bytes_per_pixel();
        let stride = (self.nppbh as usize) * bpp;
        let row_bytes = (actual_cols as usize) * bpp;
        for row in unpacked.chunks_exact(stride).take(actual_rows as usize) {
            output.extend_from_slice(&row[..row_bytes]);
        }
    }

    /// Right-justifies and sign-extends byte-aligned pixel values in place.
    ///
    /// `pixels` holds native-endian values of `ceil(NBPP / 8)` bytes each. With
    /// PJUST=L and ABPP < NBPP the significant bits are the high bits of each value
    /// (JBP §5.13.2.15), so each value is shifted down by NBPP − ABPP. PVTYPE=SI
    /// values are then sign-extended from bit ABPP−1, the top significant bit for
    /// either justification (the nonsignificant bits are 0). This matches what
    /// [`Self::unpack_bitstream`] does for bit-packed NBPP, which was already
    /// handled while unpacking. Only PVTYPE INT and SI are integer values.
    fn justify_byte_aligned(&self, pixels: &mut [u8]) {
        if self.is_bit_packed() {
            return;
        }
        let shift = self.left_justified_shift();
        // Left shift that puts the sign bit of an SI value at the container's top
        // bit, so an arithmetic right shift by the same amount sign-extends it.
        let sign_shift = match self.pvtype {
            PixelValueType::SignedInt => u32::from(self.nbpp) - self.significant_bits(),
            PixelValueType::UnsignedInt => 0,
            _ => return,
        };
        if shift == 0 && sign_shift == 0 {
            return;
        }
        macro_rules! justify_values {
            ($u:ty, $i:ty) => {
                for c in pixels.as_chunks_mut::<{ size_of::<$u>() }>().0 {
                    let v = <$u>::from_ne_bytes(*c) >> shift;
                    *c = (((v << sign_shift) as $i) >> sign_shift).to_ne_bytes();
                }
            };
        }
        match self.bytes_per_pixel() {
            1 => justify_values!(u8, i8),
            2 => justify_values!(u16, i16),
            4 => justify_values!(u32, i32),
            _ => {}
        }
    }

    /// The `PixelType` decoded blocks carry, as `JBPImageAssetProvider` reports it.
    fn pixel_type(&self) -> PixelType {
        self.pvtype.to_pixel_type(self.nbpp)
    }

    /// Turns one block's on-disk bytes (big-endian, in this image's IMODE layout,
    /// `actual_rows × actual_cols × nbands`) into a native-endian BSQ tensor, selecting
    /// `bands` (`None` or empty: all bands). The final layout step writes straight
    /// into the tensor's buffer.
    fn decode_raw_block(
        &self,
        raw: &[u8],
        actual_rows: u32,
        actual_cols: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError> {
        let bpp = self.bytes_per_pixel();
        let swap = swap_width(self.pvtype, bpp);
        let ty = self.pixel_type();
        let band_arg = match bands {
            Some(b) if !b.is_empty() => Some(b),
            _ => None,
        };
        let selected = resolve_bands(band_arg, self.nbands)?;
        let mut tensor =
            DlTensor::for_block([selected.len() as u32, actual_rows, actual_cols], ty)?;
        let dst = tensor.as_mut_bytes()?;

        match self.imode {
            // ── IMODE=P: fused BIP→BSQ + endian swap (+ optional band selection) ──
            InterleaveMode::P => {
                let fused = if raw.len() >= PARALLEL_THRESHOLD {
                    fused_bip_to_bsq_swap_parallel
                } else {
                    fused_bip_to_bsq_swap
                };
                fused(
                    raw,
                    dst,
                    actual_rows as usize,
                    actual_cols as usize,
                    self.nbands as usize,
                    bpp,
                    band_arg,
                    DEFAULT_TILE_ROWS,
                )?;
                if swap != bpp {
                    // The fused kernel swapped whole 8-byte complex pixels.
                    swap_complex_halves(dst);
                }
            }

            // ── IMODE=S/B: already BSQ; IMODE=R: convert to BSQ first ──
            InterleaveMode::S | InterleaveMode::B | InterleaveMode::R => {
                let bsq_owned;
                let bsq: &[u8] = if self.imode == InterleaveMode::R {
                    bsq_owned = to_band_sequential(
                        raw,
                        self.imode,
                        actual_rows,
                        actual_cols,
                        self.nbands,
                        bpp,
                    )?;
                    &bsq_owned
                } else {
                    raw
                };
                let band_bytes = (actual_rows as usize) * (actual_cols as usize) * bpp;
                let needed = band_bytes * self.nbands as usize;
                if bsq.len() < needed {
                    return Err(CodecError::Decode(format!(
                        "Block data has {} bytes, {} bands of {}x{} need {}",
                        bsq.len(),
                        self.nbands,
                        actual_rows,
                        actual_cols,
                        needed
                    )));
                }
                // Swap big-endian → native-endian, band by band, into the tensor.
                for (out, &band) in dst.chunks_exact_mut(band_bytes).zip(&selected) {
                    let start = band as usize * band_bytes;
                    swap_be_to_ne_into(&bsq[start..start + band_bytes], out, swap);
                }
            }
        }
        self.justify_byte_aligned(dst);
        Ok(tensor)
    }

    /// Calculate the byte offset for a block based on IMODE.
    ///
    /// # Arguments
    /// * `block_row` - Row index of the block
    /// * `block_col` - Column index of the block
    ///
    /// # Returns
    /// The byte offset into the image data where the block starts.
    fn block_offset(&self, block_row: u32, block_col: u32) -> u64 {
        let block_size = self.block_size_bytes() as u64;
        let block_index = (block_row as u64) * (self.nbpr as u64) + (block_col as u64);

        match self.imode {
            InterleaveMode::S => {
                // Band sequential: blocks are organized by band first
                // For a single block access, we need to read from multiple locations
                // But for offset calculation, we return the start of the first band's block
                let single_band_block_size = self.packed_band_size_bytes() as u64;
                // Return offset to first band's block
                block_index * single_band_block_size
            }
            InterleaveMode::B | InterleaveMode::P | InterleaveMode::R => {
                // For B, P, R modes, all bands for a block are stored together
                block_index * block_size
            }
        }
    }

    /// Calculate the actual dimensions of a block, handling edge blocks.
    ///
    /// Edge blocks may be smaller than the nominal block size if the image
    /// dimensions are not evenly divisible by the block size.
    ///
    /// # Arguments
    /// * `block_row` - Row index of the block
    /// * `block_col` - Column index of the block
    ///
    /// # Returns
    /// A tuple of (actual_rows, actual_cols) for the block.
    fn actual_block_dimensions(&self, block_row: u32, block_col: u32) -> (u32, u32) {
        // Calculate the starting pixel position
        let start_row = block_row * self.nppbv;
        let start_col = block_col * self.nppbh;

        // Calculate actual dimensions (may be smaller for edge blocks)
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

    /// Reads one band plane of a stored block at `offset` and appends its top-left
    /// `actual_rows × actual_cols` pixels (big-endian containers) to `output`.
    ///
    /// A stored band plane is always NPPBH × NPPBV pixels: an edge block is filled
    /// on the right and at the bottom (JBP-2021.2-063, JBP-2021.2-064). Bit-packed
    /// planes are one continuous bitstream zero-filled to the next byte
    /// (JBP-2021.2-067); byte-aligned planes are rows of NPPBH pixels.
    fn read_band_at(
        &self,
        offset: usize,
        actual_rows: u32,
        actual_cols: u32,
        output: &mut Vec<u8>,
    ) -> Result<(), CodecError> {
        let plane_size = self.packed_band_size_bytes();
        let end = offset.saturating_add(plane_size);
        if self.is_bit_packed() {
            if end > self.image_data.len() {
                return Err(CodecError::Decode(format!(
                    "Block data out of bounds: offset {} + {} > {}",
                    offset,
                    plane_size,
                    self.image_data.len()
                )));
            }
            let packed = self.image_data.try_slice(offset..end)?;
            self.unpack_band_into(packed.as_bytes(), actual_rows, actual_cols, output);
            return Ok(());
        }

        let bpp = self.bytes_per_pixel();
        let stride = (self.nppbh as usize) * bpp;
        let row_bytes = (actual_cols as usize) * bpp;
        for row in 0..actual_rows as usize {
            let row_offset = offset.saturating_add(row * stride);
            if row_offset.saturating_add(row_bytes) > self.image_data.len() {
                return Err(CodecError::Decode(format!(
                    "Block data out of bounds at row {}: offset {} + {} > {}",
                    row,
                    row_offset,
                    row_bytes,
                    self.image_data.len()
                )));
            }
            let row_slice = self
                .image_data
                .try_slice(row_offset..row_offset + row_bytes)?;
            output.extend_from_slice(row_slice.as_bytes());
        }
        Ok(())
    }

    /// Read a block for IMODE S (band sequential).
    ///
    /// In band sequential mode, each band's blocks are stored separately: every
    /// block of band 0, then every block of band 1, and so on.
    fn read_block_mode_s(
        &self,
        block_row: u32,
        block_col: u32,
        actual_rows: u32,
        actual_cols: u32,
    ) -> Result<Vec<u8>, CodecError> {
        let blocks_per_band = (self.nbpr as usize) * (self.nbpc as usize);
        let single_band_block_size = self.packed_band_size_bytes();
        let block_index = (block_row as usize) * (self.nbpr as usize) + (block_col as usize);
        let num_pixels = (actual_rows as usize) * (actual_cols as usize);
        let mut output =
            Vec::with_capacity(num_pixels * (self.nbands as usize) * self.bytes_per_pixel());
        for band in 0..self.nbands as usize {
            let offset = (band * blocks_per_band + block_index) * single_band_block_size;
            self.read_band_at(offset, actual_rows, actual_cols, &mut output)?;
        }
        Ok(output)
    }

    /// Read a stored block whose bands are kept together, starting at `offset`.
    ///
    /// This is the layout of an IMODE B, P or R block, and of a masked IMODE=S
    /// block whose bands this library stores as consecutive planes (the B
    /// layout). Every stored block is a full NPPBH × NPPBV block whatever its
    /// position (JBP-2021.2-063/064), so an unmasked block at its computed offset
    /// and a masked (IC=NM) block at its mask offset are read the same way.
    fn read_block_at(
        &self,
        offset: usize,
        actual_rows: u32,
        actual_cols: u32,
    ) -> Result<BlockBytes, CodecError> {
        let nominal_block_size = self.block_size_bytes();
        let bpp = self.bytes_per_pixel();
        let num_pixels = (actual_rows as usize) * (actual_cols as usize);

        // Bit-packed blocks store each band as its own bitstream (bit-packed
        // IMODE P/R is read like B), and so do IMODE B/S edge blocks.
        if self.is_bit_packed()
            || matches!(self.imode, InterleaveMode::B | InterleaveMode::S)
                && (actual_rows != self.nppbv || actual_cols != self.nppbh)
        {
            let packed_band_size = self.packed_band_size_bytes();
            let mut output = Vec::with_capacity(num_pixels * (self.nbands as usize) * bpp);
            for band in 0..self.nbands as usize {
                self.read_band_at(
                    offset + band * packed_band_size,
                    actual_rows,
                    actual_cols,
                    &mut output,
                )?;
            }
            return Ok(BlockBytes::Owned(output));
        }

        // For full blocks, slice the buffer directly — zero-copy for resident
        // backings, one fetch for a `Remote` backing (which returns owned bytes).
        if actual_rows == self.nppbv && actual_cols == self.nppbh {
            if offset.saturating_add(nominal_block_size) > self.image_data.len() {
                return Err(CodecError::Decode(format!(
                    "Block data out of bounds: offset {} + {} > {}",
                    offset,
                    nominal_block_size,
                    self.image_data.len()
                )));
            }
            let block = self
                .image_data
                .try_slice(offset..offset + nominal_block_size)?;
            return Ok(BlockBytes::Buffer(block));
        }

        // For edge blocks, we need to extract only the valid pixels
        let mut output = Vec::with_capacity(num_pixels * (self.nbands as usize) * bpp);

        match self.imode {
            InterleaveMode::P => {
                // Band interleaved by pixel: R0G0B0, R1G1B1, ...
                let pixel_size = (self.nbands as usize) * bpp;
                for row in 0..actual_rows {
                    for col in 0..actual_cols {
                        let pixel_offset = offset
                            + ((row as usize) * (self.nppbh as usize) + (col as usize))
                                * pixel_size;
                        if pixel_offset + pixel_size > self.image_data.len() {
                            return Err(CodecError::Decode(format!(
                                "Pixel data out of bounds at ({}, {}): offset {} + {} > {}",
                                row,
                                col,
                                pixel_offset,
                                pixel_size,
                                self.image_data.len()
                            )));
                        }
                        let pixel_slice = self
                            .image_data
                            .try_slice(pixel_offset..pixel_offset + pixel_size)?;
                        output.extend_from_slice(pixel_slice.as_bytes());
                    }
                }
            }
            InterleaveMode::R => {
                // Band interleaved by row: Row0_B0, Row0_B1, Row0_B2, Row1_B0, ...
                let row_size = (self.nppbh as usize) * bpp;
                for row in 0..actual_rows {
                    for band in 0..self.nbands {
                        let row_offset = offset
                            + ((row as usize) * (self.nbands as usize) + (band as usize))
                                * row_size;
                        let actual_row_bytes = (actual_cols as usize) * bpp;
                        if row_offset + actual_row_bytes > self.image_data.len() {
                            return Err(CodecError::Decode(format!(
                                "Row data out of bounds at row {}, band {}: offset {} + {} > {}",
                                row,
                                band,
                                row_offset,
                                actual_row_bytes,
                                self.image_data.len()
                            )));
                        }
                        let row_slice = self
                            .image_data
                            .try_slice(row_offset..row_offset + actual_row_bytes)?;
                        output.extend_from_slice(row_slice.as_bytes());
                    }
                }
            }
            InterleaveMode::B | InterleaveMode::S => {
                unreachable!("IMODE B/S edge blocks are read band by band above")
            }
        }

        Ok(BlockBytes::Owned(output))
    }
}

impl BlockDecoder for UncompressedBlockDecoder {
    fn decode_block(
        &self,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<&[u32]>,
    ) -> Result<DlTensor, CodecError> {
        // Uncompressed images only support resolution level 0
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

        // Calculate actual block dimensions (handle edge blocks)
        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);
        let raw_data: BlockBytes = match self.imode {
            InterleaveMode::S => BlockBytes::Owned(self.read_block_mode_s(
                block_row,
                block_col,
                actual_rows,
                actual_cols,
            )?),
            _ => self.read_block_at(
                self.block_offset(block_row, block_col) as usize,
                actual_rows,
                actual_cols,
            )?,
        };
        self.decode_raw_block(raw_data.as_slice(), actual_rows, actual_cols, bands)
    }

    fn has_block(&self, block_row: u32, block_col: u32) -> bool {
        block_row < self.nbpc && block_col < self.nbpr
    }

    fn num_resolution_levels(&self) -> u32 {
        // Uncompressed images have only one resolution level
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
        // Uncompressed images only support resolution level 0
        if resolution_level != 0 {
            return Err(CodecError::InvalidBlockCoordinates(
                block_row,
                block_col,
                resolution_level,
            ));
        }

        // Validate block coordinates for dimension calculation
        if block_row >= self.nbpc || block_col >= self.nbpr {
            return Err(CodecError::InvalidBlockCoordinates(block_row, block_col, 0));
        }

        // Once the mask gives a block's offset, an NM block is stored exactly like
        // an NC block: full NPPBH x NPPBV with fill, bit-packed for sub-byte NBPP.
        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        let raw_data = self.read_block_at(offset, actual_rows, actual_cols)?;
        self.decode_raw_block(raw_data.as_slice(), actual_rows, actual_cols, bands)
    }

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

        // One full NPPBH x NPPBV band plane, laid out like a band of an NC block.
        let (actual_rows, actual_cols) = self.actual_block_dimensions(block_row, block_col);
        let bpp = self.bytes_per_pixel();
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let mut raw = Vec::with_capacity((actual_rows as usize) * (actual_cols as usize) * bpp);
        self.read_band_at(start, actual_rows, actual_cols, &mut raw)?;
        let mut tensor = DlTensor::for_block([1, actual_rows, actual_cols], self.pixel_type())?;
        let dst = tensor.as_mut_bytes()?;
        swap_be_to_ne_into(&raw, dst, swap_width(self.pvtype, bpp));
        self.justify_byte_aligned(dst);
        Ok(tensor)
    }

    fn tile_index(&self) -> Option<TileIndex> {
        // IMODE=S stores every block of band 0, then every block of band 1, …
        // (MIL-STD-2500C Table A-3, IMODE), so each band of a block is its own
        // chunk. B/P/R keep all of a block's bands together.
        let separated = self.imode == InterleaveMode::S;
        let mut index = TileIndex::new(separated);
        let band_size = self.packed_band_size_bytes() as u64;
        let blocks_per_band = self.nbpr as u64 * self.nbpc as u64;
        for row in 0..self.nbpc {
            for col in 0..self.nbpr {
                if separated {
                    let block_index = row as u64 * self.nbpr as u64 + col as u64;
                    for band in 0..self.nbands {
                        let offset = (band as u64 * blocks_per_band + block_index) * band_size;
                        index.insert(row, col, Some(band), &[(offset, band_size)]);
                    }
                } else {
                    let offset = self.block_offset(row, col);
                    index.insert(row, col, None, &[(offset, self.block_size_bytes() as u64)]);
                }
            }
        }
        index.non_empty()
    }

    fn codec_config(&self) -> Option<CodecConfig> {
        Some(CodecConfig::new(Params::JbpRaw(JbpRawParams {
            nbpp: self.nbpp,
            abpp: self.abpp,
            pvtype: self.pvtype,
            imode: self.imode,
            nbands: self.nbands,
            pjust: self.pjust,
            block_width: self.nppbh,
            block_height: self.nppbv,
            band_separated: self.imode == InterleaveMode::S,
        })))
    }
}

/// Decodes one IC=NC chunk (see [`crate::codec::decode_tile`]): a whole block in its
/// on-disk layout, or one band of a block when `band_separated`. Edge blocks are
/// stored padded to the nominal size and decode at it.
pub(crate) fn decode_raw_chunk(p: &JbpRawParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    let ty = p.pvtype.to_pixel_type(p.nbpp);
    // The decoder sizes pixels as ceil(NBPP / 8) bytes; it must agree with the dtype.
    let type_ok = (1..=64).contains(&p.nbpp)
        && (p.nbpp as usize).div_ceil(8) == ty.bytes_per_pixel()
        && match p.pvtype {
            PixelValueType::Real => matches!(p.nbpp, 32 | 64),
            PixelValueType::Complex => p.nbpp == 64,
            PixelValueType::BiLevel => p.nbpp == 1,
            PixelValueType::UnsignedInt | PixelValueType::SignedInt => true,
        };
    if !type_ok {
        return Err(CodecError::InvalidInput(format!(
            "Unsupported nbpp={} for pvtype='{}'",
            p.nbpp,
            p.pvtype.to_str().trim()
        )));
    }
    let nbands = if p.band_separated { 1 } else { p.nbands };
    let expected = (p.block_width as u128 * p.block_height as u128 * p.nbpp as u128).div_ceil(8)
        * nbands as u128;
    if nbands == 0 || p.block_width == 0 || p.block_height == 0 || expected != bytes.len() as u128 {
        return Err(CodecError::InvalidInput(format!(
            "Data size mismatch: expected {} bytes, got {}",
            expected,
            bytes.len()
        )));
    }
    let decoder = UncompressedBlockDecoder {
        image_data: OwnedBuffer::from_vec(bytes.to_vec()),
        nrows: p.block_height,
        ncols: p.block_width,
        nbpr: 1,
        nbpc: 1,
        nppbh: p.block_width,
        nppbv: p.block_height,
        nbands,
        nbpp: p.nbpp,
        abpp: p.abpp,
        pvtype: p.pvtype,
        pjust: p.pjust,
        // A one-band chunk is one band's block: IMODE B and S lay that out alike.
        imode: if p.band_separated {
            InterleaveMode::B
        } else {
            p.imode
        },
    };
    decoder.decode_block(0, 0, 0, None)
}

// Expose internal types for testing

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to create a simple UncompressedBlockDecoder for testing
    /// without needing a full ImageSubheaderFacade
    fn create_test_decoder(
        nrows: u32,
        ncols: u32,
        nbpr: u32,
        nbpc: u32,
        nppbh: u32,
        nppbv: u32,
        nbands: u32,
        nbpp: u8,
        imode: InterleaveMode,
        image_data: Vec<u8>,
    ) -> UncompressedBlockDecoder {
        UncompressedBlockDecoder {
            image_data: OwnedBuffer::from_vec(image_data),
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            abpp: nbpp,
            pvtype: PixelValueType::UnsignedInt,
            pjust: PixelJustification::Right,
            imode,
        }
    }

    /// Create test image data with known pixel values
    /// Each pixel value encodes its position: row * 100 + col + band * 10000
    fn create_test_image_data_bsq(
        nrows: u32,
        ncols: u32,
        nbands: u32,
        bytes_per_pixel: usize,
    ) -> Vec<u8> {
        let mut data = Vec::new();
        for band in 0..nbands {
            for row in 0..nrows {
                for col in 0..ncols {
                    let value = band * 10000 + row * 100 + col;
                    match bytes_per_pixel {
                        1 => data.push((value % 256) as u8),
                        2 => data.extend_from_slice(&(value as u16).to_be_bytes()),
                        4 => data.extend_from_slice(&value.to_be_bytes()),
                        _ => panic!("Unsupported bytes_per_pixel"),
                    }
                }
            }
        }
        data
    }

    mod has_block_tests {
        use super::*;

        #[test]
        fn valid_block_coordinates() {
            let decoder = create_test_decoder(
                64,
                64, // nrows, ncols
                2,
                2, // nbpr, nbpc (2x2 block grid)
                32,
                32, // nppbh, nppbv
                1,  // nbands
                8,  // nbpp
                InterleaveMode::B,
                vec![0u8; 64 * 64],
            );

            assert!(decoder.has_block(0, 0));
            assert!(decoder.has_block(0, 1));
            assert!(decoder.has_block(1, 0));
            assert!(decoder.has_block(1, 1));
        }

        #[test]
        fn invalid_block_coordinates() {
            let decoder = create_test_decoder(
                64,
                64,
                2,
                2,
                32,
                32,
                1,
                8,
                InterleaveMode::B,
                vec![0u8; 64 * 64],
            );

            assert!(!decoder.has_block(2, 0));
            assert!(!decoder.has_block(0, 2));
            assert!(!decoder.has_block(2, 2));
            assert!(!decoder.has_block(100, 100));
        }
    }

    mod decode_block_tests {
        use super::*;

        #[test]
        fn decode_single_block_single_band() {
            // 4x4 image, single block, single band
            let data: Vec<u8> = (0..16).collect();
            let decoder = create_test_decoder(
                4,
                4, // nrows, ncols
                1,
                1, // nbpr, nbpc
                4,
                4, // nppbh, nppbv
                1, // nbands
                8, // nbpp
                InterleaveMode::B,
                data.clone(),
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            // Shape is [bands, rows, cols] (CHW format)
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data, data);
        }

        #[test]
        fn decode_block_invalid_coordinates() {
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 1, 8, InterleaveMode::B, vec![0u8; 16]);

            let result = decoder.decode_block(1, 0, 0, None);
            assert!(matches!(
                result,
                Err(CodecError::InvalidBlockCoordinates(1, 0, 0))
            ));

            let result = decoder.decode_block(0, 1, 0, None);
            assert!(matches!(
                result,
                Err(CodecError::InvalidBlockCoordinates(0, 1, 0))
            ));
        }

        #[test]
        fn decode_block_with_band_selection() {
            // 4x4 image, 3 bands, BSQ format
            let data = create_test_image_data_bsq(4, 4, 3, 1);
            let decoder = create_test_decoder(4, 4, 1, 1, 4, 4, 3, 8, InterleaveMode::B, data);

            // Select only band 1
            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, Some(&[1]))
                .unwrap()
                .into_test_parts();
            // Shape is [bands, rows, cols] (CHW format)
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data.len(), 16); // 4x4x1 band

            // Select bands 0 and 2
            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, Some(&[0, 2]))
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [2, 4, 4]);
            assert_eq!(block_data.len(), 32); // 4x4x2 bands
        }

        #[test]
        fn decode_edge_block() {
            // 6x6 image with 4x4 blocks = 2x2 block grid
            // For IMODE B, data is organized by blocks, with all bands per block
            // Block layout:
            //   Block(0,0): rows 0-3, cols 0-3
            //   Block(0,1): rows 0-3, cols 4-5 (edge - only 2 cols)
            //   Block(1,0): rows 4-5, cols 0-3 (edge - only 2 rows)
            //   Block(1,1): rows 4-5, cols 4-5 (corner - 2x2)

            // Create data organized by blocks for IMODE B
            // Each block contains all its pixels sequentially
            let mut data = Vec::new();

            // Block (0,0): 4x4 = 16 pixels
            for row in 0..4u8 {
                for col in 0..4u8 {
                    data.push(row * 10 + col);
                }
            }
            // Block (0,1): 4x2 = 8 pixels (edge block, but stored as 4x4 with padding)
            // Actually for edge blocks, we need to store the full block size
            for row in 0..4u8 {
                for col in 0..4u8 {
                    if col < 2 {
                        data.push(row * 10 + col + 4); // col offset by 4
                    } else {
                        data.push(0); // padding
                    }
                }
            }
            // Block (1,0): 2x4 = 8 pixels (edge block)
            for row in 0..4u8 {
                for col in 0..4u8 {
                    if row < 2 {
                        data.push((row + 4) * 10 + col); // row offset by 4
                    } else {
                        data.push(0); // padding
                    }
                }
            }
            // Block (1,1): 2x2 = 4 pixels (corner block)
            for row in 0..4u8 {
                for col in 0..4u8 {
                    if row < 2 && col < 2 {
                        data.push((row + 4) * 10 + col + 4);
                    } else {
                        data.push(0); // padding
                    }
                }
            }

            let decoder = create_test_decoder(
                6,
                6,
                2,
                2, // 2x2 block grid
                4,
                4, // 4x4 block size
                1,
                8,
                InterleaveMode::B,
                data,
            );

            // Top-left block: full 4x4
            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            // Shape is [bands, rows, cols] (CHW format)
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data.len(), 16);

            // Top-right block: 4 rows x 2 cols (edge)
            let (block_data, shape) = decoder
                .decode_block(0, 1, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 4, 2]);
            assert_eq!(block_data.len(), 8);

            // Bottom-left block: 2 rows x 4 cols (edge)
            let (block_data, shape) = decoder
                .decode_block(1, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 4]);
            assert_eq!(block_data.len(), 8);

            // Bottom-right block: 2 rows x 2 cols (corner)
            let (block_data, shape) = decoder
                .decode_block(1, 1, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 2]);
            assert_eq!(block_data.len(), 4);
        }
    }

    mod sub_byte_decode_tests {
        use super::*;

        #[test]
        fn decode_1bpp_single_band() {
            // 8x4 block, 1 band, 1 bit per pixel, IMODE=B
            // 8*4 = 32 pixels at 1 bit each = 4 bytes
            // Pattern: alternating 1,0 per pixel
            // Byte 0: 0b10101010 = pixels [1,0,1,0,1,0,1,0]
            // Byte 1: 0b11001100 = pixels [1,1,0,0,1,1,0,0]
            // Byte 2: 0b11110000 = pixels [1,1,1,1,0,0,0,0]
            // Byte 3: 0b00001111 = pixels [0,0,0,0,1,1,1,1]
            let data = vec![0b10101010, 0b11001100, 0b11110000, 0b00001111];

            let decoder = create_test_decoder(
                4,
                8, // nrows=4, ncols=8
                1,
                1, // nbpr=1, nbpc=1
                8,
                4, // nppbh=8, nppbv=4
                1, // nbands=1
                1, // nbpp=1
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 4, 8]);
            assert_eq!(block_data.len(), 32);

            // Row 0 from byte 0: [1,0,1,0,1,0,1,0]
            assert_eq!(&block_data[0..8], &[1, 0, 1, 0, 1, 0, 1, 0]);
            // Row 1 from byte 1: [1,1,0,0,1,1,0,0]
            assert_eq!(&block_data[8..16], &[1, 1, 0, 0, 1, 1, 0, 0]);
            // Row 2 from byte 2: [1,1,1,1,0,0,0,0]
            assert_eq!(&block_data[16..24], &[1, 1, 1, 1, 0, 0, 0, 0]);
            // Row 3 from byte 3: [0,0,0,0,1,1,1,1]
            assert_eq!(&block_data[24..32], &[0, 0, 0, 0, 1, 1, 1, 1]);
        }

        #[test]
        fn decode_1bpp_two_bands() {
            // 4x2 block, 2 bands, 1 bit per pixel, IMODE=B
            // 4*2 = 8 pixels per band at 1 bit = 1 byte per band = 2 bytes total
            // Band 0: 0b11110000 -> [1,1,1,1,0,0,0,0]
            // Band 1: 0b00001111 -> [0,0,0,0,1,1,1,1]
            let data = vec![0b11110000, 0b00001111];

            let decoder = create_test_decoder(
                2,
                4, // nrows=2, ncols=4
                1,
                1, // nbpr=1, nbpc=1
                4,
                2, // nppbh=4, nppbv=2
                2, // nbands=2
                1, // nbpp=1
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [2, 2, 4]);
            assert_eq!(block_data.len(), 16);

            // Band 0: [1,1,1,1, 0,0,0,0]
            assert_eq!(&block_data[0..8], &[1, 1, 1, 1, 0, 0, 0, 0]);
            // Band 1: [0,0,0,0, 1,1,1,1]
            assert_eq!(&block_data[8..16], &[0, 0, 0, 0, 1, 1, 1, 1]);
        }

        #[test]
        fn decode_2bpp_single_band() {
            // 4x2 block, 1 band, 2 bits per pixel
            // 4*2 = 8 pixels at 2 bits = 16 bits = 2 bytes
            // Byte 0: 0b00_01_10_11 = pixels [0, 1, 2, 3]
            // Byte 1: 0b11_10_01_00 = pixels [3, 2, 1, 0]
            let data = vec![0b00011011, 0b11100100];

            let decoder = create_test_decoder(
                2,
                4, // nrows=2, ncols=4
                1,
                1, // nbpr=1, nbpc=1
                4,
                2, // nppbh=4, nppbv=2
                1, // nbands=1
                2, // nbpp=2
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 4]);
            assert_eq!(block_data.len(), 8);
            assert_eq!(&block_data[0..4], &[0, 1, 2, 3]);
            assert_eq!(&block_data[4..8], &[3, 2, 1, 0]);
        }

        #[test]
        fn decode_4bpp_single_band() {
            // 2x2 block, 1 band, 4 bits per pixel
            // 2*2 = 4 pixels at 4 bits = 16 bits = 2 bytes
            // Byte 0: 0xAB = pixels [0xA, 0xB] = [10, 11]
            // Byte 1: 0xCD = pixels [0xC, 0xD] = [12, 13]
            let data = vec![0xAB, 0xCD];

            let decoder = create_test_decoder(
                2,
                2, // nrows=2, ncols=2
                1,
                1, // nbpr=1, nbpc=1
                2,
                2, // nppbh=2, nppbv=2
                1, // nbands=1
                4, // nbpp=4
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 2]);
            assert_eq!(block_data.len(), 4);
            assert_eq!(&block_data[..], &[0x0A, 0x0B, 0x0C, 0x0D]);
        }

        #[test]
        fn block_size_bytes_sub_byte() {
            // LUinBand2.ntf scenario: 35x18 block, 2 bands, 1 bpp
            // Expected: ceil(35*18*1/8) * 2 = ceil(630/8) * 2 = 79 * 2 = 158
            let decoder = create_test_decoder(
                18,
                35,
                1,
                1,
                35,
                18,
                2,
                1,
                InterleaveMode::B,
                vec![0u8; 158],
            );
            assert_eq!(decoder.block_size_bytes(), 158);
        }

        #[test]
        fn decode_1bpp_imode_s() {
            // 4x2 block, 2 bands, 1bpp, IMODE=S
            // 4*2 = 8 pixels per band at 1 bit = 1 byte per band
            // Band 0 blocks then band 1 blocks:
            // Band 0: 0b11001100 -> [1,1,0,0,1,1,0,0]
            // Band 1: 0b00110011 -> [0,0,1,1,0,0,1,1]
            let data = vec![0b11001100, 0b00110011];

            let decoder = create_test_decoder(
                2,
                4, // nrows=2, ncols=4
                1,
                1, // nbpr=1, nbpc=1
                4,
                2, // nppbh=4, nppbv=2
                2, // nbands=2
                1, // nbpp=1
                InterleaveMode::S,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [2, 2, 4]);
            assert_eq!(block_data.len(), 16);
            // Band 0: [1,1,0,0, 1,1,0,0]
            assert_eq!(&block_data[0..8], &[1, 1, 0, 0, 1, 1, 0, 0]);
            // Band 1: [0,0,1,1, 0,0,1,1]
            assert_eq!(&block_data[8..16], &[0, 0, 1, 1, 0, 0, 1, 1]);
        }
    }

    mod bit_packed_12bpp_decode_tests {
        use super::*;

        #[test]
        fn decode_12bpp_single_band() {
            // 2x2 block, 1 band, 12 bits per pixel, IMODE=B
            // 4 pixels * 12 bits = 48 bits = 6 bytes
            // Pixel values: 0x123, 0x456, 0x789, 0xABC
            // Bitstream (MSB-first): 000100100011 010001010110 011110001001 101010111100
            // Byte 0: 00010010 = 0x12
            // Byte 1: 00110100 = 0x34
            // Byte 2: 01010110 = 0x56
            // Byte 3: 01111000 = 0x78
            // Byte 4: 10011010 = 0x9A
            // Byte 5: 10111100 = 0xBC
            let data = vec![0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC];

            let decoder = create_test_decoder(
                2,
                2, // nrows=2, ncols=2
                1,
                1, // nbpr=1, nbpc=1
                2,
                2,  // nppbh=2, nppbv=2
                1,  // nbands=1
                12, // nbpp=12
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 2]);
            // Output: 4 pixels * 2 bytes each (native-endian u16)
            assert_eq!(block_data.len(), 8);

            // The unpack produces BE u16, then swap_be_to_ne converts to native.
            // On all platforms, verify the u16 values are correct.
            let pixels: Vec<u16> = block_data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_ne_bytes(c))
                .collect();
            assert_eq!(pixels, vec![0x123, 0x456, 0x789, 0xABC]);
        }

        #[test]
        fn decode_12bpp_two_bands() {
            // 2x1 block, 2 bands, 12 bpp, IMODE=B
            // Each band: 2 pixels * 12 bits = 24 bits = 3 bytes
            // Band 0: values 0x100, 0x200
            //   Bits: 000100000000 001000000000
            //   Bytes: 0x10, 0x02, 0x00
            // Band 1: values 0xFFF, 0x001
            //   Bits: 111111111111 000000000001
            //   Bytes: 0xFF, 0xF0, 0x01
            let data = vec![0x10, 0x02, 0x00, 0xFF, 0xF0, 0x01];

            let decoder = create_test_decoder(
                1,
                2, // nrows=1, ncols=2
                1,
                1, // nbpr=1, nbpc=1
                2,
                1,  // nppbh=2, nppbv=1
                2,  // nbands=2
                12, // nbpp=12
                InterleaveMode::B,
                data,
            );

            let (block_data, shape) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [2, 1, 2]);
            // 2 bands * 2 pixels * 2 bytes = 8 bytes
            assert_eq!(block_data.len(), 8);

            let pixels: Vec<u16> = block_data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_ne_bytes(c))
                .collect();
            // BSQ: band0 pixels then band1 pixels
            assert_eq!(pixels, vec![0x100, 0x200, 0xFFF, 0x001]);
        }

        #[test]
        fn block_size_bytes_12bpp() {
            // 4x4 block, 1 band, 12 bpp
            // packed_band_size = ceil(4*4*12/8) = ceil(192/8) = 24 bytes
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 1, 12, InterleaveMode::B, vec![0u8; 24]);
            assert_eq!(decoder.packed_band_size_bytes(), 24);
            assert_eq!(decoder.block_size_bytes(), 24);
        }

        #[test]
        fn block_size_bytes_12bpp_multiband() {
            // 4x4 block, 3 bands, 12 bpp
            // packed_band_size = 24 bytes, block_size = 72 bytes
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 3, 12, InterleaveMode::B, vec![0u8; 72]);
            assert_eq!(decoder.packed_band_size_bytes(), 24);
            assert_eq!(decoder.block_size_bytes(), 72);
        }
    }

    /// Right-edge blocks of bit-packed images: every stored row is NPPBH pixels
    /// long (JBP-2021.2-063, JBP-2021.2-064), so the decoder must skip each row's
    /// fill pixels.
    mod bit_packed_edge_block_tests {
        use super::*;

        /// Packs `values` MSB-first at `nbpp` bits each, zero-padded to a byte.
        pub(super) fn pack(values: &[u32], nbpp: u8) -> Vec<u8> {
            let nbpp = nbpp as usize;
            let mut out = vec![0u8; (values.len() * nbpp).div_ceil(8)];
            for (i, &v) in values.iter().enumerate() {
                for b in 0..nbpp {
                    if (v >> (nbpp - 1 - b)) & 1 == 1 {
                        let bit = i * nbpp + b;
                        out[bit / 8] |= 0x80 >> (bit % 8);
                    }
                }
            }
            out
        }

        pub(super) fn decoded_values(data: &[u8], nbpp: u8) -> Vec<u32> {
            if nbpp <= 8 {
                data.iter().map(|&v| v as u32).collect()
            } else {
                data.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_ne_bytes(c) as u32)
                    .collect()
            }
        }

        /// The reproduction from the bug report: a 3 × 2 image in one 4 × 2
        /// block, rows `[1,0,1,fill]` and `[0,1,1,fill]` packed to `0b1010_0110`.
        #[test]
        fn one_bit_three_columns_in_four_wide_block() {
            for imode in [InterleaveMode::B, InterleaveMode::S] {
                let decoder = create_test_decoder(2, 3, 1, 1, 4, 2, 1, 1, imode, vec![0b1010_0110]);
                let (data, shape) = decoder
                    .decode_block(0, 0, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 2, 3], "IMODE {imode:?}");
                assert_eq!(data, vec![1, 0, 1, 0, 1, 1], "IMODE {imode:?}");
            }
        }

        /// A 7 × 3 two-band image in 4 × 2 blocks: the right column of blocks is
        /// 3 pixels wide and the bottom row 1 pixel tall. Fill pixels hold the
        /// maximum value so reading one shows up as a wrong pixel.
        #[test]
        fn edge_blocks_skip_fill_pixels() {
            let (nrows, ncols, nppbh, nppbv, nbands) = (3u32, 7u32, 4u32, 2u32, 2u32);
            let (nbpr, nbpc) = (ncols.div_ceil(nppbh), nrows.div_ceil(nppbv));
            for nbpp in [1u8, 2, 4, 12] {
                let max = (1u32 << nbpp) - 1;
                let value = |band: u32, row: u32, col: u32| -> u32 {
                    if row >= nrows || col >= ncols {
                        max
                    } else {
                        (band * 5 + row * 3 + col) % max
                    }
                };
                // One band of one stored block: NPPBH × NPPBV pixels, filled.
                let band_block = |band: u32, br: u32, bc: u32| -> Vec<u8> {
                    let mut values = Vec::new();
                    for r in 0..nppbv {
                        for c in 0..nppbh {
                            values.push(value(band, br * nppbv + r, bc * nppbh + c));
                        }
                    }
                    pack(&values, nbpp)
                };
                for imode in [InterleaveMode::B, InterleaveMode::S] {
                    let mut data = Vec::new();
                    if imode == InterleaveMode::S {
                        for band in 0..nbands {
                            for br in 0..nbpc {
                                for bc in 0..nbpr {
                                    data.extend(band_block(band, br, bc));
                                }
                            }
                        }
                    } else {
                        for br in 0..nbpc {
                            for bc in 0..nbpr {
                                for band in 0..nbands {
                                    data.extend(band_block(band, br, bc));
                                }
                            }
                        }
                    }
                    let decoder = create_test_decoder(
                        nrows, ncols, nbpr, nbpc, nppbh, nppbv, nbands, nbpp, imode, data,
                    );
                    for br in 0..nbpc {
                        for bc in 0..nbpr {
                            let rows = nppbv.min(nrows - br * nppbv);
                            let cols = nppbh.min(ncols - bc * nppbh);
                            let mut expected = Vec::new();
                            for band in 0..nbands {
                                for r in 0..rows {
                                    for c in 0..cols {
                                        expected.push(value(band, br * nppbv + r, bc * nppbh + c));
                                    }
                                }
                            }
                            let (data, shape) = decoder
                                .decode_block(br, bc, 0, None)
                                .unwrap()
                                .into_test_parts();
                            assert_eq!(shape, [nbands, rows, cols]);
                            assert_eq!(
                                decoded_values(&data, nbpp),
                                expected,
                                "NBPP {nbpp}, IMODE {imode:?}, block ({br}, {bc})"
                            );
                        }
                    }
                }
            }
        }
    }

    /// PJUST=L with ABPP < NBPP on bit-packed data: the significant bits are the
    /// high bits of each NBPP-bit field (JBP §5.13.2.15) and decode right-justified.
    mod bit_packed_justification_tests {
        use super::bit_packed_edge_block_tests::{decoded_values, pack};
        use super::*;

        #[allow(clippy::too_many_arguments)]
        fn decoder(
            nrows: u32,
            ncols: u32,
            nppbh: u32,
            nppbv: u32,
            nbpp: u8,
            abpp: u8,
            pjust: PixelJustification,
            image_data: Vec<u8>,
        ) -> UncompressedBlockDecoder {
            UncompressedBlockDecoder {
                abpp,
                pjust,
                ..create_test_decoder(
                    nrows,
                    ncols,
                    1,
                    1,
                    nppbh,
                    nppbv,
                    1,
                    nbpp,
                    InterleaveMode::B,
                    image_data,
                )
            }
        }

        fn decode(decoder: &UncompressedBlockDecoder) -> Vec<u32> {
            let (data, _) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            decoded_values(&data, decoder.nbpp)
        }

        /// The analysis example: NBPP 12, ABPP 11, PJUST=L stores each value
        /// shifted left by one with a zero fill bit; NBPP 4 / ABPP 3 is the
        /// one-byte container case.
        #[test]
        fn left_justified_values_decode_right_justified() {
            for (nbpp, abpp) in [(12u8, 11u8), (12, 8), (4, 3), (2, 1), (7, 5)] {
                let max = (1u32 << abpp) - 1;
                let values: Vec<u32> = (0..12u32).map(|i| (i * 37 + max) % (max + 1)).collect();
                let stored: Vec<u32> = values.iter().map(|v| v << (nbpp - abpp)).collect();
                let d = decoder(
                    3,
                    4,
                    4,
                    3,
                    nbpp,
                    abpp,
                    PixelJustification::Left,
                    pack(&stored, nbpp),
                );
                assert_eq!(decode(&d), values, "NBPP {nbpp}, ABPP {abpp}");
            }
        }

        /// An edge block crops after the per-value shift: a 3 × 1 image in a
        /// 4 × 1 block, the fill pixel holding a value that would leak if read.
        #[test]
        fn left_justified_edge_block() {
            let stored = [0x7FFu32 << 1, 1 << 1, 0x400 << 1, 0xFFF];
            let d = decoder(
                1,
                3,
                4,
                1,
                12,
                11,
                PixelJustification::Left,
                pack(&stored, 12),
            );
            assert_eq!(decode(&d), vec![0x7FF, 1, 0x400]);
        }

        /// PJUST=R keeps the significant bits in the low end: no shift.
        #[test]
        fn right_justified_values_unchanged() {
            let values = [0x7FFu32, 0, 1, 0x555];
            let d = decoder(
                1,
                4,
                4,
                1,
                12,
                11,
                PixelJustification::Right,
                pack(&values, 12),
            );
            assert_eq!(decode(&d), values);
        }

        /// A malformed ABPP (0, or not below NBPP) decodes the raw NBPP-bit value
        /// instead of shifting significant bits away or panicking.
        #[test]
        fn malformed_abpp_is_not_shifted() {
            let values = [0xABCu32, 0x123, 0xFFF, 0];
            for abpp in [0u8, 12, 13, 99] {
                let d = decoder(
                    1,
                    4,
                    4,
                    1,
                    12,
                    abpp,
                    PixelJustification::Left,
                    pack(&values, 12),
                );
                assert_eq!(decode(&d), values, "ABPP {abpp}");
            }
        }
    }

    /// PVTYPE=SI on bit-packed data: each value is two's complement in its
    /// significant bits and decodes sign-extended to the Int8/Int16 container.
    mod bit_packed_signed_tests {
        use super::bit_packed_edge_block_tests::pack;
        use super::*;

        fn decoder(
            ncols: u32,
            nbpp: u8,
            abpp: u8,
            pvtype: PixelValueType,
            pjust: PixelJustification,
            image_data: Vec<u8>,
        ) -> UncompressedBlockDecoder {
            UncompressedBlockDecoder {
                abpp,
                pvtype,
                pjust,
                ..create_test_decoder(
                    1,
                    ncols,
                    1,
                    1,
                    ncols,
                    1,
                    1,
                    nbpp,
                    InterleaveMode::B,
                    image_data,
                )
            }
        }

        /// Decoded values read as signed integers of the container width.
        fn decode(decoder: &UncompressedBlockDecoder) -> Vec<i32> {
            let (data, _) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            if decoder.nbpp <= 8 {
                data.iter().map(|&v| i32::from(v as i8)).collect()
            } else {
                data.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| i32::from(i16::from_ne_bytes(c)))
                    .collect()
            }
        }

        /// The stored two's complement field of `v` in `bits` bits.
        fn field(v: i32, bits: u8) -> u32 {
            (v as u32) & ((1u32 << bits) - 1)
        }

        /// NBPP 12 covers −2048 to +2047 (JBP Table 5.12-1); 0x800–0xFFF on disk
        /// are the negative values. The sub-byte widths decode to Int8.
        #[test]
        fn full_range_sign_extends() {
            for nbpp in [12u8, 7, 4, 2, 1] {
                let (min, max) = (-(1i32 << (nbpp - 1)), (1i32 << (nbpp - 1)) - 1);
                let values: Vec<i32> = [min, min + 1, -1, 0, 1, max - 1, max]
                    .into_iter()
                    .filter(|v| (min..=max).contains(v))
                    .collect();
                let stored: Vec<u32> = values.iter().map(|&v| field(v, nbpp)).collect();
                let d = decoder(
                    values.len() as u32,
                    nbpp,
                    nbpp,
                    PixelValueType::SignedInt,
                    PixelJustification::Right,
                    pack(&stored, nbpp),
                );
                assert_eq!(decode(&d), values, "NBPP {nbpp}");
            }
        }

        /// The bug report: 0x800 and 0xFFF are −2048 and −1, not 2048 and 4095.
        #[test]
        fn twelve_bit_negative_values() {
            let d = decoder(
                4,
                12,
                12,
                PixelValueType::SignedInt,
                PixelJustification::Right,
                pack(&[0x800, 0xFFF, 0x7FF, 0x000], 12),
            );
            assert_eq!(decode(&d), vec![-2048, -1, 2047, 0]);
        }

        /// With ABPP < NBPP the value is ABPP bits wide and the nonsignificant
        /// bits are 0 (JBP §5.13.2.14, §5.13.2.15), so the sign bit is ABPP−1
        /// whether the significant bits sit high (PJUST=L) or low (PJUST=R).
        #[test]
        fn sign_bit_is_top_significant_bit() {
            for (nbpp, abpp) in [(12u8, 11u8), (12, 8), (7, 5), (4, 3)] {
                let (min, max) = (-(1i32 << (abpp - 1)), (1i32 << (abpp - 1)) - 1);
                let values = vec![min, -1, 0, 1, max];
                for pjust in [PixelJustification::Left, PixelJustification::Right] {
                    let shift = if pjust == PixelJustification::Left {
                        nbpp - abpp
                    } else {
                        0
                    };
                    let stored: Vec<u32> =
                        values.iter().map(|&v| field(v, abpp) << shift).collect();
                    let d = decoder(
                        values.len() as u32,
                        nbpp,
                        abpp,
                        PixelValueType::SignedInt,
                        pjust,
                        pack(&stored, nbpp),
                    );
                    assert_eq!(decode(&d), values, "NBPP {nbpp}, ABPP {abpp}, {pjust:?}");
                }
            }
        }

        /// A malformed ABPP (0, or not below NBPP) sign-extends from bit NBPP−1.
        #[test]
        fn malformed_abpp_sign_extends_from_nbpp() {
            for abpp in [0u8, 12, 13, 99] {
                let d = decoder(
                    3,
                    12,
                    abpp,
                    PixelValueType::SignedInt,
                    PixelJustification::Left,
                    pack(&[0x800, 0xFFF, 0x7FF], 12),
                );
                assert_eq!(decode(&d), vec![-2048, -1, 2047], "ABPP {abpp}");
            }
        }

        /// PVTYPE=INT is not sign-extended.
        #[test]
        fn unsigned_values_unchanged() {
            let d = decoder(
                2,
                12,
                12,
                PixelValueType::UnsignedInt,
                PixelJustification::Right,
                pack(&[0x800, 0xFFF], 12),
            );
            let (data, _) = d.decode_block(0, 0, 0, None).unwrap().into_test_parts();
            let got: Vec<u16> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_ne_bytes(c))
                .collect();
            assert_eq!(got, vec![0x800, 0xFFF]);
        }
    }

    /// PJUST and ABPP < NBPP on byte-aligned NBPP (8, 16, 32): stored values
    /// are whole big-endian containers, justified per JBP §5.13.2.15.
    mod byte_aligned_justification_tests {
        use super::*;

        /// Stores `values` big-endian in `ceil(nbpp / 8)` bytes each.
        pub(super) fn store(values: &[u64], nbpp: u8) -> Vec<u8> {
            let bpp = (nbpp as usize).div_ceil(8);
            values
                .iter()
                .flat_map(|v| v.to_be_bytes()[8 - bpp..].to_vec())
                .collect()
        }

        /// Reads decoded native-endian values of `ceil(nbpp / 8)` bytes each.
        pub(super) fn values(data: &[u8], nbpp: u8) -> Vec<u64> {
            let bpp = (nbpp as usize).div_ceil(8);
            data.chunks_exact(bpp)
                .map(|c| match bpp {
                    1 => u64::from(c[0]),
                    2 => u64::from(u16::from_ne_bytes([c[0], c[1]])),
                    _ => u64::from(u32::from_ne_bytes(c.try_into().unwrap())),
                })
                .collect()
        }

        /// A one-band, one-row, one-block IMODE=B decoder.
        pub(super) fn row_decoder(
            nbpp: u8,
            abpp: u8,
            pvtype: PixelValueType,
            pjust: PixelJustification,
            stored: &[u64],
        ) -> UncompressedBlockDecoder {
            let n = stored.len() as u32;
            UncompressedBlockDecoder {
                abpp,
                pvtype,
                pjust,
                ..create_test_decoder(
                    1,
                    n,
                    1,
                    1,
                    n,
                    1,
                    1,
                    nbpp,
                    InterleaveMode::B,
                    store(stored, nbpp),
                )
            }
        }

        pub(super) fn decode(decoder: &UncompressedBlockDecoder) -> Vec<u64> {
            let (data, _) = decoder
                .decode_block(0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            values(&data, decoder.nbpp)
        }

        /// The bug report's case (NBPP 16, ABPP 11, PJUST=L read ×32) and the
        /// other container widths.
        #[test]
        fn left_justified_values_decode_right_justified() {
            for (nbpp, abpp) in [(8u8, 5u8), (16, 11), (16, 12), (32, 24)] {
                let max = (1u64 << abpp) - 1;
                let expected = vec![0, 1, max / 3, max - 1, max];
                let stored: Vec<u64> = expected.iter().map(|v| v << (nbpp - abpp)).collect();
                let d = row_decoder(
                    nbpp,
                    abpp,
                    PixelValueType::UnsignedInt,
                    PixelJustification::Left,
                    &stored,
                );
                assert_eq!(decode(&d), expected, "NBPP {nbpp}, ABPP {abpp}");
            }
        }

        /// Every IMODE, full and edge blocks, band selection, and the masked
        /// (`decode_block_at_offset`, `decode_band_at_offset`) paths: PJUST=L
        /// decodes to the PJUST=R reading of the same bytes shifted down.
        #[test]
        fn left_justified_every_read_path() {
            let (nbpp, abpp) = (16u8, 11u8);
            // 3 × 3 image in 2 × 2 blocks, 2 bands: four blocks of 2·2·2 values.
            let stored: Vec<u64> = (0..32u64).map(|i| (i * 61 % 2048) << 5).collect();
            for imode in [
                InterleaveMode::B,
                InterleaveMode::P,
                InterleaveMode::R,
                InterleaveMode::S,
            ] {
                let make = |pjust| UncompressedBlockDecoder {
                    abpp,
                    pjust,
                    ..create_test_decoder(3, 3, 2, 2, 2, 2, 2, nbpp, imode, store(&stored, nbpp))
                };
                let (left, right) = (
                    make(PixelJustification::Left),
                    make(PixelJustification::Right),
                );
                let shifted = |t: DlTensor| -> Vec<u64> {
                    values(&t.into_test_parts().0, nbpp)
                        .into_iter()
                        .map(|v| v >> 5)
                        .collect()
                };
                let plain = |t: DlTensor| values(&t.into_test_parts().0, nbpp);
                for (row, col) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    for bands in [None, Some(&[1u32][..])] {
                        assert_eq!(
                            plain(left.decode_block(row, col, 0, bands).unwrap()),
                            shifted(right.decode_block(row, col, 0, bands).unwrap()),
                            "{imode:?} block ({row}, {col}) bands {bands:?}"
                        );
                    }
                }
                assert_eq!(
                    plain(left.decode_block_at_offset(16, 1, 1, 0, None).unwrap()),
                    shifted(right.decode_block_at_offset(16, 1, 1, 0, None).unwrap()),
                    "{imode:?} decode_block_at_offset"
                );
                assert_eq!(
                    plain(left.decode_band_at_offset(8, 0, 0, 0).unwrap()),
                    shifted(right.decode_band_at_offset(8, 0, 0, 0).unwrap()),
                    "{imode:?} decode_band_at_offset"
                );
            }
        }

        /// PJUST=R, a malformed ABPP (0, or not below NBPP) and non-integer
        /// PVTYPEs leave the stored values as they are.
        #[test]
        fn values_not_shifted() {
            let stored = [0x07FF, 0x0400, 0x0001];
            let d = row_decoder(
                16,
                11,
                PixelValueType::UnsignedInt,
                PixelJustification::Right,
                &stored,
            );
            assert_eq!(decode(&d), stored, "PJUST=R");
            for abpp in [0u8, 16, 17, 99] {
                let stored = [0xFFFF, 0x8000, 0x0001];
                let d = row_decoder(
                    16,
                    abpp,
                    PixelValueType::UnsignedInt,
                    PixelJustification::Left,
                    &stored,
                );
                assert_eq!(decode(&d), stored, "ABPP {abpp}");
            }
            let stored = [u64::from(1.5f32.to_bits())];
            let d = row_decoder(
                32,
                24,
                PixelValueType::Real,
                PixelJustification::Left,
                &stored,
            );
            assert_eq!(decode(&d), stored, "PVTYPE=R");
        }
    }

    /// PVTYPE=SI with ABPP < NBPP on byte-aligned NBPP: the value is the ABPP
    /// significant bits in two's complement, sign-extended to the container.
    mod byte_aligned_signed_tests {
        use super::byte_aligned_justification_tests::{decode, row_decoder, store, values};
        use super::*;

        /// `v` read as a two's complement `bits`-bit value.
        fn signed(v: u64, bits: u8) -> i64 {
            let s = 64 - u32::from(bits);
            ((v << s) as i64) >> s
        }

        /// The stored two's complement field of `v` in `bits` bits.
        fn field(v: i64, bits: u8) -> u64 {
            (v as u64) & ((1u64 << bits) - 1)
        }

        fn decode_signed(d: &UncompressedBlockDecoder) -> Vec<i64> {
            decode(d).into_iter().map(|v| signed(v, d.nbpp)).collect()
        }

        /// The bug report: NBPP 16, ABPP 12, PJUST=R stores −1 as `0x0FFF`.
        #[test]
        fn twelve_of_sixteen_bits_negative_values() {
            let d = row_decoder(
                16,
                12,
                PixelValueType::SignedInt,
                PixelJustification::Right,
                &[0x0FFF, 0x0800, 0x07FF, 0x0000],
            );
            assert_eq!(decode_signed(&d), vec![-1, -2048, 2047, 0]);
        }

        /// The sign bit is ABPP−1 whether the significant bits sit high (PJUST=L)
        /// or low (PJUST=R); the nonsignificant bits are 0 (JBP §5.13.2.14,
        /// §5.13.2.15).
        #[test]
        fn sign_bit_is_top_significant_bit() {
            for (nbpp, abpp) in [(8u8, 5u8), (8, 1), (16, 11), (16, 12), (32, 24), (32, 31)] {
                let (min, max) = (-(1i64 << (abpp - 1)), (1i64 << (abpp - 1)) - 1);
                let expected: Vec<i64> = [min, min + 1, -1, 0, 1, max - 1, max]
                    .into_iter()
                    .filter(|v| (min..=max).contains(v))
                    .collect();
                for pjust in [PixelJustification::Left, PixelJustification::Right] {
                    let shift = if pjust == PixelJustification::Left {
                        nbpp - abpp
                    } else {
                        0
                    };
                    let stored: Vec<u64> =
                        expected.iter().map(|&v| field(v, abpp) << shift).collect();
                    let d = row_decoder(nbpp, abpp, PixelValueType::SignedInt, pjust, &stored);
                    assert_eq!(
                        decode_signed(&d),
                        expected,
                        "NBPP {nbpp}, ABPP {abpp}, {pjust:?}"
                    );
                }
            }
        }

        /// A malformed ABPP (0, or not below NBPP) sign-extends from bit NBPP−1,
        /// which the container type already does.
        #[test]
        fn malformed_abpp_sign_extends_from_nbpp() {
            for abpp in [0u8, 16, 17, 99] {
                let d = row_decoder(
                    16,
                    abpp,
                    PixelValueType::SignedInt,
                    PixelJustification::Left,
                    &[0x8000, 0xFFFF, 0x7FFF, 0x0FFF],
                );
                assert_eq!(
                    decode_signed(&d),
                    vec![-32768, -1, 32767, 4095],
                    "ABPP {abpp}"
                );
            }
        }

        /// PVTYPE=INT is not sign-extended.
        #[test]
        fn unsigned_values_not_sign_extended() {
            let d = row_decoder(
                16,
                12,
                PixelValueType::UnsignedInt,
                PixelJustification::Right,
                &[0x0FFF, 0x0800],
            );
            assert_eq!(decode(&d), vec![0x0FFF, 0x0800]);
        }

        /// Every IMODE, full and edge blocks, band selection, and the masked
        /// (`decode_block_at_offset`, `decode_band_at_offset`) paths sign-extend.
        #[test]
        fn every_read_path_sign_extends() {
            let (nbpp, abpp) = (16u8, 12u8);
            for pjust in [PixelJustification::Left, PixelJustification::Right] {
                let shift = if pjust == PixelJustification::Left {
                    nbpp - abpp
                } else {
                    0
                };
                // 3 × 3 image in 2 × 2 blocks, 2 bands: four blocks of 2·2·2
                // values, half of them negative.
                let stored: Vec<u64> = (0..32u64).map(|i| (i * 263 % 4096) << shift).collect();
                for imode in [
                    InterleaveMode::B,
                    InterleaveMode::P,
                    InterleaveMode::R,
                    InterleaveMode::S,
                ] {
                    let make = |pvtype, pjust| UncompressedBlockDecoder {
                        abpp,
                        pvtype,
                        pjust,
                        ..create_test_decoder(
                            3,
                            3,
                            2,
                            2,
                            2,
                            2,
                            2,
                            nbpp,
                            imode,
                            store(&stored, nbpp),
                        )
                    };
                    let si = make(PixelValueType::SignedInt, pjust);
                    // The same bytes read as raw unsigned containers.
                    let raw = make(PixelValueType::UnsignedInt, PixelJustification::Right);
                    let got = |t: DlTensor| -> Vec<i64> {
                        values(&t.into_test_parts().0, nbpp)
                            .into_iter()
                            .map(|v| signed(v, nbpp))
                            .collect()
                    };
                    let want = |t: DlTensor| -> Vec<i64> {
                        values(&t.into_test_parts().0, nbpp)
                            .into_iter()
                            .map(|v| signed(v >> shift, abpp))
                            .collect()
                    };
                    let mut negatives = 0;
                    for (row, col) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                        for bands in [None, Some(&[1u32][..])] {
                            let decoded = got(si.decode_block(row, col, 0, bands).unwrap());
                            negatives += decoded.iter().filter(|&&v| v < 0).count();
                            assert_eq!(
                                decoded,
                                want(raw.decode_block(row, col, 0, bands).unwrap()),
                                "{imode:?} {pjust:?} block ({row}, {col}) bands {bands:?}"
                            );
                        }
                    }
                    assert!(negatives > 0, "{imode:?} {pjust:?} covers negative values");
                    assert_eq!(
                        got(si.decode_block_at_offset(16, 1, 1, 0, None).unwrap()),
                        want(raw.decode_block_at_offset(16, 1, 1, 0, None).unwrap()),
                        "{imode:?} {pjust:?} decode_block_at_offset"
                    );
                    assert_eq!(
                        got(si.decode_band_at_offset(8, 0, 0, 0).unwrap()),
                        want(raw.decode_band_at_offset(8, 0, 0, 0).unwrap()),
                        "{imode:?} {pjust:?} decode_band_at_offset"
                    );
                }
            }
        }
    }

    mod decode_block_at_offset_tests {
        use super::*;

        #[test]
        fn decode_block_at_offset_single_block() {
            // 4x4 image, single block, single band
            let data: Vec<u8> = (0..16).collect();
            let decoder = create_test_decoder(
                4,
                4, // nrows, ncols
                1,
                1, // nbpr, nbpc
                4,
                4, // nppbh, nppbv
                1, // nbands
                8, // nbpp
                InterleaveMode::B,
                data.clone(),
            );

            // Decode at offset 0
            let (block_data, shape) = decoder
                .decode_block_at_offset(0, 0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data, data);
        }

        #[test]
        fn decode_block_at_offset_multi_band() {
            // 4x4 image, single block, 3 bands
            let data = create_test_image_data_bsq(4, 4, 3, 1);
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 3, 8, InterleaveMode::B, data.clone());

            // Decode at offset 0
            let (block_data, shape) = decoder
                .decode_block_at_offset(0, 0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [3, 4, 4]);
            assert_eq!(block_data.len(), 48); // 4x4x3 bands
        }

        #[test]
        fn decode_block_at_offset_with_band_selection() {
            // 4x4 image, single block, 3 bands
            let data = create_test_image_data_bsq(4, 4, 3, 1);
            let decoder = create_test_decoder(4, 4, 1, 1, 4, 4, 3, 8, InterleaveMode::B, data);

            // Select only band 1
            let (block_data, shape) = decoder
                .decode_block_at_offset(0, 0, 0, 0, Some(&[1]))
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data.len(), 16);
        }

        #[test]
        fn decode_block_at_offset_invalid_resolution() {
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 1, 8, InterleaveMode::B, vec![0u8; 16]);

            // Uncompressed images only support resolution level 0
            let result = decoder.decode_block_at_offset(0, 0, 0, 1, None);
            assert!(matches!(
                result,
                Err(CodecError::InvalidBlockCoordinates(0, 0, 1))
            ));
        }

        #[test]
        fn decode_block_at_offset_out_of_bounds() {
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 1, 8, InterleaveMode::B, vec![0u8; 16]);

            // Offset beyond data length
            let result = decoder.decode_block_at_offset(100, 0, 0, 0, None);
            assert!(matches!(result, Err(CodecError::Decode(_))));
        }

        #[test]
        fn decode_block_at_offset_nonzero_offset() {
            // Create data with two blocks worth of data
            // First block: all zeros, Second block: all ones
            let mut data = vec![0u8; 16]; // First block
            data.extend(vec![1u8; 16]); // Second block

            let decoder = create_test_decoder(
                4,
                8, // 4 rows, 8 cols
                2,
                1, // 2 blocks per row, 1 block per col
                4,
                4, // 4x4 block size
                1, // 1 band
                8, // 8 bits per pixel
                InterleaveMode::B,
                data,
            );

            // Decode second block at offset 16
            let (block_data, shape) = decoder
                .decode_block_at_offset(16, 0, 1, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 4, 4]);
            assert_eq!(block_data.len(), 16);
            // All pixels should be 1
            assert!(block_data.iter().all(|&b| b == 1));
        }
    }

    mod remote_tests {
        use super::*;
        use crate::remote::{FakeReader, HeaderAwarePolicy, RangeFetcher};
        use std::sync::Arc;

        /// `(offset, len)` fetch log produced by the fake reader.
        type FetchLog = Arc<std::sync::Mutex<Vec<(u64, usize)>>>;

        /// Build a decoder whose `image_data` is a `Remote` `OwnedBuffer` over
        /// `data` (no eager header prefetch), plus the reader's fetch log.
        #[allow(clippy::too_many_arguments)]
        fn create_remote_decoder(
            nrows: u32,
            ncols: u32,
            nbpr: u32,
            nbpc: u32,
            nppbh: u32,
            nppbv: u32,
            nbands: u32,
            nbpp: u8,
            imode: InterleaveMode,
            data: Vec<u8>,
        ) -> (UncompressedBlockDecoder, FetchLog) {
            let reader = FakeReader::new(data);
            let log = reader.log_handle();
            let fetcher =
                RangeFetcher::with_policy(Box::new(reader), Box::new(HeaderAwarePolicy::new(0)));
            let decoder = UncompressedBlockDecoder {
                image_data: OwnedBuffer::from_remote(fetcher),
                nrows,
                ncols,
                nbpr,
                nbpc,
                nppbh,
                nppbv,
                nbands,
                nbpp,
                abpp: nbpp,
                pvtype: PixelValueType::UnsignedInt,
                pjust: PixelJustification::Right,
                imode,
            };
            (decoder, log)
        }

        /// A full remote decode must match the resident decode byte-for-byte and
        /// must never fetch the whole image data in a single range.
        #[test]
        fn remote_decode_matches_resident_and_is_partial() {
            // 8x8 image, 2x2 block grid (4x4 blocks), 3 bands, IMODE=B.
            let data = create_test_image_data_bsq(8, 8, 3, 1);
            // Note: BSQ helper lays out band-major over the whole image; for a
            // block-organized decode we just need identical bytes on both paths.
            let resident =
                create_test_decoder(8, 8, 2, 2, 4, 4, 3, 8, InterleaveMode::B, data.clone());
            let total_len = data.len();
            let (remote, log) =
                create_remote_decoder(8, 8, 2, 2, 4, 4, 3, 8, InterleaveMode::B, data);

            for row in 0..2 {
                for col in 0..2 {
                    let (r_data, r_shape) = resident
                        .decode_block(row, col, 0, None)
                        .unwrap()
                        .into_test_parts();
                    let (m_data, m_shape) = remote
                        .decode_block(row, col, 0, None)
                        .unwrap()
                        .into_test_parts();
                    assert_eq!(r_shape, m_shape);
                    assert_eq!(r_data, m_data, "block ({row},{col}) differs");
                }
            }

            // The guard never fired (we got here) and no single fetch covered the
            // whole image data buffer.
            let log = log.lock().unwrap();
            assert!(!log.is_empty(), "expected at least one range fetch");
            assert!(
                log.iter().all(|&(_, len)| len < total_len),
                "a fetch covered the whole file: {log:?} (total {total_len})"
            );
        }

        /// Edge-block (P-mode) and band-selected remote decode also work.
        #[test]
        fn remote_edge_block_and_band_selection() {
            // 6x6 image, 4x4 blocks → 2x2 grid with edge blocks, 3 bands, IMODE=P.
            let nrows = 6;
            let ncols = 6;
            // IMODE=P full-block-size layout: nbpr*nbpc blocks, each nppbh*nppbv*nbands.
            let block_size = 4 * 4 * 3;
            let data: Vec<u8> = (0..(4 * block_size)).map(|i| (i % 251) as u8).collect();
            let resident = create_test_decoder(
                nrows,
                ncols,
                2,
                2,
                4,
                4,
                3,
                8,
                InterleaveMode::P,
                data.clone(),
            );
            let (remote, _log) =
                create_remote_decoder(nrows, ncols, 2, 2, 4, 4, 3, 8, InterleaveMode::P, data);

            for (row, col) in [(0u32, 0u32), (0, 1), (1, 0), (1, 1)] {
                let (r, rs) = resident
                    .decode_block(row, col, 0, Some(&[0, 2]))
                    .unwrap()
                    .into_test_parts();
                let (m, ms) = remote
                    .decode_block(row, col, 0, Some(&[0, 2]))
                    .unwrap()
                    .into_test_parts();
                assert_eq!(rs, ms);
                assert_eq!(r, m, "edge block ({row},{col}) differs");
            }
        }

        /// `decode_block_at_offset` works over a `Remote` backing.
        #[test]
        fn remote_decode_block_at_offset() {
            let mut data = vec![0u8; 16];
            data.extend(vec![1u8; 16]);
            let resident =
                create_test_decoder(4, 8, 2, 1, 4, 4, 1, 8, InterleaveMode::B, data.clone());
            let (remote, _log) =
                create_remote_decoder(4, 8, 2, 1, 4, 4, 1, 8, InterleaveMode::B, data);

            let (r, rs) = resident
                .decode_block_at_offset(16, 0, 1, 0, None)
                .unwrap()
                .into_test_parts();
            let (m, ms) = remote
                .decode_block_at_offset(16, 0, 1, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(rs, ms);
            assert_eq!(r, m);
            assert!(m.iter().all(|&b| b == 1));
        }
    }

    /// Masked (IC=NM) blocks at mask offsets: once the mask gives a block's
    /// offset, the block is stored like an NC block, full NPPBH × NPPBV with fill
    /// (JBP-2021.2-063/064) and bit-packed for sub-byte NBPP (JBP-2021.2-067).
    mod masked_block_layout_tests {
        use super::bit_packed_edge_block_tests::{decoded_values, pack};
        use super::*;
        use crate::jbp::image::encoder::BlockEncoder;
        use crate::jbp::image::nc_encoder::UncompressedBlockEncoder;

        /// The 1-bit reproduction from the bit-packed edge block bug, behind a
        /// mask offset: a 3 × 2 image in one 4 × 2 block, rows `[1,0,1,fill]` and
        /// `[0,1,1,fill]` packed to `0b1010_0110`, after one byte of other data.
        #[test]
        fn one_bit_edge_block_at_offset() {
            for imode in [InterleaveMode::B, InterleaveMode::S] {
                let decoder =
                    create_test_decoder(2, 3, 1, 1, 4, 2, 1, 1, imode, vec![0xFF, 0b1010_0110]);
                let (data, shape) = decoder
                    .decode_block_at_offset(1, 0, 0, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 2, 3], "IMODE {imode:?}");
                assert_eq!(data, vec![1, 0, 1, 0, 1, 1], "IMODE {imode:?}");
                let (data, _) = decoder
                    .decode_band_at_offset(1, 0, 0, 0)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(data, vec![1, 0, 1, 0, 1, 1], "IMODE {imode:?} band");
            }
        }

        /// A byte-aligned 3 × 2 image in one 4 × 3 block: each row is read at the
        /// NPPBH stride and the fill (0xEE here) is skipped.
        #[test]
        fn byte_aligned_edge_block_at_offset() {
            let mut data = vec![0x55, 0x55];
            data.extend([1, 2, 3, 0xEE, 4, 5, 6, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE]);
            for imode in [InterleaveMode::B, InterleaveMode::S] {
                let decoder = create_test_decoder(2, 3, 1, 1, 4, 3, 1, 8, imode, data.clone());
                let (block, shape) = decoder
                    .decode_block_at_offset(2, 0, 0, 0, None)
                    .unwrap()
                    .into_test_parts();
                assert_eq!(shape, [1, 2, 3]);
                assert_eq!(block, vec![1, 2, 3, 4, 5, 6], "IMODE {imode:?}");
            }
        }

        /// Source pixel value for (band, row, col), below `max`.
        fn value(band: u32, row: u32, col: u32, max: u32) -> u32 {
            (band * 7 + row * 5 + col * 3 + 1) % max
        }

        /// Native-endian BSQ container bytes for one image tile.
        fn tile(nbpp: u8, nbands: u32, r0: u32, c0: u32, rows: u32, cols: u32) -> Vec<u8> {
            let max = if nbpp >= 16 {
                u16::MAX as u32
            } else {
                1u32 << nbpp
            };
            let mut out = Vec::new();
            for band in 0..nbands {
                for r in 0..rows {
                    for c in 0..cols {
                        let v = value(band, r0 + r, c0 + c, max);
                        if nbpp <= 8 {
                            out.push(v as u8);
                        } else {
                            out.extend_from_slice(&(v as u16).to_ne_bytes());
                        }
                    }
                }
            }
            out
        }

        /// Every block of a 7 × 5 image in 4 × 3 blocks (both edges partial), for
        /// every IMODE and byte-aligned and bit-packed NBPP, stored NC-style in
        /// reverse block order behind a 3-byte prefix and read at its offset.
        /// Each block reads back as the unmasked decoder reads it from an NC image.
        #[test]
        fn masked_blocks_read_like_nc_blocks() {
            let (nrows, ncols, nppbh, nppbv, nbands) = (5u32, 7u32, 4u32, 3u32, 2u32);
            let (nbpr, nbpc) = (ncols.div_ceil(nppbh), nrows.div_ceil(nppbv));
            for nbpp in [1u8, 2, 4, 8, 12, 16] {
                for imode in [
                    InterleaveMode::B,
                    InterleaveMode::P,
                    InterleaveMode::R,
                    InterleaveMode::S,
                ] {
                    // The NC image, and each block written on its own (one-block
                    // image, nominal block size), as the NM writer stores it.
                    let mut nc = UncompressedBlockEncoder::new(
                        nrows, ncols, nbands, nbpp, imode, nppbh, nppbv,
                    );
                    let mut blocks = Vec::new();
                    for br in 0..nbpc {
                        for bc in 0..nbpr {
                            let rows = nppbv.min(nrows - br * nppbv);
                            let cols = nppbh.min(ncols - bc * nppbh);
                            let t = tile(nbpp, nbands, br * nppbv, bc * nppbh, rows, cols);
                            let shape = [nbands, rows, cols];
                            nc.encode_block(br, bc, &t, shape).unwrap();
                            let mut one = UncompressedBlockEncoder::new(
                                rows, cols, nbands, nbpp, imode, nppbh, nppbv,
                            );
                            one.encode_block(0, 0, &t, shape).unwrap();
                            blocks.push(((br, bc), Box::new(one).finalize().unwrap()));
                        }
                    }
                    let nc_data = Box::new(nc).finalize().unwrap();
                    let nc_decoder = create_test_decoder(
                        nrows, ncols, nbpr, nbpc, nppbh, nppbv, nbands, nbpp, imode, nc_data,
                    );

                    let mut nm_data = vec![0xA5; 3];
                    let mut offsets = Vec::new();
                    for (pos, block) in blocks.iter().rev() {
                        offsets.push((*pos, nm_data.len() as u64, block.len()));
                        nm_data.extend_from_slice(block);
                    }
                    let nm_decoder = create_test_decoder(
                        nrows, ncols, nbpr, nbpc, nppbh, nppbv, nbands, nbpp, imode, nm_data,
                    );
                    let band_bytes = ((nppbh * nppbv) as usize * nbpp as usize).div_ceil(8);
                    for ((br, bc), offset, len) in offsets {
                        let ctx = format!("NBPP {nbpp}, IMODE {imode:?}, block ({br}, {bc})");
                        assert_eq!(len, band_bytes * nbands as usize, "{ctx}: stored size");
                        let want = nc_decoder.decode_block(br, bc, 0, None).unwrap();
                        let got = nm_decoder
                            .decode_block_at_offset(offset, br, bc, 0, None)
                            .unwrap();
                        assert_eq!(got.block_shape(), want.block_shape(), "{ctx}");
                        let want = want.as_bytes().unwrap().to_vec();
                        assert_eq!(got.as_bytes().unwrap(), &want[..], "{ctx}");
                        if imode == InterleaveMode::S {
                            // Per-band records step by one full band plane.
                            let plane = want.len() / nbands as usize;
                            for band in 0..nbands as usize {
                                let got = nm_decoder
                                    .decode_band_at_offset(
                                        offset + (band * band_bytes) as u64,
                                        br,
                                        bc,
                                        0,
                                    )
                                    .unwrap();
                                assert_eq!(
                                    got.as_bytes().unwrap(),
                                    &want[band * plane..(band + 1) * plane],
                                    "{ctx}, band {band}"
                                );
                            }
                        }
                    }
                }
            }
        }

        /// Bit-packed edge block written by hand (independent of the encoder):
        /// a 12-bit 3 × 2 image in one 4 × 2 block, fill at the maximum value.
        #[test]
        fn twelve_bit_edge_block_at_offset() {
            let values = [1u32, 2, 3, 4095, 4, 5, 6, 4095];
            let mut data = vec![0u8; 5];
            data.extend(pack(&values, 12));
            let decoder = create_test_decoder(2, 3, 1, 1, 4, 2, 1, 12, InterleaveMode::B, data);
            let (block, shape) = decoder
                .decode_block_at_offset(5, 0, 0, 0, None)
                .unwrap()
                .into_test_parts();
            assert_eq!(shape, [1, 2, 3]);
            assert_eq!(decoded_values(&block, 12), vec![1, 2, 3, 4, 5, 6]);
        }
    }

    mod compression_type_tests {
        use super::*;

        #[test]
        fn num_resolution_levels() {
            let decoder =
                create_test_decoder(4, 4, 1, 1, 4, 4, 1, 8, InterleaveMode::B, vec![0u8; 16]);
            assert_eq!(decoder.num_resolution_levels(), 1);
        }
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    /// Generate valid InterleaveMode
    fn interleave_mode_strategy() -> impl Strategy<Value = InterleaveMode> {
        prop_oneof![
            Just(InterleaveMode::B),
            Just(InterleaveMode::P),
            Just(InterleaveMode::R),
            Just(InterleaveMode::S),
        ]
    }

    /// Generate valid image dimensions for testing (small for speed)
    fn image_params_strategy() -> impl Strategy<Value = (u32, u32, u32, u32, u32)> {
        (
            1u32..=4, // nppbh (block width)
            1u32..=4, // nppbv (block height)
            1u32..=3, // nbpr (blocks per row)
            1u32..=3, // nbpc (blocks per column)
            1u32..=4, // nbands
        )
    }

    /// Generate valid nbpp values for testing (includes non-byte-aligned > 8)
    fn nbpp_strategy() -> impl Strategy<Value = u8> {
        prop_oneof![Just(1u8), Just(2u8), Just(4u8), Just(8u8), Just(12u8)]
    }

    /// Pack pixel values into bit-packed form for test data generation.
    ///
    /// For NBPP <= 8: `pixels` is one u8 per pixel value.
    /// For NBPP > 8: `pixels` is `bpp` bytes per pixel in big-endian.
    fn pack_pixels_generic(pixels: &[u8], nbpp: u8) -> Vec<u8> {
        let nbpp_usize = nbpp as usize;
        let bpp = (nbpp_usize).div_ceil(8);
        let num_pixels = pixels.len() / bpp;
        let total_bits = num_pixels * nbpp_usize;
        let packed_len = total_bits.div_ceil(8);
        let mut packed = vec![0u8; packed_len];
        let mask: u32 = (1u32 << nbpp_usize) - 1;

        let mut bit_offset = 0usize;
        for i in 0..num_pixels {
            let value: u32 = match bpp {
                1 => pixels[i] as u32,
                2 => u16::from_be_bytes([pixels[i * 2], pixels[i * 2 + 1]]) as u32,
                _ => unreachable!(),
            };
            let value = value & mask;

            let mut bits_remaining = nbpp_usize;
            let mut current_bit = bit_offset;
            let mut val_bits_left = value;

            while bits_remaining > 0 {
                let byte_idx = current_bit / 8;
                let bit_within_byte = current_bit % 8;
                let bits_available = 8 - bit_within_byte;
                let bits_to_write = bits_remaining.min(bits_available);

                let shift = bits_remaining - bits_to_write;
                let fragment = ((val_bits_left >> shift) & ((1u32 << bits_to_write) - 1)) as u8;

                packed[byte_idx] |= fragment << (bits_available - bits_to_write);
                bits_remaining -= bits_to_write;
                val_bits_left &= (1u32 << shift) - 1;
                current_bit += bits_to_write;
            }

            bit_offset += nbpp_usize;
        }

        packed
    }

    /// Create test decoder with generated parameters (8-bpp only, legacy wrapper).
    fn create_decoder_with_data(
        nppbh: u32,
        nppbv: u32,
        nbpr: u32,
        nbpc: u32,
        nbands: u32,
        imode: InterleaveMode,
    ) -> (UncompressedBlockDecoder, Vec<Vec<Vec<Vec<u8>>>>) {
        create_decoder_with_data_nbpp(nppbh, nppbv, nbpr, nbpc, nbands, imode, 8)
    }

    /// Create test decoder with generated parameters and configurable nbpp.
    ///
    /// Returns the decoder and expected decoded output bytes per block.
    /// Expected output is in BSQ format with `bpp` bytes per pixel (native-endian
    /// after the BE→NE swap that `decode_block` performs).
    #[allow(clippy::cognitive_complexity)]
    fn create_decoder_with_data_nbpp(
        nppbh: u32,
        nppbv: u32,
        nbpr: u32,
        nbpc: u32,
        nbands: u32,
        imode: InterleaveMode,
        nbpp: u8,
    ) -> (UncompressedBlockDecoder, Vec<Vec<Vec<Vec<u8>>>>) {
        let nrows = nbpc * nppbv;
        let ncols = nbpr * nppbh;
        let bpp = (nbpp as usize).div_ceil(8);
        #[allow(clippy::manual_is_multiple_of)]
        let is_bit_packed = nbpp % 8 != 0;
        let max_val: u32 = if is_bit_packed {
            (1u32 << nbpp) - 1
        } else if nbpp == 8 {
            255
        } else {
            // For 16/32-bit byte-aligned, keep values small for test simplicity
            255
        };

        // Generate pixel value for a given position
        let pixel_val = |band: u32, block_row: u32, block_col: u32, row: u32, col: u32| -> u32 {
            (band * 100 + block_row * 40 + block_col * 10 + row * 4 + col) % (max_val + 1)
        };

        // Create expected decoded output bytes organized as
        // [block_row][block_col][band][bytes_for_all_pixels_in_band]
        // After decode_block, the output is in native-endian format.
        let mut expected: Vec<Vec<Vec<Vec<u8>>>> = Vec::new();
        for block_row in 0..nbpc {
            let mut br = Vec::new();
            for block_col in 0..nbpr {
                let mut bc = Vec::new();
                for band in 0..nbands {
                    let mut bb = Vec::new();
                    for row in 0..nppbv {
                        for col in 0..nppbh {
                            let val = pixel_val(band, block_row, block_col, row, col);
                            match bpp {
                                1 => bb.push(val as u8),
                                2 => bb.extend_from_slice(&(val as u16).to_ne_bytes()),
                                4 => bb.extend_from_slice(&val.to_ne_bytes()),
                                _ => unreachable!(),
                            }
                        }
                    }
                    bc.push(bb);
                }
                br.push(bc);
            }
            expected.push(br);
        }

        // Create on-disk data in the appropriate format based on IMODE.
        // For bit-packed NBPP: pack values into bitstream.
        // For byte-aligned NBPP: store as big-endian bytes (NITF on-disk format).
        let data = match imode {
            InterleaveMode::S => {
                let mut d = Vec::new();
                for band in 0..nbands {
                    for block_row in 0..nbpc {
                        for block_col in 0..nbpr {
                            let mut block_pixels = Vec::new();
                            for row in 0..nppbv {
                                for col in 0..nppbh {
                                    let val = pixel_val(band, block_row, block_col, row, col);
                                    match bpp {
                                        1 => block_pixels.push(val as u8),
                                        2 => block_pixels
                                            .extend_from_slice(&(val as u16).to_be_bytes()),
                                        4 => block_pixels.extend_from_slice(&val.to_be_bytes()),
                                        _ => unreachable!(),
                                    }
                                }
                            }
                            if is_bit_packed {
                                d.extend_from_slice(&pack_pixels_generic(&block_pixels, nbpp));
                            } else {
                                d.extend_from_slice(&block_pixels);
                            }
                        }
                    }
                }
                d
            }
            InterleaveMode::B => {
                let mut d = Vec::new();
                for block_row in 0..nbpc {
                    for block_col in 0..nbpr {
                        for band in 0..nbands {
                            let mut block_pixels = Vec::new();
                            for row in 0..nppbv {
                                for col in 0..nppbh {
                                    let val = pixel_val(band, block_row, block_col, row, col);
                                    match bpp {
                                        1 => block_pixels.push(val as u8),
                                        2 => block_pixels
                                            .extend_from_slice(&(val as u16).to_be_bytes()),
                                        4 => block_pixels.extend_from_slice(&val.to_be_bytes()),
                                        _ => unreachable!(),
                                    }
                                }
                            }
                            if is_bit_packed {
                                d.extend_from_slice(&pack_pixels_generic(&block_pixels, nbpp));
                            } else {
                                d.extend_from_slice(&block_pixels);
                            }
                        }
                    }
                }
                d
            }
            InterleaveMode::P => {
                let mut d = Vec::new();
                for block_row in 0..nbpc {
                    for block_col in 0..nbpr {
                        for row in 0..nppbv {
                            for col in 0..nppbh {
                                for band in 0..nbands {
                                    let val = pixel_val(band, block_row, block_col, row, col);
                                    match bpp {
                                        1 => d.push(val as u8),
                                        2 => d.extend_from_slice(&(val as u16).to_be_bytes()),
                                        4 => d.extend_from_slice(&val.to_be_bytes()),
                                        _ => unreachable!(),
                                    }
                                }
                            }
                        }
                    }
                }
                d
            }
            InterleaveMode::R => {
                let mut d = Vec::new();
                for block_row in 0..nbpc {
                    for block_col in 0..nbpr {
                        for row in 0..nppbv {
                            for band in 0..nbands {
                                for col in 0..nppbh {
                                    let val = pixel_val(band, block_row, block_col, row, col);
                                    match bpp {
                                        1 => d.push(val as u8),
                                        2 => d.extend_from_slice(&(val as u16).to_be_bytes()),
                                        4 => d.extend_from_slice(&val.to_be_bytes()),
                                        _ => unreachable!(),
                                    }
                                }
                            }
                        }
                    }
                }
                d
            }
        };

        let decoder = UncompressedBlockDecoder {
            image_data: OwnedBuffer::from_vec(data.clone()),
            nrows,
            ncols,
            nbpr,
            nbpc,
            nppbh,
            nppbv,
            nbands,
            nbpp,
            abpp: nbpp,
            pvtype: PixelValueType::UnsignedInt,
            pjust: PixelJustification::Right,
            imode,
        };

        (decoder, expected)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Property 6: Block Access Returns Correct Data
        /// For any valid block coordinates and image data, the data returned by
        /// get_block() SHALL contain the correct pixel values for that block region.
        /// **Validates: Requirements 6.1, 6.2, 6.5**
        #[test]
        fn block_access_returns_correct_data(
            (nppbh, nppbv, nbpr, nbpc, nbands) in image_params_strategy(),
            imode in interleave_mode_strategy(),
            nbpp in nbpp_strategy(),
            block_row in 0u32..3,
            block_col in 0u32..3,
        ) {
            // Skip if block coordinates are out of range
            if block_row >= nbpc || block_col >= nbpr {
                return Ok(());
            }
            // Bit-packed only supports IMODE B and S
            if nbpp % 8 != 0 && matches!(imode, InterleaveMode::P | InterleaveMode::R) {
                return Ok(());
            }

            let (decoder, expected) = create_decoder_with_data_nbpp(
                nppbh, nppbv, nbpr, nbpc, nbands, imode, nbpp
            );

            let result = decoder.decode_block(block_row, block_col, 0, None);
            prop_assert!(result.is_ok(), "decode_block should succeed for valid coordinates");

            let (block_data, shape) = result.unwrap().into_test_parts();
            let bpp = (nbpp as usize).div_ceil(8);

            // Verify shape is correct - shape is [bands, rows, cols] (CHW format)
            prop_assert_eq!(shape[0], nbands, "Band count should match");
            prop_assert_eq!(shape[1], nppbv, "Block rows should match nppbv");
            prop_assert_eq!(shape[2], nppbh, "Block cols should match nppbh");

            // Verify data size matches shape (accounts for bytes_per_pixel)
            let expected_size = (shape[0] as usize) * (shape[1] as usize) * (shape[2] as usize) * bpp;
            prop_assert_eq!(
                block_data.len(), expected_size,
                "Data size should match shape: {} vs {}x{}x{}x{}",
                block_data.len(), shape[0], shape[1], shape[2], bpp
            );

            // Verify pixel values are correct (output is in BSQ format)
            let expected_block = &expected[block_row as usize][block_col as usize];
            let pixels_per_band = (nppbv as usize) * (nppbh as usize);

            for band in 0..nbands {
                let band_offset = (band as usize) * pixels_per_band * bpp;
                let expected_band = &expected_block[band as usize];

                prop_assert_eq!(
                    &block_data[band_offset..band_offset + expected_band.len()],
                    &expected_band[..],
                    "Band {} mismatch for block ({}, {}), imode={:?}, nbpp={}",
                    band, block_row, block_col, imode, nbpp
                );
            }
        }

        /// Property 7: Invalid Block Coordinates Return Error
        /// For any block coordinates outside the valid range, get_block() SHALL
        /// return an InvalidBlockCoordinates error.
        /// **Validates: Requirements 6.3, 6.4**
        #[test]
        fn invalid_block_coordinates_return_error(
            (nppbh, nppbv, nbpr, nbpc, nbands) in image_params_strategy(),
            imode in interleave_mode_strategy(),
            extra_row in 0u32..5,
            extra_col in 0u32..5,
        ) {
            let (decoder, _expected) = create_decoder_with_data(
                nppbh, nppbv, nbpr, nbpc, nbands, imode
            );

            // Test row out of bounds
            let invalid_row = nbpc + extra_row;
            let result = decoder.decode_block(invalid_row, 0, 0, None);
            prop_assert!(
                matches!(result, Err(CodecError::InvalidBlockCoordinates(r, 0, 0)) if r == invalid_row),
                "Should return InvalidBlockCoordinates for row {} >= nbpc {}",
                invalid_row, nbpc
            );

            // Test col out of bounds
            let invalid_col = nbpr + extra_col;
            let result = decoder.decode_block(0, invalid_col, 0, None);
            prop_assert!(
                matches!(result, Err(CodecError::InvalidBlockCoordinates(0, c, 0)) if c == invalid_col),
                "Should return InvalidBlockCoordinates for col {} >= nbpr {}",
                invalid_col, nbpr
            );

            // Test both out of bounds
            let result = decoder.decode_block(invalid_row, invalid_col, 0, None);
            prop_assert!(
                matches!(result, Err(CodecError::InvalidBlockCoordinates(r, c, 0)) if r == invalid_row && c == invalid_col),
                "Should return InvalidBlockCoordinates for ({}, {}) >= ({}, {})",
                invalid_row, invalid_col, nbpc, nbpr
            );
        }

        /// Property 4: Pixel Data Round-Trip per IMODE
        /// For any valid image pixel data and interleave mode (B, P, R, S),
        /// writing the pixel data and then reading it back with the same IMODE
        /// SHALL produce byte-identical output.
        /// **Validates: Requirements 5.1-5.6, 10.1-10.8, 17.2**
        #[test]
        fn pixel_data_round_trip_per_imode(
            (nppbh, nppbv, nbpr, nbpc, nbands) in image_params_strategy(),
            imode in interleave_mode_strategy(),
            nbpp in nbpp_strategy(),
        ) {
            // Bit-packed only supports IMODE B and S
            if nbpp % 8 != 0 && matches!(imode, InterleaveMode::P | InterleaveMode::R) {
                return Ok(());
            }

            let (decoder, expected) = create_decoder_with_data_nbpp(
                nppbh, nppbv, nbpr, nbpc, nbands, imode, nbpp
            );
            let bpp = (nbpp as usize).div_ceil(8);

            // Read all blocks and verify they match expected values
            for block_row in 0..nbpc {
                for block_col in 0..nbpr {
                    let result = decoder.decode_block(block_row, block_col, 0, None);
                    prop_assert!(result.is_ok(), "decode_block should succeed");

                    let (block_data, shape) = result.unwrap().into_test_parts();

                    // Verify shape - shape is [bands, rows, cols] (CHW format)
                    prop_assert_eq!(shape[0], nbands, "Band count should match");
                    prop_assert_eq!(shape[1], nppbv, "Block rows should match");
                    prop_assert_eq!(shape[2], nppbh, "Block cols should match");

                    // Verify data matches expected (output is always BSQ)
                    let expected_block = &expected[block_row as usize][block_col as usize];
                    let pixels_per_band = (nppbv as usize) * (nppbh as usize);

                    for band in 0..nbands {
                        let band_offset = (band as usize) * pixels_per_band * bpp;
                        let expected_band = &expected_block[band as usize];

                        prop_assert_eq!(
                            &block_data[band_offset..band_offset + expected_band.len()],
                            &expected_band[..],
                            "Band {} mismatch at block ({}, {}), imode={:?}, nbpp={}",
                            band, block_row, block_col, imode, nbpp
                        );
                    }
                }
            }
        }
    }
}
