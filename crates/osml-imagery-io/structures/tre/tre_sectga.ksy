meta:
  id: tre_sectga
  title: Secondary Targeting Information TRE
  endian: be

doc: |
  SECTGA TRE - Secondary Targeting Information Extension - Version A

  A secondary target tasked in the original collection. Up to 250 SECTGA
  may appear in a file; N_SEC in EXOPTA or EXPLTA gives the count.
  Either SEC_ID, SEC_BE, or both must hold a valid identifier.

  Fixed length: 28 bytes (CEL 00028).

  Reference: STDI-0002 Volume 1, Appendix E (ASDE), Section E.3.13,
  Table E-23, and STDI-0002 Version 2.1 (16 November 2000), Table 8-23, which agree.

seq:
  - id: SEC_ID
    type: str
    size: 12
    encoding: BCS-A
    doc: |
      Designator of Secondary Target (SEC_ID)
      BCS spaces allowed.
      12 BCS-A.

  - id: SEC_BE
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Secondary Target BE Number (SEC_BE)
      Basic Encyclopedia (BE) ID or non-BE ID of the secondary
      target, in a JBP TGTID target ID format. BCS spaces allowed.
      15 BCS-A.

  - id: RESERVED_001
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Reserved (RESERVED_001)
      Always 0.
      1 BCS-A.
