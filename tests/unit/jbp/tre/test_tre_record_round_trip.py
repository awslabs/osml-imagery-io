"""Round-trip anchors for fixed-layout TREs, one known record per row.

Each row is a TRE record written out field by field, in order, with the
width every field has in the specification table the TRE's ``.ksy``
``doc:`` block cites. Values are those carried by the NITF conformance test
files where a record is short enough to spell out, and width-filling
synthetic values otherwise.

Every row asserts that the record

* decodes to exactly its fields, each as text (no raw fallback),
* encodes back to the identical bytes, and
* has the source-derived total length.

A wrong width in a ``.ksy`` shifts every later field, so the decoded values
stop matching and the test turns red even when the total length still adds up.
"""

from dataclasses import dataclass
from pathlib import Path

import pytest
from aws.osml.io import StructureRegistry

STRUCTURES_DIR = Path("crates/osml-imagery-io/structures")


@dataclass(frozen=True)
class Record:
    """A known record of one TRE: its bytes and the fields they decode to."""

    id: str
    tre: str
    source: str
    cedata: bytes
    decoded: dict
    total_bytes: int


def _flat(fields: tuple) -> dict:
    """``cedata``/``decoded`` for a TRE with no loops: ``(field, value)`` pairs."""
    return {
        "cedata": "".join(value for _, value in fields).encode("ascii"),
        "decoded": dict(fields),
    }


def _fill(widths: list, overrides: dict) -> tuple:
    """Width-filling values for ``(field, width)`` pairs, with overrides.

    The fill digit cycles per field so that a field read at the wrong offset
    decodes to a different value.
    """
    fields = []
    for i, (name, width) in enumerate(widths):
        value = overrides.get(name, str(i % 10) * width)
        assert len(value) == width, f"{name}: {value!r} is not {width} wide"
        fields.append((name, value))
    return tuple(fields)


# ---------------------------------------------------------------------------
# AIMIDA, BCKGDA and EXPLTA
# ---------------------------------------------------------------------------

AIMIDA = (
    ("MISSION_DATE", "31JAN98"), ("MISSION_NO", "39AB"), ("FLIGHT_NO", "A5"),
    ("OP_NUM", "001"), ("START_SEGMENT", "AA"), ("REPRO_NUM", "00"),
    ("REPLAY", "G88"), ("RESERVED_001", " "), ("START_COLUMN", "01"),
    ("START_ROW", "00001"), ("END_SEGMENT", "AA"), ("END_COLUMN", "01"),
    ("END_ROW", "00001"), ("COUNTRY", "US"), ("RESERVED_002", "    "),
    ("LOCATION", "3129N11014W"), ("TIME", "1421Z"), ("CREATION_DATE", "08AUG98"),
)

BCKGDA = (
    ("BGWIDTH", "12345671"), ("BGHEIGHT", "12345672"), ("BGRED", "00000255"),
    ("BGGREEN", "00000255"), ("BGBLUE", "00000255"), ("PIXSIZE", "12345676"),
    ("PIXUNITS", "CENTIMETERS".ljust(40)),
)

EXPLTA = (
    ("ANGLE_TO_NORTH", "359"), ("SQUINT_ANGLE", "+45"), ("MODE", "1SP"),
    ("RESERVED_001", " " * 16), ("GRAZE_ANG", "45"), ("SLOPE_ANG", "60"),
    ("POLAR", "HH"), ("NSAMP", "01024"), ("RESERVED_002", "0"), ("SEQ_NUM", "1"),
    ("PRIME_ID", "PRIME_ID1234"), ("PRIME_BE", "PRIME_BE1234567"),
    ("RESERVED_003", "0"), ("N_SEC", "02"), ("IPR", "01"), ("RESERVED_004", "01"),
    ("RESERVED_005", "  "), ("RESERVED_006", "00000"), ("RESERVED_007", " " * 8),
)

# ---------------------------------------------------------------------------
# CMETAA: 1572 bytes whichever 133-byte CG_MAP_TYPE group is present
# ---------------------------------------------------------------------------

_CMETAA_HEAD = [
    ("RELATED_TRES", 2), ("ADDITIONAL_TRES", 120), ("RD_PRC_NO", 12),
    ("IF_PROCESS", 4), ("RD_CEN_FREQ", 4), ("RD_MODE", 5), ("RD_PATCH_NO", 4),
    ("CMPLX_DOMAIN", 5), ("CMPLX_MAG_REMAP_TYPE", 4), ("CMPLX_LIN_SCALE", 7),
    ("CMPLX_AVG_POWER", 7), ("CMPLX_LINLOG_TP", 5), ("CMPLX_PHASE_QUANT_FLAG", 3),
    ("CMPLX_PHASE_QUANT_BIT_DEPTH", 2), ("CMPLX_SIZE_1", 2), ("CMPLX_IC_1", 2),
    ("CMPLX_SIZE_2", 2), ("CMPLX_IC_2", 2), ("CMPLX_IC_BPP", 5), ("CMPLX_WEIGHT", 3),
    ("CMPLX_AZ_SLL", 2), ("CMPLX_RNG_SLL", 2), ("CMPLX_AZ_TAY_NBAR", 2),
    ("CMPLX_RNG_TAY_NBAR", 2), ("CMPLX_WEIGHT_NORM", 3), ("CMPLX_SIGNAL_PLANE", 1),
    ("IF_DC_SF_ROW", 6), ("IF_DC_SF_COL", 6),
    *[(f"IF_PATCH_{n}_{axis}", 6) for n in range(1, 5) for axis in ("ROW", "COL")],
    ("IF_DC_IS_ROW", 8), ("IF_DC_IS_COL", 8), ("IF_IMG_ROW_DC", 8), ("IF_IMG_COL_DC", 8),
    *[(f"IF_TILE_{n}_{axis}", 6) for n in range(1, 5) for axis in ("ROW", "COL")],
    ("IF_RD", 1), ("IF_RGWLK", 1), ("IF_KEYSTN", 1), ("IF_LINSFT", 1),
    ("IF_SUBPATCH", 1), ("IF_GEODIST", 1), ("IF_RGFO", 1), ("IF_BEAM_COMP", 1),
    ("IF_RGRES", 8), ("IF_AZRES", 8), ("IF_RSS", 8), ("IF_AZSS", 8), ("IF_RSR", 8),
    ("IF_AZSR", 8), ("IF_RFFT_SAMP", 7), ("IF_AZFFT_SAMP", 7), ("IF_RFFT_TOT", 7),
    ("IF_AZFFT_TOT", 7), ("IF_SUBP_ROW", 6), ("IF_SUBP_COL", 6), ("IF_SUB_RG", 4),
    ("IF_SUB_AZ", 4), ("IF_RFFTS", 1), ("IF_AFFTS", 1), ("IF_RANGE_DATA", 7),
    ("IF_INCPH", 1),
    *[(f"IF_SR_{kind}{n}", 8) for n in range(1, 4) for kind in ("NAME", "AMOUNT")],
    ("AF_TYPE1", 5), ("AF_TYPE2", 5), ("AF_TYPE3", 5),
    ("POL_TR", 1), ("POL_RE", 1), ("POL_REFERENCE", 40), ("POL", 1), ("POL_REG", 1),
    ("POL_ISO_1", 5), ("POL_BAL", 1), ("POL_BAL_MAG", 8), ("POL_BAL_PHS", 8),
    ("POL_HCOMP", 1), ("POL_HCOMP_BASIS", 10), ("POL_HCOMP_COEF_1", 9),
    ("POL_HCOMP_COEF_2", 9), ("POL_HCOMP_COEF_3", 9), ("POL_AFCOMP", 1),
    ("POL_SPARE_A", 15), ("POL_SPARE_N", 9),
    ("T_UTC_YYYYMMMDD", 9), ("T_HHMMSSUTC", 6), ("T_HHMMSSLOCAL", 6),
    ("CG_SRAC", 11), ("CG_SLANT_CONFIDENCE", 7), ("CG_CROSS", 11),
    ("CG_CROSS_CONFIDENCE", 7), ("CG_CAAC", 9), ("CG_CONE_CONFIDENCE", 6),
    ("CG_GPSAC", 8), ("CG_GPSAC_CONFIDENCE", 6), ("CG_SQUINT", 8), ("CG_GAAC", 7),
    ("CG_GAAC_CONFIDENCE", 6), ("CG_INCIDENT", 7), ("CG_SLOPE", 7), ("CG_TILT", 8),
    ("CG_LD", 1), ("CG_NORTH", 8), ("CG_NORTH_CONFIDENCE", 6), ("CG_EAST", 8),
    ("CG_RLOS", 8), ("CG_LOS_CONFIDENCE", 6), ("CG_LAYOVER", 8), ("CG_SHADOW", 8),
    ("CG_OPM", 7), ("CG_MODEL", 5),
    ("CG_AMPT_X", 13), ("CG_AMPT_Y", 13), ("CG_AMPT_Z", 13),
    ("CG_AP_CONF_XY", 6), ("CG_AP_CONF_Z", 6),
    ("CG_APCEN_X", 13), ("CG_APCEN_Y", 13), ("CG_APCEN_Z", 13),
    ("CG_APER_CONF_XY", 6), ("CG_APER_CONF_Z", 6),
    ("CG_FPNUV_X", 9), ("CG_FPNUV_Y", 9), ("CG_FPNUV_Z", 9),
    ("CG_IDPNUVX", 9), ("CG_IDPNUVY", 9), ("CG_IDPNUVZ", 9),
    ("CG_SCECN_X", 13), ("CG_SCECN_Y", 13), ("CG_SCECN_Z", 13),
    ("CG_SC_CONF_XY", 6), ("CG_SC_CONF_Z", 6), ("CG_SWWD", 8),
    ("CG_SNVEL_X", 10), ("CG_SNVEL_Y", 10), ("CG_SNVEL_Z", 10),
    ("CG_SNACC_X", 10), ("CG_SNACC_Y", 10), ("CG_SNACC_Z", 10),
    ("CG_SNATT_ROLL", 8), ("CG_SNATT_PITCH", 8), ("CG_SNATT_YAW", 8),
    ("CG_GTP_X", 9), ("CG_GTP_Y", 9), ("CG_GTP_Z", 9), ("CG_MAP_TYPE", 4),
]

_CMETAA_MAP_GROUPS = {
    "GEOD": [
        ("CG_PATCH_LATCEN", 11), ("CG_PATCH_LNGCEN", 12),
        ("CG_PATCH_LTCORUL", 11), ("CG_PATCH_LGCORUL", 12),
        ("CG_PATCH_LTCORUR", 11), ("CG_PATCH_LGCORUR", 12),
        ("CG_PATCH_LTCORLR", 11), ("CG_PATCH_LGCORLR", 12),
        ("CG_PATCH_LTCORLL", 11), ("CG_PATCH_LNGCOLL", 12),
        ("CG_PATCH_LAT_CONFIDENCE", 9), ("CG_PATCH_LONG_CONFIDENCE", 9),
    ],
    "MGRS": [
        ("CG_MGRS_CENT", 23), ("CG_MGRSCORUL", 23), ("CG_MGRSCORUR", 23),
        ("CG_MGRSCORLR", 23), ("CG_MGRCORLL", 23), ("CG_MGRS_CONFIDENCE", 7),
        ("CG_MGRS_PAD", 11),
    ],
    "NA  ": [("CG_MAP_TYPE_BLANK", 133)],
}

_CMETAA_TAIL = [
    ("CG_SPARE_A", 144), ("CA_CALPA", 7), ("WF_SRTFR", 14), ("WF_ENDFR", 14),
    ("WF_CHRPRT", 10), ("WF_WIDTH", 9), ("WF_CENFRQ", 13), ("WF_BW", 13),
    ("WF_PRF", 7), ("WF_PRI", 9), ("WF_CDP", 7), ("WF_NUMBER_OF_PULSES", 9),
    ("VPH_COND", 1),
]


def _cmetaa(map_type: str) -> tuple:
    widths = _CMETAA_HEAD + _CMETAA_MAP_GROUPS[map_type] + _CMETAA_TAIL
    return _fill(widths, {"CG_MAP_TYPE": map_type, "CG_MODEL": "ECEF "})


# ---------------------------------------------------------------------------
# FACCBB: NUM_ATT attributes, each with NUM_VAL length-prefixed values
# ---------------------------------------------------------------------------


def _faccbb() -> dict:
    """Two attributes holding one and two values (Table P-15).

    2 + (3+80+4+4+3 + (3+8+80)) + (3+80+4+4+3 + 2*(3+4+80)) = 455.
    """
    desc = "Description of the Value or Nominal Code".ljust(80)
    attributes = [
        ("AHA", "Absolute Horizontal Accuracy", ["00000000"]),
        ("AVA", "Absolute Vertical Accuracy", ["0000", "0000"]),
    ]
    raw = "02"
    decoded = []
    for code, name, values in attributes:
        entry = {
            "CODE": code, "NAME": name.ljust(80), "STATUS": "FACC", "UNITS": "UM  ",
            "NUM_VAL": f"{len(values):03d}", "VALUES": [],
        }
        raw += code + entry["NAME"] + "FACC" + "UM  " + entry["NUM_VAL"]
        for value in values:
            raw += f"{len(value):03d}" + value + desc
            entry["VALUES"].append({"LEN": f"{len(value):03d}", "VAL": value, "DESC": desc})
        decoded.append(entry)
    return {
        "cedata": raw.encode("ascii"),
        "decoded": {"NUM_ATT": "02", "ATTRIBUTES": decoded},
    }


# ---------------------------------------------------------------------------
# MENSRA (155-byte form), MPDSRA and OFFSET
# ---------------------------------------------------------------------------

_UNIT = "+0.0000"
MENSRA = (
    ("CCRP_LOC", "312930.00N1101430.00W"), ("CCRP_ALT", "+04000"),
    ("OF_PC_R", "+0000.0"), ("OF_PC_A", "+0000.0"), ("COSGRZ", "0.00000"),
    ("RGCCRP", "0000000"), ("RLMAP", "L"), ("CCRP_ROW", "00512"),
    ("CCRP_COL", "00512"), ("ACFT_LOC", "312930.00N1101500.00W"),
    ("ACFT_ALT", "10000"),
    *[(f"C_{axis}_{comp}C", _UNIT) for axis in ("R", "AZ", "AL") for comp in "NED"],
)

MPDSRA = (
    ("BLK_NUM", "01"), ("IPR", "01"), ("NBLKS_IN_WDG", "01"), ("ROWS_IN_BLK", "01024"),
    ("COLS_IN_BLK", "01024"), ("ORP_X", "+00000000"), ("ORP_Y", "+00000000"),
    ("ORP_Z", "+00000000"), ("ORP_ROW", "00512"), ("ORP_COLUMN", "00512"),
    ("FOC_X", "+0.0000"), ("FOC_Y", "+0.0000"), ("FOC_Z", "+0.0000"),
    ("ARP_TIME", "32400.000"), ("RESERVED_001", " " * 14),
    ("ARP_POS_N", "+00000000"), ("ARP_POS_E", "+00000000"), ("ARP_POS_D", "+00000000"),
    ("ARP_VEL_N", "+00000.00"), ("ARP_VEL_E", "+00000.00"), ("ARP_VEL_D", "+00000.00"),
    ("ARP_ACC_N", "+000.000"), ("ARP_ACC_E", "+000.000"), ("ARP_ACC_D", "+000.000"),
    ("RESERVED_002", "000.0000001.0"),
)

OFFSET = (("LINE", "12345671"), ("SAMPLE", "12345672"))


# ---------------------------------------------------------------------------
# PATCHA (115-byte form), PIATGA, REGPTB and SECTGA
# ---------------------------------------------------------------------------

PATCHA = (
    ("PAT_NO", "0001"), ("LAST_PAT_FLAG", "1"), ("LNSTRT", "0000001"),
    ("LNSTOP", "0001024"), ("AZL", "01024"), ("NVL", "01024"), ("FVL", "001"),
    ("NPIXEL", "01024"), ("FVPIX", "00001"), ("FRAME", "   "), ("UTC", "32400.00"),
    ("SHEAD", "359.999"), ("GRAVITY", "31.0000"), ("INS_V_NC", "+1111"),
    ("INS_V_EC", "+2222"), ("INS_V_DC", "+3333"), ("OFFLAT", "-11.1111"),
    ("OFFLONG", "-22.2222"), ("TRACK", "359"), ("GSWEEP", "119.99"),
    ("SHEAR", "0.850000"),
)

PIATGA = (
    ("TGTUTM", "018591234567890"), ("PIATGAID", "BE123456789012 "),
    ("PIACTRY", "US"), ("PIACAT", "98765"), ("TGTGEO", "071131N0183250E"),
    ("DATUM", "X34"), ("TGTNAME", "AIRBASE".ljust(38)), ("PERCOVER", "010"),
)

SECTGA = (("SEC_ID", "TGT1PRIME_ID"), ("SEC_BE", "TGT1PRIME_BE   "), ("RESERVED_001", "0"))


def _regptb() -> dict:
    """Four registration points (Table P-7): CEL = 4 + 4 * 77 = 312."""
    points = [
        ("PII:1:0", "+044.3510266483", "+033.3648157404", "00000000001", "00000000001"),
        ("PII:1:1", "+044.3542459563", "+033.3648157404", "00000000512", "00000000001"),
        ("PII:1:2", "+044.3542459563", "+033.3615964362", "00000000512", "00000000512"),
        ("PII:1:3", "+044.3510266483", "+033.3615964362", "00000000001", "00000000512"),
    ]
    raw = f"{len(points):04d}"
    decoded = []
    for pid, lon, lat, dix, diy in points:
        point = {
            "PID": pid.ljust(10), "LON": lon, "LAT": lat, "ZVL": " " * 15,
            "DIX": dix, "DIY": diy,
        }
        raw += "".join(point.values())
        decoded.append(point)
    return {
        "cedata": raw.encode("ascii"),
        "decoded": {"NUM_PTS": f"{len(points):04d}", "POINTS": decoded},
    }


_CMETAA_SOURCE = "STDI-0002 v2.1, Section 17.7"

RECORDS = [
    Record(
        id="aimida",
        tre="tre_aimida",
        source="STDI-0002 v2.1, Table 8-2",
        **_flat(AIMIDA),
        total_bytes=69,
    ),
    Record(
        id="bckgda",
        tre="tre_bckgda",
        source="STDI-0002 v2.1, Table 11-1",
        **_flat(BCKGDA),
        total_bytes=88,
    ),
    Record(
        id="explta",
        tre="tre_explta",
        source="STDI-0002 v2.1, Table 8-11",
        **_flat(EXPLTA),
        total_bytes=87,
    ),
    *[
        Record(
            id=f"cmetaa-{map_type.strip().lower()}",
            tre="tre_cmetaa",
            source=_CMETAA_SOURCE,
            **_flat(_cmetaa(map_type)),
            total_bytes=1572,
        )
        for map_type in _CMETAA_MAP_GROUPS
    ],
    Record(
        id="faccbb",
        tre="tre_faccbb",
        source="STDI-0002 Vol 1, App P, Table P-15",
        **_faccbb(),
        total_bytes=455,
    ),
    Record(
        id="mensra",
        tre="tre_mensra",
        source="STDI-0002 v2.1, Table 8-13",
        **_flat(MENSRA),
        total_bytes=155,
    ),
    Record(
        id="mpdsra",
        tre="tre_mpdsra",
        source="STDI-0002 v2.1, Table 8-15",
        **_flat(MPDSRA),
        total_bytes=188,
    ),
    Record(
        id="offset",
        tre="tre_offset",
        source="MIL-STD-2500A, App B, Table B-2",
        **_flat(OFFSET),
        total_bytes=16,
    ),
    Record(
        id="patcha",
        tre="tre_patcha",
        source="STDI-0002 v2.1, Table 8-20",
        **_flat(PATCHA),
        total_bytes=115,
    ),
    Record(
        id="piatga",
        tre="tre_piatga",
        source="STDI-0002 v2.1, Table 10-8",
        **_flat(PIATGA),
        total_bytes=96,
    ),
    Record(
        id="regptb",
        tre="tre_regptb",
        source="STDI-0002 Vol 1, App P, Table P-7",
        **_regptb(),
        total_bytes=312,
    ),
    Record(
        id="sectga",
        tre="tre_sectga",
        source="STDI-0002 Vol 1, App E, Table E-23",
        **_flat(SECTGA),
        total_bytes=28,
    ),
]


@pytest.fixture(scope="module")
def registry():
    reg = StructureRegistry()
    reg.add_search_path(str(STRUCTURES_DIR))
    return reg


@pytest.mark.parametrize("record", RECORDS, ids=lambda r: r.id)
def test_record_has_source_length(record):
    """The hand-written record is as long as its source says the TRE is."""
    assert len(record.cedata) == record.total_bytes, record.source


@pytest.mark.parametrize("record", RECORDS, ids=lambda r: r.id)
def test_record_decodes_to_its_fields(registry, record):
    """Every field decodes, as text, to the value written at its offset."""
    definition = registry.get(record.tre)
    assert definition is not None, f"{record.tre} definition not found"

    decoded = definition.decode(record.cedata)

    assert "_raw" not in decoded
    assert decoded == record.decoded, record.source


@pytest.mark.parametrize("record", RECORDS, ids=lambda r: r.id)
def test_record_round_trips_byte_for_byte(registry, record):
    """Decoding then encoding reproduces the record exactly."""
    definition = registry.get(record.tre)

    assert definition.encode(definition.decode(record.cedata)) == record.cedata
