//! Asset metadata trait and typed asset provider enum.
//!
//! This module defines:
//! - `AssetMetadata` — the base trait providing common metadata accessors for all asset types.
//! - `AssetProvider` — a typed enum wrapping specialized provider trait objects, replacing
//!   the old `AssetProvider` trait to eliminate `as_any()` downcasting and unsafe pointer casts.

use std::sync::Arc;

use bytes::Bytes;

use crate::buffered::{
    BufferedDataAssetProvider, BufferedImageAssetProvider, BufferedTextAssetProvider,
};
use crate::error::{CodecError, Result};
use crate::role::Role;
use crate::traits::data::DataAssetProvider;
use crate::traits::graphics::GraphicsAssetProvider;
use crate::traits::image::ImageAssetProvider;
use crate::traits::metadata::MetadataProvider;
use crate::traits::text::TextAssetProvider;
use crate::types::AssetType;

/// Base trait providing common metadata for all asset types.
///
/// This trait is the supertrait for all specialized provider traits
/// (`ImageAssetProvider`, `TextAssetProvider`, `DataAssetProvider`,
/// `GraphicsAssetProvider`). It provides access to asset identity,
/// metadata, and raw bytes.
///
/// # Design
///
/// Unlike the previous `AssetProvider` trait, `AssetMetadata` does not include
/// `as_any()` or `asset_type()`. Asset type is determined by the `AssetProvider`
/// enum variant, and downcasting is no longer needed.
///
/// # Thread Safety
///
/// Implementations must be thread-safe (`Send + Sync`) to allow concurrent access
/// from multiple threads.
pub trait AssetMetadata: Send + Sync {
    /// Returns the unique identifier for this asset within the dataset.
    fn key(&self) -> &str;

    /// Returns a human-readable title for the asset.
    fn title(&self) -> &str;

    /// Returns a detailed description of the asset.
    fn description(&self) -> &str;

    /// Returns the MIME type of the asset content.
    fn media_type(&self) -> &str;

    /// Returns the semantic roles for this asset.
    ///
    /// Roles describe the purpose of the asset (e.g., [`Role::DATA`],
    /// [`Role::THUMBNAIL`]).
    fn roles(&self) -> &[Role];

    /// Returns the asset-level metadata provider.
    fn metadata(&self) -> Arc<dyn MetadataProvider>;

    /// Returns the asset's stored bytes, as they appear in the file.
    ///
    /// Readers return a zero-copy view of a memory-mapped or in-memory
    /// source; a ranged source fetches the asset's range once.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) where the
    /// asset has no single stored byte range (the image formats other than
    /// NITF); otherwise any error reading the bytes.
    fn raw_asset(&self) -> Result<Bytes>;
}

/// Typed container for asset providers.
///
/// Each variant carries an `Arc` of the corresponding specialized trait object,
/// making the asset type statically known at the call site. This eliminates the
/// need for `as_any()` downcasting or unsafe pointer casts.
///
/// # Examples
///
/// ```
/// use osml_imagery_io::{AssetProvider, AssetType, BufferedTextAssetProvider};
///
/// let provider: AssetProvider =
///     BufferedTextAssetProvider::new("text:0", "Hello".to_string(), "UTF-8").into();
/// assert_eq!(provider.asset_type(), AssetType::Text);
/// match &provider {
///     AssetProvider::Image(img) => { /* use img as &Arc<dyn ImageAssetProvider> */ }
///     AssetProvider::Text(txt) => { /* use txt as &Arc<dyn TextAssetProvider> */ }
///     AssetProvider::Data(data) => { /* use data as &Arc<dyn DataAssetProvider> */ }
///     AssetProvider::Graphics(gfx) => { /* use gfx as &Arc<dyn GraphicsAssetProvider> */ }
///     _ => { /* `AssetProvider` is non-exhaustive: later versions may add variants */ }
/// }
/// // Or convert to the type you expect; a mismatch is an `InvalidInput` error.
/// assert_eq!(provider.clone().into_text()?.key(), "text:0");
/// assert!(provider.into_image().is_err());
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
///
/// `#[non_exhaustive]`: a future asset kind is not a breaking change, so a
/// `match` outside this crate needs a wildcard arm.
#[non_exhaustive]
pub enum AssetProvider {
    /// Raster image data (satellite imagery, aerial photos, etc.)
    Image(Arc<dyn ImageAssetProvider>),
    /// Text content (embedded text segments, etc.)
    Text(Arc<dyn TextAssetProvider>),
    /// Structured data (XML, JSON metadata, etc.)
    Data(Arc<dyn DataAssetProvider>),
    /// Vector graphics and annotations
    Graphics(Arc<dyn GraphicsAssetProvider>),
}

impl Clone for AssetProvider {
    fn clone(&self) -> Self {
        match self {
            AssetProvider::Image(inner) => AssetProvider::Image(Arc::clone(inner)),
            AssetProvider::Text(inner) => AssetProvider::Text(Arc::clone(inner)),
            AssetProvider::Data(inner) => AssetProvider::Data(Arc::clone(inner)),
            AssetProvider::Graphics(inner) => AssetProvider::Graphics(Arc::clone(inner)),
        }
    }
}

/// Helper macro to delegate a method call to the inner trait object across all variants.
macro_rules! delegate {
    ($self:ident, $method:ident $(, $arg:expr)*) => {
        match $self {
            AssetProvider::Image(inner) => inner.$method($($arg),*),
            AssetProvider::Text(inner) => inner.$method($($arg),*),
            AssetProvider::Data(inner) => inner.$method($($arg),*),
            AssetProvider::Graphics(inner) => inner.$method($($arg),*),
        }
    };
}

impl AssetProvider {
    /// Returns the asset type derived from the enum variant.
    pub fn asset_type(&self) -> AssetType {
        match self {
            AssetProvider::Image(_) => AssetType::Image,
            AssetProvider::Text(_) => AssetType::Text,
            AssetProvider::Data(_) => AssetType::Data,
            AssetProvider::Graphics(_) => AssetType::Graphics,
        }
    }

    /// Returns the unique identifier for this asset within the dataset.
    pub fn key(&self) -> &str {
        delegate!(self, key)
    }

    /// Returns a human-readable title for the asset.
    pub fn title(&self) -> &str {
        delegate!(self, title)
    }

    /// Returns a detailed description of the asset.
    pub fn description(&self) -> &str {
        delegate!(self, description)
    }

    /// Returns the MIME type of the asset content.
    pub fn media_type(&self) -> &str {
        delegate!(self, media_type)
    }

    /// Returns the semantic roles for this asset.
    pub fn roles(&self) -> &[Role] {
        delegate!(self, roles)
    }

    /// Returns the asset-level metadata provider.
    pub fn metadata(&self) -> Arc<dyn MetadataProvider> {
        delegate!(self, metadata)
    }

    /// Returns the asset's stored bytes; see [`AssetMetadata::raw_asset`].
    pub fn raw_asset(&self) -> Result<Bytes> {
        delegate!(self, raw_asset)
    }

    /// Returns a reference to the inner `ImageAssetProvider` if this is an `Image` variant.
    pub fn as_image(&self) -> Option<&Arc<dyn ImageAssetProvider>> {
        match self {
            AssetProvider::Image(inner) => Some(inner),
            _ => None,
        }
    }

    /// Returns a reference to the inner `TextAssetProvider` if this is a `Text` variant.
    pub fn as_text(&self) -> Option<&Arc<dyn TextAssetProvider>> {
        match self {
            AssetProvider::Text(inner) => Some(inner),
            _ => None,
        }
    }

    /// Returns a reference to the inner `DataAssetProvider` if this is a `Data` variant.
    pub fn as_data(&self) -> Option<&Arc<dyn DataAssetProvider>> {
        match self {
            AssetProvider::Data(inner) => Some(inner),
            _ => None,
        }
    }

    /// Returns a reference to the inner `GraphicsAssetProvider` if this is a `Graphics` variant.
    pub fn as_graphics(&self) -> Option<&Arc<dyn GraphicsAssetProvider>> {
        match self {
            AssetProvider::Graphics(inner) => Some(inner),
            _ => None,
        }
    }

    /// The image provider; [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput)
    /// if this is another kind of asset.
    pub fn into_image(self) -> Result<Arc<dyn ImageAssetProvider>> {
        match self {
            AssetProvider::Image(inner) => Ok(inner),
            other => Err(other.wrong_kind(AssetType::Image)),
        }
    }

    /// The text provider; [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput)
    /// if this is another kind of asset.
    pub fn into_text(self) -> Result<Arc<dyn TextAssetProvider>> {
        match self {
            AssetProvider::Text(inner) => Ok(inner),
            other => Err(other.wrong_kind(AssetType::Text)),
        }
    }

    /// The data provider; [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput)
    /// if this is another kind of asset.
    pub fn into_data(self) -> Result<Arc<dyn DataAssetProvider>> {
        match self {
            AssetProvider::Data(inner) => Ok(inner),
            other => Err(other.wrong_kind(AssetType::Data)),
        }
    }

    /// The graphics provider; [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput)
    /// if this is another kind of asset.
    pub fn into_graphics(self) -> Result<Arc<dyn GraphicsAssetProvider>> {
        match self {
            AssetProvider::Graphics(inner) => Ok(inner),
            other => Err(other.wrong_kind(AssetType::Graphics)),
        }
    }

    fn wrong_kind(&self, wanted: AssetType) -> crate::Error {
        CodecError::InvalidInput(format!(
            "asset '{}' is {:?}, not {:?}",
            self.key(),
            self.asset_type(),
            wanted
        ))
        .into()
    }
}

impl From<Arc<dyn ImageAssetProvider>> for AssetProvider {
    fn from(p: Arc<dyn ImageAssetProvider>) -> Self {
        AssetProvider::Image(p)
    }
}

impl From<Arc<dyn TextAssetProvider>> for AssetProvider {
    fn from(p: Arc<dyn TextAssetProvider>) -> Self {
        AssetProvider::Text(p)
    }
}

impl From<Arc<dyn DataAssetProvider>> for AssetProvider {
    fn from(p: Arc<dyn DataAssetProvider>) -> Self {
        AssetProvider::Data(p)
    }
}

impl From<Arc<dyn GraphicsAssetProvider>> for AssetProvider {
    fn from(p: Arc<dyn GraphicsAssetProvider>) -> Self {
        AssetProvider::Graphics(p)
    }
}

impl From<BufferedImageAssetProvider> for AssetProvider {
    fn from(p: BufferedImageAssetProvider) -> Self {
        AssetProvider::Image(Arc::new(p))
    }
}

impl From<Arc<BufferedImageAssetProvider>> for AssetProvider {
    fn from(p: Arc<BufferedImageAssetProvider>) -> Self {
        AssetProvider::Image(p)
    }
}

impl From<BufferedTextAssetProvider> for AssetProvider {
    fn from(p: BufferedTextAssetProvider) -> Self {
        AssetProvider::Text(Arc::new(p))
    }
}

impl From<BufferedDataAssetProvider> for AssetProvider {
    fn from(p: BufferedDataAssetProvider) -> Self {
        AssetProvider::Data(Arc::new(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffered::MemoryImageConfig;
    use crate::error::ErrorKind;
    use crate::types::PixelType;

    #[test]
    fn into_accessors_check_the_kind() {
        let img: AssetProvider = BufferedImageAssetProvider::new(
            "image_0",
            MemoryImageConfig::new(2, 2).with_pixel_type(PixelType::UInt8),
        )
        .into();
        assert_eq!(img.asset_type(), AssetType::Image);
        assert_eq!(img.clone().into_image().unwrap().key(), "image_0");
        let err = img.into_text().err().unwrap();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(err.to_string().contains("image_0"), "{err}");

        let txt: AssetProvider =
            BufferedTextAssetProvider::new("text_0", "hi".into(), "UTF-8").into();
        assert!(txt.clone().into_text().is_ok());
        assert_eq!(
            txt.into_image().err().unwrap().kind(),
            ErrorKind::InvalidInput
        );

        let data: AssetProvider =
            BufferedDataAssetProvider::new("data_0", b"<x/>".to_vec(), "application/xml").into();
        assert!(data.clone().into_data().is_ok());
        assert!(data.into_graphics().is_err());
    }
}
