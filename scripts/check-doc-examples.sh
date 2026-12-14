#!/bin/bash
# Fail if the core crate has a doc example that is never compiled.
#
# An ```ignore fence is not compiled by `cargo test --doc`, so it rots
# silently: private-module examples can never reach their subjects, and public
# ones drift from the API. Every Rust example in core must run, or be
# `no_run` (still compiled) when running needs something outside the process.
# A non-Rust sketch is marked ```text.
#
# Scans the doc comments (`///`, `//!`) of every .rs file under
# crates/osml-imagery-io/src, and crates/osml-imagery-io/README.md (the crate
# docs, via `include_str!`). A fence is rejected when its info string has an
# `ignore` token (```ignore, ```rust,ignore).
#
# Usage:
#   scripts/check-doc-examples.sh              # scan the core crate
#   scripts/check-doc-examples.sh <crate-dir>  # scan another crate (src/ + README.md)
#   scripts/check-doc-examples.sh --self-test  # check the checker

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Prints "<file>:<line>: <source>" for each ignored fence under crate dir $1.
scan() {
    local crate="$1" files
    files="$(cd "$crate" && { find src -name '*.rs'; [[ -f README.md ]] && echo README.md; } | LC_ALL=C sort)"
    [[ -n "$files" ]] || return 0
    # shellcheck disable=SC2086
    (cd "$crate" && awk '
        FNR == 1 { open = 0 }
        {
            line = $0
            if (FILENAME ~ /\.rs$/) {
                # Only doc comments carry doctests.
                if (line !~ /^[[:space:]]*\/\/[\/!]/) next
                sub(/^[[:space:]]*\/\/[\/!][[:space:]]?/, "", line)
            }
            if (line !~ /^[[:space:]]*```/) next
            info = line; sub(/^[[:space:]]*```+/, "", info); gsub(/[[:space:]]/, "", info)
            # Inside a block, only a bare fence closes it (CommonMark: a closing
            # fence has no info string).
            if (open) { if (info == "") open = 0; next }
            open = 1
            n = split(info, tokens, ",")
            for (i = 1; i <= n; i++) if (tokens[i] == "ignore") {
                src = $0; sub(/^[[:space:]]+/, "", src)
                print FILENAME ":" FNR ": " src
                break
            }
        }
    ' $files)
}

run() {
    local crate="$1" findings
    findings="$(scan "$crate")"
    if [[ -n "$findings" ]]; then
        echo "error: doc examples that are never compiled in $crate:" >&2
        echo "$findings" >&2
        echo "Make each one run (hidden '# ' lines for setup), mark it no_run if running" >&2
        echo "needs something outside the process, delete it if it documents a private" >&2
        echo "item, or mark a non-Rust sketch 'text'." >&2
        return 1
    fi
    echo "OK: no ignored doc examples in $crate"
}

self_test() {
    local tmp
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' RETURN
    mkdir -p "$tmp/src/sub"

    # Running, no_run, text, and non-doc fences: no findings.
    cat >"$tmp/src/lib.rs" <<'EOF'
//! ```
//! assert!(true);
//! ```
//!
//! ```text
//! ignore this sketch
//! ```
mod sub;
/// ```no_run
/// let _ = std::fs::read("x");
/// ```
pub fn f() {}
// ```ignore  (a plain comment is not a doc comment)
const S: &str = "```ignore";
EOF
    cat >"$tmp/src/sub/mod.rs" <<'EOF'
    /// ```rust,no_run
    /// ```
    pub fn g() {}
EOF
    printf '# Crate\n\n```rust\nlet x = 1;\n```\n\n```text\n```ignore inside a text block\n```\n' >"$tmp/README.md"
    local got
    got="$(scan "$tmp")"
    [[ -z "$got" ]] || { echo "self-test FAILED: false positives:" >&2; echo "$got" >&2; return 1; }

    # Each planted ignore fence is reported.
    cat >"$tmp/src/sub/planted.rs" <<'EOF'
/// ```ignore
/// x
/// ```
pub fn a() {}
    //! ```rust,ignore
    //! ```
/// ``` ignore
/// ```
EOF
    printf '\n```rust, ignore\n```\n' >>"$tmp/README.md"
    got="$(scan "$tmp")"
    local expected=("src/sub/planted.rs:1:" "src/sub/planted.rs:5:" "src/sub/planted.rs:7:" "README.md:11:") e
    for e in "${expected[@]}"; do
        grep -q "^$e " <<<"$got" \
            || { echo "self-test FAILED: $e not reported; got:" >&2; echo "$got" >&2; return 1; }
    done
    [[ "$(grep -c . <<<"$got")" -eq ${#expected[@]} ]] \
        || { echo "self-test FAILED: unexpected findings:" >&2; echo "$got" >&2; return 1; }
    if run "$tmp" >/dev/null 2>&1; then
        echo "self-test FAILED: check passed with planted ignore fences" >&2
        return 1
    fi
    echo "OK: self-test passed"
}

case "${1:-}" in
    --self-test) self_test ;;
    -h|--help) sed -n '2,18p' "$0" ;;
    "") run "$PROJECT_ROOT/crates/osml-imagery-io" ;;
    *) run "$1" ;;
esac
