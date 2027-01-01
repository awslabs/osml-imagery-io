"""Unit tests for passing TREs the library has no definition for through the writer.

The registry will always trail the real corpus: vendor and program-specific TREs
exist that this library will never model. The reader exposes such a TRE as
``{"_raw": "<hex>", "_length": N}``, and the writer emits that form verbatim as
CETAG + CEL + CEDATA, so a read → write copy keeps the unknown file-header and
image-subheader TREs it was given. These tests check the envelope bytes, not the
order across tags, which follows the provider's key order.

The source files here are produced by writing a *known* TRE and renaming its
CETAG in the bytes, so the unknown TRE reaches the writer only through the
reader, exactly as it would when copying a file from elsewhere.
"""

import pytest
from aws.osml.io import IO, BufferedImageAssetProvider, BufferedMetadataProvider

# GEOLOB (STDI-0002 Vol 1 App P) is 48 bytes of CEDATA; CSDIDA (App AS) is 70.
GEOLOB = {
    "ARV": "000360000",
    "BRV": "000180000",
    "LSO": "-077.0000000000",
    "PSO": "+038.0000000000",
}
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

# Neither tag has a definition in the registry.
IMAGE_TAG = "ZZIMGX"
FILE_TAG = "ZZFILX"


def write_nitf(path, file_metadata, image_metadata) -> None:
    """Write a minimal 8x8 single-band NITF with the given metadata."""
    numpy = pytest.importorskip("numpy")
    from aws.osml.io import PixelType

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

    writer = IO.open([str(path)], "w", "nitf")
    writer.metadata = file_metadata
    writer.add_asset("image:0", provider, "Image", "", ["data"])
    writer.close()


def envelope_at(data: bytes, header: bytes) -> bytes:
    """The whole envelope (CETAG + CEL + CEDATA) that starts with *header*."""
    start = data.index(header)
    return data[start : start + 11 + int(header[6:11])]


@pytest.fixture
def source_file(tmp_path):
    """A NITF whose file header and image subheader each carry an unknown TRE."""
    file_metadata = BufferedMetadataProvider()
    file_metadata["CSDIDA"] = CSDIDA
    image_metadata = BufferedMetadataProvider()
    image_metadata["GEOLOB"] = GEOLOB

    known = tmp_path / "known.ntf"
    write_nitf(known, file_metadata, image_metadata)

    data = known.read_bytes()
    assert data.count(b"GEOLOB00048") == 1 and data.count(b"CSDIDA00070") == 1
    data = data.replace(b"GEOLOB00048", IMAGE_TAG.encode() + b"00048")
    data = data.replace(b"CSDIDA00070", FILE_TAG.encode() + b"00070")

    source = tmp_path / "unknown.ntf"
    source.write_bytes(data)
    return source


def copy_nitf(source, destination) -> None:
    """Copy a single-image NITF through the writer with no transformation."""
    with IO.open([str(source)], "r") as dataset:
        image = dataset.get_asset("image:0")
        writer = IO.open([str(destination)], "w", "nitf")
        writer.metadata = BufferedMetadataProvider.from_provider(dataset.metadata)
        writer.add_asset(
            "image:0",
            BufferedImageAssetProvider.from_provider(
                image, metadata=BufferedMetadataProvider.from_provider(image.metadata)
            ),
            image.title,
            image.description,
            image.roles,
        )
        writer.close()


def test_reader_exposes_unknown_tres_as_raw(source_file):
    """Precondition: the renamed TREs are unknown to the registry."""
    with IO.open([str(source_file)], "r") as dataset:
        image_tre = dataset.get_asset("image:0").metadata[IMAGE_TAG]
        file_tre = dataset.metadata[FILE_TAG]

    assert set(image_tre) == {"_raw", "_length"} and image_tre["_length"] == 48
    assert set(file_tre) == {"_raw", "_length"} and file_tre["_length"] == 70


def test_copy_keeps_unknown_tres_byte_identical(source_file, tmp_path):
    """Each unknown envelope is written back exactly as it was read."""
    copy = tmp_path / "copy.ntf"
    copy_nitf(source_file, copy)

    original, copied = source_file.read_bytes(), copy.read_bytes()
    for header in (IMAGE_TAG.encode() + b"00048", FILE_TAG.encode() + b"00070"):
        assert copied.count(header) == 1, f"{header!r} was not written"
        assert envelope_at(copied, header) == envelope_at(original, header)

    with IO.open([str(source_file)], "r") as before, IO.open([str(copy)], "r") as after:
        assert after.metadata.get_all(FILE_TAG) == before.metadata.get_all(FILE_TAG)
        image_before = before.get_asset("image:0").metadata
        image_after = after.get_asset("image:0").metadata
        assert image_after.get_all(IMAGE_TAG) == image_before.get_all(IMAGE_TAG)


def test_authored_raw_tre_is_written_verbatim(tmp_path):
    """A hand-built raw TRE is written as given; CEL comes from the bytes."""
    cedata = bytes([0x00, 0xFF, 0x41, 0x20, 0x7E])
    image_metadata = BufferedMetadataProvider()
    # A stale ``_length`` is informational only.
    image_metadata[IMAGE_TAG] = {"_raw": cedata.hex(), "_length": 99}

    path = tmp_path / "authored.ntf"
    write_nitf(path, BufferedMetadataProvider(), image_metadata)

    assert IMAGE_TAG.encode() + b"00005" + cedata in path.read_bytes()
    with IO.open([str(path)], "r") as dataset:
        tre = dataset.get_asset("image:0").metadata[IMAGE_TAG]
    assert tre == {"_raw": cedata.hex(), "_length": 5}


def test_malformed_raw_tre_fails_the_write(tmp_path):
    """A ``_raw`` value that is not hex cannot be written as CEDATA."""
    image_metadata = BufferedMetadataProvider()
    image_metadata[IMAGE_TAG] = {"_raw": "not hex", "_length": 4}

    with pytest.raises(Exception, match="raw data"):
        write_nitf(tmp_path / "bad.ntf", BufferedMetadataProvider(), image_metadata)
