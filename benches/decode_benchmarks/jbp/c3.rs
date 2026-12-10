//! Criterion benchmark for JPEG DCT (IC=C3) decode via the JBP writer/reader pipeline.
//!
//! Feature-gated on `libjpeg-turbo`. Setup writes a synthetic 2048×2048×3 image as
//! a NITF with IC=C3, reads it back, and benchmarks `get_block(0, 0, 0, None)`.

#![cfg(feature = "libjpeg-turbo")]

use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, Throughput};
use tempfile::NamedTempFile;

use _io::jbp::{JBPDatasetReader, JBPDatasetWriter, NitfFormat};
use _io::{
    BufferedImageAssetProvider, BufferedMetadataProvider, DatasetReader, DatasetWriter, DlTensor,
    MemoryImageConfig, OwnedBuffer, PixelType, Role,
};

use super::super::common;

/// Benchmark JPEG DCT (IC=C3) single-block decode.
pub fn bench_jbp_c3(c: &mut Criterion) {
    // --- Setup (outside timed loop) ---

    // 1. Create synthetic image config: 2048×2048, 3-band, 8-bit, single block
    let config = MemoryImageConfig::new(common::NCOLS, common::NROWS)
        .with_bands(common::NBANDS)
        .with_block_size(common::NCOLS, common::NROWS)
        .with_pixel_type(PixelType::UInt8);

    // 2. Create provider and fill with deterministic synthetic data (BSQ format)
    let provider = BufferedImageAssetProvider::new("image_segment_0", config);
    let pixels = common::generate_synthetic_pixels(common::DATA_SIZE);
    provider
        .set_full_image(
            DlTensor::from_bytes(
                [
                    common::NBANDS as usize,
                    common::NROWS as usize,
                    common::NCOLS as usize,
                ],
                PixelType::UInt8,
                &pixels,
            )
            .expect("tensor"),
        )
        .expect("set_full_image failed");

    // 3. Create encoding hints: IC=C3, single block covering the whole image
    let metadata = BufferedMetadataProvider::new();
    metadata.set("ic", serde_json::json!("C3"));
    metadata.set("nppbh", serde_json::json!(common::NCOLS.to_string()));
    metadata.set("nppbv", serde_json::json!(common::NROWS.to_string()));

    // 4. Write NITF with IC=C3
    let tmp = NamedTempFile::new().expect("failed to create temp file");
    let mut writer = DatasetWriter::from(
        JBPDatasetWriter::new(tmp.path(), NitfFormat::Nitf21).expect("writer creation failed"),
    );
    writer
        .add_asset(
            "image_segment_0",
            _io::AssetProvider::Image(Arc::new(provider)),
            "Benchmark Image",
            "",
            Vec::<Role>::new(),
        )
        .expect("add_asset failed");
    writer
        .set_metadata(Arc::new(metadata))
        .expect("set_metadata failed");
    writer.close().expect("writer close failed");

    // 5. Read back and obtain the image asset provider
    let file_data = std::fs::read(tmp.path()).expect("failed to read NITF file");
    let reader = DatasetReader::from(
        JBPDatasetReader::from_buffer(OwnedBuffer::from_vec(file_data))
            .expect("reader creation failed"),
    );
    let asset_keys = reader.get_asset_keys(Some(_io::AssetType::Image), None);
    let asset = reader.get_asset(&asset_keys[0]).expect("get_asset failed");
    let image_provider = asset.as_image().expect("expected Image asset variant");

    // --- Benchmark ---
    let mut group = c.benchmark_group("jbp_c3");
    group.throughput(Throughput::Bytes(common::DATA_SIZE as u64));
    group.sample_size(common::SAMPLE_SIZE);

    group.bench_function(BenchmarkId::new("decode_block", "2048x2048x3_u8"), |b| {
        b.iter(|| {
            image_provider
                .get_block(0, 0, 0, None)
                .expect("get_block failed")
        });
    });

    group.finish();
}
