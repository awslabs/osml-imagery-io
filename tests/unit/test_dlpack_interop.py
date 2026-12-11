"""DLPack pixel boundary in the Python bindings.

``get_block`` returns a zero-copy ``numpy.ndarray`` over the decoded buffer, whose
``base`` owns it. ``set_block`` / ``set_full_image`` (and duck-typed providers'
``get_block`` results) accept any object implementing ``__dlpack__`` and copy once,
except a buffer the producer copied solely for this consumer (``IS_COPIED``).

The producers here are numpy itself plus small wrapper classes that reproduce the
capsule shapes other producers emit, so no path depends on an optional library:

- ``Versioned``: forwards ``max_version`` (numpy >= 2.1, torch >= 2.4) and returns a
  ``dltensor_versioned`` capsule.
- ``LegacyOnly``: rejects ``max_version`` (numpy < 2.1, older torch) and
  returns a legacy ``dltensor`` capsule.
- ``FakeDevice``: reports a CUDA device and serves the host-copy request
  ``__dlpack__(dl_device=(kDLCPU, 0), copy=True)``, as torch does for a CUDA tensor.
"""

from pathlib import Path

import numpy as np
import pytest
from aws.osml.io import IO, BufferedImageAssetProvider, PixelType

FIXTURE = Path("data/unit/nitf21-8x8-2band-complex64-nc.ntf")

KDL_CPU = 1
KDL_CUDA = 2

# ``Versioned`` and ``FakeDevice`` forward ``max_version``/``dl_device``/``copy`` to
# numpy's own ``__dlpack__``, which accepts them only from numpy 2.1. The legacy-capsule
# fallback those producers would exercise on older numpy is covered by ``LegacyOnly``.
_NUMPY_VERSIONED_DLPACK = tuple(int(p) for p in np.__version__.split(".")[:2]) >= (2, 1)
requires_numpy_versioned_dlpack = pytest.mark.skipif(
    not _NUMPY_VERSIONED_DLPACK, reason="numpy < 2.1: __dlpack__ does not accept max_version"
)


class Versioned:
    def __init__(self, arr):
        self.arr = arr
        self.calls = []

    def __dlpack__(self, *, stream=None, max_version=None, dl_device=None, copy=None):
        self.calls.append(max_version)
        return self.arr.__dlpack__(max_version=max_version)

    def __dlpack_device__(self):
        return self.arr.__dlpack_device__()


class LegacyOnly:
    def __init__(self, arr):
        self.arr = arr
        self.calls = 0

    def __dlpack__(self, *, stream=None):
        self.calls += 1
        return self.arr.__dlpack__()

    def __dlpack_device__(self):
        return self.arr.__dlpack_device__()


class FakeDevice:
    def __init__(self, arr, comply=True):
        self.arr = arr
        self.comply = comply
        self.requests = []

    def __dlpack_device__(self):
        return (KDL_CUDA, 0)

    def __dlpack__(self, *, stream=None, max_version=None, dl_device=None, copy=None):
        self.requests.append((dl_device, copy))
        if self.comply and dl_device == (KDL_CPU, 0) and copy:
            return self.arr.__dlpack__(max_version=max_version, dl_device=dl_device, copy=True)
        raise BufferError("cannot export a device tensor to the CPU")


def make_provider(rows=8, cols=8, bands=1, block=8, pixel_type=PixelType.UInt16):
    return BufferedImageAssetProvider.create(
        key="image:0",
        num_columns=cols,
        num_rows=rows,
        num_bands=bands,
        block_width=block,
        block_height=block,
        pixel_type=pixel_type,
    )


def chw(bands=1, rows=8, cols=8, dtype=np.uint16, offset=0):
    return (np.arange(bands * rows * cols) + offset).astype(dtype).reshape(bands, rows, cols)


# ── get_block: zero-copy out ─────────────────────────────────────────────────────────


@pytest.fixture
def file_image():
    reader = IO.open([str(FIXTURE)], "r")
    yield reader.get_asset("image:0")
    reader.close()


def test_get_block_is_a_view_owned_by_base(file_image):
    block = file_image.get_block(0, 0)
    assert block.dtype == np.complex64
    assert block.shape == (2, 8, 8)
    assert not block.flags.owndata
    assert type(block.base).__name__ == "_TensorBuffer"
    assert block.flags.writeable
    assert block.flags.c_contiguous
    assert block.flags.aligned


def test_get_block_buffers_are_independent(file_image):
    a = file_image.get_block(0, 0)
    b = file_image.get_block(0, 0)
    assert a.ctypes.data != b.ctypes.data
    a[...] = 0
    assert np.any(b != 0)
    assert np.array_equal(b, file_image.get_block(0, 0))


def test_get_block_buffer_outlives_provider_and_reader():
    reader = IO.open([str(FIXTURE)], "r")
    block = reader.get_asset("image:0").get_block(0, 0)
    expected = block.copy()
    view = block[1]
    reader.close()
    del reader, block
    assert np.array_equal(view, expected[1])


def test_get_block_round_trips_through_dlpack(file_image):
    block = file_image.get_block(0, 0)
    shared = np.from_dlpack(block)
    assert shared.ctypes.data == block.ctypes.data


def test_buffered_get_block_is_zero_copy_view():
    provider = make_provider()
    provider.set_block(0, 0, chw())
    block = provider.get_block(0, 0)
    assert type(block.base).__name__ == "_TensorBuffer"
    assert block.flags.writeable
    assert np.array_equal(block, chw())


# ── set_block / set_full_image: __dlpack__ in ───────────────────────────────────────


def test_set_block_accepts_non_contiguous_numpy():
    provider = make_provider()
    src = chw(rows=16, cols=16)[:, ::2, ::-2]
    assert not src.flags.c_contiguous
    provider.set_block(0, 0, src)
    assert np.array_equal(provider.get_block(0, 0), src)


def test_set_block_accepts_transposed_hwc_input():
    provider = make_provider(bands=3, pixel_type=PixelType.UInt8)
    hwc = chw(bands=3, dtype=np.uint8).transpose(1, 2, 0).copy()
    provider.set_block(0, 0, hwc.transpose(2, 0, 1))  # a non-contiguous CHW view
    assert np.array_equal(provider.get_block(0, 0), hwc.transpose(2, 0, 1))


@pytest.mark.parametrize("shape", [(8, 8), (64,), (8, 8, 1)])
def test_set_block_reshapes_one_band_arrays(shape):
    provider = make_provider()
    provider.set_block(0, 0, chw().reshape(shape))
    assert np.array_equal(provider.get_block(0, 0), chw())


def test_set_full_image_accepts_2d_and_non_contiguous():
    provider = make_provider(rows=16, cols=16)
    full = chw(rows=16, cols=16)
    provider.set_full_image(full[0])
    assert np.array_equal(provider.get_block(1, 1), full[:, 8:, 8:])

    provider = make_provider(rows=16, cols=16)
    strided = chw(rows=32, cols=16)[:, ::2, :]
    provider.set_full_image(strided)
    assert np.array_equal(provider.get_block(1, 0), strided[:, 8:, :8])


def test_set_block_copies_so_a_reused_buffer_does_not_alias():
    provider = make_provider(rows=16, cols=16)
    buf = np.empty((1, 8, 8), dtype=np.uint16)
    for i, (r, c) in enumerate([(0, 0), (0, 1), (1, 0), (1, 1)]):
        buf[...] = i
        provider.set_block(r, c, buf)
    buf[...] = 99
    for i, (r, c) in enumerate([(0, 0), (0, 1), (1, 0), (1, 1)]):
        assert np.all(provider.get_block(r, c) == i)


def test_set_block_accepts_read_only_and_byteswapped_arrays():
    provider = make_provider(rows=16, cols=16)
    ro = chw()
    ro.flags.writeable = False
    provider.set_block(0, 0, ro)
    assert np.array_equal(provider.get_block(0, 0), ro)

    swapped = chw(offset=7).astype(">u2")
    provider.set_block(0, 1, swapped)
    assert np.array_equal(provider.get_block(0, 1), swapped)


@requires_numpy_versioned_dlpack
def test_set_block_versioned_capsule():
    provider = make_provider()
    producer = Versioned(chw())
    provider.set_block(0, 0, producer)
    assert producer.calls == [(1, 3)]
    assert np.array_equal(provider.get_block(0, 0), chw())


def test_set_block_legacy_capsule():
    provider = make_provider()
    producer = LegacyOnly(chw())
    provider.set_block(0, 0, producer)
    assert producer.calls == 1  # the max_version attempt raised TypeError first
    assert np.array_equal(provider.get_block(0, 0), chw())


@requires_numpy_versioned_dlpack
def test_set_block_device_producer_gets_host_copy_request():
    provider = make_provider()
    producer = FakeDevice(chw())
    provider.set_block(0, 0, producer)
    assert producer.requests == [((KDL_CPU, 0), True)]
    assert np.array_equal(provider.get_block(0, 0), chw())


def test_set_block_device_producer_that_cannot_copy_raises():
    provider = make_provider()
    with pytest.raises(ValueError, match="move the tensor to the CPU"):
        provider.set_block(0, 0, FakeDevice(chw(), comply=False))


def test_set_block_complex64():
    provider = make_provider(pixel_type=PixelType.Complex64)
    data = (chw(dtype=np.float32) + 1j * chw(dtype=np.float32, offset=100)).astype(np.complex64)
    provider.set_block(0, 0, data[:, :, :])
    assert np.array_equal(provider.get_block(0, 0), data)


def test_set_block_rejects_dtype_mismatch():
    provider = make_provider()
    with pytest.raises(TypeError, match="does not match"):
        provider.set_block(0, 0, chw(dtype=np.int16))


def test_set_block_rejects_non_dlpack_objects():
    provider = make_provider()
    with pytest.raises(TypeError, match="__dlpack__"):
        provider.set_block(0, 0, [[1, 2], [3, 4]])


def test_set_block_rejects_wrong_element_count():
    provider = make_provider()
    with pytest.raises(ValueError):
        provider.set_block(0, 0, np.zeros((1, 4, 4), dtype=np.uint16))


# ── Duck-typed providers' get_block results ─────────────────────────────────────────


class ReusingDuckProvider:
    """A duck-typed provider that refills one strided buffer for every block."""

    def __init__(self):
        self.key = "image:0"
        self.title = ""
        self.description = ""
        self.num_rows = 16
        self.num_columns = 16
        self.num_bands = 1
        self.num_bits_per_pixel = 16
        self.actual_bits_per_pixel = 16
        self.pixel_value_type = PixelType.UInt16
        self.num_pixels_per_block_horizontal = 8
        self.num_pixels_per_block_vertical = 8
        self.num_resolution_levels = 1
        self.pad_pixel_value = 0.0
        self._backing = np.zeros((1, 8, 16), dtype=np.uint16)

    def get_block(self, block_row, block_col, resolution_level=0, bands=None):
        view = self._backing[:, :, ::2]  # non-contiguous
        view[...] = block_row * 2 + block_col + 1
        return view


def test_duck_typed_provider_non_contiguous_reused_buffer(tmp_path):
    out = tmp_path / "duck.ntf"
    with IO.open([str(out)], "w", "nitf") as writer:
        writer.add_asset("image:0", ReusingDuckProvider(), "Image", "", ["data"])
    with IO.open([str(out)], "r") as reader:
        image = reader.get_asset("image:0")
        full = np.concatenate(
            [np.concatenate([image.get_block(r, c) for c in range(2)], axis=2) for r in range(2)],
            axis=1,
        )
    expected = np.ones((1, 16, 16), dtype=np.uint16)
    expected[:, :8, 8:] = 2
    expected[:, 8:, :8] = 3
    expected[:, 8:, 8:] = 4
    assert np.array_equal(full, expected)
