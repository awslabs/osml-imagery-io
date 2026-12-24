meta:
  id: tre_faccbb
  title: FACC Attribute and Value Codes TRE
  endian: be

doc: |
  FACCBB TRE - FACC Attribute and Value Codes Extension - Version B

  Defines the FACC attribute codes used in the image segment and, for
  each attribute, its values or nominal codes. Required when the image
  segment holds a matrix (ICAT = MATR).

  Variable length (CEL 00180 to 99985).

  Reference: STDI-0002 Volume 1, Appendix P (GeoSDEs), Section P.3.2.8.2,
  Table P-15.

seq:
  - id: NUM_ATT
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Number of Attributes (NUM_ATT)
      Number of FACC attributes to follow. 01 to 99.
      2 BCS-N.

  - id: ATTRIBUTES
    type: attribute
    repeat: expr
    repeat-expr: NUM_ATT.to_i
    doc: One entry per attribute (n = 01 to NUM_ATT).

types:
  attribute:
    doc: |
      One entry per attribute (n = 01 to NUM_ATT).
    seq:
      - id: CODE
        type: str
        size: 3
        encoding: BCS-A
        doc: |
          Code of the nth Attribute (CODE)
          Attribute code used in the image segment (Table P-24).
          3 BCS-A.

      - id: NAME
        type: str
        size: 80
        encoding: BCS-A
        doc: |
          Name of the nth Attribute (NAME)
          Name of the attribute code in CODE.
          80 BCS-A.

      - id: STATUS
        type: str
        size: 4
        encoding: BCS-A
        doc: |
          Status of the nth Attribute (STATUS)
          FACC (default) when CODE is defined in the DIGEST FACC;
          any other value means CODE was proposed for registration.
          BCS spaces allowed.
          4 BCS-A.

      - id: UNITS
        type: str
        size: 4
        encoding: BCS-A
        doc: |
          Units of the nth Attribute (UNITS)
          Units of measure of the attribute values (Table P-22),
          or all BCS spaces (default).
          4 BCS-A.

      - id: NUM_VAL
        type: str
        size: 3
        encoding: BCS-N
        doc: |
          Number of Values or Nominal Codes (NUM_VAL)
          Number of values or nominal codes to follow. 001 to 999.
          3 BCS-N.

      - id: VALUES
        type: attribute_value
        repeat: expr
        repeat-expr: NUM_VAL.to_i
        doc: One entry per value or nominal code (p = 001 to NUM_VAL).

  attribute_value:
    doc: |
      One entry per value or nominal code (p = 001 to NUM_VAL).
    seq:
      - id: LEN
        type: str
        size: 3
        encoding: BCS-N
        doc: |
          Length of the pth Value or Nominal Code (LEN)
          Length of VAL in bytes. 001 to 999.
          3 BCS-N.

      - id: VAL
        type: str
        size: LEN.to_i
        encoding: BCS-A
        doc: |
          pth Value or Nominal Code (VAL)
          Actual value or nominal code of the attribute (Table P-24).
          Table P-15 gives its character set as user-defined; it is read
          here as BCS-A text.
          BCS-A, width given by LEN.to_i.

      - id: DESC
        type: str
        size: 80
        encoding: BCS-A
        doc: |
          Description of the pth Value or Nominal Code (DESC)
          80 BCS-A.
