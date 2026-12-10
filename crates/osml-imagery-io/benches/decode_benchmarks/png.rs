//! PNG decode benchmark: one 2048×2048×3 u8 image.

use criterion::Criterion;
use osml_imagery_io::Format;

use super::common;

pub fn bench_png_decode(c: &mut Criterion) {
    let bytes = common::encode(Format::Png, common::standard_image(&[]), None);
    let image = common::first_image(bytes);
    common::bench_first_block(
        c,
        "png_decode",
        "2048x2048x3_u8",
        common::DATA_SIZE,
        image.as_ref(),
    );
}
