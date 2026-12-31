//! Tests for `TileIndex`, `CodecConfig`, and `decode_tile`.
//!
//! The central property: for every chunk of every provider's index, decoding the
//! chunk's bytes with the provider's (serialized and re-parsed) `CodecConfig` gives
//! the pixels `get_block` returns for the same cell and band. Edge chunks of formats
//! that pad on disk decode at the nominal size; their top-left corner is compared.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use proptest::prelude::*;

use super::*;
use crate::buffered::{BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig};
use crate::error::ErrorKind;
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};
use crate::jbp::{JBPDatasetReader, JBPDatasetWriter, NitfFormat};
use crate::owned_buffer::OwnedBuffer;
use crate::traits::{AssetProvider, DatasetReaderImpl, DatasetWriterImpl, ImageAssetProvider};
use crate::types::PixelType;

// ── Shared checker ──────────────────────────────────────────────────────────────

/// Asserts that every chunk of `image`'s index decodes to its `get_block` pixels.
/// `file` is the whole source file the index's offsets point into. Returns the
/// index for format-specific assertions.
pub(crate) fn assert_chunks_decode_like_get_block(
    image: &dyn ImageAssetProvider,
    file: &[u8],
) -> TileIndex {
    let index = image
        .tile_index()
        .expect("file-backed provider has an index");
    let config = image.codec_config().expect("provider has a codec config");
    let token = config.to_bytes();
    let parsed = CodecConfig::from_bytes(&token).expect("token parses");
    assert_eq!(parsed, config, "CodecConfig round-trips through to_bytes");
    assert_eq!(parsed.to_bytes(), token);

    // Band axis: all keys agree with the index, and the grid is fully covered.
    let (grid_rows, grid_cols) = image.block_grid_size();
    let per_cell = if index.is_band_separated() {
        image.num_bands()
    } else {
        1
    };
    assert_eq!(index.len() as u32, grid_rows * grid_cols * per_cell);
    for (key, _) in index.iter() {
        assert_eq!(key.band.is_some(), index.is_band_separated());
    }

    for (key, location) in index.iter() {
        let mut bytes = Vec::with_capacity(location.byte_len() as usize);
        for r in location.ranges() {
            bytes.extend_from_slice(&file[r.start as usize..r.end as usize]);
        }
        let decoded = decode_tile(&parsed, &bytes)
            .unwrap_or_else(|e| panic!("decode_tile failed for {key:?}: {e}"));
        let band = key.band.map(|b| [b]);
        let expected = image
            .get_block(key.row, key.col, 0, band.as_ref().map(|b| &b[..]))
            .unwrap();
        assert_top_left_eq(&decoded, &expected, key);
    }
    index
}

fn assert_top_left_eq(decoded: &DlTensor, expected: &DlTensor, key: ChunkKey) {
    assert_eq!(
        decoded.pixel_type(),
        expected.pixel_type(),
        "dtype of {key:?}"
    );
    let [db, dr, dc] = decoded.shape();
    let [eb, er, ec] = expected.shape();
    assert!(
        db == eb && dr >= er && dc >= ec,
        "{key:?}: decoded {:?} cannot hold block {:?}",
        decoded.shape(),
        expected.shape()
    );
    let bpp = expected.pixel_type().unwrap().bytes_per_pixel();
    let (d, e) = (decoded.as_bytes().unwrap(), expected.as_bytes().unwrap());
    for b in 0..eb {
        for r in 0..er {
            let ds = ((b * dr + r) * dc) * bpp;
            let es = ((b * er + r) * ec) * bpp;
            assert!(
                d[ds..ds + ec * bpp] == e[es..es + ec * bpp],
                "{key:?}: band {b} row {r} differs"
            );
        }
    }
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[1] ^ seed)
        .collect()
}

fn first_image(reader: &dyn DatasetReaderImpl) -> Arc<dyn ImageAssetProvider> {
    let key = reader
        .get_asset_keys(Some(crate::types::AssetType::Image), None)
        .into_iter()
        .next()
        .unwrap();
    reader.get_asset(&key).unwrap().as_image().unwrap().clone()
}

/// Writes a synthetic NITF (IC=NC) and returns its bytes.
fn write_nitf(
    ty: PixelType,
    [bands, rows, cols]: [u32; 3],
    block: u32,
    imode: char,
    seed: u8,
) -> Vec<u8> {
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(block, block)
        .with_pixel_type(ty);
    write_nitf_config(config, imode, seed)
}

/// Writes a synthetic NITF (IC=NC) from `config` and returns its bytes.
fn write_nitf_config(config: MemoryImageConfig, imode: char, seed: u8) -> Vec<u8> {
    let len = (config.num_bands * config.num_rows * config.num_columns) as usize
        * config.pixel_type.bytes_per_pixel();
    write_nitf_pixels(config, imode, &pattern(len, seed))
}

/// Writes a synthetic NITF (IC=NC) from `config` holding `pixels` (native-endian
/// BSQ) and returns its bytes.
fn write_nitf_pixels(config: MemoryImageConfig, imode: char, pixels: &[u8]) -> Vec<u8> {
    let meta = BufferedMetadataProvider::new();
    meta.set("IC", serde_json::json!("NC"));
    meta.set("IMODE", serde_json::json!(imode.to_string()));
    let mut provider = BufferedImageAssetProvider::new("image:0", config);
    provider = provider.with_metadata(Arc::new(meta));
    provider.set_full_image_bytes(pixels).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image.ntf");
    let mut writer = JBPDatasetWriter::new(&path, NitfFormat::Nitf21).unwrap();
    writer
        .add_asset(
            "image:0",
            AssetProvider::Image(Arc::new(provider)),
            "Image",
            "codec test",
            &[crate::Role::DATA],
        )
        .unwrap();
    writer.close().unwrap();
    std::fs::read(path).unwrap()
}

fn nitf_image(file: &[u8]) -> Arc<dyn ImageAssetProvider> {
    let reader = JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file.to_vec())).unwrap();
    first_image(&reader)
}

const ALL_TYPES: [PixelType; 9] = [
    PixelType::UInt8,
    PixelType::Int8,
    PixelType::UInt16,
    PixelType::Int16,
    PixelType::UInt32,
    PixelType::Int32,
    PixelType::Float32,
    PixelType::Float64,
    PixelType::Complex64,
];

// ── TileIndex ───────────────────────────────────────────────────────────────────

#[test]
fn tile_index_insert_shapes_locations() {
    let mut index = TileIndex::new(false);
    index.insert(0, 1, None, &[(100, 10)]);
    index.insert(0, 0, None, &[(10, 5), (50, 5)]);
    index.insert(1, 0, None, &[]);
    assert_eq!(index.len(), 2);
    assert!(!index.is_band_separated());
    assert_eq!(
        index.get(ChunkKey::new(0, 1)),
        Some(&ChunkLocation::Contiguous(100..110))
    );
    let frag = index.get(ChunkKey::new(0, 0)).unwrap();
    assert_eq!(frag, &ChunkLocation::Fragments(vec![10..15, 50..55]));
    assert_eq!(frag.byte_len(), 10);
    // Iteration is (row, col, band) order.
    let keys: Vec<_> = index.iter().map(|(k, _)| (k.row, k.col)).collect();
    assert_eq!(keys, vec![(0, 0), (0, 1)]);

    let shifted = index.offset_by(1000);
    assert_eq!(
        shifted.get(ChunkKey::new(0, 0)).unwrap().ranges(),
        &[1010..1015, 1050..1055]
    );
}

#[test]
fn tile_index_legacy_ranges_list_bands_in_order() {
    let mut index = TileIndex::new(true);
    for band in [2, 0, 1] {
        index.insert(0, 0, Some(band), &[(band as u64 * 100, 7)]);
    }
    let legacy = index.legacy_byte_ranges();
    assert_eq!(legacy[&(0, 0)], vec![(0, 7), (100, 7), (200, 7)]);
    assert_eq!(
        index.get(ChunkKey::with_band(0, 0, 1)),
        Some(&ChunkLocation::Contiguous(100..107))
    );
    assert!(index.get(ChunkKey::new(0, 0)).is_none());
}

#[test]
#[should_panic(expected = "band axis")]
fn tile_index_rejects_mixed_band_axis() {
    let mut index = TileIndex::new(true);
    index.insert(0, 0, None, &[(0, 1)]);
}

#[test]
fn empty_index_is_none() {
    assert!(TileIndex::new(false).non_empty().is_none());
}

// ── CodecConfig serialization ───────────────────────────────────────────────────

fn sample_configs() -> Vec<CodecConfig> {
    vec![
        CodecConfig::new(Params::J2k(J2kParams {
            main_header: Some(vec![0xFF, 0x4F, 0xFF, 0x51, 1, 2, 3]),
            resolution_level: 2,
            pixel_type: Some(PixelType::Int16),
        })),
        CodecConfig::new(Params::J2k(J2kParams {
            main_header: None,
            resolution_level: 0,
            pixel_type: None,
        })),
        CodecConfig::new(Params::Jpeg(JpegParams {
            bits_per_pixel: 8,
            num_bands: 3,
            block_width: 64,
            block_height: 32,
            imode: InterleaveMode::P,
            color_space: JpegColor::YCbCr601,
            default_tables: None,
        })),
        CodecConfig::new(Params::Jpeg(JpegParams {
            bits_per_pixel: 8,
            num_bands: 1,
            block_width: 16,
            block_height: 8,
            imode: InterleaveMode::B,
            color_space: JpegColor::Grayscale,
            default_tables: Some(3),
        })),
        CodecConfig::new(Params::JbpRaw(JbpRawParams {
            nbpp: 12,
            abpp: 11,
            pvtype: PixelValueType::SignedInt,
            imode: InterleaveMode::S,
            nbands: 4,
            pjust: PixelJustification::Left,
            block_width: 7,
            block_height: 9,
            band_separated: true,
        })),
        CodecConfig::new(Params::Tiff(TiffParams {
            compression: 7,
            bits_per_sample: 8,
            samples_per_pixel: 3,
            photometric: 6,
            planar_config: 1,
            predictor: Some(1),
            tile_width: 256,
            tile_height: 256,
            sample_format: 1,
            jpeg_tables: Some(vec![0xFF, 0xD8, 0xFF, 0xD9]),
            band_separated: false,
            short_final_rows: None,
        })),
        CodecConfig::new(Params::Tiff(TiffParams {
            compression: 1,
            bits_per_sample: 16,
            samples_per_pixel: 1,
            photometric: 1,
            planar_config: 2,
            predictor: None,
            tile_width: 16,
            tile_height: 16,
            sample_format: 2,
            jpeg_tables: None,
            band_separated: true,
            short_final_rows: Some(3),
        })),
        CodecConfig::new(Params::Dted(DtedParams {
            num_lat_points: 121,
            num_lon_lines: 121,
            record_size: 254,
            trim: [1, 2, 3, 4],
        })),
    ]
}

#[test]
fn codec_config_round_trips_every_variant() {
    for config in sample_configs() {
        let token = config.to_bytes();
        assert_eq!(&token[..5], b"OSCC\x02", "magic and version lead the token");
        assert_eq!(CodecConfig::from_bytes(&token).unwrap(), config);
    }
}

#[test]
fn codec_config_kinds() {
    let kinds: Vec<_> = sample_configs().iter().map(CodecConfig::kind).collect();
    assert_eq!(
        kinds,
        vec![
            CodecKind::J2k,
            CodecKind::J2k,
            CodecKind::Jpeg,
            CodecKind::Jpeg,
            CodecKind::Uncompressed,
            CodecKind::Jpeg,
            CodecKind::Uncompressed,
            CodecKind::Uncompressed,
        ]
    );
}

#[test]
fn version_1_jpeg_tokens_read_without_default_tables() {
    // Version 1 laid the JPEG variant out without the default-table level.
    let mut v1 = b"OSCC\x01\x02\x08".to_vec();
    for n in [1u32, 16, 8] {
        v1.extend_from_slice(&n.to_le_bytes());
    }
    v1.extend_from_slice(&[b'B', 0]);
    let config = CodecConfig::from_bytes(&v1).unwrap();
    let Params::Jpeg(p) = config.params() else {
        panic!("not JPEG: {config:?}");
    };
    assert_eq!(p.default_tables, None);
    assert_eq!(p.imode, InterleaveMode::B);
    // The current version adds the optional level; levels outside 1-5 are malformed.
    let mut v2 = v1.clone();
    v2[4] = 2;
    v2.extend_from_slice(&[1, 4]);
    let Params::Jpeg(p) = CodecConfig::from_bytes(&v2).unwrap().params().clone() else {
        unreachable!()
    };
    assert_eq!(p.default_tables, Some(4));
    for bad in [0u8, 6] {
        let mut t = v2.clone();
        *t.last_mut().unwrap() = bad;
        assert_eq!(
            CodecConfig::from_bytes(&t).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }
}

#[test]
fn codec_config_rejects_malformed_tokens() {
    let token = sample_configs()[0].to_bytes().to_vec();
    // Every strict prefix is truncated.
    for n in 0..token.len() {
        let err = CodecConfig::from_bytes(&token[..n]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData, "prefix of {n} bytes");
    }
    let mut trailing = token.clone();
    trailing.push(0);
    assert_eq!(
        CodecConfig::from_bytes(&trailing).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    let mut bad_magic = token.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        CodecConfig::from_bytes(&bad_magic).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    let mut bad_tag = token.clone();
    bad_tag[5] = 99;
    assert_eq!(
        CodecConfig::from_bytes(&bad_tag).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    let mut future = token.clone();
    future[4] = 3;
    assert_eq!(
        CodecConfig::from_bytes(&future).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    // A blob length past the end is truncation, not an allocation.
    let mut huge = b"OSCC\x01\x01\x01".to_vec();
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        CodecConfig::from_bytes(&huge).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Arbitrary bytes never panic; a current-version token that parses
    /// re-serializes to itself, and a version 1 token to one that parses back
    /// to the same configuration.
    #[test]
    fn codec_config_from_arbitrary_bytes(
        version in 1u8..3,
        tag in 0u8..7,
        body in proptest::collection::vec(any::<u8>(), 0..64),
    ) {
        let mut token = b"OSCC".to_vec();
        token.push(version);
        token.push(tag);
        token.extend_from_slice(&body);
        if let Ok(config) = CodecConfig::from_bytes(&token) {
            let again = config.to_bytes();
            if version == 2 {
                prop_assert_eq!(&again[..], &token[..]);
            }
            prop_assert_eq!(CodecConfig::from_bytes(&again).unwrap(), config);
        }
    }

    /// Decoding a hostile, well-formed config never panics.
    #[test]
    fn decode_tile_hostile_raw_config(
        nbpp in 0u8..80,
        pv in 1u8..6,
        imode in prop::sample::select(vec!['B', 'P', 'R', 'S']),
        nbands in 0u32..5,
        w in 0u32..9,
        h in 0u32..9,
        sep in any::<bool>(),
        len in 0usize..600,
    ) {
        let mut token = b"OSCC\x01\x03".to_vec();
        token.extend_from_slice(&[nbpp, nbpp, pv, imode as u8]);
        token.extend_from_slice(&nbands.to_le_bytes());
        token.push(b'R');
        token.extend_from_slice(&w.to_le_bytes());
        token.extend_from_slice(&h.to_le_bytes());
        token.push(sep as u8);
        let config = CodecConfig::from_bytes(&token).unwrap();
        let _ = decode_tile(&config, &vec![0x5A; len]);
    }
}

// ── decode_tile == get_block: NITF IC=NC ─────────────────────────────────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn nitf_nc_chunks_decode_like_get_block(
        ty in prop::sample::select(ALL_TYPES.to_vec()),
        imode in prop::sample::select(vec!['B', 'P', 'R', 'S']),
        bands in 1u32..4,
        rows in 1u32..20,
        cols in 1u32..20,
        block in prop::sample::select(vec![4u32, 8]),
        seed in any::<u8>(),
    ) {
        let file = write_nitf(ty, [bands, rows, cols], block, imode, seed);
        let image = nitf_image(&file);
        let index = assert_chunks_decode_like_get_block(image.as_ref(), &file);
        prop_assert_eq!(index.is_band_separated(), imode == 'S');
    }
}

#[test]
fn nitf_nc_every_imode_and_type() {
    for imode in ['B', 'P', 'R', 'S'] {
        for ty in ALL_TYPES {
            let file = write_nitf(ty, [3, 13, 11], 8, imode, 7);
            let image = nitf_image(&file);
            let index = assert_chunks_decode_like_get_block(image.as_ref(), &file);
            assert_eq!(index.is_band_separated(), imode == 'S', "IMODE {imode}");
            if imode == 'S' {
                // Each band of a block is its own range: band b of block k is the
                // (b * blocks + k)-th band-block of the segment.
                let band0 = index.get(ChunkKey::with_band(0, 0, 0)).unwrap().ranges()[0].clone();
                let band1 = index.get(ChunkKey::with_band(0, 0, 1)).unwrap().ranges()[0].clone();
                let band_len = band0.end - band0.start;
                assert_eq!(band_len, 64 * ty.bytes_per_pixel() as u64);
                assert_eq!(
                    band1.start - band0.start,
                    4 * band_len,
                    "2x2 blocks per band"
                );
            }
        }
    }
}

/// Bit-packed NBPP: `decode_tile` decodes the whole stored block, so a right-edge
/// block whose rows are not NPPBH pixels apart on disk does not match `get_block`.
#[test]
fn nitf_nc_sub_byte_edge_blocks() {
    for (ty, nbpp) in [
        (PixelType::UInt8, 1),
        (PixelType::UInt8, 2),
        (PixelType::UInt8, 4),
        (PixelType::UInt16, 12),
        (PixelType::Int8, 4),
        (PixelType::Int16, 12),
    ] {
        for imode in ['B', 'S'] {
            let config = MemoryImageConfig::new(11, 13)
                .with_bands(2)
                .with_block_size(8, 8)
                .with_pixel_type(ty)
                .with_bits_per_pixel(nbpp)
                .with_actual_bits_per_pixel(nbpp);
            let file = write_nitf_config(config, imode, 3);
            let image = nitf_image(&file);
            assert_eq!(image.num_bits_per_pixel(), nbpp, "IMODE {imode}");
            assert_chunks_decode_like_get_block(image.as_ref(), &file);
        }
    }
}

/// Python's `decode_jbp_block` path: a whole IMODE=S block (every band) decodes as
/// BSQ, distinct from the per-band chunks a `TileIndex` hands out.
#[test]
fn nitf_nc_whole_block_imode_s() {
    let p = JbpRawParams {
        nbpp: 16,
        abpp: 16,
        pvtype: PixelValueType::UnsignedInt,
        imode: InterleaveMode::S,
        nbands: 2,
        pjust: PixelJustification::Right,
        block_width: 2,
        block_height: 1,
        band_separated: false,
    };
    let config = CodecConfig::new(Params::JbpRaw(p));
    let t = decode_tile(&config, &[0, 1, 0, 2, 0, 3, 0, 4]).unwrap();
    assert_eq!(t.shape(), [2, 1, 2]);
    assert_eq!(t.as_slice::<u16>().unwrap(), &[1, 2, 3, 4]);
    let err = decode_tile(&config, &[0; 7]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
}

/// A bit-packed PJUST=L chunk (NBPP 12, ABPP 11) decodes right-justified: the
/// stored fields `0xFFE` and `0x002` are the values 2047 and 1.
#[test]
fn nitf_nc_bit_packed_left_justified() {
    let p = JbpRawParams {
        nbpp: 12,
        abpp: 11,
        pvtype: PixelValueType::UnsignedInt,
        imode: InterleaveMode::B,
        nbands: 1,
        pjust: PixelJustification::Left,
        block_width: 2,
        block_height: 1,
        band_separated: false,
    };
    let config = CodecConfig::new(Params::JbpRaw(p));
    let t = decode_tile(&config, &[0xFF, 0xE0, 0x02]).unwrap();
    assert_eq!(t.shape(), [1, 1, 2]);
    assert_eq!(t.as_slice::<u16>().unwrap(), &[2047, 1]);
}

/// A byte-aligned PJUST=L chunk (NBPP 16, ABPP 11) decodes right-justified: the
/// stored values `0xFFE0` and `0x0020` are 2047 and 1.
#[test]
fn nitf_nc_byte_aligned_left_justified() {
    let p = JbpRawParams {
        nbpp: 16,
        abpp: 11,
        pvtype: PixelValueType::UnsignedInt,
        imode: InterleaveMode::B,
        nbands: 1,
        pjust: PixelJustification::Left,
        block_width: 2,
        block_height: 1,
        band_separated: false,
    };
    let config = CodecConfig::new(Params::JbpRaw(p));
    let t = decode_tile(&config, &[0xFF, 0xE0, 0x00, 0x20]).unwrap();
    assert_eq!(t.shape(), [1, 1, 2]);
    assert_eq!(t.as_slice::<u16>().unwrap(), &[2047, 1]);
}

/// A bit-packed PVTYPE=SI chunk (NBPP 12) decodes sign-extended: the stored
/// fields `0x800` and `0xFFF` are −2048 and −1.
#[test]
fn nitf_nc_bit_packed_signed() {
    let p = JbpRawParams {
        nbpp: 12,
        abpp: 12,
        pvtype: PixelValueType::SignedInt,
        imode: InterleaveMode::B,
        nbands: 1,
        pjust: PixelJustification::Right,
        block_width: 2,
        block_height: 1,
        band_separated: false,
    };
    let config = CodecConfig::new(Params::JbpRaw(p));
    let t = decode_tile(&config, &[0x80, 0x0F, 0xFF]).unwrap();
    assert_eq!(t.shape(), [1, 1, 2]);
    assert_eq!(t.as_slice::<i16>().unwrap(), &[-2048, -1]);
}

/// Int16 pixels written at NBPP 12 read back with their sign, across the full
/// 12-bit signed range.
#[test]
fn nitf_nc_bit_packed_signed_round_trip() {
    let values: [i16; 8] = [-2048, -2047, -1, 0, 1, 1000, -1000, 2047];
    let config = MemoryImageConfig::new(4, 2)
        .with_block_size(4, 2)
        .with_pixel_type(PixelType::Int16)
        .with_bits_per_pixel(12)
        .with_actual_bits_per_pixel(12);
    let pixels: Vec<u8> = values.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let file = write_nitf_pixels(config, 'B', &pixels);
    let image = nitf_image(&file);
    assert_eq!(image.num_bits_per_pixel(), 12);
    let block = image.get_block(0, 0, 0, None).unwrap();
    assert_eq!(block.as_slice::<i16>().unwrap(), &values);
}

/// A byte-aligned PVTYPE=SI chunk with ABPP 12 of NBPP 16 decodes sign-extended
/// from bit 11: the stored values `0x0FFF` and `0x0800` are −1 and −2048.
#[test]
fn nitf_nc_byte_aligned_signed() {
    let p = JbpRawParams {
        nbpp: 16,
        abpp: 12,
        pvtype: PixelValueType::SignedInt,
        imode: InterleaveMode::B,
        nbands: 1,
        pjust: PixelJustification::Right,
        block_width: 2,
        block_height: 1,
        band_separated: false,
    };
    let config = CodecConfig::new(Params::JbpRaw(p));
    let t = decode_tile(&config, &[0x0F, 0xFF, 0x08, 0x00]).unwrap();
    assert_eq!(t.shape(), [1, 1, 2]);
    assert_eq!(t.as_slice::<i16>().unwrap(), &[-1, -2048]);
}

/// Int16 pixels written at NBPP 16 with ABPP 12 read back unchanged across the
/// 12-bit signed range.
#[test]
fn nitf_nc_byte_aligned_signed_round_trip() {
    let values: [i16; 8] = [-2048, -2047, -1, 0, 1, 1000, -1000, 2047];
    let config = MemoryImageConfig::new(4, 2)
        .with_block_size(4, 2)
        .with_pixel_type(PixelType::Int16)
        .with_actual_bits_per_pixel(12);
    let pixels: Vec<u8> = values.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let file = write_nitf_pixels(config, 'B', &pixels);
    let image = nitf_image(&file);
    assert_eq!(image.num_bits_per_pixel(), 16);
    assert_eq!(image.actual_bits_per_pixel(), 12);
    let block = image.get_block(0, 0, 0, None).unwrap();
    assert_eq!(block.as_slice::<i16>().unwrap(), &values);
}

// ── decode_tile == get_block: TIFF ──────────────────────────────────────────────

#[cfg(feature = "tiff")]
mod tiff {
    use super::*;
    use crate::tiff::{TIFFDatasetReader, TIFFDatasetWriter};

    const TIFF_TYPES: [PixelType; 8] = [
        PixelType::UInt8,
        PixelType::Int8,
        PixelType::UInt16,
        PixelType::Int16,
        PixelType::UInt32,
        PixelType::Int32,
        PixelType::Float32,
        PixelType::Float64,
    ];

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_tiff(
        ty: PixelType,
        [bands, rows, cols]: [u32; 3],
        tile: u32,
        compression: u16,
        planar: u16,
        predictor: u16,
        seed: u8,
    ) -> Vec<u8> {
        let config = MemoryImageConfig::new(cols, rows)
            .with_bands(bands)
            .with_block_size(tile, tile)
            .with_pixel_type(ty);
        let meta = BufferedMetadataProvider::new();
        meta.set("259", serde_json::json!(compression));
        meta.set("284", serde_json::json!(planar));
        meta.set("317", serde_json::json!(predictor));
        let mut provider = BufferedImageAssetProvider::new("image:0", config);
        provider = provider.with_metadata(Arc::new(meta));
        let len = (bands * rows * cols) as usize * ty.bytes_per_pixel();
        provider.set_full_image_bytes(&pattern(len, seed)).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.tif");
        let mut writer = TIFFDatasetWriter::new(&path).unwrap();
        writer
            .add_asset(
                "image:0",
                AssetProvider::Image(Arc::new(provider)),
                "Image",
                "codec test",
                &[crate::Role::DATA],
            )
            .unwrap();
        writer.close().unwrap();
        std::fs::read(path).unwrap()
    }

    pub(super) fn tiff_image(file: &[u8]) -> Arc<dyn ImageAssetProvider> {
        let reader = TIFFDatasetReader::from_buffer(OwnedBuffer::from_vec(file.to_vec())).unwrap();
        first_image(&reader)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        #[test]
        fn tiff_chunks_decode_like_get_block(
            ty in prop::sample::select(TIFF_TYPES.to_vec()),
            bands in 1u32..4,
            rows in 1u32..40,
            cols in 1u32..40,
            compression in prop::sample::select(vec![1u16, 5, 8, 32773]),
            planar in 1u16..3,
            predictor in 1u16..3,
            seed in any::<u8>(),
        ) {
            // The horizontal predictor applies to LZW/Deflate integer data only.
            let predictor = if matches!(compression, 5 | 8)
                && !matches!(ty, PixelType::Float32 | PixelType::Float64) { predictor } else { 1 };
            let file = write_tiff(ty, [bands, rows, cols], 16, compression, planar, predictor, seed);
            let image = tiff_image(&file);
            let index = assert_chunks_decode_like_get_block(image.as_ref(), &file);
            prop_assert_eq!(index.is_band_separated(), planar == 2);
        }
    }

    #[test]
    fn tiff_planar_and_chunky_band_axis() {
        for (planar, separated) in [(1, false), (2, true)] {
            let file = write_tiff(PixelType::UInt16, [3, 40, 24], 16, 8, planar, 2, 1);
            let image = tiff_image(&file);
            let index = assert_chunks_decode_like_get_block(image.as_ref(), &file);
            assert_eq!(index.is_band_separated(), separated);
            assert_eq!(index.len(), 3 * 2 * if separated { 3 } else { 1 });
            assert_eq!(image.codec_config().unwrap().kind(), CodecKind::Deflate);
        }
    }
}

// ── decode_tile == get_block: checked-in fixtures ────────────────────────────────

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unit")
        .join(name)
}

fn fixture_images(name: &str) -> (Vec<u8>, Vec<Arc<dyn ImageAssetProvider>>) {
    let file = std::fs::read(fixture(name)).unwrap();
    let buffer = OwnedBuffer::from_vec(file.clone());
    let reader: Box<dyn DatasetReaderImpl> = match Path::new(name).extension().unwrap().to_str() {
        Some("ntf") | Some("nsif") => Box::new(JBPDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(feature = "tiff")]
        Some("tif") => Box::new(crate::tiff::TIFFDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(feature = "jpeg2000")]
        Some("j2k") => Box::new(crate::j2k::J2KDatasetReader::from_buffer(buffer).unwrap()),
        Some("dt1") => Box::new(crate::dted::DTEDDatasetReader::from_buffer(buffer).unwrap()),
        other => panic!("no reader for {other:?}"),
    };
    let images = reader
        .get_asset_keys(Some(crate::types::AssetType::Image), None)
        .into_iter()
        .map(|k| reader.get_asset(&k).unwrap().as_image().unwrap().clone())
        .collect();
    (file, images)
}

fn check_fixture(name: &str) -> Vec<TileIndex> {
    let (file, images) = fixture_images(name);
    assert!(!images.is_empty(), "{name} has no image");
    images
        .iter()
        .map(|image| assert_chunks_decode_like_get_block(image.as_ref(), &file))
        .collect()
}

#[test]
fn fixture_nitf_nc() {
    for name in [
        "nitf21-8x8-1band-8bit-nc.ntf",
        "nsif10-8x8-1band-8bit-nc.nsif",
        "nitf21-256x256-3band-8bit-nc.ntf",
        "nitf21-8x8-2band-complex64-nc.ntf",
        "nitf21-multisegment-2img-1txt-1des.ntf",
    ] {
        for index in check_fixture(name) {
            assert!(!index.is_band_separated(), "{name}");
        }
    }
}

#[test]
fn fixture_nitf_imode_s() {
    for index in check_fixture("nitf21-20x12-3band-16bit-nc-imode-s.ntf") {
        assert!(index.is_band_separated());
        // 3x2 blocks of 8x8, 3 bands.
        assert_eq!(index.len(), 3 * 2 * 3);
    }
}

#[cfg(feature = "jpeg2000")]
#[test]
fn fixture_nitf_j2k() {
    for index in check_fixture("nitf21-64x64-3band-8bit-j2k.ntf") {
        assert!(!index.is_band_separated());
    }
}

#[cfg(feature = "jpeg")]
#[test]
fn fixture_nitf_jpeg() {
    let (_, images) = fixture_images("nitf21-64x64-3band-8bit-jpeg.ntf");
    assert_eq!(images[0].codec_config().unwrap().kind(), CodecKind::Jpeg);
    for index in check_fixture("nitf21-64x64-3band-8bit-jpeg.ntf") {
        assert!(!index.is_band_separated());
    }
}

#[cfg(feature = "jpeg2000")]
#[test]
fn fixture_j2k_tile_parts_are_fragments() {
    for name in [
        "j2k-128x128-1band-8bit-rpcl-interleaved.j2k",
        "j2k-128x128-1band-8bit-rpcl-3tileparts.j2k",
    ] {
        let index = check_fixture(name).remove(0);
        assert!(!index.is_band_separated());
        assert_eq!(index.len(), 4, "{name}: 2x2 tiles");
        for (key, location) in index.iter() {
            assert_eq!(
                location.ranges().len(),
                3,
                "{name}: {key:?} has 3 tile-parts"
            );
            assert!(matches!(location, ChunkLocation::Fragments(_)));
        }
    }
    // Interleaved: a tile's parts are not adjacent in the file.
    let index = check_fixture("j2k-128x128-1band-8bit-rpcl-interleaved.j2k").remove(0);
    let parts = index.get(ChunkKey::new(0, 0)).unwrap().ranges();
    assert!(parts.windows(2).any(|w| w[0].end != w[1].start));
}

#[cfg(feature = "tiff")]
#[test]
fn fixture_tiff() {
    let index = check_fixture("tiff-256x256-1band-8bit-tiled-deflate.tif").remove(0);
    assert!(!index.is_band_separated());
    let index = check_fixture("tiff-40x24-3band-8bit-planar-deflate.tif").remove(0);
    assert!(index.is_band_separated());
    assert_eq!(index.len(), 3 * 2 * 3);
}

#[test]
fn fixture_dted() {
    let index = check_fixture("dted-16x16-1band-int16.dt1").remove(0);
    assert_eq!(index.len(), 1);
    assert!(!index.is_band_separated());
}

// ── Providers without an index ───────────────────────────────────────────────────

#[test]
fn buffered_provider_has_no_index() {
    let image = BufferedImageAssetProvider::new("image:0", MemoryImageConfig::new(4, 4));
    assert!(image.tile_index().is_none());
    assert!(image.codec_config().is_none());
}
