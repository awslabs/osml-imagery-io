# osml-imagery-io

Read and write geospatial imagery — NITF/NSIF, GeoTIFF and COG, JPEG 2000,
JPEG, PNG, and DTED — and get pixels out as DLPack-compatible tensors. This is
the Rust core of [OversightML Imagery IO](https://github.com/awslabs/osml-imagery-io),
whose Python package (`pip install osml-imagery-io`) wraps it.

## Quick start

```rust,no_run
use osml_imagery_io::{open, AssetProvider, AssetType, Window};

fn main() -> Result<(), osml_imagery_io::Error> {
    let reader = open("image.ntf")?;
    for key in reader.get_asset_keys(Some(AssetType::Image), None) {
        if let AssetProvider::Image(image) = reader.get_asset(&key)? {
            // Block (0, 0) at full resolution, all bands: a `DlTensor` shaped
            // [bands, rows, cols].
            let block = image.get_block(0, 0, 0, None)?;
            println!("{key}: {:?} {:?}", block.shape(), block.pixel_type());

            // Any pixel rectangle, assembled from the blocks it overlaps.
            // Pixels past the image edge take the fill value (here 0).
            let chip = image.read_window(Window::new(100, 200, 512, 512), 0, None, Some(0.0))?;
            assert_eq!(chip.shape()[1..], [512, 512]);
        }
    }
    Ok(())
}
```

Writing goes through `create` (or `CreateOptions`) and a `DatasetWriter`: add
assets, then `close`, which returns where each output went.

## Byte sources and sinks

Datasets open from a path, from memory, or from any `RangeReader`, and are
written to a path, to memory, or to any `StreamWriter`. The format is detected
from the source's leading bytes; a path's extension is only a fallback.

A `RangeReader` is the transport: it answers "give me these bytes" for absolute
offsets. Implement it over an object-store client to read imagery in place —
the library decides which ranges it needs, prefetches headers, and coalesces
small reads; the transport only issues them. A minimal implementation over a
local file:

```rust,no_run
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;

use bytes::Bytes;
use osml_imagery_io::{open, ByteSource, Error, RangeReader};

struct PositionedFile(File);

impl RangeReader for PositionedFile {
    fn len(&self) -> u64 {
        self.0.metadata().map(|m| m.len()).unwrap_or(0)
    }

    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error> {
        let mut buf = vec![0; (range.end - range.start) as usize];
        self.0.read_exact_at(&mut buf, range.start).map_err(Error::transport)?;
        Ok(buf.into())
    }
}

fn main() -> Result<(), Error> {
    let file = File::open("image.ntf").map_err(Error::transport)?;
    let reader = open(ByteSource::ranged(PositionedFile(file)))?;
    println!("{:?}", reader.get_asset_keys(None, None));
    Ok(())
}
```

Override `get_byte_ranges` to issue a batch of ranges concurrently; the library
groups a block's scattered pieces into one call.

Raw-tile access (`codec::TileIndex`, `codec::decode_tile`) lets a caller fetch
compressed tiles itself and decode them independently. A `CodecConfig` token is
trusted input: decoding allocates the block size it declares.

## Examples

The crate's `examples/` directory has four programs. Each takes an optional
file path and, without one, works on an image it builds in memory:

| Example | Shows |
|---|---|
| `read_blocks` | open a dataset, walk every image's block grid |
| `ranged_source` | a logging `RangeReader` transport, and the requests one window costs |
| `write_cog` | re-tile an image and write it as a tiled TIFF with overviews |
| `raw_tiles` | `tile_index`, a `CodecConfig` token, and `decode_tile` checked against `get_block` |

```text
cargo run -p osml-imagery-io --example read_blocks [PATH]
```

## Pixels: `DlTensor`

Every block and window comes back as a `DlTensor`, which owns one DLPack managed
tensor. Whoever produced it, a `DlTensor` is rank 3 (`[bands, rows, cols]`), has
every dimension ≥ 1, compact row-major strides, and a data pointer aligned for
its element type (library buffers are 64-byte aligned). Decoded tensors are
native-endian, writable, and on the CPU. `into_raw` / `from_raw` hand the tensor
across the DLPack C ABI without copying.

That layout makes conversion to other array types a one-liner, for example to
an `ndarray` view (`ndarray` is not a dependency of this crate):

```rust
# let block = osml_imagery_io::DlTensor::from_vec([3, 2, 2], (0..12u16).collect())?;
let s = block.shape();
let view = ndarray::ArrayView3::from_shape((s[0], s[1], s[2]), block.as_slice::<u16>()?)?;
# assert_eq!(view[[2, 1, 1]], 11);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The library has no Arrow types in its API. The documented mapping to
`arrow.fixed_shape_tensor` (shape `[bands, rows, cols]`, dim names
`["band", "y", "x"]`) and a zero-copy reference converter are in the
repository's design docs and `tests/arrow_mapping.rs`.

## Features

One feature per format, all on by default. Turn off what you do not need to drop
its parser and its native library:

| Feature | Gates | Native library |
|---|---|---|
| `tiff` | TIFF/GeoTIFF/COG reader and writer | libtiff ≥ 4.7 (and libjpeg-turbo for JPEG-in-TIFF) |
| `jpeg2000` | JPEG 2000 codestreams and JP2; NITF `IC=C8/M8` | OpenJPEG ≥ 2.5.3 |
| `jpeg` | JPEG files; NITF `IC=C3/M3` | libjpeg-turbo ≥ 3.1 |
| `png` | PNG reader and writer | none (pure Rust) |
| `dted` | DTED reader and writer | none |
| `nitf` | NITF/NSIF container and the built-in TRE/DES definitions | none |
| `jpeg-12bit` | 12-bit JPEG (off by default; unfinished) | libjpeg-turbo |

A format that is compiled out still has its `Format` variant; opening or
creating it returns an `Unsupported` error naming the missing feature.

The crate reads no environment variables and keeps no global state. Custom
NITF TRE/DES definitions reach file I/O through
`OpenOptions::structures` / `CreateOptions::structures` and a
`structures::StructureRegistry`.

## Native libraries

The crate links libtiff, OpenJPEG, and libjpeg-turbo from the system through
`osml-libtiff-sys`, `osml-openjpeg-sys`, and `osml-libjpeg-turbo-sys`. By
default each is found with pkg-config and linked dynamically, so the development
packages (headers and `.pc` files) for libtiff ≥ 4.7, OpenJPEG ≥ 2.5.3, and
libjpeg-turbo ≥ 3.1 must be installed. The final binary chooses how they are
linked: each `-sys` crate reads `OSML_<LIB>_SYS_LIB_DIR`, `_INCLUDE_DIR`, and
`_STATIC=1` (see that crate's README). Those crates are implementation details;
depend on this crate only.

Several LTS distributions (Ubuntu 24.04, Debian 12) ship libtiff,
libjpeg-turbo, and OpenJPEG older than the versions above; the build fails with a version
error there until newer ones are installed. A consumer that needs only PNG,
DTED, or uncompressed NITF can turn off `tiff`, `jpeg2000`, and `jpeg` and link
no C library at all.

## Supported targets

64-bit Linux and macOS (`x86_64` and `aarch64`). Windows is not supported yet.

## Status

The crate is 0.x. Within 0.3.z releases the API stays compatible; 0.4 may break
it. The Python package's API is kept compatible independently.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
