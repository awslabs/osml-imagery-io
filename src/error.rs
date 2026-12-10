//! Error types for the osml-imagery-io crate.

use std::fmt;

/// Errors that can occur during image codec operations.
#[derive(thiserror::Error, Debug)]
pub enum CodecError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Invalid format: {0}")]
    InvalidFormat(String),

    #[error("Unsupported feature: {0}")]
    Unsupported(String),

    #[error("Decode error: {0}")]
    Decode(String),

    #[error("Encode error: {0}")]
    Encode(String),

    #[error("Asset not found: {0}")]
    AssetNotFound(String),

    #[error("Invalid block coordinates: row={0}, col={1}, level={2}")]
    InvalidBlockCoordinates(u32, u32, u32),

    #[error("Invalid resolution level: {0}")]
    InvalidResolutionLevel(u32),

    #[error("Parse error: {0}")]
    Parse(String),

    #[error("Duplicate asset key: {0}")]
    DuplicateKey(String),

    /// Caller misuse of an API: a tensor whose shape, dtype, device, or flags do not
    /// fit the call. Maps to a Python `ValueError`.
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    // =========================================================================
    // J2K-specific error variants (Requirements 16.1, 16.2, 16.5)
    // =========================================================================
    /// Invalid resolution level with context about available levels.
    ///
    /// This error provides more context than `InvalidResolutionLevel` by
    /// including the number of available resolution levels.
    ///
    /// # Requirements
    /// - 16.5: Error SHALL include requested level and available levels
    #[error(
        "Invalid resolution level: requested level {requested}, but only {available} levels available (0-{max_valid})"
    )]
    InvalidResolutionLevelRange {
        /// The resolution level that was requested
        requested: u32,
        /// The number of available resolution levels
        available: u32,
        /// The maximum valid resolution level (available - 1)
        max_valid: u32,
    },

    /// JPEG 2000 decode error with byte offset context.
    ///
    /// This error provides detailed context for J2K decoding failures,
    /// including the codec error message and the byte offset where the
    /// error occurred (if known).
    ///
    /// # Requirements
    /// - 16.1: Error SHALL include codec error message and byte offset
    #[error("J2K decode error at byte offset {byte_offset}: {message}")]
    J2KDecode {
        /// The error message from the codec
        message: String,
        /// The byte offset in the codestream where the error occurred
        byte_offset: usize,
    },

    /// JPEG 2000 encode error with encoding parameters context.
    ///
    /// This error provides detailed context for J2K encoding failures,
    /// including the encoding parameters that were used and the reason
    /// for the failure.
    ///
    /// # Requirements
    /// - 16.2: Error SHALL include encoding parameters and failure reason
    #[error("J2K encode error: {reason} (params: {width}x{height}, {num_components} bands, {bits_per_component} bpp, lossless={lossless})")]
    J2KEncode {
        /// The reason for the encoding failure
        reason: String,
        /// Image width in pixels
        width: u32,
        /// Image height in pixels
        height: u32,
        /// Number of components (bands)
        num_components: u32,
        /// Bits per component
        bits_per_component: u8,
        /// Whether lossless encoding was requested
        lossless: bool,
    },

    // =========================================================================
    // Image masking error variants
    // =========================================================================
    /// Block not found error for out-of-grid coordinates.
    ///
    /// This error is returned when attempting to access a block outside the valid
    /// block grid (row >= grid_rows or col >= grid_cols). Masked (absent) blocks
    /// within the grid are NOT errors — get_block() returns pad-pixel-filled data
    /// for those coordinates.
    ///
    /// # Requirements
    /// - 2.3: get_block() on out-of-grid coordinates SHALL raise BlockNotFound
    #[error("Block not found: row={row}, col={col}")]
    BlockNotFound {
        /// Block row index
        row: u32,
        /// Block column index
        col: u32,
    },

    /// Missing blocks error when non-masked IC is used with sparse data.
    ///
    /// This error is returned when attempting to write an image with a non-masked
    /// IC value (NC, C8, CD, etc.) but not all blocks have been provided.
    ///
    /// # Requirements
    /// - 7.2: Non-masked IC requires all blocks to be provided
    /// - 7.3: Raise MissingBlocks error with expected/provided counts
    #[error("Missing blocks for non-masked IC '{ic}': expected {expected} blocks, but only {provided} were provided")]
    MissingBlocks {
        /// Total number of blocks expected
        expected: u32,
        /// Number of blocks actually provided
        provided: u32,
        /// The IC value that was set
        ic: String,
    },

    /// Invalid mask table format error.
    ///
    /// This error is returned when parsing an Image Data Mask table that has
    /// an invalid or corrupt format.
    ///
    /// # Requirements
    /// - 1.1: Parse Image Data Mask table from masked image segments
    #[error("Invalid mask table: {reason}")]
    InvalidMaskTable {
        /// Description of why the mask table is invalid
        reason: String,
    },

    /// Python exception propagated through the callback adapter.
    ///
    /// This error is returned when a Python method called by
    /// `PyCallbackImageAssetProvider` raises an exception.
    ///
    /// # Requirements
    /// - 5.1: CodecError SHALL include a Python variant carrying the exception message
    #[error("Python error: {0}")]
    Python(String),

    /// A caller-supplied transport (`RangeReader` / `StreamWriter`) failed, or
    /// a remote fetch through one could not be satisfied.
    ///
    /// Carries the transport's own error unchanged so a consumer can recover it
    /// through [`std::error::Error::source`] and downcast. Constructed by
    /// [`Error::transport`]; maps to a Python `IOError`.
    #[error("Transport error: {0}")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

// =============================================================================
// Public error
// =============================================================================

/// The category of an [`Error`].
///
/// Callers branch on [`Error::kind`]; messages and the internal representation
/// may change without a breaking release. New kinds may be added.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// A local file or other `std::io::Error`.
    Io,
    /// A caller's `RangeReader` or `StreamWriter` failed.
    Transport,
    /// Malformed or corrupt input: parse and decode failures.
    InvalidData,
    /// Valid but unsupported, including "built without feature X".
    Unsupported,
    /// An asset key was not found.
    NotFound,
    /// Block coordinates or resolution level out of range.
    OutOfRange,
    /// Caller misuse: duplicate key, bad role, tensor dtype/shape mismatch.
    InvalidInput,
    /// The encoder rejected its input.
    Encode,
}

impl ErrorKind {
    /// A short lowercase description of the kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            ErrorKind::Io => "I/O error",
            ErrorKind::Transport => "transport error",
            ErrorKind::InvalidData => "invalid data",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::NotFound => "not found",
            ErrorKind::OutOfRange => "out of range",
            ErrorKind::InvalidInput => "invalid input",
            ErrorKind::Encode => "encode error",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl CodecError {
    /// The public [`ErrorKind`] this internal error is reported as.
    pub(crate) fn kind(&self) -> ErrorKind {
        match self {
            CodecError::Io(_) => ErrorKind::Io,
            CodecError::Transport(_) | CodecError::Python(_) => ErrorKind::Transport,
            CodecError::InvalidFormat(_)
            | CodecError::Decode(_)
            | CodecError::Parse(_)
            | CodecError::J2KDecode { .. }
            | CodecError::InvalidMaskTable { .. } => ErrorKind::InvalidData,
            CodecError::Unsupported(_) => ErrorKind::Unsupported,
            CodecError::AssetNotFound(_) => ErrorKind::NotFound,
            CodecError::InvalidBlockCoordinates(..)
            | CodecError::InvalidResolutionLevel(_)
            | CodecError::InvalidResolutionLevelRange { .. }
            | CodecError::BlockNotFound { .. } => ErrorKind::OutOfRange,
            CodecError::DuplicateKey(_)
            | CodecError::InvalidInput(_)
            | CodecError::MissingBlocks { .. } => ErrorKind::InvalidInput,
            CodecError::Encode(_) | CodecError::J2KEncode { .. } => ErrorKind::Encode,
        }
    }
}

/// The error type of the public API.
///
/// Opaque, following the `std::io::Error` pattern: the representation is
/// private and callers branch on [`kind`](Error::kind). [`source`](std::error::Error::source)
/// chains to the underlying cause — the `std::io::Error` for [`ErrorKind::Io`],
/// the transport's own error for [`ErrorKind::Transport`].
pub struct Error {
    inner: CodecError,
}

/// `Result` with the public [`Error`] as its default error type.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// The category of this error.
    pub fn kind(&self) -> ErrorKind {
        self.inner.kind()
    }

    /// Wraps a transport's own error, for `RangeReader` / `StreamWriter`
    /// implementations. The wrapped error is returned by
    /// [`source`](std::error::Error::source), so it can be downcast back.
    pub fn transport(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            inner: CodecError::Transport(e.into()),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind())
            .field("message", &self.inner.to_string())
            .finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.inner, f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        std::error::Error::source(&self.inner)
    }
}

impl From<CodecError> for Error {
    fn from(inner: CodecError) -> Self {
        Self { inner }
    }
}

impl From<Error> for CodecError {
    fn from(err: Error) -> Self {
        err.inner
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self {
            inner: CodecError::Io(e),
        }
    }
}

impl Error {
    /// Variant detail beyond [`kind`](Error::kind), for the Python bindings,
    /// which keep the exception classes and messages they had before the
    /// public `Error` existed.
    ///
    /// **Not part of the semver-stable API**: variants may change in any
    /// release.
    #[doc(hidden)]
    pub fn detail(&self) -> ErrorDetail<'_> {
        match &self.inner {
            CodecError::AssetNotFound(key) | CodecError::DuplicateKey(key) => ErrorDetail::Key(key),
            CodecError::InvalidBlockCoordinates(row, col, level) => ErrorDetail::Block {
                row: *row,
                col: *col,
                level: Some(*level),
            },
            CodecError::BlockNotFound { row, col } => ErrorDetail::Block {
                row: *row,
                col: *col,
                level: None,
            },
            CodecError::Parse(_) | CodecError::InvalidMaskTable { .. } => ErrorDetail::CallerData,
            CodecError::Python(_) => ErrorDetail::Callback,
            _ => ErrorDetail::Other,
        }
    }
}

/// See [`Error::detail`]. **Not part of the semver-stable API.**
#[doc(hidden)]
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorDetail<'a> {
    /// Nothing beyond the kind and message.
    Other,
    /// An asset key not found ([`ErrorKind::NotFound`]) or already present
    /// ([`ErrorKind::InvalidInput`]).
    Key(&'a str),
    /// A block outside the grid; `level` when the resolution level is known.
    Block {
        /// Block row.
        row: u32,
        /// Block column.
        col: u32,
        /// Resolution level.
        level: Option<u32>,
    },
    /// [`ErrorKind::InvalidData`] in data the caller supplied for parsing or
    /// encoding (a structure definition, a mask table).
    CallerData,
    /// A Python callback raised.
    Callback,
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::exceptions::{PyIOError, PyIndexError, PyKeyError, PyRuntimeError, PyValueError};
    use pyo3::prelude::*;

    // =========================================================================
    // J2K-specific error variant tests (Requirements 16.1, 16.2, 16.5)
    // =========================================================================

    #[test]
    fn test_invalid_resolution_level_range_error_message() {
        let err = CodecError::InvalidResolutionLevelRange {
            requested: 7,
            available: 6,
            max_valid: 5,
        };

        let msg = err.to_string();
        assert!(msg.contains("requested level 7"));
        assert!(msg.contains("6 levels available"));
        assert!(msg.contains("0-5"));
    }

    #[test]
    fn test_invalid_resolution_level_range_zero_available() {
        // Edge case: 0 available levels (shouldn't happen in practice)
        let err = CodecError::InvalidResolutionLevelRange {
            requested: 0,
            available: 0,
            max_valid: 0,
        };

        let msg = err.to_string();
        assert!(msg.contains("requested level 0"));
        assert!(msg.contains("0 levels available"));
    }

    #[test]
    fn test_j2k_decode_error_includes_byte_offset() {
        let err = CodecError::J2KDecode {
            message: "Invalid SOC marker".to_string(),
            byte_offset: 1024,
        };

        let msg = err.to_string();
        assert!(msg.contains("byte offset 1024"));
        assert!(msg.contains("Invalid SOC marker"));
    }

    #[test]
    fn test_j2k_decode_error_zero_offset() {
        let err = CodecError::J2KDecode {
            message: "Missing header".to_string(),
            byte_offset: 0,
        };

        let msg = err.to_string();
        assert!(msg.contains("byte offset 0"));
        assert!(msg.contains("Missing header"));
    }

    #[test]
    fn test_j2k_encode_error_includes_parameters() {
        let err = CodecError::J2KEncode {
            reason: "Tile encoding failed".to_string(),
            width: 1024,
            height: 768,
            num_components: 3,
            bits_per_component: 8,
            lossless: true,
        };

        let msg = err.to_string();
        assert!(msg.contains("Tile encoding failed"));
        assert!(msg.contains("1024x768"));
        assert!(msg.contains("3 bands"));
        assert!(msg.contains("8 bpp"));
        assert!(msg.contains("lossless=true"));
    }

    #[test]
    fn test_j2k_encode_error_lossy_mode() {
        let err = CodecError::J2KEncode {
            reason: "Compression ratio too high".to_string(),
            width: 512,
            height: 512,
            num_components: 1,
            bits_per_component: 16,
            lossless: false,
        };

        let msg = err.to_string();
        assert!(msg.contains("Compression ratio too high"));
        assert!(msg.contains("512x512"));
        assert!(msg.contains("1 bands"));
        assert!(msg.contains("16 bpp"));
        assert!(msg.contains("lossless=false"));
    }

    #[test]
    fn test_j2k_encode_error_high_bit_depth() {
        let err = CodecError::J2KEncode {
            reason: "Bit depth exceeds codec maximum".to_string(),
            width: 256,
            height: 256,
            num_components: 4,
            bits_per_component: 38,
            lossless: true,
        };

        let msg = err.to_string();
        assert!(msg.contains("38 bpp"));
        assert!(msg.contains("4 bands"));
    }

    // =========================================================================
    // Python error conversion tests
    // =========================================================================

    #[test]
    fn test_invalid_resolution_level_range_to_pyerr() {
        Python::initialize();

        let err = CodecError::InvalidResolutionLevelRange {
            requested: 10,
            available: 6,
            max_valid: 5,
        };

        Python::attach(|py| {
            let py_err: PyErr = err.into();
            assert!(py_err.is_instance_of::<PyValueError>(py));
        });
    }

    #[test]
    fn test_j2k_decode_to_pyerr() {
        Python::initialize();

        let err = CodecError::J2KDecode {
            message: "Test error".to_string(),
            byte_offset: 100,
        };

        Python::attach(|py| {
            let py_err: PyErr = err.into();
            assert!(py_err.is_instance_of::<PyIOError>(py));
        });
    }

    #[test]
    fn test_j2k_encode_to_pyerr() {
        Python::initialize();

        let err = CodecError::J2KEncode {
            reason: "Test error".to_string(),
            width: 100,
            height: 100,
            num_components: 1,
            bits_per_component: 8,
            lossless: false,
        };

        Python::attach(|py| {
            let py_err: PyErr = err.into();
            assert!(py_err.is_instance_of::<PyIOError>(py));
        });
    }

    // =========================================================================
    // CodecError::Python variant tests (Requirements 5.1, 5.4)
    // =========================================================================

    #[test]
    fn test_python_error_display_formatting() {
        let err = CodecError::Python("something went wrong".to_string());
        let msg = err.to_string();
        assert_eq!(msg, "Python error: something went wrong");
    }

    #[test]
    fn test_python_error_display_includes_message() {
        let err = CodecError::Python("custom callback failure".to_string());
        let msg = err.to_string();
        assert!(msg.contains("custom callback failure"));
        assert!(msg.starts_with("Python error: "));
    }

    #[test]
    fn test_python_error_to_pyerr_is_runtime_error() {
        Python::initialize();

        let err = CodecError::Python("test exception".to_string());

        Python::attach(|py| {
            let py_err: PyErr = err.into();
            assert!(py_err.is_instance_of::<PyRuntimeError>(py));
        });
    }

    #[test]
    fn test_python_error_to_pyerr_contains_message() {
        Python::initialize();

        let err = CodecError::Python("original error message".to_string());

        Python::attach(|py| {
            let py_err: PyErr = err.into();
            let msg = py_err.value(py).to_string();
            assert!(msg.contains("original error message"));
        });
    }

    // =========================================================================
    // Public Error / ErrorKind
    // =========================================================================

    #[derive(Debug)]
    struct MyTransportError(u16);
    impl std::fmt::Display for MyTransportError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "HTTP {}", self.0)
        }
    }
    impl std::error::Error for MyTransportError {}

    /// One instance of every `CodecError` variant, with its expected kind. An
    /// added variant fails `kind()`'s exhaustive match until it is mapped; add it
    /// here as well.
    fn every_variant() -> Vec<(CodecError, ErrorKind)> {
        let s = || "x".to_string();
        vec![
            (CodecError::Io(std::io::Error::other("e")), ErrorKind::Io),
            (CodecError::InvalidFormat(s()), ErrorKind::InvalidData),
            (CodecError::Unsupported(s()), ErrorKind::Unsupported),
            (CodecError::Decode(s()), ErrorKind::InvalidData),
            (CodecError::Encode(s()), ErrorKind::Encode),
            (CodecError::AssetNotFound(s()), ErrorKind::NotFound),
            (
                CodecError::InvalidBlockCoordinates(1, 2, 3),
                ErrorKind::OutOfRange,
            ),
            (CodecError::InvalidResolutionLevel(4), ErrorKind::OutOfRange),
            (CodecError::Parse(s()), ErrorKind::InvalidData),
            (CodecError::DuplicateKey(s()), ErrorKind::InvalidInput),
            (CodecError::InvalidInput(s()), ErrorKind::InvalidInput),
            (
                CodecError::InvalidResolutionLevelRange {
                    requested: 7,
                    available: 6,
                    max_valid: 5,
                },
                ErrorKind::OutOfRange,
            ),
            (
                CodecError::J2KDecode {
                    message: s(),
                    byte_offset: 0,
                },
                ErrorKind::InvalidData,
            ),
            (
                CodecError::J2KEncode {
                    reason: s(),
                    width: 1,
                    height: 1,
                    num_components: 1,
                    bits_per_component: 8,
                    lossless: true,
                },
                ErrorKind::Encode,
            ),
            (
                CodecError::BlockNotFound { row: 0, col: 0 },
                ErrorKind::OutOfRange,
            ),
            (
                CodecError::MissingBlocks {
                    expected: 4,
                    provided: 1,
                    ic: "NC".to_string(),
                },
                ErrorKind::InvalidInput,
            ),
            (
                CodecError::InvalidMaskTable { reason: s() },
                ErrorKind::InvalidData,
            ),
            (CodecError::Python(s()), ErrorKind::Transport),
            (
                CodecError::Transport(Box::new(MyTransportError(503))),
                ErrorKind::Transport,
            ),
        ]
    }

    #[test]
    fn every_codec_error_variant_maps_to_a_kind() {
        for (codec, expected) in every_variant() {
            let msg = codec.to_string();
            let err = Error::from(codec);
            assert_eq!(err.kind(), expected, "{msg}");
            assert_eq!(err.to_string(), msg, "Display passes through");
        }
    }

    #[test]
    fn error_is_send_sync_static() {
        fn assert_traits<T: Send + Sync + 'static + std::error::Error>() {}
        assert_traits::<Error>();
    }

    #[test]
    fn io_error_converts_and_chains() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "no such file");
        let err = Error::from(io);
        assert_eq!(err.kind(), ErrorKind::Io);
        let src = std::error::Error::source(&err).expect("io source");
        let io = src.downcast_ref::<std::io::Error>().expect("is io::Error");
        assert_eq!(io.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn question_mark_converts_io_error() {
        fn f() -> Result<()> {
            Err(std::io::Error::other("boom"))?;
            Ok(())
        }
        assert_eq!(f().unwrap_err().kind(), ErrorKind::Io);
    }

    #[test]
    fn transport_carries_a_recoverable_source() {
        let err = Error::transport(MyTransportError(503));
        assert_eq!(err.kind(), ErrorKind::Transport);
        assert!(err.to_string().contains("HTTP 503"));
        let src = std::error::Error::source(&err).expect("transport source");
        let mine = src
            .downcast_ref::<MyTransportError>()
            .expect("caller's own error type");
        assert_eq!(mine.0, 503);
    }

    #[test]
    fn transport_accepts_strings() {
        let err = Error::transport("connection reset");
        assert_eq!(err.kind(), ErrorKind::Transport);
        assert!(err.to_string().contains("connection reset"));
    }

    #[test]
    fn transport_survives_round_trip_through_codec_error() {
        // Internals carry the public error as `CodecError` and hand it back.
        let codec: CodecError = Error::transport(MyTransportError(404)).into();
        let err = Error::from(codec);
        let src = std::error::Error::source(&err).unwrap();
        assert_eq!(src.downcast_ref::<MyTransportError>().unwrap().0, 404);
    }

    #[test]
    fn non_chaining_kinds_have_no_source() {
        let err = Error::from(CodecError::AssetNotFound("image_9".into()));
        assert!(std::error::Error::source(&err).is_none());
        assert_eq!(CodecError::from(err).kind(), ErrorKind::NotFound);
    }

    #[test]
    fn error_to_pyerr_preserves_exception_class() {
        Python::initialize();
        Python::attach(|py| {
            let key: PyErr = Error::from(CodecError::AssetNotFound("k".into())).into();
            assert!(key.is_instance_of::<PyKeyError>(py));
            let idx: PyErr = Error::from(CodecError::BlockNotFound { row: 9, col: 9 }).into();
            assert!(idx.is_instance_of::<PyIndexError>(py));
            let val: PyErr = Error::from(CodecError::DuplicateKey("k".into())).into();
            assert!(val.is_instance_of::<PyValueError>(py));
            let io: PyErr = Error::transport("reset").into();
            assert!(io.is_instance_of::<PyIOError>(py));
        });
    }
}
