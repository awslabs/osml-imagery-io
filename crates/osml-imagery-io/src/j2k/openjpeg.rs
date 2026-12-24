//! OpenJPEG-based JPEG 2000 codec implementation.
//!
//! This module provides the default JPEG 2000 codec implementation using
//! the OpenJPEG library (libopenjp2) via FFI bindings.
//!
//! # Features
//!
//! - JPEG 2000 Part 1 encoding and decoding
//! - Bit depths from 1 to 38 bits per pixel
//! - Multi-component (multi-band) images
//! - Tile-based incremental encoding
//! - Multi-threaded encoding/decoding
//!
//! # Limitations
//!
//! - HTJ2K (Part 15) is not supported by OpenJPEG

use std::os::raw::c_int;
use std::sync::Arc;

use crate::error::CodecError;
use crate::owned_buffer::OwnedBuffer;

#[cfg(any(test, feature = "nitf"))]
use super::codec::J2KCodecCapabilities;
use super::codec::{J2KCodec, J2KDecodeParams, J2KDecodeResult, J2KEncodeParams, J2KEncodeState};
use super::ffi::{OjpCodec, OjpImage, OjpStream};
use osml_openjpeg_sys::{self as sys, opj_cparameters_t, opj_dparameters_t, OPJ_TRUE};

// =============================================================================
// Helpers
// =============================================================================

/// `ceil(n / 2^r)`, OpenJPEG's coordinate reduction for resolution level `r`.
fn ceil_div_pow2(n: u32, r: u32) -> u32 {
    (u64::from(n).div_ceil(1u64 << r.min(63))) as u32
}

/// The grid a decoded tile is returned on: the finest component sampling
/// (`min XRsiz`, `min YRsiz`) at the decoded resolution level. Components with
/// coarser sampling are upsampled to it.
///
/// Coordinates follow OpenJPEG (`opj_j2k_update_image_dimensions`): a component
/// with sub-sampling `dx` covers `ceil(x0 / dx) .. ceil(x1 / dx)` of a reference
/// rectangle `x0 .. x1`, and resolution level `r` maps a coordinate `c` to
/// `ceil(c / 2^r)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutputGrid {
    /// Finest sub-sampling.
    sampling: (u32, u32),
    /// Absolute top-left output sample, at the decoded resolution.
    origin: (u32, u32),
    width: u32,
    height: u32,
    level: u32,
}

impl OutputGrid {
    /// Output grid of the reference rectangle `[x0, x1) x [y0, y1)` for
    /// components with the given `(dx, dy)` sub-sampling, at resolution `level`.
    fn new(
        (x0, y0): (u32, u32),
        (x1, y1): (u32, u32),
        subsampling: impl Iterator<Item = (u32, u32)>,
        level: u32,
    ) -> Self {
        let (gx, gy) = subsampling.fold((u32::MAX, u32::MAX), |(gx, gy), (dx, dy)| {
            (gx.min(dx.max(1)), gy.min(dy.max(1)))
        });
        let reduce = |c: u32, g: u32| ceil_div_pow2(c.div_ceil(g), level);
        let origin = (reduce(x0, gx), reduce(y0, gy));
        Self {
            sampling: (gx, gy),
            origin,
            width: reduce(x1, gx).saturating_sub(origin.0),
            height: reduce(y1, gy).saturating_sub(origin.1),
            level,
        }
    }

    /// Emit one component's samples on this grid, row by row. Each output sample
    /// takes the component sample at or before its reference-grid position
    /// (nearest-neighbour replication, as `opj_decompress -upsample` does, except
    /// that output samples left of or above the first component sample take that
    /// sample rather than 0).
    fn resample(
        &self,
        info: &super::ffi::ComponentInfo,
        data: &[i32],
        mut emit: impl FnMut(i32) -> Result<(), CodecError>,
    ) -> Result<(), CodecError> {
        let (w, h) = (info.width as usize, info.height as usize);
        let pixels = self.width as usize * self.height as usize;
        if w == 0 || h == 0 {
            // A sub-sampled component can have no sample inside a small tile.
            return (0..pixels).try_for_each(|_| emit(0));
        }
        if data.len() < w * h {
            return Err(CodecError::Decode(format!(
                "Decoded component has {} samples, expected {w}x{h}",
                data.len()
            )));
        }
        if (info.dx.max(1), info.dy.max(1)) == self.sampling
            && (w, h) == (self.width as usize, self.height as usize)
        {
            return data[..pixels].iter().try_for_each(|&v| emit(v));
        }
        // Map output index -> component index along one axis.
        let axis = |origin: u32, g: u32, d: u32, comp_x0: u32, n: usize, len: u32| {
            let comp_origin = u64::from(ceil_div_pow2(comp_x0, self.level));
            (0..len)
                .map(|i| {
                    let pos =
                        (u64::from(origin) + u64::from(i)) * u64::from(g) / u64::from(d.max(1));
                    (pos.saturating_sub(comp_origin) as usize).min(n - 1)
                })
                .collect::<Vec<_>>()
        };
        let cols = axis(
            self.origin.0,
            self.sampling.0,
            info.dx,
            info.x0,
            w,
            self.width,
        );
        let rows = axis(
            self.origin.1,
            self.sampling.1,
            info.dy,
            info.y0,
            h,
            self.height,
        );
        for &r in &rows {
            let row = &data[r * w..(r + 1) * w];
            for &c in &cols {
                emit(row[c])?;
            }
        }
        Ok(())
    }
}

/// Serialize a single decoded sample value into the output buffer.
#[inline]
fn serialize_sample(
    value: i32,
    bytes_per_sample: usize,
    output: &mut Vec<u8>,
) -> Result<(), CodecError> {
    match bytes_per_sample {
        1 => output.push(value as u8),
        2 => output.extend_from_slice(&(value as u16).to_ne_bytes()),
        4 => output.extend_from_slice(&(value as u32).to_ne_bytes()),
        8 => output.extend_from_slice(&(value as i64 as u64).to_ne_bytes()),
        _ => {
            return Err(CodecError::Decode(format!(
                "Unsupported precision: {} bytes per sample",
                bytes_per_sample
            )));
        }
    }
    Ok(())
}

/// Map bit precision to the number of bytes per sample, aligned to PixelType buckets.
fn bytes_per_sample_for_precision(precision: u8) -> Result<usize, CodecError> {
    match precision {
        1..=8 => Ok(1),
        9..=16 => Ok(2),
        17..=32 => Ok(4),
        33..=64 => Ok(8),
        _ => Err(CodecError::Decode(format!(
            "Unsupported bit precision: {}",
            precision
        ))),
    }
}

// =============================================================================
// OpenJPEG Codec
// =============================================================================

/// OpenJPEG-based J2K codec implementation.
///
/// This is the default JPEG 2000 codec, using the OpenJPEG library (libopenjp2).
/// It supports JPEG 2000 Part 1 encoding and decoding with bit depths up to 38 bits.
///
/// # Thread Safety
///
/// `OpenJpegCodec` is thread-safe and can be shared across threads. Each
/// encoding/decoding operation creates its own internal state.
pub struct OpenJpegCodec {
    num_threads: usize,
}

/// OpenJPEG's internal stream read-buffer size. Exposed for tests that need a
/// codestream larger than one buffer fill to observe partial (range) reads.
#[cfg(test)]
pub(crate) fn stream_buffer_size() -> usize {
    super::ffi::STREAM_BUFFER_SIZE
}

impl OpenJpegCodec {
    /// Create a new OpenJPEG codec with default settings.
    ///
    /// Uses all available CPU cores for multi-threaded encoding/decoding.
    pub fn new() -> Self {
        Self {
            num_threads: std::thread::available_parallelism()
                .map(|p| p.get())
                .unwrap_or(1),
        }
    }

    /// Scan a J2K codestream for the COD marker (0xFF52) and extract the number of
    /// decomposition levels from the SPcod parameter.
    ///
    /// The caller must ensure the codestream starts with a valid SOC marker (0xFF4F).
    fn parse_cod_decomposition_levels(codestream: &[u8]) -> Result<u8, CodecError> {
        let len = codestream.len();
        let mut pos = 2; // skip SOC marker

        while pos + 1 < len {
            // Each marker starts with 0xFF
            if codestream[pos] != 0xFF {
                return Err(CodecError::Decode(
                    "Invalid JPEG 2000 codestream: expected marker".into(),
                ));
            }

            let marker_type = codestream[pos + 1];

            // SOC (0x4F) and SOD (0x93) have no length field; skip them
            if marker_type == 0x4F {
                pos += 2;
                continue;
            }

            // SOD marks the start of tile data — stop scanning
            if marker_type == 0x93 {
                break;
            }

            // All other markers have a 2-byte length field after the marker
            if pos + 3 >= len {
                break;
            }
            let seg_len = ((codestream[pos + 2] as usize) << 8) | (codestream[pos + 3] as usize);

            // COD marker: 0xFF52
            if marker_type == 0x52 {
                // Need at least 8 bytes after marker: Lcod(2) + Scod(1) + SGcod(4) + SPcod(1)
                if pos + 9 >= len || seg_len < 8 {
                    return Err(CodecError::Decode(
                        "JPEG 2000 COD marker segment too short".into(),
                    ));
                }
                // SPcod byte 0 is at offset 9 from marker start:
                // marker(2) + Lcod(2) + Scod(1) + SGcod(4) = 9
                return Ok(codestream[pos + 9]);
            }

            // Advance past this marker segment: marker(2) + segment body(seg_len)
            pos += 2 + seg_len;
        }

        Err(CodecError::Decode(
            "JPEG 2000 codestream: COD marker not found".into(),
        ))
    }
}

impl Default for OpenJpegCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl J2KCodec for OpenJpegCodec {
    #[cfg(any(test, feature = "nitf"))]
    fn capabilities(&self) -> J2KCodecCapabilities {
        J2KCodecCapabilities {
            max_bit_depth: 38,
            htj2k_decode: false, // OpenJPEG doesn't support HTJ2K
            htj2k_encode: false,
            name: "OpenJPEG",
        }
    }

    fn start_encode(
        &self,
        params: &J2KEncodeParams,
    ) -> Result<Box<dyn J2KEncodeState>, CodecError> {
        if params.htj2k {
            return Err(CodecError::Unsupported(
                "OpenJPEG does not support HTJ2K encoding".into(),
            ));
        }

        let state = OpenJpegEncodeState::new(params, self.num_threads)?;
        Ok(Box::new(state))
    }

    fn get_resolution_levels(&self, codestream: &[u8]) -> Result<u32, CodecError> {
        // Validate codestream: must start with SOC marker (0xFF4F)
        if codestream.len() < 2 || codestream[0] != 0xFF || codestream[1] != 0x4F {
            return Err(CodecError::Decode(
                "Invalid JPEG 2000 codestream: missing SOC marker".into(),
            ));
        }

        // Parse the COD marker (0xFF52) from the codestream header to read the actual
        // number of decomposition levels. The COD marker segment layout is:
        //   [0..2]  marker: 0xFF52
        //   [2..4]  Lcod: segment length (big-endian u16, includes itself but not marker)
        //   [4]     Scod: coding style
        //   [5]     SGcod byte 0: progression order
        //   [6..8]  SGcod bytes 1-2: number of layers (big-endian u16)
        //   [8]     SGcod byte 3: multiple component transform
        //   [9]     SPcod byte 0: number of decomposition levels
        //
        // Resolution levels = decomposition_levels + 1.
        let decomp_levels = Self::parse_cod_decomposition_levels(codestream)?;
        Ok(decomp_levels as u32 + 1)
    }

    fn get_tile_info(&self, codestream: &[u8]) -> Result<(u32, u32, u32, u32), CodecError> {
        // Validate codestream
        if codestream.len() < 2 || codestream[0] != 0xFF || codestream[1] != 0x4F {
            return Err(CodecError::Decode(
                "Invalid JPEG 2000 codestream: missing SOC marker".into(),
            ));
        }

        // Parse SIZ marker to get tile dimensions
        // SIZ marker structure (after SOC 0xFF4F):
        // - 0xFF51 (SIZ marker)
        // - Lsiz (2 bytes) - length of marker segment
        // - Rsiz (2 bytes) - capabilities
        // - Xsiz (4 bytes) - image width
        // - Ysiz (4 bytes) - image height
        // - XOsiz (4 bytes) - image X offset
        // - YOsiz (4 bytes) - image Y offset
        // - XTsiz (4 bytes) - tile width
        // - YTsiz (4 bytes) - tile height
        // - XTOsiz (4 bytes) - tile X offset
        // - YTOsiz (4 bytes) - tile Y offset

        // Find SIZ marker (0xFF51)
        let mut pos = 2; // Skip SOC
        while pos + 2 <= codestream.len() {
            if codestream[pos] == 0xFF && codestream[pos + 1] == 0x51 {
                // Found SIZ marker
                if pos + 41 > codestream.len() {
                    return Err(CodecError::Decode("SIZ marker truncated".into()));
                }

                // Parse SIZ marker fields (big-endian)
                let xsiz = u32::from_be_bytes([
                    codestream[pos + 6],
                    codestream[pos + 7],
                    codestream[pos + 8],
                    codestream[pos + 9],
                ]);
                let ysiz = u32::from_be_bytes([
                    codestream[pos + 10],
                    codestream[pos + 11],
                    codestream[pos + 12],
                    codestream[pos + 13],
                ]);
                // XOsiz/YOsiz at pos+14..pos+21 are not needed for tile count
                let xtsiz = u32::from_be_bytes([
                    codestream[pos + 22],
                    codestream[pos + 23],
                    codestream[pos + 24],
                    codestream[pos + 25],
                ]);
                let ytsiz = u32::from_be_bytes([
                    codestream[pos + 26],
                    codestream[pos + 27],
                    codestream[pos + 28],
                    codestream[pos + 29],
                ]);
                let xtosiz = u32::from_be_bytes([
                    codestream[pos + 30],
                    codestream[pos + 31],
                    codestream[pos + 32],
                    codestream[pos + 33],
                ]);
                let ytosiz = u32::from_be_bytes([
                    codestream[pos + 34],
                    codestream[pos + 35],
                    codestream[pos + 36],
                    codestream[pos + 37],
                ]);

                // Calculate number of tiles per ISO 15444-1 Annex B.5:
                // num_tiles_x = ceil((Xsiz - XTOsiz) / XTsiz)
                // num_tiles_y = ceil((Ysiz - YTOsiz) / YTsiz)
                // A tile size of 0 or a tile-grid origin past the reference grid
                // describes no tiles (Table A.9 requires XTOsiz ≤ XOsiz < Xsiz).
                let tiles = |siz: u32, tosiz: u32, tsiz: u32| {
                    (tsiz > 0)
                        .then(|| siz.checked_sub(tosiz))
                        .flatten()
                        .map(|n| n.div_ceil(tsiz))
                        .filter(|&n| n > 0)
                };
                let (Some(num_tiles_x), Some(num_tiles_y)) =
                    (tiles(xsiz, xtosiz, xtsiz), tiles(ysiz, ytosiz, ytsiz))
                else {
                    return Err(CodecError::Decode(format!(
                        "Invalid JPEG 2000 SIZ: {xtsiz}x{ytsiz} tiles from ({xtosiz}, {ytosiz}) \
                         do not cover a {xsiz}x{ysiz} reference grid"
                    )));
                };

                return Ok((xtsiz, ytsiz, num_tiles_x, num_tiles_y));
            }

            // Skip to next marker
            if codestream[pos] == 0xFF {
                let second = codestream[pos + 1];
                // Delimiter markers (no length field): SOC, SOD, EOC, EPH, 0xFF30–0xFF3F
                if second == 0x4F
                    || second == 0x93
                    || second == 0xD9
                    || second == 0x92
                    || (0x30..=0x3F).contains(&second)
                {
                    pos += 2;
                } else {
                    if pos + 4 > codestream.len() {
                        break;
                    }
                    let marker_len =
                        u16::from_be_bytes([codestream[pos + 2], codestream[pos + 3]]) as usize;
                    pos += 2 + marker_len;
                }
            } else {
                pos += 1;
            }
        }

        Err(CodecError::Decode(
            "SIZ marker not found in codestream".into(),
        ))
    }

    fn decode_tile(
        &self,
        codestream: &[u8],
        tile_index: u32,
        params: &J2KDecodeParams,
    ) -> Result<J2KDecodeResult, CodecError> {
        // Validate codestream magic bytes
        if codestream.len() < 2 {
            return Err(CodecError::Decode(
                "Invalid JPEG 2000 codestream: too short".into(),
            ));
        }
        if codestream[0] != 0xFF || codestream[1] != 0x4F {
            return Err(CodecError::Decode(format!(
                "Invalid JPEG 2000 codestream: missing SOC marker at offset 0 (found 0x{:02X}{:02X}, expected 0xFF4F)",
                codestream[0], codestream[1]
            )));
        }

        // Get tile info to validate tile_index
        let tile_grid = self.get_tile_info(codestream)?;

        // Create input stream over the resident codestream, then run the shared
        // decode core.
        let stream = OjpStream::from_memory_read(codestream)?;
        self.decode_tile_with_stream(&stream, tile_grid, tile_index, params)
    }

    fn decode_tile_source(
        &self,
        source: &OwnedBuffer,
        tile_index: u32,
        params: &J2KDecodeParams,
    ) -> Result<J2KDecodeResult, CodecError> {
        // Parse the tile grid from a bounded header region only — never the whole
        // file. `get_tile_info` needs the SOC + SIZ marker, and SIZ is always the
        // first marker segment immediately after SOC, so a fixed prefix reliably
        // contains it (the prefix comfortably exceeds any real SIZ segment).
        let header_len = HEADER_SCAN_PREFIX.min(source.len());
        let header = source.try_slice(0..header_len)?;
        let tile_grid = self.get_tile_info(header.as_bytes())?;

        // Drive OpenJPEG over the (possibly Remote) buffer: its own seeks/reads
        // fetch only the codestream ranges this tile needs.
        let stream = OjpStream::from_owned_buffer(source.clone())?;
        self.decode_tile_with_stream(&stream, tile_grid, tile_index, params)
    }
}

/// Bytes to materialize when scanning a J2K main header (SOC/SIZ/COD) from a
/// `Remote` source. J2K main headers are well under 64 KiB in practice; this is
/// a prefetch hint, not a correctness bound — an undersized prefix simply
/// triggers a wider fetch when the SIZ scan runs past it.
const HEADER_SCAN_PREFIX: usize = 64 * 1024;

impl OpenJpegCodec {
    /// Shared tile-decode core, driven by an already-constructed [`OjpStream`].
    ///
    /// The stream may be resident-backed ([`OjpStream::from_memory_read`]) or
    /// `OwnedBuffer`-backed ([`OjpStream::from_owned_buffer`], which fetches
    /// ranges on demand). OpenJPEG's own reads flow through the stream callbacks,
    /// so for a `Remote` source only the codestream ranges the decoder touches
    /// are materialized. Full image dimensions come from the parsed header
    /// (`read_header`), avoiding a redundant marker scan.
    fn decode_tile_with_stream(
        &self,
        stream: &OjpStream,
        tile_grid: (u32, u32, u32, u32),
        tile_index: u32,
        params: &J2KDecodeParams,
    ) -> Result<J2KDecodeResult, CodecError> {
        let (_, _, num_tiles_x, num_tiles_y) = tile_grid;
        // u64: a hostile SIZ can declare more than u32::MAX tiles.
        let total_tiles = u64::from(num_tiles_x) * u64::from(num_tiles_y);

        if u64::from(tile_index) >= total_tiles {
            return Err(CodecError::InvalidBlockCoordinates(
                tile_index / num_tiles_x,
                tile_index % num_tiles_x,
                params.resolution_level,
            ));
        }

        // Create decoder
        let codec = OjpCodec::new_decompress()?;
        codec.set_threads(self.num_threads)?;

        // Set up decoder parameters
        let mut dparams: opj_dparameters_t = unsafe { std::mem::zeroed() };
        unsafe {
            sys::opj_set_default_decoder_parameters(&mut dparams);
        }
        dparams.cp_reduce = params.resolution_level;

        codec.setup_decoder(&mut dparams)?;

        // Read header
        let image = codec.read_header(stream)?;

        // Set resolution factor if needed
        if params.resolution_level > 0 {
            codec.set_decoded_resolution_factor(params.resolution_level)?;
        }

        // Decode specific tile. `get_decoded_tile` sets the image area to the
        // tile's reference-grid rectangle, already clipped to the image area, and
        // each component to its samples within it (OpenJPEG `opj_j2k_get_tile`).
        codec.get_decoded_tile(stream, &image, tile_index)?;

        let num_components = image.num_components();
        let components = (0..num_components)
            .map(|i| {
                let info = image.component(i).ok_or_else(|| {
                    CodecError::Decode(format!("Missing info for component {}", i))
                })?;
                let data = image.component_data(i).ok_or_else(|| {
                    CodecError::Decode(format!("Missing data for component {}", i))
                })?;
                Ok((info, data))
            })
            .collect::<Result<Vec<_>, CodecError>>()?;
        let comp0 = &components
            .first()
            .ok_or_else(|| CodecError::Decode("No components in decoded image".into()))?
            .0;
        let precision = comp0.precision;
        let is_signed = comp0.is_signed;
        let bytes_per_sample = bytes_per_sample_for_precision(precision)?;

        let (x0, y0) = image.origin();
        let grid = OutputGrid::new(
            (x0, y0),
            (x0 + image.width(), y0 + image.height()),
            components.iter().map(|(c, _)| (c.dx, c.dy)),
            params.resolution_level,
        );

        // Convert to band-sequential bytes on the output grid.
        let mut output = Vec::with_capacity(
            grid.width as usize * grid.height as usize * components.len() * bytes_per_sample,
        );
        for (info, data) in &components {
            grid.resample(info, data, |value| {
                serialize_sample(value, bytes_per_sample, &mut output)
            })?;
        }

        Ok(J2KDecodeResult {
            data: output,
            width: grid.width,
            height: grid.height,
            num_components,
            bits_per_component: precision,
            is_signed,
        })
    }
}

// Safety: OpenJpegCodec is thread-safe (stateless)
unsafe impl Send for OpenJpegCodec {}
unsafe impl Sync for OpenJpegCodec {}

// =============================================================================
// OpenJPEG Encode State
// =============================================================================

/// State for incremental JPEG 2000 encoding using OpenJPEG.
///
/// This struct maintains the internal state needed for tile-by-tile encoding.
/// It is created by `OpenJpegCodec::start_encode()` and implements `J2KEncodeState`.
pub struct OpenJpegEncodeState {
    codec: OjpCodec,
    image: OjpImage,
    stream: OjpStream,
    /// Encode parameters captured at `start_encode`. Retained for the encode
    /// state's lifetime; not read back after configuration.
    #[allow(dead_code)]
    params: J2KEncodeParams,
    tiles_written: u32,
    total_tiles: u32,
    started: bool,
}

impl OpenJpegEncodeState {
    fn new(params: &J2KEncodeParams, num_threads: usize) -> Result<Self, CodecError> {
        // Create codec
        let codec = OjpCodec::new_compress()?;
        codec.set_threads(num_threads)?;

        // Create image for tile-based encoding
        let image = OjpImage::new_tile(
            params.width,
            params.height,
            params.num_components,
            params.bits_per_component,
            params.is_signed,
        )?;

        // Set up encoder parameters
        let mut cparams: opj_cparameters_t = unsafe { std::mem::zeroed() };
        unsafe {
            sys::opj_set_default_encoder_parameters(&mut cparams);
        }

        // Configure tile size
        cparams.tile_size_on = OPJ_TRUE;
        cparams.cp_tx0 = 0;
        cparams.cp_ty0 = 0;
        cparams.cp_tdx = params.tile_width as c_int;
        cparams.cp_tdy = params.tile_height as c_int;

        // Configure compression
        cparams.numresolution = params.num_decomposition_levels as c_int + 1;
        cparams.tcp_numlayers = params.num_quality_layers as c_int;

        // For small tiles, we need to reduce the code-block size and precinct size
        // OpenJPEG default code-block is 64x64, precinct is 2^15 x 2^15
        // Both must fit within tiles
        let min_tile_dim = params.tile_width.min(params.tile_height);

        // Code-block size must be a power of 2 and <= tile size
        // Use the largest power of 2 that fits, minimum 4
        let cblock_size = if min_tile_dim >= 64 {
            64
        } else if min_tile_dim >= 32 {
            32
        } else if min_tile_dim >= 16 {
            16
        } else if min_tile_dim >= 8 {
            8
        } else {
            4
        };
        cparams.cblockw_init = cblock_size;
        cparams.cblockh_init = cblock_size;

        // Set precinct sizes for each resolution level
        // Precinct size must be >= code-block size and fit within tile
        // For small tiles, use the tile size as precinct size
        let precinct_size = if min_tile_dim >= 256 {
            256
        } else if min_tile_dim >= 128 {
            128
        } else if min_tile_dim >= 64 {
            64
        } else if min_tile_dim >= 32 {
            32
        } else if min_tile_dim >= 16 {
            16
        } else if min_tile_dim >= 8 {
            8
        } else {
            4
        };

        // Set precinct sizes for all resolution levels
        cparams.res_spec = cparams.numresolution;
        for i in 0..cparams.numresolution as usize {
            cparams.prcw_init[i] = precinct_size;
            cparams.prch_init[i] = precinct_size;
        }

        if params.lossless {
            cparams.irreversible = 0; // Reversible (lossless)
            cparams.tcp_rates[0] = 0.0; // Lossless
        } else if let Some(ratio) = params.compression_ratio {
            cparams.irreversible = 1; // Irreversible (lossy)
            cparams.tcp_rates[0] = ratio as f32;
            cparams.cp_disto_alloc = 1;
        }

        codec.setup_encoder(&mut cparams, &image)?;

        // Enable TLM (Tile-part Length Marker) segments for optimized random access.
        // TLM writing segfaults before OpenJPEG 2.5.3 (#1538), which is why
        // osml-openjpeg-sys requires 2.5.3 or newer.
        codec.set_extra_options(&["TLM=YES"])?;

        // Create output stream
        let stream = OjpStream::new_memory_write()?;

        // Calculate total tiles
        let tiles_x = params.width.div_ceil(params.tile_width);
        let tiles_y = params.height.div_ceil(params.tile_height);
        let total_tiles = tiles_x * tiles_y;

        Ok(Self {
            codec,
            image,
            stream,
            params: params.clone(),
            tiles_written: 0,
            total_tiles,
            started: false,
        })
    }
}

impl J2KEncodeState for OpenJpegEncodeState {
    fn encode_tile(&mut self, tile_index: u32, data: &[u8]) -> Result<(), CodecError> {
        if tile_index >= self.total_tiles {
            return Err(CodecError::Encode(format!(
                "Tile index {} out of range (total: {})",
                tile_index, self.total_tiles
            )));
        }

        // Start compression on first tile
        if !self.started {
            self.codec.start_compress(&self.image, &self.stream)?;
            self.started = true;
        }

        // Write tile data
        self.codec.write_tile(tile_index, data, &self.stream)?;
        self.tiles_written += 1;

        Ok(())
    }

    fn finalize(self: Box<Self>) -> Result<Vec<u8>, CodecError> {
        if self.tiles_written != self.total_tiles {
            return Err(CodecError::Encode(format!(
                "Incomplete encoding: {} of {} tiles written",
                self.tiles_written, self.total_tiles
            )));
        }

        // End compression
        self.codec.end_compress(&self.stream)?;

        // Extract the encoded data
        self.stream.finalize_write()
    }
}

// Safety: OpenJpegEncodeState can be sent between threads
unsafe impl Send for OpenJpegEncodeState {}

// =============================================================================
// Codec Selection
// =============================================================================

/// Get the J2K codec: OpenJPEG.
///
/// The backend is not configurable from the environment; the crate reads no
/// environment variables. A future GPU backend would be chosen per handle.
///
/// This is an internal function - users of `JBPDatasetReader`/`JBPDatasetWriter`
/// do not need to interact with codecs directly.
pub fn get_j2k_codec() -> Arc<dyn J2KCodec> {
    Arc::new(OpenJpegCodec::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Capability Tests
    // =========================================================================

    #[test]
    fn test_codec_capabilities() {
        let codec = OpenJpegCodec::new();
        let caps = codec.capabilities();
        assert_eq!(caps.max_bit_depth, 38);
        assert!(!caps.htj2k_decode);
        assert!(!caps.htj2k_encode);
        assert_eq!(caps.name, "OpenJPEG");
    }

    // =========================================================================
    // Error Handling Tests
    // =========================================================================

    #[test]
    fn test_htj2k_not_supported() {
        let codec = OpenJpegCodec::new();
        let params = J2KEncodeParams {
            width: 64,
            height: 64,
            htj2k: true,
            ..Default::default()
        };

        let result = codec.start_encode(&params);
        assert!(matches!(result, Err(CodecError::Unsupported(_))));
    }

    #[test]
    fn test_get_resolution_levels_invalid() {
        let codec = OpenJpegCodec::new();

        // Empty codestream
        let result = codec.get_resolution_levels(&[]);
        assert!(result.is_err());

        // Invalid magic
        let result = codec.get_resolution_levels(&[0x00, 0x00]);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_resolution_levels_from_encoded_codestream() {
        // Encode a codestream with a known number of decomposition levels and verify
        // that get_resolution_levels reads the actual count from the COD marker.
        let codec = OpenJpegCodec::new();

        for decomp_levels in 1u8..=5 {
            let params = J2KEncodeParams {
                width: 64,
                height: 64,
                num_components: 1,
                bits_per_component: 8,
                tile_width: 64,
                tile_height: 64,
                lossless: true,
                num_decomposition_levels: decomp_levels,
                ..Default::default()
            };

            let mut state = codec.start_encode(&params).unwrap();
            let data = vec![128u8; 64 * 64];
            state.encode_tile(0, &data).unwrap();
            let codestream = Box::new(state).finalize().unwrap();

            let levels = codec.get_resolution_levels(&codestream).unwrap();
            assert_eq!(
                levels,
                decomp_levels as u32 + 1,
                "For {} decomposition levels, expected {} resolution levels but got {}",
                decomp_levels,
                decomp_levels as u32 + 1,
                levels
            );
        }
    }

    #[test]
    fn test_get_resolution_levels_no_cod_marker() {
        // SOC marker followed by SOD (no COD marker) — should fail
        let codestream = [0xFF, 0x4F, 0xFF, 0x93];
        let codec = OpenJpegCodec::new();
        let result = codec.get_resolution_levels(&codestream);
        assert!(result.is_err());
        if let Err(CodecError::Decode(msg)) = result {
            assert!(msg.contains("COD marker not found"));
        } else {
            panic!("Expected Decode error about missing COD marker");
        }
    }

    #[test]
    fn test_get_resolution_levels_truncated_cod() {
        // SOC + COD marker but truncated before SPcod
        let codestream = [
            0xFF, 0x4F, // SOC
            0xFF, 0x52, // COD marker
            0x00, 0x04, // Lcod = 4 (too short for SPcod)
            0x00, 0x00, // partial Scod + SGcod
        ];
        let codec = OpenJpegCodec::new();
        let result = codec.get_resolution_levels(&codestream);
        assert!(result.is_err());
    }

    // =========================================================================
    // Codec Selection Tests
    // =========================================================================

    #[test]
    fn test_get_j2k_codec_default() {
        let codec = get_j2k_codec();
        let caps = codec.capabilities();
        assert_eq!(caps.name, "OpenJPEG");
    }

    // =========================================================================
    // Encode State Tests
    // =========================================================================

    #[test]
    fn test_encode_tile_out_of_range() {
        let codec = OpenJpegCodec::new();
        let params = J2KEncodeParams {
            width: 64,
            height: 64,
            num_components: 1,
            bits_per_component: 8,
            tile_width: 64,
            tile_height: 64,
            lossless: true,
            ..Default::default()
        };

        let mut state = codec.start_encode(&params).unwrap();

        // Tile index 1 is out of range for a single-tile image
        let data = vec![0u8; 64 * 64];
        let result = state.encode_tile(1, &data);
        assert!(matches!(result, Err(CodecError::Encode(_))));
    }

    #[test]
    fn test_finalize_incomplete() {
        let codec = OpenJpegCodec::new();
        let params = J2KEncodeParams {
            width: 128,
            height: 128,
            num_components: 1,
            bits_per_component: 8,
            tile_width: 64,
            tile_height: 64,
            lossless: true,
            ..Default::default()
        };

        let state = codec.start_encode(&params).unwrap();

        // Finalize without encoding any tiles should fail
        let result = Box::new(state).finalize();
        assert!(matches!(result, Err(CodecError::Encode(_))));
        if let Err(CodecError::Encode(msg)) = result {
            assert!(msg.contains("Incomplete"));
        }
    }

    #[test]
    fn test_encode_with_tlm_markers() {
        let codec = OpenJpegCodec::new();
        let params = J2KEncodeParams {
            width: 64,
            height: 64,
            num_components: 1,
            bits_per_component: 8,
            tile_width: 64,
            tile_height: 64,
            lossless: true,
            ..Default::default()
        };

        let mut state = codec.start_encode(&params).unwrap();

        // Encode a single tile with test data
        let data = vec![128u8; 64 * 64];
        state.encode_tile(0, &data).unwrap();

        // Finalize and get the codestream
        let codestream = Box::new(state).finalize().unwrap();

        // Verify the codestream starts with SOC marker (0xFF4F)
        assert!(codestream.len() >= 2);
        assert_eq!(codestream[0], 0xFF);
        assert_eq!(codestream[1], 0x4F);

        // Search for TLM marker (0xFF55) in the codestream
        // TLM markers should appear in the main header (before SOT marker 0xFF90)
        let mut found_tlm = false;
        let mut i = 2;
        while i + 1 < codestream.len() {
            if codestream[i] == 0xFF {
                let marker = codestream[i + 1];
                if marker == 0x55 {
                    // Found TLM marker
                    found_tlm = true;
                    break;
                }
                if marker == 0x90 {
                    // Reached SOT marker, stop searching
                    break;
                }
                // Skip marker segment (marker + length + data)
                if i + 3 < codestream.len() && marker != 0x4F && marker != 0xD9 {
                    let len = u16::from_be_bytes([codestream[i + 2], codestream[i + 3]]) as usize;
                    i += 2 + len;
                } else {
                    i += 2;
                }
            } else {
                i += 1;
            }
        }

        assert!(
            found_tlm,
            "TLM marker (0xFF55) not found in codestream header"
        );
    }

    #[test]
    fn test_roundtrip_with_tlm() {
        // Test that encoding with TLM produces a decodable codestream
        let codec = OpenJpegCodec::new();
        let width = 64u32;
        let height = 64u32;

        // Create test image data (gradient pattern)
        let mut data = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                data.push(((x + y) % 256) as u8);
            }
        }

        // Encode
        let params = J2KEncodeParams {
            width,
            height,
            num_components: 1,
            bits_per_component: 8,
            tile_width: width,
            tile_height: height,
            lossless: true,
            ..Default::default()
        };

        let mut state = codec.start_encode(&params).unwrap();
        state.encode_tile(0, &data).unwrap();
        let codestream = Box::new(state).finalize().unwrap();

        // Decode
        let decode_params = J2KDecodeParams::default();
        let result = codec.decode_tile(&codestream, 0, &decode_params).unwrap();

        // Verify dimensions
        assert_eq!(result.width, width);
        assert_eq!(result.height, height);
        assert_eq!(result.num_components, 1);
        assert_eq!(result.bits_per_component, 8);

        // Verify data matches (lossless)
        assert_eq!(result.data.len(), data.len());
        assert_eq!(result.data, data);
    }

    /// Build a minimal codestream with only SOC + SIZ (enough for get_tile_info).
    fn build_siz_codestream(
        xsiz: u32,
        ysiz: u32,
        xosiz: u32,
        yosiz: u32,
        xtsiz: u32,
        ytsiz: u32,
        xtosiz: u32,
        ytosiz: u32,
    ) -> Vec<u8> {
        let mut cs = Vec::new();
        cs.extend_from_slice(&[0xFF, 0x4F]); // SOC
        cs.extend_from_slice(&[0xFF, 0x51]); // SIZ marker
                                             // Lsiz = 41 (minimum: covers through Csiz + one component)
        cs.extend_from_slice(&41u16.to_be_bytes());
        cs.extend_from_slice(&0u16.to_be_bytes()); // Rsiz
        cs.extend_from_slice(&xsiz.to_be_bytes());
        cs.extend_from_slice(&ysiz.to_be_bytes());
        cs.extend_from_slice(&xosiz.to_be_bytes());
        cs.extend_from_slice(&yosiz.to_be_bytes());
        cs.extend_from_slice(&xtsiz.to_be_bytes());
        cs.extend_from_slice(&ytsiz.to_be_bytes());
        cs.extend_from_slice(&xtosiz.to_be_bytes());
        cs.extend_from_slice(&ytosiz.to_be_bytes());
        cs.extend_from_slice(&1u16.to_be_bytes()); // Csiz = 1 component
        cs.push(0x07); // Ssiz: unsigned 8-bit
        cs
    }

    #[test]
    fn test_get_tile_info_xtosiz_less_than_xosiz() {
        // Reproduces the case from p1_01.j2k: XTOsiz=1 < XOsiz=5
        let cs = build_siz_codestream(127, 227, 5, 128, 127, 126, 1, 101);
        let codec = OpenJpegCodec::new();
        let (tw, th, ntx, nty) = codec.get_tile_info(&cs).unwrap();
        assert_eq!(tw, 127);
        assert_eq!(th, 126);
        // ceil((127 - 1) / 127) = ceil(126/127) = 1
        assert_eq!(ntx, 1);
        // ceil((227 - 101) / 126) = ceil(126/126) = 1
        assert_eq!(nty, 1);
    }

    #[test]
    fn test_get_tile_info_multiple_tiles_with_offset() {
        // Reproduces the case from p1_05.j2k: XTOsiz=8 < XOsiz=17
        let cs = build_siz_codestream(529, 524, 17, 12, 37, 37, 8, 2);
        let codec = OpenJpegCodec::new();
        let (tw, th, ntx, nty) = codec.get_tile_info(&cs).unwrap();
        assert_eq!(tw, 37);
        assert_eq!(th, 37);
        // ceil((529 - 8) / 37) = ceil(521/37) = 15
        assert_eq!(ntx, 15);
        // ceil((524 - 2) / 37) = ceil(522/37) = 15 (14*37=518, remainder 4)
        assert_eq!(nty, 15);
    }

    #[test]
    fn test_get_tile_info_zero_offsets() {
        // Common case: both offsets are zero
        let cs = build_siz_codestream(256, 256, 0, 0, 128, 128, 0, 0);
        let codec = OpenJpegCodec::new();
        let (tw, th, ntx, nty) = codec.get_tile_info(&cs).unwrap();
        assert_eq!(tw, 128);
        assert_eq!(th, 128);
        assert_eq!(ntx, 2);
        assert_eq!(nty, 2);
    }

    #[test]
    fn test_get_tile_info_rejects_siz_with_no_tiles() {
        // Found by fuzzing: Xsiz − XTOsiz underflowed; a zero tile size divided by 0.
        let codec = OpenJpegCodec::new();
        for cs in [
            build_siz_codestream(32, 32, 0, 0, 32, 32, 0x10000, 0), // XTOsiz > Xsiz
            build_siz_codestream(32, 32, 0, 0, 32, 32, 0, 33),      // YTOsiz > Ysiz
            build_siz_codestream(32, 32, 0, 0, 0, 32, 0, 0),        // XTsiz = 0
            build_siz_codestream(32, 32, 0, 0, 32, 0, 0, 0),        // YTsiz = 0
            build_siz_codestream(32, 32, 0, 0, 32, 32, 32, 0),      // empty grid
        ] {
            let err = codec.get_tile_info(&cs).unwrap_err();
            assert!(err.to_string().contains("reference grid"), "{err}");
        }
    }

    // =========================================================================
    // serialize_sample / bytes_per_sample_for_precision Tests
    // =========================================================================

    #[test]
    fn test_bytes_per_sample_for_precision_buckets() {
        for prec in 1..=8 {
            assert_eq!(bytes_per_sample_for_precision(prec).unwrap(), 1);
        }
        for prec in 9..=16 {
            assert_eq!(bytes_per_sample_for_precision(prec).unwrap(), 2);
        }
        for prec in 17..=32 {
            assert_eq!(bytes_per_sample_for_precision(prec).unwrap(), 4);
        }
        for prec in 33..=64 {
            assert_eq!(bytes_per_sample_for_precision(prec).unwrap(), 8);
        }
    }

    #[test]
    fn test_bytes_per_sample_for_precision_invalid() {
        assert!(bytes_per_sample_for_precision(0).is_err());
        assert!(bytes_per_sample_for_precision(65).is_err());
    }

    #[test]
    fn test_serialize_sample_1_byte() {
        let mut buf = Vec::new();
        serialize_sample(42, 1, &mut buf).unwrap();
        assert_eq!(buf, vec![42u8]);
    }

    #[test]
    fn test_serialize_sample_2_bytes() {
        let mut buf = Vec::new();
        serialize_sample(1000, 2, &mut buf).unwrap();
        assert_eq!(buf, (1000u16).to_ne_bytes().to_vec());
    }

    #[test]
    fn test_serialize_sample_4_bytes() {
        let mut buf = Vec::new();
        serialize_sample(0x000F_FFFF, 4, &mut buf).unwrap();
        assert_eq!(buf, (0x000F_FFFFu32).to_ne_bytes().to_vec());
    }

    #[test]
    fn test_serialize_sample_8_bytes() {
        let mut buf = Vec::new();
        serialize_sample(i32::MAX, 8, &mut buf).unwrap();
        assert_eq!(buf, (i32::MAX as i64 as u64).to_ne_bytes().to_vec());
    }

    #[test]
    fn test_serialize_sample_invalid_width() {
        let mut buf = Vec::new();
        assert!(serialize_sample(0, 3, &mut buf).is_err());
        assert!(serialize_sample(0, 5, &mut buf).is_err());
    }

    #[test]
    fn test_serialize_sample_20bit_emits_4_bytes() {
        let bps = bytes_per_sample_for_precision(20).unwrap();
        assert_eq!(bps, 4);
        let mut buf = Vec::new();
        serialize_sample(0x000A_BCDE, bps, &mut buf).unwrap();
        assert_eq!(buf.len(), 4);
        assert_eq!(buf, (0x000A_BCDEu32).to_ne_bytes().to_vec());
    }

    // =========================================================================
    // Non-zero image / tile origins and sub-sampled components
    // =========================================================================

    use crate::j2k::ffi::encode_with_geometry;
    use crate::j2k::markers::{
        build_minimal_codestream_from_parts, parse_main_header, scan_sot_markers, SizGeometry,
    };

    /// Test pattern at absolute component coordinates `(i, j)`.
    fn pattern(c: usize, i: u32, j: u32) -> u8 {
        ((i * 7 + j * 13 + c as u32 * 61) % 251) as u8
    }

    /// Decode tile `index` from the full codestream.
    fn decode_full(cs: &[u8], index: u32, level: u32) -> J2KDecodeResult {
        let params = J2KDecodeParams {
            resolution_level: level,
        };
        OpenJpegCodec::new()
            .decode_tile(cs, index, &params)
            .unwrap()
    }

    /// Decode tile `index` the way the NITF reader does: a single-tile
    /// codestream built from the decode header and the tile's parts.
    fn decode_minimal(cs: &[u8], index: u32, level: u32) -> J2KDecodeResult {
        let header = parse_main_header(cs).unwrap();
        let table = scan_sot_markers(cs, header.first_sot_offset).unwrap();
        let parts: Vec<&[u8]> = table
            .iter()
            .filter(|e| u32::from(e.tile_index) == index)
            .map(|e| &cs[e.offset as usize..(e.offset + e.length) as usize])
            .collect();
        assert!(!parts.is_empty(), "no tile-parts for tile {index}");
        let minimal = build_minimal_codestream_from_parts(&header.decode_header, &parts);
        let params = J2KDecodeParams {
            resolution_level: level,
        };
        OpenJpegCodec::new()
            .decode_tile(&minimal, 0, &params)
            .unwrap()
    }

    /// Expected full-resolution pixels of tile `index`: on the finest component
    /// grid, each component sampled at or before the output position and clamped
    /// to the tile's own component samples.
    fn expected_tile(geometry: &SizGeometry, index: u32) -> (u32, u32, Vec<u8>) {
        let (x0, y0, x1, y1) = geometry.tile_rect(index).unwrap();
        let (gx, gy) = geometry.output_sampling();
        let (ox0, oy0) = (x0.div_ceil(gx), y0.div_ceil(gy));
        let (w, h) = (x1.div_ceil(gx) - ox0, y1.div_ceil(gy) - oy0);
        let mut out = Vec::new();
        for (c, &(dx, dy)) in geometry.subsampling.iter().enumerate() {
            for v in oy0..oy0 + h {
                let j = (v * gy / dy).clamp(y0.div_ceil(dy), y1.div_ceil(dy) - 1);
                for u in ox0..ox0 + w {
                    let i = (u * gx / dx).clamp(x0.div_ceil(dx), x1.div_ceil(dx) - 1);
                    out.push(pattern(c, i, j));
                }
            }
        }
        (w, h, out)
    }

    /// Encode with the given geometry, then check every tile through both decode
    /// paths: exact pixels at full resolution, and the two paths agreeing at a
    /// reduced resolution.
    fn check_every_tile(
        origin: (u32, u32),
        end: (u32, u32),
        tile_origin: (u32, u32),
        tile_size: (u32, u32),
        subsampling: &[(u32, u32)],
    ) -> SizGeometry {
        let cs = encode_with_geometry(origin, end, tile_origin, tile_size, subsampling, 2, pattern);
        let geometry = SizGeometry::parse(&cs).unwrap();
        assert_eq!(
            (
                geometry.xosiz,
                geometry.yosiz,
                geometry.xtosiz,
                geometry.ytosiz
            ),
            (origin.0, origin.1, tile_origin.0, tile_origin.1)
        );
        let (tiles_x, tiles_y) = geometry.num_tiles().unwrap();
        for index in 0..tiles_x * tiles_y {
            let (w, h, expected) = expected_tile(&geometry, index);
            for decoded in [decode_full(&cs, index, 0), decode_minimal(&cs, index, 0)] {
                assert_eq!((decoded.width, decoded.height), (w, h), "tile {index} size");
                assert_eq!(decoded.num_components as usize, subsampling.len());
                assert!(decoded.data == expected, "tile {index} pixels");
            }
            let full = decode_full(&cs, index, 1);
            let minimal = decode_minimal(&cs, index, 1);
            // Level 1 halves absolute coordinates, rounding up.
            let (x0, y0, x1, y1) = geometry.tile_rect(index).unwrap();
            let (gx, gy) = geometry.output_sampling();
            let half =
                |a: u32, b: u32, g: u32| b.div_ceil(g).div_ceil(2) - a.div_ceil(g).div_ceil(2);
            assert_eq!(
                (full.width, full.height),
                (half(x0, x1, gx), half(y0, y1, gy))
            );
            assert_eq!(
                (full.width, full.height, &full.data),
                (minimal.width, minimal.height, &minimal.data),
                "tile {index} at level 1"
            );
        }
        geometry
    }

    #[test]
    fn test_decode_tiles_with_image_origin_at_tile_origin() {
        // Non-zero XOsiz/YOsiz with the tile grid starting there: tiles are blocks.
        let geometry = check_every_tile((5, 3), (45, 40), (5, 3), (16, 16), &[(1, 1); 3]);
        assert_eq!(geometry.num_tiles(), Some((3, 3)));
        assert!(geometry.tiles_form_block_grid());
        assert_eq!(geometry.output_size(), (40, 37));
    }

    #[test]
    fn test_decode_tiles_with_tile_origin_before_image_origin() {
        // XTOsiz < XOsiz, odd tile sizes: the first row and column of tiles are
        // clipped, and every tile still decodes to its own rectangle.
        let geometry = check_every_tile((17, 12), (60, 50), (8, 2), (13, 11), &[(1, 1)]);
        assert_eq!(geometry.tile_rect(0), Some((17, 12, 21, 13)));
        assert!(!geometry.tiles_form_block_grid());
    }

    #[test]
    fn test_decode_tiles_with_subsampled_components_and_origin() {
        // Every component sub-sampled: the output grid is the 2x2 component grid.
        let geometry = check_every_tile((6, 4), (50, 41), (6, 4), (16, 16), &[(2, 2)]);
        assert_eq!(geometry.output_sampling(), (2, 2));
        assert_eq!(geometry.output_size(), (22, 19));
        assert_eq!(geometry.output_tile_size(), (8, 8));
        assert!(geometry.tiles_form_block_grid());

        // Mixed sampling: coarser components are replicated onto the 1x1 grid.
        check_every_tile((4, 0), (28, 20), (4, 0), (8, 8), &[(4, 1), (1, 1), (2, 2)]);

        // One tile with a tile origin before the image origin and an odd tile
        // size, with a single XRsiz=2 component.
        let geometry = check_every_tile((5, 28), (27, 47), (1, 1), (27, 47), &[(2, 1)]);
        assert_eq!(geometry.output_size(), (11, 19));
        assert!(geometry.tiles_form_block_grid());
    }
}
