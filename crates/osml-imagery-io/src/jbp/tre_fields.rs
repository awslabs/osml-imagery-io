//! TRE field access using runtime-loaded definitions.
//!
//! This module provides helper functions for accessing TRE (Tagged Record Extension)
//! fields using the data-driven parser infrastructure. TRE definitions are loaded
//! from `.ksy` files at runtime via the Structure Registry, enabling new TRE types
//! to be supported without code changes.

use std::sync::Arc;

use super::tre::{TreEnvelope, TreFieldGroup, MAX_CEDATA_SIZE};
use crate::parser::codec;
use crate::parser::{
    AccessError, StructureAccessor, StructureDefinition, StructureRegistry, WriteError,
};

/// Look up a TRE definition from the registry by CETAG.
///
/// Normalizes the tag (trim whitespace, lowercase) and prepends `tre_` to form
/// the registry key. Returns `None` if no definition exists for this tag.
pub(crate) fn lookup_definition(
    registry: &StructureRegistry,
    tag: &str,
) -> Option<Arc<StructureDefinition>> {
    let normalized_tag = tag.trim().to_lowercase();
    let def_name = format!("tre_{}", normalized_tag);
    registry.get(&def_name)
}

/// Create a StructureAccessor for a TRE's CEDATA.
///
/// Looks up the TRE definition from the registry using the pattern `tre_{cetag_lowercase}`
/// and creates an accessor for parsing the CEDATA bytes.
///
/// # Arguments
///
/// * `registry` - The structure registry containing TRE definitions
/// * `tag` - The 6-character CETAG identifying the TRE type (will be trimmed and lowercased)
/// * `cedata` - The raw CEDATA bytes to parse
///
/// # Returns
///
/// * `Ok(Some(accessor))` - If a definition exists and the accessor was created successfully
/// * `Ok(None)` - If no definition exists for this TRE tag (unknown TRE)
/// * `Err(AccessError)` - If the definition exists but accessor creation failed
pub fn create_accessor<'a>(
    registry: &StructureRegistry,
    tag: &str,
    cedata: &'a [u8],
) -> Result<Option<StructureAccessor<'a>>, AccessError> {
    let definition = match lookup_definition(registry, tag) {
        Some(def) => def,
        None => return Ok(None),
    };

    let accessor = StructureAccessor::new(Arc::clone(&definition), cedata)?;
    Ok(Some(accessor))
}

/// Serialize a TRE field group to CEDATA bytes.
///
/// Uses the TRE definition from the registry to serialize field values to binary.
/// Field names in the group should match the field IDs in the definition (case-insensitive).
///
/// # Arguments
///
/// * `registry` - The structure registry containing TRE definitions
/// * `group` - The TRE field group containing field values to serialize
///
/// # Returns
///
/// * `Ok(Some(cedata))` - If a definition exists and serialization succeeded
/// * `Ok(None)` - If no definition exists for this TRE tag (unknown TRE)
/// * `Err(WriteError)` - If serialization failed (missing required fields, invalid values, etc.)
///
/// # Requirements
///
/// _Requirements: 8.1, 8.2, 8.3_
pub fn serialize_tre_fields(
    registry: &StructureRegistry,
    group: &TreFieldGroup,
    strict: bool,
) -> Result<Option<Vec<u8>>, WriteError> {
    let definition = match lookup_definition(registry, &group.tag) {
        Some(def) => def,
        None => return Ok(None),
    };

    // Delegate the format-agnostic recursion to the parser codec layer.
    let cedata = codec::encode_fields(&definition, &group.fields, strict)?;
    Ok(Some(cedata))
}

/// Serialize a TRE field group to a TreEnvelope.
///
/// A group in the reader's raw form (`{"_raw": "<hex>", "_length": N}`, see
/// [`TreFieldGroup::raw_cedata`]) is emitted verbatim: its CEDATA is the decoded
/// hex and its CEL is that byte count. The reader produces this form for a tag
/// with no definition, so this is how such a TRE survives a read → write copy
/// unchanged. The writer also honours the raw form under a tag that has a
/// definition: it is checked before any definition lookup and regardless of `strict`,
/// which governs field-level encoding only. Otherwise the fields are serialized
/// through the tag's definition with [`serialize_tre_fields`].
///
/// # Arguments
///
/// * `registry` - The structure registry containing TRE definitions
/// * `group` - The TRE field group containing field values to serialize
///
/// # Returns
///
/// * `Ok(Some(envelope))` - If the group is raw, or a definition exists and
///   serialization succeeded
/// * `Ok(None)` - If the group is not raw and no definition exists for its tag
/// * `Err` - If serialization or envelope creation failed, or the raw CEDATA is
///   not valid hex or is longer than CEL can describe
pub fn serialize_tre_to_envelope(
    registry: &StructureRegistry,
    group: &TreFieldGroup,
    strict: bool,
) -> Result<Option<TreEnvelope>, SerializeTreError> {
    let cedata = match group.raw_cedata() {
        Some(hex) => decode_raw_cedata(&group.tag, hex)?,
        None => match serialize_tre_fields(registry, group, strict)? {
            Some(data) => data,
            None => return Ok(None),
        },
    };

    // Create the envelope
    let envelope =
        TreEnvelope::new(&group.tag, cedata).map_err(|e| SerializeTreError::InvalidTag {
            tag: group.tag.clone(),
            source: e,
        })?;

    Ok(Some(envelope))
}

/// Decode the hex CEDATA of a raw TRE group, checking it fits the CEL field.
fn decode_raw_cedata(tag: &str, hex: &str) -> Result<Vec<u8>, SerializeTreError> {
    let invalid = |reason: String| SerializeTreError::InvalidRawData {
        tag: tag.to_string(),
        reason,
    };
    let cedata = codec::decode_hex(hex)
        .ok_or_else(|| invalid("the _raw value is not an even-length hex string".to_string()))?;
    if cedata.len() > MAX_CEDATA_SIZE {
        return Err(invalid(format!(
            "{} bytes of CEDATA exceed the {MAX_CEDATA_SIZE} a 5-digit CEL can describe",
            cedata.len()
        )));
    }
    Ok(cedata)
}

/// Serialize a sequence of TRE field groups to TreEnvelopes.
///
/// Groups are serialized in the order given, and the same group may appear more
/// than once under the same CETAG — a container holds a *sequence* of extensions
/// (STDI-0002 Volume 1 §2), and for repeats the order is part of the meaning:
/// `CSEPHA` instances are recorded in time-sequence order (Vol 1 App D) and
/// `BCHIPA` instances form a UUID-linked series (Vol 1 App AR). Because the input
/// is an ordered slice rather than a map, the same input always produces the same
/// bytes.
///
/// Groups in the reader's raw form are written verbatim (see
/// [`serialize_tre_to_envelope`]), so unmodelled TREs keep their place in the
/// sequence. A non-raw group whose tag has no definition cannot be serialized and
/// is skipped; [`extract_tre_fields_from_provider`] warns about those before they
/// get here.
///
/// [`extract_tre_fields_from_provider`]: super::tre::extract_tre_fields_from_provider
///
/// # Arguments
///
/// * `registry` - The structure registry containing TRE definitions
/// * `groups` - TRE field groups in the order they should be written
///
/// # Returns
///
/// A vector of TreEnvelopes for every raw or serializable group, in input order.
pub fn serialize_tre_groups_to_envelopes(
    registry: &StructureRegistry,
    groups: &[TreFieldGroup],
    strict: bool,
) -> Result<Vec<TreEnvelope>, SerializeTreError> {
    let mut envelopes = Vec::with_capacity(groups.len());

    for group in groups {
        if let Some(envelope) = serialize_tre_to_envelope(registry, group, strict)? {
            envelopes.push(envelope);
        }
    }

    Ok(envelopes)
}

/// Error type for TRE serialization operations.
#[derive(Debug, thiserror::Error)]
pub enum SerializeTreError {
    /// Error writing TRE fields
    #[error("Failed to serialize TRE fields: {0}")]
    WriteError(#[from] WriteError),

    /// A raw TRE's `_raw` value cannot be written as CEDATA
    #[error("Invalid raw data for TRE '{tag}': {reason}")]
    InvalidRawData { tag: String, reason: String },

    /// Invalid CETAG format
    #[error("Invalid CETAG '{tag}': {source}")]
    InvalidTag {
        tag: String,
        #[source]
        source: super::error::JBPError,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{Encoding, FieldDefinition, FieldType, SizeSpec, StructureDefinition};

    /// Create a simple GEOLOB-like TRE definition for testing
    fn create_test_geolob_definition() -> StructureDefinition {
        StructureDefinition::new("tre_geolob")
            .with_title("Geographic Location TRE")
            .with_field(
                FieldDefinition::new("ARV", FieldType::String)
                    .with_size(SizeSpec::Fixed(9))
                    .with_encoding(Encoding::BcsN)
                    .with_doc("Longitude density"),
            )
            .with_field(
                FieldDefinition::new("BRV", FieldType::String)
                    .with_size(SizeSpec::Fixed(9))
                    .with_encoding(Encoding::BcsN)
                    .with_doc("Latitude density"),
            )
            .with_field(
                FieldDefinition::new("LSO", FieldType::String)
                    .with_size(SizeSpec::Fixed(15))
                    .with_encoding(Encoding::BcsN)
                    .with_doc("Longitude of reference origin"),
            )
            .with_field(
                FieldDefinition::new("PSO", FieldType::String)
                    .with_size(SizeSpec::Fixed(15))
                    .with_encoding(Encoding::BcsN)
                    .with_doc("Latitude of reference origin"),
            )
    }

    #[test]
    fn create_accessor_returns_none_for_unknown_tre() {
        let registry = StructureRegistry::new();
        let cedata = b"test data";

        let result = create_accessor(&registry, "UNKNOWN", cedata).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn create_accessor_returns_accessor_for_known_tre() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        // Create CEDATA matching the GEOLOB structure (9 + 9 + 15 + 15 = 48 bytes)
        let cedata = b"000360000000360000+000.000000000+00.0000000000";

        let result = create_accessor(&registry, "GEOLOB", cedata).unwrap();
        assert!(result.is_some());

        let accessor = result.unwrap();
        assert_eq!(accessor.definition().id, "tre_geolob");
    }

    #[test]
    fn create_accessor_handles_whitespace_in_tag() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let cedata = b"000360000000360000+000.000000000+00.0000000000";

        // Tag with trailing spaces
        let result = create_accessor(&registry, "GEOLOB ", cedata).unwrap();
        assert!(result.is_some());
    }

    #[test]
    fn create_accessor_is_case_insensitive() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let cedata = b"000360000000360000+000.000000000+00.0000000000";

        // Lowercase tag
        let result = create_accessor(&registry, "geolob", cedata).unwrap();
        assert!(result.is_some());
    }

    #[test]
    fn create_accessor_can_read_fields() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        // Create CEDATA with known values
        // ARV: "000360000" (9 bytes)
        // BRV: "000360000" (9 bytes)
        // LSO: "+000.000000000" (15 bytes)
        // PSO: "+00.0000000000" (15 bytes)
        let cedata = b"000360000000360000+000.000000000+00.0000000000";

        let accessor = create_accessor(&registry, "GEOLOB", cedata)
            .unwrap()
            .unwrap();

        // Read the ARV field
        let arv = accessor.get("ARV").unwrap();
        assert_eq!(arv.as_str().unwrap(), "000360000");

        // Read the BRV field
        let brv = accessor.get("BRV").unwrap();
        assert_eq!(brv.as_str().unwrap(), "000360000");
    }

    /// Create a TRE definition with a repeated scalar field (like RPC00B coefficients)
    fn create_test_repeated_scalar_definition() -> StructureDefinition {
        use crate::parser::{Expression, RepeatSpec};

        StructureDefinition::new("tre_rpctest")
            .with_title("RPC-like TRE with repeated scalars")
            .with_field(
                FieldDefinition::new("COUNT", FieldType::String)
                    .with_size(SizeSpec::Fixed(2))
                    .with_encoding(Encoding::BcsN),
            )
            .with_field(
                FieldDefinition::new("COEFFS", FieldType::String)
                    .with_size(SizeSpec::Fixed(6))
                    .with_encoding(Encoding::BcsA)
                    .with_repeat(RepeatSpec::Expression(Expression::MethodCall {
                        target: Box::new(Expression::FieldRef("COUNT".to_string())),
                        method: "to_i".to_string(),
                    })),
            )
    }

    #[test]
    fn serialize_scalar_array_roundtrip() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_rpctest", create_test_repeated_scalar_definition());

        // Build CEDATA: COUNT=03, then 3 x 6-byte coefficients
        let cedata = b"03COEF01COEF02COEF03";

        // Read with accessor
        let accessor = create_accessor(&registry, "RPCTEST", cedata)
            .unwrap()
            .unwrap();
        let count_val = accessor.get("COUNT").unwrap();
        assert_eq!(count_val.as_str().unwrap(), "03");
        let coeffs = accessor.get("COEFFS").unwrap();
        match coeffs {
            crate::parser::Value::Array(arr) => assert_eq!(arr.len(), 3),
            _ => panic!("Expected array"),
        }

        // Build a TreFieldGroup with the array
        let mut group = TreFieldGroup::new("RPCTEST");
        group.insert("COUNT", serde_json::json!("03"));
        group.insert("COEFFS", serde_json::json!(["COEF01", "COEF02", "COEF03"]));

        // Serialize
        let result = serialize_tre_fields(&registry, &group, false).unwrap();
        assert!(result.is_some());
        let serialized = result.unwrap();

        // Verify byte-identical output
        assert_eq!(serialized, cedata.to_vec());
    }

    /// Create a TRE definition with nested repeated types (like J2KLRA layers)
    fn create_test_nested_type_definition() -> StructureDefinition {
        use crate::parser::{Expression, RepeatSpec};

        let layer_info = StructureDefinition::new("layer_info")
            .with_field(
                FieldDefinition::new("LAYER_ID", FieldType::String)
                    .with_size(SizeSpec::Fixed(3))
                    .with_encoding(Encoding::BcsN),
            )
            .with_field(
                FieldDefinition::new("BITRATE", FieldType::String)
                    .with_size(SizeSpec::Fixed(9))
                    .with_encoding(Encoding::BcsA),
            );

        StructureDefinition::new("tre_j2ktest")
            .with_title("J2KLRA-like TRE with nested types")
            .with_field(
                FieldDefinition::new("NLAYERS", FieldType::String)
                    .with_size(SizeSpec::Fixed(3))
                    .with_encoding(Encoding::BcsN),
            )
            .with_field(
                FieldDefinition::new("LAYERS", FieldType::TypeRef("layer_info".to_string()))
                    .with_size(SizeSpec::Fixed(12)) // 3 + 9 = 12 bytes per layer
                    .with_repeat(RepeatSpec::Expression(Expression::MethodCall {
                        target: Box::new(Expression::FieldRef("NLAYERS".to_string())),
                        method: "to_i".to_string(),
                    })),
            )
            .with_type("layer_info", layer_info)
    }

    #[test]
    fn serialize_nested_object_array_roundtrip() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_j2ktest", create_test_nested_type_definition());

        // Build CEDATA: NLAYERS=02, then 2 x layer_info (3 + 9 = 12 bytes each)
        let cedata = b"002001RATE00001002RATE00002";

        // Read with accessor to verify parsing works
        let accessor = create_accessor(&registry, "J2KTEST", cedata)
            .unwrap()
            .unwrap();
        let nlayers = accessor.get("NLAYERS").unwrap();
        assert_eq!(nlayers.as_str().unwrap(), "002");

        // Build a TreFieldGroup with nested objects
        let mut group = TreFieldGroup::new("J2KTEST");
        group.insert("NLAYERS", serde_json::json!("002"));
        group.insert(
            "LAYERS",
            serde_json::json!([
                {"LAYER_ID": "001", "BITRATE": "RATE00001"},
                {"LAYER_ID": "002", "BITRATE": "RATE00002"}
            ]),
        );

        // Serialize
        let result = serialize_tre_fields(&registry, &group, false).unwrap();
        assert!(result.is_some());
        let serialized = result.unwrap();

        // Verify byte-identical output
        assert_eq!(serialized, cedata.to_vec());
    }

    /// Create a TRE definition with deeply nested repeats (like HISTOA events with IPCOMS)
    fn create_test_deeply_nested_definition() -> StructureDefinition {
        use crate::parser::{Expression, RepeatSpec};

        let ipcom_type = StructureDefinition::new("ipcom_entry").with_field(
            FieldDefinition::new("COMMENT", FieldType::String)
                .with_size(SizeSpec::Fixed(10))
                .with_encoding(Encoding::BcsA),
        );

        let event_type = StructureDefinition::new("processing_event")
            .with_field(
                FieldDefinition::new("PDATE", FieldType::String)
                    .with_size(SizeSpec::Fixed(8))
                    .with_encoding(Encoding::BcsA),
            )
            .with_field(
                FieldDefinition::new("NIPCOM", FieldType::String)
                    .with_size(SizeSpec::Fixed(2))
                    .with_encoding(Encoding::BcsN),
            )
            .with_field(
                FieldDefinition::new("IPCOMS", FieldType::TypeRef("ipcom_entry".to_string()))
                    .with_size(SizeSpec::Fixed(10))
                    .with_repeat(RepeatSpec::Expression(Expression::MethodCall {
                        target: Box::new(Expression::FieldRef("NIPCOM".to_string())),
                        method: "to_i".to_string(),
                    })),
            )
            .with_type("ipcom_entry", ipcom_type);

        StructureDefinition::new("tre_histtest")
            .with_title("HISTOA-like TRE with deeply nested repeats")
            .with_field(
                FieldDefinition::new("NEVENTS", FieldType::String)
                    .with_size(SizeSpec::Fixed(2))
                    .with_encoding(Encoding::BcsN),
            )
            .with_field(
                FieldDefinition::new("EVENTS", FieldType::TypeRef("processing_event".to_string()))
                    .with_size(SizeSpec::Expression(Expression::Literal(
                        crate::parser::Literal::Integer(0),
                    )))
                    .with_repeat(RepeatSpec::Expression(Expression::MethodCall {
                        target: Box::new(Expression::FieldRef("NEVENTS".to_string())),
                        method: "to_i".to_string(),
                    })),
            )
            .with_type("processing_event", event_type)
    }

    #[test]
    fn serialize_deeply_nested_roundtrip() {
        let mut registry = StructureRegistry::new();
        let def = create_test_deeply_nested_definition();
        registry.register("tre_histtest", def);

        // Build CEDATA:
        // NEVENTS=01
        // Event 0: PDATE=20240101, NIPCOM=02, IPCOM[0]=COMMENT001, IPCOM[1]=COMMENT002
        let cedata = b"0120240101\
02\
COMMENT001\
COMMENT002";

        // Build a TreFieldGroup with deeply nested objects
        let mut group = TreFieldGroup::new("HISTTEST");
        group.insert("NEVENTS", serde_json::json!("01"));
        group.insert(
            "EVENTS",
            serde_json::json!([
                {
                    "PDATE": "20240101",
                    "NIPCOM": "02",
                    "IPCOMS": [
                        {"COMMENT": "COMMENT001"},
                        {"COMMENT": "COMMENT002"}
                    ]
                }
            ]),
        );

        // Serialize
        let result = serialize_tre_fields(&registry, &group, false).unwrap();
        assert!(result.is_some());
        let serialized = result.unwrap();

        // Verify byte-identical output
        assert_eq!(
            std::str::from_utf8(&serialized).unwrap(),
            std::str::from_utf8(cedata).unwrap()
        );
    }

    #[test]
    fn serialize_unknown_tre_returns_none() {
        let registry = StructureRegistry::new();
        let group = TreFieldGroup::new("UNKNOWN");
        let result = serialize_tre_fields(&registry, &group, false).unwrap();
        assert!(result.is_none());
    }

    /// Build three GEOLOB groups whose ARV values distinguish the instances.
    fn geolob_instances() -> Vec<TreFieldGroup> {
        ["000360001", "000360002", "000360003"]
            .iter()
            .map(|arv| {
                let mut group = TreFieldGroup::new("GEOLOB");
                group.insert("ARV", serde_json::json!(*arv));
                group.insert("BRV", serde_json::json!("000360000"));
                group.insert("LSO", serde_json::json!("000000000000000"));
                group.insert("PSO", serde_json::json!("000000000000000"));
                group
            })
            .collect()
    }

    #[test]
    fn serialize_tre_groups_emits_one_envelope_per_instance_in_order() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let envelopes =
            serialize_tre_groups_to_envelopes(&registry, &geolob_instances(), false).unwrap();

        assert_eq!(envelopes.len(), 3);
        assert!(envelopes.iter().all(|e| e.tag == "GEOLOB"));
        // The ARV field leads the CEDATA, so the instance order is readable there.
        let arvs: Vec<&str> = envelopes
            .iter()
            .map(|e| std::str::from_utf8(&e.data[..9]).unwrap())
            .collect();
        assert_eq!(arvs, vec!["000360001", "000360002", "000360003"]);
    }

    #[test]
    fn serialize_tre_groups_is_byte_identical_across_runs() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        // Interleave two tags so a map-backed implementation would have a chance to
        // reorder them; the ordered slice makes repeat runs identical.
        let mut groups = geolob_instances();
        groups.insert(1, {
            let mut other = TreFieldGroup::new("GEOLOB");
            other.insert("ARV", serde_json::json!("000360009"));
            other.insert("BRV", serde_json::json!("000360000"));
            other.insert("LSO", serde_json::json!("000000000000000"));
            other.insert("PSO", serde_json::json!("000000000000000"));
            other
        });

        let first = crate::jbp::tre::write_tre_envelopes(
            &serialize_tre_groups_to_envelopes(&registry, &groups, false).unwrap(),
        );
        let second = crate::jbp::tre::write_tre_envelopes(
            &serialize_tre_groups_to_envelopes(&registry, &groups, false).unwrap(),
        );

        assert_eq!(first, second);
        assert_eq!(first.len(), 4 * (11 + 48));
    }

    #[test]
    fn serialize_tre_groups_skips_unknown_tags_but_keeps_order() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let mut groups = geolob_instances();
        // An unknown TRE has no definition, so it is dropped rather than written.
        let mut unknown = TreFieldGroup::new("NOPEXX");
        unknown.insert("WHATEVER", serde_json::json!("1"));
        groups.insert(1, unknown);

        let envelopes = serialize_tre_groups_to_envelopes(&registry, &groups, false).unwrap();

        assert_eq!(envelopes.len(), 3);
        let arvs: Vec<&str> = envelopes
            .iter()
            .map(|e| std::str::from_utf8(&e.data[..9]).unwrap())
            .collect();
        assert_eq!(arvs, vec!["000360001", "000360002", "000360003"]);
    }

    /// The reader's raw form of a TRE, as a field group.
    fn raw_group(tag: &str, hex: &str, length: usize) -> TreFieldGroup {
        let mut group = TreFieldGroup::new(tag);
        group.insert("_raw", serde_json::json!(hex));
        group.insert("_length", serde_json::json!(length));
        group
    }

    #[test]
    fn raw_unknown_tre_is_written_verbatim_in_order() {
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let mut groups = geolob_instances();
        groups.insert(1, raw_group("NOPEXX", "00ff41207e", 5));

        for strict in [false, true] {
            let envelopes = serialize_tre_groups_to_envelopes(&registry, &groups, strict).unwrap();
            let tags: Vec<&str> = envelopes.iter().map(|e| e.tag.as_str()).collect();
            assert_eq!(tags, vec!["GEOLOB", "NOPEXX", "GEOLOB", "GEOLOB"]);
            assert_eq!(
                envelopes[1].to_bytes(),
                [b"NOPEXX00005".as_slice(), &[0x00, 0xff, 0x41, 0x20, 0x7e]].concat()
            );
        }
    }

    #[test]
    fn raw_tre_cel_comes_from_the_bytes_not_length() {
        let registry = StructureRegistry::new();
        // A stale `_length`, or none at all, cannot produce a malformed envelope.
        for group in [raw_group("NOPEXX", "414243", 99), {
            let mut g = TreFieldGroup::new("NOPEXX");
            g.insert("_raw", serde_json::json!("414243"));
            g
        }] {
            let envelope = serialize_tre_to_envelope(&registry, &group, false)
                .unwrap()
                .unwrap();
            assert_eq!(envelope.to_bytes(), b"NOPEXX00003ABC");
        }
    }

    #[test]
    fn raw_tre_under_a_known_tag_is_not_reencoded() {
        // The reader only produces the raw form for tags with no definition, but the
        // writer honours it under a known tag too: a CEL that disagrees with
        // GEOLOB's 48 bytes is written as given, not re-encoded.
        let mut registry = StructureRegistry::new();
        registry.register("tre_geolob", create_test_geolob_definition());

        let group = raw_group("GEOLOB", "3030303336", 5);
        let envelope = serialize_tre_to_envelope(&registry, &group, true)
            .unwrap()
            .unwrap();
        assert_eq!(envelope.to_bytes(), b"GEOLOB0000500036");
    }

    #[test]
    fn empty_raw_tre_is_written() {
        let registry = StructureRegistry::new();
        let envelope = serialize_tre_to_envelope(&registry, &raw_group("NOPEXX", "", 0), false)
            .unwrap()
            .unwrap();
        assert_eq!(envelope.to_bytes(), b"NOPEXX00000");
    }

    #[test]
    fn raw_tre_with_other_fields_is_not_raw() {
        // Any field besides `_raw`/`_length` makes it an ordinary field group, which
        // an unknown tag cannot serialize.
        let registry = StructureRegistry::new();
        let mut group = raw_group("NOPEXX", "41", 1);
        group.insert("OTHER", serde_json::json!("x"));
        assert!(group.raw_cedata().is_none());
        assert!(serialize_tre_to_envelope(&registry, &group, false)
            .unwrap()
            .is_none());
    }

    #[test]
    fn malformed_raw_tre_is_an_error() {
        let registry = StructureRegistry::new();
        for hex in ["abc", "zz"] {
            let err = serialize_tre_to_envelope(&registry, &raw_group("NOPEXX", hex, 1), false)
                .unwrap_err();
            assert!(
                matches!(&err, SerializeTreError::InvalidRawData { tag, .. } if tag == "NOPEXX"),
                "{err}"
            );
        }

        let too_long = "00".repeat(MAX_CEDATA_SIZE + 1);
        let err = serialize_tre_to_envelope(&registry, &raw_group("NOPEXX", &too_long, 0), false)
            .unwrap_err();
        assert!(matches!(err, SerializeTreError::InvalidRawData { .. }));

        let at_limit = "00".repeat(MAX_CEDATA_SIZE);
        let envelope =
            serialize_tre_to_envelope(&registry, &raw_group("NOPEXX", &at_limit, 0), false)
                .unwrap()
                .unwrap();
        assert_eq!(&envelope.to_bytes()[6..11], b"99999");
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use crate::parser::{
        Encoding, Expression, FieldDefinition, FieldType, RepeatSpec, SizeSpec, StructureDefinition,
    };
    use proptest::prelude::*;

    /// Strategy to generate valid BCS-A alphanumeric strings without trailing spaces
    /// (since BCS-A strings are right-trimmed when parsed)
    fn bcsa_string_no_trailing_space(len: usize) -> impl Strategy<Value = String> {
        // Generate alphanumeric characters (no spaces to avoid trimming issues)
        prop::collection::vec(prop::char::ranges(vec!['A'..='Z', '0'..='9'].into()), len)
            .prop_map(|chars| chars.into_iter().collect::<String>())
    }

    /// Create a simple TRE definition with fixed-size string fields for testing
    fn create_simple_tre_definition(field_sizes: &[(String, usize)]) -> StructureDefinition {
        let mut def = StructureDefinition::new("tre_test");
        for (name, size) in field_sizes {
            def = def.with_field(
                FieldDefinition::new(name.clone(), FieldType::String)
                    .with_size(SizeSpec::Fixed(*size))
                    .with_encoding(Encoding::BcsA),
            );
        }
        def
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(100))]

        /// Feature: tre-des-support, Property 3: Known TRE Field Extraction
        ///
        /// For any TRE with a known definition, parsing the CEDATA SHALL produce
        /// a field map where each field path returns the correct value according
        /// to the definition.
        ///
        /// **Validates: Requirements 2.1, 2.2, 2.4, 2.5**
        #[test]
        fn prop_3_known_tre_field_extraction(
            field1_value in bcsa_string_no_trailing_space(10),
            field2_value in bcsa_string_no_trailing_space(8),
            field3_value in bcsa_string_no_trailing_space(15),
        ) {
            // Create a TRE definition with known field sizes
            let field_sizes = vec![
                ("field1".to_string(), 10usize),
                ("field2".to_string(), 8usize),
                ("field3".to_string(), 15usize),
            ];
            let definition = create_simple_tre_definition(&field_sizes);

            // Register the definition
            let mut registry = StructureRegistry::new();
            registry.register("tre_test", definition);

            // Build CEDATA from the field values
            let mut cedata = Vec::new();
            cedata.extend(field1_value.as_bytes());
            cedata.extend(field2_value.as_bytes());
            cedata.extend(field3_value.as_bytes());

            // Create accessor using tre_fields module
            let accessor = create_accessor(&registry, "TEST", &cedata)
                .expect("Should not error")
                .expect("Definition should exist");

            // Verify each field can be extracted and matches the input value
            let extracted_field1 = accessor.get("field1")
                .expect("field1 should be accessible");
            prop_assert_eq!(
                extracted_field1.as_str().unwrap(),
                &field1_value,
                "field1 value should match input"
            );

            let extracted_field2 = accessor.get("field2")
                .expect("field2 should be accessible");
            prop_assert_eq!(
                extracted_field2.as_str().unwrap(),
                &field2_value,
                "field2 value should match input"
            );

            let extracted_field3 = accessor.get("field3")
                .expect("field3 should be accessible");
            prop_assert_eq!(
                extracted_field3.as_str().unwrap(),
                &field3_value,
                "field3 value should match input"
            );
        }

        /// Feature: metadata-restructure, Property 3 (Extended): Repeated field extraction
        ///
        /// For any TRE with repeated fields, accessing the field SHALL return a
        /// Value::Array, and indexing into that array SHALL return the correct values.
        ///
        /// **Validates: Requirements 2.4, 2.5**
        #[test]
        fn prop_3_repeated_field_extraction(
            values in prop::collection::vec(bcsa_string_no_trailing_space(5), 1..=5),
        ) {
            // Create a TRE definition with a repeated field
            let count = values.len();

            // Create repeat expression that references the count field
            let repeat_expr = Expression::MethodCall {
                target: Box::new(Expression::FieldRef("count".to_string())),
                method: "to_i".to_string(),
            };

            let def = StructureDefinition::new("tre_repeat_test")
                .with_field(
                    FieldDefinition::new("count", FieldType::String)
                        .with_size(SizeSpec::Fixed(3))
                        .with_encoding(Encoding::BcsN),
                )
                .with_field(
                    FieldDefinition::new("items", FieldType::String)
                        .with_size(SizeSpec::Fixed(5))
                        .with_encoding(Encoding::BcsA)
                        .with_repeat(RepeatSpec::Expression(repeat_expr)),
                );

            // Register the definition
            let mut registry = StructureRegistry::new();
            registry.register("tre_repeat_test", def);

            // Build CEDATA: count field (3 bytes) + repeated items (5 bytes each)
            let mut cedata = Vec::new();
            cedata.extend(format!("{:03}", count).as_bytes());
            for value in &values {
                cedata.extend(value.as_bytes());
            }

            // Create accessor
            let accessor = create_accessor(&registry, "REPEAT_TEST", &cedata)
                .expect("Should not error")
                .expect("Definition should exist");

            // Verify count field
            let extracted_count = accessor.get("count")
                .expect("count should be accessible");
            prop_assert_eq!(
                extracted_count.as_str().unwrap(),
                &format!("{:03}", count),
                "count value should match"
            );

            // Verify repeated field returns Value::Array
            let items_value = accessor.get("items")
                .expect("items should be accessible");
            match items_value {
                crate::parser::Value::Array(arr) => {
                    prop_assert_eq!(arr.len(), count, "Array length should match count");
                    for (i, expected_value) in values.iter().enumerate() {
                        prop_assert_eq!(
                            arr[i].as_str().unwrap(),
                            expected_value,
                            "items[{}] value should match input", i
                        );
                    }
                }
                other => {
                    prop_assert!(false, "Expected Value::Array, got {:?}", other);
                }
            }
        }
    }
}
