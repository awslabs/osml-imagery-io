//! Read through a caller-supplied `RangeReader`, the way an object-store
//! client would plug in, and count what the library asks it for.
//!
//! ```text
//! cargo run -p osml-imagery-io --example ranged_source [PATH]
//! ```
//!
//! With `PATH`, the transport serves that file's bytes. Without one, it serves
//! a small uncompressed NITF built in memory. The example reads one 64×64
//! window from the first image and prints each request the transport saw:
//! the library fetches the header region first, then only the bytes the
//! window's blocks need.

use std::ops::Range;
use std::sync::Mutex;

use bytes::Bytes;
use osml_imagery_io::{
    create, open, AssetType, BufferedImageAssetProvider, ByteSink, ByteSource, DlTensor, Error,
    Format, MemoryImageConfig, PixelType, RangeReader, Role, SinkOutput, Window,
};

/// A transport over bytes already in memory that logs every request. A real
/// one would issue HTTP range requests here, and override `get_byte_ranges` to
/// send a batch concurrently.
struct LoggingTransport {
    data: Bytes,
    log: Mutex<Vec<Vec<Range<u64>>>>,
}

impl RangeReader for LoggingTransport {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
        self.get_byte_ranges(std::slice::from_ref(&range))
            .map(|mut v| v.remove(0))
    }

    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error> {
        self.log.lock().unwrap().push(ranges.to_vec());
        // `Bytes::slice` shares the buffer: the library caches these without copying.
        Ok(ranges
            .iter()
            .map(|r| self.data.slice(r.start as usize..r.end as usize))
            .collect())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (data, name) = match std::env::args().nth(1) {
        Some(path) => (Bytes::from(std::fs::read(&path)?), path),
        None => (sample_nitf()?, "sample.ntf".to_string()),
    };
    let transport = std::sync::Arc::new(LoggingTransport {
        data,
        log: Mutex::default(),
    });

    // The name is optional; its extension lets the library size the header
    // prefetch for the format before the first request.
    let reader = open(ByteSource::ranged(transport.clone()).named(name))?;
    let key = reader
        .get_asset_keys(Some(AssetType::Image), None)
        .into_iter()
        .next()
        .ok_or("the file has no image")?;
    let image = reader.get_asset(&key)?.into_image()?;
    let (bands, rows, cols) = image.image_shape();
    let window = Window::new(cols / 2, rows / 2, 64, 64);
    let chip = image.read_window(window, 0, None, None)?;
    println!(
        "{key}: {bands}×{rows}×{cols}; window {window:?} -> {:?}",
        chip.shape()
    );

    let log = transport.log.lock().unwrap();
    let total: u64 = log.iter().flatten().map(|r| r.end - r.start).sum();
    for (i, batch) in log.iter().enumerate() {
        println!("  request {i}: {batch:?}");
    }
    println!(
        "{} requests, {total} of {} bytes fetched",
        log.len(),
        transport.len()
    );
    Ok(())
}

/// A 1-band 1024×1024 `u16` NITF in 256×256 blocks, each block filled with its
/// block-grid position.
fn sample_nitf() -> Result<Bytes, Error> {
    const BLOCK: u32 = 256;
    let config = MemoryImageConfig::new(1024, 1024)
        .with_block_size(BLOCK, BLOCK)
        .with_pixel_type(PixelType::UInt16);
    let (grid_rows, grid_cols) = (config.num_blocks_vertical(), config.num_blocks_horizontal());
    let image = BufferedImageAssetProvider::new("image:0", config);
    for r in 0..grid_rows {
        for c in 0..grid_cols {
            let value = (r * grid_cols + c) as u16;
            let n = (BLOCK * BLOCK) as usize;
            image.set_block(r, c, DlTensor::from_vec([1, 256, 256], vec![value; n])?)?;
        }
    }

    let mut writer = create(ByteSink::memory(), Format::Nitf)?;
    writer.add_asset("image:0", image.into(), "Sample", "", [Role::DATA])?;
    match writer.close()?.pop() {
        Some(SinkOutput::Memory(bytes)) => Ok(bytes),
        other => unreachable!("a memory sink returns its bytes, got {other:?}"),
    }
}
