//! `read_window` benchmarks, one per format, all over the same 1024×1024 window
//! of the standard 2048×2048×3 u8 image ([`common::WINDOW`]).
//!
//! Formats that tile (NITF, TIFF, J2K) are written with 512×512 blocks (TIFF
//! takes its tile size from the provider's blocks), so the
//! window assembles a 3×3 grid of partially covered blocks. JPEG, PNG and DTED
//! are single-block formats here: the window decodes the one block and crops it.
//! DTED uses its own 1201×1201 i16 cell and a window inside it.

use criterion::{BenchmarkId, Criterion, Throughput};
use osml_imagery_io::{Format, Window};
use serde_json::json;

use super::{common, dted, j2k, jpeg};

/// NITF IC=NC, IMODE B, 512×512 blocks.
pub fn bench_window_nitf(c: &mut Criterion) {
    let hints = [
        ("IC", json!("NC")),
        ("IMODE", json!("B")),
        ("NPPBH", json!(common::TILE.to_string())),
        ("NPPBV", json!(common::TILE.to_string())),
    ];
    let bytes = common::encode(Format::Nitf, common::standard_tiled_image(&hints), None);
    let image = common::first_image(bytes);
    common::assert_tiled(image.as_ref(), "NITF");
    common::bench_window(c, "jbp_nc", "tiled512_2048x2048x3_u8", image.as_ref());
}

/// TIFF Deflate, 512×512 tiles.
pub fn bench_window_tiff(c: &mut Criterion) {
    let hints = [("259", json!(8))];
    let bytes = common::encode(Format::Tiff, common::standard_tiled_image(&hints), None);
    let image = common::first_image(bytes);
    common::assert_tiled(image.as_ref(), "TIFF");
    common::bench_window(c, "tiff_deflate", "tiled512_2048x2048x3_u8", image.as_ref());
}

/// Lossless J2K, 512×512 tiles.
pub fn bench_window_j2k(c: &mut Criterion) {
    let image = common::first_image(j2k::encode_tiled(common::TILE));
    common::assert_tiled(image.as_ref(), "J2K");
    common::bench_window(c, "j2k_decode", "tiled512_2048x2048x3_u8", image.as_ref());
}

/// JPEG, one block.
pub fn bench_window_jpeg(c: &mut Criterion) {
    let image = common::first_image(jpeg::encode());
    common::bench_window(c, "jpeg_decode", "2048x2048x3_u8", image.as_ref());
}

/// PNG, one block.
pub fn bench_window_png(c: &mut Criterion) {
    let bytes = common::encode(Format::Png, common::standard_image(&[]), None);
    let image = common::first_image(bytes);
    common::bench_window(c, "png_decode", "2048x2048x3_u8", image.as_ref());
}

/// DTED, one 1201×1201 cell, a 600×600 window at (300, 300).
pub fn bench_window_dted(c: &mut Criterion) {
    const WINDOW: Window = Window::new(300, 300, 600, 600);
    let image = common::first_image(dted::synthetic_dted());
    let mut group = c.benchmark_group("dted_decode");
    group.throughput(Throughput::Bytes((WINDOW.width * WINDOW.height) as u64 * 2));
    group.sample_size(common::SAMPLE_SIZE);
    group.bench_function(BenchmarkId::new("read_window", "1201x1201_i16"), |b| {
        b.iter(|| {
            image
                .read_window(WINDOW, 0, None, None)
                .expect("read_window")
        });
    });
    group.finish();
}
