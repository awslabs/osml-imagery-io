"""Smoke-test an installed osml-imagery-io wheel: import it and decode one file
per native codec.

Run it with ``python -I`` from the repository root, after installing the wheel
into the interpreter, so that neither the script's directory nor the working
directory can shadow the installed package with the ``python/`` source tree::

    python -I scripts/smoke-test-wheel.py [data/unit]

Exits non-zero if the package was imported from outside site-packages, or if
any decode fails or returns the wrong shape.
"""

import pathlib
import sys

import aws.osml.io as io
import numpy as np
from aws.osml.io import _io

# (fixture, expected (bands, rows, cols)); at least one per C library and NITF codec.
FIXTURES = [
    ("nitf21-8x8-1band-8bit-nc.ntf", (1, 8, 8)),  # NITF, uncompressed
    ("nitf21-64x64-3band-8bit-j2k.ntf", (3, 64, 64)),  # NITF IC=C8 (OpenJPEG)
    ("nitf21-64x64-3band-8bit-jpeg.ntf", (3, 64, 64)),  # NITF IC=C3 (libjpeg-turbo)
    ("j2k-128x128-1band-8bit-rpcl-3tileparts.j2k", (1, 128, 128)),  # J2K codestream
    ("tiff-256x256-1band-8bit-tiled-deflate.tif", (1, 256, 256)),  # TIFF (libtiff)
    ("dted-16x16-1band-int16.dt1", (1, 16, 16)),  # DTED
]


def main() -> int:
    data = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "data/unit")
    print(f"python {sys.version.split()[0]}, numpy {np.__version__}")
    print(f"osml-imagery-io {io.__version__} from {_io.__file__}")
    if "site-packages" not in pathlib.Path(_io.__file__).parts:
        print("error: the extension module was not imported from site-packages", file=sys.stderr)
        return 1

    failures = 0
    for name, shape in FIXTURES:
        try:
            pixels = io.imread(str(data / name))
        except Exception as e:  # report every failure, then exit non-zero
            print(f"FAIL {name}: {type(e).__name__}: {e}", file=sys.stderr)
            failures += 1
            continue
        if pixels.shape != shape:
            print(f"FAIL {name}: shape {pixels.shape}, expected {shape}", file=sys.stderr)
            failures += 1
            continue
        print(f"ok   {name}: {pixels.shape} {pixels.dtype}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
