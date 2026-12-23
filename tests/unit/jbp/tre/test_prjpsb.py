"""Spec-fidelity anchor for the PRJPSB (Appendix P) TRE.

Table P-3 lists ``PRN`` (projection name) as 3 BCS-A, but the same table
defines ``CEL = 113 + (NUM_PRJ x 15)`` with a range of 00113 to 00248, and
gives PRN the default "Transverse Mercator" (19 characters). Only an 80-byte
PRN satisfies both: PRN80 + PCO2 + NUM_PRJ1 + XOR15 + YOR15 = 113. Conformance
test files written by other producers use the 80-byte layout; a 3-byte PRN
desynchronizes every later field (PCO reads "ns", NUM_PRJ reads "v").

The tests assert field width, field order, absolute length against the CEL
rule, and a byte-for-byte round trip of a record laid out like those files.

Spec: STDI-0002 Vol 1, Appendix P (GeoSDE) -- PRJPSB Table P-3 (pp. P-26 to P-28).
"""

from pathlib import Path

import pytest
from aws.osml.io import StructureRegistry

STRUCTURES_DIR = Path("crates/osml-imagery-io/structures")

# A Transverse Mercator PRJPSB with three parameters (central meridian,
# scale factor, latitude of origin) and a 500 km false easting: CEL 158.
TRANSVERSE_MERCATOR = (
    b"Transverse Mercator".ljust(80)
    + b"TC"
    + b"3"
    + b"-0000069.000000"
    + b"00000000.999600"
    + b"00000000.000000"
    + b"000000500000000"
    + b"000000010000000"
)


@pytest.fixture
def definition():
    reg = StructureRegistry()
    reg.add_search_path(str(STRUCTURES_DIR))
    defn = reg.get("tre_prjpsb")
    assert defn is not None
    return defn


def _record(num_prj: int) -> dict:
    return {
        "PRN": "Transverse Mercator".ljust(80),
        "PCO": "TC",
        "NUM_PRJ": str(num_prj),
        "PROJECTION_PARAMS": [{"PRJ": str(i).zfill(15)} for i in range(num_prj)],
        "XOR": "0" * 15,
        "YOR": "0" * 15,
    }


class TestPrjpsb:
    """PRJPSB: PRN(80), PCO(2), NUM_PRJ(1), PRJn(15) loop, then XOR/YOR last."""

    def test_decodes_transverse_mercator(self, definition):
        """Every field lands on its spec offset; nothing shifts into the next."""
        assert len(TRANSVERSE_MERCATOR) == 113 + 3 * 15

        decoded = definition.decode(TRANSVERSE_MERCATOR)

        assert decoded["PRN"].rstrip() == "Transverse Mercator"
        assert len(decoded["PRN"]) == 80
        assert decoded["PCO"] == "TC"
        assert decoded["NUM_PRJ"] == "3"
        assert [p["PRJ"] for p in decoded["PROJECTION_PARAMS"]] == [
            "-0000069.000000",
            "00000000.999600",
            "00000000.000000",
        ]
        assert decoded["XOR"] == "000000500000000"
        assert decoded["YOR"] == "000000010000000"

    def test_transverse_mercator_round_trips(self, definition):
        assert definition.encode(definition.decode(TRANSVERSE_MERCATOR)) == TRANSVERSE_MERCATOR

    @pytest.mark.parametrize("num_prj", [0, 1, 9])
    def test_total_length_matches_cel_rule(self, definition, num_prj):
        """Encoded length is CEL = 113 + NUM_PRJ*15 (00113 to 00248)."""
        raw = definition.encode(_record(num_prj))
        assert len(raw) == 113 + num_prj * 15

    def test_field_order(self, definition):
        """The PRJn loop sits between NUM_PRJ and the trailing XOR/YOR."""
        raw = definition.encode(_record(2))
        assert raw[80:82] == b"TC"
        assert raw[82:83] == b"2"
        assert raw[83:113] == b"0" * 15 + b"1".zfill(15)
        assert raw[113:] == b"0" * 30
