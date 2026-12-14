//! Locate each tile's compressed bytes, fetch them yourself, and decode them
//! independently of the reader — the pattern behind virtual-Zarr chunk
//! manifests and decoding in another process.
//!
//! ```text
//! cargo run -p osml-imagery-io --example raw_tiles [PATH]
//! ```
//!
//! With `PATH`, the example indexes that file's first image. Without one, it
//! builds a small uncompressed NITF in memory. Every chunk is decoded with
//! `codec::decode_tile` from a serialized `CodecConfig` token and checked
//! against `get_block` for the same grid cell.

use bytes::Bytes;
use osml_imagery_io::codec::{self, CodecConfig};
use osml_imagery_io::{
    create, open, AssetType, BufferedImageAssetProvider, ByteSink, ByteSource, DlTensor, Error,
    Format, MemoryImageConfig, PixelType, Role, SinkOutput,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = match std::env::args().nth(1) {
        Some(path) => Bytes::from(std::fs::read(path)?),
        None => sample_nitf()?,
    };
    let reader = open(ByteSource::bytes(file.clone()))?;
    let key = reader
        .get_asset_keys(Some(AssetType::Image), None)
        .into_iter()
        .next()
        .ok_or("the file has no image")?;
    let image = reader.get_asset(&key)?.into_image()?;

    let (Some(index), Some(config)) = (image.tile_index(), image.codec_config()) else {
        println!("{key}: no independently decodable tiles in this format or layout");
        return Ok(());
    };
    // The token is what an index stores or a worker receives. Decoding trusts
    // it: accept tokens only from sources you trust.
    let token = config.to_bytes();
    let config = CodecConfig::from_bytes(&token)?;
    println!(
        "{key}: {} chunks, {:?}, {}-byte token, band-separated: {}",
        index.len(),
        config.kind(),
        token.len(),
        index.is_band_separated()
    );

    let bpp = image.pixel_value_type().bytes_per_pixel();
    for (chunk, location) in index.iter() {
        // Caller-side I/O: here a slice of the file, elsewhere a range request.
        let mut bytes = Vec::with_capacity(location.byte_len() as usize);
        for r in location.ranges() {
            bytes.extend_from_slice(&file[r.start as usize..r.end as usize]);
        }
        let decoded = codec::decode_tile(&config, &bytes)?;

        // Edge chunks may decode at the nominal block size; the block's pixels
        // are the top-left corner.
        let bands = chunk.band.map(|b| vec![b]);
        let block = image.get_block(chunk.row, chunk.col, 0, bands.as_deref())?;
        let [nb, h, w] = block.shape();
        let [_, _, dw] = decoded.shape();
        let (got, want) = (decoded.as_bytes()?, block.as_bytes()?);
        for b in 0..nb {
            for y in 0..h {
                let g = ((b * decoded.shape()[1] + y) * dw) * bpp;
                let e = ((b * h + y) * w) * bpp;
                assert_eq!(got[g..g + w * bpp], want[e..e + w * bpp], "chunk {chunk:?}");
            }
        }
        println!(
            "  {chunk:?}: {} bytes -> {:?}",
            bytes.len(),
            decoded.shape()
        );
    }
    Ok(())
}

/// A 3-band 300×200 `u8` NITF in 128×128 blocks, each block filled with its
/// block-grid position.
fn sample_nitf() -> Result<Bytes, Error> {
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
