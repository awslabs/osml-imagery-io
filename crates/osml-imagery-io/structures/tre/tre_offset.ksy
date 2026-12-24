meta:
  id: tre_offset
  title: Image Offset TRE
  endian: be

doc: |
  OFFSET TRE - Image Offset Extension

  Offset of the first pixel of an image from the first pixel of the
  full image described by the accompanying support data, so that a
  differently blocked or unaligned image can be located in the full
  image.

  Fixed length: 16 bytes (CEL 00016).

  Reference: MIL-STD-2500A, Appendix B, Section 30.2.2, Table B-2
  (OFFSET format), and STDI-0002 Version 2.1 (16 November 2000), Section 13.0,
  Table 13-1, which agree. STDI-0002 Main Body lists OFFSET (former Appendix J)
  as retired.

seq:
  - id: LINE
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Align-Scan Offset of First Pixel (LINE)
      0 to 99999999.
      8 BCS-N.

  - id: SAMPLE
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Cross-Scan Offset of First Pixel (SAMPLE)
      0 to 99999999.
      8 BCS-N.
