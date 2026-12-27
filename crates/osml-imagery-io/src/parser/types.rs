//! Core type definitions for the data-driven binary parser.
//!
//! This module contains the fundamental types used to represent structure
//! definitions parsed from KSY YAML files.

use std::borrow::Cow;
use std::collections::HashMap;

use super::expression::{Expression, Node};

/// A complete structure definition parsed from a KSY file.
#[derive(Debug, Clone)]
pub struct StructureDefinition {
    /// Unique identifier for this structure
    pub(crate) id: String,
    /// Human-readable title
    pub(crate) title: Option<String>,
    /// Default byte order (big or little endian)
    pub(crate) endian: Endian,
    /// Ordered sequence of field definitions
    pub(crate) fields: Vec<FieldDefinition>,
    /// Named nested type definitions
    pub(crate) types: HashMap<String, StructureDefinition>,
    /// Enumeration definitions
    pub(crate) enums: HashMap<String, EnumDefinition>,
    /// Compile-time constants declared in the top-level `consts:` section.
    ///
    /// Each entry is an intermediary [`Node`] — a scalar or a string-keyed
    /// [`Node::Map`] — seeded once into the root evaluation context on both the
    /// read and write paths, where the `[]` subscript operator navigates it.
    /// Consts are a top-level-file-only concept; to reach nested type scopes
    /// (which resolve enclosing scalars via the scalar-only inherited snapshot,
    /// not a `Map` node), the loader stamps the file-level consts onto every
    /// nested type's `consts` so each scope seeds them directly.
    pub(crate) consts: HashMap<String, Node>,
    /// Typed parameters this type declares (`params:` section).
    ///
    /// A parameterized type reference (`type: foo(expr)`) evaluates each argument
    /// in the *enclosing* scope and binds it by position to these parameters,
    /// seeding the bound values by name into the child evaluation context. This
    /// is the scoped, unambiguous alternative to threading the positional
    /// `_index` across a nesting boundary. Empty for types that take no
    /// parameters.
    pub(crate) params: Vec<ParamDefinition>,
}

impl StructureDefinition {
    /// Create a new structure definition with the given id.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: None,
            endian: Endian::Big,
            fields: Vec::new(),
            types: HashMap::new(),
            enums: HashMap::new(),
            consts: HashMap::new(),
            params: Vec::new(),
        }
    }

    /// Set the title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the endianness.
    pub fn with_endian(mut self, endian: Endian) -> Self {
        self.endian = endian;
        self
    }

    /// Add a field definition.
    pub fn with_field(mut self, field: FieldDefinition) -> Self {
        self.fields.push(field);
        self
    }

    /// Add a nested type definition.
    pub fn with_type(mut self, name: impl Into<String>, def: StructureDefinition) -> Self {
        self.types.insert(name.into(), def);
        self
    }

    /// Add an enum definition.
    pub fn with_enum(mut self, name: impl Into<String>, def: EnumDefinition) -> Self {
        self.enums.insert(name.into(), def);
        self
    }

    /// Add a compile-time const node (a scalar or string-keyed map).
    pub fn with_const(mut self, name: impl Into<String>, node: Node) -> Self {
        self.consts.insert(name.into(), node);
        self
    }

    /// Add a typed parameter (declared order is the binding order).
    pub fn with_param(mut self, param: ParamDefinition) -> Self {
        self.params.push(param);
        self
    }
}

/// A typed parameter declared in a type's `params:` section.
///
/// At a parameterized reference (`type: foo(expr)`), the positional argument is
/// evaluated in the enclosing scope and bound to this parameter's [`id`] in the
/// child context, where it participates in navigation and shadowing like any
/// other named node. [`type_hint`] records the declared `type:` for
/// documentation and future coercion; the evaluator itself is dynamically typed,
/// so a bound scalar is used as-is.
///
/// [`id`]: ParamDefinition::id
/// [`type_hint`]: ParamDefinition::type_hint
#[derive(Debug, Clone, PartialEq)]
pub struct ParamDefinition {
    /// Parameter name — the key the bound argument is seeded under in the child.
    pub id: String,
    /// Declared parameter type (e.g. `s4`), if any. Advisory only.
    pub type_hint: Option<String>,
}

impl ParamDefinition {
    /// Create a parameter with the given name and optional declared type.
    pub fn new(id: impl Into<String>, type_hint: Option<String>) -> Self {
        Self {
            id: id.into(),
            type_hint,
        }
    }
}

/// Definition of a single field in a structure.
#[derive(Debug, Clone)]
pub struct FieldDefinition {
    /// Field identifier (used in path access)
    pub id: String,
    /// Field type specification
    pub field_type: FieldType,
    /// Size in bytes (for strings/bytes) or expression
    pub size: SizeSpec,
    /// Character encoding for strings
    pub encoding: Option<Encoding>,
    /// Padding character for fixed-width fields
    pub pad: Option<u8>,
    /// Conditional expression (field present only if true)
    pub condition: Option<Expression>,
    /// Repetition specification
    pub repeat: Option<RepeatSpec>,
    /// Documentation string
    pub doc: Option<String>,
    /// Arguments passed to a parameterized type reference (`type: foo(a, b)`).
    ///
    /// Each argument is an [`Expression`] evaluated in *this* field's (enclosing)
    /// scope and bound by position to the referenced type's
    /// [`params`](StructureDefinition::params). Empty for a plain type reference
    /// or a non-`TypeRef` field.
    pub type_args: Vec<Expression>,
}

impl FieldDefinition {
    /// Create a new field definition with the given id and type.
    pub fn new(id: impl Into<String>, field_type: FieldType) -> Self {
        Self {
            id: id.into(),
            field_type,
            size: SizeSpec::Fixed(0),
            encoding: None,
            pad: None,
            condition: None,
            repeat: None,
            doc: None,
            type_args: Vec::new(),
        }
    }

    /// Set the size specification.
    pub fn with_size(mut self, size: SizeSpec) -> Self {
        self.size = size;
        self
    }

    /// Set the encoding.
    pub fn with_encoding(mut self, encoding: Encoding) -> Self {
        self.encoding = Some(encoding);
        self
    }

    /// Set the padding character.
    pub fn with_pad(mut self, pad: u8) -> Self {
        self.pad = Some(pad);
        self
    }

    /// Set the condition expression.
    pub fn with_condition(mut self, condition: Expression) -> Self {
        self.condition = Some(condition);
        self
    }

    /// Set the repetition specification.
    pub fn with_repeat(mut self, repeat: RepeatSpec) -> Self {
        self.repeat = Some(repeat);
        self
    }

    /// Set the documentation string.
    pub fn with_doc(mut self, doc: impl Into<String>) -> Self {
        self.doc = Some(doc.into());
        self
    }

    /// Set the parameterized-type-reference argument expressions.
    pub fn with_type_args(mut self, type_args: Vec<Expression>) -> Self {
        self.type_args = type_args;
        self
    }
}

/// Supported field types.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldType {
    /// Fixed-size string with encoding
    String,
    /// Raw byte array
    Bytes,
    /// Unsigned integer (1, 2, or 4 bytes)
    UnsignedInt(u8),
    /// Signed integer (1, 2, or 4 bytes)
    SignedInt(u8),
    /// IEEE 754 big-endian float (4 or 8 bytes)
    Float(u8),
    /// Reference to a nested type
    TypeRef(String),
}

impl FieldType {
    /// Create an unsigned 8-bit integer type (u1).
    pub fn u1() -> Self {
        Self::UnsignedInt(1)
    }

    /// Create an unsigned 16-bit integer type (u2).
    pub fn u2() -> Self {
        Self::UnsignedInt(2)
    }

    /// Create an unsigned 32-bit integer type (u4).
    pub fn u4() -> Self {
        Self::UnsignedInt(4)
    }

    /// Create a signed 8-bit integer type (s1).
    pub fn s1() -> Self {
        Self::SignedInt(1)
    }

    /// Create a signed 16-bit integer type (s2).
    pub fn s2() -> Self {
        Self::SignedInt(2)
    }

    /// Create a signed 32-bit integer type (s4).
    pub fn s4() -> Self {
        Self::SignedInt(4)
    }

    /// Create a 32-bit big-endian float type (f4be).
    pub fn f4be() -> Self {
        Self::Float(4)
    }

    /// Create a 64-bit big-endian float type (f8be).
    pub fn f8be() -> Self {
        Self::Float(8)
    }
}

/// Character encodings for NITF fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// ASCII (default)
    Ascii,
    /// NITF Basic Character Set - Alphanumeric (ASCII 0x20-0x7E)
    BcsA,
    /// NITF Basic Character Set - Numeric (digits 0-9, plus, minus, decimal point, slash)
    BcsN,
    /// NITF Basic Character Set - Numeric Integer (digits 0-9, plus, minus;
    /// JBP §4.6.3.1 "BCS-N integer")
    BcsNI,
    /// NITF Basic Character Set - Numeric Positive Integer (digits 0-9 only)
    BcsNPI,
    /// NITF Extended Character Set - Alphanumeric: one byte per character,
    /// codes 0x20–0x7E and 0xA0–0xFF (JBP §4.6.3.1), which coincide with
    /// ISO 8859-1 (JBP Annex D, Table D-1)
    EcsA,
    /// Full UTF-8 (multi-byte sequences valid; validated at sequence level)
    Utf8,
}

impl Encoding {
    /// Get the default padding character for this encoding.
    pub fn default_pad(&self) -> u8 {
        match self {
            Encoding::Ascii | Encoding::BcsA | Encoding::EcsA | Encoding::Utf8 => 0x20, // space
            Encoding::BcsN | Encoding::BcsNI | Encoding::BcsNPI => 0x30,                // '0'
        }
    }

    /// Validate that a byte is valid for this encoding.
    ///
    /// For `Encoding::Utf8`, always returns `true` because multi-byte continuation
    /// bytes (0x80–0xBF) are valid in context but not in isolation. Use `validate()`
    /// for sequence-level UTF-8 correctness.
    pub fn is_valid_byte(&self, byte: u8) -> bool {
        match self {
            Encoding::Ascii => byte.is_ascii(),
            Encoding::BcsA => (0x20..=0x7E).contains(&byte),
            Encoding::BcsN => {
                // Per JBP spec (page 25): digits 0-9, plus, minus, decimal point, slash, space
                (0x30..=0x39).contains(&byte)
                    || byte == 0x20 // space
                    || byte == 0x2B // '+'
                    || byte == 0x2D // '-'
                    || byte == 0x2E // '.'
                    || byte == 0x2F // '/'
            }
            Encoding::BcsNI => {
                // Integer subset: digits 0-9, plus, minus, and space
                (0x30..=0x39).contains(&byte) || byte == 0x20 || byte == 0x2B || byte == 0x2D
            }
            Encoding::BcsNPI => {
                // Positive integer subset: digits 0-9 and space only
                (0x30..=0x39).contains(&byte) || byte == 0x20
            }
            Encoding::EcsA => matches!(byte, 0x20..=0x7E | 0xA0..=0xFF),
            Encoding::Utf8 => true, // sequence-level check done in validate()
        }
    }

    /// Validate that all bytes are valid for this encoding.
    ///
    /// For `Encoding::Utf8`, performs a sequence-level check via `std::str::from_utf8`.
    pub fn validate(&self, data: &[u8]) -> bool {
        match self {
            Encoding::Utf8 => std::str::from_utf8(data).is_ok(),
            _ => data.iter().all(|&b| self.is_valid_byte(b)),
        }
    }
}

/// Decode the bytes of a string field according to its declared encoding.
///
/// ECS-A is a single-byte character set (JBP §4.6.3.1) whose codes are the
/// ISO 8859-1 code points (JBP Annex D, Table D-1), so each byte decodes to the
/// character with the same value: 0xC2 0xBF is the two characters `Â¿`, not
/// the UTF-8 sequence for `¿`. Every other encoding decodes as UTF-8; the
/// declared encoding is otherwise advisory on read, because real-world
/// producers often deviate from it.
pub(crate) fn decode_text(
    encoding: Option<Encoding>,
    bytes: &[u8],
) -> Result<Cow<'_, str>, std::str::Utf8Error> {
    if encoding == Some(Encoding::EcsA) && !bytes.is_ascii() {
        return Ok(Cow::Owned(bytes.iter().map(|&b| char::from(b)).collect()));
    }
    std::str::from_utf8(bytes).map(Cow::Borrowed)
}

/// Encode a string for a field with the given encoding: the inverse of
/// [`decode_text`].
///
/// ECS-A encodes one byte per character, so a character above U+00FF has no
/// encoding and is returned as the error. Every other encoding writes the
/// string's UTF-8 bytes.
pub(crate) fn encode_text(encoding: Option<Encoding>, s: &str) -> Result<Cow<'_, [u8]>, char> {
    if encoding == Some(Encoding::EcsA) && !s.is_ascii() {
        return s
            .chars()
            .map(|c| u8::try_from(c).map_err(|_| c))
            .collect::<Result<Vec<u8>, char>>()
            .map(Cow::Owned);
    }
    Ok(Cow::Borrowed(s.as_bytes()))
}

/// Byte order (endianness).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Endian {
    /// Big-endian (most significant byte first) - default for NITF
    #[default]
    Big,
    /// Little-endian (least significant byte first)
    Little,
}

/// Size specification (fixed or expression-based).
#[derive(Debug, Clone)]
pub enum SizeSpec {
    /// Fixed size in bytes
    Fixed(usize),
    /// Size determined by expression
    Expression(Expression),
    /// Consume all remaining bytes from current offset to end of data
    Eos,
}

impl SizeSpec {
    /// Create a fixed size specification.
    pub fn fixed(size: usize) -> Self {
        Self::Fixed(size)
    }

    /// Create an expression-based size specification.
    pub fn expr(expr: Expression) -> Self {
        Self::Expression(expr)
    }

    /// Get the fixed size if this is a fixed specification.
    pub fn as_fixed(&self) -> Option<usize> {
        match self {
            SizeSpec::Fixed(size) => Some(*size),
            SizeSpec::Expression(_) | SizeSpec::Eos => None,
        }
    }
}

/// Repetition specification.
#[derive(Debug, Clone)]
pub enum RepeatSpec {
    /// Repeat a fixed number of times
    Count(usize),
    /// Repeat based on expression result
    Expression(Expression),
    /// Repeat until condition is true
    Until(Expression),
    /// Repeat until end of stream
    Eos,
}

impl RepeatSpec {
    /// Create a fixed count repetition.
    pub fn count(n: usize) -> Self {
        Self::Count(n)
    }

    /// Create an expression-based repetition.
    pub fn expr(expr: Expression) -> Self {
        Self::Expression(expr)
    }

    /// Create an until-condition repetition.
    pub fn until(condition: Expression) -> Self {
        Self::Until(condition)
    }

    /// Create an end-of-stream repetition.
    pub fn eos() -> Self {
        Self::Eos
    }
}

/// Enumeration definition mapping integer values to names.
#[derive(Debug, Clone, Default)]
pub struct EnumDefinition {
    /// Mapping from integer value to name
    pub values: HashMap<i64, String>,
}

impl EnumDefinition {
    /// Create a new empty enum definition.
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
        }
    }

    /// Add a value mapping.
    pub fn with_value(mut self, value: i64, name: impl Into<String>) -> Self {
        self.values.insert(value, name.into());
        self
    }

    /// Get the name for a value.
    pub fn get_name(&self, value: i64) -> Option<&str> {
        self.values.get(&value).map(|s| s.as_str())
    }

    /// Get the value for a name.
    pub fn get_value(&self, name: &str) -> Option<i64> {
        self.values
            .iter()
            .find(|(_, n)| n.as_str() == name)
            .map(|(v, _)| *v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_definition_builder() {
        let def = StructureDefinition::new("test_struct")
            .with_title("Test Structure")
            .with_endian(Endian::Little)
            .with_field(
                FieldDefinition::new("field1", FieldType::String).with_size(SizeSpec::fixed(10)),
            );

        assert_eq!(def.id, "test_struct");
        assert_eq!(def.title, Some("Test Structure".to_string()));
        assert_eq!(def.endian, Endian::Little);
        assert_eq!(def.fields.len(), 1);
        assert_eq!(def.fields[0].id, "field1");
    }

    #[test]
    fn field_definition_builder() {
        let field = FieldDefinition::new("test_field", FieldType::String)
            .with_size(SizeSpec::fixed(20))
            .with_encoding(Encoding::BcsA)
            .with_pad(0x20)
            .with_doc("A test field");

        assert_eq!(field.id, "test_field");
        assert_eq!(field.field_type, FieldType::String);
        assert!(matches!(field.size, SizeSpec::Fixed(20)));
        assert_eq!(field.encoding, Some(Encoding::BcsA));
        assert_eq!(field.pad, Some(0x20));
        assert_eq!(field.doc, Some("A test field".to_string()));
    }

    #[test]
    fn field_type_integer_constructors() {
        assert_eq!(FieldType::u1(), FieldType::UnsignedInt(1));
        assert_eq!(FieldType::u2(), FieldType::UnsignedInt(2));
        assert_eq!(FieldType::u4(), FieldType::UnsignedInt(4));
        assert_eq!(FieldType::s1(), FieldType::SignedInt(1));
        assert_eq!(FieldType::s2(), FieldType::SignedInt(2));
        assert_eq!(FieldType::s4(), FieldType::SignedInt(4));
    }

    #[test]
    fn encoding_default_pad() {
        assert_eq!(Encoding::Ascii.default_pad(), 0x20);
        assert_eq!(Encoding::BcsA.default_pad(), 0x20);
        assert_eq!(Encoding::BcsN.default_pad(), 0x30);
        assert_eq!(Encoding::BcsNPI.default_pad(), 0x30);
        assert_eq!(Encoding::EcsA.default_pad(), 0x20);
        assert_eq!(Encoding::Utf8.default_pad(), 0x20);
    }

    #[test]
    fn encoding_bcs_a_validation() {
        // Valid BCS-A: ASCII 0x20-0x7E
        assert!(Encoding::BcsA.is_valid_byte(0x20)); // space
        assert!(Encoding::BcsA.is_valid_byte(0x41)); // 'A'
        assert!(Encoding::BcsA.is_valid_byte(0x7E)); // '~'

        // Invalid BCS-A
        assert!(!Encoding::BcsA.is_valid_byte(0x1F)); // below range
        assert!(!Encoding::BcsA.is_valid_byte(0x7F)); // DEL
        assert!(!Encoding::BcsA.is_valid_byte(0x00)); // NUL
    }

    #[test]
    fn encoding_bcs_n_validation() {
        // Valid BCS-N: digits 0-9, plus, minus, decimal point, slash, space
        assert!(Encoding::BcsN.is_valid_byte(0x30)); // '0'
        assert!(Encoding::BcsN.is_valid_byte(0x35)); // '5'
        assert!(Encoding::BcsN.is_valid_byte(0x39)); // '9'
        assert!(Encoding::BcsN.is_valid_byte(0x20)); // space
        assert!(Encoding::BcsN.is_valid_byte(0x2B)); // '+'
        assert!(Encoding::BcsN.is_valid_byte(0x2D)); // '-'
        assert!(Encoding::BcsN.is_valid_byte(0x2E)); // '.'
        assert!(Encoding::BcsN.is_valid_byte(0x2F)); // '/'

        // Invalid BCS-N
        assert!(!Encoding::BcsN.is_valid_byte(0x41)); // 'A'
        assert!(!Encoding::BcsN.is_valid_byte(0x3A)); // ':'
    }

    #[test]
    fn encoding_bcs_ni_validation() {
        // Valid BCS-N integer (JBP §4.6.3.1): digits, plus, minus; and space,
        // as for the other numeric sets
        assert!(Encoding::BcsNI.is_valid_byte(0x30)); // '0'
        assert!(Encoding::BcsNI.is_valid_byte(0x39)); // '9'
        assert!(Encoding::BcsNI.is_valid_byte(0x2B)); // '+'
        assert!(Encoding::BcsNI.is_valid_byte(0x2D)); // '-'
        assert!(Encoding::BcsNI.is_valid_byte(0x20)); // space

        // Invalid BCS-N integer: decimal point, slash, letters
        assert!(!Encoding::BcsNI.is_valid_byte(0x2E)); // '.'
        assert!(!Encoding::BcsNI.is_valid_byte(0x2F)); // '/'
        assert!(!Encoding::BcsNI.is_valid_byte(0x41)); // 'A'
        assert_eq!(Encoding::BcsNI.default_pad(), 0x30);
    }

    #[test]
    fn encoding_bcs_npi_validation() {
        // Valid BCS-NPI: digits 0-9 and space only
        assert!(Encoding::BcsNPI.is_valid_byte(0x30)); // '0'
        assert!(Encoding::BcsNPI.is_valid_byte(0x39)); // '9'
        assert!(Encoding::BcsNPI.is_valid_byte(0x20)); // space

        // Invalid BCS-NPI: plus, minus, decimal point, slash, letters
        assert!(!Encoding::BcsNPI.is_valid_byte(0x2B)); // '+'
        assert!(!Encoding::BcsNPI.is_valid_byte(0x2D)); // '-'
        assert!(!Encoding::BcsNPI.is_valid_byte(0x2E)); // '.'
        assert!(!Encoding::BcsNPI.is_valid_byte(0x2F)); // '/'
        assert!(!Encoding::BcsNPI.is_valid_byte(0x41)); // 'A'
    }

    #[test]
    fn encoding_utf8_validation() {
        // Valid UTF-8: ASCII subset
        assert!(Encoding::Utf8.validate(b"Hello, world!"));
        // Valid UTF-8: multi-byte sequences
        assert!(Encoding::Utf8.validate("Hello 世界!".as_bytes()));
        assert!(Encoding::Utf8.validate("Ünïcödé".as_bytes()));
        assert!(Encoding::Utf8.validate("emoji: 🌍".as_bytes()));
        // Invalid UTF-8: lone continuation byte
        assert!(!Encoding::Utf8.validate(b"\x80"));
        // Invalid UTF-8: truncated sequence
        assert!(!Encoding::Utf8.validate(b"\xC3"));
        // is_valid_byte always true (sequence context required)
        assert!(Encoding::Utf8.is_valid_byte(0x80));
        assert!(Encoding::Utf8.is_valid_byte(0xFF));
    }

    #[test]
    fn encoding_ecs_a_validation() {
        assert!(Encoding::EcsA.is_valid_byte(0x20));
        assert!(Encoding::EcsA.is_valid_byte(0x7E));
        assert!(Encoding::EcsA.is_valid_byte(0xA0));
        assert!(Encoding::EcsA.is_valid_byte(0xB5)); // µ
        assert!(Encoding::EcsA.is_valid_byte(0xFF));
        // LF, CR, DEL and the C1 control range are not ECS-A (JBP §4.6.3.1)
        assert!(!Encoding::EcsA.is_valid_byte(0x0A));
        assert!(!Encoding::EcsA.is_valid_byte(0x0D));
        assert!(!Encoding::EcsA.is_valid_byte(0x7F));
        assert!(!Encoding::EcsA.is_valid_byte(0x80));
        assert!(!Encoding::EcsA.is_valid_byte(0x9F));
    }

    #[test]
    fn decode_text_ecs_a_is_one_character_per_byte() {
        let decoded = decode_text(Some(Encoding::EcsA), b"\xC2\xBF  ").unwrap();
        assert_eq!(decoded, "\u{C2}\u{BF}  "); // "Â¿", not "¿"
        assert_eq!(decoded.chars().count(), 4);
        // A lone high byte, invalid as UTF-8, still decodes
        assert_eq!(decode_text(Some(Encoding::EcsA), b"\xB5m").unwrap(), "µm");
        // ASCII borrows
        assert!(matches!(
            decode_text(Some(Encoding::EcsA), b"plain").unwrap(),
            Cow::Borrowed("plain")
        ));
    }

    #[test]
    fn decode_text_other_encodings_are_utf8() {
        assert_eq!(decode_text(Some(Encoding::Utf8), b"\xC2\xBF").unwrap(), "¿");
        assert_eq!(decode_text(None, b"\xC2\xBF").unwrap(), "¿");
        assert!(decode_text(Some(Encoding::BcsA), b"\xB5").is_err());
        assert!(decode_text(Some(Encoding::Utf8), b"\xB5").is_err());
    }

    #[test]
    fn encode_text_ecs_a_is_one_byte_per_character() {
        assert_eq!(
            encode_text(Some(Encoding::EcsA), "\u{C2}\u{BF}")
                .unwrap()
                .as_ref(),
            b"\xC2\xBF"
        );
        assert_eq!(
            encode_text(Some(Encoding::EcsA), "µm").unwrap().as_ref(),
            b"\xB5m"
        );
        assert_eq!(encode_text(Some(Encoding::EcsA), "a€b"), Err('€'));
        // Other encodings keep UTF-8
        assert_eq!(
            encode_text(Some(Encoding::Utf8), "¿").unwrap().as_ref(),
            b"\xC2\xBF"
        );
        assert_eq!(encode_text(None, "¿").unwrap().as_ref(), b"\xC2\xBF");
    }

    #[test]
    fn ecs_a_text_round_trips_every_byte() {
        let bytes: Vec<u8> = (0x20..=0x7E).chain(0xA0..=0xFF).collect();
        let decoded = decode_text(Some(Encoding::EcsA), &bytes).unwrap();
        assert_eq!(decoded.chars().count(), bytes.len());
        assert_eq!(
            encode_text(Some(Encoding::EcsA), &decoded)
                .unwrap()
                .as_ref(),
            &bytes[..]
        );
    }

    #[test]
    fn encoding_validate_slice() {
        assert!(Encoding::BcsA.validate(b"Hello World"));
        assert!(!Encoding::BcsA.validate(b"Hello\x00World"));

        assert!(Encoding::BcsN.validate(b"12345"));
        assert!(Encoding::BcsN.validate(b"  123"));
        assert!(Encoding::BcsN.validate(b"+12.34"));
        assert!(Encoding::BcsN.validate(b"-99.99"));
        assert!(!Encoding::BcsN.validate(b"12A45"));

        assert!(Encoding::BcsNPI.validate(b"12345"));
        assert!(Encoding::BcsNPI.validate(b"  123"));
        assert!(!Encoding::BcsNPI.validate(b"+1234"));
        assert!(!Encoding::BcsNPI.validate(b"12.34"));
    }

    #[test]
    fn endian_default() {
        assert_eq!(Endian::default(), Endian::Big);
    }

    #[test]
    fn size_spec_fixed() {
        let size = SizeSpec::fixed(100);
        assert_eq!(size.as_fixed(), Some(100));
    }

    #[test]
    fn repeat_spec_constructors() {
        let count = RepeatSpec::count(5);
        assert!(matches!(count, RepeatSpec::Count(5)));

        let eos = RepeatSpec::eos();
        assert!(matches!(eos, RepeatSpec::Eos));
    }

    #[test]
    fn enum_definition_builder() {
        let enum_def = EnumDefinition::new()
            .with_value(0, "NONE")
            .with_value(1, "FIRST")
            .with_value(2, "SECOND");

        assert_eq!(enum_def.get_name(0), Some("NONE"));
        assert_eq!(enum_def.get_name(1), Some("FIRST"));
        assert_eq!(enum_def.get_name(2), Some("SECOND"));
        assert_eq!(enum_def.get_name(3), None);

        assert_eq!(enum_def.get_value("NONE"), Some(0));
        assert_eq!(enum_def.get_value("FIRST"), Some(1));
        assert_eq!(enum_def.get_value("UNKNOWN"), None);
    }
}
