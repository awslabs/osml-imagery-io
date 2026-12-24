meta:
  id: tre_explta
  title: Exploitation Related Information TRE (Version A)
  endian: be

doc: |
  EXPLTA TRE - Exploitation Related Information Extension - Version A

  Metadata that lets a program decide whether the image suits the
  exploitation problem at hand; the predecessor of EXPLTB. A single
  EXPLT is placed in the image subheader with the corresponding AIMID
  and ACFT extensions.

  Fixed length: 87 bytes (CEL 00087).

  Reference: STDI-0002 Version 2.1 (16 November 2000), ASDE 1.1, Section 8.3.6.1,
  Table 8-11. The current STDI-0002 Volume 1, Appendix E, Table E-11
  also gives CEL 00087 and lists EXPLTA as inactive.

  The v2.1 table gives sizes and value ranges but no character-set
  column, so every field is BCS-A.

  Table 8-11 defines only the 87-byte form. SarPy also reads a 101-byte
  form of EXPLTA, selected by CEL. The layout here is not selected by
  CEL, so an EXPLTA of another length is read with this layout and its
  fields come out misaligned.

seq:
  - id: ANGLE_TO_NORTH
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Angle to True North (ANGLE_TO_NORTH)
      Clockwise from the first image row to True North, 000 to 359 degrees.
      3 BCS-A.

  - id: SQUINT_ANGLE
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Squint Angle (SQUINT_ANGLE)
      -60 to +85 degrees from crosstrack (broadside).
      3 BCS-A.

  - id: MODE
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Mode (MODE)
      Collection and processing mode: xSP, xGP, xES or yyS.
      3 BCS-A.

  - id: RESERVED_001
    type: str
    size: 16
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_001)
      Spaces.
      16 BCS-A.

  - id: GRAZE_ANG
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Grazing Angle (GRAZE_ANG)
      00 to 90 degrees.
      2 BCS-A.

  - id: SLOPE_ANG
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Slope Angle (SLOPE_ANG)
      00 to 90 degrees.
      2 BCS-A.

  - id: POLAR
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Polarization (POLAR)
      HH, HV, VH or VV (transmit, receive).
      2 BCS-A.

  - id: NSAMP
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Pixels per Line (NSAMP)
      00001 to 99999, including fill.
      5 BCS-A.

  - id: RESERVED_002
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_002)
      0.
      1 BCS-A.

  - id: SEQ_NUM
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Sequence within Coupled Imagery Set (SEQ_NUM)
      1 to 6, or space.
      1 BCS-A.

  - id: PRIME_ID
    type: str
    size: 12
    encoding: BCS-A
    doc: |
      Primary Target Designator (PRIME_ID)
      Alphanumeric, or spaces.
      12 BCS-A.

  - id: PRIME_BE
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Primary Target BE ID / OSUFFIX (PRIME_BE)
      Alphanumeric, or spaces.
      15 BCS-A.

  - id: RESERVED_003
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_003)
      0.
      1 BCS-A.

  - id: N_SEC
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Number of Secondary Targets (N_SEC)
      00 to 10, or spaces; the number of SECTGA extensions.
      2 BCS-A.

  - id: IPR
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Commanded Impulse Response (IPR)
      00 to 99 feet, or spaces.
      2 BCS-A.

  - id: RESERVED_004
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_004)
      01.
      2 BCS-A.

  - id: RESERVED_005
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_005)
      Spaces.
      2 BCS-A.

  - id: RESERVED_006
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_006)
      00000.
      5 BCS-A.

  - id: RESERVED_007
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_007)
      Spaces.
      8 BCS-A.
