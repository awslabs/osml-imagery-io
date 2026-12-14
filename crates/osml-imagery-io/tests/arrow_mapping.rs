//! The published Arrow mapping for `DlTensor`, proven with a test-only reference
//! converter.
//!
//! The crate has no Arrow dependency; an engine that stores pixels in an Arrow column
//! does this conversion itself. The mapping is the `arrow.fixed_shape_tensor` canonical
//! extension type:
//!
//! | field         | value                                                    |
//! |---------------|----------------------------------------------------------|
//! | storage       | `FixedSizeList<T, bands·rows·cols>`, `T` from the dtype  |
//! | `shape`       | `[bands, rows, cols]`                                    |
//! | `dim_names`   | `["band", "y", "x"]`                                     |
//! | `permutation` | absent (the data is already row-major CHW)               |
//!
//! One tile wraps zero-copy: `Buffer::from_custom_allocation` takes the tensor's data
//! pointer, with the `DlTensor` as the allocation's owner. `Complex64` is outside the
//! mapping (Arrow has no complex type), and pad pixels stay sentinel values rather
//! than Arrow nulls.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use arrow_array::types::{
    ArrowPrimitiveType, Float32Type, Float64Type, Int16Type, Int32Type, Int8Type, UInt16Type,
    UInt32Type, UInt8Type,
};
use arrow_array::{Array, ArrayRef, FixedSizeListArray, PrimitiveArray};
use arrow_buffer::{Buffer, ScalarBuffer};
use arrow_schema::extension::{
    ExtensionType, FixedShapeTensor, EXTENSION_TYPE_METADATA_KEY, EXTENSION_TYPE_NAME_KEY,
};
use arrow_schema::{DataType, Field};
use osml_imagery_io::tensor::dlpack::{
    DLDataType, DLDataTypeCode, DLDevice, DLManagedTensorVersioned, DLPackVersion, DLTensor,
};
use osml_imagery_io::{DlTensor, PixelType};

/// The dimension names the mapping assigns to a `[bands, rows, cols]` tensor.
const DIM_NAMES: [&str; 3] = ["band", "y", "x"];

/// Why the reference converter refused a tensor.
#[derive(Debug, PartialEq)]
enum Rejected {
    /// The dtype has no Arrow equivalent (`Complex64`).
    NoArrowType(PixelType),
}

/// The Arrow element type for a pixel type, or `None` outside the mapping.
fn arrow_type(ty: PixelType) -> Option<DataType> {
    Some(match ty {
        PixelType::UInt8 => DataType::UInt8,
        PixelType::UInt16 => DataType::UInt16,
        PixelType::UInt32 => DataType::UInt32,
        PixelType::Int8 => DataType::Int8,
        PixelType::Int16 => DataType::Int16,
        PixelType::Int32 => DataType::Int32,
        PixelType::Float32 => DataType::Float32,
        PixelType::Float64 => DataType::Float64,
        _ => return None,
    })
}

/// Typed values over `buffer`, which holds exactly `len` elements of `A`.
fn values<A: ArrowPrimitiveType>(buffer: Buffer, len: usize) -> ArrayRef {
    // `ScalarBuffer::new` panics on a pointer not aligned to `A::Native`;
    // DlTensor invariant 4 guarantees element alignment.
    Arc::new(PrimitiveArray::<A>::new(
        ScalarBuffer::new(buffer, 0, len),
        None,
    ))
}

/// The reference converter: one tensor becomes a one-row `arrow.fixed_shape_tensor`
/// column, without copying the pixels. The tensor is moved into the Arrow buffer as its
/// owner and released (its deleter runs) when the last Arrow reference drops.
fn tensor_to_arrow(tensor: DlTensor) -> Result<(Field, FixedSizeListArray), Rejected> {
    let pixel_type = tensor
        .pixel_type()
        .expect("every DlTensor dtype is a PixelType");
    let value_type = arrow_type(pixel_type).ok_or(Rejected::NoArrowType(pixel_type))?;
    let shape = tensor.shape();
    let len = tensor.len();
    let bytes = tensor.as_bytes().expect("a CPU tensor");
    let ptr = NonNull::new(bytes.as_ptr().cast_mut()).expect("DlTensor data is non-NULL");
    let byte_len = bytes.len();

    // SAFETY: `ptr..ptr + byte_len` is the tensor's data, which the tensor keeps alive
    // and does not move (it is heap memory owned through `manager_ctx`) for as long as
    // the owner `Arc` lives. The buffer is only read.
    let buffer = unsafe { Buffer::from_custom_allocation(ptr, byte_len, Arc::new(tensor)) };
    let values = match pixel_type {
        PixelType::UInt8 => values::<UInt8Type>(buffer, len),
        PixelType::UInt16 => values::<UInt16Type>(buffer, len),
        PixelType::UInt32 => values::<UInt32Type>(buffer, len),
        PixelType::Int8 => values::<Int8Type>(buffer, len),
        PixelType::Int16 => values::<Int16Type>(buffer, len),
        PixelType::Int32 => values::<Int32Type>(buffer, len),
        PixelType::Float32 => values::<Float32Type>(buffer, len),
        PixelType::Float64 => values::<Float64Type>(buffer, len),
        other => return Err(Rejected::NoArrowType(other)),
    };

    let item = Arc::new(Field::new("item", value_type, false));
    let list = FixedSizeListArray::new(item, len as i32, values, None);
    Ok((tensor_field(list.data_type().clone(), shape), list))
}

/// The column field: `FixedSizeList` storage tagged `arrow.fixed_shape_tensor`.
///
/// The metadata is written here, per the Arrow canonical-extension spec, rather than
/// through arrow-rs's `FixedShapeTensor`: arrow-rs 60 serializes the optional key as
/// `"permutations": null` (the spec's key is `permutation`) and then fails to parse
/// that `null` back.
fn tensor_field(storage: DataType, shape: [usize; 3]) -> Field {
    let metadata = serde_json::json!({ "shape": shape, "dim_names": DIM_NAMES });
    Field::new("pixels", storage, false).with_metadata(HashMap::from([
        (
            EXTENSION_TYPE_NAME_KEY.to_owned(),
            FixedShapeTensor::NAME.to_owned(),
        ),
        (EXTENSION_TYPE_METADATA_KEY.to_owned(), metadata.to_string()),
    ]))
}

/// The values buffer's address inside a converted column.
fn values_ptr(list: &FixedSizeListArray) -> *const u8 {
    list.values().to_data().buffers()[0].as_ptr()
}

/// Asserts the field carries exactly the published `arrow.fixed_shape_tensor` metadata.
fn assert_tensor_field(field: &Field, element: DataType, shape: [usize; 3]) {
    assert_eq!(field.extension_type_name(), Some(FixedShapeTensor::NAME));
    let metadata: serde_json::Value = serde_json::from_str(
        field
            .extension_type_metadata()
            .expect("extension metadata present"),
    )
    .expect("metadata is JSON");
    assert_eq!(
        metadata,
        serde_json::json!({ "shape": shape, "dim_names": DIM_NAMES }),
        "exactly shape and dim_names; no permutation"
    );

    let n = shape.iter().product::<usize>() as i32;
    match field.data_type() {
        DataType::FixedSizeList(item, size) => {
            assert_eq!(*size, n);
            assert_eq!(item.data_type(), &element);
        }
        other => panic!("storage is {other:?}, not FixedSizeList"),
    }

    // An independent reader (arrow-rs) accepts the field, which also checks the
    // storage rule: `FixedSizeList<T, product(shape)>`.
    let parsed: FixedShapeTensor = field.try_extension_type().expect("arrow-rs parses it");
    assert_eq!(parsed.shape(), shape);
    assert_eq!(parsed.value_type(), &element);
    assert_eq!(parsed.dimension_names().unwrap(), DIM_NAMES);
    assert_eq!(parsed.permutations(), None);
}

/// Converts `tensor` and checks no-copy, the field metadata, and the values.
fn assert_wraps<T>(tensor: DlTensor, element: DataType)
where
    T: osml_imagery_io::tensor::Element
        + arrow_buffer::ArrowNativeType
        + PartialEq
        + std::fmt::Debug,
{
    let shape = tensor.shape();
    let expected: Vec<T> = tensor.as_slice::<T>().unwrap().to_vec();
    let data_ptr = tensor.as_bytes().unwrap().as_ptr();

    let (field, list) = tensor_to_arrow(tensor).expect("inside the mapping");

    assert_eq!(values_ptr(&list), data_ptr, "the pixels were copied");
    assert_eq!(list.len(), 1, "one tile is one row");
    assert_eq!(list.value_length() as usize, expected.len());
    assert_eq!(list.null_count(), 0, "pad pixels are not nulls");
    assert_tensor_field(&field, element, shape);

    assert_eq!(typed_values::<T>(&list.value(0)), expected);
}

/// The row's values as `T`, read through the raw values buffer.
fn typed_values<T: arrow_buffer::ArrowNativeType>(row: &ArrayRef) -> Vec<T> {
    let data = row.to_data();
    data.buffer::<T>(0)[..data.len()].to_vec()
}

#[test]
fn every_real_pixel_type_wraps_without_copy() {
    assert_wraps::<u8>(
        DlTensor::from_vec([2, 3, 4], (0..24u8).collect()).unwrap(),
        DataType::UInt8,
    );
    assert_wraps::<u16>(
        DlTensor::from_vec([1, 4, 5], (0..20u16).map(|v| v * 1000).collect()).unwrap(),
        DataType::UInt16,
    );
    assert_wraps::<u32>(
        DlTensor::from_vec([3, 2, 2], (0..12u32).map(|v| v << 20).collect()).unwrap(),
        DataType::UInt32,
    );
    assert_wraps::<i8>(
        DlTensor::from_vec([1, 2, 6], (-6..6i8).collect()).unwrap(),
        DataType::Int8,
    );
    assert_wraps::<i16>(
        DlTensor::from_vec([2, 2, 2], vec![i16::MIN, -1, 0, 1, 2, 3, 4, i16::MAX]).unwrap(),
        DataType::Int16,
    );
    assert_wraps::<i32>(
        DlTensor::from_vec([1, 1, 3], vec![i32::MIN, 0, i32::MAX]).unwrap(),
        DataType::Int32,
    );
    assert_wraps::<f32>(
        DlTensor::from_vec([1, 2, 2], vec![-1.5, 0.0, 0.25, f32::MAX]).unwrap(),
        DataType::Float32,
    );
    assert_wraps::<f64>(
        DlTensor::from_vec([2, 1, 2], vec![1e-300, -2.0, 3.5, 1e300]).unwrap(),
        DataType::Float64,
    );
}

#[test]
fn library_allocated_tensors_wrap_without_copy() {
    // `from_bytes` and `zeros` allocate the 64-byte-aligned buffer the decoders use.
    let pixels: Vec<u8> = (0..2 * 3 * 5 * 2).map(|i| i as u8).collect();
    assert_wraps::<u16>(
        DlTensor::from_bytes([2, 3, 5], PixelType::UInt16, &pixels).unwrap(),
        DataType::UInt16,
    );
    assert_wraps::<f64>(
        DlTensor::zeros([3, 7, 9], PixelType::Float64),
        DataType::Float64,
    );
}

#[test]
fn complex64_is_outside_the_mapping() {
    let tensor = DlTensor::from_vec([1, 2, 2], vec![[1.0f32, -1.0]; 4]).unwrap();
    assert_eq!(
        tensor_to_arrow(tensor).unwrap_err(),
        Rejected::NoArrowType(PixelType::Complex64)
    );
}

// ── Ownership: the DlTensor is the Arrow buffer's owner ──────────────────────────────

static FOREIGN_DELETES: AtomicUsize = AtomicUsize::new(0);

/// A foreign producer's tensor: pixels, shape, and strides in one boxed context.
struct ForeignCtx {
    data: Vec<u16>,
    shape: [i64; 3],
    strides: [i64; 3],
}

unsafe extern "C" fn foreign_deleter(p: *mut DLManagedTensorVersioned) {
    // SAFETY: `p` and its context were leaked from `Box`es in `foreign_tensor`, and the
    // DLPack contract calls the deleter exactly once.
    unsafe {
        let managed = Box::from_raw(p);
        drop(Box::from_raw(managed.manager_ctx.cast::<ForeignCtx>()));
    }
    FOREIGN_DELETES.fetch_add(1, Ordering::SeqCst);
}

/// A compact `[1, rows, cols]` u16 tensor imported from a "foreign" producer.
fn foreign_tensor(rows: usize, cols: usize) -> DlTensor {
    let mut ctx = Box::new(ForeignCtx {
        data: (0..(rows * cols) as u16).collect(),
        shape: [1, rows as i64, cols as i64],
        strides: [(rows * cols) as i64, cols as i64, 1],
    });
    let dl_tensor = DLTensor {
        data: ctx.data.as_mut_ptr().cast::<c_void>(),
        device: DLDevice::CPU,
        ndim: 3,
        dtype: DLDataType::scalar(DLDataTypeCode::UINT, 16),
        shape: ctx.shape.as_mut_ptr(),
        strides: ctx.strides.as_mut_ptr(),
        byte_offset: 0,
    };
    let managed = Box::new(DLManagedTensorVersioned {
        version: DLPackVersion::CURRENT,
        manager_ctx: Box::into_raw(ctx).cast::<c_void>(),
        deleter: Some(foreign_deleter),
        flags: 0,
        dl_tensor,
    });
    // SAFETY: a live, compact managed tensor whose ownership moves to the DlTensor; the
    // deleter is callable from any thread and nothing else touches the memory.
    unsafe { DlTensor::from_raw(NonNull::from(Box::leak(managed))) }.expect("valid import")
}

#[test]
fn arrow_keeps_the_tensor_alive_and_releases_it_once() {
    let tensor = foreign_tensor(6, 7);
    let data_ptr = tensor.as_bytes().unwrap().as_ptr();
    let before = FOREIGN_DELETES.load(Ordering::SeqCst);

    let (_field, list) = tensor_to_arrow(tensor).unwrap();
    assert_eq!(
        values_ptr(&list),
        data_ptr,
        "an aligned compact import is not copied"
    );
    // The DlTensor handle was moved into Arrow; the producer's memory is still live.
    assert_eq!(FOREIGN_DELETES.load(Ordering::SeqCst), before);

    let row = list.value(0);
    let clone = row.clone();
    drop(list);
    assert_eq!(
        FOREIGN_DELETES.load(Ordering::SeqCst),
        before,
        "a slice still refers to it"
    );
    assert_eq!(typed_values::<u16>(&clone), (0..42u16).collect::<Vec<_>>());

    drop((row, clone));
    assert_eq!(
        FOREIGN_DELETES.load(Ordering::SeqCst),
        before + 1,
        "the deleter runs exactly once, after the last Arrow reference"
    );
}

#[test]
fn a_multi_row_column_copies_tiles_into_one_values_buffer() {
    // §4.6: zero-copy is per tile. A column of several tiles needs one contiguous
    // values buffer, so building it copies; the mapping is unchanged.
    let tiles: Vec<DlTensor> = (0..3u8)
        .map(|t| DlTensor::from_vec([1, 2, 2], vec![t, t + 10, t + 20, t + 30]).unwrap())
        .collect();
    let mut all = Vec::new();
    for tile in &tiles {
        all.extend_from_slice(tile.as_slice::<u8>().unwrap());
    }
    let values: ArrayRef = Arc::new(PrimitiveArray::<UInt8Type>::from(all));
    let list = FixedSizeListArray::new(
        Arc::new(Field::new("item", DataType::UInt8, false)),
        4,
        values,
        None,
    );
    let field = tensor_field(list.data_type().clone(), [1, 2, 2]);
    assert_tensor_field(&field, DataType::UInt8, [1, 2, 2]);
    assert_eq!(list.len(), 3);
    for (i, tile) in tiles.iter().enumerate() {
        assert_eq!(
            typed_values::<u8>(&list.value(i)),
            tile.as_slice::<u8>().unwrap()
        );
    }
}

// ── Decoded blocks ───────────────────────────────────────────────────────────────────

#[cfg(feature = "nitf")]
mod decoded {
    use super::*;
    use osml_imagery_io::{open, AssetType, ByteSource, ImageAssetProvider};

    fn first_image(name: &str) -> Arc<dyn ImageAssetProvider> {
        let path = format!("{}/../../data/unit/{name}", env!("CARGO_MANIFEST_DIR"));
        let reader = open(ByteSource::path(path)).expect("open");
        let key = reader.get_asset_keys(Some(AssetType::Image), None)[0].clone();
        reader
            .get_asset(&key)
            .expect("get_asset")
            .into_image()
            .expect("an image asset")
    }

    #[test]
    fn nitf_u8_block_wraps_without_copy() {
        let image = first_image("nitf21-256x256-3band-8bit-nc.ntf");
        let block = image.get_block(0, 0, 0, None).unwrap();
        assert_eq!(block.shape()[0], 3);
        assert_wraps::<u8>(block, DataType::UInt8);
    }

    #[test]
    fn nitf_u16_band_subset_wraps_without_copy() {
        // IMODE S, bands reordered: still one compact [2, rows, cols] tensor.
        let image = first_image("nitf21-20x12-3band-16bit-nc-imode-s.ntf");
        let block = image.get_block(0, 0, 0, Some(&[2, 0])).unwrap();
        assert_eq!(block.shape()[0], 2);
        assert_wraps::<u16>(block, DataType::UInt16);
    }

    #[test]
    fn nitf_complex64_block_is_rejected() {
        let image = first_image("nitf21-8x8-2band-complex64-nc.ntf");
        let block = image.get_block(0, 0, 0, None).unwrap();
        assert_eq!(block.pixel_type(), Some(PixelType::Complex64));
        assert_eq!(
            tensor_to_arrow(block).unwrap_err(),
            Rejected::NoArrowType(PixelType::Complex64)
        );
    }
}
