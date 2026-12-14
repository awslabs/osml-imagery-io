"""``ImageAssetProvider.tile_index()``: chunk locations with an explicit band axis.

Keys are ``(block_row, block_col, band)``. ``band`` is ``None`` when a chunk holds
every band (chunky TIFF, JPEG 2000, NITF IMODE B/P/R) and the zero-based band when
each band is stored separately (planar TIFF, TIFF 6.0 p. 38; NITF IMODE=S,
MIL-STD-2500C Table A-3). Values are ``(offset, length)`` lists whose bytes,
appended, are the chunk. ``tile_byte_ranges()`` keeps its older
``(row, col) -> ranges`` shape, built from the same index.

The band-separated fixtures come from ``scripts/generate_test_data.py``
(``generate_nitf21_imode_s``, ``generate_tiff_planar``).
"""

from pathlib import Path

import numpy as np
import pytest
from aws.osml.io import IO

# zarr_codecs needs the zarr extra; without it these tests skip.
pytest.importorskip("zarr", minversion="3.0")

from aws.osml.io.zarr_codecs import decode_jbp_block, decode_jpeg2000, decode_tiff_tile  # noqa: E402

DATA = Path("data/unit")
IMODE_S = DATA / "nitf21-20x12-3band-16bit-nc-imode-s.ntf"
PLANAR_TIFF = DATA / "tiff-40x24-3band-8bit-planar-deflate.tif"
CHUNKY_NITF = DATA / "nitf21-256x256-3band-8bit-nc.ntf"
J2K_INTERLEAVED = DATA / "j2k-128x128-1band-8bit-rpcl-interleaved.j2k"


def _image(path: Path):
    reader = IO.open([str(path)], "r")
    key = next(k for k in reader.get_asset_keys() if k.startswith("image"))
    return reader, reader.get_asset(key)


def _chunk_bytes(path: Path, ranges) -> bytes:
    data = path.read_bytes()
    return b"".join(data[offset : offset + length] for offset, length in ranges)


@pytest.fixture
def imode_s():
    reader, image = _image(IMODE_S)
    yield image
    reader.close()


@pytest.fixture
def planar_tiff():
    reader, image = _image(PLANAR_TIFF)
    yield image
    reader.close()


def test_imode_s_index_is_band_separated(imode_s):
    index = imode_s.tile_index()
    # 20x12 in 8x8 blocks is a 2x3 grid, 3 bands each.
    assert len(index) == 2 * 3 * 3
    assert {band for (_, _, band) in index} == {0, 1, 2}
    for ranges in index.values():
        assert len(ranges) == 1
        assert ranges[0][1] == 8 * 8 * 2  # one band of one uint16 block


def test_imode_s_chunks_decode_to_their_band(imode_s):
    for (row, col, band), ranges in imode_s.tile_index().items():
        chunk = decode_jbp_block(_chunk_bytes(IMODE_S, ranges), 1, 8, 8, 16, "B", "INT")
        expected = imode_s.get_block(row, col, bands=[band])
        rows, cols = expected.shape[1:]
        np.testing.assert_array_equal(chunk[:, :rows, :cols], expected)


def test_imode_s_legacy_ranges_concatenate_to_the_block(imode_s):
    """The ``tile_byte_ranges()`` list for IMODE=S is the block's band ranges in
    band order; appended, they are the whole block in band-sequential layout."""
    index = imode_s.tile_index()
    legacy = imode_s.tile_byte_ranges()
    assert set(legacy) == {(r, c) for (r, c, _) in index}
    for (row, col), ranges in legacy.items():
        assert ranges == [index[(row, col, b)][0] for b in range(3)]
        block = decode_jbp_block(_chunk_bytes(IMODE_S, ranges), 3, 8, 8, 16, "S", "INT")
        expected = imode_s.get_block(row, col)
        rows, cols = expected.shape[1:]
        np.testing.assert_array_equal(block[:, :rows, :cols], expected)


def test_planar_tiff_index_is_band_separated(planar_tiff):
    index = planar_tiff.tile_index()
    # 40x24 in 16x16 tiles is a 2x3 grid, 3 planes each.
    assert len(index) == 2 * 3 * 3
    assert {band for (_, _, band) in index} == {0, 1, 2}
    config = planar_tiff.codec_configuration()
    for (row, col, band), ranges in index.items():
        assert len(ranges) == 1
        plane = decode_tiff_tile(
            _chunk_bytes(PLANAR_TIFF, ranges),
            compression=8,
            bits_per_sample=8,
            samples_per_pixel=1,
            photometric=int.from_bytes(config["photometric"], "little"),
            planar_config=1,
            predictor=int.from_bytes(config["predictor"], "little"),
            tile_width=16,
            tile_height=16,
            sample_format=1,
        )
        expected = planar_tiff.get_block(row, col, bands=[band])
        rows, cols = expected.shape[1:]
        np.testing.assert_array_equal(plane[:, :rows, :cols], expected)


def test_planar_tiff_legacy_ranges_list_planes_in_band_order(planar_tiff):
    index = planar_tiff.tile_index()
    for (row, col), ranges in planar_tiff.tile_byte_ranges().items():
        assert ranges == [index[(row, col, b)][0] for b in range(3)]


def test_chunky_index_has_no_band_axis():
    reader, image = _image(CHUNKY_NITF)
    try:
        index = image.tile_index()
        assert index
        assert all(band is None for (_, _, band) in index)
        legacy = image.tile_byte_ranges()
        assert {(r, c): v for (r, c, _), v in index.items()} == legacy
    finally:
        reader.close()


def test_j2k_tile_parts_are_fragments():
    reader, image = _image(J2K_INTERLEAVED)
    try:
        index = image.tile_index()
        assert len(index) == 4
        header = image.codec_configuration()["main_header"]
        for (row, col, band), ranges in index.items():
            assert band is None
            assert len(ranges) == 3  # one tile-part per resolution
            tile = decode_jpeg2000(_chunk_bytes(J2K_INTERLEAVED, ranges), main_header=header)
            np.testing.assert_array_equal(tile, image.get_block(row, col))
    finally:
        reader.close()

