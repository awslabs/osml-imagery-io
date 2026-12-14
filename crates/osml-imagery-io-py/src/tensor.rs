//! The DLPack boundary between Python objects and [`DlTensor`].
//!
//! **Out:** [`tensor_to_numpy`] builds an `np.ndarray` directly over a tensor's buffer.
//! The array's `base` is a private owner object holding the `DlTensor`, so the buffer
//! lives exactly as long as the array (and any views of it). No copy is made.
//!
//! **In:** [`import_dlpack`] accepts any object implementing `__dlpack__` (numpy, torch,
//! JAX, …), consuming a versioned (`dltensor_versioned`) or legacy (`dltensor`) capsule:
//!
//! - It asks for a versioned capsule with `__dlpack__(max_version=(1, 3))` and falls
//!   back to `__dlpack__()` for producers that predate the keyword (numpy < 2.1).
//! - A producer reporting a non-CPU `__dlpack_device__()` is asked for a host copy with
//!   `__dlpack__(dl_device=(kDLCPU, 0), copy=True)`; a producer that cannot comply is
//!   an error telling the caller to move the tensor to the CPU.
//! - DLPack promises neither thread-safe nor GIL-free deleters, so every Python
//!   producer's deleter is wrapped in one that attaches to the interpreter before
//!   calling it. The resulting `DlTensor` can be dropped on any thread.
//! - Rust import ([`DlTensor::from_raw`]) then validates and, for non-compact or
//!   misaligned CPU data, normalizes with one copy.
//!
//! [`ingest_block`] is the write-path policy on top: shape leniency for one-band blocks,
//! a dtype check, and exactly one copy, so a caller can refill one array in a loop
//! without aliasing every stored block to it. Only a buffer known to alias nothing
//! (`IS_COPIED`) is stored as-is.

use std::ffi::{c_void, CStr};
use std::ptr::{self, NonNull};

use numpy::npyffi::{self, npy_intp, PY_ARRAY_API};
use numpy::{Element as NpElement, PyArrayDescrMethods};
use pyo3::exceptions::{PyBufferError, PyTypeError, PyValueError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};

use osml_imagery_io::tensor::dlpack::{
    DLDataType, DLDataTypeCode, DLDevice, DLDeviceType, DLManagedTensor, DLManagedTensorVersioned,
    DLPackVersion, DLTensor, DLPACK_MAJOR_VERSION, DLPACK_MINOR_VERSION,
};
use osml_imagery_io::tensor::DlTensor;
use osml_imagery_io::PixelType;

use crate::error::to_py_err;

const VERSIONED: &CStr = c"dltensor_versioned";
const USED_VERSIONED: &CStr = c"used_dltensor_versioned";
const LEGACY: &CStr = c"dltensor";
const USED_LEGACY: &CStr = c"used_dltensor";

// ── Export: DlTensor → numpy ─────────────────────────────────────────────────────────

/// Keeps a [`DlTensor`] alive as the `base` of the numpy array viewing its buffer.
#[pyclass(frozen, name = "_TensorBuffer", module = "aws.osml.io._io")]
pub(crate) struct TensorOwner {
    tensor: DlTensor,
}

#[pymethods]
impl TensorOwner {
    fn __repr__(&self) -> String {
        format!(
            "<_TensorBuffer shape={:?} dtype={:?}>",
            self.tensor.shape(),
            self.tensor.pixel_type()
        )
    }
}

/// Wraps a CPU tensor in a numpy array of the same shape and dtype without copying.
///
/// The array is writable unless the tensor is read-only, and its `base` owns the tensor.
pub(crate) fn tensor_to_numpy(py: Python<'_>, tensor: DlTensor) -> PyResult<Py<PyAny>> {
    let ty = tensor
        .pixel_type()
        .ok_or_else(|| PyValueError::new_err("tensor dtype has no pixel type"))?;
    // Fails with InvalidInput (ValueError) for a non-CPU tensor.
    tensor.as_bytes().map_err(to_py_err)?;
    let descr = match ty {
        PixelType::UInt8 => u8::get_dtype(py),
        PixelType::Int8 => i8::get_dtype(py),
        PixelType::UInt16 => u16::get_dtype(py),
        PixelType::Int16 => i16::get_dtype(py),
        PixelType::UInt32 => u32::get_dtype(py),
        PixelType::Int32 => i32::get_dtype(py),
        PixelType::Float32 => f32::get_dtype(py),
        PixelType::Float64 => f64::get_dtype(py),
        PixelType::Complex64 => numpy::Complex32::get_dtype(py),
    };
    let mut dims = tensor.shape().map(|d| d as npy_intp);
    let flags = if tensor.is_read_only() {
        0
    } else {
        npyffi::NPY_ARRAY_WRITEABLE
    };
    let data = tensor.raw_data_ptr().cast::<c_void>();
    let owner = Bound::new(py, TensorOwner { tensor })?;

    // SAFETY: `data` is the tensor's compact, element-aligned CPU buffer of exactly
    // `dims` elements of `descr` (DlTensor invariants 1–4). `PyArray_NewFromDescr`
    // steals the `descr` reference `into_dtype_ptr` adds; NULL strides mean C order.
    // `PyArray_SetBaseObject` steals the owner reference (also on failure), tying the
    // buffer's lifetime to the array. Nothing in Rust borrows the tensor's data while
    // the owner exists, so writes through the array alias no Rust reference.
    unsafe {
        let arr = PY_ARRAY_API.PyArray_NewFromDescr(
            py,
            npyffi::get_type_object(py, npyffi::NpyTypes::PyArray_Type),
            descr.into_dtype_ptr(),
            3,
            dims.as_mut_ptr(),
            ptr::null_mut(),
            data,
            flags,
            ptr::null_mut(),
        );
        if arr.is_null() {
            return Err(PyErr::fetch(py));
        }
        let arr = Bound::from_owned_ptr(py, arr);
        if PY_ARRAY_API.PyArray_SetBaseObject(
            py,
            arr.as_ptr().cast::<npyffi::PyArrayObject>(),
            owner.into_ptr(),
        ) != 0
        {
            return Err(PyErr::fetch(py));
        }
        Ok(arr.unbind())
    }
}

// ── Import: __dlpack__ → DlTensor ────────────────────────────────────────────────────

/// A tensor imported from Python.
pub(crate) struct Imported {
    pub tensor: DlTensor,
    /// The buffer aliases nothing the caller holds: the producer flagged it
    /// `IS_COPIED`, import normalization copied it, or the binding made the copy.
    pub exclusive: bool,
}

/// Imports any `__dlpack__` object as a CPU `DlTensor`, zero-copy where the producer's
/// layout allows.
pub(crate) fn import_dlpack(obj: &Bound<'_, PyAny>) -> PyResult<Imported> {
    let py = obj.py();
    if !obj.hasattr("__dlpack__")? {
        return Err(PyTypeError::new_err(format!(
            "expected an array implementing __dlpack__ (numpy, torch, JAX, ...), got {}",
            obj.get_type().name()?
        )));
    }

    let device = dlpack_device(obj)?;
    let (capsule, binding_copy) = match device {
        Some((ty, id)) if ty != DLDeviceType::CPU.0 => (request_host_copy(obj, ty, id)?, false),
        _ => match call_dlpack(obj) {
            Ok(c) => (c, false),
            // numpy refuses some exports (a read-only array over a legacy capsule,
            // non-native byte order): numpy 2 raises BufferError, numpy 1.x
            // TypeError. One binding-made copy is exclusive, so it is stored as-is
            // and the caller still pays a single copy.
            Err(e)
                if (e.is_instance_of::<PyBufferError>(py)
                    || e.is_instance_of::<PyTypeError>(py))
                    && is_ndarray(obj) =>
            {
                let copy = native_contiguous_copy(obj)?;
                (call_dlpack(&copy)?, true)
            }
            Err(e) => return Err(e),
        },
    };

    let tensor = take_capsule(&capsule)?;
    let d = tensor.device();
    if d.device_type != DLDeviceType::CPU {
        return Err(PyValueError::new_err(format!(
            "__dlpack__ produced a tensor on device (type {}, id {}), not the CPU; \
             move the tensor to the CPU first (for example tensor.cpu())",
            d.device_type.0, d.device_id
        )));
    }
    let exclusive = binding_copy || tensor.is_copied();
    Ok(Imported { tensor, exclusive })
}

/// Imports a block for the write path (`set_block`, `set_full_image`): reshapes a 2-D or
/// flat array (any equal-count shape) to `shape`, checks the dtype against `ty`, and copies once unless the
/// buffer is exclusive. Shape is validated by the provider, not here.
pub(crate) fn ingest_block(
    obj: &Bound<'_, PyAny>,
    shape: [usize; 3],
    ty: PixelType,
) -> PyResult<DlTensor> {
    let obj = reshape_lenient(obj, shape)?;
    let Imported { tensor, exclusive } = import_dlpack(&obj)?;
    if tensor.pixel_type() != Some(ty) {
        return Err(PyTypeError::new_err(format!(
            "array dtype {} does not match the image pixel type {:?} (numpy dtype {})",
            dtype_name(tensor.pixel_type()),
            ty,
            ty.to_numpy_dtype()
        )));
    }
    Ok(if exclusive { tensor } else { tensor.to_owned() })
}

/// Reshapes an array whose shape differs from `shape` but whose element count matches,
/// as today's byte-length check accepts: a `(rows, cols)` or flat array for a one-band
/// block, and also e.g. `(rows, cols, 1)`. A zero-copy view for contiguous numpy.
fn reshape_lenient<'py>(obj: &Bound<'py, PyAny>, shape: [usize; 3]) -> PyResult<Bound<'py, PyAny>> {
    let Ok(Ok(current)) = obj.getattr("shape").map(|s| s.extract::<Vec<usize>>()) else {
        return Ok(obj.clone());
    };
    let count: usize = current.iter().product();
    if current != shape && count == shape.iter().product::<usize>() && obj.hasattr("reshape")? {
        obj.call_method1("reshape", (PyTuple::new(obj.py(), shape)?,))
    } else {
        Ok(obj.clone())
    }
}

fn dtype_name(ty: Option<PixelType>) -> &'static str {
    ty.map_or("(unsupported)", |t| t.to_numpy_dtype())
}

fn is_ndarray(obj: &Bound<'_, PyAny>) -> bool {
    obj.is_instance_of::<numpy::PyUntypedArray>()
}

/// `obj.astype(native-endian dtype, order="C", copy=True)`: writable, contiguous,
/// native-endian.
fn native_contiguous_copy<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = obj.py();
    let native = obj.getattr("dtype")?.call_method1("newbyteorder", ("=",))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("order", "C")?;
    kwargs.set_item("copy", true)?;
    obj.call_method("astype", (native,), Some(&kwargs))
}

/// `obj.__dlpack_device__()` as `(device_type, device_id)`, or `None` if absent.
fn dlpack_device(obj: &Bound<'_, PyAny>) -> PyResult<Option<(i32, i32)>> {
    if !obj.hasattr("__dlpack_device__")? {
        return Ok(None);
    }
    let (ty, id): (i32, i32) = obj.call_method0("__dlpack_device__")?.extract()?;
    Ok(Some((ty, id)))
}

fn max_version_kwargs(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("max_version", (DLPACK_MAJOR_VERSION, DLPACK_MINOR_VERSION))?;
    Ok(kwargs)
}

/// `__dlpack__(max_version=(1, 3))`, falling back to `__dlpack__()` for producers that
/// do not accept the keyword (a `TypeError`).
fn call_dlpack<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = obj.py();
    match obj.call_method("__dlpack__", (), Some(&max_version_kwargs(py)?)) {
        Err(e) if e.is_instance_of::<PyTypeError>(py) => obj.call_method0("__dlpack__"),
        r => r,
    }
}

/// `__dlpack__(max_version=(1, 3), dl_device=(kDLCPU, 0), copy=True)` for a non-CPU
/// producer.
fn request_host_copy<'py>(
    obj: &Bound<'py, PyAny>,
    ty: i32,
    id: i32,
) -> PyResult<Bound<'py, PyAny>> {
    let py = obj.py();
    let kwargs = max_version_kwargs(py)?;
    kwargs.set_item("dl_device", (DLDeviceType::CPU.0, 0))?;
    kwargs.set_item("copy", true)?;
    obj.call_method("__dlpack__", (), Some(&kwargs))
        .map_err(|e| {
            PyValueError::new_err(format!(
                "array is on device (type {ty}, id {id}) and its producer could not provide a \
             host copy via __dlpack__(dl_device=(kDLCPU, 0), copy=True): {e}; move the \
             tensor to the CPU first (for example tensor.cpu())"
            ))
        })
}

/// Consumes a DLPack capsule: marks it used (so its destructor no longer deletes the
/// tensor), wraps the deleter to attach to the interpreter, and imports it.
fn take_capsule(capsule: &Bound<'_, PyAny>) -> PyResult<DlTensor> {
    let py = capsule.py();
    let c = capsule.as_ptr();
    // SAFETY: `c` is a live object; the capsule calls are valid on any object (IsValid
    // checks type and name). A capsule named "dltensor[_versioned]" holds a managed
    // tensor whose ownership passes to whoever renames it to "used_…", per the DLPack
    // Python specification; after the rename the capsule's destructor leaves it alone.
    unsafe {
        let wrapped = if ffi::PyCapsule_IsValid(c, VERSIONED.as_ptr()) == 1 {
            let p = ffi::PyCapsule_GetPointer(c, VERSIONED.as_ptr());
            let p = NonNull::new(p.cast::<DLManagedTensorVersioned>())
                .ok_or_else(|| PyErr::take(py).unwrap_or_else(null_capsule))?;
            if ffi::PyCapsule_SetName(c, USED_VERSIONED.as_ptr()) != 0 {
                return Err(PyErr::fetch(py));
            }
            wrap_with_gil(Inner::Versioned(p))
        } else if ffi::PyCapsule_IsValid(c, LEGACY.as_ptr()) == 1 {
            let p = ffi::PyCapsule_GetPointer(c, LEGACY.as_ptr());
            let p = NonNull::new(p.cast::<DLManagedTensor>())
                .ok_or_else(|| PyErr::take(py).unwrap_or_else(null_capsule))?;
            if ffi::PyCapsule_SetName(c, USED_LEGACY.as_ptr()) != 0 {
                return Err(PyErr::fetch(py));
            }
            wrap_with_gil(Inner::Legacy(p))
        } else {
            return Err(PyTypeError::new_err(format!(
                "__dlpack__ returned {}, not an unconsumed DLPack capsule",
                capsule.repr()?
            )));
        };
        // SAFETY: `wrapped` is a live versioned tensor whose ownership we hold; its
        // deleter attaches to the interpreter, so it is callable from any thread. The
        // producer contract (§DLPack) is that it does not mutate the memory meanwhile.
        DlTensor::from_raw(wrapped).map_err(to_py_err)
    }
}

fn null_capsule() -> PyErr {
    PyValueError::new_err("DLPack capsule holds a NULL pointer")
}

// ── GIL-acquiring deleter wrapper ───────────────────────────────────────────────────

/// The Python producer's managed tensor, released (under the GIL) by the wrapper.
enum Inner {
    Versioned(NonNull<DLManagedTensorVersioned>),
    Legacy(NonNull<DLManagedTensor>),
}

/// A library-allocated versioned tensor mirroring a Python producer's. Its deleter
/// calls the producer's deleter with the interpreter attached, then frees the wrapper.
/// A legacy producer's tensor is presented as versioned here (flags 0).
#[repr(C)]
struct GilWrapped {
    managed: DLManagedTensorVersioned,
    inner: Inner,
}

/// # Safety
///
/// `inner` is a live managed tensor whose ownership the caller transfers.
unsafe fn wrap_with_gil(inner: Inner) -> NonNull<DLManagedTensorVersioned> {
    let (version, flags, dl_tensor) = match inner {
        // SAFETY (both arms): the caller vouches the pointer is live.
        Inner::Versioned(p) => {
            let m = unsafe { p.as_ref() };
            // A different major version may lay out `dl_tensor` differently; only
            // `version` is mirrored, so `from_raw` rejects it and deletes it.
            let t = if m.version.major == DLPACK_MAJOR_VERSION {
                // SAFETY: `DLTensor` is plain data (raw pointers and integers); the
                // copy borrows the producer's shape/strides arrays, which live until
                // the producer's deleter runs.
                unsafe { ptr::read(&m.dl_tensor) }
            } else {
                empty_dl_tensor()
            };
            (m.version, m.flags, t)
        }
        Inner::Legacy(p) => (DLPackVersion::CURRENT, 0, unsafe {
            ptr::read(&p.as_ref().dl_tensor)
        }),
    };
    let raw = Box::into_raw(Box::new(GilWrapped {
        managed: DLManagedTensorVersioned {
            version,
            manager_ctx: ptr::null_mut(),
            deleter: Some(gil_deleter),
            flags,
            dl_tensor,
        },
        inner,
    }));
    // SAFETY: `raw` is a fresh, non-NULL allocation; `managed` is its first field of a
    // `#[repr(C)]` struct, so the pointers coincide.
    unsafe {
        (*raw).managed.manager_ctx = raw.cast::<c_void>();
        NonNull::new_unchecked(ptr::addr_of_mut!((*raw).managed))
    }
}

fn empty_dl_tensor() -> DLTensor {
    DLTensor {
        data: ptr::null_mut(),
        device: DLDevice::CPU,
        ndim: 0,
        dtype: DLDataType::scalar(DLDataTypeCode::UINT, 8),
        shape: ptr::null_mut(),
        strides: ptr::null_mut(),
        byte_offset: 0,
    }
}

unsafe extern "C" fn gil_deleter(p: *mut DLManagedTensorVersioned) {
    if p.is_null() {
        return;
    }
    // SAFETY: wrappers are created by `wrap_with_gil` from a `Box<GilWrapped>` whose
    // first field is `managed`; the deleter runs once per DLPack's contract.
    let wrapped = unsafe { Box::from_raw(p.cast::<GilWrapped>()) };
    // SAFETY: plain query, callable without the GIL.
    if unsafe { ffi::Py_IsInitialized() } == 0 {
        // The interpreter is gone, and with it the producer's memory manager; leak the
        // producer's tensor rather than call into a dead runtime.
        return;
    }
    Python::attach(|_py| {
        // SAFETY: we own the producer's tensor; its deleter is called once, here, with
        // the interpreter attached.
        unsafe {
            match wrapped.inner {
                Inner::Versioned(t) => {
                    if let Some(d) = (*t.as_ptr()).deleter {
                        d(t.as_ptr());
                    }
                }
                Inner::Legacy(t) => {
                    if let Some(d) = (*t.as_ptr()).deleter {
                        d(t.as_ptr());
                    }
                }
            }
        }
    });
}

#[cfg(test)]
#[path = "tensor_tests.rs"]
mod tests;
