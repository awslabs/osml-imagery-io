meta:
  id: tre_mpdsra
  title: Mensuration Data TRE (Version A)
  endian: be

doc: |
  MPDSRA TRE - Mensuration Data Extension - Version A

  Additional information for advanced image mensuration of an airborne
  SAR image block, used with the companion BLOCK extension identified by
  BLK_NUM: the output reference point (ORP), focus plane normal, and the
  antenna reference point (ARP) position, velocity and acceleration.

  Fixed length: 188 bytes (CEL 00188).

  Reference: STDI-0002 Version 2.1 (16 November 2000), ASDE 1.1, Section 8.3.8,
  Table 8-15. The current STDI-0002 Volume 1, Appendix E, Table E-15
  also gives CEL 00188 and lists MPDSRA as inactive.

  The v2.1 table gives sizes and value ranges but no character-set
  column, so every field is BCS-A.

  Field names follow Table 8-15. SarPy reads the same layout under
  other names (BLKNO, CDIPR, NBLKW, NRBLK, NCBLK, ORPX/Y/Z, ORPRO,
  ORPCO, FPNVX/Y/Z, ARPTM, RESV1, ARPPN/E/D, ARPVN/E/D, ARPAN/E/D,
  RESV2).

seq:
  - id: BLK_NUM
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Block Number (BLK_NUM)
      BLOCK_INSTANCE of the BLOCK extension this data applies to, 01 to 99.
      2 BCS-A.

  - id: IPR
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Commanded Impulse Response (IPR)
      01 to 99 feet.
      2 BCS-A.

  - id: NBLKS_IN_WDG
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Number of Blocks in Segment (NBLKS_IN_WDG)
      Image blocks in this imaging operation segment, 01 to 99.
      2 BCS-A.

  - id: ROWS_IN_BLK
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Rows in Each Image Block (ROWS_IN_BLK)
      00001 to 99999.
      5 BCS-A.

  - id: COLS_IN_BLK
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Columns in Each Image Block (COLS_IN_BLK)
      00001 to 99999.
      5 BCS-A.

  - id: ORP_X
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      Output Reference Point, X (ECF) (ORP_X)
      ±99999999 feet, or spaces.
      9 BCS-A.

  - id: ORP_Y
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      Output Reference Point, Y (ECF) (ORP_Y)
      ±99999999 feet, or spaces.
      9 BCS-A.

  - id: ORP_Z
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      Output Reference Point, Z (ECF) (ORP_Z)
      ±99999999 feet, or spaces.
      9 BCS-A.

  - id: ORP_ROW
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Row Containing ORP (ORP_ROW)
      00001 to 19999, or spaces.
      5 BCS-A.

  - id: ORP_COLUMN
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Column Containing ORP (ORP_COLUMN)
      00001 to 19999, or spaces.
      5 BCS-A.

  - id: FOC_X
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Focus Plane Normal Vector, X (ECF) (FOC_X)
      ±1.0000, or spaces.
      7 BCS-A.

  - id: FOC_Y
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Focus Plane Normal Vector, Y (ECF) (FOC_Y)
      ±1.0000, or spaces.
      7 BCS-A.

  - id: FOC_Z
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Focus Plane Normal Vector, Z (ECF) (FOC_Z)
      ±1.0000, or spaces.
      7 BCS-A.

  - id: ARP_TIME
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      Collection Start Time (ARP_TIME)
      Seconds past midnight UTC, 00000.000 to 86399.999.
      9 BCS-A.

  - id: RESERVED_001
    type: str
    size: 14
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_001)
      Spaces.
      14 BCS-A.

  - id: ARP_POS_N
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Position, North (ARP_POS_N)
      At ARP_TIME, ±99999999 feet.
      9 BCS-A.

  - id: ARP_POS_E
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Position, East (ARP_POS_E)
      At ARP_TIME, ±99999999 feet.
      9 BCS-A.

  - id: ARP_POS_D
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Position, Down (ARP_POS_D)
      At ARP_TIME, ±99999999 feet.
      9 BCS-A.

  - id: ARP_VEL_N
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Velocity, North (ARP_VEL_N)
      At ARP_TIME, ±99999.99 feet/sec.
      9 BCS-A.

  - id: ARP_VEL_E
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Velocity, East (ARP_VEL_E)
      At ARP_TIME, ±99999.99 feet/sec.
      9 BCS-A.

  - id: ARP_VEL_D
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      ARP Velocity, Down (ARP_VEL_D)
      At ARP_TIME, ±99999.99 feet/sec.
      9 BCS-A.

  - id: ARP_ACC_N
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      ARP Acceleration, North (ARP_ACC_N)
      At ARP_TIME, ±100.000 feet/sec2.
      8 BCS-A.

  - id: ARP_ACC_E
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      ARP Acceleration, East (ARP_ACC_E)
      At ARP_TIME, ±100.000 feet/sec2.
      8 BCS-A.

  - id: ARP_ACC_D
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      ARP Acceleration, Down (ARP_ACC_D)
      At ARP_TIME, ±100.000 feet/sec2.
      8 BCS-A.

  - id: RESERVED_002
    type: str
    size: 13
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_002)
      000.0000001.0.
      13 BCS-A.
