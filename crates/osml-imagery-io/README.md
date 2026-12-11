# osml-imagery-io

Read and write geospatial imagery — NITF/NSIF, GeoTIFF and COG, JPEG 2000,
JPEG, PNG, and DTED — and get pixels out as DLPack-compatible tensors. This is
the Rust core of [OversightML Imagery IO](https://github.com/awslabs/osml-imagery-io),
whose Python package (`pip install osml-imagery-io`) wraps it.

```rust
use osml_imagery_io::{open, AssetProvider, AssetType};

let reader = open("image.ntf")?;
for key in reader.get_asset_keys(Some(AssetType::Image), None) {
    if let AssetProvider::Image(image) = reader.get_asset(&key)? {
        // Block (0, 0) at full resolution, all bands: a `DlTensor` shaped
        // [bands, rows, cols].
        let block = image.get_block(0, 0, 0, None)?;
        println!("{key}: {:?}", block.shape());
    }
}
# Ok::<(), osml_imagery_io::Error>(())
```

Datasets open from a path, from memory, or from any `RangeReader` (for example
an object store client), and are written to a path, to memory, or to any
`StreamWriter`. Raw-tile access (`codec::TileIndex`, `codec::decode_tile`) lets a
caller fetch compressed tiles itself and decode them independently.

## Features

One feature per format, all on by default. Turn off what you do not need to drop
its parser and its native library:

| Feature | Gates | Native library |
|---|---|---|
| `tiff` | TIFF/GeoTIFF/COG reader and writer | libtiff ≥ 4.7 (and libjpeg-turbo for JPEG-in-TIFF) |
| `jpeg2000` | JPEG 2000 codestreams and JP2; NITF `IC=C8/M8` | OpenJPEG ≥ 2.5 |
| `jpeg` | JPEG files; NITF `IC=C3/M3` | libjpeg-turbo ≥ 3.1 |
| `png` | PNG reader and writer | none (pure Rust) |
| `dted` | DTED reader and writer | none |
| `nitf` | NITF/NSIF container and the built-in TRE/DES definitions | none |
| `jpeg-12bit` | 12-bit JPEG (off by default; unfinished) | libjpeg-turbo |

A format that is compiled out still has its `Format` variant; opening or
creating it returns an `Unsupported` error naming the missing feature.

## Native libraries

The crate links libtiff, OpenJPEG, and libjpeg-turbo from the system through
`osml-libtiff-sys`, `osml-openjpeg-sys`, and `osml-libjpeg-turbo-sys`. By
default each is found with pkg-config and linked dynamically. The final binary
chooses how they are linked: each `-sys` crate reads `OSML_<LIB>_SYS_LIB_DIR`,
`_INCLUDE_DIR`, and `_STATIC=1` (see that crate's README). Those crates are
implementation details; depend on this crate only.

Several LTS distributions (Ubuntu 24.04, Debian 12) ship libtiff and
libjpeg-turbo older than the versions above; the build fails with a version
error there until newer ones are installed.

## Supported targets

64-bit Linux and macOS (`x86_64` and `aarch64`). Windows is not supported yet.

## Status

The crate is 0.x. Within 0.3.z releases the API stays compatible; 0.4 may break
it. The Python package's API is kept compatible independently.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
