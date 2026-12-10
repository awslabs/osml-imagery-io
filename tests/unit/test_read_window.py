"""Tests for ``ImageAssetProvider.read_window`` and ``imread(window=...)`` over it."""

from pathlib import Path

import numpy as np
import pytest
from aws.osml.io import IO, AssetType, BufferedImageAssetProvider, PixelType, imread, tiles

UNIT_DATA = Path("data/unit")
TIFF_TILED = UNIT_DATA / "tiff-256x256-1band-8bit-tiled-deflate.tif"  # 2x2 blocks of 128
NITF_IMODE_S = UNIT_DATA / "nitf21-20x12-3band-16bit-nc-imode-s.ntf"  # 2x3 blocks of 8
J2K_TILED = UNIT_DATA / "j2k-128x128-1band-8bit-rpcl-interleaved.j2k"  # 2x2 tiles, 3 levels


def _first_image(dataset):
    key = dataset.get_asset_keys(asset_type=AssetType.Image)[0]
    return dataset.get_asset(key)


def _level_geometry(image, level):
    """Image and block size at ``level``: halved per level, rounding up."""

    def reduce(d):
        return -(-d // (1 << level))

    bw = image.num_pixels_per_block_horizontal or image.num_columns
    bh = image.num_pixels_per_block_vertical or image.num_rows
    return reduce(image.num_columns), reduce(image.num_rows), reduce(bw), reduce(bh)


def _naive_window(image, window, level=0, bands=None, fill=0):
    """Assemble ``window`` from every overlapping ``get_block``, per pixel region."""
    x, y, w, h = window
    width, height, bw, bh = _level_geometry(image, level)
    nb = len(bands) if bands is not None else image.num_bands
    dtype = np.dtype(image.pixel_value_type.to_numpy_dtype())
    out = np.full((nb, h, w), fill, dtype=dtype)
    rows, cols = image.block_grid_size
    for r in range(rows):
        for c in range(cols):
            x0, y0 = c * bw, r * bh
            if x0 >= x + w or y0 >= y + h or x0 + bw <= x or y0 + bh <= y:
                continue
            if not image.has_block(r, c, level):
                continue
            block = image.get_block(r, c, level, bands=bands)
            bx0, by0 = max(x, x0), max(y, y0)
            bx1 = min(x + w, x0 + block.shape[2], width)
            by1 = min(y + h, y0 + block.shape[1], height)
            if bx0 < bx1 and by0 < by1:
                out[:, by0 - y : by1 - y, bx0 - x : bx1 - x] = block[:, by0 - y0 : by1 - y0, bx0 - x0 : bx1 - x0]
    return out


class TestReadWindow:
    @pytest.mark.parametrize("path", [TIFF_TILED, NITF_IMODE_S, J2K_TILED])
    def test_matches_block_assembly(self, path):
        with IO.open([str(path)], "r") as ds:
            image = _first_image(ds)
            nb = image.num_bands
            for level in range(image.num_resolution_levels):
                width, height, bw, bh = _level_geometry(image, level)
                windows = [
                    (0, 0, width, height),
                    (max(0, bw - 3), max(0, bh - 2), 7, 5),  # straddles block corners
                    (width - 2, height - 3, 6, 9),  # past the bottom-right edge
                    (1, 0, max(1, width - 1), 1),
                ]
                for bands in (None, [nb - 1], list(range(nb))[::-1]):
                    for window in windows:
                        got = image.read_window(window, resolution_level=level, bands=bands, fill_value=7)
                        want = _naive_window(image, window, level, bands, fill=7)
                        assert got.shape == want.shape
                        assert got.dtype == want.dtype
                        np.testing.assert_array_equal(got, want, err_msg=f"{path} {level} {window}")

    def test_result_shape_dtype_and_writability(self):
        with IO.open([str(NITF_IMODE_S)], "r") as ds:
            image = _first_image(ds)
            arr = image.read_window((5, 3, 11, 4), bands=[2, 0])
            assert arr.shape == (2, 4, 11)
            assert arr.dtype == np.uint16
            assert arr.flags.c_contiguous and arr.flags.writeable
            arr[...] = 1  # writable buffer owned by the array's base

    def test_default_fill_is_pad_pixel_value(self):
        provider = BufferedImageAssetProvider.create(key="img", num_columns=4, num_rows=4, pixel_type=PixelType.Int16)
        provider.set_full_image(np.arange(16, dtype=np.int16).reshape(1, 4, 4))
        arr = provider.read_window((2, 2, 4, 4))
        pad = provider.pad_pixel_value
        assert (arr[:, 2:, :] == pad).all() and (arr[:, :, 2:] == pad).all()
        np.testing.assert_array_equal(arr[0, :2, :2], [[10, 11], [14, 15]])
        arr = provider.read_window((2, 2, 4, 4), fill_value=-5)
        assert arr[0, 3, 3] == -5

    def test_missing_blocks_take_fill(self):
        provider = BufferedImageAssetProvider.create(
            key="img", num_columns=8, num_rows=4, block_width=4, block_height=4
        )
        provider.set_block(0, 0, np.full((1, 4, 4), 3, dtype=np.uint8))
        assert not provider.has_block(0, 1)
        arr = provider.read_window((2, 1, 4, 2), fill_value=200)
        np.testing.assert_array_equal(arr[0], [[3, 3, 200, 200], [3, 3, 200, 200]])

    def test_complex64_fill_on_both_components(self):
        provider = BufferedImageAssetProvider.create(
            key="img", num_columns=2, num_rows=2, pixel_type=PixelType.Complex64
        )
        arr = provider.read_window((0, 0, 1, 1), fill_value=1.5)
        assert arr.dtype == np.complex64
        assert arr[0, 0, 0] == np.complex64(1.5 + 1.5j)

    @pytest.mark.parametrize(
        "kwargs",
        [
            {"window": (0, 0, 0, 4)},
            {"window": (0, 0, 4, 0)},
            {"window": (0, 0, 4, 4), "bands": []},
            {"window": (0, 0, 4, 4), "bands": [3]},
            {"window": (0, 0, 4, 4), "resolution_level": 1},
        ],
    )
    def test_invalid_arguments_raise_value_error(self, kwargs):
        with IO.open([str(NITF_IMODE_S)], "r") as ds:
            with pytest.raises(ValueError):
                _first_image(ds).read_window(**kwargs)


class TestImreadOverReadWindow:
    def test_imread_window_equals_read_window(self):
        with IO.open([str(TIFF_TILED)], "r") as ds:
            want = _first_image(ds).read_window((100, 90, 60, 70), fill_value=0)
        np.testing.assert_array_equal(imread(str(TIFF_TILED), window=(100, 90, 60, 70)), want)

    def test_imread_reduced_level_multi_tile_window(self):
        # Level 1 of the 2x2-tile J2K is 64x64 with 32x32 tiles. A window spanning
        # all four tiles must take each tile from its level-1 position.
        got = imread(str(J2K_TILED), window=(0, 0, 128, 128), resolution_level=1)
        with IO.open([str(J2K_TILED)], "r") as ds:
            image = _first_image(ds)
            assert got.shape == (1, 64, 64)
            for r in range(2):
                for c in range(2):
                    block = image.get_block(r, c, 1)
                    np.testing.assert_array_equal(got[:, r * 32 : (r + 1) * 32, c * 32 : (c + 1) * 32], block)

    def test_tiles_use_read_window(self):
        with IO.open([str(NITF_IMODE_S)], "r") as ds:
            image = _first_image(ds)
            for tile in tiles(str(NITF_IMODE_S), (7, 5), overlap=(2, 1)):
                h, w = tile.data.shape[1:]
                np.testing.assert_array_equal(tile.data, image.read_window((tile.x, tile.y, w, h), fill_value=0))
