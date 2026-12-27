//! Python bindings for ImageAssetProvider.
//!
//! This module provides the PyImageAssetProvider wrapper that exposes the
//! ImageAssetProvider trait to Python with numpy array support.

use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::error::to_py_err;
use crate::tensor::tensor_to_numpy;
use crate::PyMetadataProvider;
use crate::{PyAssetType, PyPixelType};
use osml_imagery_io::ImageAssetProvider;
use osml_imagery_io::Window;

/// Provides blocked (tiled) access to the pixel data of an image asset.
///
/// Large geospatial images are divided into a regular grid of fixed-size
/// rectangular blocks. ``ImageAssetProvider`` lets you read individual blocks
/// as NumPy arrays without loading the entire image into memory. Use
/// :meth:`DatasetReader.get_asset` to obtain an instance for a specific image
/// asset in the dataset.
///
/// All arrays returned by :meth:`get_block` use a channels-first (CHW) layout
/// with shape ``(bands, rows, cols)``. This matches the convention used by
/// PyTorch and many deep learning pipelines. To convert to the channels-last
/// (HWC) layout expected by OpenCV or Pillow, use
/// ``np.transpose(block, (1, 2, 0))``.
///
/// Example:
///
/// ```python
/// import numpy as np
/// from aws.osml.io import IO
///
/// with IO.open(["image.ntf"], "r") as dataset:
///     image = dataset.get_asset("image:0")
///
///     # Read an RGB composite from a multispectral image
///     rgb = image.get_block(0, 0, resolution_level=0, bands=[3, 2, 1])
///
///     # Convert CHW to HWC for display with matplotlib or Pillow
///     rgb_hwc = np.transpose(rgb, (1, 2, 0))
///
///     # Iterate over all blocks, skipping masked regions
///     grid_rows, grid_cols = image.block_grid_size
///     for row in range(grid_rows):
///         for col in range(grid_cols):
///             if image.has_block(row, col, resolution_level=0):
///                 block = image.get_block(row, col, resolution_level=0)
/// ```
#[pyclass(name = "ImageAssetProvider")]
pub struct PyImageAssetProvider {
    inner: Arc<dyn ImageAssetProvider>,
}

impl PyImageAssetProvider {
    /// Creates a new PyImageAssetProvider wrapping the given trait object.
    pub fn new(inner: Arc<dyn ImageAssetProvider>) -> Self {
        Self { inner }
    }

    /// Returns a reference to the inner ImageAssetProvider.
    pub fn inner(&self) -> &Arc<dyn ImageAssetProvider> {
        &self.inner
    }
}

#[pymethods]
impl PyImageAssetProvider {
    // ========== AssetProvider properties ==========

    /// Unique identifier for this asset within the dataset.
    #[getter]
    fn key(&self) -> &str {
        self.inner.key()
    }

    /// Human-readable title for the asset.
    #[getter]
    fn title(&self) -> &str {
        self.inner.title()
    }

    /// Detailed description of the asset.
    #[getter]
    fn description(&self) -> &str {
        self.inner.description()
    }

    /// MIME type of the asset content.
    #[getter]
    fn media_type(&self) -> &str {
        self.inner.media_type()
    }

    /// Semantic roles for this asset.
    #[getter]
    fn roles(&self) -> Vec<String> {
        self.inner.roles().iter().map(ToString::to_string).collect()
    }

    /// Asset category.
    #[getter]
    fn asset_type(&self) -> PyAssetType {
        PyAssetType::Image
    }

    /// Raw asset bytes as a ``BytesIO`` object.
    #[getter]
    fn raw_asset<'py>(&self, py: Python<'py>) -> PyResult<Py<PyAny>> {
        let bytes = self.inner.raw_asset().map_err(to_py_err)?;
        let py_bytes = PyBytes::new(py, &bytes);

        let io_module = py.import("io")?;
        let bytes_io_class = io_module.getattr("BytesIO")?;
        let bytes_io = bytes_io_class.call1((py_bytes,))?;

        Ok(bytes_io.into())
    }

    /// Asset-level metadata as a :class:`MetadataProvider`.
    #[getter]
    fn metadata(&self) -> PyMetadataProvider {
        PyMetadataProvider::new(self.inner.metadata())
    }

    // ========== ImageAssetProvider properties ==========

    /// Number of resolution levels in the image pyramid.
    #[getter]
    fn num_resolution_levels(&self) -> u32 {
        self.inner.num_resolution_levels()
    }

    /// Number of spectral bands.
    #[getter]
    fn num_bands(&self) -> u32 {
        self.inner.num_bands()
    }

    /// Image height at full resolution in pixels.
    #[getter]
    fn num_rows(&self) -> u32 {
        self.inner.num_rows()
    }

    /// Image width at full resolution in pixels.
    #[getter]
    fn num_columns(&self) -> u32 {
        self.inner.num_columns()
    }

    /// Block width in pixels.
    #[getter]
    fn num_pixels_per_block_horizontal(&self) -> u32 {
        self.inner.num_pixels_per_block_horizontal()
    }

    /// Block height in pixels.
    #[getter]
    fn num_pixels_per_block_vertical(&self) -> u32 {
        self.inner.num_pixels_per_block_vertical()
    }

    /// Nominal bits per pixel.
    #[getter]
    fn num_bits_per_pixel(&self) -> u32 {
        self.inner.num_bits_per_pixel()
    }

    /// Actual bits per pixel.
    #[getter]
    fn actual_bits_per_pixel(&self) -> u32 {
        self.inner.actual_bits_per_pixel()
    }

    /// Pixel data type.
    #[getter]
    fn pixel_value_type(&self) -> PyPixelType {
        self.inner.pixel_value_type().into()
    }

    /// Value used for padding incomplete edge blocks.
    #[getter]
    fn pad_pixel_value(&self) -> f64 {
        self.inner.pad_pixel_value()
    }

    /// Image dimensions as ``(bands, rows, columns)`` in CHW format.
    #[getter]
    fn image_shape(&self) -> (u32, u32, u32) {
        self.inner.image_shape()
    }

    /// Block dimensions as ``(bands, rows, columns)`` in CHW format.
    #[getter]
    fn block_shape(&self) -> (u32, u32, u32) {
        self.inner.block_shape()
    }

    /// Number of blocks in each dimension as ``(rows, cols)``.
    #[getter]
    fn block_grid_size(&self) -> (u32, u32) {
        self.inner.block_grid_size()
    }

    // ========== ImageAssetProvider methods ==========

    /// Check whether a block exists at the given grid coordinates.
    ///
    /// Some formats (notably NITF) support masked (sparse) images where not
    /// every position in the block grid contains data. Use this method to
    /// skip empty regions when iterating over blocks.
    ///
    /// :param block_row: Row index in the block grid.
    /// :type block_row: int
    /// :param block_col: Column index in the block grid.
    /// :type block_col: int
    /// :param resolution_level: Resolution level (0 = full resolution).
    /// :type resolution_level: int
    /// :returns: ``True`` if the block contains data, ``False`` otherwise.
    /// :rtype: bool
    ///
    /// Example:
    ///
    /// ```python
    /// grid_rows, grid_cols = image.block_grid_size
    /// for row in range(grid_rows):
    ///     for col in range(grid_cols):
    ///         if image.has_block(row, col, resolution_level=0):
    ///             block = image.get_block(row, col, resolution_level=0)
    /// ```
    #[pyo3(signature = (block_row, block_col, resolution_level=0))]
    fn has_block(&self, block_row: u32, block_col: u32, resolution_level: u32) -> PyResult<bool> {
        self.inner
            .has_block(block_row, block_col, resolution_level)
            .map_err(to_py_err)
    }

    /// Read a block of pixel data as a NumPy array.
    ///
    /// Returns an ``ndarray`` with shape ``(bands, rows, cols)`` in
    /// channels-first (CHW) format. The NumPy dtype is selected
    /// automatically based on the image's ``pixel_value_type``.
    ///
    /// The array is a writable, C-contiguous view of the decoded buffer, made
    /// without copying; its ``base`` is the object that owns the buffer. Each
    /// call returns a new, independent buffer. NumPy arrays implement
    /// ``__dlpack__``, so ``torch.from_dlpack(block)`` also shares the buffer.
    ///
    /// :param block_row: Row index in the block grid.
    /// :type block_row: int
    /// :param block_col: Column index in the block grid.
    /// :type block_col: int
    /// :param resolution_level: Resolution level (0 = full resolution).
    /// :type resolution_level: int
    /// :param bands: Zero-based band indices to retrieve. If ``None``,
    ///     all bands are returned.
    /// :type bands: list[int], optional
    /// :returns: Pixel data with shape ``(bands, rows, cols)``.
    /// :rtype: numpy.ndarray
    /// :raises IndexError: If the block coordinates are out of bounds.
    /// :raises ValueError: If the resolution level is invalid.
    ///
    /// Example:
    ///
    /// ```python
    /// # All bands at full resolution
    /// block = image.get_block(0, 0, resolution_level=0)
    ///
    /// # Natural color from a multispectral image (R, G, B)
    /// rgb = image.get_block(0, 0, resolution_level=0, bands=[3, 2, 1])
    ///
    /// # Near-infrared band for vegetation analysis
    /// nir = image.get_block(0, 0, resolution_level=0, bands=[4])
    /// ```
    #[pyo3(signature = (block_row, block_col, resolution_level=0, bands=None))]
    fn get_block<'py>(
        &self,
        py: Python<'py>,
        block_row: u32,
        block_col: u32,
        resolution_level: u32,
        bands: Option<Vec<u32>>,
    ) -> PyResult<Py<PyAny>> {
        let bands_slice = bands.as_deref();
        let inner = Arc::clone(&self.inner);
        let block = py
            .detach(|| inner.get_block(block_row, block_col, resolution_level, bands_slice))
            .map_err(to_py_err)?;
        // Zero-copy: the array views the decoded buffer and its `base` owns it.
        tensor_to_numpy(py, block)
    }

    /// Read an arbitrary pixel rectangle as a NumPy array.
    ///
    /// Assembles the window from the blocks it overlaps. The result has shape
    /// exactly ``(bands, height, width)``, whatever the block grid. Pixels outside
    /// the image, and in blocks where :meth:`has_block` is ``False``, take
    /// *fill_value*.
    ///
    /// At a reduced resolution level the window is in that level's pixels; image
    /// and block dimensions halve per level, rounding up. A JPEG 2000 codestream
    /// whose image origin ``x0`` is not a multiple of ``2**level`` is instead
    /// ``ceil((x0 + width) / 2**level) - ceil(x0 / 2**level)`` columns wide
    /// (likewise for rows), which can be one fewer.
    ///
    /// :param window: The region as ``(x, y, width, height)``, where *x* and *y*
    ///     are the column and row of the top-left pixel. It may extend past the
    ///     image.
    /// :type window: tuple[int, int, int, int]
    /// :param resolution_level: Resolution level (0 = full resolution).
    /// :type resolution_level: int
    /// :param bands: Zero-based band indices, in the order wanted. If ``None``,
    ///     all bands are returned.
    /// :type bands: list[int], optional
    /// :param fill_value: Value for pixels with no data. Defaults to
    ///     :attr:`pad_pixel_value`. Cast to the pixel type, saturating; for complex
    ///     pixels it fills both the real and imaginary parts.
    /// :type fill_value: float, optional
    /// :returns: Pixel data with shape ``(bands, height, width)``.
    /// :rtype: numpy.ndarray
    /// :raises ValueError: If the window has zero width or height, the band
    ///     selection is empty or out of range, or the resolution level is invalid.
    ///
    /// Example:
    ///
    /// ```python
    /// # A 512x512 chip at column 1000, row 2000, padding past the edge with 0
    /// chip = image.read_window((1000, 2000, 512, 512), fill_value=0)
    /// ```
    #[pyo3(signature = (window, resolution_level=0, bands=None, fill_value=None))]
    fn read_window<'py>(
        &self,
        py: Python<'py>,
        window: (u32, u32, u32, u32),
        resolution_level: u32,
        bands: Option<Vec<u32>>,
        fill_value: Option<f64>,
    ) -> PyResult<Py<PyAny>> {
        let bands_slice = bands.as_deref();
        let inner = Arc::clone(&self.inner);
        let tensor = py
            .detach(|| {
                inner.read_window(
                    Window::from(window),
                    resolution_level,
                    bands_slice,
                    fill_value,
                )
            })
            .map_err(to_py_err)?;
        tensor_to_numpy(py, tensor)
    }

    /// Return where each chunk's bytes are in the source file.
    ///
    /// Returns a dictionary mapping ``(block_row, block_col, band)`` to a list of
    /// ``(byte_offset, byte_length)`` tuples whose bytes, appended in order, are
    /// the chunk. ``band`` is ``None`` when each chunk holds every band (chunky
    /// TIFF, JPEG 2000, NITF ``IMODE`` B/P/R) and the zero-based band index when
    /// each band is stored separately (planar TIFF, NITF ``IMODE=S``); one image
    /// never mixes the two. A list has several entries only for a chunk split
    /// into fragments, such as JPEG 2000 tile-parts scattered through the file.
    ///
    /// Returns ``None`` for providers without a backing file (e.g. in-memory
    /// images created with :class:`BufferedImageAssetProvider`) or without fixed
    /// per-chunk ranges (masked NITF blocks).
    ///
    /// :returns: Mapping of chunk keys to byte range lists, or ``None``.
    /// :rtype: dict[tuple[int, int, int | None], list[tuple[int, int]]] | None
    fn tile_index<'py>(&self, py: Python<'py>) -> PyResult<Option<Py<PyAny>>> {
        let Some(index) = self.inner.tile_index() else {
            return Ok(None);
        };
        let dict = PyDict::new(py);
        for (key, location) in index.iter() {
            let ranges: Vec<(u64, u64)> = location
                .ranges()
                .iter()
                .map(|r| (r.start, r.end - r.start))
                .collect();
            dict.set_item((key.row, key.col, key.band), ranges)?;
        }
        Ok(Some(dict.into_any().unbind()))
    }

    /// Return per-tile byte ranges relative to the source file.
    ///
    /// Returns a dictionary mapping ``(block_row, block_col)`` tuples to
    /// a list of ``(byte_offset, byte_length)`` tuples, where offsets are
    /// relative to the start of the source file. For an image whose bands are
    /// stored separately (planar TIFF, NITF ``IMODE=S``) the list has one range
    /// per band, in band order; otherwise it is the tile's fragments to
    /// concatenate, usually one. :meth:`tile_index` states the band axis
    /// explicitly.
    ///
    /// Returns ``None`` for providers without a backing file (e.g. in-memory
    /// images created with :class:`BufferedImageAssetProvider`).
    ///
    /// :returns: Mapping of tile coordinates to byte range lists, or ``None``.
    /// :rtype: dict[tuple[int, int], list[tuple[int, int]]] | None
    fn tile_byte_ranges<'py>(&self, py: Python<'py>) -> PyResult<Option<Py<PyAny>>> {
        let Some(index) = self.inner.tile_index() else {
            return Ok(None);
        };
        let dict = PyDict::new(py);
        for ((row, col), range_list) in index.legacy_byte_ranges() {
            dict.set_item((row, col), range_list.into_pyobject(py)?)?;
        }
        Ok(Some(dict.into_any().unbind()))
    }

    /// Return opaque codec configuration for independent tile decoding.
    ///
    /// The returned dictionary contains format-specific key-value pairs
    /// needed to decode tiles independently. For JPEG 2000 images this
    /// includes a ``"main_header"`` key whose value is the raw codestream
    /// main header bytes.
    ///
    /// Returns ``None`` if no configuration is needed (e.g. uncompressed
    /// images).
    ///
    /// :returns: Codec parameters, or ``None``.
    /// :rtype: dict[str, bytes] | None
    fn codec_configuration<'py>(&self, py: Python<'py>) -> PyResult<Option<Py<PyAny>>> {
        let Some(config) = self.inner.codec_config().and_then(|c| c.legacy_map()) else {
            return Ok(None);
        };
        let dict = PyDict::new(py);
        for (key, value) in config {
            dict.set_item(key, PyBytes::new(py, &value))?;
        }
        Ok(Some(dict.into_any().unbind()))
    }
}
