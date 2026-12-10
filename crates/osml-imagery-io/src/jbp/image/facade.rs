//! Facade pattern for typed access to image subheader fields.
//!
//! The [`ImageSubheaderFacade`] wraps a [`StructureAccessor`] to provide
//! convenient, typed access to image subheader fields. This pattern allows
//! the underlying structure definition to vary (e.g., NITF 2.0 vs 2.1)
//! while presenting a consistent API.
//!
//! # Example
//!
//! ```ignore
//! use osml_io::jbp::image::facade::ImageSubheaderFacade;
//! use osml_io::parser::StructureAccessor;
//!
//! let facade = ImageSubheaderFacade::new(accessor);
//! let nrows = facade.nrows()?;
//! let ncols = facade.ncols()?;
//! let pvtype = facade.pvtype()?;
//! ```

use std::str::FromStr;

use crate::error::CodecError;
#[cfg(any(test, feature = "jpeg"))]
use crate::jbp::image::types::ImageRepresentation;
use crate::jbp::image::types::{InterleaveMode, PixelJustification, PixelValueType};
use crate::jbp::types::NitfFormat;
use crate::parser::{StructureAccessor, StructureRegistry};

/// Facade providing typed access to image subheader fields via StructureAccessor.
///
/// This struct wraps a `StructureAccessor` and provides methods to access
/// image subheader fields with proper type conversion. The facade handles
/// the details of field naming and parsing, presenting a clean API for
/// accessing image metadata.
pub struct ImageSubheaderFacade<'a> {
    /// The underlying structure accessor
    accessor: StructureAccessor<'a>,
}

impl<'a> ImageSubheaderFacade<'a> {
    /// Wrap an accessor over an image subheader.
    #[cfg(test)]
    pub fn new(accessor: StructureAccessor<'a>) -> Self {
        Self { accessor }
    }

    /// Create from raw bytes using the appropriate structure definition.
    ///
    /// # Arguments
    /// * `data` - Raw bytes of the image subheader
    /// * `registry` - Structure registry for looking up definitions
    /// * `format` - NITF format variant (determines which definition to use)
    ///
    /// # Returns
    /// A new `ImageSubheaderFacade` or an error if parsing fails.
    pub fn from_bytes(
        data: &'a [u8],
        registry: &StructureRegistry,
        format: NitfFormat,
    ) -> Result<Self, CodecError> {
        let def_name = format.image_subheader_definition();
        let definition = registry.get(def_name).ok_or_else(|| {
            CodecError::InvalidFormat(format!("Structure definition not found: {}", def_name))
        })?;

        let accessor = StructureAccessor::new(definition, data)
            .map_err(|e| CodecError::Parse(format!("Failed to create accessor: {}", e)))?;

        Ok(Self { accessor })
    }

    // ==================== Identification Field Accessors ====================

    // ==================== Dimension and Pixel Field Accessors ====================

    /// Get the number of significant rows in the image (NROWS).
    pub fn nrows(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NROWS")
    }

    /// Get the number of significant columns in the image (NCOLS).
    pub fn ncols(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NCOLS")
    }

    /// Get the pixel value type (PVTYPE).
    ///
    /// Returns the parsed `PixelValueType` enum.
    pub fn pvtype(&self) -> Result<PixelValueType, CodecError> {
        let s = self.get_str_field("PVTYPE")?;
        PixelValueType::from_str(&s)
    }

    /// Get the image representation (IREP).
    ///
    /// Returns the parsed `ImageRepresentation` enum.
    #[cfg(any(test, feature = "jpeg"))]
    pub fn irep(&self) -> Result<ImageRepresentation, CodecError> {
        let s = self.get_str_field("IREP")?;
        ImageRepresentation::from_str(&s)
    }

    /// Get the actual bits per pixel (ABPP).
    ///
    /// This is the number of significant bits in each pixel value.
    pub fn abpp(&self) -> Result<u8, CodecError> {
        self.get_u8_field("ABPP")
    }

    /// Get the number of bits per pixel (NBPP).
    ///
    /// This is the storage size for each pixel value.
    pub fn nbpp(&self) -> Result<u8, CodecError> {
        self.get_u8_field("NBPP")
    }

    /// Get the pixel justification (PJUST).
    ///
    /// Returns the parsed `PixelJustification` enum.
    pub fn pjust(&self) -> Result<PixelJustification, CodecError> {
        let s = self.get_str_field("PJUST")?;
        let c = s
            .chars()
            .next()
            .ok_or_else(|| CodecError::Parse("PJUST field is empty".to_string()))?;
        PixelJustification::from_char(c)
    }

    // ==================== Blocking Parameter Accessors ====================

    /// Get the number of blocks per row (NBPR).
    pub fn nbpr(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NBPR")
    }

    /// Get the number of blocks per column (NBPC).
    pub fn nbpc(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NBPC")
    }

    /// Get the raw number of pixels per block horizontal (NPPBH).
    ///
    /// Note: Per JBP spec section 5.13.2.35, when NBPR=1 and NPPBH=0, the actual
    /// block width is NCOLS. Use `effective_nppbh()` to get the interpreted value.
    pub fn nppbh(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NPPBH")
    }

    /// Get the raw number of pixels per block vertical (NPPBV).
    ///
    /// Note: Per JBP spec section 5.13.2.36, when NBPC=1 and NPPBV=0, the actual
    /// block height is NROWS. Use `effective_nppbv()` to get the interpreted value.
    pub fn nppbv(&self) -> Result<u32, CodecError> {
        self.get_u32_field("NPPBV")
    }

    /// Get the effective number of pixels per block horizontal.
    ///
    /// Per JBP spec section 5.13.2.35: "When NBPR=0001, setting the NPPBH value
    /// 0000 designates that the number of pixels horizontally is specified by
    /// the value in NCOLS."
    ///
    /// This method returns NCOLS when NBPR=1 and NPPBH=0, otherwise returns NPPBH.
    pub fn effective_nppbh(&self) -> Result<u32, CodecError> {
        let nppbh = self.nppbh()?;
        if nppbh == 0 {
            let nbpr = self.nbpr()?;
            if nbpr == 1 {
                // Single block row with NPPBH=0 means block width = image width
                return self.ncols();
            }
        }
        Ok(nppbh)
    }

    /// Get the effective number of pixels per block vertical.
    ///
    /// Per JBP spec section 5.13.2.36: "When NBPC=0001, setting the NPPBV value
    /// 0000 designates that the number of pixels vertically is specified by
    /// the value in NROWS."
    ///
    /// This method returns NROWS when NBPC=1 and NPPBV=0, otherwise returns NPPBV.
    pub fn effective_nppbv(&self) -> Result<u32, CodecError> {
        let nppbv = self.nppbv()?;
        if nppbv == 0 {
            let nbpc = self.nbpc()?;
            if nbpc == 1 {
                // Single block column with NPPBV=0 means block height = image height
                return self.nrows();
            }
        }
        Ok(nppbv)
    }

    /// Get the image interleave mode (IMODE).
    ///
    /// Returns the parsed `InterleaveMode` enum.
    pub fn imode(&self) -> Result<InterleaveMode, CodecError> {
        let s = self.get_str_field("IMODE")?;
        let c = s
            .chars()
            .next()
            .ok_or_else(|| CodecError::Parse("IMODE field is empty".to_string()))?;
        InterleaveMode::from_char(c)
    }

    // ==================== Band Information Accessors ====================

    /// Get the number of bands in the image.
    ///
    /// This handles the NBANDS/XBANDS logic: if NBANDS is 0, the actual
    /// band count is in XBANDS.
    pub fn band_count(&self) -> Result<usize, CodecError> {
        let nbands = self.get_u8_field("NBANDS")? as usize;
        if nbands == 0 {
            // Use XBANDS for extended band count
            self.get_u32_field("XBANDS").map(|v| v as usize)
        } else {
            Ok(nbands)
        }
    }

    // ==================== Compression Field Accessors ====================

    /// Get the image compression code (IC).
    ///
    /// Common values: NC (no compression), NM (no compression with mask),
    /// C8 (JPEG 2000), M8 (JPEG 2000 with mask).
    pub fn ic(&self) -> Result<String, CodecError> {
        self.get_str_field("IC")
    }

    /// Get the compression rate code (COMRAT).
    ///
    /// This field is only present when IC is not NC or NM.
    /// Returns `None` if the field is not present.
    #[cfg(feature = "jpeg2000")]
    pub fn comrat(&self) -> Result<Option<String>, CodecError> {
        if self.accessor.has("COMRAT") {
            Ok(Some(self.get_str_field("COMRAT")?))
        } else {
            Ok(None)
        }
    }

    // ==================== Computed Helper Methods ====================

    // ==================== Private Helper Methods ====================

    /// Get a string field from the accessor.
    fn get_str_field(&self, field: &str) -> Result<String, CodecError> {
        let value = self
            .accessor
            .get(field)
            .map_err(|e| CodecError::Parse(format!("Failed to read field '{}': {}", field, e)))?;
        let s = value.as_str().map_err(|e| {
            CodecError::Parse(format!(
                "Failed to parse field '{}' as string: {}",
                field, e
            ))
        })?;
        Ok(s.to_string())
    }

    /// Get a u8 field from the accessor (parsed from string).
    fn get_u8_field(&self, field: &str) -> Result<u8, CodecError> {
        let s = self.get_str_field(field)?;
        s.trim().parse::<u8>().map_err(|e| {
            CodecError::Parse(format!("Failed to parse field '{}' as u8: {}", field, e))
        })
    }

    /// Get a u32 field from the accessor (parsed from string).
    fn get_u32_field(&self, field: &str) -> Result<u32, CodecError> {
        let s = self.get_str_field(field)?;
        s.trim().parse::<u32>().map_err(|e| {
            CodecError::Parse(format!("Failed to parse field '{}' as u32: {}", field, e))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::StructureRegistry;

    /// Helper function to create synthetic NITF image subheader test data.
    /// This creates a minimal valid image subheader with configurable parameters.
    // One argument per configurable NITF image-subheader field synthesized here.
    #[allow(clippy::too_many_arguments)]
    fn create_image_subheader_test_data(
        iid1: &str,
        nrows: u32,
        ncols: u32,
        pvtype: &str,
        irep: &str,
        abpp: u8,
        nbpp: u8,
        nbands: u8,
        nbpr: u32,
        nbpc: u32,
        nppbh: u32,
        nppbv: u32,
        imode: char,
        pjust: char,
        ic: &str,
    ) -> Vec<u8> {
        let mut data = Vec::new();

        // IM (2) - Image segment marker
        data.extend_from_slice(b"IM");

        // IID1 (10) - Image identifier 1
        let iid1_padded = format!("{:<10}", iid1);
        data.extend_from_slice(&iid1_padded.as_bytes()[..10]);

        // IDATIM (14) - Image date and time
        data.extend_from_slice(b"20240101120000");

        // TGTID (17) - Target identifier
        data.extend_from_slice(b"                 ");

        // IID2 (80) - Image identifier 2
        data.extend_from_slice(&[b' '; 80]);

        // Security fields
        data.push(b'U'); // ISCLAS (1)
        data.extend_from_slice(b"  "); // ISCLSY (2)
        data.extend_from_slice(&[b' '; 11]); // ISCODE (11)
        data.extend_from_slice(b"  "); // ISCTLH (2)
        data.extend_from_slice(&[b' '; 20]); // ISREL (20)
        data.extend_from_slice(b"  "); // ISDCTP (2)
        data.extend_from_slice(&[b' '; 8]); // ISDCDT (8)
        data.extend_from_slice(&[b' '; 4]); // ISDCXM (4)
        data.push(b' '); // ISDG (1)
        data.extend_from_slice(&[b' '; 8]); // ISDGDT (8)
        data.extend_from_slice(&[b' '; 43]); // ISCLTX (43)
        data.push(b' '); // ISCATP (1)
        data.extend_from_slice(&[b' '; 40]); // ISCAUT (40)
        data.push(b' '); // ISCRSN (1)
        data.extend_from_slice(&[b' '; 8]); // ISSRDT (8)
        data.extend_from_slice(&[b' '; 15]); // ISCTLN (15)

        // ENCRYP (1)
        data.push(b'0');

        // ISORCE (42)
        data.extend_from_slice(&[b' '; 42]);

        // NROWS (8)
        data.extend_from_slice(format!("{:08}", nrows).as_bytes());

        // NCOLS (8)
        data.extend_from_slice(format!("{:08}", ncols).as_bytes());

        // PVTYPE (3)
        let pvtype_padded = format!("{:<3}", pvtype);
        data.extend_from_slice(&pvtype_padded.as_bytes()[..3]);

        // IREP (8)
        let irep_padded = format!("{:<8}", irep);
        data.extend_from_slice(&irep_padded.as_bytes()[..8]);

        // ICAT (8)
        data.extend_from_slice(b"VIS     ");

        // ABPP (2)
        data.extend_from_slice(format!("{:02}", abpp).as_bytes());

        // PJUST (1)
        data.push(pjust as u8);

        // ICORDS (1) - Using blank to skip IGEOLO
        data.push(b' ');

        // NICOM (1) - No comments
        data.push(b'0');

        // IC (2) - Compression
        let ic_padded = format!("{:<2}", ic);
        data.extend_from_slice(&ic_padded.as_bytes()[..2]);

        // NBANDS (1)
        data.push(b'0' + nbands);

        // Band info for each band (when NBANDS > 0)
        for _ in 0..nbands {
            data.extend_from_slice(b"M "); // IREPBAND (2)
            data.extend_from_slice(&[b' '; 6]); // ISUBCAT (6)
            data.push(b'N'); // IFC (1)
            data.extend_from_slice(&[b' '; 3]); // IMFLT (3)
            data.push(b'0'); // NLUTS (1) - No LUTs
        }

        // ISYNC (1)
        data.push(b'0');

        // IMODE (1)
        data.push(imode as u8);

        // NBPR (4)
        data.extend_from_slice(format!("{:04}", nbpr).as_bytes());

        // NBPC (4)
        data.extend_from_slice(format!("{:04}", nbpc).as_bytes());

        // NPPBH (4)
        data.extend_from_slice(format!("{:04}", nppbh).as_bytes());

        // NPPBV (4)
        data.extend_from_slice(format!("{:04}", nppbv).as_bytes());

        // NBPP (2)
        data.extend_from_slice(format!("{:02}", nbpp).as_bytes());

        // IDLVL (3)
        data.extend_from_slice(b"001");

        // IALVL (3)
        data.extend_from_slice(b"000");

        // ILOC (10)
        data.extend_from_slice(b"0000000000");

        // IMAG (4)
        data.extend_from_slice(b"1.0 ");

        // UDIDL (5) - No user defined data
        data.extend_from_slice(b"00000");

        // IXSHDL (5) - No extended subheader data
        data.extend_from_slice(b"00000");

        data
    }

    #[test]
    fn test_facade_basic_fields() {
        let registry = StructureRegistry::new();
        let definition = match registry.get("nitf_02.10_image_subheader") {
            Some(def) => def,
            None => {
                eprintln!("Skipping test: nitf_02.10_image_subheader definition not found");
                return;
            }
        };

        let test_data = create_image_subheader_test_data(
            "TestImg01",
            512,
            512,
            "INT",
            "MONO",
            8,
            8,
            1,
            1,
            1,
            512,
            512,
            'B',
            'R',
            "NC",
        );

        let accessor = crate::parser::StructureAccessor::new(definition, &test_data).unwrap();
        let facade = ImageSubheaderFacade::new(accessor);

        assert_eq!(facade.nrows().unwrap(), 512);
        assert_eq!(facade.ncols().unwrap(), 512);
        assert_eq!(facade.pvtype().unwrap(), PixelValueType::UnsignedInt);
        assert_eq!(facade.irep().unwrap(), ImageRepresentation::Mono);
        assert_eq!(facade.abpp().unwrap(), 8);
        assert_eq!(facade.nbpp().unwrap(), 8);
        assert_eq!(facade.band_count().unwrap(), 1);
        assert_eq!(facade.nbpr().unwrap(), 1);
        assert_eq!(facade.nbpc().unwrap(), 1);
        assert_eq!(facade.nppbh().unwrap(), 512);
        assert_eq!(facade.nppbv().unwrap(), 512);
        assert_eq!(facade.imode().unwrap(), InterleaveMode::B);
        assert_eq!(facade.pjust().unwrap(), PixelJustification::Right);
        assert_eq!(facade.ic().unwrap().trim(), "NC");
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use crate::parser::StructureRegistry;
    use proptest::prelude::*;

    // Property 1: Image Subheader Round-Trip
    // For any valid image subheader configuration, writing the subheader to bytes
    // and then parsing it back SHALL produce an equivalent ImageSubheaderFacade
    // with identical field values.
    // **Validates: Requirements 1.1-1.10, 2.1-2.5, 7.1-7.8, 17.1**

    /// Generate a valid BCS-A string of specified length (printable ASCII 0x20-0x7E)
    /// Ensures at least one non-space character to avoid all-space strings
    fn valid_bcs_a_string(len: usize) -> impl Strategy<Value = String> {
        // Generate a string with at least one non-space character
        (
            0x21u8..=0x7Eu8,
            proptest::collection::vec(
                0x20u8..=0x7Eu8,
                len.saturating_sub(1)..=len.saturating_sub(1),
            ),
        )
            .prop_map(move |(first_char, mut rest)| {
                let mut result = vec![first_char];
                result.append(&mut rest);
                // Truncate to exact length
                result.truncate(len);
                // Pad with spaces if needed
                while result.len() < len {
                    result.push(b' ');
                }
                String::from_utf8(result).unwrap()
            })
    }

    /// Generate valid PVTYPE values
    fn valid_pvtype() -> impl Strategy<Value = &'static str> {
        prop_oneof![Just("INT"), Just("SI "), Just("R  "),]
    }

    /// Generate valid IREP values
    fn valid_irep() -> impl Strategy<Value = &'static str> {
        prop_oneof![Just("MONO    "), Just("MULTI   "),]
    }

    /// Generate valid IMODE values
    fn valid_imode() -> impl Strategy<Value = char> {
        prop_oneof![Just('B'), Just('P'), Just('R'), Just('S'),]
    }

    /// Generate valid PJUST values
    fn valid_pjust() -> impl Strategy<Value = char> {
        prop_oneof![Just('R'), Just('L'),]
    }

    /// Generate valid IC values (uncompressed only for this test)
    fn valid_ic() -> impl Strategy<Value = &'static str> {
        prop_oneof![Just("NC"), Just("NM"),]
    }

    /// Generate valid NBPP values based on PVTYPE
    fn valid_nbpp_for_pvtype(pvtype: &str) -> u8 {
        match pvtype.trim() {
            "INT" | "SI" => 8, // Use 8-bit for simplicity
            "R" => 32,
            _ => 8,
        }
    }

    /// Helper function to create synthetic NITF image subheader test data.
    // One argument per configurable NITF image-subheader field synthesized here.
    #[allow(clippy::too_many_arguments)]
    fn create_test_subheader(
        iid1: &str,
        nrows: u32,
        ncols: u32,
        pvtype: &str,
        irep: &str,
        nbpp: u8,
        nbands: u8,
        nbpr: u32,
        nbpc: u32,
        nppbh: u32,
        nppbv: u32,
        imode: char,
        pjust: char,
        ic: &str,
    ) -> Vec<u8> {
        let mut data = Vec::new();

        // IM (2)
        data.extend_from_slice(b"IM");

        // IID1 (10)
        let iid1_bytes = iid1.as_bytes();
        let mut iid1_field = [b' '; 10];
        let copy_len = iid1_bytes.len().min(10);
        iid1_field[..copy_len].copy_from_slice(&iid1_bytes[..copy_len]);
        data.extend_from_slice(&iid1_field);

        // IDATIM (14)
        data.extend_from_slice(b"20240101120000");

        // TGTID (17)
        data.extend_from_slice(&[b' '; 17]);

        // IID2 (80)
        data.extend_from_slice(&[b' '; 80]);

        // Security fields (total 167 bytes)
        data.push(b'U'); // ISCLAS (1)
        data.extend_from_slice(&[b' '; 2]); // ISCLSY (2)
        data.extend_from_slice(&[b' '; 11]); // ISCODE (11)
        data.extend_from_slice(&[b' '; 2]); // ISCTLH (2)
        data.extend_from_slice(&[b' '; 20]); // ISREL (20)
        data.extend_from_slice(&[b' '; 2]); // ISDCTP (2)
        data.extend_from_slice(&[b' '; 8]); // ISDCDT (8)
        data.extend_from_slice(&[b' '; 4]); // ISDCXM (4)
        data.push(b' '); // ISDG (1)
        data.extend_from_slice(&[b' '; 8]); // ISDGDT (8)
        data.extend_from_slice(&[b' '; 43]); // ISCLTX (43)
        data.push(b' '); // ISCATP (1)
        data.extend_from_slice(&[b' '; 40]); // ISCAUT (40)
        data.push(b' '); // ISCRSN (1)
        data.extend_from_slice(&[b' '; 8]); // ISSRDT (8)
        data.extend_from_slice(&[b' '; 15]); // ISCTLN (15)

        // ENCRYP (1)
        data.push(b'0');

        // ISORCE (42)
        data.extend_from_slice(&[b' '; 42]);

        // NROWS (8)
        data.extend_from_slice(format!("{:08}", nrows).as_bytes());

        // NCOLS (8)
        data.extend_from_slice(format!("{:08}", ncols).as_bytes());

        // PVTYPE (3)
        let pvtype_bytes = pvtype.as_bytes();
        let mut pvtype_field = [b' '; 3];
        let copy_len = pvtype_bytes.len().min(3);
        pvtype_field[..copy_len].copy_from_slice(&pvtype_bytes[..copy_len]);
        data.extend_from_slice(&pvtype_field);

        // IREP (8)
        let irep_bytes = irep.as_bytes();
        let mut irep_field = [b' '; 8];
        let copy_len = irep_bytes.len().min(8);
        irep_field[..copy_len].copy_from_slice(&irep_bytes[..copy_len]);
        data.extend_from_slice(&irep_field);

        // ICAT (8)
        data.extend_from_slice(b"VIS     ");

        // ABPP (2) - same as NBPP for simplicity
        data.extend_from_slice(format!("{:02}", nbpp).as_bytes());

        // PJUST (1)
        data.push(pjust as u8);

        // ICORDS (1) - blank to skip IGEOLO
        data.push(b' ');

        // NICOM (1) - No comments
        data.push(b'0');

        // IC (2)
        let ic_bytes = ic.as_bytes();
        let mut ic_field = [b' '; 2];
        let copy_len = ic_bytes.len().min(2);
        ic_field[..copy_len].copy_from_slice(&ic_bytes[..copy_len]);
        data.extend_from_slice(&ic_field);

        // NBANDS (1)
        data.push(b'0' + nbands);

        // Band info for each band
        for _ in 0..nbands {
            data.extend_from_slice(b"M "); // IREPBAND (2)
            data.extend_from_slice(&[b' '; 6]); // ISUBCAT (6)
            data.push(b'N'); // IFC (1)
            data.extend_from_slice(&[b' '; 3]); // IMFLT (3)
            data.push(b'0'); // NLUTS (1)
        }

        // ISYNC (1)
        data.push(b'0');

        // IMODE (1)
        data.push(imode as u8);

        // NBPR (4)
        data.extend_from_slice(format!("{:04}", nbpr).as_bytes());

        // NBPC (4)
        data.extend_from_slice(format!("{:04}", nbpc).as_bytes());

        // NPPBH (4)
        data.extend_from_slice(format!("{:04}", nppbh).as_bytes());

        // NPPBV (4)
        data.extend_from_slice(format!("{:04}", nppbv).as_bytes());

        // NBPP (2)
        data.extend_from_slice(format!("{:02}", nbpp).as_bytes());

        // IDLVL (3)
        data.extend_from_slice(b"001");

        // IALVL (3)
        data.extend_from_slice(b"000");

        // ILOC (10)
        data.extend_from_slice(b"0000000000");

        // IMAG (4)
        data.extend_from_slice(b"1.0 ");

        // UDIDL (5)
        data.extend_from_slice(b"00000");

        // IXSHDL (5)
        data.extend_from_slice(b"00000");

        data
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Property 1: Image Subheader Round-Trip
        /// Generate random valid subheader configurations, create test data,
        /// parse with facade, and verify field values match input.
        #[test]
        fn prop_1_image_subheader_round_trip(
            iid1 in valid_bcs_a_string(10),
            nrows in 1u32..8192,
            ncols in 1u32..8192,
            pvtype in valid_pvtype(),
            irep in valid_irep(),
            nbands in 1u8..9,
            imode in valid_imode(),
            pjust in valid_pjust(),
            ic in valid_ic(),
        ) {
            let registry = StructureRegistry::new();
            let definition = match registry.get("nitf_02.10_image_subheader") {
                Some(def) => def,
                None => {
                    // Skip test if definition not available
                    return Ok(());
                }
            };

            let nbpp = valid_nbpp_for_pvtype(pvtype);

            // Calculate blocking parameters to cover image dimensions
            let nppbh = ncols.min(8192);
            let nppbv = nrows.min(8192);
            let nbpr = ncols.div_ceil(nppbh);
            let nbpc = nrows.div_ceil(nppbv);

            // Create test data
            let test_data = create_test_subheader(
                &iid1, nrows, ncols, pvtype, irep, nbpp, nbands,
                nbpr, nbpc, nppbh, nppbv, imode, pjust, ic,
            );

            // Parse with accessor and create facade
            let accessor = crate::parser::StructureAccessor::new(definition, &test_data)
                .map_err(|e| TestCaseError::fail(format!("Failed to create accessor: {}", e)))?;
            let facade = ImageSubheaderFacade::new(accessor);


            // Verify dimension fields
            prop_assert_eq!(facade.nrows().unwrap(), nrows,
                "NROWS should match input");
            prop_assert_eq!(facade.ncols().unwrap(), ncols,
                "NCOLS should match input");

            // Verify pixel type fields
            let expected_pvtype = PixelValueType::from_str(pvtype).unwrap();
            prop_assert_eq!(facade.pvtype().unwrap(), expected_pvtype,
                "PVTYPE should match input");

            let expected_irep = ImageRepresentation::from_str(irep).unwrap();
            prop_assert_eq!(facade.irep().unwrap(), expected_irep,
                "IREP should match input");

            prop_assert_eq!(facade.nbpp().unwrap(), nbpp,
                "NBPP should match input");
            prop_assert_eq!(facade.abpp().unwrap(), nbpp,
                "ABPP should match NBPP");

            // Verify blocking parameters
            prop_assert_eq!(facade.nbpr().unwrap(), nbpr,
                "NBPR should match calculated value");
            prop_assert_eq!(facade.nbpc().unwrap(), nbpc,
                "NBPC should match calculated value");
            prop_assert_eq!(facade.nppbh().unwrap(), nppbh,
                "NPPBH should match input");
            prop_assert_eq!(facade.nppbv().unwrap(), nppbv,
                "NPPBV should match input");

            // Verify interleave mode
            let expected_imode = InterleaveMode::from_char(imode).unwrap();
            prop_assert_eq!(facade.imode().unwrap(), expected_imode,
                "IMODE should match input");

            // Verify pixel justification
            let expected_pjust = PixelJustification::from_char(pjust).unwrap();
            prop_assert_eq!(facade.pjust().unwrap(), expected_pjust,
                "PJUST should match input");

            // Verify compression
            let ic_value = facade.ic().unwrap();
            prop_assert_eq!(ic_value.trim(), ic.trim(),
                "IC should match input");

            // Verify band count
            prop_assert_eq!(facade.band_count().unwrap(), nbands as usize,
                "Band count should match input");



        }
    }
}
