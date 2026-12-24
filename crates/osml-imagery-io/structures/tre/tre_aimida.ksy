meta:
  id: tre_aimida
  title: Additional Image ID TRE (Version A)
  endian: be

doc: |
  AIMIDA TRE - Additional Image ID Extension - Version A

  Image identification for storage and retrieval from imagery libraries;
  the predecessor of AIMIDB. A single AIMID is placed in the subheader
  of every image segment.

  Fixed length: 69 bytes (CEL 00069).

  Reference: STDI-0002 Version 2.1 (16 November 2000), Airborne Support Data
  Extensions (ASDE) 1.1, Section 8.3.1.1, Table 8-2. The current
  STDI-0002 Volume 1, Appendix E, Table E-2 also gives CEL 00069 and
  lists AIMIDA as inactive.

  The v2.1 table gives sizes and value ranges but no character-set
  column, so every field is BCS-A.

  Table 8-2 defines only the 69-byte form. SarPy also reads 73-byte and
  89-byte forms of AIMIDA, selected by CEL. The layout here is not
  selected by CEL, so an AIMIDA of another length is read with this
  layout and its fields come out misaligned.

seq:
  - id: MISSION_DATE
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Aircraft Take-Off Date (MISSION_DATE)
      Date of aircraft takeoff, DDMMMYY.
      7 BCS-A.

  - id: MISSION_NO
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Mission Identification (MISSION_NO)
      User defined; at least one character not numeric.
      4 BCS-A.

  - id: FLIGHT_NO
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Flight Number (FLIGHT_NO)
      00 (unavailable), 01 to 09, A1 to A9, ... Z1 to Z9.
      2 BCS-A.

  - id: OP_NUM
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Image Operation Number (OP_NUM)
      000 to 999; reset to 001 at the start of each flight.
      3 BCS-A.

  - id: START_SEGMENT
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Start Segment ID (START_SEGMENT)
      AA to ZZ, or spaces if the image is not segmented.
      2 BCS-A.

  - id: REPRO_NUM
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Reprocess Number (REPRO_NUM)
      00 to 99; 00 = originally processed image.
      2 BCS-A.

  - id: REPLAY
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Replay (REPLAY)
      000, G01 to G99, P01 to P99 (reprocessed), T01 to T99 (retransmitted).
      3 BCS-A.

  - id: RESERVED_001
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_001)
      1 space.
      1 BCS-A.

  - id: START_COLUMN
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Starting Tile Column Number (START_COLUMN)
      01 to 99; 01 for untiled images.
      2 BCS-A.

  - id: START_ROW
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Starting Tile Row Number (START_ROW)
      00001 to 99999; 00001 for untiled images.
      5 BCS-A.

  - id: END_SEGMENT
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Ending Segment ID (END_SEGMENT)
      AA to ZZ, or spaces if the image is not segmented.
      2 BCS-A.

  - id: END_COLUMN
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Ending Tile Column Number (END_COLUMN)
      01 to 99; 01 for untiled images.
      2 BCS-A.

  - id: END_ROW
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Ending Tile Row Number (END_ROW)
      00001 to 99999; 00001 for untiled images.
      5 BCS-A.

  - id: COUNTRY
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Country Code (COUNTRY)
      AA to ZZ (FIPS PUB 10-4), or spaces.
      2 BCS-A.

  - id: RESERVED_002
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_002)
      4 spaces.
      4 BCS-A.

  - id: LOCATION
    type: str
    size: 11
    encoding: BCS-A
    doc: |
      Location (LOCATION)
      Center of the first image block, ddmmXdddmmY.
      11 BCS-A.

  - id: TIME
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Time of First Line (TIME)
      UTC collection time of the first line, hhmmZ.
      5 BCS-A.

  - id: CREATION_DATE
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Date of First Line (CREATION_DATE)
      Collection date of the first line, DDMMMYY.
      7 BCS-A.
