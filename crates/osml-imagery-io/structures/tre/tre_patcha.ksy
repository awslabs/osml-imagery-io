meta:
  id: tre_patcha
  title: Patch Information TRE (Version A)
  endian: be

doc: |
  PATCHA TRE - Patch Information Extension - Version A

  Describes one patch of an airborne SAR search-mode scene: its line
  range, timing, heading, platform velocity and shear. The predecessor
  of PATCHB. Placed in the subheader of the image holding the patch.

  Fixed length: 115 bytes (CEL 00115).

  Reference: STDI-0002 Version 2.1 (16 November 2000), ASDE 1.1, Section 8.3.11,
  Table 8-20. The current STDI-0002 Volume 1, Appendix E, Table E-20
  also gives CEL 00115 and lists PATCHA as inactive.

  The v2.1 table gives sizes and value ranges but no character-set
  column, so every field is BCS-A.

  Table 8-20 defines only the 115-byte form. SarPy also reads a 74-byte
  form of PATCHA, selected by CEL. The layout here is not selected by
  CEL, so a PATCHA of another length is read with this layout and its
  fields come out misaligned.

seq:
  - id: PAT_NO
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Patch Number (PAT_NO)
      0001 to 0999.
      4 BCS-A.

  - id: LAST_PAT_FLAG
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Last Patch of Search Scene (LAST_PAT_FLAG)
      0 or 1.
      1 BCS-A.

  - id: LNSTRT
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Patch Start Line (LNSTRT)
      Absolute starting line of this patch, 0000001 to 9999999.
      7 BCS-A.

  - id: LNSTOP
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Patch End Line (LNSTOP)
      Absolute ending line of this patch, 0000020 to 9999999.
      7 BCS-A.

  - id: AZL
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Number of Azimuth Lines (AZL)
      00020 to 99999 lines.
      5 BCS-A.

  - id: NVL
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Number of Valid Azimuth Lines (NVL)
      00020 to 99999 lines, or spaces.
      5 BCS-A.

  - id: FVL
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      First Valid Line (FVL)
      001 to 681, or spaces.
      3 BCS-A.

  - id: NPIXEL
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Number of Pixels per Line (NPIXEL)
      5 BCS-A.

  - id: FVPIX
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      First Valid Pixel Index (FVPIX)
      5 BCS-A.

  - id: FRAME
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Spot Frame Number (FRAME)
      001 to 512, or spaces.
      3 BCS-A.

  - id: UTC
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Coordinated Universal Time (UTC)
      00000.00 to 86399.99 seconds.
      8 BCS-A.

  - id: SHEAD
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Scene Heading (SHEAD)
      000.000 to 359.999 degrees.
      7 BCS-A.

  - id: GRAVITY
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Local Gravity (GRAVITY)
      31.0000 to 33.9999 feet/sec2, or spaces.
      7 BCS-A.

  - id: INS_V_NC
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      INS Platform Velocity, North (INS_V_NC)
      ±9999 feet/sec.
      5 BCS-A.

  - id: INS_V_EC
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      INS Platform Velocity, East (INS_V_EC)
      ±9999 feet/sec.
      5 BCS-A.

  - id: INS_V_DC
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      INS Platform Velocity, Down (INS_V_DC)
      ±9999 feet/sec.
      5 BCS-A.

  - id: OFFLAT
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Geodetic Latitude Offset (OFFLAT)
      ±80.0000 seconds, or spaces.
      8 BCS-A.

  - id: OFFLONG
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Geodetic Longitude Offset (OFFLONG)
      ±80.0000 seconds, or spaces.
      8 BCS-A.

  - id: TRACK
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Track Heading (TRACK)
      000 to 359 degrees.
      3 BCS-A.

  - id: GSWEEP
    type: str
    size: 6
    encoding: BCS-A
    doc: |
      Ground Sweep Angle (GSWEEP)
      000.00 to 120.00 degrees.
      6 BCS-A.

  - id: SHEAR
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Patch Shear Factor (SHEAR)
      0.850000 to 1.000000, or spaces.
      8 BCS-A.
