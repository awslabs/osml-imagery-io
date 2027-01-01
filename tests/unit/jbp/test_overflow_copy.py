"""Unit tests for copying a NITF whose TREs spilled into TRE_OVERFLOW DESs.

The reader merges the TREs of a TRE_OVERFLOW DES into the metadata of the header or
segment it continues, and still lists the DES itself as a data asset. A copy that
hands the writer every asset therefore gives it each overflowed TRE twice: once in
the metadata and once inside the DES. The writer owns overflow: it drops any
TRE_OVERFLOW DES it is given and regenerates overflow from the metadata, so each
TRE is written exactly once and the new DESs point at the new layout.
"""

import pytest
from aws.osml.io import IO, BufferedImageAssetProvider, BufferedMetadataProvider

# CETAG (6) + CEL (5) + 99990 bytes is over the 99,996-byte inline cap of UDID and
# XHD, so a TRE this size always lands in a TRE_OVERFLOW DES.
OVERSIZED_CEDATA = 99_990
IMAGE_TAG = "ZZIMGX"  # no definition: read and written in raw form
FILE_TAG = "ZZFILX"

# 1000 PIAPEA envelopes of 103 bytes each: 970 fit in UDID, 30 spill.
PIAPEA_COUNT = 1000

CSDIDA = {
    "DAY": "26",
    "MONTH": "JUL",
    "YEAR": "2021",
    "PLATFORM_CODE": "WV",
    "VEHICLE_ID": "03",
    "PASS": "03",
    "OPERATION": "000",
    "SENSOR_ID": "AA",
    "PRODUCT_ID": "P1",
    "RESERVED_1": "0000",
    "TIME": "20210726022422",
    "PROCESS_TIME": "20210726035421",
    "RESERVED_2": "00",
    "RESERVED_3": "01",
    "RESERVED_4": "N",
    "RESERVED_5": "N",
    "SOFTWARE_VERSION_NUMBER": "4.54.0",
}


def piapea(last: str) -> dict:
    """A valid PIAPEA record (STDI-0002 Vol 1 App C), 92 bytes of CEDATA."""
    return {
        "LASTNME": last.ljust(28),
        "FIRSTNME": "TEST".ljust(28),
        "MIDNME": "Q.".ljust(28),
        "DOB": "010170",
        "ASSOCTRY": "US",
    }


def raw_tre(fill: str) -> dict:
    """An oversized TRE in the raw form the reader gives a TRE it cannot parse."""
    return {"_raw": fill * OVERSIZED_CEDATA, "_length": OVERSIZED_CEDATA}


def tre_overflow_des_metadata(reader) -> list:
    """Metadata of every TRE_OVERFLOW DES in an open dataset."""
    found = []
    for key in reader.get_asset_keys():
        if key.startswith("des:"):
            metadata = reader.get_asset(key).metadata
            if metadata["DESID"].strip() == "TRE_OVERFLOW":
                found.append(metadata)
    return found


@pytest.fixture
def source_file(tmp_path):
    """An image and a file header whose TREs both overflow, one DES each."""
    numpy = pytest.importorskip("numpy")
    from aws.osml.io import PixelType

    image_metadata = BufferedMetadataProvider()
    image_metadata["ISCLAS"] = "C"
    image_metadata["ISCLSY"] = "US"
    image_metadata.set_all("PIAPEA", [piapea(f"P{i:05d}") for i in range(PIAPEA_COUNT)])
    image_metadata[IMAGE_TAG] = raw_tre("5a")

    file_metadata = BufferedMetadataProvider()
    file_metadata["FSCLAS"] = "R"
    file_metadata["CSDIDA"] = CSDIDA
    file_metadata[FILE_TAG] = raw_tre("a5")

    provider = BufferedImageAssetProvider.create(
        key="image:0",
        num_columns=8,
        num_rows=8,
        num_bands=1,
        block_width=8,
        block_height=8,
        pixel_type=PixelType.UInt8,
        metadata=image_metadata,
    )
    provider.set_full_image(numpy.zeros((8, 8, 1), dtype=numpy.uint8))

    path = tmp_path / "source.ntf"
    writer = IO.open([str(path)], "w", "nitf")
    writer.metadata = file_metadata
    writer.add_asset("image:0", provider, "Image", "", ["data"])
    writer.close()

    with IO.open([str(path)], "r") as reader:
        assert len(tre_overflow_des_metadata(reader)) == 2, "precondition: two overflow DESs"
    return path


def copy_every_asset(source, destination) -> None:
    """Copy the file header metadata and every asset, TRE_OVERFLOW DESs included."""
    with IO.open([str(source)], "r") as reader:
        writer = IO.open([str(destination)], "w", "nitf")
        writer.metadata = reader.metadata
        for key in reader.get_asset_keys():
            writer.add_asset(key, reader.get_asset(key), "", "", ["data"])
        writer.close()


def test_copy_writes_each_overflowed_tre_once(source_file, tmp_path):
    """Known and raw TREs, inline or overflowed, appear exactly once in the copy."""
    copy = tmp_path / "copy.ntf"
    copy_every_asset(source_file, copy)
    data = copy.read_bytes()

    for header in (f"{IMAGE_TAG}{OVERSIZED_CEDATA}", f"{FILE_TAG}{OVERSIZED_CEDATA}"):
        assert data.count(header.encode()) == 1, f"{header} must be written once"
    assert data.count(b"CSDIDA00070") == 1
    assert data.count(b"PIAPEA00092") == PIAPEA_COUNT
    for i in range(PIAPEA_COUNT):
        assert data.count(f"P{i:05d}".encode()) == 1, f"PIAPEA P{i:05d} is duplicated"

    with IO.open([str(copy)], "r") as reader:
        assert len(tre_overflow_des_metadata(reader)) == 2, "one DES per overflowed field"
        assert len(reader.metadata.get_all(FILE_TAG)) == 1
        image = reader.get_asset("image:0").metadata
        assert len(image.get_all(IMAGE_TAG)) == 1
        lastnames = [inst["LASTNME"].strip() for inst in image.get_all("PIAPEA")]
        assert lastnames == [f"P{i:05d}" for i in range(PIAPEA_COUNT)]


def test_regenerated_des_takes_the_security_of_the_segment_that_overflowed(
    source_file, tmp_path
):
    """Each TRE_OVERFLOW DES is classified like the header it continues."""
    copy = tmp_path / "copy.ntf"
    copy_every_asset(source_file, copy)

    with IO.open([str(copy)], "r") as reader:
        by_field = {des["DESOFLW"].strip(): des for des in tre_overflow_des_metadata(reader)}

    assert by_field["UDID"]["DESCLAS"] == "C"
    assert by_field["UDID"]["DESCLSY"].strip() == "US"
    assert by_field["UDHDX"]["DESCLAS"] == "R"
