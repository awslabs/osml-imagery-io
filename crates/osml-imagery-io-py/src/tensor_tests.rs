//! Tests for the Python DLPack boundary. Producers are numpy (versioned via
//! `max_version`, legacy via a bare `__dlpack__()`) plus small Python classes that
//! imitate torch-style device producers, so no optional dependency gates any path.

use std::ffi::CStr;
use std::sync::atomic::{AtomicUsize, Ordering};

use pyo3::types::PyModule;

use super::*;
use osml_imagery_io::tensor::dlpack::DLPACK_FLAG_BITMASK_IS_COPIED;

const HELPERS: &CStr = c"
import numpy as np

def strided(a):
    return a[:, :, ::2]

class LegacyOnly:
    '''A pre-max_version producer (numpy < 2.1 shape): __dlpack__ takes only stream.'''
    def __init__(self, arr):
        self.arr = arr
    def __dlpack__(self, *, stream=None):
        return self.arr.__dlpack__()
    def __dlpack_device__(self):
        return self.arr.__dlpack_device__()

class FakeDevice:
    '''Reports a CUDA device; complies with a host-copy request when `comply`.'''
    def __init__(self, arr, comply=True):
        self.arr = arr
        self.comply = comply
        self.calls = []
    def __dlpack_device__(self):
        return (2, 0)
    def __dlpack__(self, *, stream=None, max_version=None, dl_device=None, copy=None):
        self.calls.append((max_version, dl_device, copy))
        if self.comply and dl_device == (1, 0) and copy:
            return self.arr.__dlpack__(max_version=max_version, dl_device=dl_device, copy=True)
        raise BufferError('device tensor cannot be exported to the CPU')
";

fn helpers(py: Python<'_>) -> Bound<'_, PyModule> {
    PyModule::from_code(py, HELPERS, c"dlpack_helpers.py", c"dlpack_helpers").unwrap()
}

fn np_eval<'py>(py: Python<'py>, expr: &str) -> Bound<'py, PyAny> {
    let np = py.import("numpy").unwrap();
    let locals = PyDict::new(py);
    locals.set_item("np", np).unwrap();
    let code = std::ffi::CString::new(expr).unwrap();
    py.eval(&code, None, Some(&locals)).unwrap()
}

fn data_ptr(arr: &Bound<'_, PyAny>) -> usize {
    arr.getattr("ctypes")
        .unwrap()
        .getattr("data")
        .unwrap()
        .extract()
        .unwrap()
}

fn refcount(obj: &Bound<'_, PyAny>) -> isize {
    // SAFETY: `obj` is a live object.
    unsafe { ffi::Py_REFCNT(obj.as_ptr()) }
}

/// `(max_version, dl_device, copy)` as recorded by `FakeDevice`.
type HostCopyCall = (Option<(u32, u32)>, Option<(i32, i32)>, Option<bool>);

// ── Export ──────────────────────────────────────────────────────────────────────────

#[test]
fn export_is_zero_copy_with_owning_base() {
    Python::attach(|py| {
        let mut t = DlTensor::zeros([2, 3, 4], PixelType::UInt16);
        t.as_mut_slice::<u16>().unwrap()[5] = 77;
        let ptr = t.raw_data_ptr() as usize;
        let arr = tensor_to_numpy(py, t).unwrap().into_bound(py);
        assert_eq!(data_ptr(&arr), ptr);
        let shape: Vec<usize> = arr.getattr("shape").unwrap().extract().unwrap();
        assert_eq!(shape, vec![2, 3, 4]);
        let dtype: String = arr
            .getattr("dtype")
            .unwrap()
            .str()
            .unwrap()
            .extract()
            .unwrap();
        assert_eq!(dtype, "uint16");
        let base = arr.getattr("base").unwrap();
        assert!(base.is_instance_of::<TensorOwner>());
        let writeable: bool = arr
            .getattr("flags")
            .unwrap()
            .getattr("writeable")
            .unwrap()
            .extract()
            .unwrap();
        assert!(writeable);
        let c: bool = arr
            .getattr("flags")
            .unwrap()
            .getattr("c_contiguous")
            .unwrap()
            .extract()
            .unwrap();
        assert!(c);
        let v: u16 = arr.call_method1("item", (5,)).unwrap().extract().unwrap();
        assert_eq!(v, 77);
    });
}

#[test]
fn export_every_pixel_type() {
    Python::attach(|py| {
        for (ty, name) in [
            (PixelType::UInt8, "uint8"),
            (PixelType::Int8, "int8"),
            (PixelType::UInt16, "uint16"),
            (PixelType::Int16, "int16"),
            (PixelType::UInt32, "uint32"),
            (PixelType::Int32, "int32"),
            (PixelType::Float32, "float32"),
            (PixelType::Float64, "float64"),
            (PixelType::Complex64, "complex64"),
        ] {
            let arr = tensor_to_numpy(py, DlTensor::zeros([1, 2, 2], ty))
                .unwrap()
                .into_bound(py);
            let dtype: String = arr
                .getattr("dtype")
                .unwrap()
                .str()
                .unwrap()
                .extract()
                .unwrap();
            assert_eq!(dtype, name);
        }
    });
}

#[test]
fn tensor_to_numpy_complex64_values() {
    let values: [f32; 4] = [1.0, -2.0, 0.5, 3.0];
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_ne_bytes()).collect();
    Python::attach(|py| {
        let tensor = DlTensor::from_bytes([1, 1, 2], PixelType::Complex64, &bytes).unwrap();
        let arr = tensor_to_numpy(py, tensor).unwrap().into_bound(py);
        let shape: Vec<usize> = arr.getattr("shape").unwrap().extract().unwrap();
        assert_eq!(shape, vec![1, 1, 2]);
        let array: numpy::PyReadonlyArrayDyn<'_, numpy::Complex32> = arr.extract().unwrap();
        assert_eq!(
            array.as_slice().unwrap(),
            &[
                numpy::Complex32::new(1.0, -2.0),
                numpy::Complex32::new(0.5, 3.0)
            ]
        );
    });
}

#[test]
fn export_read_only_tensor_is_not_writeable() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(8, dtype=np.uint8).reshape(2, 2, 2)");
        src.getattr("flags")
            .unwrap()
            .setattr("writeable", false)
            .unwrap();
        let imported = import_dlpack(&src).unwrap();
        assert!(imported.tensor.is_read_only());
        let arr = tensor_to_numpy(py, imported.tensor).unwrap().into_bound(py);
        let writeable: bool = arr
            .getattr("flags")
            .unwrap()
            .getattr("writeable")
            .unwrap()
            .extract()
            .unwrap();
        assert!(!writeable);
        assert_eq!(data_ptr(&arr), data_ptr(&src));
    });
}

#[test]
fn export_keeps_buffer_alive_through_views() {
    Python::attach(|py| {
        let t = DlTensor::from_vec([1, 2, 2], vec![1u32, 2, 3, 4]).unwrap();
        let arr = tensor_to_numpy(py, t).unwrap().into_bound(py);
        let view = arr.call_method1("__getitem__", (0,)).unwrap();
        drop(arr);
        let sum: u64 = view.call_method0("sum").unwrap().extract().unwrap();
        assert_eq!(sum, 10);
    });
}

// ── Import ──────────────────────────────────────────────────────────────────────────

#[test]
fn import_versioned_numpy_is_zero_copy() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(24, dtype=np.int16).reshape(2, 3, 4)");
        let imported = import_dlpack(&src).unwrap();
        assert!(!imported.exclusive);
        assert_eq!(imported.tensor.raw_data_ptr() as usize, data_ptr(&src));
        assert_eq!(imported.tensor.shape(), [2, 3, 4]);
        assert_eq!(imported.tensor.as_slice::<i16>().unwrap()[23], 23);
    });
}

#[test]
fn import_legacy_capsule_from_old_producer() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(12, dtype=np.float32).reshape(1, 3, 4)");
        let legacy = helpers(py)
            .getattr("LegacyOnly")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let imported = import_dlpack(&legacy).unwrap();
        assert!(!imported.exclusive);
        assert_eq!(imported.tensor.raw_data_ptr() as usize, data_ptr(&src));
        assert_eq!(imported.tensor.as_slice::<f32>().unwrap()[11], 11.0);
    });
}

#[test]
fn import_raw_legacy_capsule() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(4, dtype=np.uint8).reshape(1, 2, 2)");
        let capsule = src.call_method0("__dlpack__").unwrap();
        assert!(capsule.repr().unwrap().to_string().contains("\"dltensor\""));
        let t = take_capsule(&capsule).unwrap();
        assert!(capsule
            .repr()
            .unwrap()
            .to_string()
            .contains("used_dltensor"));
        assert_eq!(t.as_bytes().unwrap(), &[0, 1, 2, 3]);
        // The consumed capsule is inert: a second take is an error, not a double free.
        assert!(take_capsule(&capsule).is_err());
    });
}

#[test]
fn import_non_contiguous_copies_once_and_is_exclusive() {
    Python::attach(|py| {
        let src = np_eval(
            py,
            "np.arange(32, dtype=np.uint16).reshape(2, 4, 4)[:, ::2, ::-1]",
        );
        let imported = import_dlpack(&src).unwrap();
        assert!(imported.exclusive);
        assert_ne!(imported.tensor.raw_data_ptr() as usize, data_ptr(&src));
        let expected: Vec<u16> = src
            .call_method0("flatten")
            .unwrap()
            .call_method0("tolist")
            .unwrap()
            .extract()
            .unwrap();
        assert_eq!(imported.tensor.as_slice::<u16>().unwrap(), &expected[..]);
    });
}

#[test]
fn import_read_only_over_legacy_falls_back_to_one_exclusive_copy() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(8, dtype=np.uint8).reshape(2, 2, 2)");
        src.getattr("flags")
            .unwrap()
            .setattr("writeable", false)
            .unwrap();
        // numpy refuses a legacy capsule for a read-only array (BufferError).
        let legacy = helpers(py)
            .getattr("LegacyOnly")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let err = import_dlpack(&legacy).err().unwrap();
        assert!(err.is_instance_of::<PyBufferError>(py), "{err}");
        // A read-only ndarray itself goes through the fallback copy.
        let imported = import_dlpack(&src).unwrap();
        assert!(imported.tensor.is_read_only()); // versioned export signals READ_ONLY
        let byteswapped = np_eval(py, "np.arange(8, dtype='>u2').reshape(2, 2, 2)");
        let imported = import_dlpack(&byteswapped).unwrap();
        assert!(imported.exclusive);
        assert_eq!(imported.tensor.as_slice::<u16>().unwrap()[7], 7);
    });
}

#[test]
fn import_rejects_non_dlpack_objects() {
    Python::attach(|py| {
        let err = import_dlpack(&np_eval(py, "[1, 2, 3]")).err().unwrap();
        assert!(err.is_instance_of::<PyTypeError>(py));
        let err = import_dlpack(&np_eval(py, "np.zeros((2, 2), np.uint8)"))
            .err()
            .unwrap();
        assert!(err.is_instance_of::<PyValueError>(py), "{err}"); // rank 2
        let err = import_dlpack(&np_eval(py, "np.zeros((1, 2, 2), np.int64)"))
            .err()
            .unwrap();
        assert!(
            err.to_string().contains("Unsupported") || err.to_string().contains("dtype"),
            "{err}"
        );
    });
}

#[test]
fn import_device_producer_requests_host_copy() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(4, dtype=np.float64).reshape(1, 2, 2)");
        let dev = helpers(py)
            .getattr("FakeDevice")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let imported = import_dlpack(&dev).unwrap();
        // numpy flags the requested copy IS_COPIED, so it is stored as-is.
        assert!(imported.exclusive);
        assert!(imported.tensor.is_copied());
        assert_ne!(imported.tensor.raw_data_ptr() as usize, data_ptr(&src));
        assert_eq!(
            imported.tensor.as_slice::<f64>().unwrap(),
            &[0.0, 1.0, 2.0, 3.0]
        );
        let calls: Vec<HostCopyCall> = dev.getattr("calls").unwrap().extract().unwrap();
        assert_eq!(calls, vec![(Some((1, 3)), Some((1, 0)), Some(true))]);
    });
}

#[test]
fn import_device_producer_that_cannot_copy_is_a_clear_error() {
    Python::attach(|py| {
        let src = np_eval(py, "np.zeros((1, 2, 2), np.uint8)");
        let dev = helpers(py)
            .getattr("FakeDevice")
            .unwrap()
            .call1((&src, false))
            .unwrap();
        let err = import_dlpack(&dev).err().unwrap();
        assert!(err.is_instance_of::<PyValueError>(py));
        assert!(
            err.to_string().contains("move the tensor to the CPU"),
            "{err}"
        );
    });
}

// ── Ingest policy ───────────────────────────────────────────────────────────────────

#[test]
fn ingest_copies_once_and_reshapes_one_band_arrays() {
    Python::attach(|py| {
        let src = np_eval(py, "np.arange(12, dtype=np.uint8).reshape(3, 4)");
        let t = ingest_block(&src, [1, 3, 4], PixelType::UInt8).unwrap();
        assert_eq!(t.shape(), [1, 3, 4]);
        assert_ne!(t.raw_data_ptr() as usize, data_ptr(&src)); // copied: no aliasing
        assert!(!t.is_read_only());
        let flat = np_eval(py, "np.arange(12, dtype=np.uint8)");
        let t = ingest_block(&flat, [1, 3, 4], PixelType::UInt8).unwrap();
        assert_eq!(t.as_bytes().unwrap()[11], 11);
        // Any equal-count shape is reshaped, as the old byte-length check allowed.
        let hwc = np_eval(py, "np.arange(12, dtype=np.uint8).reshape(3, 4, 1)");
        let t = ingest_block(&hwc, [1, 3, 4], PixelType::UInt8).unwrap();
        assert_eq!(t.shape(), [1, 3, 4]);
        // A different element count is left alone (the provider rejects it).
        let wrong = np_eval(py, "np.zeros((2, 2, 2), np.uint8)");
        let t = ingest_block(&wrong, [1, 3, 4], PixelType::UInt8).unwrap();
        assert_eq!(t.shape(), [2, 2, 2]);
    });
}

#[test]
fn ingest_keeps_exclusive_buffer_as_is() {
    // `to_owned` yields a library tensor with no flags, so a surviving `IS_COPIED`
    // shows the exclusive buffer was stored without a second copy.
    Python::attach(|py| {
        let strided = np_eval(
            py,
            "np.arange(16, dtype=np.int32).reshape(1, 4, 4)[:, :, ::2]",
        );
        let t = ingest_block(&strided, [1, 4, 2], PixelType::Int32).unwrap();
        assert!(t.is_copied());
        assert_eq!(t.as_slice::<i32>().unwrap(), &[0, 2, 4, 6, 8, 10, 12, 14]);

        let src = np_eval(py, "np.arange(4, dtype=np.int32).reshape(1, 2, 2)");
        let dev = helpers(py)
            .getattr("FakeDevice")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let t = ingest_block(&dev, [1, 2, 2], PixelType::Int32).unwrap();
        assert!(t.is_copied());
        assert_eq!(t.as_slice::<i32>().unwrap(), &[0, 1, 2, 3]);
    });
}

#[test]
fn ingest_rejects_dtype_mismatch() {
    Python::attach(|py| {
        let src = np_eval(py, "np.zeros((1, 2, 2), np.uint16)");
        let err = ingest_block(&src, [1, 2, 2], PixelType::UInt8)
            .err()
            .unwrap();
        assert!(err.is_instance_of::<PyTypeError>(py), "{err}");
    });
}

// ── Deleter ─────────────────────────────────────────────────────────────────────────

#[test]
fn deleter_runs_once_on_drop_versioned_and_legacy() {
    Python::attach(|py| {
        let src = np_eval(py, "np.zeros((1, 4, 4), np.uint8)");
        let base = refcount(&src);
        let t = import_dlpack(&src).unwrap().tensor;
        assert!(refcount(&src) > base);
        drop(t);
        assert_eq!(refcount(&src), base);

        let legacy = helpers(py)
            .getattr("LegacyOnly")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let base = refcount(&src);
        let t = import_dlpack(&legacy).unwrap().tensor;
        assert!(refcount(&src) > base);
        drop(t);
        assert_eq!(refcount(&src), base);
    });
}

#[test]
fn deleter_runs_once_on_normalization_copy_and_import_failure() {
    Python::attach(|py| {
        let src = np_eval(py, "np.zeros((2, 4, 4), np.uint8)");
        let base = refcount(&src);
        let view = helpers(py)
            .getattr("strided")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let view_base = refcount(&view);
        let t = import_dlpack(&view).unwrap().tensor; // normalized: foreign released
        assert_eq!(refcount(&view), view_base);
        drop(t);
        assert_eq!(refcount(&view), view_base);
        drop(view);
        assert_eq!(refcount(&src), base);

        let flat = np_eval(py, "np.zeros((4,), np.uint8)");
        let base = refcount(&flat);
        assert!(import_dlpack(&flat).is_err()); // rank 1
        assert_eq!(refcount(&flat), base);
    });
}

#[test]
fn deleter_drop_on_non_python_thread_does_not_deadlock() {
    Python::attach(|py| {
        let src = np_eval(py, "np.zeros((1, 8, 8), np.float32)");
        let legacy = helpers(py)
            .getattr("LegacyOnly")
            .unwrap()
            .call1((&src,))
            .unwrap();
        let base = refcount(&src);
        let mut tensors: Vec<DlTensor> = (0..4)
            .map(|_| import_dlpack(&src).unwrap().tensor)
            .collect();
        tensors.push(import_dlpack(&legacy).unwrap().tensor);
        assert!(refcount(&src) > base);
        // Release the GIL while other threads drop the tensors; each deleter must
        // attach on its own thread.
        py.detach(|| {
            let handles: Vec<_> = tensors
                .into_iter()
                .map(|t| std::thread::spawn(move || drop(t)))
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });
        assert_eq!(refcount(&src), base);
    });
}

static WRONG_VERSION_DELETES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn counting_deleter(p: *mut DLManagedTensorVersioned) {
    WRONG_VERSION_DELETES.fetch_add(1, Ordering::SeqCst);
    // SAFETY: allocated below with `Box::new`.
    drop(unsafe { Box::from_raw(p) });
}

#[test]
fn wrong_major_version_capsule_is_deleted_once() {
    let managed = Box::into_raw(Box::new(DLManagedTensorVersioned {
        version: DLPackVersion { major: 2, minor: 0 },
        manager_ctx: ptr::null_mut(),
        deleter: Some(counting_deleter),
        flags: DLPACK_FLAG_BITMASK_IS_COPIED,
        dl_tensor: empty_dl_tensor(),
    }));
    Python::attach(|py| {
        // SAFETY: a fresh capsule with no destructor over our own allocation.
        let capsule = unsafe {
            Bound::from_owned_ptr(
                py,
                ffi::PyCapsule_New(managed.cast(), VERSIONED.as_ptr(), None),
            )
        };
        let err = take_capsule(&capsule).err().unwrap();
        assert!(err.to_string().contains("major version"), "{err}");
    });
    assert_eq!(WRONG_VERSION_DELETES.load(Ordering::SeqCst), 1);
}
