"""ECS-A header fields through the public Python API.

NITF/NSIF header and subheader text fields such as FTITLE, ONAME, the security
fields and the segment titles are ECS-A: a single-byte character set whose
codes are the ISO 8859-1 code points (JBP §4.6.3.1, Annex D Table D-1). One
byte is one character, so:

* the bytes 0xC2 0xBF read as the two characters ``"Â¿"``, not as the UTF-8
  sequence for ``"¿"``;
* a value with characters up to U+00FF writes one byte per character, and the
  field keeps its width in bytes;
* a character above U+00FF has no ECS-A code, and writing it is an error.
"""

from pathlib import Path

import numpy as np
import pytest
from aws.osml.io import (
    IO,
    BufferedImageAssetProvider,
    BufferedMetadataProvider,
    PixelType,
)

# Byte offsets in the NITF 2.1 file header (JBP Table 5.11-1).
FTITLE = 39
ONAME = 300


def _image_provider() -> BufferedImageAssetProvider:
    """An 8x8 single-band image, just enough to make a valid file."""
    provider = BufferedImageAssetProvider.create(
        key="image:0",
        num_columns=8,
        num_rows=8,
        num_bands=1,
        block_width=8,
        block_height=8,
        pixel_type=PixelType.UInt8,
    )
    provider.set_full_image(np.zeros((1, 8, 8), dtype=np.uint8))
    return provider


def _write(path: Path, file_fields: dict, title: str = "8x8") -> None:
    file_meta = BufferedMetadataProvider()
    for name, value in file_fields.items():
        file_meta[name] = value
    writer = IO.open([str(path)], "w", "nitf")
    writer.metadata = file_meta
    writer.add_asset("image:0", _image_provider(), title, "test", ["data"])
    writer.close()


def test_ecs_a_values_write_one_byte_per_character(tmp_path):
    path = tmp_path / "ecs-a.ntf"
    _write(path, {"FTITLE": "Â¿ title", "ONAME": "Renée µ", "FSCODE": "Â¿"})

    data = path.read_bytes()
    assert data[FTITLE : FTITLE + 80] == b"\xc2\xbf title".ljust(80)
    assert data[ONAME : ONAME + 24] == b"Ren\xe9e \xb5".ljust(24)

    with IO.open([str(path)], "r") as reader:
        metadata = reader.metadata
        assert metadata["FTITLE"].rstrip() == "Â¿ title"
        assert metadata["ONAME"].rstrip() == "Renée µ"
        assert metadata["FSCODE"].rstrip() == "Â¿"


def test_ecs_a_bytes_read_as_one_character_each(tmp_path):
    path = tmp_path / "patched.ntf"
    _write(path, {"FTITLE": "placeholder"})
    data = bytearray(path.read_bytes())
    data[FTITLE : FTITLE + 11] = b"\xc2\xbf".ljust(11)
    path.write_bytes(bytes(data))

    with IO.open([str(path)], "r") as reader:
        ftitle = reader.metadata["FTITLE"]
    assert ftitle.rstrip() == "\u00c2\u00bf"
    assert len(ftitle) == 80


@pytest.mark.parametrize(
    "file_fields,title,field",
    [
        ({"FTITLE": "price €5"}, "8x8", "FTITLE"),
        ({"ONAME": "名前"}, "8x8", "ONAME"),
        ({}, "画像", "IID2"),
    ],
)
def test_characters_above_u00ff_are_rejected(tmp_path, file_fields, title, field):
    with pytest.raises(ValueError, match=f"{field}.*not an ECS-A character"):
        _write(tmp_path / "rejected.ntf", file_fields, title)
