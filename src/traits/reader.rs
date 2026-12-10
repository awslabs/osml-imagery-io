//! The crate-private contract format readers implement; the public
//! [`DatasetReader`](crate::DatasetReader) newtype wraps it.

use std::sync::Arc;

use crate::error::CodecError;
use crate::role::Role;
use crate::traits::asset::AssetProvider;
use crate::traits::MetadataProvider;
use crate::types::AssetType;

/// The contract every format's dataset reader fulfils.
///
/// Crate-private: callers use the [`DatasetReader`](crate::DatasetReader)
/// newtype, whose inherent methods forward here. See that type for the
/// method semantics.
pub(crate) trait DatasetReaderImpl: Send + Sync {
    /// The asset for `key`; `AssetNotFound` if absent.
    fn get_asset(&self, key: &str) -> Result<AssetProvider, CodecError>;

    /// Asset keys filtered by type and by any-of `roles`.
    fn get_asset_keys(&self, asset_type: Option<AssetType>, roles: Option<&[Role]>) -> Vec<String>;

    /// Whether an asset with `key` exists.
    fn has_asset(&self, key: &str) -> bool;

    /// The dataset-level metadata provider.
    fn metadata(&self) -> Arc<dyn MetadataProvider>;

    /// Releases resources early. The reader is not used afterwards.
    fn close(&mut self) -> Result<(), CodecError>;
}
