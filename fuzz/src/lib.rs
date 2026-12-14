//! Shared bodies for the fuzz targets in `fuzz_targets/`.
//!
//! The targets must never panic, abort, or exhaust memory on any input: every
//! malformed file is an `Err`. Decodes whose output the header (or codec token)
//! declares is larger than [`MAX_DECODE_BYTES`] are skipped: the library
//! allocates what a header declares, so a well-formed header for a huge image
//! would otherwise be reported as an out-of-memory crash.

use osml_imagery_io::codec::{decode_tile, ChunkLocation, CodecConfig, CodecKind};
use osml_imagery_io::{ByteSource, Format, ImageAssetProvider, OpenOptions};

/// Largest decoded block the targets request, in bytes.
pub const MAX_DECODE_BYTES: u64 = 64 << 20;

/// At most this many assets per input are exercised.
const MAX_ASSETS: usize = 8;

/// At most this many chunks per image are decoded through `decode_tile`.
const MAX_CHUNKS: usize = 4;

/// Opens `data` as `format` and exercises what a reader exposes: dataset and
/// asset metadata, each image's blocks (first and last, full resolution and the
/// smallest level), and each chunk of its tile index through `decode_tile`.
pub fn exercise_open(format: Format, data: &[u8]) {
    let Ok(reader) = OpenOptions::new()
        .format(format)
        .source(ByteSource::bytes(data.to_vec()))
        .open()
    else {
        return;
    };
    let _ = reader.metadata().entries(None);
    for key in reader
        .get_asset_keys(None, None)
        .into_iter()
        .take(MAX_ASSETS)
    {
        let Ok(asset) = reader.get_asset(&key) else {
            continue;
        };
        let _ = asset.metadata().entries(None);
        if let Some(image) = asset.as_image() {
            exercise_image(image.as_ref(), data);
        }
    }
}

/// Bytes a full-resolution block of `image` decodes to, saturating.
///
/// Reduced levels are gated on this too: OpenJPEG sets up the whole
/// full-resolution tile even when decoding a reduced level of it.
fn block_bytes(image: &dyn ImageAssetProvider) -> u64 {
    let (bands, rows, cols) = image.block_shape();
    // A block dimension of 0 means "the whole image".
    let rows = if rows == 0 { image.num_rows() } else { rows };
    let cols = if cols == 0 { image.num_columns() } else { cols };
    u64::from(bands)
        .saturating_mul(u64::from(rows))
        .saturating_mul(u64::from(cols))
        .saturating_mul(image.pixel_value_type().bytes_per_pixel() as u64)
}

fn exercise_image(image: &dyn ImageAssetProvider, data: &[u8]) {
    let (grid_rows, grid_cols) = image.block_grid_size();
    if grid_rows == 0 || grid_cols == 0 || block_bytes(image) > MAX_DECODE_BYTES {
        return;
    }
    let last_level = image.num_resolution_levels().saturating_sub(1);
    for level in [0, last_level] {
        for (row, col) in [(0, 0), (grid_rows - 1, grid_cols - 1)] {
            let _ = image.has_block(row, col, level);
            let _ = image.get_block(row, col, level, None);
        }
        let _ = image.get_block(0, 0, level, Some(&[0]));
    }
    exercise_chunks(image, data);
}

/// Decodes up to [`MAX_CHUNKS`] chunks of the image's tile index, and checks that
/// its codec configuration survives a token round trip.
fn exercise_chunks(image: &dyn ImageAssetProvider, data: &[u8]) {
    let Some(config) = image.codec_config() else {
        return;
    };
    let token = config.to_bytes();
    assert_eq!(
        CodecConfig::from_bytes(&token).expect("a token from to_bytes parses"),
        config,
        "CodecConfig token round trip"
    );
    let Some(index) = image.tile_index() else {
        return;
    };
    for (_, location) in index.iter().take(MAX_CHUNKS) {
        if let Some(chunk) = chunk_bytes(location, data) {
            let _ = decode_tile(&config, &chunk);
        }
    }
}

/// The chunk's ranges appended in order, or `None` if any lies outside `data`.
pub fn chunk_bytes(location: &ChunkLocation, data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for range in location.ranges() {
        let start = usize::try_from(range.start).ok()?;
        let end = usize::try_from(range.end).ok()?;
        out.extend_from_slice(data.get(start..end)?);
    }
    Some(out)
}

/// The most bytes decoding `chunk` with `config` can allocate, from the sizes the
/// configuration (or, for JPEG 2000, the codestream's SIZ marker) declares; `None`
/// if they cannot be read. Uses the `#[doc(hidden)]` `legacy_map`, the only view
/// of an opaque `CodecConfig`'s fields.
pub fn declared_decode_bytes(config: &CodecConfig, chunk: &[u8]) -> Option<u64> {
    let map = config.legacy_map();
    let field = |k: &str| -> Option<u64> {
        let v = map.as_ref()?.get(k)?;
        let mut b = [0u8; 8];
        b.get_mut(..v.len())?.copy_from_slice(v);
        Some(u64::from_le_bytes(b))
    };
    let product = |xs: &[u64]| xs.iter().try_fold(1u64, |a, &x| a.checked_mul(x));
    match config.kind() {
        CodecKind::J2k => {
            let header = map
                .as_ref()
                .and_then(|m| m.get("main_header"))
                .map_or(chunk, Vec::as_slice);
            j2k_tile_bytes(header)
        }
        // NITF uncompressed blocks are checked against the chunk length.
        CodecKind::Uncompressed if field("nbpp").is_some() => Some(chunk.len() as u64),
        CodecKind::Uncompressed if field("num_lat_points").is_some() => {
            product(&[field("num_lat_points")?, field("num_lon_lines")?, 2])
        }
        _ if field("block_width").is_some() => product(&[
            field("block_width")?,
            field("block_height")?,
            field("num_bands")?.max(1),
            2,
        ]),
        _ if field("tile_width").is_some() => product(&[
            field("tile_width")?,
            field("tile_height")?,
            field("samples_per_pixel")?.max(1),
            field("bits_per_sample")?.div_ceil(8).max(1),
        ]),
        // Single-band uncompressed TIFF has no legacy map: the chunk is the pixels.
        _ if map.is_none() => Some(chunk.len() as u64),
        _ => None,
    }
}

/// OpenJPEG's working set for one tile: `min(XTsiz, Xsiz) · min(YTsiz, Ysiz) · Csiz`
/// 32-bit samples, from the SIZ marker that follows SOC.
fn j2k_tile_bytes(codestream: &[u8]) -> Option<u64> {
    let siz = codestream.get(2..)?;
    if siz.get(..2)? != [0xFF, 0x51] {
        return None;
    }
    let u32_at = |o: usize| -> Option<u64> {
        Some(u64::from(u32::from_be_bytes(
            siz.get(o..o + 4)?.try_into().ok()?,
        )))
    };
    let csiz = u64::from(u16::from_be_bytes(siz.get(38..40)?.try_into().ok()?));
    let width = u32_at(22)?.min(u32_at(6)?);
    let height = u32_at(26)?.min(u32_at(10)?);
    width.checked_mul(height)?.checked_mul(csiz)?.checked_mul(4)
}

/// Splits a `codec_config` input into `(token, chunk)`: a little-endian `u16`
/// token length, the token, then the chunk bytes.
pub fn split_codec_input(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = data.split_first_chunk::<2>()?;
    let len = usize::from(u16::from_le_bytes(*len)).min(rest.len());
    Some(rest.split_at(len))
}

/// Joins a token and chunk into a `codec_config` input (the seed format).
pub fn join_codec_input(token: &[u8], chunk: &[u8]) -> Option<Vec<u8>> {
    let len = u16::try_from(token.len()).ok()?;
    let mut out = Vec::with_capacity(2 + token.len() + chunk.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(token);
    out.extend_from_slice(chunk);
    Some(out)
}
