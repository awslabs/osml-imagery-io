#!/bin/bash
# Verify that a release wheel carries the notices of everything its extension
# module bundles in binary form (THIRD_PARTY_LICENSES/README.md):
#
#   1. the project's own LICENSE and NOTICE,
#   2. for every C library pinned in scripts/build-static-deps.sh or
#      .github/workflows/release.yml (each `<NAME>_VERSION` there), a row in
#      THIRD_PARTY_LICENSES/README.md recording that pin's version, and every
#      file the row lists; all assignments of one pin must agree,
#   3. the Independent JPEG Group attribution that libjpeg-turbo's license
#      requires,
#   4. RUST_CRATES.txt, listing every crate in the bindings crate's normal
#      dependency graph (`cargo tree --edges normal --target all`) at the
#      version this checkout resolves.
#
# Everything is read from the wheel's .dist-info/licenses/, so a wheel built
# before a pin was bumped fails even if the repository has since been updated.
# Step 4 needs cargo, run in the checkout that built the wheel (same
# Cargo.lock).
#
# Usage:
#   scripts/check-wheel-licenses.sh                 # check target/wheels/*.whl
#   scripts/check-wheel-licenses.sh path/to/*.whl   # check specific wheels
#   scripts/check-wheel-licenses.sh --self-test     # check the checker

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PIN_FILES=("$PROJECT_ROOT/scripts/build-static-deps.sh" "$PROJECT_ROOT/.github/workflows/release.yml")
IJG_SENTENCE="This software is based in part on the work of the Independent JPEG Group"

# Prints "<NAME>_VERSION <value>" for every pin assignment in the given files,
# both shell (`NAME="1.2"`) and YAML (`NAME: "1.2"`).
pins() {
    grep -ohE '\b[A-Z0-9_]+_VERSION(=|: )"[^"]*"' "$@" \
        | sed -E 's/(=|: )"/ /; s/"$//' \
        | LC_ALL=C sort -u
}

# Prints "<pin> <version> <file>[,<file>...]" for each library row of README.md.
readme_rows() {
    awk -F'|' '
        NF >= 7 && $4 ~ /`[A-Z0-9_]+_VERSION`/ {
            pin = $4; gsub(/[` ]/, "", pin)
            ver = $3; gsub(/ /, "", ver)
            files = $6; gsub(/[` ]/, "", files)
            print pin, ver, files
        }
    ' "$1"
}

# Prints "<name> <version>" for every crate the bindings crate links, except
# the bindings crate itself (this project's own code, covered by LICENSE).
linked_crates() {
    cargo tree --manifest-path "$PROJECT_ROOT/Cargo.toml" -p osml-imagery-io-py \
        --edges normal --target all --prefix none --format '{p}' \
        | awk '{ v = $2; sub(/^v/, "", v); if ($1 != "osml-imagery-io-py") print $1, v }' \
        | LC_ALL=C sort -u
}

# check_dir <licenses-dir> <crate-list-file> <pin-file>...
# Checks one extracted .dist-info/licenses/ directory. Prints a FAIL line per
# problem and returns non-zero if there was any.
check_dir() {
    local dir="$1" crates="$2"
    shift 2
    local tpl="$dir/THIRD_PARTY_LICENSES" readme fail=0
    readme="$tpl/README.md"

    local f
    for f in LICENSE NOTICE THIRD_PARTY_LICENSES/README.md THIRD_PARTY_LICENSES/RUST_CRATES.txt; do
        if [[ ! -s "$dir/$f" ]]; then
            echo "FAIL: missing $f"
            fail=1
        fi
    done
    [[ -s "$readme" ]] || return 1

    # Every pin, consistently assigned, has a row recording its version.
    local all_pins names name values rows row_ver row_files
    all_pins="$(pins "$@")"
    rows="$(readme_rows "$readme")"
    names="$(awk '{ print $1 }' <<<"$all_pins" | uniq)"
    for name in $names; do
        values="$(awk -v n="$name" '$1 == n { print $2 }' <<<"$all_pins")"
        if [[ "$(wc -l <<<"$values")" -gt 1 ]]; then
            echo "FAIL: $name is pinned to different versions:" $values
            fail=1
            continue
        fi
        row_ver="$(awk -v n="$name" '$1 == n { print $2 }' <<<"$rows")"
        if [[ -z "$row_ver" ]]; then
            echo "FAIL: no THIRD_PARTY_LICENSES/README.md row for $name ($values)"
            fail=1
        elif [[ "$row_ver" != "$values" ]]; then
            echo "FAIL: $name is pinned to $values but the license texts record $row_ver"
            fail=1
        fi
    done

    # Rows name only current pins, and every file they list is present.
    while read -r name row_ver row_files; do
        [[ -n "$name" ]] || continue
        if ! grep -qx "$name" <<<"$names"; then
            echo "FAIL: README.md row for $name, which nothing pins any more"
            fail=1
        fi
        for f in ${row_files//,/ }; do
            if [[ ! -s "$tpl/$f" ]]; then
                echo "FAIL: missing THIRD_PARTY_LICENSES/$f ($name $row_ver)"
                fail=1
            fi
        done
    done <<<"$rows"

    if ! grep -qF "$IJG_SENTENCE" "$readme"; then
        echo "FAIL: README.md lacks the IJG attribution (\"$IJG_SENTENCE\")"
        fail=1
    fi

    # Every linked crate is listed at its resolved version.
    local rust="$tpl/RUST_CRATES.txt" name_ver missing=()
    if [[ -s "$rust" ]]; then
        while read -r name_ver; do
            [[ -n "$name_ver" ]] || continue
            grep -qE "^    ${name_ver//./\\.}( |\$)" "$rust" || missing+=("$name_ver")
        done <"$crates"
        if [[ ${#missing[@]} -gt 0 ]]; then
            echo "FAIL: RUST_CRATES.txt does not list ${#missing[@]} linked crate(s):"
            printf '  %s\n' "${missing[@]}" | head -20
            echo "  → regenerate it with scripts/generate-third-party-licenses.sh, then rebuild"
            fail=1
        fi
        if ! grep -q '^Apache License 2.0 (Apache-2.0)$' "$rust"; then
            echo "FAIL: RUST_CRATES.txt has no Apache-2.0 text (the Rust standard library's)"
            fail=1
        fi
    fi

    return $fail
}

# ---------------------------------------------------------------------------
# Self-test: a licenses directory assembled from the repository passes, and
# each kind of damage to it fails.
# ---------------------------------------------------------------------------
self_test() {
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    linked_crates >"$tmp/crates"
    [[ -s "$tmp/crates" ]] || { echo "self-test: cargo tree listed no crates" >&2; exit 1; }

    # A fresh licenses directory: the repository's texts, plus a crate notice
    # synthesized from the crate list so the test needs no cargo-about.
    fresh() {
        rm -rf "$tmp/lic" "$tmp/pins"
        mkdir -p "$tmp/lic/THIRD_PARTY_LICENSES" "$tmp/pins"
        cp "$PROJECT_ROOT/LICENSE" "$PROJECT_ROOT/NOTICE" "$tmp/lic/"
        find "$PROJECT_ROOT/THIRD_PARTY_LICENSES" -maxdepth 1 -type f ! -name RUST_CRATES.txt \
            -exec cp {} "$tmp/lic/THIRD_PARTY_LICENSES/" \;
        {
            echo "Apache License 2.0 (Apache-2.0)"
            sed 's/^/    /' "$tmp/crates"
        } >"$tmp/lic/THIRD_PARTY_LICENSES/RUST_CRATES.txt"
        cp "${PIN_FILES[0]}" "$tmp/pins/build-static-deps.sh"
        cp "${PIN_FILES[1]}" "$tmp/pins/release.yml"
    }
    run() { check_dir "$tmp/lic" "$tmp/crates" "$tmp/pins/build-static-deps.sh" "$tmp/pins/release.yml"; }

    local failures=0 out
    expect() {
        local want="$1" label="$2"
        if out="$(run 2>&1)"; then got=pass; else got=fail; fi
        if [[ "$got" == "$want" ]]; then
            echo "ok   - $label"
            [[ -z "${VERBOSE:-}" ]] || sed 's/^/       /' <<<"$out"
        else
            echo "FAIL - $label: expected $want, got $got"
            sed 's/^/       /' <<<"$out"
            failures=$((failures + 1))
        fi
    }
    edit() { sed -i.bak -E "$1" "$2" && rm -f "$2.bak"; }
    local TPL="$tmp/lic/THIRD_PARTY_LICENSES"

    fresh; expect pass "the repository's texts"
    fresh; rm "$TPL/LICENSE-zlib"; expect fail "a library's text removed"
    fresh; rm "$TPL/README.ijg"; expect fail "libjpeg-turbo's README.ijg removed"
    fresh; rm "$tmp/lic/NOTICE"; expect fail "the project NOTICE removed"
    fresh; edit 's/^(\| OpenJPEG \| )[^ |]+/\19.9.9/' "$TPL/README.md"
    expect fail "a recorded version that disagrees with the pin"
    fresh; edit 's/LIBTIFF_VERSION(=|: )"[^"]*"/LIBTIFF_VERSION\1"9.9.9"/' "$tmp/pins/build-static-deps.sh"
    edit 's/LIBTIFF_VERSION(=|: )"[^"]*"/LIBTIFF_VERSION\1"9.9.9"/' "$tmp/pins/release.yml"
    expect fail "a pin bumped everywhere without refreshing the texts"
    fresh; edit 's/^( *)XZ_VERSION: "[^"]*"/\1XZ_VERSION: "9.9.9"/' "$tmp/pins/release.yml"
    expect fail "a pin that disagrees between the two files"
    fresh; echo 'NEWLIB_VERSION="1.0"' >>"$tmp/pins/build-static-deps.sh"
    expect fail "a newly pinned library with no row"
    fresh; edit '/^\| zlib \|/d' "$TPL/README.md"; expect fail "a library's row removed"
    fresh; edit '/Independent JPEG Group\.$/d' "$TPL/README.md"; expect fail "the IJG attribution removed"
    fresh; edit "2d" "$TPL/RUST_CRATES.txt"; expect fail "a linked crate missing from RUST_CRATES.txt"
    fresh; rm "$TPL/RUST_CRATES.txt"; expect fail "RUST_CRATES.txt removed"

    if [[ $failures -gt 0 ]]; then
        echo "self-test: $failures case(s) failed"
        exit 1
    fi
    echo "self-test: all cases passed"
}

if [[ "${1:-}" == "--self-test" ]]; then
    self_test
    exit 0
fi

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

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT
linked_crates >"$workdir/crates"

STATUS=0
for whl in "${WHEELS[@]}"; do
    rm -rf "$workdir/whl"
    unzip -q "$whl" '*.dist-info/licenses/*' -d "$workdir/whl" 2>/dev/null || true
    lic="$(find "$workdir/whl" -maxdepth 2 -type d -path '*.dist-info/licenses' 2>/dev/null | head -1)"
    if [[ -z "$lic" ]]; then
        echo "FAIL: $(basename "$whl") has no .dist-info/licenses/"
        STATUS=1
    elif out="$(check_dir "$lic" "$workdir/crates" "${PIN_FILES[@]}")"; then
        echo "OK: $(basename "$whl") (licenses)"
    else
        echo "FAIL: $(basename "$whl") (licenses):"
        sed 's/^/  /' <<<"$out"
        STATUS=1
    fi
done
exit $STATUS
