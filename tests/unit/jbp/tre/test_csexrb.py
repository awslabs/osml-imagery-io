"""Spec-fidelity anchor for the CSEXRB TRE's framer timing data.

``DT_VALUES`` (the DTn delta-time values) is sized by the preceding ``DT_SIZE``
field and repeated ``NUMBER_DT`` times. Field references in ``.ksy`` expressions
are case-sensitive, so a mis-cased reference (``size: dt_size``) fails only when
``TIME_STAMP_LOC = 0`` and ``NUMBER_DT > 0`` — a branch the randomized TRE
round-trip property test reaches only occasionally. These tests pin it.

DTn values are binary UINTn, so the field is ``type: bytes`` (hex strings in the
dict API). Declared as text, any delta byte >= 0x80 could not be encoded, and
``decode`` dropped the whole field when the bytes were not valid UTF-8.

Spec: STDI-0002 Vol 2, Appendix M -- CSEXRB (Frame Timing Data).
"""

from pathlib import Path

import pytest
from aws.osml.io import StructureRegistry

STRUCTURES_DIR = Path("crates/osml-imagery-io/structures")


@pytest.fixture
def registry():
    reg = StructureRegistry()
    reg.add_search_path(str(STRUCTURES_DIR))
    return reg


def _csexrb(dt_size: int, dt_values: list) -> dict:
    """A framer-sensor CSEXRB with frame timing data and the given DTn values."""
    return {
        "IMAGE_UUID": "0" * 36,
        "NUM_ASSOC_DES": "000",
        "ASSOC_DES_UUIDS": [],
        "PLATFORM_ID": "PLAT01",
        "PAYLOAD_ID": "PAYL01",
        "SENSOR_ID": "SENS01",
        "SENSOR_TYPE": "F",
        "GROUND_REF_POINT_X": "0" * 12,
        "GROUND_REF_POINT_Y": "0" * 12,
        "GROUND_REF_POINT_Z": "0" * 12,
        "SCANNER_DATA": {
            "DAY_FIRST_LINE_IMAGE": "0" * 8,
            "TIME_FIRST_LINE_IMAGE": "0" * 15,
            "TIME_IMAGE_DURATION": "0" * 16,
        },
        "FRAMER_DATA": {
            "TIME_STAMP_LOC": "0",
            "FRAME_TIMING_DATA": {
                "REFERENCE_FRAME_NUM": "000000001",
                "BASE_TIMESTAMP": "20260101000000.000000000",
                "DT_MULTIPLIER": 1000,
                "DT_SIZE": dt_size,
                "NUMBER_FRAMES": len(dt_values) + 1,
                "NUMBER_DT": len(dt_values),
                "DT_VALUES": dt_values,
            },
        },
        "MAX_GSD": "0" * 12,
        "ALONG_SCAN_GSD": "0" * 12,
        "CROSS_SCAN_GSD": "0" * 12,
        "GEO_MEAN_GSD": "0" * 12,
        "A_S_VERT_GSD": "0" * 12,
        "C_S_VERT_GSD": "0" * 12,
        "GEO_MEAN_VERT_GSD": "0" * 12,
        "GSD_BETA_ANGLE": "0" * 5,
        "DYNAMIC_RANGE": "0" * 5,
        "NUM_LINES": "0" * 7,
        "NUM_SAMPLES": "0" * 5,
        "ANGLE_TO_NORTH": "0" * 7,
        "OBLIQUITY_ANGLE": "0" * 6,
        "AZ_OF_OBLIQUITY": "0" * 7,
        "ATM_REFR_FLAG": "0",
        "VEL_ABER_FLAG": "0",
        "GRD_COVER": "0",
        "SNOW_DEPTH_CATEGORY": "0",
        "SUN_AZIMUTH": "0" * 7,
        "SUN_ELEVATION": "0" * 7,
        "PREDICTED_NIIRS": "000",
        "CIRCL_ERR": "0" * 5,
        "LINEAR_ERR": "0" * 5,
        "CLOUD_COVER": "000",
        "ROLLING_SHUTTER_FLAG": "0",
        "UE_TIME_FLAG": "0",
        "RESERVED_LEN": "00000",
        "RESERVED_DATA": "",
    }


def test_binary_dt_values_survive_decode(registry):
    """Delta bytes that are not valid UTF-8 decode to hex, not a dropped field."""
    defn = registry.get("tre_csexrb")
    raw = defn.encode(_csexrb(1, ["01", "ff", "80"]))
    timing = defn.decode(raw)["FRAMER_DATA"]["FRAME_TIMING_DATA"]
    assert timing["DT_VALUES"] == ["01", "ff", "80"]


@pytest.mark.parametrize("dt_size", [1, 2, 4, 8])
def test_dt_values_sized_by_dt_size(registry, dt_size):
    defn = registry.get("tre_csexrb")
    values = _csexrb(dt_size, ["00" * (dt_size - 1) + "01", "00" * (dt_size - 1) + "ff"])

    raw = defn.encode(values)
    decoded = defn.decode(raw)

    timing = decoded["FRAMER_DATA"]["FRAME_TIMING_DATA"]
    assert timing["DT_VALUES"] == values["FRAMER_DATA"]["FRAME_TIMING_DATA"]["DT_VALUES"]
    assert defn.encode(decoded) == raw


def test_dt_values_width_tracks_dt_size(registry):
    """Each extra byte of DT_SIZE adds NUMBER_DT bytes to the encoded TRE."""
    defn = registry.get("tre_csexrb")
    narrow = defn.encode(_csexrb(1, ["01", "02", "03"]))
    wide = defn.encode(_csexrb(4, ["00000001", "00000002", "00000003"]))
    assert len(wide) - len(narrow) == 3 * (4 - 1)
