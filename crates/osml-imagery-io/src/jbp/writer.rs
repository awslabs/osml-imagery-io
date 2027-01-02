//! JBP dataset writer implementation.
//!
//! This module provides [`JBPDatasetWriter`] which implements the DatasetWriter
//! trait for creating NITF/NSIF files.
//!
//! # Two-Pass Writing
//!
//! NITF files require segment lengths to be written in the file header before
//! the segment data. The writer uses a two-pass approach:
//!
//! 1. **Collection Phase**: Assets are queued via `add_asset()` calls
//! 2. **Writing Phase**: On `close()`, all segment lengths are calculated,
//!    the file header is written with correct counts and lengths, then
//!    each segment's subheader and data are written in order.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::assembly::TileAssembler;
use crate::error::CodecError;
use crate::jbp::error::JBPError;
use crate::jbp::image::encoder::create_block_encoder;
use crate::jbp::image::types::InterleaveMode;
use crate::jbp::overflow::{create_overflow_des, OverflowSource, SECURITY_FIELDS_LEN};
use crate::jbp::tre::{
    declared_field_ids, extract_tre_fields_from_provider, write_tre_envelopes, TreEnvelope,
};
use crate::jbp::tre_fields::serialize_tre_groups_to_envelopes;
use crate::jbp::types::{NitfFormat, SegmentType};
use crate::jpeg::comrat::{JpegComrat, JpegTables, DEFAULT_JPEG_QUALITY};
use crate::parser::{encode_text, Encoding, StructureRegistry};
use crate::role::Role;
use crate::traits::{AssetProvider, DatasetWriterImpl, ImageAssetProvider, MetadataProvider};
// Used only by the test submodules (imported via `use super::*`).
#[cfg(test)]
use crate::traits::AssetMetadata;
use crate::types::AssetType;

/// Maximum TRE data size for UDID field (UDIDL max 99999 - 3 bytes for UDOFL).
const MAX_UDID_TRE_SIZE: usize = 99996;

/// Encode a header or subheader text value into a fixed-width field: one byte
/// per character, truncated to `size` bytes and right-padded with spaces
/// (JBP-2021.2-017).
///
/// Header text fields are ECS-A or BCS-A, both single-byte sets whose codes
/// are the ISO 8859-1 code points (JBP §4.6.3.1, Annex D Table D-1), so the
/// field width counts characters and bytes alike. A character above U+00FF
/// has no single-byte code and is rejected; `field` names it in the error.
fn text_field(value: &str, size: usize, field: &str) -> Result<Vec<u8>, JBPError> {
    let mut bytes = encode_text(Some(Encoding::EcsA), value)
        .map_err(|c| JBPError::ValidationError {
            message: format!(
                "{field}: character {c:?} (U+{:04X}) is not an ECS-A character \
                 (header text fields are one byte per character, up to U+00FF)",
                c as u32
            ),
        })?
        .into_owned();
    bytes.truncate(size);
    bytes.resize(size, b' ');
    Ok(bytes)
}

/// Whether an IC names JPEG DCT compression (JBP Table 5.13-5: C3, or M3 masked).
fn is_jpeg_dct_ic(ic: &str) -> bool {
    matches!(ic.trim(), "C3" | "M3")
}

/// The band count an IREP requires, or `None` when it allows any number
/// (NODISPLY, MULTI, NVECTOR) or is not a known IREP (JBP §5.13.2.22).
fn irep_band_count(irep: &str) -> Option<u32> {
    match irep {
        "MONO" | "RGB/LUT" => Some(1),
        "RGB" | "YCbCr601" => Some(3),
        "POLAR" | "VPH" => Some(2),
        _ => None,
    }
}

/// Whether the writer can record a metadata IREP for an image with `nbands`
/// bands as given (JBP §5.13.2.22, Table 5.13-3).
///
/// RGB/LUT also needs three colour LUTs on its band and is decided separately
/// ([`JBPDatasetWriter::image_irep`]), as is YCbCr601, which depends on how the
/// pixels were coded.
fn irep_is_writable(irep: &str, nbands: u32) -> bool {
    match irep {
        "NODISPLY" | "MULTI" | "NVECTOR" => nbands >= 1,
        "MONO" | "RGB" | "POLAR" | "VPH" => irep_band_count(irep) == Some(nbands),
        _ => false,
    }
}

/// Whether a list of IREPBANDn values (trimmed, one per band) is legal for an
/// IREP (JBP §5.13.2.24, Table 5.13-3, Table 5.13-7).
///
/// `lut_counts` is the number of LUTs written on each band. LU marks a
/// colour-coded band, which carries exactly three LUTs (red, green and blue,
/// JBP §5.13.2.28), so it is accepted only on a band with three, and only for
/// the IREPs that allow it: RGB/LUT (its only value) and MULTI. MONO lists LU
/// too, but allows at most two LUTs on its band (Table 5.13-3), so it never
/// keeps LU. RGB and YCbCr601 need each of their three values once, in any
/// order; MULTI may mark R, G and B at most once each.
fn irepbands_are_valid(irep: &str, irepbands: &[String], lut_counts: &[usize]) -> bool {
    let all_in = |allowed: &[&str]| irepbands.iter().all(|b| allowed.contains(&b.as_str()));
    let count = |value: &str| irepbands.iter().filter(|b| *b == value).count();
    let lu_has_luts = irepbands
        .iter()
        .zip(lut_counts)
        .all(|(band, nluts)| band != "LU" || *nluts == 3);
    let legal = match irep {
        "MONO" => all_in(&["M", "LU", ""]),
        "POLAR" => all_in(&["M", ""]),
        "RGB/LUT" => irepbands.len() == 1 && all_in(&["LU"]),
        "RGB" => ["R", "G", "B"].iter().all(|v| count(v) == 1) && irepbands.len() == 3,
        "YCbCr601" => ["Y", "Cb", "Cr"].iter().all(|v| count(v) == 1) && irepbands.len() == 3,
        "MULTI" => {
            all_in(&["M", "R", "G", "B", "LU", "N", ""])
                && ["R", "G", "B"].iter().all(|v| count(v) <= 1)
        }
        _ => all_in(&[""]),
    };
    legal && lu_has_luts
}

/// The IREPBANDn the writer derives for band `band` (from 0) of an image with
/// IREP `irep` (JBP Table 5.13-7): M for MONO, R, G, B for RGB, Y, Cb, Cr for
/// YCbCr601, LU for RGB/LUT, and blank for every other IREP.
fn derived_irepband(irep: &str, band: usize) -> &'static str {
    match (irep, band) {
        ("MONO", _) => "M",
        ("RGB/LUT", _) => "LU",
        ("RGB", 0) => "R",
        ("RGB", 1) => "G",
        ("RGB", 2) => "B",
        ("YCbCr601", 0) => "Y",
        ("YCbCr601", 1) => "Cb",
        ("YCbCr601", 2) => "Cr",
        _ => "",
    }
}

/// The largest image subheader the six-digit LISHn can record (MIL-STD-2500C
/// Table A-1: 000439 to 999998).
const MAX_LISH: usize = 999_998;

/// One band's look-up tables, LUTDn1 to LUTDnm, as written (JBP §5.13.2.28 to
/// §5.13.2.30): NLUTSn is their number and NELUTn their common length.
type BandLuts = Vec<Vec<u8>>;

/// The metadata band list: `BAND_INFO`, or `BAND_INFO_EXTENDED` past nine
/// bands, when it has one entry per band.
fn metadata_band_list(
    dict: &HashMap<String, serde_json::Value>,
    nbands: u32,
) -> Option<&Vec<serde_json::Value>> {
    dict.get("BAND_INFO")
        .or_else(|| dict.get("BAND_INFO_EXTENDED"))
        .and_then(|v| v.as_array())
        .filter(|bands| bands.len() == nbands as usize)
}

/// The LUTs of one metadata band entry, in the reader's representation:
/// `NLUTS` and `NELUT` as BCS-N text (or numbers), and `LUT_DATA` a list of
/// `NLUTS` hex strings, one per LUT.
///
/// `Ok(None)` when the band has none (`NLUTS` absent or 0). An error describes
/// LUTs that cannot be written as given (MIL-STD-2500C Table A-3): `NLUTS`
/// outside 0 to 3 (JBP §5.13.2.28; 4 is reserved), a `LUT_DATA` entry count
/// other than `NLUTS`, or LUTs whose length is not one `NELUT` from 1 to 65536
/// (JBP §5.13.2.29).
fn parse_band_luts(band: &serde_json::Value) -> Result<Option<BandLuts>, String> {
    let number = |key: &str| -> Result<Option<u64>, String> {
        match band.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(serde_json::Value::String(s)) => s
                .trim()
                .parse::<u64>()
                .map(Some)
                .map_err(|_| format!("{key} {s:?} is not a number")),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or_else(|| format!("{key} {value} is not a number")),
        }
    };
    let nluts = number("NLUTS")?.unwrap_or(0);
    if nluts == 0 {
        return Ok(None);
    }
    if nluts > 3 {
        return Err(format!("NLUTS {nluts} is not 0 to 3"));
    }
    let data = band
        .get("LUT_DATA")
        .and_then(|v| v.as_array())
        .ok_or("LUT_DATA is not a list of hex strings")?;
    if data.len() as u64 != nluts {
        return Err(format!(
            "LUT_DATA has {} LUTs and NLUTS is {nluts}",
            data.len()
        ));
    }
    let luts = data
        .iter()
        .map(|lut| {
            lut.as_str()
                .and_then(crate::parser::codec::decode_hex)
                .ok_or_else(|| format!("LUT_DATA entry {lut} is not a hex string"))
        })
        .collect::<Result<BandLuts, String>>()?;
    let nelut = luts[0].len();
    if luts.iter().any(|lut| lut.len() != nelut) {
        return Err("LUT_DATA entries differ in length".to_string());
    }
    if !(1..=65536).contains(&nelut) {
        return Err(format!("LUTs of {nelut} entries are not 1 to 65536"));
    }
    match number("NELUT")? {
        Some(n) if n != nelut as u64 => {
            Err(format!("NELUT {n} does not match LUTs of {nelut} entries"))
        }
        _ => Ok(Some(luts)),
    }
}

/// The number of LUTs written on each band (0 for a band without).
fn lut_counts(luts: &[Option<BandLuts>]) -> Vec<usize> {
    luts.iter()
        .map(|l| l.as_ref().map_or(0, Vec::len))
        .collect()
}

/// Whether an image with IREP `irep` may carry `nluts` LUTs on a band (JBP
/// Table 5.13-3; MIL-STD-2500C Table A-2): 1 or 2 for MONO (grey, or the high
/// and low byte of 16-bit values, JBP §5.13.2.28), 3 for RGB/LUT, 1 to 3 for
/// MULTI, and none for any other IREP.
fn luts_allowed(irep: &str, nluts: usize) -> bool {
    match irep {
        "MONO" => (1..=2).contains(&nluts),
        "RGB/LUT" => nluts == 3,
        "MULTI" => (1..=3).contains(&nluts),
        _ => false,
    }
}

/// Look up a metadata text field by name and encode it into `size` bytes with
/// [`text_field`]. Falls back to `default` when the key is absent.
///
/// For binary fields (like FBKGC) callers should use [`get_metadata_bytes`]
/// instead.
fn get_metadata_field(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    key: &str,
    default: &str,
    size: usize,
) -> Result<Vec<u8>, JBPError> {
    let value = metadata_dict
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default);
    text_field(value, size, key)
}

/// Read a repeated text field (such as the image comments ICOM) from
/// metadata as a list of strings, the shape the reader exposes it in.
///
/// Returns an empty list when the key is absent or null. Any other value than
/// a list of at most `max` strings is an error naming the field.
fn get_metadata_text_list<'a>(
    metadata_dict: &'a std::collections::HashMap<String, serde_json::Value>,
    key: &str,
    max: usize,
) -> Result<Vec<&'a str>, JBPError> {
    let invalid = |detail: String| JBPError::ValidationError {
        message: format!("{key}: {detail} (expected a list of at most {max} strings)"),
    };
    let items = match metadata_dict.get(key) {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items,
        Some(other) => return Err(invalid(format!("{other} is not a list"))),
    };
    if items.len() > max {
        return Err(invalid(format!("{} values is too many", items.len())));
    }
    items
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| invalid(format!("{v} is not a string")))
        })
        .collect()
}

/// Read a display or attachment level (IDLVL, IALVL, SDLVL, SALVL, TXTALVL)
/// from segment metadata and check it lies in `range`.
///
/// Accepts the 3-digit string the reader exposes (`"005"`) or an integer.
/// Returns `None` when the key is absent or blank. A value that is not a
/// number, or falls outside `range`, is an error naming the field.
fn get_metadata_level(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    key: &str,
    range: std::ops::RangeInclusive<u16>,
) -> Result<Option<u16>, JBPError> {
    let invalid = |shown: &dyn std::fmt::Display| JBPError::ValidationError {
        message: format!(
            "{key}: {shown} is not a valid level (expected {:03} to {:03})",
            range.start(),
            range.end()
        ),
    };
    let level = match metadata_dict.get(key) {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<u16>()
                .map_err(|_| invalid(&format!("{s:?}")))?
        }
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .ok_or_else(|| invalid(n))?,
        Some(other) => return Err(invalid(other)),
    };
    if range.contains(&level) {
        Ok(Some(level))
    } else {
        Err(invalid(&level))
    }
}

/// Read an attachment level (IALVL, SALVL, TXTALVL) from segment metadata as
/// its 3-digit field value, `000` (unattached) when absent.
///
/// Attachment levels are 000 to 998 (MIL-STD-2500C Tables A-3, A-5, A-6).
fn attachment_level_field(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    key: &str,
) -> Result<Vec<u8>, JBPError> {
    let level = get_metadata_level(metadata_dict, key, 0..=998)?.unwrap_or(0);
    Ok(format!("{level:03}").into_bytes())
}

/// Assign a display level to every displayable segment (images, then
/// graphics, in file order).
///
/// A level supplied in the segment's metadata (`IDLVL` for images, `SDLVL`
/// for graphics) is kept as is; the remaining segments take the lowest levels
/// no supplied level uses, in file order. Display levels are 001 to 999 and
/// must be unique across all displayable segments (JBP §5.13.2.38), so two
/// segments supplying the same level is an error, as is running out of levels.
///
/// Returns the levels for `images` and `graphics`, index-aligned with them.
fn resolve_display_levels(
    images: &[&QueuedAsset],
    graphics: &[&QueuedAsset],
) -> Result<(Vec<u16>, Vec<u16>), JBPError> {
    let segments = images
        .iter()
        .map(|a| (*a, "IDLVL"))
        .chain(graphics.iter().map(|a| (*a, "SDLVL")));

    let mut explicit = Vec::new();
    let mut owner: std::collections::HashMap<u16, &str> = std::collections::HashMap::new();
    for (asset, key) in segments {
        let level = get_metadata_level(&asset.provider.metadata().entries(None), key, 1..=999)
            .map_err(|e| match e {
                JBPError::ValidationError { message } => JBPError::ValidationError {
                    message: format!("asset '{}': {message}", asset.key),
                },
                other => other,
            })?;
        if let Some(level) = level {
            if let Some(first) = owner.insert(level, &asset.key) {
                return Err(JBPError::ValidationError {
                    message: format!(
                        "display level {level:03} is supplied by both asset '{first}' and \
                         asset '{}'; each displayable segment needs a unique display level",
                        asset.key
                    ),
                });
            }
        }
        explicit.push(level);
    }

    let mut next = 1u16;
    let mut levels = Vec::with_capacity(explicit.len());
    for level in explicit {
        let level = match level {
            Some(level) => level,
            None => {
                while owner.contains_key(&next) {
                    next += 1;
                }
                if next > 999 {
                    return Err(JBPError::ValidationError {
                        message: "more than 999 displayable segments: no display level \
                                  left to assign"
                            .to_string(),
                    });
                }
                next += 1;
                next - 1
            }
        };
        levels.push(level);
    }

    let graphic_levels = levels.split_off(images.len());
    Ok((levels, graphic_levels))
}

/// Look up a binary metadata field (such as FBKGC) by name, returning exactly
/// `size` bytes. Falls back to `default` when the key is absent or null.
///
/// Accepts the two forms a caller can hold:
///
/// - a hex string of exactly `2 * size` digits (either case), which is how the
///   reader exposes every binary field, so metadata copied from a dataset
///   writes back byte for byte (`"007f00"` is the bytes `00 7f 00`);
/// - a list of integers 0 to 255 (`[0, 127, 0]`), zero-padded when shorter
///   than `size`.
///
/// Any other value is an error naming the field, rather than bytes that
/// silently differ from what the caller meant.
fn get_metadata_bytes(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    key: &str,
    default: &[u8],
    size: usize,
) -> Result<Vec<u8>, JBPError> {
    let invalid = |detail: String| JBPError::ValidationError {
        message: format!(
            "{key}: {detail} (expected a {}-digit hex string or a list of at most {size} \
             integers 0 to 255)",
            2 * size
        ),
    };
    let mut bytes = match metadata_dict.get(key) {
        None | Some(serde_json::Value::Null) => default.to_vec(),
        Some(serde_json::Value::String(s)) => crate::parser::codec::decode_hex(s)
            .filter(|bytes| bytes.len() == size)
            .ok_or_else(|| invalid(format!("{s:?} is not a {size}-byte hex string")))?,
        Some(serde_json::Value::Array(items)) => {
            if items.len() > size {
                return Err(invalid(format!("{} values is too many", items.len())));
            }
            items
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .ok_or_else(|| invalid(format!("{v} is not a byte value")))
                })
                .collect::<Result<Vec<u8>, _>>()?
        }
        Some(other) => return Err(invalid(format!("{other} is not a hex string or list"))),
    };
    bytes.resize(size, 0);
    Ok(bytes)
}

/// Write the 13-field security classification block common to all NITF
/// subheaders. The `prefix` is the field-name prefix (e.g. "FS", "IS", "TS",
/// "SS", "DES"). Fields are read from `metadata_dict` with the appropriate
/// prefixed key names, falling back to "U"/blank defaults.
fn write_security_fields(
    buf: &mut Vec<u8>,
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    prefix: &str,
) -> Result<(), JBPError> {
    // xSCLAS (1)
    let clas = get_metadata_field(metadata_dict, &format!("{prefix}CLAS"), "U", 1)?;
    buf.extend_from_slice(&clas);
    // xSCLSY (2)
    let clsy = get_metadata_field(metadata_dict, &format!("{prefix}CLSY"), "", 2)?;
    buf.extend_from_slice(&clsy);
    // xSCODE (11)
    let code = get_metadata_field(metadata_dict, &format!("{prefix}CODE"), "", 11)?;
    buf.extend_from_slice(&code);
    // xSCTLH (2)
    let ctlh = get_metadata_field(metadata_dict, &format!("{prefix}CTLH"), "", 2)?;
    buf.extend_from_slice(&ctlh);
    // xSREL (20)
    let rel = get_metadata_field(metadata_dict, &format!("{prefix}REL"), "", 20)?;
    buf.extend_from_slice(&rel);
    // xSDCTP (2)
    let dctp = get_metadata_field(metadata_dict, &format!("{prefix}DCTP"), "", 2)?;
    buf.extend_from_slice(&dctp);
    // xSDCDT (8)
    let dcdt = get_metadata_field(metadata_dict, &format!("{prefix}DCDT"), "", 8)?;
    buf.extend_from_slice(&dcdt);
    // xSDCXM (4)
    let dcxm = get_metadata_field(metadata_dict, &format!("{prefix}DCXM"), "", 4)?;
    buf.extend_from_slice(&dcxm);
    // xSDG (1)
    let dg = get_metadata_field(metadata_dict, &format!("{prefix}DG"), "", 1)?;
    buf.extend_from_slice(&dg);
    // xSDGDT (8)
    let dgdt = get_metadata_field(metadata_dict, &format!("{prefix}DGDT"), "", 8)?;
    buf.extend_from_slice(&dgdt);
    // xSCLTX (43)
    let cltx = get_metadata_field(metadata_dict, &format!("{prefix}CLTX"), "", 43)?;
    buf.extend_from_slice(&cltx);
    // xSCATP (1)
    let catp = get_metadata_field(metadata_dict, &format!("{prefix}CATP"), "", 1)?;
    buf.extend_from_slice(&catp);
    // xSCAUT (40)
    let caut = get_metadata_field(metadata_dict, &format!("{prefix}CAUT"), "", 40)?;
    buf.extend_from_slice(&caut);
    // xSCRSN (1)
    let crsn = get_metadata_field(metadata_dict, &format!("{prefix}CRSN"), "", 1)?;
    buf.extend_from_slice(&crsn);
    // xSSRDT (8)
    let srdt = get_metadata_field(metadata_dict, &format!("{prefix}SRDT"), "", 8)?;
    buf.extend_from_slice(&srdt);
    // xSCTLN (15)
    let ctln = get_metadata_field(metadata_dict, &format!("{prefix}CTLN"), "", 15)?;
    buf.extend_from_slice(&ctln);
    Ok(())
}

/// The encoded security field block for `prefix` (see [`write_security_fields`]).
///
/// A `TRE_OVERFLOW` DES takes its security fields from the header or subheader
/// that overflowed, and encoding them here, with the same helper that wrote that
/// header, keeps the two byte-identical.
fn security_block(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    prefix: &str,
) -> Result<Vec<u8>, JBPError> {
    let mut block = Vec::with_capacity(SECURITY_FIELDS_LEN);
    write_security_fields(&mut block, metadata_dict, prefix)?;
    Ok(block)
}

/// Whether a queued DES is a `TRE_OVERFLOW` DES that the writer regenerates,
/// and so does not write as given.
///
/// The DESID is the one the writer would give the DES: the `DESID` metadata
/// value, else the asset key. Overflow of the file header and image subheader
/// is regenerated from the TREs in the metadata, where the reader has already
/// merged the overflowed TREs, so copying such a DES would write every
/// overflowed TRE twice, and could leave it pointing at a field the new layout
/// does not overflow at all.
///
/// A DES that continues a graphic or text subheader (`DESOFLW` `SXSHD` or
/// `TXSHD`) is kept and written as given: the writer does not write graphic
/// or text subheader TREs, so dropping it would lose them.
fn is_regenerated_overflow_des(asset: &QueuedAsset) -> bool {
    let metadata = asset.provider.metadata().entries(None);
    let text = |key: &str| metadata.get(key).and_then(|v| v.as_str());
    let desid = text("DESID").unwrap_or(&asset.key);
    if desid.trim_end() != "TRE_OVERFLOW" {
        return false;
    }
    !matches!(text("DESOFLW").map(str::trim_end), Some("SXSHD" | "TXSHD"))
}

/// Largest DES subheader: LDSHn ranges `0200` to `9998` (JBP §5.11.1.28; 9999
/// was the retired streaming-header sentinel).
const MAX_DES_SUBHEADER_LEN: usize = 9998;

/// Length of a DES subheader without DESOFLW/DESITEM or DESSHF: DE (2) +
/// DESID (25) + DESVER (2) + security fields (167) + DESSHL (4).
const DES_SUBHEADER_FIXED_LEN: usize = 200;

/// Maximum DESSHF size. DESSHL itself allows up to 9999 (JBP §5.18.2.7), but the
/// subheader holding it must fit LDSHn (JBP §5.11.1.28): 9998 - 200 = 9798.
const MAX_DESSHF_LEN: usize = MAX_DES_SUBHEADER_LEN - DES_SUBHEADER_FIXED_LEN;

/// The encoded DES user-defined subheader (DESSHF) from the `DESSHF` metadata
/// value, as the reader exposes it: a string, one byte per character.
///
/// DESSHL is its length, so an absent or empty value writes DESSHL `0000` and
/// no DESSHF (JBP §5.18.2.7, §5.18.2.8). A `TRE_OVERFLOW` DES must have DESSHL
/// `0000`, so a DESSHF on one is an error.
fn des_user_subheader(
    metadata_dict: &std::collections::HashMap<String, serde_json::Value>,
    is_tre_overflow: bool,
) -> Result<Vec<u8>, JBPError> {
    let invalid = |message: String| JBPError::ValidationError { message };
    let value = match metadata_dict.get("DESSHF") {
        None | Some(serde_json::Value::Null) => return Ok(Vec::new()),
        Some(serde_json::Value::String(s)) => s,
        Some(other) => return Err(invalid(format!("DESSHF: {other} is not a string"))),
    };
    let bytes = encode_text(Some(Encoding::EcsA), value)
        .map_err(|c| {
            invalid(format!(
                "DESSHF: character {c:?} (U+{:04X}) is not a one-byte character",
                c as u32
            ))
        })?
        .into_owned();
    if bytes.len() > MAX_DESSHF_LEN {
        return Err(invalid(format!(
            "DESSHF: {} bytes exceeds the maximum of {MAX_DESSHF_LEN} (a DES subheader \
             is at most {MAX_DES_SUBHEADER_LEN} bytes, JBP §5.11.1.28)",
            bytes.len()
        )));
    }
    if is_tre_overflow && !bytes.is_empty() {
        return Err(invalid(
            "DESSHF: a TRE_OVERFLOW DES has no user-defined subheader (DESSHL must be 0000)"
                .to_string(),
        ));
    }
    Ok(bytes)
}

/// Maximum TRE data size for IXSHD field (IXSHDL max 99999 - 3 bytes for IXSOFL).
#[allow(dead_code)]
const MAX_IXSHD_TRE_SIZE: usize = 99996;

/// Maximum TRE data size for SXSHD field (SXSHDL max 99999 - 3 bytes for SXSOFL).
#[allow(dead_code)]
const MAX_SXSHD_TRE_SIZE: usize = 99996;

/// Maximum TRE data size for TXSHD field (TXSHDL max 99999 - 3 bytes for TXSOFL).
#[allow(dead_code)]
const MAX_TXSHD_TRE_SIZE: usize = 99996;

/// Maximum TRE data size for the file header UDHD field (UDHDL max 99999 - 3
/// bytes for UDHOFL).
const MAX_UDHD_TRE_SIZE: usize = 99996;

/// Maximum TRE data size for the file header XHD field (XHDL max 99999 - 3
/// bytes for XHDLOFL).
const MAX_XHD_TRE_SIZE: usize = 99996;

/// One file-header TRE container field (`UDHD` or `XHD`) and its overflow.
///
/// `payload` holds the concatenated TRE envelopes that fit inline. It
/// *excludes* the 3-byte `UDHOFL`/`XHDLOFL` subfield that `UDHDL`/`XHDL`
/// nonetheless count, so the on-the-wire length field is `payload.len() + 3` —
/// or `00000` when the field carries nothing at all, in which case the `*OFL`
/// subfield is absent entirely (MIL-STD-2500C Table A-1 gives both length
/// fields a range of `00000, 00003 to 99999`).
///
/// `overflow` holds the envelopes that did not fit and are written to a
/// `TRE_OVERFLOW` DES instead; `ofl_index` is that DES's 1-based index, filled
/// in once the DES has been placed and written into the `*OFL` subfield. A
/// field with overflow but an empty inline payload is legal and encodes as
/// `00003` — that happens when a single envelope alone exceeds the inline cap.
#[derive(Debug, Default)]
struct TreContainerField {
    /// TRE envelope bytes written inline.
    payload: Vec<u8>,
    /// TRE envelopes spilled into a `TRE_OVERFLOW` DES.
    overflow: Vec<TreEnvelope>,
    /// 1-based index of the overflow DES, or 0 when there is no overflow.
    ofl_index: u16,
}

impl TreContainerField {
    /// Split `envelopes` at `max_size`, keeping whole envelopes on each side.
    ///
    /// A TRE must never be divided between an inline field and an overflow DES
    /// (JBP-2021.2-037, restated with a worked counter-example in STDI-0002
    /// Vol 1), and the inline field is filled before spilling — CSDIDA §AS.6.2
    /// warns that some legacy readers cannot read a `TRE_OVERFLOW` DES at all,
    /// so it is a last resort rather than a default.
    fn pack(envelopes: Vec<TreEnvelope>, max_size: usize) -> Self {
        let (fits, overflow) = JBPDatasetWriter::split_tres_by_size(envelopes, max_size);
        Self {
            payload: write_tre_envelopes(&fits),
            overflow,
            ofl_index: 0,
        }
    }

    /// Whether this field carries anything — inline bytes, overflow, or both.
    fn is_empty(&self) -> bool {
        self.payload.is_empty() && self.overflow.is_empty()
    }

    /// Bytes this field contributes to the header length: 5 for the length
    /// field, plus the `*OFL` subfield and payload when it carries anything.
    fn field_len(&self) -> usize {
        if self.is_empty() {
            5
        } else {
            5 + 3 + self.payload.len()
        }
    }
}

/// Serialized file-header TREs, one container field each.
///
/// All file-header TREs are placed in XHD; `udhd` exists so the length
/// accounting and overflow plumbing are symmetric, and is currently always
/// empty. XHD is the spec-preferred field: several STDI-0002 appendices
/// *require* it for file-header placement (Vol 1 App. P §P.3.2.5.1 for GEOPS,
/// Vol 1 App. W §B.6 for GEOPSB) while none requires UDHD, and both GeoSDE
/// §P.2.1.1 and CSDIDA §AS.6.2 note that legacy readers do not look in the
/// user-defined section for NTB-managed TREs.
#[derive(Debug, Default)]
struct FileHeaderTres {
    /// The `UDHD` container field.
    udhd: TreContainerField,
    /// The `XHD` container field.
    xhd: TreContainerField,
}

impl FileHeaderTres {
    /// Build the container fields from the envelopes destined for each.
    fn from_envelopes(udhd: Vec<TreEnvelope>, xhd: Vec<TreEnvelope>) -> Self {
        Self {
            udhd: TreContainerField::pack(udhd, MAX_UDHD_TRE_SIZE),
            xhd: TreContainerField::pack(xhd, MAX_XHD_TRE_SIZE),
        }
    }

    /// The `TRE_OVERFLOW` DES entries these fields require, in `UDHD`-then-`XHD`
    /// order. Empty when everything fit inline, which is the common case.
    ///
    /// `security_fields` is the file header's encoded FSCLAS..FSCTLN block,
    /// which each DES takes as its own classification.
    fn overflow_entries(&self, security_fields: &[u8]) -> Vec<OverflowTreData> {
        [
            (OverflowSource::FileHeaderUdhd, &self.udhd),
            (OverflowSource::FileHeaderXhd, &self.xhd),
        ]
        .into_iter()
        .filter(|(_, field)| !field.overflow.is_empty())
        .map(|(source, field)| OverflowTreData {
            source,
            // The file header is not a segment; `create_overflow_des` ignores
            // this for file-header sources and emits DESITEM=000.
            segment_index: 0,
            envelopes: field.overflow.clone(),
            security_fields: security_fields.to_vec(),
            index_offset: None,
        })
        .collect()
    }
}

/// Overflow TRE data to be written to a TRE_OVERFLOW DES.
#[derive(Debug, Clone)]
struct OverflowTreData {
    /// The source of the overflow (which header field)
    source: OverflowSource,
    /// The 0-based segment index (0 for file header)
    segment_index: u16,
    /// The TRE envelopes that overflowed
    envelopes: Vec<TreEnvelope>,
    /// The encoded security fields of the header or subheader that overflowed,
    /// which the `TRE_OVERFLOW` DES carries as its own DESCLAS..DESCTLN.
    security_fields: Vec<u8>,
    /// Byte offset of the 3-byte overflow index (UDOFL) in the image subheader,
    /// recorded when the subheader is built so the DES index can be written
    /// there once it is known. `None` for the file header, whose *OFL fields
    /// are written after the DES index is known.
    index_offset: Option<usize>,
}

/// Encoding hints extracted from asset metadata.
///
/// These hints control format-specific encoding options when writing NITF files.
/// They are read from the asset's metadata provider using standard NITF field names.
#[derive(Clone, Debug)]
pub struct EncodingHints {
    /// Band interleave mode (B, P, R, S)
    pub imode: String,
    /// Image compression code (NC, NM, C1, C3, etc.)
    pub ic: String,
    /// Pixels per block horizontal (0 = full image width, 1-8192 = literal)
    pub nppbh: u32,
    /// Pixels per block vertical (0 = full image height, 1-8192 = literal)
    pub nppbv: u32,
    /// Compression rate code (for compressed images). For JPEG DCT (C3, M3,
    /// I1) validation replaces the caller's value with the legal `XX.Y` code
    /// the image is written with (JBP Table 5.13-6).
    pub comrat: Option<String>,
    /// JPEG 2000 specific encoding hints (for IC=C8 or CD)
    pub j2k_hints: Option<crate::j2k::comrat::J2KEncodingHints>,
    /// JPEG quality factor 1-100 (the `JPEG_QUALITY` hint) for JPEG DCT
    /// streams not coded with the default tables COMRAT selects
    pub jpeg_quality: Option<u8>,
    /// The tables of JPEG DCT streams, set by validation from COMRAT and
    /// `jpeg_quality`
    pub jpeg_tables: Option<JpegTables>,
}

impl Default for EncodingHints {
    fn default() -> Self {
        Self {
            imode: "B".to_string(),
            ic: "NC".to_string(),
            nppbh: 0, // 0 means use image dimensions
            nppbv: 0, // 0 means use image dimensions
            comrat: None,
            j2k_hints: None,
            jpeg_quality: None,
            jpeg_tables: None,
        }
    }
}

/// Image properties extracted from an ImageAssetProvider.
#[derive(Clone, Debug)]
struct ImageProperties {
    /// Number of rows (height)
    nrows: u32,
    /// Number of columns (width)
    ncols: u32,
    /// Number of bands
    nbands: u32,
    /// Nominal bits per pixel
    nbpp: u32,
    /// Actual bits per pixel
    abpp: u32,
    /// Pixel value type (INT, SI, R, C)
    pvtype: String,
    /// Image representation (MONO, RGB, MULTI, etc.)
    irep: String,
    /// Pixels per block horizontal
    nppbh: u32,
    /// Pixels per block vertical
    nppbv: u32,
}

impl Default for ImageProperties {
    fn default() -> Self {
        Self {
            nrows: 1,
            ncols: 1,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 1,
            nppbv: 1,
        }
    }
}

/// An asset queued for writing.
#[derive(Clone)]
struct QueuedAsset {
    /// Unique key for this asset
    key: String,
    /// The asset provider enum containing data and metadata
    provider: AssetProvider,
    /// Human-readable title
    title: String,
    /// Detailed description
    ///
    /// Captured from the asset's `AssetMetadata`; unlike `title` (→ IID2/TXTITL/
    /// SNAME), NITF has no per-segment field to carry it, so it is not written.
    #[allow(dead_code)]
    description: String,
    /// Semantic roles
    ///
    /// Captured from `AssetMetadata`; no corresponding NITF subheader field, so
    /// not written to output.
    #[allow(dead_code)]
    roles: Vec<crate::Role>,
    /// Segment type derived from asset type
    segment_type: SegmentType,
}

/// Which NITF container a metadata provider describes.
///
/// Selects the `.ksy` definition whose declared field names distinguish header
/// fields from extensions. Only the two containers the writer emits TREs into are
/// represented; graphic and text subheaders do not carry TREs on the write path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerKind {
    /// The file header (`UDHD` / `XHD`).
    FileHeader,
    /// An image subheader (`UDID` / `IXSHD`).
    ImageSubheader,
}

/// Writer for NITF/NSIF files implementing the DatasetWriter trait.
///
/// JBPDatasetWriter creates NITF imagery files using a two-pass approach
/// to handle the length-first format requirement.
///
/// # Thread Safety
///
/// The writer is `Send + Sync` to allow use across threads, though
/// typical usage is single-threaded.
pub struct JBPDatasetWriter {
    /// Output target, taken by `close()` when writing.
    ///
    /// Wrapped in `Mutex` so the struct is `Sync` (required by the
    /// `DatasetWriter` trait) even though `Box<dyn Write + Send>` alone is
    /// only `Send`. The inner `Option` allows `close()` to move the writer
    /// out via `take()` for the final `write_all` + `flush`. There is no
    /// runtime contention because the `DatasetWriter` methods only ever take
    /// `&mut self`.
    output: Mutex<Option<Box<dyn Write + Send>>>,
    /// Output format (NITF 2.1, or the NSIF version written when the file metadata names none)
    format: NitfFormat,
    /// Queued assets in order of addition
    assets: Vec<QueuedAsset>,
    /// Set of asset keys for duplicate detection
    asset_keys: HashSet<String>,
    /// File-level metadata provider (optional)
    file_metadata: Option<Arc<dyn MetadataProvider>>,
    /// Whether the writer has been closed
    closed: bool,
    /// Structure registry for TRE definitions (optional)
    registry: Option<Arc<StructureRegistry>>,
    /// When true, enforce strict spec-compliant encoding validation for TRE fields.
    /// When false (default), numeric fields accept any printable ASCII.
    strict_encoding: bool,
    /// When true, always write `format`'s FHDR/FVER; when false (default), an
    /// NSIF writer follows the file metadata's FVER (see `written_format`).
    pinned_version: bool,
}

impl JBPDatasetWriter {
    /// Get the output format.
    #[cfg(test)]
    pub fn format(&self) -> NitfFormat {
        self.format
    }

    /// Get the number of queued assets.
    #[cfg(test)]
    pub fn asset_count(&self) -> usize {
        self.assets.len()
    }

    /// Check if the writer has been closed.
    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Create a new writer for the specified path and format.
    ///
    /// The output file is opened immediately and wrapped in a
    /// `BufWriter<File>`, then delegated to [`Self::new_with_output`].
    ///
    /// # Arguments
    /// * `path` - Output file path
    /// * `format` - NITF format variant (NITF 2.1 or an NSIF version; see `written_format`)
    ///
    /// # Returns
    /// A new `JBPDatasetWriter` ready to accept assets.
    #[cfg(test)]
    pub fn new(path: impl AsRef<std::path::Path>, format: NitfFormat) -> Result<Self, CodecError> {
        let file = std::fs::File::create(path.as_ref())
            .map_err(|e| CodecError::from(JBPError::IoError { source: e }))?;
        let buf_writer = std::io::BufWriter::new(file);
        Self::new_with_output(Box::new(buf_writer), format)
    }

    /// Create a new writer targeting the given output writer.
    ///
    /// Accepts any `Box<dyn Write + Send>`, enabling output to files, Python
    /// streams (via `PyWriteStream`), in-memory buffers, or any other
    /// `Write` implementation. The caller is responsible for providing a
    /// buffered writer when the underlying sink has small per-write
    /// overhead.
    ///
    /// # Arguments
    /// * `output` - Output writer to receive the assembled NITF bytes
    /// * `format` - NITF format variant (NITF 2.1 or an NSIF version; see `written_format`)
    #[cfg(test)]
    pub fn new_with_output(
        output: Box<dyn Write + Send>,
        format: NitfFormat,
    ) -> Result<Self, CodecError> {
        Ok(Self {
            output: Mutex::new(Some(output)),
            format,
            assets: Vec::new(),
            asset_keys: HashSet::new(),
            file_metadata: None,
            closed: false,
            registry: None,
            strict_encoding: false,
            pinned_version: false,
        })
    }

    /// Create a new writer with TRE support.
    ///
    /// The registry is used to look up TRE definitions for serializing
    /// TRE field values from metadata.
    ///
    /// The output file is opened immediately and wrapped in a
    /// `BufWriter<File>`, then delegated to
    /// [`Self::new_with_output_and_registry`].
    ///
    /// # Arguments
    /// * `path` - Output file path
    /// * `format` - NITF format variant (NITF 2.1 or an NSIF version; see `written_format`)
    /// * `registry` - Structure registry containing TRE definitions
    ///
    /// # Returns
    /// A new `JBPDatasetWriter` with TRE support.
    #[cfg(test)]
    pub fn with_registry(
        path: impl AsRef<std::path::Path>,
        format: NitfFormat,
        registry: Arc<StructureRegistry>,
    ) -> Result<Self, CodecError> {
        let file = std::fs::File::create(path.as_ref())
            .map_err(|e| CodecError::from(JBPError::IoError { source: e }))?;
        let buf_writer = std::io::BufWriter::new(file);
        Self::new_with_output_and_registry(Box::new(buf_writer), format, registry)
    }

    /// Create a new writer with TRE support targeting the given output writer.
    ///
    /// Accepts any `Box<dyn Write + Send>`, enabling output to files, Python
    /// streams, in-memory buffers, or any other `Write` implementation.
    ///
    /// # Arguments
    /// * `output` - Output writer to receive the assembled NITF bytes
    /// * `format` - NITF format variant (NITF 2.1 or an NSIF version; see `written_format`)
    /// * `registry` - Structure registry containing TRE definitions
    pub fn new_with_output_and_registry(
        output: Box<dyn Write + Send>,
        format: NitfFormat,
        registry: Arc<StructureRegistry>,
    ) -> Result<Self, CodecError> {
        Ok(Self {
            output: Mutex::new(Some(output)),
            format,
            assets: Vec::new(),
            asset_keys: HashSet::new(),
            file_metadata: None,
            closed: false,
            registry: Some(registry),
            strict_encoding: false,
            pinned_version: false,
        })
    }

    /// Convert AssetType to SegmentType.
    fn asset_type_to_segment_type(asset_type: AssetType) -> SegmentType {
        match asset_type {
            AssetType::Image => SegmentType::Image,
            AssetType::Text => SegmentType::Text,
            AssetType::Graphics => SegmentType::Graphic,
            AssetType::Data => SegmentType::DataExtension,
        }
    }

    /// Count segments by type.
    ///
    /// Test-only helper used to assert segment composition of a queued dataset.
    #[cfg(test)]
    fn count_segments_by_type(&self) -> (usize, usize, usize, usize, usize) {
        let mut numi = 0;
        let mut nums = 0;
        let mut numt = 0;
        let mut numdes = 0;
        let numres = 0; // Reserved extensions not supported yet

        for asset in &self.assets {
            match asset.segment_type {
                SegmentType::Image => numi += 1,
                SegmentType::Graphic => nums += 1,
                SegmentType::Text => numt += 1,
                SegmentType::DataExtension => numdes += 1,
                SegmentType::ReservedExtension => {} // Not counted
            }
        }

        (numi, nums, numt, numdes, numres)
    }

    /// Get assets grouped by segment type in order.
    fn get_assets_by_type(
        &self,
    ) -> (
        Vec<&QueuedAsset>,
        Vec<&QueuedAsset>,
        Vec<&QueuedAsset>,
        Vec<&QueuedAsset>,
    ) {
        let mut images = Vec::new();
        let mut graphics = Vec::new();
        let mut text = Vec::new();
        let mut des = Vec::new();

        for asset in &self.assets {
            match asset.segment_type {
                SegmentType::Image => images.push(asset),
                SegmentType::Graphic => graphics.push(asset),
                SegmentType::Text => text.push(asset),
                SegmentType::DataExtension => des.push(asset),
                SegmentType::ReservedExtension => {} // Not supported
            }
        }

        (images, graphics, text, des)
    }

    /// Split TRE envelopes into those that fit within a size limit and overflow.
    ///
    /// A whole TRE never straddles the boundary, per JBP-2021.2-037. The split is a
    /// **prefix**: everything up to the first envelope that does not fit stays inline
    /// and everything from that envelope on spills, so the concatenation of inline
    /// then overflow is the input order.
    ///
    /// Order is why this stops at the first non-fitting envelope rather than
    /// continuing to pack. A reader reassembles a container by reading the inline
    /// field and then the `TRE_OVERFLOW` DES, so letting a later, smaller envelope
    /// take the leftover room would move it ahead of an earlier, larger one. That
    /// reordering is silent and destructive for a repeated CETAG, where instance
    /// order carries meaning: `CSEPHA` instances are defined in time-sequence order
    /// (STDI-0002 Vol 1 App D), `BCHIPA` instances form a UUID-linked series
    /// (Vol 1 App AR), and `MATESA` chunks one logical record across instances
    /// (Vol 1 App AK). The cost is that a big TRE overflowing can send smaller
    /// followers to the DES with room to spare inline; nothing in the corpus asks
    /// for maximal packing, and order fidelity is worth more than density.
    ///
    /// # Arguments
    /// * `envelopes` - The TRE envelopes to split, in the order they must be written
    /// * `max_size` - Maximum total size in bytes for the "fits" portion
    ///
    /// # Returns
    /// A tuple of (fits, overflow) where:
    /// - `fits` is the leading run that fits within max_size
    /// - `overflow` is the remainder, in the same relative order
    fn split_tres_by_size(
        envelopes: Vec<TreEnvelope>,
        max_size: usize,
    ) -> (Vec<TreEnvelope>, Vec<TreEnvelope>) {
        let mut split_at = envelopes.len();
        let mut current_size = 0;

        for (index, envelope) in envelopes.iter().enumerate() {
            let envelope_size = envelope.envelope_size();
            if current_size + envelope_size > max_size {
                split_at = index;
                break;
            }
            current_size += envelope_size;
        }

        let mut fits = envelopes;
        let overflow = fits.split_off(split_at);
        (fits, overflow)
    }

    /// Always write this writer's own FHDR/FVER, ignoring the file metadata's
    /// `FVER`. Used when the caller named the NSIF version explicitly.
    pub fn pin_version(mut self) -> Self {
        self.pinned_version = true;
        self
    }

    /// The format whose FHDR/FVER the file header carries.
    ///
    /// An NSIF writer writes the NSIF version the file metadata's `FVER` names
    /// (`01.00` or `01.01`), so copying an NSIF file keeps its version; with no
    /// such `FVER`, or when the version is pinned, it writes its own version. A
    /// NITF writer always writes `NITF02.10`.
    fn written_format(&self) -> NitfFormat {
        if self.pinned_version || !self.format.is_nsif() {
            return self.format;
        }
        self.file_metadata
            .as_ref()
            .and_then(|m| m.get_value("FVER"))
            .and_then(|v| v.as_str().and_then(NitfFormat::nsif_from_fver))
            .unwrap_or(self.format)
    }

    /// Registry name of the definition for a container kind.
    ///
    /// Used to answer "is this metadata key a declared header field?" when
    /// classifying keys as extensions. NSIF reuses the NITF subheader definitions,
    /// so only the file header has a format-specific name.
    fn container_definition_name(&self, kind: ContainerKind) -> &'static str {
        match kind {
            ContainerKind::FileHeader => match self.written_format() {
                NitfFormat::Nsif10 => "nsif_01.00_file_header",
                // JBP Table 5.11-1 is the file header of both NITF 02.10 and NSIF 01.01.
                NitfFormat::Nitf21 | NitfFormat::Nsif11 => "nitf_02.10_file_header",
            },
            ContainerKind::ImageSubheader => "nitf_02.10_image_subheader",
        }
    }

    /// The field names a container declares, or an empty set if the definition is
    /// missing.
    ///
    /// An empty set is the safe fallback: every key becomes an extension candidate,
    /// and the registry lookup still has to recognize it as a TRE before anything is
    /// written, so a missing definition cannot turn a header field into a bogus TRE.
    fn header_field_ids(
        &self,
        registry: &StructureRegistry,
        kind: ContainerKind,
    ) -> std::collections::HashSet<String> {
        registry
            .get(self.container_definition_name(kind))
            .map(|def| declared_field_ids(&def))
            .unwrap_or_default()
    }

    /// Extract TRE envelopes from an asset's metadata.
    ///
    /// Parses TRE field values from the asset's metadata (fields with CETAG prefix)
    /// and returns them as TRE envelopes.
    ///
    /// # Arguments
    /// * `asset` - The queued asset
    ///
    /// # Returns
    /// TRE envelopes, or empty vec if no TREs or no registry.
    ///
    /// # Errors
    /// Returns `CodecError` if TRE serialization fails (e.g., field values
    /// exceed their defined widths).
    fn extract_tre_envelopes_from_asset(
        &self,
        asset: &QueuedAsset,
    ) -> Result<Vec<TreEnvelope>, CodecError> {
        // Need a registry to serialize TREs
        let registry = match &self.registry {
            Some(r) => r,
            None => return Ok(Vec::new()),
        };

        // Take TRE groups straight from the provider, so repeated CETAGs survive
        // and the order matches the source container.
        let metadata = asset.provider.metadata();
        let header_fields = self.header_field_ids(registry, ContainerKind::ImageSubheader);
        let tre_groups =
            extract_tre_fields_from_provider(metadata.as_ref(), registry, &header_fields);
        if tre_groups.is_empty() {
            return Ok(Vec::new());
        }

        // Serialize TRE groups to envelopes
        let envelopes =
            serialize_tre_groups_to_envelopes(registry, &tre_groups, self.strict_encoding)
                .map_err(|e| CodecError::Encode(e.to_string()))?;
        Ok(envelopes)
    }

    /// Serialize file-header TREs from the dataset-level metadata provider.
    ///
    /// TREs are the provider's keys that the file-header definition does not declare
    /// as header fields and that the registry has a `tre_<tag>` definition for, with
    /// every instance of each read back through `get_all()`. Both halves are
    /// authoritative, so the five nested file-header fields (`IMAGE_INFO`,
    /// `GRAPHIC_INFO`, `TEXT_INFO`, `DES_INFO`, `RES_INFO`) are excluded because the
    /// `.ksy` declares them — not because of their shape. Hand-built providers need no
    /// cooperation: authoring a TRE as a CETAG-keyed nested dict keeps working because
    /// classification happens entirely outside the provider.
    ///
    /// Returns empty payloads when there is no registry, no file metadata, or no
    /// TRE entries — which keeps the header byte-identical to a file written
    /// without file-header TREs.
    ///
    /// # Errors
    /// Returns `CodecError` if TRE serialization fails (e.g., field values
    /// exceed their defined widths).
    fn serialize_file_header_tres(&self) -> Result<FileHeaderTres, CodecError> {
        let (registry, metadata) = match (&self.registry, &self.file_metadata) {
            (Some(registry), Some(metadata)) => (registry, metadata),
            _ => return Ok(FileHeaderTres::default()),
        };

        let header_fields = self.header_field_ids(registry, ContainerKind::FileHeader);
        let tre_groups =
            extract_tre_fields_from_provider(metadata.as_ref(), registry, &header_fields);
        if tre_groups.is_empty() {
            return Ok(FileHeaderTres::default());
        }

        let envelopes =
            serialize_tre_groups_to_envelopes(registry, &tre_groups, self.strict_encoding)
                .map_err(|e| CodecError::Encode(e.to_string()))?;

        // Everything goes to XHD; see the `FileHeaderTres` doc comment.
        Ok(FileHeaderTres::from_envelopes(Vec::new(), envelopes))
    }

    /// Create an image subheader with TRE data and overflow handling.
    ///
    /// # Arguments
    /// * `asset` - The queued asset
    /// * `segment_index` - The 0-based index of this image segment
    /// * `display_level` - The IDLVL assigned by [`resolve_display_levels`]
    ///
    /// # Returns
    /// A tuple of (subheader_bytes, overflow_data, encoding_hints) where:
    /// - `subheader_bytes` is the complete image subheader
    /// - `overflow_data` is Some if TREs exceeded UDID limit, None otherwise
    /// - `encoding_hints` are the validated hints used for this image
    fn create_image_subheader_with_overflow(
        &self,
        asset: &QueuedAsset,
        segment_index: u16,
        display_level: u16,
    ) -> Result<(Vec<u8>, Option<OverflowTreData>, EncodingHints), CodecError> {
        // Extract image properties and encoding hints
        let props = Self::extract_image_properties(asset);

        // Detect and resolve conflicts between provider properties and metadata
        // Provider structural properties always override metadata
        let warnings = Self::detect_and_resolve_conflicts(asset, &props);
        for warning in warnings {
            eprintln!("Warning: {}", warning);
        }

        let hints = Self::extract_encoding_hints(asset, &props);
        let validated_hints = Self::validate_encoding_hints(&hints, &props)?;

        // Extract TRE envelopes from asset metadata
        let envelopes = self.extract_tre_envelopes_from_asset(asset)?;

        if envelopes.is_empty() {
            // No TREs, create subheader without TRE data
            let (subheader, _) = self.create_image_subheader_with_tres(
                asset,
                &[],
                None,
                &validated_hints,
                display_level,
            )?;
            return Ok((subheader, None, validated_hints));
        }

        // Split TREs by UDID size limit
        let (fits, overflow) = Self::split_tres_by_size(envelopes, MAX_UDID_TRE_SIZE);

        // Serialize the TREs that fit
        let tre_bytes = write_tre_envelopes(&fits);

        // Create overflow data if needed
        let mut overflow_data = if overflow.is_empty() {
            None
        } else {
            Some(OverflowTreData {
                source: OverflowSource::ImageUdid,
                segment_index,
                envelopes: overflow,
                security_fields: security_block(&asset.provider.metadata().entries(None), "IS")?,
                index_offset: None,
            })
        };

        // Create subheader with TRE bytes and an overflow index placeholder,
        // recording where the placeholder is; the index is written there once
        // the DES index is known.
        let (subheader, index_offset) = self.create_image_subheader_with_tres(
            asset,
            &tre_bytes,
            overflow_data.as_ref(),
            &validated_hints,
            display_level,
        )?;
        if let Some(data) = overflow_data.as_mut() {
            data.index_offset = index_offset;
        }

        Ok((subheader, overflow_data, validated_hints))
    }

    /// Extract image properties from an asset provider.
    ///
    /// If the provider is an `AssetProvider::Image` variant, extract the image
    /// properties. Otherwise, return default values.
    ///
    /// Note: NPPBH and NPPBV are set to defaults here. The actual values
    /// should come from encoding hints extracted via `extract_encoding_hints()`.
    /// Callers should override these fields with validated encoding hints.
    fn extract_image_properties(asset: &QueuedAsset) -> ImageProperties {
        // Use the enum's typed accessor to get the ImageAssetProvider
        if let Some(image_provider) = asset.provider.as_image() {
            ImageProperties {
                nrows: image_provider.num_rows(),
                ncols: image_provider.num_columns(),
                nbands: image_provider.num_bands(),
                nbpp: image_provider.num_bits_per_pixel(),
                abpp: image_provider.actual_bits_per_pixel(),
                pvtype: Self::pixel_type_to_pvtype(image_provider.pixel_value_type()),
                irep: Self::image_irep(
                    image_provider.num_bands(),
                    &asset.provider.metadata().entries(None),
                    image_provider.as_ref(),
                ),
                // Default block sizes from provider - may be overridden by encoding hints
                nppbh: image_provider.num_pixels_per_block_horizontal(),
                nppbv: image_provider.num_pixels_per_block_vertical(),
            }
        } else {
            // Default values for non-ImageAssetProvider assets
            ImageProperties::default()
        }
    }

    /// The IREP of a three-band image, from its write metadata.
    ///
    /// A JPEG DCT image (IC=C3 or M3) with IMODE=P codes its three bands as one
    /// interleaved frame, either directly in RGB or after converting them to
    /// YCbCr601, and IREP records which (MIL-STD-188-198A §5.1.1.2.1, JBP
    /// §5.13.2.12 Note 1). It is coded in YCbCr601, with IREP=YCbCr601, unless
    /// the metadata sets IREP to RGB, as a copy of an RGB-coded image does.
    /// Every other three-band image is RGB: JPEG DCT under IMODE=B codes the
    /// bands directly (Table VII).
    fn three_band_irep(dict: &HashMap<String, serde_json::Value>) -> &'static str {
        let field = |key: &str| dict.get(key).and_then(|v| v.as_str()).map(str::trim);
        let jpeg_p = matches!(field("IC"), Some("C3" | "M3")) && field("IMODE") == Some("P");
        if jpeg_p && field("IREP") != Some("RGB") {
            "YCbCr601"
        } else {
            "RGB"
        }
    }

    /// The IREP the writer records for an image (JBP §5.13.2.12).
    ///
    /// A three-band JPEG DCT image takes [`Self::three_band_irep`]. Otherwise
    /// the metadata IREP is kept when the band count allows it (JBP §5.13.2.22,
    /// Table 5.13-3) and it describes the pixels as written; see
    /// [`irep_is_writable`] and [`Self::ycbcr_irep`]. RGB/LUT is kept when its
    /// one band carries the three colour LUTs it needs (JBP §5.13.2.28), which
    /// the writer then writes ([`Self::band_luts`]). When it is absent or does
    /// not fit, the band count decides: one band is MONO, three RGB, any other
    /// number MULTI.
    fn image_irep(
        nbands: u32,
        dict: &HashMap<String, serde_json::Value>,
        provider: &dyn ImageAssetProvider,
    ) -> String {
        let field = |key: &str| dict.get(key).and_then(|v| v.as_str()).map(str::trim);
        let ic = field("IC").unwrap_or("NC");
        if nbands == 3 && is_jpeg_dct_ic(ic) {
            return Self::three_band_irep(dict).to_string();
        }
        let pvtype = Self::pixel_type_to_pvtype(provider.pixel_value_type());
        let has_colour_luts =
            || nbands == 1 && Self::band_luts(dict, "RGB/LUT", 1, &pvtype).0[0].is_some();
        match field("IREP") {
            Some("YCbCr601") if nbands == 3 => Self::ycbcr_irep(ic, provider).to_string(),
            Some("RGB/LUT") if has_colour_luts() => "RGB/LUT".to_string(),
            Some(irep) if irep_is_writable(irep, nbands) => irep.to_string(),
            _ => match nbands {
                1 => "MONO",
                3 => "RGB",
                _ => "MULTI",
            }
            .to_string(),
        }
    }

    /// The IREP of a three-band image whose metadata says YCbCr601, written
    /// with an IC other than JPEG DCT.
    ///
    /// YCbCr601 means the bands were YCbCr before compression, which JBP
    /// §5.12.1.2 allows for JPEG DCT and JPEG 2000 only. The pixels handed to
    /// the writer are those YCbCr bands only if the provider says they were
    /// not decoded from JPEG DCT ([`ImageAssetProvider::pixel_coding`]; a
    /// buffered copy reports its source's): the reader converts a YCbCr601
    /// JPEG DCT image to RGB. So:
    ///
    /// - pixels decoded from JPEG DCT, or from a provider that does not say
    ///   how its pixels were coded (a buffered image without a source), are
    ///   RGB;
    /// - stored YCbCr bands keep YCbCr601 under a JPEG 2000 IC, and are MULTI
    ///   under any other IC, where no IREP names them and RGB would mislabel
    ///   them.
    fn ycbcr_irep(ic: &str, provider: &dyn ImageAssetProvider) -> &'static str {
        let stored = provider
            .pixel_coding()
            .is_some_and(|kind| kind != crate::codec::CodecKind::Jpeg);
        let jpeg_2000 = matches!(ic, "C8" | "CB" | "M8" | "MB" | "CD" | "CE" | "MD" | "ME");
        match (stored, jpeg_2000) {
            (false, _) => "RGB",
            (true, true) => "YCbCr601",
            (true, false) => "MULTI",
        }
    }

    /// IREPBANDn and ISUBCATn for each band, as written (JBP Tables 5.13-7
    /// and 5.13-8).
    ///
    /// The metadata band list (`BAND_INFO`, or `BAND_INFO_EXTENDED` past nine
    /// bands) is used when it has one entry per band. Its ISUBCATn values are
    /// then kept. Its IREPBANDn values are kept when the written IREP is the
    /// metadata IREP (or is RGB for JPEG DCT, which codes three bands in RGB
    /// under IMODE=B whatever the metadata IREP), they are legal for it
    /// ([`irepbands_are_valid`]), and the image is not JPEG DCT coded in
    /// YCbCr601, whose encoder converts the bands to Y, Cb, Cr in that order.
    /// Otherwise IREPBANDn is derived from the written IREP.
    ///
    /// `lut_counts` is the number of LUTs written on each band. A kept LU
    /// label on a band without exactly three (JBP §5.13.2.28: a colour-coded
    /// LU band has NLUTSn 3) is replaced by the IREP's derived value (M for
    /// MONO, blank for MULTI) before the list is checked, with a warning; the
    /// band's LUTs are still written when the IREP allows them. Returns the
    /// bands and those warnings.
    fn band_representations(
        dict: &HashMap<String, serde_json::Value>,
        irep: &str,
        nbands: u32,
        lut_counts: &[usize],
    ) -> (Vec<(String, String)>, Vec<String>) {
        let mut warnings = Vec::new();
        let field = |key: &str| dict.get(key).and_then(|v| v.as_str()).map(str::trim);
        let band_field = |band: &serde_json::Value, key: &str| {
            band.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let bands = metadata_band_list(dict, nbands);
        let jpeg_dct = is_jpeg_dct_ic(field("IC").unwrap_or("NC"));
        // JPEG DCT codes three bands in RGB whatever the metadata IREP was
        // (IMODE=B, Table VII), keeping their order: R, G and B labels still
        // say which band is which.
        let irep_kept = field("IREP") == Some(irep) || (irep == "RGB" && jpeg_dct);
        let kept_irepbands = bands
            .filter(|_| irep_kept && !(jpeg_dct && irep == "YCbCr601"))
            .map(|bands| {
                bands
                    .iter()
                    .enumerate()
                    .map(|(band, entry)| {
                        let irepband = band_field(entry, "IREPBAND").trim().to_string();
                        let nluts = lut_counts.get(band).copied().unwrap_or(0);
                        if irepband != "LU" || nluts == 3 {
                            return irepband;
                        }
                        let derived = derived_irepband(irep, band);
                        warnings.push(format!(
                            "Band {} IREPBAND 'LU' needs 3 LUTs (JBP §5.13.2.28) and {nluts} \
                             are written, writing IREPBAND '{derived}'",
                            band + 1
                        ));
                        derived.to_string()
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|irepbands| irepbands_are_valid(irep, irepbands, lut_counts));
        let representations = (0..nbands as usize)
            .map(|band| {
                let irepband = match &kept_irepbands {
                    Some(irepbands) => irepbands[band].clone(),
                    None => derived_irepband(irep, band).to_string(),
                };
                let isubcat = bands.map_or_else(String::new, |b| band_field(&b[band], "ISUBCAT"));
                (irepband, isubcat)
            })
            .collect();
        (representations, warnings)
    }

    /// The LUTs written for each band (JBP §5.13.2.28 to §5.13.2.30), and a
    /// warning for each band whose metadata LUTs are not written.
    ///
    /// A band's LUTs come from its metadata band list entry
    /// ([`parse_band_luts`]) and are written when they are well formed, the
    /// pixels are PVTYPE INT (JBP §5.13.2.28 allows LUTs for INT and B only,
    /// and the writer writes no B), and the written IREP allows that many LUTs
    /// on a band ([`luts_allowed`]). They are written as given: the writer never
    /// applies them to the pixels.
    fn band_luts(
        dict: &HashMap<String, serde_json::Value>,
        irep: &str,
        nbands: u32,
        pvtype: &str,
    ) -> (Vec<Option<BandLuts>>, Vec<String>) {
        let mut warnings = Vec::new();
        let Some(bands) = metadata_band_list(dict, nbands) else {
            return (vec![None; nbands as usize], warnings);
        };
        let luts = bands
            .iter()
            .enumerate()
            .map(|(index, band)| {
                let reason = match parse_band_luts(band) {
                    Ok(None) => return None,
                    Ok(Some(_)) if pvtype != "INT" => format!(
                        "LUTs need PVTYPE INT or B (JBP §5.13.2.28), the pixels are {pvtype}"
                    ),
                    Ok(Some(luts)) if !luts_allowed(irep, luts.len()) => format!(
                        "IREP '{irep}' does not allow {} LUTs on a band (JBP Table 5.13-3)",
                        luts.len()
                    ),
                    Ok(Some(luts)) => return Some(luts),
                    Err(reason) => reason,
                };
                warnings.push(format!("Band {} LUTs are not written: {reason}", index + 1));
                None
            })
            .collect();
        (luts, warnings)
    }

    /// Collect the set of provided block coordinates from an ImageAssetProvider.
    ///
    /// This method iterates over the block grid and checks `has_block()` for each
    /// coordinate to determine which blocks have been provided. This is used for
    /// masked image writing to generate the block mask table.
    ///
    /// # Arguments
    /// * `provider` - The ImageAssetProvider to check for provided blocks
    ///
    /// # Returns
    /// A HashSet containing (row, col) tuples for all blocks where `has_block()` returns true.
    ///
    /// # Requirements
    /// - 5.1: Tracks which blocks have been provided via set_block()
    fn collect_provided_blocks(
        provider: &dyn ImageAssetProvider,
    ) -> Result<HashSet<(u32, u32)>, CodecError> {
        let (grid_rows, grid_cols) = provider.block_grid_size();
        let mut provided = HashSet::new();

        for row in 0..grid_rows {
            for col in 0..grid_cols {
                if provider.has_block(row, col, 0)? {
                    provided.insert((row, col));
                }
            }
        }

        Ok(provided)
    }

    /// Validate that block data is consistent with the IC value.
    ///
    /// For non-masked IC values (NC, C8, CD, etc.), all blocks must be provided.
    /// For masked IC values (NM, M8, MD, etc.), sparse data is allowed.
    ///
    /// # Arguments
    /// * `provider` - The ImageAssetProvider to validate
    /// * `ic` - The IC (Image Compression) value from encoding hints
    ///
    /// # Returns
    /// Ok(provided_blocks) if validation passes, or MissingBlocks error if
    /// a non-masked IC is used with sparse data.
    ///
    /// # Requirements
    /// - 7.2: Non-masked IC requires all blocks to be provided
    /// - 7.3: Raise MissingBlocks error with expected/provided counts
    fn validate_blocks_for_ic(
        provider: &dyn ImageAssetProvider,
        ic: &str,
    ) -> Result<HashSet<(u32, u32)>, CodecError> {
        use crate::jbp::image::is_masked_ic;

        let provided_blocks = Self::collect_provided_blocks(provider)?;
        let (grid_rows, grid_cols) = provider.block_grid_size();
        let total_blocks = grid_rows * grid_cols;

        // For non-masked IC values, all blocks must be provided
        if !is_masked_ic(ic) && (provided_blocks.len() as u32) < total_blocks {
            return Err(CodecError::MissingBlocks {
                expected: total_blocks,
                provided: provided_blocks.len() as u32,
                ic: ic.to_string(),
            });
        }

        Ok(provided_blocks)
    }

    /// Extract encoding hints from asset metadata.
    ///
    /// Reads encoding hint fields (IMODE, IC, NPPBH, NPPBV, COMRAT) from the asset's
    /// metadata provider. Missing fields use default values.
    ///
    /// # Arguments
    /// * `asset` - The queued asset to extract hints from
    /// * `image_props` - Image properties for default block sizes
    ///
    /// # Returns
    /// EncodingHints with values from metadata or defaults.
    fn extract_encoding_hints(asset: &QueuedAsset, image_props: &ImageProperties) -> EncodingHints {
        use crate::j2k::comrat::{J2KComrat, J2KEncodingHints};

        let metadata = asset.provider.metadata();
        let dict = metadata.entries(None);

        // Extract imode - default to "B" if not present
        // Field names use uppercase to match .ksy parser output
        let imode = dict
            .get("IMODE")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "B".to_string());

        // Extract ic - default to "NC" (no compression) if not present
        let ic = dict
            .get("IC")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "NC".to_string());

        // Extract nppbh - default to provider's block width if not present or 0
        let nppbh = dict
            .get("NPPBH")
            .and_then(|v| {
                // Try to parse as integer from string or number
                if let Some(s) = v.as_str() {
                    s.trim().parse::<u32>().ok()
                } else if let Some(n) = v.as_u64() {
                    Some(n as u32)
                } else {
                    v.as_i64().map(|n| n as u32)
                }
            })
            .filter(|&n| n > 0)
            .unwrap_or(image_props.nppbh);

        // Extract nppbv - default to provider's block height if not present or 0
        let nppbv = dict
            .get("NPPBV")
            .and_then(|v| {
                // Try to parse as integer from string or number
                if let Some(s) = v.as_str() {
                    s.trim().parse::<u32>().ok()
                } else if let Some(n) = v.as_u64() {
                    Some(n as u32)
                } else {
                    v.as_i64().map(|n| n as u32)
                }
            })
            .filter(|&n| n > 0)
            .unwrap_or(image_props.nppbv);

        // Extract comrat - optional, only used for compressed images
        let comrat = dict
            .get("COMRAT")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        // JPEG quality factor for JPEG DCT streams without default tables: an
        // integer, or a string holding one, clamped to 1-100.
        let jpeg_quality = dict
            .get("JPEG_QUALITY")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            })
            .map(|q| q.clamp(1, 100) as u8);

        // Extract J2K-specific encoding hints for IC=C8, CD, M8, or MD
        let ic_trimmed = ic.trim();
        let j2k_hints =
            if ic_trimmed == "C8" || ic_trimmed == "CD" || ic_trimmed == "M8" || ic_trimmed == "MD"
            {
                // Derive lossless and compression_ratio from COMRAT (single source of truth).
                // J2K_LOSSLESS and J2K_COMPRESSION_RATIO are intentionally ignored.
                let (lossless, compression_ratio) = if let Some(ref comrat_str) = comrat {
                    match J2KComrat::parse(comrat_str) {
                        Ok(J2KComrat::NumericallyLossless) => (true, None),
                        Ok(J2KComrat::VisuallyLossless(bpp)) => (false, Some(8.0 / bpp as f64)),
                        Ok(J2KComrat::TargetBpp(bpp)) => (false, Some(8.0 / bpp as f64)),
                        Ok(J2KComrat::Unknown) | Err(_) => (true, None),
                    }
                } else {
                    // No COMRAT provided — default to numerically lossless
                    (true, None)
                };

                // Extract decomposition levels
                #[cfg(any(test, feature = "jpeg2000"))]
                let decomposition_levels = dict
                    .get("J2K_DECOMPOSITION_LEVELS")
                    .and_then(|v| {
                        if let Some(n) = v.as_u64() {
                            Some(n as u8)
                        } else if let Some(s) = v.as_str() {
                            s.trim().parse::<u8>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(5);

                // Extract quality layers
                #[cfg(any(test, feature = "jpeg2000"))]
                let quality_layers = dict
                    .get("J2K_QUALITY_LAYERS")
                    .and_then(|v| {
                        if let Some(n) = v.as_u64() {
                            Some(n as u8)
                        } else if let Some(s) = v.as_str() {
                            s.trim().parse::<u8>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(1);

                // HTJ2K is determined by IC=CD or MD
                #[cfg(any(test, feature = "jpeg2000"))]
                let htj2k = ic_trimmed == "CD" || ic_trimmed == "MD";

                Some(J2KEncodingHints {
                    compression_ratio,
                    lossless,
                    #[cfg(any(test, feature = "jpeg2000"))]
                    decomposition_levels,
                    #[cfg(any(test, feature = "jpeg2000"))]
                    quality_layers,
                    #[cfg(any(test, feature = "jpeg2000"))]
                    htj2k,
                })
            } else {
                None
            };

        EncodingHints {
            imode,
            ic,
            nppbh,
            nppbv,
            comrat,
            j2k_hints,
            jpeg_quality,
            jpeg_tables: None,
        }
    }

    /// Detect and resolve conflicts between provider properties and metadata.
    ///
    /// Provider structural properties (num_bands, pixel_type, dimensions) always
    /// override any conflicting values in metadata. This method checks for conflicts
    /// and logs warnings when they are detected.
    ///
    /// # Conflict Resolution Rules
    /// - Provider num_bands overrides metadata NBANDS
    /// - Provider pixel_type overrides metadata PVTYPE
    /// - Provider dimensions override metadata NROWS/NCOLS
    /// - IREP inconsistent with band count, or not written as given, logs a warning
    ///
    /// # Arguments
    /// * `asset` - The queued asset containing metadata
    /// * `image_props` - Image properties extracted from the provider (authoritative)
    ///
    /// # Returns
    /// A vector of warning messages for any detected conflicts.
    // Complexity is inherent: one independent metadata-vs-derived consistency
    // check per NITF image field. Each check is short and self-contained;
    // extracting them would obscure the flat, auditable list of validations.
    #[allow(clippy::cognitive_complexity)]
    fn detect_and_resolve_conflicts(
        asset: &QueuedAsset,
        image_props: &ImageProperties,
    ) -> Vec<String> {
        let metadata = asset.provider.metadata();
        let dict = metadata.entries(None);
        let mut warnings = Vec::new();

        // Check for NBANDS conflict
        if let Some(nbands_value) = dict.get("NBANDS") {
            let metadata_nbands = if let Some(s) = nbands_value.as_str() {
                s.trim().parse::<u32>().ok()
            } else if let Some(n) = nbands_value.as_u64() {
                Some(n as u32)
            } else {
                nbands_value.as_i64().map(|n| n as u32)
            };

            if let Some(meta_bands) = metadata_nbands {
                if meta_bands != image_props.nbands {
                    warnings.push(format!(
                        "Metadata NBANDS ({}) conflicts with provider band count ({}), using provider value",
                        meta_bands, image_props.nbands
                    ));
                }
            }
        }

        // Check for PVTYPE conflict
        if let Some(pvtype_value) = dict.get("PVTYPE") {
            if let Some(meta_pvtype) = pvtype_value.as_str() {
                let meta_pvtype_trimmed = meta_pvtype.trim();
                let props_pvtype_trimmed = image_props.pvtype.trim();
                if meta_pvtype_trimmed != props_pvtype_trimmed {
                    warnings.push(format!(
                        "Metadata PVTYPE ('{}') conflicts with provider pixel type ('{}'), using provider value",
                        meta_pvtype_trimmed, props_pvtype_trimmed
                    ));
                }
            }
        }

        // Check for NROWS conflict
        if let Some(nrows_value) = dict.get("NROWS") {
            let metadata_nrows = if let Some(s) = nrows_value.as_str() {
                s.trim().parse::<u32>().ok()
            } else if let Some(n) = nrows_value.as_u64() {
                Some(n as u32)
            } else {
                nrows_value.as_i64().map(|n| n as u32)
            };

            if let Some(meta_rows) = metadata_nrows {
                if meta_rows != image_props.nrows {
                    warnings.push(format!(
                        "Metadata NROWS ({}) conflicts with provider row count ({}), using provider value",
                        meta_rows, image_props.nrows
                    ));
                }
            }
        }

        // Check for NCOLS conflict
        if let Some(ncols_value) = dict.get("NCOLS") {
            let metadata_ncols = if let Some(s) = ncols_value.as_str() {
                s.trim().parse::<u32>().ok()
            } else if let Some(n) = ncols_value.as_u64() {
                Some(n as u32)
            } else {
                ncols_value.as_i64().map(|n| n as u32)
            };

            if let Some(meta_cols) = metadata_ncols {
                if meta_cols != image_props.ncols {
                    warnings.push(format!(
                        "Metadata NCOLS ({}) conflicts with provider column count ({}), using provider value",
                        meta_cols, image_props.ncols
                    ));
                }
            }
        }

        // Check the metadata IREP against the band count (JBP §5.13.2.22):
        // MONO and RGB/LUT take 1 band, RGB and YCbCr601 3, POLAR and VPH 2,
        // and MULTI, NODISPLY and NVECTOR any number. One that fits but is
        // still not written (see `image_irep`) is reported too.
        if let Some(irep_value) = dict.get("IREP") {
            if let Some(meta_irep) = irep_value.as_str() {
                let meta_irep_trimmed = meta_irep.trim();
                let written = image_props.irep.trim();
                match irep_band_count(meta_irep_trimmed) {
                    Some(expected) if expected != image_props.nbands => {
                        warnings.push(format!(
                            "IREP '{}' inconsistent with {} bands, using provider band count",
                            meta_irep_trimmed, image_props.nbands
                        ));
                    }
                    _ if meta_irep_trimmed != written => {
                        warnings.push(format!(
                            "IREP '{meta_irep_trimmed}' does not describe the {} bands as \
                             written, writing IREP '{written}'",
                            image_props.nbands
                        ));
                    }
                    _ => {}
                }
            }
        } else {
            // Also check the IREP from image_props (which comes from the provider config)
            // against the actual band count
            let irep_trimmed = image_props.irep.trim();
            if let Some(expected) = irep_band_count(irep_trimmed) {
                if expected != image_props.nbands {
                    warnings.push(format!(
                        "IREP '{}' inconsistent with {} bands, using provider band count",
                        irep_trimmed, image_props.nbands
                    ));
                }
            }
        }

        // Band LUTs that are not written (JBP §5.13.2.28 to §5.13.2.30), and
        // LU labels replaced because their band does not carry 3 LUTs.
        let irep = image_props.irep.trim();
        let (luts, lut_warnings) =
            Self::band_luts(&dict, irep, image_props.nbands, &image_props.pvtype);
        warnings.extend(lut_warnings);
        let (_, label_warnings) =
            Self::band_representations(&dict, irep, image_props.nbands, &lut_counts(&luts));
        warnings.extend(label_warnings);

        warnings
    }

    /// Validate encoding hints and auto-adjust block sizes if needed.
    ///
    /// # Validation Rules
    /// - IMODE must be one of: B, P, R, S
    /// - NPPBH must be in range [1, 8192]
    /// - NPPBV must be in range [1, 8192]
    /// - Block sizes larger than image dimensions are auto-adjusted
    /// - For JPEG 2000 (IC=C8 or CD):
    ///   - IMODE must be "B" (BPJ2K01.20 requirement)
    ///   - NBPP must be in range [1, 38]
    ///   - ABPP must equal NBPP
    ///
    /// # Arguments
    /// * `hints` - The encoding hints to validate
    /// * `image_props` - Image properties for dimension checks
    ///
    /// # Returns
    /// Validated (and possibly adjusted) encoding hints, or an error for invalid values.
    fn validate_encoding_hints(
        hints: &EncodingHints,
        image_props: &ImageProperties,
    ) -> Result<EncodingHints, CodecError> {
        let ic_trimmed = hints.ic.trim();
        let is_j2k = ic_trimmed == "C8" || ic_trimmed == "CD";

        // Validate IMODE
        let valid_imodes = ["B", "P", "R", "S"];
        if !valid_imodes.contains(&hints.imode.as_str()) {
            return Err(CodecError::InvalidFormat(format!(
                "Invalid IMODE value '{}': must be B, P, R, or S",
                hints.imode
            )));
        }

        // BPJ2K01.20: IMODE must be "B" for JPEG 2000 images
        if is_j2k && hints.imode != "B" {
            return Err(CodecError::InvalidFormat(format!(
                "JPEG 2000 images (IC={}) must have IMODE=B, got '{}' (BPJ2K01.20 requirement)",
                ic_trimmed, hints.imode
            )));
        }

        // BPJ2K01.20: NBPP must be 1-38 for JPEG 2000 images
        if is_j2k {
            if image_props.nbpp < 1 || image_props.nbpp > 38 {
                return Err(CodecError::InvalidFormat(format!(
                    "JPEG 2000 images (IC={}) must have NBPP in range [1, 38], got {} (BPJ2K01.20 requirement)",
                    ic_trimmed, image_props.nbpp
                )));
            }

            // BPJ2K01.20: ABPP must equal NBPP for JPEG 2000 images
            if image_props.abpp != image_props.nbpp {
                return Err(CodecError::InvalidFormat(format!(
                    "JPEG 2000 images (IC={}) must have ABPP equal to NBPP, got ABPP={} and NBPP={} (BPJ2K01.20 requirement)",
                    ic_trimmed, image_props.abpp, image_props.nbpp
                )));
            }
        }

        // JPEG DCT specific validation (IC=C3, M3, I1)
        let is_jpeg = ic_trimmed == "C3" || ic_trimmed == "M3" || ic_trimmed == "I1";
        if is_jpeg {
            // JPEG only supports 8-bit pixels (12-bit is not supported due to libjpeg-turbo limitations)
            if image_props.nbpp != 8 {
                return Err(CodecError::InvalidFormat(format!(
                    "JPEG DCT images (IC={}) only support 8-bit pixels, got {} bits. \
                     Consider using JPEG 2000 (IC=C8) or uncompressed format (IC=NC) for other bit depths.",
                    ic_trimmed, image_props.nbpp
                )));
            }

            // I1 (Downsampled JPEG) has dimension constraints
            if ic_trimmed == "I1" && (image_props.nrows > 2048 || image_props.ncols > 2048) {
                return Err(CodecError::InvalidFormat(format!(
                    "IC=I1 (Downsampled JPEG) requires dimensions ≤2048×2048, got {}×{}",
                    image_props.ncols, image_props.nrows
                )));
            }

            // JPEG DCT defines IMODE B, P and S (JBP §5.13.2.32, MIL-STD-188-198A);
            // multi-band layouts are checked below.
            if hints.imode == "R" {
                return Err(CodecError::InvalidFormat(format!(
                    "JPEG DCT images (IC={}) do not support IMODE=R (row interleaved). \
                     Use IMODE=B (block), IMODE=P (pixel), or IMODE=S (sequential).",
                    ic_trimmed
                )));
            }
        }

        let mut adjusted = hints.clone();

        // Allow NPPBH/NPPBV values > 8192 when they represent a single-block layout
        // (block width >= image width). The subheader will encode these as NPPBH=0000
        // per MIL-STD-2500C section 5.4.2.2. Clamp to image dimensions so the encoder
        // allocates correctly.
        if adjusted.nppbh >= image_props.ncols {
            adjusted.nppbh = image_props.ncols;
        }
        if adjusted.nppbv >= image_props.nrows {
            adjusted.nppbv = image_props.nrows;
        }

        // Validate NPPBH range: must be 1–8192 unless it equals ncols (single-block)
        let is_single_block_h = adjusted.nppbh == image_props.ncols;
        if !is_single_block_h && adjusted.nppbh > 8192 {
            return Err(CodecError::InvalidFormat(format!(
                "Invalid NPPBH value '{}': must be between 1 and 8192, or equal to \
                 image width for single-block encoding",
                hints.nppbh
            )));
        }

        // Validate NPPBV range: must be 1–8192 unless it equals nrows (single-block)
        let is_single_block_v = adjusted.nppbv == image_props.nrows;
        if !is_single_block_v && adjusted.nppbv > 8192 {
            return Err(CodecError::InvalidFormat(format!(
                "Invalid NPPBV value '{}': must be between 1 and 8192, or equal to \
                 image height for single-block encoding",
                hints.nppbv
            )));
        }

        // For JPEG 2000, force IMODE to "B" if not already set
        if is_j2k {
            adjusted.imode = "B".to_string();
        }

        if is_jpeg {
            Self::validate_jpeg_band_layout(ic_trimmed, &adjusted, image_props)?;
        }

        // JPEG DCT: COMRAT is the XX.Y table code of JBP Table 5.13-6, not a
        // quality. Keep a code whose default tables apply to the image and code
        // the streams with them; otherwise use libjpeg's tables at JPEG_QUALITY
        // and record custom tables, XX.0.
        if is_jpeg {
            let (comrat, tables) = JpegComrat::for_write(
                adjusted.comrat.as_deref(),
                image_props.nbands,
                image_props.nbpp,
                adjusted.jpeg_quality.unwrap_or(DEFAULT_JPEG_QUALITY),
            );
            adjusted.comrat = Some(comrat.to_string());
            adjusted.jpeg_tables = Some(tables);
        }

        Ok(adjusted)
    }

    /// Rejects the JPEG DCT band layouts MIL-STD-188-198A does not define.
    ///
    /// A JPEG frame has one or three components (Table IV), so under IMODE B and
    /// P a block holds one band, or three bands in one frame: interleaved for P,
    /// one scan per band for B (§5.2.3.3.1.3). IMODE=S, one stream per band of
    /// each block, is for images with several bands and several blocks;
    /// otherwise IMODE is B or P (§5.2.3.3.2.2).
    fn validate_jpeg_band_layout(
        ic: &str,
        hints: &EncodingHints,
        props: &ImageProperties,
    ) -> Result<(), CodecError> {
        let nbands = props.nbands;
        match hints.imode.as_str() {
            "B" | "P" if nbands != 1 && nbands != 3 => Err(CodecError::InvalidFormat(format!(
                "JPEG DCT images (IC={ic}) with IMODE={} hold 1 or 3 bands in a block's \
                 frame (MIL-STD-188-198A §5.2.3.3.1.3), got {nbands}. Use IMODE=S with \
                 more than one block, or another compression (e.g. IC=C8 or NC).",
                hints.imode
            ))),
            "S" if nbands == 1 => Err(CodecError::InvalidFormat(format!(
                "JPEG DCT images (IC={ic}) with IMODE=S must have more than one band \
                 (MIL-STD-188-198A §5.2.3.3.2.2); use IMODE=B for a single band."
            ))),
            "S" => {
                // NPPBH/NPPBV 0: one block spans the image.
                let full = |n: u32, dim: u32| if n == 0 { dim.max(1) } else { n };
                let (nppbh, nppbv) = (
                    full(hints.nppbh, props.ncols),
                    full(hints.nppbv, props.nrows),
                );
                let blocks = props.ncols.div_ceil(nppbh) * props.nrows.div_ceil(nppbv);
                if blocks > 1 {
                    Ok(())
                } else {
                    Err(CodecError::InvalidFormat(format!(
                        "JPEG DCT images (IC={ic}) with IMODE=S must have more than one \
                         block (MIL-STD-188-198A §5.2.3.3.2.2); this {}x{} image is one \
                         {}x{} block. Use smaller blocks{}.",
                        props.ncols,
                        props.nrows,
                        nppbh,
                        nppbv,
                        if nbands == 3 { ", or IMODE=B or P" } else { "" }
                    )))
                }
            }
            _ => Ok(()),
        }
    }

    /// What each JPEG stream's APP6 segment records about the image
    /// (MIL-STD-188-198A Table XV).
    #[cfg(feature = "jpeg")]
    fn jpeg_image_info(
        props: &ImageProperties,
        hints: &EncodingHints,
        imode: InterleaveMode,
    ) -> crate::jbp::image::jpeg_encoder::JpegImageInfo {
        crate::jbp::image::jpeg_encoder::JpegImageInfo::new(
            imode,
            props.nbands,
            &props.irep,
            props.abpp,
            props.ncols.div_ceil(hints.nppbh),
            props.nrows.div_ceil(hints.nppbv),
        )
    }

    /// Convert PixelType to PVTYPE string.
    fn pixel_type_to_pvtype(pixel_type: crate::types::PixelType) -> String {
        use crate::types::PixelType;
        match pixel_type {
            PixelType::UInt8 | PixelType::UInt16 | PixelType::UInt32 => "INT".to_string(),
            PixelType::Int8 | PixelType::Int16 | PixelType::Int32 => "SI".to_string(),
            PixelType::Float32 | PixelType::Float64 => "R".to_string(),
            // JBP Table 5.13-1: PVTYPE = C, complex (NBPP = 64: two 32-bit floats).
            PixelType::Complex64 => "C".to_string(),
        }
    }

    /// Encode a masked JPEG DCT image (IC=M3) with IMODE=S and more than one band.
    ///
    /// One JPEG stream per block per band, each holding only that band
    /// (MIL-STD-188-198A §4.15.2), with its own mask record, band-major (JBP
    /// §5.13.4.6). The streams are laid out in the same order: every block of band
    /// 0, then band 1, and so on (MIL-STD-188-198A §5.2.3.3.2.2). Returns the mask
    /// table followed by the streams.
    #[cfg_attr(not(feature = "jpeg"), allow(unused_variables, unused_mut))]
    fn encode_masked_jpeg_band_sequential(
        assembler: &TileAssembler<'_>,
        provided_blocks: &HashSet<(u32, u32)>,
        mut mask: crate::jbp::image::ImageDataMask,
        hints: &EncodingHints,
        props: &ImageProperties,
    ) -> Result<Vec<u8>, CodecError> {
        #[cfg(not(feature = "jpeg"))]
        return Err(CodecError::Unsupported(
            "JPEG DCT compression (IC=M3) requires the 'jpeg' feature to be enabled.".into(),
        ));

        #[cfg(feature = "jpeg")]
        {
            let (grid_rows, grid_cols) = assembler.output_grid_size();
            let nbands = props.nbands as usize;
            let blocks_per_band = (grid_rows * grid_cols) as usize;
            let mut band_streams: Vec<Vec<(usize, Vec<u8>)>> = vec![Vec::new(); nbands];
            let jpeg_image = Self::jpeg_image_info(props, hints, InterleaveMode::S);

            for block_row in 0..grid_rows {
                for block_col in 0..grid_cols {
                    if !provided_blocks.contains(&(block_row, block_col)) {
                        continue;
                    }
                    let block_index = (block_row * grid_cols + block_col) as usize;
                    let tile = assembler.get_output_tile(block_row, block_col)?;
                    let tile_data = tile.as_bytes()?;
                    let [_, rows, cols] = tile.block_shape();
                    let plane = tile_data.len() / nbands;

                    for (band, streams) in band_streams.iter_mut().enumerate() {
                        // A one-band, one-block encoder whose image is this tile and
                        // whose block is the nominal size: every stream is a full
                        // NPPBV x NPPBH JPEG, an edge tile filled out to it
                        // (JBP-2021.2-063/064).
                        let mut block_encoder = create_block_encoder(
                            "C3",
                            rows,
                            cols,
                            1,
                            props.nbpp as u8,
                            false,
                            InterleaveMode::B,
                            hints.nppbh,
                            hints.nppbv,
                            None, // No J2K hints for JPEG
                            hints.jpeg_tables,
                            Some(&jpeg_image),
                        )?;
                        block_encoder.encode_block(
                            0,
                            0,
                            &tile_data[band * plane..(band + 1) * plane],
                            [1, rows, cols],
                        )?;
                        streams.push((block_index, block_encoder.finalize()?));
                    }
                }
            }

            // Masked blocks already have EMPTY_BLOCK_OFFSET from from_provided_blocks.
            let mut encoded_data = Vec::new();
            for (band, streams) in band_streams.into_iter().enumerate() {
                for (block_index, stream) in streams {
                    mask.block_offsets[band * blocks_per_band + block_index] =
                        encoded_data.len() as u32;
                    encoded_data.extend_from_slice(&stream);
                }
            }

            let mask_bytes = mask.to_bytes();
            let mut result = Vec::with_capacity(mask_bytes.len() + encoded_data.len());
            result.extend_from_slice(&mask_bytes);
            result.extend_from_slice(&encoded_data);
            Ok(result)
        }
    }

    /// Encode image data using BlockEncoder and TileAssembler.
    ///
    /// This method uses the block-based encoding architecture to convert image data
    /// from the source ImageAssetProvider to the target IMODE format. It supports
    /// different input and output tile sizes through the TileAssembler.
    ///
    /// # Arguments
    /// * `provider` - The ImageAssetProvider to read tiles from
    /// * `hints` - Encoding hints specifying IMODE, IC, and block sizes
    /// * `props` - Image properties (dimensions, bands, bit depth)
    ///
    /// # Returns
    /// The encoded image data ready for writing to the NITF file.
    ///
    /// # Errors
    /// Returns an error if encoding fails or if the compression type is unsupported.
    /// Returns MissingBlocks error if non-masked IC is used with sparse data.
    // Without `jpeg` the masked-JPEG branch returns `Unsupported` before using its locals.
    #[cfg_attr(
        not(feature = "jpeg"),
        allow(unused_variables, unused_mut, unreachable_code)
    )]
    fn encode_image_with_block_encoder(
        provider: &dyn ImageAssetProvider,
        hints: &EncodingHints,
        props: &ImageProperties,
    ) -> Result<Vec<u8>, CodecError> {
        use crate::jbp::image::encoder::BlockEncoder;
        use crate::jbp::image::nc_encoder::UncompressedBlockEncoder;
        use crate::jbp::image::{is_masked_ic, unmask_ic, ImageDataMask};

        // Parse IMODE from hints
        let imode = InterleaveMode::from_char(hints.imode.chars().next().unwrap_or('B'))?;

        // Validate blocks against IC value and get provided blocks
        let provided_blocks = Self::validate_blocks_for_ic(provider, &hints.ic)?;

        // Determine if this is a masked image
        let is_masked = is_masked_ic(&hints.ic);

        // For masked images, use the underlying compression type for encoding
        let encoding_ic = if is_masked {
            unmask_ic(&hints.ic).to_string()
        } else {
            hints.ic.clone()
        };

        // Determine if pixel values are signed
        let is_signed = props.pvtype == "SI";

        // Complex (PVTYPE=C) pixels are two big-endian f32s, real then imaginary
        // (MIL-STD-2500C Table A-3, PVTYPE), so they byte-swap in 4-byte units
        // rather than as one 8-byte value.
        let is_complex = provider.pixel_value_type() == crate::types::PixelType::Complex64;

        // Masked images (NM, M8, MD, M3) are encoded block by block with one-block
        // encoders below, so we don't need the initial multi-tile encoder. Skip
        // creating it to avoid issues with decomposition levels vs image dimensions
        // (and a whole-image buffer for NM).
        let is_masked_per_block = is_masked
            && (encoding_ic == "NC"
                || encoding_ic == "C8"
                || encoding_ic == "CD"
                || encoding_ic == "C3");

        // What each JPEG stream's APP6 segment records about the image.
        #[cfg(feature = "jpeg")]
        let jpeg_image = Some(Self::jpeg_image_info(props, hints, imode));
        #[cfg(not(feature = "jpeg"))]
        let jpeg_image: Option<()> = None;

        // Create the block encoder based on IC code (use underlying compression for masked)
        // Skip for masked images encoded per block - we'll create per-block encoders later
        #[cfg(feature = "jpeg2000")]
        let encoder: Option<Box<dyn crate::jbp::image::encoder::BlockEncoder>> =
            if is_masked_per_block {
                None
            } else {
                Some(create_block_encoder(
                    &encoding_ic,
                    props.nrows,
                    props.ncols,
                    props.nbands,
                    props.nbpp as u8,
                    is_signed,
                    imode,
                    hints.nppbh,
                    hints.nppbv,
                    hints.j2k_hints.as_ref(),
                    hints.jpeg_tables,
                    jpeg_image.as_ref(),
                )?)
            };

        #[cfg(not(feature = "jpeg2000"))]
        let encoder: Option<Box<dyn crate::jbp::image::encoder::BlockEncoder>> =
            if is_masked_per_block {
                None
            } else {
                Some(create_block_encoder(
                    &encoding_ic,
                    props.nrows,
                    props.ncols,
                    props.nbands,
                    props.nbpp as u8,
                    is_signed,
                    imode,
                    hints.nppbh,
                    hints.nppbv,
                    None,
                    hints.jpeg_tables,
                    jpeg_image.as_ref(),
                )?)
            };

        // Create tile assembler to read source tiles and produce output tiles
        let assembler = TileAssembler::new(provider, hints.nppbh, hints.nppbv);
        let (grid_rows, grid_cols) = assembler.output_grid_size();

        if is_masked {
            // For masked images, generate mask table and encode only provided blocks
            // Blocks are stored sequentially (not at calculated positions) and the
            // mask table contains offsets to each block's data.

            // Create initial mask with placeholder offsets
            let mut mask = ImageDataMask::from_provided_blocks(
                &provided_blocks,
                grid_cols, // num_blocks_per_row = grid_cols
                grid_rows, // num_blocks_per_col = grid_rows
                props.nbands,
                imode,
            );

            // For uncompressed masked images (NM), we encode blocks sequentially
            // and track offsets. For compressed masked images (M8, M3, etc.), we use
            // the encoder which handles its own offset tracking.
            if encoding_ic == "NC" {
                // Uncompressed masked image: encode blocks sequentially
                drop(encoder);
                let mut encoded_data = Vec::new();

                for block_row in 0..grid_rows {
                    for block_col in 0..grid_cols {
                        let block_index = (block_row * grid_cols + block_col) as usize;

                        if provided_blocks.contains(&(block_row, block_col)) {
                            let tile = assembler.get_output_tile(block_row, block_col)?;
                            let shape = tile.block_shape();

                            // Once the mask gives its offset, an NM block is stored
                            // exactly like an NC block: a full NPPBH x NPPBV block
                            // filled on the right and at the bottom
                            // (JBP-2021.2-063/064), bit-packed for sub-byte NBPP
                            // (JBP-2021.2-067), big-endian (JBP-2021.2-013). A
                            // one-block NC encoder whose image is this tile and whose
                            // block is the nominal size writes exactly that.
                            let mut block_encoder = UncompressedBlockEncoder::new(
                                shape[1],
                                shape[2],
                                props.nbands,
                                props.nbpp as u8,
                                imode,
                                hints.nppbh,
                                hints.nppbv,
                            );
                            let tile_data = tile.as_bytes()?;
                            if is_complex {
                                // As on the unmasked path: the block encoder swaps
                                // 8-byte pixels whole, so pre-swap the f32 halves.
                                let mut fixed = tile_data.to_vec();
                                crate::jbp::image::decoder::swap_complex_halves(&mut fixed);
                                block_encoder.encode_block(0, 0, &fixed, shape)?;
                            } else {
                                block_encoder.encode_block(0, 0, tile_data, shape)?;
                            }
                            let block = Box::new(block_encoder).finalize()?;

                            // Record the offset where this block starts. Under IMODE=S
                            // every band has its own record, band-major (JBP §5.13.4.6);
                            // the block's bands are written as consecutive full planes.
                            let block_start = encoded_data.len() as u32;
                            if imode == InterleaveMode::S {
                                let blocks_per_band = (grid_rows * grid_cols) as usize;
                                let plane = block.len() / props.nbands as usize;
                                for band in 0..props.nbands as usize {
                                    mask.block_offsets[band * blocks_per_band + block_index] =
                                        block_start + (band * plane) as u32;
                                }
                            } else {
                                mask.block_offsets[block_index] = block_start;
                            }

                            encoded_data.extend_from_slice(&block);
                        }
                        // Masked blocks already have EMPTY_BLOCK_OFFSET from from_provided_blocks
                    }
                }

                // Serialize mask with updated offsets
                let mask_bytes = mask.to_bytes();

                // Combine mask table and encoded data
                let mut result = Vec::with_capacity(mask_bytes.len() + encoded_data.len());
                result.extend_from_slice(&mask_bytes);
                result.extend_from_slice(&encoded_data);

                Ok(result)
            } else if encoding_ic == "C3" && imode == InterleaveMode::S && props.nbands > 1 {
                drop(encoder);
                Self::encode_masked_jpeg_band_sequential(
                    &assembler,
                    &provided_blocks,
                    mask,
                    hints,
                    props,
                )
            } else if encoding_ic == "C3" {
                // Masked JPEG DCT image (M3): encode each block as a separate JPEG stream.
                // The decoder expects each block to be a standalone JPEG stream.
                //
                // We create a new single-block encoder for each block, encode it, and
                // concatenate the streams while tracking offsets.

                // Drop the encoder if it exists (it shouldn't for masked images)
                drop(encoder);

                let mut encoded_data = Vec::new();

                for block_row in 0..grid_rows {
                    for block_col in 0..grid_cols {
                        let block_index = (block_row * grid_cols + block_col) as usize;

                        if provided_blocks.contains(&(block_row, block_col)) {
                            // Record the offset where this block's JPEG stream starts
                            mask.block_offsets[block_index] = encoded_data.len() as u32;

                            // Get the tile data
                            let tile = assembler.get_output_tile(block_row, block_col)?;
                            let tile_data = tile.as_bytes()?;
                            let shape = tile.block_shape();

                            // Every block is a full NPPBV x NPPBH JPEG
                            // (JBP-2021.2-063/064). A one-block encoder whose image
                            // is this tile and whose block is the nominal size fills
                            // a clipped edge tile out to the full block.
                            #[cfg(feature = "jpeg")]
                            let mut block_encoder = create_block_encoder(
                                &encoding_ic,
                                shape[1],
                                shape[2],
                                props.nbands,
                                props.nbpp as u8,
                                is_signed,
                                imode,
                                hints.nppbh,
                                hints.nppbv,
                                None, // No J2K hints for JPEG
                                hints.jpeg_tables,
                                jpeg_image.as_ref(),
                            )?;

                            #[cfg(not(feature = "jpeg"))]
                            return Err(CodecError::Unsupported(
                                "JPEG DCT compression (IC=M3) requires the 'jpeg' feature to be enabled.".into()
                            ));

                            #[cfg(feature = "jpeg")]
                            {
                                // Encode the single block (tile 0,0 in this single-tile image)
                                block_encoder.encode_block(0, 0, tile_data, shape)?;

                                // Finalize to get the JPEG stream for this block
                                let block_jpeg = block_encoder.finalize()?;

                                // Append the JPEG stream
                                encoded_data.extend_from_slice(&block_jpeg);
                            }
                        }
                        // Masked blocks already have EMPTY_BLOCK_OFFSET from from_provided_blocks
                    }
                }

                // Serialize mask with updated offsets
                let mask_bytes = mask.to_bytes();

                // Combine mask table and encoded data
                let mut result = Vec::with_capacity(mask_bytes.len() + encoded_data.len());
                result.extend_from_slice(&mask_bytes);
                result.extend_from_slice(&encoded_data);

                Ok(result)
            } else {
                // Compressed masked image (M8, MD, etc.): encode each block as a
                // separate single-tile J2K codestream. The decoder expects each
                // block to be a standalone codestream starting with SOC marker.
                //
                // We don't use the multi-tile encoder here. Instead, we create
                // a new single-tile encoder for each block, encode it, and
                // concatenate the codestreams while tracking offsets.

                // encoder is None for masked J2K, so nothing to drop
                drop(encoder);

                let mut encoded_data = Vec::new();

                for block_row in 0..grid_rows {
                    for block_col in 0..grid_cols {
                        let block_index = (block_row * grid_cols + block_col) as usize;

                        if provided_blocks.contains(&(block_row, block_col)) {
                            // Record the offset where this block's codestream starts
                            mask.block_offsets[block_index] = encoded_data.len() as u32;

                            // Get the tile data
                            let tile = assembler.get_output_tile(block_row, block_col)?;
                            let tile_data = tile.as_bytes()?;
                            let shape = tile.block_shape();

                            // Create a single-tile encoder for this block
                            // The tile dimensions are the actual block dimensions
                            let block_height = shape[1];
                            let block_width = shape[2];

                            // For masked J2K, we need to calculate safe decomposition levels
                            // based on the actual block dimensions, not the nominal block size.
                            // This is especially important for partial blocks at image edges.
                            //
                            // OpenJPEG requires: min_dim >= 2^decomposition_levels
                            // So: decomposition_levels <= floor(log2(min_dim))
                            #[cfg(feature = "jpeg2000")]
                            let block_hints = {
                                use crate::j2k::comrat::J2KEncodingHints;

                                let min_dim = block_height.min(block_width);
                                // Calculate safe decomposition levels based on OpenJPEG's requirement:
                                // min_dim >= 2^decomposition_levels
                                // Therefore: decomposition_levels <= floor(log2(min_dim))
                                let safe_levels = if min_dim <= 1 {
                                    0 // 1-pixel blocks can only have 0 decomposition levels
                                } else {
                                    // floor(log2(min_dim)) gives max safe levels
                                    // Cap at 5 for reasonable compression
                                    ((min_dim as f64).log2().floor() as u8).min(5)
                                };

                                // Create hints based on existing hints or defaults, but always
                                // with safe decomposition levels for this block
                                let base_hints = hints.j2k_hints.clone().unwrap_or_default();
                                let final_levels = safe_levels.min(base_hints.decomposition_levels);

                                Some(J2KEncodingHints {
                                    decomposition_levels: final_levels,
                                    ..base_hints
                                })
                            };

                            #[cfg(feature = "jpeg2000")]
                            let mut block_encoder = create_block_encoder(
                                &encoding_ic,
                                block_height, // Single tile = block dimensions
                                block_width,
                                props.nbands,
                                props.nbpp as u8,
                                is_signed,
                                imode,
                                block_width, // Tile size = full block (single tile)
                                block_height,
                                block_hints.as_ref(),
                                hints.jpeg_tables,
                                None,
                            )?;

                            #[cfg(not(feature = "jpeg2000"))]
                            let mut block_encoder = create_block_encoder(
                                &encoding_ic,
                                block_height,
                                block_width,
                                props.nbands,
                                props.nbpp as u8,
                                is_signed,
                                imode,
                                block_width,
                                block_height,
                                None,
                                hints.jpeg_tables,
                                None,
                            )?;

                            // Encode the single block (tile 0,0 in this single-tile image)
                            block_encoder.encode_block(0, 0, tile_data, shape)?;

                            // Finalize to get the codestream for this block
                            let block_codestream = block_encoder.finalize()?;

                            // Append the codestream
                            encoded_data.extend_from_slice(&block_codestream);
                        }
                        // Masked blocks already have EMPTY_BLOCK_OFFSET from from_provided_blocks
                    }
                }

                // Serialize mask with updated offsets
                let mask_bytes = mask.to_bytes();

                // Combine mask table and encoded data
                let mut result = Vec::with_capacity(mask_bytes.len() + encoded_data.len());
                result.extend_from_slice(&mask_bytes);
                result.extend_from_slice(&encoded_data);

                Ok(result)
            }
        } else {
            // For non-masked images, encode all blocks
            // encoder is always Some for non-masked images
            let mut encoder = encoder.expect("encoder should be Some for non-masked images");
            for block_row in 0..grid_rows {
                for block_col in 0..grid_cols {
                    let tile = assembler.get_output_tile(block_row, block_col)?;
                    let tile_data = tile.as_bytes()?;
                    let shape = tile.block_shape();
                    if is_complex {
                        // Block encoders swap 8-byte pixels whole; pre-swapping each
                        // pixel's f32 halves makes that two independent 4-byte swaps.
                        let mut fixed = tile_data.to_vec();
                        crate::jbp::image::decoder::swap_complex_halves(&mut fixed);
                        encoder.encode_block(block_row, block_col, &fixed, shape)?;
                    } else {
                        encoder.encode_block(block_row, block_col, tile_data, shape)?;
                    }
                }
            }

            // Finalize and return encoded data
            encoder.finalize()
        }
    }

    /// Create an image subheader with TRE data.
    ///
    /// # Arguments
    /// * `asset` - The queued asset
    /// * `tre_bytes` - Serialized TRE envelope bytes to include in UDID field
    /// * `overflow` - Optional overflow data (used to determine if UDOFL should be set)
    /// * `hints` - Encoding hints for IMODE, IC, block sizes
    ///
    /// # Returns
    /// The subheader bytes and, when there is overflow, the byte offset of the
    /// `???` UDOFL placeholder for [`Self::patch_overflow_index`].
    fn create_image_subheader_with_tres(
        &self,
        asset: &QueuedAsset,
        tre_bytes: &[u8],
        overflow: Option<&OverflowTreData>,
        hints: &EncodingHints,
        display_level: u16,
    ) -> Result<(Vec<u8>, Option<usize>), CodecError> {
        // Extract image properties from the asset provider
        let props = Self::extract_image_properties(asset);

        // Get metadata for user-settable fields
        let metadata = asset.provider.metadata();
        let metadata_dict = metadata.entries(None);

        // Helper to get a metadata text field (or its default) as field bytes
        let get_field = |key: &str, default: &str, size: usize| {
            get_metadata_field(&metadata_dict, key, default, size)
        };

        let mut subheader = Vec::new();

        // IM (2) - File Part Type
        subheader.extend_from_slice(b"IM");
        // IID1 (10) - Image Identifier 1 (use metadata if provided, else asset.key)
        let iid1_default = asset.key.as_str();
        let iid1 = get_field("IID1", iid1_default, 10)?;
        subheader.extend_from_slice(&iid1);
        // IDATIM (14) - Image Date and Time
        let idatim = get_field("IDATIM", "", 14)?;
        subheader.extend_from_slice(&idatim);
        // TGTID (17) - Target Identifier
        let tgtid = get_field("TGTID", "", 17)?;
        subheader.extend_from_slice(&tgtid);
        // IID2 (80) - Image Identifier 2 (use metadata if provided, else asset.title)
        let iid2_default = asset.title.as_str();
        let iid2 = get_field("IID2", iid2_default, 80)?;
        subheader.extend_from_slice(&iid2);
        // ISCLAS through ISCTLN — security classification block
        write_security_fields(&mut subheader, &metadata_dict, "IS")?;
        // ENCRYP (1) - Encryption
        subheader.extend_from_slice(b"0");
        // ISORCE (42) - Image Source (use metadata if provided)
        let isorce = get_field("ISORCE", "", 42)?;
        subheader.extend_from_slice(&isorce);
        // NROWS (8) - Number of Significant Rows
        subheader.extend_from_slice(format!("{:08}", props.nrows).as_bytes());
        // NCOLS (8) - Number of Significant Columns
        subheader.extend_from_slice(format!("{:08}", props.ncols).as_bytes());
        // PVTYPE (3) - Pixel Value Type
        subheader.extend_from_slice(format!("{:3}", props.pvtype).as_bytes());
        // IREP (8) - Image Representation
        subheader.extend_from_slice(format!("{:8}", props.irep).as_bytes());
        // ICAT (8) - Image Category
        let icat = get_field("ICAT", "VIS", 8)?;
        subheader.extend_from_slice(&icat);
        // ABPP (2) - Actual Bits Per Pixel
        subheader.extend_from_slice(format!("{:02}", props.abpp).as_bytes());
        // PJUST (1) - Pixel Justification
        subheader.extend_from_slice(b"R");
        // ICORDS (1) - Image Coordinate Representation
        let icords = get_field("ICORDS", "", 1)?;
        subheader.extend_from_slice(&icords);
        // IGEOLO (60) - Image Geographic Location (conditional on ICORDS)
        // Present when ICORDS is not blank/empty
        if icords != b" " {
            let igeolo = get_field("IGEOLO", "", 60)?;
            subheader.extend_from_slice(&igeolo);
        }
        // NICOM (1) - Number of Image Comments, then ICOMn (80 each, ECS-A).
        // The count is derived from the ICOM list, at most 9 (JBP Table 5.13-1).
        let comments = get_metadata_text_list(&metadata_dict, "ICOM", 9)?;
        subheader.extend_from_slice(comments.len().to_string().as_bytes());
        for (n, comment) in comments.iter().enumerate() {
            subheader.extend_from_slice(&text_field(comment, 80, &format!("ICOM{}", n + 1))?);
        }
        // IC (2) - Image Compression (from encoding hints)
        subheader.extend_from_slice(format!("{:2}", hints.ic).as_bytes());

        // COMRAT (4) - Compression Rate Code (only for compressed images)
        // Present when IC is not NC or NM
        let ic_trimmed = hints.ic.trim();
        if ic_trimmed != "NC" && ic_trimmed != "NM" {
            // Priority: user-supplied COMRAT → generated from J2K hints → default
            let comrat = if let Some(ref comrat_str) = hints.comrat {
                // Use user-supplied COMRAT directly, ensure it's 4 characters
                format!("{:4}", comrat_str)
            } else if let Some(ref j2k_hints) = hints.j2k_hints {
                crate::j2k::comrat::generate_comrat(j2k_hints)
            } else {
                // Default to numerically lossless for J2K
                if ic_trimmed == "C8" || ic_trimmed == "CD" {
                    "N1.0".to_string()
                } else {
                    "    ".to_string()
                }
            };
            subheader.extend_from_slice(comrat.as_bytes());
        }

        // NBANDS (1) or XBANDS (5) - Number of Bands
        // If nbands > 9, use XBANDS format (NBANDS=0, then XBANDS field)
        if props.nbands > 9 {
            subheader.extend_from_slice(b"0");
            subheader.extend_from_slice(format!("{:05}", props.nbands).as_bytes());
        } else {
            subheader.extend_from_slice(format!("{}", props.nbands).as_bytes());
        }

        // Band info for each band
        let irep = props.irep.trim();
        let (luts, _) = Self::band_luts(&metadata_dict, irep, props.nbands, &props.pvtype);
        let (bands, _) =
            Self::band_representations(&metadata_dict, irep, props.nbands, &lut_counts(&luts));
        for (band, ((irepband, isubcat), luts)) in bands.iter().zip(&luts).enumerate() {
            // IREPBAND (2) - Band Representation
            subheader.extend_from_slice(&text_field(irepband, 2, "IREPBAND")?);
            // ISUBCAT (6) - Band Subcategory
            let name = format!("ISUBCAT{}", band + 1);
            subheader.extend_from_slice(&text_field(isubcat, 6, &name)?);
            // IFC (1) - Band Image Filter Condition
            subheader.extend_from_slice(b"N");
            // IMFLT (3) - Band Standard Image Filter Code
            subheader.extend_from_slice(&[b' '; 3]);
            // NLUTSn (1), then NELUTn (5) and LUTDn1..LUTDnm when there are
            // LUTs (JBP §5.13.2.28 to §5.13.2.30, MIL-STD-2500C Table A-3).
            match luts {
                None => subheader.push(b'0'),
                Some(luts) => {
                    subheader.extend_from_slice(luts.len().to_string().as_bytes());
                    subheader.extend_from_slice(format!("{:05}", luts[0].len()).as_bytes());
                    for lut in luts {
                        subheader.extend_from_slice(lut);
                    }
                }
            }
        }

        // ISYNC (1) - Image Sync Code
        subheader.extend_from_slice(b"0");
        // IMODE (1) - Image Mode (from encoding hints)
        subheader.extend_from_slice(hints.imode.as_bytes());

        // Calculate blocking parameters and apply NPPBH=0000 encoding for
        // single-block layouts per MIL-STD-2500C section 5.4.2.2
        let nbpr = props.ncols.div_ceil(hints.nppbh);
        let nbpc = props.nrows.div_ceil(hints.nppbv);
        let serial_nppbh = if nbpr == 1 && hints.nppbh == props.ncols {
            0
        } else {
            hints.nppbh
        };
        let serial_nppbv = if nbpc == 1 && hints.nppbv == props.nrows {
            0
        } else {
            hints.nppbv
        };

        // NBPR (4) - Number of Blocks Per Row
        subheader.extend_from_slice(format!("{:04}", nbpr).as_bytes());
        // NBPC (4) - Number of Blocks Per Column
        subheader.extend_from_slice(format!("{:04}", nbpc).as_bytes());
        // NPPBH (4) - Number of Pixels Per Block Horizontal
        subheader.extend_from_slice(format!("{:04}", serial_nppbh).as_bytes());
        // NPPBV (4) - Number of Pixels Per Block Vertical
        subheader.extend_from_slice(format!("{:04}", serial_nppbv).as_bytes());
        // NBPP (2) - Number of Bits Per Pixel
        subheader.extend_from_slice(format!("{:02}", props.nbpp).as_bytes());
        // IDLVL (3) - Image Display Level, resolved across all segments
        subheader.extend_from_slice(format!("{display_level:03}").as_bytes());
        // IALVL (3) - Image Attachment Level
        subheader.extend_from_slice(&attachment_level_field(&metadata_dict, "IALVL")?);
        // ILOC (10) - Image Location (RRRRRCCCCC, relative to the attached segment)
        let iloc = get_field("ILOC", "0000000000", 10)?;
        subheader.extend_from_slice(&iloc);
        // IMAG (4) - Image Magnification
        subheader.extend_from_slice(b"1.0 ");

        // UDIDL (5) - User Defined Image Data Length
        // UDID contains TRE data. If UDIDL > 0, it includes UDOFL (3 bytes) + UDID data.
        // UDIDL is 00000 only when there are no TREs at all: with overflow but
        // nothing inline it is 00003, because UDOFL must still point at the DES
        // (MIL-STD-2500C Table A-3: 00000 or 00003 to 99999; UDOFL is omitted
        // only when UDIDL is 00000).
        let mut index_offset = None;
        if tre_bytes.is_empty() && overflow.is_none() {
            subheader.extend_from_slice(b"00000");
        } else {
            // UDIDL = 3 (UDOFL) + TRE bytes length
            let udidl = 3 + tre_bytes.len();
            subheader.extend_from_slice(format!("{:05}", udidl).as_bytes());
            // UDOFL (3) - User Defined Overflow
            // If there's overflow, write a "???" placeholder and record its
            // offset; the DES index is written there once it is known.
            // Otherwise, "000" for no overflow.
            if overflow.is_some() {
                index_offset = Some(subheader.len());
                subheader.extend_from_slice(b"???");
            } else {
                subheader.extend_from_slice(b"000");
            }
            // UDID - User Defined Image Data (TRE envelopes)
            subheader.extend_from_slice(tre_bytes);
        }

        // IXSHDL (5) - Image Extended Subheader Data Length
        // For now, we don't use IXSHD (extended subheader), only UDID
        subheader.extend_from_slice(b"00000");

        // LISHn is six digits, 000439 to 999998 (MIL-STD-2500C Table A-1). Band
        // LUTs (up to 3 x 65536 bytes a band) can pass it; a longer subheader
        // cannot be described in the file header.
        if subheader.len() > MAX_LISH {
            return Err(CodecError::InvalidFormat(format!(
                "Image subheader of {} bytes exceeds the LISH maximum of {MAX_LISH} bytes; \
                 remove band LUTs (LUT_DATA) or bands",
                subheader.len()
            )));
        }

        Ok((subheader, index_offset))
    }

    /// Write the 1-based overflow DES index over the `???` placeholder at
    /// `offset`, the position recorded when the subheader was built.
    ///
    /// The position is recorded rather than found by searching for `???`,
    /// because free-text fields earlier in the subheader (IID2, ISORCE, the
    /// security fields, ICOMn) may legitimately contain that text.
    ///
    /// # Arguments
    /// * `subheader` - The subheader bytes to patch
    /// * `offset` - Byte offset of the 3-byte overflow index field
    /// * `des_index` - The 1-based DES index for the overflow DES (1 to 999)
    fn patch_overflow_index(subheader: &mut [u8], offset: usize, des_index: u16) {
        debug_assert_eq!(&subheader[offset..offset + 3], b"???");
        let index_str = format!("{:03}", des_index);
        subheader[offset..offset + 3].copy_from_slice(index_str.as_bytes());
    }

    /// Create a minimal text subheader.
    fn create_text_subheader(&self, asset: &QueuedAsset) -> Result<Vec<u8>, CodecError> {
        let mut subheader = Vec::new();

        // Get metadata for user-settable fields
        let metadata = asset.provider.metadata();
        let metadata_dict = metadata.entries(None);

        // TE (2) - File Part Type
        subheader.extend_from_slice(b"TE");
        // TEXTID (7) - Text Identifier (use metadata if provided, else asset.key)
        let textid = get_metadata_field(&metadata_dict, "TEXTID", &asset.key, 7)?;
        subheader.extend_from_slice(&textid);
        // TXTALVL (3) - Text Attachment Level
        subheader.extend_from_slice(&attachment_level_field(&metadata_dict, "TXTALVL")?);
        // TXTDT (14) - Text Date and Time
        let txtdt = get_metadata_field(&metadata_dict, "TXTDT", "", 14)?;
        subheader.extend_from_slice(&txtdt);
        // TXTITL (80) - Text Title
        let txtitl = text_field(&asset.title, 80, "TXTITL")?;
        subheader.extend_from_slice(&txtitl);
        // Security fields (TSCLAS through TSCTLN)
        write_security_fields(&mut subheader, &metadata_dict, "TS")?;
        // ENCRYP (1) - Encryption
        subheader.extend_from_slice(b"0");
        // TXTFMT (3) - Text Format
        let txtfmt = get_metadata_field(&metadata_dict, "TXTFMT", "MTF", 3)?;
        subheader.extend_from_slice(&txtfmt);
        // TXSHDL (5) - Text Extended Subheader Data Length. Required even when no
        // TREs follow (MIL-STD-2500C Table A-6); TXSOFL and TXSHD are omitted at 0.
        subheader.extend_from_slice(b"00000");

        Ok(subheader)
    }

    /// Create a minimal graphic subheader.
    ///
    /// `display_level` is the SDLVL assigned by [`resolve_display_levels`].
    fn create_graphic_subheader(
        &self,
        asset: &QueuedAsset,
        display_level: u16,
    ) -> Result<Vec<u8>, CodecError> {
        let mut subheader = Vec::new();

        // Get metadata for user-settable fields
        let metadata = asset.provider.metadata();
        let metadata_dict = metadata.entries(None);

        // SY (2) - File Part Type
        subheader.extend_from_slice(b"SY");
        // SID (10) - Graphic Identifier (use metadata if provided, else asset.key)
        let sid = get_metadata_field(&metadata_dict, "SID", &asset.key, 10)?;
        subheader.extend_from_slice(&sid);
        // SNAME (20) - Graphic Name (use metadata if provided, even blank, else asset.title)
        let sname = get_metadata_field(&metadata_dict, "SNAME", &asset.title, 20)?;
        subheader.extend_from_slice(&sname);
        // Security fields (SSCLAS through SSCTLN)
        write_security_fields(&mut subheader, &metadata_dict, "SS")?;
        // ENCRYP (1) - Encryption
        subheader.extend_from_slice(b"0");
        // SFMT (1) - Graphic Type
        let sfmt = get_metadata_field(&metadata_dict, "SFMT", "C", 1)?;
        subheader.extend_from_slice(&sfmt);
        // SSTRUCT (13) - Reserved for future use; BCS-N zeros (0x30) per JBP §5.15.2.7
        subheader.extend_from_slice(b"0000000000000");
        // SDLVL (3) - Graphic Display Level, resolved across all segments
        subheader.extend_from_slice(format!("{display_level:03}").as_bytes());
        // SALVL (3) - Graphic Attachment Level
        subheader.extend_from_slice(&attachment_level_field(&metadata_dict, "SALVL")?);
        // SLOC (10) - Graphic Location
        let sloc = get_metadata_field(&metadata_dict, "SLOC", "0000000000", 10)?;
        subheader.extend_from_slice(&sloc);
        // SBND1 (10) - First Graphic Bound Location
        let sbnd1 = get_metadata_field(&metadata_dict, "SBND1", "0000000000", 10)?;
        subheader.extend_from_slice(&sbnd1);
        // SCOLOR (1) - Graphic Color
        let scolor = get_metadata_field(&metadata_dict, "SCOLOR", "C", 1)?;
        subheader.extend_from_slice(&scolor);
        // SBND2 (10) - Second Graphic Bound Location
        let sbnd2 = get_metadata_field(&metadata_dict, "SBND2", "0000000000", 10)?;
        subheader.extend_from_slice(&sbnd2);
        // SRES2 (2) - Reserved
        subheader.extend_from_slice(b"00");
        // SXSHDL (5) - Graphic Extended Subheader Data Length
        subheader.extend_from_slice(b"00000");

        Ok(subheader)
    }

    /// Create a minimal DES subheader.
    fn create_des_subheader(&self, asset: &QueuedAsset) -> Result<Vec<u8>, CodecError> {
        let mut subheader = Vec::new();

        // Get metadata for user-settable fields
        let metadata = asset.provider.metadata();
        let metadata_dict = metadata.entries(None);

        // DESID: prefer metadata, fall back to asset key
        let desid_raw = metadata_dict
            .get("DESID")
            .and_then(|v| v.as_str())
            .unwrap_or(&asset.key);
        if desid_raw.is_empty() || desid_raw.chars().count() > 25 {
            return Err(CodecError::Encode(format!(
                "DESID must be 1-25 characters, got {} characters",
                desid_raw.chars().count()
            )));
        }

        // DESVER: from metadata with default "01"
        let desver_raw = metadata_dict
            .get("DESVER")
            .and_then(|v| v.as_str())
            .unwrap_or("01");
        if desver_raw.chars().count() != 2 {
            return Err(CodecError::Encode(format!(
                "DESVER must be exactly 2 characters, got {} characters",
                desver_raw.chars().count()
            )));
        }

        // DE (2) - File Part Type
        subheader.extend_from_slice(b"DE");
        // DESID (25) - DES Identifier
        let desid = text_field(desid_raw, 25, "DESID")?;
        subheader.extend_from_slice(&desid);
        // DESVER (2) - DES Version
        let desver = text_field(desver_raw, 2, "DESVER")?;
        subheader.extend_from_slice(&desver);
        // Security fields (DESCLAS through DESCTLN), named as the reader
        // exposes them so a copied DES keeps its markings.
        let desclas = get_metadata_field(&metadata_dict, "DESCLAS", "U", 1)?;
        subheader.extend_from_slice(&desclas);
        let desclsy = get_metadata_field(&metadata_dict, "DESCLSY", "", 2)?;
        subheader.extend_from_slice(&desclsy);
        let descode = get_metadata_field(&metadata_dict, "DESCODE", "", 11)?;
        subheader.extend_from_slice(&descode);
        let desctlh = get_metadata_field(&metadata_dict, "DESCTLH", "", 2)?;
        subheader.extend_from_slice(&desctlh);
        let desrel = get_metadata_field(&metadata_dict, "DESREL", "", 20)?;
        subheader.extend_from_slice(&desrel);
        let desdctp = get_metadata_field(&metadata_dict, "DESDCTP", "", 2)?;
        subheader.extend_from_slice(&desdctp);
        let desdcdt = get_metadata_field(&metadata_dict, "DESDCDT", "", 8)?;
        subheader.extend_from_slice(&desdcdt);
        let desdcxm = get_metadata_field(&metadata_dict, "DESDCXM", "", 4)?;
        subheader.extend_from_slice(&desdcxm);
        let desdg = get_metadata_field(&metadata_dict, "DESDG", "", 1)?;
        subheader.extend_from_slice(&desdg);
        let desdgdt = get_metadata_field(&metadata_dict, "DESDGDT", "", 8)?;
        subheader.extend_from_slice(&desdgdt);
        let descltx = get_metadata_field(&metadata_dict, "DESCLTX", "", 43)?;
        subheader.extend_from_slice(&descltx);
        let descatp = get_metadata_field(&metadata_dict, "DESCATP", "", 1)?;
        subheader.extend_from_slice(&descatp);
        let descaut = get_metadata_field(&metadata_dict, "DESCAUT", "", 40)?;
        subheader.extend_from_slice(&descaut);
        let descrsn = get_metadata_field(&metadata_dict, "DESCRSN", "", 1)?;
        subheader.extend_from_slice(&descrsn);
        let dessrdt = get_metadata_field(&metadata_dict, "DESSRDT", "", 8)?;
        subheader.extend_from_slice(&dessrdt);
        let desctln = get_metadata_field(&metadata_dict, "DESCTLN", "", 15)?;
        subheader.extend_from_slice(&desctln);
        // DESOFLW (6) and DESITEM (3) are present only in a TRE_OVERFLOW DES
        // (JBP Table 5.18-1, MIL-STD-2500C Table A-8); in any other DES, DESSHL
        // follows the security fields directly.
        let is_tre_overflow = desid_raw.trim_end() == "TRE_OVERFLOW";
        if is_tre_overflow {
            let desoflw = get_metadata_field(&metadata_dict, "DESOFLW", "", 6)?;
            subheader.extend_from_slice(&desoflw);
            let desitem = get_metadata_field(&metadata_dict, "DESITEM", "", 3)?;
            subheader.extend_from_slice(&desitem);
        }
        // DESSHL (4) and DESSHF - DES User-Defined Subheader
        let desshf = des_user_subheader(&metadata_dict, is_tre_overflow)?;
        subheader.extend_from_slice(format!("{:04}", desshf.len()).as_bytes());
        subheader.extend_from_slice(&desshf);

        Ok(subheader)
    }

    /// Calculate the file header length based on segment counts and the
    /// serialized file-header TRE payloads.
    fn calculate_header_length(
        &self,
        numi: usize,
        nums: usize,
        numt: usize,
        numdes: usize,
        numres: usize,
        file_tres: &FileHeaderTres,
    ) -> usize {
        // Fixed header portion (before segment info)
        let fixed_len = 9  // FHDR + FVER
            + 2   // CLEVEL
            + 4   // STYPE
            + 10  // OSTAID
            + 14  // FDT
            + 80  // FTITLE
            + 1   // FSCLAS
            + 2   // FSCLSY
            + 11  // FSCODE
            + 2   // FSCTLH
            + 20  // FSREL
            + 2   // FSDCTP
            + 8   // FSDCDT
            + 4   // FSDCXM
            + 1   // FSDG
            + 8   // FSDGDT
            + 43  // FSCLTX
            + 1   // FSCATP
            + 40  // FSCAUT
            + 1   // FSCRSN
            + 8   // FSSRDT
            + 15  // FSCTLN
            + 5   // FSCOP
            + 5   // FSCPYS
            + 1   // ENCRYP
            + 3   // FBKGC
            + 24  // ONAME
            + 18  // OPHONE
            + 12  // FL
            + 6; // HL

        // Variable portion based on segment counts
        let image_info_len = 3 + numi * (6 + 10); // NUMI + (LISH + LI) * numi
        let graphic_info_len = 3 + nums * (4 + 6); // NUMS + (LSSH + LS) * nums
        let numx_len = 3; // NUMX (reserved)
        let text_info_len = 3 + numt * (4 + 5); // NUMT + (LTSH + LT) * numt
        let des_info_len = 3 + numdes * (4 + 9); // NUMDES + (LDSH + LD) * numdes
        let res_info_len = 3 + numres * (4 + 7); // NUMRES + (LRESH + LRE) * numres
        let udhd_len = file_tres.udhd.field_len(); // UDHDL + UDHOFL + UDHD
        let xhd_len = file_tres.xhd.field_len(); // XHDL + XHDLOFL + XHD

        fixed_len
            + image_info_len
            + graphic_info_len
            + numx_len
            + text_info_len
            + des_info_len
            + res_info_len
            + udhd_len
            + xhd_len
    }

    /// Write a file-header TRE container field: the 5-digit length, then — when
    /// the field carries anything — the 3-byte `*OFL` overflow-DES index
    /// followed by the inline TRE payload.
    ///
    /// A field with overflow but no inline payload writes `00003` and a non-zero
    /// index with no payload bytes, which is how a single over-cap envelope is
    /// encoded.
    fn write_tre_container_field<W: Write>(
        writer: &mut W,
        field: &TreContainerField,
    ) -> Result<(), CodecError> {
        if field.is_empty() {
            writer
                .write_all(b"00000")
                .map_err(|e| JBPError::IoError { source: e })?;
            return Ok(());
        }
        // The length field counts the 3-byte *OFL subfield along with the payload.
        writer
            .write_all(format!("{:05}", field.payload.len() + 3).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        writer
            .write_all(format!("{:03}", field.ofl_index).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        writer
            .write_all(&field.payload)
            .map_err(|e| JBPError::IoError { source: e })?;
        Ok(())
    }

    /// Write the file header.
    #[allow(clippy::too_many_arguments)]
    fn write_file_header<W: Write>(
        &self,
        writer: &mut W,
        file_length: u64,
        header_length: usize,
        image_info: &[(usize, usize)], // (subheader_len, data_len)
        graphic_info: &[(usize, usize)],
        text_info: &[(usize, usize)],
        des_info: &[(usize, usize)],
        file_tres: &FileHeaderTres,
    ) -> Result<(), CodecError> {
        // Build metadata dict from file_metadata (empty if not set)
        let empty_map = std::collections::HashMap::new();
        let metadata_dict = self
            .file_metadata
            .as_ref()
            .map(|m| m.entries(None))
            .unwrap_or_else(|| empty_map.clone());

        // Magic number (FHDR + FVER)
        writer
            .write_all(self.written_format().magic().as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;

        // CLEVEL (2)
        let clevel = get_metadata_field(&metadata_dict, "CLEVEL", "03", 2)?;
        writer
            .write_all(&clevel)
            .map_err(|e| JBPError::IoError { source: e })?;
        // STYPE (4)
        writer
            .write_all(b"BF01")
            .map_err(|e| JBPError::IoError { source: e })?;
        // OSTAID (10)
        let ostaid = get_metadata_field(&metadata_dict, "OSTAID", "OSML_IO", 10)?;
        writer
            .write_all(&ostaid)
            .map_err(|e| JBPError::IoError { source: e })?;
        // FDT (14)
        let fdt = get_metadata_field(&metadata_dict, "FDT", "", 14)?;
        writer
            .write_all(&fdt)
            .map_err(|e| JBPError::IoError { source: e })?;
        // FTITLE (80)
        let ftitle = get_metadata_field(&metadata_dict, "FTITLE", "", 80)?;
        writer
            .write_all(&ftitle)
            .map_err(|e| JBPError::IoError { source: e })?;
        // Security fields (FSCLAS through FSCTLN) — 13 fields using "FS" prefix
        let mut security_buf = Vec::new();
        write_security_fields(&mut security_buf, &metadata_dict, "FS")?;
        writer
            .write_all(&security_buf)
            .map_err(|e| JBPError::IoError { source: e })?;
        // FSCOP (5)
        writer
            .write_all(b"00000")
            .map_err(|e| JBPError::IoError { source: e })?;
        // FSCPYS (5)
        writer
            .write_all(b"00000")
            .map_err(|e| JBPError::IoError { source: e })?;
        // ENCRYP (1)
        writer
            .write_all(b"0")
            .map_err(|e| JBPError::IoError { source: e })?;
        // FBKGC (3) - binary field
        let fbkgc = get_metadata_bytes(&metadata_dict, "FBKGC", &[0u8; 3], 3)?;
        writer
            .write_all(&fbkgc)
            .map_err(|e| JBPError::IoError { source: e })?;
        // ONAME (24)
        let oname = get_metadata_field(&metadata_dict, "ONAME", "", 24)?;
        writer
            .write_all(&oname)
            .map_err(|e| JBPError::IoError { source: e })?;
        // OPHONE (18)
        let ophone = get_metadata_field(&metadata_dict, "OPHONE", "", 18)?;
        writer
            .write_all(&ophone)
            .map_err(|e| JBPError::IoError { source: e })?;

        // FL (12) - File Length
        writer
            .write_all(format!("{:012}", file_length).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        // HL (6) - Header Length
        writer
            .write_all(format!("{:06}", header_length).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;

        // NUMI (3)
        writer
            .write_all(format!("{:03}", image_info.len()).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        // Image segment info - interleaved as nested type (LISH, LI) per segment
        for (lish, li) in image_info {
            writer
                .write_all(format!("{:06}", lish).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(format!("{:010}", li).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // NUMS (3)
        writer
            .write_all(format!("{:03}", graphic_info.len()).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        // Graphic segment info - interleaved as nested type (LSSH, LS) per segment
        for (lssh, ls) in graphic_info {
            writer
                .write_all(format!("{:04}", lssh).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(format!("{:06}", ls).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // NUMX (3) - reserved
        writer
            .write_all(b"000")
            .map_err(|e| JBPError::IoError { source: e })?;

        // NUMT (3)
        writer
            .write_all(format!("{:03}", text_info.len()).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        // Text segment info - interleaved as nested type (LTSH, LT) per segment
        for (ltsh, lt) in text_info {
            writer
                .write_all(format!("{:04}", ltsh).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(format!("{:05}", lt).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // NUMDES (3)
        writer
            .write_all(format!("{:03}", des_info.len()).as_bytes())
            .map_err(|e| JBPError::IoError { source: e })?;
        // DES segment info - interleaved as nested type (LDSH, LD) per segment
        for (ldsh, ld) in des_info {
            if *ldsh > MAX_DES_SUBHEADER_LEN {
                return Err(JBPError::ValidationError {
                    message: format!(
                        "DES subheader of {ldsh} bytes exceeds the LDSH maximum of \
                         {MAX_DES_SUBHEADER_LEN} (JBP §5.11.1.28)"
                    ),
                }
                .into());
            }
            writer
                .write_all(format!("{:04}", ldsh).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(format!("{:09}", ld).as_bytes())
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // NUMRES (3)
        writer
            .write_all(b"000")
            .map_err(|e| JBPError::IoError { source: e })?;

        // UDHDL (5) + UDHOFL (3) + UDHD (UDHDL - 3)
        Self::write_tre_container_field(writer, &file_tres.udhd)?;
        // XHDL (5) + XHDLOFL (3) + XHD (XHDL - 3)
        Self::write_tre_container_field(writer, &file_tres.xhd)?;

        Ok(())
    }
}

impl DatasetWriterImpl for JBPDatasetWriter {
    /// Adds an asset to the dataset.
    ///
    /// Assets are queued for writing when `close()` is called. The segment type
    /// is determined from the asset provider's `asset_type()`.
    ///
    /// # Arguments
    /// * `key` - Unique identifier for the asset
    /// * `provider` - The asset provider containing data and metadata
    /// * `title` - Human-readable title
    /// * `description` - Detailed description
    /// * `roles` - Semantic roles for the asset
    ///
    /// # Errors
    /// Returns `CodecError::DuplicateKey` if an asset with the given key already exists.
    fn add_asset(
        &mut self,
        key: &str,
        provider: AssetProvider,
        title: &str,
        description: &str,
        roles: &[Role],
    ) -> Result<(), CodecError> {
        if self.closed {
            return Err(CodecError::Encode("Writer has been closed".to_string()));
        }

        // Check for duplicate key
        if self.asset_keys.contains(key) {
            return Err(JBPError::DuplicateKey {
                key: key.to_string(),
            }
            .into());
        }

        // Determine segment type from asset type
        let segment_type = Self::asset_type_to_segment_type(provider.asset_type());

        // Queue the asset
        self.assets.push(QueuedAsset {
            key: key.to_string(),
            provider,
            title: title.to_string(),
            description: description.to_string(),
            roles: roles.to_vec(),
            segment_type,
        });
        self.asset_keys.insert(key.to_string());

        Ok(())
    }

    /// Sets the dataset-level metadata.
    ///
    /// The metadata will be used to populate file header fields when the
    /// file is written.
    fn set_metadata(&mut self, metadata: Arc<dyn MetadataProvider>) -> Result<(), CodecError> {
        if self.closed {
            return Err(CodecError::Encode("Writer has been closed".to_string()));
        }

        self.file_metadata = Some(metadata);
        Ok(())
    }

    /// Finalizes the dataset and writes the NITF file.
    ///
    /// This method performs the two-pass writing:
    /// 1. Calculate all segment lengths (including overflow DES)
    /// 2. Write file header with correct counts and length arrays
    /// 3. Write each segment's subheader and data in order
    fn close(&mut self) -> Result<(), CodecError> {
        if self.closed {
            return Ok(());
        }

        // Get assets grouped by type
        let (images, graphics, text, des) = self.get_assets_by_type();

        // Display levels are unique across images and graphics, so they are
        // resolved for the whole file before any subheader is built.
        let (image_levels, graphic_levels) = resolve_display_levels(&images, &graphics)?;

        // Prepare image segments with overflow handling
        let mut image_info = Vec::new();
        let mut image_subheaders = Vec::new();
        let mut image_data = Vec::new();
        let mut overflow_tres: Vec<OverflowTreData> = Vec::new();

        for (idx, (asset, &level)) in images.iter().zip(&image_levels).enumerate() {
            let (subheader, overflow, hints) =
                self.create_image_subheader_with_overflow(asset, idx as u16, level)?;

            // Encode image data using BlockEncoder for ImageAssetProvider,
            // or fall back to raw data for other providers.
            let data = if let Some(image_provider) = asset.provider.as_image() {
                // Use BlockEncoder with TileAssembler for ImageAssetProvider
                let props = Self::extract_image_properties(asset);
                Self::encode_image_with_block_encoder(image_provider.as_ref(), &hints, &props)?
            } else {
                // Non-image providers pass through raw data as-is
                asset.provider.raw_asset()?.to_vec()
            };

            image_info.push((subheader.len(), data.len()));
            image_subheaders.push(subheader);
            image_data.push(data);

            if let Some(overflow_data) = overflow {
                overflow_tres.push(overflow_data);
            }
        }

        let mut graphic_info = Vec::new();
        let mut graphic_subheaders = Vec::new();
        let mut graphic_data = Vec::new();
        for (asset, &level) in graphics.iter().zip(&graphic_levels) {
            let subheader = self.create_graphic_subheader(asset, level)?;
            let data = asset.provider.raw_asset()?;
            graphic_info.push((subheader.len(), data.len()));
            graphic_subheaders.push(subheader);
            graphic_data.push(data);
        }

        let mut text_info = Vec::new();
        let mut text_subheaders = Vec::new();
        let mut text_data = Vec::new();
        for asset in &text {
            let subheader = self.create_text_subheader(asset)?;
            let data = asset.provider.raw_asset()?;
            text_info.push((subheader.len(), data.len()));
            text_subheaders.push(subheader);
            text_data.push(data);
        }

        // Prepare DES segments from assets. A TRE_OVERFLOW DES the caller gave
        // for the file header or an image is dropped: that overflow is
        // regenerated from the metadata below.
        let mut des_info = Vec::new();
        let mut des_subheaders = Vec::new();
        let mut des_data = Vec::new();
        for asset in des
            .into_iter()
            .filter(|asset| !is_regenerated_overflow_des(asset))
        {
            let subheader = self.create_des_subheader(asset)?;
            let data = asset.provider.raw_asset()?;
            des_info.push((subheader.len(), data.len()));
            des_subheaders.push(subheader);
            des_data.push(data);
        }

        // Serialize file-header TREs once — the payloads are needed for the
        // header length, the overflow DES, and the header write, and computing
        // them more than once would let those drift. This has to happen before
        // the overflow-DES loop below, because a file-header spill adds a DES
        // and therefore changes NUMDES and the header length.
        let mut file_tres = self.serialize_file_header_tres()?;
        let file_security = security_block(
            &self
                .file_metadata
                .as_ref()
                .map(|m| m.entries(None))
                .unwrap_or_default(),
            "FS",
        )?;
        overflow_tres.extend(file_tres.overflow_entries(&file_security));

        // Create TRE_OVERFLOW DES segments for any overflow TREs
        // The DES index is 1-based, starting after any existing DES segments
        let base_des_count = des_info.len();
        for (overflow_idx, overflow_data) in overflow_tres.iter().enumerate() {
            let des_index = (base_des_count + overflow_idx + 1) as u16; // 1-based index

            // Record the overflow DES index in the source header
            match overflow_data.source {
                OverflowSource::ImageUdid => {
                    // Image subheaders are built before the DES index is known,
                    // so the placeholder in the already-serialized bytes is
                    // patched in place.
                    let segment_idx = overflow_data.segment_index as usize;
                    let offset = overflow_data.index_offset.ok_or_else(|| {
                        CodecError::Encode(format!(
                            "image {segment_idx} overflowed but has no UDOFL placeholder"
                        ))
                    })?;
                    Self::patch_overflow_index(
                        &mut image_subheaders[segment_idx],
                        offset,
                        des_index,
                    );
                }
                // The file header is written after this loop, so its *OFL values
                // are simply recorded — no byte patching needed.
                OverflowSource::FileHeaderUdhd => file_tres.udhd.ofl_index = des_index,
                OverflowSource::FileHeaderXhd => file_tres.xhd.ofl_index = des_index,
            }

            // Create the TRE_OVERFLOW DES
            let (overflow_subheader, overflow_des_data) = create_overflow_des(
                overflow_data.source,
                overflow_data.segment_index,
                &overflow_data.envelopes,
                &overflow_data.security_fields,
            )?;

            des_info.push((overflow_subheader.len(), overflow_des_data.len()));
            des_subheaders.push(overflow_subheader);
            des_data.push(overflow_des_data.into());
        }

        // Calculate segment counts (including overflow DES)
        let numi = image_info.len();
        let nums = graphic_info.len();
        let numt = text_info.len();
        let numdes = des_info.len();
        let numres = 0;

        // Calculate header length
        let header_length =
            self.calculate_header_length(numi, nums, numt, numdes, numres, &file_tres);

        // Calculate total file length
        let segments_length: usize = image_info.iter().map(|(sh, d)| sh + d).sum::<usize>()
            + graphic_info.iter().map(|(sh, d)| sh + d).sum::<usize>()
            + text_info.iter().map(|(sh, d)| sh + d).sum::<usize>()
            + des_info.iter().map(|(sh, d)| sh + d).sum::<usize>();
        let file_length = header_length + segments_length;

        // Take the stored output writer — the file was opened eagerly at
        // construction time (or supplied by the caller via
        // `new_with_output` / `new_with_output_and_registry`).
        let mut writer = self
            .output
            .lock()
            .map_err(|_| CodecError::Unsupported("JBP writer output mutex poisoned".to_string()))?
            .take()
            .ok_or_else(|| {
                CodecError::Unsupported("JBP writer output is not available".to_string())
            })?;

        // Write file header
        self.write_file_header(
            &mut writer,
            file_length as u64,
            header_length,
            &image_info,
            &graphic_info,
            &text_info,
            &des_info,
            &file_tres,
        )?;

        // Write image segments
        for (subheader, data) in image_subheaders.iter().zip(image_data.iter()) {
            writer
                .write_all(subheader)
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(data)
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // Write graphic segments
        for (subheader, data) in graphic_subheaders.iter().zip(graphic_data.iter()) {
            writer
                .write_all(subheader)
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(data)
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // Write text segments
        for (subheader, data) in text_subheaders.iter().zip(text_data.iter()) {
            writer
                .write_all(subheader)
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(data)
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // Write DES segments (including TRE_OVERFLOW DES)
        for (subheader, data) in des_subheaders.iter().zip(des_data.iter()) {
            writer
                .write_all(subheader)
                .map_err(|e| JBPError::IoError { source: e })?;
            writer
                .write_all(data)
                .map_err(|e| JBPError::IoError { source: e })?;
        }

        // Flush and close
        writer
            .flush()
            .map_err(|e| JBPError::IoError { source: e })?;

        self.closed = true;
        Ok(())
    }

    fn set_strict_encoding(&mut self, strict: bool) {
        self.strict_encoding = strict;
    }
}

// Ensure JBPDatasetWriter is Send + Sync
unsafe impl Send for JBPDatasetWriter {}
unsafe impl Sync for JBPDatasetWriter {}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::tensor::DlTensor;
    use std::collections::HashMap;
    use std::path::Path;
    use tempfile::tempdir;

    /// Simple test asset provider for testing.
    struct TestAssetProvider {
        key: String,
        title: String,
        description: String,
        roles: Vec<crate::Role>,
        asset_type: AssetType,
        data: Vec<u8>,
    }

    impl TestAssetProvider {
        fn new(key: &str, asset_type: AssetType, data: Vec<u8>) -> Self {
            Self {
                key: key.to_string(),
                title: format!("Test {}", key),
                description: format!("Test asset {}", key),
                roles: vec![crate::Role::DATA],
                asset_type,
                data,
            }
        }
    }

    impl AssetMetadata for TestAssetProvider {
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
            match self.asset_type {
                AssetType::Image => "application/vnd.nitf.image",
                AssetType::Text => "text/plain",
                AssetType::Graphics => "image/cgm",
                AssetType::Data => "application/octet-stream",
            }
        }

        fn roles(&self) -> &[crate::Role] {
            &self.roles
        }

        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }

        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(TestMetadataProvider)
        }
    }

    impl ImageAssetProvider for TestAssetProvider {
        fn has_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            let len = self.data.len() as u32;
            DlTensor::block_from_bytes([1, 1, len], self.pixel_value_type(), &self.data.clone())
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            1
        }
        fn num_columns(&self) -> u32 {
            self.data.len() as u32
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            self.data.len() as u32
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            1
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            crate::types::PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    struct TestMetadataProvider;

    impl MetadataProvider for TestMetadataProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }

        fn entries(&self, _name: Option<&str>) -> HashMap<String, serde_json::Value> {
            HashMap::new()
        }
    }

    /// Simple text asset provider for testing non-image segments.
    struct TestTextAssetProvider {
        key: String,
        data: Vec<u8>,
    }

    impl TestTextAssetProvider {
        fn new(key: &str, data: Vec<u8>) -> Self {
            Self {
                key: key.to_string(),
                data,
            }
        }
    }

    impl AssetMetadata for TestTextAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }
        fn title(&self) -> &str {
            "Test Text"
        }
        fn description(&self) -> &str {
            "Test text asset"
        }
        fn media_type(&self) -> &str {
            "text/plain"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(TestMetadataProvider)
        }
    }

    impl crate::traits::TextAssetProvider for TestTextAssetProvider {
        fn text(&self) -> crate::Result<String> {
            Ok(String::from_utf8_lossy(&self.data).to_string())
        }
        fn encoding(&self) -> &str {
            "UTF-8"
        }
        fn format(&self) -> &str {
            "MTF"
        }
    }

    /// Simple graphics asset provider for testing non-image segments.
    struct TestGraphicsAssetProvider {
        key: String,
        data: Vec<u8>,
    }

    impl TestGraphicsAssetProvider {
        fn new(key: &str, data: Vec<u8>) -> Self {
            Self {
                key: key.to_string(),
                data,
            }
        }
    }

    impl AssetMetadata for TestGraphicsAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }
        fn title(&self) -> &str {
            "Test Graphics"
        }
        fn description(&self) -> &str {
            "Test graphics asset"
        }
        fn media_type(&self) -> &str {
            "image/cgm"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(TestMetadataProvider)
        }
    }

    impl crate::traits::GraphicsAssetProvider for TestGraphicsAssetProvider {}

    /// Simple data asset provider for testing non-image segments.
    struct TestDataAssetProvider {
        key: String,
        data: Vec<u8>,
    }

    impl TestDataAssetProvider {
        fn new(key: &str, data: Vec<u8>) -> Self {
            Self {
                key: key.to_string(),
                data,
            }
        }
    }

    impl AssetMetadata for TestDataAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }
        fn title(&self) -> &str {
            "Test Data"
        }
        fn description(&self) -> &str {
            "Test data asset"
        }
        fn media_type(&self) -> &str {
            "application/octet-stream"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(TestMetadataProvider)
        }
    }

    impl crate::traits::DataAssetProvider for TestDataAssetProvider {
        fn mime_type(&self) -> &str {
            "application/octet-stream"
        }
    }

    #[test]
    fn writer_new_creates_instance() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        assert_eq!(writer.format(), NitfFormat::Nitf21);
        assert_eq!(writer.asset_count(), 0);
        assert!(!writer.is_closed());
    }

    #[test]
    fn writer_new_nsif_format() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.nsif");

        let writer = JBPDatasetWriter::new(&path, NitfFormat::Nsif10).unwrap();

        assert_eq!(writer.format(), NitfFormat::Nsif10);
    }

    #[test]
    fn writer_add_asset_increments_count() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));

        writer
            .add_asset("image_0", provider, "Test", "", &[])
            .unwrap();
    }

    #[test]
    fn writer_add_asset_duplicate_key_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let provider1 = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));
        let provider2 = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));

        writer
            .add_asset("image_0", provider1, "Test", "", &[])
            .unwrap();
        let result = writer.add_asset("image_0", provider2, "Test", "", &[]);

        assert!(result.is_err());
        match result {
            Err(CodecError::DuplicateKey(key)) => assert_eq!(key, "image_0"),
            _ => panic!("Expected DuplicateKey error"),
        }
    }

    #[test]
    fn writer_add_asset_preserves_order() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        for i in 0..5 {
            let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
                &format!("image_{}", i),
                AssetType::Image,
                vec![i as u8; 100],
            )));
            writer
                .add_asset(&format!("image_{}", i), provider, "Test", "", &[])
                .unwrap();
        }

        assert_eq!(writer.asset_count(), 5);
        // Order is preserved in the assets vector
        for (i, asset) in writer.assets.iter().enumerate() {
            assert_eq!(asset.key, format!("image_{}", i));
        }
    }

    #[test]
    fn writer_set_metadata() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let metadata = Arc::new(TestMetadataProvider);

        let result = writer.set_metadata(metadata);

        assert!(result.is_ok());
        assert!(writer.file_metadata.is_some());
    }

    #[test]
    fn writer_close_creates_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));
        writer
            .add_asset("image_0", provider, "Test", "", &[])
            .unwrap();

        writer.close().unwrap();

        assert!(path.exists());
        assert!(writer.is_closed());
    }

    #[test]
    fn writer_close_empty_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        writer.close().unwrap();

        assert!(path.exists());
    }

    #[test]
    fn writer_close_idempotent() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        writer.close().unwrap();
        writer.close().unwrap(); // Should not error

        assert!(writer.is_closed());
    }

    #[test]
    fn writer_add_asset_after_close_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer.close().unwrap();

        let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));
        let result = writer.add_asset("image_0", provider, "Test", "", &[]);

        assert!(result.is_err());
    }

    #[test]
    fn writer_asset_type_to_segment_type() {
        assert_eq!(
            JBPDatasetWriter::asset_type_to_segment_type(AssetType::Image),
            SegmentType::Image
        );
        assert_eq!(
            JBPDatasetWriter::asset_type_to_segment_type(AssetType::Text),
            SegmentType::Text
        );
        assert_eq!(
            JBPDatasetWriter::asset_type_to_segment_type(AssetType::Graphics),
            SegmentType::Graphic
        );
        assert_eq!(
            JBPDatasetWriter::asset_type_to_segment_type(AssetType::Data),
            SegmentType::DataExtension
        );
    }

    #[test]
    fn writer_count_segments_by_type() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        // Add 2 images, 1 text, 1 graphic
        for i in 0..2 {
            let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
                &format!("image_{}", i),
                AssetType::Image,
                vec![0u8; 100],
            )));
            writer
                .add_asset(&format!("image_{}", i), provider, "Test", "", &[])
                .unwrap();
        }

        let provider = AssetProvider::Text(Arc::new(TestTextAssetProvider::new(
            "text_0",
            vec![0u8; 50],
        )));
        writer
            .add_asset("text_0", provider, "Test", "", &[])
            .unwrap();

        let provider = AssetProvider::Graphics(Arc::new(TestGraphicsAssetProvider::new(
            "graphic_0",
            vec![0u8; 75],
        )));
        writer
            .add_asset("graphic_0", provider, "Test", "", &[])
            .unwrap();

        let (numi, nums, numt, numdes, numres) = writer.count_segments_by_type();

        assert_eq!(numi, 2);
        assert_eq!(nums, 1);
        assert_eq!(numt, 1);
        assert_eq!(numdes, 0);
        assert_eq!(numres, 0);
    }

    #[test]
    fn writer_creates_valid_nitf_magic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer.close().unwrap();

        // Read the file and check magic number
        let data = std::fs::read(&path).unwrap();
        assert!(data.len() >= 9);
        assert_eq!(&data[0..9], b"NITF02.10");
    }

    #[test]
    fn writer_creates_valid_nsif_magic() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.nsif");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nsif10).unwrap();
        writer.close().unwrap();

        // Read the file and check magic number
        let data = std::fs::read(&path).unwrap();
        assert!(data.len() >= 9);
        assert_eq!(&data[0..9], b"NSIF01.00");
    }

    #[test]
    fn writer_fl_field_matches_file_size() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let provider = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "image_0",
            AssetType::Image,
            vec![0u8; 100],
        )));
        writer
            .add_asset("image_0", provider, "Test", "", &[])
            .unwrap();
        writer.close().unwrap();

        // Read the file
        let data = std::fs::read(&path).unwrap();

        // FL field is at offset 342 (after security fields), 12 bytes
        let fl_offset = 9
            + 2
            + 4
            + 10
            + 14
            + 80
            + 1
            + 2
            + 11
            + 2
            + 20
            + 2
            + 8
            + 4
            + 1
            + 8
            + 43
            + 1
            + 40
            + 1
            + 8
            + 15
            + 5
            + 5
            + 1
            + 3
            + 24
            + 18;
        let fl_str = std::str::from_utf8(&data[fl_offset..fl_offset + 12]).unwrap();
        let fl_value: usize = fl_str.parse().unwrap();

        assert_eq!(fl_value, data.len());
    }

    #[test]
    fn writer_mixed_segment_types() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.ntf");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

        // Add different segment types
        let img = AssetProvider::Image(Arc::new(TestAssetProvider::new(
            "img",
            AssetType::Image,
            vec![1u8; 100],
        )));
        let txt = AssetProvider::Text(Arc::new(TestTextAssetProvider::new(
            "txt",
            b"Hello".to_vec(),
        )));
        let gfx = AssetProvider::Graphics(Arc::new(TestGraphicsAssetProvider::new(
            "gfx",
            vec![2u8; 50],
        )));
        let des = AssetProvider::Data(Arc::new(TestDataAssetProvider::new("des", vec![3u8; 25])));

        writer.add_asset("img", img, "Image", "", &[]).unwrap();
        writer.add_asset("txt", txt, "Text", "", &[]).unwrap();
        writer.add_asset("gfx", gfx, "Graphic", "", &[]).unwrap();
        writer.add_asset("des", des, "Data", "", &[]).unwrap();

        writer.close().unwrap();

        assert!(path.exists());
        let data = std::fs::read(&path).unwrap();
        assert!(!data.is_empty());
    }

    #[test]
    fn written_text_segment_is_framed_with_txshdl() {
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        let dir = tempdir().unwrap();
        let path = dir.path().join("text.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let txt = AssetProvider::Text(Arc::new(TestTextAssetProvider::new(
            "txt",
            b"Hello".to_vec(),
        )));
        writer.add_asset("txt", txt, "Text", "", &[]).unwrap();
        writer.close().unwrap();
        let data = std::fs::read(&path).unwrap();

        // NITF 2.1 file header (MIL-STD-2500C Table A-1): HL at 354, then
        // NUMI(3) NUMS(3) NUMX(3) NUMT(3) LTSH001(4) LT001(5).
        let field = |offset: usize, len: usize| -> usize {
            std::str::from_utf8(&data[offset..offset + len])
                .unwrap()
                .parse()
                .unwrap()
        };
        let hl = field(354, 6);
        assert_eq!(field(369, 3), 1, "NUMT");
        assert_eq!(field(372, 4), 282, "LTSH001 counts TXSHDL");
        assert_eq!(field(376, 5), 5, "LT001");

        // The subheader ends with TXSHDL = 00000 and the text data follows it.
        assert_eq!(&data[hl..hl + 2], b"TE");
        assert_eq!(&data[hl + 277..hl + 282], b"00000");
        assert_eq!(&data[hl + 282..], b"Hello");

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();
        let keys = reader.get_asset_keys(Some(AssetType::Text), None);
        let meta = reader.get_asset(&keys[0]).unwrap().metadata().entries(None);
        assert_eq!(meta.get("TXSHDL").and_then(|v| v.as_str()), Some("00000"));
    }

    #[test]
    fn split_tres_by_size_all_fit() {
        use crate::jbp::tre::TreEnvelope;

        // Create small TREs that all fit
        let envelopes = vec![
            TreEnvelope::new("TEST01", vec![1, 2, 3]).unwrap(),
            TreEnvelope::new("TEST02", vec![4, 5, 6]).unwrap(),
        ];

        let (fits, overflow) = JBPDatasetWriter::split_tres_by_size(envelopes, 1000);

        assert_eq!(fits.len(), 2);
        assert!(overflow.is_empty());
    }

    #[test]
    fn split_tres_by_size_some_overflow() {
        use crate::jbp::tre::TreEnvelope;

        // Create TREs where only some fit
        // Each envelope is 11 + data.len() bytes
        let envelopes = vec![
            TreEnvelope::new("TEST01", vec![0; 10]).unwrap(), // 21 bytes
            TreEnvelope::new("TEST02", vec![0; 10]).unwrap(), // 21 bytes
            TreEnvelope::new("TEST03", vec![0; 10]).unwrap(), // 21 bytes
        ];

        // Only allow 50 bytes - fits 2 envelopes (42 bytes)
        let (fits, overflow) = JBPDatasetWriter::split_tres_by_size(envelopes, 50);

        assert_eq!(fits.len(), 2);
        assert_eq!(overflow.len(), 1);
        assert_eq!(overflow[0].tag, "TEST03");
    }

    #[test]
    fn split_tres_by_size_splits_at_a_prefix_so_order_survives() {
        use crate::jbp::tre::TreEnvelope;

        // A big envelope that cannot fit, followed by a small one that could. Packing
        // the small one into the leftover room would put it ahead of the big one once
        // the reader concatenates inline + overflow, silently reordering instances of
        // a repeated CETAG.
        let envelopes = vec![
            TreEnvelope::new("FIRST", vec![0; 10]).unwrap(), // 21 bytes
            TreEnvelope::new("BIG", vec![0; 40]).unwrap(),   // 51 bytes — does not fit
            TreEnvelope::new("LAST", vec![0; 10]).unwrap(),  // 21 bytes — would fit
        ];

        let (fits, overflow) = JBPDatasetWriter::split_tres_by_size(envelopes, 50);

        assert_eq!(
            fits.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(),
            vec!["FIRST"]
        );
        assert_eq!(
            overflow.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(),
            vec!["BIG", "LAST"],
            "everything from the first non-fitting envelope on must spill, in order"
        );
    }

    #[test]
    fn split_tres_by_size_none_fit() {
        use crate::jbp::tre::TreEnvelope;

        // Create TREs that are too large
        let envelopes = vec![
            TreEnvelope::new("TEST01", vec![0; 100]).unwrap(), // 111 bytes
        ];

        // Only allow 50 bytes - nothing fits
        let (fits, overflow) = JBPDatasetWriter::split_tres_by_size(envelopes, 50);

        assert!(fits.is_empty());
        assert_eq!(overflow.len(), 1);
    }

    #[test]
    fn patch_overflow_index_writes_at_the_given_offset() {
        // An earlier "???" (user text) is left alone; only the recorded
        // placeholder is written.
        let mut subheader = b"text ??? here ??? more".to_vec();

        JBPDatasetWriter::patch_overflow_index(&mut subheader, 14, 5);

        assert_eq!(&subheader, b"text ??? here 005 more");
    }

    #[test]
    fn patch_overflow_index_large_index() {
        let mut subheader = b"prefix???suffix".to_vec();

        JBPDatasetWriter::patch_overflow_index(&mut subheader, 6, 123);

        assert_eq!(&subheader, b"prefix123suffix");
    }

    // Helper struct for conflict detection tests
    struct ConflictTestMetadataProvider {
        data: HashMap<String, serde_json::Value>,
    }

    impl ConflictTestMetadataProvider {
        fn new() -> Self {
            Self {
                data: HashMap::new(),
            }
        }

        fn with_field(mut self, key: &str, value: serde_json::Value) -> Self {
            self.data.insert(key.to_string(), value);
            self
        }
    }

    impl MetadataProvider for ConflictTestMetadataProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }

        fn entries(&self, _name: Option<&str>) -> HashMap<String, serde_json::Value> {
            self.data.clone()
        }
    }

    struct ConflictTestAssetProvider {
        key: String,
        metadata: Arc<dyn MetadataProvider>,
    }

    impl ConflictTestAssetProvider {
        fn new(key: &str, metadata: Arc<dyn MetadataProvider>) -> Self {
            Self {
                key: key.to_string(),
                metadata,
            }
        }
    }

    impl AssetMetadata for ConflictTestAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }

        fn title(&self) -> &str {
            "Test Asset"
        }

        fn description(&self) -> &str {
            "Test Description"
        }

        fn media_type(&self) -> &str {
            "image/nitf"
        }

        fn roles(&self) -> &[crate::Role] {
            &[]
        }

        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(vec![0u8; 100].into())
        }

        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            self.metadata.clone()
        }
    }

    impl ImageAssetProvider for ConflictTestAssetProvider {
        fn has_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            DlTensor::block_from_bytes([1, 1, 1], self.pixel_value_type(), &[0u8; 1])
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            1
        }
        fn num_columns(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            1
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            crate::types::PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    #[test]
    fn conflict_detection_no_conflicts() {
        let metadata = Arc::new(ConflictTestMetadataProvider::new());
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "RGB".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert!(warnings.is_empty());
    }

    #[test]
    fn conflict_detection_nbands_mismatch() {
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("NBANDS", serde_json::json!(5)),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "RGB".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("NBANDS"));
        assert!(warnings[0].contains("5"));
        assert!(warnings[0].contains("3"));
    }

    #[test]
    fn conflict_detection_pvtype_mismatch() {
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("PVTYPE", serde_json::json!("R")),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("PVTYPE"));
        assert!(warnings[0].contains("R"));
        assert!(warnings[0].contains("INT"));
    }

    #[test]
    fn conflict_detection_nrows_mismatch() {
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("NROWS", serde_json::json!(500)),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("NROWS"));
        assert!(warnings[0].contains("500"));
        assert!(warnings[0].contains("100"));
    }

    #[test]
    fn conflict_detection_ncols_mismatch() {
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("NCOLS", serde_json::json!(800)),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("NCOLS"));
        assert!(warnings[0].contains("800"));
        assert!(warnings[0].contains("200"));
    }

    #[test]
    fn conflict_detection_irep_band_count_mismatch_from_metadata() {
        // Metadata says RGB (expects 3 bands) but provider has 1 band
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("IREP", serde_json::json!("RGB")),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("IREP"));
        assert!(warnings[0].contains("RGB"));
        assert!(warnings[0].contains("1 bands"));
    }

    #[test]
    fn conflict_detection_irep_band_count_mismatch_from_props() {
        // No IREP in metadata, but props.irep is MONO with 3 bands
        let metadata = Arc::new(ConflictTestMetadataProvider::new());
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(), // MONO expects 1 band, but we have 3
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("IREP"));
        assert!(warnings[0].contains("MONO"));
        assert!(warnings[0].contains("3 bands"));
    }

    #[test]
    fn conflict_detection_multiple_conflicts() {
        // Multiple conflicts at once
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new()
                .with_field("NBANDS", serde_json::json!(5))
                .with_field("NROWS", serde_json::json!(999))
                .with_field("NCOLS", serde_json::json!(888)),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "RGB".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 3);
        assert!(warnings.iter().any(|w| w.contains("NBANDS")));
        assert!(warnings.iter().any(|w| w.contains("NROWS")));
        assert!(warnings.iter().any(|w| w.contains("NCOLS")));
    }

    #[test]
    fn conflict_detection_string_values_parsed() {
        // Test that string values in metadata are parsed correctly
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new()
                .with_field("NBANDS", serde_json::json!("5"))
                .with_field("NROWS", serde_json::json!("  999  ")),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "RGB".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn conflict_detection_matching_values_no_warning() {
        // When metadata values match provider values, no warnings
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new()
                .with_field("NBANDS", serde_json::json!(3))
                .with_field("NROWS", serde_json::json!(100))
                .with_field("NCOLS", serde_json::json!(200))
                .with_field("PVTYPE", serde_json::json!("INT"))
                .with_field("IREP", serde_json::json!("RGB")),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 3,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "RGB".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert!(warnings.is_empty());
    }

    #[test]
    fn conflict_detection_multi_irep_no_warning() {
        // MULTI IREP can have any number of bands
        let metadata = Arc::new(
            ConflictTestMetadataProvider::new().with_field("IREP", serde_json::json!("MULTI")),
        );
        let provider = ConflictTestAssetProvider::new("test", metadata);
        let asset = QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };

        let props = ImageProperties {
            nrows: 100,
            ncols: 200,
            nbands: 10, // Any number of bands is valid for MULTI
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MULTI".to_string(),
            nppbh: 200,
            nppbv: 100,
        };

        let warnings = JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props);
        assert!(warnings.is_empty());
    }

    /// Integration test: Write NITF with BufferedImageAssetProvider, read back with JBPDatasetReader,
    /// and verify pixel data matches.
    /// **Validates: Requirements 4.1-4.5, 7.1-7.4**
    #[test]
    fn writer_round_trip_with_buffered_image_provider() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use crate::types::AssetType;

        let dir = tempdir().unwrap();
        let path = dir.path().join("round_trip_test.ntf");

        // Create a small test image: 16x16 pixels, 3 bands, 8-bit
        let config = MemoryImageConfig::new(16, 16)
            .with_bands(3)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test_image", config);

        // Create test pixel data in BSQ format (band-sequential)
        // Band 0: all 100, Band 1: all 150, Band 2: all 200
        let pixels_per_band = 16 * 16;
        let mut bsq_data = Vec::with_capacity(pixels_per_band * 3);
        bsq_data.extend(std::iter::repeat_n(100u8, pixels_per_band));
        bsq_data.extend(std::iter::repeat_n(150u8, pixels_per_band));
        bsq_data.extend(std::iter::repeat_n(200u8, pixels_per_band));

        // Set the full image data
        provider.set_full_image_bytes(&bsq_data).unwrap();

        // Write the NITF file
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "test_image",
                AssetProvider::Image(Arc::new(provider)),
                "Test Image",
                "Round-trip test",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        // Read the file back
        let data = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();

        // Verify we have one image asset
        let asset_keys = reader.get_asset_keys(Some(AssetType::Image), None);
        assert_eq!(asset_keys.len(), 1);

        // Get the image asset
        let asset = reader.get_asset(&asset_keys[0]).unwrap();

        // Get the ImageAssetProvider via the enum's typed accessor
        let image_provider = asset.as_image().expect("Asset should be an image provider");

        // Verify dimensions
        assert_eq!(image_provider.num_columns(), 16);
        assert_eq!(image_provider.num_rows(), 16);
        assert_eq!(image_provider.num_bands(), 3);
        assert_eq!(image_provider.num_bits_per_pixel(), 8);

        // Read back the pixel data (block 0,0) - get all bands
        let (block_data, shape) = image_provider
            .get_block(0, 0, 0, None)
            .unwrap()
            .into_test_parts();

        // Verify shape - [bands, rows, cols] (CHW format)
        assert_eq!(shape, [3, 16, 16]);

        // The block data is in BSQ format (band-sequential)
        // Band 0: all 100, Band 1: all 150, Band 2: all 200
        assert_eq!(block_data.len(), 16 * 16 * 3);

        let pixels_per_band = 16 * 16;
        // Verify pixel values - check first few pixels of each band
        for pixel_idx in 0..10 {
            assert_eq!(
                block_data[pixel_idx], 100,
                "Band 0 value mismatch at pixel {}",
                pixel_idx
            );
            assert_eq!(
                block_data[pixels_per_band + pixel_idx],
                150,
                "Band 1 value mismatch at pixel {}",
                pixel_idx
            );
            assert_eq!(
                block_data[2 * pixels_per_band + pixel_idx],
                200,
                "Band 2 value mismatch at pixel {}",
                pixel_idx
            );
        }
    }

    #[test]
    fn writer_round_trip_tre_metadata() {
        use crate::buffered::{
            BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
        };
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use crate::types::AssetType;

        let dir = tempdir().unwrap();
        let path = dir.path().join("tre_round_trip.ntf");

        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(16, 16);

        let metadata = BufferedMetadataProvider::new();
        metadata.set(
            "GEOLOB",
            serde_json::json!({
                "ARV": "000360000",
                "BRV": "000180000",
                "LSO": "-077.0000000000",
                "PSO": "+038.0000000000"
            }),
        );

        let provider =
            BufferedImageAssetProvider::new("test_image", config).with_metadata(Arc::new(metadata));
        provider
            .set_full_image_bytes(&vec![128u8; 16 * 16])
            .unwrap();

        let registry = Arc::new(StructureRegistry::new());
        let mut writer =
            JBPDatasetWriter::with_registry(&path, NitfFormat::Nitf21, registry).unwrap();
        writer
            .add_asset(
                "test_image",
                AssetProvider::Image(Arc::new(provider)),
                "Test",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        let data = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();
        let asset_keys = reader.get_asset_keys(Some(AssetType::Image), None);
        let asset = reader.get_asset(&asset_keys[0]).unwrap();
        let meta = asset.as_image().unwrap().metadata().entries(None);

        assert!(
            meta.contains_key("GEOLOB"),
            "GEOLOB TRE not found in roundtrip. Keys: {:?}",
            meta.keys().collect::<Vec<_>>()
        );
        let geolob = meta["GEOLOB"].as_object().unwrap();
        assert_eq!(geolob["ARV"], "000360000");
        assert_eq!(geolob["BRV"], "000180000");
        assert_eq!(geolob["LSO"], "-077.0000000000");
        assert_eq!(geolob["PSO"], "+038.0000000000");
    }

    #[test]
    fn writer_round_trip_tre_metadata_with_embedded_null() {
        use crate::buffered::{
            BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
        };
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use crate::types::AssetType;

        let dir = tempdir().unwrap();
        let path = dir.path().join("tre_round_trip_nulls.ntf");

        let config = MemoryImageConfig::new(16, 16)
            .with_bands(1)
            .with_block_size(16, 16);

        let metadata = BufferedMetadataProvider::new();
        metadata.set(
            "NBLOCA",
            serde_json::json!({
                "FRAME_1_OFFSET": 439,
                "NUMBER_OF_FRAMES": 1
            }),
        );

        let provider =
            BufferedImageAssetProvider::new("test_image", config).with_metadata(Arc::new(metadata));
        provider
            .set_full_image_bytes(&vec![128u8; 16 * 16])
            .unwrap();

        let registry = Arc::new(StructureRegistry::new());
        let mut writer =
            JBPDatasetWriter::with_registry(&path, NitfFormat::Nitf21, registry).unwrap();
        writer
            .add_asset(
                "test_image",
                AssetProvider::Image(Arc::new(provider)),
                "Test",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        let data = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(data)).unwrap();
        let asset_keys = reader.get_asset_keys(Some(AssetType::Image), None);
        let asset = reader.get_asset(&asset_keys[0]).unwrap();
        let meta = asset.as_image().unwrap().metadata().entries(None);

        assert!(
            meta.contains_key("NBLOCA"),
            "NBLOCA TRE not found in roundtrip. Keys: {:?}",
            meta.keys().collect::<Vec<_>>()
        );
        let nbloca = meta["NBLOCA"].as_object().unwrap();
        assert_eq!(nbloca["FRAME_1_OFFSET"], 439);
        assert_eq!(nbloca["NUMBER_OF_FRAMES"], 1);
    }

    // ---- File-header TRE writing (UDHD / XHD) -----------------------------

    /// Byte offsets into a NITF 2.1 file header carrying exactly one image
    /// segment and no graphic/text/DES/RES segments. Derived from the field
    /// widths in `calculate_header_length`.
    mod file_header_offsets {
        /// FL — file length (12 bytes).
        pub const FL: usize = 342;
        /// HL — header length (6 bytes), immediately after FL.
        pub const HL: usize = FL + 12;
        /// UDHDL — user defined header data length (5 bytes).
        pub const UDHDL: usize = 394;
        /// XHDL — extended header data length (5 bytes).
        pub const XHDL: usize = 399;
        /// Header length with both TRE container fields empty.
        pub const BARE_HEADER_LEN: usize = 404;
        /// Bytes one DES entry adds to the header: LDSH (4) + LD (9). Every
        /// offset from `UDHDL` onwards shifts by this much per DES segment, so a
        /// file that spills TREs into a `TRE_OVERFLOW` DES pays it once.
        pub const DES_INFO_ENTRY: usize = 4 + 9;
    }

    /// CSDIDA CEDATA, 70 bytes, matching the values set by
    /// [`csdida_metadata`]. Mirrors the TRE in the upstream report.
    const CSDIDA_CEDATA: &str =
        "26JUL2021WV0303000AAP1000020210726022422202107260354210001NN4.54.0    ";

    /// A CSDIDA TRE as CETAG-keyed nested-dict metadata.
    fn csdida_metadata() -> serde_json::Value {
        serde_json::json!({
            "DAY": "26",
            "MONTH": "JUL",
            "YEAR": "2021",
            "PLATFORM_CODE": "WV",
            "VEHICLE_ID": "03",
            "PASS": "03",
            "OPERATION": "000",
            "SENSOR_ID": "AA",
            "PRODUCT_ID": "P1",
            "RESERVED_1": "0000",
            "TIME": "20210726022422",
            "PROCESS_TIME": "20210726035421",
            "RESERVED_2": "00",
            "RESERVED_3": "01",
            "RESERVED_4": "N",
            "RESERVED_5": "N",
            "SOFTWARE_VERSION_NUMBER": "4.54.0"
        })
    }

    /// Write an 8x8 single-band NITF 2.1 file with the given dataset-level
    /// metadata provider, returning the raw file bytes.
    fn write_nitf_with_file_metadata(
        path: &Path,
        file_metadata: Option<Arc<dyn MetadataProvider>>,
    ) -> Vec<u8> {
        write_with_format_and_file_metadata(path, NitfFormat::Nitf21, file_metadata)
    }

    /// Write an 8x8 single-band file in `format` with the given dataset-level
    /// metadata provider, returning the raw file bytes.
    ///
    /// Both `.ksy` file-header definitions name `UDHDL`/`UDHD`/`XHDL`/`XHDLOFL`/
    /// `XHD` identically and place them at the same offsets, so NITF 2.1 and
    /// NSIF 1.0 share every byte assertion in these tests.
    fn write_with_format_and_file_metadata(
        path: &Path,
        format: NitfFormat,
        file_metadata: Option<Arc<dyn MetadataProvider>>,
    ) -> Vec<u8> {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8);
        let provider = BufferedImageAssetProvider::new("test_image", config);
        provider.set_full_image_bytes(&[7u8; 8 * 8]).unwrap();

        let registry = Arc::new(StructureRegistry::new());
        let mut writer = JBPDatasetWriter::with_registry(path, format, registry).unwrap();
        if let Some(metadata) = file_metadata {
            writer.set_metadata(metadata).unwrap();
        }
        writer
            .add_asset(
                "test_image",
                AssetProvider::Image(Arc::new(provider)),
                "Test",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        std::fs::read(path).unwrap()
    }

    #[test]
    fn writer_file_header_tre_written_to_xhd() {
        use crate::buffered::BufferedMetadataProvider;
        use file_header_offsets as off;

        let dir = tempdir().unwrap();
        let path = dir.path().join("file_header_tre.ntf");

        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("CSDIDA", csdida_metadata());

        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        // One CSDIDA envelope: CETAG (6) + CEL (5) + CEDATA (70).
        let payload = [b"CSDIDA00070".as_slice(), CSDIDA_CEDATA.as_bytes()].concat();
        assert_eq!(payload.len(), 81);

        // XHD costs the 3-byte XHDLOFL subfield plus the payload on top of the
        // bare header.
        let expected_hl = off::BARE_HEADER_LEN + 3 + payload.len();
        assert_eq!(
            &bytes[off::HL..off::HL + 6],
            format!("{:06}", expected_hl).as_bytes(),
            "HL"
        );
        assert_eq!(
            &bytes[off::FL..off::FL + 12],
            format!("{:012}", bytes.len()).as_bytes(),
            "FL"
        );

        // All file-header TREs go to XHD, so UDHDL stays 00000 with no UDHOFL.
        assert_eq!(&bytes[off::UDHDL..off::UDHDL + 5], b"00000", "UDHDL");
        // XHDL counts the 3-byte XHDLOFL subfield along with the payload.
        assert_eq!(
            &bytes[off::XHDL..off::XHDL + 5],
            format!("{:05}", payload.len() + 3).as_bytes(),
            "XHDL"
        );
        let xhdlofl = off::XHDL + 5;
        assert_eq!(&bytes[xhdlofl..xhdlofl + 3], b"000", "XHDLOFL");
        let xhd = xhdlofl + 3;
        assert_eq!(&bytes[xhd..xhd + payload.len()], payload, "XHD");
        // The payload is the last thing in the header.
        assert_eq!(xhd + payload.len(), expected_hl);
    }

    #[test]
    fn writer_without_file_metadata_emits_empty_tre_container_fields() {
        use file_header_offsets as off;

        let dir = tempdir().unwrap();
        let path = dir.path().join("no_file_metadata.ntf");
        let bytes = write_nitf_with_file_metadata(&path, None);

        assert_eq!(
            &bytes[off::HL..off::HL + 6],
            format!("{:06}", off::BARE_HEADER_LEN).as_bytes(),
            "HL"
        );
        assert_eq!(
            &bytes[off::FL..off::FL + 12],
            format!("{:012}", bytes.len()).as_bytes(),
            "FL"
        );
        // Both container fields collapse to a bare 00000 with no *OFL subfield,
        // and the header ends there — byte-identical to output produced before
        // file-header TRE support existed.
        assert_eq!(
            &bytes[off::UDHDL..off::BARE_HEADER_LEN],
            b"0000000000",
            "UDHDL + XHDL"
        );
    }

    #[test]
    fn writer_file_metadata_without_tres_leaves_header_unchanged() {
        use crate::buffered::BufferedMetadataProvider;
        use file_header_offsets as off;

        let dir = tempdir().unwrap();

        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("FTITLE", serde_json::json!("No TREs here"));
        let with_metadata = write_nitf_with_file_metadata(
            &dir.path().join("scalar_only.ntf"),
            Some(Arc::new(file_metadata)),
        );
        let without_metadata = write_nitf_with_file_metadata(&dir.path().join("bare.ntf"), None);

        assert_eq!(with_metadata.len(), without_metadata.len());
        assert_eq!(
            &with_metadata[off::UDHDL..off::BARE_HEADER_LEN],
            b"0000000000",
            "UDHDL + XHDL"
        );
        assert_eq!(
            &with_metadata[off::HL..off::HL + 6],
            &without_metadata[off::HL..off::HL + 6],
            "HL"
        );
    }

    #[test]
    fn writer_skips_unknown_file_header_tres() {
        use crate::buffered::BufferedMetadataProvider;
        use file_header_offsets as off;

        let dir = tempdir().unwrap();
        let path = dir.path().join("unknown_file_tre.ntf");

        // ZZZZZZ has no registry definition and is not in the reader's raw form,
        // so there is nothing to write it from; it is dropped with a warning rather
        // than failing the write. Same behavior as segment TREs.
        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("ZZZZZZ", serde_json::json!({ "SOMEFIELD": "1" }));

        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        assert_eq!(
            &bytes[off::UDHDL..off::BARE_HEADER_LEN],
            b"0000000000",
            "UDHDL + XHDL"
        );
        assert_eq!(
            &bytes[off::HL..off::HL + 6],
            format!("{:06}", off::BARE_HEADER_LEN).as_bytes(),
            "HL"
        );
    }

    // ---- File-header TRE round trips --------------------------------------

    /// A SYSIDA TRE as CETAG-keyed nested-dict metadata. Its identifier fields
    /// are sized by sibling length fields, so pairing it with the fixed-width
    /// CSDIDA exercises both shapes. SYSIDA + CSDIDA is also the pair carried
    /// in the file header of the file in the upstream report.
    fn sysida_metadata() -> serde_json::Value {
        serde_json::json!({
            "PLATFORM_ID_LEN": "003",
            "PLATFORM_ID": "WV3",
            "PAYLOAD_ID_LEN": "000",
            "SENSOR_ID_LEN": "003",
            "SENSOR_ID": "PAN"
        })
    }

    /// Assert that a read-back file header exposes both TREs written by
    /// [`round_trip_file_header_tres`] with every field value intact.
    fn assert_round_tripped_tres(entries: &HashMap<String, serde_json::Value>) {
        let csdida = entries
            .get("CSDIDA")
            .expect("CSDIDA should survive the round trip")
            .as_object()
            .expect("CSDIDA should be a nested dict");
        assert_eq!(csdida["DAY"], "26");
        assert_eq!(csdida["MONTH"], "JUL");
        assert_eq!(csdida["YEAR"], "2021");
        assert_eq!(csdida["PLATFORM_CODE"], "WV");
        assert_eq!(csdida["VEHICLE_ID"], "03");
        assert_eq!(csdida["PASS"], "03");
        assert_eq!(csdida["OPERATION"], "000");
        assert_eq!(csdida["SENSOR_ID"], "AA");
        assert_eq!(csdida["PRODUCT_ID"], "P1");
        assert_eq!(csdida["RESERVED_1"], "0000");
        assert_eq!(csdida["TIME"], "20210726022422");
        assert_eq!(csdida["PROCESS_TIME"], "20210726035421");
        assert_eq!(csdida["RESERVED_2"], "00");
        assert_eq!(csdida["RESERVED_3"], "01");
        assert_eq!(csdida["RESERVED_4"], "N");
        assert_eq!(csdida["RESERVED_5"], "N");
        // SOFTWARE_VERSION_NUMBER is 10 bytes; the writer pads the value out.
        assert_eq!(csdida["SOFTWARE_VERSION_NUMBER"], "4.54.0    ");

        let sysida = entries
            .get("SYSIDA")
            .expect("SYSIDA should survive the round trip")
            .as_object()
            .expect("SYSIDA should be a nested dict");
        assert_eq!(sysida["PLATFORM_ID_LEN"], "003");
        assert_eq!(sysida["PLATFORM_ID"], "WV3");
        assert_eq!(sysida["PAYLOAD_ID_LEN"], "000");
        assert_eq!(sysida["SENSOR_ID_LEN"], "003");
        assert_eq!(sysida["SENSOR_ID"], "PAN");
    }

    /// Write a file carrying CSDIDA and SYSIDA as file-level metadata, read it
    /// back, and assert both TREs round-trip through XHD with their field
    /// values intact.
    fn round_trip_file_header_tres(format: NitfFormat, file_name: &str) {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        let dir = tempdir().unwrap();
        let path = dir.path().join(file_name);

        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("CSDIDA", csdida_metadata());
        file_metadata.set("SYSIDA", sysida_metadata());

        let bytes =
            write_with_format_and_file_metadata(&path, format, Some(Arc::new(file_metadata)));

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes.clone())).unwrap();
        let entries = reader.metadata().entries(None);

        assert_round_tripped_tres(&entries);

        // Both TREs went to XHD, so UDHD stays a bare 00000 and XHDL accounts
        // for the two envelopes plus the 3-byte XHDLOFL subfield. CSDIDA is
        // 6 + 5 + 70 = 81 bytes, SYSIDA is 6 + 5 + 15 = 26.
        assert_eq!(&bytes[off::UDHDL..off::UDHDL + 5], b"00000", "UDHDL");
        assert_eq!(entries["UDHDL"], "00000");
        assert_eq!(entries["XHDL"], format!("{:05}", 81 + 26 + 3));

        // The raw XHD field is hex, and envelope order is not guaranteed, so
        // assert each envelope appears somewhere in it.
        let xhd_hex = entries["XHD"].as_str().unwrap();
        for (tag, cel) in [("CSDIDA", "00070"), ("SYSIDA", "00015")] {
            let envelope_hex: String = format!("{}{}", tag, cel)
                .bytes()
                .map(|b| format!("{:02x}", b))
                .collect();
            assert!(
                xhd_hex.contains(&envelope_hex),
                "XHD should contain the {} envelope header",
                tag
            );
        }
    }

    #[test]
    fn file_header_tres_round_trip_nitf21() {
        round_trip_file_header_tres(NitfFormat::Nitf21, "round_trip.ntf");
    }

    #[test]
    fn file_header_tres_round_trip_nsif10() {
        round_trip_file_header_tres(NitfFormat::Nsif10, "round_trip.nsif");
    }

    #[test]
    fn file_header_tres_round_trip_nsif11() {
        round_trip_file_header_tres(NitfFormat::Nsif11, "round_trip.nsif");
    }

    /// The FHDR + FVER a writer for `format` emits when the file metadata
    /// carries `fver` (or no FVER at all).
    fn written_magic(format: NitfFormat, fver: Option<&str>) -> Vec<u8> {
        use crate::buffered::BufferedMetadataProvider;

        let dir = tempdir().unwrap();
        let path = dir.path().join("magic.nsif");
        let file_metadata = fver.map(|fver| {
            let metadata = BufferedMetadataProvider::new();
            metadata.set("FVER", serde_json::json!(fver));
            Arc::new(metadata) as Arc<dyn MetadataProvider>
        });
        let bytes = write_with_format_and_file_metadata(&path, format, file_metadata);
        bytes[..9].to_vec()
    }

    #[test]
    fn nsif_writer_defaults_to_its_own_version() {
        assert_eq!(written_magic(NitfFormat::Nsif11, None), b"NSIF01.01");
        assert_eq!(written_magic(NitfFormat::Nsif10, None), b"NSIF01.00");
    }

    /// A copy of an NSIF file carries the source FVER in its file metadata, and
    /// the writer keeps that version.
    #[test]
    fn nsif_writer_keeps_the_metadata_nsif_version() {
        assert_eq!(
            written_magic(NitfFormat::Nsif11, Some("01.00")),
            b"NSIF01.00"
        );
        assert_eq!(
            written_magic(NitfFormat::Nsif10, Some("01.01")),
            b"NSIF01.01"
        );
    }

    /// An FVER that names no NSIF version (a NITF source, or garbage) leaves the
    /// writer's own version, and a NITF writer ignores FVER entirely.
    #[test]
    fn writer_ignores_an_fver_of_another_format() {
        assert_eq!(
            written_magic(NitfFormat::Nsif11, Some("02.10")),
            b"NSIF01.01"
        );
        assert_eq!(
            written_magic(NitfFormat::Nsif11, Some("99.99")),
            b"NSIF01.01"
        );
        assert_eq!(
            written_magic(NitfFormat::Nitf21, Some("01.00")),
            b"NITF02.10"
        );
    }

    /// ECS-A header fields hold one character per byte (JBP §4.6.3.1). A file
    /// header whose FTITLE starts with the bytes 0xC2 0xBF reads as the two
    /// characters "Â¿" (not the UTF-8 "¿") and writes back byte for byte. The
    /// same holds for the other ECS-A fields, including security fields such
    /// as FSCODE and FSDGDT and the originator fields, and for the binary
    /// FBKGC, which the reader exposes as hex.
    #[test]
    fn file_header_ecs_a_fields_round_trip_byte_for_byte() {
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        let dir = tempdir().unwrap();
        let mut original = write_with_format_and_file_metadata(
            &dir.path().join("original.ntf"),
            NitfFormat::Nitf21,
            None,
        );
        // Patch ECS-A content into fixed-width fields; lengths are unchanged.
        const FTITLE: usize = 39;
        const FSCODE: usize = 122;
        const FSDGDT: usize = 170;
        const ONAME: usize = 300;
        const OPHONE: usize = 324;
        // FBKGC is binary, not ECS-A, but rides along: the reader exposes it
        // as hex and the writer must decode that back to the same 3 bytes.
        const FBKGC: usize = 297;
        for (offset, value) in [
            (FBKGC, &b"\x00\x7f\x00"[..]),
            (FTITLE, b"\xC2\xBF title"),
            (FSCODE, b"\xC2\xBF\xC2\xBF"),
            (FSDGDT, b"\xC2\xBF"),
            (ONAME, b"Ren\xE9e \xB5"),
            (OPHONE, b"\xC2\xBF"),
        ] {
            original[offset..offset + value.len()].copy_from_slice(value);
        }

        let reader =
            JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(original.clone())).unwrap();
        let metadata = reader.metadata();
        let entries = metadata.entries(None);
        let ftitle = entries["FTITLE"].as_str().unwrap();
        assert_eq!(ftitle.trim_end(), "\u{C2}\u{BF} title");
        assert_eq!(ftitle.chars().count(), 80, "one character per byte");
        assert_eq!(entries["FSCODE"].as_str().unwrap().trim_end(), "Â¿Â¿");
        assert_eq!(entries["FSDGDT"].as_str().unwrap().trim_end(), "Â¿");
        assert_eq!(entries["ONAME"].as_str().unwrap().trim_end(), "Renée µ");
        assert_eq!(entries["OPHONE"].as_str().unwrap().trim_end(), "Â¿");
        assert_eq!(entries["FBKGC"], "007f00");

        let copy = write_with_format_and_file_metadata(
            &dir.path().join("copy.ntf"),
            NitfFormat::Nitf21,
            Some(metadata),
        );
        let hl: usize = std::str::from_utf8(&original[off::HL..off::HL + 6])
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(&copy[FBKGC..FBKGC + 3], b"\x00\x7f\x00", "FBKGC");
        assert_eq!(&copy[..hl], &original[..hl], "file header");
        assert_eq!(copy.len(), original.len());
    }

    /// A TRE read out of `UDHD` is written back into `XHD` and still survives.
    ///
    /// The writer places every file-header TRE in XHD — the spec-preferred
    /// field, since several STDI-0002 appendices require it and none requires
    /// UDHD (see the [`FileHeaderTres`] doc comment). Reading a UDHD-sourced
    /// TRE and writing it back therefore relocates it, which this test pins
    /// down: the CETAG and its field values are preserved, only the container
    /// field changes.
    #[test]
    fn udhd_sourced_tre_is_rewritten_into_xhd() {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::tests::{create_minimal_nitf_header_with_tres, MinimalNitfTres};
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        // A synthetic source file with SYSIDA in UDHD and CSDIDA in XHD, built
        // from independently asserted bytes rather than by our own writer.
        let udhd = [b"SYSIDA00015".as_slice(), b"003WV3000003PAN".as_slice()].concat();
        let xhd = [b"CSDIDA00070".as_slice(), CSDIDA_CEDATA.as_bytes()].concat();
        let source = create_minimal_nitf_header_with_tres(
            1,
            0,
            0,
            0,
            0,
            &MinimalNitfTres {
                udhd: &udhd,
                xhd: &xhd,
                ..Default::default()
            },
        );
        let source_reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(source)).unwrap();
        let source_entries = source_reader.metadata().entries(None);

        // Feed just the decoded CETAG entries back to the writer, which is the
        // convention a caller copying metadata between files would use.
        let file_metadata = BufferedMetadataProvider::new();
        for tag in ["SYSIDA", "CSDIDA"] {
            file_metadata.set(tag, source_entries[tag].clone());
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("relocated.ntf");
        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes.clone())).unwrap();
        let entries = reader.metadata().entries(None);
        assert_round_tripped_tres(&entries);

        // The UDHD-sourced TRE moved to XHD.
        assert_eq!(&bytes[off::UDHDL..off::UDHDL + 5], b"00000", "UDHDL");
        assert_eq!(entries["XHDL"], format!("{:05}", 81 + 26 + 3));
    }

    // ---- File-header TRE overflow ------------------------------------------

    /// A SECURA TRE, as CETAG-keyed nested-dict metadata, whose `SECURITY` field
    /// is `seclen` bytes long.
    ///
    /// SECURA is the lever these overflow tests need: it is a known TRE the spec
    /// allows in the file header (STDI-0002 Vol 1 App. AI) and its `SECURITY`
    /// field is sized `SECLEN.to_i`, so the envelope can be grown to any chosen
    /// size. CEDATA is `14 + 9 + 207 + 8 + 8 + 5 + SECLEN` = `251 + seclen`, and
    /// the envelope adds CETAG (6) + CEL (5) on top.
    fn secura_metadata(seclen: usize) -> serde_json::Value {
        serde_json::json!({
            "FDATTIM": "20240101120000",
            "FORMATVER": "NITF02.10",
            "SECFLDS": " ".repeat(207),
            "SECSTD": "ARH.XML",
            "SECCOMP": "",
            "SECLEN": format!("{:05}", seclen),
            // `bytes`-typed fields round-trip as lowercase hex; 0x41 is 'A'.
            "SECURITY": "41".repeat(seclen),
        })
    }

    /// Envelope size of the SECURA produced by [`secura_metadata`].
    fn secura_envelope_len(seclen: usize) -> usize {
        6 + 5 + 251 + seclen
    }

    /// Locate the `TRE_OVERFLOW` DES subheader in a written file and assert its
    /// `DESOFLW`/`DESITEM` fields, returning nothing.
    ///
    /// Field offsets within the DES subheader follow `create_overflow_des`:
    /// DE (2) + DESID (25) + DESVER (2) + security (167) puts DESOFLW at 196 and
    /// DESITEM at 202.
    fn assert_tre_overflow_des(bytes: &[u8], expected_desoflw: &str) {
        const DESID: &[u8] = b"DETRE_OVERFLOW             01";
        let start = bytes
            .windows(DESID.len())
            .position(|w| w == DESID)
            .expect("a TRE_OVERFLOW DES subheader should be present");

        assert_eq!(
            &bytes[start + 196..start + 202],
            expected_desoflw.as_bytes(),
            "DESOFLW"
        );
        assert_eq!(&bytes[start + 202..start + 205], b"000", "DESITEM");
        assert_eq!(&bytes[start + 205..start + 209], b"0000", "DESSHL");
    }

    /// TREs that do not all fit inline spill into a `TRE_OVERFLOW` DES, and every
    /// one of them comes back on read.
    ///
    /// This exercises both formerly dead overflow paths at once: the file-header
    /// branch of `create_overflow_des` on write, and
    /// `overflow::get_file_header_overflow_indices` on read.
    #[test]
    fn file_header_tres_overflow_into_des_and_round_trip() {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        // Sized so SECURA alone fits inline but SECURA + CSDIDA (81 bytes) does
        // not, forcing exactly one of the two into the overflow DES.
        const SECLEN: usize = 99_700;
        let secura_len = secura_envelope_len(SECLEN);
        assert!(secura_len <= MAX_XHD_TRE_SIZE);
        assert!(secura_len + 81 > MAX_XHD_TRE_SIZE);

        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("CSDIDA", csdida_metadata());
        file_metadata.set("SECURA", secura_metadata(SECLEN));

        let dir = tempdir().unwrap();
        let path = dir.path().join("overflow.ntf");
        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes.clone())).unwrap();
        let entries = reader.metadata().entries(None);

        // Both TREs survive, whichever side of the split each landed on.
        let csdida = entries["CSDIDA"].as_object().expect("CSDIDA nested dict");
        assert_eq!(csdida["TIME"], "20210726022422");
        let secura = entries["SECURA"].as_object().expect("SECURA nested dict");
        assert_eq!(secura["SECLEN"], format!("{:05}", SECLEN));
        assert_eq!(secura["SECURITY"], "41".repeat(SECLEN));

        // Exactly one overflow DES was added, and it is a well-formed
        // TRE_OVERFLOW pointing at the file header's extended data field.
        assert_eq!(reader.segment_offsets().des.len(), 1);
        assert_tre_overflow_des(&bytes, "XHD   ");

        // UDHD is untouched; XHDL covers the XHDLOFL subfield plus whichever
        // envelope stayed inline, and XHDLOFL names the 1-based DES index. The
        // overflow DES adds a header entry, so both fields sit one entry later
        // than in a DES-less file.
        let udhdl = off::UDHDL + off::DES_INFO_ENTRY;
        let xhdl = off::XHDL + off::DES_INFO_ENTRY;
        assert_eq!(&bytes[udhdl..udhdl + 5], b"00000", "UDHDL");
        let inline_len: usize = entries["XHDL"]
            .as_str()
            .unwrap()
            .parse::<usize>()
            .map(|xhdl| xhdl - 3)
            .unwrap();
        assert!(
            inline_len == 81 || inline_len == secura_len,
            "one whole envelope should be inline, got {inline_len} bytes"
        );
        assert_eq!(&bytes[xhdl + 5..xhdl + 8], b"001", "XHDLOFL");
    }

    /// A single envelope larger than the inline cap goes entirely to the
    /// overflow DES, leaving `XHDL` at its `00003` minimum.
    ///
    /// A TRE must never be split between an inline field and an overflow DES
    /// (JBP-2021.2-037, and STDI-0002 Vol 1 spells it out with a worked
    /// counter-example), so there is nothing to keep inline here.
    #[test]
    fn oversized_single_file_header_tre_goes_entirely_to_overflow() {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        // SECLEN's maximum per STDI-0002 Vol 1 App. AI; the resulting envelope is
        // 99999 bytes, three over the 99996-byte inline cap.
        const SECLEN: usize = 99_737;
        assert!(secura_envelope_len(SECLEN) > MAX_XHD_TRE_SIZE);

        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("SECURA", secura_metadata(SECLEN));

        let dir = tempdir().unwrap();
        let path = dir.path().join("oversized.ntf");
        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        // XHDL is the bare 00003 — the XHDLOFL subfield with no payload behind
        // it. Over the bare header, HL grows by that 3-byte subfield plus the
        // overflow DES's own header entry, which also shifts XHDL along.
        let xhdl = off::XHDL + off::DES_INFO_ENTRY;
        assert_eq!(&bytes[xhdl..xhdl + 5], b"00003", "XHDL");
        assert_eq!(&bytes[xhdl + 5..xhdl + 8], b"001", "XHDLOFL");
        assert_eq!(
            &bytes[off::HL..off::HL + 6],
            format!("{:06}", off::BARE_HEADER_LEN + off::DES_INFO_ENTRY + 3).as_bytes(),
            "HL"
        );
        assert_eq!(
            &bytes[off::FL..off::FL + 12],
            format!("{:012}", bytes.len()).as_bytes(),
            "FL"
        );
        assert_tre_overflow_des(&bytes, "XHD   ");

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let entries = reader.metadata().entries(None);
        let secura = entries["SECURA"].as_object().expect("SECURA nested dict");
        assert_eq!(secura["SECURITY"], "41".repeat(SECLEN));
    }

    /// The reader's raw form of a TRE it has no definition for.
    fn raw_tre(cedata: &[u8]) -> serde_json::Value {
        let hex: String = cedata.iter().map(|b| format!("{b:02x}")).collect();
        serde_json::json!({"_raw": hex, "_length": cedata.len()})
    }

    /// A TRE with no definition, in the raw form the reader exposes it as, is
    /// written to the file header verbatim and reads back unchanged.
    #[test]
    fn unknown_file_header_tre_round_trips_byte_identical() {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        // Arbitrary bytes, including ones no BCS field would allow.
        let cedata = [0x00, 0xff, b'A', b' ', 0x7f, 0x80, b'9'];
        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("ZZTEST", raw_tre(&cedata));

        let dir = tempdir().unwrap();
        let path = dir.path().join("unknown_tre.ntf");
        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        let envelope = [b"ZZTEST00007".as_slice(), &cedata].concat();
        assert_eq!(
            &bytes[off::XHDL..off::XHDL + 5],
            format!("{:05}", 3 + envelope.len()).as_bytes(),
            "XHDL"
        );
        assert_eq!(
            &bytes[off::XHDL + 8..off::XHDL + 8 + envelope.len()],
            envelope.as_slice(),
            "the envelope is written verbatim after XHDLOFL"
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        assert_eq!(reader.metadata().get_all("ZZTEST"), vec![raw_tre(&cedata)]);
    }

    /// An unknown TRE still has a length, so it takes part in the overflow
    /// budget: one too large for the inline field goes whole to the DES.
    #[test]
    fn oversized_unknown_file_header_tre_goes_entirely_to_overflow() {
        use crate::buffered::BufferedMetadataProvider;
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use file_header_offsets as off;

        // 11 + 99990 bytes is over the 99996-byte inline cap.
        let cedata = vec![0x5a; 99_990];
        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("CSDIDA", csdida_metadata());
        file_metadata.set("ZZTEST", raw_tre(&cedata));

        let dir = tempdir().unwrap();
        let path = dir.path().join("unknown_overflow.ntf");
        let bytes = write_nitf_with_file_metadata(&path, Some(Arc::new(file_metadata)));

        // CSDIDA (81 bytes) stays inline; the unknown TRE is in the overflow DES.
        let xhdl = off::XHDL + off::DES_INFO_ENTRY;
        assert_eq!(&bytes[xhdl..xhdl + 5], format!("{:05}", 3 + 81).as_bytes());
        assert_eq!(&bytes[xhdl + 5..xhdl + 8], b"001", "XHDLOFL");
        assert_tre_overflow_des(&bytes, "XHD   ");
        let envelope_header = b"ZZTEST99990";
        assert!(bytes
            .windows(envelope_header.len())
            .any(|w| w == envelope_header));

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let entries = reader.metadata().entries(None);
        assert_eq!(entries["ZZTEST"], raw_tre(&cedata));
        assert_eq!(entries["CSDIDA"]["TIME"], "20210726022422");
    }

    /// In an image subheader, unknown TREs keep their place among known ones,
    /// and a known-tag TRE in raw form is written as is, not re-encoded.
    #[test]
    fn unknown_image_tres_round_trip_in_order() {
        use crate::buffered::{
            BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
        };
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;
        use crate::types::AssetType;

        let first = b"first".to_vec();
        let second = vec![0x01, 0x02];
        let metadata = BufferedMetadataProvider::new();
        metadata.set_all("ZZTEST", vec![raw_tre(&first), raw_tre(&second)]);
        // GEOLOB has a definition, but 5 bytes cannot be a 48-byte GEOLOB.
        metadata.set("GEOLOB", raw_tre(b"00036"));

        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8);
        let provider =
            BufferedImageAssetProvider::new("test_image", config).with_metadata(Arc::new(metadata));
        provider.set_full_image_bytes(&[1u8; 8 * 8]).unwrap();

        let dir = tempdir().unwrap();
        let path = dir.path().join("unknown_image_tres.ntf");
        let registry = Arc::new(StructureRegistry::new());
        let mut writer =
            JBPDatasetWriter::with_registry(&path, NitfFormat::Nitf21, registry).unwrap();
        writer
            .add_asset(
                "test_image",
                AssetProvider::Image(Arc::new(provider)),
                "Test",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        // BufferedMetadataProvider reports keys sorted, so GEOLOB precedes ZZTEST.
        let udid = [
            b"GEOLOB0000500036".as_slice(),
            b"ZZTEST00005first",
            b"ZZTEST00002\x01\x02",
        ]
        .concat();
        assert!(
            bytes.windows(udid.len()).any(|w| w == udid.as_slice()),
            "UDID should hold the three envelopes verbatim, in order"
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let key = &reader.get_asset_keys(Some(AssetType::Image), None)[0];
        let asset = reader.get_asset(key).unwrap();
        let meta = asset.as_image().unwrap().metadata();
        assert_eq!(
            meta.get_all("ZZTEST"),
            vec![raw_tre(&first), raw_tre(&second)]
        );
        // GEOLOB reads back through its definition, so only the written bytes
        // above show that it was not re-encoded.
    }

    /// Offsets of every `TRE_OVERFLOW` DES subheader in a written file.
    fn tre_overflow_des_offsets(bytes: &[u8]) -> Vec<usize> {
        const DESID: &[u8] = b"DETRE_OVERFLOW             01";
        bytes
            .windows(DESID.len())
            .enumerate()
            .filter(|(_, w)| *w == DESID)
            .map(|(i, _)| i)
            .collect()
    }

    /// How many times `needle` occurs in `bytes`.
    fn occurrences(bytes: &[u8], needle: &[u8]) -> usize {
        bytes.windows(needle.len()).filter(|w| *w == needle).count()
    }

    /// Copying every asset of a file whose TREs overflowed — including its
    /// `TRE_OVERFLOW` DESs — writes each TRE once: the writer drops the DESs it
    /// is given and regenerates overflow from the metadata, where the reader
    /// has already merged the overflowed TREs. Other DESs are kept, and each
    /// regenerated DES carries the security fields of the segment that
    /// overflowed.
    #[test]
    fn copying_a_tre_overflow_des_writes_each_overflowed_tre_once() {
        use crate::buffered::{
            BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
        };
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        // Too big for any inline field (11 + 99990 > 99996), so each raw TRE
        // always lands in a TRE_OVERFLOW DES. Raw TREs take part in overflow
        // budgeting like known ones.
        let cedata = vec![0x5a; 99_990];
        // Metadata keys are reported sorted, so the small TRE is written first
        // and stays inline.
        let image_metadata = BufferedMetadataProvider::new();
        image_metadata.set("ISCLAS", serde_json::json!("C"));
        image_metadata.set("ISCLSY", serde_json::json!("US"));
        image_metadata.set("ZZAINL", raw_tre(b"inline"));
        image_metadata.set("ZZIMGX", raw_tre(&cedata));
        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("FSCLAS", serde_json::json!("R"));
        file_metadata.set("CSDIDA", csdida_metadata());
        file_metadata.set("ZZFILX", raw_tre(&cedata));

        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8);
        let image = BufferedImageAssetProvider::new("image:0", config)
            .with_metadata(Arc::new(image_metadata));
        image.set_full_image_bytes(&[1u8; 8 * 8]).unwrap();

        let dir = tempdir().unwrap();
        let source = dir.path().join("source.ntf");
        let mut writer = JBPDatasetWriter::with_registry(
            &source,
            NitfFormat::Nitf21,
            Arc::new(StructureRegistry::new()),
        )
        .unwrap();
        writer.set_metadata(Arc::new(file_metadata)).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(image)),
                "",
                "",
                &[],
            )
            .unwrap();
        let other = TestDataAssetProvider::new("OTHER_DES", vec![3u8; 25]);
        writer
            .add_asset(
                "OTHER_DES",
                AssetProvider::Data(Arc::new(other)),
                "",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let source_bytes = std::fs::read(&source).unwrap();
        assert_eq!(tre_overflow_des_offsets(&source_bytes).len(), 2);

        // Copy every asset through, the TRE_OVERFLOW DESs included.
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(source_bytes)).unwrap();
        let keys = reader.get_asset_keys(None, None);
        assert_eq!(keys.len(), 4, "image + OTHER_DES + two TRE_OVERFLOW DESs");
        let copy = dir.path().join("copy.ntf");
        let mut writer = JBPDatasetWriter::with_registry(
            &copy,
            NitfFormat::Nitf21,
            Arc::new(StructureRegistry::new()),
        )
        .unwrap();
        writer.set_metadata(reader.metadata()).unwrap();
        for key in &keys {
            let asset = reader.get_asset(key).unwrap();
            writer.add_asset(key, asset, "", "", &[]).unwrap();
        }
        writer.close().unwrap();
        let bytes = std::fs::read(&copy).unwrap();

        for header in [
            b"ZZIMGX99990".as_slice(),
            b"ZZFILX99990",
            b"ZZAINL00006inline",
            b"CSDIDA00070",
        ] {
            assert_eq!(
                occurrences(&bytes, header),
                1,
                "{} must be written exactly once",
                String::from_utf8_lossy(header)
            );
        }
        assert_eq!(
            occurrences(&bytes, b"DEOTHER_DES"),
            1,
            "other DESs are kept"
        );

        // One regenerated DES per overflowed field, each classified like the
        // header it continues: DESCLAS at 29, DESCLSY at 30, DESOFLW at 196.
        let offsets = tre_overflow_des_offsets(&bytes);
        assert_eq!(offsets.len(), 2);
        let by_desoflw: std::collections::HashMap<&[u8], &[u8]> = offsets
            .iter()
            .map(|&at| (&bytes[at + 196..at + 202], &bytes[at + 29..at + 29 + 167]))
            .collect();
        let image_security = by_desoflw[b"UDID  ".as_slice()];
        assert_eq!(&image_security[..3], b"CUS");
        assert!(image_security[3..].iter().all(|&b| b == b' '));
        let file_security = by_desoflw[b"XHD   ".as_slice()];
        assert_eq!(&file_security[..1], b"R");
        assert!(file_security[1..].iter().all(|&b| b == b' '));

        // And the copy reads back with every TRE, once.
        let reread = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        assert_eq!(reread.metadata().get_all("ZZFILX"), vec![raw_tre(&cedata)]);
        let image_key = &reread.get_asset_keys(Some(AssetType::Image), None)[0];
        let image_meta = reread.get_asset(image_key).unwrap().metadata();
        assert_eq!(image_meta.get_all("ZZIMGX"), vec![raw_tre(&cedata)]);
    }

    /// A regenerated `TRE_OVERFLOW` DES encodes the security fields it takes
    /// from the overflowed header like that header does: ECS-A one byte per
    /// character (`µ` is 0xB5), values longer than the field truncated, so the
    /// 167-byte block keeps DESOFLW at 196 and the file reads back.
    #[test]
    fn tre_overflow_des_security_fields_are_ecs_a_bytes_of_fixed_width() {
        use crate::buffered::{
            BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
        };
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        // The expected 167-byte block: each (width, bytes) field truncated to
        // its width and space-padded.
        fn block(fields: &[(usize, &[u8])]) -> Vec<u8> {
            const WIDTHS: [usize; 16] = [1, 2, 11, 2, 20, 2, 8, 4, 1, 8, 43, 1, 40, 1, 8, 15];
            let mut out = Vec::new();
            for (i, width) in WIDTHS.into_iter().enumerate() {
                let value = fields.get(i).map_or(&b""[..], |f| {
                    assert_eq!(f.0, width);
                    f.1
                });
                let mut field = value[..value.len().min(width)].to_vec();
                field.resize(width, b' ');
                out.extend(field);
            }
            assert_eq!(out.len(), 167);
            out
        }

        let long_caut = "Classification authority name longer than forty bytes";
        let long_ctln = "CONTROL-NUMBER-0123456789";
        let cedata = vec![0x5a; 99_990];
        let image_metadata = BufferedMetadataProvider::new();
        image_metadata.set("ISCLAS", serde_json::json!("R"));
        image_metadata.set("ISCLTX", serde_json::json!("µ release Â¿"));
        image_metadata.set("ISCAUT", serde_json::json!(long_caut));
        image_metadata.set("ZZIMGX", raw_tre(&cedata));
        let file_metadata = BufferedMetadataProvider::new();
        file_metadata.set("FSCLAS", serde_json::json!("C"));
        file_metadata.set("FSCODE", serde_json::json!("µµµµµµµµµµµµµµ"));
        file_metadata.set("FSCTLN", serde_json::json!(long_ctln));
        file_metadata.set("ZZFILX", raw_tre(&cedata));

        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8);
        let image = BufferedImageAssetProvider::new("image:0", config)
            .with_metadata(Arc::new(image_metadata));
        image.set_full_image_bytes(&[1u8; 8 * 8]).unwrap();

        let dir = tempdir().unwrap();
        let path = dir.path().join("overflow.ntf");
        let mut writer = JBPDatasetWriter::with_registry(
            &path,
            NitfFormat::Nitf21,
            Arc::new(StructureRegistry::new()),
        )
        .unwrap();
        writer.set_metadata(Arc::new(file_metadata)).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(image)),
                "",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let bytes = std::fs::read(&path).unwrap();

        let cltx = b"\xb5 release \xc2\xbf";
        let image_block = block(&[
            (1, b"R"),
            (2, b""),
            (11, b""),
            (2, b""),
            (20, b""),
            (2, b""),
            (8, b""),
            (4, b""),
            (1, b""),
            (8, b""),
            (43, cltx),
            (1, b""),
            (40, long_caut.as_bytes()),
        ]);
        let file_block = block(&[
            (1, b"C"),
            (2, b""),
            (11, &[0xb5; 14]),
            (2, b""),
            (20, b""),
            (2, b""),
            (8, b""),
            (4, b""),
            (1, b""),
            (8, b""),
            (43, b""),
            (1, b""),
            (40, b""),
            (1, b""),
            (8, b""),
            (15, long_ctln.as_bytes()),
        ]);

        let offsets = tre_overflow_des_offsets(&bytes);
        assert_eq!(offsets.len(), 2);
        let mut seen = Vec::new();
        for at in offsets {
            let desoflw = &bytes[at + 196..at + 202];
            let expected = match desoflw {
                b"UDID  " => &image_block,
                b"XHD   " => &file_block,
                other => panic!("unexpected DESOFLW {:?}", String::from_utf8_lossy(other)),
            };
            assert_eq!(&bytes[at + 29..at + 196], expected.as_slice());
            // DESITEM and DESSHL follow the 167-byte block, then the DES data.
            let desitem: &[u8] = if desoflw == b"UDID  " { b"001" } else { b"000" };
            assert_eq!(&bytes[at + 202..at + 205], desitem);
            assert_eq!(&bytes[at + 205..at + 209], b"0000");
            assert_eq!(&bytes[at + 209..at + 211], b"ZZ");
            seen.push(desoflw.to_vec());
        }
        seen.sort();
        assert_eq!(seen, vec![b"UDID  ".to_vec(), b"XHD   ".to_vec()]);

        // The declared DES subheader lengths match what was written: the file
        // reads back with both overflowed TREs.
        let reread = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        assert_eq!(reread.metadata().get_all("ZZFILX"), vec![raw_tre(&cedata)]);
        let image_key = &reread.get_asset_keys(Some(AssetType::Image), None)[0];
        let image_meta = reread.get_asset(image_key).unwrap().metadata();
        assert_eq!(image_meta.get_all("ZZIMGX"), vec![raw_tre(&cedata)]);
    }

    /// Write an 8x8 single-band NITF whose one image carries `metadata`, and
    /// return the image subheader metadata read back from it.
    fn image_metadata_round_trip(
        metadata: crate::buffered::BufferedMetadataProvider,
    ) -> Arc<dyn MetadataProvider> {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        let config = MemoryImageConfig::new(8, 8)
            .with_bands(1)
            .with_block_size(8, 8);
        let image =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(metadata));
        image.set_full_image_bytes(&[1u8; 8 * 8]).unwrap();

        let dir = tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::with_registry(
            &path,
            NitfFormat::Nitf21,
            Arc::new(StructureRegistry::new()),
        )
        .unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(image)),
                "",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let key = &reader.get_asset_keys(Some(AssetType::Image), None)[0];
        reader.get_asset(key).unwrap().metadata()
    }

    /// `???` in the free-text fields before UDOFL is user text: it is kept, and
    /// the overflow DES index goes in UDOFL itself.
    #[test]
    fn overflow_index_does_not_overwrite_question_marks_in_user_text() {
        use crate::buffered::BufferedMetadataProvider;

        let cedata = vec![0x5a; 99_990];
        let metadata = BufferedMetadataProvider::new();
        metadata.set("IID2", serde_json::json!("What is this ???"));
        metadata.set("ISORCE", serde_json::json!("???"));
        metadata.set("ICOM", serde_json::json!(["??? unknown source"]));
        // Keys are reported sorted: ZZAINL stays inline, ZZIMGX overflows.
        metadata.set("ZZAINL", raw_tre(b"inline"));
        metadata.set("ZZIMGX", raw_tre(&cedata));

        let read = image_metadata_round_trip(metadata).entries(None);

        assert_eq!(
            read["IID2"].as_str().unwrap().trim_end(),
            "What is this ???"
        );
        assert_eq!(read["ISORCE"].as_str().unwrap().trim_end(), "???");
        assert_eq!(
            read["ICOM"][0].as_str().unwrap().trim_end(),
            "??? unknown source"
        );
        assert_eq!(read["UDOFL"], "001", "UDOFL names the overflow DES");
        assert_eq!(
            read["ZZIMGX"],
            raw_tre(&cedata),
            "the overflowed TRE reads back"
        );
        assert_eq!(read["ZZAINL"], raw_tre(b"inline"));
    }

    /// When no TRE fits inline, UDIDL is `00003` so that UDOFL is present and
    /// points at the DES; `00000` would omit UDOFL and orphan the DES.
    #[test]
    fn image_with_only_overflowed_tres_still_points_at_the_des() {
        use crate::buffered::BufferedMetadataProvider;

        let cedata = vec![0x5a; 99_990];
        let metadata = BufferedMetadataProvider::new();
        metadata.set("IID2", serde_json::json!("???"));
        metadata.set("ZZIMGX", raw_tre(&cedata));

        let read = image_metadata_round_trip(metadata).entries(None);

        assert_eq!(read["UDIDL"], "00003");
        assert_eq!(read["UDOFL"], "001");
        assert_eq!(read["IID2"].as_str().unwrap().trim_end(), "???");
        assert_eq!(read["ZZIMGX"], raw_tre(&cedata));
    }

    /// A DES whose asset key says `TRE_OVERFLOW` and that has no `DESID`
    /// metadata is dropped too, because that key is the DESID it would get.
    #[test]
    fn a_des_keyed_tre_overflow_is_not_written() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("keyed.ntf");
        let mut writer = JBPDatasetWriter::with_registry(
            &path,
            NitfFormat::Nitf21,
            Arc::new(StructureRegistry::new()),
        )
        .unwrap();
        for key in ["TRE_OVERFLOW", "KEPT_DES"] {
            let des = TestDataAssetProvider::new(key, vec![3u8; 25]);
            writer
                .add_asset(key, AssetProvider::Data(Arc::new(des)), "", "", &[])
                .unwrap();
        }
        writer.close().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert!(tre_overflow_des_offsets(&bytes).is_empty());
        assert_eq!(occurrences(&bytes, b"DEKEPT_DES"), 1);
        let reader = crate::jbp::reader::JBPDatasetReader::from_buffer(
            crate::owned_buffer::OwnedBuffer::from_vec(bytes),
        )
        .unwrap();
        assert_eq!(
            reader.segment_offsets().des.len(),
            1,
            "NUMDES counts only the kept DES"
        );
    }

    #[test]
    fn tre_container_field_packs_whole_envelopes_only() {
        use crate::jbp::tre::TreEnvelope;

        // Three 21-byte envelopes against a 50-byte cap: two inline, one spilled.
        let envelopes: Vec<TreEnvelope> = (1..=3)
            .map(|i| TreEnvelope::new(format!("TEST0{i}"), vec![0; 10]).unwrap())
            .collect();
        let field = TreContainerField::pack(envelopes, 50);

        assert_eq!(field.payload.len(), 42);
        assert_eq!(field.overflow.len(), 1);
        assert_eq!(field.overflow[0].tag, "TEST03");
        assert!(!field.is_empty());
        // 5 for XHDL + 3 for XHDLOFL + the inline payload.
        assert_eq!(field.field_len(), 5 + 3 + 42);
    }

    #[test]
    fn tre_container_field_with_only_overflow_is_not_empty() {
        use crate::jbp::tre::TreEnvelope;

        let envelopes = vec![TreEnvelope::new("TEST01", vec![0; 100]).unwrap()];
        let field = TreContainerField::pack(envelopes, 10);

        assert!(field.payload.is_empty());
        assert_eq!(field.overflow.len(), 1);
        assert!(!field.is_empty());
        // The length field still has to carry the *OFL subfield: 00003.
        assert_eq!(field.field_len(), 8);
    }

    #[test]
    fn empty_tre_container_field_costs_only_its_length_field() {
        let field = TreContainerField::default();
        assert!(field.is_empty());
        assert_eq!(field.field_len(), 5);
    }

    /// The checked-in fixture generated by `scripts/generate_test_data.py`
    /// exposes its file-header TREs — the durable regression guard for the
    /// reported defect, independent of anything these tests construct.
    #[test]
    fn checked_in_fixture_exposes_file_header_tres() {
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        const FIXTURE: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/unit/nitf21-8x8-1band-8bit-file-get_all.ntf"
        );
        let path = Path::new(FIXTURE);
        if !path.exists() {
            eprintln!("skipping: {} not found", FIXTURE);
            return;
        }

        let bytes = std::fs::read(path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let entries = reader.metadata().entries(None);
        assert_round_tripped_tres(&entries);
    }

    /// Test collect_provided_blocks returns correct set of blocks
    #[test]
    fn collect_provided_blocks_returns_provided_only() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        // Create a 2x2 block grid (32x32 image with 16x16 blocks)
        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set only blocks (0,0) and (1,1) - diagonal pattern
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();
        provider.set_block_bytes(1, 1, &block_data).unwrap();

        let provided = JBPDatasetWriter::collect_provided_blocks(&provider).unwrap();

        assert_eq!(provided.len(), 2);
        assert!(provided.contains(&(0, 0)));
        assert!(provided.contains(&(1, 1)));
        assert!(!provided.contains(&(0, 1)));
        assert!(!provided.contains(&(1, 0)));
    }

    /// Test validate_blocks_for_ic accepts all blocks for non-masked IC
    #[test]
    fn validate_blocks_for_ic_accepts_complete_non_masked() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        // Create a 2x2 block grid
        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set all 4 blocks
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();
        provider.set_block_bytes(0, 1, &block_data).unwrap();
        provider.set_block_bytes(1, 0, &block_data).unwrap();
        provider.set_block_bytes(1, 1, &block_data).unwrap();

        // Non-masked IC with all blocks should succeed
        let result = JBPDatasetWriter::validate_blocks_for_ic(&provider, "NC");
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 4);
    }

    /// Test validate_blocks_for_ic rejects sparse data for non-masked IC
    #[test]
    fn validate_blocks_for_ic_rejects_sparse_non_masked() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        // Create a 2x2 block grid
        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set only 2 of 4 blocks
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();
        provider.set_block_bytes(1, 1, &block_data).unwrap();

        // Non-masked IC with missing blocks should fail
        let result = JBPDatasetWriter::validate_blocks_for_ic(&provider, "NC");
        assert!(result.is_err());

        match result.unwrap_err() {
            CodecError::MissingBlocks {
                expected,
                provided,
                ic,
            } => {
                assert_eq!(expected, 4);
                assert_eq!(provided, 2);
                assert_eq!(ic, "NC");
            }
            _ => panic!("Expected MissingBlocks error"),
        }
    }

    /// Test validate_blocks_for_ic accepts sparse data for masked IC
    #[test]
    fn validate_blocks_for_ic_accepts_sparse_masked() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        // Create a 2x2 block grid
        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set only 2 of 4 blocks
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();
        provider.set_block_bytes(1, 1, &block_data).unwrap();

        // Masked IC with sparse blocks should succeed
        let result = JBPDatasetWriter::validate_blocks_for_ic(&provider, "NM");
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 2);
    }

    /// A masked IMODE=S uncompressed image gets one block-mask record per band per
    /// block, band-major (JBP §5.13.4.6), each pointing at that band's plane.
    #[test]
    fn masked_nc_imode_s_writes_per_band_block_records() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};
        use crate::jbp::image::mask::{ImageDataMask, EMPTY_BLOCK_OFFSET};

        // 8x8, 3 bands, 4x4 blocks (2x2 grid); only blocks (0,0) and (1,1) provided.
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(3)
            .with_block_size(4, 4);
        let provider = BufferedImageAssetProvider::new("test", config);
        let block = |seed: u8| -> Vec<u8> { (0..48).map(|i| seed.wrapping_add(i)).collect() };
        provider.set_block_bytes(0, 0, &block(0)).unwrap();
        provider.set_block_bytes(1, 1, &block(100)).unwrap();

        let hints = EncodingHints {
            imode: "S".to_string(),
            ic: "NM".to_string(),
            nppbh: 4,
            nppbv: 4,
            ..Default::default()
        };
        let props = ImageProperties {
            nrows: 8,
            ncols: 8,
            nbands: 3,
            irep: "MULTI".to_string(),
            nppbh: 4,
            nppbv: 4,
            ..Default::default()
        };
        let data =
            JBPDatasetWriter::encode_image_with_block_encoder(&provider, &hints, &props).unwrap();

        let (mask, _) = ImageDataMask::parse(&data, 4, 3, InterleaveMode::S).unwrap();
        assert_eq!(mask.block_offsets.len(), 12);
        let pixels = &data[mask.image_data_offset as usize..];
        for (block_index, seed) in [(0usize, Some(0u8)), (1, None), (2, None), (3, Some(100))] {
            for band in 0..3usize {
                let record = mask.block_offsets[band * 4 + block_index];
                match seed {
                    None => assert_eq!(record, EMPTY_BLOCK_OFFSET, "block {block_index}"),
                    Some(seed) => {
                        let start = record as usize;
                        assert_eq!(
                            &pixels[start..start + 16],
                            &block(seed)[band * 16..band * 16 + 16],
                            "block {block_index} band {band}"
                        );
                    }
                }
            }
        }
    }

    /// Test validate_blocks_for_ic works with various masked IC values
    #[test]
    fn validate_blocks_for_ic_accepts_all_masked_ic_values() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set only 1 of 4 blocks
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();

        // All masked IC values should accept sparse data
        let masked_ics = [
            "NM", "M1", "M3", "M4", "M5", "M7", "M8", "M9", "MA", "MB", "MC", "MD", "ME",
        ];
        for ic in masked_ics {
            let result = JBPDatasetWriter::validate_blocks_for_ic(&provider, ic);
            assert!(
                result.is_ok(),
                "Masked IC '{}' should accept sparse data",
                ic
            );
        }
    }

    /// Test validate_blocks_for_ic rejects sparse data for all non-masked IC values
    #[test]
    fn validate_blocks_for_ic_rejects_sparse_for_all_non_masked() {
        use crate::buffered::{BufferedImageAssetProvider, MemoryImageConfig};

        let config = MemoryImageConfig::new(32, 32)
            .with_bands(1)
            .with_block_size(16, 16);

        let provider = BufferedImageAssetProvider::new("test", config);

        // Set only 1 of 4 blocks
        let block_data = vec![128u8; 16 * 16];
        provider.set_block_bytes(0, 0, &block_data).unwrap();

        // All non-masked IC values should reject sparse data
        let non_masked_ics = [
            "NC", "C1", "C3", "C4", "C5", "C7", "C8", "C9", "CA", "CB", "CC", "CD", "CE",
        ];
        for ic in non_masked_ics {
            let result = JBPDatasetWriter::validate_blocks_for_ic(&provider, ic);
            assert!(
                result.is_err(),
                "Non-masked IC '{}' should reject sparse data",
                ic
            );
        }
    }

    #[test]
    fn nppbh_accepts_wide_single_block_row() {
        let hints = EncodingHints {
            ic: "NC".to_string(),
            nppbh: 19278,
            nppbv: 4096,
            ..Default::default()
        };
        let props = ImageProperties {
            ncols: 19278,
            nrows: 4096,
            ..Default::default()
        };
        let result = JBPDatasetWriter::validate_encoding_hints(&hints, &props).unwrap();
        assert_eq!(result.nppbh, 19278);
        assert_eq!(result.nppbv, 4096);
    }

    #[test]
    fn nppbv_accepts_tall_single_block_column() {
        let hints = EncodingHints {
            ic: "NC".to_string(),
            nppbh: 256,
            nppbv: 12000,
            ..Default::default()
        };
        let props = ImageProperties {
            ncols: 1024,
            nrows: 12000,
            ..Default::default()
        };
        let result = JBPDatasetWriter::validate_encoding_hints(&hints, &props).unwrap();
        assert_eq!(result.nppbh, 256);
        assert_eq!(result.nppbv, 12000);
    }

    #[test]
    fn nppbh_rejects_multi_block_row_exceeding_8192() {
        let hints = EncodingHints {
            ic: "NC".to_string(),
            nppbh: 9000,
            nppbv: 4096,
            ..Default::default()
        };
        let props = ImageProperties {
            ncols: 18000,
            nrows: 4096,
            ..Default::default()
        };
        let result = JBPDatasetWriter::validate_encoding_hints(&hints, &props);
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("9000"),
            "Error should mention the invalid value: {msg}"
        );
    }

    #[test]
    fn j2k_accepts_wide_single_block() {
        let hints = EncodingHints {
            ic: "C8".to_string(),
            nppbh: 19278,
            nppbv: 4096,
            ..Default::default()
        };
        let props = ImageProperties {
            ncols: 19278,
            nrows: 4096,
            ..Default::default()
        };
        let result = JBPDatasetWriter::validate_encoding_hints(&hints, &props).unwrap();
        assert_eq!(result.nppbh, 19278);
        assert_eq!(result.nppbv, 4096);
    }

    #[test]
    fn nppbh_clamps_to_image_dimensions() {
        let hints = EncodingHints {
            ic: "NC".to_string(),
            nppbh: 1024,
            nppbv: 1024,
            ..Default::default()
        };
        let props = ImageProperties {
            ncols: 512,
            nrows: 768,
            ..Default::default()
        };
        let result = JBPDatasetWriter::validate_encoding_hints(&hints, &props).unwrap();
        assert_eq!(result.nppbh, 512);
        assert_eq!(result.nppbv, 768);
    }
}

/// Property-based tests for JBPDatasetWriter.
#[cfg(test)]
mod property_tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::tensor::DlTensor;
    use proptest::prelude::*;
    use tempfile::tempdir;

    /// Simple test asset provider for property tests.
    struct PropTestAssetProvider {
        key: String,
        asset_type: AssetType,
        data: Vec<u8>,
    }

    impl PropTestAssetProvider {
        fn new(key: String, asset_type: AssetType, data: Vec<u8>) -> Self {
            Self {
                key,
                asset_type,
                data,
            }
        }
    }

    impl AssetMetadata for PropTestAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }

        fn title(&self) -> &str {
            "Test"
        }

        fn description(&self) -> &str {
            "Test asset"
        }

        fn media_type(&self) -> &str {
            match self.asset_type {
                AssetType::Image => "application/vnd.nitf.image",
                AssetType::Text => "text/plain",
                AssetType::Graphics => "image/cgm",
                AssetType::Data => "application/octet-stream",
            }
        }

        fn roles(&self) -> &[crate::Role] {
            &[]
        }

        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }

        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(PropTestMetadataProvider)
        }
    }

    impl ImageAssetProvider for PropTestAssetProvider {
        fn has_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            let len = self.data.len() as u32;
            DlTensor::block_from_bytes([1, 1, len], self.pixel_value_type(), &self.data.clone())
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            1
        }
        fn num_columns(&self) -> u32 {
            self.data.len() as u32
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            self.data.len() as u32
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            1
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            crate::types::PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    impl crate::traits::TextAssetProvider for PropTestAssetProvider {
        fn text(&self) -> crate::Result<String> {
            Ok(String::from_utf8_lossy(&self.data).to_string())
        }
        fn encoding(&self) -> &str {
            "UTF-8"
        }
        fn format(&self) -> &str {
            "MTF"
        }
    }

    impl crate::traits::GraphicsAssetProvider for PropTestAssetProvider {}

    impl crate::traits::DataAssetProvider for PropTestAssetProvider {
        fn mime_type(&self) -> &str {
            "application/octet-stream"
        }
    }

    struct PropTestMetadataProvider;

    impl MetadataProvider for PropTestMetadataProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }

        fn entries(
            &self,
            _name: Option<&str>,
        ) -> std::collections::HashMap<String, serde_json::Value> {
            std::collections::HashMap::new()
        }
    }

    /// Strategy for generating asset types
    fn asset_type_strategy() -> impl Strategy<Value = AssetType> {
        prop_oneof![
            Just(AssetType::Image),
            Just(AssetType::Text),
            Just(AssetType::Graphics),
            Just(AssetType::Data),
        ]
    }

    /// Wrap a PropTestAssetProvider in the correct AssetProvider enum variant.
    fn wrap_provider(provider: PropTestAssetProvider) -> AssetProvider {
        match provider.asset_type {
            AssetType::Image => AssetProvider::Image(Arc::new(provider)),
            AssetType::Text => AssetProvider::Text(Arc::new(provider)),
            AssetType::Graphics => AssetProvider::Graphics(Arc::new(provider)),
            AssetType::Data => AssetProvider::Data(Arc::new(provider)),
        }
    }

    /// Property 10: Asset Addition Type Mapping
    /// For any AssetProvider added via add_asset(), the resulting segment type
    /// in the output file SHALL match the provider's asset_type.
    /// **Validates: Requirements 8.1, 8.2, 8.3, 8.4**
    mod prop_10_asset_addition_type_mapping {
        use super::*;
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn asset_type_maps_to_segment_type(asset_type in asset_type_strategy()) {
                let segment_type = JBPDatasetWriter::asset_type_to_segment_type(asset_type);

                match asset_type {
                    AssetType::Image => prop_assert_eq!(segment_type, SegmentType::Image),
                    AssetType::Text => prop_assert_eq!(segment_type, SegmentType::Text),
                    AssetType::Graphics => prop_assert_eq!(segment_type, SegmentType::Graphic),
                    AssetType::Data => prop_assert_eq!(segment_type, SegmentType::DataExtension),
                }
            }

            #[test]
            fn added_asset_has_correct_segment_type(
                asset_type in asset_type_strategy(),
                data_len in 1usize..1000,
            ) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
                let provider = wrap_provider(PropTestAssetProvider::new(
                    "test_asset".to_string(),
                    asset_type,
                    vec![0u8; data_len],
                ));

                writer.add_asset("test_asset", provider, "Test", "", &[]).unwrap();

                prop_assert_eq!(writer.assets.len(), 1);
                let expected_segment_type = JBPDatasetWriter::asset_type_to_segment_type(asset_type);
                prop_assert_eq!(writer.assets[0].segment_type, expected_segment_type);
            }
        }
    }

    /// Property 11: Duplicate Key Rejection
    /// For any JBPDatasetWriter, calling add_asset() with a key that was already
    /// added SHALL return a DuplicateKey error.
    /// **Validates: Requirements 8.5**
    mod prop_11_duplicate_key_rejection {
        use super::*;
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn duplicate_key_returns_error(
                key in "[a-z]{1,10}",
                asset_type1 in asset_type_strategy(),
                asset_type2 in asset_type_strategy(),
            ) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

                let provider1 = wrap_provider(PropTestAssetProvider::new(
                    key.clone(),
                    asset_type1,
                    vec![0u8; 100],
                ));
                let provider2 = wrap_provider(PropTestAssetProvider::new(
                    key.clone(),
                    asset_type2,
                    vec![0u8; 100],
                ));

                // First add should succeed
                let result1 = writer.add_asset(&key, provider1, "Test", "", &[]);
                prop_assert!(result1.is_ok());

                // Second add with same key should fail
                let result2 = writer.add_asset(&key, provider2, "Test", "", &[]);
                prop_assert!(result2.is_err());

                match result2 {
                    Err(CodecError::DuplicateKey(k)) => prop_assert_eq!(k, key),
                    _ => prop_assert!(false, "Expected DuplicateKey error"),
                }
            }

            #[test]
            fn unique_keys_all_succeed(num_assets in 1usize..10) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

                for i in 0..num_assets {
                    let key = format!("asset_{}", i);
                    let provider = wrap_provider(PropTestAssetProvider::new(
                        key.clone(),
                        AssetType::Image,
                        vec![0u8; 100],
                    ));
                    let result = writer.add_asset(&key, provider, "Test", "", &[]);
                    prop_assert!(result.is_ok(), "Failed to add asset {}", i);
                }

                prop_assert_eq!(writer.asset_count(), num_assets);
            }
        }
    }

    /// Property 12: Asset Order Preservation
    /// For any sequence of add_asset() calls, the segments in the output file
    /// SHALL appear in the same order as the calls were made.
    /// **Validates: Requirements 8.6**
    mod prop_12_asset_order_preservation {
        use super::*;
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn assets_preserve_insertion_order(num_assets in 1usize..20) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
                let mut expected_keys = Vec::new();

                for i in 0..num_assets {
                    let key = format!("asset_{}", i);
                    expected_keys.push(key.clone());

                    let provider = wrap_provider(PropTestAssetProvider::new(
                        key.clone(),
                        AssetType::Image,
                        vec![i as u8; 100],
                    ));
                    writer.add_asset(&key, provider, "Test", "", &[]).unwrap();
                }

                // Verify order is preserved
                for (i, asset) in writer.assets.iter().enumerate() {
                    prop_assert_eq!(&asset.key, &expected_keys[i],
                        "Asset at index {} has wrong key", i);
                }
            }

            #[test]
            fn mixed_types_preserve_order(
                types in prop::collection::vec(asset_type_strategy(), 1..10),
            ) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
                let mut expected_order: Vec<(String, AssetType)> = Vec::new();

                for (i, asset_type) in types.iter().enumerate() {
                    let key = format!("asset_{}", i);
                    expected_order.push((key.clone(), *asset_type));

                    let provider = wrap_provider(PropTestAssetProvider::new(
                        key.clone(),
                        *asset_type,
                        vec![0u8; 100],
                    ));
                    writer.add_asset(&key, provider, "Test", "", &[]).unwrap();
                }

                // Verify order is preserved
                for (i, asset) in writer.assets.iter().enumerate() {
                    prop_assert_eq!(&asset.key, &expected_order[i].0);
                    let expected_segment = JBPDatasetWriter::asset_type_to_segment_type(expected_order[i].1);
                    prop_assert_eq!(asset.segment_type, expected_segment);
                }
            }
        }
    }

    /// Property 13: File Header Length Consistency
    /// For any NITF file written by JBPDatasetWriter, the FL field SHALL equal
    /// the actual file size, and the sum of HL plus all segment lengths SHALL equal FL.
    /// **Validates: Requirements 9.1, 9.2, 9.4**
    mod prop_13_file_header_length_consistency {
        use super::*;
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn fl_equals_file_size(
                num_images in 0usize..3,
                num_text in 0usize..3,
                data_size in 10usize..500,
            ) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

                // Add image assets
                for i in 0..num_images {
                    let provider = wrap_provider(PropTestAssetProvider::new(
                        format!("image_{}", i),
                        AssetType::Image,
                        vec![0u8; data_size],
                    ));
                    writer.add_asset(&format!("image_{}", i), provider, "Test", "", &[]).unwrap();
                }

                // Add text assets
                for i in 0..num_text {
                    let provider = wrap_provider(PropTestAssetProvider::new(
                        format!("text_{}", i),
                        AssetType::Text,
                        vec![0u8; data_size],
                    ));
                    writer.add_asset(&format!("text_{}", i), provider, "Test", "", &[]).unwrap();
                }

                writer.close().unwrap();

                // Read the file
                let data = std::fs::read(&path).unwrap();

                // Parse FL field (at fixed offset after security fields)
                let fl_offset = 9 + 2 + 4 + 10 + 14 + 80 + 1 + 2 + 11 + 2 + 20 + 2 + 8 + 4 + 1 + 8 + 43 + 1 + 40 + 1 + 8 + 15 + 5 + 5 + 1 + 3 + 24 + 18;
                let fl_str = std::str::from_utf8(&data[fl_offset..fl_offset + 12]).unwrap();
                let fl_value: usize = fl_str.trim().parse().unwrap();

                prop_assert_eq!(fl_value, data.len(),
                    "FL field ({}) does not match actual file size ({})", fl_value, data.len());
            }

            #[test]
            fn hl_plus_segments_equals_fl(
                num_images in 0usize..3,
                data_size in 10usize..200,
            ) {
                let dir = tempdir().unwrap();
                let path = dir.path().join("test.ntf");

                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();

                for i in 0..num_images {
                    let provider = wrap_provider(PropTestAssetProvider::new(
                        format!("image_{}", i),
                        AssetType::Image,
                        vec![0u8; data_size],
                    ));
                    writer.add_asset(&format!("image_{}", i), provider, "Test", "", &[]).unwrap();
                }

                writer.close().unwrap();

                // Read the file
                let data = std::fs::read(&path).unwrap();

                // Parse FL and HL fields
                let fl_offset = 9 + 2 + 4 + 10 + 14 + 80 + 1 + 2 + 11 + 2 + 20 + 2 + 8 + 4 + 1 + 8 + 43 + 1 + 40 + 1 + 8 + 15 + 5 + 5 + 1 + 3 + 24 + 18;
                let hl_offset = fl_offset + 12;

                let fl_str = std::str::from_utf8(&data[fl_offset..fl_offset + 12]).unwrap();
                let fl_value: usize = fl_str.trim().parse().unwrap();

                let hl_str = std::str::from_utf8(&data[hl_offset..hl_offset + 6]).unwrap();
                let hl_value: usize = hl_str.trim().parse().unwrap();

                // The file should be exactly FL bytes
                prop_assert_eq!(data.len(), fl_value);

                // HL should be less than FL (unless no segments)
                prop_assert!(hl_value <= fl_value,
                    "HL ({}) should be <= FL ({})", hl_value, fl_value);
            }
        }
    }

    /// Property 2: Unknown TRE Preservation
    /// For any TRE with a CETAG that has no definition in the Structure Registry,
    /// reading the TRE and then writing it SHALL preserve the complete envelope byte-for-byte.
    /// **Validates: Requirements 2.3, 4.1, 4.2, 4.3, 17.3**
    mod prop_2_unknown_tre_preservation {
        use super::*;
        use crate::jbp::tre::{write_tre_envelopes, TreEnvelope};
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        /// Strategy for generating valid CETAGs (6 alphanumeric characters)
        fn unknown_cetag_strategy() -> impl Strategy<Value = String> {
            // Generate CETAGs that won't match any known TRE definitions
            // Use pattern UNKN followed by 2 digits
            (0u8..100).prop_map(|n| format!("UNKN{:02}", n))
        }

        /// Strategy for generating CEDATA (arbitrary bytes)
        fn cedata_strategy() -> impl Strategy<Value = Vec<u8>> {
            prop::collection::vec(any::<u8>(), 0..100)
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn unknown_tre_envelope_round_trip(
                tag in unknown_cetag_strategy(),
                data in cedata_strategy(),
            ) {
                // Create an unknown TRE envelope
                let envelope = TreEnvelope::new(&tag, data.clone()).unwrap();

                // Serialize to bytes
                let bytes = envelope.to_bytes();

                // Parse back
                let (parsed, consumed) = TreEnvelope::parse(&bytes).unwrap();

                // Verify round-trip
                prop_assert_eq!(consumed, bytes.len(), "Should consume all bytes");
                prop_assert_eq!(parsed.tag.trim(), tag.trim(), "Tag should match");
                prop_assert_eq!(&parsed.data, &data, "Data should match");

                // Verify byte-identical output
                let reparsed_bytes = parsed.to_bytes();
                prop_assert_eq!(bytes, reparsed_bytes, "Bytes should be identical after round-trip");
            }

            #[test]
            fn multiple_unknown_tres_round_trip(
                envelopes in prop::collection::vec(
                    (unknown_cetag_strategy(), cedata_strategy()),
                    1..5
                ),
            ) {
                // Create TRE envelopes
                let get_all: Vec<TreEnvelope> = envelopes
                    .iter()
                    .map(|(tag, data)| TreEnvelope::new(tag, data.clone()).unwrap())
                    .collect();

                // Serialize all to bytes
                let bytes = write_tre_envelopes(&get_all);

                // Parse all back
                let parsed = TreEnvelope::parse_all(&bytes).unwrap();

                // Verify count matches
                prop_assert_eq!(parsed.len(), get_all.len(), "Should parse same number of TREs");

                // Verify each TRE matches
                for (original, parsed_tre) in get_all.iter().zip(parsed.iter()) {
                    prop_assert_eq!(original.tag.trim(), parsed_tre.tag.trim());
                    prop_assert_eq!(&original.data, &parsed_tre.data);
                }

                // Verify byte-identical output
                let reparsed_bytes = write_tre_envelopes(&parsed);
                prop_assert_eq!(bytes, reparsed_bytes, "Bytes should be identical after round-trip");
            }
        }
    }

    /// Property 4: TRE Field Value Round-Trip
    /// For any valid map of TRE field values, writing the TRE and then parsing it back
    /// SHALL produce an equivalent field map.
    /// **Validates: Requirements 8.1, 8.2, 8.3, 17.2**
    mod prop_4_tre_field_value_round_trip {
        use super::*;
        use crate::jbp::tre::TreEnvelope;
        #[allow(unused_imports)]
        use crate::tensor::DlTensor;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn tre_envelope_size_calculation(
                tag in "[A-Z0-9]{6}",
                data_len in 0usize..1000,
            ) {
                let data = vec![0u8; data_len];
                let envelope = TreEnvelope::new(&tag, data).unwrap();

                // Envelope size should be CETAG(6) + CEL(5) + CEDATA(data_len)
                let expected_size = 6 + 5 + data_len;
                prop_assert_eq!(envelope.envelope_size(), expected_size);

                // Serialized bytes should match envelope_size
                let bytes = envelope.to_bytes();
                prop_assert_eq!(bytes.len(), expected_size);
            }

            #[test]
            fn tre_envelope_cel_field_correct(
                tag in "[A-Z0-9]{6}",
                data_len in 0usize..99999,
            ) {
                let data = vec![0u8; data_len];
                let envelope = TreEnvelope::new(&tag, data).unwrap();

                let bytes = envelope.to_bytes();

                // CEL field is at offset 6, 5 bytes
                let cel_str = std::str::from_utf8(&bytes[6..11]).unwrap();
                let cel_value: usize = cel_str.parse().unwrap();

                prop_assert_eq!(cel_value, data_len, "CEL should equal data length");
            }

            #[test]
            fn tre_envelope_cetag_field_correct(
                tag in "[A-Z0-9]{6}",
                data in prop::collection::vec(any::<u8>(), 0..100),
            ) {
                let envelope = TreEnvelope::new(&tag, data).unwrap();

                let bytes = envelope.to_bytes();

                // CETAG field is at offset 0, 6 bytes
                let cetag_str = std::str::from_utf8(&bytes[0..6]).unwrap();

                prop_assert_eq!(cetag_str, &tag, "CETAG should match input tag");
            }
        }
    }
}

/// Bug condition exploration tests for COMRAT-ignored bug.
///
/// These tests encode the EXPECTED (correct) behavior where `extract_encoding_hints()`
/// derives `lossless` and `compression_ratio` from the user-supplied COMRAT string
/// via `J2KComrat::parse()`. On UNFIXED code, these tests MUST FAIL because the
/// current implementation reads `J2K_LOSSLESS` (defaults to `false`) and
/// `J2K_COMPRESSION_RATIO` (defaults to `10.0`) instead of parsing COMRAT.
///
/// **Validates: Requirements 1.1, 1.2, 1.3, 2.1, 2.2, 2.3**
#[cfg(test)]
mod bugfix_tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::tensor::DlTensor;
    use proptest::prelude::*;
    use std::collections::HashMap;

    // --- Test helpers (reuse pattern from existing tests) ---

    struct BugfixMetadataProvider {
        data: HashMap<String, serde_json::Value>,
    }

    impl BugfixMetadataProvider {
        fn new() -> Self {
            Self {
                data: HashMap::new(),
            }
        }

        fn with_field(mut self, key: &str, value: serde_json::Value) -> Self {
            self.data.insert(key.to_string(), value);
            self
        }
    }

    impl MetadataProvider for BugfixMetadataProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }

        fn entries(&self, _name: Option<&str>) -> HashMap<String, serde_json::Value> {
            self.data.clone()
        }
    }

    struct BugfixAssetProvider {
        key: String,
        metadata: Arc<dyn MetadataProvider>,
    }

    impl BugfixAssetProvider {
        fn new(key: &str, metadata: Arc<dyn MetadataProvider>) -> Self {
            Self {
                key: key.to_string(),
                metadata,
            }
        }
    }

    impl AssetMetadata for BugfixAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }
        fn title(&self) -> &str {
            "Bugfix Test"
        }
        fn description(&self) -> &str {
            "Bugfix test asset"
        }
        fn media_type(&self) -> &str {
            "image/nitf"
        }
        fn roles(&self) -> &[crate::Role] {
            &[]
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(vec![0u8; 64].into())
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            self.metadata.clone()
        }
    }

    impl ImageAssetProvider for BugfixAssetProvider {
        fn has_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            DlTensor::block_from_bytes([1, 1, 1], self.pixel_value_type(), &[0u8; 1])
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            1
        }
        fn num_columns(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            1
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            crate::types::PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    fn make_queued_asset(metadata: BugfixMetadataProvider) -> QueuedAsset {
        let provider = BugfixAssetProvider::new("test", Arc::new(metadata));
        QueuedAsset {
            key: "test".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        }
    }

    fn default_image_props() -> ImageProperties {
        ImageProperties {
            nrows: 256,
            ncols: 256,
            nbands: 1,
            nbpp: 8,
            abpp: 8,
            pvtype: "INT".to_string(),
            irep: "MONO".to_string(),
            nppbh: 256,
            nppbv: 256,
        }
    }

    // --- Bug condition exploration property tests ---

    proptest! {
        /// Test 1: Lossless COMRAT ignored — COMRAT=N1.0 without J2K_LOSSLESS set.
        ///
        /// Bug: J2K_LOSSLESS defaults to false, so extract_encoding_hints() returns
        /// lossless=false even though COMRAT=N1.0 is numerically lossless.
        ///
        /// Expected (correct): lossless == true, compression_ratio == None
        ///
        /// **Validates: Requirements 1.1, 1.3, 2.1, 2.2**
        #[test]
        fn comrat_lossless_should_derive_from_comrat(_dummy in 0..1u8) {
            let metadata = BugfixMetadataProvider::new()
                .with_field("IC", serde_json::json!("C8"))
                .with_field("COMRAT", serde_json::json!("N1.0"));
            // Note: J2K_LOSSLESS is NOT set — the bug causes it to default to false

            let asset = make_queued_asset(metadata);
            let props = default_image_props();
            let hints = JBPDatasetWriter::extract_encoding_hints(&asset, &props);

            let j2k = hints.j2k_hints.expect("J2K hints should be present for IC=C8");

            // COMRAT=N1.0 is numerically lossless → lossless must be true
            prop_assert!(
                j2k.lossless,
                "COMRAT=N1.0 (numerically lossless) should produce lossless=true, got false"
            );
            // Lossless encoding should have no compression ratio
            prop_assert_eq!(
                j2k.compression_ratio, None,
                "Lossless encoding should have compression_ratio=None, got {:?}",
                j2k.compression_ratio
            );
        }

        /// Test 2: Lossy BPP COMRAT ignored — COMRAT=00.5 without J2K_COMPRESSION_RATIO set.
        ///
        /// Bug: J2K_COMPRESSION_RATIO defaults to 10.0, so extract_encoding_hints()
        /// returns compression_ratio=Some(10.0) instead of deriving from 0.5 bpp.
        ///
        /// Expected (correct): lossless == false, compression_ratio == Some(8.0 / 0.5) == Some(16.0)
        ///
        /// **Validates: Requirements 1.1, 2.1, 2.3**
        #[test]
        fn comrat_lossy_bpp_should_derive_ratio_from_comrat(_dummy in 0..1u8) {
            let metadata = BugfixMetadataProvider::new()
                .with_field("IC", serde_json::json!("C8"))
                .with_field("COMRAT", serde_json::json!("00.5"));
            // Note: J2K_COMPRESSION_RATIO is NOT set — the bug causes it to default to 10.0

            let asset = make_queued_asset(metadata);
            let props = default_image_props();
            let hints = JBPDatasetWriter::extract_encoding_hints(&asset, &props);

            let j2k = hints.j2k_hints.expect("J2K hints should be present for IC=C8");

            // COMRAT=00.5 is 0.5 bpp target → lossy
            prop_assert!(
                !j2k.lossless,
                "COMRAT=00.5 (target bpp) should produce lossless=false, got true"
            );
            // Compression ratio should be 8.0 / 0.5 = 16.0
            let expected_ratio = 8.0 / 0.5; // 16.0
            let actual_ratio = j2k.compression_ratio.expect(
                "COMRAT=00.5 should produce a compression_ratio, got None"
            );
            prop_assert!(
                (actual_ratio - expected_ratio).abs() < 0.01,
                "COMRAT=00.5 should produce compression_ratio={}, got {}",
                expected_ratio,
                actual_ratio
            );
        }

        /// Test 3: Contradictory values — COMRAT=N1.0 with J2K_LOSSLESS=false, J2K_COMPRESSION_RATIO=10.0.
        ///
        /// Bug: J2K_LOSSLESS=false and J2K_COMPRESSION_RATIO=10.0 override COMRAT=N1.0,
        /// producing lossy encoding at 10:1 ratio despite the lossless COMRAT.
        ///
        /// Expected (correct): COMRAT wins → lossless == true, compression_ratio == None
        ///
        /// **Validates: Requirements 1.2, 2.1, 2.4**
        #[test]
        fn comrat_should_win_over_contradictory_j2k_fields(_dummy in 0..1u8) {
            let metadata = BugfixMetadataProvider::new()
                .with_field("IC", serde_json::json!("C8"))
                .with_field("COMRAT", serde_json::json!("N1.0"))
                .with_field("J2K_LOSSLESS", serde_json::json!("false"))
                .with_field("J2K_COMPRESSION_RATIO", serde_json::json!("10.0"));

            let asset = make_queued_asset(metadata);
            let props = default_image_props();
            let hints = JBPDatasetWriter::extract_encoding_hints(&asset, &props);

            let j2k = hints.j2k_hints.expect("J2K hints should be present for IC=C8");

            // COMRAT=N1.0 is numerically lossless — COMRAT should be the source of truth
            prop_assert!(
                j2k.lossless,
                "COMRAT=N1.0 should override J2K_LOSSLESS=false → lossless=true, got false"
            );
            prop_assert_eq!(
                j2k.compression_ratio, None,
                "COMRAT=N1.0 (lossless) should override J2K_COMPRESSION_RATIO=10.0 → None, got {:?}",
                j2k.compression_ratio
            );
        }

        // --- Preservation property tests (Property 2) ---

        /// Property 2a: Non-J2K IC codes produce no j2k_hints.
        ///
        /// For any non-J2K IC code (NC, NM, C3, M3), extract_encoding_hints()
        /// must return j2k_hints=None and pass through comrat, imode, nppbh, nppbv unchanged.
        ///
        /// **Validates: Requirements 3.5, 3.6, 3.7**
        #[test]
        fn non_j2k_ic_produces_no_j2k_hints(
            ic in proptest::sample::select(vec!["NC", "NM", "C3", "M3"]),
            comrat in proptest::option::of("[A-Z0-9.]{4}"),
            imode in proptest::sample::select(vec!["B", "P", "R", "S"]),
            nppbh in 1u32..=8192,
            nppbv in 1u32..=8192,
        ) {
            let mut metadata = BugfixMetadataProvider::new()
                .with_field("IC", serde_json::json!(ic))
                .with_field("IMODE", serde_json::json!(imode))
                .with_field("NPPBH", serde_json::json!(nppbh))
                .with_field("NPPBV", serde_json::json!(nppbv));
            if let Some(ref c) = comrat {
                metadata = metadata.with_field("COMRAT", serde_json::json!(c));
            }

            let asset = make_queued_asset(metadata);
            let props = default_image_props();
            let hints = JBPDatasetWriter::extract_encoding_hints(&asset, &props);

            // j2k_hints must be None for non-J2K IC codes
            prop_assert!(
                hints.j2k_hints.is_none(),
                "IC={} should produce j2k_hints=None, got {:?}",
                ic, hints.j2k_hints
            );
            // IC, imode, comrat, nppbh, nppbv pass through unchanged
            prop_assert_eq!(&hints.ic, ic, "IC should pass through unchanged");
            prop_assert_eq!(&hints.imode, imode, "IMODE should pass through unchanged");
            prop_assert_eq!(hints.comrat.as_deref(), comrat.as_deref(), "COMRAT should pass through unchanged");
            prop_assert_eq!(hints.nppbh, nppbh, "NPPBH should pass through unchanged");
            prop_assert_eq!(hints.nppbv, nppbv, "NPPBV should pass through unchanged");
        }

        /// Property 2b: J2K IC codes preserve decomposition_levels, quality_layers, and htj2k.
        ///
        /// For any J2K IC code, decomposition_levels equals J2K_DECOMPOSITION_LEVELS (or default 5),
        /// quality_layers equals J2K_QUALITY_LAYERS (or default 1), and htj2k matches IC=CD/MD.
        ///
        /// **Validates: Requirements 3.1, 3.2, 3.3, 3.4**
        #[test]
        fn j2k_ic_preserves_non_comrat_params(
            ic in proptest::sample::select(vec!["C8", "CD", "M8", "MD"]),
            decomp_levels in proptest::option::of(1u8..=32),
            quality_layers in proptest::option::of(1u8..=255u8),
        ) {
            let mut metadata = BugfixMetadataProvider::new()
                .with_field("IC", serde_json::json!(ic))
                .with_field("COMRAT", serde_json::json!("N1.0"));
            if let Some(dl) = decomp_levels {
                metadata = metadata.with_field("J2K_DECOMPOSITION_LEVELS", serde_json::json!(dl));
            }
            if let Some(ql) = quality_layers {
                metadata = metadata.with_field("J2K_QUALITY_LAYERS", serde_json::json!(ql));
            }

            let asset = make_queued_asset(metadata);
            let props = default_image_props();
            let hints = JBPDatasetWriter::extract_encoding_hints(&asset, &props);

            let j2k = hints.j2k_hints.expect("J2K hints should be present for J2K IC code");

            // decomposition_levels: user value or default 5
            let expected_dl = decomp_levels.unwrap_or(5);
            prop_assert_eq!(
                j2k.decomposition_levels, expected_dl,
                "decomposition_levels should be {} (user={:?}, default=5), got {}",
                expected_dl, decomp_levels, j2k.decomposition_levels
            );

            // quality_layers: user value or default 1
            let expected_ql = quality_layers.unwrap_or(1);
            prop_assert_eq!(
                j2k.quality_layers, expected_ql,
                "quality_layers should be {} (user={:?}, default=1), got {}",
                expected_ql, quality_layers, j2k.quality_layers
            );

            // htj2k: true for CD/MD, false for C8/M8
            let expected_htj2k = ic == "CD" || ic == "MD";
            prop_assert_eq!(
                j2k.htj2k, expected_htj2k,
                "IC={} should produce htj2k={}, got {}",
                ic, expected_htj2k, j2k.htj2k
            );
        }
    }
}

/// Tests for metadata-aware header and subheader writing.
///
/// These tests verify that `write_file_header()`, `create_text_subheader()`,
/// `create_graphic_subheader()`, `create_des_subheader()`, and
/// `create_image_subheader_with_tres()` read user-settable fields from
/// their respective metadata providers instead of hardcoding values.
#[cfg(test)]
mod metadata_writing_tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::tensor::DlTensor;
    use std::collections::HashMap;

    // --- Shared test helpers ---

    struct MetaProvider {
        data: HashMap<String, serde_json::Value>,
    }

    impl MetaProvider {
        fn new() -> Self {
            Self {
                data: HashMap::new(),
            }
        }

        fn set(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
            self.data.insert(key.to_string(), value.into());
            self
        }
    }

    impl MetadataProvider for MetaProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }
        fn entries(&self, _name: Option<&str>) -> HashMap<String, serde_json::Value> {
            self.data.clone()
        }
    }

    struct MetaAssetProvider {
        key: String,
        title: String,
        #[allow(dead_code)]
        asset_type: AssetType,
        metadata: Arc<dyn MetadataProvider>,
        data: Vec<u8>,
    }

    impl MetaAssetProvider {
        fn new(key: &str, asset_type: AssetType, metadata: MetaProvider) -> Self {
            Self {
                key: key.to_string(),
                title: "Test Title".to_string(),
                asset_type,
                metadata: Arc::new(metadata),
                data: vec![0u8; 64],
            }
        }
    }

    impl AssetMetadata for MetaAssetProvider {
        fn key(&self) -> &str {
            &self.key
        }
        fn title(&self) -> &str {
            &self.title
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
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            Ok(self.data.clone().into())
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            self.metadata.clone()
        }
    }

    impl ImageAssetProvider for MetaAssetProvider {
        fn has_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
        ) -> crate::Result<bool> {
            Ok(true)
        }
        fn get_block(
            &self,
            _block_row: u32,
            _block_col: u32,
            _resolution_level: u32,
            _bands: Option<&[u32]>,
        ) -> crate::Result<DlTensor> {
            DlTensor::block_from_bytes([1, 1, 1], self.pixel_value_type(), &[0u8; 1])
        }
        fn num_resolution_levels(&self) -> u32 {
            1
        }
        fn num_bands(&self) -> u32 {
            1
        }
        fn num_rows(&self) -> u32 {
            1
        }
        fn num_columns(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            1
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            1
        }
        fn num_bits_per_pixel(&self) -> u32 {
            8
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            8
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            crate::types::PixelType::UInt8
        }
        fn pad_pixel_value(&self) -> f64 {
            0.0
        }
    }

    impl crate::traits::TextAssetProvider for MetaAssetProvider {
        fn text(&self) -> crate::Result<String> {
            Ok(String::from_utf8_lossy(&self.data).to_string())
        }
        fn encoding(&self) -> &str {
            "UTF-8"
        }
        fn format(&self) -> &str {
            "MTF"
        }
    }

    impl crate::traits::GraphicsAssetProvider for MetaAssetProvider {}

    impl crate::traits::DataAssetProvider for MetaAssetProvider {
        fn mime_type(&self) -> &str {
            "application/octet-stream"
        }
    }

    fn make_asset(key: &str, asset_type: AssetType, metadata: MetaProvider) -> QueuedAsset {
        let provider = MetaAssetProvider::new(key, asset_type, metadata);
        let enum_provider = match asset_type {
            AssetType::Image => AssetProvider::Image(Arc::new(provider)),
            AssetType::Text => AssetProvider::Text(Arc::new(provider)),
            AssetType::Graphics => AssetProvider::Graphics(Arc::new(provider)),
            AssetType::Data => AssetProvider::Data(Arc::new(provider)),
        };
        QueuedAsset {
            key: key.to_string(),
            title: "Test Title".to_string(),
            description: "".to_string(),
            roles: vec![],
            segment_type: JBPDatasetWriter::asset_type_to_segment_type(asset_type),
            provider: enum_provider,
        }
    }

    fn make_writer() -> JBPDatasetWriter {
        let dir = std::env::temp_dir().join("metadata_writing_tests");
        std::fs::create_dir_all(&dir).ok();
        JBPDatasetWriter::new(dir.join("test.ntf"), NitfFormat::Nitf21).unwrap()
    }

    /// Helper: extract a fixed-width ASCII field from a byte buffer at a given offset.
    fn extract_str(buf: &[u8], offset: usize, len: usize) -> String {
        String::from_utf8_lossy(&buf[offset..offset + len]).to_string()
    }

    // =========================================================================
    // File header tests
    // =========================================================================

    #[test]
    fn file_header_honors_ftitle_from_metadata() {
        let meta = MetaProvider::new().set("FTITLE", "Custom File Title");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // FTITLE is at offset: 9(magic) + 2(CLEVEL) + 4(STYPE) + 10(OSTAID) + 14(FDT) = 39
        let ftitle = extract_str(&buf, 39, 80);
        assert!(
            ftitle.starts_with("Custom File Title"),
            "FTITLE should start with metadata value, got '{}'",
            ftitle
        );
    }

    #[test]
    fn file_header_honors_oname_from_metadata() {
        let meta = MetaProvider::new().set("ONAME", "Test Author");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // ONAME offset: 39(before FTITLE) + 80(FTITLE) + 167(security+FSCOP+FSCPYS+ENCRYP+FBKGC)
        // Security block = 1+2+11+2+20+2+8+4+1+8+43+1+40+1+8+15 = 167
        // FSCOP(5) + FSCPYS(5) + ENCRYP(1) + FBKGC(3) = 14
        // ONAME offset = 39 + 80 + 167 + 14 = 300
        let oname = extract_str(&buf, 300, 24);
        assert!(
            oname.starts_with("Test Author"),
            "ONAME should start with metadata value, got '{}'",
            oname
        );
    }

    #[test]
    fn file_header_honors_ophone_from_metadata() {
        let meta = MetaProvider::new().set("OPHONE", "555-0100");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // OPHONE offset = 300 + 24 = 324
        let ophone = extract_str(&buf, 324, 18);
        assert!(
            ophone.starts_with("555-0100"),
            "OPHONE should start with metadata value, got '{}'",
            ophone
        );
    }

    #[test]
    fn file_header_honors_fdt_from_metadata() {
        let meta = MetaProvider::new().set("FDT", "20260101120000");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // FDT offset: 9 + 2 + 4 + 10 = 25
        let fdt = extract_str(&buf, 25, 14);
        assert_eq!(fdt, "20260101120000", "FDT should match metadata value");
    }

    #[test]
    fn file_header_honors_ostaid_from_metadata() {
        let meta = MetaProvider::new().set("OSTAID", "CUSTOM");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // OSTAID offset: 9 + 2 + 4 = 15
        let ostaid = extract_str(&buf, 15, 10);
        assert!(
            ostaid.starts_with("CUSTOM"),
            "OSTAID should start with metadata value, got '{}'",
            ostaid
        );
    }

    #[test]
    fn file_header_honors_clevel_from_metadata() {
        let meta = MetaProvider::new().set("CLEVEL", "05");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // CLEVEL offset: 9
        let clevel = extract_str(&buf, 9, 2);
        assert_eq!(clevel, "05", "CLEVEL should match metadata value");
    }

    #[test]
    fn file_header_honors_fsclas_from_metadata() {
        let meta = MetaProvider::new().set("FSCLAS", "S");
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // FSCLAS offset: 39 + 80 = 119
        let fsclas = extract_str(&buf, 119, 1);
        assert_eq!(fsclas, "S", "FSCLAS should match metadata value");
    }

    #[test]
    fn file_header_honors_fbkgc_from_metadata() {
        let meta = MetaProvider::new().set("FBKGC", serde_json::json!([255, 128, 0]));
        let mut writer = make_writer();
        writer.set_metadata(Arc::new(meta)).unwrap();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // FBKGC offset: 119 + 167 + 5 + 5 + 1 = 297
        // security(167) + FSCOP(5) + FSCPYS(5) + ENCRYP(1) = 178
        // FBKGC at 119 + 178 = 297
        assert_eq!(buf[297], 255, "FBKGC[0] should be 255");
        assert_eq!(buf[298], 128, "FBKGC[1] should be 128");
        assert_eq!(buf[299], 0, "FBKGC[2] should be 0");
    }

    #[test]
    fn file_header_defaults_without_metadata() {
        let writer = make_writer();

        let mut buf = Vec::new();
        writer
            .write_file_header(
                &mut buf,
                1000,
                500,
                &[],
                &[],
                &[],
                &[],
                &FileHeaderTres::default(),
            )
            .unwrap();

        // CLEVEL defaults to "03"
        assert_eq!(extract_str(&buf, 9, 2), "03");
        // OSTAID defaults to "OSML_IO"
        assert!(extract_str(&buf, 15, 10).starts_with("OSML_IO"));
        // FSCLAS defaults to "U"
        assert_eq!(extract_str(&buf, 119, 1), "U");
    }

    // =========================================================================
    // Text subheader tests
    // =========================================================================

    #[test]
    fn text_subheader_honors_security_from_metadata() {
        let meta = MetaProvider::new()
            .set("TSCLAS", "C")
            .set("TSCLSY", "US")
            .set("TSCODE", "SECRET");
        let asset = make_asset("txt1", AssetType::Text, meta);
        let writer = make_writer();

        let subheader = writer.create_text_subheader(&asset).unwrap();

        // TE(2) + TEXTID(7) + TXTALVL(3) + TXTDT(14) + TXTITL(80) = 106
        // TSCLAS at offset 106
        assert_eq!(extract_str(&subheader, 106, 1), "C", "TSCLAS should be 'C'");
        // TSCLSY at offset 107
        assert_eq!(
            extract_str(&subheader, 107, 2),
            "US",
            "TSCLSY should be 'US'"
        );
        // TSCODE at offset 109, 11 bytes
        assert!(
            extract_str(&subheader, 109, 11).starts_with("SECRET"),
            "TSCODE should start with 'SECRET'"
        );
    }

    #[test]
    fn text_subheader_honors_txtdt_from_metadata() {
        let meta = MetaProvider::new().set("TXTDT", "20260315093000");
        let asset = make_asset("txt1", AssetType::Text, meta);
        let writer = make_writer();

        let subheader = writer.create_text_subheader(&asset).unwrap();

        // TXTDT at offset: 2 + 7 + 3 = 12
        assert_eq!(
            extract_str(&subheader, 12, 14),
            "20260315093000",
            "TXTDT should match metadata value"
        );
    }

    #[test]
    fn text_subheader_honors_txtfmt_from_metadata() {
        let meta = MetaProvider::new().set("TXTFMT", "STA");
        let asset = make_asset("txt1", AssetType::Text, meta);
        let writer = make_writer();

        let subheader = writer.create_text_subheader(&asset).unwrap();

        // TXTFMT at offset 274: TE through ENCRYP
        assert_eq!(
            extract_str(&subheader, 274, 3),
            "STA",
            "TXTFMT should match metadata value"
        );
    }

    #[test]
    fn text_subheader_defaults_without_metadata() {
        let meta = MetaProvider::new();
        let asset = make_asset("txt1", AssetType::Text, meta);
        let writer = make_writer();

        let subheader = writer.create_text_subheader(&asset).unwrap();

        // TSCLAS defaults to "U"
        assert_eq!(extract_str(&subheader, 106, 1), "U");
        // TXTFMT defaults to "MTF"
        assert_eq!(extract_str(&subheader, 274, 3), "MTF");
    }

    #[test]
    fn text_subheader_ends_with_zero_txshdl() {
        let asset = make_asset("txt1", AssetType::Text, MetaProvider::new());
        let writer = make_writer();

        let subheader = writer.create_text_subheader(&asset).unwrap();

        // TE(2) + TEXTID(7) + TXTALVL(3) + TXTDT(14) + TXTITL(80) + Security(167)
        // + ENCRYP(1) + TXTFMT(3) + TXSHDL(5) = 282 (MIL-STD-2500C Table A-6).
        // With no TREs, TXSHDL is "00000" and TXSOFL/TXSHD are absent.
        assert_eq!(subheader.len(), 282);
        assert_eq!(extract_str(&subheader, 277, 5), "00000");
    }

    // =========================================================================
    // Graphic subheader tests
    // =========================================================================

    #[test]
    fn graphic_subheader_honors_security_from_metadata() {
        let meta = MetaProvider::new().set("SSCLAS", "S").set("SSREL", "NATO");
        let asset = make_asset("gfx1", AssetType::Graphics, meta);
        let writer = make_writer();

        let subheader = writer.create_graphic_subheader(&asset, 1).unwrap();

        // SY(2) + SID(10) + SNAME(20) = 32
        // SSCLAS at offset 32
        assert_eq!(extract_str(&subheader, 32, 1), "S", "SSCLAS should be 'S'");
        // SSCLSY(2) + SSCODE(11) + SSCTLH(2) = 15 bytes after SSCLAS
        // SSREL at offset 32 + 1 + 2 + 11 + 2 = 48
        assert!(
            extract_str(&subheader, 48, 20).starts_with("NATO"),
            "SSREL should start with 'NATO'"
        );
    }

    #[test]
    fn graphic_subheader_honors_sfmt_from_metadata() {
        let meta = MetaProvider::new().set("SFMT", "C");
        let asset = make_asset("gfx1", AssetType::Graphics, meta);
        let writer = make_writer();

        let subheader = writer.create_graphic_subheader(&asset, 1).unwrap();

        // SFMT offset: 32(before security) + 167(security) + 1(ENCRYP) = 200
        assert_eq!(extract_str(&subheader, 200, 1), "C", "SFMT should be 'C'");
    }

    #[test]
    fn graphic_subheader_sstruct_is_ascii_zeros() {
        let asset = make_asset("gfx1", AssetType::Graphics, MetaProvider::new());
        let writer = make_writer();

        let subheader = writer.create_graphic_subheader(&asset, 1).unwrap();

        // SSTRUCT offset: 200 + 1(SFMT) = 201; JBP §5.15.2.7 requires BCS-N zeros
        assert_eq!(&subheader[201..214], b"0000000000000");
    }

    #[test]
    fn graphic_subheader_honors_sdlvl_from_metadata() {
        let meta = MetaProvider::new().set("SDLVL", "005");
        let asset = make_asset("gfx1", AssetType::Graphics, meta);
        let writer = make_writer();

        let (_, levels) = resolve_display_levels(&[], &[&asset]).unwrap();
        let subheader = writer.create_graphic_subheader(&asset, levels[0]).unwrap();

        // SDLVL offset: 200 + 1(SFMT) + 13(SSTRUCT) = 214
        assert_eq!(
            extract_str(&subheader, 214, 3),
            "005",
            "SDLVL should be '005'"
        );
    }

    #[test]
    fn graphic_subheader_honors_sloc_from_metadata() {
        let meta = MetaProvider::new().set("SLOC", "0050000100");
        let asset = make_asset("gfx1", AssetType::Graphics, meta);
        let writer = make_writer();

        let subheader = writer.create_graphic_subheader(&asset, 1).unwrap();

        // SLOC offset: 214 + 3(SDLVL) + 3(SALVL) = 220
        assert_eq!(
            extract_str(&subheader, 220, 10),
            "0050000100",
            "SLOC should match metadata value"
        );
    }

    #[test]
    fn graphic_subheader_defaults_without_metadata() {
        let meta = MetaProvider::new();
        let asset = make_asset("gfx1", AssetType::Graphics, meta);
        let writer = make_writer();

        let subheader = writer.create_graphic_subheader(&asset, 1).unwrap();

        // SSCLAS defaults to "U"
        assert_eq!(extract_str(&subheader, 32, 1), "U");
        // SFMT defaults to "C"
        assert_eq!(extract_str(&subheader, 200, 1), "C");
        // SDLVL defaults to "001"
        assert_eq!(extract_str(&subheader, 214, 3), "001");
    }

    // =========================================================================
    // DES subheader tests
    // =========================================================================

    /// A `TRE_OVERFLOW` DES for the given DESOFLW, as the reader exposes one.
    fn tre_overflow_des(key: &str, desoflw: &str) -> QueuedAsset {
        let meta = MetaProvider::new()
            .set("DESID", "TRE_OVERFLOW")
            .set("DESOFLW", desoflw)
            .set("DESITEM", "001");
        make_asset(key, AssetType::Data, meta)
    }

    /// Only file-header and image overflow is regenerated; a DES continuing a
    /// graphic or text subheader is kept, since the writer does not write
    /// those TREs itself.
    #[test]
    fn only_file_header_and_image_overflow_des_are_regenerated() {
        for desoflw in ["UDHD  ", "XHD   ", "UDID  ", "IXSHD "] {
            assert!(
                is_regenerated_overflow_des(&tre_overflow_des("d", desoflw)),
                "{desoflw}"
            );
        }
        for desoflw in ["SXSHD ", "TXSHD "] {
            assert!(
                !is_regenerated_overflow_des(&tre_overflow_des("d", desoflw)),
                "{desoflw}"
            );
        }
        let other = make_asset(
            "d",
            AssetType::Data,
            MetaProvider::new().set("DESID", "OTHER"),
        );
        assert!(!is_regenerated_overflow_des(&other));
    }

    /// A graphic or text `TRE_OVERFLOW` DES given to the writer is written as
    /// given, DESOFLW and DESITEM included; file-header and image ones are not.
    #[test]
    fn graphic_and_text_tre_overflow_des_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        for (key, desoflw) in [
            ("des:0", "SXSHD "),
            ("des:1", "TXSHD "),
            ("des:2", "UDID  "),
        ] {
            let asset = tre_overflow_des(key, desoflw);
            writer.add_asset(key, asset.provider, "", "", &[]).unwrap();
        }
        writer.close().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let count = |needle: &[u8]| bytes.windows(needle.len()).filter(|w| *w == needle).count();
        // DESOFLW sits right after the 167-byte security block, DESITEM after it.
        let des = |desoflw: &str| {
            let mut prefix = b"DETRE_OVERFLOW             01".to_vec();
            prefix.push(b'U');
            prefix.extend_from_slice(&[b' '; 166]);
            prefix.extend_from_slice(desoflw.as_bytes());
            prefix.extend_from_slice(b"001");
            prefix
        };
        assert_eq!(count(&des("SXSHD ")), 1, "graphic overflow DES kept");
        assert_eq!(count(&des("TXSHD ")), 1, "text overflow DES kept");
        assert_eq!(count(b"UDID  001"), 0, "image overflow DES dropped");
    }

    #[test]
    fn des_subheader_honors_security_from_metadata() {
        let meta = MetaProvider::new()
            .set("DESCLAS", "R")
            .set("DESCLSY", "US")
            .set("DESCODE", "RESTRICTED");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let subheader = writer.create_des_subheader(&asset).unwrap();

        // DE(2) + DESID(25) + DESVER(2) = 29
        // DESCLAS at offset 29
        assert_eq!(extract_str(&subheader, 29, 1), "R", "DESCLAS should be 'R'");
        // DESCLSY at offset 30
        assert_eq!(
            extract_str(&subheader, 30, 2),
            "US",
            "DESCLSY should be 'US'"
        );
        // DESCODE at offset 32, 11 bytes
        assert!(
            extract_str(&subheader, 32, 11).starts_with("RESTRICTED"),
            "DESCODE should start with 'RESTRICTED'"
        );
    }

    #[test]
    fn des_subheader_honors_desver_from_metadata() {
        let meta = MetaProvider::new().set("DESVER", "02");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let subheader = writer.create_des_subheader(&asset).unwrap();

        // DESVER at offset: 2 + 25 = 27
        assert_eq!(
            extract_str(&subheader, 27, 2),
            "02",
            "DESVER should match metadata value"
        );
    }

    #[test]
    fn des_subheader_defaults_without_metadata() {
        let meta = MetaProvider::new();
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let subheader = writer.create_des_subheader(&asset).unwrap();

        // DESVER defaults to "01"
        assert_eq!(extract_str(&subheader, 27, 2), "01");
        // DESCLAS defaults to "U"
        assert_eq!(extract_str(&subheader, 29, 1), "U");
    }

    #[test]
    fn des_subheader_honors_desid_from_metadata() {
        let meta = MetaProvider::new().set("DESID", "XML_DATA_CONTENT");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let subheader = writer.create_des_subheader(&asset).unwrap();

        // DESID at offset 2, 25 bytes (space-padded)
        assert_eq!(
            extract_str(&subheader, 2, 25).trim_end(),
            "XML_DATA_CONTENT",
            "DESID should come from metadata"
        );
    }

    #[test]
    fn des_subheader_rejects_desid_too_long() {
        let meta = MetaProvider::new().set("DESID", "ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let result = writer.create_des_subheader(&asset);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("DESID") && err_msg.contains("1-25"),
            "Error should mention DESID constraint: {}",
            err_msg
        );
    }

    #[test]
    fn des_subheader_rejects_desid_empty() {
        let meta = MetaProvider::new().set("DESID", "");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let result = writer.create_des_subheader(&asset);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("DESID") && err_msg.contains("1-25"),
            "Error should mention DESID constraint: {}",
            err_msg
        );
    }

    #[test]
    fn des_subheader_rejects_desver_wrong_length() {
        let meta = MetaProvider::new().set("DESVER", "1");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let result = writer.create_des_subheader(&asset);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("DESVER") && err_msg.contains("exactly 2"),
            "Error should mention DESVER constraint: {}",
            err_msg
        );
    }

    #[test]
    fn des_subheader_rejects_desver_too_long() {
        let meta = MetaProvider::new().set("DESVER", "001");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let result = writer.create_des_subheader(&asset);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("DESVER") && err_msg.contains("exactly 2"),
            "Error should mention DESVER constraint: {}",
            err_msg
        );
    }

    #[test]
    fn des_subheader_accepts_valid_desid_and_desver() {
        let meta = MetaProvider::new()
            .set("DESID", "XML_DATA_CONTENT")
            .set("DESVER", "02");
        let asset = make_asset("des1", AssetType::Data, meta);
        let writer = make_writer();

        let subheader = writer.create_des_subheader(&asset).unwrap();

        assert_eq!(
            extract_str(&subheader, 2, 25).trim_end(),
            "XML_DATA_CONTENT"
        );
        assert_eq!(extract_str(&subheader, 27, 2), "02");
    }

    /// Offset of DESSHL in a DES subheader without DESOFLW/DESITEM:
    /// DE (2) + DESID (25) + DESVER (2) + security fields (167).
    const DESSHL_OFFSET: usize = 196;

    /// A DES that is not `TRE_OVERFLOW` has no DESOFLW or DESITEM: DESSHL
    /// follows the security fields directly (JBP Table 5.18-1, MIL-STD-2500C
    /// Table A-8), even when the metadata carries DESOFLW/DESITEM values.
    #[test]
    fn des_subheader_omits_desoflw_and_desitem_unless_tre_overflow() {
        let meta = MetaProvider::new()
            .set("DESID", "XML_DATA_CONTENT")
            .set("DESOFLW", "UDID  ")
            .set("DESITEM", "001");
        let asset = make_asset("des1", AssetType::Data, meta);

        let subheader = make_writer().create_des_subheader(&asset).unwrap();

        assert_eq!(subheader.len(), DESSHL_OFFSET + 4);
        assert_eq!(extract_str(&subheader, DESSHL_OFFSET, 4), "0000", "DESSHL");
    }

    /// A `TRE_OVERFLOW` DES keeps DESOFLW and DESITEM before DESSHL.
    #[test]
    fn des_subheader_writes_desoflw_and_desitem_for_tre_overflow() {
        let asset = tre_overflow_des("des1", "SXSHD ");

        let subheader = make_writer().create_des_subheader(&asset).unwrap();

        assert_eq!(subheader.len(), DESSHL_OFFSET + 6 + 3 + 4);
        assert_eq!(extract_str(&subheader, DESSHL_OFFSET, 6), "SXSHD ");
        assert_eq!(extract_str(&subheader, DESSHL_OFFSET + 6, 3), "001");
        assert_eq!(extract_str(&subheader, DESSHL_OFFSET + 9, 4), "0000");
    }

    /// A DESSHF in the metadata is written after DESSHL, which holds its length.
    #[test]
    fn des_subheader_writes_desshf_with_its_length() {
        let meta = MetaProvider::new()
            .set("DESID", "CSATTA DES")
            .set("DESSHF", "ABC 12");
        let asset = make_asset("des1", AssetType::Data, meta);

        let subheader = make_writer().create_des_subheader(&asset).unwrap();

        assert_eq!(extract_str(&subheader, DESSHL_OFFSET, 4), "0006");
        assert_eq!(&subheader[DESSHL_OFFSET + 4..], b"ABC 12");
    }

    /// DESSHF longer than DESSHL can count, or on a `TRE_OVERFLOW` DES (whose
    /// DESSHL must be `0000`), is rejected.
    #[test]
    fn des_subheader_rejects_invalid_desshf() {
        let longest = MetaProvider::new().set("DESSHF", "A".repeat(MAX_DESSHF_LEN));
        let subheader = make_writer()
            .create_des_subheader(&make_asset("des1", AssetType::Data, longest))
            .unwrap();
        assert_eq!(
            subheader.len(),
            MAX_DES_SUBHEADER_LEN,
            "LDSH 9998 is the limit"
        );

        let too_long = MetaProvider::new().set("DESSHF", "A".repeat(MAX_DESSHF_LEN + 1));
        let err = make_writer()
            .create_des_subheader(&make_asset("des1", AssetType::Data, too_long))
            .unwrap_err()
            .to_string();
        assert!(err.contains("DESSHF") && err.contains("9798"), "{err}");

        let overflow = MetaProvider::new()
            .set("DESID", "TRE_OVERFLOW")
            .set("DESOFLW", "SXSHD ")
            .set("DESITEM", "001")
            .set("DESSHF", "X");
        let err = make_writer()
            .create_des_subheader(&make_asset("des1", AssetType::Data, overflow))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("DESSHF") && err.contains("TRE_OVERFLOW"),
            "{err}"
        );
    }

    /// LDSH is four digits and at most 9998 (JBP §5.11.1.28): a longer DES
    /// subheader is an error, not a five-digit field that shifts the header.
    #[test]
    fn file_header_rejects_a_des_subheader_longer_than_ldsh_allows() {
        let writer = make_writer();
        let write = |ldsh: usize| {
            writer.write_file_header(
                &mut Vec::new(),
                20_000,
                500,
                &[],
                &[],
                &[],
                &[(ldsh, 0)],
                &FileHeaderTres::default(),
            )
        };
        assert!(write(MAX_DES_SUBHEADER_LEN).is_ok());
        let err = write(MAX_DES_SUBHEADER_LEN + 1).unwrap_err().to_string();
        assert!(err.contains("LDSH") && err.contains("9998"), "{err}");
    }

    /// Writing a DES whose DESSHF is one byte over the limit fails instead of
    /// producing a file with LDSH 9999.
    #[test]
    fn writing_a_des_with_an_oversized_desshf_fails() {
        use crate::buffered::{BufferedDataAssetProvider, BufferedMetadataProvider};

        let meta = BufferedMetadataProvider::new();
        meta.set("DESID", serde_json::json!("TESTDATA"));
        meta.set("DESSHF", serde_json::json!("A".repeat(9799)));
        let des = BufferedDataAssetProvider::new("des:0", vec![1], "application/octet-stream")
            .with_metadata(Arc::new(meta));

        let dir = tempfile::tempdir().unwrap();
        let mut writer =
            JBPDatasetWriter::new(dir.path().join("big.ntf"), NitfFormat::Nitf21).unwrap();
        writer
            .add_asset("des:0", AssetProvider::Data(Arc::new(des)), "", "", &[])
            .unwrap();
        let err = writer.close().unwrap_err().to_string();
        assert!(err.contains("DESSHF") && err.contains("9798"), "{err}");
    }

    /// A non-overflow DES with a user-defined subheader round-trips its
    /// subheader fields and data, and its bytes follow JBP Table 5.18-1:
    /// DESSHL right after the security fields, then DESSHF, then DESDATA.
    /// DESSHF is one byte per character, so even a non-BCS-A byte (0xB5 here)
    /// survives.
    #[test]
    fn des_with_user_subheader_round_trips() {
        use crate::buffered::{BufferedDataAssetProvider, BufferedMetadataProvider};
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        let desshf = "0000000001ATTITUDE \u{B5}";
        let desshf_bytes = b"0000000001ATTITUDE \xB5";
        let data = b"payload bytes\x00\xff".to_vec();
        let meta = BufferedMetadataProvider::new();
        meta.set("DESID", serde_json::json!("CSATTA DES"));
        meta.set("DESCLSY", serde_json::json!("US"));
        meta.set("DESSHF", serde_json::json!(desshf));
        let des = BufferedDataAssetProvider::new("des:0", data.clone(), "application/octet-stream")
            .with_metadata(Arc::new(meta));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("des.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset("des:0", AssetProvider::Data(Arc::new(des)), "", "", &[])
            .unwrap();
        writer.close().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let start = bytes
            .windows(12)
            .position(|w| w == b"DECSATTA DES")
            .unwrap();
        let mut expected = b"0020".to_vec();
        expected.extend_from_slice(desshf_bytes);
        expected.extend_from_slice(&data);
        assert_eq!(&bytes[start + DESSHL_OFFSET..], expected.as_slice());

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        let asset = reader.get_asset("des:0").unwrap();
        let read = asset.metadata().entries(None);
        assert_eq!(read["DESID"], "CSATTA DES               ");
        assert_eq!(read["DESCLSY"], "US");
        assert_eq!(read["DESSHL"], "0020");
        assert_eq!(read["DESSHF"], desshf);
        assert!(!read.contains_key("DESOFLW") && !read.contains_key("DESITEM"));
        assert_eq!(asset.raw_asset().unwrap().as_ref(), data.as_slice());
    }

    // =========================================================================
    // Image subheader tests (security + ICAT + ICORDS)
    // =========================================================================

    #[test]
    fn image_subheader_honors_security_from_metadata() {
        let meta = MetaProvider::new()
            .set("ISCLAS", "T")
            .set("ISCLSY", "US")
            .set("ISCODE", "TOPSECRET");
        let asset = make_asset("img1", AssetType::Image, meta);
        let writer = make_writer();
        let hints = EncodingHints {
            nppbh: 1,
            nppbv: 1,
            ..EncodingHints::default()
        };

        let subheader = writer
            .create_image_subheader_with_tres(&asset, &[], None, &hints, 1)
            .unwrap()
            .0;

        // IM(2) + IID1(10) + IDATIM(14) + TGTID(17) + IID2(80) = 123
        // ISCLAS at offset 123
        assert_eq!(extract_str(&subheader, 123, 1), "T", "ISCLAS should be 'T'");
        // ISCLSY at offset 124
        assert_eq!(
            extract_str(&subheader, 124, 2),
            "US",
            "ISCLSY should be 'US'"
        );
        // ISCODE at offset 126, 11 bytes
        assert!(
            extract_str(&subheader, 126, 11).starts_with("TOPSECRET"),
            "ISCODE should start with 'TOPSECRET'"
        );
    }

    #[test]
    fn image_subheader_honors_icat_from_metadata() {
        let meta = MetaProvider::new().set("ICAT", "SAR");
        let asset = make_asset("img1", AssetType::Image, meta);
        let writer = make_writer();
        let hints = EncodingHints {
            nppbh: 1,
            nppbv: 1,
            ..EncodingHints::default()
        };

        let subheader = writer
            .create_image_subheader_with_tres(&asset, &[], None, &hints, 1)
            .unwrap()
            .0;

        // After security block (123 + 167 = 290), ENCRYP(1), ISORCE(42),
        // NROWS(8), NCOLS(8), PVTYPE(3), IREP(8) = 70
        // ICAT at offset 290 + 70 = 360
        let icat = extract_str(&subheader, 360, 8);
        assert!(
            icat.starts_with("SAR"),
            "ICAT should start with 'SAR', got '{}'",
            icat
        );
    }

    #[test]
    fn image_subheader_honors_icords_from_metadata() {
        let meta = MetaProvider::new().set("ICORDS", "G");
        let asset = make_asset("img1", AssetType::Image, meta);
        let writer = make_writer();
        let hints = EncodingHints {
            nppbh: 1,
            nppbv: 1,
            ..EncodingHints::default()
        };

        let subheader = writer
            .create_image_subheader_with_tres(&asset, &[], None, &hints, 1)
            .unwrap()
            .0;

        // ICORDS at offset: 360 + 8(ICAT) + 2(ABPP) + 1(PJUST) = 371
        let icords = extract_str(&subheader, 371, 1);
        assert_eq!(icords, "G", "ICORDS should be 'G'");
    }

    #[test]
    fn image_subheader_defaults_without_metadata() {
        let meta = MetaProvider::new();
        let asset = make_asset("img1", AssetType::Image, meta);
        let writer = make_writer();
        let hints = EncodingHints {
            nppbh: 1,
            nppbv: 1,
            ..EncodingHints::default()
        };

        let subheader = writer
            .create_image_subheader_with_tres(&asset, &[], None, &hints, 1)
            .unwrap()
            .0;

        // ISCLAS defaults to "U"
        assert_eq!(extract_str(&subheader, 123, 1), "U");
        // ICAT defaults to "VIS"
        assert!(extract_str(&subheader, 360, 8).starts_with("VIS"));
        // ICORDS defaults to " "
        assert_eq!(extract_str(&subheader, 371, 1), " ");
        // NICOM defaults to "0", followed directly by IC
        assert_eq!(extract_str(&subheader, 372, 3), "0NC");
    }

    /// Build an image subheader for `meta` with 1x1 blocking.
    fn image_subheader_for(meta: MetaProvider) -> Result<Vec<u8>, CodecError> {
        let asset = make_asset("img:0", AssetType::Image, meta);
        let hints = EncodingHints {
            nppbh: 1,
            nppbv: 1,
            ..EncodingHints::default()
        };
        make_writer()
            .create_image_subheader_with_tres(&asset, &[], None, &hints, 1)
            .map(|(subheader, _)| subheader)
    }

    #[test]
    fn image_comments_round_trip_byte_for_byte() {
        let comments = [
            "First image comment",
            "Second comment caf\u{e9} \u{c2}\u{bf}",
        ];
        let subheader =
            image_subheader_for(MetaProvider::new().set("ICOM", serde_json::json!(comments)))
                .unwrap();

        // NICOM at 372 (ICORDS blank, so no IGEOLO), then two 80-byte ICOMs, then IC.
        assert_eq!(&subheader[372..373], b"2");
        let mut expected = Vec::new();
        for comment in comments {
            expected.extend_from_slice(&text_field(comment, 80, "ICOM").unwrap());
        }
        assert_eq!(&subheader[373..533], expected.as_slice());
        // ECS-A is one byte per character: e-acute is 0xE9, not UTF-8.
        assert_eq!(&subheader[453 + 15..453 + 20], b"caf\xe9 ");
        assert_eq!(&subheader[533..535], b"NC");

        // Read the written file back and write its metadata again: the image
        // subheader comes out identical.
        let bytes = write_segments(vec![(
            "img:0",
            AssetType::Image,
            MetaProvider::new().set("ICOM", serde_json::json!(comments)),
        )])
        .unwrap();
        let read = read_segment_metadata(bytes, AssetType::Image).remove(0);
        assert_eq!(field(&read, "NICOM"), "2");
        let read_comments: Vec<String> = read["ICOM"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().trim_end().to_string())
            .collect();
        assert_eq!(read_comments, comments);
        let rewritten = image_subheader_for(MetaProvider { data: read }).unwrap();
        assert_eq!(rewritten, subheader);
    }

    #[test]
    fn invalid_image_comments_are_rejected() {
        for value in [
            serde_json::json!(vec!["c"; 10]),
            serde_json::json!("not a list"),
            serde_json::json!([1, 2]),
        ] {
            let err = image_subheader_for(MetaProvider::new().set("ICOM", value.clone()))
                .unwrap_err()
                .to_string();
            assert!(err.contains("ICOM"), "{value}: unexpected error: {err}");
        }
        // A character outside ECS-A names the comment it is in.
        let err = image_subheader_for(
            MetaProvider::new().set("ICOM", serde_json::json!(["ok", "\u{20ac}"])),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("ICOM2"), "unexpected error: {err}");
    }

    // =========================================================================
    // Helper function unit tests
    // =========================================================================

    #[test]
    fn get_metadata_field_returns_value_from_dict() {
        let mut dict = HashMap::new();
        dict.insert("FTITLE".to_string(), serde_json::json!("My Title"));
        let result = get_metadata_field(&dict, "FTITLE", "", 80).unwrap();
        assert_eq!(result.len(), 80);
        assert_eq!(result.trim_ascii_end(), b"My Title");
    }

    #[test]
    fn get_metadata_field_returns_default_when_missing() {
        let dict = HashMap::new();
        let result = get_metadata_field(&dict, "FTITLE", "default", 10).unwrap();
        assert_eq!(result, b"default   ");
    }

    #[test]
    fn get_metadata_field_truncates_long_values() {
        let mut dict = HashMap::new();
        dict.insert(
            "FIELD".to_string(),
            serde_json::json!("This is a very long value"),
        );
        let result = get_metadata_field(&dict, "FIELD", "", 10).unwrap();
        assert_eq!(result, b"This is a ");
    }

    /// ECS-A text is one byte per character: "Â¿" (as read from the bytes
    /// 0xC2 0xBF) writes back as those two bytes, and the field is padded to
    /// its width in bytes, not characters.
    #[test]
    fn get_metadata_field_encodes_ecs_a_one_byte_per_character() {
        let mut dict = HashMap::new();
        dict.insert("FTITLE".to_string(), serde_json::json!("\u{C2}\u{BF}µ"));
        let result = get_metadata_field(&dict, "FTITLE", "", 8).unwrap();
        assert_eq!(result, b"\xC2\xBF\xB5     ");
    }

    #[test]
    fn get_metadata_field_rejects_characters_outside_ecs_a() {
        let mut dict = HashMap::new();
        dict.insert("ONAME".to_string(), serde_json::json!("price €5"));
        let err = get_metadata_field(&dict, "ONAME", "", 24).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("ONAME"), "{message}");
        assert!(message.contains("U+20AC"), "{message}");
    }

    #[test]
    fn get_metadata_bytes_returns_array_values() {
        let mut dict = HashMap::new();
        dict.insert("FBKGC".to_string(), serde_json::json!([255, 128, 64]));
        let result = get_metadata_bytes(&dict, "FBKGC", &[0, 0, 0], 3).unwrap();
        assert_eq!(result, vec![255, 128, 64]);
    }

    #[test]
    fn get_metadata_bytes_returns_default_when_missing() {
        let dict = HashMap::new();
        let result = get_metadata_bytes(&dict, "FBKGC", &[10, 20, 30], 3).unwrap();
        assert_eq!(result, vec![10, 20, 30]);
    }

    #[test]
    fn get_metadata_bytes_pads_short_arrays() {
        let mut dict = HashMap::new();
        dict.insert("FBKGC".to_string(), serde_json::json!([255]));
        let result = get_metadata_bytes(&dict, "FBKGC", &[0, 0, 0], 3).unwrap();
        assert_eq!(result, vec![255, 0, 0]);
    }

    /// The reader exposes FBKGC as a hex string; the writer decodes the same
    /// form, so copied metadata keeps its bytes (not the ASCII of the digits).
    #[test]
    fn get_metadata_bytes_decodes_hex_strings() {
        for (hex, expected) in [("007f00", [0x00, 0x7f, 0x00]), ("7E7E7E", [0x7e; 3])] {
            let mut dict = HashMap::new();
            dict.insert("FBKGC".to_string(), serde_json::json!(hex));
            let result = get_metadata_bytes(&dict, "FBKGC", &[0, 0, 0], 3).unwrap();
            assert_eq!(result, expected, "{hex}");
        }
    }

    #[test]
    fn get_metadata_bytes_uses_default_for_null() {
        let mut dict = HashMap::new();
        dict.insert("FBKGC".to_string(), serde_json::Value::Null);
        let result = get_metadata_bytes(&dict, "FBKGC", &[1, 2, 3], 3).unwrap();
        assert_eq!(result, vec![1, 2, 3]);
    }

    #[test]
    fn get_metadata_bytes_rejects_malformed_values() {
        for value in [
            serde_json::json!("007"),
            serde_json::json!("007f0000"),
            serde_json::json!("zz7f00"),
            serde_json::json!([0, 256, 0]),
            serde_json::json!([0, -1, 0]),
            serde_json::json!([0, 0, 0, 0]),
            serde_json::json!(["00", 0, 0]),
            serde_json::json!(8323072),
        ] {
            let mut dict = HashMap::new();
            dict.insert("FBKGC".to_string(), value.clone());
            let err = get_metadata_bytes(&dict, "FBKGC", &[0, 0, 0], 3).unwrap_err();
            assert!(
                matches!(err, JBPError::ValidationError { .. }),
                "{value}: {err}"
            );
            assert!(err.to_string().contains("FBKGC"), "{value}: {err}");
        }
    }

    #[test]
    fn write_security_fields_produces_correct_size() {
        let dict = HashMap::new();
        let mut buf = Vec::new();
        write_security_fields(&mut buf, &dict, "FS").unwrap();
        // 1+2+11+2+20+2+8+4+1+8+43+1+40+1+8+15 = 167
        assert_eq!(buf.len(), 167, "Security block should be 167 bytes");
    }

    #[test]
    fn write_security_fields_honors_metadata() {
        let mut dict = HashMap::new();
        dict.insert("FSCLAS".to_string(), serde_json::json!("S"));
        dict.insert("FSCLSY".to_string(), serde_json::json!("US"));
        let mut buf = Vec::new();
        write_security_fields(&mut buf, &dict, "FS").unwrap();
        assert_eq!(extract_str(&buf, 0, 1), "S");
        assert_eq!(extract_str(&buf, 1, 2), "US");
    }

    // =========================================================================
    // End-to-end round-trip: write file with metadata, verify fields in output
    // =========================================================================

    #[test]
    fn end_to_end_file_header_metadata_round_trip() {
        let dir = std::env::temp_dir().join("metadata_e2e_test");
        std::fs::create_dir_all(&dir).ok();
        let path = dir.join("metadata_test.ntf");

        let file_meta = MetaProvider::new()
            .set("FTITLE", "E2E Test Title")
            .set("ONAME", "E2E Author")
            .set("OPHONE", "555-1234")
            .set("FSCLAS", "U")
            .set("OSTAID", "E2ETEST");

        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer.set_metadata(Arc::new(file_meta)).unwrap();

        // Add a minimal text asset so the file has content
        let text_meta = MetaProvider::new().set("TSCLAS", "C");
        let text_provider = MetaAssetProvider::new("text1", AssetType::Text, text_meta);
        writer
            .add_asset(
                "text1",
                AssetProvider::Text(Arc::new(text_provider)),
                "Test Text",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();

        // Read back the file and verify header fields
        let data = std::fs::read(&path).unwrap();
        assert!(
            data.len() > 342,
            "File should be large enough to contain header"
        );

        // Verify FTITLE
        let ftitle = extract_str(&data, 39, 80);
        assert!(
            ftitle.starts_with("E2E Test Title"),
            "FTITLE should contain metadata value, got '{}'",
            ftitle.trim()
        );

        // Verify OSTAID
        let ostaid = extract_str(&data, 15, 10);
        assert!(
            ostaid.starts_with("E2ETEST"),
            "OSTAID should contain metadata value, got '{}'",
            ostaid.trim()
        );

        // Verify ONAME
        let oname = extract_str(&data, 300, 24);
        assert!(
            oname.starts_with("E2E Author"),
            "ONAME should contain metadata value, got '{}'",
            oname.trim()
        );

        // Verify OPHONE
        let ophone = extract_str(&data, 324, 18);
        assert!(
            ophone.starts_with("555-1234"),
            "OPHONE should contain metadata value, got '{}'",
            ophone.trim()
        );

        // Clean up
        std::fs::remove_file(&path).ok();
    }

    // =========================================================================
    // Display levels, attachment levels, locations and segment identifiers
    // =========================================================================

    /// Queue `assets` (key, type, metadata) in order, write the file, and
    /// return its bytes, or the error `close()` reported.
    fn write_segments(assets: Vec<(&str, AssetType, MetaProvider)>) -> Result<Vec<u8>, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("levels.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        for (key, asset_type, meta) in assets {
            let queued = make_asset(key, asset_type, meta);
            writer
                .add_asset(key, queued.provider, &queued.title, "", &[])
                .unwrap();
        }
        writer.close().map_err(|e| e.to_string())?;
        Ok(std::fs::read(&path).unwrap())
    }

    /// Read `bytes` back and return each segment's metadata, keyed by the
    /// reader's asset key, for segments of `asset_type`.
    fn read_segment_metadata(
        bytes: Vec<u8>,
        asset_type: AssetType,
    ) -> Vec<HashMap<String, serde_json::Value>> {
        use crate::jbp::reader::JBPDatasetReader;
        use crate::owned_buffer::OwnedBuffer;
        use crate::traits::DatasetReaderImpl;

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(bytes)).unwrap();
        reader
            .get_asset_keys(Some(asset_type), None)
            .iter()
            .map(|key| reader.get_asset(key).unwrap().metadata().entries(None))
            .collect()
    }

    fn field<'a>(meta: &'a HashMap<String, serde_json::Value>, key: &str) -> &'a str {
        meta.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("{key} missing from {:?}", meta.keys()))
    }

    #[test]
    fn display_levels_locations_and_ids_round_trip() {
        let bytes = write_segments(vec![
            (
                "img:0",
                AssetType::Image,
                MetaProvider::new()
                    .set("IDLVL", "002")
                    .set("IALVL", "000")
                    .set("ILOC", "0000000000"),
            ),
            (
                "img:1",
                AssetType::Image,
                MetaProvider::new()
                    .set("IDLVL", "005")
                    .set("IALVL", "002")
                    .set("ILOC", "0001000020"),
            ),
            (
                "gfx:0",
                AssetType::Graphics,
                MetaProvider::new()
                    .set("SID", "ARROW01")
                    .set("SNAME", "North arrow")
                    .set("SDLVL", "003")
                    .set("SALVL", "005")
                    .set("SLOC", "0000300004"),
            ),
            (
                "text:0",
                AssetType::Text,
                MetaProvider::new()
                    .set("TEXTID", "NOTE-01")
                    .set("TXTALVL", "002"),
            ),
        ])
        .unwrap();

        let images = read_segment_metadata(bytes.clone(), AssetType::Image);
        assert_eq!(images.len(), 2);
        assert_eq!(field(&images[0], "IDLVL"), "002");
        assert_eq!(field(&images[0], "IALVL"), "000");
        assert_eq!(field(&images[0], "ILOC"), "0000000000");
        assert_eq!(field(&images[1], "IDLVL"), "005");
        assert_eq!(field(&images[1], "IALVL"), "002");
        assert_eq!(field(&images[1], "ILOC"), "0001000020");

        let graphics = read_segment_metadata(bytes.clone(), AssetType::Graphics);
        assert_eq!(graphics.len(), 1);
        assert_eq!(field(&graphics[0], "SID").trim_end(), "ARROW01");
        assert_eq!(field(&graphics[0], "SNAME").trim_end(), "North arrow");
        assert_eq!(field(&graphics[0], "SDLVL"), "003");
        assert_eq!(field(&graphics[0], "SALVL"), "005");
        assert_eq!(field(&graphics[0], "SLOC"), "0000300004");

        let texts = read_segment_metadata(bytes, AssetType::Text);
        assert_eq!(texts.len(), 1);
        assert_eq!(field(&texts[0], "TEXTID").trim_end(), "NOTE-01");
        assert_eq!(field(&texts[0], "TXTALVL"), "002");
    }

    #[test]
    fn default_display_levels_are_unique_and_skip_supplied_ones() {
        let bytes = write_segments(vec![
            ("img:0", AssetType::Image, MetaProvider::new()),
            (
                "img:1",
                AssetType::Image,
                MetaProvider::new().set("IDLVL", "1"),
            ),
            ("img:2", AssetType::Image, MetaProvider::new()),
            ("gfx:0", AssetType::Graphics, MetaProvider::new()),
        ])
        .unwrap();

        let images = read_segment_metadata(bytes.clone(), AssetType::Image);
        let image_levels: Vec<&str> = images.iter().map(|m| field(m, "IDLVL")).collect();
        assert_eq!(image_levels, ["002", "001", "003"]);
        let graphics = read_segment_metadata(bytes, AssetType::Graphics);
        assert_eq!(field(&graphics[0], "SDLVL"), "004");
        // Absent attachment levels and locations keep their defaults.
        assert_eq!(field(&images[0], "IALVL"), "000");
        assert_eq!(field(&images[0], "ILOC"), "0000000000");
        assert_eq!(field(&graphics[0], "SALVL"), "000");
    }

    #[test]
    fn colliding_display_levels_are_rejected() {
        let err = write_segments(vec![
            (
                "img:0",
                AssetType::Image,
                MetaProvider::new().set("IDLVL", "002"),
            ),
            (
                "gfx:0",
                AssetType::Graphics,
                MetaProvider::new().set("SDLVL", "002"),
            ),
        ])
        .unwrap_err();
        assert!(
            err.contains("display level 002") && err.contains("img:0") && err.contains("gfx:0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn invalid_levels_are_rejected() {
        for (asset_type, key, value) in [
            (AssetType::Image, "IDLVL", "000"),
            (AssetType::Image, "IDLVL", "abc"),
            (AssetType::Image, "IALVL", "999"),
            (AssetType::Graphics, "SDLVL", "1000"),
            (AssetType::Text, "TXTALVL", "-1"),
        ] {
            let err = write_segments(vec![("a", asset_type, MetaProvider::new().set(key, value))])
                .unwrap_err();
            assert!(err.contains(key), "{key}={value}: unexpected error: {err}");
        }
    }

    #[test]
    fn integer_levels_are_accepted() {
        let meta = MetaProvider::new()
            .set("IDLVL", 7)
            .set("IALVL", serde_json::json!(3));
        let asset = make_asset("img1", AssetType::Image, meta);
        let (levels, _) = resolve_display_levels(&[&asset], &[]).unwrap();
        assert_eq!(levels, [7]);
        let dict = asset.provider.metadata().entries(None);
        assert_eq!(attachment_level_field(&dict, "IALVL").unwrap(), b"003");
    }

    #[test]
    fn segment_ids_fall_back_to_asset_key_and_blank_sname_is_kept() {
        let writer = make_writer();

        let text = make_asset("text:0", AssetType::Text, MetaProvider::new());
        let subheader = writer.create_text_subheader(&text).unwrap();
        assert_eq!(extract_str(&subheader, 2, 7), "text:0 ");

        let gfx = make_asset(
            "gfx:0",
            AssetType::Graphics,
            MetaProvider::new().set("SNAME", ""),
        );
        let subheader = writer.create_graphic_subheader(&gfx, 1).unwrap();
        assert_eq!(extract_str(&subheader, 2, 10), "gfx:0     ");
        assert_eq!(extract_str(&subheader, 12, 20), " ".repeat(20));
    }
}

/// Edge blocks of JPEG-compressed images (C3, M3) are full NPPBV x NPPBH
/// streams (JBP-2021.2-063/064), not clipped to the image.
#[cfg(all(test, feature = "jpeg"))]
mod jpeg_edge_block_tests {
    use super::*;
    use crate::buffered::{
        BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
    };
    use crate::jbp::image::ImageDataMask;
    use crate::jbp::JBPDatasetReader;
    use crate::owned_buffer::OwnedBuffer;
    use crate::traits::DatasetReaderImpl;
    use tempfile::tempdir;

    // 20 x 13 in 8 x 8 blocks: a 2 x 3 grid whose last column holds 4
    // valid columns and whose last row holds 5 valid rows.
    const ROWS: u32 = 13;
    const COLS: u32 = 20;
    const BLOCK: u32 = 8;
    const GRID: (u32, u32) = (2, 3);

    fn sample(band: u32, row: u32, col: u32) -> u8 {
        // A smooth ramp that stays below 255, so the lossy codec stays close.
        (row * 3 + col * 2 + band * 50) as u8
    }

    /// The image's pixels for one block, clipped to the image, BSQ.
    fn block_pixels(bands: u32, block_row: u32, block_col: u32) -> Vec<u8> {
        let rows = (block_row * BLOCK)..((block_row + 1) * BLOCK).min(ROWS);
        let cols = (block_col * BLOCK)..((block_col + 1) * BLOCK).min(COLS);
        let mut out = Vec::new();
        for band in 0..bands {
            for row in rows.clone() {
                out.extend(cols.clone().map(|col| sample(band, row, col)));
            }
        }
        out
    }

    /// A `bands`-band image; `skip` lists blocks left out (masked IC only).
    fn image(bands: u32, ic: &str, imode: &str, skip: &[(u32, u32)]) -> BufferedImageAssetProvider {
        image_with(bands, ic, imode, skip, &[])
    }

    /// [`image`] with further metadata fields.
    fn image_with(
        bands: u32,
        ic: &str,
        imode: &str,
        skip: &[(u32, u32)],
        fields: &[(&str, &str)],
    ) -> BufferedImageAssetProvider {
        let config = MemoryImageConfig::new(COLS, ROWS)
            .with_bands(bands)
            .with_block_size(BLOCK, BLOCK);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!(ic));
        meta.set("IMODE", serde_json::json!(imode));
        for (key, value) in fields {
            meta.set(key, serde_json::json!(value));
        }
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        for block_row in 0..GRID.0 {
            for block_col in 0..GRID.1 {
                if !skip.contains(&(block_row, block_col)) {
                    provider
                        .set_block_bytes(
                            block_row,
                            block_col,
                            &block_pixels(bands, block_row, block_col),
                        )
                        .unwrap();
                }
            }
        }
        provider
    }

    fn encode(provider: &BufferedImageAssetProvider, ic: &str, imode: &str) -> Vec<u8> {
        let hints = EncodingHints {
            imode: imode.to_string(),
            ic: ic.to_string(),
            nppbh: BLOCK,
            nppbv: BLOCK,
            ..EncodingHints::default()
        };
        let props = ImageProperties {
            nrows: ROWS,
            ncols: COLS,
            nbands: provider.num_bands(),
            nppbh: BLOCK,
            nppbv: BLOCK,
            ..ImageProperties::default()
        };
        JBPDatasetWriter::encode_image_with_block_encoder(provider, &hints, &props).unwrap()
    }

    /// Walks one JPEG stream from SOI; returns its SOF (height, width) and
    /// the length of the stream through EOI.
    fn jpeg_stream(data: &[u8]) -> ((u16, u16), usize) {
        assert_eq!(&data[..2], [0xFF, 0xD8], "stream must start with SOI");
        let mut pos = 2;
        let mut sof = None;
        loop {
            assert_eq!(data[pos], 0xFF, "expected a marker at {pos}");
            let marker = data[pos + 1];
            let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
            if (0xC0..=0xC3).contains(&marker) {
                let height = u16::from_be_bytes([data[pos + 5], data[pos + 6]]);
                let width = u16::from_be_bytes([data[pos + 7], data[pos + 8]]);
                sof = Some((height, width));
            }
            pos += 2 + len;
            if marker == 0xDA {
                break;
            }
        }
        // Entropy-coded data: 0xFF is followed by a stuffed 0x00 or RSTn.
        while !(data[pos] == 0xFF && data[pos + 1] == 0xD9) {
            pos += 1;
        }
        (sof.expect("stream has an SOF marker"), pos + 2)
    }

    #[test]
    fn masked_jpeg_edge_blocks_are_full_size() {
        // A missing interior-row block plus every edge block present.
        let skip = [(0, 0)];
        for (bands, imode) in [(1, "B"), (3, "P")] {
            let provider = image(bands, "M3", imode, &skip);
            let encoded = encode(&provider, "M3", imode);
            let imode_enum = InterleaveMode::from_char(imode.chars().next().unwrap()).unwrap();
            let (mask, _) =
                ImageDataMask::parse(&encoded, GRID.0 * GRID.1, bands, imode_enum).unwrap();
            let data = &encoded[mask.image_data_offset as usize..];
            let mut seen = 0;
            for block_row in 0..GRID.0 {
                for block_col in 0..GRID.1 {
                    let offset =
                        mask.get_block_offset(block_row, block_col, GRID.1, GRID.0, 0, imode_enum);
                    if skip.contains(&(block_row, block_col)) {
                        assert_eq!(offset, None);
                        continue;
                    }
                    let offset = offset.expect("present block has an offset") as usize;
                    let (sof, _) = jpeg_stream(&data[offset..]);
                    assert_eq!(
                        sof,
                        (BLOCK as u16, BLOCK as u16),
                        "{bands}-band block ({block_row}, {block_col})"
                    );
                    seen += 1;
                }
            }
            assert_eq!(seen, 5);
        }
    }

    #[test]
    fn jpeg_edge_blocks_are_full_size() {
        for (bands, imode) in [(1, "B"), (3, "P")] {
            let provider = image(bands, "C3", imode, &[]);
            let encoded = encode(&provider, "C3", imode);
            let mut pos = 0;
            let mut blocks = 0;
            while pos < encoded.len() {
                let (sof, len) = jpeg_stream(&encoded[pos..]);
                assert_eq!(
                    sof,
                    (BLOCK as u16, BLOCK as u16),
                    "{bands}-band block {blocks}"
                );
                pos += len;
                blocks += 1;
            }
            assert_eq!(blocks, GRID.0 * GRID.1);
        }
    }

    #[test]
    fn jpeg_edge_blocks_round_trip() {
        let dir = tempdir().unwrap();
        for (ic, skip) in [("C3", &[][..]), ("M3", &[(0, 1)][..])] {
            for (bands, imode) in [(1, "B"), (3, "P")] {
                let path = dir.path().join(format!("{ic}_{bands}.ntf"));
                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
                let provider = Arc::new(image(bands, ic, imode, skip));
                writer
                    .add_asset("image:0", AssetProvider::Image(provider), "Image", "", &[])
                    .unwrap();
                writer.close().unwrap();

                let buffer = OwnedBuffer::from_vec(std::fs::read(&path).unwrap());
                let reader = JBPDatasetReader::from_buffer(buffer).unwrap();
                let key = reader
                    .get_asset_keys(None, None)
                    .into_iter()
                    .next()
                    .unwrap();
                let image = reader.get_asset(&key).unwrap().as_image().unwrap().clone();
                for block_row in 0..GRID.0 {
                    for block_col in 0..GRID.1 {
                        if skip.contains(&(block_row, block_col)) {
                            continue;
                        }
                        let block = image.get_block(block_row, block_col, 0, None).unwrap();
                        let got = block.as_bytes().unwrap();
                        let want = block_pixels(bands, block_row, block_col);
                        assert_eq!(got.len(), want.len());
                        let worst = got
                            .iter()
                            .zip(&want)
                            .map(|(a, b)| a.abs_diff(*b))
                            .max()
                            .unwrap();
                        assert!(
                            worst <= 8,
                            "{ic} {bands}-band block ({block_row}, {block_col}): error {worst}"
                        );
                    }
                }
            }
        }
    }

    /// Number of components (Nf) in a JPEG stream's SOF.
    fn jpeg_components(data: &[u8]) -> u8 {
        let mut pos = 2;
        loop {
            let marker = data[pos + 1];
            let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
            if (0xC0..=0xC3).contains(&marker) {
                return data[pos + 9];
            }
            assert_ne!(marker, 0xDA, "no SOF before the scan");
            pos += 2 + len;
        }
    }

    #[test]
    fn masked_jpeg_imode_s_records_every_band() {
        // Under IMODE=S every band of every block has its own record (JBP
        // §5.13.4.6), pointing at a full-size one-band JPEG stream
        // (MIL-STD-188-198A §4.15.2), stored band-major (§5.2.3.3.2.2).
        let skip = [(0, 0)];
        let bands = 3;
        let provider = image(bands, "M3", "S", &skip);
        let encoded = encode(&provider, "M3", "S");
        let (mask, _) =
            ImageDataMask::parse(&encoded, GRID.0 * GRID.1, bands, InterleaveMode::S).unwrap();
        let data = &encoded[mask.image_data_offset as usize..];
        let mut expected_offset = 0;
        for band in 0..bands {
            for block_row in 0..GRID.0 {
                for block_col in 0..GRID.1 {
                    let offset = mask.get_block_offset(
                        block_row,
                        block_col,
                        GRID.1,
                        GRID.0,
                        band,
                        InterleaveMode::S,
                    );
                    if skip.contains(&(block_row, block_col)) {
                        assert_eq!(offset, None);
                        continue;
                    }
                    let offset = offset.expect("present block has an offset") as usize;
                    assert_eq!(
                        offset, expected_offset,
                        "band {band} ({block_row}, {block_col})"
                    );
                    let (sof, len) = jpeg_stream(&data[offset..]);
                    assert_eq!(sof, (BLOCK as u16, BLOCK as u16));
                    assert_eq!(jpeg_components(&data[offset..]), 1);
                    expected_offset += len;
                }
            }
        }
        assert_eq!(expected_offset, data.len());
    }

    #[test]
    fn masked_jpeg_imode_s_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("m3_s.ntf");
        let skip = [(0, 1)];
        let bands = 3;
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        let provider = Arc::new(image(bands, "M3", "S", &skip));
        writer
            .add_asset("image:0", AssetProvider::Image(provider), "Image", "", &[])
            .unwrap();
        writer.close().unwrap();

        let buffer = OwnedBuffer::from_vec(std::fs::read(&path).unwrap());
        let reader = JBPDatasetReader::from_buffer(buffer).unwrap();
        let key = reader
            .get_asset_keys(None, None)
            .into_iter()
            .next()
            .unwrap();
        let image = reader.get_asset(&key).unwrap().as_image().unwrap().clone();
        for selection in [vec![0u32, 1, 2], vec![2], vec![2, 0]] {
            for block_row in 0..GRID.0 {
                for block_col in 0..GRID.1 {
                    let present = !skip.contains(&(block_row, block_col));
                    assert_eq!(image.has_block(block_row, block_col, 0).unwrap(), present);
                    if !present {
                        continue;
                    }
                    let block = image
                        .get_block(block_row, block_col, 0, Some(&selection))
                        .unwrap();
                    let got = block.as_bytes().unwrap();
                    let all = block_pixels(bands, block_row, block_col);
                    let plane = all.len() / bands as usize;
                    let want: Vec<u8> = selection
                        .iter()
                        .flat_map(|&b| all[b as usize * plane..(b as usize + 1) * plane].to_vec())
                        .collect();
                    assert_eq!(got.len(), want.len());
                    let worst = got
                        .iter()
                        .zip(&want)
                        .map(|(a, b)| a.abs_diff(*b))
                        .max()
                        .unwrap();
                    assert!(
                        worst <= 8,
                        "bands {selection:?} block ({block_row}, {block_col}): error {worst}"
                    );
                }
            }
        }
    }

    /// Writes `provider` as a NITF and returns the file and its first image.
    fn write_and_open(
        provider: BufferedImageAssetProvider,
    ) -> (Vec<u8>, Arc<dyn ImageAssetProvider>) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(provider)),
                "Image",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let file = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file.clone())).unwrap();
        let key = reader
            .get_asset_keys(None, None)
            .into_iter()
            .next()
            .unwrap();
        let image = reader.get_asset(&key).unwrap().as_image().unwrap().clone();
        (file, image)
    }

    /// Number of scans (SOS markers) in one JPEG stream.
    fn jpeg_scans(stream: &[u8]) -> usize {
        stream.windows(2).filter(|w| *w == [0xFF, 0xDA]).count()
    }

    #[test]
    fn jpeg_imode_b_three_bands_is_one_frame_per_block() {
        // MIL-STD-188-198A §4.15.2, §5.2.3.3.1.3: one stream per block, one
        // frame of three components, one scan per component.
        let encoded = encode(&image(3, "C3", "B", &[]), "C3", "B");
        let mut pos = 0;
        let mut blocks = 0;
        while pos < encoded.len() {
            let (sof, len) = jpeg_stream(&encoded[pos..]);
            let stream = &encoded[pos..pos + len];
            assert_eq!(sof, (BLOCK as u16, BLOCK as u16));
            assert_eq!(jpeg_components(stream), 3, "block {blocks}");
            assert_eq!(jpeg_scans(stream), 3, "block {blocks}");
            pos += len;
            blocks += 1;
        }
        assert_eq!(blocks, GRID.0 * GRID.1);
    }

    #[test]
    fn jpeg_streams_carry_the_image_app6_and_restart_markers() {
        // MIL-STD-188-198A §5.2.3.3.5.5.1, Table XV: every stream starts SOI,
        // APP6 (with the image's IMODE and block grid, also when masked images
        // are encoded block by block), and has no other APPn; §5.2.3.3.1.4: a
        // restart interval of at most one MCU row (one MCU in an 8 x 8 block).
        use crate::jbp::image::jpeg_scans::MarkerLayout;
        type Case<'a> = (&'a str, u32, &'a str, &'a [(u32, u32)]);
        let cases: [Case; 7] = [
            ("C3", 1, "B", &[]),
            ("C3", 3, "P", &[]),
            ("C3", 3, "B", &[]),
            ("C3", 4, "S", &[]),
            ("M3", 1, "B", &[(0, 1)]),
            ("M3", 3, "P", &[(0, 1)]),
            ("M3", 3, "S", &[(1, 2)]),
        ];
        for (ic, bands, imode, skip) in cases {
            let encoded = encode(&image(bands, ic, imode, skip), ic, imode);
            let mut data = &encoded[..];
            if ic == "M3" {
                let imode = InterleaveMode::from_char(imode.chars().next().unwrap()).unwrap();
                let (mask, _) =
                    ImageDataMask::parse(&encoded, GRID.0 * GRID.1, bands, imode).unwrap();
                data = &encoded[mask.image_data_offset as usize..];
            }
            let present = (GRID.0 * GRID.1) as usize - skip.len();
            let per_block = if imode == "S" { bands as usize } else { 1 };
            let mut streams = 0;
            while !data.is_empty() {
                let (_, len) = jpeg_stream(data);
                let layout = MarkerLayout::of(&data[..len]);
                let markers = layout.markers();
                let what = format!("{ic} {bands}-band IMODE={imode} stream {streams}");
                assert_eq!(&markers[..2], &[0xD8, 0xE6], "{what}");
                let apps = markers.iter().filter(|m| (0xE0..=0xEF).contains(*m));
                assert_eq!(apps.count(), 1, "{what}");
                assert_eq!(layout.restart_interval(), Some(1), "{what}");
                let app6 = layout.body(0xE6).unwrap();
                assert_eq!(&app6[..5], b"NITF\0", "{what}");
                assert_eq!(app6[7], imode.as_bytes()[0], "{what}");
                assert_eq!(&app6[8..12], &[0, GRID.1 as u8, 0, GRID.0 as u8], "{what}");
                data = &data[len..];
                streams += 1;
            }
            assert_eq!(
                streams,
                present * per_block,
                "{ic} {bands}-band IMODE={imode}"
            );
        }
    }

    #[test]
    fn jpeg_imode_s_streams_are_band_major() {
        // MIL-STD-188-198A §5.2.3.3.2.2: every block of band 0, then every
        // block of band 1, ..., each a full-size one-band stream, no prefix.
        for bands in [2, 4] {
            let encoded = encode(&image(bands, "C3", "S", &[]), "C3", "S");
            let mut pos = 0;
            for band in 0..bands {
                for block_row in 0..GRID.0 {
                    for block_col in 0..GRID.1 {
                        let (sof, len) = jpeg_stream(&encoded[pos..]);
                        let stream = &encoded[pos..pos + len];
                        assert_eq!(sof, (BLOCK as u16, BLOCK as u16));
                        assert_eq!(jpeg_components(stream), 1);
                        let pixels = crate::jpeg::ffi::decompress_8bit(
                            stream,
                            BLOCK as usize,
                            BLOCK as usize,
                            1,
                        )
                        .unwrap()
                        .pixels;
                        // The valid corner holds this band of this block.
                        let all = block_pixels(bands, block_row, block_col);
                        let cols = all.len()
                            / bands as usize
                            / BLOCK.min(ROWS - block_row * BLOCK) as usize;
                        let want = &all[band as usize * (all.len() / bands as usize)..];
                        assert!(
                            pixels[..cols]
                                .iter()
                                .zip(want)
                                .all(|(a, b)| a.abs_diff(*b) <= 8),
                            "{bands} bands: band {band} block ({block_row}, {block_col})"
                        );
                        pos += len;
                    }
                }
            }
            assert_eq!(pos, encoded.len());
        }
    }

    #[test]
    fn jpeg_multiband_round_trip() {
        // (IC, bands, IMODE, blocks left out)
        type Case<'a> = (&'a str, u32, &'a str, &'a [(u32, u32)]);
        let cases: [Case; 6] = [
            ("C3", 3, "B", &[]),
            ("C3", 2, "S", &[]),
            ("C3", 3, "S", &[]),
            ("C3", 4, "S", &[]),
            ("M3", 3, "B", &[(0, 1)]),
            ("M3", 4, "S", &[(0, 1)]),
        ];
        for (ic, bands, imode, skip) in cases {
            let (file, image) = write_and_open(self::image(bands, ic, imode, skip));
            assert_eq!(image.num_bands(), bands);
            let all_bands: Vec<u32> = (0..bands).collect();
            for selection in [all_bands, vec![bands - 1, 0]] {
                for block_row in 0..GRID.0 {
                    for block_col in 0..GRID.1 {
                        if skip.contains(&(block_row, block_col)) {
                            continue;
                        }
                        let block = image
                            .get_block(block_row, block_col, 0, Some(&selection))
                            .unwrap();
                        let got = block.as_bytes().unwrap();
                        let all = block_pixels(bands, block_row, block_col);
                        let plane = all.len() / bands as usize;
                        let want: Vec<u8> = selection
                            .iter()
                            .flat_map(|&b| {
                                all[b as usize * plane..(b as usize + 1) * plane].to_vec()
                            })
                            .collect();
                        assert_eq!(got.len(), want.len());
                        let worst = got
                            .iter()
                            .zip(&want)
                            .map(|(a, b)| a.abs_diff(*b))
                            .max()
                            .unwrap();
                        assert!(
                            worst <= 8,
                            "{ic} {bands}-band IMODE={imode} bands {selection:?} \
                             block ({block_row}, {block_col}): error {worst}"
                        );
                    }
                }
            }
            // The chunk helper lives in codec::tests, which needs these formats.
            #[cfg(all(feature = "png", feature = "dted"))]
            if ic == "C3" {
                // Every chunk of the tile index decodes like get_block; under
                // IMODE=S each band of a block is its own chunk.
                let index =
                    crate::codec::tests::assert_chunks_decode_like_get_block(image.as_ref(), &file);
                assert_eq!(index.is_band_separated(), imode == "S");
            }
        }
    }

    #[test]
    fn jpeg_three_band_p_records_the_colour_space_it_is_coded_in() {
        // MIL-STD-188-198A §5.1.1.2.1: three interleaved components are coded
        // in YCbCr601 (Cb, Cr subsampled, Table V) unless the metadata asks for
        // RGB, which is coded directly at full resolution; IREP, IREPBAND
        // (JBP Table 5.13-3) and the APP6 stream colour say which.
        use crate::jbp::image::jpeg_scans::MarkerLayout;
        // (IC, IMODE, metadata IREP, IREP, IREPBANDs, stream colour, Y sampling)
        type Case<'a> = (&'a str, &'a str, Option<&'a str>, &'a str, &'a str, u8, u8);
        let cases: [Case; 6] = [
            ("C3", "P", None, "YCbCr601", "Y Cb", 2, 0x22),
            ("C3", "P", Some("YCbCr601"), "YCbCr601", "Y Cb", 2, 0x22),
            ("C3", "P", Some("RGB"), "RGB", "R G ", 1, 0x11),
            ("M3", "P", None, "YCbCr601", "Y Cb", 2, 0x22),
            ("M3", "P", Some("RGB"), "RGB", "R G ", 1, 0x11),
            // Under IMODE=B the bands are always coded directly (Table VII).
            ("C3", "B", Some("YCbCr601"), "RGB", "R G ", 1, 0x11),
        ];
        for (ic, imode, meta_irep, irep, irepbands, stream_color, y_sampling) in cases {
            let what = format!("{ic} IMODE={imode} IREP {meta_irep:?}");
            let fields: Vec<_> = meta_irep.map(|v| ("IREP", v)).into_iter().collect();
            let (file, image) = write_and_open(image_with(3, ic, imode, &[], &fields));
            let entries = image.metadata().entries(None);
            let field = |k: &str| entries.get(k).and_then(|v| v.as_str()).map(str::trim);
            assert_eq!(field("IREP"), Some(irep), "{what}");
            let bands = [&irepbands[..2], &irepbands[2..]];
            let band_fields = format!("{}      N   0{}      N   0", bands[0], bands[1]);
            assert!(
                file.windows(band_fields.len())
                    .any(|w| w == band_fields.as_bytes()),
                "{what}: IREPBAND"
            );
            let start = file.windows(2).position(|w| w == [0xFF, 0xD8]).unwrap();
            let (_, len) = jpeg_stream(&file[start..]);
            let layout = MarkerLayout::of(&file[start..start + len]);
            assert_eq!(layout.body(0xE6).unwrap()[17], stream_color, "{what}");
            assert_eq!(
                layout.body(0xE6).unwrap()[12],
                1,
                "{what}: image colour RGB"
            );
            let sof = layout.body(0xC0).unwrap();
            assert_eq!(
                &sof[6..],
                &[
                    0,
                    y_sampling,
                    0,
                    1,
                    0x11,
                    1,
                    2,
                    0x11,
                    1 + u8::from(stream_color == 1)
                ],
                "{what}"
            );
            for block_row in 0..GRID.0 {
                for block_col in 0..GRID.1 {
                    let block = image.get_block(block_row, block_col, 0, None).unwrap();
                    let got = block.as_bytes().unwrap();
                    let want = block_pixels(3, block_row, block_col);
                    let worst = got
                        .iter()
                        .zip(&want)
                        .map(|(a, b)| a.abs_diff(*b))
                        .max()
                        .unwrap();
                    assert!(
                        worst <= 8,
                        "{what} block ({block_row}, {block_col}): error {worst}"
                    );
                }
            }
        }
    }

    #[test]
    fn jpeg_multiband_layouts_outside_the_standard_are_rejected() {
        // MIL-STD-188-198A: a B or P frame holds 1 or 3 bands (§5.2.3.3.1.3);
        // IMODE=S needs more than one band and more than one block (§5.2.3.3.2.2).
        let props = |nbands, ncols, nrows| ImageProperties {
            nrows,
            ncols,
            nbands,
            nbpp: 8,
            abpp: 8,
            ..ImageProperties::default()
        };
        let hints = |ic: &str, imode: &str, block| EncodingHints {
            imode: imode.to_string(),
            ic: ic.to_string(),
            nppbh: block,
            nppbv: block,
            ..EncodingHints::default()
        };
        for ic in ["C3", "M3"] {
            for (nbands, imode, block) in [
                (2, "B", 8),
                (4, "B", 8),
                (2, "P", 8),
                (4, "P", 8),
                (1, "S", 8),
                (2, "S", 32),
                (3, "S", 32),
                (4, "S", 0),
            ] {
                let err = JBPDatasetWriter::validate_encoding_hints(
                    &hints(ic, imode, block),
                    &props(nbands, 20, 13),
                )
                .expect_err(&format!("{ic} {nbands}-band IMODE={imode} block {block}"));
                assert!(err.to_string().contains("MIL-STD-188-198A"), "{err}");
            }
            for (nbands, imode, block) in [
                (1, "B", 8),
                (1, "P", 8),
                (3, "B", 32),
                (3, "P", 8),
                (2, "S", 8),
            ] {
                JBPDatasetWriter::validate_encoding_hints(
                    &hints(ic, imode, block),
                    &props(nbands, 20, 13),
                )
                .unwrap_or_else(|e| panic!("{ic} {nbands}-band IMODE={imode}: {e}"));
            }
        }
    }
}

/// COMRAT of JPEG DCT images is the `XX.Y` table code of JBP Table 5.13-6, and
/// the encoder's quality comes from the `JPEG_QUALITY` hint.
#[cfg(all(test, feature = "jpeg"))]
mod jpeg_comrat_tests {
    use super::*;
    use crate::buffered::{
        BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
    };
    use crate::jbp::image::jpeg_scans::MarkerLayout;
    use crate::jbp::JBPDatasetReader;
    use crate::owned_buffer::OwnedBuffer;
    use crate::traits::DatasetReaderImpl;
    use tempfile::tempdir;

    const SIZE: u32 = 64;
    const BLOCK: u32 = 32;

    /// Imagery with structure at several scales, as photographs have.
    fn sample(band: u32, row: u32, col: u32) -> u8 {
        let (x, y) = (col as f64, row as f64);
        let v = 110.0
            + 50.0 * (x / 5.0).sin() * (y / 7.0).cos()
            + 0.8 * x
            + 0.3 * y
            + 20.0 * ((x + y) / 2.5).sin()
            + band as f64 * 15.0;
        v.round().clamp(0.0, 255.0) as u8
    }

    fn pixels(bands: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for band in 0..bands {
            for row in 0..SIZE {
                out.extend((0..SIZE).map(|col| sample(band, row, col)));
            }
        }
        out
    }

    /// Writes a `bands`-band C3 image with the metadata `fields`; returns the
    /// file, its COMRAT, and its pixels read back (BSQ).
    fn write_c3(
        bands: u32,
        imode: &str,
        fields: &[(&str, serde_json::Value)],
    ) -> (Vec<u8>, String, Vec<u8>) {
        let config = MemoryImageConfig::new(SIZE, SIZE)
            .with_bands(bands)
            .with_block_size(BLOCK, BLOCK);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("C3"));
        meta.set("IMODE", serde_json::json!(imode));
        for (key, value) in fields {
            meta.set(key, value.clone());
        }
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        let all = pixels(bands);
        let plane = (SIZE * SIZE) as usize;
        for block_row in 0..SIZE / BLOCK {
            for block_col in 0..SIZE / BLOCK {
                let mut block = Vec::new();
                for band in 0..bands as usize {
                    for row in block_row * BLOCK..(block_row + 1) * BLOCK {
                        let start = band * plane + (row * SIZE + block_col * BLOCK) as usize;
                        block.extend_from_slice(&all[start..start + BLOCK as usize]);
                    }
                }
                provider
                    .set_block_bytes(block_row, block_col, &block)
                    .unwrap();
            }
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(provider)),
                "Image",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let file = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file.clone())).unwrap();
        let key = reader
            .get_asset_keys(None, None)
            .into_iter()
            .next()
            .unwrap();
        let image = reader.get_asset(&key).unwrap().as_image().unwrap().clone();
        let comrat = image
            .metadata()
            .entries(None)
            .get("COMRAT")
            .and_then(|v| v.as_str())
            .unwrap()
            .to_string();
        let mut decoded = vec![0u8; all.len()];
        for block_row in 0..SIZE / BLOCK {
            for block_col in 0..SIZE / BLOCK {
                let block = image.get_block(block_row, block_col, 0, None).unwrap();
                let bytes = block.as_bytes().unwrap();
                let mut src = bytes.as_chunks::<{ BLOCK as usize }>().0.iter();
                for band in 0..bands as usize {
                    for row in block_row * BLOCK..(block_row + 1) * BLOCK {
                        let start = band * plane + (row * SIZE + block_col * BLOCK) as usize;
                        decoded[start..start + BLOCK as usize].copy_from_slice(src.next().unwrap());
                    }
                }
            }
        }
        (file, comrat, decoded)
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
            .sum::<f64>()
            / a.len() as f64;
        10.0 * (255.0f64.powi(2) / mse.max(1e-12)).log10()
    }

    /// The first JPEG stream of the image data, as a marker layout.
    fn first_stream(file: &[u8]) -> MarkerLayout {
        let start = file.windows(2).position(|w| w == [0xFF, 0xD8]).unwrap();
        let end = start
            + file[start..]
                .windows(2)
                .position(|w| w == [0xFF, 0xD9])
                .unwrap()
            + 2;
        MarkerLayout::of(&file[start..end])
    }

    #[test]
    fn written_comrat_is_a_legal_code() {
        // (bands, IMODE, COMRAT given, COMRAT written, default-table level)
        let cases: [(u32, &str, Option<&str>, &str, u8); 11] = [
            (1, "B", None, "00.0", 0),
            (1, "B", Some("00.0"), "00.0", 0),
            (1, "B", Some("02.0"), "02.0", 0),
            (1, "B", Some("00.1"), "00.1", 1),
            (1, "B", Some("00.3"), "00.3", 3),
            (1, "B", Some("00.5"), "00.5", 5),
            // No default tables for these: custom tables, data type kept.
            (1, "B", Some("03.4"), "03.0", 0),
            (3, "P", Some("00.3"), "00.0", 0),
            (3, "B", Some("04.2"), "04.0", 0),
            // Not legal codes (the old quality reading, "unknown").
            (1, "B", Some("75.0"), "00.0", 0),
            (1, "B", Some("----"), "00.0", 0),
        ];
        for (bands, imode, given, want, level) in cases {
            let fields: Vec<_> = given
                .map(|c| ("COMRAT", serde_json::json!(c)))
                .into_iter()
                .collect();
            let (file, comrat, decoded) = write_c3(bands, imode, &fields);
            let what = format!("{bands} bands, COMRAT {given:?}");
            assert_eq!(comrat, want, "{what}");
            let layout = first_stream(&file);
            assert_eq!(
                layout.body(0xE6).unwrap()[16],
                level,
                "{what}: APP6 quality"
            );
            // Default tables are not placed in the stream (MIL-STD-188-198A
            // §5.2.2.4.1, §5.2.2.5.1.8); custom tables are.
            let has_tables = level == 0;
            assert_eq!(layout.body(0xDB).is_some(), has_tables, "{what}: DQT");
            assert_eq!(layout.body(0xC4).is_some(), has_tables, "{what}: DHT");
            let floor = if level == 1 { 25.0 } else { 30.0 };
            let p = psnr(&pixels(bands), &decoded);
            assert!(p >= floor, "{what}: PSNR {p:.1} dB");
        }
    }

    #[test]
    fn custom_table_code_keeps_the_quality_of_the_image() {
        // COMRAT 00.0 (general purpose, custom tables) is the commonest value;
        // read as a quality factor it gave quality 1. Copying such an image
        // keeps its quality: the encoder uses JPEG_QUALITY, by default 75.
        let (_, comrat, decoded) = write_c3(1, "B", &[("COMRAT", serde_json::json!("00.0"))]);
        assert_eq!(comrat, "00.0");
        let p = psnr(&pixels(1), &decoded);
        assert!(p >= 35.0, "PSNR {p:.1} dB");
    }

    #[test]
    fn jpeg_quality_sets_the_quality_of_custom_tables() {
        let size = |quality: serde_json::Value| {
            let (file, comrat, decoded) = write_c3(1, "B", &[("JPEG_QUALITY", quality)]);
            assert_eq!(comrat, "00.0");
            (file.len(), psnr(&pixels(1), &decoded))
        };
        let (low_len, low_psnr) = size(serde_json::json!(10));
        let (high_len, high_psnr) = size(serde_json::json!("95"));
        assert!(high_len > low_len, "{high_len} <= {low_len}");
        assert!(
            high_psnr > low_psnr + 5.0,
            "{high_psnr:.1} vs {low_psnr:.1} dB"
        );
        // Default tables take precedence over JPEG_QUALITY.
        let (q2, _, _) = write_c3(
            1,
            "B",
            &[
                ("COMRAT", serde_json::json!("00.2")),
                ("JPEG_QUALITY", serde_json::json!(95)),
            ],
        );
        let layout = first_stream(&q2);
        assert_eq!(layout.body(0xE6).unwrap()[16], 2, "APP6 quality");
        assert!(layout.body(0xDB).is_none(), "default tables in the stream");
    }
}

/// Masked uncompressed (IC=NM) blocks are stored like NC blocks: full
/// NPPBH x NPPBV with fill on the right and at the bottom (JBP-2021.2-063/064),
/// bit-packed for sub-byte NBPP (JBP-2021.2-067), big-endian.
#[cfg(test)]
mod masked_nc_edge_block_tests {
    use super::*;
    use crate::buffered::{
        BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
    };
    use crate::jbp::image::ImageDataMask;
    use crate::jbp::JBPDatasetReader;
    use crate::owned_buffer::OwnedBuffer;
    use crate::traits::DatasetReaderImpl;
    use crate::types::PixelType;
    use tempfile::tempdir;

    // 7 x 5 in 4 x 3 blocks: a 2 x 2 grid whose right column holds 3 valid
    // columns and whose bottom row holds 2 valid rows.
    const ROWS: u32 = 5;
    const COLS: u32 = 7;
    const BH: u32 = 4;
    const BV: u32 = 3;
    const GRID: (u32, u32) = (2, 2);
    const BANDS: u32 = 2;
    /// Block (0, 0) is left out, so every stored block is an edge block.
    const SKIP: (u32, u32) = (0, 0);

    /// (container type, NBPP) cases: bit-packed and byte-aligned.
    const CASES: [(PixelType, u32); 6] = [
        (PixelType::UInt8, 1),
        (PixelType::UInt8, 2),
        (PixelType::UInt8, 4),
        (PixelType::UInt8, 8),
        (PixelType::UInt16, 12),
        (PixelType::UInt16, 16),
    ];

    fn sample(nbpp: u32, band: u32, row: u32, col: u32) -> u32 {
        (band * 7 + row * 5 + col * 3 + 1) % (1u32 << nbpp.min(16))
    }

    fn rows_cols(block_row: u32, block_col: u32) -> (u32, u32) {
        (BV.min(ROWS - block_row * BV), BH.min(COLS - block_col * BH))
    }

    /// One block's pixels clipped to the image, BSQ, native-endian containers.
    fn block_pixels(ty: PixelType, nbpp: u32, block_row: u32, block_col: u32) -> Vec<u8> {
        let (rows, cols) = rows_cols(block_row, block_col);
        let mut out = Vec::new();
        for band in 0..BANDS {
            for r in 0..rows {
                for c in 0..cols {
                    let v = sample(nbpp, band, block_row * BV + r, block_col * BH + c);
                    match ty {
                        PixelType::UInt8 => out.push(v as u8),
                        _ => out.extend_from_slice(&(v as u16).to_ne_bytes()),
                    }
                }
            }
        }
        out
    }

    /// The expected stored bytes of one block, built independently of the
    /// encoder: NPPBH x NPPBV values per band (fill 0), in IMODE order, each
    /// band (B/S) or the whole block (P/R) one MSB-first bitstream zero-filled to
    /// a byte.
    fn expected_block(nbpp: u32, imode: char, block_row: u32, block_col: u32) -> Vec<u8> {
        let (rows, cols) = rows_cols(block_row, block_col);
        let v = |band: u32, r: u32, c: u32| {
            if r < rows && c < cols {
                sample(nbpp, band, block_row * BV + r, block_col * BH + c)
            } else {
                0
            }
        };
        let mut streams: Vec<Vec<u32>> = Vec::new();
        match imode {
            'B' | 'S' => {
                for band in 0..BANDS {
                    let mut s = Vec::new();
                    for r in 0..BV {
                        s.extend((0..BH).map(|c| v(band, r, c)));
                    }
                    streams.push(s);
                }
            }
            'P' => {
                let mut s = Vec::new();
                for r in 0..BV {
                    for c in 0..BH {
                        s.extend((0..BANDS).map(|band| v(band, r, c)));
                    }
                }
                streams.push(s);
            }
            'R' => {
                let mut s = Vec::new();
                for r in 0..BV {
                    for band in 0..BANDS {
                        s.extend((0..BH).map(|c| v(band, r, c)));
                    }
                }
                streams.push(s);
            }
            _ => unreachable!(),
        }
        let mut out = Vec::new();
        for s in streams {
            let mut bytes = vec![0u8; (s.len() * nbpp as usize).div_ceil(8)];
            for (i, value) in s.iter().enumerate() {
                for b in 0..nbpp as usize {
                    if (value >> (nbpp as usize - 1 - b)) & 1 == 1 {
                        let bit = i * nbpp as usize + b;
                        bytes[bit / 8] |= 0x80 >> (bit % 8);
                    }
                }
            }
            out.extend(bytes);
        }
        out
    }

    fn imodes(nbpp: u32) -> &'static [char] {
        // Bit-packed IMODE P/R is not supported (stored like B); test B and S.
        if nbpp.is_multiple_of(8) {
            &['B', 'P', 'R', 'S']
        } else {
            &['B', 'S']
        }
    }

    fn image(ty: PixelType, nbpp: u32, imode: char) -> BufferedImageAssetProvider {
        let config = MemoryImageConfig::new(COLS, ROWS)
            .with_bands(BANDS)
            .with_block_size(BH, BV)
            .with_pixel_type(ty)
            .with_bits_per_pixel(nbpp)
            .with_actual_bits_per_pixel(nbpp);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("NM"));
        meta.set("IMODE", serde_json::json!(imode.to_string()));
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        for block_row in 0..GRID.0 {
            for block_col in 0..GRID.1 {
                if (block_row, block_col) != SKIP {
                    provider
                        .set_block_bytes(
                            block_row,
                            block_col,
                            &block_pixels(ty, nbpp, block_row, block_col),
                        )
                        .unwrap();
                }
            }
        }
        provider
    }

    #[test]
    fn masked_nc_edge_blocks_written_full_size() {
        for (ty, nbpp) in CASES {
            for &imode in imodes(nbpp) {
                let provider = image(ty, nbpp, imode);
                let hints = EncodingHints {
                    imode: imode.to_string(),
                    ic: "NM".to_string(),
                    nppbh: BH,
                    nppbv: BV,
                    ..EncodingHints::default()
                };
                let props = ImageProperties {
                    nrows: ROWS,
                    ncols: COLS,
                    nbands: BANDS,
                    nbpp,
                    abpp: nbpp,
                    nppbh: BH,
                    nppbv: BV,
                    ..ImageProperties::default()
                };
                let encoded =
                    JBPDatasetWriter::encode_image_with_block_encoder(&provider, &hints, &props)
                        .unwrap();
                let imode_enum = InterleaveMode::from_char(imode).unwrap();
                let (mask, _) =
                    ImageDataMask::parse(&encoded, GRID.0 * GRID.1, BANDS, imode_enum).unwrap();
                let data = &encoded[mask.image_data_offset as usize..];
                let band_size = ((BH * BV * nbpp) as usize).div_ceil(8);
                let block_size = band_size * BANDS as usize;
                let mut stored = 0;
                for block_row in 0..GRID.0 {
                    for block_col in 0..GRID.1 {
                        let ctx = format!("NBPP {nbpp}, IMODE {imode}, ({block_row}, {block_col})");
                        let offset = |band| {
                            mask.get_block_offset(
                                block_row, block_col, GRID.1, GRID.0, band, imode_enum,
                            )
                        };
                        if (block_row, block_col) == SKIP {
                            assert_eq!(offset(0), None, "{ctx}");
                            continue;
                        }
                        let start = offset(0).unwrap() as usize;
                        if imode == 'S' {
                            assert_eq!(
                                offset(1),
                                Some((start + band_size) as u64),
                                "{ctx}: band 1 record"
                            );
                        }
                        assert_eq!(
                            &data[start..start + block_size],
                            &expected_block(nbpp, imode, block_row, block_col)[..],
                            "{ctx}"
                        );
                        stored += 1;
                    }
                }
                assert_eq!(
                    data.len(),
                    stored * block_size,
                    "NBPP {nbpp}, IMODE {imode}"
                );
            }
        }
    }

    #[test]
    fn masked_nc_edge_blocks_round_trip() {
        let dir = tempdir().unwrap();
        for (ty, nbpp) in CASES {
            for &imode in imodes(nbpp) {
                let path = dir.path().join(format!("nm_{nbpp}_{imode}.ntf"));
                let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
                let provider = Arc::new(image(ty, nbpp, imode));
                writer
                    .add_asset("image:0", AssetProvider::Image(provider), "Image", "", &[])
                    .unwrap();
                writer.close().unwrap();

                let buffer = OwnedBuffer::from_vec(std::fs::read(&path).unwrap());
                let reader = JBPDatasetReader::from_buffer(buffer).unwrap();
                let key = reader
                    .get_asset_keys(None, None)
                    .into_iter()
                    .next()
                    .unwrap();
                let image = reader.get_asset(&key).unwrap().as_image().unwrap().clone();
                assert_eq!(image.num_bits_per_pixel(), nbpp);
                for block_row in 0..GRID.0 {
                    for block_col in 0..GRID.1 {
                        let ctx = format!("NBPP {nbpp}, IMODE {imode}, ({block_row}, {block_col})");
                        let block = image.get_block(block_row, block_col, 0, None).unwrap();
                        let (rows, cols) = rows_cols(block_row, block_col);
                        assert_eq!(block.block_shape(), [BANDS, rows, cols], "{ctx}");
                        if (block_row, block_col) == SKIP {
                            continue;
                        }
                        assert_eq!(
                            block.as_bytes().unwrap(),
                            &block_pixels(ty, nbpp, block_row, block_col)[..],
                            "{ctx}"
                        );
                    }
                }
            }
        }
    }
}

/// IREP, IREPBANDn and ISUBCATn come from the metadata when they fit the
/// image (JBP §5.13.2.12, §5.13.2.22, Tables 5.13-3 and 5.13-7).
#[cfg(test)]
mod band_representation_tests {
    use super::*;
    use crate::buffered::{
        BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig,
    };
    use crate::jbp::JBPDatasetReader;
    use crate::owned_buffer::OwnedBuffer;
    use crate::traits::DatasetReaderImpl;

    /// An 8 x 8 single-block image with `bands` bands and metadata `IC`,
    /// `IMODE=B`, `IREP` (if given) and one `BAND_INFO` entry per element of
    /// `band_info` (IREPBAND, ISUBCAT).
    fn image(
        bands: u32,
        ic: &str,
        irep: Option<&str>,
        band_info: &[(&str, &str)],
    ) -> BufferedImageAssetProvider {
        sized_image(8, bands, ic, irep, band_info)
    }

    /// [`image`], `size` x `size` pixels.
    fn sized_image(
        size: u32,
        bands: u32,
        ic: &str,
        irep: Option<&str>,
        band_info: &[(&str, &str)],
    ) -> BufferedImageAssetProvider {
        let config = MemoryImageConfig::new(size, size)
            .with_bands(bands)
            .with_block_size(size, size);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!(ic));
        meta.set("IMODE", serde_json::json!("B"));
        if let Some(irep) = irep {
            meta.set("IREP", serde_json::json!(irep));
        }
        if !band_info.is_empty() {
            let list: Vec<_> = band_info
                .iter()
                .map(|(irepband, isubcat)| {
                    serde_json::json!({"IREPBAND": irepband, "ISUBCAT": isubcat})
                })
                .collect();
            meta.set("BAND_INFO", serde_json::Value::Array(list));
        }
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        provider
            .set_block_bytes(0, 0, &vec![7u8; (size * size * bands) as usize])
            .unwrap();
        provider
    }

    /// Writes `provider` as a NITF and reads its first image back.
    fn round_trip(provider: BufferedImageAssetProvider) -> Arc<dyn ImageAssetProvider> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(provider)),
                "Image",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let file = std::fs::read(&path).unwrap();
        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file)).unwrap();
        reader
            .get_asset("image:0")
            .unwrap()
            .as_image()
            .unwrap()
            .clone()
    }

    /// The written IREP and each band's (IREPBAND, ISUBCAT), trimmed.
    fn written(image: &dyn ImageAssetProvider) -> (String, Vec<(String, String)>) {
        let entries = image.metadata().entries(None);
        let text = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap().trim().to_string();
        let bands = entries["BAND_INFO"]
            .as_array()
            .unwrap()
            .iter()
            .map(|band| (text(band, "IREPBAND"), text(band, "ISUBCAT")))
            .collect();
        (entries["IREP"].as_str().unwrap().trim().to_string(), bands)
    }

    fn owned(bands: &[(&str, &str)]) -> Vec<(String, String)> {
        bands
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    // (bands, metadata IREP, metadata BAND_INFO, written IREP, written BAND_INFO)
    type Case<'a> = (
        u32,
        Option<&'a str>,
        &'a [(&'a str, &'a str)],
        &'a str,
        &'a [(&'a str, &'a str)],
    );

    fn check(cases: &[Case]) {
        for &(bands, irep, band_info, want_irep, want_bands) in cases {
            let what = format!("{bands} bands, IREP {irep:?}, BAND_INFO {band_info:?}");
            let image = round_trip(image(bands, "NC", irep, band_info));
            let (got_irep, got_bands) = written(image.as_ref());
            assert_eq!(got_irep, want_irep, "{what}: IREP");
            assert_eq!(got_bands, owned(want_bands), "{what}: BAND_INFO");
        }
    }

    #[test]
    fn metadata_irep_is_kept_when_it_fits_the_bands() {
        check(&[
            // A non-displayable segment stays non-displayable.
            (1, Some("NODISPLY"), &[("", "M")], "NODISPLY", &[("", "M")]),
            (
                2,
                Some("NODISPLY"),
                &[("", "I"), ("", "Q")],
                "NODISPLY",
                &[("", "I"), ("", "Q")],
            ),
            // Three MULTI bands do not become RGB.
            (
                3,
                Some("MULTI"),
                &[("", ""), ("M", ""), ("M", "")],
                "MULTI",
                &[("", ""), ("M", ""), ("M", "")],
            ),
            (
                3,
                Some("MULTI"),
                &[],
                "MULTI",
                &[("", ""), ("", ""), ("", "")],
            ),
            (
                4,
                Some("MULTI"),
                &[("R", ""), ("G", ""), ("B", ""), ("", "")],
                "MULTI",
                &[("R", ""), ("G", ""), ("B", ""), ("", "")],
            ),
            (1, Some("MONO"), &[("M", "")], "MONO", &[("M", "")]),
            (1, Some("MONO"), &[("", "")], "MONO", &[("", "")]),
            // RGB bands may come in any order.
            (
                3,
                Some("RGB"),
                &[("B", ""), ("G", ""), ("R", "")],
                "RGB",
                &[("B", ""), ("G", ""), ("R", "")],
            ),
            (
                2,
                Some("POLAR"),
                &[("M", ""), ("", "")],
                "POLAR",
                &[("M", ""), ("", "")],
            ),
            // No IREP: the band count decides.
            (1, None, &[], "MONO", &[("M", "")]),
            (2, None, &[], "MULTI", &[("", ""), ("", "")]),
            (3, None, &[], "RGB", &[("R", ""), ("G", ""), ("B", "")]),
        ]);
    }

    #[test]
    fn metadata_that_does_not_fit_falls_back_to_the_band_count() {
        check(&[
            // The IREP's band count is not the image's.
            (
                3,
                Some("MONO"),
                &[],
                "RGB",
                &[("R", ""), ("G", ""), ("B", "")],
            ),
            (1, Some("RGB"), &[], "MONO", &[("M", "")]),
            // Not an IREP.
            (1, Some("GREY"), &[], "MONO", &[("M", "")]),
            // RGB/LUT and LU need LUTs, and these bands have none.
            (1, Some("RGB/LUT"), &[("LU", "")], "MONO", &[("M", "")]),
            (
                2,
                Some("MULTI"),
                &[("", ""), ("LU", "")],
                "MULTI",
                &[("", ""), ("", "")],
            ),
            // IREPBANDs not legal for the IREP are derived from it; ISUBCATs stay.
            (
                3,
                Some("RGB"),
                &[("R", "A"), ("R", "B"), ("B", "C")],
                "RGB",
                &[("R", "A"), ("G", "B"), ("B", "C")],
            ),
            (
                2,
                Some("NODISPLY"),
                &[("M", ""), ("M", "")],
                "NODISPLY",
                &[("", ""), ("", "")],
            ),
            // MULTI marks R, G and B at most once each.
            (
                3,
                Some("MULTI"),
                &[("R", ""), ("R", ""), ("G", "")],
                "MULTI",
                &[("", ""), ("", ""), ("", "")],
            ),
            // A band list of the wrong length is ignored.
            (
                3,
                Some("MULTI"),
                &[("M", "X"), ("M", "Y")],
                "MULTI",
                &[("", ""), ("", ""), ("", "")],
            ),
        ]);
    }

    #[test]
    fn ycbcr601_describes_only_stored_ycbcr_bands() {
        // Pixels of unknown coding (a buffered image) are taken to be RGB, as
        // the reader returns a YCbCr601 JPEG DCT image.
        check(&[(
            3,
            Some("YCbCr601"),
            &[("Y", ""), ("Cb", ""), ("Cr", "")],
            "RGB",
            &[("R", ""), ("G", ""), ("B", "")],
        )]);

        // An uncompressed image's pixels are its stored bands: YCbCr601 is
        // kept under JPEG 2000, and is MULTI where no IREP can name them.
        let stored = round_trip(image(3, "NC", None, &[]));
        assert_eq!(
            JBPDatasetWriter::ycbcr_irep("C8", stored.as_ref()),
            "YCbCr601"
        );
        assert_eq!(
            JBPDatasetWriter::ycbcr_irep("MD", stored.as_ref()),
            "YCbCr601"
        );
        assert_eq!(JBPDatasetWriter::ycbcr_irep("NC", stored.as_ref()), "MULTI");
        let buffered = image(3, "NC", None, &[]);
        assert_eq!(JBPDatasetWriter::ycbcr_irep("C8", &buffered), "RGB");
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn ycbcr601_pixels_decoded_from_jpeg_are_rgb() {
        // The reader converts a YCbCr601 JPEG DCT image to RGB, so its pixels
        // are RGB whatever IC they are written with next.
        let mut provider = image(3, "C3", None, &[]);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("C3"));
        meta.set("IMODE", serde_json::json!("P"));
        provider = provider.with_metadata(Arc::new(meta));
        let decoded = round_trip(provider);
        assert_eq!(written(decoded.as_ref()).0, "YCbCr601");
        let copy = BufferedImageAssetProvider::from_provider("image:0", decoded.clone()).unwrap();
        for ic in ["C8", "NC"] {
            assert_eq!(
                JBPDatasetWriter::ycbcr_irep(ic, decoded.as_ref()),
                "RGB",
                "{ic}"
            );
            assert_eq!(JBPDatasetWriter::ycbcr_irep(ic, &copy), "RGB", "{ic}: copy");
        }
    }

    #[test]
    fn replaced_metadata_irep_is_reported() {
        let warnings = |provider: BufferedImageAssetProvider| {
            let asset = QueuedAsset {
                key: "image:0".to_string(),
                title: String::new(),
                description: String::new(),
                roles: vec![],
                segment_type: SegmentType::Image,
                provider: AssetProvider::Image(Arc::new(provider)),
            };
            let props = JBPDatasetWriter::extract_image_properties(&asset);
            JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props)
        };
        assert!(warnings(image(2, "NC", Some("NODISPLY"), &[])).is_empty());
        let band_count = warnings(image(3, "NC", Some("MONO"), &[]));
        assert_eq!(band_count.len(), 1);
        assert!(
            band_count[0].contains("inconsistent with 3 bands"),
            "{band_count:?}"
        );
        let lut = warnings(image(1, "NC", Some("RGB/LUT"), &[]));
        assert_eq!(lut.len(), 1);
        assert!(lut[0].contains("writing IREP 'MONO'"), "{lut:?}");
        let ycbcr = warnings(image(3, "NC", Some("YCbCr601"), &[]));
        assert!(ycbcr[0].contains("writing IREP 'RGB'"), "{ycbcr:?}");
    }

    /// `inner`'s pixels, with `config` as their coding.
    struct Coded {
        inner: BufferedImageAssetProvider,
        config: crate::codec::CodecConfig,
    }

    impl Coded {
        fn j2k(inner: BufferedImageAssetProvider) -> Self {
            let params = crate::codec::J2kParams {
                main_header: None,
                resolution_level: 0,
                pixel_type: None,
            };
            let config = crate::codec::CodecConfig::new(crate::codec::Params::J2k(params));
            Self { inner, config }
        }

        fn jpeg(inner: BufferedImageAssetProvider) -> Self {
            let params = crate::codec::JpegParams {
                bits_per_pixel: 8,
                num_bands: 3,
                block_width: 8,
                block_height: 8,
                imode: InterleaveMode::P,
                color_space: crate::codec::JpegColor::YCbCr601,
                default_tables: None,
            };
            let config = crate::codec::CodecConfig::new(crate::codec::Params::Jpeg(params));
            Self { inner, config }
        }
    }

    impl AssetMetadata for Coded {
        fn key(&self) -> &str {
            self.inner.key()
        }
        fn title(&self) -> &str {
            self.inner.title()
        }
        fn description(&self) -> &str {
            self.inner.description()
        }
        fn media_type(&self) -> &str {
            self.inner.media_type()
        }
        fn roles(&self) -> &[crate::Role] {
            self.inner.roles()
        }
        fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
            self.inner.raw_asset()
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            self.inner.metadata()
        }
    }

    impl ImageAssetProvider for Coded {
        fn has_block(&self, row: u32, col: u32, level: u32) -> crate::Result<bool> {
            self.inner.has_block(row, col, level)
        }
        fn get_block(
            &self,
            row: u32,
            col: u32,
            level: u32,
            bands: Option<&[u32]>,
        ) -> crate::Result<crate::tensor::DlTensor> {
            self.inner.get_block(row, col, level, bands)
        }
        fn num_resolution_levels(&self) -> u32 {
            self.inner.num_resolution_levels()
        }
        fn num_bands(&self) -> u32 {
            self.inner.num_bands()
        }
        fn num_rows(&self) -> u32 {
            self.inner.num_rows()
        }
        fn num_columns(&self) -> u32 {
            self.inner.num_columns()
        }
        fn num_pixels_per_block_horizontal(&self) -> u32 {
            self.inner.num_pixels_per_block_horizontal()
        }
        fn num_pixels_per_block_vertical(&self) -> u32 {
            self.inner.num_pixels_per_block_vertical()
        }
        fn num_bits_per_pixel(&self) -> u32 {
            self.inner.num_bits_per_pixel()
        }
        fn actual_bits_per_pixel(&self) -> u32 {
            self.inner.actual_bits_per_pixel()
        }
        fn pixel_value_type(&self) -> crate::types::PixelType {
            self.inner.pixel_value_type()
        }
        fn pad_pixel_value(&self) -> f64 {
            self.inner.pad_pixel_value()
        }
        fn codec_config(&self) -> Option<crate::codec::CodecConfig> {
            Some(self.config.clone())
        }
    }

    #[test]
    fn buffered_copy_is_coded_like_its_source() {
        let stored: Arc<dyn ImageAssetProvider> = Arc::new(Coded::j2k(image(3, "NC", None, &[])));
        let copy = BufferedImageAssetProvider::from_provider("image:0", stored).unwrap();
        assert_eq!(copy.pixel_coding(), Some(crate::codec::CodecKind::J2k));
        assert!(
            copy.codec_config().is_none(),
            "its own chunks are not decodable"
        );
        assert_eq!(JBPDatasetWriter::ycbcr_irep("C8", &copy), "YCbCr601");
        assert_eq!(JBPDatasetWriter::ycbcr_irep("NC", &copy), "MULTI");
        let copy_of_copy = BufferedImageAssetProvider::from_provider("image:0", Arc::new(copy));
        assert_eq!(
            JBPDatasetWriter::ycbcr_irep("C8", &copy_of_copy.unwrap()),
            "YCbCr601"
        );

        // Pixels a JPEG decoder produced are RGB, in a copy too.
        let decoded: Arc<dyn ImageAssetProvider> = Arc::new(Coded::jpeg(image(3, "NC", None, &[])));
        let copy = BufferedImageAssetProvider::from_provider("image:0", decoded).unwrap();
        assert_eq!(JBPDatasetWriter::ycbcr_irep("C8", &copy), "RGB");
    }

    #[cfg(feature = "jpeg2000")]
    #[test]
    fn stored_ycbcr_bands_keep_ycbcr601_and_their_order_under_jpeg_2000() {
        let source = || {
            // Large enough for the JPEG 2000 encoder's resolution levels.
            let provider = sized_image(
                64,
                3,
                "C8",
                Some("YCbCr601"),
                &[("Cr", "A"), ("Cb", "B"), ("Y", "C")],
            );
            Coded::j2k(provider)
        };
        let want = owned(&[("Cr", "A"), ("Cb", "B"), ("Y", "C")]);
        let props = JBPDatasetWriter::extract_image_properties(&QueuedAsset {
            key: "image:0".to_string(),
            title: String::new(),
            description: String::new(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(source())),
        });
        assert_eq!(props.irep, "YCbCr601");

        let write = |provider: Arc<dyn ImageAssetProvider>| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("image.ntf");
            let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
            writer
                .add_asset("image:0", AssetProvider::Image(provider), "Image", "", &[])
                .unwrap();
            writer.close().unwrap();
            let file = std::fs::read(&path).unwrap();
            let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file)).unwrap();
            let image = reader
                .get_asset("image:0")
                .unwrap()
                .as_image()
                .unwrap()
                .clone();
            written(image.as_ref())
        };
        assert_eq!(
            write(Arc::new(source())),
            ("YCbCr601".to_string(), want.clone())
        );
        // A buffered copy of the same source writes the same.
        let copy = BufferedImageAssetProvider::from_provider("image:0", Arc::new(source()));
        assert_eq!(
            write(Arc::new(copy.unwrap())),
            ("YCbCr601".to_string(), want)
        );
    }

    /// IREPBAND and ISUBCAT from [`JBPDatasetWriter::band_representations`]
    /// for metadata `fields`, written IREP `irep` and `nbands` bands, where
    /// `BAND_INFO`/`BAND_INFO_EXTENDED` entries are (IREPBAND, ISUBCAT).
    fn representations(
        fields: &[(&str, serde_json::Value)],
        irep: &str,
        nbands: u32,
    ) -> Vec<(String, String)> {
        let dict = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<HashMap<_, _>>();
        JBPDatasetWriter::band_representations(&dict, irep, nbands, &vec![0; nbands as usize]).0
    }

    fn band_list(bands: &[(&str, &str)]) -> serde_json::Value {
        bands
            .iter()
            .map(
                |(irepband, isubcat)| serde_json::json!({"IREPBAND": irepband, "ISUBCAT": isubcat}),
            )
            .collect()
    }

    #[test]
    fn jpeg_dct_keeps_rgb_band_order_and_derives_ycbcr601() {
        use serde_json::json;
        let bgr = band_list(&[("B", ""), ("G", ""), ("R", "")]);
        // Bands coded directly in RGB keep their order.
        for imode in ["B", "P"] {
            let fields = [
                ("IC", json!("C3")),
                ("IMODE", json!(imode)),
                ("IREP", json!("RGB")),
                ("BAND_INFO", bgr.clone()),
            ];
            assert_eq!(
                representations(&fields, "RGB", 3),
                owned(&[("B", ""), ("G", ""), ("R", "")]),
                "IMODE={imode}"
            );
        }
        // IMODE=B codes any three bands in RGB, so R, G, B labels from a
        // MULTI image still name its bands.
        let fields = [
            ("IC", json!("C3")),
            ("IMODE", json!("B")),
            ("IREP", json!("MULTI")),
            ("BAND_INFO", bgr.clone()),
        ];
        assert_eq!(
            representations(&fields, "RGB", 3),
            owned(&[("B", ""), ("G", ""), ("R", "")])
        );
        let fields = [
            ("IC", json!("C3")),
            ("IMODE", json!("B")),
            ("IREP", json!("MULTI")),
            ("BAND_INFO", band_list(&[("M", ""), ("", ""), ("", "")])),
        ];
        assert_eq!(
            representations(&fields, "RGB", 3),
            owned(&[("R", ""), ("G", ""), ("B", "")])
        );
        // Bands coded in YCbCr601 are always Y, Cb, Cr.
        let fields = [
            ("IC", json!("C3")),
            ("IMODE", json!("P")),
            ("IREP", json!("YCbCr601")),
            ("BAND_INFO", band_list(&[("Cr", ""), ("Cb", ""), ("Y", "")])),
        ];
        assert_eq!(
            representations(&fields, "YCbCr601", 3),
            owned(&[("Y", ""), ("Cb", ""), ("Cr", "")])
        );
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn jpeg_dct_rgb_round_trip_keeps_band_order() {
        // Each band has its own value, so the pixels must stay in the band
        // their label names.
        const LEVELS: [u8; 3] = [40, 130, 220];
        for (imode, meta_irep) in [("B", "RGB"), ("P", "RGB"), ("B", "MULTI")] {
            let what = format!("IMODE={imode}, IREP {meta_irep}");
            let provider = image(3, "C3", Some(meta_irep), &[("B", ""), ("G", ""), ("R", "")]);
            let pixels: Vec<u8> = LEVELS.iter().flat_map(|&v| [v; 64]).collect();
            provider.set_block_bytes(0, 0, &pixels).unwrap();
            let meta = BufferedMetadataProvider::from_provider(provider.metadata().as_ref());
            meta.set("IMODE", serde_json::json!(imode));
            let image = round_trip(provider.with_metadata(Arc::new(meta)));
            let (irep, bands) = written(image.as_ref());
            assert_eq!(irep, "RGB", "{what}");
            assert_eq!(bands, owned(&[("B", ""), ("G", ""), ("R", "")]), "{what}");
            let block = image.get_block(0, 0, 0, None).unwrap();
            for (band, got) in block.as_bytes().unwrap().chunks(64).enumerate() {
                let worst = got.iter().map(|v| v.abs_diff(LEVELS[band])).max().unwrap();
                assert!(worst <= 2, "{what}: band {band} is off by {worst}");
            }
        }
    }

    #[test]
    fn more_than_nine_bands_come_from_band_info_extended() {
        // A file with more than nine bands lists them in BAND_INFO_EXTENDED
        // (NBANDS=0, XBANDS).
        let bands: Vec<(String, String)> = (0..10)
            .map(|b| {
                (
                    if b == 3 { "N" } else { "" }.to_string(),
                    format!("{}", 400 + b),
                )
            })
            .collect();
        let list: Vec<(&str, &str)> = bands
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let fields = [
            ("IC", serde_json::json!("NC")),
            ("IREP", serde_json::json!("MULTI")),
            ("BAND_INFO_EXTENDED", band_list(&list)),
        ];
        assert_eq!(representations(&fields, "MULTI", 10), bands);
    }

    /// `count` LUTs of `entries` entries, holding non-UTF-8 bytes (0x80 to
    /// 0xFF): entry k of LUT m is (37k + 101m + 128) mod 256.
    fn luts(count: usize, entries: usize) -> BandLuts {
        (0..count)
            .map(|m| {
                (0..entries)
                    .map(|k| ((37 * k + 101 * m + 128) % 256) as u8)
                    .collect()
            })
            .collect()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A `BAND_INFO` entry with `luts`, in the reader's representation.
    fn lut_band(irepband: &str, luts: &[Vec<u8>]) -> serde_json::Value {
        let mut band = serde_json::json!({
            "IREPBAND": irepband, "ISUBCAT": "", "IFC": "N", "IMFLT": "",
            "NLUTS": luts.len().to_string(),
        });
        if let Some(first) = luts.first() {
            band["NELUT"] = serde_json::json!(format!("{:05}", first.len()));
            band["LUT_DATA"] = luts.iter().map(|lut| hex(lut)).collect();
        }
        band
    }

    /// An 8 x 8 uncompressed image with metadata `IREP` and `BAND_INFO`, one
    /// entry per band, whose pixels are 0 to 63 in each band.
    fn lut_image(irep: &str, band_info: Vec<serde_json::Value>) -> BufferedImageAssetProvider {
        lut_image_typed(irep, band_info, crate::types::PixelType::UInt8)
    }

    fn lut_image_typed(
        irep: &str,
        band_info: Vec<serde_json::Value>,
        pixel_type: crate::types::PixelType,
    ) -> BufferedImageAssetProvider {
        let bands = band_info.len() as u32;
        let config = MemoryImageConfig::new(8, 8)
            .with_bands(bands)
            .with_block_size(8, 8)
            .with_pixel_type(pixel_type);
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("NC"));
        meta.set("IMODE", serde_json::json!("B"));
        meta.set("IREP", serde_json::json!(irep));
        meta.set("BAND_INFO", serde_json::Value::Array(band_info));
        let provider =
            BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(meta));
        let sample = pixel_type.bytes_per_pixel();
        // Native-endian samples whose value is the pixel's index, 0 to 63.
        let pixels: Vec<u8> = (0..bands * 64)
            .flat_map(|i| match sample {
                1 => vec![(i % 64) as u8],
                _ => ((i % 64) as u16).to_ne_bytes().to_vec(),
            })
            .collect();
        provider.set_block_bytes(0, 0, &pixels).unwrap();
        provider
    }

    /// The written IREP and each band's (IREPBAND, LUTs), checking that NLUTS
    /// and NELUT agree with the LUT_DATA read back.
    fn written_luts(image: &dyn ImageAssetProvider) -> (String, Vec<(String, BandLuts)>) {
        let entries = image.metadata().entries(None);
        let bands = entries["BAND_INFO"]
            .as_array()
            .unwrap()
            .iter()
            .map(|band| {
                let luts: BandLuts = band
                    .get("LUT_DATA")
                    .map(|data| {
                        let data = data.as_array().expect("LUT_DATA is a list");
                        data.iter()
                            .map(|lut| crate::parser::codec::decode_hex(lut.as_str().unwrap()))
                            .collect::<Option<_>>()
                            .expect("LUT_DATA entries are hex")
                    })
                    .unwrap_or_default();
                let nluts = band["NLUTS"].as_str().unwrap();
                assert_eq!(nluts, luts.len().to_string(), "NLUTS");
                if let Some(first) = luts.first() {
                    let nelut = band["NELUT"].as_str().unwrap();
                    assert_eq!(nelut, format!("{:05}", first.len()), "NELUT");
                }
                (band["IREPBAND"].as_str().unwrap().trim().to_string(), luts)
            })
            .collect();
        (entries["IREP"].as_str().unwrap().trim().to_string(), bands)
    }

    /// The warnings [`JBPDatasetWriter::detect_and_resolve_conflicts`] gives
    /// for `provider`.
    fn conflict_warnings(provider: BufferedImageAssetProvider) -> Vec<String> {
        let asset = QueuedAsset {
            key: "image:0".to_string(),
            title: String::new(),
            description: String::new(),
            roles: vec![],
            segment_type: SegmentType::Image,
            provider: AssetProvider::Image(Arc::new(provider)),
        };
        let props = JBPDatasetWriter::extract_image_properties(&asset);
        JBPDatasetWriter::detect_and_resolve_conflicts(&asset, &props)
    }

    #[test]
    fn reader_exposes_binary_lut_data_as_hex() {
        // One band entry: IREPBAND LU, ISUBCAT, IFC, IMFLT, NLUTS 3, NELUT 2,
        // then three 2-byte LUTs that are not UTF-8.
        let registry = crate::parser::StructureRegistry::new();
        let subheader = registry.get("nitf_02.10_image_subheader").unwrap();
        let band_info = subheader.types.get("band_info_type").unwrap();
        let mut bytes = b"LU      N   300002".to_vec();
        bytes.extend_from_slice(&[0x00, 0xff, 0x80, 0x7f, 0xc3, 0x28]);
        let fields = crate::parser::codec::decode_fields(band_info, &bytes, Some(&registry));
        assert_eq!(fields["NLUTS"], "3");
        assert_eq!(fields["NELUT"], "00002");
        assert_eq!(
            fields["LUT_DATA"],
            serde_json::json!(["00ff", "807f", "c328"])
        );
    }

    #[test]
    fn rgb_lut_image_keeps_its_palette() {
        let palette = luts(3, 256);
        let source = || lut_image("RGB/LUT", vec![lut_band("LU", &palette)]);
        assert!(conflict_warnings(source()).is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(source())),
                "",
                "",
                &[],
            )
            .unwrap();
        writer.close().unwrap();
        let file = std::fs::read(&path).unwrap();

        // The band's bytes: IREPBAND, ISUBCAT, IFC, IMFLT, NLUTS, NELUT, then
        // LUTD11, LUTD12, LUTD13 (MIL-STD-2500C Table A-3), then ISYNC, IMODE.
        let mut band = b"LU      N   300256".to_vec();
        palette.iter().for_each(|lut| band.extend_from_slice(lut));
        band.extend_from_slice(b"0B");
        assert!(
            file.windows(band.len()).any(|w| w == band.as_slice()),
            "band info bytes not found"
        );

        let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file)).unwrap();
        let image = reader
            .get_asset("image:0")
            .unwrap()
            .as_image()
            .unwrap()
            .clone();
        let want = (
            "RGB/LUT".to_string(),
            vec![("LU".to_string(), palette.clone())],
        );
        assert_eq!(written_luts(image.as_ref()), want);
        // The pixels are the indices, written as given.
        let block = image.get_block(0, 0, 0, None).unwrap();
        let indices: Vec<u8> = (0..64).collect();
        assert_eq!(block.as_bytes().unwrap(), indices.as_slice());

        // A buffered copy of the read image keeps all of it too.
        let copy = BufferedImageAssetProvider::from_provider("image:0", image).unwrap();
        let copied = round_trip(copy);
        assert_eq!(written_luts(copied.as_ref()), want);
        let block = copied.get_block(0, 0, 0, None).unwrap();
        assert_eq!(block.as_bytes().unwrap(), indices.as_slice());
    }

    #[test]
    fn band_luts_are_kept_where_the_irep_allows_them() {
        // (IREP, metadata bands (IREPBAND, LUTs), written IREP, written
        // IREPBANDs, whether an LU label is replaced with a warning). Each
        // band's LUTs are written as given.
        type Case = (
            &'static str,
            Vec<(&'static str, BandLuts)>,
            &'static str,
            Vec<&'static str>,
            bool,
        );
        let cases: Vec<Case> = vec![
            // A grey LUT, and a pair for the high and low bytes (JBP §5.13.2.28).
            ("MONO", vec![("M", luts(1, 216))], "MONO", vec!["M"], false),
            ("MONO", vec![("", luts(1, 1))], "MONO", vec![""], false),
            // LU is a colour-coded band with 3 LUTs; MONO allows at most 2, so
            // its LU becomes M and the LUTs stay.
            ("MONO", vec![("LU", luts(2, 64))], "MONO", vec!["M"], true),
            // MULTI allows 1 to 3 LUTs on any band, and LU on a band with 3.
            (
                "MULTI",
                vec![("", luts(3, 2)), ("LU", luts(3, 2))],
                "MULTI",
                vec!["", "LU"],
                false,
            ),
            (
                "MULTI",
                vec![("M", vec![]), ("LU", luts(1, 64)), ("R", luts(2, 8))],
                "MULTI",
                vec!["M", "", "R"],
                true,
            ),
            // RGB/LUT with 2 LUTs is not colour-mapped: it falls back to MONO,
            // which keeps the 2 LUTs (the IREP warning covers the change).
            (
                "RGB/LUT",
                vec![("LU", luts(2, 16))],
                "MONO",
                vec!["M"],
                false,
            ),
            // RGB/LUT with its 3 LUTs and no IREPBAND derives LU.
            (
                "RGB/LUT",
                vec![("", luts(3, 16))],
                "RGB/LUT",
                vec!["LU"],
                false,
            ),
        ];
        for (irep, bands, want_irep, want_labels, relabelled) in cases {
            let band_info: Vec<_> = bands.iter().map(|(b, l)| lut_band(b, l)).collect();
            let what = format!("IREP {irep}, bands {bands:?}");
            let source = || lut_image(irep, band_info.clone());
            let warnings = conflict_warnings(source());
            assert!(
                !warnings.iter().any(|w| w.contains("LUTs are not written")),
                "{what}: {warnings:?}"
            );
            let lu_warning = warnings
                .iter()
                .any(|w| w.contains("IREPBAND 'LU' needs 3 LUTs"));
            assert_eq!(lu_warning, relabelled, "{what}: {warnings:?}");
            let image = round_trip(source());
            let want: Vec<(String, BandLuts)> = want_labels
                .iter()
                .zip(&bands)
                .map(|(label, (_, l))| (label.to_string(), l.clone()))
                .collect();
            assert_eq!(
                written_luts(image.as_ref()),
                (want_irep.to_string(), want),
                "{what}"
            );
        }
    }

    #[test]
    fn luts_that_cannot_be_written_fall_back_with_a_warning() {
        let band = |nluts: &str, nelut: &str, data: serde_json::Value| {
            serde_json::json!({"IREPBAND": "LU", "ISUBCAT": "",
                "NLUTS": nluts, "NELUT": nelut, "LUT_DATA": data})
        };
        let lut_hex = |lut: &[u8]| serde_json::json!(hex(lut));
        let [a, b, c] = [0, 1, 2].map(|m| luts(3, 4)[m].clone());
        let short = vec![0u8, 1];
        type Case = (
            &'static str,
            Vec<serde_json::Value>,
            &'static str,
            Vec<&'static str>,
            &'static str,
        );
        let cases: Vec<Case> = vec![
            // Malformed: too few LUTs, lengths that differ, a NELUT that does
            // not match, NLUTS 4 (reserved), data that is not hex.
            (
                "RGB/LUT",
                vec![band("3", "00004", serde_json::json!([hex(&a), hex(&b)]))],
                "MONO",
                vec!["M"],
                "2 LUTs and NLUTS is 3",
            ),
            (
                "RGB/LUT",
                vec![band(
                    "3",
                    "00004",
                    serde_json::json!([hex(&a), hex(&b), hex(&short)]),
                )],
                "MONO",
                vec!["M"],
                "differ in length",
            ),
            (
                "RGB/LUT",
                vec![band(
                    "3",
                    "00005",
                    serde_json::json!([hex(&a), hex(&b), hex(&c)]),
                )],
                "MONO",
                vec!["M"],
                "NELUT 5 does not match",
            ),
            (
                "RGB/LUT",
                vec![band(
                    "4",
                    "00004",
                    serde_json::json!([hex(&a), hex(&b), hex(&c), hex(&a)]),
                )],
                "MONO",
                vec!["M"],
                "NLUTS 4 is not 0 to 3",
            ),
            (
                "RGB/LUT",
                vec![band(
                    "3",
                    "00002",
                    serde_json::json!(["zz", "0000", "0000"]),
                )],
                "MONO",
                vec!["M"],
                "is not a hex string",
            ),
            (
                "RGB/LUT",
                vec![band("3", "00000", serde_json::json!(["", "", ""]))],
                "MONO",
                vec!["M"],
                "LUTs of 0 entries",
            ),
            // Well formed, but the IREP does not allow that many LUTs: MONO
            // takes 1 or 2 (so LU has no LUTs and is re-derived), RGB none.
            (
                "MONO",
                vec![band(
                    "3",
                    "00004",
                    serde_json::json!([lut_hex(&a), lut_hex(&b), lut_hex(&c)]),
                )],
                "MONO",
                vec!["M"],
                "IREP 'MONO' does not allow 3 LUTs",
            ),
            (
                "RGB",
                vec![
                    serde_json::json!({"IREPBAND": "R", "NLUTS": "1", "NELUT": "00004", "LUT_DATA": [hex(&a)]}),
                    serde_json::json!({"IREPBAND": "G"}),
                    serde_json::json!({"IREPBAND": "B"}),
                ],
                "RGB",
                vec!["R", "G", "B"],
                "IREP 'RGB' does not allow 1 LUTs",
            ),
        ];
        for (irep, band_info, want_irep, want_bands, warning) in cases {
            let what = format!("IREP {irep}, BAND_INFO {band_info:?}");
            let source = || lut_image(irep, band_info.clone());
            let warnings = conflict_warnings(source());
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains("Band 1 LUTs are not written") && w.contains(warning)),
                "{what}: {warnings:?}"
            );
            let image = round_trip(source());
            let want: Vec<(String, BandLuts)> =
                want_bands.iter().map(|b| (b.to_string(), vec![])).collect();
            assert_eq!(
                written_luts(image.as_ref()),
                (want_irep.to_string(), want),
                "{what}"
            );
        }
    }

    #[test]
    fn luts_past_the_lish_maximum_are_an_error() {
        // Six bands of three 65536-entry LUTs are 1179648 bytes, more than the
        // six-digit LISH can record; the writer refuses rather than corrupt the
        // file header.
        let band_info = (0..6).map(|_| lut_band("", &luts(3, 65536))).collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.ntf");
        let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(lut_image("MULTI", band_info))),
                "",
                "",
                &[],
            )
            .unwrap();
        let err = writer.close().unwrap_err().to_string();
        assert!(err.contains("exceeds the LISH maximum"), "{err}");
    }

    #[test]
    fn luts_need_unsigned_integer_pixels() {
        // JBP §5.13.2.28 allows LUTs for PVTYPE INT and B only.
        let source = || {
            lut_image_typed(
                "RGB/LUT",
                vec![lut_band("LU", &luts(3, 64))],
                crate::types::PixelType::Int16,
            )
        };
        let warnings = conflict_warnings(source());
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("LUTs need PVTYPE INT or B")),
            "{warnings:?}"
        );
        let image = round_trip(source());
        assert_eq!(
            written_luts(image.as_ref()),
            ("MONO".to_string(), vec![("M".to_string(), vec![])])
        );
    }
}
