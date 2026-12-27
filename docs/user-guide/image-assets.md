# Image Assets and Block-Level Access

## The Simple Path

For straightforward reads — load an image, grab a region, pick specific bands — the
convenience functions handle block assembly and asset selection for you:

```python
from aws.osml.io import imread

# Full image as a NumPy array (bands, height, width)
pixels = imread("image.ntf")

# Windowed region — only reads the blocks that overlap
chip = imread("image.ntf", window=(100, 200, 256, 256))

# Select specific bands (zero-based)
rgb = imread("image.ntf", bands=[3, 2, 1])

# Reduced resolution (JPEG 2000 only)
thumbnail = imread("image.ntf", resolution_level=2)
```

When you need finer control — iterating individual blocks, checking for masked
regions in sparse imagery, or working with the block grid directly — the
block-level API described below gives you that access.

## Tiled Images

Large geospatial images are stored as tiled images. Rather than storing pixel data as
one continuous stream, the image is divided into a regular grid of fixed-size rectangular
regions called blocks (or tiles). Each block is addressed by its `(row, col)` position
in the grid. This lets you read small regions efficiently without loading the entire
image into memory.

```{image} /_static/images/block-grid.png
:alt: Block grid diagram showing a 4x3 grid of blocks addressed by row and column, with two masked blocks
:width: 600px
```

Both NITF and TIFF use this approach. In NITF, the image subheader defines the block
dimensions (NPPBH × NPPBV) and the block grid size (NBPR × NBPC). In TIFF, the
TileWidth and TileLength tags serve the same purpose. Stripped TIFFs are also supported
— strips are treated as full-width blocks stacked vertically. When the image dimensions
aren't evenly divisible by the block size, edge blocks along the right and bottom 
boundaries may be smaller than the nominal block size.

```python
from aws.osml.io import IO

with IO.open(["image.ntf"], "r") as dataset:
    image = dataset.get_asset("image:0")

    bands, height, width = image.image_shape
    _, block_h, block_w = image.block_shape
    grid_rows, grid_cols = image.block_grid_size

    print(f"Image: {width}x{height}, {bands} bands")
    print(f"Blocks: {block_w}x{block_h}, grid {grid_cols}x{grid_rows}")
```

Some formats, notably NITF, also support masked (sparse) images where not every position
in the block grid contains data. The hatched cells in the diagram above represent masked
blocks — regions with no pixel data. A block mask table in the file identifies which
blocks are present, allowing empty blocks to be omitted entirely.

## Iterating Over Blocks

`get_block()` always succeeds for valid grid coordinates. For masked (sparse) images,
absent blocks return fill data — the pad pixel value from the mask table, or zero if
none is defined. You can iterate over all blocks without guard checks:

```python
grid_rows, grid_cols = image.block_grid_size

for row in range(grid_rows):
    for col in range(grid_cols):
        block = image.get_block(row, col, resolution_level=0)
        # Process block — filled with pad value if masked
```

Use `has_block()` to distinguish real image data from synthesized fill. This is useful
when computing statistics, writing sparse outputs, or skipping unnecessary processing:

```python
grid_rows, grid_cols = image.block_grid_size

valid = []
masked = []

for row in range(grid_rows):
    for col in range(grid_cols):
        if image.has_block(row, col, resolution_level=0):
            block = image.get_block(row, col, resolution_level=0)
            valid.append((row, col))
            # Process real image data...
        else:
            masked.append((row, col))

print(f"Valid: {len(valid)}, Masked: {len(masked)}")
```

## Reading Blocks

`get_block()` returns a NumPy array with shape `(bands, rows, cols)`. Geospatial images
often carry more information than a simple RGB photograph. A panchromatic image has a
single band of grayscale intensity. An RGB image has three bands (red, green, blue).
Multispectral sensors capture additional bands beyond visible light — near-infrared
(NIR), short-wave infrared (SWIR), and others — typically 3 to 10 bands, each covering
a different wavelength range. Hyperspectral sensors push this further with hundreds of
narrow contiguous bands spanning the electromagnetic spectrum. SAR (Synthetic Aperture
Radar) imagery may store complex-valued data as separate magnitude/phase or in-phase/
quadrature (I/Q) band pairs (SICD does this: a 2-band real array). NITF images with
`PVTYPE=C` instead store each pixel as one complex value; those blocks come back as
`complex64` arrays and the image's `pixel_value_type` is `PixelType.Complex64`.

The `bands` parameter lets you select which channels to decode. By default all bands are
returned, but you can pass a list of zero-based band indices to retrieve only the ones
you need. This is useful for extracting a natural-color composite from a multispectral
image, isolating a single spectral band for analysis, or reading just the magnitude
channel from a SAR product.

```python
# All bands at full resolution
block = image.get_block(0, 0, resolution_level=0)

# Natural color from a multispectral image (bands 3, 2, 1 = R, G, B)
rgb = image.get_block(0, 0, resolution_level=0, bands=[3, 2, 1])

# Near-infrared band for vegetation analysis
nir = image.get_block(0, 0, resolution_level=0, bands=[4])
```

The `resolution_level` parameter controls the decode resolution. Some compression
schemes, notably JPEG 2000, encode each block's data at multiple resolution levels.
This is a property of the compressed codestream within each block, not a separate set
of overview images. The block grid stays the same — each block simply contains fewer
pixels at higher level numbers.

| Level | Scale | Example (2048×2048 block) |
|-------|-------|---------------------------|
| 0 | 1:1 | 2048×2048 |
| 1 | 1:2 | 1024×1024 |
| 2 | 1:4 | 512×512 |
| 3 | 1:8 | 256×256 |

Uncompressed images and images using JPEG DCT compression have only one resolution
level (level 0). Check available levels with `image.num_resolution_levels`.

```python
# Iterate over all available resolution levels for a block
for level in range(image.num_resolution_levels):
    block = image.get_block(0, 0, resolution_level=level)
    bands, rows, cols = block.shape
    print(f"Level {level}: {cols}x{rows} ({bands} bands)")
```

Block-level resolution levels are different from overview assets. Overviews are
separate images at reduced resolutions, exposed as distinct assets within the dataset.
See [Image Pyramids](datasets-and-io.md#image-pyramids) for how the library handles
embedded overviews (COG) and multi-file pyramids (R-sets).

## Reading Arbitrary Windows

`read_window()` reads any pixel rectangle, whatever the block grid. It decodes only the
blocks the window overlaps and returns an array of exactly `(bands, height, width)`.
The window is `(x, y, width, height)`, where `x` and `y` are the column and row of the
top-left pixel, and it may extend past the image edge:

```python
with IO.open("image.ntf", "r") as dataset:
    image = dataset.get_asset("image:0")

    # A 512x512 chip at column 1000, row 2000, padding past the edge with 0
    chip = image.read_window((1000, 2000, 512, 512), fill_value=0)

    # Two bands at the first reduced resolution level
    preview = image.read_window((0, 0, 1024, 1024), resolution_level=1, bands=[0, 2])
```

Pixels outside the image, and pixels in masked blocks (where `has_block()` is `False`),
take `fill_value`. It defaults to the image's `pad_pixel_value` and is cast to the pixel
type, saturating. At a reduced resolution level the window is in that level's pixels:
image and block dimensions halve per level, rounding up. A JPEG 2000 codestream whose
image origin `x0` is not a multiple of `2**level` is instead
`ceil((x0 + width) / 2**level) - ceil(x0 / 2**level)` columns wide (likewise for rows),
which can be one fewer.

`imread(window=...)` is built on `read_window()`, with `fill_value=0`. Use
`read_window()` directly when you already have the dataset open, need a fill value other
than 0, or read many windows from one image. Imposed grids and overlapping tiles are
arithmetic over `read_window()`, which is how `tiles()` works.

## Locating Tile Bytes

`tile_index()` reports where each chunk's bytes are in the source file, without reading
them. Virtual-Zarr indexes, caller-side fetching, and other tools that read compressed
tiles themselves start from it:

```python
index = image.tile_index()   # None for in-memory images and masked NITF blocks
for (row, col, band), ranges in index.items():
    # ranges: [(byte_offset, byte_length), ...]; append the bytes in order
    print(row, col, band, ranges)
```

`band` is `None` when each chunk holds every band (chunky TIFF, JPEG 2000, NITF
`IMODE` B, P, and R) and the zero-based band index when each band is stored separately
(planar TIFF, NITF `IMODE=S`); one image never mixes the two. A chunk has several
ranges only when it is split into fragments, such as JPEG 2000 tile-parts scattered
through the file. The older `tile_byte_ranges()` returns the same ranges keyed by
`(row, col)`, with the band axis implicit.

The [VirtualiZarr parsers](zarr-codecs.md) build on `tile_index()` and
`codec_configuration()` to make a file readable as a Zarr array.

## Known Limitations

### JPEG 2000 Sub-Sampled Components

When a JPEG 2000 codestream contains components with non-uniform sub-sampling factors
(XRsiz/YRsiz > 1, as in YCbCr 4:2:0 or 4:2:2 imagery), the library automatically
upsamples all components to the grid of the finest-sampled component using
nearest-neighbor interpolation: each output sample takes the component sample at or
before its position on the reference grid. When every component is sub-sampled (for
example a single component with XRsiz=2), the image size and block size are reported
on that component's grid, not the reference grid.
The returned block always has uniform dimensions across all bands. This means sub-sampled
components are spatially replicated — not interpolated with a reconstruction filter — which
introduces blocky artifacts and does not preserve the native resolution of individual
components. For scientific workflows that require access to components at their native
sampling rate, this behavior is lossy and may not be acceptable.

### JPEG 2000 Tile Grids Offset From the Image Origin

JPEG 2000 tiles are read as blocks, so tile `(row, col)` must be block `(row, col)` of a
uniform grid that starts at the image's first pixel. A non-zero image origin
(XOsiz/YOsiz) is supported when the tile grid starts at the same point
(XTOsiz = XOsiz, YTOsiz = YOsiz) or when a single tile spans that axis; when every
component is sub-sampled, multiple tiles must also have a size that is a multiple of
that sub-sampling. A tile grid that
starts before the image origin and has more than one tile along that axis makes the
first tiles narrower than the rest; `get_block` raises an `Unsupported` error for such
images rather than returning shifted pixels.
