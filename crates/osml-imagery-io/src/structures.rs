//! TRE and DES structure definitions: [`StructureRegistry`] and
//! [`StructureDefinition`].
//!
//! A registry resolves a structure name (`"TRE_GEOLOB"`) to its compiled-in
//! `.ksy` definition, or to one loaded from a search path. A definition names
//! its fields, describes how the parser classified each one
//! ([`StructureDefinition::describe_fields`]), and encodes and decodes the
//! structure's bytes to and from JSON values.

use std::collections::HashMap;

use crate::parser::{FieldDefinition, FieldType};
pub use crate::parser::{StructureDefinition, StructureRegistry, WriteError};

/// How the parser classifies a field.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// Text.
    String,
    /// Raw bytes.
    Bytes,
    /// Binary unsigned integer.
    UnsignedInt,
    /// Binary signed integer.
    SignedInt,
    /// Binary IEEE float.
    Float,
    /// A nested structure type.
    TypeRef,
}

impl FieldKind {
    /// The lowercase name: `string`, `bytes`, `uint`, `sint`, `float`,
    /// `typeref`.
    pub fn name(self) -> &'static str {
        match self {
            FieldKind::String => "string",
            FieldKind::Bytes => "bytes",
            FieldKind::UnsignedInt => "uint",
            FieldKind::SignedInt => "sint",
            FieldKind::Float => "float",
            FieldKind::TypeRef => "typeref",
        }
    }
}

/// One field of a structure, as the parser loaded it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDescription {
    /// Field identifier.
    pub id: String,
    /// The parser's classification.
    pub kind: FieldKind,
    /// Byte width for binary integer and float fields.
    pub width: Option<u8>,
    /// The referenced type's name, for [`FieldKind::TypeRef`].
    pub type_name: Option<String>,
    /// For [`FieldKind::TypeRef`], whether the name resolves to a type in the
    /// structure's own `types` map.
    pub type_resolved: Option<bool>,
    /// The field has an `if:` condition.
    pub conditional: bool,
    /// The field repeats.
    pub repeated: bool,
}

impl FieldDescription {
    fn of(field: &FieldDefinition, parent: &StructureDefinition) -> Self {
        let (kind, width, type_name, type_resolved) = match &field.field_type {
            FieldType::String => (FieldKind::String, None, None, None),
            FieldType::Bytes => (FieldKind::Bytes, None, None, None),
            FieldType::UnsignedInt(w) => (FieldKind::UnsignedInt, Some(*w), None, None),
            FieldType::SignedInt(w) => (FieldKind::SignedInt, Some(*w), None, None),
            FieldType::Float(w) => (FieldKind::Float, Some(*w), None, None),
            FieldType::TypeRef(name) => (
                FieldKind::TypeRef,
                None,
                Some(name.clone()),
                Some(parent.types.contains_key(name)),
            ),
        };
        Self {
            id: field.id.clone(),
            kind,
            width,
            type_name,
            type_resolved,
            conditional: field.condition.is_some(),
            repeated: field.repeat.is_some(),
        }
    }
}

impl StructureDefinition {
    /// The structure identifier (the `.ksy` `meta.id`).
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The human-readable title, if the definition has one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The number of top-level fields.
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// The top-level field names, in definition order.
    pub fn field_names(&self) -> Vec<String> {
        self.fields.iter().map(|f| f.id.clone()).collect()
    }

    /// The top-level fields as the parser classified them, in definition
    /// order — the authoritative classification, not a re-parse of the source.
    pub fn describe_fields(&self) -> Vec<FieldDescription> {
        self.fields
            .iter()
            .map(|f| FieldDescription::of(f, self))
            .collect()
    }

    /// Each nested type's fields, keyed by type name.
    pub fn describe_types(&self) -> HashMap<String, Vec<FieldDescription>> {
        self.types
            .iter()
            .map(|(name, nested)| (name.clone(), nested.describe_fields()))
            .collect()
    }

    /// Encodes field values to the structure's bytes.
    ///
    /// Fields are written in definition order from matching `values` (names
    /// match case-insensitively): scalars become field values, arrays repeated
    /// fields, objects single nested fields. `bytes` fields take a lowercase
    /// hex string, as [`decode`](StructureDefinition::decode) produces. With
    /// `strict`, numeric encodings are validated exactly; otherwise numeric
    /// fields are relaxed to BCS-A, the metadata write default.
    ///
    /// # Errors
    ///
    /// A missing required field, an over-large value, or (with `strict`) an
    /// out-of-spec value.
    pub fn encode(
        &self,
        values: &HashMap<String, serde_json::Value>,
        strict: bool,
    ) -> Result<Vec<u8>, WriteError> {
        crate::parser::codec::encode_fields(self, values, strict)
    }

    /// Decodes the structure's bytes to field values: repeated fields as
    /// arrays, nested types as objects, `bytes` fields as lowercase hex.
    /// Fields that cannot be read are omitted.
    pub fn decode(&self, data: &[u8]) -> HashMap<String, serde_json::Value> {
        // Every nested type of the current TRE definitions is defined in the
        // same file, so no registry is needed to resolve type references.
        crate::parser::codec::decode_fields(self, data, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_a_compiled_in_definition() {
        let registry = StructureRegistry::new();
        let def = registry.get("tre_geolob").expect("GEOLOB is compiled in");
        let names = def.field_names();
        assert_eq!(names.first().map(String::as_str), Some("ARV"));
        let fields = def.describe_fields();
        assert_eq!(fields.len(), names.len());
        assert!(fields.iter().all(|f| f.kind == FieldKind::String));
        assert!(fields.iter().all(|f| !f.conditional && !f.repeated));
    }

    #[test]
    fn encode_decode_round_trip() {
        let registry = StructureRegistry::new();
        let def = registry.get("tre_geolob").unwrap();
        let values: HashMap<String, serde_json::Value> = [
            ("ARV", "000360000"),
            ("BRV", "000360000"),
            ("LSO", "-0000000000.0000"),
            ("PSO", "+0000000000.0000"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), serde_json::Value::from(v)))
        .collect();
        let bytes = def.encode(&values, false).unwrap();
        let decoded = def.decode(&bytes);
        for key in ["ARV", "BRV"] {
            assert_eq!(decoded[key], values[key], "{key}");
        }
    }

    /// Left-justify `value` in a `size`-byte field padded with spaces.
    fn field(value: &[u8], size: usize) -> Vec<u8> {
        let mut bytes = value.to_vec();
        bytes.resize(size, b' ');
        bytes
    }

    /// Decode `data` with the named definition, check `expected` string
    /// fields, and re-encode the decoded values back to the same bytes.
    fn assert_round_trips(tre: &str, data: &[u8], expected: &[(&str, &str)]) {
        let registry = StructureRegistry::new();
        let def = registry.get(tre).unwrap();
        let decoded = def.decode(data);
        for (key, value) in expected {
            let actual = decoded[*key].as_str().unwrap_or_else(|| panic!("{key}"));
            assert_eq!(actual.trim_end(), *value, "{key}");
        }
        assert_eq!(
            def.encode(&decoded, false).unwrap(),
            data,
            "{tre} re-encode"
        );
    }

    /// ILLUMB `BAND_UNIT` is ECS-A: the byte 0xB5 is "µ" (one character per
    /// byte), not invalid UTF-8, so the field decodes and re-encodes intact.
    #[test]
    fn illumb_ecs_a_units_round_trip() {
        let mut data = Vec::new();
        data.extend(b"0001"); // NUM_BANDS
        data.extend(field(b"\xB5m", 40)); // BAND_UNIT
        data.extend(field(b"0.4", 16)); // LBOUND
        data.extend(field(b"0.9", 16)); // UBOUND
        data.extend(b"00"); // NUM_OTHERS
        data.extend(b"1"); // NUM_COMS
        data.extend(field(b"Comment \xA9", 80)); // COMMENTS
        data.extend(field(b"World Geodetic System 1984", 80)); // GEO_DATUM
        data.extend(b"WGE "); // GEO_DATUM_CODE
        data.extend(field(b"World Geodetic System 1984", 80)); // ELLIPSOID_NAME
        data.extend(b"WE "); // ELLIPSOID_CODE
        data.extend(field(b"Geodetic", 80)); // VERTICAL_DATUM_REF
        data.extend(b"GEOD"); // VERTICAL_REF_CODE
        data.extend([0x80, 0x00, 0x00]); // EXISTENCE_MASK: RAD_QUANTITY present
        data.extend(field(b"Radiance", 40)); // RAD_QUANTITY
        data.extend(field(b"W/(m\xB2 sr \xB5m)", 40)); // RADQ_UNIT
        data.extend(b"000"); // NUM_ILLUM_SETS
        assert_round_trips(
            "tre_illumb",
            &data,
            &[("BAND_UNIT", "µm"), ("RADQ_UNIT", "W/(m² sr µm)")],
        );
        let decoded = StructureRegistry::new()
            .get("tre_illumb")
            .unwrap()
            .decode(&data);
        assert_eq!(
            decoded["COMMENTS"][0].as_str().unwrap().trim_end(),
            "Comment ©"
        );
    }

    /// PIXMTA `UNIT` (inside each repeated metric entry) is ECS-A.
    #[test]
    fn pixmta_ecs_a_unit_round_trips() {
        let mut data = Vec::new();
        data.extend(b"000"); // NUMAIS
        data.extend(b"+0.0000000E+00"); // ORIGIN_X
        data.extend(b"+0.0000000E+00"); // ORIGIN_Y
        data.extend(b"+1.0000000E+00"); // SCALE_X
        data.extend(b"+1.0000000E+00"); // SCALE_Y
        data.extend(b"F"); // SAMPLE_MODE
        data.extend(b"00001"); // NUMMETRICS
        data.extend(b"A"); // PERBAND
        data.extend(field(b"Wavelength", 40)); // DESCRIPTION
        data.extend(field(b"\xB5m", 40)); // UNIT
        data.extend(b"N"); // FITTYPE
        data.extend(b"00000"); // RESERVED_LEN
        assert_round_trips("tre_pixmta", &data, &[]);
        let decoded = StructureRegistry::new()
            .get("tre_pixmta")
            .unwrap()
            .decode(&data);
        assert_eq!(
            decoded["METRICS"][0]["UNIT"].as_str().unwrap().trim_end(),
            "µm"
        );
    }

    /// An ECS-A character above U+00FF has no single-byte code: encoding it
    /// is an error rather than a field that is wider in bytes than declared.
    #[test]
    fn ecs_a_field_rejects_characters_above_u00ff() {
        let registry = StructureRegistry::new();
        let def = registry.get("tre_pixmta").unwrap();
        let mut data = Vec::new();
        data.extend(b"000+0.0000000E+00+0.0000000E+00+1.0000000E+00+1.0000000E+00F00001A");
        data.extend(field(b"Wavelength", 40));
        data.extend(field(b"um", 40));
        data.extend(b"N00000");
        let mut values = def.decode(&data);
        values.get_mut("METRICS").unwrap()[0]["UNIT"] = serde_json::json!("\u{3BC}m");
        let err = def.encode(&values, false).unwrap_err().to_string();
        assert!(err.contains("U+03BC"), "{err}");
    }

    #[test]
    fn kind_names() {
        assert_eq!(FieldKind::UnsignedInt.name(), "uint");
        assert_eq!(FieldKind::TypeRef.name(), "typeref");
    }
}
