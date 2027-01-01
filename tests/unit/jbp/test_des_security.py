"""DES security fields round-trip and survive a copy.

The reader exposes the DES security block under the ``DES`` prefix (``DESCLAS``,
``DESCLSY``, ... ``DESCTLN``); the writer takes them under the same names, so a
DES keeps its markings when written from metadata or copied from another file.
"""

from aws.osml.io import IO, AssetType, BufferedDataAssetProvider, BufferedMetadataProvider

SECURITY = {"DESCLAS": "C", "DESCLSY": "US", "DESCODE": "ABC"}


def read_des_metadata(path):
    """Metadata of the single DES in a file."""
    with IO.open([str(path)], "r") as reader:
        keys = reader.get_asset_keys(asset_type=AssetType.Data)
        assert len(keys) == 1
        return reader.get_asset(keys[0]).metadata


def assert_security(metadata):
    for field, value in SECURITY.items():
        assert metadata[field].strip() == value, field


def test_des_security_round_trips(tmp_path):
    metadata = BufferedMetadataProvider()
    metadata["DESID"] = "TESTDATA"
    for field, value in SECURITY.items():
        metadata[field] = value
    provider = BufferedDataAssetProvider.create(
        key="des:0",
        data=b"payload",
        mime_type="application/octet-stream",
        metadata=metadata,
    )
    path = tmp_path / "source.ntf"
    writer = IO.open([str(path)], "w", "nitf")
    writer.add_asset("des:0", provider, "", "", ["data"])
    writer.close()

    assert_security(read_des_metadata(path))

    copy = tmp_path / "copy.ntf"
    with IO.open([str(path)], "r") as reader:
        writer = IO.open([str(copy)], "w", "nitf")
        writer.metadata = reader.metadata
        for key in reader.get_asset_keys():
            writer.add_asset(key, reader.get_asset(key), "", "", ["data"])
        writer.close()

    assert_security(read_des_metadata(copy))
