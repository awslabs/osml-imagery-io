"""Round-trip anchor for the FREESA (free space) TRE.

FREESA's only field, ``STUFFING``, is a run of 0xFF bytes whose length is
the whole TRE (STDI-0002 Vol 1, App AF, Section AF 5.6). 0xFF is not a
character, so the field is binary: it decodes to a lowercase hex string and
encodes back to the same bytes. As a string field it failed to decode and
the TRE came back empty, which could not be written again.
"""

from pathlib import Path

import pytest
from aws.osml.io import StructureRegistry

STRUCTURES_DIR = Path("crates/osml-imagery-io/structures")


@pytest.fixture
def definition():
    reg = StructureRegistry()
    reg.add_search_path(str(STRUCTURES_DIR))
    defn = reg.get("tre_freesa")
    assert defn is not None
    return defn


@pytest.mark.parametrize("length", [1, 121, 4096])
def test_stuffing_round_trips(definition, length):
    raw = b"\xff" * length

    decoded = definition.decode(raw)

    assert decoded == {"STUFFING": "ff" * length}
    assert definition.encode(decoded) == raw
