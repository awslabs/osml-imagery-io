"""Benchmark: pixel transfer across the Python boundary — ``get_block`` and ``set_block``.

These isolate the binding's own cost of moving a block between Rust and numpy, with
no codec work: a buffered (in-memory) provider's ``get_block`` hands an already
decoded block out, and its ``set_block`` takes one in. An uncompressed NITF read
adds the smallest possible decode for comparison.

``get_block`` returns the decoded buffer to numpy without copying it (through
DLPack), and ``set_block`` copies its input once with a single ``memcpy``. Builds
that convert element by element show up here as time per byte that grows with the
pixel type's size. The tests use only API that predates the DLPack boundary, so the
same file can be run against an older wheel to compare the two.

Run with::

    pytest tests/benchmark/test_bench_block_copy.py -m benchmark --benchmark-autosave
"""

import numpy as np
import pytest
from aws.osml.io import IO, AssetType, BufferedImageAssetProvider, PixelType

BANDS, ROWS, COLS = 3, 1024, 1024

PIXEL_TYPES = [
    pytest.param(PixelType.UInt8, np.uint8, id="u8"),
    pytest.param(PixelType.UInt16, np.uint16, id="u16"),
    pytest.param(PixelType.Float32, np.float32, id="f32"),
]


def _provider(pixel_type, dtype):
    provider = BufferedImageAssetProvider.create(
        key="image:0",
        num_columns=COLS,
        num_rows=ROWS,
        num_bands=BANDS,
        block_width=COLS,
        block_height=ROWS,
        pixel_type=pixel_type,
    )
    block = (np.arange(BANDS * ROWS * COLS) % 251).astype(dtype).reshape(BANDS, ROWS, COLS)
    return provider, block


def _record(benchmark, dtype):
    nbytes = BANDS * ROWS * COLS * np.dtype(dtype).itemsize
    benchmark.extra_info["block_shape"] = f"{BANDS}x{ROWS}x{COLS}"
    benchmark.extra_info["block_bytes"] = nbytes


@pytest.mark.benchmark
@pytest.mark.parametrize("pixel_type, dtype", PIXEL_TYPES)
def test_bench_buffered_get_block(benchmark, pixel_type, dtype):
    """``get_block`` on an in-memory block: Rust tensor out to numpy."""
    provider, block = _provider(pixel_type, dtype)
    provider.set_block(0, 0, block)

    result = benchmark.pedantic(lambda: provider.get_block(0, 0, 0), warmup_rounds=2, rounds=30, iterations=1)

    np.testing.assert_array_equal(result, block)
    benchmark.group = "block_copy_get"
    _record(benchmark, dtype)


@pytest.mark.benchmark
@pytest.mark.parametrize("pixel_type, dtype", PIXEL_TYPES)
def test_bench_buffered_set_block(benchmark, pixel_type, dtype):
    """``set_block`` from a contiguous numpy array: numpy in to a Rust block."""
    provider, block = _provider(pixel_type, dtype)

    benchmark.pedantic(lambda: provider.set_block(0, 0, block), warmup_rounds=2, rounds=30, iterations=1)

    np.testing.assert_array_equal(provider.get_block(0, 0, 0), block)
    benchmark.group = "block_copy_set"
    _record(benchmark, dtype)


@pytest.fixture(scope="module")
def nc_nitf(tmp_path_factory):
    """A 3x1024x1024 u16 uncompressed NITF (IC=NC, IMODE=B), one block."""
    provider, block = _provider(PixelType.UInt16, np.uint16)
    provider.set_block(0, 0, block)
    path = tmp_path_factory.mktemp("block_copy") / "nc.ntf"
    writer = IO.open([str(path)], "w", "nitf")
    writer.add_asset("image:0", provider, "Benchmark", "", ["data"])
    writer.close()
    return path, block


@pytest.mark.benchmark
def test_bench_nitf_nc_get_block(benchmark, nc_nitf):
    """``get_block`` on an opened uncompressed NITF: byte swap plus transfer."""
    path, block = nc_nitf
    reader = IO.open([str(path)], "r")
    asset = reader.get_asset(reader.get_asset_keys(asset_type=AssetType.Image)[0])

    result = benchmark.pedantic(lambda: asset.get_block(0, 0, 0), warmup_rounds=2, rounds=30, iterations=1)

    np.testing.assert_array_equal(result, block)
    reader.close()
    benchmark.group = "block_copy_nitf_nc"
    _record(benchmark, np.uint16)
