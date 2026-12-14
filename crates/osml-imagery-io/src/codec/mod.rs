//! Raw-tile access: where each chunk's compressed bytes live, and how to decode them.
//!
//! Three kinds of consumer need a tile's bytes without the library decoding them:
//! virtual-Zarr indexing (a chunk manifest of byte ranges into the source file),
//! caller-side decode, and decode state shipped to another process. An
//! [`ImageAssetProvider`](crate::ImageAssetProvider) offers both halves:
//!
//! - [`tile_index`](crate::ImageAssetProvider::tile_index) returns a [`TileIndex`]: a
//!   chunk grid with an explicit band axis, mapping each [`ChunkKey`] to the
//!   [`ChunkLocation`] of its bytes in the source file.
//! - [`codec_config`](crate::ImageAssetProvider::codec_config) returns an opaque,
//!   serializable [`CodecConfig`]. [`decode_tile`] turns it plus one chunk's bytes into
//!   pixels.
//!
//! ```
//! # #[cfg(feature = "nitf")] {
//! # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
//! # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
//! # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
//! #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
//! #     image.set_block(r, c, block)?;
//! # }
//! # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
//! # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
//! # let Some(osml_imagery_io::SinkOutput::Memory(file)) = w.close()?.pop() else { unreachable!() };
//! # let reader = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(file.clone()))?;
//! # let image = reader.get_asset("image:0")?.into_image()?;
//! # let fetch = |ranges: &[std::ops::Range<u64>]| -> Vec<u8> {
//! #     ranges.iter().flat_map(|r| file[r.start as usize..r.end as usize].to_vec()).collect()
//! # };
//! use osml_imagery_io::codec;
//!
//! let index = image.tile_index().expect("file-backed");
//! let config = image.codec_config().expect("decodable");
//! for (key, location) in index.iter() {
//!     let bytes = fetch(location.ranges()); // caller-side I/O
//!     let pixels = codec::decode_tile(&config, &bytes)?;
//!     assert_eq!(pixels.as_bytes()?, image.get_block(key.row, key.col, 0, None)?.as_bytes()?);
//! }
//! # }
//! # Ok::<(), osml_imagery_io::Error>(())
//! ```
//!
//! # Chunks and the band axis
//!
//! Chunky TIFF, JPEG 2000, and NITF `IMODE` B/P/R store every band of a grid cell
//! together: one chunk per `(row, col)`, with `band: None`. Planar TIFF
//! (`PlanarConfiguration = 2`, TIFF 6.0 p. 38) and NITF `IMODE = S` (MIL-STD-2500C
//! Table A-3, IMODE) store each band of a cell separately: one chunk per
//! `(row, col, band)`, with `band: Some(b)`. Within one index every key is `None` or
//! every key is `Some`. Bands are zero-based.
//!
//! # What `decode_tile` returns
//!
//! A chunk decodes to the pixels it stores, as a `[bands, rows, cols]` tensor with the
//! guarantees of `get_block` (compact, native-endian, writable, CPU). A band-separated
//! chunk decodes to one band. Formats that pad edge blocks on disk to the nominal
//! block size (TIFF tiles, NITF blocks) decode an edge chunk at that nominal size;
//! the block's true extent is its top-left corner, which is what
//! [`get_block`](crate::ImageAssetProvider::get_block) returns for the same cell.
//! JPEG 2000 edge tiles are stored at their true size and decode at it.

mod config;
#[doc(hidden)]
pub mod legacy;
#[cfg(all(test, feature = "nitf", feature = "png", feature = "dted"))]
// fixtures span these formats
pub(crate) mod tests;

use std::collections::BTreeMap;
use std::ops::Range;

use crate::error::CodecError;
use crate::tensor::DlTensor;

pub use config::{CodecConfig, CodecKind};
pub(crate) use config::{DtedParams, J2kParams, JbpRawParams, JpegParams, Params, TiffParams};
// Named only by the JPEG decoder and its binding, both behind `libjpeg-turbo`.
#[cfg_attr(not(all(feature = "jpeg", feature = "nitf")), allow(unused_imports))]
pub(crate) use config::JpegColor;

/// One chunk's coordinates in a [`TileIndex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkKey {
    /// Row of the chunk in the block grid.
    pub row: u32,
    /// Column of the chunk in the block grid.
    pub col: u32,
    /// `None`: the chunk holds every band. `Some(b)`: only zero-based band `b`.
    pub band: Option<u32>,
}

impl ChunkKey {
    /// A key for a chunk holding every band of grid cell `(row, col)`.
    pub fn new(row: u32, col: u32) -> Self {
        ChunkKey {
            row,
            col,
            band: None,
        }
    }

    /// A key for band `band` of grid cell `(row, col)` in a band-separated index.
    pub fn with_band(row: u32, col: u32, band: u32) -> Self {
        ChunkKey {
            row,
            col,
            band: Some(band),
        }
    }
}

/// Where one chunk's bytes are in the source file.
///
/// Offsets are absolute byte offsets into the file the provider was opened from.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChunkLocation {
    /// The chunk is one byte range.
    Contiguous(Range<u64>),
    /// The chunk is several byte ranges; append them in order to obtain its bytes
    /// (e.g. JPEG 2000 tile-parts scattered by a resolution-major progression).
    Fragments(Vec<Range<u64>>),
}

impl ChunkLocation {
    /// The chunk's byte ranges, in the order their bytes are appended.
    pub fn ranges(&self) -> &[Range<u64>] {
        match self {
            ChunkLocation::Contiguous(r) => std::slice::from_ref(r),
            ChunkLocation::Fragments(v) => v,
        }
    }

    /// Total number of bytes in the chunk.
    pub fn byte_len(&self) -> u64 {
        self.ranges().iter().map(|r| r.end - r.start).sum()
    }

    #[cfg_attr(not(feature = "nitf"), allow(dead_code))] // NITF segment offsets only
    fn offset_by(self, base: u64) -> Self {
        let shift = |r: Range<u64>| r.start + base..r.end + base;
        match self {
            ChunkLocation::Contiguous(r) => ChunkLocation::Contiguous(shift(r)),
            ChunkLocation::Fragments(v) => {
                ChunkLocation::Fragments(v.into_iter().map(shift).collect())
            }
        }
    }
}

/// Where every chunk of an image's full-resolution level is stored.
///
/// Built by a file-backed provider's
/// [`tile_index`](crate::ImageAssetProvider::tile_index). See the
/// [module docs](self) for the band-axis rules. Iteration is in `(row, col, band)`
/// order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileIndex {
    band_separated: bool,
    chunks: BTreeMap<ChunkKey, ChunkLocation>,
}

impl TileIndex {
    /// Whether each chunk holds one band (`ChunkKey::band` is `Some`) rather than all.
    pub fn is_band_separated(&self) -> bool {
        self.band_separated
    }

    /// The location of chunk `key`, if the index has it.
    pub fn get(&self, key: ChunkKey) -> Option<&ChunkLocation> {
        self.chunks.get(&key)
    }

    /// Every chunk, in `(row, col, band)` order.
    pub fn iter(&self) -> impl Iterator<Item = (ChunkKey, &ChunkLocation)> {
        self.chunks.iter().map(|(k, v)| (*k, v))
    }

    /// Number of chunks.
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Whether the index has no chunks.
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// The index as the `(row, col) -> [(offset, length)]` map `tile_byte_ranges()`
    /// has always returned to Python: a band-separated index lists one range per
    /// band in band order; otherwise the list is the chunk's ranges.
    ///
    /// Not covered by semver: it keeps the Python binding's `tile_byte_ranges()`
    /// shape for `virtualizarr_parsers.py`, and will go when that moves to
    /// `tile_index()`.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)] // (row, col) -> [(offset, length)]
    pub fn legacy_byte_ranges(&self) -> std::collections::HashMap<(u32, u32), Vec<(u64, u64)>> {
        let mut map: std::collections::HashMap<(u32, u32), Vec<(u64, u64)>> = Default::default();
        // BTreeMap order puts a cell's bands in ascending order.
        for (key, location) in &self.chunks {
            map.entry((key.row, key.col))
                .or_default()
                .extend(location.ranges().iter().map(|r| (r.start, r.end - r.start)));
        }
        map
    }

    /// An empty index; `band_separated` fixes whether keys carry a band.
    #[cfg(any(
        feature = "tiff",
        feature = "jpeg2000",
        feature = "dted",
        feature = "nitf"
    ))]
    pub(crate) fn new(band_separated: bool) -> Self {
        TileIndex {
            band_separated,
            chunks: BTreeMap::new(),
        }
    }

    /// Adds a chunk from `(offset, length)` pairs: one pair is `Contiguous`, more are
    /// `Fragments`. An empty list is ignored.
    ///
    /// # Panics
    ///
    /// If `band.is_some()` disagrees with the index's `band_separated` — a
    /// construction bug in the format, never a property of the file.
    #[cfg(any(
        feature = "tiff",
        feature = "jpeg2000",
        feature = "dted",
        feature = "nitf"
    ))]
    pub(crate) fn insert(&mut self, row: u32, col: u32, band: Option<u32>, parts: &[(u64, u64)]) {
        assert_eq!(
            band.is_some(),
            self.band_separated,
            "TileIndex: chunk band axis disagrees with the index"
        );
        let location = match parts {
            [] => return,
            [(offset, len)] => ChunkLocation::Contiguous(*offset..offset + len),
            _ => ChunkLocation::Fragments(parts.iter().map(|&(o, l)| o..o + l).collect()),
        };
        self.chunks.insert(ChunkKey { row, col, band }, location);
    }

    /// The index with every offset shifted by `base` (segment- to file-relative).
    #[cfg_attr(not(feature = "nitf"), allow(dead_code))]
    pub(crate) fn offset_by(self, base: u64) -> Self {
        TileIndex {
            band_separated: self.band_separated,
            chunks: self
                .chunks
                .into_iter()
                .map(|(k, v)| (k, v.offset_by(base)))
                .collect(),
        }
    }

    /// `Some(self)` unless empty — providers report "no index" rather than an empty one.
    #[cfg(any(
        feature = "tiff",
        feature = "jpeg2000",
        feature = "dted",
        feature = "nitf"
    ))]
    pub(crate) fn non_empty(self) -> Option<Self> {
        (!self.is_empty()).then_some(self)
    }
}

/// Decodes one chunk's bytes (from a [`TileIndex`]) with its image's [`CodecConfig`].
///
/// `bytes` is the chunk's [`ChunkLocation`] ranges appended in order. The result is a
/// `[bands, rows, cols]` tensor; see the [module docs](self) for its extent.
///
/// # Trust
///
/// `config` is trusted input. Decoding allocates the block size the config
/// declares before it reads `bytes`, so a hostile config (for example a
/// [`CodecConfig::from_bytes`] token from an untrusted index) can request an
/// arbitrarily large allocation and abort the process. Build configs from
/// [`codec_config`](crate::ImageAssetProvider::codec_config) or accept tokens only
/// from sources you trust. `bytes` may be untrusted: malformed chunk data is an
/// error, not a crash.
///
/// # Errors
///
/// - [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if the codec was
///   compiled out of this build.
/// - [`ErrorKind::InvalidData`](crate::ErrorKind::InvalidData) if `bytes` do not
///   decode, or [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if their
///   length cannot hold the configured chunk.
///
/// # Example
///
/// ```
/// # #[cfg(feature = "nitf")] {
/// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(file)) = w.close()?.pop() else { unreachable!() };
/// # let reader = osml_imagery_io::open(osml_imagery_io::ByteSource::bytes(file.clone()))?;
/// # let image = reader.get_asset("image:0")?.into_image()?;
/// use osml_imagery_io::codec::{self, ChunkKey};
///
/// let config = image.codec_config().unwrap();
/// let location = image.tile_index().unwrap().get(ChunkKey::new(1, 0)).cloned().unwrap();
/// let bytes: Vec<u8> = location
///     .ranges()
///     .iter()
///     .flat_map(|r| file[r.start as usize..r.end as usize].iter().copied())
///     .collect();
/// let pixels = codec::decode_tile(&config, &bytes)?;
/// assert!(pixels.as_slice::<u8>()?.iter().all(|&v| v == 2));
///
/// // Too few bytes for the configured block is an error, not a crash.
/// assert!(codec::decode_tile(&config, &bytes[..100]).is_err());
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub fn decode_tile(config: &CodecConfig, bytes: &[u8]) -> crate::Result<DlTensor> {
    decode_chunk(config, bytes).map_err(Into::into)
}

/// [`decode_tile`] on the internal error type.
pub(crate) fn decode_chunk(config: &CodecConfig, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    match config.params() {
        Params::J2k(p) => decode_j2k(p, bytes),
        Params::Jpeg(p) => decode_jpeg(p, bytes),
        Params::JbpRaw(p) => decode_jbp_raw(p, bytes),
        Params::Tiff(p) => decode_tiff(p, bytes),
        Params::Dted(p) => decode_dted(p, bytes),
    }
}

#[cfg(feature = "nitf")]
fn decode_jbp_raw(p: &JbpRawParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    crate::jbp::image::nc_decoder::decode_raw_chunk(p, bytes)
}

#[cfg(not(feature = "nitf"))]
fn decode_jbp_raw(_: &JbpRawParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "uncompressed NITF block decoding requires the nitf feature".into(),
    ))
}

#[cfg(feature = "dted")]
fn decode_dted(p: &DtedParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    crate::dted::decode_dted_chunk(p, bytes)
}

#[cfg(not(feature = "dted"))]
fn decode_dted(_: &DtedParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "DTED tile decoding requires the dted feature".into(),
    ))
}

#[cfg(feature = "jpeg2000")]
fn decode_j2k(p: &J2kParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    crate::j2k::decode_j2k_chunk(p, bytes)
}

#[cfg(not(feature = "jpeg2000"))]
fn decode_j2k(_: &J2kParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "JPEG 2000 decoding requires the jpeg2000 feature".into(),
    ))
}

// A JPEG chunk is a JPEG-compressed NITF block (IC = C3/M3), so it needs
// the NITF block decoder as well as libjpeg-turbo.
#[cfg(all(feature = "jpeg", feature = "nitf"))]
fn decode_jpeg(p: &JpegParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    crate::jbp::image::jpeg_decoder::decode_jpeg_chunk(p, bytes)
}

#[cfg(not(feature = "jpeg"))]
fn decode_jpeg(_: &JpegParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "JPEG decoding requires the jpeg feature".into(),
    ))
}

#[cfg(all(feature = "jpeg", not(feature = "nitf")))]
fn decode_jpeg(_: &JpegParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "JPEG NITF block decoding requires the nitf feature".into(),
    ))
}

#[cfg(feature = "tiff")]
fn decode_tiff(p: &TiffParams, bytes: &[u8]) -> Result<DlTensor, CodecError> {
    crate::tiff::tile_codec::decode_tiff_chunk(p, bytes)
}

#[cfg(not(feature = "tiff"))]
fn decode_tiff(_: &TiffParams, _: &[u8]) -> Result<DlTensor, CodecError> {
    Err(CodecError::Unsupported(
        "TIFF tile decoding requires the tiff feature".into(),
    ))
}
