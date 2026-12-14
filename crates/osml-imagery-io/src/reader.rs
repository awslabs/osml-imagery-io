//! [`DatasetReader`]: read access to a dataset of any format.

use std::fmt;
use std::sync::Arc;

use crate::error::Result;
use crate::role::Role;
use crate::traits::{AssetProvider, DatasetReaderImpl, MetadataProvider};
use crate::types::AssetType;

/// Read access to a dataset's assets and metadata, whatever its format.
///
/// A newtype over the format's reader: the format is chosen at run time, and
/// the representation is private. Dropping the reader releases its resources;
/// [`close`](DatasetReader::close) does the same and reports an error.
///
/// `Send + Sync`: one reader may serve concurrent block reads.
///
/// ```
/// # #[cfg(feature = "nitf")] {
/// # let config = osml_imagery_io::MemoryImageConfig::new(64, 64).with_block_size(32, 32);
/// # let image = osml_imagery_io::BufferedImageAssetProvider::new("image:0", config);
/// # for (r, c) in (0..2u32).flat_map(|r| (0..2u32).map(move |c| (r, c))) {
/// #     let block = osml_imagery_io::DlTensor::from_vec([1, 32, 32], vec![(r * 2 + c) as u8; 1024])?;
/// #     image.set_block(r, c, block)?;
/// # }
/// # let mut w = osml_imagery_io::create(osml_imagery_io::ByteSink::memory(), osml_imagery_io::Format::Nitf)?;
/// # w.add_asset("image:0", image.into(), "", "", [osml_imagery_io::Role::DATA])?;
/// # let Some(osml_imagery_io::SinkOutput::Memory(nitf)) = w.close()?.pop() else { unreachable!() };
/// use osml_imagery_io::{open, AssetType, ByteSource, Role};
///
/// let reader = open(ByteSource::bytes(nitf))?;
/// for key in reader.get_asset_keys(Some(AssetType::Image), Some(&[Role::DATA])) {
///     let image = reader.get_asset(&key)?.into_image()?;
///     println!("{key}: {:?} {:?}", image.image_shape(), image.pixel_value_type());
/// }
/// assert!(reader.metadata().contains_key("FHDR"));
/// reader.close()?;
/// # }
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub struct DatasetReader(Box<dyn DatasetReaderImpl>);

impl DatasetReader {
    /// Wraps a format reader.
    pub(crate) fn from_impl(inner: Box<dyn DatasetReaderImpl>) -> Self {
        Self(inner)
    }

    /// The asset for `key`.
    ///
    /// The [`AssetProvider`] variant gives the asset's type; use
    /// [`AssetProvider::into_image`] (and the other `into_*`/`as_*`
    /// accessors) to reach the typed provider.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if no asset has
    /// this key.
    pub fn get_asset(&self, key: &str) -> Result<AssetProvider> {
        Ok(self.0.get_asset(key)?)
    }

    /// The keys of the assets of type `ty` (all types if `None`) that carry
    /// any of `roles` (any roles if `None`), in dataset order.
    pub fn get_asset_keys(&self, ty: Option<AssetType>, roles: Option<&[Role]>) -> Vec<String> {
        self.0.get_asset_keys(ty, roles)
    }

    /// Whether an asset with `key` exists.
    pub fn has_asset(&self, key: &str) -> bool {
        self.0.has_asset(key)
    }

    /// The dataset-level metadata.
    pub fn metadata(&self) -> Arc<dyn MetadataProvider> {
        self.0.metadata()
    }

    /// Releases the reader's resources, reporting any error. Dropping the
    /// reader releases them too, silently. Asset providers obtained from the
    /// reader stay usable: each holds what it needs.
    pub fn close(mut self) -> Result<()> {
        Ok(self.0.close()?)
    }
}

impl fmt::Debug for DatasetReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatasetReader").finish_non_exhaustive()
    }
}

#[cfg(all(test, feature = "dted"))]
mod tests {
    use super::*;
    use crate::error::{CodecError, ErrorKind};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn dted_fixture() -> DatasetReader {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/unit/dted-16x16-1band-int16.dt1"
        );
        crate::open(std::path::Path::new(path)).unwrap()
    }

    #[test]
    fn forwards_and_filters_by_typed_role() {
        let reader = dted_fixture();
        let all = reader.get_asset_keys(None, None);
        assert_eq!(all.len(), 1);
        assert!(reader.has_asset(&all[0]));
        assert_eq!(
            reader.get_asset_keys(Some(AssetType::Image), Some(&[Role::DATA])),
            all
        );
        assert!(reader
            .get_asset_keys(None, Some(&[Role::THUMBNAIL]))
            .is_empty());
        let img = reader.get_asset(&all[0]).unwrap().into_image().unwrap();
        assert_eq!(img.roles(), &[Role::DATA, Role::new("elevation")]);
        reader.close().unwrap();
        // The provider outlives the reader.
        assert!(img.num_rows() > 0);
    }

    #[test]
    fn missing_asset_is_not_found() {
        let err = dted_fixture().get_asset("nope").err().unwrap();
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    struct Closing(Arc<AtomicBool>);

    impl DatasetReaderImpl for Closing {
        fn get_asset(&self, key: &str) -> std::result::Result<AssetProvider, CodecError> {
            Err(CodecError::AssetNotFound(key.into()))
        }
        fn get_asset_keys(&self, _: Option<AssetType>, _: Option<&[Role]>) -> Vec<String> {
            Vec::new()
        }
        fn has_asset(&self, _: &str) -> bool {
            false
        }
        fn metadata(&self) -> Arc<dyn MetadataProvider> {
            Arc::new(crate::buffered::BufferedMetadataProvider::new())
        }
        fn close(&mut self) -> std::result::Result<(), CodecError> {
            self.0.store(true, Ordering::SeqCst);
            Err(CodecError::Io(std::io::Error::other("close failed")))
        }
    }

    #[test]
    fn close_consumes_and_reports_errors() {
        let flag = Arc::new(AtomicBool::new(false));
        let reader = DatasetReader::from_impl(Box::new(Closing(flag.clone())));
        assert_eq!(reader.close().unwrap_err().kind(), ErrorKind::Io);
        assert!(flag.load(Ordering::SeqCst));
    }
}
