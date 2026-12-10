//! Python exceptions for the public [`Error`].
//!
//! Built only from the public surface — [`Error::kind`], the message, and the
//! `#[doc(hidden)]` [`Error::detail`] — so the mapping does not depend on the
//! core's private error representation. Exception classes and messages are
//! the ones the bindings raised before the public `Error` existed:
//!
//! | Kind | Detail | Exception |
//! |---|---|---|
//! | any | `Callback` | `RuntimeError` |
//! | `NotFound` | `Key(k)` | `KeyError(k)` |
//! | `InvalidInput` | `Key(k)` (duplicate key) | `ValueError("Duplicate key: k")` |
//! | `InvalidInput` | — | `ValueError` |
//! | `OutOfRange` | `Block` | `IndexError` |
//! | `OutOfRange` | — (resolution level) | `ValueError` |
//! | `InvalidData` | `CallerData` (parse, mask table) | `ValueError` |
//! | anything else | | `IOError` |

use pyo3::exceptions::{PyIOError, PyIndexError, PyKeyError, PyRuntimeError, PyValueError};
use pyo3::PyErr;

use crate::error::CodecError;
use crate::{Error, ErrorDetail, ErrorKind};

/// The Python exception for `err`.
pub(crate) fn to_pyerr(err: &Error) -> PyErr {
    let msg = || err.to_string();
    match (err.kind(), err.detail()) {
        (_, ErrorDetail::Callback) => PyRuntimeError::new_err(msg()),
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
        (ErrorKind::OutOfRange, ErrorDetail::Block { .. }) => PyIndexError::new_err(msg()),
        (ErrorKind::OutOfRange | ErrorKind::InvalidInput, _)
        | (ErrorKind::InvalidData, ErrorDetail::CallerData) => PyValueError::new_err(msg()),
        _ => PyIOError::new_err(msg()),
    }
}

impl From<Error> for PyErr {
    fn from(err: Error) -> PyErr {
        to_pyerr(&err)
    }
}

impl From<CodecError> for PyErr {
    fn from(err: CodecError) -> PyErr {
        to_pyerr(&err.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::exceptions::PyException;
    use pyo3::prelude::*;
    use pyo3::types::PyType;

    /// Every `CodecError` variant keeps the exception class and message it had
    /// before the mapping moved onto `kind()` + `detail()`.
    #[test]
    fn exception_classes_and_messages_are_unchanged() {
        let s = || "x".to_string();
        let cases: Vec<(CodecError, &str, String)> = vec![
            (
                CodecError::Io(std::io::Error::other("io")),
                "OSError",
                "IO error: io".into(),
            ),
            (CodecError::InvalidFormat(s()), "OSError", "Invalid format: x".into()),
            (CodecError::Unsupported(s()), "OSError", "Unsupported feature: x".into()),
            (CodecError::Decode(s()), "OSError", "Decode error: x".into()),
            (CodecError::Encode(s()), "OSError", "Encode error: x".into()),
            (CodecError::AssetNotFound("k".into()), "KeyError", "'k'".into()),
            (
                CodecError::InvalidBlockCoordinates(1, 2, 3),
                "IndexError",
                "Invalid block: row=1, col=2, level=3".into(),
            ),
            (
                CodecError::InvalidResolutionLevel(4),
                "ValueError",
                "Invalid resolution level: 4".into(),
            ),
            (CodecError::Parse(s()), "ValueError", "Parse error: x".into()),
            (
                CodecError::DuplicateKey("k".into()),
                "ValueError",
                "Duplicate key: k".into(),
            ),
            (CodecError::InvalidInput(s()), "ValueError", "Invalid input: x".into()),
            (
                CodecError::InvalidResolutionLevelRange {
                    requested: 7,
                    available: 6,
                    max_valid: 5,
                },
                "ValueError",
                "Invalid resolution level: requested level 7, but only 6 levels available (0-5)"
                    .into(),
            ),
            (
                CodecError::J2KDecode {
                    message: s(),
                    byte_offset: 9,
                },
                "OSError",
                "J2K decode error at byte offset 9: x".into(),
            ),
            (
                CodecError::J2KEncode {
                    reason: s(),
                    width: 1,
                    height: 2,
                    num_components: 3,
                    bits_per_component: 8,
                    lossless: true,
                },
                "OSError",
                "J2K encode error: x (params: 1x2, 3 bands, 8 bpp, lossless=true)".into(),
            ),
            (
                CodecError::BlockNotFound { row: 1, col: 2 },
                "IndexError",
                "Block not found: row=1, col=2".into(),
            ),
            (
                CodecError::MissingBlocks {
                    expected: 4,
                    provided: 1,
                    ic: "NC".into(),
                },
                "ValueError",
                "Missing blocks for non-masked IC 'NC': expected 4 blocks, but only 1 were provided"
                    .into(),
            ),
            (
                CodecError::InvalidMaskTable { reason: s() },
                "ValueError",
                "Invalid mask table: x".into(),
            ),
            (CodecError::Python(s()), "RuntimeError", "Python error: x".into()),
            (
                CodecError::Transport("t".into()),
                "OSError",
                "Transport error: t".into(),
            ),
        ];
        Python::attach(|py| {
            for (err, class, message) in cases {
                let label = format!("{err:?}");
                let py_err: PyErr = err.into();
                let ty = py_err.get_type(py);
                assert_eq!(ty.name().unwrap().to_string(), class, "{label}");
                assert!(ty.is_subclass(&PyType::new::<PyException>(py)).unwrap());
                assert_eq!(
                    py_err.value(py).str().unwrap().to_string(),
                    message,
                    "{label}"
                );
            }
        });
    }
}
