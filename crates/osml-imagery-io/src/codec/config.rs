//! `CodecConfig`: opaque, versioned decode state for one image's chunks.
//!
//! # Byte format (version 2)
//!
//! `to_bytes` writes `b"OSCC"`, a version byte, a variant tag byte, then the
//! variant's fields in declaration order: integers little-endian, booleans one byte
//! (0 or 1), optional values a presence byte followed by the value, and byte strings
//! a `u32` length followed by the bytes. `from_bytes` rejects trailing bytes, so a
//! token decodes to exactly one configuration. This layout is a compatibility
//! commitment: tokens stored in an index must keep decoding across releases, so a
//! change to any variant's fields is a new version, and older versions stay readable.
//!
//! Version 2 adds the JPEG variant's optional default-table level (after its
//! colour space); every other variant is laid out as in version 1. A version 1
//! JPEG token reads with no default-table level.

use bytes::Bytes;
use std::collections::HashMap;

use crate::error::{CodecError, Error};
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};
use crate::types::PixelType;

const MAGIC: &[u8; 4] = b"OSCC";
const VERSION: u8 = 2;
/// The first version, still read: no JPEG default-table level.
const VERSION_1: u8 = 1;

const TAG_J2K: u8 = 1;
const TAG_JPEG: u8 = 2;
const TAG_JBP_RAW: u8 = 3;
const TAG_TIFF: u8 = 4;
const TAG_DTED: u8 = 5;

// TIFF Compression tag values (TIFF 6.0 p. 30; 32946 is the Adobe Deflate code
// libtiff reads as Deflate).
pub(crate) const TIFF_NONE: u16 = 1;
const TIFF_LZW: u16 = 5;
const TIFF_JPEG: u16 = 7;
const TIFF_DEFLATE: u16 = 8;
const TIFF_ADOBE_DEFLATE: u16 = 32946;
const TIFF_PACKBITS: u16 = 32773;

/// The compression scheme a [`CodecConfig`] decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodecKind {
    /// JPEG 2000 (a codestream or tile-parts plus the main header).
    J2k,
    /// JPEG DCT.
    Jpeg,
    /// Deflate (zlib).
    Deflate,
    /// LZW.
    Lzw,
    /// PackBits run-length encoding.
    PackBits,
    /// No compression: the chunk is the pixels in the format's on-disk layout.
    Uncompressed,
}

/// Opaque, serializable decode state for an image's chunks.
///
/// Returned by [`codec_config`](crate::ImageAssetProvider::codec_config) and consumed
/// by [`decode_tile`](crate::codec::decode_tile). The format-specific parameters are
/// private so that new codecs and parameters are not breaking changes.
/// [`to_bytes`](Self::to_bytes) / [`from_bytes`](Self::from_bytes) round-trip it
/// through a versioned byte token suitable for storing in an index or shipping to
/// another process.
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
/// use osml_imagery_io::codec::{self, ChunkKey, CodecConfig, CodecKind};
///
/// // Ship the token with the chunk ranges, say to a worker process...
/// let token = image.codec_config().unwrap().to_bytes();
///
/// // ...which rebuilds the configuration and decodes chunks without the file.
/// let config = CodecConfig::from_bytes(&token)?;
/// assert_eq!(config.kind(), CodecKind::Uncompressed);
/// let range = image.tile_index().unwrap().get(ChunkKey::new(0, 0)).unwrap().ranges()[0].clone();
/// let pixels = codec::decode_tile(&config, &file[range.start as usize..range.end as usize])?;
/// assert_eq!(pixels.shape(), [1, 32, 32]);
///
/// assert!(CodecConfig::from_bytes(b"not a token").is_err());
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecConfig {
    params: Params,
}

/// Per-format decode parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Params {
    J2k(J2kParams),
    Jpeg(JpegParams),
    JbpRaw(JbpRawParams),
    Tiff(TiffParams),
    Dted(DtedParams),
}

/// JPEG 2000: a complete codestream, or tile-parts decoded against a main header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct J2kParams {
    /// Main header (SOC..first SOT) that tile-part chunks are decoded against. `None`:
    /// each chunk is a complete codestream.
    pub main_header: Option<Vec<u8>>,
    /// Resolution level to decode (0 = full).
    pub resolution_level: u32,
    /// Output dtype; `None` derives it from the codestream's precision and signedness.
    pub pixel_type: Option<PixelType>,
}

/// One JBP JPEG (IC = C3) block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JpegParams {
    pub bits_per_pixel: u8,
    pub num_bands: u32,
    pub block_width: u32,
    pub block_height: u32,
    pub imode: InterleaveMode,
    pub color_space: JpegColor,
    /// The MIL-STD-188-198A default-table quality level (1-5) the image's
    /// COMRAT selects, supplied to a stream that leaves its tables out.
    pub default_tables: Option<u8>,
}

/// JPEG color space, independent of the `jpeg` feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JpegColor {
    Grayscale,
    Rgb,
    YCbCr601,
}

impl JpegColor {
    /// The byte `codec_configuration()["color_space"]` has always carried.
    pub(crate) fn code(self) -> u8 {
        match self {
            JpegColor::Grayscale => 0,
            JpegColor::Rgb => 1,
            JpegColor::YCbCr601 => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => JpegColor::Grayscale,
            1 => JpegColor::Rgb,
            2 => JpegColor::YCbCr601,
            _ => return None,
        })
    }
}

/// One uncompressed JBP (IC = NC) block in its on-disk layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JbpRawParams {
    pub nbpp: u8,
    pub abpp: u8,
    pub pvtype: PixelValueType,
    pub imode: InterleaveMode,
    /// The image's band count (`NBANDS`/`XBANDS`).
    pub nbands: u32,
    pub pjust: PixelJustification,
    pub block_width: u32,
    pub block_height: u32,
    /// Each chunk is one band's block (`IMODE = S` from a `TileIndex`).
    pub band_separated: bool,
}

/// One TIFF tile or strip, decoded by framing it as a single-tile TIFF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TiffParams {
    pub compression: u16,
    pub bits_per_sample: u16,
    pub samples_per_pixel: u16,
    pub photometric: u16,
    pub planar_config: u16,
    /// `None`: no Predictor tag (its compression defines none).
    pub predictor: Option<u16>,
    pub tile_width: u32,
    pub tile_height: u32,
    pub sample_format: u16,
    pub jpeg_tables: Option<Vec<u8>>,
    /// Each chunk is one plane of a planar image (`PlanarConfiguration = 2`).
    pub band_separated: bool,
    /// Rows in the final strip of a stripped image whose height is not a multiple
    /// of `RowsPerStrip`: that strip is stored clipped (TIFF 6.0 p. 39), so a chunk
    /// may hold this many rows instead of `tile_height`.
    pub short_final_rows: Option<u32>,
}

/// The data records of a DTED file (MIL-PRF-89020B §3.13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DtedParams {
    pub num_lat_points: u32,
    pub num_lon_lines: u32,
    pub record_size: u32,
    /// Rows/columns discarded from the output: `[top, bottom, left, right]`.
    pub trim: [u32; 4],
}

impl CodecConfig {
    pub(crate) fn new(params: Params) -> Self {
        CodecConfig { params }
    }

    pub(crate) fn params(&self) -> &Params {
        &self.params
    }

    /// The compression scheme this configuration decodes.
    pub fn kind(&self) -> CodecKind {
        match &self.params {
            Params::J2k(_) => CodecKind::J2k,
            Params::Jpeg(_) => CodecKind::Jpeg,
            Params::JbpRaw(_) | Params::Dted(_) => CodecKind::Uncompressed,
            Params::Tiff(p) => match p.compression {
                TIFF_JPEG => CodecKind::Jpeg,
                TIFF_LZW => CodecKind::Lzw,
                TIFF_DEFLATE | TIFF_ADOBE_DEFLATE => CodecKind::Deflate,
                TIFF_PACKBITS => CodecKind::PackBits,
                // TIFF_NONE. Builders produce only the codes above; a `from_bytes`
                // token may carry another code, which decodes as libtiff allows.
                _ => CodecKind::Uncompressed,
            },
        }
    }

    /// Serializes the configuration to a versioned byte token.
    pub fn to_bytes(&self) -> Bytes {
        let mut w = Writer(Vec::with_capacity(64));
        w.0.extend_from_slice(MAGIC);
        w.u8(VERSION);
        match &self.params {
            Params::J2k(p) => {
                w.u8(TAG_J2K);
                w.opt_blob(p.main_header.as_deref());
                w.u32(p.resolution_level);
                match p.pixel_type {
                    None => w.u8(0),
                    Some(t) => {
                        w.u8(1);
                        w.u8(pixel_type_code(t));
                    }
                }
            }
            Params::Jpeg(p) => {
                w.u8(TAG_JPEG);
                w.u8(p.bits_per_pixel);
                w.u32(p.num_bands);
                w.u32(p.block_width);
                w.u32(p.block_height);
                w.u8(p.imode.to_char() as u8);
                w.u8(p.color_space.code());
                match p.default_tables {
                    None => w.u8(0),
                    Some(level) => {
                        w.u8(1);
                        w.u8(level);
                    }
                }
            }
            Params::JbpRaw(p) => {
                w.u8(TAG_JBP_RAW);
                w.u8(p.nbpp);
                w.u8(p.abpp);
                w.u8(pvtype_code(p.pvtype));
                w.u8(p.imode.to_char() as u8);
                w.u32(p.nbands);
                w.u8(p.pjust.to_char() as u8);
                w.u32(p.block_width);
                w.u32(p.block_height);
                w.bool(p.band_separated);
            }
            Params::Tiff(p) => {
                w.u8(TAG_TIFF);
                w.u16(p.compression);
                w.u16(p.bits_per_sample);
                w.u16(p.samples_per_pixel);
                w.u16(p.photometric);
                w.u16(p.planar_config);
                match p.predictor {
                    None => w.u8(0),
                    Some(v) => {
                        w.u8(1);
                        w.u16(v);
                    }
                }
                w.u32(p.tile_width);
                w.u32(p.tile_height);
                w.u16(p.sample_format);
                w.opt_blob(p.jpeg_tables.as_deref());
                w.bool(p.band_separated);
                match p.short_final_rows {
                    None => w.u8(0),
                    Some(v) => {
                        w.u8(1);
                        w.u32(v);
                    }
                }
            }
            Params::Dted(p) => {
                w.u8(TAG_DTED);
                w.u32(p.num_lat_points);
                w.u32(p.num_lon_lines);
                w.u32(p.record_size);
                for t in p.trim {
                    w.u32(t);
                }
            }
        }
        Bytes::from(w.0)
    }

    /// Parses a token written by [`to_bytes`](Self::to_bytes).
    ///
    /// Parsing validates the token's structure, not the sizes it declares: a
    /// well-formed token may describe an enormous block, and
    /// [`decode_tile`](crate::codec::decode_tile) allocates what it declares. Treat
    /// tokens as trusted input (see [`decode_tile`'s *Trust*
    /// section](crate::codec::decode_tile#trust)).
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidData`](crate::ErrorKind::InvalidData) if `b` is not a
    /// well-formed token; [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if
    /// it is a version this build does not know.
    pub fn from_bytes(b: &[u8]) -> crate::Result<Self> {
        Self::parse(b).map_err(Error::from)
    }

    fn parse(b: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader { b, pos: 0 };
        if r.take(4)? != MAGIC {
            return Err(malformed("missing OSCC magic"));
        }
        let version = r.u8()?;
        if version != VERSION && version != VERSION_1 {
            return Err(CodecError::Unsupported(format!(
                "CodecConfig version {version} (this build reads versions {VERSION_1}-{VERSION})"
            )));
        }
        let params = match r.u8()? {
            TAG_J2K => {
                let main_header = r.opt_blob()?;
                let resolution_level = r.u32()?;
                let pixel_type = match r.u8()? {
                    0 => None,
                    1 => Some(
                        pixel_type_from_code(r.u8()?)
                            .ok_or_else(|| malformed("unknown pixel type"))?,
                    ),
                    _ => return Err(malformed("bad optional flag")),
                };
                Params::J2k(J2kParams {
                    main_header,
                    resolution_level,
                    pixel_type,
                })
            }
            TAG_JPEG => Params::Jpeg(JpegParams {
                bits_per_pixel: r.u8()?,
                num_bands: r.u32()?,
                block_width: r.u32()?,
                block_height: r.u32()?,
                imode: r.imode()?,
                color_space: JpegColor::from_code(r.u8()?)
                    .ok_or_else(|| malformed("unknown JPEG color space"))?,
                default_tables: if version == VERSION_1 {
                    None
                } else {
                    match r.u8()? {
                        0 => None,
                        1 => match r.u8()? {
                            level @ 1..=5 => Some(level),
                            _ => return Err(malformed("JPEG default-table level outside 1-5")),
                        },
                        _ => return Err(malformed("bad optional flag")),
                    }
                },
            }),
            TAG_JBP_RAW => Params::JbpRaw(JbpRawParams {
                nbpp: r.u8()?,
                abpp: r.u8()?,
                pvtype: pvtype_from_code(r.u8()?).ok_or_else(|| malformed("unknown PVTYPE"))?,
                imode: r.imode()?,
                nbands: r.u32()?,
                pjust: PixelJustification::from_char(r.u8()? as char)
                    .map_err(|_| malformed("unknown PJUST"))?,
                block_width: r.u32()?,
                block_height: r.u32()?,
                band_separated: r.bool()?,
            }),
            TAG_TIFF => Params::Tiff(TiffParams {
                compression: r.u16()?,
                bits_per_sample: r.u16()?,
                samples_per_pixel: r.u16()?,
                photometric: r.u16()?,
                planar_config: r.u16()?,
                predictor: match r.u8()? {
                    0 => None,
                    1 => Some(r.u16()?),
                    _ => return Err(malformed("bad optional flag")),
                },
                tile_width: r.u32()?,
                tile_height: r.u32()?,
                sample_format: r.u16()?,
                jpeg_tables: r.opt_blob()?,
                band_separated: r.bool()?,
                short_final_rows: match r.u8()? {
                    0 => None,
                    1 => Some(r.u32()?),
                    _ => return Err(malformed("bad optional flag")),
                },
            }),
            TAG_DTED => Params::Dted(DtedParams {
                num_lat_points: r.u32()?,
                num_lon_lines: r.u32()?,
                record_size: r.u32()?,
                trim: [r.u32()?, r.u32()?, r.u32()?, r.u32()?],
            }),
            tag => return Err(malformed(&format!("unknown codec tag {tag}"))),
        };
        if r.pos != b.len() {
            return Err(malformed("trailing bytes"));
        }
        Ok(CodecConfig { params })
    }

    /// The configuration as the string-keyed byte map `codec_configuration()` has
    /// always returned to Python; `None` where that method returned `None`.
    ///
    /// Not covered by semver: it exists so the Python binding's
    /// `codec_configuration()` keeps its shape for `zarr_codecs.py` and
    /// `virtualizarr_parsers.py`, and will go when they move to `to_bytes`.
    #[doc(hidden)]
    pub fn legacy_map(&self) -> Option<HashMap<String, Vec<u8>>> {
        let mut m = HashMap::new();
        let mut put = |k: &str, v: Vec<u8>| {
            m.insert(k.to_string(), v);
        };
        match &self.params {
            Params::J2k(p) => put("main_header", p.main_header.clone()?),
            Params::Jpeg(p) => {
                put("bits_per_pixel", vec![p.bits_per_pixel]);
                put("num_bands", p.num_bands.to_le_bytes().to_vec());
                put("block_width", p.block_width.to_le_bytes().to_vec());
                put("block_height", p.block_height.to_le_bytes().to_vec());
                put("imode", vec![p.imode.to_char() as u8]);
                put("color_space", vec![p.color_space.code()]);
                if let Some(level) = p.default_tables {
                    put("default_tables", vec![level]);
                }
            }
            Params::JbpRaw(p) => {
                put("nbpp", vec![p.nbpp]);
                put("abpp", vec![p.abpp]);
                put("pvtype", p.pvtype.to_str().trim().as_bytes().to_vec());
                put("imode", vec![p.imode.to_char() as u8]);
                put("nbands", p.nbands.to_le_bytes().to_vec());
                put("pjust", vec![p.pjust.to_char() as u8]);
            }
            Params::Tiff(p) => {
                // Single-band uncompressed tiles are the pixels already: Python reads
                // them with no codec, which keeps that read zero-copy.
                if p.compression == TIFF_NONE && p.samples_per_pixel <= 1 {
                    return None;
                }
                put("compression", p.compression.to_le_bytes().to_vec());
                put("bits_per_sample", p.bits_per_sample.to_le_bytes().to_vec());
                put(
                    "samples_per_pixel",
                    p.samples_per_pixel.to_le_bytes().to_vec(),
                );
                put("photometric", p.photometric.to_le_bytes().to_vec());
                put("planar_config", p.planar_config.to_le_bytes().to_vec());
                if let Some(pred) = p.predictor {
                    put("predictor", pred.to_le_bytes().to_vec());
                }
                put("tile_width", p.tile_width.to_le_bytes().to_vec());
                put("tile_height", p.tile_height.to_le_bytes().to_vec());
                put("sample_format", p.sample_format.to_le_bytes().to_vec());
                if let Some(t) = &p.jpeg_tables {
                    put("jpeg_tables", t.clone());
                }
            }
            Params::Dted(p) => {
                put("dted_codec", Vec::new());
                put("num_lat_points", p.num_lat_points.to_le_bytes().to_vec());
                put("num_lon_lines", p.num_lon_lines.to_le_bytes().to_vec());
                put("record_size", p.record_size.to_le_bytes().to_vec());
            }
        }
        Some(m)
    }
}

impl std::str::FromStr for JpegColor {
    type Err = CodecError;

    /// Parses the Python `decode_jpeg` color-space names.
    fn from_str(s: &str) -> Result<Self, CodecError> {
        match s {
            "MONO" => Ok(JpegColor::Grayscale),
            "RGB" => Ok(JpegColor::Rgb),
            "YCbCr601" => Ok(JpegColor::YCbCr601),
            _ => Err(CodecError::InvalidInput(format!(
                "Invalid color space '{s}'. Expected: MONO, RGB, or YCbCr601"
            ))),
        }
    }
}

fn malformed(what: &str) -> CodecError {
    CodecError::InvalidFormat(format!("malformed CodecConfig bytes: {what}"))
}

// Stable codes for the token; never renumber.
fn pixel_type_code(t: PixelType) -> u8 {
    match t {
        PixelType::UInt8 => 1,
        PixelType::Int8 => 2,
        PixelType::UInt16 => 3,
        PixelType::Int16 => 4,
        PixelType::UInt32 => 5,
        PixelType::Int32 => 6,
        PixelType::Float32 => 7,
        PixelType::Float64 => 8,
        PixelType::Complex64 => 9,
    }
}

fn pixel_type_from_code(c: u8) -> Option<PixelType> {
    Some(match c {
        1 => PixelType::UInt8,
        2 => PixelType::Int8,
        3 => PixelType::UInt16,
        4 => PixelType::Int16,
        5 => PixelType::UInt32,
        6 => PixelType::Int32,
        7 => PixelType::Float32,
        8 => PixelType::Float64,
        9 => PixelType::Complex64,
        _ => return None,
    })
}

fn pvtype_code(p: PixelValueType) -> u8 {
    match p {
        PixelValueType::UnsignedInt => 1,
        PixelValueType::SignedInt => 2,
        PixelValueType::Real => 3,
        PixelValueType::Complex => 4,
        PixelValueType::BiLevel => 5,
    }
}

fn pvtype_from_code(c: u8) -> Option<PixelValueType> {
    Some(match c {
        1 => PixelValueType::UnsignedInt,
        2 => PixelValueType::SignedInt,
        3 => PixelValueType::Real,
        4 => PixelValueType::Complex,
        5 => PixelValueType::BiLevel,
        _ => return None,
    })
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn opt_blob(&mut self, v: Option<&[u8]>) {
        match v {
            None => self.u8(0),
            Some(b) => {
                self.u8(1);
                // Blobs are headers and tables, far below 4 GiB.
                self.u32(u32::try_from(b.len()).expect("CodecConfig blob exceeds 4 GiB"));
                self.0.extend_from_slice(b);
            }
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| malformed("truncated"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, CodecError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(malformed("bad boolean")),
        }
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn imode(&mut self) -> Result<InterleaveMode, CodecError> {
        InterleaveMode::from_char(self.u8()? as char).map_err(|_| malformed("unknown IMODE"))
    }
    fn opt_blob(&mut self) -> Result<Option<Vec<u8>>, CodecError> {
        match self.u8()? {
            0 => Ok(None),
            1 => {
                // `take` bounds the length by the input, so a hostile length
                // cannot trigger a large allocation.
                let len = self.u32()? as usize;
                Ok(Some(self.take(len)?.to_vec()))
            }
            _ => Err(malformed("bad optional flag")),
        }
    }
}
