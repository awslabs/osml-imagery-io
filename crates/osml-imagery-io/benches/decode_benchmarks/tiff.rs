//! Tiled TIFF decode benchmarks, one per compression scheme.
//!
//! Compression and tile size are TIFF tag numbers in the asset metadata:
//! 259 (Compression), 322/323 (TileWidth/TileLength), and the libtiff pseudo
//! tags 65537 (JPEG quality) and 65538 (JPEG color mode).

use criterion::Criterion;
use osml_imagery_io::Format;
use serde_json::{json, Value};

use super::common;

fn bench_compression(c: &mut Criterion, group: &str, extra: &[(&str, Value)]) {
    let mut hints = vec![("322", json!(common::NCOLS)), ("323", json!(common::NROWS))];
    hints.extend(extra.iter().cloned());
    let bytes = common::encode(Format::Tiff, common::standard_image(&hints), None);
    let image = common::first_image(bytes);
    common::bench_first_block(
        c,
        group,
        "2048x2048x3_u8",
        common::DATA_SIZE,
        image.as_ref(),
    );
}

/// Compression=1 (none).
pub fn bench_tiff_none(c: &mut Criterion) {
    bench_compression(c, "tiff_none", &[("259", json!(1))]);
}

/// Compression=5 (LZW).
pub fn bench_tiff_lzw(c: &mut Criterion) {
    bench_compression(c, "tiff_lzw", &[("259", json!(5))]);
}

/// Compression=7 (JPEG), RGB color mode, quality 75.
pub fn bench_tiff_jpeg(c: &mut Criterion) {
    bench_compression(
        c,
        "tiff_jpeg",
        &[("259", json!(7)), ("65538", json!(1)), ("65537", json!(75))],
    );
}

/// Compression=8 (Deflate).
pub fn bench_tiff_deflate(c: &mut Criterion) {
    bench_compression(c, "tiff_deflate", &[("259", json!(8))]);
}

/// Compression=32773 (PackBits).
pub fn bench_tiff_packbits(c: &mut Criterion) {
    bench_compression(c, "tiff_packbits", &[("259", json!(32773))]);
}
