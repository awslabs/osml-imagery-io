//! NITF decode benchmarks: uncompressed (IC=NC) in every IMODE, JPEG (C3),
//! and JPEG 2000 (C8). HTJ2K (CD) is absent: OpenJPEG cannot encode it,
//! so a CD benchmark needs a pre-encoded fixture.
//!
//! Encoding is selected per image through the asset's `IC`, `IMODE`, `NPPBH`
//! and `NPPBV` metadata, the same fields the NITF reader reports.

use criterion::Criterion;
use osml_imagery_io::{Format, PixelType};
use serde_json::json;

use super::common;

const IMODES: [&str; 4] = ["B", "P", "R", "S"];

fn nitf_image(
    ic: &str,
    imode: &str,
    cols: u32,
    rows: u32,
) -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("IC", json!(ic)),
        ("IMODE", json!(imode)),
        ("NPPBH", json!(cols.to_string())),
        ("NPPBV", json!(rows.to_string())),
    ]
}

/// IC=NC, 2048×2048×3 u8, one block, each IMODE.
pub fn bench_nc_imodes(c: &mut Criterion) {
    for imode in IMODES {
        let hints = nitf_image("NC", imode, common::NCOLS, common::NROWS);
        let bytes = common::encode(Format::Nitf, common::standard_image(&hints), None);
        let image = common::first_image(bytes);
        let id = format!("imode_{}_2048x2048x3_u8", imode.to_lowercase());
        common::bench_first_block(c, "jbp_nc", &id, common::DATA_SIZE, image.as_ref());
    }
}

/// IC=NC, 1024×1024×15 u16 (30 MiB per block), each IMODE. Stresses the
/// interleave-to-band-sequential and big-endian swap paths.
pub fn bench_nc_multiband_imodes(c: &mut Criterion) {
    const ROWS: u32 = 1024;
    const COLS: u32 = 1024;
    const BANDS: u32 = 15;
    let size = (ROWS * COLS * BANDS) as usize * 2;
    let pixels: Vec<u8> = (0..size / 2)
        .flat_map(|i| {
            (i as u16)
                .wrapping_mul(0x0101)
                .wrapping_add(0x0A0B)
                .to_ne_bytes()
        })
        .collect();
    for imode in IMODES {
        let hints = nitf_image("NC", imode, COLS, ROWS);
        let provider =
            common::single_block_image([BANDS, ROWS, COLS], PixelType::UInt16, &pixels, &hints);
        let image = common::first_image(common::encode(Format::Nitf, provider, None));
        let id = format!("imode_{}_1024x1024x15_u16", imode.to_lowercase());
        common::bench_first_block(c, "jbp_nc_multiband", &id, size, image.as_ref());
    }
}

fn bench_compressed(c: &mut Criterion, ic: &str, group: &str) {
    let hints = nitf_image(ic, "B", common::NCOLS, common::NROWS);
    let bytes = common::encode(Format::Nitf, common::standard_image(&hints), None);
    // Guards against the hints being ignored and the bench timing NC.
    assert!(
        bytes.len() < common::DATA_SIZE,
        "IC={ic} wrote {} bytes uncompressed",
        bytes.len()
    );
    let image = common::first_image(bytes);
    common::bench_first_block(
        c,
        group,
        "2048x2048x3_u8",
        common::DATA_SIZE,
        image.as_ref(),
    );
}

/// IC=C3 (JPEG DCT), one 2048×2048×3 u8 block.
pub fn bench_c3(c: &mut Criterion) {
    bench_compressed(c, "C3", "jbp_c3");
}

/// IC=C8 (JPEG 2000), one 2048×2048×3 u8 block.
pub fn bench_c8(c: &mut Criterion) {
    bench_compressed(c, "C8", "jbp_c8");
}
