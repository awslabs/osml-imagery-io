//! Open a dataset and read every block of every image.
//!
//! ```text
//! cargo run -p osml-imagery-io --example read_blocks [PATH]
//! ```
//!
//! With `PATH`, the file's format is detected from its leading bytes. Without
//! one, the example writes a small uncompressed NITF to memory and reads that.

use osml_imagery_io::{
    create, open, AssetType, BufferedImageAssetProvider, ByteSink, ByteSource, DlTensor, Format,
    MemoryImageConfig, PixelType, Role, SinkOutput,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = match std::env::args_os().nth(1) {
        Some(path) => ByteSource::path(path),
        None => ByteSource::bytes(sample_nitf()?),
    };
    let reader = open(source)?;

    for key in reader.get_asset_keys(Some(AssetType::Image), None) {
        let image = reader.get_asset(&key)?.into_image()?;
        let (bands, rows, cols) = image.image_shape();
        let (grid_rows, grid_cols) = image.block_grid_size();
        println!(
            "{key}: {bands}×{rows}×{cols} {:?}, {grid_rows}×{grid_cols} blocks, {} levels",
            image.pixel_value_type(),
            image.num_resolution_levels()
        );

        let mut pixels = 0;
        for r in 0..grid_rows {
            for c in 0..grid_cols {
                if image.has_block(r, c, 0)? {
                    let block = image.get_block(r, c, 0, None)?;
                    pixels += block.len();
                }
            }
        }
        println!("  read {pixels} samples at full resolution");
    }
    reader.close()?;
    Ok(())
}

/// A 3-band 300×200 `u8` NITF in 128×128 blocks, each block filled with its
/// block-grid position.
fn sample_nitf() -> Result<bytes::Bytes, osml_imagery_io::Error> {
    const BLOCK: u32 = 128;
    let config = MemoryImageConfig::new(300, 200)
        .with_bands(3)
        .with_block_size(BLOCK, BLOCK)
        .with_pixel_type(PixelType::UInt8);
    let (rows, cols) = (config.num_rows, config.num_columns);
    let (grid_rows, grid_cols) = (config.num_blocks_vertical(), config.num_blocks_horizontal());
    let image = BufferedImageAssetProvider::new("image:0", config);
    for r in 0..grid_rows {
        for c in 0..grid_cols {
            // Edge blocks are stored at their true size, not the nominal one.
            let h = (rows - r * BLOCK).min(BLOCK) as usize;
            let w = (cols - c * BLOCK).min(BLOCK) as usize;
            let value = (r * grid_cols + c) as u8;
            image.set_block(r, c, DlTensor::from_vec([3, h, w], vec![value; 3 * h * w])?)?;
        }
    }

    let mut writer = create(ByteSink::memory(), Format::Nitf)?;
    writer.add_asset("image:0", image.into(), "Sample", "", [Role::DATA])?;
    match writer.close()?.pop() {
        Some(SinkOutput::Memory(bytes)) => Ok(bytes),
        other => unreachable!("a memory sink returns its bytes, got {other:?}"),
    }
}
