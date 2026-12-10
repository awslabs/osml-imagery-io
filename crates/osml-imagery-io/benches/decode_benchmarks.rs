//! Single entry point for the decode benchmarks: NITF (NC in each IMODE, C3,
//! C8), TIFF (none, LZW, JPEG, Deflate, PackBits), PNG, and DTED.
//!
//! Every benchmark uses the public `create`/`open` API, so the target requires
//! every format feature (see `required-features` in `Cargo.toml`).

#[path = "decode_benchmarks/mod.rs"]
mod decode_benchmarks;

use criterion::{criterion_group, criterion_main};
use decode_benchmarks::{dted, nitf, png, tiff};

criterion_group!(
    nitf_benches,
    nitf::bench_nc_imodes,
    nitf::bench_nc_multiband_imodes,
    nitf::bench_c3,
    nitf::bench_c8,
);

criterion_group!(
    tiff_benches,
    tiff::bench_tiff_none,
    tiff::bench_tiff_lzw,
    tiff::bench_tiff_jpeg,
    tiff::bench_tiff_deflate,
    tiff::bench_tiff_packbits,
);

criterion_group!(png_benches, png::bench_png_decode);

criterion_group!(dted_benches, dted::bench_dted_decode);

criterion_main!(nitf_benches, tiff_benches, png_benches, dted_benches);
