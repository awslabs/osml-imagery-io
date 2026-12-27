//! The [`Format`] enum: format names, file extensions, and content sniffing.
//!
//! Read detection order is explicit format, then magic bytes ([`Format::sniff`]),
//! then extension ([`Format::from_path`]). Every variant exists regardless of
//! which codec features the crate was built with; opening a format whose codec
//! is compiled out is an `Unsupported` error at open time, not a missing variant.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use crate::error::{CodecError, Error};
use crate::j2k::{J2K_SOC, JP2_SIGNATURE};

/// NITF 2.1 file header magic (`FHDR` + `FVER`). Shared with the JBP reader,
/// which is feature-gated, so the constant lives here where sniffing can
/// always see it — as do the NSIF and PNG signatures below.
pub(crate) const NITF21_MAGIC: &[u8; 9] = b"NITF02.10";

/// NSIF 1.0 file header magic (`FHDR` + `FVER`).
pub(crate) const NSIF10_MAGIC: &[u8; 9] = b"NSIF01.00";

/// NSIF 01.01 file header magic (`FHDR` + `FVER`), the NSIF version JBP-2024.1
/// profiles alongside NITF 02.10 (JBP §5.11.1.1, §5.11.1.2).
pub(crate) const NSIF11_MAGIC: &[u8; 9] = b"NSIF01.01";

/// The 8-byte PNG file signature.
pub(crate) const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// JPEG SOI (Start of Image) marker. Shared with the JPEG reader, which is
/// feature-gated, so the constant lives here where sniffing can always see it.
pub(crate) const JPEG_SOI: [u8; 2] = [0xFF, 0xD8];

/// The DTED User Header Label sentinel that opens every DTED file
/// (MIL-PRF-89020B, UHL record, field 1).
pub(crate) const DTED_UHL: &[u8; 3] = b"UHL";

/// Number of leading bytes [`Format::sniff`] needs to recognize every format.
/// Read detection fetches this many bytes before sniffing.
pub(crate) const SNIFF_LEN: usize = 16;

/// TIFF byte order, from the 4-byte TIFF / BigTIFF header.
///
/// Shared with the TIFF reader, which is feature-gated.
pub(crate) fn tiff_byte_order(head: &[u8]) -> Option<&'static str> {
    match head.get(..4)? {
        [0x49, 0x49, 0x2A, 0x00] | [0x49, 0x49, 0x2B, 0x00] => Some("LittleEndian"),
        [0x4D, 0x4D, 0x00, 0x2A] | [0x4D, 0x4D, 0x00, 0x2B] => Some("BigEndian"),
        _ => None,
    }
}

/// An image file format the library reads or writes.
///
/// [`FromStr`] accepts every format alias the Python `IO.open(format=…)` API
/// accepts (case-insensitive): `nitf`, `nitf21`, `nitf2.1`, `jbp`, `nsif`,
/// `nsif10`, `nsif1.0`, `nsif11`, `nsif1.1`, `tiff`, `tif`, `gtif`, `gtiff`,
/// `geotiff`, `jpeg2000`, `j2k`, `jp2`, `jpeg`, `jpg`, `png`, `dted`,
/// `dt0`–`dt5`, `avg`, `min`, `max`.
///
/// ```
/// use osml_imagery_io::Format;
///
/// assert_eq!(Format::sniff(b"NITF02.10..."), Some(Format::Nitf));
/// assert_eq!(Format::sniff(b"II*\0"), Some(Format::Tiff));
/// assert_eq!(Format::from_path("scene.ntf.r2"), Some(Format::Nitf)); // R-set suffix
/// assert_eq!(Format::from_extension(".TIF"), Some(Format::Tiff));
/// assert_eq!("GeoTIFF".parse::<Format>()?, Format::Tiff);
/// assert_eq!(Format::Jpeg2000.name(), "jpeg2000");
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// NITF 2.1. On read, also accepts NSIF files.
    Nitf,
    /// NSIF (`NSIF01.00` and `NSIF01.01`). Distinct from [`Format::Nitf`]
    /// because the writer needs it. Written as `NSIF01.01` unless the file
    /// metadata's `FVER` is `01.00`, so a copy keeps the source's version.
    Nsif,
    /// NSIF 1.0 (`NSIF01.00`), named explicitly: always written as
    /// `NSIF01.00`, whatever the file metadata's `FVER`. On read, the same as
    /// [`Format::Nsif`]; detection never returns it.
    Nsif10,
    /// NSIF 01.01 (`NSIF01.01`), named explicitly: always written as
    /// `NSIF01.01`, whatever the file metadata's `FVER`. On read, the same as
    /// [`Format::Nsif`]; detection never returns it.
    Nsif11,
    /// TIFF, GeoTIFF, COG, and BigTIFF.
    Tiff,
    /// JPEG 2000: raw codestreams and JP2 containers alike.
    Jpeg2000,
    /// JPEG (JFIF / baseline and progressive).
    Jpeg,
    /// PNG.
    Png,
    /// DTED levels 0–2.
    Dted,
}

impl Format {
    /// Maps a file extension (case-insensitive, with or without a leading `.`)
    /// to its format.
    ///
    /// `ntf`/`nitf`/`hr1`–`hr8` → `Nitf`; `nsf`/`nsif` → `Nsif`;
    /// `tif`/`tiff`/`gtif`/`gtiff` → `Tiff`; `j2k`/`jp2` → `Jpeg2000`;
    /// `jpg`/`jpeg` → `Jpeg`; `png` → `Png`; `dt0`–`dt5`/`avg`/`min`/`max` → `Dted`.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.strip_prefix('.').unwrap_or(ext).to_ascii_lowercase();
        Some(match ext.as_str() {
            "ntf" | "nitf" | "hr1" | "hr2" | "hr3" | "hr4" | "hr5" | "hr6" | "hr7" | "hr8" => {
                Format::Nitf
            }
            "nsf" | "nsif" => Format::Nsif,
            "tif" | "tiff" | "gtif" | "gtiff" => Format::Tiff,
            "j2k" | "jp2" => Format::Jpeg2000,
            "jpg" | "jpeg" => Format::Jpeg,
            "png" => Format::Png,
            "dt0" | "dt1" | "dt2" | "dt3" | "dt4" | "dt5" | "avg" | "min" | "max" => Format::Dted,
            _ => return None,
        })
    }

    /// Maps a path to its format by extension, stripping an R-set `.rN`
    /// suffix first (so `image.ntf.r1` is `Nitf`).
    pub fn from_path(p: impl AsRef<Path>) -> Option<Self> {
        let name = p.as_ref().file_name()?.to_str()?;
        let name = strip_rset_suffix(name);
        let (_, ext) = name.rsplit_once('.')?;
        Self::from_extension(ext)
    }

    /// Identifies a format from the leading bytes of a file.
    ///
    /// Needs at most the first 16 bytes; a shorter `head` recognizes whatever
    /// its length allows. Distinguishes NITF 2.1 (`NITF02.10`) from NSIF
    /// (`NSIF01.00` or `NSIF01.01`), and recognizes both a JP2 container
    /// (signature box) and a raw J2K codestream (SOC marker) as `Jpeg2000`.
    /// Returns `None` when no signature matches.
    pub fn sniff(head: &[u8]) -> Option<Self> {
        if head.starts_with(NITF21_MAGIC) {
            Some(Format::Nitf)
        } else if head.starts_with(NSIF10_MAGIC) || head.starts_with(NSIF11_MAGIC) {
            Some(Format::Nsif)
        } else if tiff_byte_order(head).is_some() {
            Some(Format::Tiff)
        } else if head.starts_with(&JP2_SIGNATURE) || head.starts_with(&J2K_SOC) {
            Some(Format::Jpeg2000)
        } else if head.starts_with(&PNG_SIGNATURE) {
            Some(Format::Png)
        } else if head.len() >= 3 && head.starts_with(&JPEG_SOI) && head[2] == 0xFF {
            // The JPEG reader requires a marker segment right after SOI.
            Some(Format::Jpeg)
        } else if head.starts_with(DTED_UHL) {
            Some(Format::Dted)
        } else {
            None
        }
    }

    /// The canonical lowercase name, accepted back by [`FromStr`].
    pub fn name(&self) -> &'static str {
        match self {
            Format::Nitf => "nitf",
            Format::Nsif => "nsif",
            Format::Nsif10 => "nsif10",
            Format::Nsif11 => "nsif11",
            Format::Tiff => "tiff",
            Format::Jpeg2000 => "jpeg2000",
            Format::Jpeg => "jpeg",
            Format::Png => "png",
            Format::Dted => "dted",
        }
    }
}

impl Format {
    /// `Unsupported`, naming the missing cargo feature, when this format's
    /// reader and writer are compiled out.
    pub(crate) fn ensure_supported(self) -> Result<(), CodecError> {
        let missing: Option<(&str, &str)> = match self {
            #[cfg(not(feature = "tiff"))]
            Format::Tiff => Some(("TIFF", "tiff")),
            #[cfg(not(feature = "jpeg2000"))]
            Format::Jpeg2000 => Some(("JPEG 2000", "jpeg2000")),
            #[cfg(not(feature = "jpeg"))]
            Format::Jpeg => Some(("JPEG", "jpeg")),
            #[cfg(not(feature = "png"))]
            Format::Png => Some(("PNG", "png")),
            #[cfg(not(feature = "dted"))]
            Format::Dted => Some(("DTED", "dted")),
            #[cfg(not(feature = "nitf"))]
            Format::Nitf | Format::Nsif | Format::Nsif10 | Format::Nsif11 => {
                Some(("NITF/NSIF", "nitf"))
            }
            #[allow(unreachable_patterns)] // every format compiled out
            _ => None,
        };
        match missing {
            Some((what, feature)) => Err(CodecError::Unsupported(format!(
                "{what} support not enabled (built without the '{feature}' feature)"
            ))),
            None => Ok(()),
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Format {
    type Err = Error;

    /// Parses a format name or alias, case-insensitively. An unknown name is an
    /// [`ErrorKind::Unsupported`](crate::error::ErrorKind::Unsupported) error.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "nitf" | "nitf21" | "nitf2.1" | "jbp" => Format::Nitf,
            "nsif" => Format::Nsif,
            "nsif10" | "nsif1.0" => Format::Nsif10,
            "nsif11" | "nsif1.1" => Format::Nsif11,
            "tiff" | "tif" | "gtif" | "gtiff" | "geotiff" => Format::Tiff,
            "jpeg2000" | "j2k" | "jp2" => Format::Jpeg2000,
            "jpeg" | "jpg" => Format::Jpeg,
            "png" => Format::Png,
            "dted" | "dt0" | "dt1" | "dt2" | "dt3" | "dt4" | "dt5" | "avg" | "min" | "max" => {
                Format::Dted
            }
            _ => {
                return Err(CodecError::Unsupported(format!("unknown format '{s}'")).into());
            }
        })
    }
}

/// Strips a trailing R-set `.rN` suffix (`N` one or more digits) from a file name.
fn strip_rset_suffix(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((base, suffix))
            if suffix.len() >= 2
                && suffix.starts_with('r')
                && suffix[1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    // ---------------------------------------------------------------- FromStr

    #[test]
    fn from_str_accepts_every_python_alias() {
        let cases: &[(&str, Format)] = &[
            ("nitf", Format::Nitf),
            ("nitf21", Format::Nitf),
            ("nitf2.1", Format::Nitf),
            ("jbp", Format::Nitf),
            ("nsif", Format::Nsif),
            ("nsif10", Format::Nsif10),
            ("nsif1.0", Format::Nsif10),
            ("nsif11", Format::Nsif11),
            ("nsif1.1", Format::Nsif11),
            ("tiff", Format::Tiff),
            ("tif", Format::Tiff),
            ("gtif", Format::Tiff),
            ("gtiff", Format::Tiff),
            ("geotiff", Format::Tiff),
            ("jpeg2000", Format::Jpeg2000),
            ("j2k", Format::Jpeg2000),
            ("jp2", Format::Jpeg2000),
            ("jpeg", Format::Jpeg),
            ("jpg", Format::Jpeg),
            ("png", Format::Png),
            ("dted", Format::Dted),
            ("dt0", Format::Dted),
            ("dt1", Format::Dted),
            ("dt2", Format::Dted),
            ("dt3", Format::Dted),
            ("dt4", Format::Dted),
            ("dt5", Format::Dted),
            ("avg", Format::Dted),
            ("min", Format::Dted),
            ("max", Format::Dted),
        ];
        for (alias, expected) in cases {
            assert_eq!(alias.parse::<Format>().unwrap(), *expected, "{alias}");
            let upper = alias.to_ascii_uppercase();
            assert_eq!(upper.parse::<Format>().unwrap(), *expected, "{upper}");
        }
    }

    #[test]
    fn from_str_rejects_unknown_as_unsupported() {
        let err = "bmp".parse::<Format>().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Unsupported);
        assert!(err.to_string().contains("bmp"));
        assert!("".parse::<Format>().is_err());
    }

    #[test]
    fn name_round_trips_and_displays() {
        let all = [
            Format::Nitf,
            Format::Nsif,
            Format::Nsif10,
            Format::Nsif11,
            Format::Tiff,
            Format::Jpeg2000,
            Format::Jpeg,
            Format::Png,
            Format::Dted,
        ];
        for f in all {
            assert_eq!(f.name().parse::<Format>().unwrap(), f);
            assert_eq!(f.to_string(), f.name());
        }
    }

    // ------------------------------------------------------------- extensions

    #[test]
    fn extension_table_matches_design() {
        let cases: &[(&str, Format)] = &[
            ("ntf", Format::Nitf),
            ("nitf", Format::Nitf),
            ("nsf", Format::Nsif),
            ("nsif", Format::Nsif),
            ("tif", Format::Tiff),
            ("tiff", Format::Tiff),
            ("gtif", Format::Tiff),
            ("gtiff", Format::Tiff),
            ("j2k", Format::Jpeg2000),
            ("jp2", Format::Jpeg2000),
            ("jpg", Format::Jpeg),
            ("jpeg", Format::Jpeg),
            ("png", Format::Png),
            ("avg", Format::Dted),
            ("min", Format::Dted),
            ("max", Format::Dted),
        ];
        for (ext, expected) in cases {
            assert_eq!(Format::from_extension(ext), Some(*expected), "{ext}");
        }
        for n in 1..=8 {
            assert_eq!(
                Format::from_extension(&format!("hr{n}")),
                Some(Format::Nitf)
            );
        }
        for n in 0..=5 {
            assert_eq!(
                Format::from_extension(&format!("dt{n}")),
                Some(Format::Dted)
            );
        }
    }

    #[test]
    fn extension_is_case_insensitive_and_dot_tolerant() {
        assert_eq!(Format::from_extension("NTF"), Some(Format::Nitf));
        assert_eq!(Format::from_extension(".TiF"), Some(Format::Tiff));
    }

    #[test]
    fn unknown_extensions_are_none() {
        for ext in ["", "hr0", "hr9", "dt6", "bmp", "geotiff", "jpeg2000", "r1"] {
            assert_eq!(Format::from_extension(ext), None, "{ext}");
        }
    }

    #[test]
    fn from_path_uses_extension_and_strips_rset_suffix() {
        assert_eq!(Format::from_path("a/b/image.ntf"), Some(Format::Nitf));
        assert_eq!(Format::from_path("image.ntf.r1"), Some(Format::Nitf));
        assert_eq!(Format::from_path("image.NTF.r12"), Some(Format::Nitf));
        assert_eq!(Format::from_path("cog.TIF"), Some(Format::Tiff));
        assert_eq!(Format::from_path("tile.dt2"), Some(Format::Dted));
        assert_eq!(Format::from_path("image.r1.png"), Some(Format::Png));
        // `.r` with no digits is not an R-set suffix.
        assert_eq!(Format::from_path("image.ntf.r"), None);
        assert_eq!(Format::from_path("image.ntf.rx"), None);
        assert_eq!(Format::from_path("image.r1"), None);
        assert_eq!(Format::from_path("noext"), None);
        assert_eq!(Format::from_path(""), None);
    }

    // ---------------------------------------------------------------- sniffing

    fn padded(prefix: &[u8]) -> Vec<u8> {
        let mut v = prefix.to_vec();
        v.resize(SNIFF_LEN.max(prefix.len()), 0);
        v
    }

    #[test]
    fn sniff_identifies_every_format() {
        let cases: &[(&[u8], Format)] = &[
            (b"NITF02.10", Format::Nitf),
            (b"NSIF01.00", Format::Nsif),
            (b"NSIF01.01", Format::Nsif),
            (&[0x49, 0x49, 0x2A, 0x00], Format::Tiff),
            (&[0x4D, 0x4D, 0x00, 0x2A], Format::Tiff),
            (&[0x49, 0x49, 0x2B, 0x00], Format::Tiff), // BigTIFF LE
            (&[0x4D, 0x4D, 0x00, 0x2B], Format::Tiff), // BigTIFF BE
            (&JP2_SIGNATURE, Format::Jpeg2000),
            (&[0xFF, 0x4F, 0xFF, 0x51], Format::Jpeg2000), // SOC + SIZ
            (&PNG_SIGNATURE, Format::Png),
            (&[0xFF, 0xD8, 0xFF, 0xE0], Format::Jpeg),
            (b"UHL1", Format::Dted),
        ];
        for (head, expected) in cases {
            assert_eq!(Format::sniff(&padded(head)), Some(*expected), "{head:02X?}");
            // The bare signature, without padding, is enough.
            assert_eq!(Format::sniff(head), Some(*expected), "{head:02X?}");
        }
    }

    #[test]
    fn sniff_distinguishes_nitf_from_nsif() {
        assert_eq!(Format::sniff(b"NITF02.10000000"), Some(Format::Nitf));
        assert_eq!(Format::sniff(b"NSIF01.00000000"), Some(Format::Nsif));
        assert_eq!(Format::sniff(b"NSIF01.01000000"), Some(Format::Nsif));
        // Unsupported versions are not recognized.
        assert_eq!(Format::sniff(b"NITF02.00000000"), None);
        assert_eq!(Format::sniff(b"NSIF01.02000000"), None);
    }

    #[test]
    fn sniff_jp2_container_and_raw_codestream_are_both_jpeg2000() {
        let mut jp2 = JP2_SIGNATURE.to_vec();
        jp2.extend_from_slice(&[0, 0, 0, 0x14, b'f', b't', b'y', b'p']);
        assert_eq!(Format::sniff(&jp2), Some(Format::Jpeg2000));
        assert_eq!(Format::sniff(&J2K_SOC), Some(Format::Jpeg2000));
    }

    #[test]
    fn sniff_rejects_near_misses_and_short_input() {
        for head in [
            &b""[..],
            b"N",
            b"NITF",
            b"II",
            &[0x49, 0x49, 0x2A, 0x01],
            &[0x49, 0x4D, 0x2A, 0x00],
            &[0xFF, 0xD8],       // SOI without a following marker
            &[0xFF, 0xD8, 0x00], // SOI followed by a non-marker byte
            &PNG_SIGNATURE[..7],
            b"UH",
            b"GIF89a",
            &[0u8; SNIFF_LEN],
        ] {
            assert_eq!(Format::sniff(head), None, "{head:02X?}");
        }
    }

    #[test]
    fn sniff_matches_real_fixtures() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/unit");
        let mut checked = 0;
        for entry in walk(&dir) {
            let Some(by_ext) = Format::from_path(&entry) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&entry) else {
                continue;
            };
            let head = &bytes[..bytes.len().min(SNIFF_LEN)];
            let sniffed = Format::sniff(head);
            // `.nsf`/`.nsif` may carry either header; `Nitf` on read accepts both.
            let ok = match (by_ext, sniffed) {
                (Format::Nitf | Format::Nsif, Some(Format::Nitf | Format::Nsif)) => true,
                (want, Some(got)) => want == got,
                (_, None) => false,
            };
            // Unit data deliberately includes malformed files; only count files
            // that sniff as *something*, and require that to agree with the
            // extension.
            if sniffed.is_some() {
                assert!(
                    ok,
                    "{}: ext {by_ext:?}, sniffed {sniffed:?}",
                    entry.display()
                );
                checked += 1;
            }
        }
        assert!(checked > 0, "no fixtures found under {}", dir.display());
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return out;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn tiff_byte_order_reports_endianness() {
        assert_eq!(
            tiff_byte_order(&[0x49, 0x49, 0x2A, 0x00]),
            Some("LittleEndian")
        );
        assert_eq!(
            tiff_byte_order(&[0x4D, 0x4D, 0x00, 0x2B]),
            Some("BigEndian")
        );
        assert_eq!(tiff_byte_order(&[0x49, 0x49, 0x2A]), None);
    }
}
