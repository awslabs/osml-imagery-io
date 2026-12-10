#!/bin/bash
# Verify that a release wheel's extension module really bundles the C libraries
# that the -sys crates' static switches (OSML_*_SYS_STATIC) link into it:
#
#   1. no unresolved reference to any bundled library (OpenJPEG, libjpeg-turbo's
#      TurboJPEG and libjpeg APIs, libtiff, LERC, zstd, libdeflate; liblzma and
#      zlib too when the module does not load them as shared libraries),
#   2. every libtiff codec the wheel ships is present,
#   3. no bundled library is a runtime shared-library dependency,
#   4. the only exported symbols are the module's `PyInit_*` entry points, so the
#      bundled copies cannot interpose on (or be interposed by) another copy of
#      the same library loaded into the Python process.
#
# A `-shared` / `-dylib` link does not fail on undefined symbols, so a broken
# link order produces a wheel that builds and installs cleanly and then fails at
# `import aws.osml.io` with e.g. `undefined symbol: ZSTD_compressStream`. This
# check turns that into a build-time failure.
#
# Usage:
#   scripts/check-wheel-symbols.sh                 # check target/wheels/*.whl
#   scripts/check-wheel-symbols.sh path/to/*.whl   # check specific wheels

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

if [[ $# -gt 0 ]]; then
    WHEELS=("$@")
else
    shopt -s nullglob
    WHEELS=("$PROJECT_ROOT"/target/wheels/*.whl)
    shopt -u nullglob
fi

if [[ ${#WHEELS[@]} -eq 0 ]]; then
    echo "Error: no wheels found. Run 'scripts/build-wheel.sh' first." >&2
    exit 1
fi

# Symbol prefixes owned by the statically-linked C libraries. Any of these left
# undefined in the extension module means its archive was dropped at link time.
PREFIXES='ZSTD_|lerc_|Lerc_|libdeflate_|TIFF|_TIFF|opj_|_opj_|jpeg_|_jpeg_|jpeg12_|jpeg16_|tj[A-Z0-9]'

# liblzma and zlib are bundled only where the build supplies their archives (the
# aarch64 cross build); elsewhere libtiff loads the system copies. When the module
# does not load them, their symbols must be resolved too.
LZMA_PREFIXES='lzma_'
ZLIB_PREFIXES='deflate|inflate|crc32|adler32|zlibVersion|compress2|uncompress'

# Shared libraries that must never be a runtime dependency: each is bundled.
BUNDLED_LIBS='lib(openjp2|turbojpeg|jpeg|tiff|Lerc|zstd|deflate)[.-]'

# libtiff reaches its codecs only through its codec table, so a link that
# drops a codec's object leaves no undefined symbol behind. Require the init
# function of every codec the wheel ships to be present (as a local symbol).
REQUIRED_DEFINED=(TIFFInitJPEG TIFFInitZIP TIFFInitZSTD TIFFInitLZMA TIFFInitLERC)

STATUS=0

for whl in "${WHEELS[@]}"; do
    workdir="$(mktemp -d)"
    trap 'rm -rf "$workdir"' EXIT
    unzip -q "$whl" -d "$workdir"

    so="$(find "$workdir" -name '_io*.so' -o -name '_io*.pyd' -o -name '_io*.dylib' | head -1)"
    if [[ -z "$so" ]]; then
        echo "Error: no extension module found in $(basename "$whl")" >&2
        STATUS=1
        rm -rf "$workdir"
        trap - EXIT
        continue
    fi

    # Weak undefined symbols are excluded: libzstd declares optional tracing
    # hooks (ZSTD_trace_*) that are meant to stay unresolved.
    if command -v readelf &> /dev/null && readelf -h "$so" &> /dev/null; then
        undefined="$(readelf --dyn-syms --wide "$so" | awk '$5 == "GLOBAL" && $7 == "UND" { print $8 }')"
        exported="$(readelf --dyn-syms --wide "$so" | awk '($5 == "GLOBAL" || $5 == "WEAK") && $7 != "UND" { print $8 }')"
        needed="$(readelf -d "$so" | awk '/\(NEEDED\)/ { gsub(/[][]/, "", $NF); print $NF }')"
    else
        # macOS: no readelf. `nm -u` marks weak undefined symbols with 'w'/'v'
        # (or the words "weak external" for Mach-O).
        undefined="$(nm -u "$so" 2>/dev/null | grep -vE '(^|[[:space:]])[wv][[:space:]]|weak' || true)"
        exported="$(nm -gU "$so" 2>/dev/null | awk '{ sub(/^_/, "", $3); print $3 }')"
        needed="$(otool -L "$so" 2>/dev/null | awk 'NR > 1 { n = split($1, p, "/"); print p[n] }')"
    fi

    prefixes="$PREFIXES"
    grep -qE '^liblzma[.-]' <<<"$needed" || prefixes="${prefixes}|${LZMA_PREFIXES}"
    grep -qE '^libz[.-]' <<<"$needed" || prefixes="${prefixes}|${ZLIB_PREFIXES}"
    # Mach-O prefixes every C symbol with '_'; strip it so the prefixes anchor.
    missing="$(echo "$undefined" | sed -E 's/(^|[[:space:]])_/\1/' | grep -oE "\b(${prefixes})[A-Za-z0-9_]*" | sort -u || true)"

    linked="$(grep -E "^${BUNDLED_LIBS}" <<<"$needed" || true)"
    extra_exports="$(grep -vE '^PyInit_' <<<"$exported" | grep -v '^$' || true)"

    defined="$(nm "$so" 2>/dev/null | awk '$2 ~ /^[TtDdSs]$/ { sub(/^_/, "", $3); print $3 }')"
    absent=()
    for sym in "${REQUIRED_DEFINED[@]}"; do
        grep -qx "$sym" <<<"$defined" || absent+=("$sym")
    done

    if [[ -n "$missing" ]]; then
        echo "FAIL: $(basename "$whl") has unresolved codec symbols:"
        echo "$missing" | sed 's/^/  /'
        echo "  → a static archive was dropped at link time; check the -sys crates' link order"
        STATUS=1
    elif [[ ${#absent[@]} -gt 0 ]]; then
        echo "FAIL: $(basename "$whl") lacks libtiff codecs: ${absent[*]}"
        echo "  → the static libtiff was built without them, or the linker discarded them"
        STATUS=1
    elif [[ -n "$linked" ]]; then
        echo "FAIL: $(basename "$whl") loads bundled libraries at run time:"
        echo "$linked" | sed 's/^/  /'
        echo "  → a -sys crate linked dynamically; check its OSML_*_SYS_STATIC and _LIB_DIR"
        STATUS=1
    elif [[ -z "$(grep -E '^PyInit_' <<<"$exported" || true)" ]]; then
        echo "FAIL: $(basename "$whl") exports no PyInit_* entry point"
        STATUS=1
    elif [[ -n "$extra_exports" ]]; then
        echo "FAIL: $(basename "$whl") exports symbols other than PyInit_*:"
        echo "$extra_exports" | head -20 | sed 's/^/  /'
        echo "  → bundled library symbols are visible to other modules in the process"
        STATUS=1
    else
        echo "OK: $(basename "$whl")"
    fi

    rm -rf "$workdir"
    trap - EXIT
done

exit $STATUS
