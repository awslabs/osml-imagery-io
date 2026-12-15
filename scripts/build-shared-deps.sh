#!/bin/bash
# Build the shared C libraries that the -sys crates link dynamically when the
# system's packages are too old, for CI and for developers outside conda.
#
# The osml-*-sys version guards require libjpeg-turbo >= 3.1, libtiff >= 4.7,
# and OpenJPEG >= 2.5.3. Ubuntu 24.04 and Debian 12 ship libjpeg-turbo 2.1,
# libtiff 4.5, and OpenJPEG 2.5.0, and Homebrew's libtiff is built without
# LERC, which core's codec-configuration test requires. This script builds
# OpenJPEG, libjpeg-turbo, LERC, and libtiff (against that libjpeg-turbo and
# LERC) as shared libraries into one prefix, at the release wheel's pins, on
# every platform. Everything else comes from the system package manager:
#
#   Ubuntu: apt-get install cmake nasm libdeflate-dev libzstd-dev liblzma-dev zlib1g-dev
#   macOS:  brew install cmake nasm libdeflate zstd xz
#
# Then point pkg-config (and, on Linux, the loader) at the prefix:
#
#   export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
#   export LD_LIBRARY_PATH="$PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"   # Linux
#
# On macOS the libraries' install names are absolute paths into the prefix, so
# no DYLD_LIBRARY_PATH is needed. The prefix must therefore not move after the
# build (CI caches it at a fixed path).
#
# This is the dynamic-linking counterpart of scripts/build-static-deps.sh, which
# builds the static archives the release wheel links.
#
# Usage:
#   scripts/build-shared-deps.sh [PREFIX]    # default: target/shared-deps

set -euo pipefail

# Version pins — keep in sync with scripts/build-static-deps.sh.
OPENJPEG_VERSION="2.5.3"
LIBJPEG_TURBO_VERSION="3.1.0"
LERC_VERSION="4.1.0"
LIBTIFF_VERSION="4.7.0"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PREFIX="${1:-$PROJECT_ROOT/target/shared-deps}"
mkdir -p "$PREFIX"
PREFIX="$(cd "$PREFIX" && pwd)"
BUILD_DIR="$(mktemp -d)"
trap 'rm -rf "$BUILD_DIR"' EXIT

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

# Shared libraries that find each other in the prefix without a loader path.
CMAKE_COMMON=(
    -DCMAKE_BUILD_TYPE=Release
    -DCMAKE_INSTALL_PREFIX="$PREFIX"
    -DCMAKE_INSTALL_LIBDIR=lib
    -DCMAKE_PREFIX_PATH="$PREFIX"
    -DCMAKE_INSTALL_RPATH="$PREFIX/lib"
    -DCMAKE_INSTALL_NAME_DIR="$PREFIX/lib"
    -DBUILD_SHARED_LIBS=ON
)

build() { # <name> <source subdir> <cmake args...>
    local name="$1" src="$BUILD_DIR/$2"
    shift 2
    cmake -S "$src" -B "$BUILD_DIR/build-$name" "${CMAKE_COMMON[@]}" "$@"
    cmake --build "$BUILD_DIR/build-$name" --config Release --parallel
    cmake --install "$BUILD_DIR/build-$name"
}

echo "Building OpenJPEG ${OPENJPEG_VERSION}..."
fetch_extract "https://github.com/uclouvain/openjpeg/archive/refs/tags/v${OPENJPEG_VERSION}.tar.gz"
build openjpeg "openjpeg-${OPENJPEG_VERSION}" -DBUILD_CODEC=OFF

echo "Building libjpeg-turbo ${LIBJPEG_TURBO_VERSION}..."
fetch_extract "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/${LIBJPEG_TURBO_VERSION}/libjpeg-turbo-${LIBJPEG_TURBO_VERSION}.tar.gz"
build jpeg "libjpeg-turbo-${LIBJPEG_TURBO_VERSION}" -DENABLE_STATIC=OFF -DWITH_JPEG8=1

echo "Building LERC ${LERC_VERSION}..."
fetch_extract "https://github.com/Esri/lerc/archive/refs/tags/v${LERC_VERSION}.tar.gz"
build lerc "lerc-${LERC_VERSION}"

echo "Building libtiff ${LIBTIFF_VERSION}..."
fetch_extract "https://download.osgeo.org/libtiff/tiff-${LIBTIFF_VERSION}.tar.gz"
# CMAKE_PREFIX_PATH (the prefix) is searched before the system, so libtiff
# links this libjpeg-turbo and LERC rather than an older system copy.
build tiff "tiff-${LIBTIFF_VERSION}" \
    -Djbig=OFF -Dwebp=OFF -Dlerc=ON -Djpeg=ON -Dzstd=ON -Dlzma=ON -Dlibdeflate=ON -Dzlib=ON \
    -Dtiff-tools=OFF -Dtiff-tests=OFF -Dtiff-contrib=OFF -Dtiff-docs=OFF

echo ""
echo "Shared libraries installed to: $PREFIX/lib"
echo "  export PKG_CONFIG_PATH=\"$PREFIX/lib/pkgconfig\${PKG_CONFIG_PATH:+:\$PKG_CONFIG_PATH}\""
[[ "$(uname)" == "Linux" ]] && echo "  export LD_LIBRARY_PATH=\"$PREFIX/lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}\""
exit 0
