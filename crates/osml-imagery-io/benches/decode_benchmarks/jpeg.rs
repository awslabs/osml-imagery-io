//! JPEG file decode benchmark: one 2048×2048×3 u8 image at quality 75.

use criterion::Criterion;
use osml_imagery_io::{BufferedMetadataProvider, Format};
use serde_json::json;

use super::common;

/// Encodes the standard image as a baseline JPEG file.
pub fn encode() -> Vec<u8> {
    let metadata = BufferedMetadataProvider::new();
    metadata.set("JPEG_QUALITY", json!(75));
    common::encode(Format::Jpeg, common::standard_image(&[]), Some(metadata))
}

pub fn bench_jpeg_decode(c: &mut Criterion) {
    let image = common::first_image(encode());
    common::bench_first_block(
        c,
        "jpeg_decode",
        "2048x2048x3_u8",
        common::DATA_SIZE,
        image.as_ref(),
    );
}
