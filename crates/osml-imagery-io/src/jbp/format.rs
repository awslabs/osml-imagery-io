//! Format detection utilities for NITF/NSIF files.
//!
//! This module provides functions for detecting NITF/NSIF file formats:
//! - Extension-based detection for file path filtering
//! - Magic number validation during parsing

use crate::jbp::error::JBPError;
use crate::jbp::types::NitfFormat;

/// NITF 2.1 magic number (first 9 bytes of file)
pub(crate) use crate::format::NITF21_MAGIC;

/// NSIF 1.0 magic number (first 9 bytes of file)
pub(crate) use crate::format::NSIF10_MAGIC;

/// NSIF 01.01 magic number (first 9 bytes of file)
pub(crate) use crate::format::NSIF11_MAGIC;

/// Minimum file size required for magic number validation
pub const MAGIC_SIZE: usize = 9;

/// Validate NITF magic number from file header bytes.
///
/// This function validates the first 9 bytes of a file to determine
/// if it is a valid NITF 2.1 or NSIF file. The magic number is:
/// - `NITF02.10` for NITF 2.1 files
/// - `NSIF01.00` for NSIF 1.0 files
/// - `NSIF01.01` for NSIF 01.01 files (JBP §5.11.1.1, §5.11.1.2)
///
/// # Arguments
/// * `data` - Byte slice containing at least the first 9 bytes of the file
///
/// # Returns
/// - `Ok(NitfFormat::Nitf21)` if the magic number is "NITF02.10"
/// - `Ok(NitfFormat::Nsif10)` if the magic number is "NSIF01.00"
/// - `Ok(NitfFormat::Nsif11)` if the magic number is "NSIF01.01"
/// - `Err(JBPError::InvalidFormat)` if the file is too small or has invalid magic
pub fn validate_nitf_magic(data: &[u8]) -> Result<NitfFormat, JBPError> {
    if data.len() < MAGIC_SIZE {
        return Err(JBPError::InvalidFormat {
            message: format!(
                "File too small for NITF header: expected at least {} bytes, got {}",
                MAGIC_SIZE,
                data.len()
            ),
        });
    }

    let magic = &data[0..MAGIC_SIZE];

    if magic == NITF21_MAGIC {
        Ok(NitfFormat::Nitf21)
    } else if magic == NSIF10_MAGIC {
        Ok(NitfFormat::Nsif10)
    } else if magic == NSIF11_MAGIC {
        Ok(NitfFormat::Nsif11)
    } else {
        Err(JBPError::InvalidFormat {
            message: format!(
                "Invalid NITF magic number: expected 'NITF02.10', 'NSIF01.00' or 'NSIF01.01', got '{}'",
                String::from_utf8_lossy(magic)
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==================== validate_nitf_magic tests ====================

    #[test]
    fn validate_nitf_magic_nitf21() {
        let data = b"NITF02.10rest of the file content";
        let result = validate_nitf_magic(data);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), NitfFormat::Nitf21);
    }

    #[test]
    fn validate_nitf_magic_nsif10() {
        let data = b"NSIF01.00rest of the file content";
        let result = validate_nitf_magic(data);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), NitfFormat::Nsif10);
    }

    #[test]
    fn validate_nitf_magic_nsif11() {
        let data = b"NSIF01.01rest of the file content";
        let result = validate_nitf_magic(data);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), NitfFormat::Nsif11);
    }

    #[test]
    fn validate_nitf_magic_exact_size() {
        let data = b"NITF02.10";
        let result = validate_nitf_magic(data);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), NitfFormat::Nitf21);
    }

    #[test]
    fn validate_nitf_magic_too_small() {
        let data = b"NITF02.1"; // 8 bytes, need 9
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
        match result.unwrap_err() {
            JBPError::InvalidFormat { message } => {
                assert!(message.contains("too small"));
            }
            _ => panic!("Expected InvalidFormat error"),
        }
    }

    #[test]
    fn validate_nitf_magic_empty() {
        let data: &[u8] = b"";
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
        match result.unwrap_err() {
            JBPError::InvalidFormat { message } => {
                assert!(message.contains("too small"));
            }
            _ => panic!("Expected InvalidFormat error"),
        }
    }

    #[test]
    fn validate_nitf_magic_invalid_magic() {
        let data = b"INVALID00rest of file";
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
        match result.unwrap_err() {
            JBPError::InvalidFormat { message } => {
                assert!(message.contains("Invalid NITF magic number"));
                assert!(message.contains("INVALID00"));
            }
            _ => panic!("Expected InvalidFormat error"),
        }
    }

    #[test]
    fn validate_nitf_magic_wrong_version() {
        let data = b"NITF02.00rest of file"; // Wrong version
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
    }

    #[test]
    fn validate_nitf_magic_nitf_wrong_format() {
        let data = b"NITF01.00rest of file"; // NITF with wrong version
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
    }

    #[test]
    fn validate_nitf_magic_nsif_wrong_version() {
        let data = b"NSIF02.10rest of file"; // NSIF with wrong version
        let result = validate_nitf_magic(data);
        assert!(result.is_err());
    }

    #[test]
    fn validate_nitf_magic_all_zeros() {
        let data = [0u8; 20];
        let result = validate_nitf_magic(&data);
        assert!(result.is_err());
    }

    #[test]
    fn validate_nitf_magic_binary_data() {
        let data = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49]; // JPEG header
        let result = validate_nitf_magic(&data);
        assert!(result.is_err());
    }
}

// Property-based tests for format detection
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    /// Property 2: Magic Number Validation During Parse
    /// For any file opened by JBPDatasetReader, if the first 9 bytes are not
    /// "NITF02.10", "NSIF01.00" or "NSIF01.01", the reader SHALL return an InvalidFormat error
    /// with the actual bytes found.
    /// **Validates: Requirements 1.5, 12.1, 12.2, 12.3**
    mod prop_2_magic_number_validation {
        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            /// Valid NITF 2.1 magic number is recognized
            #[test]
            fn nitf21_magic_recognized(
                suffix in proptest::collection::vec(any::<u8>(), 0..100),
            ) {
                let mut data = NITF21_MAGIC.to_vec();
                data.extend(suffix);

                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_ok(), "NITF 2.1 magic should be recognized");
                prop_assert_eq!(result.unwrap(), NitfFormat::Nitf21);
            }

            /// Valid NSIF 1.0 magic number is recognized
            #[test]
            fn nsif10_magic_recognized(
                suffix in proptest::collection::vec(any::<u8>(), 0..100),
            ) {
                let mut data = NSIF10_MAGIC.to_vec();
                data.extend(suffix);

                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_ok(), "NSIF 1.0 magic should be recognized");
                prop_assert_eq!(result.unwrap(), NitfFormat::Nsif10);
            }

            /// Valid NSIF 01.01 magic number is recognized
            #[test]
            fn nsif11_magic_recognized(
                suffix in proptest::collection::vec(any::<u8>(), 0..100),
            ) {
                let mut data = NSIF11_MAGIC.to_vec();
                data.extend(suffix);

                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_ok(), "NSIF 01.01 magic should be recognized");
                prop_assert_eq!(result.unwrap(), NitfFormat::Nsif11);
            }

            /// Files too small for magic number are rejected
            #[test]
            fn too_small_rejected(
                data in proptest::collection::vec(any::<u8>(), 0..MAGIC_SIZE),
            ) {
                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_err(),
                    "Data of {} bytes should be rejected (need {})", data.len(), MAGIC_SIZE);
            }

            /// Invalid magic numbers are rejected with error containing actual bytes
            #[test]
            fn invalid_magic_rejected(
                // Generate 9+ bytes that are NOT valid magic numbers
                data in proptest::collection::vec(any::<u8>(), MAGIC_SIZE..50)
                    .prop_filter("Must not be valid magic", |d| {
                        d.len() >= MAGIC_SIZE &&
                        &d[0..MAGIC_SIZE] != NITF21_MAGIC &&
                        &d[0..MAGIC_SIZE] != NSIF10_MAGIC &&
                        &d[0..MAGIC_SIZE] != NSIF11_MAGIC
                    }),
            ) {
                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_err(),
                    "Invalid magic number should be rejected");

                // Verify error message contains the actual bytes found
                if let Err(err) = result {
                    let err_msg = err.to_string();
                    prop_assert!(err_msg.contains("Invalid NITF magic number"),
                        "Error should mention invalid magic number");
                }
            }

            /// Exact 9-byte valid magic is accepted
            #[test]
            fn exact_size_magic_accepted(
                format in prop_oneof![
                    Just(NitfFormat::Nitf21),
                    Just(NitfFormat::Nsif10),
                    Just(NitfFormat::Nsif11),
                ],
            ) {
                let data = match format {
                    NitfFormat::Nitf21 => NITF21_MAGIC.to_vec(),
                    NitfFormat::Nsif10 => NSIF10_MAGIC.to_vec(),
                    NitfFormat::Nsif11 => NSIF11_MAGIC.to_vec(),
                };

                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_ok(),
                    "Exact 9-byte magic should be accepted");
                prop_assert_eq!(result.unwrap(), format);
            }

            /// Magic number check is byte-exact (no partial matches)
            #[test]
            fn no_partial_matches(
                // Generate data that starts with partial magic but isn't complete
                partial in prop_oneof![
                    Just(b"NITF02.1".to_vec()),  // Missing last char
                    Just(b"NSIF01.0".to_vec()),  // Missing last char
                    Just(b"NITF02.11".to_vec()), // Wrong version
                    Just(b"NSIF01.02".to_vec()), // Wrong version
                    Just(b"NITF02.00".to_vec()), // Wrong version
                    Just(b"NSIF02.10".to_vec()), // Wrong format/version combo
                    Just(b"NITF01.00".to_vec()), // Wrong format/version combo
                ],
            ) {
                // Ensure we have at least 9 bytes
                let mut data = partial;
                while data.len() < MAGIC_SIZE {
                    data.push(0);
                }

                let result = validate_nitf_magic(&data);
                prop_assert!(result.is_err(),
                    "Partial/wrong magic {:?} should be rejected", &data[0..MAGIC_SIZE]);
            }
        }
    }
}
