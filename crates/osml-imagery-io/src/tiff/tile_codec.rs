//! Standalone TIFF tile/strip decode (`codec::decode_tile` for TIFF).
//!
//! A chunk from a TIFF `TileIndex` is one tile or strip as stored: compressed, and
//! for chunky multiband data pixel-interleaved. It is decoded by framing it as a
//! minimal single-tile TIFF in memory — the IFD carries the codec parameters from
//! the image's `CodecConfig` — and reading tile 0 with libtiff, so every compression
//! and predictor libtiff supports decodes exactly as it does in the full file.

use crate::codec::TiffParams;
use crate::error::CodecError;
use crate::tensor::DlTensor;
use crate::tiff::ffi::TiffHandle;
use crate::tiff::image::{deinterleave_chunky_into, map_pixel_type};
use crate::tiff::tags;

/// Decodes one TIFF chunk into a `[bands, tile_height, tile_width]` tensor.
///
/// A chunky chunk holds every band and is deinterleaved to BSQ; a band-separated
/// chunk (one plane of a planar image) decodes to one band. The output is the
/// nominal tile size: a short final strip is zero-padded to it, and edge tiles
/// carry their on-disk padding.
pub(crate) fn decode_tiff_chunk(p: &TiffParams, data: &[u8]) -> Result<DlTensor, CodecError> {
    let pixel_type = map_pixel_type(Some(p.sample_format), p.bits_per_sample)
        .map_err(|e| CodecError::InvalidInput(e.to_string()))?;
    // One plane of a planar image is a standalone single-band chunky tile.
    let (samples_per_pixel, planar_config) = if p.band_separated {
        (1, tags::PLANAR_CONFIG_CONTIG)
    } else {
        (p.samples_per_pixel, p.planar_config)
    };
    let bands = samples_per_pixel as u32;
    if bands == 0 || p.tile_width == 0 || p.tile_height == 0 {
        return Err(CodecError::InvalidInput(format!(
            "TIFF tile needs nonzero size and bands, got {}x{} with {} samples",
            p.tile_width, p.tile_height, bands
        )));
    }
    // Offsets in the synthetic IFD are 32-bit.
    if u32::try_from(data.len() + p.jpeg_tables.as_ref().map_or(0, Vec::len) + 4096).is_err() {
        return Err(CodecError::InvalidInput(format!(
            "TIFF tile of {} bytes exceeds the 4 GiB classic-TIFF limit",
            data.len()
        )));
    }
    // A clipped final strip holds `short_final_rows` rows. Uncompressed data says
    // which it is by its length; otherwise decode at the nominal height first and
    // fall back to the short one, which is the only other height a chunk can have.
    let short = p.short_final_rows.filter(|&r| r > 0 && r < p.tile_height);
    let row_bytes = (p.tile_width as u64 * bands as u64 * p.bits_per_sample as u64).div_ceil(8);

    // Uncompressed data must hold at least the shortest height it can have. Checked
    // before allocating the tile, whose size the (possibly index-supplied) token sets.
    let min_rows = short.unwrap_or(p.tile_height);
    if p.compression == tags::COMPRESSION_NONE
        && (data.len() as u64) < row_bytes.saturating_mul(u64::from(min_rows))
    {
        return Err(CodecError::InvalidInput(format!(
            "uncompressed TIFF tile of {} bytes cannot hold {}x{min_rows} pixels of \
             {bands}x{} bits",
            data.len(),
            p.tile_width,
            p.bits_per_sample
        )));
    }
    let mut tensor = DlTensor::for_block([bands, p.tile_height, p.tile_width], pixel_type)?;
    let heights: &[u32] = match short {
        Some(r) if p.compression == tags::COMPRESSION_NONE => {
            if (data.len() as u64) < row_bytes * p.tile_height as u64 {
                &[r]
            } else {
                &[p.tile_height]
            }
        }
        Some(r) => &[p.tile_height, r],
        None => &[p.tile_height],
    };
    let mut attempt = Err(CodecError::Decode("no TIFF decode attempted".into()));
    let mut rows = p.tile_height;
    for &h in heights {
        attempt = read_single_tile(p, data, samples_per_pixel, planar_config, h);
        rows = h;
        if attempt.is_ok() {
            break;
        }
    }
    let decoded = attempt?;

    // Sub-byte tiles (BitsPerSample ∈ {1,2,4}) arrive packed, MSB-first, rows padded
    // to a byte boundary; expand to one u8 per sample (row stride `tile_width ×
    // bands` samples, chunky). Predictors are byte-aligned only, so none applies.
    // Mirrors `maybe_unpack_subbyte` on the eager path.
    let decoded = if p.bits_per_sample < 8 {
        crate::bitpack::unpack_subbyte_msb_first(
            &decoded,
            p.bits_per_sample as u8,
            p.tile_width * bands,
            rows,
        )
    } else {
        decoded
    };

    // A short decode (a final strip stored clipped) leaves the tail zero.
    let dst = tensor.as_mut_bytes()?;
    if planar_config == tags::PLANAR_CONFIG_CONTIG && bands > 1 {
        let all_bands: Vec<u32> = (0..bands).collect();
        deinterleave_chunky_into(
            &decoded,
            dst,
            p.tile_width,
            p.tile_width,
            p.tile_height,
            bands,
            pixel_type.bytes_per_pixel(),
            &all_bands,
        );
    } else {
        let n = decoded.len().min(dst.len());
        dst[..n].copy_from_slice(&decoded[..n]);
    }
    Ok(tensor)
}

/// Frames `data` as a single-tile TIFF of `rows` × `tile_width` and decodes it.
fn read_single_tile(
    p: &TiffParams,
    data: &[u8],
    samples_per_pixel: u16,
    planar_config: u16,
    rows: u32,
) -> Result<Vec<u8>, CodecError> {
    let tiff_buf = build_synthetic_tiff(
        data,
        p.compression,
        p.bits_per_sample,
        samples_per_pixel,
        p.photometric,
        planar_config,
        p.predictor.unwrap_or(1),
        p.tile_width,
        rows,
        p.sample_format,
        p.jpeg_tables.as_deref(),
    );
    let handle = TiffHandle::from_bytes(&tiff_buf).map_err(|e| {
        CodecError::Decode(format!(
            "Failed to open synthetic TIFF (compression={}): {}",
            p.compression, e
        ))
    })?;
    // libtiff converts YCbCr JPEG to RGB only when asked, as the reader does.
    if p.compression == tags::COMPRESSION_JPEG && p.photometric == tags::PHOTOMETRIC_YCBCR {
        handle
            .set_field_u32(tags::TIFFTAG_JPEGCOLORMODE, tags::JPEGCOLORMODE_RGB)
            .map_err(|e| CodecError::Decode(format!("Failed to set JPEGCOLORMODE_RGB: {e}")))?;
    }
    handle.read_encoded_tile(0).map_err(|e| {
        CodecError::Decode(format!(
            "Failed to decode TIFF tile (compression={}): {}",
            p.compression, e
        ))
    })
}

/// Helper to write a 12-byte IFD entry into a buffer.
///
/// Each IFD entry: [tag:u16 LE][type:u16 LE][count:u32 LE][value/offset:u32 LE]
fn write_ifd_entry(buf: &mut Vec<u8>, tag: u16, field_type: u16, count: u32, value: u32) {
    buf.extend_from_slice(&tag.to_le_bytes());
    buf.extend_from_slice(&field_type.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&value.to_le_bytes());
}

/// Construct a synthetic single-tile TIFF byte buffer from codec configuration
/// and compressed tile data.
///
/// The buffer layout:
/// - TIFF header (8 bytes): byte order "II", magic 42, IFD offset 8
/// - IFD: entry count, sorted tag entries, next IFD offset (0)
/// - JPEGTables data (if present)
/// - Compressed tile bytes
// Each argument is a distinct TIFF tag needed to frame a standalone tile as a
// minimal TIFF; grouping them into a struct would just move the same fields.
#[allow(clippy::too_many_arguments)]
fn build_synthetic_tiff(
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
) -> Vec<u8> {
    // Count IFD entries: base tags + optional predictor + optional jpeg_tables
    // Base tags (always present): ImageWidth(256), ImageLength(257),
    // BitsPerSample(258), Compression(259), Photometric(262),
    // SamplesPerPixel(277), PlanarConfig(284), TileWidth(322),
    // TileLength(323), TileOffsets(324), TileByteCounts(325),
    // SampleFormat(339)
    let mut num_entries: u16 = 12;
    if predictor != 1 {
        num_entries += 1; // Predictor(317)
    }
    if jpeg_tables.is_some() {
        num_entries += 1; // JPEGTables(347)
    }

    // Calculate offsets
    // IFD starts at offset 8 (right after header)
    // IFD size: 2 (count) + num_entries * 12 + 4 (next IFD offset)
    let ifd_size = 2 + (num_entries as usize) * 12 + 4;
    let after_ifd = 8 + ifd_size;

    // JPEGTables data goes right after IFD
    let jpeg_tables_offset = after_ifd;
    let jpeg_tables_len = jpeg_tables.map_or(0, |t| t.len());

    // Tile data goes after JPEGTables
    let tile_data_offset = jpeg_tables_offset + jpeg_tables_len;

    // Pre-allocate buffer
    let total_size = tile_data_offset + data.len();
    let mut buf = Vec::with_capacity(total_size);

    // --- TIFF Header (8 bytes) ---
    buf.extend_from_slice(b"II"); // Little-endian byte order
    buf.extend_from_slice(&42u16.to_le_bytes()); // TIFF magic number
    buf.extend_from_slice(&8u32.to_le_bytes()); // IFD offset

    // --- IFD ---
    buf.extend_from_slice(&num_entries.to_le_bytes());

    // IFD entries MUST be sorted by tag number (TIFF 6.0 requirement)
    // SHORT type = 3, LONG type = 4, UNDEFINED type = 7

    // Tag 256: ImageWidth (LONG)
    write_ifd_entry(&mut buf, 256, tags::TIFF_LONG, 1, tile_width);

    // Tag 257: ImageLength (LONG)
    write_ifd_entry(&mut buf, 257, tags::TIFF_LONG, 1, tile_height);

    // Tag 258: BitsPerSample (SHORT) — value fits in 4 bytes, stored inline
    write_ifd_entry(&mut buf, 258, tags::TIFF_SHORT, 1, bits_per_sample as u32);

    // Tag 259: Compression (SHORT)
    write_ifd_entry(&mut buf, 259, tags::TIFF_SHORT, 1, compression as u32);

    // Tag 262: PhotometricInterpretation (SHORT)
    write_ifd_entry(&mut buf, 262, tags::TIFF_SHORT, 1, photometric as u32);

    // Tag 277: SamplesPerPixel (SHORT)
    write_ifd_entry(&mut buf, 277, tags::TIFF_SHORT, 1, samples_per_pixel as u32);

    // Tag 284: PlanarConfiguration (SHORT)
    write_ifd_entry(&mut buf, 284, tags::TIFF_SHORT, 1, planar_config as u32);

    // Tag 317: Predictor (SHORT) — only if != 1
    if predictor != 1 {
        write_ifd_entry(&mut buf, 317, tags::TIFF_SHORT, 1, predictor as u32);
    }

    // Tag 322: TileWidth (LONG)
    write_ifd_entry(&mut buf, 322, tags::TIFF_LONG, 1, tile_width);

    // Tag 323: TileLength (LONG)
    write_ifd_entry(&mut buf, 323, tags::TIFF_LONG, 1, tile_height);

    // Tag 324: TileOffsets (LONG) — offset to tile data
    write_ifd_entry(&mut buf, 324, tags::TIFF_LONG, 1, tile_data_offset as u32);

    // Tag 325: TileByteCounts (LONG) — size of compressed tile data
    write_ifd_entry(&mut buf, 325, tags::TIFF_LONG, 1, data.len() as u32);

    // Tag 339: SampleFormat (SHORT)
    write_ifd_entry(&mut buf, 339, tags::TIFF_SHORT, 1, sample_format as u32);

    // Tag 347: JPEGTables (UNDEFINED) — only if present
    if let Some(tables) = jpeg_tables {
        write_ifd_entry(
            &mut buf,
            347,
            tags::TIFF_UNDEFINED,
            tables.len() as u32,
            jpeg_tables_offset as u32,
        );
    }

    // Next IFD offset: 0 (no more IFDs)
    buf.extend_from_slice(&0u32.to_le_bytes());

    // --- JPEGTables data (if present) ---
    if let Some(tables) = jpeg_tables {
        buf.extend_from_slice(tables);
    }

    // --- Compressed tile bytes ---
    buf.extend_from_slice(data);

    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that a synthetic TIFF buffer with known uncompressed tile data
    /// round-trips correctly through TIFFClientOpen + TIFFReadEncodedTile.
    ///
    /// Creates a 4x4 grayscale 8-bit uncompressed tile, builds a synthetic
    /// TIFF, opens it with TiffHandle, reads tile 0, and verifies the decoded
    /// bytes match the original input.
    #[test]
    fn test_synthetic_tiff_uncompressed_roundtrip() {
        // 4x4 grayscale, 8-bit, known pixel values
        let pixel_data: Vec<u8> = (0..16).collect(); // [0, 1, 2, ..., 15]

        let tiff_buf = build_synthetic_tiff(
            &pixel_data,
            tags::COMPRESSION_NONE,       // compression = 1 (uncompressed)
            8,                            // bits_per_sample
            1,                            // samples_per_pixel (grayscale)
            tags::PHOTOMETRIC_MINISBLACK, // photometric
            tags::PLANAR_CONFIG_CONTIG,   // planar_config
            1,                            // predictor (none)
            4,                            // tile_width
            4,                            // tile_height
            tags::SAMPLE_FORMAT_UINT,     // sample_format
            None,                         // no jpeg_tables
        );

        // Open the synthetic TIFF
        let handle =
            TiffHandle::from_bytes(&tiff_buf).expect("Failed to open synthetic TIFF from bytes");

        // Read tile 0
        let decoded = handle
            .read_encoded_tile(0)
            .expect("Failed to read encoded tile 0");

        // Verify the decoded bytes match the original pixel data
        assert_eq!(
            decoded, pixel_data,
            "Decoded tile data does not match original pixel data"
        );
    }

    /// Test that a synthetic TIFF with an unsupported/invalid compression type
    /// can be opened by TiffHandle but fails to decode the tile.
    ///
    /// Uses compression type 9999 which is not a valid TIFF compression scheme.
    /// libtiff should be able to parse the IFD structure but fail when attempting
    /// to decompress the tile data.
    #[test]
    fn test_synthetic_tiff_invalid_compression_fails_decode() {
        let pixel_data: Vec<u8> = vec![0u8; 16]; // 4x4 dummy data

        let tiff_buf = build_synthetic_tiff(
            &pixel_data,
            9999, // invalid compression type
            8,    // bits_per_sample
            1,    // samples_per_pixel
            tags::PHOTOMETRIC_MINISBLACK,
            tags::PLANAR_CONFIG_CONTIG,
            1, // predictor
            4, // tile_width
            4, // tile_height
            tags::SAMPLE_FORMAT_UINT,
            None,
        );

        // Opening may fail or succeed depending on libtiff version.
        // If it opens, reading the tile should fail.
        match TiffHandle::from_bytes(&tiff_buf) {
            Ok(handle) => {
                let result = handle.read_encoded_tile(0);
                assert!(
                    result.is_err(),
                    "Expected read_encoded_tile to fail with invalid compression type 9999"
                );
            }
            Err(_) => {
                // Also acceptable: libtiff rejects the buffer at open time
            }
        }
    }

    /// Test that build_synthetic_tiff produces a valid TIFF buffer that
    /// TiffHandle can open and that reports correct tile dimensions.
    ///
    /// This validates the buffer structure is well-formed by verifying
    /// libtiff can parse the IFD and report the expected tag values.
    #[test]
    fn test_synthetic_tiff_buffer_structure_valid() {
        let tile_w = 8u32;
        let tile_h = 4u32;
        let bands = 3u16;
        let pixel_data = vec![42u8; (tile_w * tile_h * bands as u32) as usize];

        let tiff_buf = build_synthetic_tiff(
            &pixel_data,
            tags::COMPRESSION_NONE,
            8,
            bands,
            tags::PHOTOMETRIC_RGB,
            tags::PLANAR_CONFIG_CONTIG,
            1,
            tile_w,
            tile_h,
            tags::SAMPLE_FORMAT_UINT,
            None,
        );

        let handle =
            TiffHandle::from_bytes(&tiff_buf).expect("Failed to open synthetic TIFF buffer");

        // Verify libtiff parsed the IFD correctly
        assert!(handle.is_tiled(), "Synthetic TIFF should be tiled");

        let read_width = handle
            .get_field_u32(tags::IMAGE_WIDTH)
            .expect("Failed to read ImageWidth");
        assert_eq!(read_width, tile_w, "ImageWidth mismatch");

        let read_height = handle
            .get_field_u32(tags::IMAGE_LENGTH)
            .expect("Failed to read ImageLength");
        assert_eq!(read_height, tile_h, "ImageLength mismatch");

        let read_bps = handle
            .get_field_u16(tags::BITS_PER_SAMPLE)
            .expect("Failed to read BitsPerSample");
        assert_eq!(read_bps, 8, "BitsPerSample mismatch");

        let read_spp = handle
            .get_field_u16(tags::SAMPLES_PER_PIXEL)
            .expect("Failed to read SamplesPerPixel");
        assert_eq!(read_spp, bands, "SamplesPerPixel mismatch");

        let read_tw = handle
            .get_field_u32(tags::TILE_WIDTH)
            .expect("Failed to read TileWidth");
        assert_eq!(read_tw, tile_w, "TileWidth mismatch");

        let read_tl = handle
            .get_field_u32(tags::TILE_LENGTH)
            .expect("Failed to read TileLength");
        assert_eq!(read_tl, tile_h, "TileLength mismatch");

        // Verify the tile data round-trips for multi-band uncompressed
        let decoded = handle.read_encoded_tile(0).expect("Failed to read tile 0");
        assert_eq!(
            decoded, pixel_data,
            "Multi-band uncompressed tile data should round-trip exactly"
        );
    }

    /// A 1-bit synthetic tile round-trips through the exact
    /// build_synthetic_tiff → read_encoded_tile → sub-byte-unpack sequence that
    /// `decode_tiff_chunk` runs. libtiff returns packed, row-padded bits; the
    /// `bitpack` unpack step must expand them to one u8 per sample so the Zarr
    /// codec path yields a `uint8` array of 0/1 values. Tile dims are multiples
    /// of 16 (libtiff requirement).
    #[test]
    fn test_decode_tiff_tile_subbyte_1bit_unpacks() {
        let tile_w = 16u32;
        let tile_h = 16u32;
        // Checkerboard so every byte holds a mix of set/clear bits.
        let value_at = |r: u32, c: u32| ((r + c) % 2) as u8;

        let mut samples = Vec::with_capacity((tile_w * tile_h) as usize);
        for r in 0..tile_h {
            for c in 0..tile_w {
                samples.push(value_at(r, c));
            }
        }
        let packed = crate::bitpack::pack_subbyte_msb_first(&samples, 1, tile_w, tile_h);

        let tiff_buf = build_synthetic_tiff(
            &packed,
            tags::COMPRESSION_NONE,
            1, // bits_per_sample
            1, // samples_per_pixel
            tags::PHOTOMETRIC_MINISBLACK,
            tags::PLANAR_CONFIG_CONTIG,
            1, // predictor
            tile_w,
            tile_h,
            tags::SAMPLE_FORMAT_UINT,
            None,
        );

        let handle =
            TiffHandle::from_bytes(&tiff_buf).expect("Failed to open synthetic 1-bit TIFF");
        let decoded = handle
            .read_encoded_tile(0)
            .expect("Failed to read 1-bit tile 0");

        // Mirror the unpack step decode_tiff_chunk performs for bits < 8.
        let unpacked = crate::bitpack::unpack_subbyte_msb_first(&decoded, 1, tile_w, tile_h);

        assert_eq!(unpacked.len(), (tile_w * tile_h) as usize);
        for r in 0..tile_h {
            for c in 0..tile_w {
                assert_eq!(
                    unpacked[(r * tile_w + c) as usize],
                    value_at(r, c),
                    "1-bit sample mismatch at ({}, {})",
                    r,
                    c
                );
            }
        }
    }

    #[test]
    fn decode_tiff_chunk_chunky_rgb_deinterleaves() {
        // 16x16, 3 bands interleaved RGBRGB…; decode must return BSQ.
        let (w, h) = (16u32, 16u32);
        let px = (w * h) as usize;
        let chunky: Vec<u8> = (0..px * 3)
            .map(|i| (i % 3 * 50 + i / 3 % 7) as u8)
            .collect();
        let p = TiffParams {
            compression: tags::COMPRESSION_NONE,
            bits_per_sample: 8,
            samples_per_pixel: 3,
            photometric: tags::PHOTOMETRIC_RGB,
            planar_config: tags::PLANAR_CONFIG_CONTIG,
            predictor: None,
            tile_width: w,
            tile_height: h,
            sample_format: tags::SAMPLE_FORMAT_UINT,
            jpeg_tables: None,
            band_separated: false,
            short_final_rows: None,
        };
        let t = decode_tiff_chunk(&p, &chunky).unwrap();
        assert_eq!(t.shape(), [3, 16, 16]);
        let out = t.as_bytes().unwrap();
        for b in 0..3 {
            for i in 0..px {
                assert_eq!(out[b * px + i], chunky[i * 3 + b]);
            }
        }
    }

    #[test]
    fn decode_tiff_chunk_band_separated_is_one_plane() {
        let plane: Vec<u8> = (0..256).map(|i| i as u8).collect();
        let p = TiffParams {
            compression: tags::COMPRESSION_NONE,
            bits_per_sample: 8,
            samples_per_pixel: 3,
            photometric: tags::PHOTOMETRIC_RGB,
            planar_config: tags::PLANAR_CONFIG_SEPARATE,
            predictor: None,
            tile_width: 16,
            tile_height: 16,
            sample_format: tags::SAMPLE_FORMAT_UINT,
            jpeg_tables: None,
            band_separated: true,
            short_final_rows: None,
        };
        let t = decode_tiff_chunk(&p, &plane).unwrap();
        assert_eq!(t.shape(), [1, 16, 16]);
        assert_eq!(t.as_bytes().unwrap(), &plane[..]);
    }

    #[test]
    fn decode_tiff_chunk_rejects_zero_tile() {
        let p = TiffParams {
            compression: tags::COMPRESSION_NONE,
            bits_per_sample: 8,
            samples_per_pixel: 1,
            photometric: tags::PHOTOMETRIC_MINISBLACK,
            planar_config: tags::PLANAR_CONFIG_CONTIG,
            predictor: None,
            tile_width: 0,
            tile_height: 16,
            sample_format: tags::SAMPLE_FORMAT_UINT,
            jpeg_tables: None,
            band_separated: false,
            short_final_rows: None,
        };
        assert!(matches!(
            decode_tiff_chunk(&p, &[0u8; 16]),
            Err(CodecError::InvalidInput(_))
        ));
    }

    #[test]
    fn decode_tiff_chunk_rejects_short_uncompressed_data_before_allocating() {
        // Found by fuzzing: a token declaring a 65535x65535 f64 tile with a few
        // bytes of data allocated the whole tile before libtiff rejected it.
        let p = TiffParams {
            compression: tags::COMPRESSION_NONE,
            bits_per_sample: 64,
            samples_per_pixel: 1,
            photometric: tags::PHOTOMETRIC_MINISBLACK,
            planar_config: tags::PLANAR_CONFIG_CONTIG,
            predictor: None,
            tile_width: 65535,
            tile_height: 65535,
            sample_format: tags::SAMPLE_FORMAT_FLOAT,
            jpeg_tables: None,
            band_separated: false,
            short_final_rows: None,
        };
        let err = decode_tiff_chunk(&p, &[0u8; 64]).unwrap_err();
        assert!(matches!(err, CodecError::InvalidInput(_)), "{err}");

        // A clipped final strip may hold only `short_final_rows` rows.
        let p = TiffParams {
            bits_per_sample: 8,
            sample_format: tags::SAMPLE_FORMAT_UINT,
            tile_width: 4,
            tile_height: 4,
            short_final_rows: Some(2),
            ..p
        };
        assert!(decode_tiff_chunk(&p, &[7u8; 8]).is_ok());
        assert!(matches!(
            decode_tiff_chunk(&p, &[7u8; 7]),
            Err(CodecError::InvalidInput(_))
        ));
    }
}
