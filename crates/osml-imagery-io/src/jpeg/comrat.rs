//! The COMRAT code of a JPEG DCT image (IC=C3, M3, C5, M5, I1), and the
//! default tables it selects.
//!
//! JBP Table 5.13-6 gives COMRAT the form `XX.Y`: `XX` is the image data type
//! (00 general purpose, 01 VIS, 02 IR, 03 SAR, 04 downsampled JPEG) and `Y` the
//! quality level 1-5 of the default tables the JPEG streams were coded with,
//! or 0 for custom tables, which the streams then carry. COMRAT is not a JPEG
//! quality factor: an encoder that does not use the default tables takes its
//! quality from elsewhere (the writer's `JPEG_QUALITY` hint).
//!
//! MIL-STD-188-198A defines default tables for one combination only: 8-bit
//! gray scale imagery of data type 0, with the quantization tables of Appendix A
//! Table A-I and the Huffman tables of Appendix B Tables B-I to B-IV. Its
//! 12-bit and 24-bit colour tables, and those of the other data types, are
//! reserved for later revisions (Appendix A §40.3, §40.4).

use std::fmt;

/// A JPEG DCT COMRAT code, `XX.Y` (JBP Table 5.13-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JpegComrat {
    /// `XX`, the image data type, 00-04.
    data_type: u8,
    /// `Y`, the default-table quality level 1-5, or 0 for custom tables.
    level: u8,
}

/// The data types JBP Table 5.13-6 defines: 00 general purpose to 04
/// downsampled JPEG.
const MAX_DATA_TYPE: u8 = 4;

/// The data type MIL-STD-188-198A gives default tables for: general purpose.
const GENERAL_PURPOSE: u8 = 0;

impl JpegComrat {
    /// Parses a COMRAT field value. Only a legal `XX.Y` code parses: two digits
    /// naming a defined data type (00-04), a full stop, and a level 0-5.
    /// Anything else, including the "unknown" value `----` (JBP §5.13.2.21),
    /// is `None`. Surrounding spaces are ignored.
    pub fn parse(comrat: &str) -> Option<Self> {
        let &[x1, x2, b'.', y] = comrat.trim().as_bytes() else {
            return None;
        };
        if !(x1.is_ascii_digit() && x2.is_ascii_digit() && y.is_ascii_digit()) {
            return None;
        }
        let data_type = (x1 - b'0') * 10 + (x2 - b'0');
        let level = y - b'0';
        (data_type <= MAX_DATA_TYPE && level <= 5).then_some(Self { data_type, level })
    }

    /// The default-table quality level that applies to an image of `nbands`
    /// bands of `nbpp` bits: `Y` when this code selects default tables that
    /// MIL-STD-188-198A defines for such an image (8-bit, one band, data type
    /// 00), else `None`.
    pub fn default_tables(&self, nbands: u32, nbpp: u32) -> Option<u8> {
        (self.data_type == GENERAL_PURPOSE
            && (1..=5).contains(&self.level)
            && nbands == 1
            && nbpp == 8)
            .then_some(self.level)
    }

    /// How the writer codes an image of `nbands` bands of `nbpp` bits given the
    /// caller's COMRAT (`None` if absent) and JPEG quality factor (1-100):
    /// the COMRAT the image subheader records, and the tables of its streams.
    ///
    /// A code that selects default tables defined for the image is kept, and
    /// the streams use them. Otherwise the streams carry libjpeg's tables at
    /// `quality`, and the COMRAT is `XX.0`: custom tables, with the caller's
    /// data type (00 when the caller gave none, or no legal code).
    pub fn for_write(
        comrat: Option<&str>,
        nbands: u32,
        nbpp: u32,
        quality: u8,
    ) -> (Self, JpegTables) {
        let given = comrat.and_then(Self::parse).unwrap_or_default();
        match given.default_tables(nbands, nbpp) {
            Some(level) => (given, JpegTables::Default(level)),
            None => (
                Self {
                    data_type: given.data_type,
                    level: 0,
                },
                JpegTables::Quality(quality.clamp(1, 100)),
            ),
        }
    }
}

impl fmt::Display for JpegComrat {
    /// The four-character field value, `XX.Y`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}.{}", self.data_type, self.level)
    }
}

/// The quantization and Huffman tables a JPEG DCT stream is coded with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JpegTables {
    /// The MIL-STD-188-198A default tables for 8-bit gray scale imagery of
    /// data type 0 at quality level 1-5: quantization table Qn of Appendix A
    /// Table A-I and the Huffman tables of Appendix B.
    Default(u8),
    /// libjpeg's tables at a quality factor of 1-100.
    Quality(u8),
}

/// The JPEG quality factor the writer uses when no `JPEG_QUALITY` is given.
pub const DEFAULT_JPEG_QUALITY: u8 = 75;

// The tables are used only where JPEG streams are coded and decoded, which
// needs the `jpeg` feature; the code itself is read and written without it.

/// MIL-STD-188-198A Appendix A Table A-I: the 8-bit gray scale quantization
/// tables for data type 0, quality levels Q1 to Q5, in zig-zag order (DC
/// first), as a DQT segment lists them.
#[cfg(feature = "jpeg")]
pub const GRAY8_QUANT_TABLES: [[u8; 64]; 5] = [
    // Q1
    [
        8, 72, 72, 72, 72, 72, 72, 72, 72, 72, 78, 74, 76, 74, 78, 89, 81, 84, 84, 81, 89, 106, 93,
        94, 99, 94, 93, 106, 129, 111, 108, 116, 116, 108, 111, 129, 135, 128, 136, 145, 136, 128,
        135, 155, 160, 177, 177, 160, 155, 193, 213, 228, 213, 193, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255,
    ],
    // Q2
    [
        8, 36, 36, 36, 36, 36, 36, 36, 36, 36, 39, 37, 38, 37, 39, 45, 41, 42, 42, 41, 45, 53, 47,
        47, 50, 47, 47, 53, 65, 56, 54, 59, 59, 54, 56, 65, 68, 64, 69, 73, 69, 64, 68, 78, 81, 89,
        89, 81, 78, 98, 108, 115, 108, 98, 130, 144, 144, 130, 178, 190, 178, 243, 243, 255,
    ],
    // Q3
    [
        8, 10, 10, 10, 10, 10, 10, 10, 10, 10, 11, 10, 11, 10, 11, 13, 11, 12, 12, 11, 13, 15, 13,
        13, 14, 13, 13, 15, 18, 16, 15, 16, 16, 15, 16, 18, 19, 18, 19, 21, 19, 18, 19, 22, 23, 25,
        25, 23, 22, 27, 30, 32, 30, 27, 36, 40, 40, 36, 50, 53, 50, 68, 68, 91,
    ],
    // Q4
    [
        8, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 7, 8, 9, 8, 8, 8, 8, 9, 11, 9, 9, 10, 9, 9, 11, 13,
        11, 11, 12, 12, 11, 11, 13, 14, 13, 14, 15, 14, 13, 14, 16, 16, 18, 18, 16, 16, 20, 22, 23,
        22, 20, 26, 29, 29, 26, 36, 38, 36, 49, 49, 65,
    ],
    // Q5
    [
        4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 6, 5, 5, 6, 5, 5, 6, 7, 6,
        6, 6, 6, 6, 6, 7, 8, 7, 8, 8, 8, 7, 8, 9, 9, 10, 10, 9, 9, 11, 12, 13, 12, 11, 14, 16, 16,
        14, 20, 21, 20, 27, 27, 36,
    ],
];

/// MIL-STD-188-198A Appendix B Table B-I: the 8-bit gray scale DC BITS table,
/// the number of Huffman codes of each length 1-16.
#[cfg(feature = "jpeg")]
pub const GRAY8_DC_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];

/// MIL-STD-188-198A Appendix B Table B-III: the 8-bit gray scale DC HUFFVAL
/// table.
#[cfg(feature = "jpeg")]
pub const GRAY8_DC_HUFFVAL: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

/// MIL-STD-188-198A Appendix B Table B-II: the 8-bit gray scale AC BITS table.
#[cfg(feature = "jpeg")]
pub const GRAY8_AC_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];

/// MIL-STD-188-198A Appendix B Table B-IV: the 8-bit gray scale AC HUFFVAL
/// table.
#[cfg(feature = "jpeg")]
pub const GRAY8_AC_HUFFVAL: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legal_codes() {
        let c = JpegComrat::parse("00.0").unwrap();
        assert_eq!((c.data_type, c.level), (0, 0));
        let c = JpegComrat::parse("03.5").unwrap();
        assert_eq!((c.data_type, c.level), (3, 5));
        let c = JpegComrat::parse(" 04.2 ").unwrap();
        assert_eq!((c.data_type, c.level), (4, 2));
    }

    #[test]
    fn rejects_illegal_codes() {
        // The old quality-factor reading of COMRAT, undefined data types and
        // levels, the unknown value, and malformed text.
        for s in [
            "75.0", "05.1", "00.6", "99.9", "----", "", "    ", "0.0", "00.00", "00,1", "abcd",
            "N1.0", "-1.0", "0a.1",
        ] {
            assert_eq!(JpegComrat::parse(s), None, "{s:?}");
        }
    }

    #[test]
    fn displays_as_four_characters() {
        for s in ["00.0", "00.3", "01.0", "04.5"] {
            assert_eq!(JpegComrat::parse(s).unwrap().to_string(), s);
        }
        assert_eq!(JpegComrat::default().to_string(), "00.0");
    }

    #[test]
    fn default_tables_only_for_8bit_gray_general_purpose() {
        let q3 = JpegComrat::parse("00.3").unwrap();
        assert_eq!(q3.default_tables(1, 8), Some(3));
        assert_eq!(q3.default_tables(3, 8), None);
        assert_eq!(q3.default_tables(1, 12), None);
        assert_eq!(
            JpegComrat::parse("00.0").unwrap().default_tables(1, 8),
            None
        );
        assert_eq!(
            JpegComrat::parse("01.3").unwrap().default_tables(1, 8),
            None
        );
    }

    #[test]
    fn for_write_keeps_a_default_table_code() {
        for level in 1..=5u8 {
            let s = format!("00.{level}");
            let (c, t) = JpegComrat::for_write(Some(&s), 1, 8, 90);
            assert_eq!(c.to_string(), s);
            assert_eq!(t, JpegTables::Default(level));
        }
    }

    #[test]
    fn for_write_falls_back_to_quality_and_custom_tables() {
        let cases = [
            (None, 1, "00.0"),
            (Some("00.0"), 1, "00.0"),
            (Some("02.0"), 1, "02.0"),
            // No default tables for these combinations: custom, data type kept.
            (Some("01.4"), 1, "01.0"),
            (Some("00.4"), 3, "00.0"),
            (Some("03.2"), 3, "03.0"),
            // Not legal codes: general purpose.
            (Some("75.0"), 1, "00.0"),
            (Some("----"), 1, "00.0"),
            (Some(""), 3, "00.0"),
        ];
        for (given, nbands, want) in cases {
            let (c, t) = JpegComrat::for_write(given, nbands, 8, 85);
            assert_eq!(c.to_string(), want, "{given:?}, {nbands} bands");
            assert_eq!(t, JpegTables::Quality(85));
        }
        assert_eq!(
            JpegComrat::for_write(None, 1, 8, 0).1,
            JpegTables::Quality(1)
        );
    }

    #[test]
    fn written_codes_always_parse() {
        let inputs = [None, Some("00.1"), Some("04.3"), Some("75.0"), Some("x")];
        for given in inputs {
            for nbands in [1, 3, 4] {
                let (c, _) = JpegComrat::for_write(given, nbands, 8, 75);
                assert_eq!(JpegComrat::parse(&c.to_string()), Some(c));
            }
        }
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn huffman_tables_are_complete() {
        let total = |bits: &[u8; 16]| bits.iter().map(|&b| b as usize).sum::<usize>();
        assert_eq!(total(&GRAY8_DC_BITS), GRAY8_DC_HUFFVAL.len());
        assert_eq!(total(&GRAY8_AC_BITS), GRAY8_AC_HUFFVAL.len());
    }

    #[cfg(feature = "jpeg")]
    #[test]
    fn quant_tables_coarsen_from_q5_to_q1() {
        for k in 0..64 {
            for q in 0..4 {
                assert!(GRAY8_QUANT_TABLES[q][k] >= GRAY8_QUANT_TABLES[q + 1][k]);
            }
        }
    }
}
