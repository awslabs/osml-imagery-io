//! Python exceptions for the public [`Error`].
//!
//! Built only from the public surface — [`Error::kind`], the message, and the
//! `#[doc(hidden)]` [`Error::detail`] — so the mapping does not depend on the
//! core's private error representation. Exception classes and messages are
//! the ones the bindings raised before the public `Error` existed:
//!
//! | Kind | Detail | Exception |
//! |---|---|---|
//! | `Transport` | source is a [`CallbackError`] | `RuntimeError` |
//! | `NotFound` | `Key(k)` | `KeyError(k)` |
//! | `InvalidInput` | `Key(k)` (duplicate key) | `ValueError("Duplicate key: k")` |
//! | `InvalidInput` | — | `ValueError` |
//! | `OutOfRange` | `Block` | `IndexError` |
//! | `OutOfRange` | — (resolution level) | `ValueError` |
//! | `InvalidData` | `CallerData` (parse, mask table) | `ValueError` |
//! | anything else | | `IOError` |
//!
//! The orphan rule forbids `impl From<Error> for PyErr` here, so binding code
//! converts explicitly with `.map_err(to_py_err)`.

use std::fmt;

use osml_imagery_io::{Error, ErrorDetail, ErrorKind};
use pyo3::exceptions::{PyIOError, PyIndexError, PyKeyError, PyRuntimeError, PyValueError};
use pyo3::PyErr;

/// A Python exception raised inside a duck-typed provider callback.
///
/// Core has no notion of Python: the adapter returns it through
/// [`Error::transport`], and [`to_py_err`] recognizes it as the error's
/// source and raises `RuntimeError` with this message.
#[derive(Debug)]
pub(crate) struct CallbackError(pub(crate) String);

impl fmt::Display for CallbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Python error: {}", self.0)
    }
}

impl std::error::Error for CallbackError {}

/// The core error for a failed Python callback.
pub(crate) fn callback_error(message: impl Into<String>) -> Error {
    Error::transport(CallbackError(message.into()))
}

/// The Python exception for `err`.
pub(crate) fn to_py_err(err: Error) -> PyErr {
    if let Some(cb) =
        std::error::Error::source(&err).and_then(|s| s.downcast_ref::<CallbackError>())
    {
        return PyRuntimeError::new_err(cb.to_string());
    }
    exception(err.kind(), err.detail(), err.to_string())
}

/// The exception class and message for an error's kind, detail, and message.
fn exception(kind: ErrorKind, detail: ErrorDetail<'_>, msg: String) -> PyErr {
    match (kind, detail) {
        (ErrorKind::NotFound, ErrorDetail::Key(key)) => PyKeyError::new_err(key.to_string()),
        (ErrorKind::InvalidInput, ErrorDetail::Key(key)) => {
            PyValueError::new_err(format!("Duplicate key: {key}"))
        }
        (
            ErrorKind::OutOfRange,
            ErrorDetail::Block {
                row,
                col,
                level: Some(level),
            },
        ) => PyIndexError::new_err(format!(
            "Invalid block: row={row}, col={col}, level={level}"
        )),
        (ErrorKind::OutOfRange, ErrorDetail::Block { .. }) => PyIndexError::new_err(msg),
        (ErrorKind::OutOfRange | ErrorKind::InvalidInput, _)
        | (ErrorKind::InvalidData, ErrorDetail::CallerData) => PyValueError::new_err(msg),
        _ => PyIOError::new_err(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::exceptions::PyException;
    use pyo3::prelude::*;
    use pyo3::types::PyType;

    fn assert_raises(py: Python<'_>, err: PyErr, class: &str, message: &str) {
        let ty = err.get_type(py);
        assert_eq!(ty.name().unwrap().to_string(), class, "{message}");
        assert!(ty.is_subclass(&PyType::new::<PyException>(py)).unwrap());
        assert_eq!(err.value(py).str().unwrap().to_string(), message);
    }

    /// Every (kind, detail, message) core produces — pinned per variant by
    /// core's `every_variant_kind_detail_and_message` — keeps the exception
    /// class and message it had before the mapping moved onto the public
    /// surface.
    #[test]
    fn exception_classes_and_messages_are_unchanged() {
        use ErrorKind::*;
        let other = ErrorDetail::Other;
        let block = |row, col, level| ErrorDetail::Block { row, col, level };
        let cases: Vec<(ErrorKind, ErrorDetail<'static>, &str, &str, &str)> = vec![
            (Io, other, "IO error: io", "OSError", "IO error: io"),
            (
                InvalidData,
                other,
                "Invalid format: x",
                "OSError",
                "Invalid format: x",
            ),
            (
                Unsupported,
                other,
                "Unsupported feature: x",
                "OSError",
                "Unsupported feature: x",
            ),
            (
                InvalidData,
                other,
                "Decode error: x",
                "OSError",
                "Decode error: x",
            ),
            (
                Encode,
                other,
                "Encode error: x",
                "OSError",
                "Encode error: x",
            ),
            (
                NotFound,
                ErrorDetail::Key("k"),
                "Asset not found: k",
                "KeyError",
                "'k'",
            ),
            (
                OutOfRange,
                block(1, 2, Some(3)),
                "Invalid block coordinates: row=1, col=2, level=3",
                "IndexError",
                "Invalid block: row=1, col=2, level=3",
            ),
            (
                OutOfRange,
                other,
                "Invalid resolution level: 4",
                "ValueError",
                "Invalid resolution level: 4",
            ),
            (
                InvalidData,
                ErrorDetail::CallerData,
                "Parse error: x",
                "ValueError",
                "Parse error: x",
            ),
            (
                InvalidInput,
                ErrorDetail::Key("k"),
                "Duplicate asset key: k",
                "ValueError",
                "Duplicate key: k",
            ),
            (
                InvalidInput,
                other,
                "Invalid input: x",
                "ValueError",
                "Invalid input: x",
            ),
            (
                InvalidData,
                other,
                "J2K decode error at byte offset 9: x",
                "OSError",
                "J2K decode error at byte offset 9: x",
            ),
            (
                OutOfRange,
                block(1, 2, None),
                "Block not found: row=1, col=2",
                "IndexError",
                "Block not found: row=1, col=2",
            ),
            (
                InvalidData,
                ErrorDetail::CallerData,
                "Invalid mask table: x",
                "ValueError",
                "Invalid mask table: x",
            ),
            (
                Transport,
                other,
                "Transport error: t",
                "OSError",
                "Transport error: t",
            ),
        ];
        Python::attach(|py| {
            for (kind, detail, msg, class, message) in cases {
                assert_raises(py, exception(kind, detail, msg.into()), class, message);
            }
        });
    }

    #[test]
    fn callback_errors_raise_runtime_error() {
        Python::attach(|py| {
            let err = to_py_err(callback_error("boom"));
            assert_raises(py, err, "RuntimeError", "Python error: boom");
        });
    }

    #[test]
    fn transport_errors_raise_io_error() {
        Python::attach(|py| {
            let err = to_py_err(Error::transport("reset"));
            assert_raises(py, err, "OSError", "Transport error: reset");
        });
    }
}
