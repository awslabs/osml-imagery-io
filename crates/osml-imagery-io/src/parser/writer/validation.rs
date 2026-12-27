//! Validation utilities for the structure writer.
//!
//! This module provides encoding validation and padding character handling.

use crate::parser::error::WriteError;
use crate::parser::types::{Encoding, FieldDefinition};

/// Validate bytes against encoding constraints.
///
/// When `strict` is false, numeric fields (BCS-N, BCS-NI and BCS-NPI) are validated
/// against BCS-A (printable ASCII 0x20-0x7E) instead of their declared encoding.
/// This tolerates real-world data that deviates from the spec (e.g. signed values
/// in BCS-NPI fields) while still rejecting binary garbage. ECS-A fields are
/// likewise relaxed to "no control characters below 0x20", so a value read from
/// a producer that put DEL or C1 codes (0x7F-0x9F) in the field still writes
/// back; strict mode enforces the exact ECS-A set.
pub fn validate_encoding(
    bytes: &[u8],
    encoding: Encoding,
    path: &str,
    strict: bool,
) -> Result<(), WriteError> {
    if !strict && encoding == Encoding::EcsA {
        if let Some(&b) = bytes.iter().find(|&&b| b < 0x20) {
            return Err(WriteError::ValidationError {
                path: path.to_string(),
                message: format!("Invalid characters for {:?} encoding: {:?}", encoding, [b]),
            });
        }
        return Ok(());
    }

    let effective_encoding = if !strict {
        match encoding {
            Encoding::BcsN | Encoding::BcsNI | Encoding::BcsNPI => Encoding::BcsA,
            other => other,
        }
    } else {
        encoding
    };

    if !effective_encoding.validate(bytes) {
        let invalid_chars: Vec<u8> = bytes
            .iter()
            .filter(|&&b| !effective_encoding.is_valid_byte(b))
            .copied()
            .collect();

        return Err(WriteError::ValidationError {
            path: path.to_string(),
            message: format!(
                "Invalid characters for {:?} encoding: {:?}",
                encoding, invalid_chars
            ),
        });
    }
    Ok(())
}

/// Get the padding character for a field.
pub fn get_pad_char(field: &FieldDefinition) -> u8 {
    field.pad.unwrap_or_else(|| {
        field.encoding.map(|e| e.default_pad()).unwrap_or(0x20) // Default to space
    })
}
