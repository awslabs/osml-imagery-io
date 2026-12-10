//! Read-modify-write round trip over `DlTensor` blocks, across formats.
//!
//! For each case: write a synthetic image, read it back, pull every block with
//! `get_block`, mutate some in place, hand them to a `BufferedImageAssetProvider`
//! (sourced from the reader, so untouched blocks delegate) with `set_block`, write that,
//! read it back, and compare against the expected pixels. Band subsets are checked
//! against the full block on both the reader and the buffered provider.
//!
//! Formats and pixel types: NITF (IC=NC, IMODE B/P/S/R) covers every `PixelType`,
//! including `Complex64`; TIFF covers every type but `Complex64` (the TIFF reader
//! does not map `SampleFormat = 6`); PNG covers `UInt8`/`UInt16`. Lossy codecs (JPEG,
//! lossy J2K) cannot round-trip exactly and are not exercised here.

use std::path::Path;
use std::sync::Arc;

use proptest::prelude::*;

use crate::assembly::reassemble_full_image;
use crate::buffered::{BufferedImageAssetProvider, BufferedMetadataProvider, MemoryImageConfig};
use crate::error::CodecError;
use crate::jbp::{JBPDatasetReader, JBPDatasetWriter, NitfFormat};
use crate::owned_buffer::OwnedBuffer;
use crate::png::{PNGDatasetReader, PNGDatasetWriter};
use crate::tensor::DlTensor;
use crate::traits::{
    AssetMetadata, AssetProvider, DatasetReaderImpl, DatasetWriterImpl, ImageAssetProvider,
};
use crate::types::PixelType;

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

#[derive(Clone, Copy, Debug)]
enum Fmt {
    Nitf(char),
    #[cfg_attr(not(feature = "libtiff"), allow(dead_code))]
    Tiff,
    Png,
}

impl Fmt {
    fn supports(self, ty: PixelType, bands: u32) -> bool {
        match self {
            Fmt::Nitf(_) => true,
            Fmt::Tiff => cfg!(feature = "libtiff") && ty != PixelType::Complex64,
            Fmt::Png => matches!(ty, PixelType::UInt8 | PixelType::UInt16) && bands != 2,
        }
    }
}

/// Deterministic, type-agnostic test bytes.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[1] ^ seed)
        .collect()
}

fn mutate(bytes: &mut [u8]) {
    for b in bytes {
        *b = b.wrapping_add(17);
    }
}

fn write(fmt: Fmt, path: &Path, provider: Arc<dyn ImageAssetProvider>) -> Result<(), CodecError> {
    let mut writer: Box<dyn DatasetWriterImpl> = match fmt {
        Fmt::Nitf(_) => Box::new(JBPDatasetWriter::new(path, NitfFormat::Nitf21)?),
        #[cfg(feature = "libtiff")]
        Fmt::Tiff => Box::new(crate::tiff::TIFFDatasetWriter::new(path)?),
        #[cfg(not(feature = "libtiff"))]
        Fmt::Tiff => unreachable!("filtered by Fmt::supports"),
        Fmt::Png => Box::new(PNGDatasetWriter::new(path)?),
    };
    writer.add_asset(
        "image:0",
        AssetProvider::Image(provider),
        "Image",
        "round trip",
        &[crate::Role::DATA],
    )?;
    writer.close()
}

fn read(fmt: Fmt, path: &Path) -> Arc<dyn ImageAssetProvider> {
    let buffer = OwnedBuffer::from_vec(std::fs::read(path).unwrap());
    let reader: Box<dyn DatasetReaderImpl> = match fmt {
        Fmt::Nitf(_) => Box::new(JBPDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(feature = "libtiff")]
        Fmt::Tiff => Box::new(crate::tiff::TIFFDatasetReader::from_buffer(buffer).unwrap()),
        #[cfg(not(feature = "libtiff"))]
        Fmt::Tiff => unreachable!(),
        Fmt::Png => Box::new(PNGDatasetReader::from_buffer(buffer).unwrap()),
    };
    let key = reader
        .get_asset_keys(None, None)
        .into_iter()
        .next()
        .unwrap();
    reader.get_asset(&key).unwrap().as_image().unwrap().clone()
}

fn source_provider(
    fmt: Fmt,
    ty: PixelType,
    [bands, rows, cols]: [u32; 3],
    block: u32,
    data: &[u8],
) -> BufferedImageAssetProvider {
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(block, block)
        .with_pixel_type(ty);
    let mut provider = BufferedImageAssetProvider::new("image:0", config);
    if let Fmt::Nitf(imode) = fmt {
        let meta = BufferedMetadataProvider::new();
        meta.set("IC", serde_json::json!("NC"));
        meta.set("IMODE", serde_json::json!(imode.to_string()));
        provider = provider.with_metadata(Arc::new(meta));
    }
    provider.set_full_image_bytes(data).unwrap();
    provider
}

/// Checks the read-back image's bytes and band subsets of one block.
fn check_image(image: &dyn ImageAssetProvider, ty: PixelType, expected: &[u8], band_pick: &[u32]) {
    assert_eq!(image.pixel_value_type(), ty);
    let full = reassemble_full_image(image).unwrap();
    assert_eq!(full.pixel_type(), Some(ty));
    assert!(
        full.as_bytes().unwrap() == expected,
        "pixels differ after round trip"
    );

    let all = image.get_block(0, 0, 0, None).unwrap();
    let subset = image.get_block(0, 0, 0, Some(band_pick)).unwrap();
    assert_band_subset(&all, &subset, band_pick);
}

fn assert_band_subset(all: &DlTensor, subset: &DlTensor, bands: &[u32]) {
    let [_, rows, cols] = all.shape();
    assert_eq!(subset.shape(), [bands.len(), rows, cols]);
    assert_eq!(subset.dtype(), all.dtype());
    assert!(!subset.is_read_only());
    let band_bytes = rows * cols * all.pixel_type().unwrap().bytes_per_pixel();
    let src = all.as_bytes().unwrap();
    for (out, &b) in subset.as_bytes().unwrap().chunks(band_bytes).zip(bands) {
        let start = b as usize * band_bytes;
        assert!(out == &src[start..start + band_bytes], "band {b} mismatch");
    }
}

fn round_trip(fmt: Fmt, ty: PixelType, shape: [u32; 3], block: u32, modify_mask: u64, seed: u8) {
    let [bands, rows, cols] = shape;
    let bpp = ty.bytes_per_pixel();
    let band_bytes = (rows * cols) as usize * bpp;
    let original = pattern(bands as usize * band_bytes, seed);
    let band_pick: Vec<u32> = (0..bands).rev().collect();

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");

    // 1. Write the source image and read it back.
    let source = Arc::new(source_provider(fmt, ty, shape, block, &original));
    write(fmt, &first, source.clone()).unwrap();
    let src = read(fmt, &first);
    check_image(src.as_ref(), ty, &original, &band_pick);

    // 2. get_block → mutate → set_block for a subset of the reader's blocks.
    let (grid_rows, grid_cols) = src.block_grid_size();
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(
            src.num_pixels_per_block_horizontal(),
            src.num_pixels_per_block_vertical(),
        )
        .with_pixel_type(ty);
    let dst = BufferedImageAssetProvider::new("image:0", config)
        .with_metadata(AssetMetadata::metadata(source.as_ref()))
        .with_source(src.clone());
    let mut expected = original.clone();
    let (bw, bh) = (
        src.num_pixels_per_block_horizontal() as usize,
        src.num_pixels_per_block_vertical() as usize,
    );
    for r in 0..grid_rows {
        for c in 0..grid_cols {
            let index = r * grid_cols + c;
            if modify_mask & (1 << (index % 64)) == 0 {
                continue;
            }
            let mut t = src.get_block(r, c, 0, None).unwrap();
            let [tb, tr, tc] = t.shape();
            assert_eq!(tb, bands as usize);
            // True-size edge blocks.
            assert_eq!(tr, bh.min(rows as usize - r as usize * bh));
            assert_eq!(tc, bw.min(cols as usize - c as usize * bw));
            mutate(t.as_mut_bytes().unwrap());
            // Mirror the change into the expected full image.
            let block_bytes = t.as_bytes().unwrap();
            for b in 0..tb {
                for row in 0..tr {
                    let y = r as usize * bh + row;
                    let x = c as usize * bw;
                    let dst_off = b * band_bytes + (y * cols as usize + x) * bpp;
                    let src_off = (b * tr * tc + row * tc) * bpp;
                    expected[dst_off..dst_off + tc * bpp]
                        .copy_from_slice(&block_bytes[src_off..src_off + tc * bpp]);
                }
            }
            dst.set_block(r, c, t).unwrap();
        }
    }
    let subset = dst.get_block(0, 0, 0, Some(&band_pick)).unwrap();
    assert_band_subset(&dst.get_block(0, 0, 0, None).unwrap(), &subset, &band_pick);

    // 3. Write the modified image and read it back.
    write(fmt, &second, Arc::new(dst)).unwrap();
    let out = read(fmt, &second);
    check_image(out.as_ref(), ty, &expected, &band_pick);
}

fn fmt_strategy() -> impl Strategy<Value = Fmt> {
    prop_oneof![
        prop::sample::select(vec!['B', 'P', 'S', 'R']).prop_map(Fmt::Nitf),
        Just(Fmt::Tiff),
        Just(Fmt::Png),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn read_modify_write_round_trip(
        fmt in fmt_strategy(),
        ty in prop::sample::select(ALL_TYPES.to_vec()),
        bands in 1u32..=3,
        rows in 9u32..=40,
        cols in 9u32..=40,
        block in prop::sample::select(vec![8u32, 16]),
        modify_mask in any::<u64>(),
        seed in any::<u8>(),
    ) {
        prop_assume!(fmt.supports(ty, bands));
        round_trip(fmt, ty, [bands, rows, cols], block, modify_mask, seed);
    }
}

/// Every `PixelType` through NITF, every IMODE, deterministically (the property test
/// samples; this pins full coverage).
#[test]
fn nitf_every_pixel_type_every_imode() {
    for ty in ALL_TYPES {
        for imode in ['B', 'P', 'S', 'R'] {
            round_trip(Fmt::Nitf(imode), ty, [2, 19, 21], 8, u64::MAX >> 1, 7);
        }
    }
}

#[cfg(feature = "libtiff")]
#[test]
fn tiff_every_supported_pixel_type() {
    for ty in ALL_TYPES.into_iter().filter(|&t| t != PixelType::Complex64) {
        round_trip(Fmt::Tiff, ty, [3, 37, 35], 16, 0b1011, 3);
    }
}

#[test]
fn png_every_supported_pixel_type() {
    for ty in [PixelType::UInt8, PixelType::UInt16] {
        round_trip(Fmt::Png, ty, [3, 17, 23], 8, 1, 11);
    }
}

/// `PVTYPE = C` on disk is a big-endian `f32` pair per pixel, real then imaginary
/// (MIL-STD-2500C Table A-3, PVTYPE), in every IMODE; reading it back yields the same
/// native `Complex64` values. A symmetric swap bug would survive the round trip above,
/// so this checks the file bytes directly.
#[test]
fn nitf_complex64_on_disk_layout() {
    let (bands, rows, cols) = (2u32, 8u32, 8u32);
    let n = (rows * cols) as usize;
    // values[band][pixel] = (re, im)
    let value = |b: usize, p: usize| (b as f32 * 100.0 + p as f32, -(p as f32) - 0.5);
    let mut native = Vec::new();
    for b in 0..bands as usize {
        for p in 0..n {
            let (re, im) = value(b, p);
            native.extend_from_slice(&re.to_ne_bytes());
            native.extend_from_slice(&im.to_ne_bytes());
        }
    }
    let be_pixel = |b: usize, p: usize| {
        let (re, im) = value(b, p);
        let mut px = re.to_be_bytes().to_vec();
        px.extend_from_slice(&im.to_be_bytes());
        px
    };

    for imode in ['B', 'P', 'S', 'R'] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("complex.ntf");
        let provider = source_provider(
            Fmt::Nitf(imode),
            PixelType::Complex64,
            [bands, rows, cols],
            8, // one block: on-disk order is the IMODE's alone
            &native,
        );
        write(Fmt::Nitf(imode), &path, Arc::new(provider)).unwrap();

        let file = std::fs::read(&path).unwrap();
        let data = &file[file.len() - native.len()..];
        let mut expected = Vec::new();
        match imode {
            // Band sequential (one block, so B and S coincide).
            'B' | 'S' => (0..bands as usize)
                .for_each(|b| (0..n).for_each(|p| expected.extend(be_pixel(b, p)))),
            // Pixel interleaved.
            'P' => (0..n)
                .for_each(|p| (0..bands as usize).for_each(|b| expected.extend(be_pixel(b, p)))),
            // Row interleaved.
            _ => (0..rows as usize).for_each(|r| {
                (0..bands as usize).for_each(|b| {
                    (0..cols as usize)
                        .for_each(|c| expected.extend(be_pixel(b, r * cols as usize + c)))
                })
            }),
        }
        assert!(
            data == expected.as_slice(),
            "IMODE {imode}: on-disk complex layout"
        );

        let image = read(Fmt::Nitf(imode), &path);
        let t = image.get_block(0, 0, 0, None).unwrap();
        assert_eq!(t.pixel_type(), Some(PixelType::Complex64));
        assert_eq!(t.shape(), [2, 8, 8]);
        let px = t.as_slice::<[f32; 2]>().unwrap();
        let (re, im) = value(1, 5);
        assert_eq!(px[n + 5], [re, im], "IMODE {imode}: decoded value");
    }
}

/// The §4.4 read-modify-write example, through the public newtypes only:
/// `DatasetReader` → `into_image` → `from_provider` → `set_block` →
/// `DatasetWriter::add_asset([Role::DATA])` → consuming `close`.
#[test]
fn public_read_modify_write_through_newtypes() {
    use crate::{DatasetReader, DatasetWriter, Role};

    let open = |path: &Path| -> DatasetReader {
        let buffer = OwnedBuffer::from_vec(std::fs::read(path).unwrap());
        JBPDatasetReader::from_buffer(buffer).unwrap().into()
    };
    let input =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("data/unit/nitf21-8x8-1band-8bit-nc.ntf");
    let reader = open(&input);
    let key = reader.get_asset_keys(None, Some(&[Role::DATA])).remove(0);
    let src = reader.get_asset(&key).unwrap().into_image().unwrap();
    let dst = BufferedImageAssetProvider::from_provider(&key, src.clone()).unwrap();
    assert_eq!(dst.block_grid_size(), src.block_grid_size());

    let mut t = src.get_block(0, 0, 0, None).unwrap();
    let before = t.as_bytes().unwrap().to_vec();
    mutate(t.as_mut_bytes().unwrap());
    let expected = t.as_bytes().unwrap().to_vec();
    dst.set_block(0, 0, t).unwrap();
    reader.close().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.ntf");
    let mut w: DatasetWriter = JBPDatasetWriter::new(&out, NitfFormat::Nitf21)
        .unwrap()
        .into();
    w.add_asset(&key, dst.into(), "Title", "Description", [Role::DATA])
        .unwrap();
    // A format writer that owns its file has no sinks to report.
    assert!(w.close().unwrap().is_empty());

    let back = open(&out).get_asset(&key).unwrap().into_image().unwrap();
    let got = back.get_block(0, 0, 0, None).unwrap();
    assert_eq!(got.as_bytes().unwrap(), &expected[..]);
    assert_ne!(expected, before);
}
