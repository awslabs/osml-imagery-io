#!/bin/bash
# Build static C libraries for osml-imagery-io release wheels.
#
# Installs pre-compiled .a archives into target/deps/{openjpeg,jpeg,tiff,...}
# so that `scripts/build-wheel.sh` can link against them.
#
# Usage:
#   scripts/build-static-deps.sh          # Build all deps
#   scripts/build-static-deps.sh --clean  # Remove and rebuild all deps
#
# Requirements: cmake, a C/C++ compiler (Xcode CLT on macOS), nasm on x86_64
# (libjpeg-turbo's SIMD), and on Linux the zlib and liblzma development
# packages, which libtiff links from the system.

set -euo pipefail

# ---------------------------------------------------------------------------
# Version pins — keep in sync with .github/workflows/release.yml
# ---------------------------------------------------------------------------
OPENJPEG_VERSION="2.5.3"
LIBJPEG_TURBO_VERSION="3.1.0"
LIBDEFLATE_VERSION="1.25"
ZSTD_VERSION="1.5.7"
LERC_VERSION="4.1.0"
LIBTIFF_VERSION="4.7.0"

# ---------------------------------------------------------------------------
# Paths
# ---------------------------------------------------------------------------
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PREFIX="$PROJECT_ROOT/target/deps"
BUILD_DIR="$PROJECT_ROOT/target/deps-build"

# ---------------------------------------------------------------------------
# Handle --clean
# ---------------------------------------------------------------------------
if [[ "${1:-}" == "--clean" ]]; then
    echo "Cleaning static deps..."
    rm -rf "$PREFIX" "$BUILD_DIR"
    echo "Done. Run again without --clean to rebuild."
    exit 0
fi

mkdir -p "$PREFIX" "$BUILD_DIR"

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

log_done() { echo -e "${GREEN}✓${NC} $1"; }
log_skip() { echo -e "${YELLOW}—${NC} $1 (already built)"; }

# Download and extract into $BUILD_DIR, retrying transient failures.
#
# The tarball lands in a temp file before extraction rather than being piped
# straight into tar. Piping means a failed attempt feeds partial data into
# tar's stdin, tar dies on the malformed stream, and every later retry writes
# into a closed pipe — so the retry loop cannot actually recover.
fetch_extract() {
    local url="$1" tmp
    tmp="$(mktemp)"
    for i in 1 2 3; do
        if curl -fsSL --retry 3 --retry-delay 5 "$url" -o "$tmp"; then
            tar xzf "$tmp" -C "$BUILD_DIR" && rm -f "$tmp" && return 0
        fi
        echo "  Retry $i for $url..." >&2
        sleep $((i * 3))
    done
    rm -f "$tmp"
    echo "Failed to fetch $url" >&2
    return 1
}

# The archives are linked into a shared object (the extension module), which on
# Linux needs position-independent code; it is a no-op on macOS.
CMAKE_EXTRA="-DCMAKE_POSITION_INDEPENDENT_CODE=ON"
# Cross-compilation support: set CMAKE_OSX_ARCHITECTURES if TARGET_ARCH is set
if [[ -n "${TARGET_ARCH:-}" ]]; then
    CMAKE_EXTRA="$CMAKE_EXTRA -DCMAKE_OSX_ARCHITECTURES=${TARGET_ARCH}"
fi

# ---------------------------------------------------------------------------
# OpenJPEG
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/openjpeg/lib/libopenjp2.a" ]]; then
    echo "Building OpenJPEG ${OPENJPEG_VERSION}..."
    fetch_extract "https://github.com/uclouvain/openjpeg/archive/refs/tags/v${OPENJPEG_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/openjpeg-${OPENJPEG_VERSION}" -B "$BUILD_DIR/build-openjpeg" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/openjpeg" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF \
        -DBUILD_CODEC=OFF \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-openjpeg" --config Release
    cmake --install "$BUILD_DIR/build-openjpeg"
    log_done "OpenJPEG ${OPENJPEG_VERSION}"
else
    log_skip "OpenJPEG ${OPENJPEG_VERSION}"
fi

# ---------------------------------------------------------------------------
# libjpeg-turbo
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/jpeg/lib/libjpeg.a" ]]; then
    echo "Building libjpeg-turbo ${LIBJPEG_TURBO_VERSION}..."
    fetch_extract "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/${LIBJPEG_TURBO_VERSION}/libjpeg-turbo-${LIBJPEG_TURBO_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/libjpeg-turbo-${LIBJPEG_TURBO_VERSION}" -B "$BUILD_DIR/build-jpeg" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/jpeg" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DENABLE_SHARED=OFF \
        -DWITH_JPEG8=1 \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-jpeg" --config Release
    cmake --install "$BUILD_DIR/build-jpeg"
    log_done "libjpeg-turbo ${LIBJPEG_TURBO_VERSION}"
else
    log_skip "libjpeg-turbo ${LIBJPEG_TURBO_VERSION}"
fi

# ---------------------------------------------------------------------------
# libdeflate
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/libdeflate/lib/libdeflate.a" ]]; then
    echo "Building libdeflate ${LIBDEFLATE_VERSION}..."
    fetch_extract "https://github.com/ebiggers/libdeflate/archive/refs/tags/v${LIBDEFLATE_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/libdeflate-${LIBDEFLATE_VERSION}" -B "$BUILD_DIR/build-libdeflate" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/libdeflate" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF \
        -DLIBDEFLATE_BUILD_SHARED_LIB=OFF \
        -DLIBDEFLATE_BUILD_GZIP=OFF \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-libdeflate" --config Release
    cmake --install "$BUILD_DIR/build-libdeflate"
    log_done "libdeflate ${LIBDEFLATE_VERSION}"
else
    log_skip "libdeflate ${LIBDEFLATE_VERSION}"
fi

# ---------------------------------------------------------------------------
# zstd
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/zstd/lib/libzstd.a" ]]; then
    echo "Building zstd ${ZSTD_VERSION}..."
    fetch_extract "https://github.com/facebook/zstd/releases/download/v${ZSTD_VERSION}/zstd-${ZSTD_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/zstd-${ZSTD_VERSION}/build/cmake" -B "$BUILD_DIR/build-zstd" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/zstd" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF \
        -DZSTD_BUILD_PROGRAMS=OFF \
        -DZSTD_BUILD_SHARED=OFF \
        -DZSTD_BUILD_STATIC=ON \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-zstd" --config Release
    cmake --install "$BUILD_DIR/build-zstd"
    log_done "zstd ${ZSTD_VERSION}"
else
    log_skip "zstd ${ZSTD_VERSION}"
fi

# ---------------------------------------------------------------------------
# LERC
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/lerc/lib/libLerc.a" ]]; then
    echo "Building LERC ${LERC_VERSION}..."
    fetch_extract "https://github.com/Esri/lerc/archive/refs/tags/v${LERC_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/lerc-${LERC_VERSION}" -B "$BUILD_DIR/build-lerc" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/lerc" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-lerc" --config Release
    cmake --install "$BUILD_DIR/build-lerc"
    log_done "LERC ${LERC_VERSION}"
else
    log_skip "LERC ${LERC_VERSION}"
fi

# ---------------------------------------------------------------------------
# libtiff (depends on jpeg, libdeflate, zstd, lerc)
# ---------------------------------------------------------------------------
if [[ ! -f "$PREFIX/tiff/lib/libtiff.a" ]]; then
    echo "Building libtiff ${LIBTIFF_VERSION}..."
    fetch_extract "https://download.osgeo.org/libtiff/tiff-${LIBTIFF_VERSION}.tar.gz"
    cmake -S "$BUILD_DIR/tiff-${LIBTIFF_VERSION}" -B "$BUILD_DIR/build-tiff" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX/tiff" \
        -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_PREFIX_PATH="$PREFIX/jpeg;$PREFIX/libdeflate;$PREFIX/zstd;$PREFIX/lerc" \
        -Djbig=OFF -Dwebp=OFF \
        -Dtiff-tools=OFF -Dtiff-tests=OFF -Dtiff-contrib=OFF -Dtiff-docs=OFF \
        -DCMAKE_BUILD_TYPE=Release $CMAKE_EXTRA
    cmake --build "$BUILD_DIR/build-tiff" --config Release
    cmake --install "$BUILD_DIR/build-tiff"
    log_done "libtiff ${LIBTIFF_VERSION}"
else
    log_skip "libtiff ${LIBTIFF_VERSION}"
fi

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
echo ""
echo "Static libraries installed to: $PREFIX/"
ls -1 "$PREFIX"
echo ""
echo "Run 'scripts/build-wheel.sh' to build a distributable wheel."
