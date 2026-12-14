#!/bin/bash
# Generate THIRD_PARTY_LICENSES/RUST_CRATES.txt: the copyright and license
# notices of every Rust crate compiled into the wheel's extension module.
#
# The file is generated at wheel-build time, not checked in: Cargo.lock is not
# committed, so the crate versions a build links are only known when it
# resolves them. Run this after the lockfile exists (it creates one if not)
# and before `maturin build`, in the same checkout, so the notice and the
# build see the same Cargo.lock.
#
# Requires cargo-about (MIT OR Apache-2.0): `cargo install cargo-about
# --features cli --locked`. Configuration and template are in
# scripts/third-party-licenses/.
#
# Usage:
#   scripts/generate-third-party-licenses.sh            # write the default path
#   scripts/generate-third-party-licenses.sh <output>   # write elsewhere

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CONFIG_DIR="$SCRIPT_DIR/third-party-licenses"
OUTPUT="${1:-$PROJECT_ROOT/THIRD_PARTY_LICENSES/RUST_CRATES.txt}"

if ! cargo about --version &> /dev/null; then
    echo "Error: cargo-about is not installed." >&2
    echo "  cargo install cargo-about --features cli --locked" >&2
    exit 1
fi

# --fail: a crate whose license cannot be identified, or that offers none the
# policy accepts, is an error rather than a silent omission. No --target, so
# platform-specific dependencies of every target are included.
cargo about generate \
    --manifest-path "$PROJECT_ROOT/crates/osml-imagery-io-py/Cargo.toml" \
    --config "$CONFIG_DIR/about.toml" \
    --fail \
    --output-file "$OUTPUT" \
    "$CONFIG_DIR/about.hbs"

echo "Wrote $OUTPUT ($(grep -c '^    [A-Za-z0-9_-]* [0-9]' "$OUTPUT") crate entries)"
