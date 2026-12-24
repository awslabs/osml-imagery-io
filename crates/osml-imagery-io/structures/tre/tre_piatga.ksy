meta:
  id: tre_piatga
  title: Profile for Imagery Archives Target TRE (Version A)
  endian: be

doc: |
  PIATGA TRE - Profile for Imagery Archives Target Extension - Version A

  Descriptive data for one target identified in the image; the
  predecessor of PIATGB. One PIATGA per target, up to 250 per data type,
  in the extended subheader of the data type (image, symbol, label or
  text) it describes, or in an overflow DES.

  Fixed length: 96 bytes (CEL 00096).

  Reference: STDI-0002 Version 2.1 (16 November 2000), Profile for Imagery Archives
  Extensions (PIAE) 2.0, Section 10.3, Tables 10-7 and 10-8. PIACAT and
  PERCOVER are numeric (N) there and BCS-N here; the other fields are
  A/N and BCS-A. The current STDI-0002 Volume 1, Appendix C defines only
  PIATGB, whose first eight fields match these.

  The current Appendix C, Section C.7 cross-reference lists the SPIA
  element TGTUTM as A/N16; Table 10-8 gives TGTUTM 15 bytes, which is
  used here.

seq:
  - id: TGTUTM
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Target UTM (TGTUTM)
      XXXNNnnnnnnnnnn.
      15 BCS-A.

  - id: PIATGAID
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Target Identification (PIATGAID)
      6-character area target ID, 10-character BE, or
      15-character BE + suffix.
      15 BCS-A.

  - id: PIACTRY
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Country Code (PIACTRY)
      FIPS 10-3.
      2 BCS-A.

  - id: PIACAT
    type: str
    size: 5
    encoding: BCS-N
    doc: |
      Category Code (PIACAT)
      DIAM 65-3-1.
      5 BCS-N.

  - id: TGTGEO
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Target Geographic Coordinates (TGTGEO)
      ddmmssXdddmmssY.
      15 BCS-A.

  - id: DATUM
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Target Coordinate Datum (DATUM)
      3 BCS-A.

  - id: TGTNAME
    type: str
    size: 38
    encoding: BCS-A
    doc: |
      Target Name (TGTNAME)
      38 BCS-A.

  - id: PERCOVER
    type: str
    size: 3
    encoding: BCS-N
    doc: |
      Percentage of Coverage (PERCOVER)
      000 to 100.
      3 BCS-N.
