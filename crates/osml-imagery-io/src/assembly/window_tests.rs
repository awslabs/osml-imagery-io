//! `ImageAssetProvider::read_window` (the default, block-assembling implementation).
//!
//! The property tests compare `read_window` with a per-pixel reference: a synthetic
//! provider whose every pixel value is a known function of `(band, level, x, y)`, with
//! configurable levels, block grids, and missing blocks. The fixture tests compare it
//! with a naive per-pixel assembly from `get_block` over real decoders.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use proptest::prelude::*;

use super::pad_pixel_bytes;
use super::tile_assembler::LevelGeometry;
use crate::error::CodecError;
use crate::jbp::JBPDatasetReader;
use crate::owned_buffer::OwnedBuffer;
use crate::tensor::DlTensor;
use crate::traits::asset::AssetMetadata;
use crate::traits::metadata::MetadataProvider;
use crate::traits::{DatasetReaderImpl, ImageAssetProvider};
use crate::types::PixelType;
use crate::window::Window;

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

// ── Synthetic provider ──────────────────────────────────────────────────────────

struct NoMetadata;
impl MetadataProvider for NoMetadata {
    fn raw(&self) -> &[u8] {
        &[]
    }
    fn entries(&self, _: Option<&str>) -> HashMap<String, serde_json::Value> {
        HashMap::new()
    }
}

/// A provider whose pixels are `value(band, level, x, y)`, with true-size edge blocks
/// at every level (dimensions halved per level, rounding up). `get_block` on a
/// missing block is an error, so a read that ignores `has_block` fails loudly.
#[derive(Debug, Clone)]
struct Synthetic {
    width: u32,
    height: u32,
    block_width: u32,
    block_height: u32,
    bands: u32,
    levels: u32,
    ty: PixelType,
    pad: f64,
    missing: HashSet<(u32, u32)>,
}

fn value(band: u32, level: u32, x: u64, y: u64) -> f64 {
    ((u64::from(band) * 7 + u64::from(level) * 13 + y * 31 + x) % 97 + 1) as f64
}

impl AssetMetadata for Synthetic {
    fn key(&self) -> &str {
        "synthetic"
    }
    fn title(&self) -> &str {
        ""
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
    fn metadata(&self) -> Arc<dyn MetadataProvider> {
        Arc::new(NoMetadata)
    }
    fn raw_asset(&self) -> crate::Result<bytes::Bytes> {
        Ok(bytes::Bytes::new())
    }
}

impl ImageAssetProvider for Synthetic {
    fn has_block(&self, row: u32, col: u32, level: u32) -> crate::Result<bool> {
        let (rows, cols) = self.block_grid_size();
        Ok(level < self.levels && row < rows && col < cols && !self.missing.contains(&(row, col)))
    }

    fn get_block(
        &self,
        row: u32,
        col: u32,
        level: u32,
        bands: Option<&[u32]>,
    ) -> crate::Result<DlTensor> {
        if !self.has_block(row, col, level)? {
            return Err(CodecError::InvalidBlockCoordinates(row, col, level).into());
        }
        let g = LevelGeometry::of(self, level);
        let x0 = u64::from(col) * g.block_width;
        let y0 = u64::from(row) * g.block_height;
        let w = g.block_width.min(g.width - x0);
        let h = g.block_height.min(g.height - y0);
        let bands = crate::tensor::resolve_bands(bands, self.bands)?;
        let mut data = Vec::new();
        for &b in &bands {
            for y in y0..y0 + h {
                for x in x0..x0 + w {
                    data.extend(pad_pixel_bytes(value(b, level, x, y), self.ty));
                }
            }
        }
        DlTensor::block_from_bytes([bands.len() as u32, h as u32, w as u32], self.ty, &data)
    }

    fn num_resolution_levels(&self) -> u32 {
        self.levels
    }
    fn num_bands(&self) -> u32 {
        self.bands
    }
    fn num_rows(&self) -> u32 {
        self.height
    }
    fn num_columns(&self) -> u32 {
        self.width
    }
    fn num_pixels_per_block_horizontal(&self) -> u32 {
        self.block_width
    }
    fn num_pixels_per_block_vertical(&self) -> u32 {
        self.block_height
    }
    fn num_bits_per_pixel(&self) -> u32 {
        self.ty.bytes_per_pixel() as u32 * 8
    }
    fn actual_bits_per_pixel(&self) -> u32 {
        self.num_bits_per_pixel()
    }
    fn pixel_value_type(&self) -> PixelType {
        self.ty
    }
    fn pad_pixel_value(&self) -> f64 {
        self.pad
    }
}

/// The expected window, pixel by pixel, from the synthetic provider's formula.
fn expected(p: &Synthetic, window: Window, level: u32, bands: &[u32], fill: f64) -> Vec<u8> {
    let g = LevelGeometry::of(p, level);
    let mut out = Vec::new();
    for &b in bands {
        for y in u64::from(window.y)..u64::from(window.y) + u64::from(window.height) {
            for x in u64::from(window.x)..u64::from(window.x) + u64::from(window.width) {
                let block = ((y / g.block_height) as u32, (x / g.block_width) as u32);
                let inside = x < g.width && y < g.height;
                let v = if inside && !p.missing.contains(&block) {
                    value(b, level, x, y)
                } else {
                    fill
                };
                out.extend(pad_pixel_bytes(v, p.ty));
            }
        }
    }
    out
}

/// The window assembled naively from `get_block`, one pixel at a time: for each
/// pixel, the block containing it (halved geometry) supplies it if `has_block` and
/// the pixel falls inside the returned block, else the fill.
fn naive_from_blocks(
    p: &dyn ImageAssetProvider,
    window: Window,
    level: u32,
    bands: Option<&[u32]>,
    fill: f64,
) -> Vec<u8> {
    let g = LevelGeometry::of(p, level);
    let ty = p.pixel_value_type();
    let bpp = ty.bytes_per_pixel();
    let band_list = crate::tensor::resolve_bands(bands, p.num_bands()).unwrap();
    let mut cache: HashMap<(u32, u32), Option<DlTensor>> = HashMap::new();
    let fill = pad_pixel_bytes(fill, ty);
    let mut out = Vec::new();
    for bi in 0..band_list.len() {
        for y in u64::from(window.y)..u64::from(window.y) + u64::from(window.height) {
            for x in u64::from(window.x)..u64::from(window.x) + u64::from(window.width) {
                let (r, c) = ((y / g.block_height) as u32, (x / g.block_width) as u32);
                let px = if x < g.width && y < g.height && r < g.grid_rows && c < g.grid_cols {
                    let block = cache.entry((r, c)).or_insert_with(|| {
                        p.has_block(r, c, level)
                            .unwrap()
                            .then(|| p.get_block(r, c, level, bands).unwrap())
                    });
                    block.as_ref().and_then(|t| {
                        let [_, rows, cols] = t.shape();
                        let (ly, lx) = (
                            (y - u64::from(r) * g.block_height) as usize,
                            (x - u64::from(c) * g.block_width) as usize,
                        );
                        (ly < rows && lx < cols).then(|| {
                            let i = ((bi * rows + ly) * cols + lx) * bpp;
                            t.as_bytes().unwrap()[i..i + bpp].to_vec()
                        })
                    })
                } else {
                    None
                };
                out.extend(px.unwrap_or_else(|| fill.clone()));
            }
        }
    }
    out
}

fn check_tensor(t: &DlTensor, bands: usize, window: Window, ty: PixelType) {
    assert_eq!(
        t.shape(),
        [bands, window.height as usize, window.width as usize]
    );
    assert_eq!(t.pixel_type(), Some(ty));
    assert!(!t.is_read_only());
    assert_eq!(
        t.as_bytes().unwrap().as_ptr() as usize % crate::tensor::BUFFER_ALIGN,
        0
    );
}

// ── Property tests ──────────────────────────────────────────────────────────────

fn synthetic() -> impl Strategy<Value = Synthetic> {
    (
        1u32..70,
        1u32..70,
        prop_oneof![Just(0u32), 1u32..20, Just(8), Just(16), Just(32)],
        prop_oneof![Just(0u32), 1u32..20, Just(8), Just(16), Just(32)],
        1u32..4,
        1u32..4,
        prop::sample::select(ALL_TYPES.to_vec()),
        prop_oneof![Just(0.0), -3.0f64..300.0],
        prop::collection::hash_set((0u32..8, 0u32..8), 0..6),
    )
        .prop_map(
            |(width, height, bw, bh, bands, levels, ty, pad, missing)| Synthetic {
                width,
                height,
                block_width: bw,
                block_height: bh,
                bands,
                levels,
                ty,
                pad,
                missing,
            },
        )
}

fn case() -> impl Strategy<Value = (Synthetic, Window, u32, Option<Vec<u32>>, Option<f64>)> {
    synthetic().prop_flat_map(|p| {
        let bands = prop_oneof![
            Just(None),
            prop::collection::vec(0..p.bands, 1..5).prop_map(Some),
        ];
        (
            Just(p.clone()),
            (0u32..90, 0u32..90, 1u32..90, 1u32..90)
                .prop_map(|(x, y, w, h)| Window::new(x, y, w, h)),
            0..p.levels,
            bands,
            prop_oneof![Just(None), (-5.0f64..500.0).prop_map(Some)],
        )
    })
}

proptest! {
    #[test]
    fn read_window_matches_per_pixel_reference(
        (p, window, level, bands, fill) in case()
    ) {
        let t = p.read_window(window, level, bands.as_deref(), fill).unwrap();
        let band_list: Vec<u32> = bands.clone().unwrap_or_else(|| (0..p.bands).collect());
        check_tensor(&t, band_list.len(), window, p.ty);
        let fill = fill.unwrap_or(p.pad);
        prop_assert_eq!(t.as_bytes().unwrap(), &expected(&p, window, level, &band_list, fill)[..]);
        prop_assert_eq!(
            t.as_bytes().unwrap(),
            &naive_from_blocks(&p, window, level, bands.as_deref(), fill)[..]
        );
    }
}

// ── Deterministic edge cases ────────────────────────────────────────────────────

fn simple(ty: PixelType) -> Synthetic {
    Synthetic {
        width: 10,
        height: 7,
        block_width: 4,
        block_height: 3,
        bands: 2,
        levels: 2,
        ty,
        pad: 9.0,
        missing: HashSet::new(),
    }
}

#[test]
fn zero_size_window_is_invalid_input() {
    let p = simple(PixelType::UInt8);
    for w in [Window::new(0, 0, 0, 3), Window::new(0, 0, 3, 0)] {
        let err = CodecError::from(p.read_window(w, 0, None, None).unwrap_err());
        assert!(matches!(err, CodecError::InvalidInput(_)), "{err:?}");
    }
}

#[test]
fn invalid_level_and_bands_are_rejected() {
    let p = simple(PixelType::UInt8);
    let w = Window::new(0, 0, 2, 2);
    assert!(matches!(
        p.read_window(w, 2, None, None).map_err(CodecError::from),
        Err(CodecError::InvalidResolutionLevelRange {
            requested: 2,
            available: 2,
            max_valid: 1
        })
    ));
    assert!(matches!(
        p.read_window(w, 0, Some(&[]), None)
            .map_err(CodecError::from),
        Err(CodecError::InvalidInput(_))
    ));
    assert!(matches!(
        p.read_window(w, 0, Some(&[2]), None)
            .map_err(CodecError::from),
        Err(CodecError::InvalidInput(_))
    ));
}

#[test]
fn window_outside_image_is_all_fill_without_reading() {
    let mut p = simple(PixelType::UInt16);
    // Every block missing: get_block would fail if called.
    p.missing = (0..3).flat_map(|r| (0..3).map(move |c| (r, c))).collect();
    let t = p
        .read_window(Window::new(50, 50, 3, 2), 0, None, None)
        .unwrap();
    assert_eq!(t.as_slice::<u16>().unwrap(), &[9; 12]);
    let t = p
        .read_window(Window::new(0, 0, 3, 2), 0, None, Some(4.0))
        .unwrap();
    assert_eq!(t.as_slice::<u16>().unwrap(), &[4; 12]);
}

#[test]
fn window_past_edge_fills_outside_pixels() {
    let p = simple(PixelType::UInt8);
    // x 8..12 straddles the right edge (width 10); y 5..8 the bottom (height 7).
    let t = p
        .read_window(Window::new(8, 5, 4, 3), 0, Some(&[1]), Some(0.0))
        .unwrap();
    let v = |x, y| value(1, 0, x, y) as u8;
    #[rustfmt::skip]
    let want = [
        v(8, 5), v(9, 5), 0, 0,
        v(8, 6), v(9, 6), 0, 0,
        0,       0,       0, 0,
    ];
    assert_eq!(t.as_slice::<u8>().unwrap(), &want);
}

#[test]
fn complex64_fill_applies_to_both_components() {
    let mut p = simple(PixelType::Complex64);
    p.missing.insert((0, 0));
    let t = p
        .read_window(Window::new(0, 0, 1, 1), 0, Some(&[0]), Some(2.5))
        .unwrap();
    assert_eq!(t.as_slice::<[f32; 2]>().unwrap(), &[[2.5, 2.5]]);
}

#[test]
fn reduced_level_window_covers_halved_image() {
    let p = simple(PixelType::UInt8);
    // Level 1 of 10x7 is 5x4; blocks are 2x2 (4x3 halved, rounded up).
    let t = p
        .read_window(Window::new(0, 0, 5, 4), 1, Some(&[0]), Some(0.0))
        .unwrap();
    let want: Vec<u8> = (0..4u64)
        .flat_map(|y| (0..5u64).map(move |x| value(0, 1, x, y) as u8))
        .collect();
    assert_eq!(t.as_slice::<u8>().unwrap(), &want[..]);
}

#[test]
fn tile_assembler_shares_the_window_routine_for_unblocked_sources() {
    // A block size of 0 (one block covering the image) used to divide by zero in the
    // assembler; the shared routine treats it as the whole image.
    let mut p = simple(PixelType::UInt8);
    p.block_width = 0;
    p.block_height = 0;
    let assembler = super::TileAssembler::new(&p, 4, 4);
    let tile = assembler.get_output_tile(1, 2).unwrap();
    assert_eq!(tile.shape(), [2, 3, 2]);
    let window = p
        .read_window(Window::new(8, 4, 2, 3), 0, None, None)
        .unwrap();
    assert_eq!(tile.as_bytes().unwrap(), window.as_bytes().unwrap());
}

// ── Real decoders ───────────────────────────────────────────────────────────────

fn fixture_images(name: &str) -> Vec<Arc<dyn ImageAssetProvider>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unit")
        .join(name);
    let buffer = OwnedBuffer::from_vec(std::fs::read(path).unwrap());
    let reader: Box<dyn DatasetReaderImpl> = match Path::new(name).extension().unwrap().to_str() {
        Some("ntf") => Box::new(JBPDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(feature = "tiff")]
        Some("tif") => Box::new(crate::tiff::TIFFDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(feature = "jpeg2000")]
        Some("j2k") => Box::new(crate::j2k::J2KDatasetReader::from_buffer(buffer).unwrap()),
        other => panic!("no reader for {other:?}"),
    };
    reader
        .get_asset_keys(Some(crate::types::AssetType::Image), None)
        .into_iter()
        .map(|k| reader.get_asset(&k).unwrap().as_image().unwrap().clone())
        .collect()
}

/// Deterministic pseudo-random windows (some past the edge) over a `w`x`h` level.
fn windows(w: u32, h: u32, seed: u64) -> Vec<Window> {
    let mut s = seed;
    let mut next = |m: u32| {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((s >> 33) % u64::from(m.max(1))) as u32
    };
    let mut out = vec![Window::new(0, 0, w, h), Window::new(0, 0, w + 3, h + 2)];
    for _ in 0..12 {
        let (x, y) = (next(w + 4), next(h + 4));
        out.push(Window::new(x, y, next(w) + 1, next(h) + 1));
    }
    out
}

fn check_fixture(name: &str, min_blocks: u32) {
    let images = fixture_images(name);
    assert!(!images.is_empty(), "{name}");
    for image in images {
        let (rows, cols) = image.block_grid_size();
        assert!(rows * cols >= min_blocks, "{name}: {rows}x{cols} blocks");
        let nb = image.num_bands();
        let band_sets: Vec<Option<Vec<u32>>> =
            vec![None, Some(vec![nb - 1]), Some((0..nb).rev().collect())];
        for level in 0..image.num_resolution_levels() {
            let g = LevelGeometry::of(image.as_ref(), level);
            for (i, window) in windows(g.width as u32, g.height as u32, u64::from(level))
                .into_iter()
                .enumerate()
            {
                let bands = band_sets[i % band_sets.len()].as_deref();
                let fill = if i % 2 == 0 { None } else { Some(3.0) };
                let t = image.read_window(window, level, bands, fill).unwrap();
                let nbands = bands.map_or(nb as usize, <[u32]>::len);
                check_tensor(&t, nbands, window, image.pixel_value_type());
                let want = naive_from_blocks(
                    image.as_ref(),
                    window,
                    level,
                    bands,
                    fill.unwrap_or(image.pad_pixel_value()),
                );
                assert!(
                    t.as_bytes().unwrap() == &want[..],
                    "{name} level {level} {window:?} bands {bands:?}"
                );
            }
        }
    }
}

#[test]
fn fixture_nitf_read_window() {
    check_fixture("nitf21-256x256-3band-8bit-nc.ntf", 1);
    check_fixture("nitf21-20x12-3band-16bit-nc-imode-s.ntf", 2);
    check_fixture("nitf21-8x8-2band-complex64-nc.ntf", 1);
}

#[cfg(feature = "jpeg")]
#[test]
fn fixture_nitf_jpeg_read_window() {
    check_fixture("nitf21-64x64-3band-8bit-jpeg.ntf", 1);
}

#[cfg(feature = "jpeg2000")]
#[test]
fn fixture_j2k_read_window_across_levels() {
    check_fixture("nitf21-64x64-3band-8bit-j2k.ntf", 1);
    check_fixture("j2k-128x128-1band-8bit-rpcl-interleaved.j2k", 4);
}

#[cfg(feature = "tiff")]
#[test]
fn fixture_tiff_read_window() {
    check_fixture("tiff-256x256-1band-8bit-tiled-deflate.tif", 4);
    check_fixture("tiff-40x24-3band-8bit-planar-deflate.tif", 2);
}

/// A full-level window over a real multi-level J2K equals each block placed at its
/// halved grid origin: the geometry `read_window` assumes matches the decoder's.
#[cfg(feature = "jpeg2000")]
#[test]
fn j2k_level_geometry_matches_decoder() {
    for name in [
        "j2k-128x128-1band-8bit-rpcl-interleaved.j2k",
        "nitf21-64x64-3band-8bit-j2k.ntf",
    ] {
        for image in fixture_images(name) {
            for level in 0..image.num_resolution_levels() {
                let g = LevelGeometry::of(image.as_ref(), level);
                let mut covered = 0u64;
                for r in 0..g.grid_rows {
                    for c in 0..g.grid_cols {
                        let [_, rows, cols] = image.get_block(r, c, level, None).unwrap().shape();
                        let x0 = u64::from(c) * g.block_width;
                        let y0 = u64::from(r) * g.block_height;
                        assert_eq!(
                            cols as u64,
                            g.block_width.min(g.width - x0),
                            "{name} L{level}"
                        );
                        assert_eq!(
                            rows as u64,
                            g.block_height.min(g.height - y0),
                            "{name} L{level}"
                        );
                        covered += (rows * cols) as u64;
                    }
                }
                assert_eq!(covered, g.width * g.height, "{name} level {level}");
            }
        }
    }
}
