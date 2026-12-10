//! The crate-private contract format writers implement; the public
//! [`DatasetWriter`](crate::DatasetWriter) newtype wraps it and owns the
//! sinks the format writer emits through.

use std::sync::Arc;

use crate::error::CodecError;
use crate::role::Role;
use crate::traits::asset::AssetProvider;
use crate::traits::MetadataProvider;

/// The contract every format's dataset writer fulfils.
///
/// Crate-private: callers use the [`DatasetWriter`](crate::DatasetWriter)
/// newtype, whose inherent methods forward here. See that type for the
/// method semantics.
pub(crate) trait DatasetWriterImpl: Send + Sync {
    /// Adds an asset; `DuplicateKey` if `key` is already present.
    fn add_asset(
        &mut self,
        key: &str,
        provider: AssetProvider,
        title: &str,
        description: &str,
        roles: &[Role],
    ) -> Result<(), CodecError>;

    /// Sets the dataset-level metadata.
    fn set_metadata(&mut self, metadata: Arc<dyn MetadataProvider>) -> Result<(), CodecError>;

    /// Encodes the dataset and writes it to the writer's output(s). Called at
    /// most once; committing the sinks is the newtype's job.
    fn close(&mut self) -> Result<(), CodecError>;

    /// Strict (`true`) or permissive (`false`, the default) validation of
    /// numeric metadata field encodings. Formats without encoding
    /// constraints ignore it.
    fn set_strict_encoding(&mut self, _strict: bool) {}
}
