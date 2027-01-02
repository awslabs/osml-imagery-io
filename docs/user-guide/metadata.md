# Metadata

## The Simple Path

For a quick look at image properties without reading any pixels, `iminfo` gives
you dimensions, band count, pixel type, and block layout in one call:

```python
from aws.osml.io import iminfo

info = iminfo("image.ntf")
print(f"{info.width}x{info.height}, {info.bands} bands, {info.dtype}")
print(f"Block size: {info.block_size}")
print(f"Resolution levels: {info.num_resolution_levels}")
```

`iminfo` also includes the full format-specific metadata dictionary for the
image segment, so you can inspect compression, TREs, TIFF tags, and other
fields without dropping down to the low-level API:

```python
# NITF: subheader fields and TREs
info = iminfo("image.ntf")
print(info.metadata["IC"])          # "C8" (JPEG 2000)
print(info.metadata["IGEOLO"])      # 60-char geographic location string

# TREs are nested dicts
if "GEOLOB" in info.metadata:
    print(info.metadata["GEOLOB"]["ARV"])

# GeoTIFF: IFD tags keyed by numeric tag ID
info = iminfo("image.tif")
print(info.metadata["259"])         # Compression tag value
print(info.metadata["33550"])       # ModelPixelScale
```

The `metadata` dict is a snapshot — a plain Python dictionary captured when
`iminfo` is called. It is not a live reference to the file.

When you need more control — prefix filtering, dataset-level metadata, or
write-side metadata — the full `MetadataProvider` interface described below
gives you access to everything in the file.

## The MetadataProvider Interface

All assets and datasets expose metadata through the `MetadataProvider` interface,
regardless of the underlying file format. `MetadataProvider` implements the standard
Python `collections.abc.Mapping` protocol, so you access metadata fields the same
way you access items in a dictionary:

```python
from aws.osml.io import IO

with IO.open(["image.ntf"], "r") as dataset:
    # Dataset-level metadata — dict-style access
    dataset.metadata["FTITLE"]              # KeyError if missing
    dataset.metadata.get("FTITLE")          # None if missing
    "FTITLE" in dataset.metadata            # membership test
    len(dataset.metadata)                   # number of fields

    # Bulk export
    all_meta = dataset.metadata.entries()   # full dict (single call, fast path)
    filtered = dataset.metadata.entries("FS")  # keys starting with "FS"

    # Asset-level metadata
    image = dataset.get_asset("image:0")
    image_meta = image.metadata.entries()

    # Every value under a key, whether it repeats or not
    image.metadata.get_all("PIAPEA")        # [{...}, {...}, {...}]
    image.metadata.get_all("NROWS")         # ["00002048"]
```

One accessor sits alongside the Mapping protocol, for the case where a single key
holds more than one value: `get_all(key)` returns them all in file order, and `[]` if
the key is absent.

`metadata[key]` is a single value, so it gives the **first** one and is lossy when a
key repeats; `metadata[key] == metadata.get_all(key)[0]` always holds. Most formats
cannot repeat a key at all — TIFF IFD tags and Zarr attributes are unique per
container, so `get_all` there is just the zero-or-one view of `get(key)`. NITF/NSIF
is the format where it matters, because a subheader may carry the same tagged record
extension several times; see [Repeated TREs](#repeated-tres).

Because `get_all` is defined for *every* key, iterating `keys()` and calling it on
each is a complete, lossless walk of the metadata — no separate notion of which keys
are "special" is involved:

```python
for key in image.metadata.keys():
    for value in image.metadata.get_all(key):
        ...
```

The wrapping also removes an ambiguity that `metadata[key]` has on its own. A field
whose *value* is a list comes back as one element that happens to be a list, while a
key with three instances comes back as three elements:

```python
md["BAND_INFO"]              # [{...}, {...}, {...}]   one value, a list of 3 bands
md.get_all("BAND_INFO")      # [[{...}, {...}, {...}]] one instance, wrapped
md.get_all("PIAPEA")         # [{...}, {...}, {...}]   three instances
```

When writing, use `BufferedMetadataProvider` to build metadata. It implements
`collections.abc.MutableMapping`, so you write fields with dictionary syntax:

```python
from aws.osml.io import BufferedMetadataProvider

meta = BufferedMetadataProvider()
meta["FTITLE"] = "My File Title"
```

The dictionary keys and value types are format-specific. A NITF file uses
field names like `FTITLE` and `ISCLAS`; a GeoTIFF uses numeric tag IDs like
`"256"` and `"33550"`. There is no translation layer — you work directly with
the native field names from whatever format you opened.

The rest of this page covers each format's metadata conventions in detail.

---

## NITF / NSIF Metadata

NITF files carry metadata in fixed-width ASCII header fields, security
classification blocks, and Tagged Record Extensions (TREs). The library
exposes all of these through the Mapping interface using the standard NITF field names.

### Reading NITF Metadata

#### Header and Subheader Fields

Most NITF fields are ASCII strings — even numeric values like row counts and
compression ratios. A few TREs use binary integer fields, which come through
as Python `int` directly.

```python
from aws.osml.io import IO

with IO.open(["image.ntf"], "r") as dataset:
    # File header fields — dict-style access
    title = dataset.metadata["FTITLE"]
    classification = dataset.metadata["FSCLAS"]       # "U", "C", "S", "TS", etc.

    # Image subheader fields
    image = dataset.get_asset("image:0")
    meta = image.metadata

    image_id = meta["IID1"]              # "IMG_00001"
    compression = meta["IC"]             # "C8"
    date_time = meta["IDATIM"]           # "20231215103045"

    # Numeric fields are ASCII strings — cast as needed
    num_rows = int(meta["NROWS"])         # 2048
    num_cols = int(meta["NCOLS"])         # 2048
    num_bands = int(meta["NBANDS"])       # 3

    # Coordinate strings — NITF packs 4 corners into a single field
    if "IGEOLO" in meta:
        geo = meta["IGEOLO"]              # 60-char geographic location string

    # Safe access for conditional fields
    comrat = meta.get("COMRAT")           # None if IC is "NC" or "NM"
```

Text fields such as `FTITLE`, `ONAME`, `IID2` and the security fields use the
NITF Extended Character Set (ECS-A), which has one byte per character with the
ISO 8859-1 (Latin-1) code points. They decode one character per byte: the bytes
`0xC2 0xBF` read as the two characters `"Â¿"`, not as UTF-8 for `"¿"`.

#### TRE Fields as Nested Dictionaries

TRE (Tagged Record Extension) fields are grouped under their CETAG as nested
dictionaries. Each TRE with a known definition in the `StructureRegistry`
appears as a top-level key mapped to a dict of its fields:

```python
# Access TRE fields through nested dictionaries
geolob = meta["GEOLOB"]              # dict
arv = geolob["ARV"]                  # "000360000"
brv = geolob["BRV"]                  # "000360000"

# Or access in one step
arv = meta["GEOLOB"]["ARV"]

# TREs with repeated fields contain arrays
j2klra = meta["J2KLRA"]              # dict
layers = j2klra["LAYERS"]            # list of dicts
first_layer = layers[0]              # {"LAYER_ID": "000", "BITRATE": "0.031250"}
```

Unknown TREs (those without a definition in the registry) appear with their
raw data preserved:

```python
# Unknown TRE — raw hex data and byte length
unknown = meta["UNKNWN"]             # {"_raw": "0102030405", "_length": 5}
raw_hex = unknown["_raw"]
byte_count = unknown["_length"]
```

The writer emits each TRE in this form verbatim — CETAG, a CEL computed from the
decoded bytes, then the bytes themselves — so a copied file keeps extensions the
library does not model. What a copy does and does not preserve:

- Raw TREs are written in file-header and image-subheader metadata. Graphic and
  text subheader TREs are not written yet, raw or otherwise.
- File-header TREs are always written to `XHD` and image TREs to `UDID`, so a TRE
  read from `UDHD` or `IXSHD` comes back in the other field.
- The instances of one tag keep their order. Order *across* tags follows the
  provider's key order: the reader's own provider reports file order, but
  `BufferedMetadataProvider` (including `from_provider`) sorts its keys.

`_length` is informational and may be omitted when authoring one by hand. `_raw`
must be an even-length hex string of at most 99,999 bytes. That limit is the width
of the 5-digit CEL field, and it deliberately allows more than the 1 to 99,985
bytes JBP permits, so that opaque data passes through unchanged. The raw form is
written as is in strict encoding mode too, and under a tag that does have a
definition.

Overflow TREs stored in data extension segments are resolved automatically —
you don't need to chase them across segments.

#### Repeated TREs

A container may legally hold the same CETAG more than once. STDI-0002 Volume 1
§2 describes the User Defined Header Data and Extended Header fields as carrying
a *sequence* of tagged record extensions, and nothing in the corpus requires the
CETAG to be unique. Because `metadata[tag]` returns a single dict, it can only
give you one of them — always the **first** instance in file order. `get_all(tag)`
gives you all of them:

```python
image = dataset.get_asset("image:0")
md = image.metadata

md.get_all("PIAPEA")                     # [{...DURHAM...}, {...DAILEY...}, {...WEBB...}]
len(md.get_all("PIAPEA"))                # 3
md.get_all("PIAPEA")[2]["LASTNME"]       # "WEBB"

md["PIAPEA"]                             # {...DURHAM...} — first instance, lossy for repeats
md["PIAPEA"] == md.get_all("PIAPEA")[0]  # True — holds on every provider
```

`get_all()` returns the same shape regardless of instance count, so you never have
to branch on type:

```python
md.get_all("RPC00B")     # [{...}]  — a single instance is still a list
md.get_all("NOTHERE")    # []       — absent tag, no KeyError
```

To walk a container at full fidelity, iterate `keys()` and call `get_all()` on each —
there is no separate "which keys are TREs" step, because `get_all` is defined for
every key:

```python
for tag in md.keys():
    for position, instance in enumerate(md.get_all(tag)):
        print(tag, position, instance)
```

`entries()` is a bulk export of the mapping, so it has one value per key by
definition and carries the first instance only. Use `keys()` + `get_all()` when you
need every instance.

The instance order is the order the extensions appear in the file — inline
container first, then anything resolved out of a `TRE_OVERFLOW` DES, which always
sits later in the file. Writing preserves whatever order you supply, so a
read-modify-write round trip keeps it.

#### File-Level vs. Segment-Level TREs

NITF places TREs in two different kinds of container, and the library exposes
them on two different objects:

| TRE location | Header fields | Where it appears |
|--------------|---------------|------------------|
| File header | `UDHD`, `XHD` | `dataset.metadata` |
| Image subheader | `UDID`, `IXSHD` | `dataset.get_asset("image:0").metadata` |
| Graphic subheader | `SXSHD` | the graphic asset's `metadata` |
| Text subheader | `TXSHD` | the text asset's `metadata` |

A file-header TRE describes the file as a whole — `CSDIDA` and `SYSIDA`
identify the collecting system, for instance — so it will not show up on an
image asset, and a segment TRE like `RPC00B` will not show up on the dataset:

```python
with IO.open(["image.ntf"], "r") as dataset:
    # File-header TREs — the dataset's own provider
    csdida = dataset.metadata["CSDIDA"]           # {"DAY": "26", "MONTH": "JUL", ...}
    platform = dataset.metadata["SYSIDA"]["PLATFORM_ID"]

    # Segment TREs — the asset's provider
    image = dataset.get_asset("image:0")
    rpc = image.metadata["RPC00B"]

    "RPC00B" in dataset.metadata      # False — it lives on the image subheader
    "CSDIDA" in image.metadata        # False — it lives on the file header
```

Both levels are fully readable and writable, and both resolve overflow TREs out
of `TRE_OVERFLOW` data extension segments automatically. Note that `iminfo`
returns segment-level metadata only, so file-header TREs are not visible
through it — use `IO.open(...).metadata` for those.

#### Raw TRE Container Fields

The nested CETAG dicts above are the intended way to read TREs. The six NITF
fields that physically *hold* TRE bytes are also exposed, but as undecoded
blobs, and because TRE payloads are frequently binary they come back as
lowercase hex strings rather than text:

| Field | Location | Holds |
|-------|----------|-------|
| `UDHD` | file header | user-defined header data |
| `XHD` | file header | extended header data |
| `UDID` | image subheader | user-defined image data |
| `IXSHD` | image subheader | image extended subheader data |
| `SXSHD` | graphic subheader | graphic extended subheader data |
| `TXSHD` | text subheader | text extended subheader data |

```python
# The container field is the raw bytes, hex-encoded
raw = dataset.metadata["XHD"]        # "435344494441303030373032364a554c..."

# The same content, decoded — this is what you want
csdida = dataset.metadata["CSDIDA"]  # {"DAY": "26", "MONTH": "JUL", ...}
```

Every TRE these fields contain is already available under its own CETAG key, so
there is normally no reason to read them. They are hex because a TRE whose
CEDATA contains non-UTF-8 bytes — common in `ENGRDA`, `BANDSB`, and `PIXQLA` —
cannot be represented as a string, and hex is what round-trips through the
writer unchanged.

#### Non-Finite IEEE 754 Values

Binary floating-point TRE fields decode to Python `float`s, except NaN and
infinities, which decode to the strings `"NaN"`, `"Infinity"` and `"-Infinity"`
(TRE values pass through JSON, which cannot represent them). Some TREs use NaN
on purpose — BANDSB `ATMOSPHERIC_ADJUSTMENT_ALTITUDE` is NaN unless the
adjustment surface is "within atmosphere" — so a read → write round trip keeps
it. `float(value)` turns the string into a Python float. When writing, give the
string back: a metadata provider rejects a Python `float("nan")`, while
`StructureDefinition.encode` accepts either form.

#### Repeated Fields as Arrays

Repeated fields in the image subheader (like band info) appear as Python lists
instead of individual indexed entries:

```python
# Band info is a list of dicts, one per band
bands = meta["BAND_INFO"]            # list of dicts
for i, band in enumerate(bands):
    print(f"Band {i}: IREPBAND={band['IREPBAND']}, NLUTS={band['NLUTS']}")

# Access a specific band directly
first_band = meta["BAND_INFO"][0]
irepband = first_band["IREPBAND"]          # "R"
```

(band-lookup-tables)=
##### Band Look-up Tables

A band with look-up tables (JBP §5.13.2.28 to §5.13.2.30) also has `NELUT`, the
number of entries in each LUT, and `LUT_DATA`, a list of `NLUTS` hex strings, one
per LUT, each `NELUT` bytes long. For a colour-mapped `RGB/LUT` image the three
LUTs are the red, green and blue values of each pixel index:

```python
import numpy
from aws.osml.io import IO

with IO.open(["colour_mapped.ntf"], "r") as reader:
    image = reader.get_asset("image:0")
    band = image.metadata["BAND_INFO"][0]  # IREP "RGB/LUT", IREPBAND "LU"
    pixels = numpy.asarray(image.get_block(0, 0, resolution_level=0))  # (1, rows, cols) indices
    rgb = numpy.stack(
        [numpy.frombuffer(bytes.fromhex(lut), numpy.uint8) for lut in band["LUT_DATA"]], axis=-1
    )                                      # (NELUT, 3): red, green, blue per index
    colour = rgb[pixels[0]]                # (rows, cols, 3); the reader never applies the LUTs
```

#### Prefix Filtering

Use `entries(prefix)` to retrieve a subset of metadata. For subheader fields,
the prefix matches field names. For TREs, the prefix matches the CETAG:

```python
# Get all fields starting with "FS" (file security fields)
# Returns: FSCLAS, FSCLSY, FSCODE, FSCTLH, FSREL, FSDCTP, ...
security = dataset.metadata.entries("FS")

# Get a specific TRE by CETAG
geolob_only = image.metadata.entries("GEOLOB")
# Returns: {"GEOLOB": {"ARV": "...", "BRV": "...", ...}}
```

#### Value Types Summary

The Python types you get back depend on how the field is defined in the
underlying structure definition:

| Definition | Python type | Example |
|------------|-------------|---------|
| `type: str` (most fields) | `str` | `"U"`, `"00002048"` |
| Binary integers (`u1`, `u2`, `u4`, `u8`) | `int` | `42` |
| Repeated fields (band info, etc.) | `list` of `dict` | `[{"IREPBAND": "R", ...}]` |
| Known TREs | `dict` of `dict` | `{"GEOLOB": {"ARV": "..."}}` |
| Unknown TREs | `dict` with `_raw`, `_length` | `{"_raw": "0102", "_length": 2}` |
| Repeated TREs (same CETAG twice) | `dict` — the first instance only; use `get_all()` for a `list` of all of them | `md["PIAPEA"]` → `{...}`, `md.get_all("PIAPEA")` → `[{...}, {...}, {...}]` |
| Binary byte fields | `str` (hex-encoded) | `"ff8000"` |
| Raw TRE containers (`XHD`, `IXSHD`, …) | `str` (hex-encoded) | `"435344494441..."` |

### Writing NITF Metadata

When writing NITF files, you control header fields by setting metadata on the
writer and on individual assets. The writer reads user-settable fields from
the metadata provider and falls back to sensible defaults when a field is absent.

#### File Header Fields

Set file-level metadata using `BufferedMetadataProvider` and assign it to the
writer's `metadata` property:

```python
from aws.osml.io import IO, BufferedMetadataProvider

file_meta = BufferedMetadataProvider()
file_meta["FTITLE"] = "Reconnaissance Mission 2026-03-15"
file_meta["ONAME"] = "Sensor Operator"
file_meta["OPHONE"] = "555-0100"
file_meta["FDT"] = "20260315120000"
file_meta["OSTAID"] = "STATION1"
file_meta["CLEVEL"] = "05"

# Security classification fields use the FS prefix
file_meta["FSCLAS"] = "S"
file_meta["FSCLSY"] = "US"
file_meta["FSCODE"] = "SECRET"
file_meta["FSREL"] = "USA GBR"

# FBKGC is a 3-byte binary field (RGB background color).
# Set it as a list of integers, or as the hex string the reader returns
file_meta["FBKGC"] = [255, 255, 255]   # same as "ffffff"

writer = IO.open(["output.ntf"], "w", "nitf")
writer.metadata = file_meta
# ... add assets and close
```

Binary fields use the same representation in both directions: the reader
returns FBKGC as a lowercase hex string (`"007f00"`), and the writer decodes a
hex string of exactly 6 digits (either case) back to those 3 bytes, so metadata
copied from an open dataset keeps its background color. A list of up to 3
integers from 0 to 255 is also accepted and is zero-padded. Any other value —
a string that is not 6 hex digits, a number out of range — is rejected with an
error naming the field. FBKGC defaults to black (`000000`).

Fields you don't set keep their defaults — `FSCLAS` defaults to `"U"`,
`OSTAID` defaults to `"OSML_IO"`, `CLEVEL` defaults to `"03"`, and text
fields default to blank.

Header text values, including asset titles (written to `IID2`, `TXTITL` and
`SNAME`), are encoded one byte per character and padded or truncated to the
field's width in bytes. Characters up to U+00FF (`"é"`, `"µ"`) are accepted;
a character above U+00FF (`"€"`, CJK) has no single-byte code, and writing it
raises `ValueError` naming the field.

#### Image Subheader Fields

Image assets read several fields from metadata (`IID1`, `IDATIM`, `TGTID`,
`IID2`, `ISORCE`). The security classification block and category fields are
also metadata-driven:

```python
image_meta = BufferedMetadataProvider()

# Identification fields
image_meta["IID1"] = "IMG_00001"
image_meta["IDATIM"] = "20260315103045"
image_meta["ISORCE"] = "Satellite XYZ"

# Security fields use the IS prefix
image_meta["ISCLAS"] = "S"
image_meta["ISCLSY"] = "US"
image_meta["ISREL"] = "USA"

# Image category and coordinate representation
image_meta["ICAT"] = "SAR"
image_meta["ICORDS"] = "G"

# Image comments: a list of up to 9 strings, one 80-character ICOM each
image_meta["ICOM"] = ["Collected at dawn", "Cloud cover 10%"]
```

Image comments use the shape the reader returns: `ICOM` is a list of
strings, and `NICOM` is written as the length of that list (any `NICOM` value
in the metadata is ignored). Each comment is an ECS-A text field, padded or
truncated to 80 bytes. More than 9 comments, or an `ICOM` value that is not a
list of strings, raises `ValueError`.

Fields derived from the image data itself — `NROWS`, `NCOLS`, `PVTYPE`,
`NBPP`, `ABPP`, `NBANDS`, and blocking parameters — are always
computed from the `ImageAssetProvider` and cannot be overridden through
metadata.

`IREP`, and each band's `IREPBAND` and `ISUBCAT` in the `BAND_INFO` list, are
taken from the metadata when they fit the image, so a copy keeps them:

- `IREP` is kept when the image has the number of bands it requires (JBP
  §5.13.2.22): `MONO` 1, `RGB` 3, `POLAR` and `VPH` 2, and `NODISPLY`, `MULTI`
  and `NVECTOR` any number. Otherwise, or when it is absent, the band count
  decides: 1 band is `MONO`, 3 are `RGB`, any other number `MULTI`, and a warning
  is printed when a metadata `IREP` is replaced.
- Each band's look-up tables are written from its `BAND_INFO` entry, in the form
  the reader gives them (`NLUTS`, `NELUT` and `LUT_DATA`; JBP §5.13.2.28 to
  §5.13.2.30, MIL-STD-2500C Table A-3), so a copy keeps them byte for byte. The
  pixels are written as given: the writer never applies a LUT to them. A band's
  LUTs are written when `NLUTS` is 1 to 3 (4 is reserved), `LUT_DATA` holds that
  many hex strings of one length from 1 to 65536 bytes (which must equal `NELUT`
  if it is given), the pixels are unsigned integers (LUTs need `PVTYPE` `INT` or
  `B`), and the written `IREP` allows that many LUTs on a band (JBP Table 5.13-3):
  1 or 2 for `MONO`, 3 for `RGB/LUT`, 1 to 3 for `MULTI`, none for any other `IREP`.
  Otherwise the band is written without LUTs (`NLUTS` 0) and a warning is printed.
- `RGB/LUT` is kept when the image has one band whose three LUTs are written;
  otherwise it is written as `MONO`, keeping its LUTs if `MONO` allows them.
  `IREPBAND` `LU` marks a colour-coded band, which has exactly 3 LUTs (JBP
  §5.13.2.28), so it is kept, for `RGB/LUT` or `MULTI`, only on a band with 3 LUTs
  written. On any other band, including every `MONO` band (which has at most 2),
  it is written as `M` for `MONO` and blank for `MULTI`, with a warning; the band's
  LUTs are still written when the `IREP` allows them.
- The image subheader's length, `LISH`, is six digits, so a subheader longer than
  999998 bytes (MIL-STD-2500C Table A-1), which large LUTs on many bands can
  reach, raises an error instead of being written.
- `YCbCr601` is written only when the pixels are YCbCr. A YCbCr601 JPEG DCT image
  is read as RGB (see [JPEG Color Space Handling in NITF](working-with-pixels.md#jpeg-color-space-handling-in-nitf)),
  so its pixels, or those of any image that does not say how it was coded (such as a
  `BufferedImageAssetProvider` without a source), are written as `RGB`. Pixels read as
  stored from a JPEG 2000 or uncompressed image keep `YCbCr601` under a JPEG 2000 `IC`,
  and are written as `MULTI` under any other, since JBP §5.12.1.2 allows `YCbCr601`
  only for JPEG DCT and JPEG 2000. A `BufferedImageAssetProvider.from_provider` copy
  counts as coded like its source.
- `IREPBAND` values are kept when `IREP` is written as given and they are legal for it
  (JBP Table 5.13-7: for `RGB`, `R`, `G` and `B` once each, in any order); otherwise they
  are derived from the written `IREP` (`M` for `MONO`, `R`, `G`, `B` for `RGB`, `Y`, `Cb`,
  `Cr` for `YCbCr601`, `LU` for `RGB/LUT`, blank otherwise). `ISUBCAT` values are kept whenever `BAND_INFO`
  has one entry per band.
- A three-band JPEG DCT image is the exception: with `IMODE=P` it is coded in YCbCr601
  unless `IREP` is `RGB`, with `IMODE=B` directly in RGB (see JPEG DCT in
  [Writing Imagery Assets](image-assets-writing.md)). Coded in RGB, it keeps its
  `IREPBAND` order like any `RGB` image, even when the metadata `IREP` was another value
  such as `MULTI`, so long as the bands are labelled `R`, `G` and `B` once each; coded
  in YCbCr601, its `IREPBAND` values are always `Y`, `Cb`, `Cr`.

#### Text, Graphic, and DES Subheader Fields

Text, graphic, and data extension segment subheaders follow the same pattern.
Set fields on the asset's metadata provider before adding it to the writer:

```python
# Text asset metadata (TS prefix for security fields)
text_meta = BufferedMetadataProvider()
text_meta["TXTDT"] = "20260315120000"
text_meta["TXTFMT"] = "STA"
text_meta["TSCLAS"] = "C"

# Graphic asset metadata (SS prefix for security fields)
graphic_meta = BufferedMetadataProvider()
graphic_meta["SFMT"] = "C"
graphic_meta["SDLVL"] = "002"
graphic_meta["SLOC"] = "0050000100"
graphic_meta["SSCLAS"] = "U"

# DES metadata (DES prefix for security fields)
des_meta = BufferedMetadataProvider()
des_meta["DESVER"] = "02"
des_meta["DESCLAS"] = "U"
des_meta["DESCLSY"] = "US"
```

Segment identifiers come from metadata when set — `TEXTID` for text and
`SID` and `SNAME` for graphics — and fall back to the asset key (`TEXTID`,
`SID`) or title (`SNAME`) only when the field is absent.

#### Display Levels, Attachment Levels and Locations

Composite display layout is metadata-driven: `IDLVL`, `IALVL` and `ILOC` for
images, `SDLVL`, `SALVL` and `SLOC` for graphics, and `TXTALVL` for text.
Levels may be given as 3-digit strings (`"005"`, as the reader returns them)
or integers. Attachment levels default to `000` (unattached) and locations to
`0000000000`.

Every image and graphic in a file needs a distinct display level (001–999).
Levels you set are kept; segments without one are given the lowest unused
levels in file order (images first, then graphics). Two segments that set the
same display level, or a level outside its range (display 001–999, attachment
000–998), make `close()` raise `ValueError`. Copying a file asset by asset
therefore keeps its overlay layout.

#### Security Classification Fields

Every NITF subheader contains the same 13-field security classification block.
The field names use a prefix that varies by segment type:

| Segment | Prefix | Example |
|---------|--------|---------|
| File header | `FS` | `FSCLAS`, `FSCLSY`, `FSCODE`, … |
| Image | `IS` | `ISCLAS`, `ISCLSY`, `ISCODE`, … |
| Text | `TS` | `TSCLAS`, `TSCLSY`, `TSCODE`, … |
| Graphic | `SS` | `SSCLAS`, `SSCLSY`, `SSCODE`, … |
| DES | `DES` | `DESCLAS`, `DESCLSY`, `DESCODE`, … |

The 16 fields in each block (after the prefix) are: `CLAS`, `CLSY`, `CODE`,
`CTLH`, `REL`, `DCTP`, `DCDT`, `DCXM`, `DG`, `DGDT`, `CLTX`, `CATP`,
`CAUT`, `CRSN`, `SRDT`, `CTLN`.

All default to `"U"` for classification and blank for everything else.

#### Computed vs. User-Settable Fields

Some fields are always computed by the writer and cannot be overridden:

- `FHDR`, `FVER` — determined by the output format: `NITF02.10` for NITF,
  `NSIF01.00` for `"nsif10"`, `NSIF01.01` for `"nsif11"`; for plain `"nsif"`,
  `NSIF01.01` unless `FVER` is `"01.00"` or `"01.01"`, which is kept (so a copy keeps
  an NSIF source's version)
- `FL`, `HL` — computed from actual file and header lengths
- `NUMI`, `NUMS`, `NUMT`, `NUMDES`, `NUMRES` — segment counts
- Segment length arrays (`LISH`/`LI`, `LSSH`/`LS`, etc.)
- `ENCRYP` — always `"0"` (unencrypted)
- `DESSHL` — the length of `DESSHF`, the DES user-defined subheader (`0000` when
  `DESSHF` is absent). `DESOFLW` and `DESITEM` are written only in a
  `TRE_OVERFLOW` DES
- Image dimensions, pixel type, blocking parameters — derived from image data

#### Writing TREs

Set TREs as nested dicts using dictionary syntax, matching the format returned by
the reader:

```python
image_meta["GEOLOB"] = {
    "ARV": "000360000",
    "BRV": "000180000",
    "LSO": "-077.0000000000",
    "PSO": "+038.0000000000",
}
```

Numeric fields (BCS-N encoding) are auto-formatted to their defined width —
short values are left-padded with zeros and overly-precise values are
reformatted to fit. You can pass natural representations:

```python
image_meta["ICHIPB"] = {
    "OP_ROW_11": "0.5",     # auto-padded to "0000000000.5" (12 bytes)
    "FI_ROW": "768",        # auto-padded to "00000768" (8 bytes)
    # ...
}
```

Text fields (BCS-A) are right-padded with spaces if short and rejected if
too long. Values that cannot fit any field after formatting raise an error.

The same syntax writes file-header TREs — set them on the writer's metadata
provider instead of an asset's:

```python
file_meta = BufferedMetadataProvider()
file_meta["FTITLE"] = "Reconnaissance Mission 2026-03-15"
file_meta["CSDIDA"] = {
    "DAY": "26",
    "MONTH": "JUL",
    "YEAR": "2021",
    # ... remaining CSDIDA fields
}

writer = IO.open(["output.ntf"], "w", "nitf")
writer.metadata = file_meta
```

Any TRE too large for the inline field spills into a `TRE_OVERFLOW` data
extension segment automatically, with `XHDLOFL` set to point at it. A single
TRE is never split across the two, per JBP-2021.2-037. Image TREs overflow the
same way, with `UDOFL` pointing at the DES.

The writer owns file-header and image overflow: it builds those `TRE_OVERFLOW`
DESs from the TREs in the metadata, and does not write one it is given as an
asset (`DESOFLW` `UDHD`, `XHD`, `UDID` or `IXSHD`). The reader merges the TREs of
a `TRE_OVERFLOW` DES into the metadata of the header or segment it continues
while still listing the DES as a data asset, so a copy that passes every asset
to the writer writes each file-header and image TRE once, and editing the
metadata changes what overflows. Each generated DES takes its security fields
from the header or subheader that overflowed (`FS*` or `IS*`). The writer does
not write graphic or text subheader TREs, so a `TRE_OVERFLOW` DES that continues
a graphic or text subheader (`DESOFLW` `SXSHD` or `TXSHD`) is copied as given.

##### Writing repeated TREs

Bracket assignment stores one instance per tag, because a dict is one instance.
To write a tag more than once, use `set_all` (replace the whole slot with a list of
instances) or `append` (add one more instance, keeping the rest):

```python
image_meta = BufferedMetadataProvider()

image_meta.set_all("PIAPEA", [
    {"LASTNME": "DURHAM", "FIRSTNME": "JAMES", ...},
    {"LASTNME": "DAILEY", "FIRSTNME": "RICHARD", ...},
])
image_meta.append("PIAPEA", {"LASTNME": "WEBB", "FIRSTNME": "DAVE", ...})

image_meta.get_all("PIAPEA")     # three instances, in the order given
image_meta["PIAPEA"]             # {...DURHAM...} — the first, same as on the read side
```

The order you supply is the order the writer emits, which matters for tags whose
instances form a sequence. Passing an empty list to `set_all` removes the tag.

Assignment is a **whole-slot** operation: `metadata[tag] = {...}` replaces every
instance stored under that tag, not just the first. This keeps
`metadata[tag] == metadata.get_all(tag)[0]` true and makes `d[k] = v` mean what it
means everywhere else — *k maps to v afterwards*. `del metadata[tag]` is
whole-slot in the same way, and `update()` is bulk assignment and so behaves
identically.

```python
image_meta.set_all("PIAPEA", [A, B])
image_meta["PIAPEA"] = C         # UserWarning: 2 instances held, 1 discarded
image_meta.get_all("PIAPEA")     # [C]
```

Overwriting a slot that held more than one instance is legal but emits a
`UserWarning`, since silently narrowing a repeated extension to one record is
rarely intended. Catch or assert on it with `warnings.catch_warnings` or
`pytest.warns`.

##### Copying metadata between providers

Use `BufferedMetadataProvider.from_provider` to copy a provider's metadata for
writing. It is the duplicate-safe path: every key is copied through `get_all()`, so
repeated instances survive with no special case.

```python
from aws.osml.io import IO, BufferedMetadataProvider

with IO.open(["i_3128b.ntf"], "r") as dataset:
    image = dataset.get_asset("image:0")
    out = BufferedMetadataProvider.from_provider(image.metadata)
    out.get_all("PIAPEA")          # all three instances survived the copy
```

Copying by hand is easy to get wrong. `update(src.entries())` carries only the first
instance of each key, and because it is bulk assignment it obeys the whole-slot rule,
so it discards exactly the instances you meant to copy:

```python
# Lossy — entries() carries the first instance of each key only
out.update(src.metadata.entries())
```

`BufferedMetadataProvider(source=src.metadata)` routes through the same
duplicate-safe path as `from_provider`.

##### File-header TREs are written to XHD

The file header has two TRE containers — user-defined (`UDHD`) and extended
(`XHD`) — and the writer always uses `XHD`. A TRE read out of a file's `UDHD`
is therefore written back into `XHD`.

`XHD` is the interoperable choice, not an implementation shortcut. Several TREs
require it outright: GeoSDE's `GEOPS` and the ATTPTA profile's `GEOPSB` both say
the TRE "shall be placed in the XHD Field (or corresponding TRE_OVERFLOW DES)",
and nothing in STDI-0002 requires `UDHD`. The reason the specs give is
compatibility with existing readers — STDI-0002 Vol 1, App AS §AS.6.2 notes that
"some legacy and not-so-legacy NITF 2.1 readers do not look in the user-defined
section of a header for NTB-managed TREs", and the GeoSDE appendix adds "for
interoperability with older applications use Extended fields not User Defined
fields". Since every TRE this library has a definition for is NTB-registered,
`XHD` satisfies every placement rule in the corpus while `UDHD` would violate
two.

Reading is unaffected: TREs are parsed from both `UDHD` and `XHD`, so a file
that puts them in the user-defined field is read correctly.

#### Encoding Tolerance

NITF fields declare a character encoding that constrains what bytes are valid.
For example, BCS-NPI (Numeric Positive Integer) only permits digits and spaces
per the JBP specification. In practice, real-world NITF producers frequently
violate these constraints — the RPC00B TRE's `HEIGHT_SCALE` field is commonly
written with a leading `+` sign despite being declared BCS-NPI.

By default, the writer uses **permissive** validation: numeric fields (BCS-N
and BCS-NPI) accept any printable ASCII character (the BCS-A range, 0x20–0x7E).
This ensures that metadata read from real-world files can be written back
without error — a round-trip that would otherwise fail on spec-violating values.

If you need output that is strictly compliant with the NITF encoding
specifications, enable strict mode on the writer:

```python
with IO.open("output.ntf", "w", "nitf") as writer:
    writer.strict_encoding = True  # reject values that violate declared encodings
    writer.add_asset("image:0", provider, "Image", "", ["data"])
```

In strict mode, writing `"+0697"` to a BCS-NPI field raises a validation error
because `+` is not in the BCS-NPI character set. This is useful when producing
files that must pass formal conformance checks.

### Extending NITF Metadata with Structure Definitions

The metadata you access from NITF files is driven by a
data-driven parsing framework. The library uses declarative YAML-based
structure definition files (`.ksy` format, inspired by
[Kaitai Struct](https://kaitai.io/)) to describe binary layouts. These
definitions control both reading and writing — the same file that tells the
parser how to extract fields from a binary header also tells the writer how
to serialize them back.

This means you can extend the metadata the library understands by adding new
structure definition files. If a TRE, DES, or other NITF metadata structure
isn't already supported, you can write a `.ksy` definition for it and register
it with the `StructureRegistry`.

#### Configuring the StructureRegistry

The `StructureRegistry` manages all structure definitions. By default it uses
the definitions compiled into the package (the `.ksy` files under `crates/osml-imagery-io/structures/` in the source tree), which
includes NITF file headers, image subheaders, and many common TREs. You can
extend it with your own definitions:

```python
from aws.osml.io import StructureRegistry

# Create a registry (loads built-in definitions automatically)
registry = StructureRegistry()

# See what's already available
for name in registry.list():
    print(name)
# NITF_02.10_FileHeader, NITF_02.10_ImageSubheader, TRE_GEOLOB,
# TRE_RPC00B, TRE_SENSRB, TRE_USE00A, ... (70+ definitions)

# Add a directory containing your custom .ksy files
registry.add_search_path("/path/to/my/structures")

# Retrieve a specific definition
geolob_def = registry.get("TRE_GEOLOB")

# Reload definitions after editing .ksy files on disk
registry.reload()
```

You can also set the `OSML_IO_STRUCTURE_PATH` environment variable to add
search paths without changing code. Separate multiple paths with `:` (`;` on
Windows); directories that do not exist are skipped. The variable is read when
a `StructureRegistry()` is created and each time `IO.open` opens or creates a
NITF/NSIF file, so custom definitions apply to reading and writing as well.
The variable is a Python-package setting: the Rust crate reads no environment
variables, and Rust callers pass a registry through `OpenOptions::structures`
instead.

```bash
export OSML_IO_STRUCTURE_PATH="/team/shared/structures:/project/custom/structures"
```

#### How Definitions Are Used

Structure definitions drive both directions of the pipeline:

- When reading, the parser uses the definition to locate fields in the binary
  data, apply the correct encoding (BCS-A, BCS-N, etc.), evaluate conditional
  and repeated fields, and populate the metadata dictionary.

- When writing, the writer uses the same definition to serialize metadata
  values back into the correct binary layout, validating field sizes and
  encodings along the way.

Adding a new `.ksy` file for a TRE automatically enables both reading and
writing that TRE — no code changes required.

#### Lower-Level Access with decode / encode

When you have a raw binary blob for a single structure — a TRE payload, a DES,
or any registered header — you can parse and serialize it directly through the
`StructureDefinition` returned by the registry. `decode` turns bytes into a
nested dict (repeated fields become lists, nested types become dicts), and
`encode` turns such a dict back into bytes:

```python
from aws.osml.io import StructureRegistry

registry = StructureRegistry()
definition = registry.get("TRE_GEOLOB")

# Parse a raw TRE payload into a dict of fields
fields = definition.decode(raw_bytes)
arv = fields["ARV"]                 # "000360000"

# Serialize a dict of fields back to bytes
raw = definition.encode({"ARV": "000360000", "BRV": "000360000"})
```

Values come back as the same Python types the `MetadataProvider` interface
yields — ASCII-numeric fields as strings, binary integers as `int` — so cast
with `int(...)` when you need a number. `decode` accepts any bytes-like input
(`bytes`, `bytearray`, `memoryview`), and `encode` auto-formats numeric fields
to their defined widths.

#### Writing Your Own Structure Definitions

Structure definition files use a YAML-based format with support for field types,
conditional presence, repeat expressions, and nested structures. For the full
syntax reference, expression language details, and examples, see the
[Structure Definition Guide](structure-definitions.md).

---

## TIFF and GeoTIFF Metadata

For TIFF and GeoTIFF files, the metadata dictionary uses numeric TIFF tag IDs
as keys. Each key is the string representation of the tag number from the
TIFF 6.0 specification — for example, `"256"` for ImageWidth, `"259"` for
Compression, `"33550"` for ModelPixelScale.

This design means every tag in the IFD is preserved, including private-use
tags (32768+) and vendor-specific tags that would otherwise be dropped by a
hardcoded name list. The raw tag values are stored directly, with no
interpretation or transformation applied.

### Reading TIFF Metadata

```python
from aws.osml.io import IO

with IO.open(["image.tif"], "r") as dataset:
    meta = dataset.metadata

    # Tags are keyed by their numeric ID as a string
    width = meta["256"]           # ImageWidth
    height = meta["257"]          # ImageLength
    bits = meta["258"]            # BitsPerSample
    compression = meta["259"]     # Compression

    # GeoTIFF tags use the same numeric key convention
    pixel_scale = meta["33550"]   # ModelPixelScale — e.g. [0.5, 0.5, 0.0]
    tiepoints = meta["33922"]     # ModelTiepoint
    geokeys = meta["34735"]       # GeoKeyDirectory (raw SHORT array)

    # Dataset-level entries use descriptive string keys
    byte_order = meta["ByteOrder"]              # "LittleEndian"
    num_dirs = meta["NumberOfDirectories"]       # 3

    # Prefix filtering works on the numeric key strings
    tags_3xx = dataset.metadata.entries("3")
    # Returns "322" (TileWidth), "323" (TileLength), "339" (SampleFormat),
    # "33550" (ModelPixelScale), "34735" (GeoKeyDirectory), etc.
```

### Using TagNameResolver for Name-Based Access

If you prefer human-readable tag names, wrap the dictionary with
`TagNameResolver`. It translates names like `"ImageWidth"` to the
corresponding numeric key (`"256"`) behind the scenes.

```python
from aws.osml.io import IO
from aws.osml.io.tiff.utils import TagNameResolver

with IO.open(["image.tif"], "r") as dataset:
    meta = dataset.metadata.entries()
    tags = TagNameResolver(meta)

    # Look up by name — same value as meta["256"]
    width = tags["ImageWidth"]
    height = tags["ImageLength"]

    # GeoTIFF tags work the same way
    scale = tags["ModelPixelScale"]
    geokeys = tags["GeoKeyDirectory"]

    # Safe access with a default value
    nodata = tags.get("GDALNoData", "nan")

    # Direct numeric access when you know the tag number
    raw = tags.by_number(34735)

    # Check if a tag is present
    if "Compression" in tags:
        print(f"Compression: {tags['Compression']}")

    # Iterate over all entries
    for key, value in tags:
        print(f"Tag {key}: {value}")
```

The resolver ships with a default mapping covering baseline TIFF 6.0 tags,
GeoTIFF tags, and common GDAL tags. You can extend it with custom mappings
for vendor-specific or application-specific tags:

```python
custom_tags = TagNameResolver(meta, custom_mapping={
    "MyVendorTag": 65000,
    "CloudCover": 65001,
})

vendor_val = custom_tags["MyVendorTag"]
cloud = custom_tags["CloudCover"]

# Custom mappings override defaults if there's a name collision
```

### Writing TIFF Metadata

When writing TIFF files, supply metadata using the same numeric key format.
The writer infers the TIFF field type from the JSON value type for common
cases. For types that can't be inferred, use an explicit type annotation.

```python
from aws.osml.io import IO, BufferedImageAssetProvider, BufferedMetadataProvider, PixelType

metadata = BufferedMetadataProvider()
metadata["259"] = 8                              # Compression: Deflate
metadata["33550"] = [0.5, 0.5, 0.0]             # ModelPixelScale → DOUBLE array
metadata["42113"] = "nan"                        # GDALNoData → ASCII

# For field types that can't be inferred (e.g. UNDEFINED), use an annotation:
metadata["700"] = {"value": [60, 120, 109, 108], "type": 7}  # XMP as UNDEFINED bytes

# Attach metadata to the provider — the writer sources all IFD tags from here
provider = BufferedImageAssetProvider.create(
    key="image:0", num_columns=512, num_rows=512, num_bands=1,
    block_width=256, block_height=256, pixel_type=PixelType.UInt8,
    metadata=metadata,
)
provider.set_full_image(image_data)

with IO.open(["output.tif"], "w", "tiff") as writer:
    writer.add_asset("image:0", provider, "Image", "desc", ["data"])
```

#### Writing with TagNameResolver

`TagNameResolver` is bidirectional — you can use it to build write metadata
with human-readable names instead of numeric tag IDs. Assign values with
`resolver["TagName"] = value` and the resolver stores them under the correct
numeric key in the underlying dictionary.

For tags with well-known enumerated values (Compression, Predictor,
PlanarConfiguration, SampleFormat, PhotometricInterpretation, Orientation),
string values are resolved to their numeric equivalents automatically:

```python
from aws.osml.io import IO, BufferedImageAssetProvider, BufferedMetadataProvider, PixelType
from aws.osml.io.tiff.utils import TagNameResolver

metadata = BufferedMetadataProvider()
tag_dict = metadata.entries()
resolver = TagNameResolver(tag_dict)

# Set tags by name — stored under the correct numeric key
resolver["TileWidth"] = 512
resolver["TileLength"] = 512
resolver["ModelPixelScale"] = [0.5, 0.5, 0.0]

# Enumerated values resolve automatically
resolver["Compression"] = "LZW"           # stored as 5
resolver["Compression"] = "Deflate"       # stored as 8
resolver["Predictor"] = "Horizontal"      # stored as 2
resolver["SampleFormat"] = "Float"        # stored as 3

# Integer values pass through unchanged
resolver["Compression"] = 5               # also works

# Write resolved keys back to the metadata provider
for key, value in tag_dict.items():
    metadata[key] = value

provider = BufferedImageAssetProvider.create(
    key="image:0", num_columns=512, num_rows=512, num_bands=1,
    block_width=512, block_height=512, pixel_type=PixelType.Float32,
    metadata=metadata,
)
provider.set_full_image(image_data)

with IO.open(["output.tif"], "w", "tiff") as writer:
    writer.add_asset("image:0", provider, "Image", "desc", ["data"])
```

The supported enumerated value names (case-insensitive) are:

| Tag | Accepted names |
|-----|---------------|
| Compression (259) | None, CCITTRLE, CCITTFax3, CCITTFax4, LZW, OJPEG, JPEG, Deflate, PackBits |
| PhotometricInterpretation (262) | MinIsWhite, MinIsBlack, RGB, Palette, Mask, YCbCr |
| PlanarConfiguration (284) | Chunky, Planar |
| Predictor (317) | None, Horizontal, FloatingPoint |
| SampleFormat (339) | UInt, Int, Float, Void |
| Orientation (274) | TopLeft, TopRight, BottomRight, BottomLeft, LeftTop, RightTop, RightBottom, LeftBottom |
