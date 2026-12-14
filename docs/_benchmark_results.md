### Read Performance Comparison

| Dataset | Access Pattern | IO (local) | IO (virtual) | IO (s3) | Zarr Local | Zarr S3 |
| --- | --- | --- | --- | --- | --- | --- |
| Synth Small TIFF | single tile | 1 | 0 | 415 | 2 | 142 |
| Synth COG Pyramid | small roi | 2 | 2 | 361 | 9 | 164 |
| Synth COG Pyramid | single tile | 3 | 1 | 233 | 5 | 239 |
| Tiny NITF (1MB) | single tile | 3 | 2 | 415 | 3 | 184 |
| Synth NITF R-set Pyramid | single tile | 3 | 3 | 288 | 3 | 154 |
| Synth Small NC | single tile | 3 | 2 | 348 | 3 | 150 |
| Tiny NITF (1MB) | small roi | 4 | 2 | 276 | 3 | 200 |
| Synth NITF R-set Pyramid | small roi | 4 | 5 | 437 | 6 | 416 |
| Synth Small TIFF | small roi | 4 | 3 | 688 | 5 | 390 |
| Synth Small NC | small roi | 5 | 4 | 321 | 24 | 195 |
| Synth Medium C3 | single tile | 5 | 4 | 249 | 3 | 148 |
| Synth Medium C8 | single tile | 6 | 4 | 316 | 22 | 141 |
| Synth Medium C3 | small roi | 7 | 7 | 255 | 6 | 168 |
| Synth Large NC | small roi | 8 | 6 | 751 | 13 | 606 |
| Synth Large NC | single tile | 10 | 4 | 487 | 8 | 253 |
| Synth Medium C8 | small roi | 16 | 22 | 176 | 12 | 166 |
| Umbra SIDD | small roi | 19 | 23 | 3494 | 42 | 3179 |
| WV Pan J2K (679MB) | single tile | 24 | 21 | 585 | 45 | 194 |
| Umbra SIDD | single tile | 30 | 25 | 4272 | 45 | 3261 |
| WV Pan J2K (679MB) | small roi | 88 | 112 | 802 | 94 | 499 |
| WV 8-band J2K (354MB) | single tile | 106 | 102 | 826 | 101 | 688 |
| WV 8-band J2K (354MB) | small roi | 739 | 858 | 3874 | 705 | 2096 |
| WV Pan J2K (679MB) | large roi | 902 | 1290 | 4577 | 791 | 2721 |

All times in milliseconds (ms).

### Tile Read IO

| Operation | Dataset | Access Pattern | Source | Fetch % | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| io_read | Synth COG Pyramid | single tile | local |  | 1 | 5 | 3 | 2 | 2 | 10 |
| io_read | Synth COG Pyramid | single tile | s3 | 100.0 | 185 | 269 | 233 | 244 | 43 | 3 |
| io_read | Synth COG Pyramid | single tile | virtual | 100.0 | 1 | 1 | 1 | 1 | 0 | 10 |
| io_read | Synth COG Pyramid | small roi | local |  | 1 | 3 | 2 | 2 | 1 | 10 |
| io_read | Synth COG Pyramid | small roi | s3 | 100.0 | 171 | 707 | 361 | 204 | 300 | 3 |
| io_read | Synth COG Pyramid | small roi | virtual | 100.0 | 2 | 2 | 2 | 2 | 0 | 10 |
| io_read | Synth Large NC | single tile | local |  | 5 | 39 | 10 | 7 | 10 | 10 |
| io_read | Synth Large NC | single tile | s3 | 1.7 | 327 | 690 | 487 | 445 | 185 | 3 |
| io_read | Synth Large NC | single tile | virtual | 1.7 | 3 | 5 | 4 | 4 | 0 | 10 |
| io_read | Synth Large NC | small roi | local |  | 5 | 27 | 8 | 6 | 7 | 10 |
| io_read | Synth Large NC | small roi | s3 | 14.2 | 642 | 877 | 751 | 735 | 119 | 3 |
| io_read | Synth Large NC | small roi | virtual | 14.2 | 5 | 7 | 6 | 6 | 1 | 10 |
| io_read | Synth Medium C3 | single tile | local |  | 4 | 9 | 5 | 4 | 1 | 10 |
| io_read | Synth Medium C3 | single tile | s3 | 127.8 | 230 | 269 | 249 | 247 | 19 | 3 |
| io_read | Synth Medium C3 | single tile | virtual | 127.8 | 3 | 5 | 4 | 3 | 0 | 10 |
| io_read | Synth Medium C3 | small roi | local |  | 5 | 8 | 7 | 7 | 1 | 10 |
| io_read | Synth Medium C3 | small roi | s3 | 127.8 | 238 | 270 | 255 | 255 | 16 | 3 |
| io_read | Synth Medium C3 | small roi | virtual | 127.8 | 6 | 8 | 7 | 7 | 1 | 10 |
| io_read | Synth Medium C8 | single tile | local |  | 4 | 8 | 6 | 5 | 1 | 10 |
| io_read | Synth Medium C8 | single tile | s3 | 100.0 | 178 | 590 | 316 | 179 | 238 | 3 |
| io_read | Synth Medium C8 | single tile | virtual | 100.0 | 4 | 5 | 4 | 4 | 0 | 10 |
| io_read | Synth Medium C8 | small roi | local |  | 15 | 17 | 16 | 15 | 1 | 10 |
| io_read | Synth Medium C8 | small roi | s3 | 100.0 | 163 | 186 | 176 | 180 | 12 | 3 |
| io_read | Synth Medium C8 | small roi | virtual | 100.0 | 20 | 25 | 22 | 22 | 2 | 10 |
| io_read | Synth NITF R-set Pyramid | single tile | local |  | 3 | 4 | 3 | 3 | 1 | 10 |
| io_read | Synth NITF R-set Pyramid | single tile | s3 | 3.1 | 239 | 335 | 288 | 289 | 48 | 3 |
| io_read | Synth NITF R-set Pyramid | single tile | virtual | 3.1 | 2 | 3 | 3 | 2 | 0 | 10 |
| io_read | Synth NITF R-set Pyramid | small roi | local |  | 4 | 5 | 4 | 4 | 1 | 10 |
| io_read | Synth NITF R-set Pyramid | small roi | s3 | 15.6 | 375 | 557 | 437 | 380 | 104 | 3 |
| io_read | Synth NITF R-set Pyramid | small roi | virtual | 15.6 | 4 | 6 | 5 | 5 | 0 | 10 |
| io_read | Synth Small NC | single tile | local |  | 3 | 4 | 3 | 3 | 1 | 10 |
| io_read | Synth Small NC | single tile | s3 | 12.5 | 220 | 471 | 348 | 354 | 126 | 3 |
| io_read | Synth Small NC | single tile | virtual | 12.5 | 2 | 3 | 2 | 2 | 0 | 10 |
| io_read | Synth Small NC | small roi | local |  | 3 | 9 | 5 | 4 | 2 | 10 |
| io_read | Synth Small NC | small roi | s3 | 62.4 | 316 | 328 | 321 | 318 | 6 | 3 |
| io_read | Synth Small NC | small roi | virtual | 62.4 | 4 | 5 | 4 | 4 | 0 | 10 |
| io_read | Synth Small TIFF | single tile | local |  | 0 | 2 | 1 | 0 | 1 | 10 |
| io_read | Synth Small TIFF | single tile | s3 | 12.5 | 368 | 466 | 415 | 411 | 49 | 3 |
| io_read | Synth Small TIFF | single tile | virtual | 12.5 | 0 | 1 | 0 | 0 | 0 | 10 |
| io_read | Synth Small TIFF | small roi | local |  | 2 | 6 | 4 | 5 | 1 | 10 |
| io_read | Synth Small TIFF | small roi | s3 | 62.5 | 660 | 717 | 688 | 687 | 28 | 3 |
| io_read | Synth Small TIFF | small roi | virtual | 62.5 | 1 | 5 | 3 | 2 | 1 | 10 |
| io_read | Tiny NITF (1MB) | single tile | local |  | 3 | 4 | 3 | 3 | 0 | 10 |
| io_read | Tiny NITF (1MB) | single tile | s3 | 106.2 | 264 | 693 | 415 | 289 | 241 | 3 |
| io_read | Tiny NITF (1MB) | single tile | virtual | 106.2 | 2 | 2 | 2 | 2 | 0 | 10 |
| io_read | Tiny NITF (1MB) | small roi | local |  | 3 | 5 | 4 | 4 | 0 | 10 |
| io_read | Tiny NITF (1MB) | small roi | s3 | 106.2 | 269 | 284 | 276 | 275 | 7 | 3 |
| io_read | Tiny NITF (1MB) | small roi | virtual | 106.2 | 2 | 3 | 2 | 2 | 0 | 10 |
| io_read | Umbra SIDD | single tile | local |  | 19 | 95 | 30 | 21 | 23 | 10 |
| io_read | Umbra SIDD | single tile | s3 | 100.1 | 3598 | 4942 | 4272 | 4276 | 672 | 3 |
| io_read | Umbra SIDD | single tile | virtual | 100.1 | 20 | 34 | 25 | 25 | 4 | 10 |
| io_read | Umbra SIDD | small roi | local |  | 17 | 31 | 19 | 18 | 4 | 10 |
| io_read | Umbra SIDD | small roi | s3 | 100.1 | 3466 | 3547 | 3494 | 3469 | 46 | 3 |
| io_read | Umbra SIDD | small roi | virtual | 100.1 | 20 | 29 | 23 | 23 | 3 | 10 |
| io_read | WV 8-band J2K (354MB) | single tile | local |  | 100 | 121 | 106 | 103 | 7 | 10 |
| io_read | WV 8-band J2K (354MB) | single tile | s3 | 1.6 | 666 | 1063 | 826 | 748 | 210 | 3 |
| io_read | WV 8-band J2K (354MB) | single tile | virtual | 1.6 | 100 | 106 | 102 | 101 | 2 | 10 |
| io_read | WV 8-band J2K (354MB) | small roi | local |  | 724 | 752 | 739 | 740 | 9 | 10 |
| io_read | WV 8-band J2K (354MB) | small roi | s3 | 13.9 | 2750 | 5435 | 3874 | 3437 | 1395 | 3 |
| io_read | WV 8-band J2K (354MB) | small roi | virtual | 13.9 | 842 | 918 | 858 | 850 | 23 | 10 |
| io_read | WV Pan J2K (679MB) | large roi | local |  | 814 | 993 | 902 | 910 | 54 | 10 |
| io_read | WV Pan J2K (679MB) | large roi | s3 | 6.1 | 4343 | 5010 | 4577 | 4378 | 375 | 3 |
| io_read | WV Pan J2K (679MB) | large roi | virtual | 6.1 | 1137 | 1414 | 1290 | 1285 | 98 | 10 |
| io_read | WV Pan J2K (679MB) | single tile | local |  | 23 | 27 | 24 | 24 | 1 | 10 |
| io_read | WV Pan J2K (679MB) | single tile | s3 | 0.1 | 368 | 746 | 585 | 641 | 195 | 3 |
| io_read | WV Pan J2K (679MB) | single tile | virtual | 0.1 | 19 | 26 | 21 | 20 | 2 | 10 |
| io_read | WV Pan J2K (679MB) | small roi | local |  | 78 | 98 | 88 | 87 | 5 | 10 |
| io_read | WV Pan J2K (679MB) | small roi | s3 | 0.5 | 616 | 940 | 802 | 852 | 168 | 3 |
| io_read | WV Pan J2K (679MB) | small roi | virtual | 0.5 | 106 | 116 | 112 | 112 | 3 | 10 |

All times in milliseconds (ms).

### Dted Parse

| Operation | Dataset | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- |
| dted_open_and_parse | test_bench_dted_open_and_parse | 0 | 1 | 1 | 1 | 0 | 20 |

All times in milliseconds (ms).

### Dted Full Read

| Operation | Dataset | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- |
| dted_full_read | test_bench_dted_full_read | 3 | 3 | 3 | 3 | 0 | 10 |

All times in milliseconds (ms).

### Index Generation

| Operation | Dataset | Source | Fetch % | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| index_generation | Synth COG Pyramid | local |  | 4 | 5 | 5 | 4 | 1 | 5 |
| index_generation | Synth COG Pyramid | s3 | 100.0 | 185 | 201 | 193 | 193 | 8 | 3 |
| index_generation | Synth COG Pyramid | virtual | 100.0 | 3 | 3 | 3 | 3 | 0 | 5 |
| index_generation | Synth Large NC | local |  | 13 | 18 | 15 | 15 | 2 | 5 |
| index_generation | Synth Large NC | s3 | 0.1 | 196 | 237 | 216 | 217 | 21 | 3 |
| index_generation | Synth Large NC | virtual | 0.1 | 11 | 12 | 12 | 12 | 0 | 5 |
| index_generation | Synth Medium C3 | local |  | 10 | 12 | 11 | 11 | 1 | 5 |
| index_generation | Synth Medium C3 | s3 | 127.8 | 250 | 269 | 261 | 265 | 10 | 3 |
| index_generation | Synth Medium C3 | virtual | 127.8 | 10 | 12 | 11 | 12 | 1 | 5 |
| index_generation | Synth Medium C8 | local |  | 8 | 9 | 8 | 8 | 0 | 5 |
| index_generation | Synth Medium C8 | s3 | 100.0 | 185 | 208 | 197 | 199 | 12 | 3 |
| index_generation | Synth Medium C8 | virtual | 100.0 | 8 | 8 | 8 | 8 | 0 | 5 |
| index_generation | Synth NITF R-set Pyramid | local |  | 16 | 20 | 18 | 17 | 1 | 5 |
| index_generation | Synth NITF R-set Pyramid | s3 | 4.7 | 357 | 743 | 525 | 475 | 198 | 3 |
| index_generation | Synth NITF R-set Pyramid | virtual | 4.7 | 16 | 21 | 18 | 18 | 2 | 5 |
| index_generation | Synth Small NC | local |  | 7 | 9 | 8 | 8 | 1 | 5 |
| index_generation | Synth Small NC | s3 | 6.2 | 201 | 210 | 204 | 201 | 5 | 3 |
| index_generation | Synth Small NC | virtual | 6.2 | 7 | 19 | 10 | 8 | 5 | 5 |
| index_generation | Synth Small TIFF | local |  | 3 | 4 | 3 | 3 | 1 | 5 |
| index_generation | Synth Small TIFF | s3 | 6.3 | 343 | 698 | 475 | 385 | 194 | 3 |
| index_generation | Synth Small TIFF | virtual | 6.3 | 2 | 6 | 3 | 3 | 2 | 5 |
| index_generation | Tiny NITF (1MB) | local |  | 9 | 15 | 11 | 11 | 2 | 5 |
| index_generation | Tiny NITF (1MB) | s3 | 6.2 | 210 | 235 | 223 | 223 | 12 | 3 |
| index_generation | Tiny NITF (1MB) | virtual | 6.2 | 8 | 16 | 11 | 10 | 3 | 5 |
| index_generation | Umbra SIDD | local |  | 9 | 12 | 10 | 10 | 1 | 5 |
| index_generation | Umbra SIDD | s3 | 0.1 | 194 | 315 | 237 | 201 | 68 | 3 |
| index_generation | Umbra SIDD | virtual | 0.1 | 9 | 10 | 9 | 9 | 0 | 5 |
| index_generation | WV 8-band J2K (354MB) | local |  | 30 | 34 | 31 | 30 | 2 | 5 |
| index_generation | WV 8-band J2K (354MB) | s3 | 0.0 | 352 | 394 | 373 | 374 | 21 | 3 |
| index_generation | WV 8-band J2K (354MB) | virtual | 0.0 | 28 | 33 | 30 | 30 | 2 | 5 |
| index_generation | WV Pan J2K (679MB) | local |  | 61 | 384 | 128 | 64 | 143 | 5 |
| index_generation | WV Pan J2K (679MB) | s3 | 0.0 | 374 | 457 | 415 | 413 | 41 | 3 |
| index_generation | WV Pan J2K (679MB) | virtual | 0.0 | 55 | 130 | 76 | 56 | 32 | 5 |

All times in milliseconds (ms).

### Metadata

| Operation | Dataset | Source | Fetch % | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| metadata_read | Synth COG Pyramid | local |  | 0 | 0 | 0 | 0 | 0 | 10 |
| metadata_read | Synth COG Pyramid | s3 | 100.0 | 150 | 152 | 151 | 151 | 1 | 3 |
| metadata_read | Synth COG Pyramid | virtual | 100.0 | 0 | 0 | 0 | 0 | 0 | 10 |
| metadata_read | Synth Large NC | local |  | 4 | 6 | 5 | 5 | 1 | 10 |
| metadata_read | Synth Large NC | s3 | 0.1 | 162 | 187 | 173 | 171 | 12 | 3 |
| metadata_read | Synth Large NC | virtual | 0.1 | 2 | 3 | 2 | 2 | 0 | 10 |
| metadata_read | Synth Medium C3 | local |  | 3 | 3 | 3 | 3 | 0 | 10 |
| metadata_read | Synth Medium C3 | s3 | 27.8 | 164 | 218 | 182 | 165 | 31 | 3 |
| metadata_read | Synth Medium C3 | virtual | 27.8 | 2 | 3 | 2 | 2 | 0 | 10 |
| metadata_read | Synth Medium C8 | local |  | 2 | 3 | 2 | 2 | 0 | 10 |
| metadata_read | Synth Medium C8 | s3 | 100.0 | 172 | 663 | 352 | 222 | 270 | 3 |
| metadata_read | Synth Medium C8 | virtual | 100.0 | 2 | 2 | 2 | 2 | 0 | 10 |
| metadata_read | Synth NITF R-set Pyramid | local |  | 2 | 3 | 2 | 2 | 0 | 10 |
| metadata_read | Synth NITF R-set Pyramid | s3 | 1.6 | 148 | 763 | 367 | 191 | 343 | 3 |
| metadata_read | Synth NITF R-set Pyramid | virtual | 1.6 | 2 | 2 | 2 | 2 | 0 | 10 |
| metadata_read | Synth Small NC | local |  | 3 | 4 | 3 | 3 | 1 | 10 |
| metadata_read | Synth Small NC | s3 | 6.2 | 158 | 170 | 163 | 160 | 6 | 3 |
| metadata_read | Synth Small NC | virtual | 6.2 | 2 | 2 | 2 | 2 | 0 | 10 |
| metadata_read | Synth Small TIFF | local |  | 0 | 1 | 0 | 0 | 0 | 10 |
| metadata_read | Synth Small TIFF | s3 | 6.3 | 304 | 329 | 319 | 324 | 13 | 3 |
| metadata_read | Synth Small TIFF | virtual | 6.3 | 0 | 1 | 0 | 0 | 0 | 10 |
| metadata_read | Tiny NITF (1MB) | local |  | 2 | 3 | 3 | 3 | 0 | 10 |
| metadata_read | Tiny NITF (1MB) | s3 | 6.2 | 165 | 188 | 176 | 176 | 12 | 3 |
| metadata_read | Tiny NITF (1MB) | virtual | 6.2 | 2 | 2 | 2 | 2 | 0 | 10 |
| metadata_read | Umbra SIDD | local |  | 3 | 4 | 3 | 3 | 0 | 10 |
| metadata_read | Umbra SIDD | s3 | 0.1 | 180 | 221 | 196 | 188 | 22 | 3 |
| metadata_read | Umbra SIDD | virtual | 0.1 | 2 | 2 | 2 | 2 | 0 | 10 |
| metadata_read | WV 8-band J2K (354MB) | local |  | 11 | 13 | 11 | 11 | 1 | 10 |
| metadata_read | WV 8-band J2K (354MB) | s3 | 0.0 | 206 | 234 | 220 | 221 | 14 | 3 |
| metadata_read | WV 8-band J2K (354MB) | virtual | 0.0 | 10 | 11 | 10 | 10 | 1 | 10 |
| metadata_read | WV Pan J2K (679MB) | local |  | 7 | 15 | 9 | 9 | 2 | 10 |
| metadata_read | WV Pan J2K (679MB) | s3 | 0.0 | 208 | 213 | 211 | 211 | 3 | 3 |
| metadata_read | WV Pan J2K (679MB) | virtual | 0.0 | 8 | 8 | 8 | 8 | 0 | 10 |

All times in milliseconds (ms).

### Tile Read Zarr Local

| Operation | Dataset | Access Pattern | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| zarr_read | Synth COG Pyramid | single tile | 3 | 10 | 5 | 4 | 2 | 10 |
| zarr_read | Synth COG Pyramid | small roi | 6 | 17 | 9 | 8 | 3 | 10 |
| zarr_read | Synth Large NC | single tile | 5 | 14 | 8 | 7 | 3 | 10 |
| zarr_read | Synth Large NC | small roi | 8 | 18 | 13 | 14 | 3 | 10 |
| zarr_read | Synth Medium C3 | single tile | 3 | 5 | 3 | 3 | 1 | 10 |
| zarr_read | Synth Medium C3 | small roi | 4 | 7 | 6 | 5 | 1 | 10 |
| zarr_read | Synth Medium C8 | single tile | 5 | 164 | 22 | 6 | 50 | 10 |
| zarr_read | Synth Medium C8 | small roi | 11 | 15 | 12 | 12 | 1 | 10 |
| zarr_read | Synth NITF R-set Pyramid | single tile | 2 | 4 | 3 | 2 | 0 | 10 |
| zarr_read | Synth NITF R-set Pyramid | small roi | 4 | 8 | 6 | 6 | 1 | 10 |
| zarr_read | Synth Small NC | single tile | 2 | 5 | 3 | 3 | 1 | 10 |
| zarr_read | Synth Small NC | small roi | 4 | 191 | 24 | 6 | 59 | 10 |
| zarr_read | Synth Small TIFF | single tile | 2 | 4 | 2 | 2 | 1 | 10 |
| zarr_read | Synth Small TIFF | small roi | 3 | 7 | 5 | 4 | 1 | 10 |
| zarr_read | Tiny NITF (1MB) | single tile | 2 | 5 | 3 | 3 | 1 | 10 |
| zarr_read | Tiny NITF (1MB) | small roi | 3 | 4 | 3 | 3 | 1 | 10 |
| zarr_read | Umbra SIDD | single tile | 43 | 52 | 45 | 44 | 3 | 10 |
| zarr_read | Umbra SIDD | small roi | 41 | 46 | 42 | 42 | 2 | 10 |
| zarr_read | WV 8-band J2K (354MB) | single tile | 97 | 106 | 101 | 100 | 3 | 10 |
| zarr_read | WV 8-band J2K (354MB) | small roi | 686 | 746 | 705 | 703 | 17 | 10 |
| zarr_read | WV Pan J2K (679MB) | large roi | 769 | 825 | 791 | 786 | 15 | 10 |
| zarr_read | WV Pan J2K (679MB) | single tile | 22 | 210 | 45 | 28 | 58 | 10 |
| zarr_read | WV Pan J2K (679MB) | small roi | 75 | 211 | 94 | 81 | 41 | 10 |

All times in milliseconds (ms).

### Tile Read Zarr S3

| Operation | Dataset | Access Pattern | Min | Max | Mean | Median | StdDev | Rounds |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| zarr_read | Synth COG Pyramid | single tile | 160 | 382 | 239 | 176 | 124 | 3 |
| zarr_read | Synth COG Pyramid | small roi | 155 | 177 | 164 | 158 | 12 | 3 |
| zarr_read | Synth Large NC | single tile | 226 | 302 | 253 | 230 | 43 | 3 |
| zarr_read | Synth Large NC | small roi | 569 | 670 | 606 | 581 | 55 | 3 |
| zarr_read | Synth Medium C3 | single tile | 137 | 167 | 148 | 141 | 17 | 3 |
| zarr_read | Synth Medium C3 | small roi | 150 | 191 | 168 | 163 | 21 | 3 |
| zarr_read | Synth Medium C8 | single tile | 131 | 155 | 141 | 138 | 12 | 3 |
| zarr_read | Synth Medium C8 | small roi | 150 | 192 | 166 | 157 | 22 | 3 |
| zarr_read | Synth NITF R-set Pyramid | single tile | 146 | 167 | 154 | 150 | 11 | 3 |
| zarr_read | Synth NITF R-set Pyramid | small roi | 231 | 570 | 416 | 446 | 172 | 3 |
| zarr_read | Synth Small NC | single tile | 150 | 151 | 150 | 151 | 1 | 3 |
| zarr_read | Synth Small NC | small roi | 183 | 206 | 195 | 195 | 12 | 3 |
| zarr_read | Synth Small TIFF | single tile | 133 | 149 | 142 | 144 | 8 | 3 |
| zarr_read | Synth Small TIFF | small roi | 212 | 543 | 390 | 414 | 167 | 3 |
| zarr_read | Tiny NITF (1MB) | single tile | 169 | 191 | 184 | 191 | 13 | 3 |
| zarr_read | Tiny NITF (1MB) | small roi | 165 | 257 | 200 | 178 | 50 | 3 |
| zarr_read | Umbra SIDD | single tile | 2980 | 3821 | 3261 | 2982 | 485 | 3 |
| zarr_read | Umbra SIDD | small roi | 3106 | 3233 | 3179 | 3199 | 66 | 3 |
| zarr_read | WV 8-band J2K (354MB) | single tile | 566 | 919 | 688 | 580 | 200 | 3 |
| zarr_read | WV 8-band J2K (354MB) | small roi | 2024 | 2171 | 2096 | 2094 | 74 | 3 |
| zarr_read | WV Pan J2K (679MB) | large roi | 2532 | 3008 | 2721 | 2622 | 253 | 3 |
| zarr_read | WV Pan J2K (679MB) | single tile | 189 | 201 | 194 | 191 | 7 | 3 |
| zarr_read | WV Pan J2K (679MB) | small roi | 392 | 695 | 499 | 411 | 170 | 3 |

All times in milliseconds (ms).
