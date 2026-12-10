//! Unit tests for `DlTensor`: invariants, accessors, and the import pipeline, driven by
//! a test producer that counts deleter calls.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn is_invalid_input<T: fmt::Debug>(r: &Result<T>) -> bool {
    matches!(r, Err(e) if e.kind() == crate::ErrorKind::InvalidInput)
}

fn is_unsupported<T: fmt::Debug>(r: &Result<T>) -> bool {
    matches!(r, Err(e) if e.kind() == crate::ErrorKind::Unsupported)
}

// ── Test producer ───────────────────────────────────────────────────────────────────

/// What a foreign producer hands over. Memory is a `Vec<u64>` (8-byte aligned) so
/// `byte_offset` can make the data deliberately misaligned.
struct Spec {
    shape: Vec<i64>,
    strides: Option<Vec<i64>>,
    dtype: DLDataType,
    device: DLDevice,
    flags: u64,
    version: DLPackVersion,
    byte_offset: u64,
    bytes: Vec<u8>,
    /// How many of `bytes` precede the first element (for negative strides).
    lead: u64,
    has_deleter: bool,
}

impl Spec {
    /// A compact, aligned CPU `u16` tensor whose element `i` holds `i`.
    fn u16(shape: [i64; 3]) -> Spec {
        let n: i64 = shape.iter().product();
        let bytes = (0..n as u16).flat_map(u16::to_ne_bytes).collect();
        Spec {
            shape: shape.to_vec(),
            strides: Some(vec![shape[1] * shape[2], shape[2], 1]),
            dtype: u16::DTYPE,
            device: DLDevice::CPU,
            flags: 0,
            version: DLPackVersion::CURRENT,
            byte_offset: 0,
            bytes,
            lead: 0,
            has_deleter: true,
        }
    }
}

/// Producer-side state, reachable from `manager_ctx`.
struct Ctx {
    memory: Vec<u64>,
    shape: Vec<i64>,
    strides: Option<Vec<i64>>,
    deletes: Arc<AtomicUsize>,
}

/// Lays `spec.bytes` into 8-byte-aligned memory so that byte `lead` of it lands at
/// `byte_offset`.
fn make_ctx(spec: &Spec, deletes: &Arc<AtomicUsize>) -> Box<Ctx> {
    let start = (spec.byte_offset - spec.lead) as usize;
    let total = start + spec.bytes.len();
    let mut memory = vec![0u64; total.div_ceil(8).max(1)];
    // SAFETY: `memory` spans at least `total` bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            spec.bytes.as_ptr(),
            memory.as_mut_ptr().cast::<u8>().add(start),
            spec.bytes.len(),
        );
    }
    Box::new(Ctx {
        memory,
        shape: spec.shape.clone(),
        strides: spec.strides.clone(),
        deletes: Arc::clone(deletes),
    })
}

fn dl_tensor_for(spec: &Spec, ctx: &mut Ctx) -> DLTensor {
    DLTensor {
        data: ctx.memory.as_mut_ptr().cast::<c_void>(),
        device: spec.device,
        ndim: spec.shape.len() as i32,
        dtype: spec.dtype,
        shape: ctx.shape.as_mut_ptr(),
        strides: ctx
            .strides
            .as_mut()
            .map_or(ptr::null_mut(), |s| s.as_mut_ptr()),
        byte_offset: spec.byte_offset,
    }
}

unsafe extern "C" fn versioned_deleter(p: *mut DLManagedTensorVersioned) {
    let managed = unsafe { Box::from_raw(p) };
    let ctx = unsafe { Box::from_raw(managed.manager_ctx.cast::<Ctx>()) };
    ctx.deletes.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" fn legacy_deleter(p: *mut DLManagedTensor) {
    let managed = unsafe { Box::from_raw(p) };
    let ctx = unsafe { Box::from_raw(managed.manager_ctx.cast::<Ctx>()) };
    ctx.deletes.fetch_add(1, Ordering::SeqCst);
}

/// A producer's versioned tensor, plus the counter its deleter bumps and the address
/// of its first element.
fn produce(
    spec: &Spec,
) -> (
    NonNull<DLManagedTensorVersioned>,
    Arc<AtomicUsize>,
    *const u8,
) {
    let deletes = Arc::new(AtomicUsize::new(0));
    let mut ctx = make_ctx(spec, &deletes);
    let dl_tensor = dl_tensor_for(spec, &mut ctx);
    let first = dl_tensor
        .data
        .cast::<u8>()
        .wrapping_add(spec.byte_offset as usize) as *const u8;
    let managed = Box::new(DLManagedTensorVersioned {
        version: spec.version,
        manager_ctx: Box::into_raw(ctx).cast::<c_void>(),
        deleter: spec.has_deleter.then_some(versioned_deleter as _),
        flags: spec.flags,
        dl_tensor,
    });
    (NonNull::from(Box::leak(managed)), deletes, first)
}

fn produce_legacy(spec: &Spec) -> (NonNull<DLManagedTensor>, Arc<AtomicUsize>, *const u8) {
    let deletes = Arc::new(AtomicUsize::new(0));
    let mut ctx = make_ctx(spec, &deletes);
    let dl_tensor = dl_tensor_for(spec, &mut ctx);
    let first = dl_tensor
        .data
        .cast::<u8>()
        .wrapping_add(spec.byte_offset as usize) as *const u8;
    let managed = Box::new(DLManagedTensor {
        dl_tensor,
        manager_ctx: Box::into_raw(ctx).cast::<c_void>(),
        deleter: spec.has_deleter.then_some(legacy_deleter as _),
    });
    (NonNull::from(Box::leak(managed)), deletes, first)
}

fn import_versioned(spec: &Spec) -> (Result<DlTensor>, Arc<AtomicUsize>, *const u8) {
    let (p, deletes, first) = produce(spec);
    // SAFETY: `p` is a live producer tensor handed over exactly once.
    (unsafe { DlTensor::from_raw(p) }, deletes, first)
}

fn import_legacy(spec: &Spec) -> (Result<DlTensor>, Arc<AtomicUsize>, *const u8) {
    let (p, deletes, first) = produce_legacy(spec);
    // SAFETY: as above.
    (unsafe { DlTensor::from_raw_legacy(p) }, deletes, first)
}

fn deletes(c: &Arc<AtomicUsize>) -> usize {
    c.load(Ordering::SeqCst)
}

/// Reads a tensor's exported `DLTensor` shape and strides.
fn exported_shape_strides(t: &DlTensor) -> ([i64; 3], [i64; 3]) {
    let dl = t.dl_tensor();
    assert_eq!(dl.ndim, 3);
    assert!(!dl.strides.is_null(), "strides must be populated");
    // SAFETY: invariant: rank 3 with populated shape and strides.
    unsafe {
        (
            ptr::read(dl.shape.cast::<[i64; 3]>()),
            ptr::read(dl.strides.cast::<[i64; 3]>()),
        )
    }
}

fn assert_invariants(t: &DlTensor) {
    let [b, r, c] = t.shape();
    assert!(b >= 1 && r >= 1 && c >= 1);
    let (shape, strides) = exported_shape_strides(t);
    assert_eq!(shape, [b as i64, r as i64, c as i64]);
    assert_eq!(strides, [(r * c) as i64, c as i64, 1]);
    let ty = t.pixel_type().unwrap();
    assert_eq!(t.data_ptr() as usize % ty.element_align(), 0);
    assert_eq!(t.dtype(), ty.to_dl_dtype());
    assert_eq!(t.managed_ref().version.major, 1);
}

fn u16_values(t: &DlTensor) -> Vec<u16> {
    t.as_slice::<u16>().unwrap().to_vec()
}

// ── Static properties ───────────────────────────────────────────────────────────────

#[test]
fn dl_tensor_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<DlTensor>();
}

#[test]
fn element_dtypes_match_pixel_types() {
    assert_eq!(u8::DTYPE, PixelType::UInt8.to_dl_dtype());
    assert_eq!(u16::DTYPE, PixelType::UInt16.to_dl_dtype());
    assert_eq!(u32::DTYPE, PixelType::UInt32.to_dl_dtype());
    assert_eq!(i8::DTYPE, PixelType::Int8.to_dl_dtype());
    assert_eq!(i16::DTYPE, PixelType::Int16.to_dl_dtype());
    assert_eq!(i32::DTYPE, PixelType::Int32.to_dl_dtype());
    assert_eq!(f32::DTYPE, PixelType::Float32.to_dl_dtype());
    assert_eq!(f64::DTYPE, PixelType::Float64.to_dl_dtype());
    assert_eq!(<[f32; 2]>::DTYPE, PixelType::Complex64.to_dl_dtype());
}

// ── Constructors ────────────────────────────────────────────────────────────────────

#[test]
fn from_vec_is_zero_copy_and_meets_invariants() {
    let data: Vec<u16> = (0..24).collect();
    let addr = data.as_ptr() as usize;
    let t = DlTensor::from_vec([2, 3, 4], data).unwrap();
    assert_invariants(&t);
    assert_eq!(t.as_slice::<u16>().unwrap().as_ptr() as usize, addr);
    assert_eq!(t.shape(), [2, 3, 4]);
    assert_eq!(t.len(), 24);
    assert_eq!(t.pixel_type(), Some(PixelType::UInt16));
    assert_eq!(t.device(), DLDevice::CPU);
    assert!(!t.is_read_only());
    assert_eq!(u16_values(&t), (0..24).collect::<Vec<_>>());
}

#[test]
fn from_vec_rejects_length_mismatch_and_zero_dims() {
    assert!(is_invalid_input(&DlTensor::from_vec(
        [1, 2, 3],
        vec![0u8; 5]
    )));
    assert!(is_invalid_input(&DlTensor::from_vec(
        [0, 2, 3],
        Vec::<u8>::new()
    )));
    assert!(is_invalid_input(&DlTensor::from_vec(
        [1, 0, 3],
        Vec::<u8>::new()
    )));
    assert!(is_invalid_input(&DlTensor::from_vec(
        [1, 2, 0],
        Vec::<u8>::new()
    )));
}

#[test]
fn from_vec_complex64() {
    let t = DlTensor::from_vec([1, 1, 2], vec![[1.0f32, -1.0], [2.0, 0.5]]).unwrap();
    assert_invariants(&t);
    assert_eq!(t.pixel_type(), Some(PixelType::Complex64));
    assert_eq!(
        t.as_slice::<[f32; 2]>().unwrap(),
        &[[1.0, -1.0], [2.0, 0.5]]
    );
    assert_eq!(t.as_bytes().unwrap().len(), 16);
}

#[test]
fn from_bytes_copies_into_64_byte_aligned_buffer() {
    let src: Vec<u8> = [1.5f32, -2.0, 3.25, 0.0, 9.0, 7.0]
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    let t = DlTensor::from_bytes([1, 2, 3], PixelType::Float32, &src).unwrap();
    assert_invariants(&t);
    assert_eq!(t.data_ptr() as usize % BUFFER_ALIGN, 0);
    assert_ne!(t.data_ptr() as usize, src.as_ptr() as usize);
    assert_eq!(t.as_bytes().unwrap(), &src[..]);
    assert_eq!(
        t.as_slice::<f32>().unwrap(),
        &[1.5, -2.0, 3.25, 0.0, 9.0, 7.0]
    );
}

#[test]
fn from_bytes_rejects_byte_length_mismatch_and_zero_dims() {
    assert!(is_invalid_input(&DlTensor::from_bytes(
        [1, 2, 2],
        PixelType::UInt16,
        [0u8; 7]
    )));
    assert!(is_invalid_input(&DlTensor::from_bytes(
        [1, 2, 2],
        PixelType::UInt16,
        [0u8; 4]
    )));
    assert!(is_invalid_input(&DlTensor::from_bytes(
        [1, 0, 2],
        PixelType::UInt16,
        [0u8; 0]
    )));
}

#[test]
fn shape_overflow_is_invalid_input() {
    assert!(is_invalid_input(&DlTensor::from_bytes(
        [usize::MAX, 2, 2],
        PixelType::UInt8,
        [0u8; 4]
    )));
}

#[test]
fn zeros_is_zeroed_aligned_and_writable() {
    for ty in [PixelType::UInt8, PixelType::Float64, PixelType::Complex64] {
        let mut t = DlTensor::zeros([3, 5, 7], ty);
        assert_invariants(&t);
        assert_eq!(t.data_ptr() as usize % BUFFER_ALIGN, 0);
        assert_eq!(t.as_bytes().unwrap().len(), 105 * ty.bytes_per_pixel());
        assert!(t.as_bytes().unwrap().iter().all(|&b| b == 0));
        t.as_mut_bytes().unwrap()[0] = 1;
    }
}

#[test]
#[should_panic(expected = "zero dimension")]
fn zeros_panics_on_zero_dimension() {
    let _ = DlTensor::zeros([1, 0, 1], PixelType::UInt8);
}

#[test]
fn to_owned_is_an_independent_aligned_copy() {
    let t = DlTensor::from_vec([1, 2, 2], vec![1u16, 2, 3, 4]).unwrap();
    let mut c = t.to_owned();
    assert_invariants(&c);
    assert_eq!(c.data_ptr() as usize % BUFFER_ALIGN, 0);
    assert_ne!(c.data_ptr(), t.data_ptr());
    c.as_mut_slice::<u16>().unwrap()[0] = 99;
    assert_eq!(u16_values(&t), vec![1, 2, 3, 4]);
    assert_eq!(u16_values(&c), vec![99, 2, 3, 4]);
}

// ── Accessors ───────────────────────────────────────────────────────────────────────

#[test]
fn typed_accessors_reject_dtype_mismatch() {
    let mut t = DlTensor::zeros([1, 2, 2], PixelType::UInt16);
    assert!(is_invalid_input(&t.as_slice::<i16>()));
    assert!(is_invalid_input(&t.as_slice::<u8>()));
    assert!(is_invalid_input(&t.as_mut_slice::<u32>()));
    assert!(t.as_slice::<u16>().is_ok());
    t.as_mut_slice::<u16>().unwrap()[3] = 7;
    assert_eq!(u16_values(&t), vec![0, 0, 0, 7]);
}

#[test]
fn mutable_accessors_reject_read_only() {
    let spec = Spec {
        flags: DLPACK_FLAG_BITMASK_READ_ONLY,
        ..Spec::u16([1, 2, 3])
    };
    let (t, count, _) = import_versioned(&spec);
    let mut t = t.unwrap();
    assert!(t.is_read_only());
    assert!(t.as_bytes().is_ok());
    assert!(t.as_slice::<u16>().is_ok());
    assert!(is_invalid_input(&t.as_mut_bytes()));
    assert!(is_invalid_input(&t.as_mut_slice::<u16>()));
    let mut writable = t.to_owned();
    assert!(!writable.is_read_only());
    writable.as_mut_slice::<u16>().unwrap()[0] = 5;
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn data_accessors_reject_non_cpu() {
    let spec = Spec {
        device: DLDevice {
            device_type: DLDeviceType::CUDA,
            device_id: 0,
        },
        ..Spec::u16([1, 2, 2])
    };
    let (t, count, _) = import_versioned(&spec);
    let mut t = t.unwrap();
    assert_eq!(t.device().device_type, DLDeviceType::CUDA);
    assert_eq!(t.shape(), [1, 2, 2]);
    assert!(is_invalid_input(&t.as_bytes()));
    assert!(is_invalid_input(&t.as_slice::<u16>()));
    assert!(is_invalid_input(&t.as_mut_bytes()));
    assert!(is_invalid_input(&t.as_mut_slice::<u16>()));
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
#[should_panic(expected = "not the CPU")]
fn to_owned_panics_on_non_cpu() {
    let spec = Spec {
        device: DLDevice {
            device_type: DLDeviceType::CUDA,
            device_id: 0,
        },
        ..Spec::u16([1, 1, 1])
    };
    let t = import_versioned(&spec).0.unwrap();
    let _ = t.to_owned();
}

// ── Raw ownership ───────────────────────────────────────────────────────────────────

#[test]
fn into_raw_and_from_raw_round_trip_library_tensor_without_copy() {
    let t = DlTensor::from_vec([2, 2, 2], (0u16..8).collect()).unwrap();
    let data = t.data_ptr();
    let raw = t.into_raw();
    // SAFETY: `raw` came from `into_raw` and is handed back once.
    let back = unsafe { DlTensor::from_raw(raw) }.unwrap();
    assert_eq!(back.managed, raw);
    assert_eq!(back.data_ptr(), data);
    assert_eq!(u16_values(&back), (0..8).collect::<Vec<_>>());
}

#[test]
fn into_raw_transfers_deleter_duty_to_consumer() {
    let (t, count, _) = import_versioned(&Spec::u16([1, 2, 2]));
    let raw = t.unwrap().into_raw();
    assert_eq!(deletes(&count), 0, "into_raw must not delete");
    // SAFETY: the consumer now owns `raw` and calls its deleter once.
    unsafe { (raw.as_ref().deleter.unwrap())(raw.as_ptr()) };
    assert_eq!(deletes(&count), 1);
}

#[test]
fn library_tensor_into_raw_is_a_valid_versioned_tensor() {
    let t = DlTensor::zeros([3, 4, 5], PixelType::Int32);
    let raw = t.into_raw();
    // SAFETY: `raw` is live until its deleter runs below.
    unsafe {
        let m = raw.as_ref();
        assert_eq!(m.version, DLPackVersion::CURRENT);
        assert_eq!(m.flags, 0);
        assert_eq!(m.dl_tensor.ndim, 3);
        assert_eq!(ptr::read(m.dl_tensor.shape.cast::<[i64; 3]>()), [3, 4, 5]);
        assert_eq!(
            ptr::read(m.dl_tensor.strides.cast::<[i64; 3]>()),
            [20, 5, 1]
        );
        assert_eq!(m.dl_tensor.data as usize % BUFFER_ALIGN, 0);
        (m.deleter.unwrap())(raw.as_ptr());
    }
}

// ── Import: zero-copy paths ─────────────────────────────────────────────────────────

#[test]
fn import_compact_aligned_versioned_is_zero_copy() {
    let (t, count, first) = import_versioned(&Spec::u16([2, 3, 4]));
    let t = t.unwrap();
    assert_invariants(&t);
    assert_eq!(t.data_ptr() as *const u8, first);
    assert_eq!(u16_values(&t), (0..24).collect::<Vec<_>>());
    assert_eq!(deletes(&count), 0);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_honors_aligned_byte_offset_without_copy() {
    let spec = Spec {
        byte_offset: 8,
        ..Spec::u16([1, 2, 2])
    };
    let (t, count, first) = import_versioned(&spec);
    let t = t.unwrap();
    assert_eq!(t.data_ptr() as *const u8, first);
    assert_eq!(u16_values(&t), vec![0, 1, 2, 3]);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_null_strides_is_shimmed_without_copy() {
    let spec = Spec {
        strides: None,
        ..Spec::u16([2, 2, 3])
    };
    let (t, count, first) = import_versioned(&spec);
    let t = t.unwrap();
    assert_invariants(&t); // strides now populated
    assert_eq!(t.data_ptr() as *const u8, first);
    assert_eq!(deletes(&count), 0);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_unit_dim_with_arbitrary_stride_is_shimmed_without_copy() {
    let spec = Spec {
        strides: Some(vec![12345, 3, 1]),
        ..Spec::u16([1, 2, 3])
    };
    let (t, count, first) = import_versioned(&spec);
    let t = t.unwrap();
    assert_invariants(&t);
    assert_eq!(t.data_ptr() as *const u8, first);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_legacy_is_wrapped_in_versioned_shim() {
    let (t, count, first) = import_legacy(&Spec::u16([1, 3, 2]));
    let t = t.unwrap();
    assert_invariants(&t);
    assert_eq!(t.data_ptr() as *const u8, first);
    assert_eq!(t.managed_ref().version, DLPackVersion::CURRENT);
    assert_eq!(u16_values(&t), (0..6).collect::<Vec<_>>());
    assert_eq!(deletes(&count), 0);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_legacy_shim_into_raw_deleter_calls_legacy_deleter_once() {
    let (t, count, _) = import_legacy(&Spec::u16([1, 1, 4]));
    let raw = t.unwrap().into_raw();
    assert_eq!(deletes(&count), 0);
    // SAFETY: consumer owns `raw`.
    unsafe { (raw.as_ref().deleter.unwrap())(raw.as_ptr()) };
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_accepts_minor_version_other_than_current() {
    let spec = Spec {
        version: DLPackVersion { major: 1, minor: 0 },
        ..Spec::u16([1, 1, 2])
    };
    let (t, count, _) = import_versioned(&spec);
    drop(t.unwrap());
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_with_null_deleter_never_calls_one() {
    let spec = Spec {
        has_deleter: false,
        ..Spec::u16([1, 1, 2])
    };
    let (p, count, _) = produce(&spec);
    // SAFETY: live tensor handed over once.
    let t = unsafe { DlTensor::from_raw(p) }.unwrap();
    drop(t);
    assert_eq!(deletes(&count), 0);
    // Free the producer allocation ourselves (the NULL deleter means "nothing to do").
    unsafe { versioned_deleter(p.as_ptr()) };
}

// ── Import: normalization copies ────────────────────────────────────────────────────

/// `[1, 2, 3]` u16 stored transposed (column-major in rows/cols): logical (r, c) lives
/// at memory index c·2 + r.
fn transposed_spec() -> Spec {
    let mem: [u16; 6] = [0, 3, 1, 4, 2, 5]; // logical row-major values 0..6
    Spec {
        strides: Some(vec![6, 1, 2]),
        bytes: mem.iter().flat_map(|v| v.to_ne_bytes()).collect(),
        ..Spec::u16([1, 2, 3])
    }
}

#[test]
fn import_non_compact_cpu_copies_once_and_releases_foreign() {
    let (t, count, first) = import_versioned(&transposed_spec());
    let t = t.unwrap();
    assert_eq!(deletes(&count), 1, "foreign tensor released after the copy");
    assert_invariants(&t);
    assert_ne!(t.data_ptr() as *const u8, first);
    assert_eq!(t.data_ptr() as usize % BUFFER_ALIGN, 0);
    assert_eq!(u16_values(&t), vec![0, 1, 2, 3, 4, 5]);
    assert!(t.managed_ref().flags & DLPACK_FLAG_BITMASK_IS_COPIED != 0);
    assert!(!t.is_read_only());
    drop(t);
    assert_eq!(deletes(&count), 1, "foreign deleter must not run twice");
}

#[test]
fn import_negative_strides_copies_in_logical_order() {
    // [1, 2, 2] with rows reversed in memory: memory = [20, 21, 10, 11], the first
    // element is the `10` (memory index 2), and row 1 is at row stride -2.
    let mem: [u16; 4] = [20, 21, 10, 11];
    let spec = Spec {
        strides: Some(vec![4, -2, 1]),
        byte_offset: 8,
        lead: 4,
        bytes: mem.iter().flat_map(|v| v.to_ne_bytes()).collect(),
        ..Spec::u16([1, 2, 2])
    };
    let (t, count, _) = import_versioned(&spec);
    let t = t.unwrap();
    assert_eq!(deletes(&count), 1);
    assert_invariants(&t);
    assert_eq!(u16_values(&t), vec![10, 11, 20, 21]);
}

#[test]
fn import_misaligned_cpu_copies_into_aligned_buffer() {
    let spec = Spec {
        byte_offset: 1,
        ..Spec::u16([1, 2, 3])
    };
    let (t, count, first) = import_versioned(&spec);
    let t = t.unwrap();
    assert_eq!(deletes(&count), 1);
    assert_invariants(&t);
    assert_ne!(t.data_ptr() as *const u8, first);
    assert_eq!(u16_values(&t), (0..6).collect::<Vec<_>>());
}

#[test]
fn normalization_copy_preserves_read_only() {
    let spec = Spec {
        flags: DLPACK_FLAG_BITMASK_READ_ONLY,
        ..transposed_spec()
    };
    let (t, count, _) = import_versioned(&spec);
    let mut t = t.unwrap();
    assert_eq!(deletes(&count), 1);
    assert!(t.is_read_only());
    assert!(is_invalid_input(&t.as_mut_bytes()));
}

#[test]
fn import_legacy_non_compact_copies_and_releases_once() {
    let (t, count, _) = import_legacy(&transposed_spec());
    let t = t.unwrap();
    assert_eq!(deletes(&count), 1);
    assert_eq!(u16_values(&t), vec![0, 1, 2, 3, 4, 5]);
    drop(t);
    assert_eq!(deletes(&count), 1);
}

// ── Import: rejections (deleter runs exactly once) ──────────────────────────────────

fn assert_rejected(spec: Spec, want_unsupported: bool) {
    let (r, count, _) = import_versioned(&spec);
    if want_unsupported {
        assert!(is_unsupported(&r), "{r:?}");
    } else {
        assert!(is_invalid_input(&r), "{r:?}");
    }
    assert_eq!(
        deletes(&count),
        1,
        "deleter must run once on import failure"
    );
}

#[test]
fn import_wrong_major_version_is_unsupported_and_deleted() {
    for major in [0, 2] {
        assert_rejected(
            Spec {
                version: DLPackVersion { major, minor: 0 },
                ..Spec::u16([1, 1, 1])
            },
            true,
        );
    }
}

#[test]
fn import_wrong_major_version_checked_before_rank() {
    // A future major version may change the layout, so nothing past `version` is read.
    assert_rejected(
        Spec {
            version: DLPackVersion { major: 2, minor: 0 },
            shape: vec![4],
            strides: Some(vec![1]),
            ..Spec::u16([1, 1, 4])
        },
        true,
    );
}

#[test]
fn import_wrong_rank_is_invalid_input() {
    let base = Spec::u16([1, 2, 3]);
    assert_rejected(
        Spec {
            shape: vec![2, 3],
            strides: Some(vec![3, 1]),
            ..base
        },
        false,
    );
    let base = Spec::u16([1, 2, 3]);
    assert_rejected(
        Spec {
            shape: vec![1, 1, 2, 3],
            strides: Some(vec![6, 6, 3, 1]),
            ..base
        },
        false,
    );
}

#[test]
fn import_zero_or_negative_dimension_is_invalid_input() {
    for shape in [vec![1, 0, 3], vec![1, -2, 3]] {
        assert_rejected(
            Spec {
                shape,
                strides: Some(vec![3, 3, 1]),
                bytes: vec![],
                ..Spec::u16([1, 1, 1])
            },
            false,
        );
    }
}

#[test]
fn import_unmapped_dtype_is_unsupported() {
    assert_rejected(
        Spec {
            dtype: DLDataType::scalar(DLDataTypeCode::FLOAT, 16),
            ..Spec::u16([1, 1, 2])
        },
        true,
    );
    assert_rejected(
        Spec {
            dtype: DLDataType {
                code: DLDataTypeCode::UINT,
                bits: 16,
                lanes: 2,
            },
            ..Spec::u16([1, 1, 2])
        },
        true,
    );
}

#[test]
fn import_rank_checked_before_dtype() {
    assert_rejected(
        Spec {
            shape: vec![2],
            strides: Some(vec![1]),
            dtype: DLDataType::scalar(DLDataTypeCode::BFLOAT, 16),
            ..Spec::u16([1, 1, 2])
        },
        false,
    );
}

#[test]
fn import_non_cpu_non_compact_is_invalid_input() {
    assert_rejected(
        Spec {
            device: DLDevice {
                device_type: DLDeviceType::CUDA,
                device_id: 1,
            },
            ..transposed_spec()
        },
        false,
    );
}

#[test]
fn import_non_cpu_misaligned_is_invalid_input() {
    assert_rejected(
        Spec {
            device: DLDevice {
                device_type: DLDeviceType::CUDA,
                device_id: 0,
            },
            byte_offset: 1,
            ..Spec::u16([1, 1, 2])
        },
        false,
    );
}

#[test]
fn import_legacy_rejection_calls_legacy_deleter_once() {
    let spec = Spec {
        shape: vec![2, 2],
        strides: Some(vec![2, 1]),
        ..Spec::u16([1, 2, 2])
    };
    let (r, count, _) = import_legacy(&spec);
    assert!(is_invalid_input(&r));
    assert_eq!(deletes(&count), 1);
}

#[test]
fn import_null_data_is_invalid_input() {
    let (p, count, _) = produce(&Spec::u16([1, 1, 1]));
    // SAFETY: test-only mutation of a tensor we still own.
    unsafe { (*p.as_ptr()).dl_tensor.data = ptr::null_mut() };
    // SAFETY: handed over once.
    let r = unsafe { DlTensor::from_raw(p) };
    assert!(is_invalid_input(&r));
    assert_eq!(deletes(&count), 1);
}

// ── Helpers ─────────────────────────────────────────────────────────────────────────

#[test]
fn compactness_ignores_unit_dims_only() {
    assert!(is_compact_ignoring_unit_dims(&[6, 3, 1], &[2, 2, 3]));
    assert!(is_compact_ignoring_unit_dims(&[99, 3, 1], &[1, 2, 3]));
    assert!(is_compact_ignoring_unit_dims(&[2, 1, 0], &[3, 2, 1]));
    assert!(!is_compact_ignoring_unit_dims(&[6, 1, 2], &[1, 2, 3]));
    assert!(!is_compact_ignoring_unit_dims(&[12, 4, 1], &[2, 2, 3]));
}
