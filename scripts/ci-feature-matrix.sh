#!/bin/bash
# Build and test osml-imagery-io (the core crate) in minimal feature
# configurations.
#
# Every format feature is on by default, so the default build never compiles
# the `#[cfg(not(feature = ...))]` paths. This script builds the configurations
# a consumer would choose (a COG-only reader, NITF with JPEG 2000, the pure-Rust
# formats without any C library) and runs the core's lib tests in each. The
# tests in src/io/feature_gate_tests.rs exist only when their feature is off:
# they assert that a compiled-out format, or a NITF block whose compression
# codec is compiled out, fails with `Unsupported` naming the missing feature.
#
# Usage:
#   scripts/ci-feature-matrix.sh          # every configuration
#   scripts/ci-feature-matrix.sh --list   # print the configurations
#   scripts/ci-feature-matrix.sh tiff nitf,jpeg2000   # only these
#
# A configuration is a comma-separated feature list passed to
# `--no-default-features --features`; the empty string means no features.
# Configurations that enable a C-backed feature need that library installed
# (pkg-config or the -sys crate's _LIB_DIR), as for any build.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR/.."

CONFIGS=(
    ""                  # nothing: every format compiled out
    "tiff"              # COG/GeoTIFF-only consumer
    "jpeg2000"
    "jpeg"
    "png"
    "dted"
    "nitf"              # uncompressed NITF only; compressed blocks are Unsupported
    "nitf,jpeg2000"     # NITF + J2K (IC=C8/M8), no JPEG
    "nitf,jpeg"         # NITF + JPEG (IC=C3/M3), no J2K
    "png,dted,nitf"     # no C library at all
    "jpeg-12bit"
)

if [[ "${1:-}" == "--list" ]]; then
    for c in "${CONFIGS[@]}"; do echo "${c:-<none>}"; done
    exit 0
fi
if [[ $# -gt 0 ]]; then
    CONFIGS=("$@")
fi

failed=()
for features in "${CONFIGS[@]}"; do
    label="${features:-<none>}"
    echo "::group::features: $label"
    args=(-p osml-imagery-io --lib --no-default-features)
    [[ -n "$features" ]] && args+=(--features "$features")
    if cargo test "${args[@]}"; then
        echo "::endgroup::"
        echo "OK: $label"
    else
        echo "::endgroup::"
        echo "FAILED: $label" >&2
        failed+=("$label")
    fi
done

if [[ ${#failed[@]} -gt 0 ]]; then
    echo "Feature configurations that failed: ${failed[*]}" >&2
    exit 1
fi
echo "All ${#CONFIGS[@]} feature configurations passed."
