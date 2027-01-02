"""Unit tests for image band look-up tables (NLUTSn, NELUTn, LUTDnm) on copy.

The reader lists each band's LUTs in its ``BAND_INFO`` entry: ``NLUTS``, ``NELUT``
and ``LUT_DATA``, one hex string per LUT. The writer writes them back from the same
keys (JBP §5.13.2.28 to §5.13.2.30), so a colour-mapped RGB/LUT image keeps its
palette, IREP and IREPBAND ``LU`` when it is copied. Pixels are written as given:
the LUTs are never applied to them.
"""

import pytest
from aws.osml.io import IO, BufferedImageAssetProvider, BufferedMetadataProvider

ENTRIES = 256


def palette() -> list:
    """Red, green and blue LUTs of 256 entries, with bytes that are not UTF-8."""
    return [bytes((37 * k + 101 * m + 128) % 256 for k in range(ENTRIES)) for m in range(3)]


def lut_fields(metadata) -> tuple:
    """IREP and each band's (IREPBAND, NLUTS, NELUT, LUT_DATA), as read."""
    bands = [
        (b["IREPBAND"].strip(), b["NLUTS"], b.get("NELUT"), b.get("LUT_DATA"))
        for b in metadata["BAND_INFO"]
    ]
    return metadata["IREP"].strip(), bands


@pytest.fixture
def source_file(tmp_path):
    """An 8 x 8 RGB/LUT image whose pixels are the indices 0 to 63."""
    numpy = pytest.importorskip("numpy")
    from aws.osml.io import PixelType

    metadata = BufferedMetadataProvider()
    metadata["IREP"] = "RGB/LUT"
    metadata["BAND_INFO"] = [
        {
            "IREPBAND": "LU",
            "ISUBCAT": "",
            "NLUTS": "3",
            "NELUT": f"{ENTRIES:05d}",
            "LUT_DATA": [lut.hex() for lut in palette()],
        }
    ]
    provider = BufferedImageAssetProvider.create(
        key="image:0",
        num_columns=8,
        num_rows=8,
        num_bands=1,
        block_width=8,
        block_height=8,
        pixel_type=PixelType.UInt8,
        metadata=metadata,
    )
    provider.set_full_image(numpy.arange(64, dtype=numpy.uint8).reshape(8, 8, 1))
    path = tmp_path / "source.ntf"
    with IO.open([str(path)], "w", "nitf") as writer:
        writer.add_asset("image:0", provider, "Image", "", ["data"])
    return path


def test_written_luts_follow_the_band_info_layout(source_file):
    """NLUTS, NELUT and the three LUTs follow IMFLT in the band's subheader bytes."""
    band = b"LU      N   3" + f"{ENTRIES:05d}".encode() + b"".join(palette())
    assert band in source_file.read_bytes()
    with IO.open([str(source_file)], "r") as reader:
        image = reader.get_asset("image:0")
        irep, bands = lut_fields(image.metadata)
        assert irep == "RGB/LUT"
        assert bands == [("LU", "3", f"{ENTRIES:05d}", [lut.hex() for lut in palette()])]


@pytest.mark.parametrize("buffered", [False, True], ids=["direct", "from_provider"])
def test_copy_keeps_the_palette(source_file, tmp_path, buffered):
    """A copy keeps IREP, IREPBAND and the LUT bytes, and the pixels as indices."""
    numpy = pytest.importorskip("numpy")
    copy = tmp_path / "copy.ntf"
    with IO.open([str(source_file)], "r") as reader:
        image = reader.get_asset("image:0")
        want = lut_fields(image.metadata)
        provider = BufferedImageAssetProvider.from_provider(image) if buffered else image
        with IO.open([str(copy)], "w", "nitf") as writer:
            writer.add_asset("image:0", provider, "Image", "", ["data"])
    with IO.open([str(copy)], "r") as reader:
        image = reader.get_asset("image:0")
        assert lut_fields(image.metadata) == want
        pixels = image.get_block(0, 0, resolution_level=0)
        numpy.testing.assert_array_equal(
            numpy.asarray(pixels).reshape(64), numpy.arange(64, dtype=numpy.uint8)
        )
