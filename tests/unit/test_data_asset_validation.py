"""Tests for DESID/DESVER/DESSHF validation at DES write time."""

import tempfile

import pytest
from aws.osml.io import IO, BufferedDataAssetProvider, BufferedMetadataProvider


def _write_des(desid=None, desver=None, desshf=None):
    """Helper to write a DES segment with given DESID/DESVER/DESSHF metadata."""
    meta = BufferedMetadataProvider()
    if desid is not None:
        meta["DESID"] = desid
    if desver is not None:
        meta["DESVER"] = desver
    if desshf is not None:
        meta["DESSHF"] = desshf

    provider = BufferedDataAssetProvider.create(
        key="des:0",
        data=b"<root/>",
        mime_type="application/xml",
        metadata=meta,
    )

    with tempfile.NamedTemporaryFile(suffix=".ntf", delete=True) as f:
        with IO.open([f.name], "w") as writer:
            writer.add_asset("des:0", provider, "Test", "", ["metadata"])


class TestDesidValidation:
    def test_valid_desid_accepted(self):
        _write_des(desid="XML_DATA_CONTENT", desver="01")

    def test_desid_max_length_accepted(self):
        _write_des(desid="A" * 25, desver="01")

    def test_desid_single_char_accepted(self):
        _write_des(desid="X", desver="01")

    def test_desid_too_long_rejected(self):
        with pytest.raises(Exception, match="DESID"):
            _write_des(desid="A" * 26, desver="01")

    def test_desid_empty_rejected(self):
        with pytest.raises(Exception, match="DESID"):
            _write_des(desid="", desver="01")


class TestDesverValidation:
    def test_valid_desver_accepted(self):
        _write_des(desid="TEST", desver="01")

    def test_desver_two_chars_accepted(self):
        _write_des(desid="TEST", desver="99")

    def test_desver_one_char_rejected(self):
        with pytest.raises(Exception, match="DESVER"):
            _write_des(desid="TEST", desver="1")

    def test_desver_three_chars_rejected(self):
        with pytest.raises(Exception, match="DESVER"):
            _write_des(desid="TEST", desver="001")

    def test_desver_empty_rejected(self):
        with pytest.raises(Exception, match="DESVER"):
            _write_des(desid="TEST", desver="")


class TestDesshfValidation:
    # A DES subheader is 200 bytes plus DESSHF, and LDSH allows at most 9998
    # (JBP 5.11.1.28), so DESSHF can be at most 9798 bytes.
    def test_desshf_at_limit_accepted(self):
        _write_des(desid="TEST", desshf="A" * 9798)

    def test_desshf_over_limit_rejected(self):
        with pytest.raises(Exception, match="DESSHF"):
            _write_des(desid="TEST", desshf="A" * 9799)


@pytest.mark.parametrize("value", [b"ABC", bytearray(b"ABC")])
def test_bytes_metadata_value_rejected(value):
    """bytes are not stored as their repr text (which would write b'ABC')."""
    meta = BufferedMetadataProvider()
    with pytest.raises(TypeError, match="bytes"):
        meta["DESSHF"] = value
    assert "DESSHF" not in meta
