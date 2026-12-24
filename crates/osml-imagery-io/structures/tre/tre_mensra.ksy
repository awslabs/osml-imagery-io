meta:
  id: tre_mensra
  title: Airborne SAR Mensuration Data TRE (Version A)
  endian: be

doc: |
  MENSRA TRE - Airborne SAR Mensuration Data Extension - Version A

  Collection geometry parameters for image mensuration of airborne SAR
  imagery: the collection central reference point (CCRP), aircraft
  position and the range, azimuth and altitude unit vectors of the
  local coordinate system at the CCRP. The predecessor of MENSRB.

  Fixed length: 155 bytes (CEL 00155).

  Reference: STDI-0002 Version 2.1 (16 November 2000), ASDE 1.1, Section 8.3.7.1,
  Table 8-13. The current STDI-0002 Volume 1, Appendix E, Table E-13
  also gives CEL 00155 and lists MENSRA as inactive.

  The v2.1 table gives sizes and value ranges but no character-set
  column, so every field is BCS-A.

  Table 8-13 defines only the 155-byte form. SarPy also reads 174-byte
  and 185-byte forms of MENSRA, selected by CEL. The layout here is not
  selected by CEL, so a MENSRA of another length is read with this
  layout and its fields come out misaligned.

seq:
  - id: CCRP_LOC
    type: str
    size: 21
    encoding: BCS-A
    doc: |
      CCRP Location (CCRP_LOC)
      ddmmss.ssXdddmmss.ssY.
      21 BCS-A.

  - id: CCRP_ALT
    type: str
    size: 6
    encoding: BCS-A
    doc: |
      CCRP Altitude (CCRP_ALT)
      Elevation above MSL, -01000 to +30000 ft.
      6 BCS-A.

  - id: OF_PC_R
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range Offset Between CCRP and Patch Center (OF_PC_R)
      ±2000.0 ft.
      7 BCS-A.

  - id: OF_PC_A
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Azimuth Offset Between CCRP and Patch Center (OF_PC_A)
      ±2000.0 ft.
      7 BCS-A.

  - id: COSGRZ
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Cosine of Grazing Angle (COSGRZ)
      0.00000 to 1.00000.
      7 BCS-A.

  - id: RGCCRP
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range to CCRP (RGCCRP)
      Slant range from the antenna at mid array, 0000000 to 3000000 ft.
      7 BCS-A.

  - id: RLMAP
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Right/Left Map (RLMAP)
      L or R: side of the aircraft the map was imaged from.
      1 BCS-A.

  - id: CCRP_ROW
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      CCRP Row Number (CCRP_ROW)
      00000 to 19999.
      5 BCS-A.

  - id: CCRP_COL
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      CCRP Column Number (CCRP_COL)
      00000 to 19999.
      5 BCS-A.

  - id: ACFT_LOC
    type: str
    size: 21
    encoding: BCS-A
    doc: |
      Aircraft Location (ACFT_LOC)
      Position at the UTC of the patch, ddmmss.ssXdddmmss.ssY.
      21 BCS-A.

  - id: ACFT_ALT
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Aircraft Altitude (ACFT_ALT)
      Above MSL at the UTC of the patch, 00000 to 99999 ft.
      5 BCS-A.

  - id: C_R_NC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range Unit Vector, North (C_R_NC)
      ±1.0000.
      7 BCS-A.

  - id: C_R_EC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range Unit Vector, East (C_R_EC)
      ±1.0000.
      7 BCS-A.

  - id: C_R_DC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range Unit Vector, Down (C_R_DC)
      ±1.0000.
      7 BCS-A.

  - id: C_AZ_NC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Azimuth Unit Vector, North (C_AZ_NC)
      ±1.0000.
      7 BCS-A.

  - id: C_AZ_EC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Azimuth Unit Vector, East (C_AZ_EC)
      ±1.0000.
      7 BCS-A.

  - id: C_AZ_DC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Azimuth Unit Vector, Down (C_AZ_DC)
      ±1.0000.
      7 BCS-A.

  - id: C_AL_NC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Altitude Unit Vector, North Component (C_AL_NC)
      ±1.0000.
      7 BCS-A.

  - id: C_AL_EC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Altitude Unit Vector, East Component (C_AL_EC)
      ±1.0000.
      7 BCS-A.

  - id: C_AL_DC
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Altitude Unit Vector, Down Component (C_AL_DC)
      ±1.0000.
      7 BCS-A.
