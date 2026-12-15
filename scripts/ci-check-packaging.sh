#!/bin/bash
# Check what the four published crates would upload to crates.io, and that they
# publish in dependency order. Nothing is uploaded.
#
#   1. `cargo package --list` for each published crate contains the files the
#      crate needs to build (core: build.rs, structures/, README.md; each -sys
#      crate: its generated src/lib.rs, build.rs, README.md) plus LICENSE and
#      NOTICE, and core ships no test fixtures from data/.
#   2. The bindings crate stays `publish = false`.
#   3. `cargo publish --workspace --dry-run` (Cargo >= 1.90) packages and builds
#      every published crate, -sys crates before core.
#
# Building the packaged copies runs the -sys build scripts, so the C libraries
# must be installed (pkg-config or the -sys crates' _LIB_DIR), as for any build.
#
# Usage:
#   scripts/ci-check-packaging.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR/.."

SYS_CRATES=(osml-openjpeg-sys osml-libjpeg-turbo-sys osml-libtiff-sys)
CORE=osml-imagery-io
PY=osml-imagery-io-py

fail=0
err() { echo "error: $*" >&2; fail=1; }

# require <crate> <list file> <path>...: each path is listed exactly.
require() {
    local crate="$1" list="$2"
    shift 2
    for path in "$@"; do
        grep -qxF "$path" "$list" || err "$crate: package is missing $path"
    done
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

for crate in "${SYS_CRATES[@]}" "$CORE"; do
    cargo package -p "$crate" --list --allow-dirty > "$tmp/$crate.txt"
    echo "$crate: $(wc -l < "$tmp/$crate.txt" | tr -d ' ') files"
    require "$crate" "$tmp/$crate.txt" Cargo.toml README.md LICENSE NOTICE build.rs
done

for crate in "${SYS_CRATES[@]}"; do
    require "$crate" "$tmp/$crate.txt" src/lib.rs
done

core_list="$tmp/$CORE.txt"
require "$CORE" "$core_list" src/lib.rs
grep -q '^structures/.*\.ksy$' "$core_list" || err "$CORE: package has no structures/*.ksy"
if grep -E '^(data/|tests/data/)|\.(ntf|nsif|tif|tiff|j2k|jp2|dt[0-2]|png|jpe?g)$' "$core_list"; then
    err "$CORE: package includes test fixtures (above)"
fi

# The bindings crate is built by maturin and never published.
publish="$(cargo metadata --no-deps --format-version 1 \
    | python3 -c 'import json,sys; m=json.load(sys.stdin); print([p["publish"] for p in m["packages"] if p["name"]==sys.argv[1]][0])' "$PY")"
[[ "$publish" == "[]" ]] || err "$PY must be publish = false (publish: $publish)"

[[ $fail -eq 0 ]] || exit 1

# Publish order: every -sys crate before core, which depends on all three.
# The dry run verifies core against a local registry of the just-packaged -sys
# crates; one left over from an earlier run makes cargo fail with "no hash
# listed for osml-...-sys", so start from an empty one.
target_dir="$(cargo metadata --no-deps --format-version 1 \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
rm -rf "$target_dir/package/tmp-registry"
# --color never: CI sets CARGO_TERM_COLOR=always, and the escape codes around
# "Packaging" would make the grep below match nothing.
cargo publish --workspace --dry-run --allow-dirty --color never 2>&1 | tee "$tmp/publish.log"
order="$(grep -oE '^ *Packaging [a-z0-9-]+' "$tmp/publish.log" | awk '{print $2}')"
echo "Publish order: $(echo $order)"
core_pos="$(echo "$order" | grep -nx "$CORE" | cut -d: -f1)"
[[ -n "$core_pos" ]] || { echo "error: $CORE was not packaged" >&2; exit 1; }
for crate in "${SYS_CRATES[@]}"; do
    pos="$(echo "$order" | grep -nx "$crate" | cut -d: -f1)"
    [[ -n "$pos" ]] || err "$crate was not packaged"
    [[ -z "$pos" || "$pos" -lt "$core_pos" ]] || err "$crate packaged after $CORE"
done
echo "$order" | grep -qx "$PY" && err "$PY was packaged for publishing"

[[ $fail -eq 0 ]] || exit 1
echo "Packaging checks passed."
