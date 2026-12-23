//! Data-driven binary structure parsing and encoding.
//!
//! This module provides classes for reading and writing binary data according
//! to declarative YAML-based structure definitions (``.ksy`` files). Use
//! :class:`StructureRegistry` to load definitions and
//! :class:`StructureDefinition` to ``decode`` binary data into field values or
//! ``encode`` field values into bytes.

use std::collections::HashMap;
use std::sync::Arc;

use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple};

use crate::metadata::json_value_to_py;
use osml_imagery_io::structures::{
    FieldDescription, StructureDefinition, StructureRegistry, WriteError,
};

// ==================== Environment ====================

/// Environment variable listing extra structure search paths, separated like
/// `PATH` (`:`; `;` on Windows). Read here, in the bindings, because the core
/// crate reads no environment variables.
const STRUCTURE_PATH_ENV: &str = "OSML_IO_STRUCTURE_PATH";

/// A registry with the built-in definitions plus each existing directory in
/// `OSML_IO_STRUCTURE_PATH`, in order (later paths take priority).
pub(crate) fn env_structure_registry() -> StructureRegistry {
    let mut registry = StructureRegistry::new();
    if let Some(paths) = std::env::var_os(STRUCTURE_PATH_ENV) {
        for path in std::env::split_paths(&paths) {
            if path.exists() {
                registry.add_search_path(path);
            }
        }
    }
    registry
}

// ==================== Error Conversion ====================

/// The Python exception for a failed `StructureDefinition.encode`.
fn write_error(err: WriteError) -> PyErr {
    match &err {
        WriteError::MissingRequired { path } => {
            PyValueError::new_err(format!("Missing required field: {}", path))
        }
        WriteError::ValueTooLarge {
            path,
            max_size,
            actual_size,
        } => PyValueError::new_err(format!(
            "Value too large for '{}': max {} bytes, got {}",
            path, max_size, actual_size
        )),
        WriteError::OutOfOrder {
            path,
            expected_after,
        } => PyValueError::new_err(format!(
            "Field '{}' written out of order (expected after '{}')",
            path, expected_after
        )),
        _ => PyRuntimeError::new_err(err.to_string()),
    }
}

// ==================== PyStructureRegistry ====================

/// Manages loading, caching, and lookup of structure definitions.
///
/// The registry discovers ``.ksy`` structure definition files from one or more
/// search paths and makes them available by name. Built-in definitions for NITF
/// headers, image subheaders, and common TREs are loaded automatically. You can
/// extend the registry by adding custom search paths or registering definitions
/// at runtime. Use :meth:`get` to obtain a :class:`StructureDefinition` for use
/// with :class:`StructureAccessor` or :class:`StructureWriter`.
///
/// Example:
///
/// ```python
/// from aws.osml.io import StructureRegistry
///
/// registry = StructureRegistry()
/// registry.add_search_path("/path/to/my/structures")
/// definition = registry.get("TRE_GEOLOB")
/// for name in registry.list():
///     print(name)
/// ```
#[pyclass(name = "StructureRegistry")]
pub struct PyStructureRegistry {
    inner: StructureRegistry,
}

#[pymethods]
impl PyStructureRegistry {
    /// Create a new registry with the built-in definitions.
    ///
    /// Its search paths are the existing directories listed in the
    /// ``OSML_IO_STRUCTURE_PATH`` environment variable (separated by ``:``,
    /// or ``;`` on Windows), read when the registry is created.
    #[new]
    fn new() -> Self {
        Self {
            inner: env_structure_registry(),
        }
    }

    /// Add a search path with higher priority than existing paths.
    ///
    /// :param path: Directory path to add to the search paths.
    /// :type path: str
    fn add_search_path(&mut self, path: &str) {
        self.inner.add_search_path(path);
    }

    /// Retrieve a structure definition by name.
    ///
    /// :param name: The structure name (e.g., ``"NITF_02.10_FileHeader"``,
    ///     ``"TRE_GEOLOB"``).
    /// :type name: str
    /// :returns: The :class:`StructureDefinition`, or ``None`` if not found.
    /// :rtype: StructureDefinition or None
    fn get(&mut self, name: &str) -> Option<PyStructureDefinition> {
        self.inner.get_mut(name).map(PyStructureDefinition::new)
    }

    /// List all available structure definition names.
    ///
    /// :returns: Names that can be passed to :meth:`get`.
    /// :rtype: list[str]
    fn list(&self) -> Vec<String> {
        self.inner.list()
    }

    /// Reload all definitions from disk.
    ///
    /// Clears the file cache and re-scans search paths. Definitions
    /// registered at runtime via :meth:`register` are preserved.
    ///
    /// :raises RuntimeError: If a search path cannot be read.
    fn reload(&mut self) -> PyResult<()> {
        self.inner
            .reload()
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    /// Register a definition at runtime with highest priority.
    ///
    /// Runtime-registered definitions take priority over file-based
    /// definitions with the same name.
    ///
    /// :param name: The name to register the definition under.
    /// :type name: str
    /// :param definition: The :class:`StructureDefinition` to register.
    /// :type definition: StructureDefinition
    fn register(&mut self, name: &str, definition: &PyStructureDefinition) {
        // Clone the definition from the Arc
        let def = (*definition.inner).clone();
        self.inner.register(name, def);
    }

    /// Return the current search paths.
    ///
    /// :returns: Directory paths being searched for ``.ksy`` files.
    /// :rtype: list[str]
    fn search_paths(&self) -> Vec<String> {
        self.inner
            .search_paths()
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "StructureRegistry(paths={}, definitions={})",
            self.inner.search_paths().len(),
            self.inner.list().len()
        )
    }
}

// ==================== PyStructureDefinition ====================

/// A read-only structure definition parsed from a ``.ksy`` file.
///
/// Contains field names and layout information used by
/// :class:`StructureAccessor` and :class:`StructureWriter` to read and write
/// binary data. Obtain instances from :class:`StructureRegistry` via
/// :meth:`StructureRegistry.get`.
///
/// Example:
///
/// ```python
/// definition = registry.get("TRE_GEOLOB")
/// print(definition.id, definition.field_names)
/// ```
#[pyclass(name = "StructureDefinition")]
pub struct PyStructureDefinition {
    inner: Arc<StructureDefinition>,
}

impl PyStructureDefinition {
    pub fn new(inner: Arc<StructureDefinition>) -> Self {
        Self { inner }
    }
}

#[pymethods]
impl PyStructureDefinition {
    /// The unique identifier for this structure (e.g., ``"TRE_GEOLOB"``).
    #[getter]
    fn id(&self) -> &str {
        self.inner.id()
    }

    /// Human-readable title from the definition, or ``None`` if not set.
    #[getter]
    fn title(&self) -> Option<&str> {
        self.inner.title()
    }

    /// Ordered list of field names defined in this structure.
    #[getter]
    fn field_names(&self) -> Vec<String> {
        self.inner.field_names()
    }

    /// Number of fields in this structure.
    fn __len__(&self) -> usize {
        self.inner.field_count()
    }

    /// Describe this structure's fields as the parser actually loaded them.
    ///
    /// Returns a dict with two keys:
    ///
    /// - ``"fields"``: a list of per-field dicts for the top-level sequence, in
    ///   definition order.
    /// - ``"types"``: a dict mapping each nested type name to its list of
    ///   per-field dicts.
    ///
    /// Each per-field dict carries the parser's authoritative classification —
    /// not a re-parse of the source YAML — so callers (e.g. the property-test
    /// generator) can decide how to treat a field without maintaining their own
    /// copy of the type table, which is prone to drifting out of sync with the
    /// parser. Keys:
    ///
    /// - ``"id"`` (str): field identifier.
    /// - ``"kind"`` (str): one of ``"string"``, ``"bytes"``, ``"uint"``,
    ///   ``"sint"``, ``"float"``, ``"typeref"``.
    /// - ``"width"`` (int or None): byte width for ``uint``/``sint``/``float``.
    /// - ``"type_name"`` (str or None): referenced type name for ``typeref``.
    /// - ``"type_resolved"`` (bool or None): for ``typeref``, whether the name
    ///   resolves to a definition in this structure's local ``types`` map.
    /// - ``"conditional"`` (bool): whether the field has an ``if:`` condition.
    /// - ``"repeated"`` (bool): whether the field repeats.
    ///
    /// :returns: A description of the loaded structure.
    /// :rtype: dict
    fn describe<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let result = PyDict::new(py);

        let fields = PyList::empty(py);
        for field in self.inner.describe_fields() {
            fields.append(field_descriptor(py, &field)?)?;
        }
        result.set_item("fields", fields)?;

        let types = PyDict::new(py);
        for (name, nested) in self.inner.describe_types() {
            let nested_fields = PyList::empty(py);
            for field in &nested {
                nested_fields.append(field_descriptor(py, field)?)?;
            }
            types.set_item(name, nested_fields)?;
        }
        result.set_item("types", types)?;

        Ok(result)
    }

    /// Serialize a nested dict of field values to bytes.
    ///
    /// Walks the definition's fields in order, drawing matching values from
    /// ``values`` (matched case-insensitively). Scalars become field values,
    /// ``list`` values become repeated fields, and ``dict`` values become single
    /// nested (TypeRef) fields. Fields absent from ``values`` and not required are
    /// skipped; conditional fields are governed by the values present, exactly as
    /// in the NITF metadata write path. ``bytes``-typed fields accept a lowercase
    /// hex string (the same representation :meth:`decode` produces).
    ///
    /// :param values: Mapping of field name to value
    ///     (``str``/``int``/``float``/``list``/``dict``).
    /// :type values: Mapping
    /// :param strict: When ``True``, numeric encodings are validated exactly; when
    ///     ``False`` (default), numeric fields are relaxed to BCS-A — matching the
    ///     metadata write default.
    /// :type strict: bool
    /// :returns: The encoded bytes.
    /// :rtype: bytes
    /// :raises ValueError: On a missing required field, an over-large value, or an
    ///     out-of-spec value under ``strict``.
    ///
    /// Example:
    ///
    /// ```python
    /// raw = definition.encode({"ARV": "000360000", "BRV": "000360000"})
    /// ```
    #[pyo3(signature = (values, strict=None))]
    fn encode<'py>(
        &self,
        py: Python<'py>,
        values: &Bound<'_, PyDict>,
        strict: Option<bool>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let fields = python_dict_to_json(values)?;
        let bytes = self
            .inner
            .encode(&fields, strict.unwrap_or(false))
            .map_err(write_error)?;
        Ok(PyBytes::new(py, &bytes))
    }

    /// Parse bytes into a nested dict.
    ///
    /// Repeated fields are returned as lists and nested types as dicts, using the
    /// same recursion as the NITF metadata read path. ``bytes``-typed fields are
    /// returned as a lowercase hex string (which :meth:`encode` accepts back).
    ///
    /// :param data: The binary data to parse. Accepts ``bytes``, ``bytearray``,
    ///     ``memoryview``, or any object supporting the buffer protocol.
    /// :type data: bytes-like
    /// :returns: A dict of field names to parsed values.
    /// :rtype: dict
    ///
    /// Example:
    ///
    /// ```python
    /// fields = definition.decode(raw)
    /// ```
    fn decode<'py>(
        &self,
        py: Python<'py>,
        data: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let bytes = extract_bytes(data)?;
        let fields = self.inner.decode(&bytes);
        let dict = PyDict::new(py);
        for (key, value) in &fields {
            dict.set_item(key, json_value_to_py(py, value)?)?;
        }
        Ok(dict)
    }

    fn __repr__(&self) -> String {
        format!(
            "StructureDefinition(id='{}', fields={})",
            self.inner.id(),
            self.inner.field_count()
        )
    }
}

/// Extract raw bytes from a Python buffer-like object.
///
/// Accepts ``bytes``, ``bytearray``, ``memoryview``, or any object supporting
/// the buffer protocol (including ``mmap``).
fn extract_bytes(data: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(bytes) = data.extract::<Vec<u8>>() {
        Ok(bytes)
    } else if let Ok(bytes_obj) = data.cast::<PyBytes>() {
        Ok(bytes_obj.as_bytes().to_vec())
    } else if data.hasattr("tobytes")? {
        let buffer = data.call_method0("tobytes")?;
        buffer.extract::<Vec<u8>>()
    } else {
        let py = data.py();
        let slice = pyo3::types::PySlice::full(py);
        let sliced = data.get_item(&slice)?;
        sliced.extract::<Vec<u8>>()
    }
}

/// The Python dict for one field description (see
/// :meth:`StructureDefinition.describe`).
fn field_descriptor<'py>(
    py: Python<'py>,
    field: &FieldDescription,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("id", &field.id)?;
    d.set_item("kind", field.kind.name())?;
    d.set_item("width", field.width)?;
    d.set_item("type_name", &field.type_name)?;
    d.set_item("type_resolved", field.type_resolved)?;
    d.set_item("conditional", field.conditional)?;
    d.set_item("repeated", field.repeated)?;
    Ok(d)
}

/// Convert a Python mapping to a `serde_json::Value` map for `encode_fields`.
///
/// Keys are stringified; values are converted recursively via
/// [`python_value_to_json`]. This is the input adapter for
/// :meth:`StructureDefinition.encode`, mirroring `python_to_write_value` but
/// producing the `serde_json::Value` interchange type the codec layer consumes.
fn python_dict_to_json(values: &Bound<'_, PyDict>) -> PyResult<HashMap<String, serde_json::Value>> {
    let mut map = HashMap::with_capacity(values.len());
    for (key, value) in values.iter() {
        let key: String = key.str()?.extract()?;
        map.insert(key, python_value_to_json(&value)?);
    }
    Ok(map)
}

/// Convert a single Python value to a `serde_json::Value`.
///
/// Handles ``None``, ``bool``, ``int``, ``float``, ``str``, ``list``/``tuple``,
/// and ``dict``. Floats preserve fractional representation via
/// `Number::from_f64`; NaN and infinities become ``"NaN"``/``"Infinity"``/
/// ``"-Infinity"``. ``bytes``-typed fields are passed as hex strings (see
/// :meth:`StructureDefinition.encode`), so raw ``bytes`` objects are not a
/// supported input type here.
fn python_value_to_json(value: &Bound<'_, PyAny>) -> PyResult<serde_json::Value> {
    use pyo3::types::{PyBool, PyFloat, PyInt, PyString};

    if value.is_none() {
        Ok(serde_json::Value::Null)
    } else if let Ok(b) = value.cast::<PyBool>() {
        Ok(serde_json::Value::Bool(b.is_true()))
    } else if let Ok(i) = value.cast::<PyInt>() {
        let n: i64 = i.extract()?;
        Ok(serde_json::json!(n))
    } else if let Ok(f) = value.cast::<PyFloat>() {
        let n: f64 = f.extract()?;
        // JSON has no NaN/infinity; use the strings `decode` returns for them,
        // which `encode` parses back for an IEEE 754 field.
        Ok(match serde_json::Number::from_f64(n) {
            Some(num) => serde_json::Value::Number(num),
            None if n.is_nan() => serde_json::Value::String("NaN".to_string()),
            None if n > 0.0 => serde_json::Value::String("Infinity".to_string()),
            None => serde_json::Value::String("-Infinity".to_string()),
        })
    } else if let Ok(s) = value.cast::<PyString>() {
        Ok(serde_json::Value::String(s.extract()?))
    } else if let Ok(list) = value.cast::<PyList>() {
        let mut arr = Vec::with_capacity(list.len());
        for item in list.iter() {
            arr.push(python_value_to_json(&item)?);
        }
        Ok(serde_json::Value::Array(arr))
    } else if let Ok(tup) = value.cast::<PyTuple>() {
        let mut arr = Vec::with_capacity(tup.len());
        for item in tup.iter() {
            arr.push(python_value_to_json(&item)?);
        }
        Ok(serde_json::Value::Array(arr))
    } else if let Ok(dict) = value.cast::<PyDict>() {
        let mut map = serde_json::Map::new();
        for (k, v) in dict.iter() {
            let key: String = k.str()?.extract()?;
            map.insert(key, python_value_to_json(&v)?);
        }
        Ok(serde_json::Value::Object(map))
    } else {
        Err(PyTypeError::new_err(format!(
            "Cannot convert {} to an encodable value",
            value.get_type().name()?
        )))
    }
}
