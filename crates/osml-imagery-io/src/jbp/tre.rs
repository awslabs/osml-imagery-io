//! TRE (Tagged Record Extension) envelope parsing and serialization.
//!
//! This module provides the [`TreEnvelope`] struct for parsing and writing TRE
//! envelopes from NITF headers. A TRE envelope consists of:
//! - CETAG: 6-character alphanumeric tag identifying the TRE type
//! - CEL: 5-digit numeric string indicating CEDATA length
//! - CEDATA: Raw extension data bytes

use std::collections::HashSet;

use super::error::JBPError;
use super::tre_fields::lookup_definition;
use crate::parser::{StructureDefinition, StructureRegistry};

/// CETAG field size in bytes (6 characters)
const CETAG_SIZE: usize = 6;

/// CEL field size in bytes (5 digits)
const CEL_SIZE: usize = 5;

/// Minimum TRE envelope size (CETAG + CEL)
const MIN_ENVELOPE_SIZE: usize = CETAG_SIZE + CEL_SIZE;

/// Largest CEDATA a raw TRE may carry: the most the 5-digit CEL field can hold.
///
/// This is the field width, not the JBP value range. JBP §5.9.3.1.1.2 (and
/// MIL-STD-2500C Table A-7) give CEL the range 00001 to 99985. The writer is
/// deliberately more permissive: it passes through whatever an opaque TRE carries
/// as long as the length can be written, so 0 and 99986–99999 are accepted too.
/// Do not tighten this to the JBP range.
pub(crate) const MAX_CEDATA_SIZE: usize = 99_999;

/// Key holding the hex-encoded CEDATA of a TRE in raw form.
///
/// The reader exposes a TRE whose tag has no definition as
/// `{"_raw": "<hex>", "_length": N}`. The writer recognises that exact shape and
/// emits the envelope verbatim, and it honours the shape under a tag that does
/// have a definition as well.
pub(crate) const RAW_DATA_KEY: &str = "_raw";

/// Key holding the CEDATA byte count alongside [`RAW_DATA_KEY`].
pub(crate) const RAW_LENGTH_KEY: &str = "_length";

/// Raw TRE envelope containing tag, and data.
///
/// The TRE envelope is the wrapper structure for Tagged Record Extensions in NITF files.
/// It contains:
/// - `tag`: The 6-character CETAG identifying the TRE type
/// - `data`: The raw CEDATA bytes containing the extension data
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreEnvelope {
    /// 6-character TRE type tag (CETAG)
    pub tag: String,
    /// Raw extension data (CEDATA)
    pub data: Vec<u8>,
}

impl TreEnvelope {
    /// Create a new TRE envelope with the given tag and data.
    ///
    /// # Arguments
    ///
    /// * `tag` - The 6-character CETAG (will be validated)
    /// * `data` - The raw CEDATA bytes
    ///
    /// # Errors
    ///
    /// Returns `JBPError::InvalidCetag` if the tag is not valid.
    pub fn new(tag: impl Into<String>, data: Vec<u8>) -> Result<Self, JBPError> {
        let tag = tag.into();
        validate_cetag(&tag)?;
        Ok(Self { tag, data })
    }

    /// Parse a single TRE envelope from bytes.
    ///
    /// Returns the parsed envelope and the number of bytes consumed.
    ///
    /// # Arguments
    ///
    /// * `data` - Byte slice containing the TRE envelope
    ///
    /// # Errors
    ///
    /// - `JBPError::UnexpectedEof` if there aren't enough bytes
    /// - `JBPError::InvalidCetag` if the CETAG is invalid
    /// - `JBPError::LengthMismatch` if CEL doesn't match available data
    pub fn parse(data: &[u8]) -> Result<(Self, usize), JBPError> {
        // Check minimum size for CETAG + CEL
        if data.len() < MIN_ENVELOPE_SIZE {
            return Err(JBPError::UnexpectedEof {
                expected: MIN_ENVELOPE_SIZE,
                available: data.len(),
            });
        }

        // Extract and validate CETAG (6 characters)
        let cetag = std::str::from_utf8(&data[..CETAG_SIZE])
            .map_err(|_| JBPError::InvalidCetag {
                tag: String::from_utf8_lossy(&data[..CETAG_SIZE]).to_string(),
            })?
            .to_string();

        validate_cetag(&cetag)?;

        // Extract and parse CEL (5 digits)
        let cel_str = std::str::from_utf8(&data[CETAG_SIZE..MIN_ENVELOPE_SIZE]).map_err(|_| {
            JBPError::InvalidFormat {
                message: "CEL field contains invalid UTF-8".to_string(),
            }
        })?;

        let cel: usize = cel_str
            .trim()
            .parse()
            .map_err(|_| JBPError::InvalidFormat {
                message: format!("CEL field '{}' is not a valid number", cel_str),
            })?;

        // Calculate total envelope size
        let total_size = MIN_ENVELOPE_SIZE + cel;

        // Check if we have enough data for CEDATA
        if data.len() < total_size {
            return Err(JBPError::UnexpectedEof {
                expected: total_size,
                available: data.len(),
            });
        }

        // Extract CEDATA
        let cedata = data[MIN_ENVELOPE_SIZE..total_size].to_vec();

        Ok((
            Self {
                tag: cetag,
                data: cedata,
            },
            total_size,
        ))
    }

    /// Parse all TRE envelopes from a byte slice.
    ///
    /// Continues parsing until all bytes are consumed.
    ///
    /// # Arguments
    ///
    /// * `data` - Byte slice containing one or more TRE envelopes
    ///
    /// # Errors
    ///
    /// Returns an error if any envelope fails to parse.
    pub fn parse_all(data: &[u8]) -> Result<Vec<Self>, JBPError> {
        let mut envelopes = Vec::new();
        let mut offset = 0;

        while offset < data.len() {
            let (envelope, consumed) = Self::parse(&data[offset..])?;
            envelopes.push(envelope);
            offset += consumed;
        }

        Ok(envelopes)
    }

    /// Serialize the envelope to bytes (CETAG + CEL + CEDATA).
    ///
    /// The output format is:
    /// - CETAG: 6 characters, left-justified, space-padded
    /// - CEL: 5 digits, zero-padded
    /// - CEDATA: Raw bytes
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.envelope_size());

        // Write CETAG (6 chars, left-justified, space-padded)
        let tag_bytes = self.tag.as_bytes();
        bytes.extend_from_slice(tag_bytes);
        // Pad with spaces if tag is shorter than 6 characters
        if tag_bytes.len() < CETAG_SIZE {
            bytes.extend(std::iter::repeat_n(b' ', CETAG_SIZE - tag_bytes.len()));
        }

        // Write CEL (5 digits, zero-padded)
        let cel = format!("{:05}", self.data.len());
        bytes.extend_from_slice(cel.as_bytes());

        // Write CEDATA
        bytes.extend_from_slice(&self.data);

        bytes
    }

    /// Get the total envelope size in bytes (CETAG + CEL + CEDATA).
    ///
    /// This is always 11 + data.len() (6 for CETAG + 5 for CEL + CEDATA length).
    #[inline]
    pub fn envelope_size(&self) -> usize {
        MIN_ENVELOPE_SIZE + self.data.len()
    }
}

/// Write multiple TRE envelopes to bytes.
///
/// Serializes a list of TRE envelopes by concatenating all envelope bytes.
/// Each envelope is serialized as CETAG (6 chars) + CEL (5 digits) + CEDATA.
///
/// # Arguments
///
/// * `envelopes` - Slice of TRE envelopes to serialize
///
/// # Returns
///
/// A byte vector containing all serialized envelopes concatenated together.
pub fn write_tre_envelopes(envelopes: &[TreEnvelope]) -> Vec<u8> {
    // Calculate total size for pre-allocation
    let total_size: usize = envelopes.iter().map(|e| e.envelope_size()).sum();
    let mut bytes = Vec::with_capacity(total_size);

    // Concatenate all envelope bytes
    for envelope in envelopes {
        bytes.extend(envelope.to_bytes());
    }

    bytes
}

/// TRE field values grouped by CETAG.
///
/// This struct holds field values for a single TRE type, organized by field name.
#[derive(Debug, Clone, Default)]
pub struct TreFieldGroup {
    /// The CETAG identifying this TRE type
    pub tag: String,
    /// Field values keyed by field name
    pub fields: std::collections::HashMap<String, serde_json::Value>,
}

impl TreFieldGroup {
    /// Get a field value by name.
    #[cfg(test)]
    pub fn get(&self, field_name: &str) -> Option<&serde_json::Value> {
        self.fields.get(field_name)
    }

    /// Check if this group has any fields.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Get the number of fields in this group.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Create a new TRE field group for the given tag.
    pub fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            fields: std::collections::HashMap::new(),
        }
    }

    /// Add a field value to this group.
    pub fn insert(&mut self, field_name: impl Into<String>, value: serde_json::Value) {
        self.fields.insert(field_name.into(), value);
    }

    /// The hex-encoded CEDATA, when this group is the reader's raw form of a TRE.
    ///
    /// See [`is_raw_tre_fields`] for the shape. `None` means the group holds
    /// ordinary field values to be serialized through a definition.
    pub fn raw_cedata(&self) -> Option<&str> {
        if !is_raw_tre_fields(self.fields.iter().map(|(k, v)| (k.as_str(), v))) {
            return None;
        }
        self.fields.get(RAW_DATA_KEY).and_then(|v| v.as_str())
    }
}

/// Whether a TRE value is the reader's raw form: a string under `_raw`, and at
/// most an `_length` beside it.
///
/// `_length` is informational. The written CEL always comes from the decoded
/// bytes, so a stale or missing `_length` cannot produce a malformed envelope.
fn is_raw_tre_fields<'a>(
    mut fields: impl Iterator<Item = (&'a str, &'a serde_json::Value)>,
) -> bool {
    let mut has_data = false;
    let all_raw_keys = fields.all(|(key, value)| match key {
        RAW_DATA_KEY => {
            has_data = value.is_string();
            has_data
        }
        RAW_LENGTH_KEY => true,
        _ => false,
    });
    all_raw_keys && has_data
}

/// Whether a metadata value is the reader's raw form of a TRE.
fn is_raw_tre_value(value: &serde_json::Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| is_raw_tre_fields(obj.iter().map(|(k, v)| (k.as_str(), v))))
}

/// Build a TRE field group from a CETAG and a JSON object of field values.
///
/// Returns `None` for an empty object, which carries no fields to serialize.
fn group_from_object(tag: &str, value: &serde_json::Value) -> Option<TreFieldGroup> {
    let obj = value.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let mut group = TreFieldGroup::new(tag);
    for (field_name, field_value) in obj {
        group.insert(field_name.clone(), field_value.clone());
    }
    Some(group)
}

/// The top-level field names a header or subheader definition declares.
///
/// This is the authoritative answer to "is this metadata key a header field?" — it
/// comes from the same `.ksy` definition the writer serializes the header from, so
/// it cannot drift from what the header actually contains. Only top-level `seq`
/// entries are collected, because only a top-level field can appear as a top-level
/// metadata key; the names *inside* a nested group (`BAND_INFO`'s `IREPBAND`, say)
/// are reachable only through that group's value.
///
/// Names are returned uppercased and trimmed, matching how the reader keys them.
pub fn declared_field_ids(definition: &StructureDefinition) -> HashSet<String> {
    definition
        .fields
        .iter()
        .map(|field| field.id.trim().to_uppercase())
        .collect()
}

/// Extract TRE field groups from a MetadataProvider, in the provider's key order.
///
/// A key is a TRE when the container's own definition does not declare it as a
/// header field *and* the registry has a `tre_<tag>` definition to serialize it
/// with. Both halves are authoritative — the first comes from the `.ksy` the header
/// is written from, the second from the registry that does the writing — so nothing
/// here guesses from the shape of a value. That is what keeps array-valued nested
/// fields such as `IMAGE_INFO` and `BAND_INFO` out of the TRE path: they are
/// declared header fields, not objects that happen not to look like TREs.
///
/// Every instance of each tag comes from [`MetadataProvider::get_all`], so a
/// container holding the same CETAG more than once yields one group per instance —
/// see STDI-0002 Volume 1 §2, which describes a *sequence* of tagged record
/// extensions and imposes no uniqueness requirement. Order is load-bearing for such
/// repeats: `CSEPHA` instances are defined in time-sequence order (STDI-0002 Vol 1
/// App D) and `BCHIPA` instances form a UUID-linked series (Vol 1 App AR).
///
/// Tag order follows [`MetadataProvider::keys`], which is file order for a
/// reader-backed provider and sorted for [`BufferedMetadataProvider`]. Both are
/// stable, which envelope output requires.
///
/// A TRE this library has no definition for is kept when its value is the raw
/// form the reader produces (`{"_raw": "<hex>", "_length": N}`), so a read → write
/// copy passes unmodelled extensions through unchanged. The check is per instance:
/// any instance in raw form is kept, whatever its tag. An object-valued key that
/// is neither a declared header field, a known TRE, nor raw cannot be written and
/// is skipped with a warning, as is an empty object under a known tag.
///
/// [`BufferedMetadataProvider`]: crate::buffered::BufferedMetadataProvider
///
/// # Arguments
///
/// * `provider` - A MetadataProvider implementation
/// * `registry` - Registry supplying `tre_<tag>` definitions
/// * `header_field_ids` - Field names the target container declares, from
///   [`declared_field_ids`]
///
/// # Returns
///
/// A vector of [`TreFieldGroup`] in the order the provider reports the keys.
pub fn extract_tre_fields_from_provider(
    provider: &dyn crate::traits::MetadataProvider,
    registry: &StructureRegistry,
    header_field_ids: &HashSet<String>,
) -> Vec<TreFieldGroup> {
    provider
        .keys()
        .iter()
        .filter(|key| !header_field_ids.contains(&key.trim().to_uppercase()))
        .flat_map(|tag| {
            let defined = lookup_definition(registry, tag).is_some();
            let mut warned = false;
            provider
                .get_all(tag)
                .into_iter()
                .filter(|instance| {
                    let empty = matches!(instance, serde_json::Value::Object(o) if o.is_empty());
                    if defined && empty {
                        // An empty object carries nothing to serialize. It is what
                        // the reader yields for a known tag whose CEDATA decoded to
                        // no fields, so say it is dropped rather than drop it silently.
                        if !warned {
                            warned = true;
                            eprintln!(
                                "Warning: TRE '{}' has no field values; it cannot be written and was skipped",
                                tag.trim()
                            );
                        }
                        return false;
                    }
                    if defined || is_raw_tre_value(instance) {
                        return true;
                    }
                    // Only complain about values shaped like a TRE. A stray scalar
                    // under an unrecognized key is a plain field the container does
                    // not declare, not an extension the caller expected to be written.
                    if !warned && matches!(instance, serde_json::Value::Object(o) if !o.is_empty())
                    {
                        warned = true;
                        eprintln!(
                            "Warning: no TRE definition for '{}'; it cannot be written and was skipped",
                            tag.trim()
                        );
                    }
                    false
                })
                .filter_map(|instance| group_from_object(tag, &instance))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Validate that a CETAG is in the correct format.
///
/// A valid CETAG must:
/// - Be exactly 6 characters (or fewer, which will be space-padded)
/// - Contain only alphanumeric characters (A-Z, 0-9) and spaces
///
/// # Errors
///
/// Returns `JBPError::InvalidCetag` if the tag is invalid.
fn validate_cetag(tag: &str) -> Result<(), JBPError> {
    // Check length (must be at most 6 characters)
    if tag.len() > CETAG_SIZE {
        return Err(JBPError::InvalidCetag {
            tag: tag.to_string(),
        });
    }

    // Check that all characters are alphanumeric or space
    for c in tag.chars() {
        if !c.is_ascii_alphanumeric() && c != ' ' {
            return Err(JBPError::InvalidCetag {
                tag: tag.to_string(),
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tre_envelope_new_valid() {
        let envelope = TreEnvelope::new("GEOLOB", vec![1, 2, 3]).unwrap();
        assert_eq!(envelope.tag, "GEOLOB");
        assert_eq!(envelope.data, vec![1, 2, 3]);
    }

    #[test]
    fn tre_envelope_new_short_tag() {
        let envelope = TreEnvelope::new("TEST", vec![]).unwrap();
        assert_eq!(envelope.tag, "TEST");
    }

    #[test]
    fn tre_envelope_new_invalid_tag() {
        let result = TreEnvelope::new("INVALID!", vec![]);
        assert!(result.is_err());
        match result {
            Err(JBPError::InvalidCetag { tag }) => assert_eq!(tag, "INVALID!"),
            _ => panic!("Expected InvalidCetag error"),
        }
    }

    #[test]
    fn tre_envelope_new_tag_too_long() {
        let result = TreEnvelope::new("TOOLONG1", vec![]);
        assert!(result.is_err());
        match result {
            Err(JBPError::InvalidCetag { tag }) => assert_eq!(tag, "TOOLONG1"),
            _ => panic!("Expected InvalidCetag error"),
        }
    }

    #[test]
    fn tre_envelope_parse_valid() {
        // CETAG: "GEOLOB", CEL: "00003", CEDATA: [0x01, 0x02, 0x03]
        let data = b"GEOLOB00003\x01\x02\x03";
        let (envelope, consumed) = TreEnvelope::parse(data).unwrap();

        assert_eq!(envelope.tag, "GEOLOB");
        assert_eq!(envelope.data, vec![0x01, 0x02, 0x03]);
        assert_eq!(consumed, 14); // 6 + 5 + 3
    }

    #[test]
    fn tre_envelope_parse_empty_cedata() {
        let data = b"TEST  00000";
        let (envelope, consumed) = TreEnvelope::parse(data).unwrap();

        assert_eq!(envelope.tag, "TEST  ");
        assert_eq!(envelope.data, Vec::<u8>::new());
        assert_eq!(consumed, 11);
    }

    #[test]
    fn tre_envelope_parse_insufficient_header() {
        let data = b"GEOLO"; // Only 5 bytes, need at least 11
        let result = TreEnvelope::parse(data);

        assert!(result.is_err());
        match result {
            Err(JBPError::UnexpectedEof {
                expected,
                available,
            }) => {
                assert_eq!(expected, 11);
                assert_eq!(available, 5);
            }
            _ => panic!("Expected UnexpectedEof error"),
        }
    }

    #[test]
    fn tre_envelope_parse_insufficient_cedata() {
        // CEL says 10 bytes but only 3 available
        let data = b"GEOLOB00010\x01\x02\x03";
        let result = TreEnvelope::parse(data);

        assert!(result.is_err());
        match result {
            Err(JBPError::UnexpectedEof {
                expected,
                available,
            }) => {
                assert_eq!(expected, 21); // 11 + 10
                assert_eq!(available, 14); // 11 + 3
            }
            _ => panic!("Expected UnexpectedEof error"),
        }
    }

    #[test]
    fn tre_envelope_parse_invalid_cetag() {
        let data = b"GEO!OB00003\x01\x02\x03";
        let result = TreEnvelope::parse(data);

        assert!(result.is_err());
        match result {
            Err(JBPError::InvalidCetag { tag }) => assert_eq!(tag, "GEO!OB"),
            _ => panic!("Expected InvalidCetag error"),
        }
    }

    #[test]
    fn tre_envelope_parse_invalid_cel() {
        let data = b"GEOLOBabcde\x01\x02\x03";
        let result = TreEnvelope::parse(data);

        assert!(result.is_err());
        match result {
            Err(JBPError::InvalidFormat { message }) => {
                assert!(message.contains("not a valid number"));
            }
            _ => panic!("Expected InvalidFormat error"),
        }
    }

    #[test]
    fn tre_envelope_parse_all_single() {
        let data = b"GEOLOB00003\x01\x02\x03";
        let envelopes = TreEnvelope::parse_all(data).unwrap();

        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].tag, "GEOLOB");
        assert_eq!(envelopes[0].data, vec![0x01, 0x02, 0x03]);
    }

    #[test]
    fn tre_envelope_parse_all_multiple() {
        // Two TREs: GEOLOB with 3 bytes, TEST with 2 bytes
        let data = b"GEOLOB00003\x01\x02\x03TEST  00002\xAA\xBB";
        let envelopes = TreEnvelope::parse_all(data).unwrap();

        assert_eq!(envelopes.len(), 2);
        assert_eq!(envelopes[0].tag, "GEOLOB");
        assert_eq!(envelopes[0].data, vec![0x01, 0x02, 0x03]);
        assert_eq!(envelopes[1].tag, "TEST  ");
        assert_eq!(envelopes[1].data, vec![0xAA, 0xBB]);
    }

    #[test]
    fn tre_envelope_parse_all_empty() {
        let data = b"";
        let envelopes = TreEnvelope::parse_all(data).unwrap();
        assert!(envelopes.is_empty());
    }

    #[test]
    fn tre_envelope_to_bytes() {
        let envelope = TreEnvelope {
            tag: "GEOLOB".to_string(),
            data: vec![0x01, 0x02, 0x03],
        };

        let bytes = envelope.to_bytes();
        assert_eq!(bytes, b"GEOLOB00003\x01\x02\x03");
    }

    #[test]
    fn tre_envelope_to_bytes_short_tag() {
        let envelope = TreEnvelope {
            tag: "TEST".to_string(),
            data: vec![0x01],
        };

        let bytes = envelope.to_bytes();
        // Tag should be padded with spaces
        assert_eq!(bytes, b"TEST  00001\x01");
    }

    #[test]
    fn tre_envelope_to_bytes_empty_data() {
        let envelope = TreEnvelope {
            tag: "EMPTY ".to_string(),
            data: vec![],
        };

        let bytes = envelope.to_bytes();
        assert_eq!(bytes, b"EMPTY 00000");
    }

    #[test]
    fn tre_envelope_envelope_size() {
        let envelope = TreEnvelope {
            tag: "GEOLOB".to_string(),
            data: vec![0x01, 0x02, 0x03],
        };

        assert_eq!(envelope.envelope_size(), 14); // 6 + 5 + 3
    }

    #[test]
    fn tre_envelope_envelope_size_empty() {
        let envelope = TreEnvelope {
            tag: "TEST".to_string(),
            data: vec![],
        };

        assert_eq!(envelope.envelope_size(), 11); // 6 + 5 + 0
    }

    #[test]
    fn tre_envelope_round_trip() {
        let original = TreEnvelope {
            tag: "GEOLOB".to_string(),
            data: vec![0x01, 0x02, 0x03, 0x04, 0x05],
        };

        let bytes = original.to_bytes();
        let (parsed, consumed) = TreEnvelope::parse(&bytes).unwrap();

        assert_eq!(consumed, bytes.len());
        assert_eq!(parsed.tag, original.tag);
        assert_eq!(parsed.data, original.data);
    }

    #[test]
    fn tre_envelope_round_trip_short_tag() {
        let original = TreEnvelope {
            tag: "ABC".to_string(),
            data: vec![0xFF],
        };

        let bytes = original.to_bytes();
        let (parsed, _) = TreEnvelope::parse(&bytes).unwrap();

        // Tag will be padded with spaces when serialized
        assert_eq!(parsed.tag, "ABC   ");
        assert_eq!(parsed.data, original.data);
    }

    #[test]
    fn validate_cetag_valid() {
        assert!(validate_cetag("GEOLOB").is_ok());
        assert!(validate_cetag("TEST  ").is_ok());
        assert!(validate_cetag("ABC123").is_ok());
        assert!(validate_cetag("A").is_ok());
        assert!(validate_cetag("").is_ok());
    }

    #[test]
    fn validate_cetag_invalid_chars() {
        assert!(validate_cetag("GEO!OB").is_err());
        assert!(validate_cetag("TEST\n").is_err());
        assert!(validate_cetag("A@B").is_err());
        assert!(validate_cetag("TEST\t").is_err());
    }

    #[test]
    fn validate_cetag_too_long() {
        assert!(validate_cetag("TOOLONG1").is_err());
        assert!(validate_cetag("ABCDEFGH").is_err());
    }

    #[test]
    fn write_tre_envelopes_empty() {
        let envelopes: Vec<TreEnvelope> = vec![];
        let bytes = write_tre_envelopes(&envelopes);
        assert!(bytes.is_empty());
    }

    #[test]
    fn write_tre_envelopes_single() {
        let envelope = TreEnvelope::new("GEOLOB", vec![0x01, 0x02, 0x03]).unwrap();
        let bytes = write_tre_envelopes(&[envelope]);
        assert_eq!(bytes, b"GEOLOB00003\x01\x02\x03");
    }

    #[test]
    fn write_tre_envelopes_multiple() {
        let envelopes = vec![
            TreEnvelope::new("GEOLOB", vec![0x01, 0x02, 0x03]).unwrap(),
            TreEnvelope::new("TEST", vec![0xAA, 0xBB]).unwrap(),
        ];
        let bytes = write_tre_envelopes(&envelopes);
        // First envelope: "GEOLOB00003\x01\x02\x03" (14 bytes)
        // Second envelope: "TEST  00002\xAA\xBB" (13 bytes)
        assert_eq!(bytes.len(), 27);
        assert_eq!(&bytes[..14], b"GEOLOB00003\x01\x02\x03");
        assert_eq!(&bytes[14..], b"TEST  00002\xAA\xBB");
    }

    #[test]
    fn write_tre_envelopes_round_trip() {
        let original = vec![
            TreEnvelope::new("GEOLOB", vec![0x01, 0x02, 0x03]).unwrap(),
            TreEnvelope::new("SENSRB", vec![0x04, 0x05, 0x06, 0x07]).unwrap(),
        ];
        let bytes = write_tre_envelopes(&original);
        let parsed = TreEnvelope::parse_all(&bytes).unwrap();

        assert_eq!(parsed.len(), 2);
        // Tags are space-padded to 6 chars
        assert_eq!(parsed[0].tag, "GEOLOB");
        assert_eq!(parsed[0].data, vec![0x01, 0x02, 0x03]);
        assert_eq!(parsed[1].tag, "SENSRB");
        assert_eq!(parsed[1].data, vec![0x04, 0x05, 0x06, 0x07]);
    }

    // Tests for TreFieldGroup
    #[test]
    fn tre_field_group_new() {
        let group = TreFieldGroup::new("GEOLOB");
        assert_eq!(group.tag, "GEOLOB");
        assert!(group.is_empty());
        assert_eq!(group.len(), 0);
    }

    #[test]
    fn tre_field_group_insert_and_get() {
        let mut group = TreFieldGroup::new("GEOLOB");
        group.insert("ARV", serde_json::json!("000360000"));
        group.insert("BRV", serde_json::json!("000360000"));

        assert!(!group.is_empty());
        assert_eq!(group.len(), 2);
        assert_eq!(group.get("ARV"), Some(&serde_json::json!("000360000")));
        assert_eq!(group.get("BRV"), Some(&serde_json::json!("000360000")));
        assert_eq!(group.get("NONEXISTENT"), None);
    }

    // Tests for parse_tre_fields_from_metadata

    /// Provider that reports keys in file order, including repeated CETAGs.
    ///
    /// Stands in for the JBP providers without needing a NITF file: `keys` returns
    /// plain fields then extensions in file order, and `get_all` returns every
    /// instance under a tag.
    struct OrderedTreProvider {
        /// (CETAG, instances) in file order.
        get_all: Vec<(String, Vec<serde_json::Value>)>,
        fields: std::collections::HashMap<String, serde_json::Value>,
    }

    impl crate::traits::MetadataProvider for OrderedTreProvider {
        fn raw(&self) -> &[u8] {
            &[]
        }

        fn entries(
            &self,
            _prefix: Option<&str>,
        ) -> std::collections::HashMap<String, serde_json::Value> {
            let mut out = self.fields.clone();
            for (tag, instances) in &self.get_all {
                if let Some(first) = instances.first() {
                    out.insert(tag.clone(), first.clone());
                }
            }
            out
        }

        fn get_all(&self, tag: &str) -> Vec<serde_json::Value> {
            self.get_all
                .iter()
                .find(|(t, _)| t == tag)
                .map(|(_, instances)| instances.clone())
                .unwrap_or_default()
        }

        // Key order is the file order a reader-backed provider reports: plain
        // fields first, then extensions in the order they appeared.
        fn keys(&self) -> Vec<String> {
            let mut keys: Vec<String> = self.fields.keys().cloned().collect();
            keys.sort_unstable();
            keys.extend(self.get_all.iter().map(|(t, _)| t.clone()));
            keys
        }
    }

    /// Declared field names of the image subheader, the container most of these
    /// tests classify against.
    fn image_subheader_fields(registry: &StructureRegistry) -> HashSet<String> {
        declared_field_ids(
            &registry
                .get("nitf_02.10_image_subheader")
                .expect("image subheader definition ships with the crate"),
        )
    }

    #[test]
    fn extract_tre_fields_from_provider_keeps_every_instance_in_order() {
        let provider = OrderedTreProvider {
            get_all: vec![(
                "PIAPEA".to_string(),
                vec![
                    serde_json::json!({"LASTNME": "DURHAM"}),
                    serde_json::json!({"LASTNME": "DAILEY"}),
                    serde_json::json!({"LASTNME": "WEBB"}),
                ],
            )],
            fields: std::collections::HashMap::new(),
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);
        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        assert_eq!(groups.len(), 3);
        assert!(groups.iter().all(|g| g.tag == "PIAPEA"));
        assert_eq!(
            groups
                .iter()
                .map(|g| g.get("LASTNME").unwrap().as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["DURHAM", "DAILEY", "WEBB"]
        );
    }

    #[test]
    fn extract_tre_fields_from_provider_preserves_tag_order() {
        let provider = OrderedTreProvider {
            get_all: vec![
                ("SENSRB".to_string(), vec![serde_json::json!({"F": "1"})]),
                (
                    "GEOLOB".to_string(),
                    vec![serde_json::json!({"ARV": "000360000"})],
                ),
            ],
            fields: std::collections::HashMap::new(),
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);
        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        // The provider's order wins — it is the file order, not an alphabetical one.
        assert_eq!(
            groups.iter().map(|g| g.tag.as_str()).collect::<Vec<_>>(),
            vec!["SENSRB", "GEOLOB"]
        );
    }

    #[test]
    fn extract_tre_fields_from_provider_skips_declared_subheader_fields() {
        // BAND_INFO decodes to a JSON *array* and IID1 to a scalar. Neither is
        // excluded for its shape: both are declared fields of the image subheader
        // definition, which is what the classification consults.
        let mut fields = std::collections::HashMap::new();
        fields.insert("IID1".to_string(), serde_json::json!("TEST"));
        fields.insert(
            "BAND_INFO".to_string(),
            serde_json::json!([{"IREPBAND": "R"}]),
        );

        let provider = OrderedTreProvider {
            get_all: vec![(
                "GEOLOB".to_string(),
                vec![serde_json::json!({"ARV": "000360000"})],
            )],
            fields,
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);
        assert!(header_fields.contains("BAND_INFO"));

        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].tag, "GEOLOB");
    }

    #[test]
    fn extract_tre_fields_from_provider_skips_declared_file_header_fields() {
        // The file-header analogue, and the #11 hazard: IMAGE_INFO and the raw TRE
        // container fields are objects or arrays sitting in file-header metadata.
        let mut fields = std::collections::HashMap::new();
        fields.insert("FTITLE".to_string(), serde_json::json!("TEST"));
        fields.insert(
            "IMAGE_INFO".to_string(),
            serde_json::json!([{"LISH": "439"}]),
        );
        fields.insert("XHD".to_string(), serde_json::json!("4353444944..."));

        let provider = OrderedTreProvider {
            get_all: vec![(
                "GEOLOB".to_string(),
                vec![serde_json::json!({"ARV": "000360000"})],
            )],
            fields,
        };

        let registry = StructureRegistry::new();
        let header_fields = declared_field_ids(
            &registry
                .get("nitf_02.10_file_header")
                .expect("file header definition ships with the crate"),
        );
        assert!(header_fields.contains("IMAGE_INFO"));

        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].tag, "GEOLOB");
    }

    #[test]
    fn extract_tre_fields_from_provider_skips_keys_with_no_tre_definition() {
        // A nested dict the caller never meant as an extension. It is not a declared
        // header field, so the registry is the only thing standing between it and the
        // TRE path — and there is no `tre_obj` definition.
        let mut fields = std::collections::HashMap::new();
        fields.insert("OBJ".to_string(), serde_json::json!({"A": "1"}));

        let provider = OrderedTreProvider {
            get_all: vec![(
                "GEOLOB".to_string(),
                vec![serde_json::json!({"ARV": "000360000"})],
            )],
            fields,
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);

        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].tag, "GEOLOB");
    }

    #[test]
    fn extract_tre_fields_from_provider_keeps_raw_instances_of_unknown_tags() {
        // NOPEXX has no definition; its raw instances are kept in order, while a
        // field-valued instance of the same tag still cannot be written.
        let raw = |hex: &str| serde_json::json!({"_raw": hex, "_length": hex.len() / 2});
        let provider = OrderedTreProvider {
            get_all: vec![
                (
                    "GEOLOB".to_string(),
                    vec![serde_json::json!({"ARV": "000360000"})],
                ),
                (
                    "NOPEXX".to_string(),
                    vec![raw("41"), serde_json::json!({"A": "1"}), raw("4243")],
                ),
            ],
            fields: std::collections::HashMap::new(),
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);

        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        let summary: Vec<(&str, Option<&str>)> = groups
            .iter()
            .map(|g| (g.tag.as_str(), g.raw_cedata()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("GEOLOB", None),
                ("NOPEXX", Some("41")),
                ("NOPEXX", Some("4243"))
            ]
        );
    }

    #[test]
    fn extract_tre_fields_from_provider_skips_empty_instances_of_known_tags() {
        // A known tag whose CEDATA decoded to no fields reads back as `{}`; there is
        // nothing to write it from, so it is skipped (with a warning) and the
        // remaining instances are kept.
        let provider = OrderedTreProvider {
            get_all: vec![(
                "GEOLOB".to_string(),
                vec![
                    serde_json::json!({}),
                    serde_json::json!({"ARV": "000360000"}),
                ],
            )],
            fields: std::collections::HashMap::new(),
        };

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);

        let groups = extract_tre_fields_from_provider(&provider, &registry, &header_fields);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].get("ARV"), Some(&serde_json::json!("000360000")));
    }

    #[test]
    fn raw_tre_shape_is_exact() {
        assert!(is_raw_tre_value(&serde_json::json!({"_raw": "00"})));
        assert!(is_raw_tre_value(
            &serde_json::json!({"_raw": "00", "_length": 1})
        ));
        assert!(!is_raw_tre_value(&serde_json::json!({"_length": 1})));
        assert!(!is_raw_tre_value(&serde_json::json!({"_raw": 7})));
        assert!(!is_raw_tre_value(
            &serde_json::json!({"_raw": "00", "X": "1"})
        ));
        assert!(!is_raw_tre_value(&serde_json::json!("00")));
    }

    #[test]
    fn extract_tre_fields_from_provider_needs_no_provider_cooperation() {
        // A provider that overrides nothing but `entries` — every hand-built provider
        // and in-test mock. Classification is entirely external to it, so authoring a
        // TRE as a CETAG-keyed dict keeps working with no trait impl to write.
        struct PlainProvider(std::collections::HashMap<String, serde_json::Value>);

        impl crate::traits::MetadataProvider for PlainProvider {
            fn raw(&self) -> &[u8] {
                &[]
            }

            fn entries(
                &self,
                _prefix: Option<&str>,
            ) -> std::collections::HashMap<String, serde_json::Value> {
                self.0.clone()
            }
        }

        let mut fields = std::collections::HashMap::new();
        fields.insert("SENSRB".to_string(), serde_json::json!({"F": "1"}));
        fields.insert("GEOLOB".to_string(), serde_json::json!({"ARV": "1"}));
        fields.insert("IID1".to_string(), serde_json::json!("TEST"));

        let registry = StructureRegistry::new();
        let header_fields = image_subheader_fields(&registry);

        let mut tags: Vec<String> =
            extract_tre_fields_from_provider(&PlainProvider(fields), &registry, &header_fields)
                .into_iter()
                .map(|g| g.tag)
                .collect();
        tags.sort();

        assert_eq!(tags, vec!["GEOLOB", "SENSRB"]);
    }

    /// No TRE tag may collide with a declared header field name.
    ///
    /// The whole classification rests on this: a collision would make a real TRE look
    /// like a header field and silently drop it on write. Verified across the shipped
    /// corpus so that adding a colliding `.ksy` fails here rather than in the field.
    #[test]
    fn no_tre_tag_collides_with_a_declared_header_field() {
        let registry = StructureRegistry::new();

        let mut declared = HashSet::new();
        for container in [
            "nitf_02.10_file_header",
            "nitf_02.10_image_subheader",
            "nitf_02.10_graphic_subheader",
            "nitf_02.10_text_subheader",
            "nitf_02.10_des_subheader",
            "nsif_01.00_file_header",
        ] {
            if let Some(def) = registry.get(container) {
                declared.extend(declared_field_ids(&def));
            }
        }
        assert!(
            declared.contains("FTITLE"),
            "container definitions failed to load"
        );

        let collisions: Vec<String> = registry
            .list()
            .into_iter()
            .filter_map(|name| name.strip_prefix("tre_").map(str::to_uppercase))
            .filter(|tag| declared.contains(tag))
            .collect();

        assert!(
            collisions.is_empty(),
            "TRE tags collide with declared header fields: {:?}",
            collisions
        );
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    /// Strategy to generate valid CETAG strings (1-6 alphanumeric characters or spaces)
    fn valid_cetag_strategy() -> impl Strategy<Value = String> {
        // Generate 1-6 characters that are alphanumeric or space
        prop::collection::vec(
            prop::char::ranges(vec!['A'..='Z', '0'..='9', ' '..=' '].into()),
            1..=6,
        )
        .prop_map(|chars| chars.into_iter().collect::<String>())
    }

    /// Strategy to generate CEDATA bytes (0 to 99999 bytes, limited for practical testing)
    fn cedata_strategy() -> impl Strategy<Value = Vec<u8>> {
        // Limit to 1000 bytes for practical test performance
        prop::collection::vec(any::<u8>(), 0..=1000)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Feature: tre-des-support, Property 1: TRE Envelope Round-Trip
        ///
        /// For any valid TRE envelope (CETAG + CEL + CEDATA), parsing the envelope
        /// and then writing it back SHALL produce byte-identical output.
        ///
        /// **Validates: Requirements 1.1, 1.2, 1.3, 9.1, 9.2, 9.3, 9.4, 17.1**
        #[test]
        fn tre_envelope_round_trip_property(
            tag in valid_cetag_strategy(),
            data in cedata_strategy()
        ) {
            // Create a TRE envelope
            let envelope = TreEnvelope::new(tag.clone(), data.clone()).unwrap();

            // Serialize to bytes
            let bytes = envelope.to_bytes();

            // Parse back from bytes
            let (parsed, consumed) = TreEnvelope::parse(&bytes).unwrap();

            // Verify all bytes were consumed
            prop_assert_eq!(consumed, bytes.len(), "All bytes should be consumed");

            // Verify envelope size matches
            prop_assert_eq!(
                parsed.envelope_size(),
                bytes.len(),
                "Envelope size should match serialized bytes length"
            );

            // Verify CEDATA is preserved exactly
            prop_assert_eq!(
                &parsed.data,
                &data,
                "CEDATA should be preserved exactly"
            );

            // Verify tag is preserved (accounting for space padding)
            let expected_tag = format!("{:<6}", tag); // Left-justify, space-pad to 6 chars
            prop_assert_eq!(
                &parsed.tag,
                &expected_tag,
                "CETAG should be preserved (with space padding)"
            );

            // Verify round-trip produces byte-identical output
            let re_serialized = parsed.to_bytes();
            prop_assert_eq!(
                re_serialized,
                bytes,
                "Re-serialization should produce byte-identical output"
            );
        }

        /// Feature: tre-des-support, Property 1 (Extended): Multiple TRE Envelope Round-Trip
        ///
        /// For any sequence of valid TRE envelopes, parsing all envelopes and then
        /// writing them back SHALL produce byte-identical output.
        ///
        /// **Validates: Requirements 1.1, 1.2, 1.3, 9.1, 9.2, 9.3, 9.4, 17.1**
        #[test]
        fn tre_envelope_parse_all_round_trip_property(
            envelopes_data in prop::collection::vec(
                (valid_cetag_strategy(), cedata_strategy()),
                0..=5
            )
        ) {
            // Create TRE envelopes
            let envelopes: Vec<TreEnvelope> = envelopes_data
                .iter()
                .map(|(tag, data)| TreEnvelope::new(tag.clone(), data.clone()).unwrap())
                .collect();

            // Serialize all envelopes to a single byte buffer
            let mut bytes = Vec::new();
            for envelope in &envelopes {
                bytes.extend(envelope.to_bytes());
            }

            // Parse all envelopes back
            let parsed = TreEnvelope::parse_all(&bytes).unwrap();

            // Verify count matches
            prop_assert_eq!(
                parsed.len(),
                envelopes.len(),
                "Parsed envelope count should match original"
            );

            // Verify each envelope's data is preserved
            for (i, (original, parsed_env)) in envelopes.iter().zip(parsed.iter()).enumerate() {
                prop_assert_eq!(
                    &parsed_env.data,
                    &original.data,
                    "CEDATA should be preserved for envelope {}", i
                );

                // Verify tag (accounting for space padding)
                let expected_tag = format!("{:<6}", original.tag);
                prop_assert_eq!(
                    &parsed_env.tag,
                    &expected_tag,
                    "CETAG should be preserved for envelope {}", i
                );
            }

            // Verify round-trip produces byte-identical output
            let mut re_serialized = Vec::new();
            for envelope in &parsed {
                re_serialized.extend(envelope.to_bytes());
            }
            prop_assert_eq!(
                re_serialized,
                bytes,
                "Re-serialization should produce byte-identical output"
            );
        }

        /// Feature: tre-des-support, Property 8: TRE Validation Error Handling
        ///
        /// For any TRE with invalid CETAG format or mismatched CEL/CEDATA length,
        /// the parser SHALL return an appropriate error.
        ///
        /// **Validates: Requirements 1.4, 1.5, 16.1, 16.2**
        #[test]
        fn tre_validation_error_handling_invalid_cetag(
            // Generate invalid characters (not alphanumeric or space)
            invalid_char in prop::char::ranges(vec!['!'..='/', ':'..='@', '['..='`', '{'..='~'].into()),
            prefix in "[A-Z0-9]{0,5}",
            data in cedata_strategy()
        ) {
            // Create a tag with an invalid character
            let invalid_tag = format!("{}{}", prefix, invalid_char);

            // Attempting to create a TreEnvelope with invalid tag should fail
            let result = TreEnvelope::new(invalid_tag.clone(), data.clone());
            prop_assert!(
                result.is_err(),
                "Creating TreEnvelope with invalid CETAG '{}' should fail",
                invalid_tag
            );

            // Verify it's specifically an InvalidCetag error
            match result {
                Err(JBPError::InvalidCetag { tag }) => {
                    prop_assert_eq!(
                        tag, invalid_tag,
                        "Error should contain the invalid tag"
                    );
                }
                _ => prop_assert!(false, "Expected InvalidCetag error"),
            }
        }

        /// Feature: tre-des-support, Property 8 (Extended): CEL/CEDATA Length Validation
        ///
        /// When parsing a TRE envelope where CEL exceeds available bytes,
        /// the parser SHALL return an UnexpectedEof error.
        ///
        /// **Validates: Requirements 1.5, 16.2**
        #[test]
        fn tre_validation_error_handling_insufficient_data(
            tag in valid_cetag_strategy(),
            declared_len in 1usize..1000,
            // Actual data is shorter than declared
            actual_len_ratio in 0.0f64..0.99
        ) {
            let actual_len = ((declared_len as f64) * actual_len_ratio) as usize;
            let actual_data: Vec<u8> = (0..actual_len).map(|i| (i % 256) as u8).collect();

            // Build raw bytes with mismatched CEL
            let padded_tag = format!("{:<6}", tag);
            let cel_str = format!("{:05}", declared_len);

            let mut bytes = Vec::new();
            bytes.extend(padded_tag.as_bytes());
            bytes.extend(cel_str.as_bytes());
            bytes.extend(&actual_data);

            // Parsing should fail with UnexpectedEof
            let result = TreEnvelope::parse(&bytes);
            prop_assert!(
                result.is_err(),
                "Parsing TRE with insufficient data should fail"
            );

            match result {
                Err(JBPError::UnexpectedEof { expected, available }) => {
                    // Expected is CETAG(6) + CEL(5) + declared_len
                    let expected_total = 11 + declared_len;
                    prop_assert_eq!(
                        expected, expected_total,
                        "Expected bytes should be header + declared length"
                    );
                    prop_assert_eq!(
                        available, bytes.len(),
                        "Available bytes should match actual buffer size"
                    );
                }
                Err(other) => prop_assert!(
                    false,
                    "Expected UnexpectedEof error, got: {:?}",
                    other
                ),
                Ok(_) => prop_assert!(false, "Should have failed with UnexpectedEof"),
            }
        }

        /// Feature: tre-des-support, Property 8 (Extended): Minimum Header Validation
        ///
        /// When parsing a TRE envelope with fewer than 11 bytes (CETAG + CEL),
        /// the parser SHALL return an UnexpectedEof error.
        ///
        /// **Validates: Requirements 1.5**
        #[test]
        fn tre_validation_error_handling_short_header(
            short_len in 0usize..11
        ) {
            let bytes: Vec<u8> = (0..short_len).map(|i| b'A' + (i % 26) as u8).collect();

            let result = TreEnvelope::parse(&bytes);
            prop_assert!(
                result.is_err(),
                "Parsing TRE with {} bytes (< 11) should fail",
                short_len
            );

            match result {
                Err(JBPError::UnexpectedEof { expected, available }) => {
                    prop_assert_eq!(expected, 11, "Expected minimum header size of 11");
                    prop_assert_eq!(available, short_len, "Available should match input size");
                }
                Err(other) => prop_assert!(
                    false,
                    "Expected UnexpectedEof error, got: {:?}",
                    other
                ),
                Ok(_) => prop_assert!(false, "Should have failed with UnexpectedEof"),
            }
        }
    }
}
