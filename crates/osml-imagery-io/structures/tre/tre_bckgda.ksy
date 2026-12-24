meta:
  id: tre_bckgda
  title: Background Data TRE
  endian: be

doc: |
  BCKGDA TRE - Background Data Extension - Version A

  Scaling of NITF images and overlays for printing, and the background
  color: the information needed to print and scale the displayable part
  of a file. BCKGDA colors take precedence over FBKGC when both are
  present (MIL-STD-2500C, FBKGC).

  Fixed length: 88 bytes.

  Reference: STDI-0002 Version 2.1 (16 November 2000), Section 11.1, Table 11-1.
  Table 11-1 lists CEL as 00099, which is the length of the whole TRE
  (11-byte envelope + 88 bytes of fields); the fields themselves total
  88 bytes and that is the CEL carried in practice. The six numeric
  fields are BCS-N per their value ranges; PIXUNITS is BCS-A.

  SarPy defines PIXUNITS as 8 bytes (a 56-byte TRE); this definition
  follows Table 11-1, which matches the NITF conformance test files.

seq:
  - id: BGWIDTH
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Background Width (BGWIDTH)
      Width, in PIXUNITS, of the complete NITF composition
      (e.g. paper size, not CLEVEL size). 00000000 to 99999999.
      8 BCS-N.

  - id: BGHEIGHT
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Background Height (BGHEIGHT)
      Height, in PIXUNITS, of the complete NITF composition.
      00000000 to 99999999.
      8 BCS-N.

  - id: BGRED
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Background Red (BGRED)
      00000000 to 00000255.
      8 BCS-N.

  - id: BGGREEN
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Background Green (BGGREEN)
      00000000 to 00000255.
      8 BCS-N.

  - id: BGBLUE
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Background Blue (BGBLUE)
      00000000 to 00000255.
      8 BCS-N.

  - id: PIXSIZE
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Pixel Size (PIXSIZE)
      Pixels per PIXUNITS, for INCHES or CENTIMETERS only.
      00000000 to 99999999.
      8 BCS-N.

  - id: PIXUNITS
    type: str
    size: 40
    encoding: BCS-A
    doc: |
      Pixel Units (PIXUNITS)
      Unit of measure for printing a pixel of the composition:
      DEVICE PIXELS, INCHES, CENTIMETERS or POINTS.
      40 BCS-A.
