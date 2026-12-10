//! Crate-internal helpers for building the tensors `get_block` returns.
//!
//! Every `ImageAssetProvider::get_block` returns a [`DlTensor`] holding exactly the
//! block's pixels — `[bands, rows, cols]`, native-endian, compact, writable, on the CPU,
//! with the dtype of the provider's `PixelType`. Decoders allocate that tensor up front
//! ([`DlTensor::for_block`]) and write the final layout step (deinterleave, band
//! selection, endian swap) straight into it. Where a codec hands back a buffer already
//! in final layout, [`DlTensor::block_from_bytes`] copies it into an aligned tensor.

use super::{element_count, invalid, DlTensor, Result};
use crate::types::PixelType;

impl DlTensor {
    /// A zero-filled, 64-byte-aligned tensor for a block of `shape` (`[bands, rows,
    /// cols]`). Unlike [`DlTensor::zeros`], a zero dimension is an `InvalidInput`
    /// error, not a panic.
    pub(crate) fn for_block(shape: [u32; 3], ty: PixelType) -> Result<DlTensor> {
        let shape = usize_shape(shape);
        element_count(shape, ty)?;
        Ok(DlTensor::zeros(shape, ty))
    }

    /// Copies `data` (native-endian `[bands, rows, cols]` bytes of `ty`) into a new
    /// aligned tensor. `InvalidInput` if a dimension is 0 or the length is wrong.
    #[cfg_attr(
        not(any(feature = "jpeg2000", all(feature = "nitf", feature = "jpeg"))),
        allow(dead_code)
    )]
    pub(crate) fn block_from_bytes(shape: [u32; 3], ty: PixelType, data: &[u8]) -> Result<Self> {
        DlTensor::from_bytes(usize_shape(shape), ty, data)
    }

    /// A block tensor filled with one pixel value, given as its native-endian bytes.
    pub(crate) fn filled_block(shape: [u32; 3], ty: PixelType, pixel: &[u8]) -> Result<Self> {
        let mut t = DlTensor::for_block(shape, ty)?;
        if pixel.len() != ty.bytes_per_pixel() {
            return Err(invalid(format!(
                "fill pixel has {} bytes, {ty:?} needs {}",
                pixel.len(),
                ty.bytes_per_pixel()
            )));
        }
        if pixel.iter().any(|&b| b != 0) {
            for chunk in t.as_mut_bytes()?.chunks_exact_mut(pixel.len()) {
                chunk.copy_from_slice(pixel);
            }
        }
        Ok(t)
    }

    /// `[bands, rows, cols]` as `u32`, the provider traits' index type. Block
    /// dimensions always originate as `u32`, so the narrowing is lossless.
    pub(crate) fn block_shape(&self) -> [u32; 3] {
        let [b, r, c] = self.shape();
        [b as u32, r as u32, c as u32]
    }

    /// Test-only: an owned copy of the bytes plus the `u32` shape, the shape `get_block`
    /// returned before it produced tensors.
    #[cfg(test)]
    pub(crate) fn into_test_parts(self) -> (Vec<u8>, [u32; 3]) {
        let bytes = self.as_bytes().expect("CPU tensor").to_vec();
        (bytes, self.block_shape())
    }
}

fn usize_shape(shape: [u32; 3]) -> [usize; 3] {
    shape.map(|d| d as usize)
}

/// Resolves a `get_block` band selection: `None` is every band in order; `Some` must be
/// non-empty with every index below `num_bands`, else `InvalidInput`.
pub(crate) fn resolve_bands(bands: Option<&[u32]>, num_bands: u32) -> Result<Vec<u32>> {
    match bands {
        None => Ok((0..num_bands).collect()),
        Some([]) => Err(invalid("band selection is empty")),
        Some(b) => {
            if let Some(&bad) = b.iter().find(|&&i| i >= num_bands) {
                return Err(invalid(format!(
                    "band index {bad} out of range for {num_bands} bands"
                )));
            }
            Ok(b.to_vec())
        }
    }
}

/// Builds a block tensor from a full-band BSQ buffer of `shape` (`[all_bands, rows,
/// cols]`), selecting `bands` in the requested order: one copy, straight into the
/// aligned tensor.
pub(crate) fn select_bands(
    bsq: &[u8],
    shape: [u32; 3],
    ty: PixelType,
    bands: Option<&[u32]>,
) -> Result<DlTensor> {
    let [num_bands, rows, cols] = shape;
    let band_bytes = rows as usize * cols as usize * ty.bytes_per_pixel();
    let expected = num_bands as usize * band_bytes;
    if bsq.len() != expected {
        return Err(invalid(format!(
            "block buffer has {} bytes, {shape:?} of {ty:?} needs {expected}",
            bsq.len()
        )));
    }
    let selected = resolve_bands(bands, num_bands)?;
    let mut t = DlTensor::for_block([selected.len() as u32, rows, cols], ty)?;
    let out = t.as_mut_bytes()?;
    for (dst, &band) in out.chunks_exact_mut(band_bytes).zip(&selected) {
        let start = band as usize * band_bytes;
        dst.copy_from_slice(&bsq[start..start + band_bytes]);
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_block_rejects_zero_dimension() {
        let err = DlTensor::for_block([1, 0, 4], PixelType::UInt8).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::InvalidInput);
    }

    #[test]
    fn select_bands_reorders_and_is_compact() {
        // 3 bands of 2x2 u16: band b holds value b+1.
        let mut bsq = Vec::new();
        for b in 0..3u16 {
            for _ in 0..4 {
                bsq.extend_from_slice(&(b + 1).to_ne_bytes());
            }
        }
        let t = select_bands(&bsq, [3, 2, 2], PixelType::UInt16, Some(&[2, 0])).unwrap();
        assert_eq!(t.shape(), [2, 2, 2]);
        assert_eq!(t.as_slice::<u16>().unwrap(), &[3, 3, 3, 3, 1, 1, 1, 1]);
        assert!(!t.is_read_only());
        assert_eq!(
            t.as_bytes().unwrap().as_ptr() as usize % super::super::BUFFER_ALIGN,
            0
        );
    }

    #[test]
    fn select_bands_validates_indices_and_length() {
        let bsq = vec![0u8; 8];
        assert!(matches!(
            select_bands(&bsq, [2, 2, 2], PixelType::UInt8, Some(&[2])),
            Err(e) if e.kind() == crate::ErrorKind::InvalidInput
        ));
        assert!(matches!(
            select_bands(&bsq, [2, 2, 2], PixelType::UInt8, Some(&[])),
            Err(e) if e.kind() == crate::ErrorKind::InvalidInput
        ));
        assert!(matches!(
            select_bands(&bsq[..7], [2, 2, 2], PixelType::UInt8, None),
            Err(e) if e.kind() == crate::ErrorKind::InvalidInput
        ));
    }

    #[test]
    fn filled_block_repeats_pixel() {
        let px = 7u16.to_ne_bytes();
        let t = DlTensor::filled_block([1, 2, 3], PixelType::UInt16, &px).unwrap();
        assert_eq!(t.as_slice::<u16>().unwrap(), &[7; 6]);
    }
}
