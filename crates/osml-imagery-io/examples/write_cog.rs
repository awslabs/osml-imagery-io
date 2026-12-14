//! Write an image as a tiled, Deflate-compressed TIFF with overviews, in the
//! IFD order the OGC COG standard asks for (full resolution, then overviews
//! from largest to smallest, each marked `NewSubfileType = 1`).
//!
//! ```text
//! cargo run -p osml-imagery-io --example write_cog [INPUT [OUTPUT]]
//! ```
//!
//! `INPUT` is any readable image; its first image asset is copied. Without one,
//! the example generates a gradient. `OUTPUT` is the `.tif` to write; without
//! one, the file is written to memory. Either way the result is opened again
//! and described.
//!
//! The library writes the overviews it is given; it does not resample. Each
//! overview here is a 2× nearest-neighbour decimation of the level above it,
//! built one tile at a time.

use std::sync::Arc;

use osml_imagery_io::{
    create, open, AssetType, BufferedImageAssetProvider, ByteSink, ByteSource, DlTensor, Format,
    ImageAssetProvider, MemoryImageConfig, PixelType, Role, SinkOutput, Window,
};

const TILE: u32 = 256;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let source: Arc<dyn ImageAssetProvider> = match args.next() {
        Some(path) => {
            let reader = open(ByteSource::path(path))?;
            let key = reader
                .get_asset_keys(Some(AssetType::Image), None)
                .into_iter()
                .next()
                .ok_or("the input has no image")?;
            reader.get_asset(&key)?.into_image()?
        }
        None => gradient(1000, 700)?,
    };
    let sink = match args.next() {
        Some(path) => ByteSink::path(path),
        None => ByteSink::memory(),
    };

    // Re-tile the full-resolution image without copying it: untouched blocks of
    // a copy-on-write provider are read from the source on demand.
    let base = Arc::new(BufferedImageAssetProvider::from_provider_blocked(
        "image:0",
        source,
        Some(TILE),
        Some(TILE),
    )?);

    let mut writer = create(sink, Format::Tiff)?;
    writer.add_asset("image:0", base.clone().into(), "Image", "", [Role::DATA])?;
    let mut level: Arc<dyn ImageAssetProvider> = base;
    let mut n = 1;
    while level.num_rows() > TILE || level.num_columns() > TILE {
        let key = format!("image:0:overview:{n}");
        let overview = Arc::new(decimate(&key, level.as_ref())?);
        writer.add_asset(
            &key,
            overview.clone().into(),
            "Overview",
            "",
            [Role::overview(n)],
        )?;
        level = overview;
        n += 1;
    }

    let reread = match writer.close()?.pop() {
        Some(SinkOutput::Path(path)) => open(path)?,
        Some(SinkOutput::Memory(bytes)) => open(ByteSource::bytes(bytes))?,
        other => unreachable!("one path or memory sink, got {other:?}"),
    };
    for key in reread.get_asset_keys(Some(AssetType::Image), None) {
        let image = reread.get_asset(&key)?.into_image()?;
        let (bands, rows, cols) = image.image_shape();
        let (_, tile_rows, tile_cols) = image.block_shape();
        println!("{key}: {bands}×{rows}×{cols}, {tile_rows}×{tile_cols} tiles");
    }
    Ok(())
}

/// `level` at half the resolution, rounding up: overview pixel `(y, x)` is
/// `level`'s pixel `(2y, 2x)`.
fn decimate(
    key: &str,
    level: &dyn ImageAssetProvider,
) -> Result<BufferedImageAssetProvider, osml_imagery_io::Error> {
    let (bands, rows, cols) = level.image_shape();
    let (rows, cols) = (rows.div_ceil(2), cols.div_ceil(2));
    let ty = level.pixel_value_type();
    let size = ty.bytes_per_pixel();
    let config = MemoryImageConfig::new(cols, rows)
        .with_bands(bands)
        .with_block_size(TILE, TILE)
        .with_pixel_type(ty)
        .with_actual_bits_per_pixel(level.actual_bits_per_pixel());
    let (grid_rows, grid_cols) = (config.num_blocks_vertical(), config.num_blocks_horizontal());
    let overview = BufferedImageAssetProvider::new(key, config);

    for r in 0..grid_rows {
        for c in 0..grid_cols {
            let h = (rows - r * TILE).min(TILE) as usize;
            let w = (cols - c * TILE).min(TILE) as usize;
            // The 2h × 2w source pixels this tile covers; past the edge is fill.
            let window = Window::new(2 * c * TILE, 2 * r * TILE, 2 * w as u32, 2 * h as u32);
            let src = level.read_window(window, 0, None, None)?;
            let src = src.as_bytes()?;
            let mut dst = Vec::with_capacity(bands as usize * h * w * size);
            for b in 0..bands as usize {
                for y in 0..h {
                    for x in 0..w {
                        let at = ((b * 2 * h + 2 * y) * 2 * w + 2 * x) * size;
                        dst.extend_from_slice(&src[at..at + size]);
                    }
                }
            }
            overview.set_block(r, c, DlTensor::from_bytes([bands as usize, h, w], ty, dst)?)?;
        }
    }
    Ok(overview)
}

/// A one-band `u8` diagonal gradient, held in a single block.
fn gradient(cols: u32, rows: u32) -> Result<Arc<dyn ImageAssetProvider>, osml_imagery_io::Error> {
    let config = MemoryImageConfig::new(cols, rows)
        .with_block_size(cols, rows)
        .with_pixel_type(PixelType::UInt8);
    let pixels = (0..rows)
        .flat_map(|y| (0..cols).map(move |x| ((x + y) / 7) as u8))
        .collect();
    let image = BufferedImageAssetProvider::new("gradient", config);
    image.set_block(
        0,
        0,
        DlTensor::from_vec([1, rows as usize, cols as usize], pixels)?,
    )?;
    Ok(Arc::new(image))
}
