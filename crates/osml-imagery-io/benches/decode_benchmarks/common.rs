//! Shared constants and helpers for the decode benchmarks.
//!
//! Every benchmark goes through the public API: build an in-memory image,
//! write it with [`create`], reopen the bytes with [`open`], and time
//! `get_block` on the reopened image.

use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, Throughput};
use osml_imagery_io::{
    create, open, AssetProvider, AssetType, BufferedImageAssetProvider, BufferedMetadataProvider,
    ByteSink, ByteSource, DlTensor, Format, ImageAssetProvider, MemoryImageConfig, PixelType, Role,
    SinkOutput, Window,
};
use serde_json::Value;

/// Number of rows in the standard benchmark image.
pub const NROWS: u32 = 2048;
/// Number of columns in the standard benchmark image.
pub const NCOLS: u32 = 2048;
/// Number of bands in the standard benchmark image.
pub const NBANDS: u32 = 3;
/// Total uncompressed data size in bytes: 2048 × 2048 × 3 = 12,582,912.
pub const DATA_SIZE: usize = (NROWS as usize) * (NCOLS as usize) * (NBANDS as usize);
/// Criterion sample size for all benchmark groups.
pub const SAMPLE_SIZE: usize = 20;

/// Deterministic, non-trivial synthetic pixel bytes.
///
/// Avoids all-zero or constant data so compression codecs and interleave
/// kernels do real work.
pub fn generate_synthetic_pixels(size: usize) -> Vec<u8> {
    (0..size)
        .map(|i| {
            let x = (i % 2048) as u8;
            let y = (i / 2048) as u8;
            x.wrapping_mul(7)
                .wrapping_add(y.wrapping_mul(13))
                .wrapping_add(42)
        })
        .collect()
}

/// A single-block in-memory image filled with `pixels` (band-sequential,
/// native byte order), carrying `hints` as its asset metadata.
pub fn single_block_image(
    shape: [u32; 3],
    pixel_type: PixelType,
    pixels: &[u8],
    hints: &[(&str, Value)],
) -> BufferedImageAssetProvider {
    let [_, rows, cols] = shape;
    blocked_image(shape, [cols, rows], pixel_type, pixels, hints)
}

/// An in-memory image with `[block_width, block_height]` blocks. Writers that
/// tile (TIFF in particular) take their tile size from the provider's blocks.
fn blocked_image(
    shape: [u32; 3],
    block: [u32; 2],
    pixel_type: PixelType,
    pixels: &[u8],
    hints: &[(&str, Value)],
) -> BufferedImageAssetProvider {
    let [bands, rows, cols] = shape;
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(block[0], block[1])
        .with_pixel_type(pixel_type);
    let metadata = BufferedMetadataProvider::new();
    for (key, value) in hints {
        metadata.set(key, value.clone());
    }
    let provider =
        BufferedImageAssetProvider::new("image:0", config).with_metadata(Arc::new(metadata));
    let tensor =
        DlTensor::from_bytes(shape.map(|n| n as usize), pixel_type, pixels).expect("tensor");
    provider.set_full_image(tensor).expect("set_full_image");
    provider
}

/// The standard image in [`TILE`]×[`TILE`] blocks.
pub fn standard_tiled_image(hints: &[(&str, Value)]) -> BufferedImageAssetProvider {
    blocked_image(
        [NBANDS, NROWS, NCOLS],
        [TILE, TILE],
        PixelType::UInt8,
        &generate_synthetic_pixels(DATA_SIZE),
        hints,
    )
}

/// The standard 2048×2048×3 u8 image with `hints` as its asset metadata.
pub fn standard_image(hints: &[(&str, Value)]) -> BufferedImageAssetProvider {
    single_block_image(
        [NBANDS, NROWS, NCOLS],
        PixelType::UInt8,
        &generate_synthetic_pixels(DATA_SIZE),
        hints,
    )
}

/// Writes `image` (plus optional dataset-level `metadata`) as `format` into
/// memory and returns the encoded bytes.
pub fn encode(
    format: Format,
    image: BufferedImageAssetProvider,
    metadata: Option<BufferedMetadataProvider>,
) -> Vec<u8> {
    let mut writer = create(ByteSink::memory(), format).expect("create");
    writer
        .add_asset(
            "image:0",
            AssetProvider::from(image),
            "Benchmark Image",
            "",
            Vec::<Role>::new(),
        )
        .expect("add_asset");
    if let Some(metadata) = metadata {
        writer
            .set_metadata(Arc::new(metadata))
            .expect("set_metadata");
    }
    match writer.close().expect("close").into_iter().next() {
        Some(SinkOutput::Memory(bytes)) => bytes.to_vec(),
        other => panic!("expected one in-memory output, got {other:?}"),
    }
}

/// Opens encoded bytes and returns the first image asset.
pub fn first_image(bytes: Vec<u8>) -> Arc<dyn ImageAssetProvider> {
    let reader = open(ByteSource::bytes(bytes)).expect("open");
    let key = reader.get_asset_keys(Some(AssetType::Image), None)[0].clone();
    reader
        .get_asset(&key)
        .expect("get_asset")
        .into_image()
        .expect("an image asset")
}

/// Times `get_block(0, 0, 0, None)` on `image` as `group/decode_block/id`.
pub fn bench_first_block(
    c: &mut Criterion,
    group: &str,
    id: &str,
    bytes_per_iter: usize,
    image: &dyn ImageAssetProvider,
) {
    let mut group = c.benchmark_group(group);
    group.throughput(Throughput::Bytes(bytes_per_iter as u64));
    group.sample_size(SAMPLE_SIZE);
    group.bench_function(BenchmarkId::new("decode_block", id), |b| {
        b.iter(|| image.get_block(0, 0, 0, None).expect("get_block"));
    });
    group.finish();
}

/// The `read_window` benchmark window: 1024×1024 at (300, 300) in the standard
/// 2048×2048 image. With 512-pixel blocks it overlaps a 3×3 grid of blocks, none
/// of them aligned to the window, so assembly crops and copies on every side.
pub const WINDOW: Window = Window::new(300, 300, 1024, 1024);
/// Bytes in one [`WINDOW`] of the standard 3-band u8 image.
pub const WINDOW_SIZE: usize = (WINDOW.width as usize) * (WINDOW.height as usize) * 3;
/// Block edge for the tiled variants of the standard image.
pub const TILE: u32 = 512;

/// Times `read_window(WINDOW, 0, None, None)` on `image` as `group/read_window/id`.
pub fn bench_window(c: &mut Criterion, group: &str, id: &str, image: &dyn ImageAssetProvider) {
    let mut group = c.benchmark_group(group);
    group.throughput(Throughput::Bytes(WINDOW_SIZE as u64));
    group.sample_size(SAMPLE_SIZE);
    group.bench_function(BenchmarkId::new("read_window", id), |b| {
        b.iter(|| {
            image
                .read_window(WINDOW, 0, None, None)
                .expect("read_window")
        });
    });
    group.finish();
}

/// Asserts that the reopened image has `TILE`-sized blocks, so a tiling hint was
/// not silently ignored.
pub fn assert_tiled(image: &dyn ImageAssetProvider, what: &str) {
    assert_eq!(
        (
            image.num_pixels_per_block_horizontal(),
            image.num_pixels_per_block_vertical()
        ),
        (TILE, TILE),
        "{what}: tiling hint ignored"
    );
}
