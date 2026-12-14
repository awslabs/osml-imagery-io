//! DTED benchmarks: header parsing (open) and full-cell decode.

use criterion::{BenchmarkId, Criterion, Throughput};
use osml_imagery_io::{open, BufferedMetadataProvider, ByteSource, Format, PixelType};
use serde_json::json;

use super::common;

const ROWS: u32 = 1201;
const COLS: u32 = 1201;

pub fn synthetic_dted() -> Vec<u8> {
    let pixels: Vec<u8> = (0..(ROWS * COLS) as usize)
        .map(|i| {
            let x = (i % COLS as usize) as i16;
            let y = (i / COLS as usize) as i16;
            (x.wrapping_mul(7).wrapping_add(y.wrapping_mul(13))) % 4000 - 2000
        })
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    let image = common::single_block_image([1, ROWS, COLS], PixelType::Int16, &pixels, &[]);

    let metadata = BufferedMetadataProvider::new();
    for (key, value) in [
        ("dted:origin_longitude", json!(-109.0)),
        ("dted:origin_latitude", json!(38.0)),
        ("dted:longitude_interval", json!(30)),
        ("dted:latitude_interval", json!(30)),
        ("dted:level", json!("DTED1")),
        ("dted:security_code", json!("U")),
        ("dted:vertical_datum", json!("MSL")),
        ("dted:horizontal_datum", json!("WGS84")),
        ("dted:producer_code", json!("US")),
        ("dted:edition_number", json!("01")),
        ("dted:compilation_date", json!("0101")),
        ("dted:partial_cell_indicator", json!("00")),
        ("dted:absolute_horizontal_accuracy", json!("0050")),
        ("dted:absolute_vertical_accuracy", json!("0030")),
        ("dted:relative_vertical_accuracy", json!("0020")),
        ("dted:vertical_accuracy", json!(20)),
    ] {
        metadata.set(key, value);
    }
    common::encode(Format::Dted, image, Some(metadata))
}

pub fn bench_dted_decode(c: &mut Criterion) {
    let bytes = bytes::Bytes::from(synthetic_dted());
    let file_size = bytes.len();

    let mut group = c.benchmark_group("dted_decode");
    group.sample_size(common::SAMPLE_SIZE);

    // Header parsing (UHL + DSI + ACC). `Bytes` clones are refcount bumps.
    group.throughput(Throughput::Bytes(3428));
    group.bench_function(BenchmarkId::new("parse_headers", "1201x1201"), |b| {
        b.iter(|| open(ByteSource::bytes(bytes.clone())).expect("open"));
    });
    group.finish();

    let image = common::first_image(bytes.to_vec());
    common::bench_first_block(c, "dted_decode", "1201x1201_i16", file_size, image.as_ref());
}
