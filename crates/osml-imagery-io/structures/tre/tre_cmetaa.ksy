meta:
  id: tre_cmetaa
  title: Complex Metadata TRE
  endian: be

doc: |
  CMETAA TRE - Complex Metadata Extension - Version A

  Image formation, polarimetric, collection geometry and waveform
  metadata for complex SAR imagery, defined by the Complex SAR Data
  Format Initiative (CDFI).

  Fixed length: 1572 bytes; the three CG_MAP_TYPE groups (GEOD, MGRS,
  NA) are each 133 bytes.

  Reference: STDI-0002 Version 2.1 (16 November 2000), Section 17.7 (CDFI 1.31C,
  1 September 2000), field indexes 100 to 19400. Character sets follow
  the table's A/N size column (A = BCS-A, N = BCS-N).

  Notes on the table:
  - It gives TREL as 01582, but its fields total 1572 bytes, which is
    the CEL carried in practice.
  - It names both index 100 and index 200 RELATED_TRES; index 200 (the
    120-byte list of related TRE names) is ADDITIONAL_TRES here.
  - It names index 8000 IF_SR_AMOUNT (third iteration); here it is
    IF_SR_AMOUNT3, alongside IF_SR_AMOUNT1 and IF_SR_AMOUNT2.

seq:
  - id: RELATED_TRES
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Number of Related TREs (RELATED_TRES)
      2 BCS-N.

  - id: ADDITIONAL_TRES
    type: str
    size: 120
    encoding: BCS-A
    doc: |
      Related TRE Names (ADDITIONAL_TRES)
      Index 200 (named RELATED_TRES in the table): names of the
      related TREs, 6 bytes each.
      120 BCS-A.

  - id: RD_PRC_NO
    type: str
    size: 12
    encoding: BCS-A
    doc: |
      Processor Version Number (RD_PRC_NO)
      12 BCS-A.

  - id: IF_PROCESS
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Image Formation Processing Method (IF_PROCESS)
      4 BCS-A.

  - id: RD_CEN_FREQ
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Nominal Center Frequency Band (RD_CEN_FREQ)
      4 BCS-A.

  - id: RD_MODE
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Collection Mode (RD_MODE)
      5 BCS-A.

  - id: RD_PATCH_NO
    type: str
    size: 4
    encoding: BCS-N
    doc: |
      Data Patch Number (RD_PATCH_NO)
      4 BCS-N.

  - id: CMPLX_DOMAIN
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Complex Domain (CMPLX_DOMAIN)
      5 BCS-A.

  - id: CMPLX_MAG_REMAP_TYPE
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Magnitude Remap Type (CMPLX_MAG_REMAP_TYPE)
      4 BCS-A.

  - id: CMPLX_LIN_SCALE
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Linear Scale Factor (CMPLX_LIN_SCALE)
      7 BCS-N.

  - id: CMPLX_AVG_POWER
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Complex Average Power (CMPLX_AVG_POWER)
      7 BCS-N.

  - id: CMPLX_LINLOG_TP
    type: str
    size: 5
    encoding: BCS-N
    doc: |
      Linear-Log Transition Point (CMPLX_LINLOG_TP)
      5 BCS-N.

  - id: CMPLX_PHASE_QUANT_FLAG
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Phase Quantization Flag (CMPLX_PHASE_QUANT_FLAG)
      3 BCS-A.

  - id: CMPLX_PHASE_QUANT_BIT_DEPTH
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Phase Quantization Bit Depth (CMPLX_PHASE_QUANT_BIT_DEPTH)
      2 BCS-N.

  - id: CMPLX_SIZE_1
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Size of First Pixel Component (CMPLX_SIZE_1)
      2 BCS-N.

  - id: CMPLX_IC_1
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Data Compression of First Pixel Component (CMPLX_IC_1)
      2 BCS-A.

  - id: CMPLX_SIZE_2
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Size of Second Pixel Component (CMPLX_SIZE_2)
      2 BCS-N.

  - id: CMPLX_IC_2
    type: str
    size: 2
    encoding: BCS-A
    doc: |
      Data Compression of Second Pixel Component (CMPLX_IC_2)
      2 BCS-A.

  - id: CMPLX_IC_BPP
    type: str
    size: 5
    encoding: BCS-N
    doc: |
      Complex Imagery Compressed Bits per Pixel (CMPLX_IC_BPP)
      5 BCS-N.

  - id: CMPLX_WEIGHT
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Type of Weighting (CMPLX_WEIGHT)
      3 BCS-A.

  - id: CMPLX_AZ_SLL
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Azimuth Sidelobe Level (CMPLX_AZ_SLL)
      2 BCS-N.

  - id: CMPLX_RNG_SLL
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Range Sidelobe Level (CMPLX_RNG_SLL)
      2 BCS-N.

  - id: CMPLX_AZ_TAY_NBAR
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Azimuth Taylor n-bar (CMPLX_AZ_TAY_NBAR)
      2 BCS-N.

  - id: CMPLX_RNG_TAY_NBAR
    type: str
    size: 2
    encoding: BCS-N
    doc: |
      Range Taylor n-bar (CMPLX_RNG_TAY_NBAR)
      2 BCS-N.

  - id: CMPLX_WEIGHT_NORM
    type: str
    size: 3
    encoding: BCS-A
    doc: |
      Weighting Normalization (CMPLX_WEIGHT_NORM)
      3 BCS-A.

  - id: CMPLX_SIGNAL_PLANE
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Complex Signal Plane (CMPLX_SIGNAL_PLANE)
      1 BCS-A.

  - id: IF_DC_SF_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Row Location of DC in Signal Frame (IF_DC_SF_ROW)
      6 BCS-N.

  - id: IF_DC_SF_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Column Location of DC in Signal Frame (IF_DC_SF_COL)
      6 BCS-N.

  - id: IF_PATCH_1_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Left Signal Corner, Row (IF_PATCH_1_ROW)
      6 BCS-N.

  - id: IF_PATCH_1_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Left Signal Corner, Column (IF_PATCH_1_COL)
      6 BCS-N.

  - id: IF_PATCH_2_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Right Signal Corner, Row (IF_PATCH_2_ROW)
      6 BCS-N.

  - id: IF_PATCH_2_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Right Signal Corner, Column (IF_PATCH_2_COL)
      6 BCS-N.

  - id: IF_PATCH_3_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Right Signal Corner, Row (IF_PATCH_3_ROW)
      6 BCS-N.

  - id: IF_PATCH_3_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Right Signal Corner, Column (IF_PATCH_3_COL)
      6 BCS-N.

  - id: IF_PATCH_4_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Left Signal Corner, Row (IF_PATCH_4_ROW)
      6 BCS-N.

  - id: IF_PATCH_4_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Left Signal Corner, Column (IF_PATCH_4_COL)
      6 BCS-N.

  - id: IF_DC_IS_ROW
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Row Location of DC in Image Space (IF_DC_IS_ROW)
      8 BCS-N.

  - id: IF_DC_IS_COL
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Column Location of DC in Image Space (IF_DC_IS_COL)
      8 BCS-N.

  - id: IF_IMG_ROW_DC
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Row Location of Patch (IF_IMG_ROW_DC)
      8 BCS-N.

  - id: IF_IMG_COL_DC
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Column Location of Patch (IF_IMG_COL_DC)
      8 BCS-N.

  - id: IF_TILE_1_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Left Tile Corner, Row (IF_TILE_1_ROW)
      6 BCS-N.

  - id: IF_TILE_1_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Left Tile Corner, Column (IF_TILE_1_COL)
      6 BCS-N.

  - id: IF_TILE_2_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Right Tile Corner, Row (IF_TILE_2_ROW)
      6 BCS-N.

  - id: IF_TILE_2_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Upper Right Tile Corner, Column (IF_TILE_2_COL)
      6 BCS-N.

  - id: IF_TILE_3_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Right Tile Corner, Row (IF_TILE_3_ROW)
      6 BCS-N.

  - id: IF_TILE_3_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Right Tile Corner, Column (IF_TILE_3_COL)
      6 BCS-N.

  - id: IF_TILE_4_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Left Tile Corner, Row (IF_TILE_4_ROW)
      6 BCS-N.

  - id: IF_TILE_4_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Lower Left Tile Corner, Column (IF_TILE_4_COL)
      6 BCS-N.

  - id: IF_RD
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Range Deskew Flag (IF_RD)
      1 BCS-A.

  - id: IF_RGWLK
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Range Walk Correction (IF_RGWLK)
      1 BCS-A.

  - id: IF_KEYSTN
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Range Keystone/Curvature Correction (IF_KEYSTN)
      1 BCS-A.

  - id: IF_LINSFT
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Residual Linear Shift Correction (IF_LINSFT)
      1 BCS-A.

  - id: IF_SUBPATCH
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Sub-patch Phase Correction (IF_SUBPATCH)
      1 BCS-A.

  - id: IF_GEODIST
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Other Geometric Distortion Corrections (IF_GEODIST)
      1 BCS-A.

  - id: IF_RGFO
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Range Fall-off Correction (IF_RGFO)
      1 BCS-A.

  - id: IF_BEAM_COMP
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Antenna Beam Pattern Compensation (IF_BEAM_COMP)
      1 BCS-A.

  - id: IF_RGRES
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Range Direction Resolution (IF_RGRES)
      8 BCS-N.

  - id: IF_AZRES
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Azimuth Resolution (IF_AZRES)
      8 BCS-N.

  - id: IF_RSS
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Range Sample Spacing (IF_RSS)
      8 BCS-N.

  - id: IF_AZSS
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Azimuth Sample Spacing (IF_AZSS)
      8 BCS-N.

  - id: IF_RSR
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Range Sample Rate (IF_RSR)
      8 BCS-N.

  - id: IF_AZSR
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Azimuth Sample Rate (IF_AZSR)
      8 BCS-N.

  - id: IF_RFFT_SAMP
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Original Range Samples (IF_RFFT_SAMP)
      7 BCS-N.

  - id: IF_AZFFT_SAMP
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Original Azimuth Samples (IF_AZFFT_SAMP)
      7 BCS-N.

  - id: IF_RFFT_TOT
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Total Range Samples (IF_RFFT_TOT)
      7 BCS-N.

  - id: IF_AZFFT_TOT
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Total Azimuth Samples (IF_AZFFT_TOT)
      7 BCS-N.

  - id: IF_SUBP_ROW
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Sub-patch Size, Row (IF_SUBP_ROW)
      6 BCS-N.

  - id: IF_SUBP_COL
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Sub-patch Size, Column (IF_SUBP_COL)
      6 BCS-N.

  - id: IF_SUB_RG
    type: str
    size: 4
    encoding: BCS-N
    doc: |
      Sub-patch Count, Range (IF_SUB_RG)
      4 BCS-N.

  - id: IF_SUB_AZ
    type: str
    size: 4
    encoding: BCS-N
    doc: |
      Sub-patch Count, Azimuth (IF_SUB_AZ)
      4 BCS-N.

  - id: IF_RFFTS
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      FFT Sign Convention in Range (IF_RFFTS)
      1 BCS-A.

  - id: IF_AFFTS
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      FFT Sign Convention in Azimuth (IF_AFFTS)
      1 BCS-A.

  - id: IF_RANGE_DATA
    type: str
    size: 7
    encoding: BCS-A
    doc: |
      Range Data Range (IF_RANGE_DATA)
      7 BCS-A.

  - id: IF_INCPH
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Increasing Phase (IF_INCPH)
      1 BCS-A.

  - id: IF_SR_NAME1
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Super-Resolution Algorithm Name, First Iteration (IF_SR_NAME1)
      8 BCS-A.

  - id: IF_SR_AMOUNT1
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Super-Resolution Amount, First Iteration (IF_SR_AMOUNT1)
      8 BCS-N.

  - id: IF_SR_NAME2
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Super-Resolution Algorithm Name, Second Iteration (IF_SR_NAME2)
      8 BCS-A.

  - id: IF_SR_AMOUNT2
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Super-Resolution Amount, Second Iteration (IF_SR_AMOUNT2)
      8 BCS-N.

  - id: IF_SR_NAME3
    type: str
    size: 8
    encoding: BCS-A
    doc: |
      Super-Resolution Algorithm Name, Third Iteration (IF_SR_NAME3)
      8 BCS-A.

  - id: IF_SR_AMOUNT3
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Super-Resolution Amount, Third Iteration (IF_SR_AMOUNT3)
      8 BCS-N.

  - id: AF_TYPE1
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      First Autofocus Iteration (AF_TYPE1)
      5 BCS-A.

  - id: AF_TYPE2
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Second Autofocus Iteration (AF_TYPE2)
      5 BCS-A.

  - id: AF_TYPE3
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Third Autofocus Iteration (AF_TYPE3)
      5 BCS-A.

  - id: POL_TR
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Transmit Polarization (POL_TR)
      1 BCS-A.

  - id: POL_RE
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Receive Polarization (POL_RE)
      1 BCS-A.

  - id: POL_REFERENCE
    type: str
    size: 40
    encoding: BCS-A
    doc: |
      Polarization Frame of Reference (POL_REFERENCE)
      40 BCS-A.

  - id: POL
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Polarimetric Data Set (POL)
      1 BCS-A.

  - id: POL_REG
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Pixel Registered (POL_REG)
      1 BCS-A.

  - id: POL_ISO_1
    type: str
    size: 5
    encoding: BCS-N
    doc: |
      Minimum Polarization Isolation (POL_ISO_1)
      5 BCS-N.

  - id: POL_BAL
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Polarimetric Balancing (POL_BAL)
      1 BCS-A.

  - id: POL_BAL_MAG
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Polarimetric Balance Magnitude (POL_BAL_MAG)
      8 BCS-N.

  - id: POL_BAL_PHS
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Polarimetric Balance Phase (POL_BAL_PHS)
      8 BCS-N.

  - id: POL_HCOMP
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Radar Hardware Compensation (POL_HCOMP)
      1 BCS-A.

  - id: POL_HCOMP_BASIS
    type: str
    size: 10
    encoding: BCS-A
    doc: |
      Hardware Compensation Basis (POL_HCOMP_BASIS)
      10 BCS-A.

  - id: POL_HCOMP_COEF_1
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Hardware Compensation Coefficient 1 (POL_HCOMP_COEF_1)
      9 BCS-N.

  - id: POL_HCOMP_COEF_2
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Hardware Compensation Coefficient 2 (POL_HCOMP_COEF_2)
      9 BCS-N.

  - id: POL_HCOMP_COEF_3
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Hardware Compensation Coefficient 3 (POL_HCOMP_COEF_3)
      9 BCS-N.

  - id: POL_AFCOMP
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Autofocus Compensation (POL_AFCOMP)
      1 BCS-A.

  - id: POL_SPARE_A
    type: str
    size: 15
    encoding: BCS-A
    doc: |
      Spare Alphanumeric Field (POL_SPARE_A)
      15 BCS-A.

  - id: POL_SPARE_N
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Spare Numeric Field (POL_SPARE_N)
      9 BCS-N.

  - id: T_UTC_YYYYMMMDD
    type: str
    size: 9
    encoding: BCS-A
    doc: |
      Collection Date (UTC) (T_UTC_YYYYMMMDD)
      9 BCS-A.

  - id: T_HHMMSSUTC
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Collection Time (UTC) (T_HHMMSSUTC)
      6 BCS-N.

  - id: T_HHMMSSLOCAL
    type: str
    size: 6
    encoding: BCS-A
    doc: |
      Collection Time (Local) (T_HHMMSSLOCAL)
      6 BCS-A.

  - id: CG_SRAC
    type: str
    size: 11
    encoding: BCS-N
    doc: |
      Slant Range at Sensor Reference Point (CG_SRAC)
      11 BCS-N.

  - id: CG_SLANT_CONFIDENCE
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Slant Range 95% Confidence Interval (CG_SLANT_CONFIDENCE)
      7 BCS-N.

  - id: CG_CROSS
    type: str
    size: 11
    encoding: BCS-N
    doc: |
      Cross Track Range (CG_CROSS)
      11 BCS-N.

  - id: CG_CROSS_CONFIDENCE
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Cross Track Range 95% Confidence Interval (CG_CROSS_CONFIDENCE)
      7 BCS-N.

  - id: CG_CAAC
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Cone Angle (CG_CAAC)
      9 BCS-N.

  - id: CG_CONE_CONFIDENCE
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Cone Angle 95% Confidence (CG_CONE_CONFIDENCE)
      6 BCS-N.

  - id: CG_GPSAC
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Ground Plane Squint Angle (CG_GPSAC)
      8 BCS-N.

  - id: CG_GPSAC_CONFIDENCE
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Ground Plane Squint Angle 95% Confidence (CG_GPSAC_CONFIDENCE)
      6 BCS-N.

  - id: CG_SQUINT
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Slant Plane Squint Angle (CG_SQUINT)
      8 BCS-N.

  - id: CG_GAAC
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Grazing Angle (CG_GAAC)
      7 BCS-N.

  - id: CG_GAAC_CONFIDENCE
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Grazing Angle 95% Confidence (CG_GAAC_CONFIDENCE)
      6 BCS-N.

  - id: CG_INCIDENT
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Incidence Angle (CG_INCIDENT)
      7 BCS-N.

  - id: CG_SLOPE
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Slope Angle (CG_SLOPE)
      7 BCS-N.

  - id: CG_TILT
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Tilt Angle (CG_TILT)
      8 BCS-N.

  - id: CG_LD
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Look Direction (CG_LD)
      1 BCS-A.

  - id: CG_NORTH
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      North Relative to Top Image Edge (CG_NORTH)
      8 BCS-N.

  - id: CG_NORTH_CONFIDENCE
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      North Angle 95% Confidence (CG_NORTH_CONFIDENCE)
      6 BCS-N.

  - id: CG_EAST
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      East Relative to Top Image Edge (CG_EAST)
      8 BCS-N.

  - id: CG_RLOS
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Range LOS Relative to Top Image Edge (CG_RLOS)
      8 BCS-N.

  - id: CG_LOS_CONFIDENCE
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Range LOS 95% Confidence (CG_LOS_CONFIDENCE)
      6 BCS-N.

  - id: CG_LAYOVER
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Layover Angle (CG_LAYOVER)
      8 BCS-N.

  - id: CG_SHADOW
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Shadow Angle (CG_SHADOW)
      8 BCS-N.

  - id: CG_OPM
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Out of Plane Motion (CG_OPM)
      7 BCS-N.

  - id: CG_MODEL
    type: str
    size: 5
    encoding: BCS-A
    doc: |
      Coordinate Reference System (CG_MODEL)
      ECEF or WGS84.
      5 BCS-A.

  - id: CG_AMPT_X
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aim Point of Antenna, X (CG_AMPT_X)
      13 BCS-N.

  - id: CG_AMPT_Y
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aim Point of Antenna, Y (CG_AMPT_Y)
      13 BCS-N.

  - id: CG_AMPT_Z
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aim Point of Antenna, Z (CG_AMPT_Z)
      13 BCS-N.

  - id: CG_AP_CONF_XY
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Aim Point Confidence, X/Y (CG_AP_CONF_XY)
      6 BCS-N.

  - id: CG_AP_CONF_Z
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Aim Point Confidence, Z (CG_AP_CONF_Z)
      6 BCS-N.

  - id: CG_APCEN_X
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aperture Center, X (CG_APCEN_X)
      13 BCS-N.

  - id: CG_APCEN_Y
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aperture Center, Y (CG_APCEN_Y)
      13 BCS-N.

  - id: CG_APCEN_Z
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Aperture Center, Z (CG_APCEN_Z)
      13 BCS-N.

  - id: CG_APER_CONF_XY
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Aperture Center Confidence, X/Y (CG_APER_CONF_XY)
      6 BCS-N.

  - id: CG_APER_CONF_Z
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Aperture Center Confidence, Z (CG_APER_CONF_Z)
      6 BCS-N.

  - id: CG_FPNUV_X
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Focal Plane Normal Unit Vector, X (CG_FPNUV_X)
      9 BCS-N.

  - id: CG_FPNUV_Y
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Focal Plane Normal Unit Vector, Y (CG_FPNUV_Y)
      9 BCS-N.

  - id: CG_FPNUV_Z
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Focal Plane Normal Unit Vector, Z (CG_FPNUV_Z)
      9 BCS-N.

  - id: CG_IDPNUVX
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Image Display Plane Normal Unit Vector, X (CG_IDPNUVX)
      9 BCS-N.

  - id: CG_IDPNUVY
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Image Display Plane Normal Unit Vector, Y (CG_IDPNUVY)
      9 BCS-N.

  - id: CG_IDPNUVZ
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Image Display Plane Normal Unit Vector, Z (CG_IDPNUVZ)
      9 BCS-N.

  - id: CG_SCECN_X
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Scene Center, X (CG_SCECN_X)
      13 BCS-N.

  - id: CG_SCECN_Y
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Scene Center, Y (CG_SCECN_Y)
      13 BCS-N.

  - id: CG_SCECN_Z
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Scene Center, Z (CG_SCECN_Z)
      13 BCS-N.

  - id: CG_SC_CONF_XY
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Scene Center Confidence, X/Y (CG_SC_CONF_XY)
      6 BCS-N.

  - id: CG_SC_CONF_Z
    type: str
    size: 6
    encoding: BCS-N
    doc: |
      Scene Center Confidence, Z (CG_SC_CONF_Z)
      6 BCS-N.

  - id: CG_SWWD
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Swath Width (CG_SWWD)
      8 BCS-N.

  - id: CG_SNVEL_X
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Velocity, X (CG_SNVEL_X)
      10 BCS-N.

  - id: CG_SNVEL_Y
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Velocity, Y (CG_SNVEL_Y)
      10 BCS-N.

  - id: CG_SNVEL_Z
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Velocity, Z (CG_SNVEL_Z)
      10 BCS-N.

  - id: CG_SNACC_X
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Acceleration, X (CG_SNACC_X)
      10 BCS-N.

  - id: CG_SNACC_Y
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Acceleration, Y (CG_SNACC_Y)
      10 BCS-N.

  - id: CG_SNACC_Z
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Sensor Nominal Acceleration, Z (CG_SNACC_Z)
      10 BCS-N.

  - id: CG_SNATT_ROLL
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Sensor Nominal Attitude, Roll (CG_SNATT_ROLL)
      8 BCS-N.

  - id: CG_SNATT_PITCH
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Sensor Nominal Attitude, Pitch (CG_SNATT_PITCH)
      8 BCS-N.

  - id: CG_SNATT_YAW
    type: str
    size: 8
    encoding: BCS-N
    doc: |
      Sensor Nominal Attitude, Yaw (CG_SNATT_YAW)
      8 BCS-N.

  - id: CG_GTP_X
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Geoid Tangent Plane Normal, X (CG_GTP_X)
      9 BCS-N.

  - id: CG_GTP_Y
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Geoid Tangent Plane Normal, Y (CG_GTP_Y)
      9 BCS-N.

  - id: CG_GTP_Z
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Geoid Tangent Plane Normal, Z (CG_GTP_Z)
      9 BCS-N.

  - id: CG_MAP_TYPE
    type: str
    size: 4
    encoding: BCS-A
    doc: |
      Mapping Coordinate (CG_MAP_TYPE)
      GEOD, MGRS or NA; selects which 133-byte group follows.
      4 BCS-A.

  - id: CG_PATCH_LATCEN
    type: str
    size: 11
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude of Patch Center (CG_PATCH_LATCEN)
      11 BCS-N.

  - id: CG_PATCH_LNGCEN
    type: str
    size: 12
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude of Patch Center (CG_PATCH_LNGCEN)
      12 BCS-N.

  - id: CG_PATCH_LTCORUL
    type: str
    size: 11
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude of Upper Left Corner (CG_PATCH_LTCORUL)
      11 BCS-N.

  - id: CG_PATCH_LGCORUL
    type: str
    size: 12
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude of Upper Left Corner (CG_PATCH_LGCORUL)
      12 BCS-N.

  - id: CG_PATCH_LTCORUR
    type: str
    size: 11
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude of Upper Right Corner (CG_PATCH_LTCORUR)
      11 BCS-N.

  - id: CG_PATCH_LGCORUR
    type: str
    size: 12
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude of Upper Right Corner (CG_PATCH_LGCORUR)
      12 BCS-N.

  - id: CG_PATCH_LTCORLR
    type: str
    size: 11
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude of Lower Right Corner (CG_PATCH_LTCORLR)
      11 BCS-N.

  - id: CG_PATCH_LGCORLR
    type: str
    size: 12
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude of Lower Right Corner (CG_PATCH_LGCORLR)
      12 BCS-N.

  - id: CG_PATCH_LTCORLL
    type: str
    size: 11
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude of Lower Left Corner (CG_PATCH_LTCORLL)
      11 BCS-N.

  - id: CG_PATCH_LNGCOLL
    type: str
    size: 12
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude of Lower Left Corner (CG_PATCH_LNGCOLL)
      12 BCS-N.

  - id: CG_PATCH_LAT_CONFIDENCE
    type: str
    size: 9
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Latitude 95% Confidence (CG_PATCH_LAT_CONFIDENCE)
      9 BCS-N.

  - id: CG_PATCH_LONG_CONFIDENCE
    type: str
    size: 9
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "GEOD"
    doc: |
      Longitude 95% Confidence (CG_PATCH_LONG_CONFIDENCE)
      9 BCS-N.

  - id: CG_MGRS_CENT
    type: str
    size: 23
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Image Center (CG_MGRS_CENT)
      23 BCS-A.

  - id: CG_MGRSCORUL
    type: str
    size: 23
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Upper Left Corner (CG_MGRSCORUL)
      23 BCS-A.

  - id: CG_MGRSCORUR
    type: str
    size: 23
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Upper Right Corner (CG_MGRSCORUR)
      23 BCS-A.

  - id: CG_MGRSCORLR
    type: str
    size: 23
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Lower Right Corner (CG_MGRSCORLR)
      23 BCS-A.

  - id: CG_MGRCORLL
    type: str
    size: 23
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Lower Left Corner (CG_MGRCORLL)
      23 BCS-A.

  - id: CG_MGRS_CONFIDENCE
    type: str
    size: 7
    encoding: BCS-N
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS 95% Confidence (CG_MGRS_CONFIDENCE)
      7 BCS-N.

  - id: CG_MGRS_PAD
    type: str
    size: 11
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "MGRS"
    doc: |
      MGRS Pad (CG_MGRS_PAD)
      11 BCS-A.

  - id: CG_MAP_TYPE_BLANK
    type: str
    size: 133
    encoding: BCS-A
    if: CG_MAP_TYPE.strip == "NA"
    doc: |
      Mapping Group Blank Fill (CG_MAP_TYPE_BLANK)
      Present when CG_MAP_TYPE is NA.
      133 BCS-A.

  - id: CG_SPARE_A
    type: str
    size: 144
    encoding: BCS-A
    doc: |
      Spare Alphanumeric Field (CG_SPARE_A)
      144 BCS-A.

  - id: CA_CALPA
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Radiometric Calibration Parameter (CA_CALPA)
      7 BCS-N.

  - id: WF_SRTFR
    type: str
    size: 14
    encoding: BCS-N
    doc: |
      Chirp Start Frequency (WF_SRTFR)
      14 BCS-N.

  - id: WF_ENDFR
    type: str
    size: 14
    encoding: BCS-N
    doc: |
      Chirp End Frequency (WF_ENDFR)
      14 BCS-N.

  - id: WF_CHRPRT
    type: str
    size: 10
    encoding: BCS-N
    doc: |
      Chirp Rate (WF_CHRPRT)
      10 BCS-N.

  - id: WF_WIDTH
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Pulse Width (WF_WIDTH)
      9 BCS-N.

  - id: WF_CENFRQ
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Center Frequency (WF_CENFRQ)
      13 BCS-N.

  - id: WF_BW
    type: str
    size: 13
    encoding: BCS-N
    doc: |
      Chirp Bandwidth (WF_BW)
      13 BCS-N.

  - id: WF_PRF
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Pulse Repetition Frequency (WF_PRF)
      7 BCS-N.

  - id: WF_PRI
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Pulse Repetition Interval (WF_PRI)
      9 BCS-N.

  - id: WF_CDP
    type: str
    size: 7
    encoding: BCS-N
    doc: |
      Coherent Data Period (WF_CDP)
      7 BCS-N.

  - id: WF_NUMBER_OF_PULSES
    type: str
    size: 9
    encoding: BCS-N
    doc: |
      Number of Pulses (WF_NUMBER_OF_PULSES)
      9 BCS-N.

  - id: VPH_COND
    type: str
    size: 1
    encoding: BCS-A
    doc: |
      Video Phase History Conditioned (VPH_COND)
      1 BCS-A.
