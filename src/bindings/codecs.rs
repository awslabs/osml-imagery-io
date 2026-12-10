//! Python bindings for standalone codec decode functions.
//!
//! Each function builds a [`CodecConfig`] from its keyword parameters and decodes
//! through [`codec::decode_tile`](crate::codec::decode_tile) — the one decode entry
//! point — returning a NumPy array that views the decoded tensor without a copy.
//! They have no file or format context: they accept compressed bytes and decoder
//! parameters, as `zarr_codecs.py` supplies them.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use std::str::FromStr;

use crate::codec::{decode_chunk, CodecConfig, JbpRawParams, Params};
use crate::error::CodecError;
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};
use crate::tensor::DlTensor;
use crate::types::PixelType;

use super::tensor::tensor_to_numpy;

/// Decodes `data` with `params` without holding the GIL.
fn decode(py: Python<'_>, params: Params, data: &[u8]) -> Result<DlTensor, CodecError> {
    let config = CodecConfig::new(params);
    py.detach(|| decode_chunk(&config, data))
}

/// Every decode failure of the non-J2K functions is a `ValueError`, as it has always been.
fn value_error(e: CodecError) -> PyErr {
    PyValueError::new_err(e.to_string())
}

/// Decode a JPEG 2000 codestream into a NumPy array.
///
/// If ``main_header`` is provided, reconstructs a single-tile codestream:
/// ``[main_header] + [codestream] + [EOC marker 0xFF 0xD9]``.
/// Otherwise decodes ``codestream`` directly as a complete J2K codestream.
///
/// Returns an ndarray with shape ``(bands, height, width)`` and appropriate dtype.
///
/// :param codestream: Compressed JPEG 2000 tile-part or complete codestream bytes.
/// :param main_header: Optional J2K main header bytes for single-tile reconstruction.
/// :param resolution_level: Target resolution level (0 = full resolution, default 0).
/// :returns: NumPy ndarray with shape (bands, height, width).
/// :raises ValueError: If the codestream is invalid or decoding fails.
#[cfg(feature = "openjpeg")]
#[pyfunction]
#[pyo3(signature = (codestream, main_header=None, resolution_level=0))]
pub fn decode_jpeg2000(
    py: Python<'_>,
    codestream: &[u8],
    main_header: Option<&[u8]>,
    resolution_level: u32,
) -> PyResult<Py<PyAny>> {
    let params = Params::J2k(crate::codec::J2kParams {
        main_header: main_header.map(<[u8]>::to_vec),
        resolution_level,
        pixel_type: None,
    });
    let tensor = decode(py, params, codestream)?;
    tensor_to_numpy(py, tensor)
}

/// Parse an `imode` string parameter to `InterleaveMode`.
///
/// The string should be a single character: "B", "P", "R", or "S".
/// This helper is reused by both `decode_jpeg` and `decode_jbp_block`.
fn parse_imode(imode: &str) -> PyResult<InterleaveMode> {
    let c = imode.chars().next().ok_or_else(|| {
        PyValueError::new_err("Invalid interleave mode: empty string. Expected: B, P, R, or S")
    })?;
    InterleaveMode::from_char(c).map_err(|_| {
        PyValueError::new_err(format!(
            "Invalid interleave mode '{}'. Expected: B, P, R, or S",
            imode
        ))
    })
}

/// Decode a JPEG stream into a NumPy array.
///
/// Returns an ndarray with shape ``(num_bands, block_height, block_width)``
/// in band-sequential (BSQ) format.
///
/// :param data: Compressed JPEG bytes.
/// :param bits_per_pixel: Bits per pixel (8 or 12).
/// :param num_bands: Number of image bands.
/// :param block_width: Block width in pixels.
/// :param block_height: Block height in pixels.
/// :param imode: Interleave mode string ("B", "P", "R", or "S").
/// :param color_space: Color space string ("MONO", "RGB", or "YCbCr601").
/// :returns: NumPy ndarray with shape (num_bands, block_height, block_width).
/// :raises ValueError: If parameters are invalid or decoding fails.
#[cfg(feature = "libjpeg-turbo")]
#[pyfunction]
pub fn decode_jpeg(
    py: Python<'_>,
    data: &[u8],
    bits_per_pixel: u8,
    num_bands: u32,
    block_width: u32,
    block_height: u32,
    imode: &str,
    color_space: &str,
) -> PyResult<Py<PyAny>> {
    let params = Params::Jpeg(crate::codec::JpegParams {
        bits_per_pixel,
        num_bands,
        block_width,
        block_height,
        imode: parse_imode(imode)?,
        color_space: crate::codec::JpegColor::from_str(color_space).map_err(value_error)?,
    });
    let tensor = decode(py, params, data).map_err(value_error)?;
    tensor_to_numpy(py, tensor)
}

/// Parse a `pvtype` string parameter to `PixelValueType`.
///
/// Valid values for the codec binding: "INT", "SI", "R", "C".
/// Bi-level ("B") is not supported in this context.
fn parse_pvtype(pvtype: &str) -> PyResult<PixelValueType> {
    let invalid = || {
        PyValueError::new_err(format!(
            "Invalid pixel value type '{}'. Expected: INT, SI, R, or C",
            pvtype
        ))
    };
    let pv = PixelValueType::from_str(pvtype).map_err(|_| invalid())?;
    if pv == PixelValueType::BiLevel {
        return Err(invalid());
    }
    Ok(pv)
}

/// Validate that the nbpp/pvtype combination is supported.
///
/// Returns the `PixelType` on success, or raises `ValueError` for unsupported combos.
fn validate_nbpp_pvtype(nbpp: u8, pvtype: &str, pv: &PixelValueType) -> PyResult<PixelType> {
    let valid = match pv {
        PixelValueType::UnsignedInt => matches!(nbpp, 8 | 16 | 32),
        PixelValueType::SignedInt => matches!(nbpp, 8 | 16 | 32),
        PixelValueType::Real => matches!(nbpp, 32 | 64),
        PixelValueType::Complex => nbpp == 64,
        PixelValueType::BiLevel => false,
    };
    if !valid {
        return Err(PyValueError::new_err(format!(
            "Unsupported nbpp={} for pvtype='{}'",
            nbpp, pvtype
        )));
    }
    Ok(pv.to_pixel_type(nbpp))
}

/// Decode an uncompressed JBP/NITF/NSIF image block into a NumPy array.
///
/// Performs interleave conversion (imode → BSQ) and big-endian to
/// native-endian byte swap. ``pvtype="C"`` (``nbpp=64``) decodes to
/// ``complex64``, each pixel a big-endian real-then-imaginary ``f32`` pair
/// (MIL-STD-2500C Table A-3, PVTYPE).
///
/// Returns an ndarray with shape ``(num_bands, block_height, block_width)``
/// and the appropriate dtype for the given ``nbpp`` and ``pvtype``.
///
/// :param data: Raw pixel bytes from a JBP/NITF image block.
/// :param num_bands: Number of image bands.
/// :param block_height: Block height in pixels.
/// :param block_width: Block width in pixels.
/// :param nbpp: Number of bits per pixel per band (8, 16, 32, or 64).
/// :param imode: NITF interleave mode string ("B", "P", "R", or "S").
/// :param pvtype: NITF pixel value type string ("INT", "SI", "R", or "C").
/// :returns: NumPy ndarray with shape (num_bands, block_height, block_width).
/// :raises ValueError: If parameters are invalid or data length mismatches.
#[pyfunction]
pub fn decode_jbp_block(
    py: Python<'_>,
    data: &[u8],
    num_bands: u32,
    block_height: u32,
    block_width: u32,
    nbpp: u8,
    imode: &str,
    pvtype: &str,
) -> PyResult<Py<PyAny>> {
    let imode = parse_imode(imode)?;
    let pv = parse_pvtype(pvtype)?;
    validate_nbpp_pvtype(nbpp, pvtype, &pv)?;
    let params = Params::JbpRaw(JbpRawParams {
        nbpp,
        abpp: nbpp,
        pvtype: pv,
        imode,
        nbands: num_bands,
        pjust: PixelJustification::Right,
        block_width,
        block_height,
        band_separated: false,
    });
    let tensor = decode(py, params, data).map_err(value_error)?;
    tensor_to_numpy(py, tensor)
}

/// Decode a TIFF-compressed tile into a NumPy array.
///
/// Constructs a synthetic single-tile TIFF in memory from the codec
/// configuration parameters and compressed tile bytes, then decodes it
/// using libtiff's `TIFFReadEncodedTile`.
///
/// Returns an ndarray with shape ``(bands, tile_height, tile_width)`` in
/// band-sequential (BSQ) format.
///
/// :param data: Compressed tile bytes.
/// :param compression: TIFF compression type (e.g. 5=LZW, 7=JPEG, 8=Deflate).
/// :param bits_per_sample: Bits per sample (8, 16, 32, or 64).
/// :param samples_per_pixel: Number of bands.
/// :param photometric: Photometric interpretation (1=MinIsBlack, 2=RGB, 6=YCbCr).
/// :param planar_config: Planar configuration (1=chunky, 2=separate).
/// :param predictor: Predictor type (1=none, 2=horizontal, 3=floating-point).
/// :param tile_width: Tile width in pixels.
/// :param tile_height: Tile height in pixels.
/// :param sample_format: Sample format (1=uint, 2=int, 3=float).
/// :param jpeg_tables: Optional JPEG quantization/Huffman tables for JPEG tiles.
/// :returns: NumPy ndarray with shape (bands, tile_height, tile_width).
/// :raises ValueError: If parameters are invalid or decoding fails.
#[cfg(feature = "libtiff")]
#[pyfunction]
#[pyo3(signature = (data, compression, bits_per_sample, samples_per_pixel,
                    photometric, planar_config, predictor, tile_width,
                    tile_height, sample_format, jpeg_tables=None))]
// Python-facing decode entry point; the argument list mirrors the TIFF tile
// parameters the caller must supply. Keep the flat signature for the binding.
#[allow(clippy::too_many_arguments)]
pub fn decode_tiff_tile(
    py: Python<'_>,
    data: &[u8],
    compression: u16,
    bits_per_sample: u16,
    samples_per_pixel: u16,
    photometric: u16,
    planar_config: u16,
    predictor: u16,
    tile_width: u32,
    tile_height: u32,
    sample_format: u16,
    jpeg_tables: Option<&[u8]>,
) -> PyResult<Py<PyAny>> {
    let params = Params::Tiff(crate::codec::TiffParams {
        compression,
        bits_per_sample,
        samples_per_pixel,
        photometric,
        planar_config,
        predictor: Some(predictor),
        tile_width,
        tile_height,
        sample_format,
        jpeg_tables: jpeg_tables.map(<[u8]>::to_vec),
        band_separated: false,
        short_final_rows: None,
    });
    let tensor = decode(py, params, data).map_err(value_error)?;
    tensor_to_numpy(py, tensor)
}

/// Decode a DTED tile from raw data record bytes into a NumPy array.
///
/// Accepts the raw bytes of one or more DTED data records (including per-record
/// sentinel, header, elevation posts, and checksum) and returns a row-major
/// Int16 array with shape ``(1, output_rows, output_cols)`` after:
/// 1. Stripping per-record headers (8 bytes) and checksums (4 bytes)
/// 2. Converting signed-magnitude big-endian i16 to native i16
/// 3. Transposing column-major (south→north) to row-major (north→south)
/// 4. Applying optional edge trimming
///
/// :param data: Raw bytes covering all data records for this tile.
/// :param num_lat_points: Number of elevation posts per column (record).
/// :param num_lon_lines: Number of longitude columns (records).
/// :param record_size: Size of each data record in bytes.
/// :param trim_top: Rows to discard from the top (default 0).
/// :param trim_bottom: Rows to discard from the bottom (default 0).
/// :param trim_left: Columns to discard from the left (default 0).
/// :param trim_right: Columns to discard from the right (default 0).
/// :returns: NumPy ndarray with shape (1, output_rows, output_cols) and dtype int16.
/// :raises ValueError: If data length doesn't match expected size or trim values are invalid.
#[pyfunction]
#[pyo3(signature = (data, num_lat_points, num_lon_lines, record_size,
                    trim_top=0, trim_bottom=0, trim_left=0, trim_right=0))]
pub fn decode_dted_tile(
    py: Python<'_>,
    data: &[u8],
    num_lat_points: u32,
    num_lon_lines: u32,
    record_size: u32,
    trim_top: u32,
    trim_bottom: u32,
    trim_left: u32,
    trim_right: u32,
) -> PyResult<Py<PyAny>> {
    let params = Params::Dted(crate::codec::DtedParams {
        num_lat_points,
        num_lon_lines,
        record_size,
        trim: [trim_top, trim_bottom, trim_left, trim_right],
    });
    let tensor = decode(py, params, data).map_err(value_error)?;
    tensor_to_numpy(py, tensor)
}
