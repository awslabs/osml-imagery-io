//! Configs for the Python standalone `decode_*` functions.
//!
//! Those functions take format parameters as keyword arguments rather than a
//! [`CodecConfig`] token, so they need to build a config from loose values.
//! The parsing and validation of those values lives here, beside the private
//! parameter types, so the bindings stay pure translation.
//!
//! **Not part of the semver-stable API**: signatures follow the Python
//! functions and may change in any release.

use std::str::FromStr;

use super::config::{
    DtedParams, J2kParams, JbpRawParams, JpegColor, JpegParams, Params, TiffParams,
};
use super::CodecConfig;
use crate::error::CodecError;
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};

/// A JPEG 2000 codestream, optionally reassembled from `main_header` plus a
/// tile-part (`decode_jpeg2000`).
pub fn j2k(main_header: Option<&[u8]>, resolution_level: u32) -> CodecConfig {
    CodecConfig::new(Params::J2k(J2kParams {
        main_header: main_header.map(<[u8]>::to_vec),
        resolution_level,
        pixel_type: None,
    }))
}

/// One JPEG-compressed NITF block (`decode_jpeg`). `imode` is `B`/`P`/`R`/`S`;
/// `color_space` is `MONO`, `RGB`, or `YCbCr601`; `default_tables` is the
/// MIL-STD-188-198A default-table level 1-5 (COMRAT `00.Y`) for streams that
/// leave their tables out.
pub fn jpeg(
    bits_per_pixel: u8,
    num_bands: u32,
    block_width: u32,
    block_height: u32,
    imode: &str,
    color_space: &str,
    default_tables: Option<u8>,
) -> crate::Result<CodecConfig> {
    if let Some(level) = default_tables.filter(|l| !(1..=5).contains(l)) {
        return Err(invalid(format!(
            "default_tables must be a quality level 1-5, got {level}"
        )));
    }
    Ok(CodecConfig::new(Params::Jpeg(JpegParams {
        bits_per_pixel,
        num_bands,
        block_width,
        block_height,
        imode: parse_imode(imode)?,
        color_space: JpegColor::from_str(color_space)?,
        default_tables,
    })))
}

/// One uncompressed (IC = NC) NITF block (`decode_jbp_block`). `pvtype` is
/// `INT`, `SI`, `R`, or `C`, and `nbpp` must be a width that type supports.
pub fn jbp_raw(
    num_bands: u32,
    block_height: u32,
    block_width: u32,
    nbpp: u8,
    imode: &str,
    pvtype: &str,
) -> crate::Result<CodecConfig> {
    let imode = parse_imode(imode)?;
    let pv = parse_pvtype(pvtype)?;
    let valid = match pv {
        PixelValueType::UnsignedInt | PixelValueType::SignedInt => matches!(nbpp, 8 | 16 | 32),
        PixelValueType::Real => matches!(nbpp, 32 | 64),
        PixelValueType::Complex => nbpp == 64,
        PixelValueType::BiLevel => false,
    };
    if !valid {
        return Err(invalid(format!(
            "Unsupported nbpp={nbpp} for pvtype='{pvtype}'"
        )));
    }
    Ok(CodecConfig::new(Params::JbpRaw(JbpRawParams {
        nbpp,
        abpp: nbpp,
        pvtype: pv,
        imode,
        nbands: num_bands,
        pjust: PixelJustification::Right,
        block_width,
        block_height,
        band_separated: false,
    })))
}

/// One TIFF tile or strip (`decode_tiff_tile`), described by its TIFF tags.
// Mirrors the Python function's flat keyword signature.
#[allow(clippy::too_many_arguments)]
pub fn tiff(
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
) -> CodecConfig {
    CodecConfig::new(Params::Tiff(TiffParams {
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
    }))
}

/// One DTED tile (`decode_dted_tile`); `trim` is `[top, bottom, left, right]`.
pub fn dted(
    num_lat_points: u32,
    num_lon_lines: u32,
    record_size: u32,
    trim: [u32; 4],
) -> CodecConfig {
    CodecConfig::new(Params::Dted(DtedParams {
        num_lat_points,
        num_lon_lines,
        record_size,
        trim,
    }))
}

fn invalid(msg: String) -> crate::Error {
    CodecError::InvalidInput(msg).into()
}

fn parse_imode(imode: &str) -> crate::Result<InterleaveMode> {
    let c = imode.chars().next().ok_or_else(|| {
        invalid("Invalid interleave mode: empty string. Expected: B, P, R, or S".into())
    })?;
    InterleaveMode::from_char(c).map_err(|_| {
        invalid(format!(
            "Invalid interleave mode '{imode}'. Expected: B, P, R, or S"
        ))
    })
}

fn parse_pvtype(pvtype: &str) -> crate::Result<PixelValueType> {
    let err = || {
        invalid(format!(
            "Invalid pixel value type '{pvtype}'. Expected: INT, SI, R, or C"
        ))
    };
    match PixelValueType::from_str(pvtype) {
        Ok(PixelValueType::BiLevel) | Err(_) => Err(err()),
        Ok(pv) => Ok(pv),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn invalid_values_are_invalid_input_with_the_python_messages() {
        let e = jbp_raw(1, 8, 8, 8, "X", "INT").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert!(e
            .to_string()
            .contains("Invalid interleave mode 'X'. Expected: B, P, R, or S"));
        let e = jbp_raw(1, 8, 8, 8, "", "INT").unwrap_err();
        assert!(e
            .to_string()
            .contains("Invalid interleave mode: empty string"));
        let e = jbp_raw(1, 8, 8, 8, "B", "B").unwrap_err();
        assert!(e.to_string().contains("Invalid pixel value type 'B'"));
        let e = jbp_raw(1, 8, 8, 12, "B", "INT").unwrap_err();
        assert!(e
            .to_string()
            .contains("Unsupported nbpp=12 for pvtype='INT'"));
        let e = jpeg(8, 1, 8, 8, "B", "CMYK", None).unwrap_err();
        assert!(e.to_string().contains("Invalid color space 'CMYK'"));
        let e = jpeg(8, 1, 8, 8, "B", "MONO", Some(6)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput);
        assert!(e
            .to_string()
            .contains("default_tables must be a quality level 1-5"));
    }

    #[test]
    fn valid_values_build_the_expected_kind() {
        assert_eq!(
            jbp_raw(3, 8, 8, 16, "P", "SI").unwrap().kind(),
            crate::codec::CodecKind::Uncompressed
        );
    }
}
