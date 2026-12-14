#!/bin/bash
# Build a distributable Python wheel with statically-linked C libraries.
#
# Prerequisites: run `scripts/build-static-deps.sh` first to compile the
# native libraries into target/deps/, and install cargo-about
# (`cargo install cargo-about --features cli --locked`) for the Rust-crate
# license notice.
#
# Usage:
#   scripts/build-wheel.sh              # Release wheel for the host platform
#   scripts/build-wheel.sh --debug      # Debug wheel (faster compile, larger)
#   scripts/build-wheel.sh [--debug] -- <maturin build args>
#                                       # e.g. -- --compatibility linux
#
# Output: target/wheels/*.whl

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PREFIX="$PROJECT_ROOT/target/deps"

# ---------------------------------------------------------------------------
# Validate deps exist
# ---------------------------------------------------------------------------
MISSING=()
[[ ! -f "$PREFIX/openjpeg/lib/libopenjp2.a" ]] && MISSING+=("openjpeg")
[[ ! -f "$PREFIX/jpeg/lib/libjpeg.a" ]]        && MISSING+=("jpeg")
[[ ! -f "$PREFIX/tiff/lib/libtiff.a" ]]        && MISSING+=("tiff")
[[ ! -f "$PREFIX/libdeflate/lib/libdeflate.a" ]] && MISSING+=("libdeflate")
[[ ! -f "$PREFIX/zstd/lib/libzstd.a" ]]        && MISSING+=("zstd")
[[ ! -f "$PREFIX/lerc/lib/libLerc.a" ]]        && MISSING+=("lerc")

if [[ ${#MISSING[@]} -gt 0 ]]; then
    echo "Error: Missing static libraries: ${MISSING[*]}"
    echo "Run 'scripts/build-static-deps.sh' first."
    exit 1
fi

# ---------------------------------------------------------------------------
# Parse args
# ---------------------------------------------------------------------------
PROFILE="--release"
if [[ "${1:-}" == "--debug" ]]; then
    PROFILE=""
    shift
fi
EXTRA_ARGS=()
if [[ "${1:-}" == "--" ]]; then
    shift
    EXTRA_ARGS=("$@")
fi

# ---------------------------------------------------------------------------
# Build wheel
# ---------------------------------------------------------------------------
cd "$PROJECT_ROOT"

# OpenJPEG is linked by osml-openjpeg-sys through its own static switches.
export OSML_OPENJPEG_SYS_STATIC=1
export OSML_OPENJPEG_SYS_LIB_DIR="$PREFIX/openjpeg/lib"
export OSML_OPENJPEG_SYS_INCLUDE_DIR="$PREFIX/openjpeg/include/openjpeg-2.5"
# libjpeg-turbo is linked by osml-libjpeg-turbo-sys through its own static switches.
export OSML_LIBJPEG_TURBO_SYS_STATIC=1
export OSML_LIBJPEG_TURBO_SYS_LIB_DIR="$PREFIX/jpeg/lib"
export OSML_LIBJPEG_TURBO_SYS_INCLUDE_DIR="$PREFIX/jpeg/include"
# libtiff is linked by osml-libtiff-sys, which also links its compression
# libraries in static mode; its _LIB_DIR is a path list because each library
# is installed under its own prefix. libjpeg comes from osml-libjpeg-turbo-sys.
export OSML_LIBTIFF_SYS_STATIC=1
export OSML_LIBTIFF_SYS_LIB_DIR="$PREFIX/tiff/lib:$PREFIX/lerc/lib:$PREFIX/zstd/lib:$PREFIX/libdeflate/lib"
export OSML_LIBTIFF_SYS_INCLUDE_DIR="$PREFIX/tiff/include"

# The notices of the Rust crates the module links, generated from the same
# Cargo.lock the build below uses (THIRD_PARTY_LICENSES/README.md).
"$SCRIPT_DIR/generate-third-party-licenses.sh"
echo ""

echo "Building wheel (${PROFILE:-debug})..."
echo "  OSML_OPENJPEG_SYS_LIB_DIR=$OSML_OPENJPEG_SYS_LIB_DIR"
echo "  OSML_LIBJPEG_TURBO_SYS_LIB_DIR=$OSML_LIBJPEG_TURBO_SYS_LIB_DIR"
echo "  OSML_LIBTIFF_SYS_LIB_DIR=$OSML_LIBTIFF_SYS_LIB_DIR"
echo ""

maturin build $PROFILE --features extension-module ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

echo ""
echo "Wheel(s) built:"
ls -lh target/wheels/*.whl 2>/dev/null | tail -5

# A -shared link does not fail on undefined symbols, so verify that every
# statically-linked codec actually made it into the extension module.
echo ""
"$SCRIPT_DIR/check-wheel-symbols.sh"

# The wheel carries the license texts of everything it bundles, at the pinned
# versions.
"$SCRIPT_DIR/check-wheel-licenses.sh"
