meta:
  id: tre_regptb
  title: Registration Points TRE
  endian: be

doc: |
  REGPTB TRE - Registration Points Extension - Version B

  Registration points identify specific pixels of image or map data and
  give their spatial location (geographic or cartographic) in the
  absolute coordinate system defined by GEOPSB (and possibly PRJPSB).

  Variable length: CEL = 4 + NUM_PTS x 77 (00081 to 99950).

  Reference: STDI-0002 Volume 1, Appendix P (GeoSDEs), Section
  P.3.2.5.6, Table P-7.

seq:
  - id: NUM_PTS
    type: str
    size: 4
    encoding: BCS-N
    doc: |
      Number of Registration Points (NUM_PTS)
      0001 to 1298.
      4 BCS-N.

  - id: POINTS
    type: registration_point
    repeat: expr
    repeat-expr: NUM_PTS.to_i
    doc: One entry per registration point (n = 0001 to NUM_PTS).

types:
  registration_point:
    doc: |
      One entry per registration point (n = 0001 to NUM_PTS).
    seq:
      - id: PID
        type: str
        size: 10
        encoding: BCS-A
        doc: |
          nth Registration Point ID (PID)
          Unique identifier of the registration point.
          10 BCS-A.

      - id: LON
        type: str
        size: 15
        encoding: BCS-N
        doc: |
          Longitude/Easting of the nth Registration Point (LON)
          Easting when GEOPSB.UNI is M, otherwise longitude.
          15 BCS-N.

      - id: LAT
        type: str
        size: 15
        encoding: BCS-N
        doc: |
          Latitude/Northing of the nth Registration Point (LAT)
          Northing when GEOPSB.UNI is M, otherwise latitude.
          15 BCS-N.

      - id: ZVL
        type: str
        size: 15
        encoding: BCS-A
        doc: |
          Elevation of the nth Registration Point (ZVL)
          All BCS spaces (default) when no vertical reference is defined.
          15 BCS-A.

      - id: DIX
        type: str
        size: 11
        encoding: BCS-N
        doc: |
          Column Number of the nth Registration Point (DIX)
          11 BCS-N.

      - id: DIY
        type: str
        size: 11
        encoding: BCS-N
        doc: |
          Row Number of the nth Registration Point (DIY)
          11 BCS-N.
