//! Data-driven binary parser infrastructure.
//!
//! This module provides a declarative approach to parsing and writing binary data
//! using YAML-based structure definitions (Kaitai Struct-compatible subset).
//! The parser is optimized for NITF's ASCII-centric design where most fields are
//! fixed-width character strings (BCS-A, BCS-N, ECS-A).
//!
//! # Key Components
//!
//! - [`StructureDefinition`] - Parsed structure definition from KSY files
//! - [`StructureAccessor`] - Lazy map-like interface for reading parsed values
//! - [`StructureWriter`] - Interface for encoding values into binary format
//! - [`StructureRegistry`] - Manages loading and caching of structure definitions
//! - [`ExpressionEvaluator`] - Evaluates expressions for computed values and conditions

mod accessor;
mod builtins;
pub mod codec;
mod definition;
mod error;
mod expression;
mod registry;
mod types;
mod value;
pub mod writer;

pub use accessor::StructureAccessor;
pub use error::{AccessError, WriteError};
pub use registry::StructureRegistry;
pub(crate) use types::{encode_text, Encoding};
pub use types::{FieldDefinition, FieldType, StructureDefinition};
pub use value::Value;
pub use writer::StructureWriter;

// Parser vocabulary that only the unit tests of other modules name.
#[cfg(test)]
pub(crate) use expression::{Expression, ExpressionEvaluator, Literal};
#[cfg(test)]
pub(crate) use types::{RepeatSpec, SizeSpec};
