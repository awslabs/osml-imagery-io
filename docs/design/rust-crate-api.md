# Rust Crate API and the Pixel Boundary

osml-imagery-io is published as a Rust crate, `osml-imagery-io`, as well as a Python
package. This document describes the crate's public contract for consumers that embed
it directly, such as query engines, tile services, and dataframe plugins. It covers how
bytes reach the library, how pixels leave it (`DlTensor`, a DLPack tensor), how pixels map
to Arrow when an engine stores them in a column, and which responsibilities belong to the
library and which to the engine.

The Python package is a thin translation layer over the same crate; the last section
describes how the boundary appears in Python.

## Crates

| Crate | Published | Role |
|---|---|---|
| `osml-imagery-io` | crates.io | The library: formats, codecs, traits, `open` / `create`, `DlTensor`. No pyo3 or numpy in its dependency graph |
| `osml-openjpeg-sys`, `osml-libjpeg-turbo-sys`, `osml-libtiff-sys` | crates.io (transitional) | Raw C declarations and linking for one native library each (see {doc}`native-library-ffi`) |
| `osml-imagery-io-py` | no (inside the PyPI wheel) | PyO3 bindings, built by maturin as `aws.osml.io._io` |

Consumers depend on `osml-imagery-io` alone. It never names a `-sys` type in a public
signature, so the `-sys` crates are implementation details.

**One version for every artifact.** The four crates and the wheel share one version and
are released together; core pins its `-sys` crates at exactly that version. The crate
stays 0.x until engine use has exercised the public surface: under Cargo's convention,
0.3.z releases are compatible with each other and 0.4 may break.

### Features

One cargo feature per format, all on by default and additive: `tiff`, `jpeg2000`,
`jpeg`, `png`, `dted`, `nitf`, plus `jpeg-12bit` (off, unfinished). Feature names are
public API and name capabilities, not implementations, so replacing a C library with a
pure-Rust one would not change them.

- NITF's compressed blocks follow the codec features: `IC = C8`/`M8` decode when
  `jpeg2000` is on, `C3`/`M3` when `jpeg` is on. Uncompressed NITF always works.
- `Format` variants exist regardless of features. Opening or creating a compiled-out
  format returns `ErrorKind::Unsupported` naming the missing feature, so a consumer's
  `match` never depends on features another crate enables.
- How the native libraries are linked is not a feature. The final binary decides,
  through each `-sys` crate's environment variables; the library never forces static
  linking on an application that may already link the same C libraries.

### No ambient configuration

The crate reads no environment variables, holds no process-global mutable state, and
keeps no global caches. Every behavior is set per call or per handle, through
`OpenOptions` / `CreateOptions` and state owned by each `ByteSource`. Two engines in one
process, or one in a multi-tenant sandbox, therefore cannot affect each other through the
library. `scripts/check-no-ambient-config.sh` enforces this in CI. The `-sys` build
scripts are exempt; they run at build time.

Custom NITF TRE and DES definitions, which the Python package finds through the
`OSML_IO_STRUCTURE_PATH` environment variable, reach the crate through a
`structures::StructureRegistry` passed to `OpenOptions::structures` or
`CreateOptions::structures`. One registry may be shared by many opens; it caches each
definition it parses.

## Bytes In and Out

### Sources

A `ByteSource` is the bytes of one file: a memory-mapped path, in-memory `Bytes`, or a
caller's `RangeReader`.

```rust
pub trait RangeReader: Send + Sync {
    fn len(&self) -> u64;
    fn get_bytes(&self, range: Range<u64>) -> Result<Bytes, Error>;
    fn get_byte_ranges(&self, ranges: &[Range<u64>]) -> Result<Vec<Bytes>, Error>; // default: sequential
}
```

The shape follows the Rust byte-range convention (parquet's `ChunkReader`, object_store's
`get_range` / `get_ranges`): reads take `&self` on a `Send + Sync` source, ranges are
absolute `Range<u64>` offsets, and responses are `bytes::Bytes`, so an object-store
response passes through the library's cache without a copy. `bytes::Bytes` is the only
third-party type in the public API.

- `get_bytes` returns exactly the requested length or an error. The library requests
  only ranges within `0..len()`.
- `get_byte_ranges` returns one `Bytes` per range, in order. Transports override it to
  issue a batch concurrently; the library groups a block's scattered pieces (JPEG 2000
  tile-parts, for example) into one call.
- Methods may be called from several threads at once.
- Transport failures are reported with `Error::transport(e)`, which keeps the
  transport's own error reachable through `source()`.
- The API is synchronous, because the codecs are blocking C calls. An async consumer
  blocks on its own runtime inside the transport and calls the library from a
  blocking-task pool.

The library owns IO **strategy**: which byte ranges a tile needs, header prefetch sized
per format, and range coalescing. The transport owns IO **transport**: how a range
request is issued. A `RangeReader` never needs to know the file format.

**Format detection** reads the first 16 bytes. The order is an explicit format, then
magic bytes, then the file extension, so detection works for nameless sources and magic
bytes outrank a wrong extension.

### Sinks

A `ByteSink` is a path, memory, or a caller's `StreamWriter`:

```rust
pub trait StreamWriter: Write + Send {
    fn finish(self: Box<Self>) -> io::Result<()> { Ok(()) } // commit
    fn abort(self: Box<Self>) {}                            // discard
}
```

Exactly one of `finish` or `abort` ends a sink, and the library makes the call:
`DatasetWriter::close` finishes every sink and reports commit errors; any failure, or
dropping the writer without `close`, aborts instead, so a partial object is never
committed. A sink may receive any number of writes between creation and close. Today
every format writer assembles its output in memory and writes it once at `close`; that is
a limitation of the current writers, not of the sink contract. `close` returns one
`SinkOutput` per sink, and a memory sink's output is the file's `Bytes`.

### Errors

`Error` is an opaque struct with a `#[non_exhaustive]` `ErrorKind` (`Io`, `Transport`,
`InvalidData`, `Unsupported`, `NotFound`, `OutOfRange`, `InvalidInput`, `Encode`), the
`std::io::Error` pattern. Callers branch on `kind()`; messages and context may change
between releases.

## `DlTensor`: the Pixel Boundary

`get_block` and `read_window` return, and the write path accepts, a `DlTensor`: a
library-owned handle to one DLPack managed tensor (`DLManagedTensorVersioned`, DLPack
1.3). It is an exchange type, not a compute type. Pixels leave the library through it,
and callers move them into their own array types and kernels. The DLPack ABI structs
are written in-house in `tensor::`, so no third-party DLPack crate is part of the API.

### Ownership

In C++ terms, a `DlTensor` is `std::unique_ptr<DLManagedTensorVersioned, CallDeleter>`
with `std::span`-style accessors.

- It is not `Clone`, so `&mut DlTensor` is exclusive access. Read-only sharing is
  `Arc<DlTensor>`. Copies are always explicit (`to_owned`).
- Dropping it calls the tensor's deleter exactly once.
- `into_raw` hands ownership to a C consumer without allocating. `from_raw` and
  `from_raw_legacy` take ownership of a foreign tensor, and are the only `unsafe` in the
  tensor API.
- It is `Send + Sync`. `from_raw`'s safety contract requires a deleter callable from any
  thread and a producer that does not mutate the memory while the `DlTensor` lives.

### Invariants

Every `DlTensor`, whoever produced it, is:

1. **Rank 3**, `[bands, rows, cols]` (CHW); a single band is `[1, rows, cols]`.
2. **Non-empty**: every dimension is at least 1, so the data pointer is non-NULL.
3. **Compact row-major**: strides `[rows·cols, cols, 1]`, populated as DLPack ≥ 1.2
   requires.
4. **Element-aligned**: typed slices are always sound. Buffers the library allocates are
   64-byte aligned, Arrow's recommended alignment.

Tensors returned by `get_block` are also:

- exactly the block's pixels: edge blocks are smaller than the nominal block size;
- compact for band subsets too: bands `[2, 0]` give `[2, rows, cols]` in that order;
- native-endian, with the dtype given by the image's `PixelType`;
- writable (`READ_ONLY` clear), because every call returns a new buffer;
- on the CPU (`kDLCPU`). A future GPU decoder would return device tensors through the
  same type.

| `PixelType` | DLPack dtype (code, bits; lanes = 1) |
|---|---|
| `UInt8`, `UInt16`, `UInt32` | `kDLUInt`, 8 / 16 / 32 |
| `Int8`, `Int16`, `Int32` | `kDLInt`, 8 / 16 / 32 |
| `Float32`, `Float64` | `kDLFloat`, 32 / 64 |
| `Complex64` (two `f32`; numpy `complex64`) | `kDLComplex`, 64 |

NITF 12-bit samples are `u16`; 1-, 2-, and 4-bit samples are unpacked to one `u8` each.
`Complex64` is produced by NITF `PVTYPE = C`. SICD stores I/Q as two real bands, so a SICD
block is a 2-band real tensor.

Batches are not a rank-4 `DlTensor`; keeping rank 3 an invariant means no accessor has to
handle a rank it almost never sees.

### Accessors and conversion

`shape`, `dtype`, `pixel_type`, `device`, `is_read_only`, and `len` describe a tensor.
`as_bytes`, `as_slice::<T>`, and their `mut` forms return the data; they fail on a
non-CPU tensor or a dtype that does not match `T`, and the mutable ones on a read-only
tensor, but never on alignment. `T` is a sealed `Element` trait implemented for the nine
element types, with `[f32; 2]` for `Complex64` (layout-compatible with
`num_complex::Complex32`).

There is no `strides()`: with rank 3 and compact strides as invariants it carries no
information. The layout guarantee makes conversion to another array type one line, for
example an `ndarray` view:

```rust
let s = t.shape();
let view = ndarray::ArrayView3::from_shape((s[0], s[1], s[2]), t.as_slice::<u16>()?)?;
```

Construction: `from_vec` keeps the caller's `Vec<T>` without copying; `from_bytes`
copies once into an aligned buffer (a `Vec<u8>` carries no alignment guarantee); `zeros`
allocates.

### Import

Foreign tensors become `DlTensor`s only through `from_raw` / `from_raw_legacy`, or in
Python through any `__dlpack__` object. Import checks, in order:

1. **Version**: a DLPack major version other than 1 is released and rejected
   (`Unsupported`). A legacy `DLManagedTensor` is wrapped in a versioned shim.
2. **Shape**: rank 3 with every dimension ≥ 1, else `InvalidInput`.
3. **Dtype**: must map to a `PixelType`, else `Unsupported`.
4. **Normalization (CPU only)**: non-compact strides or a misaligned pointer are copied
   once into a compact, 64-byte-aligned buffer, and the foreign tensor is released. This
   is the import path's one documented copy. A non-CPU tensor must already be compact.
5. **Flags**: `READ_ONLY` makes the mutable accessors fail; `to_owned` gives a writable
   copy.

## Raw-Tile Access

For consumers that fetch compressed tiles themselves (virtual-Zarr indexes, caller-side
decode, decode state shipped to another process), an image provider offers:

- `tile_index()`: a `codec::TileIndex` mapping each chunk, `(row, col, band)` with an
  explicit band axis, to the byte ranges of its bytes in the source file. A chunk holds
  every band (`band: None`: chunky TIFF, JPEG 2000, NITF `IMODE` B/P/R) or one band
  (`band: Some(b)`: planar TIFF, NITF `IMODE = S`); one index never mixes the two.
- `codec_config()`: an opaque `codec::CodecConfig`, serializable to a token with
  `to_bytes` / `from_bytes`.
- `codec::decode_tile(&config, &bytes)`: decodes one chunk's bytes to a `DlTensor` with
  `get_block`'s guarantees.

**Codec configs are trusted input.** Decoding allocates the block size the config
declares before it reads the chunk, and `CodecConfig::from_bytes` validates a token's
structure, not the sizes it declares. A hostile token, for example from an untrusted
tile index, can therefore request an arbitrarily large allocation and abort the process.
Build configs from `codec_config()`, or accept tokens only from trusted sources. Chunk
bytes may be untrusted: malformed data is an error, not a crash.

## Arrow Mapping

Arrow conversion is the engine's job. It is needed only when pixels are stored in a
column. The library publishes this mapping and tests it, but its API contains no Arrow
type and no Arrow ABI, so an Arrow major-version bump never breaks it.

A tile maps to one value of the canonical `arrow.fixed_shape_tensor` extension type:

| `arrow.fixed_shape_tensor` field | Value |
|---|---|
| storage | `FixedSizeList<T, bands·rows·cols>`, `T` from the DLPack dtype |
| `shape` | `[bands, rows, cols]` |
| `dim_names` | `["band", "y", "x"]` |
| `permutation` | absent: the data is already row-major CHW |

- **Zero copy per tile.** An arrow-rs consumer wraps the tensor's buffer with
  `Buffer::from_custom_allocation(ptr, len, owner)`, keeping the `DlTensor` as the owner,
  so the deleter runs after the last Arrow reference is dropped. polars-arrow and
  nanoarrow have equivalent foreign-buffer constructors. A multi-row column needs its
  tiles in one contiguous values buffer, so building one copies.
- **Outside the mapping:** `Complex64`, because Arrow has no complex type. Pad pixels stay
  sentinel values, not Arrow nulls; `pad_pixel_value()` travels in the tile descriptor.
- **Write the extension metadata yourself.** arrow-rs 60's
  `arrow_schema::extension::FixedShapeTensor` does not conform to the specification: it
  writes the optional key as `"permutations": null` (the specification's key is
  `permutation`) and cannot parse that output back. Engines should write
  `{"shape":[b,r,c],"dim_names":["band","y","x"]}` directly.

The worked reference converter is `crates/osml-imagery-io/tests/arrow_mapping.rs`. It
checks pointer identity (no copy), the `FixedSizeList` values for every real dtype and for
decoded NITF blocks including band subsets, the metadata, the deleter running exactly
once after the last Arrow reference, the multi-row copy, and that `Complex64` is
rejected. Arrow crates are only dev-dependencies of core.

## The Library and the Engine

| osml-imagery-io owns | The engine owns |
|---|---|
| Decode and encode; format structure | Transport (implements `RangeReader` / `StreamWriter`) |
| Tiling and assembly | Lazy fusion, operator chaining |
| Prefetch and range-coalescing strategy | Spill files, worker tile cache |
| Metadata parsing and exposure | Partitioning, shuffle, scheduling |
| The pixel boundary (DLPack in and out); the Arrow mapping | Converting pixels to Arrow for storage |

**Tile descriptors are built by the engine.** The table an engine shuffles holds scalar
columns (source URI, block coordinates, resolution level, footprint, dtype, band count,
shape, pad value) and no pixels, so images of different dtypes and shapes coexist. The
library adds no descriptor API: a descriptor comes from public provider properties
(`block_grid_size`, block shape, `num_resolution_levels`, `pixel_value_type`,
`pad_pixel_value`, metadata) combined with the engine's own schema. Ground footprints need
geolocation (RPCs, sensor models, GeoTIFF transforms), which is outside this library; it
exposes the metadata they are computed from. Reduced-resolution geometry is derived by the
caller: each level halves the image and block dimensions, rounding up (a JPEG 2000
codestream with an image origin `x0` that is not a multiple of `2^level` is
`ceil((x0 + width) / 2^level) - ceil(x0 / 2^level)` wide instead).

**Pixels materialize transiently**, inside an operator, one tile or a small batch at a
time. To survive a shuffle, the engine caches open readers and co-locates tiles of one
image. Readers are shareable: providers are `Send + Sync`, and range reads go through
`&self`.

**Results.** The library's obligation on output is to accept pixels plus metadata and
write a valid raster, so stage *N*'s output is a valid input to stage *N + 1*:

| Tier | Mechanism | Owner |
|---|---|---|
| Fused / lazy | Never materialize; chain operators in the worker | Engine |
| Spill / tile cache | Arrow IPC, uncompressed, memory-mapped | Engine |
| Durable | COG or NITF through `DatasetWriter` | Library |

Neither DLPack nor the Arrow C Data Interface is a spill format; both are in-process
exchange ABIs.

**No C API.** The motivating engines consume Rust directly (Polars plugins are Rust;
DuckDB loadable extensions can be written in Rust), and a C API would be a second public
contract with ABI obligations. The Rust API keeps C-friendly shapes so one can be added
later as a thin crate: `DlTensor::into_raw` / `from_raw` are already C ABI, `RangeReader`
and `StreamWriter` map to callback structs, `ErrorKind` maps to integer codes, and
metadata serializes to JSON.

## In Python

The Python package translates Python types to the crate's types and nothing else:

- `get_block` and `read_window` return a NumPy array built over the `DlTensor`'s buffer,
  without copying. The array's `base` is an object that owns the tensor. NumPy arrays
  implement `__dlpack__`, so `torch.from_dlpack(block)` also shares the buffer.
- `set_block` and `set_full_image` accept any `__dlpack__` object (NumPy, including
  non-contiguous arrays, PyTorch, JAX). A device array is first requested as a host copy.
  The data is copied once, so one array can be refilled and passed for every block; a
  capsule flagged `IS_COPIED` (a copy the producer made for this call, such as the host
  copy) is stored as-is. The
  binding reshapes a 2-D or flat array for a one-band image before import; the Rust
  import stays strict.
- Every Python producer's deleter is wrapped to acquire the GIL, because DLPack does not
  promise thread-safe deleters.
- Python URLs, fsspec filesystems, and file-like objects become `RangeReader` and
  `StreamWriter` implementations inside the bindings.
- The convenience functions (`imread`, `imsave`, `iminfo`, `tiles`) are Python-only;
  `imread(window=…)` is implemented over `read_window`.
