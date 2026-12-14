//! Single entry point for the decode benchmarks: `get_block` for NITF (NC in
//! each IMODE, C3, C8), TIFF (none, LZW, JPEG, Deflate, PackBits), JPEG 2000,
//! JPEG, PNG, and DTED; and `read_window` for each of those formats.
//!
//! The internal kernel micro-benches (band interleave, byte swap, the NC block
//! decoder) are not kept as separate timings: `jbp_nc` and `jbp_nc_multiband`
//! exercise those kernels through every IMODE and through u16 byte swapping.
//!
//! Every benchmark uses the public `create`/`open` API, so the target requires
//! every format feature (see `required-features` in `Cargo.toml`).

#[path = "decode_benchmarks/mod.rs"]
mod decode_benchmarks;

use criterion::{criterion_group, criterion_main};
use decode_benchmarks::{dted, j2k, jpeg, nitf, png, tiff, window};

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

criterion_group!(j2k_benches, j2k::bench_j2k_decode);

criterion_group!(jpeg_benches, jpeg::bench_jpeg_decode);

criterion_group!(png_benches, png::bench_png_decode);

criterion_group!(dted_benches, dted::bench_dted_decode);

criterion_group!(
    window_benches,
    window::bench_window_nitf,
    window::bench_window_tiff,
    window::bench_window_j2k,
    window::bench_window_jpeg,
    window::bench_window_png,
    window::bench_window_dted,
);

criterion_main!(
    nitf_benches,
    tiff_benches,
    j2k_benches,
    jpeg_benches,
    png_benches,
    dted_benches,
    window_benches,
);
