//! Facade pattern for typed access to graphic subheader fields.
//!
//! The [`GraphicSubheaderFacade`] wraps a [`StructureAccessor`] to provide
//! convenient, typed access to graphic subheader fields. This pattern allows
//! the underlying structure definition to vary (e.g., NITF 2.0 vs 2.1)
//! while presenting a consistent API.
//!
//! # Example
//!
//! ```ignore
//! use osml_io::jbp::graphics::GraphicSubheaderFacade;
//! use osml_io::parser::StructureAccessor;
//!
//! let facade = GraphicSubheaderFacade::from_bytes(bytes, &registry, format)?;
//! let sdlvl = facade.sdlvl()?;
//! let salvl = facade.salvl()?;
//! let (row, col) = facade.sloc()?;
//! ```

use crate::error::CodecError;
use crate::jbp::types::NitfFormat;
use crate::parser::{StructureAccessor, StructureRegistry};

/// Facade providing typed access to graphic subheader fields via StructureAccessor.
///
/// This struct wraps a `StructureAccessor` and provides methods to access
/// graphic subheader fields with proper type conversion. The facade handles
/// the details of field naming and parsing, presenting a clean API for
/// accessing graphic metadata.
pub struct GraphicSubheaderFacade<'a> {
    /// The underlying structure accessor
    accessor: StructureAccessor<'a>,
}

impl<'a> GraphicSubheaderFacade<'a> {
    /// Create from raw bytes using the appropriate structure definition.
    ///
    /// This constructor validates required field values:
    /// - SY must be "SY"
    /// - SFMT must be "C" (CGM format)
    /// - ENCRYP must be "0" (not encrypted)
    ///
    /// # Arguments
    /// * `data` - Raw bytes of the graphic subheader
    /// * `registry` - Structure registry for looking up definitions
    /// * `format` - NITF format variant (determines which definition to use)
    ///
    /// # Returns
    /// A new `GraphicSubheaderFacade` or an error if parsing or validation fails.
    pub fn from_bytes(
        data: &'a [u8],
        registry: &StructureRegistry,
        format: NitfFormat,
    ) -> Result<Self, CodecError> {
        let def_name = format.graphic_subheader_definition();
        let definition = registry.get(def_name).ok_or_else(|| {
            CodecError::InvalidFormat(format!("Structure definition not found: {}", def_name))
        })?;

        let accessor = StructureAccessor::new(definition, data)
            .map_err(|e| CodecError::Parse(format!("Failed to create accessor: {}", e)))?;

        let facade = Self { accessor };

        // Validate required field values
        facade.validate()?;

        Ok(facade)
    }

    /// Validate required field values.
    ///
    /// This method checks:
    /// - SY == "SY" (file part type marker)
    /// - SFMT == "C" (CGM format)
    /// - ENCRYP == "0" (not encrypted)
    fn validate(&self) -> Result<(), CodecError> {
        // Validate SY field
        let sy = self.sy()?;
        if sy != "SY" {
            return Err(CodecError::Decode(format!(
                "Invalid graphic segment marker: expected 'SY', got '{}'",
                sy
            )));
        }

        // Validate SFMT field
        let sfmt = self.sfmt()?;
        if sfmt != "C" {
            return Err(CodecError::Decode(format!(
                "Unsupported graphic format: expected 'C' (CGM), got '{}'",
                sfmt
            )));
        }

        // Validate ENCRYP field
        let encryp = self.encryp()?;
        if encryp != "0" {
            return Err(CodecError::Decode(
                "Encrypted graphics not supported".to_string(),
            ));
        }

        Ok(())
    }

    // ==================== Identification Field Accessors ====================

    /// Get the file part type (SY).
    ///
    /// This is a 2-character field that should always be "SY" for graphic segments.
    pub fn sy(&self) -> Result<String, CodecError> {
        self.get_str_field("SY")
    }

    /// Get the graphic identifier (SID).
    ///
    /// This is a 10-character identifier for the graphic segment.
    pub fn sid(&self) -> Result<String, CodecError> {
        self.get_str_field("SID")
    }

    /// Get the graphic name (SNAME).
    ///
    /// This is a 20-character name for the graphic segment.
    pub fn sname(&self) -> Result<String, CodecError> {
        self.get_str_field("SNAME")
    }

    /// Get the graphic type/format (SFMT).
    ///
    /// This is a 1-character field indicating the graphic format.
    /// For JBP, this must be "C" for CGM (Computer Graphics Metafile).
    pub fn sfmt(&self) -> Result<String, CodecError> {
        self.get_str_field("SFMT")
    }

    /// Get the encryption flag (ENCRYP).
    ///
    /// This is a 1-character field indicating encryption status.
    /// Must be "0" (not encrypted) for JBP compliance.
    pub fn encryp(&self) -> Result<String, CodecError> {
        self.get_str_field("ENCRYP")
    }

    // ==================== Display/Attachment Level Accessors ====================

    // ==================== Location Accessors ====================

    // ==================== TRE Accessors ====================

    // ==================== Location Parsing Helper ====================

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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Create test graphic subheader bytes.
    // One argument per NITF graphic-subheader field being synthesized in tests.
    #[allow(clippy::too_many_arguments)]
    fn create_test_subheader_bytes(
        sy: &str,
        sid: &str,
        sname: &str,
        encryp: &str,
        sfmt: &str,
        sdlvl: &str,
        salvl: &str,
        sloc: &str,
        sbnd1: &str,
        scolor: &str,
        sbnd2: &str,
        sxshdl: &str,
    ) -> Vec<u8> {
        let mut bytes = Vec::new();

        // SY (2)
        bytes.extend_from_slice(format!("{:2}", sy).as_bytes());
        // SID (10)
        bytes.extend_from_slice(format!("{:10}", sid).as_bytes());
        // SNAME (20)
        bytes.extend_from_slice(format!("{:20}", sname).as_bytes());
        // Security fields (167 bytes total)
        bytes.extend_from_slice(b"U"); // SSCLAS (1)
        bytes.extend_from_slice(b"  "); // SSCLSY (2)
        bytes.extend_from_slice(b"           "); // SSCODE (11)
        bytes.extend_from_slice(b"  "); // SSCTLH (2)
        bytes.extend_from_slice(b"                    "); // SSREL (20)
        bytes.extend_from_slice(b"  "); // SSDCTP (2)
        bytes.extend_from_slice(b"        "); // SSDCDT (8)
        bytes.extend_from_slice(b"    "); // SSDCXM (4)
        bytes.extend_from_slice(b" "); // SSDG (1)
        bytes.extend_from_slice(b"        "); // SSDGDT (8)
        bytes.extend_from_slice(b"                                           "); // SSCLTX (43)
        bytes.extend_from_slice(b" "); // SSCATP (1)
        bytes.extend_from_slice(b"                                        "); // SSCAUT (40)
        bytes.extend_from_slice(b" "); // SSCRSN (1)
        bytes.extend_from_slice(b"        "); // SSSRDT (8)
        bytes.extend_from_slice(b"               "); // SSCTLN (15)
                                                     // ENCRYP (1)
        bytes.extend_from_slice(format!("{:1}", encryp).as_bytes());
        // SFMT (1)
        bytes.extend_from_slice(format!("{:1}", sfmt).as_bytes());
        // SSTRUCT (13)
        bytes.extend_from_slice(b"             ");
        // SDLVL (3)
        bytes.extend_from_slice(format!("{:03}", sdlvl).as_bytes());
        // SALVL (3)
        bytes.extend_from_slice(format!("{:03}", salvl).as_bytes());
        // SLOC (10)
        bytes.extend_from_slice(format!("{:10}", sloc).as_bytes());
        // SBND1 (10)
        bytes.extend_from_slice(format!("{:10}", sbnd1).as_bytes());
        // SCOLOR (1)
        bytes.extend_from_slice(format!("{:1}", scolor).as_bytes());
        // SBND2 (10)
        bytes.extend_from_slice(format!("{:10}", sbnd2).as_bytes());
        // SRES2 (2)
        bytes.extend_from_slice(b"  ");
        // SXSHDL (5)
        bytes.extend_from_slice(format!("{:05}", sxshdl).as_bytes());

        bytes
    }

    /// Create a registry that loads definitions from KSY files.
    fn create_test_registry() -> StructureRegistry {
        StructureRegistry::new()
    }

    #[test]
    fn facade_basic_fields() {
        let registry = create_test_registry();
        let bytes = create_test_subheader_bytes(
            "SY",
            "GRAPHIC001",
            "Test Graphic Name",
            "0",
            "C",
            "001",
            "000",
            "0010000200",
            "0000000000",
            "C",
            "0050000500",
            "00000",
        );

        let facade =
            GraphicSubheaderFacade::from_bytes(&bytes, &registry, NitfFormat::Nitf21).unwrap();

        assert_eq!(facade.sy().unwrap(), "SY");
        assert_eq!(facade.sid().unwrap().trim(), "GRAPHIC001");
        assert_eq!(facade.sname().unwrap().trim(), "Test Graphic Name");
        assert_eq!(facade.sfmt().unwrap(), "C");
        assert_eq!(facade.encryp().unwrap(), "0");
    }

    #[test]
    fn facade_invalid_sy_marker() {
        let registry = create_test_registry();
        let bytes = create_test_subheader_bytes(
            "XX", // Invalid SY marker
            "GRAPHIC001",
            "Test",
            "0",
            "C",
            "001",
            "000",
            "0000000000",
            "0000000000",
            "C",
            "0000000000",
            "00000",
        );

        let result = GraphicSubheaderFacade::from_bytes(&bytes, &registry, NitfFormat::Nitf21);
        assert!(result.is_err());
        let err = result.err().unwrap();
        assert!(err.to_string().contains("Invalid graphic segment marker"));
    }

    #[test]
    fn facade_invalid_sfmt() {
        let registry = create_test_registry();
        let bytes = create_test_subheader_bytes(
            "SY",
            "GRAPHIC001",
            "Test",
            "0",
            "X", // Invalid SFMT (not "C")
            "001",
            "000",
            "0000000000",
            "0000000000",
            "C",
            "0000000000",
            "00000",
        );

        let result = GraphicSubheaderFacade::from_bytes(&bytes, &registry, NitfFormat::Nitf21);
        assert!(result.is_err());
        let err = result.err().unwrap();
        assert!(err.to_string().contains("Unsupported graphic format"));
    }

    #[test]
    fn facade_encrypted_graphics_rejected() {
        let registry = create_test_registry();
        let bytes = create_test_subheader_bytes(
            "SY",
            "GRAPHIC001",
            "Test",
            "1", // Encrypted
            "C",
            "001",
            "000",
            "0000000000",
            "0000000000",
            "C",
            "0000000000",
            "00000",
        );

        let result = GraphicSubheaderFacade::from_bytes(&bytes, &registry, NitfFormat::Nitf21);
        assert!(result.is_err());
        let err = result.err().unwrap();
        assert!(err.to_string().contains("Encrypted graphics not supported"));
    }
}
