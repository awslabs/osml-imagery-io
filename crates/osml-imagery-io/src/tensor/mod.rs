//! `DlTensor`: the library's pixel exchange handle, and the DLPack ABI types under it.
//!
//! A [`DlTensor`] owns exactly one DLPack managed tensor
//! ([`DLManagedTensorVersioned`]). In C++ terms it is a
//! `std::unique_ptr<DLManagedTensorVersioned, CallDeleter>` with `std::span`-style
//! accessors: it is not `Clone`, so `&mut DlTensor` is exclusive access, and dropping it
//! calls the tensor's deleter exactly once. Read-only sharing is `Arc<DlTensor>`; copies
//! are always explicit ([`DlTensor::to_owned`]).
//!
//! # Invariants
//!
//! Every `DlTensor`, whoever produced it, satisfies:
//!
//! 1. **Rank 3**, `[bands, rows, cols]` (CHW); a single band is `[1, rows, cols]`.
//! 2. **Every dimension ≥ 1**, so the data pointer is non-NULL.
//! 3. **Compact row-major strides** `[rows·cols, cols, 1]`, populated as DLPack ≥ 1.2
//!    requires. Accessors honor `byte_offset`.
//! 4. **Element alignment.** The data pointer (after `byte_offset`) is aligned for the
//!    element type, so typed slices are always sound. Buffers the library allocates are
//!    64-byte aligned ([`BUFFER_ALIGN`]).
//!
//! Library-built tensors hold these by construction. Foreign tensors become `DlTensor`s
//! only through [`DlTensor::from_raw`] / [`DlTensor::from_raw_legacy`], which validate
//! them and, for CPU tensors, normalize a non-compact or misaligned buffer with one copy.
//!
//! # Converting to other array types
//!
//! The layout guarantee makes conversion a one-liner, e.g. for `ndarray`:
//!
//! ```
//! # use osml_imagery_io::DlTensor;
//! # let t = DlTensor::from_vec([2, 3, 4], (0..24u16).collect())?;
//! let s = t.shape();
//! let view = ndarray::ArrayView3::from_shape((s[0], s[1], s[2]), t.as_slice::<u16>()?)?;
//! assert_eq!(view[[1, 2, 3]], 23);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod block;
pub mod dlpack;

pub(crate) use block::{resolve_bands, select_bands};

use std::alloc::{self, Layout};
use std::ffi::c_void;
use std::fmt;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};

use crate::error::CodecError;
use crate::types::PixelType;
use dlpack::{
    DLDataType, DLDataTypeCode, DLDevice, DLDeviceType, DLManagedTensor, DLManagedTensorVersioned,
    DLPackVersion, DLTensor, DLPACK_FLAG_BITMASK_IS_COPIED, DLPACK_FLAG_BITMASK_READ_ONLY,
};

type Result<T> = crate::Result<T>;

/// Alignment, in bytes, of every pixel buffer the library allocates (Arrow's
/// recommended alignment, and AVX-512's).
pub const BUFFER_ALIGN: usize = 64;

const RANK: usize = 3;

mod sealed {
    pub trait Sealed {}
}

/// A pixel element type a [`DlTensor`] can be viewed as.
///
/// Sealed: implemented for `u8`, `u16`, `u32`, `i8`, `i16`, `i32`, `f32`, `f64`, and
/// `[f32; 2]` (`Complex64`, real then imaginary). `num_complex::Complex32` is
/// `#[repr(C)]` with the same layout as `[f32; 2]`, so a `&[[f32; 2]]` can be cast to it.
pub trait Element: sealed::Sealed + Copy + Send + Sync + 'static {
    /// The DLPack dtype of this element type.
    const DTYPE: DLDataType;
}

macro_rules! impl_element {
    ($($t:ty => $code:ident, $bits:expr;)*) => {$(
        impl sealed::Sealed for $t {}
        impl Element for $t {
            const DTYPE: DLDataType = DLDataType::scalar(DLDataTypeCode::$code, $bits);
        }
    )*};
}

impl_element! {
    u8 => UINT, 8;
    u16 => UINT, 16;
    u32 => UINT, 32;
    i8 => INT, 8;
    i16 => INT, 16;
    i32 => INT, 32;
    f32 => FLOAT, 32;
    f64 => FLOAT, 64;
    [f32; 2] => COMPLEX, 64;
}

/// A library-owned handle to one DLPack managed tensor. See the [module docs](self).
///
/// Blocks and windows come back as `DlTensor`s; build one to write pixels with
/// [`from_vec`](Self::from_vec) (no copy), [`from_bytes`](Self::from_bytes), or
/// [`zeros`](Self::zeros).
///
/// ```
/// use osml_imagery_io::{DlTensor, PixelType};
///
/// // Two bands of 2×3 pixels, band-major: [bands, rows, cols].
/// let mut t = DlTensor::from_vec([2, 2, 3], vec![0u16, 1, 2, 3, 4, 5, 10, 11, 12, 13, 14, 15])?;
/// assert_eq!(t.shape(), [2, 2, 3]);
/// assert_eq!(t.pixel_type(), Some(PixelType::UInt16));
///
/// // Pixel (band 1, row 1, col 2) of a compact tensor.
/// let [_, rows, cols] = t.shape();
/// t.as_mut_slice::<u16>()?[(rows + 1) * cols + 2] += 100;
/// assert_eq!(t.as_slice::<u16>()?[(rows + 1) * cols + 2], 115);
///
/// // The element type is checked against the dtype.
/// assert!(t.as_slice::<u8>().is_err());
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
///
/// [`into_raw`](Self::into_raw) and [`from_raw`](Self::from_raw) hand the tensor
/// across the DLPack C ABI without copying:
///
/// ```
/// # use osml_imagery_io::DlTensor;
/// let t = DlTensor::from_vec([1, 2, 2], vec![1.0f32, 2.0, 3.0, 4.0])?;
/// let raw = t.into_raw(); // a C consumer now owns it, and must call its deleter
///
/// // SAFETY: `raw` came from `into_raw` and nothing else uses it.
/// let back = unsafe { DlTensor::from_raw(raw) }?;
/// assert_eq!(back.as_slice::<f32>()?, [1.0, 2.0, 3.0, 4.0]);
/// assert!(!back.is_copied()); // compact and aligned, so not copied on import
/// # Ok::<(), osml_imagery_io::Error>(())
/// ```
pub struct DlTensor {
    managed: NonNull<DLManagedTensorVersioned>,
    shape: [usize; RANK],
    pixel_type: PixelType,
}

// SAFETY: Library-built tensors own their buffer outright. For imported tensors,
// `from_raw`'s safety contract requires the deleter to be callable from any thread and
// the producer not to mutate the memory while the `DlTensor` lives. Mutation through
// `&mut self` is exclusive because `DlTensor` is not `Clone`.
unsafe impl Send for DlTensor {}
unsafe impl Sync for DlTensor {}

impl DlTensor {
    // ── Construction (CPU) ───────────────────────────────────────────────────────

    /// Wraps `data` as a `[bands, rows, cols]` tensor without copying; the tensor keeps
    /// the `Vec`'s allocation.
    ///
    /// Returns `InvalidInput` if a dimension is 0 or `data.len()` is not the product of
    /// `shape`.
    pub fn from_vec<T: Element>(shape: [usize; 3], data: Vec<T>) -> Result<Self> {
        let pixel_type = pixel_type_of(T::DTYPE);
        let count = element_count(shape, pixel_type)?;
        if data.len() != count {
            return Err(invalid(format!(
                "data has {} elements, shape {shape:?} needs {count}",
                data.len()
            )));
        }
        let data_ptr = data.as_ptr().cast_mut().cast::<u8>();
        Ok(build_library_tensor(
            shape,
            pixel_type,
            data_ptr,
            Storage::Owner(Box::new(data)),
            0,
        ))
    }

    /// Copies `data` (native-endian bytes of `ty`) into a new 64-byte-aligned buffer.
    ///
    /// Returns `InvalidInput` if a dimension is 0 or `data` is not exactly
    /// `product(shape) × ty.bytes_per_pixel()` bytes.
    pub fn from_bytes(shape: [usize; 3], ty: PixelType, data: impl AsRef<[u8]>) -> Result<Self> {
        let data = data.as_ref();
        let byte_len = element_count(shape, ty)? * ty.bytes_per_pixel();
        if data.len() != byte_len {
            return Err(invalid(format!(
                "data has {} bytes, shape {shape:?} of {ty:?} needs {byte_len}",
                data.len()
            )));
        }
        let storage = AlignedBuffer::new(byte_len, false);
        // SAFETY: `storage` is a fresh, exclusive allocation of `byte_len` bytes.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), storage.ptr.as_ptr(), byte_len) };
        Ok(build_library_tensor(
            shape,
            ty,
            storage.ptr.as_ptr(),
            Storage::Aligned(storage),
            0,
        ))
    }

    /// A zero-filled tensor in a new 64-byte-aligned buffer.
    ///
    /// # Panics
    ///
    /// If a dimension is 0 or the buffer size overflows `isize`.
    pub fn zeros(shape: [usize; 3], ty: PixelType) -> Self {
        let byte_len = match element_count(shape, ty) {
            Ok(n) => n * ty.bytes_per_pixel(),
            Err(e) => panic!("DlTensor::zeros: {e}"),
        };
        let storage = AlignedBuffer::new(byte_len, true);
        build_library_tensor(
            shape,
            ty,
            storage.ptr.as_ptr(),
            Storage::Aligned(storage),
            0,
        )
    }

    /// An explicit copy into a new, writable, 64-byte-aligned CPU buffer.
    ///
    /// # Panics
    ///
    /// If the tensor is not on the CPU; copying device memory needs that device's runtime.
    pub fn to_owned(&self) -> DlTensor {
        let bytes = match self.as_bytes() {
            Ok(b) => b,
            Err(e) => panic!("DlTensor::to_owned: {e}"),
        };
        let storage = AlignedBuffer::new(bytes.len(), false);
        // SAFETY: `storage` is a fresh, exclusive allocation of `bytes.len()` bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), storage.ptr.as_ptr(), bytes.len()) };
        build_library_tensor(
            self.shape,
            self.pixel_type,
            storage.ptr.as_ptr(),
            Storage::Aligned(storage),
            0,
        )
    }

    // ── Description ──────────────────────────────────────────────────────────────

    /// `[bands, rows, cols]`.
    pub fn shape(&self) -> [usize; 3] {
        self.shape
    }

    /// The DLPack dtype.
    pub fn dtype(&self) -> DLDataType {
        self.dl_tensor().dtype
    }

    /// The `PixelType` matching [`dtype`](Self::dtype), or `None` for a dtype with no
    /// `PixelType`. (Every dtype accepted today has one.)
    pub fn pixel_type(&self) -> Option<PixelType> {
        Some(self.pixel_type)
    }

    /// Where the tensor's memory lives.
    pub fn device(&self) -> DLDevice {
        self.dl_tensor().device
    }

    /// Whether `DLPACK_FLAG_BITMASK_READ_ONLY` is set; if so the mutable accessors fail.
    pub fn is_read_only(&self) -> bool {
        self.flags() & DLPACK_FLAG_BITMASK_READ_ONLY != 0
    }

    /// Whether `DLPACK_FLAG_BITMASK_IS_COPIED` is set: the buffer is a copy made solely
    /// for this consumer (by the producer, or by import normalization), so it aliases no
    /// memory anyone else holds.
    pub fn is_copied(&self) -> bool {
        self.flags() & DLPACK_FLAG_BITMASK_IS_COPIED != 0
    }

    /// First element's address, for handing the buffer to a foreign array type that
    /// borrows it (the Python binding's numpy view). Writing through it is sound only
    /// when the tensor is on the CPU and not read-only, and only while no Rust borrow of
    /// the data is live.
    ///
    /// **Not part of the semver-stable API.**
    #[doc(hidden)]
    pub fn raw_data_ptr(&self) -> *mut u8 {
        self.data_ptr()
    }

    /// Number of elements, `bands × rows × cols`. Never 0 (invariant 2).
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.shape.iter().product()
    }

    // ── Data (CPU only) ──────────────────────────────────────────────────────────

    /// The tensor's bytes, native-endian, in `[bands, rows, cols]` order.
    ///
    /// Returns `InvalidInput` if the tensor is not on the CPU.
    pub fn as_bytes(&self) -> Result<&[u8]> {
        self.require_cpu()?;
        // SAFETY: CPU tensor; the invariants guarantee `byte_len` valid bytes at
        // `data_ptr`, which live (and, per `from_raw`'s contract, are not mutated by the
        // producer) as long as `self`.
        Ok(unsafe { std::slice::from_raw_parts(self.data_ptr(), self.byte_len()) })
    }

    /// The tensor's bytes, mutably.
    ///
    /// Returns `InvalidInput` if the tensor is not on the CPU or is read-only.
    pub fn as_mut_bytes(&mut self) -> Result<&mut [u8]> {
        self.require_writable_cpu()?;
        // SAFETY: as `as_bytes`, and `&mut self` is exclusive (not `Clone`); the
        // READ_ONLY flag is clear, so the producer permits writes.
        Ok(unsafe { std::slice::from_raw_parts_mut(self.data_ptr(), self.byte_len()) })
    }

    /// The tensor's elements as `T`.
    ///
    /// Returns `InvalidInput` if `T` does not match the dtype or the tensor is not on
    /// the CPU. Never fails on alignment (invariant 4).
    pub fn as_slice<T: Element>(&self) -> Result<&[T]> {
        self.require_dtype::<T>()?;
        self.require_cpu()?;
        let p = self.data_ptr().cast::<T>();
        debug_assert!(p.is_aligned());
        // SAFETY: as `as_bytes`; the dtype matches `T` and invariant 4 aligns `p` for `T`.
        Ok(unsafe { std::slice::from_raw_parts(p, self.len()) })
    }

    /// The tensor's elements as `T`, mutably.
    ///
    /// Returns `InvalidInput` if `T` does not match the dtype, the tensor is not on the
    /// CPU, or it is read-only.
    pub fn as_mut_slice<T: Element>(&mut self) -> Result<&mut [T]> {
        self.require_dtype::<T>()?;
        self.require_writable_cpu()?;
        let p = self.data_ptr().cast::<T>();
        debug_assert!(p.is_aligned());
        // SAFETY: as `as_mut_bytes` and `as_slice`.
        Ok(unsafe { std::slice::from_raw_parts_mut(p, self.len()) })
    }

    // ── Raw ownership transfer ───────────────────────────────────────────────────

    /// Gives up ownership to a C consumer, which must eventually call the tensor's
    /// `deleter` (if non-NULL) exactly once. Allocates nothing.
    pub fn into_raw(self) -> NonNull<DLManagedTensorVersioned> {
        ManuallyDrop::new(self).managed
    }

    /// Takes ownership of a versioned DLPack managed tensor, validating it.
    ///
    /// Validation, in order: a major version other than 1 is `Unsupported`; rank other
    /// than 3, a zero or negative dimension, or NULL data is `InvalidInput`; a dtype with
    /// no `PixelType` is `Unsupported`. A CPU tensor with non-compact strides or a data
    /// pointer not aligned for its element type is copied once into a compact,
    /// 64-byte-aligned buffer (the copy keeps `READ_ONLY` and sets `IS_COPIED`); a
    /// non-CPU tensor must already be compact and aligned, else `InvalidInput`.
    /// Ownership passes to this call whether it succeeds or not: on every failure, and
    /// after a normalization copy, the tensor's deleter has been called once.
    ///
    /// # Safety
    ///
    /// - `p` points to a live `DLManagedTensorVersioned` whose ownership the caller
    ///   transfers; the caller must not use or delete it afterwards.
    /// - If the major version is 1, its fields describe memory valid for the described
    ///   shape, strides, dtype, and device for as long as the tensor lives.
    /// - Its deleter is safe to call from any thread.
    /// - The producer does not mutate the memory while the returned `DlTensor` lives,
    ///   and, unless `READ_ONLY` is set, permits the consumer to write it.
    pub unsafe fn from_raw(p: NonNull<DLManagedTensorVersioned>) -> Result<DlTensor> {
        import(Foreign::Versioned(p))
    }

    /// Takes ownership of a legacy (unversioned) `DLManagedTensor`, validating it as
    /// [`from_raw`](Self::from_raw) does (minus the version check). The result owns a
    /// library-allocated versioned shim whose deleter calls the legacy deleter, so
    /// [`into_raw`](Self::into_raw) always yields a versioned tensor.
    ///
    /// # Safety
    ///
    /// As [`from_raw`](Self::from_raw), for a `DLManagedTensor`.
    pub unsafe fn from_raw_legacy(p: NonNull<DLManagedTensor>) -> Result<DlTensor> {
        import(Foreign::Legacy(p))
    }

    // ── Internals ────────────────────────────────────────────────────────────────

    fn managed_ref(&self) -> &DLManagedTensorVersioned {
        // SAFETY: `managed` is live and owned for as long as `self`.
        unsafe { self.managed.as_ref() }
    }

    fn dl_tensor(&self) -> &DLTensor {
        &self.managed_ref().dl_tensor
    }

    fn flags(&self) -> u64 {
        self.managed_ref().flags
    }

    /// First element, `data + byte_offset` (validated to fit `usize` at construction).
    fn data_ptr(&self) -> *mut u8 {
        let t = self.dl_tensor();
        t.data.cast::<u8>().wrapping_add(t.byte_offset as usize)
    }

    fn byte_len(&self) -> usize {
        self.len() * self.pixel_type.bytes_per_pixel()
    }

    fn require_cpu(&self) -> Result<()> {
        let d = self.device();
        if d.device_type == DLDeviceType::CPU {
            Ok(())
        } else {
            Err(invalid(format!(
                "tensor is on device (type {}, id {}), not the CPU",
                d.device_type.0, d.device_id
            )))
        }
    }

    fn require_writable_cpu(&self) -> Result<()> {
        self.require_cpu()?;
        if self.is_read_only() {
            Err(invalid(
                "tensor is read-only; use to_owned() for a writable copy",
            ))
        } else {
            Ok(())
        }
    }

    fn require_dtype<T: Element>(&self) -> Result<()> {
        if self.dtype() == T::DTYPE {
            Ok(())
        } else {
            Err(invalid(format!(
                "tensor dtype is {:?}, requested element type {}",
                self.pixel_type,
                std::any::type_name::<T>()
            )))
        }
    }
}

impl Drop for DlTensor {
    fn drop(&mut self) {
        let p = self.managed.as_ptr();
        // SAFETY: `self` owns `p`; the deleter is called once, here, and never again.
        unsafe {
            if let Some(deleter) = (*p).deleter {
                deleter(p);
            }
        }
    }
}

impl fmt::Debug for DlTensor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DlTensor")
            .field("shape", &self.shape)
            .field("pixel_type", &self.pixel_type)
            .field("device", &self.device())
            .field("read_only", &self.is_read_only())
            .finish()
    }
}

// ── Library-built tensors ───────────────────────────────────────────────────────────

/// Heap block behind every library-built tensor. `managed` is the first field of a
/// `#[repr(C)]` struct, so a pointer to it is a pointer to the block; `shape` and
/// `strides` are what `managed.dl_tensor` points at.
#[repr(C)]
struct LibraryTensor {
    managed: DLManagedTensorVersioned,
    shape: [i64; RANK],
    strides: [i64; RANK],
    _storage: Storage,
}

/// Keeps a library tensor's pixel buffer alive; never read, only dropped.
#[allow(dead_code)]
enum Storage {
    /// A 64-byte-aligned allocation made by the library.
    Aligned(AlignedBuffer),
    /// A caller's buffer kept alive as-is (`from_vec`'s `Vec<T>`).
    Owner(Box<dyn Send + Sync>),
}

struct AlignedBuffer {
    ptr: NonNull<u8>,
    layout: Layout,
}

impl AlignedBuffer {
    /// `len > 0` bytes aligned to [`BUFFER_ALIGN`]; `len ≤ isize::MAX` is checked by
    /// `element_count`.
    fn new(len: usize, zeroed: bool) -> Self {
        debug_assert!(len > 0);
        let layout = Layout::from_size_align(len, BUFFER_ALIGN)
            .expect("buffer size validated by element_count");
        // SAFETY: `layout` has non-zero size.
        let raw = unsafe {
            if zeroed {
                alloc::alloc_zeroed(layout)
            } else {
                alloc::alloc(layout)
            }
        };
        match NonNull::new(raw) {
            Some(ptr) => AlignedBuffer { ptr, layout },
            None => alloc::handle_alloc_error(layout),
        }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout.
        unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

unsafe extern "C" fn library_tensor_deleter(p: *mut DLManagedTensorVersioned) {
    if !p.is_null() {
        // SAFETY: library tensors are created by `build_library_tensor` from a
        // `Box<LibraryTensor>` whose first field is `managed`.
        drop(unsafe { Box::from_raw(p.cast::<LibraryTensor>()) });
    }
}

/// Assembles a library tensor around `data` (which `storage` keeps alive). The caller
/// has validated `shape` with `element_count` and sized the buffer to match.
fn build_library_tensor(
    shape: [usize; RANK],
    ty: PixelType,
    data: *mut u8,
    storage: Storage,
    flags: u64,
) -> DlTensor {
    debug_assert_eq!(data as usize % ty.element_align(), 0);
    let raw = Box::into_raw(Box::new(LibraryTensor {
        managed: DLManagedTensorVersioned {
            version: DLPackVersion::CURRENT,
            manager_ctx: ptr::null_mut(),
            deleter: Some(library_tensor_deleter),
            flags,
            dl_tensor: DLTensor {
                data: data.cast::<c_void>(),
                device: DLDevice::CPU,
                ndim: RANK as i32,
                dtype: ty.to_dl_dtype(),
                shape: ptr::null_mut(),
                strides: ptr::null_mut(),
                byte_offset: 0,
            },
        },
        shape: shape.map(dim_i64),
        strides: compact_strides(shape),
        _storage: storage,
    }));
    // SAFETY: `raw` is a fresh, exclusive heap block; the shape/strides pointers it
    // stores point into the same block, which never moves until the deleter frees it.
    unsafe {
        (*raw).managed.manager_ctx = raw.cast::<c_void>();
        (*raw).managed.dl_tensor.shape = ptr::addr_of_mut!((*raw).shape).cast::<i64>();
        (*raw).managed.dl_tensor.strides = ptr::addr_of_mut!((*raw).strides).cast::<i64>();
        DlTensor {
            managed: NonNull::new_unchecked(ptr::addr_of_mut!((*raw).managed)),
            shape,
            pixel_type: ty,
        }
    }
}

// ── Import ──────────────────────────────────────────────────────────────────────────

/// A foreign managed tensor owned by the import path: dropping it calls its deleter.
enum Foreign {
    Versioned(NonNull<DLManagedTensorVersioned>),
    Legacy(NonNull<DLManagedTensor>),
}

impl Foreign {
    fn version(&self) -> Option<DLPackVersion> {
        match self {
            // SAFETY (both arms): the pointer is live while `self` owns it.
            Foreign::Versioned(p) => Some(unsafe { p.as_ref() }.version),
            Foreign::Legacy(_) => None,
        }
    }

    fn dl_tensor(&self) -> &DLTensor {
        match self {
            Foreign::Versioned(p) => &unsafe { p.as_ref() }.dl_tensor,
            Foreign::Legacy(p) => &unsafe { p.as_ref() }.dl_tensor,
        }
    }

    fn flags(&self) -> u64 {
        match self {
            Foreign::Versioned(p) => unsafe { p.as_ref() }.flags,
            Foreign::Legacy(_) => 0,
        }
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        // SAFETY: `self` owns the tensor; its deleter is called once, here.
        unsafe {
            match *self {
                Foreign::Versioned(p) => {
                    if let Some(d) = (*p.as_ptr()).deleter {
                        d(p.as_ptr());
                    }
                }
                Foreign::Legacy(p) => {
                    if let Some(d) = (*p.as_ptr()).deleter {
                        d(p.as_ptr());
                    }
                }
            }
        }
    }
}

/// A library-allocated versioned tensor wrapping a foreign one whose own `DLTensor`
/// cannot be handed out as-is: a legacy tensor, or a compact one whose strides are NULL
/// (DLPack < 1.2) or non-canonical on a unit dimension. Its deleter releases the foreign
/// tensor, then frees the shim.
#[repr(C)]
struct ImportShim {
    managed: DLManagedTensorVersioned,
    shape: [i64; RANK],
    strides: [i64; RANK],
    _foreign: Foreign,
}

unsafe extern "C" fn import_shim_deleter(p: *mut DLManagedTensorVersioned) {
    if !p.is_null() {
        // SAFETY: shims are created by `wrap_in_shim` from a `Box<ImportShim>` whose
        // first field is `managed`; dropping it drops `_foreign`, calling its deleter.
        drop(unsafe { Box::from_raw(p.cast::<ImportShim>()) });
    }
}

fn wrap_in_shim(foreign: Foreign, shape: [usize; RANK], ty: PixelType) -> DlTensor {
    let t = foreign.dl_tensor();
    let managed = DLManagedTensorVersioned {
        version: DLPackVersion::CURRENT,
        manager_ctx: ptr::null_mut(),
        deleter: Some(import_shim_deleter),
        flags: foreign.flags(),
        dl_tensor: DLTensor {
            data: t.data,
            device: t.device,
            ndim: RANK as i32,
            dtype: t.dtype,
            shape: ptr::null_mut(),
            strides: ptr::null_mut(),
            byte_offset: t.byte_offset,
        },
    };
    let raw = Box::into_raw(Box::new(ImportShim {
        managed,
        shape: shape.map(dim_i64),
        strides: compact_strides(shape),
        _foreign: foreign,
    }));
    // SAFETY: as in `build_library_tensor`.
    unsafe {
        (*raw).managed.manager_ctx = raw.cast::<c_void>();
        (*raw).managed.dl_tensor.shape = ptr::addr_of_mut!((*raw).shape).cast::<i64>();
        (*raw).managed.dl_tensor.strides = ptr::addr_of_mut!((*raw).strides).cast::<i64>();
        DlTensor {
            managed: NonNull::new_unchecked(ptr::addr_of_mut!((*raw).managed)),
            shape,
            pixel_type: ty,
        }
    }
}

/// How a foreign tensor's strides relate to the canonical compact strides.
enum StrideLayout {
    /// Populated and exactly `[rows·cols, cols, 1]`.
    Canonical,
    /// Compact memory, but strides NULL or differing on a unit dimension.
    CompactNeedsShim,
    /// Not compact: needs a copy (CPU) or is rejected (other devices).
    Strided([i64; RANK]),
}

/// The §4.3 *Import* validation pipeline. `foreign` is owned here: every early return
/// drops it, calling its deleter once.
///
/// # Safety
///
/// As [`DlTensor::from_raw`].
unsafe fn import(foreign: Foreign) -> Result<DlTensor> {
    // 1. Version.
    if let Some(v) = foreign.version() {
        if v.major != dlpack::DLPACK_MAJOR_VERSION {
            return Err(CodecError::Unsupported(format!(
                "DLPack major version {}.{} (this library implements {}.x)",
                v.major,
                v.minor,
                dlpack::DLPACK_MAJOR_VERSION
            ))
            .into());
        }
    }

    let t = foreign.dl_tensor();

    // 2. Rank 3, every dimension ≥ 1.
    if t.ndim != RANK as i32 {
        return Err(invalid(format!(
            "tensor has rank {}, expected 3 ([bands, rows, cols])",
            t.ndim
        )));
    }
    if t.shape.is_null() {
        return Err(invalid("tensor shape pointer is NULL"));
    }
    // SAFETY: `ndim == 3` and the caller vouches for `shape`.
    let raw_shape: [i64; RANK] = unsafe { ptr::read_unaligned(t.shape.cast::<[i64; RANK]>()) };
    let mut shape = [0usize; RANK];
    for (dst, &d) in shape.iter_mut().zip(&raw_shape) {
        *dst = match usize::try_from(d) {
            Ok(n) if n >= 1 => n,
            _ => {
                return Err(invalid(format!(
                    "tensor shape {raw_shape:?} has a dimension < 1"
                )))
            }
        };
    }

    // 3. Dtype.
    let ty = PixelType::try_from(t.dtype)?;
    element_count(shape, ty)?;
    if t.data.is_null() {
        return Err(invalid("tensor data pointer is NULL"));
    }
    let byte_offset = usize::try_from(t.byte_offset)
        .map_err(|_| invalid(format!("byte_offset {} overflows usize", t.byte_offset)))?;

    // 4. Normalization.
    let layout = if t.strides.is_null() {
        StrideLayout::CompactNeedsShim
    } else {
        // SAFETY: `ndim == 3` and the caller vouches for `strides`.
        let s: [i64; RANK] = unsafe { ptr::read_unaligned(t.strides.cast::<[i64; RANK]>()) };
        if s == compact_strides(shape) {
            StrideLayout::Canonical
        } else if is_compact_ignoring_unit_dims(&s, &shape) {
            StrideLayout::CompactNeedsShim
        } else {
            StrideLayout::Strided(s)
        }
    };
    let data = t.data.cast::<u8>().wrapping_add(byte_offset);
    let aligned = (data as usize).is_multiple_of(ty.element_align());
    let on_cpu = t.device.device_type == DLDeviceType::CPU;

    match layout {
        StrideLayout::Canonical if aligned => match foreign {
            Foreign::Versioned(p) => {
                let _ = ManuallyDrop::new(foreign);
                Ok(DlTensor {
                    managed: p,
                    shape,
                    pixel_type: ty,
                })
            }
            Foreign::Legacy(_) => Ok(wrap_in_shim(foreign, shape, ty)),
        },
        StrideLayout::CompactNeedsShim if aligned => Ok(wrap_in_shim(foreign, shape, ty)),
        _ if on_cpu => {
            let strides = match layout {
                StrideLayout::Strided(s) => s,
                _ => compact_strides(shape),
            };
            let flags =
                (foreign.flags() & DLPACK_FLAG_BITMASK_READ_ONLY) | DLPACK_FLAG_BITMASK_IS_COPIED;
            // SAFETY: CPU memory the caller vouches is valid for `shape` and `strides`.
            let copy = unsafe { copy_to_compact(data, shape, strides, ty, flags)? };
            drop(foreign);
            Ok(copy)
        }
        StrideLayout::Strided(_) => Err(invalid(format!(
            "non-CPU tensor (device type {}) has non-compact strides; \
             only CPU tensors are normalized",
            t.device.device_type.0
        ))),
        _ => Err(invalid(format!(
            "non-CPU tensor (device type {}) data is not aligned for {ty:?}; \
             only CPU tensors are normalized",
            t.device.device_type.0
        ))),
    }
}

/// Copies a strided CPU tensor (strides in elements, possibly negative, source possibly
/// misaligned) into a compact, 64-byte-aligned library tensor.
///
/// # Safety
///
/// Every element `data + (b·s0 + r·s1 + c·s2)·elem` within `shape` is readable.
unsafe fn copy_to_compact(
    data: *const u8,
    shape: [usize; RANK],
    strides: [i64; RANK],
    ty: PixelType,
    flags: u64,
) -> Result<DlTensor> {
    let elem = ty.bytes_per_pixel();
    // Reject stride/shape combinations whose byte offsets overflow `isize`.
    let mut reach: i64 = 0;
    for (&n, &s) in shape.iter().zip(&strides) {
        reach = (n as i64 - 1)
            .checked_mul(s.checked_abs().unwrap_or(i64::MAX))
            .and_then(|r| r.checked_add(reach))
            .ok_or_else(|| invalid(format!("tensor strides {strides:?} overflow")))?;
    }
    reach
        .checked_add(1)
        .and_then(|r| r.checked_mul(elem as i64))
        .filter(|&r| r <= isize::MAX as i64)
        .ok_or_else(|| invalid(format!("tensor strides {strides:?} overflow")))?;

    let byte_len = element_count(shape, ty)? * elem;
    let storage = AlignedBuffer::new(byte_len, false);
    let dst = storage.ptr.as_ptr();
    let [bands, rows, cols] = shape;
    let row_bytes = cols * elem;
    let rows_contiguous = cols == 1 || strides[2] == 1;
    let mut out = 0usize;
    for b in 0..bands {
        for r in 0..rows {
            // Bounded by the `reach` check above.
            let row_off = (b as i64 * strides[0] + r as i64 * strides[1]) * elem as i64;
            let src_row = data.wrapping_offset(row_off as isize);
            if rows_contiguous {
                // SAFETY: caller contract; `dst` has `byte_len` bytes.
                unsafe { ptr::copy_nonoverlapping(src_row, dst.add(out), row_bytes) };
                out += row_bytes;
            } else {
                for c in 0..cols {
                    let src =
                        src_row.wrapping_offset((c as i64 * strides[2] * elem as i64) as isize);
                    // SAFETY: caller contract; byte copies tolerate a misaligned source.
                    unsafe { ptr::copy_nonoverlapping(src, dst.add(out), elem) };
                    out += elem;
                }
            }
        }
    }
    debug_assert_eq!(out, byte_len);
    Ok(build_library_tensor(
        shape,
        ty,
        dst,
        Storage::Aligned(storage),
        flags,
    ))
}

// ── Helpers ─────────────────────────────────────────────────────────────────────────

fn invalid(msg: impl Into<String>) -> crate::Error {
    CodecError::InvalidInput(msg.into()).into()
}

fn pixel_type_of(dtype: DLDataType) -> PixelType {
    PixelType::try_from(dtype).expect("every Element dtype maps to a PixelType")
}

/// Validates invariant 2 and that the byte size fits `isize`; returns the element count.
fn element_count(shape: [usize; RANK], ty: PixelType) -> Result<usize> {
    if shape.contains(&0) {
        return Err(invalid(format!(
            "tensor shape {shape:?} has a zero dimension"
        )));
    }
    shape
        .iter()
        .try_fold(1usize, |acc, &d| acc.checked_mul(d))
        .filter(|n| {
            n.checked_mul(ty.bytes_per_pixel())
                .is_some_and(|b| b <= isize::MAX as usize)
        })
        .ok_or_else(|| invalid(format!("tensor shape {shape:?} overflows memory")))
}

/// Dimensions are bounded by `isize::MAX` (via `element_count`), so they fit `i64`.
fn dim_i64(d: usize) -> i64 {
    d as i64
}

fn compact_strides(shape: [usize; RANK]) -> [i64; RANK] {
    let [_, rows, cols] = shape.map(dim_i64);
    [rows * cols, cols, 1]
}

/// Compact row-major memory, where a unit dimension's stride is irrelevant (numpy and
/// torch may report any value there).
fn is_compact_ignoring_unit_dims(strides: &[i64; RANK], shape: &[usize; RANK]) -> bool {
    let mut expected: i64 = 1;
    for i in (0..RANK).rev() {
        if shape[i] != 1 && strides[i] != expected {
            return false;
        }
        expected *= dim_i64(shape[i]);
    }
    true
}

#[cfg(test)]
mod tests;
