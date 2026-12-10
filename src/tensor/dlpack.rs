//! DLPack ABI types, transcribed from `dlpack.h` 1.3.
//!
//! These are `#[repr(C)]` mirrors of the structs in `include/dlpack/dlpack.h` of
//! `github.com/dmlc/dlpack`, written in-house so that no third-party DLPack crate appears
//! in this crate's public API. Field order, widths, and constant values match the header
//! exactly; the layout tests at the bottom of this file pin the sizes and offsets.
//!
//! C enums (`DLDeviceType`, `DLDataTypeCode`) are represented as transparent integer
//! newtypes rather than Rust enums: a foreign producer may hand over a value this crate
//! does not know, and a Rust enum holding an undeclared discriminant is undefined
//! behavior.

use std::ffi::c_void;

/// The DLPack major version this crate implements.
pub const DLPACK_MAJOR_VERSION: u32 = 1;
/// The DLPack minor version this crate implements.
pub const DLPACK_MINOR_VERSION: u32 = 3;

/// `DLPACK_FLAG_BITMASK_READ_ONLY`: the consumer must not write to the tensor's memory.
pub const DLPACK_FLAG_BITMASK_READ_ONLY: u64 = 1 << 0;
/// `DLPACK_FLAG_BITMASK_IS_COPIED`: the producer copied the data solely for this
/// consumer, so it aliases nothing else.
pub const DLPACK_FLAG_BITMASK_IS_COPIED: u64 = 1 << 1;
/// `DLPACK_FLAG_BITMASK_IS_SUBBYTE_TYPE_PADDED`: sub-byte elements are padded to whole
/// bytes. No dtype this crate supports is sub-byte.
pub const DLPACK_FLAG_BITMASK_IS_SUBBYTE_TYPE_PADDED: u64 = 1 << 2;

/// `DLPackVersion`: the ABI version a managed tensor was produced against.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DLPackVersion {
    pub major: u32,
    pub minor: u32,
}

impl DLPackVersion {
    /// The version this crate implements (1.3).
    pub const CURRENT: DLPackVersion = DLPackVersion {
        major: DLPACK_MAJOR_VERSION,
        minor: DLPACK_MINOR_VERSION,
    };
}

/// `DLDeviceType`: where a tensor's memory lives. An `int32_t` in the C ABI.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DLDeviceType(pub i32);

impl DLDeviceType {
    pub const CPU: DLDeviceType = DLDeviceType(1);
    pub const CUDA: DLDeviceType = DLDeviceType(2);
    pub const CUDA_HOST: DLDeviceType = DLDeviceType(3);
    pub const OPENCL: DLDeviceType = DLDeviceType(4);
    pub const VULKAN: DLDeviceType = DLDeviceType(7);
    pub const METAL: DLDeviceType = DLDeviceType(8);
    pub const VPI: DLDeviceType = DLDeviceType(9);
    pub const ROCM: DLDeviceType = DLDeviceType(10);
    pub const ROCM_HOST: DLDeviceType = DLDeviceType(11);
    pub const EXT_DEV: DLDeviceType = DLDeviceType(12);
    pub const CUDA_MANAGED: DLDeviceType = DLDeviceType(13);
    pub const ONE_API: DLDeviceType = DLDeviceType(14);
    pub const WEBGPU: DLDeviceType = DLDeviceType(15);
    pub const HEXAGON: DLDeviceType = DLDeviceType(16);
    pub const MAIA: DLDeviceType = DLDeviceType(17);
    pub const TRN: DLDeviceType = DLDeviceType(18);
}

/// `DLDevice`: a device type plus an ordinal on that device type.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DLDevice {
    pub device_type: DLDeviceType,
    pub device_id: i32,
}

impl DLDevice {
    /// Host memory, `(kDLCPU, 0)`.
    pub const CPU: DLDevice = DLDevice {
        device_type: DLDeviceType::CPU,
        device_id: 0,
    };
}

/// `DLDataTypeCode`: the type family of an element. A `uint8_t` in `DLDataType.code`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DLDataTypeCode(pub u8);

impl DLDataTypeCode {
    pub const INT: DLDataTypeCode = DLDataTypeCode(0);
    pub const UINT: DLDataTypeCode = DLDataTypeCode(1);
    pub const FLOAT: DLDataTypeCode = DLDataTypeCode(2);
    pub const OPAQUE_HANDLE: DLDataTypeCode = DLDataTypeCode(3);
    pub const BFLOAT: DLDataTypeCode = DLDataTypeCode(4);
    pub const COMPLEX: DLDataTypeCode = DLDataTypeCode(5);
    pub const BOOL: DLDataTypeCode = DLDataTypeCode(6);
}

/// `DLDataType`: element type as `(code, bits, lanes)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DLDataType {
    pub code: DLDataTypeCode,
    pub bits: u8,
    pub lanes: u16,
}

impl DLDataType {
    /// A scalar (`lanes = 1`) dtype.
    pub const fn scalar(code: DLDataTypeCode, bits: u8) -> DLDataType {
        DLDataType {
            code,
            bits,
            lanes: 1,
        }
    }
}

/// `DLTensor`: the non-owning tensor description.
///
/// `shape` and `strides` point at `ndim` elements each; `strides` is counted in elements
/// and, since DLPack 1.2, must be populated. The first element is at
/// `data + byte_offset`.
#[repr(C)]
#[derive(Debug)]
pub struct DLTensor {
    pub data: *mut c_void,
    pub device: DLDevice,
    pub ndim: i32,
    pub dtype: DLDataType,
    pub shape: *mut i64,
    pub strides: *mut i64,
    pub byte_offset: u64,
}

/// `DLManagedTensor`: the legacy (unversioned) managed tensor.
#[repr(C)]
#[derive(Debug)]
pub struct DLManagedTensor {
    pub dl_tensor: DLTensor,
    pub manager_ctx: *mut c_void,
    pub deleter: Option<unsafe extern "C" fn(*mut DLManagedTensor)>,
}

/// `DLManagedTensorVersioned`: the versioned managed tensor (DLPack ≥ 1.0).
#[repr(C)]
#[derive(Debug)]
pub struct DLManagedTensorVersioned {
    pub version: DLPackVersion,
    pub manager_ctx: *mut c_void,
    pub deleter: Option<unsafe extern "C" fn(*mut DLManagedTensorVersioned)>,
    pub flags: u64,
    pub dl_tensor: DLTensor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn small_struct_layouts_match_header() {
        assert_eq!(size_of::<DLPackVersion>(), 8);
        assert_eq!(size_of::<DLDevice>(), 8);
        assert_eq!(size_of::<DLDataType>(), 4);
        assert_eq!(offset_of!(DLDataType, bits), 1);
        assert_eq!(offset_of!(DLDataType, lanes), 2);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn tensor_layouts_match_header_on_64_bit() {
        // void* data; DLDevice device; int32_t ndim; DLDataType dtype;
        // int64_t* shape; int64_t* strides; uint64_t byte_offset;
        assert_eq!(offset_of!(DLTensor, device), 8);
        assert_eq!(offset_of!(DLTensor, ndim), 16);
        assert_eq!(offset_of!(DLTensor, dtype), 20);
        assert_eq!(offset_of!(DLTensor, shape), 24);
        assert_eq!(offset_of!(DLTensor, strides), 32);
        assert_eq!(offset_of!(DLTensor, byte_offset), 40);
        assert_eq!(size_of::<DLTensor>(), 48);

        assert_eq!(offset_of!(DLManagedTensor, manager_ctx), 48);
        assert_eq!(offset_of!(DLManagedTensor, deleter), 56);
        assert_eq!(size_of::<DLManagedTensor>(), 64);

        assert_eq!(offset_of!(DLManagedTensorVersioned, manager_ctx), 8);
        assert_eq!(offset_of!(DLManagedTensorVersioned, deleter), 16);
        assert_eq!(offset_of!(DLManagedTensorVersioned, flags), 24);
        assert_eq!(offset_of!(DLManagedTensorVersioned, dl_tensor), 32);
        assert_eq!(size_of::<DLManagedTensorVersioned>(), 80);
    }

    #[test]
    fn nullable_deleter_is_pointer_sized() {
        assert_eq!(
            size_of::<Option<unsafe extern "C" fn(*mut DLManagedTensor)>>(),
            size_of::<*mut c_void>()
        );
    }
}
