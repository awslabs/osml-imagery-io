//! JPEG 2000 codestream decode benchmarks: one lossless 2048×2048×3 u8 tile,
//! and the same image in 512×512 tiles for `read_window`.
//!
//! Tiling is a dataset-level hint (`J2K_TILE_WIDTH` / `J2K_TILE_HEIGHT`).

use criterion::Criterion;
use osml_imagery_io::{BufferedMetadataProvider, Format};
use serde_json::json;

use super::common;

/// Encodes the standard image as a J2K codestream with `tile`-sized tiles.
pub fn encode_tiled(tile: u32) -> Vec<u8> {
    let metadata = BufferedMetadataProvider::new();
    metadata.set("J2K_TILE_WIDTH", json!(tile));
    metadata.set("J2K_TILE_HEIGHT", json!(tile));
    common::encode(
        Format::Jpeg2000,
        common::standard_image(&[]),
        Some(metadata),
    )
}

/// One untiled lossless block.
pub fn bench_j2k_decode(c: &mut Criterion) {
    let image = common::first_image(encode_tiled(common::NCOLS));
    common::bench_first_block(
        c,
        "j2k_decode",
        "2048x2048x3_u8",
        common::DATA_SIZE,
        image.as_ref(),
    );
}
